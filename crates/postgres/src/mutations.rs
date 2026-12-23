use crate::SchedulerConcurrencyStrategy as Concurrency;
use async_trait::async_trait;
use platform_application::{
    StoreError,
    simulation::{EndResult, SimulationStore, Snapshot, SubmitResult},
    task_queries::{TaskDetail, TaskListPage, TaskListQuery},
};
use platform_domain::{
    cluster::{AcceleratorCapacity, AcceleratorSpec, NodeCapacity, NodeId, NodeLocation, NodeSpec},
    task::{
        AcceleratorRequest, EndDecision, FailureReason, FinishAction, InputError, Task, TaskId,
        TaskStatus, ValidatedSubmit, decide_end,
    },
};
use platform_scheduler::{
    GpuOrder, QueuePolicy, SchedulingPolicy,
    queue::{AcceleratorPlacement, QueuedTask},
};
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool, Postgres, Transaction};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

use crate::{commit_error, database_error, overview};

#[derive(Clone, Copy)]
pub struct SchedulerSettings {
    pub concurrency: Concurrency,
    pub policy: SchedulingPolicy,
    pub task_duration_ms: Option<u32>,
    pub node_failure_retry_count: u8,
    pub queue_eta_min_history: u16,
    pub queue_eta_history_limit: u16,
    pub queue_eta_fallback_runtime_ms: u32,
    pub queue_eta_contention_ttl_ms: u32,
}

#[derive(Clone)]
pub struct PgStore {
    pub(super) pool: PgPool,
    settings: SchedulerSettings,
}

impl PgStore {
    pub fn new(pool: PgPool) -> Self {
        Self::with_strategy(pool, crate::SchedulerConcurrencyStrategy::Global)
    }

    pub fn with_strategy(pool: PgPool, strategy: crate::SchedulerConcurrencyStrategy) -> Self {
        Self::with_settings(
            pool,
            SchedulerSettings {
                concurrency: strategy,
                policy: SchedulingPolicy::default(),
                task_duration_ms: None,
                node_failure_retry_count: 1,
                queue_eta_min_history: 3,
                queue_eta_history_limit: 50,
                queue_eta_fallback_runtime_ms: 60_000,
                queue_eta_contention_ttl_ms: 5_000,
            },
        )
    }

    pub fn with_settings(pool: PgPool, settings: SchedulerSettings) -> Self {
        Self { pool, settings }
    }

    async fn begin_write(&self) -> Result<Transaction<'_, Postgres>, StoreError> {
        self.begin_transaction(true).await
    }

    async fn begin_mutation(&self) -> Result<Transaction<'_, Postgres>, StoreError> {
        // A later submit cannot see an uncommitted earlier queue_seq. Strict FIFO
        // therefore serializes admission and scheduling across replicas.
        self.begin_transaction(
            self.settings.concurrency == Concurrency::Global
                || self.settings.policy.queue == QueuePolicy::StrictFifo,
        )
        .await
    }

    async fn begin_transaction(
        &self,
        exclusive: bool,
    ) -> Result<Transaction<'_, Postgres>, StoreError> {
        let mut transaction = self.pool.begin().await.map_err(database_error)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *transaction)
            .await
            .map_err(database_error)?;
        let lock_query = if exclusive {
            "SELECT id FROM scheduler_guard WHERE id = 1 FOR UPDATE"
        } else {
            "SELECT id FROM scheduler_guard WHERE id = 1 FOR SHARE"
        };
        let guard: Option<i16> = sqlx::query_scalar(lock_query)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(database_error)?;
        if guard != Some(1) {
            return Err(StoreError::Invariant);
        }
        Ok(transaction)
    }

    pub async fn reconcile_pending(&self) -> Result<(), StoreError> {
        if self.settings.task_duration_ms.is_some() {
            // Deadlines belong to the database, so any replica can resume the
            // timer after a restart. Concurrent manual/automatic ends use the
            // same task lock, transition checks and transactional backfill.
            let due: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM tasks WHERE auto_complete_at <= statement_timestamp()
                 ORDER BY auto_complete_at, queue_seq",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(database_error)?;
            for id in due {
                self.end(id.into(), FinishAction::Complete).await?;
            }
        }
        let schedulable: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM tasks t WHERE t.status = 'QUEUED'
                   AND (NOT $1 OR t.id = (
                       SELECT id FROM tasks WHERE status = 'QUEUED'
                       ORDER BY priority + floor(
                           extract(epoch FROM (statement_timestamp() - queued_at)) * 1000 / $2
                       ) DESC, queue_seq ASC LIMIT 1
                   ))
                   AND EXISTS (
                      SELECT 1 FROM simulated_gpus g JOIN nodes n ON g.node_id = n.id
                      WHERE n.active AND n.labels @> t.required_labels
                        AND g.task_id IS NULL
                        AND (t.resource_name IS NULL OR g.resource_name = t.resource_name)
                        AND (t.accelerator_model IS NULL OR g.model = t.accelerator_model)
                        AND (t.min_memory_mib IS NULL OR g.memory_mib >= t.min_memory_mib)
                      GROUP BY g.node_id, g.resource_name, g.model
                      HAVING count(*) >= t.gpu_count
                   )
             )",
        )
        .bind(self.settings.policy.queue == QueuePolicy::StrictFifo)
        .bind(self.settings.policy.priority_aging_interval_ms as i64)
        .fetch_one(&self.pool)
        .await
        .map_err(database_error)?;
        if !schedulable {
            return Ok(());
        }
        let mut transaction = self.begin_mutation().await?;
        let result = schedule_pending(&mut transaction, self.settings).await;
        finish_transaction(transaction, result).await
    }

    pub async fn bind_simulation(
        &self,
        cluster_id: &str,
        initial_nodes: Option<&std::collections::BTreeMap<String, u16>>,
        node_locations: Option<&std::collections::BTreeMap<String, NodeLocation>>,
        default_resource: Option<&str>,
    ) -> Result<(), StoreError> {
        let mut transaction = self.begin_write().await?;
        let registered: Option<String> = sqlx::query_scalar(
            "SELECT cluster_id FROM simulation_inventory_binding WHERE singleton",
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(database_error)?;
        let mut initialize_gpu_slots = false;
        match registered {
            Some(registered) if registered != cluster_id => return Err(StoreError::Invariant),
            Some(_) => {}
            None => {
                if let Some(initial_nodes) = initial_nodes {
                    let has_inventory: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM nodes) OR EXISTS (SELECT 1 FROM tasks)",
                    )
                    .fetch_one(&mut *transaction)
                    .await
                    .map_err(database_error)?;
                    if !has_inventory {
                        initialize_gpu_slots = true;
                        for (name, &capacity) in initial_nodes {
                            let capacity = i16::try_from(capacity)
                                .map_err(|_| StoreError::InvalidNodeCapacity)?;
                            let location = node_locations.and_then(|locations| locations.get(name));
                            sqlx::query(
                            "INSERT INTO nodes (id, capacity, location_label, location_region, location_zone,
                                                latitude_microdegrees, longitude_microdegrees)
                             VALUES ($1, $2, $3, $4, $5, $6, $7)",
                        )
                        .bind(name)
                        .bind(capacity)
                        .bind(location.map(|value| value.label.as_str()))
                        .bind(location.and_then(|value| value.region.as_deref()))
                        .bind(location.and_then(|value| value.zone.as_deref()))
                        .bind(location.and_then(|value| value.latitude_microdegrees))
                        .bind(location.and_then(|value| value.longitude_microdegrees))
                        .execute(&mut *transaction)
                        .await
                        .map_err(database_error)?;
                        }
                    }
                }
                if let Some(node_locations) = node_locations {
                    for (name, location) in node_locations {
                        sqlx::query(
                        "UPDATE nodes SET location_label = $2, location_region = $3, location_zone = $4,
                                          latitude_microdegrees = $5, longitude_microdegrees = $6
                         WHERE id = $1",
                    )
                    .bind(name)
                    .bind(&location.label)
                    .bind(&location.region)
                    .bind(&location.zone)
                    .bind(location.latitude_microdegrees)
                    .bind(location.longitude_microdegrees)
                    .execute(&mut *transaction)
                    .await
                    .map_err(database_error)?;
                    }
                }
                sqlx::query("INSERT INTO simulation_inventory_binding (cluster_id) VALUES ($1)")
                    .bind(cluster_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(database_error)?;
            }
        }
        if let Some(default_resource) = default_resource
            && default_resource != "nvidia.com/gpu"
        {
            let has_tasks: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tasks)")
                .fetch_one(&mut *transaction)
                .await
                .map_err(database_error)?;
            let has_non_legacy_inventory: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM simulated_gpus WHERE resource_name <> 'nvidia.com/gpu' OR model <> 'unspecified')",
            )
            .fetch_one(&mut *transaction)
            .await
            .map_err(database_error)?;
            if !has_tasks && !has_non_legacy_inventory {
                sqlx::query(
                    "UPDATE simulated_gpus SET resource_name = $1 WHERE resource_name = 'nvidia.com/gpu'",
                )
                .bind(default_resource)
                .execute(&mut *transaction)
                .await
                .map_err(database_error)?;
            }
        }
        if initialize_gpu_slots {
            let nodes: Vec<(String, i16)> =
                sqlx::query_as("SELECT id, capacity FROM nodes ORDER BY id")
                    .fetch_all(&mut *transaction)
                    .await
                    .map_err(database_error)?;
            for (id, capacity) in nodes {
                sqlx::query(
                    "INSERT INTO simulated_gpus (node_id, resource_name, model, gpu_index)
                     SELECT $1, $3, 'unspecified', gpu_index::SMALLINT
                     FROM generate_series(0, $2::INTEGER - 1) AS slot(gpu_index)
                     ON CONFLICT (node_id, resource_name, model, gpu_index) DO NOTHING",
                )
                .bind(id)
                .bind(capacity)
                .bind(default_resource.unwrap_or("nvidia.com/gpu"))
                .execute(&mut *transaction)
                .await
                .map_err(database_error)?;
            }
        }
        transaction.commit().await.map_err(commit_error)
    }
}

#[async_trait]
impl SimulationStore for PgStore {
    async fn metrics(
        &self,
        cluster_id: &str,
    ) -> Result<platform_application::metrics::ClusterMetrics, StoreError> {
        overview::metrics(&self.pool, cluster_id).await
    }

    async fn snapshot(&self) -> Result<Snapshot, StoreError> {
        overview::snapshot(&self.pool, self.settings).await
    }

    async fn list_tasks(&self, query: TaskListQuery) -> Result<TaskListPage, StoreError> {
        overview::list_tasks(&self.pool, self.settings, query).await
    }

    async fn task_detail(&self, id: TaskId) -> Result<TaskDetail, StoreError> {
        overview::task_detail(&self.pool, self.settings, id).await
    }

    async fn submit(&self, request: ValidatedSubmit) -> Result<Task, StoreError> {
        let mut transaction = self.begin_mutation().await?;
        let result = insert_task(&mut transaction, request, self.settings).await;
        finish_transaction(transaction, result).await
    }

    async fn submit_with_key(
        &self,
        key: &str,
        body: Option<&str>,
        request: Result<ValidatedSubmit, StoreError>,
    ) -> Result<SubmitResult, StoreError> {
        let mut transaction = self.begin_mutation().await?;
        // Look up the key under the same transaction guard as GPU allocation.
        let result = async {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(key)
                .execute(&mut *transaction)
                .await
                .map_err(database_error)?;
            let previous: Option<(Uuid, bool)> = sqlx::query_as(
                "SELECT task_id, COALESCE(request_body = $2, false) FROM task_submission_keys
                 WHERE idempotency_key = $1",
            )
            .bind(key)
            .bind(body)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(database_error)?;
            if let Some((id, same_body)) = previous {
                if !same_body {
                    return Err(StoreError::IdempotencyKeyConflict);
                }
                let task = read_task(&mut transaction, id.into()).await?;
                return Ok(SubmitResult::Replayed(task));
            }

            let request = request?;
            let body = body.ok_or(StoreError::InvalidSubmissionJson)?;
            let task = insert_task(&mut transaction, request, self.settings).await?;
            sqlx::query(
                "INSERT INTO task_submission_keys (idempotency_key, request_body, task_id)
                 VALUES ($1, $2, $3)",
            )
            .bind(key)
            .bind(body)
            .bind(task.id.as_uuid())
            .execute(&mut *transaction)
            .await
            .map_err(database_error)?;
            Ok(SubmitResult::Created(task))
        }
        .await;
        finish_transaction(transaction, result).await
    }

    async fn change_node(
        &self,
        id: &NodeId,
        capacity: Option<u16>,
        location: Option<NodeLocation>,
    ) -> Result<(), StoreError> {
        let Some(capacity) = capacity else {
            let mut transaction = self.begin_write().await?;
            let result = async {
                let allocated: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM simulated_gpus WHERE node_id = $1 AND task_id IS NOT NULL",
                )
                .bind(id.as_str())
                .fetch_one(&mut *transaction)
                .await
                .map_err(database_error)?;
                if allocated > 0 {
                    return Err(StoreError::NodeInUse);
                }
                if sqlx::query("UPDATE nodes SET active = FALSE, removed = TRUE WHERE id = $1")
                    .bind(id.as_str())
                    .execute(&mut *transaction)
                    .await
                    .map_err(database_error)?
                    .rows_affected()
                    == 0
                {
                    return Err(StoreError::NodeNotFound);
                }
                ensure_queued_tasks_placeable(&mut transaction).await?;
                schedule_pending(&mut transaction, self.settings).await
            }
            .await;
            return finish_transaction(transaction, result).await;
        };
        if capacity == 0 || capacity > platform_domain::task::MAX_GPU_COUNT {
            return Err(StoreError::InvalidNodeCapacity);
        }
        let labels: Option<Json<BTreeMap<String, String>>> =
            sqlx::query_scalar("SELECT labels FROM nodes WHERE id = $1")
                .bind(id.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(database_error)?;
        self.change_node_inventory(NodeSpec {
            id: id.clone(),
            labels: labels.map(|labels| labels.0).unwrap_or_default(),
            accelerators: vec![platform_domain::cluster::AcceleratorSpec {
                resource_name: "nvidia.com/gpu".into(),
                model: "unspecified".into(),
                count: capacity,
                memory_mib: None,
            }],
            location,
        })
        .await
    }

    async fn change_node_inventory(&self, node: NodeSpec) -> Result<(), StoreError> {
        validate_node_spec(&node)?;
        let mut transaction = self.begin_write().await?;
        let result = async {
            let total = node.accelerators.iter().try_fold(0u16, |sum, pool| sum.checked_add(pool.count))
                .ok_or(StoreError::InvalidNodeCapacity)?;
            let capacity = i16::try_from(total).map_err(|_| StoreError::InvalidNodeCapacity)?;
            let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM nodes WHERE id = $1)")
                .bind(node.id.as_str()).fetch_one(&mut *transaction).await.map_err(database_error)?;
            sqlx::query(
                "INSERT INTO nodes (id, capacity, labels, active, location_label, location_region, location_zone,
                                    latitude_microdegrees, longitude_microdegrees)
                 VALUES ($1, $2, $3, TRUE, $4, $5, $6, $7, $8)
                 ON CONFLICT (id) DO UPDATE SET capacity = EXCLUDED.capacity, labels = EXCLUDED.labels, active = TRUE,
                     removed = FALSE,
                     location_label = EXCLUDED.location_label, location_region = EXCLUDED.location_region,
                     location_zone = EXCLUDED.location_zone, latitude_microdegrees = EXCLUDED.latitude_microdegrees,
                     longitude_microdegrees = EXCLUDED.longitude_microdegrees",
            )
            .bind(node.id.as_str()).bind(capacity).bind(Json(&node.labels))
            .bind(node.location.as_ref().map(|value| value.label.as_str()))
            .bind(node.location.as_ref().and_then(|value| value.region.as_deref()))
            .bind(node.location.as_ref().and_then(|value| value.zone.as_deref()))
            .bind(node.location.as_ref().and_then(|value| value.latitude_microdegrees))
            .bind(node.location.as_ref().and_then(|value| value.longitude_microdegrees))
            .execute(&mut *transaction).await.map_err(database_error)?;

            let requested = node.accelerators.iter().map(|pool| (pool.resource_name.as_str(), pool.model.as_str())).collect::<std::collections::BTreeSet<_>>();
            let existing: Vec<(String, String, i64)> = sqlx::query_as(
                "SELECT resource_name, model, count(*)::BIGINT FROM simulated_gpus WHERE node_id = $1 GROUP BY resource_name, model",
            ).bind(node.id.as_str()).fetch_all(&mut *transaction).await.map_err(database_error)?;
            for (resource_name, model, _) in &existing {
                if !requested.contains(&(resource_name.as_str(), model.as_str())) {
                    let allocated: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM simulated_gpus WHERE node_id = $1 AND resource_name = $2 AND model = $3 AND task_id IS NOT NULL",
                    ).bind(node.id.as_str()).bind(resource_name).bind(model).fetch_one(&mut *transaction).await.map_err(database_error)?;
                    if allocated > 0 { return Err(StoreError::NodeInUse); }
                    sqlx::query("DELETE FROM simulated_gpus WHERE node_id = $1 AND resource_name = $2 AND model = $3")
                        .bind(node.id.as_str()).bind(resource_name).bind(model).execute(&mut *transaction).await.map_err(database_error)?;
                }
            }
            for pool in &node.accelerators {
                let running_constraint_conflict: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                        SELECT 1 FROM simulated_gpus g JOIN tasks t ON t.id = g.task_id
                        WHERE g.node_id = $1 AND g.resource_name = $2 AND g.model = $3
                          AND t.min_memory_mib IS NOT NULL AND ($4::INTEGER IS NULL OR t.min_memory_mib > $4)
                     )",
                ).bind(node.id.as_str()).bind(&pool.resource_name).bind(&pool.model).bind(pool.memory_mib.map(i32::try_from).transpose().map_err(|_| StoreError::InvalidNodeCapacity)?)
                 .fetch_one(&mut *transaction).await.map_err(database_error)?;
                if running_constraint_conflict { return Err(StoreError::NodeInUse); }
                resize_accelerator_pool(
                    &mut transaction,
                    node.id.as_str(),
                    pool,
                    self.settings.policy.gpu_order,
                )
                .await?;
            }
            let running_label_conflict: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM tasks WHERE status = 'RUNNING' AND assigned_node_id = $1 AND NOT $2::JSONB @> required_labels)",
            ).bind(node.id.as_str()).bind(Json(&node.labels)).fetch_one(&mut *transaction).await.map_err(database_error)?;
            if running_label_conflict { return Err(StoreError::NodeInUse); }
            if !exists && node.accelerators.is_empty() { return Err(StoreError::InvalidNodeCapacity); }
            ensure_queued_tasks_placeable(&mut transaction).await?;
            schedule_pending(&mut transaction, self.settings).await
        }.await;
        finish_transaction(transaction, result).await
    }

    async fn set_node_available(&self, id: &NodeId, available: bool) -> Result<(), StoreError> {
        let mut transaction = self.begin_write().await?;
        let result = async {
            let state: Option<(bool, bool)> =
                sqlx::query_as("SELECT active, removed FROM nodes WHERE id = $1 FOR UPDATE")
                    .bind(id.as_str())
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(database_error)?;
            let Some((active, removed)) = state else {
                return Err(StoreError::NodeNotFound);
            };
            if removed {
                return Err(StoreError::NodeNotFound);
            }
            if active == available {
                if available {
                    schedule_pending(&mut transaction, self.settings).await?;
                }
                return Ok(());
            }
            sqlx::query("UPDATE nodes SET active = $2 WHERE id = $1")
                .bind(id.as_str())
                .bind(available)
                .execute(&mut *transaction)
                .await
                .map_err(database_error)?;
            if available {
                return schedule_pending(&mut transaction, self.settings).await;
            }

            let affected: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM tasks WHERE status = 'RUNNING' AND assigned_node_id = $1
                 ORDER BY queue_seq FOR UPDATE",
            )
            .bind(id.as_str())
            .fetch_all(&mut *transaction)
            .await
            .map_err(database_error)?;
            for raw_id in affected {
                let task = lock_task(&mut transaction, raw_id.into()).await?;
                sqlx::query("UPDATE simulated_gpus SET task_id = NULL WHERE task_id = $1")
                    .bind(raw_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(database_error)?;
                let retry = task.retry_on_node_failure
                    && task.attempt_count <= u16::from(self.settings.node_failure_retry_count);
                if retry {
                    sqlx::query(
                        "UPDATE tasks SET status = 'QUEUED', assigned_node_id = NULL,
                            queue_seq = nextval(pg_get_serial_sequence('tasks', 'queue_seq')),
                            queued_at = statement_timestamp(), auto_complete_at = NULL,
                            run_started_at = NULL, terminal_at = NULL,
                            allocated_resource_name = NULL, allocated_model = NULL,
                            transient_contention = FALSE, transient_contention_at = NULL,
                            last_failure_reason = 'NODE_UNAVAILABLE'
                         WHERE id = $1 AND status = 'RUNNING'",
                    )
                    .bind(raw_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(database_error)?;
                } else {
                    sqlx::query(
                        "UPDATE tasks SET status = 'FAILED', auto_complete_at = NULL,
                            terminal_at = statement_timestamp(), transient_contention = FALSE,
                            transient_contention_at = NULL,
                            last_failure_reason = 'NODE_UNAVAILABLE'
                         WHERE id = $1 AND status = 'RUNNING'",
                    )
                    .bind(raw_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(database_error)?;
                }
            }
            schedule_pending(&mut transaction, self.settings).await
        }
        .await;
        finish_transaction(transaction, result).await
    }

    async fn end(&self, id: TaskId, action: FinishAction) -> Result<EndResult, StoreError> {
        let mut transaction = self.begin_mutation().await?;
        let result = async {
            let mut task = lock_task(&mut transaction, id).await?;
            let decision = decide_end(task.status, action);
            if let EndDecision::Apply(next_status) = decision {
                let result = sqlx::query(
                    "UPDATE tasks SET status = $1, auto_complete_at = NULL,
                         terminal_at = statement_timestamp(), transient_contention = FALSE,
                         transient_contention_at = NULL
                         WHERE id = $2 AND status = $3",
                )
                .bind(status_name(next_status))
                .bind(id.as_uuid())
                .bind(status_name(task.status))
                .execute(&mut *transaction)
                .await
                .map_err(database_error)?;
                if result.rows_affected() != 1 {
                    return Err(StoreError::Invariant);
                }
                task.status = next_status;
                sqlx::query("UPDATE simulated_gpus SET task_id = NULL WHERE task_id = $1")
                    .bind(id.as_uuid())
                    .execute(&mut *transaction)
                    .await
                    .map_err(database_error)?;
                schedule_pending(&mut transaction, self.settings).await?;
            }
            Ok(EndResult { decision, task })
        }
        .await;
        finish_transaction(transaction, result).await
    }
}

fn validate_node_spec(node: &NodeSpec) -> Result<(), StoreError> {
    let total = node
        .accelerators
        .iter()
        .try_fold(0u16, |sum, pool| sum.checked_add(pool.count))
        .ok_or(StoreError::InvalidNodeCapacity)?;
    if total == 0 || total > platform_domain::task::MAX_GPU_COUNT || node.labels.len() > 64 {
        return Err(StoreError::InvalidNodeCapacity);
    }
    let mut seen = std::collections::BTreeSet::new();
    for pool in &node.accelerators {
        let resource = pool.resource_name.as_str();
        let model = pool.model.trim();
        if resource.is_empty()
            || resource.len() > 253
            || pool.count == 0
            || model.is_empty()
            || model.len() > 128
            || pool.memory_mib == Some(0)
            || !seen.insert((resource.to_owned(), model.to_owned()))
        {
            return Err(StoreError::InvalidNodeCapacity);
        }
        if !resource.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'.' | b'-' | b'_' | b'/')
        }) || model.chars().any(char::is_control)
        {
            return Err(StoreError::InvalidNodeCapacity);
        }
    }
    if node.labels.iter().any(|(key, value)| {
        key.is_empty()
            || key.len() > 253
            || value.len() > 63
            || key.chars().any(char::is_control)
            || value.chars().any(char::is_control)
    }) {
        return Err(StoreError::InvalidNodeCapacity);
    }
    Ok(())
}

async fn ensure_queued_tasks_placeable(connection: &mut PgConnection) -> Result<(), StoreError> {
    let stranded: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM tasks t WHERE t.status = 'QUEUED' AND NOT EXISTS (
                SELECT 1 FROM simulated_gpus g JOIN nodes n ON n.id = g.node_id
                WHERE n.active AND n.labels @> t.required_labels
                  AND (t.resource_name IS NULL OR g.resource_name = t.resource_name)
                  AND (t.accelerator_model IS NULL OR g.model = t.accelerator_model)
                  AND (t.min_memory_mib IS NULL OR g.memory_mib >= t.min_memory_mib)
                GROUP BY g.node_id, g.resource_name, g.model
                HAVING count(*) >= t.gpu_count
            )
        )",
    )
    .fetch_one(connection)
    .await
    .map_err(database_error)?;
    if stranded {
        Err(StoreError::QueueWouldStrand)
    } else {
        Ok(())
    }
}

async fn resize_accelerator_pool(
    connection: &mut PgConnection,
    node_id: &str,
    pool: &AcceleratorSpec,
    order: GpuOrder,
) -> Result<(), StoreError> {
    let allocated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM simulated_gpus
         WHERE node_id = $1 AND resource_name = $2 AND model = $3 AND task_id IS NOT NULL",
    )
    .bind(node_id)
    .bind(&pool.resource_name)
    .bind(&pool.model)
    .fetch_one(&mut *connection)
    .await
    .map_err(database_error)?;
    if allocated > i64::from(pool.count) {
        return Err(StoreError::NodeInUse);
    }
    let task_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM tasks t JOIN simulated_gpus g ON g.task_id = t.id
         WHERE g.node_id = $1 AND g.resource_name = $2 AND g.model = $3
         GROUP BY t.id, t.queue_seq ORDER BY t.queue_seq",
    )
    .bind(node_id)
    .bind(&pool.resource_name)
    .bind(&pool.model)
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?;
    let memory_mib = pool
        .memory_mib
        .map(i32::try_from)
        .transpose()
        .map_err(|_| StoreError::InvalidNodeCapacity)?;
    sqlx::query(
        "DELETE FROM simulated_gpus WHERE node_id = $1 AND resource_name = $2 AND model = $3",
    )
    .bind(node_id)
    .bind(&pool.resource_name)
    .bind(&pool.model)
    .execute(&mut *connection)
    .await
    .map_err(database_error)?;
    sqlx::query(
        "INSERT INTO simulated_gpus (node_id, resource_name, model, gpu_index, memory_mib)
         SELECT $1, $2, $3, slot::SMALLINT, $5
         FROM generate_series(0, $4::INTEGER - 1) AS slots(slot)",
    )
    .bind(node_id)
    .bind(&pool.resource_name)
    .bind(&pool.model)
    .bind(i32::from(pool.count))
    .bind(memory_mib)
    .execute(&mut *connection)
    .await
    .map_err(database_error)?;
    let mut offset = 0i32;
    for task_id in task_ids {
        let gpu_count: i16 = sqlx::query_scalar("SELECT gpu_count FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(&mut *connection)
            .await
            .map_err(database_error)?;
        for gpu_offset in 0..i32::from(gpu_count) {
            let gpu_index = if order == GpuOrder::HighestFirst {
                i32::from(pool.count) - 1 - offset - gpu_offset
            } else {
                offset + gpu_offset
            };
            let updated = sqlx::query(
                "UPDATE simulated_gpus SET task_id = $5
                 WHERE node_id = $1 AND resource_name = $2 AND model = $3
                   AND gpu_index = $4 AND task_id IS NULL",
            )
            .bind(node_id)
            .bind(&pool.resource_name)
            .bind(&pool.model)
            .bind(i16::try_from(gpu_index).map_err(|_| StoreError::Invariant)?)
            .bind(task_id)
            .execute(&mut *connection)
            .await
            .map_err(database_error)?;
            if updated.rows_affected() != 1 {
                return Err(StoreError::Invariant);
            }
        }
        offset += i32::from(gpu_count);
    }
    Ok(())
}

async fn insert_task(
    connection: &mut PgConnection,
    request: ValidatedSubmit,
    settings: SchedulerSettings,
) -> Result<Task, StoreError> {
    if platform_domain::task::validate_runtime_estimate(request.runtime_estimate_ms).is_err() {
        return Err(StoreError::InvalidSubmission(
            InputError::InvalidRuntimeEstimate,
        ));
    }
    let max_capacity = max_eligible_capacity(connection, &request.accelerator).await?;
    if request.gpu_count > max_capacity {
        return Err(StoreError::InvalidSubmission(
            InputError::GpuRequestExceedsNode,
        ));
    }
    let id = TaskId::new();
    let required_labels = serde_json::to_value(&request.accelerator.required_labels)
        .map_err(|_| StoreError::Invariant)?;
    sqlx::query("INSERT INTO tasks (id, name, gpu_count, priority, resource_name, accelerator_model, min_memory_mib, required_labels, retry_on_node_failure, runtime_estimate_ms, status) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'QUEUED')")
        .bind(id.as_uuid())
        .bind(request.name)
        .bind(i16::try_from(request.gpu_count).map_err(|_| StoreError::Invariant)?)
        .bind(request.priority)
        .bind(request.accelerator.resource_name)
        .bind(request.accelerator.model)
        .bind(request.accelerator.min_memory_mib.map(i32::try_from).transpose().map_err(|_| StoreError::Invariant)?)
        .bind(Json(required_labels))
        .bind(request.retry_on_node_failure)
        .bind(request.runtime_estimate_ms.map(i64::try_from).transpose().map_err(|_| StoreError::InvalidSubmission(InputError::InvalidRuntimeEstimate))?)
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    schedule_pending(connection, settings).await?;
    read_task(connection, id).await
}

async fn max_eligible_capacity(
    connection: &mut PgConnection,
    request: &AcceleratorRequest,
) -> Result<u16, StoreError> {
    let labels =
        serde_json::to_value(&request.required_labels).map_err(|_| StoreError::Invariant)?;
    let max: i16 = sqlx::query_scalar(
        "SELECT coalesce(max(pool_size), 0)::SMALLINT
         FROM (
             SELECT count(*)::SMALLINT AS pool_size
             FROM simulated_gpus g
             JOIN nodes n ON n.id = g.node_id
             WHERE NOT n.removed
               AND ($1::TEXT IS NULL OR g.resource_name = $1)
               AND ($2::TEXT IS NULL OR g.model = $2)
               AND ($3::INTEGER IS NULL OR g.memory_mib >= $3)
               AND n.labels @> $4::JSONB
             GROUP BY g.node_id, g.resource_name, g.model, g.memory_mib
         ) eligible_pools",
    )
    .bind(request.resource_name.as_deref())
    .bind(request.model.as_deref())
    .bind(
        request
            .min_memory_mib
            .map(i32::try_from)
            .transpose()
            .map_err(|_| StoreError::Invariant)?,
    )
    .bind(Json(labels))
    .fetch_one(&mut *connection)
    .await
    .map_err(database_error)?;
    u16::try_from(max).map_err(|_| StoreError::Invariant)
}

async fn finish_transaction<T>(
    transaction: Transaction<'_, Postgres>,
    result: Result<T, StoreError>,
) -> Result<T, StoreError> {
    match result {
        Ok(value) => {
            transaction.commit().await.map_err(commit_error)?;
            Ok(value)
        }
        Err(error) => {
            transaction.rollback().await.map_err(database_error)?;
            Err(error)
        }
    }
}

pub(super) fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "QUEUED",
        TaskStatus::Running => "RUNNING",
        TaskStatus::Completed => "COMPLETED",
        TaskStatus::Canceled => "CANCELED",
        TaskStatus::Failed => "FAILED",
    }
}

#[derive(FromRow, serde::Deserialize)]
pub(super) struct TaskRow {
    id: Uuid,
    name: String,
    gpu_count: i16,
    priority: i16,
    resource_name: Option<String>,
    accelerator_model: Option<String>,
    min_memory_mib: Option<i32>,
    required_labels: serde_json::Value,
    queue_seq: i64,
    status: String,
    assigned_node_id: Option<String>,
    retry_on_node_failure: bool,
    attempt_count: i32,
    last_failure_reason: Option<String>,
    runtime_estimate_ms: Option<i64>,
}

impl TryFrom<TaskRow> for Task {
    type Error = StoreError;

    fn try_from(row: TaskRow) -> Result<Self, Self::Error> {
        let status = match row.status.as_str() {
            "QUEUED" => TaskStatus::Queued,
            "RUNNING" => TaskStatus::Running,
            "COMPLETED" => TaskStatus::Completed,
            "CANCELED" => TaskStatus::Canceled,
            "FAILED" => TaskStatus::Failed,
            _ => return Err(StoreError::Invariant),
        };
        let task = Task {
            id: row.id.into(),
            name: row.name,
            gpu_count: row
                .gpu_count
                .try_into()
                .map_err(|_| StoreError::Invariant)?,
            priority: row.priority,
            accelerator: AcceleratorRequest {
                resource_name: row.resource_name,
                model: row.accelerator_model,
                min_memory_mib: row
                    .min_memory_mib
                    .map(u32::try_from)
                    .transpose()
                    .map_err(|_| StoreError::Invariant)?,
                required_labels: serde_json::from_value(row.required_labels)
                    .map_err(|_| StoreError::Invariant)?,
            },
            queue_seq: row.queue_seq,
            status,
            assigned_node_id: row
                .assigned_node_id
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(|_| StoreError::Invariant)?,
            retry_on_node_failure: row.retry_on_node_failure,
            attempt_count: row
                .attempt_count
                .try_into()
                .map_err(|_| StoreError::Invariant)?,
            failure_reason: match row.last_failure_reason.as_deref() {
                None => None,
                Some("NODE_UNAVAILABLE") => Some(FailureReason::NodeUnavailable),
                _ => return Err(StoreError::Invariant),
            },
            runtime_estimate_ms: row
                .runtime_estimate_ms
                .map(u64::try_from)
                .transpose()
                .map_err(|_| StoreError::Invariant)?,
        };
        task.validate_assignment()
            .map_err(|_| StoreError::Invariant)?;
        Ok(task)
    }
}

async fn read_task(connection: &mut PgConnection, id: TaskId) -> Result<Task, StoreError> {
    sqlx::query_as::<_, TaskRow>(
        "SELECT id, name, gpu_count, priority, resource_name, accelerator_model, min_memory_mib, required_labels, queue_seq, status, assigned_node_id, retry_on_node_failure, attempt_count, last_failure_reason, runtime_estimate_ms FROM tasks WHERE id = $1",
    )
    .bind(id.as_uuid())
    .fetch_optional(connection)
    .await
    .map_err(database_error)?
    .ok_or(StoreError::NotFound)?
    .try_into()
}

async fn lock_task(connection: &mut PgConnection, id: TaskId) -> Result<Task, StoreError> {
    sqlx::query_as::<_, TaskRow>(
        "SELECT id, name, gpu_count, priority, resource_name, accelerator_model, min_memory_mib, required_labels, queue_seq, status, assigned_node_id, retry_on_node_failure, attempt_count, last_failure_reason, runtime_estimate_ms FROM tasks WHERE id = $1 FOR UPDATE",
    )
    .bind(id.as_uuid())
    .fetch_optional(&mut *connection)
    .await
    .map_err(database_error)?
    .ok_or(StoreError::NotFound)?
    .try_into()
}

async fn schedule_pending(
    connection: &mut PgConnection,
    settings: SchedulerSettings,
) -> Result<(), StoreError> {
    if settings.concurrency != Concurrency::Global {
        return schedule_pending_fine_grained(connection, settings).await;
    }
    let queue = pending_tasks(connection, settings.policy).await?;
    let capacities = available_capacities(connection).await?;

    for placement in settings
        .policy
        .plan_queue_with_accelerators(&queue, &capacities)
    {
        let gpu_count = queue
            .iter()
            .find(|task| task.id == placement.task_id)
            .ok_or(StoreError::Invariant)?
            .gpu_count;
        if !place_task(connection, placement, gpu_count, settings).await? {
            return Err(StoreError::Invariant);
        }
    }
    Ok(())
}

async fn schedule_pending_fine_grained(
    connection: &mut PgConnection,
    settings: SchedulerSettings,
) -> Result<(), StoreError> {
    let queue = pending_tasks(connection, settings.policy).await?;
    let mut capacities = available_capacities(connection).await?;
    let mut reserved_pools = Vec::<(NodeId, String, String)>::new();
    for task in &queue {
        if !try_lock_queued_task(connection, task.id).await? {
            // A peer is already deciding this task. Skip the row instead of
            // waiting while holding a node or slot lock.
            continue;
        }
        let mut placed = false;
        let request = request_for_task(task);
        let unreserved = without_reserved_pools(&capacities, &reserved_pools);
        for candidate in
            settings
                .policy
                .candidates_for_request(&unreserved, task.gpu_count, &request)
        {
            let placement = AcceleratorPlacement {
                task_id: task.id,
                node_id: candidate.node_id,
                resource_name: candidate.resource_name,
                model: candidate.model,
            };
            if place_task(connection, placement, task.gpu_count, settings).await? {
                placed = true;
                capacities = available_capacities(connection).await?;
                break;
            }
        }
        if !placed && settings.policy.queue == QueuePolicy::StrictFifo {
            break;
        }
        if !placed && task.waited_ms >= settings.policy.max_backfill_wait_ms {
            let potential = unreserved.iter().map(full_capacity).collect::<Vec<_>>();
            if let Some(node_id) = settings
                .policy
                .candidates_for_request(&potential, task.gpu_count, &request)
                .into_iter()
                .next()
            {
                reserved_pools.push((node_id.node_id, node_id.resource_name, node_id.model));
            }
        }
    }
    Ok(())
}

async fn try_lock_queued_task(
    connection: &mut PgConnection,
    task_id: TaskId,
) -> Result<bool, StoreError> {
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM tasks WHERE id = $1 AND status = 'QUEUED' FOR UPDATE SKIP LOCKED",
    )
    .bind(task_id.as_uuid())
    .fetch_optional(&mut *connection)
    .await
    .map_err(database_error)?;
    Ok(locked.is_some())
}

fn request_for_task(task: &QueuedTask) -> AcceleratorRequest {
    AcceleratorRequest {
        resource_name: task.resource_name.clone(),
        model: task.model.clone(),
        min_memory_mib: task.min_memory_mib,
        required_labels: task.required_labels.clone(),
    }
}

fn without_reserved_pools(
    nodes: &[NodeCapacity],
    reserved: &[(NodeId, String, String)],
) -> Vec<NodeCapacity> {
    nodes
        .iter()
        .cloned()
        .map(|mut node| {
            node.accelerators.retain(|pool| {
                !reserved.iter().any(|(node_id, resource_name, model)| {
                    node.id == *node_id
                        && pool.resource_name == *resource_name
                        && pool.model == *model
                })
            });
            node
        })
        .collect()
}

fn full_capacity(node: &NodeCapacity) -> NodeCapacity {
    let mut full = node.clone();
    full.allocated = 0;
    full.free = full.total;
    for pool in &mut full.accelerators {
        pool.allocated = 0;
        pool.free = pool.total;
    }
    full
}

#[derive(FromRow)]
struct PendingTaskRow {
    id: Uuid,
    gpu_count: i16,
    queue_seq: i64,
    priority: i16,
    waited_ms: i64,
    resource_name: Option<String>,
    model: Option<String>,
    min_memory_mib: Option<i32>,
    required_labels: serde_json::Value,
    runtime_estimate_ms: Option<i64>,
    transient_contention: bool,
}

async fn pending_tasks(
    connection: &mut PgConnection,
    policy: SchedulingPolicy,
) -> Result<Vec<QueuedTask>, StoreError> {
    let rows = sqlx::query_as::<_, PendingTaskRow>(
        "SELECT id, gpu_count, queue_seq, priority,
                GREATEST(0, floor(extract(epoch FROM (statement_timestamp() - queued_at)) * 1000))::BIGINT AS waited_ms,
                resource_name, accelerator_model AS model, min_memory_mib, required_labels,
                runtime_estimate_ms, transient_contention
         FROM tasks WHERE status = 'QUEUED'",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?;
    let mut queue = rows
        .into_iter()
        .map(|row| {
            Ok(QueuedTask {
                id: row.id.into(),
                gpu_count: row
                    .gpu_count
                    .try_into()
                    .map_err(|_| StoreError::Invariant)?,
                queue_seq: row.queue_seq,
                priority: row.priority,
                waited_ms: row
                    .waited_ms
                    .try_into()
                    .map_err(|_| StoreError::Invariant)?,
                resource_name: row.resource_name,
                model: row.model,
                min_memory_mib: row
                    .min_memory_mib
                    .map(u32::try_from)
                    .transpose()
                    .map_err(|_| StoreError::Invariant)?,
                required_labels: serde_json::from_value(row.required_labels)
                    .map_err(|_| StoreError::Invariant)?,
                runtime_estimate_ms: row
                    .runtime_estimate_ms
                    .map(u64::try_from)
                    .transpose()
                    .map_err(|_| StoreError::Invariant)?,
                transient_contention: row.transient_contention,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    policy
        .queue
        .sort(&mut queue, policy.priority_aging_interval_ms);
    Ok(queue)
}

async fn available_capacities(
    connection: &mut PgConnection,
) -> Result<Vec<NodeCapacity>, StoreError> {
    #[derive(FromRow)]
    struct Row {
        id: String,
        active: bool,
        capacity: i16,
        labels: Json<BTreeMap<String, String>>,
        resource_name: String,
        model: String,
        memory_mib: Option<i32>,
        total: i64,
        free: i64,
        location_label: Option<String>,
        location_region: Option<String>,
        location_zone: Option<String>,
        latitude_microdegrees: Option<i32>,
        longitude_microdegrees: Option<i32>,
    }
    let rows = sqlx::query_as::<_, Row>(
        "SELECT n.id, n.active, n.capacity, n.labels, g.resource_name, g.model, g.memory_mib,
                count(*)::BIGINT AS total,
                count(*) FILTER (WHERE g.task_id IS NULL)::BIGINT AS free,
                n.location_label, n.location_region, n.location_zone,
                n.latitude_microdegrees, n.longitude_microdegrees
         FROM nodes n
         JOIN simulated_gpus g ON g.node_id = n.id
         GROUP BY n.id, n.capacity, n.labels, g.resource_name, g.model, g.memory_mib,
                  n.active,
                  n.location_label, n.location_region, n.location_zone,
                  n.latitude_microdegrees, n.longitude_microdegrees
         ORDER BY n.id, g.resource_name, g.model, g.memory_mib",
    )
    .fetch_all(connection)
    .await
    .map_err(database_error)?;
    let mut nodes = Vec::<NodeCapacity>::new();
    let mut positions = HashMap::<String, usize>::new();
    let mut declared_capacities = HashMap::<String, u16>::new();
    for row in rows {
        let total = u16::try_from(row.total).map_err(|_| StoreError::Invariant)?;
        let free = u16::try_from(row.free).map_err(|_| StoreError::Invariant)?;
        let memory_mib = row
            .memory_mib
            .map(u32::try_from)
            .transpose()
            .map_err(|_| StoreError::Invariant)?;
        if free > total {
            return Err(StoreError::Invariant);
        }
        let position = if let Some(position) = positions.get(&row.id) {
            *position
        } else {
            let position = nodes.len();
            let id = row.id.parse().map_err(|_| StoreError::Invariant)?;
            let location = row.location_label.map(|label| NodeLocation {
                label,
                region: row.location_region,
                zone: row.location_zone,
                latitude_microdegrees: row.latitude_microdegrees,
                longitude_microdegrees: row.longitude_microdegrees,
            });
            nodes.push(NodeCapacity {
                id,
                available: row.active,
                total: 0,
                allocated: 0,
                free: 0,
                labels: row.labels.0,
                accelerators: Vec::new(),
                location,
            });
            positions.insert(row.id.clone(), position);
            declared_capacities.insert(
                row.id.clone(),
                row.capacity.try_into().map_err(|_| StoreError::Invariant)?,
            );
            position
        };
        let node = &mut nodes[position];
        node.total = node.total.checked_add(total).ok_or(StoreError::Invariant)?;
        node.free = node.free.checked_add(free).ok_or(StoreError::Invariant)?;
        node.allocated = node.total - node.free;
        node.accelerators.push(AcceleratorCapacity {
            resource_name: row.resource_name,
            model: row.model,
            memory_mib,
            total,
            allocated: total - free,
            free,
        });
    }
    if nodes
        .iter()
        .any(|node| declared_capacities.get(node.id.as_str()).copied() != Some(node.total))
    {
        return Err(StoreError::Invariant);
    }
    Ok(nodes)
}

async fn place_task(
    connection: &mut PgConnection,
    placement: AcceleratorPlacement,
    gpu_count: u16,
    settings: SchedulerSettings,
) -> Result<bool, StoreError> {
    sqlx::query("SAVEPOINT gpu_placement")
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;

    if settings.concurrency == Concurrency::Node {
        let query = "SELECT id FROM nodes WHERE id = $1 AND active FOR UPDATE SKIP LOCKED";
        let node: Option<String> = sqlx::query_scalar(query)
            .bind(placement.node_id.as_str())
            .fetch_optional(&mut *connection)
            .await
            .map_err(database_error)?;
        if node.is_none() {
            rollback_savepoint(connection).await?;
            mark_transient_contention(connection, placement.task_id).await?;
            return Ok(false);
        }
    }

    // Only constant SQL fragments from the typed policy enter the query.
    let order = match settings.policy.gpu_order {
        GpuOrder::LowestFirst => "ASC",
        GpuOrder::HighestFirst => "DESC",
    };
    let lock = match settings.concurrency {
        Concurrency::Global => "FOR UPDATE",
        Concurrency::Node | Concurrency::Gpu => "FOR UPDATE SKIP LOCKED",
    };
    let query = format!(
        "SELECT gpu_index FROM simulated_gpus
         WHERE node_id = $1 AND resource_name = $2 AND model = $3 AND task_id IS NULL
         ORDER BY gpu_index {order} LIMIT $4 {lock}"
    );
    let gpu_indices: Vec<i16> = sqlx::query_scalar(&query)
        .bind(placement.node_id.as_str())
        .bind(&placement.resource_name)
        .bind(&placement.model)
        .bind(i64::from(gpu_count))
        .fetch_all(&mut *connection)
        .await
        .map_err(database_error)?;
    if gpu_indices.len() != usize::from(gpu_count) {
        rollback_savepoint(connection).await?;
        mark_transient_contention(connection, placement.task_id).await?;
        return Ok(false);
    }

    let result = sqlx::query(
        "UPDATE tasks SET status = 'RUNNING', assigned_node_id = $1, attempt_count = attempt_count + 1,
             run_started_at = statement_timestamp(), terminal_at = NULL,
             allocated_resource_name = $4, allocated_model = $5, transient_contention = FALSE,
             transient_contention_at = NULL,
             auto_complete_at = statement_timestamp() + $3::bigint * interval '1 millisecond'
         WHERE id = $2 AND status = 'QUEUED'",
    )
    .bind(placement.node_id.as_str())
    .bind(placement.task_id.as_uuid())
    .bind(settings.task_duration_ms.map(i64::from))
    .bind(&placement.resource_name)
    .bind(&placement.model)
    .execute(&mut *connection)
    .await
    .map_err(database_error)?;
    if result.rows_affected() != 1 {
        rollback_savepoint(connection).await?;
        return Ok(false);
    }

    for gpu_index in gpu_indices {
        let result = sqlx::query(
            "UPDATE simulated_gpus SET task_id = $5
             WHERE node_id = $1 AND resource_name = $2 AND model = $3 AND gpu_index = $4 AND task_id IS NULL",
        )
        .bind(placement.node_id.as_str())
        .bind(&placement.resource_name)
        .bind(&placement.model)
        .bind(gpu_index)
        .bind(placement.task_id.as_uuid())
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Invariant);
        }
    }
    sqlx::query("RELEASE SAVEPOINT gpu_placement")
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    Ok(true)
}

async fn rollback_savepoint(connection: &mut PgConnection) -> Result<(), StoreError> {
    sqlx::query("ROLLBACK TO SAVEPOINT gpu_placement")
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    sqlx::query("RELEASE SAVEPOINT gpu_placement")
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    Ok(())
}

async fn mark_transient_contention(
    connection: &mut PgConnection,
    task_id: TaskId,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE tasks SET transient_contention = TRUE, transient_contention_at = statement_timestamp() WHERE id = $1 AND status = 'QUEUED'")
        .bind(task_id.as_uuid())
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    Ok(())
}

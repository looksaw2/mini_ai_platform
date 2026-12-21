use async_trait::async_trait;
use platform_application::{
    StoreError,
    simulation::{EndResult, SimulationStore, Snapshot, SubmitResult},
};
use platform_domain::{
    cluster::{NodeCapacity, NodeId, NodeLocation, NodeSpec, node_capacities},
    task::{
        EndDecision, FinishAction, InputError, Task, TaskId, TaskStatus, ValidatedSubmit,
        decide_end,
    },
};
use platform_scheduler::queue::{Placement, QueuedTask, plan_queue};
use sqlx::{FromRow, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{commit_error, database_error, overview};

#[derive(Clone)]
pub struct PgStore {
    pub(super) pool: PgPool,
    strategy: crate::SchedulerConcurrencyStrategy,
}

impl PgStore {
    pub fn new(pool: PgPool) -> Self {
        Self::with_strategy(pool, crate::SchedulerConcurrencyStrategy::Global)
    }

    pub fn with_strategy(pool: PgPool, strategy: crate::SchedulerConcurrencyStrategy) -> Self {
        Self { pool, strategy }
    }

    async fn begin_write(&self) -> Result<Transaction<'_, Postgres>, StoreError> {
        self.begin_transaction(true).await
    }

    async fn begin_mutation(&self) -> Result<Transaction<'_, Postgres>, StoreError> {
        self.begin_transaction(self.strategy == crate::SchedulerConcurrencyStrategy::Global)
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
        let schedulable: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM tasks queued
                 WHERE queued.status = 'QUEUED' AND EXISTS (
                     SELECT 1 FROM nodes node
                     WHERE node.active AND (
                         SELECT count(*) FROM simulated_gpus gpu
                         WHERE gpu.node_id = node.id AND gpu.task_id IS NULL
                     ) >= queued.gpu_count
                 )
             )",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(database_error)?;
        if !schedulable {
            return Ok(());
        }
        let mut transaction = self.begin_mutation().await?;
        let result = schedule_pending(&mut transaction, self.strategy).await;
        finish_transaction(transaction, result).await
    }

    pub async fn bind_simulation(
        &self,
        cluster_id: &str,
        initial_nodes: Option<&std::collections::BTreeMap<String, u16>>,
        node_locations: Option<&std::collections::BTreeMap<String, NodeLocation>>,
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
        if initialize_gpu_slots {
            let nodes: Vec<(String, i16)> =
                sqlx::query_as("SELECT id, capacity FROM nodes ORDER BY id")
                    .fetch_all(&mut *transaction)
                    .await
                    .map_err(database_error)?;
            for (id, capacity) in nodes {
                resize_gpu_slots(&mut transaction, &id, Some(capacity)).await?;
            }
        }
        transaction.commit().await.map_err(commit_error)
    }
}

#[async_trait]
impl SimulationStore for PgStore {
    async fn snapshot(&self) -> Result<Snapshot, StoreError> {
        overview::snapshot(&self.pool).await
    }

    async fn submit(&self, request: ValidatedSubmit) -> Result<Task, StoreError> {
        let mut transaction = self.begin_mutation().await?;
        let result = insert_task(&mut transaction, request, self.strategy).await;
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
            let task = insert_task(&mut transaction, request, self.strategy).await?;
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
        let capacity = capacity
            .map(|value| {
                i16::try_from(value)
                    .ok()
                    .filter(|value| *value > 0)
                    .ok_or(StoreError::InvalidNodeCapacity)
            })
            .transpose()?;
        let mut transaction = self.begin_write().await?;
        let result = async {
            let allocated: i64 = sqlx::query_scalar(
                "SELECT coalesce(sum(gpu_count), 0) FROM tasks WHERE assigned_node_id = $1 AND status = 'RUNNING'",
            ).bind(id.as_str()).fetch_one(&mut *transaction).await.map_err(database_error)?;
            if allocated > i64::from(capacity.unwrap_or(0)) {
                return Err(StoreError::NodeInUse);
            }
            if let Some(capacity) = capacity {
                sqlx::query(
                    "INSERT INTO nodes (id, capacity, location_label, location_region, location_zone,
                                        latitude_microdegrees, longitude_microdegrees)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (id) DO UPDATE SET capacity = EXCLUDED.capacity, active = TRUE,
                         location_label = EXCLUDED.location_label, location_region = EXCLUDED.location_region,
                         location_zone = EXCLUDED.location_zone, latitude_microdegrees = EXCLUDED.latitude_microdegrees,
                         longitude_microdegrees = EXCLUDED.longitude_microdegrees",
                ).bind(id.as_str()).bind(capacity)
                 .bind(location.as_ref().map(|value| value.label.as_str()))
                 .bind(location.as_ref().and_then(|value| value.region.as_deref()))
                 .bind(location.as_ref().and_then(|value| value.zone.as_deref()))
                 .bind(location.as_ref().and_then(|value| value.latitude_microdegrees))
                 .bind(location.as_ref().and_then(|value| value.longitude_microdegrees))
                 .execute(&mut *transaction).await.map_err(database_error)?;
            } else if sqlx::query("UPDATE nodes SET active = FALSE WHERE id = $1")
                .bind(id.as_str()).execute(&mut *transaction).await.map_err(database_error)?.rows_affected() == 0
            {
                return Err(StoreError::NodeNotFound);
            }

            let largest = max_capacity(&mut transaction).await?;
            let would_strand: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE status = 'QUEUED' AND gpu_count > $1)",
            ).bind(largest).fetch_one(&mut *transaction).await.map_err(database_error)?;
            if would_strand {
                return Err(StoreError::QueueWouldStrand);
            }
            resize_gpu_slots(&mut transaction, id.as_str(), capacity).await?;
            schedule_pending(&mut transaction, self.strategy).await
        }.await;
        finish_transaction(transaction, result).await
    }

    async fn end(&self, id: TaskId, action: FinishAction) -> Result<EndResult, StoreError> {
        let mut transaction = self.begin_mutation().await?;
        let result = async {
            let mut task = lock_task(&mut transaction, id).await?;
            let decision = decide_end(task.status, action);
            if let EndDecision::Apply(next_status) = decision {
                let result =
                    sqlx::query("UPDATE tasks SET status = $1 WHERE id = $2 AND status = $3")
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
                schedule_pending(&mut transaction, self.strategy).await?;
            }
            Ok(EndResult { decision, task })
        }
        .await;
        finish_transaction(transaction, result).await
    }
}

async fn max_capacity(connection: &mut PgConnection) -> Result<i16, StoreError> {
    sqlx::query_scalar("SELECT coalesce(max(capacity), 0::smallint) FROM nodes WHERE active")
        .fetch_one(connection)
        .await
        .map_err(database_error)
}

async fn resize_gpu_slots(
    connection: &mut PgConnection,
    node_id: &str,
    capacity: Option<i16>,
) -> Result<(), StoreError> {
    let Some(capacity) = capacity else {
        return Ok(());
    };
    let allocated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM simulated_gpus WHERE node_id = $1 AND task_id IS NOT NULL",
    )
    .bind(node_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(database_error)?;
    if allocated > i64::from(capacity) {
        return Err(StoreError::NodeInUse);
    }
    sqlx::query("UPDATE simulated_gpus SET task_id = NULL WHERE node_id = $1")
        .bind(node_id)
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    sqlx::query("DELETE FROM simulated_gpus WHERE node_id = $1 AND gpu_index >= $2")
        .bind(node_id)
        .bind(capacity)
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    sqlx::query(
        "INSERT INTO simulated_gpus (node_id, gpu_index)
         SELECT $1, gpu_index::SMALLINT
         FROM generate_series(0, $2::INTEGER - 1) AS slot(gpu_index)
         ON CONFLICT (node_id, gpu_index) DO NOTHING",
    )
    .bind(node_id)
    .bind(capacity)
    .execute(&mut *connection)
    .await
    .map_err(database_error)?;
    sqlx::query(
        "WITH running AS (
             SELECT id, gpu_count,
                    COALESCE(
                        sum(gpu_count) OVER (
                            ORDER BY queue_seq ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING
                        ),
                        0
                    )::INTEGER AS first_gpu
             FROM tasks
             WHERE status = 'RUNNING' AND assigned_node_id = $1
         ), assigned AS (
             SELECT running.id, (running.first_gpu + slot.gpu_offset)::SMALLINT AS gpu_index
             FROM running
             CROSS JOIN LATERAL generate_series(0, running.gpu_count::INTEGER - 1) AS slot(gpu_offset)
         )
         UPDATE simulated_gpus AS gpu SET task_id = assigned.id
         FROM assigned
         WHERE gpu.node_id = $1 AND gpu.gpu_index = assigned.gpu_index",
    )
    .bind(node_id)
    .execute(&mut *connection)
    .await
    .map_err(database_error)?;
    Ok(())
}

async fn insert_task(
    connection: &mut PgConnection,
    request: ValidatedSubmit,
    strategy: crate::SchedulerConcurrencyStrategy,
) -> Result<Task, StoreError> {
    if request.gpu_count > max_capacity(connection).await? as u16 {
        return Err(StoreError::InvalidSubmission(
            InputError::GpuRequestExceedsNode,
        ));
    }
    let id = TaskId::new();
    sqlx::query("INSERT INTO tasks (id, name, gpu_count, status) VALUES ($1, $2, $3, 'QUEUED')")
        .bind(id.as_uuid())
        .bind(request.name)
        .bind(i16::try_from(request.gpu_count).map_err(|_| StoreError::Invariant)?)
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;
    schedule_pending(connection, strategy).await?;
    read_task(connection, id).await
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
    }
}

#[derive(FromRow, serde::Deserialize)]
pub(super) struct TaskRow {
    id: Uuid,
    name: String,
    gpu_count: i16,
    queue_seq: i64,
    status: String,
    assigned_node_id: Option<String>,
}

impl TryFrom<TaskRow> for Task {
    type Error = StoreError;

    fn try_from(row: TaskRow) -> Result<Self, Self::Error> {
        let status = match row.status.as_str() {
            "QUEUED" => TaskStatus::Queued,
            "RUNNING" => TaskStatus::Running,
            "COMPLETED" => TaskStatus::Completed,
            "CANCELED" => TaskStatus::Canceled,
            _ => return Err(StoreError::Invariant),
        };
        let task = Task {
            id: row.id.into(),
            name: row.name,
            gpu_count: row
                .gpu_count
                .try_into()
                .map_err(|_| StoreError::Invariant)?,
            queue_seq: row.queue_seq,
            status,
            assigned_node_id: row
                .assigned_node_id
                .as_deref()
                .map(str::parse)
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
        "SELECT id, name, gpu_count, queue_seq, status, assigned_node_id FROM tasks WHERE id = $1",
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
        "SELECT id, name, gpu_count, queue_seq, status, assigned_node_id FROM tasks WHERE id = $1 FOR UPDATE",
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
    strategy: crate::SchedulerConcurrencyStrategy,
) -> Result<(), StoreError> {
    match strategy {
        crate::SchedulerConcurrencyStrategy::Global => schedule_pending_global(connection).await,
        crate::SchedulerConcurrencyStrategy::Node => {
            schedule_pending_fine_grained(connection, true).await
        }
        crate::SchedulerConcurrencyStrategy::Gpu => {
            schedule_pending_fine_grained(connection, false).await
        }
    }
}

async fn schedule_pending_global(connection: &mut PgConnection) -> Result<(), StoreError> {
    let nodes = sqlx::query_as::<_, (String, i16)>("SELECT id, capacity FROM nodes WHERE active")
        .fetch_all(&mut *connection)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|(id, capacity)| {
            Ok(NodeSpec {
                id: id.parse().map_err(|_| StoreError::Invariant)?,
                capacity: capacity.try_into().map_err(|_| StoreError::Invariant)?,
                location: None,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let tasks = sqlx::query_as::<_, TaskRow>(
        "SELECT id, name, gpu_count, queue_seq, status, assigned_node_id
         FROM tasks WHERE status IN ('QUEUED', 'RUNNING')",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?
    .into_iter()
    .map(Task::try_from)
    .collect::<Result<Vec<_>, _>>()?;
    let queue = tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Queued)
        .map(|task| QueuedTask {
            id: task.id,
            queue_seq: task.queue_seq,
            gpu_count: task.gpu_count,
        })
        .collect::<Vec<_>>();
    let capacities = node_capacities(&nodes, &tasks).map_err(|_| StoreError::Invariant)?;

    for placement in plan_queue(&queue, &capacities) {
        let gpu_count = queue
            .iter()
            .find(|task| task.id == placement.task_id)
            .ok_or(StoreError::Invariant)?
            .gpu_count;
        if !place_task(connection, placement, gpu_count, false, false).await? {
            return Err(StoreError::Invariant);
        }
    }
    Ok(())
}

#[derive(FromRow)]
struct QueueRow {
    id: Uuid,
    gpu_count: i16,
}

async fn schedule_pending_fine_grained(
    connection: &mut PgConnection,
    lock_node: bool,
) -> Result<(), StoreError> {
    let queue: Vec<QueueRow> = sqlx::query_as(
        "SELECT id, gpu_count FROM tasks WHERE status = 'QUEUED' ORDER BY queue_seq",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?;
    for task in queue {
        let gpu_count = task
            .gpu_count
            .try_into()
            .map_err(|_| StoreError::Invariant)?;
        let capacities = available_capacities(connection).await?;
        let candidates = best_fit_candidates(&capacities, gpu_count);
        for node_id in &candidates {
            if place_task(
                connection,
                Placement {
                    task_id: task.id.into(),
                    node_id: node_id.clone(),
                },
                gpu_count,
                lock_node,
                true,
            )
            .await?
            {
                break;
            }
        }
    }
    Ok(())
}

async fn available_capacities(
    connection: &mut PgConnection,
) -> Result<Vec<NodeCapacity>, StoreError> {
    let rows: Vec<(String, i16, i64)> = sqlx::query_as(
        "SELECT n.id, n.capacity,
                count(g.gpu_index) FILTER (WHERE g.task_id IS NULL)::BIGINT AS free
         FROM nodes n
         LEFT JOIN simulated_gpus g ON g.node_id = n.id
         WHERE n.active
         GROUP BY n.id, n.capacity",
    )
    .fetch_all(connection)
    .await
    .map_err(database_error)?;
    rows.into_iter()
        .map(|(id, total, free)| {
            let total = u16::try_from(total).map_err(|_| StoreError::Invariant)?;
            let free = u16::try_from(free).map_err(|_| StoreError::Invariant)?;
            if free > total {
                return Err(StoreError::Invariant);
            }
            Ok(NodeCapacity {
                id: id.parse().map_err(|_| StoreError::Invariant)?,
                total,
                allocated: total - free,
                free,
                location: None,
            })
        })
        .collect()
}

fn best_fit_candidates(nodes: &[NodeCapacity], gpu_count: u16) -> Vec<NodeId> {
    let mut candidates = nodes
        .iter()
        .filter(|node| node.free >= gpu_count)
        .collect::<Vec<_>>();
    candidates.sort_by_key(|node| (node.free - gpu_count, node.id.as_str()));
    candidates.into_iter().map(|node| node.id.clone()).collect()
}

async fn place_task(
    connection: &mut PgConnection,
    placement: Placement,
    gpu_count: u16,
    lock_node: bool,
    skip_locked: bool,
) -> Result<bool, StoreError> {
    sqlx::query("SAVEPOINT gpu_placement")
        .execute(&mut *connection)
        .await
        .map_err(database_error)?;

    if lock_node {
        let query = if skip_locked {
            "SELECT id FROM nodes WHERE id = $1 AND active FOR UPDATE SKIP LOCKED"
        } else {
            "SELECT id FROM nodes WHERE id = $1 AND active FOR UPDATE"
        };
        let node: Option<String> = sqlx::query_scalar(query)
            .bind(placement.node_id.as_str())
            .fetch_optional(&mut *connection)
            .await
            .map_err(database_error)?;
        if node.is_none() {
            rollback_savepoint(connection).await?;
            return Ok(false);
        }
    }

    let query = if skip_locked {
        "SELECT gpu_index FROM simulated_gpus
         WHERE node_id = $1 AND task_id IS NULL
         ORDER BY gpu_index LIMIT $2 FOR UPDATE SKIP LOCKED"
    } else {
        "SELECT gpu_index FROM simulated_gpus
         WHERE node_id = $1 AND task_id IS NULL
         ORDER BY gpu_index LIMIT $2 FOR UPDATE"
    };
    let gpu_indices: Vec<i16> = sqlx::query_scalar(query)
        .bind(placement.node_id.as_str())
        .bind(i64::from(gpu_count))
        .fetch_all(&mut *connection)
        .await
        .map_err(database_error)?;
    if gpu_indices.len() != usize::from(gpu_count) {
        rollback_savepoint(connection).await?;
        return Ok(false);
    }

    let result = sqlx::query(
        "UPDATE tasks SET status = 'RUNNING', assigned_node_id = $1
         WHERE id = $2 AND status = 'QUEUED'",
    )
    .bind(placement.node_id.as_str())
    .bind(placement.task_id.as_uuid())
    .execute(&mut *connection)
    .await
    .map_err(database_error)?;
    if result.rows_affected() != 1 {
        rollback_savepoint(connection).await?;
        return Ok(false);
    }

    for gpu_index in gpu_indices {
        let result = sqlx::query(
            "UPDATE simulated_gpus SET task_id = $3
             WHERE node_id = $1 AND gpu_index = $2 AND task_id IS NULL",
        )
        .bind(placement.node_id.as_str())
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

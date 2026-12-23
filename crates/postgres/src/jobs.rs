use async_trait::async_trait;
use platform_application::{
    StoreError,
    jobs::{
        JobListItem, JobListPage, JobRecord, JobStatus, JobStore, JobTaskAttempt, JobTaskDetail,
        JobTaskTransition, JobUpdate, LiveJob, LockedJob, OutboxAction, OutboxItem, OutboxOutcome,
        OutboxSettings, WorkloadKind, WorkloadSpec, job_view,
    },
    metrics::ClusterMetrics,
    task_queries::{TaskCursorValue, TaskListQuery, TaskSortField, TaskSortOrder},
};
use sqlx::{PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use crate::{commit_error, database_error};

pub struct PgJobs {
    pool: PgPool,
}

impl PgJobs {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    name: String,
    gpu_count: i16,
    workload_kind: String,
    manifest_yaml: Option<String>,
    job_uid: Option<String>,
    canceled: bool,
    cancel_requested: bool,
    job_generation: Option<i64>,
    observed_status: String,
    last_error: Option<String>,
    outbox_dead: bool,
    created_at_ms: i64,
    created_at_micros: i64,
    current_node: Option<String>,
    resource_name: Option<String>,
    model: Option<String>,
    priority_value: i32,
    priority_class_name: Option<String>,
    attempt_count: i16,
}

impl JobRow {
    fn record(self) -> Result<JobRecord, StoreError> {
        let kind = match self.workload_kind.as_str() {
            "job" => WorkloadKind::Job,
            "deployment" => WorkloadKind::Deployment,
            _ => return Err(StoreError::Invariant),
        };
        Ok(JobRecord {
            id: self.id,
            name: self.name,
            gpu_count: self
                .gpu_count
                .try_into()
                .map_err(|_| StoreError::Invariant)?,
            kind,
            manifest_yaml: self.manifest_yaml,
            job_uid: self.job_uid,
            canceled: self.canceled,
            cancel_requested: self.cancel_requested,
            job_generation: self.job_generation,
            observed_status: self.observed_status,
            last_error: self.last_error,
            outbox_dead: self.outbox_dead,
            created_at_ms: self.created_at_ms,
            current_node: self.current_node,
            resource_name: self.resource_name,
            model: self.model,
            priority: self.priority_value,
            priority_class_name: self.priority_class_name,
            attempt_count: self
                .attempt_count
                .try_into()
                .map_err(|_| StoreError::Invariant)?,
        })
    }
}

struct PgJobLock {
    tx: Transaction<'static, Postgres>,
    record: JobRecord,
    new: bool,
}

#[async_trait]
impl LockedJob for PgJobLock {
    fn record(&self) -> &JobRecord {
        &self.record
    }

    fn newly_inserted(&self) -> bool {
        self.new
    }

    async fn commit(mut self: Box<Self>, update: JobUpdate) -> Result<(), StoreError> {
        match update {
            JobUpdate::Unchanged => {}
            JobUpdate::EnqueueCreate => {
                sqlx::query(
                    "INSERT INTO kubernetes_outbox (id, cluster_id, job_id, action)
                     SELECT $1, cluster_id, id, 'create' FROM cluster_jobs
                     WHERE id = $2 AND job_uid IS NULL AND NOT canceled
                     ON CONFLICT (job_id, action) DO NOTHING",
                )
                .bind(Uuid::new_v4())
                .bind(self.record.id)
                .execute(&mut *self.tx)
                .await
                .map_err(database_error)?;
            }
            JobUpdate::EnqueueCancel => {
                sqlx::query("UPDATE cluster_jobs SET cancel_requested = TRUE WHERE id = $1 AND NOT canceled")
                    .bind(self.record.id)
                    .execute(&mut *self.tx)
                    .await
                    .map_err(database_error)?;
                sqlx::query(
                    "INSERT INTO kubernetes_outbox (id, cluster_id, job_id, action)
                     SELECT $1, cluster_id, id, 'cancel' FROM cluster_jobs
                     WHERE id = $2 AND NOT canceled
                     ON CONFLICT (job_id, action) DO NOTHING",
                )
                .bind(Uuid::new_v4())
                .bind(self.record.id)
                .execute(&mut *self.tx)
                .await
                .map_err(database_error)?;
            }
        }
        self.tx.commit().await.map_err(commit_error)
    }
}

#[async_trait]
impl JobStore for PgJobs {
    async fn metrics(&self, cluster: &str) -> Result<ClusterMetrics, StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        let (queued, running): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE observed_status IN ('QUEUED', 'UNCONFIRMED')),
                    count(*) FILTER (WHERE observed_status = 'RUNNING')
             FROM cluster_jobs WHERE cluster_id = $1 AND NOT canceled",
        )
        .bind(cluster)
        .fetch_one(&mut *tx)
        .await
        .map_err(database_error)?;
        let mut snapshot = ClusterMetrics::empty(cluster);
        snapshot.queued_tasks = u64::try_from(queued).map_err(|_| StoreError::Invariant)?;
        snapshot.running_tasks = u64::try_from(running).map_err(|_| StoreError::Invariant)?;
        let (backlog, oldest_age): (i64, Option<f64>) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE state IN ('pending', 'processing')),
                    extract(epoch FROM now() - min(created_at) FILTER (WHERE state IN ('pending', 'processing')))::double precision
             FROM kubernetes_outbox WHERE cluster_id = $1",
        )
        .bind(cluster)
        .fetch_one(&mut *tx)
        .await
        .map_err(database_error)?;
        snapshot.reconciliation_backlog =
            u64::try_from(backlog).map_err(|_| StoreError::Invariant)?;
        snapshot.reconciliation_oldest_age_seconds = oldest_age
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|value| value.floor() as u64)
            .unwrap_or(0);
        tx.commit().await.map_err(commit_error)?;
        Ok(snapshot)
    }

    async fn list(&self, cluster: &str, owner: &str) -> Result<Vec<JobRecord>, StoreError> {
        let rows: Vec<JobRow> = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled,
                    cancel_requested, job_generation, observed_status, last_error, outbox_dead,
                    (extract(epoch from created_at) * 1000)::bigint AS created_at_ms,
                    (extract(epoch from created_at) * 1000000)::bigint AS created_at_micros,
                    current_node, resource_name, model, priority_value, priority_class_name, attempt_count
             FROM cluster_jobs
             WHERE cluster_id = $1 AND owner = $2 ORDER BY created_at, id",
        )
        .bind(cluster)
        .bind(owner)
        .fetch_all(&self.pool)
        .await
        .map_err(database_error)?;
        rows.into_iter().map(JobRow::record).collect()
    }

    async fn list_tasks(
        &self,
        cluster: &str,
        owner: &str,
        query: TaskListQuery,
    ) -> Result<JobListPage, StoreError> {
        let cursor = query
            .decode_cursor()
            .map_err(|_| StoreError::InvalidTaskQuery)?;
        let status_expr = "CASE WHEN canceled THEN 'CANCELED' WHEN cancel_requested THEN 'CANCELING' ELSE observed_status END";
        let sort_expr = match query.sort {
            TaskSortField::CreatedAt => "created_at",
            TaskSortField::Priority => "priority_value",
            TaskSortField::GpuCount => "gpu_count",
            TaskSortField::Status => status_expr,
            TaskSortField::Name => "name",
        };
        let direction = match query.order {
            TaskSortOrder::Asc => "ASC",
            TaskSortOrder::Desc => "DESC",
        };
        let comparison = query.order.comparison();
        let mut builder = QueryBuilder::<Postgres>::new(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled,
                    cancel_requested, job_generation, observed_status, last_error, outbox_dead,
                    (extract(epoch from created_at) * 1000)::bigint AS created_at_ms,
                    (extract(epoch from created_at) * 1000000)::bigint AS created_at_micros,
                    current_node, resource_name, model, priority_value, priority_class_name, attempt_count
             FROM cluster_jobs WHERE cluster_id = ",
        );
        builder
            .push_bind(cluster)
            .push(" AND owner = ")
            .push_bind(owner);
        if let Some(status) = query.status.as_deref() {
            builder
                .push(" AND ")
                .push(status_expr)
                .push(" = ")
                .push_bind(status);
        }
        if let Some(name) = query.name.as_deref() {
            builder
                .push(" AND POSITION(lower(")
                .push_bind(name)
                .push("::text) IN lower(name)) > 0");
        }
        if let Some(node) = query.node_id.as_deref() {
            builder
                .push(" AND current_node IS NOT NULL AND string_to_array(current_node, ',') @> ARRAY[")
                .push_bind(node)
                .push("]::text[]");
        }
        if let Some(resource) = query.resource_name.as_deref() {
            builder.push(" AND resource_name = ").push_bind(resource);
        }
        if let Some(model) = query.model.as_deref() {
            builder.push(" AND model = ").push_bind(model);
        }
        if let Some(after) = query.created_after_ms {
            builder
                .push(" AND created_at >= to_timestamp(")
                .push_bind(after as f64 / 1000.0)
                .push(")");
        }
        if let Some(before) = query.created_before_ms {
            builder
                .push(" AND created_at <= to_timestamp(")
                .push_bind(before as f64 / 1000.0)
                .push(")");
        }
        if let Some(cursor) = cursor.as_ref() {
            builder
                .push(" AND (")
                .push(sort_expr)
                .push(", id) ")
                .push(comparison)
                .push(" (");
            match (&query.sort, &cursor.value) {
                (TaskSortField::CreatedAt, TaskCursorValue::TimestampMicros(value)) => {
                    builder
                        .push("to_timestamp(")
                        .push_bind(*value as f64 / 1_000_000.0)
                        .push("), ")
                        .push_bind(cursor.id);
                }
                (TaskSortField::Priority, TaskCursorValue::Integer(value)) => {
                    builder
                        .push_bind(i32::try_from(*value).map_err(|_| StoreError::InvalidTaskQuery)?)
                        .push(", ")
                        .push_bind(cursor.id);
                }
                (TaskSortField::GpuCount, TaskCursorValue::Integer(value)) => {
                    builder
                        .push_bind(i16::try_from(*value).map_err(|_| StoreError::InvalidTaskQuery)?)
                        .push(", ")
                        .push_bind(cursor.id);
                }
                (TaskSortField::Status | TaskSortField::Name, TaskCursorValue::Text(value)) => {
                    builder.push_bind(value).push(", ").push_bind(cursor.id);
                }
                _ => return Err(StoreError::InvalidTaskQuery),
            }
            builder.push(")");
        }
        builder
            .push(" ORDER BY ")
            .push(sort_expr)
            .push(" ")
            .push(direction)
            .push(", id ")
            .push(direction);
        let fetch_limit = i64::from(query.limit) + 1;
        builder.push(" LIMIT ").push_bind(fetch_limit);
        let mut rows = builder
            .build_query_as::<JobRow>()
            .fetch_all(&self.pool)
            .await
            .map_err(database_error)?;
        let has_more = rows.len() > usize::from(query.limit);
        rows.truncate(usize::from(query.limit));
        let mut items = Vec::with_capacity(rows.len());
        let mut last_id = None;
        for row in rows {
            let cursor_value = match query.sort {
                TaskSortField::CreatedAt => TaskCursorValue::TimestampMicros(row.created_at_micros),
                TaskSortField::Priority => TaskCursorValue::Integer(i64::from(row.priority_value)),
                TaskSortField::GpuCount => TaskCursorValue::Integer(i64::from(row.gpu_count)),
                TaskSortField::Status => TaskCursorValue::Text(
                    effective_status(row.canceled, row.cancel_requested, &row.observed_status)
                        .to_owned(),
                ),
                TaskSortField::Name => TaskCursorValue::Text(row.name.clone()),
            };
            let id = row.id;
            let record = row.record()?;
            items.push(JobListItem {
                task: job_view(record, None),
                cursor_value,
            });
            last_id = Some(id);
        }
        let next_cursor = if has_more {
            let last = items.last().ok_or(StoreError::Invariant)?;
            Some(query.encode_cursor(
                last.cursor_value.clone(),
                last_id.ok_or(StoreError::Invariant)?,
            ))
        } else {
            None
        };
        Ok(JobListPage { items, next_cursor })
    }

    async fn task_detail(
        &self,
        cluster: &str,
        owner: &str,
        id: Uuid,
    ) -> Result<JobTaskDetail, StoreError> {
        let row: Option<JobRow> = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled,
                    cancel_requested, job_generation, observed_status, last_error, outbox_dead,
                    (extract(epoch from created_at) * 1000)::bigint AS created_at_ms,
                    (extract(epoch from created_at) * 1000000)::bigint AS created_at_micros,
                    current_node, resource_name, model, priority_value, priority_class_name, attempt_count
             FROM cluster_jobs WHERE id = $1 AND cluster_id = $2 AND owner = $3",
        ).bind(id).bind(cluster).bind(owner).fetch_optional(&self.pool).await.map_err(database_error)?;
        let record = row.ok_or(StoreError::NotFound)?.record()?;
        let transitions: Vec<JobTransitionRow> = sqlx::query_as(
            "SELECT from_status, to_status, (extract(epoch from changed_at) * 1000)::bigint AS changed_at_ms,
                    node_id, attempt, job_uid, job_generation
             FROM cluster_job_transitions WHERE job_id = $1 ORDER BY sequence",
        ).bind(id).fetch_all(&self.pool).await.map_err(database_error)?;
        let transitions = transitions
            .into_iter()
            .map(|transition| -> Result<_, StoreError> {
                Ok(JobTaskTransition {
                    from_status: transition
                        .from_status
                        .as_deref()
                        .map(parse_job_status)
                        .transpose()?,
                    to_status: parse_job_status(&transition.to_status)?,
                    changed_at_ms: transition.changed_at_ms,
                    node_id: transition.node_id,
                    attempt: transition
                        .attempt
                        .try_into()
                        .map_err(|_| StoreError::Invariant)?,
                    job_uid: transition.job_uid,
                    job_generation: transition.job_generation,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        let mut attempts = Vec::new();
        for (index, transition) in transitions.iter().enumerate() {
            if transition.to_status != JobStatus::Running
                || attempts
                    .last()
                    .is_some_and(|last: &JobTaskAttempt| last.attempt == transition.attempt)
            {
                continue;
            }
            let end = transitions
                .iter()
                .skip(index + 1)
                .find(|next| next.to_status != JobStatus::Running);
            attempts.push(JobTaskAttempt {
                attempt: transition.attempt,
                node_id: transition.node_id.clone(),
                started_at_ms: transition.changed_at_ms,
                ended_at_ms: end.map(|next| next.changed_at_ms),
                status: end.map_or(JobStatus::Running, |next| next.to_status),
            });
        }
        Ok(JobTaskDetail {
            task: job_view(record, None),
            attempts,
            transitions,
        })
    }

    async fn reserve(
        &self,
        cluster: &str,
        owner: &str,
        request_id: Uuid,
        request: &WorkloadSpec,
    ) -> Result<Box<dyn LockedJob>, StoreError> {
        // Persist the stable ID before talking to Kubernetes so retries can recover it.
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let inserted = sqlx::query(
            "INSERT INTO cluster_jobs (id, cluster_id, owner, request_id, name, gpu_count, workload_kind, manifest_yaml,
                 resource_name, model, priority_value, priority_class_name)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT (cluster_id, owner, request_id) DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(cluster)
        .bind(owner)
        .bind(request_id)
        .bind(&request.name)
        .bind(i16::try_from(request.gpu_count).map_err(|_| StoreError::Invariant)?)
        .bind(request.kind.as_str())
        .bind(&request.manifest_yaml)
        .bind(&request.resource_name)
        .bind(&request.model)
        .bind(request.priority)
        .bind(&request.priority_class_name)
        .execute(&mut *tx)
        .await.map_err(database_error)?;
        let row: JobRow = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled,
                    cancel_requested, job_generation, observed_status, last_error, outbox_dead,
                    (extract(epoch from created_at) * 1000)::bigint AS created_at_ms,
                    (extract(epoch from created_at) * 1000000)::bigint AS created_at_micros,
                    current_node, resource_name, model, priority_value, priority_class_name, attempt_count
             FROM cluster_jobs
             WHERE cluster_id = $1 AND owner = $2 AND request_id = $3 FOR UPDATE",
        )
        .bind(cluster)
        .bind(owner)
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(database_error)?;
        Ok(Box::new(PgJobLock {
            tx,
            record: row.record()?,
            new: inserted.rows_affected() > 0,
        }))
    }

    async fn lock(
        &self,
        cluster: &str,
        owner: &str,
        id: Uuid,
    ) -> Result<Option<Box<dyn LockedJob>>, StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let row: Option<JobRow> = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled,
                    cancel_requested, job_generation, observed_status, last_error, outbox_dead,
                    (extract(epoch from created_at) * 1000)::bigint AS created_at_ms,
                    (extract(epoch from created_at) * 1000000)::bigint AS created_at_micros,
                    current_node, resource_name, model, priority_value, priority_class_name, attempt_count
             FROM cluster_jobs
             WHERE id = $1 AND cluster_id = $2 AND owner = $3 FOR UPDATE",
        )
        .bind(id)
        .bind(cluster)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
        if let Some(row) = row {
            return Ok(Some(Box::new(PgJobLock {
                tx,
                record: row.record()?,
                new: false,
            })));
        }
        Ok(None)
    }

    async fn claim(
        &self,
        cluster: &str,
        settings: OutboxSettings,
    ) -> Result<Option<OutboxItem>, StoreError> {
        let lease_token = Uuid::new_v4();
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        sqlx::query(
            "WITH dead AS (
                 UPDATE kubernetes_outbox
                 SET state = 'dead', lease_token = NULL, lease_until = NULL,
                     last_error = COALESCE(last_error, 'worker lease expired after maximum attempts'),
                     updated_at = now()
                 WHERE cluster_id = $1 AND attempts >= $2 AND (
                     (state = 'pending' AND available_at <= now()) OR
                     (state = 'processing' AND lease_until <= now())
                 )
                 RETURNING job_id, last_error
             )
             UPDATE cluster_jobs AS job
             SET outbox_dead = TRUE, last_error = dead.last_error
             FROM dead WHERE job.id = dead.job_id",
        )
        .bind(cluster)
        .bind(i64::from(settings.max_attempts))
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        let row: Option<OutboxRow> = sqlx::query_as(
            "WITH candidate AS (
                 SELECT id FROM kubernetes_outbox
                 WHERE cluster_id = $1 AND (
                     (state = 'pending' AND available_at <= now() AND attempts < $2) OR
                     (state = 'processing' AND lease_until <= now() AND attempts < $2)
                 )
                   AND (action <> 'cancel' OR NOT EXISTS (
                       SELECT 1 FROM kubernetes_outbox AS create_intent
                       WHERE create_intent.job_id = kubernetes_outbox.job_id
                         AND create_intent.action = 'create'
                         AND create_intent.state IN ('pending', 'processing')
                   ))
                 ORDER BY created_at, id
                 FOR UPDATE SKIP LOCKED
                 LIMIT 1
             )
             UPDATE kubernetes_outbox AS outbox
             SET state = 'processing', attempts = outbox.attempts + 1,
                 lease_token = $3, lease_until = now() + ($4 * interval '1 millisecond'), updated_at = now()
             FROM candidate, cluster_jobs AS job
             WHERE outbox.id = candidate.id AND job.id = outbox.job_id
             RETURNING outbox.id, outbox.job_id, outbox.action, outbox.attempts,
                       job.name, job.gpu_count, job.workload_kind, job.manifest_yaml,
                       job.job_uid, job.canceled, job.cancel_requested,
                       job.job_generation, job.observed_status, job.last_error, job.outbox_dead,
                       (extract(epoch from job.created_at) * 1000)::bigint AS created_at_ms,
                       (extract(epoch from job.created_at) * 1000000)::bigint AS created_at_micros,
                       job.current_node, job.resource_name, job.model, job.priority_value,
                       job.priority_class_name, job.attempt_count",
        )
        .bind(cluster)
        .bind(i64::from(settings.max_attempts))
        .bind(lease_token)
        .bind(i64::from(settings.lease_ms))
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
        tx.commit().await.map_err(commit_error)?;
        row.map(|row| {
            let action = match row.action.as_str() {
                "create" => OutboxAction::Create,
                "cancel" => OutboxAction::Cancel,
                _ => return Err(StoreError::Invariant),
            };
            let record = JobRow {
                id: row.job_id,
                name: row.name,
                gpu_count: row.gpu_count,
                workload_kind: row.workload_kind,
                manifest_yaml: row.manifest_yaml,
                job_uid: row.job_uid,
                canceled: row.canceled,
                cancel_requested: row.cancel_requested,
                job_generation: row.job_generation,
                observed_status: row.observed_status,
                last_error: row.last_error,
                outbox_dead: row.outbox_dead,
                created_at_ms: row.created_at_ms,
                created_at_micros: row.created_at_micros,
                current_node: row.current_node,
                resource_name: row.resource_name,
                model: row.model,
                priority_value: row.priority_value,
                priority_class_name: row.priority_class_name,
                attempt_count: row.attempt_count,
            }
            .record()?;
            Ok(OutboxItem {
                id: row.id,
                lease_token,
                attempt: row.attempts.try_into().map_err(|_| StoreError::Invariant)?,
                action,
                record,
            })
        })
        .transpose()
    }

    async fn complete(&self, item: &OutboxItem, outcome: OutboxOutcome) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let owns_lease: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM kubernetes_outbox
             WHERE id = $1 AND state = 'processing' AND lease_token = $2 FOR UPDATE)",
        )
        .bind(item.id)
        .bind(item.lease_token)
        .fetch_one(&mut *tx)
        .await
        .map_err(database_error)?;
        if !owns_lease {
            tx.rollback().await.map_err(database_error)?;
            return Ok(());
        }
        match outcome {
            OutboxOutcome::Observed(job) => {
                sqlx::query(
                    "UPDATE cluster_jobs SET job_uid = $2, job_generation = $3,
                     observed_status = $4, current_node = $5, last_observed_at = now(), last_error = NULL,
                     outbox_dead = FALSE WHERE id = $1",
                )
                .bind(item.record.id)
                .bind(job.uid)
                .bind(job.generation)
                .bind(status_name(job.status))
                .bind(job.current_node)
                .execute(&mut *tx)
                .await
                .map_err(database_error)?;
            }
            OutboxOutcome::Canceled => {
                sqlx::query(
                    "UPDATE cluster_jobs SET canceled = TRUE, cancel_requested = FALSE,
                     observed_status = 'CANCELED', last_observed_at = now(), last_error = NULL,
                     outbox_dead = FALSE WHERE id = $1",
                )
                .bind(item.record.id)
                .execute(&mut *tx)
                .await
                .map_err(database_error)?;
            }
            OutboxOutcome::Skipped => {}
        }
        sqlx::query(
            "UPDATE kubernetes_outbox SET state = 'done', lease_token = NULL,
             lease_until = NULL, last_error = NULL, updated_at = now()
             WHERE id = $1 AND lease_token = $2",
        )
        .bind(item.id)
        .bind(item.lease_token)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        tx.commit().await.map_err(commit_error)
    }

    async fn retry(
        &self,
        item: &OutboxItem,
        error: &str,
        settings: OutboxSettings,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT attempts FROM kubernetes_outbox
             WHERE id = $1 AND state = 'processing' AND lease_token = $2 FOR UPDATE",
        )
        .bind(item.id)
        .bind(item.lease_token)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
        let Some((attempts,)) = row else {
            tx.rollback().await.map_err(database_error)?;
            return Ok(());
        };
        let dead = u32::try_from(attempts).is_ok_and(|attempts| attempts >= settings.max_attempts);
        sqlx::query(
            "UPDATE kubernetes_outbox SET state = CASE WHEN $3 THEN 'dead' ELSE 'pending' END,
             available_at = now() + LEAST($5::bigint, $4::bigint * power(2, LEAST(8, GREATEST(attempts - 1, 0)))) * interval '1 millisecond',
             lease_token = NULL, lease_until = NULL, last_error = $6, updated_at = now()
             WHERE id = $1 AND lease_token = $2",
        )
        .bind(item.id)
        .bind(item.lease_token)
        .bind(dead)
        .bind(i64::from(settings.retry_base_ms))
        .bind(i64::from(settings.retry_max_ms))
        .bind(error.chars().take(1024).collect::<String>())
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        sqlx::query("UPDATE cluster_jobs SET last_error = $2, outbox_dead = $3 WHERE id = $1")
            .bind(item.record.id)
            .bind(error.chars().take(1024).collect::<String>())
            .bind(dead)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        tx.commit().await.map_err(commit_error)
    }

    async fn replay_dead(&self, cluster: &str, owner: &str, id: Uuid) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let result = sqlx::query(
            "UPDATE kubernetes_outbox AS outbox SET state = 'pending', attempts = 0,
             available_at = now(), lease_token = NULL, lease_until = NULL,
             last_error = NULL, updated_at = now()
             FROM cluster_jobs AS job
             WHERE outbox.cluster_id = $1 AND outbox.job_id = $3 AND outbox.state = 'dead'
               AND job.id = outbox.job_id AND job.owner = $2",
        )
        .bind(cluster)
        .bind(owner)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        if result.rows_affected() > 0 {
            sqlx::query(
                "UPDATE cluster_jobs SET outbox_dead = FALSE, last_error = NULL WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        }
        tx.commit().await.map_err(commit_error)?;
        Ok(result.rows_affected() > 0)
    }

    async fn list_cluster(&self, cluster: &str) -> Result<Vec<JobRecord>, StoreError> {
        let rows: Vec<JobRow> = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled,
                    cancel_requested, job_generation, observed_status, last_error, outbox_dead,
                    (extract(epoch from created_at) * 1000)::bigint AS created_at_ms,
                    (extract(epoch from created_at) * 1000000)::bigint AS created_at_micros,
                    current_node, resource_name, model, priority_value, priority_class_name, attempt_count
             FROM cluster_jobs WHERE cluster_id = $1 ORDER BY created_at, id",
        )
        .bind(cluster)
        .fetch_all(&self.pool)
        .await
        .map_err(database_error)?;
        rows.into_iter().map(JobRow::record).collect()
    }

    async fn observe(
        &self,
        cluster: &str,
        record: &JobRecord,
        live: Option<LiveJob>,
    ) -> Result<(), StoreError> {
        let Some(expected_uid) = record.job_uid.as_deref() else {
            return Ok(());
        };
        match live {
            Some(job) if job.uid == expected_uid => {
                let status = if record.cancel_requested {
                    "CANCELING"
                } else {
                    status_name(job.status)
                };
                sqlx::query(
                    "UPDATE cluster_jobs SET
                       observed_status = CASE
                         WHEN observed_status IN ('COMPLETED', 'FAILED', 'CANCELED') THEN observed_status
                         WHEN observed_status IN ('RUNNING', 'CANCELING') AND $4 IN ('QUEUED', 'UNCONFIRMED') THEN observed_status
                         ELSE $4 END,
                       job_generation = GREATEST(COALESCE(job_generation, $5), $5),
                       current_node = $6, last_observed_at = now(), last_error = NULL
                     WHERE id = $1 AND cluster_id = $2 AND job_uid = $3 AND NOT canceled",
                )
                .bind(record.id)
                .bind(cluster)
                .bind(expected_uid)
                .bind(status)
                .bind(job.generation)
                .bind(job.current_node)
                .execute(&self.pool)
                .await
                .map_err(database_error)?;
            }
            Some(_) => {
                sqlx::query(
                    "UPDATE cluster_jobs SET
                       observed_status = CASE WHEN observed_status IN ('COMPLETED', 'FAILED', 'CANCELED')
                                              THEN observed_status ELSE 'UNKNOWN' END,
                       last_observed_at = now(), last_error = 'Kubernetes workload UID changed'
                     WHERE id = $1 AND cluster_id = $2 AND job_uid = $3 AND NOT canceled",
                )
                .bind(record.id)
                .bind(cluster)
                .bind(expected_uid)
                .execute(&self.pool)
                .await
                .map_err(database_error)?;
            }
            None => {
                sqlx::query(
                    "UPDATE cluster_jobs SET
                       observed_status = CASE WHEN observed_status IN ('COMPLETED', 'FAILED', 'CANCELED')
                                              THEN observed_status ELSE 'UNKNOWN' END,
                       last_observed_at = now(), last_error = 'Kubernetes workload was not found'
                     WHERE id = $1 AND cluster_id = $2 AND job_uid = $3 AND NOT canceled",
                )
                .bind(record.id)
                .bind(cluster)
                .bind(expected_uid)
                .execute(&self.pool)
                .await
                .map_err(database_error)?;
            }
        }
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct OutboxRow {
    id: Uuid,
    job_id: Uuid,
    action: String,
    attempts: i64,
    name: String,
    gpu_count: i16,
    workload_kind: String,
    manifest_yaml: Option<String>,
    job_uid: Option<String>,
    canceled: bool,
    cancel_requested: bool,
    job_generation: Option<i64>,
    last_error: Option<String>,
    outbox_dead: bool,
    observed_status: String,
    created_at_ms: i64,
    created_at_micros: i64,
    current_node: Option<String>,
    resource_name: Option<String>,
    model: Option<String>,
    priority_value: i32,
    priority_class_name: Option<String>,
    attempt_count: i16,
}

#[derive(sqlx::FromRow)]
struct JobTransitionRow {
    from_status: Option<String>,
    to_status: String,
    changed_at_ms: i64,
    node_id: Option<String>,
    attempt: i16,
    job_uid: Option<String>,
    job_generation: Option<i64>,
}

fn effective_status(canceled: bool, cancel_requested: bool, observed: &str) -> &'static str {
    if canceled {
        "CANCELED"
    } else if cancel_requested {
        "CANCELING"
    } else {
        match observed {
            "QUEUED" => "QUEUED",
            "RUNNING" => "RUNNING",
            "COMPLETED" => "COMPLETED",
            "FAILED" => "FAILED",
            "CANCELED" => "CANCELED",
            "UNKNOWN" => "UNKNOWN",
            "CANCELING" => "CANCELING",
            _ => "UNCONFIRMED",
        }
    }
}

fn parse_job_status(status: &str) -> Result<JobStatus, StoreError> {
    match status {
        "QUEUED" => Ok(JobStatus::Queued),
        "RUNNING" => Ok(JobStatus::Running),
        "COMPLETED" => Ok(JobStatus::Completed),
        "FAILED" => Ok(JobStatus::Failed),
        "CANCELED" => Ok(JobStatus::Canceled),
        "UNKNOWN" => Ok(JobStatus::Unknown),
        "UNCONFIRMED" => Ok(JobStatus::Unconfirmed),
        "CANCELING" => Ok(JobStatus::Canceling),
        _ => Err(StoreError::Invariant),
    }
}

fn status_name(status: platform_application::jobs::JobStatus) -> &'static str {
    use platform_application::jobs::JobStatus;
    match status {
        JobStatus::Queued => "QUEUED",
        JobStatus::Running => "RUNNING",
        JobStatus::Completed => "COMPLETED",
        JobStatus::Failed => "FAILED",
        JobStatus::Canceled => "CANCELED",
        JobStatus::Unknown => "UNKNOWN",
        JobStatus::Unconfirmed => "UNCONFIRMED",
        JobStatus::Canceling => "CANCELING",
    }
}

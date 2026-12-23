use serde::Deserialize;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, Postgres, QueryBuilder};
use std::collections::BTreeMap;

use crate::mutations::SchedulerSettings;
use platform_application::{
    StoreError,
    metrics::{ClusterMetrics, GpuUsageMetric, QUEUE_WAIT_BUCKETS_MS},
    simulation::Snapshot,
    task_queries::{
        TaskAllocation, TaskAttempt, TaskCursorValue, TaskDetail, TaskListItem, TaskListPage,
        TaskListQuery, TaskSortField, TaskSortOrder, TaskTransition,
    },
};
use platform_domain::{
    cluster::{AcceleratorCapacity, NodeCapacity, NodeLocation},
    task::{QueueEstimate, Task, TaskId},
};
use platform_scheduler::{
    estimator::{EstimatorSettings, RunningTaskPrediction, RuntimeSample, estimate_start_time},
    queue::QueuedTask,
};
use sqlx::PgPool;

use crate::{commit_error, database_error, mutations::TaskRow};

pub(crate) async fn metrics(pool: &PgPool, cluster_id: &str) -> Result<ClusterMetrics, StoreError> {
    let mut tx = pool.begin().await.map_err(database_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
    let (queued, running): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'QUEUED'),
                count(*) FILTER (WHERE status = 'RUNNING')
         FROM tasks",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(database_error)?;
    let mut snapshot = ClusterMetrics::empty(cluster_id);
    snapshot.queued_tasks = u64::try_from(queued).map_err(|_| StoreError::Invariant)?;
    snapshot.running_tasks = u64::try_from(running).map_err(|_| StoreError::Invariant)?;

    let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT gpu.resource_name, gpu.model, count(*)::bigint,
                count(*) FILTER (WHERE gpu.task_id IS NOT NULL)::bigint
         FROM simulated_gpus AS gpu
         JOIN nodes ON nodes.id = gpu.node_id
         WHERE NOT nodes.removed
         GROUP BY gpu.resource_name, gpu.model
         ORDER BY gpu.resource_name, gpu.model",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(database_error)?;
    snapshot.gpu = rows
        .into_iter()
        .map(|(resource_name, model, capacity, allocated)| {
            Ok(GpuUsageMetric {
                resource_name,
                model,
                capacity: u64::try_from(capacity).map_err(|_| StoreError::Invariant)?,
                allocated: u64::try_from(allocated).map_err(|_| StoreError::Invariant)?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let histogram = sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64)>(
        "WITH waits AS (
             SELECT GREATEST(0, floor(extract(epoch FROM run_started_at - queued_at) * 1000))::bigint AS wait_ms
             FROM tasks WHERE run_started_at IS NOT NULL
         )
         SELECT count(*)::bigint, COALESCE(sum(wait_ms), 0)::bigint,
                count(*) FILTER (WHERE wait_ms <= 10)::bigint,
                count(*) FILTER (WHERE wait_ms <= 50)::bigint,
                count(*) FILTER (WHERE wait_ms <= 100)::bigint,
                count(*) FILTER (WHERE wait_ms <= 500)::bigint,
                count(*) FILTER (WHERE wait_ms <= 1000)::bigint,
                count(*) FILTER (WHERE wait_ms <= 5000)::bigint,
                count(*) FILTER (WHERE wait_ms <= 10000)::bigint,
                count(*) FILTER (WHERE wait_ms <= 30000)::bigint,
                count(*) FILTER (WHERE wait_ms <= 60000)::bigint,
                count(*) FILTER (WHERE wait_ms <= 300000)::bigint
         FROM waits",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(database_error)?;
    snapshot.queue_wait.count = u64::try_from(histogram.0).map_err(|_| StoreError::Invariant)?;
    snapshot.queue_wait.sum_ms = u64::try_from(histogram.1).map_err(|_| StoreError::Invariant)?;
    snapshot.queue_wait.buckets = [
        histogram.2,
        histogram.3,
        histogram.4,
        histogram.5,
        histogram.6,
        histogram.7,
        histogram.8,
        histogram.9,
        histogram.10,
        histogram.11,
    ]
    .map(|value| u64::try_from(value).map_err(|_| StoreError::Invariant))
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?
    .try_into()
    .map_err(|_| StoreError::Invariant)?;
    debug_assert_eq!(
        QUEUE_WAIT_BUCKETS_MS.len(),
        snapshot.queue_wait.buckets.len()
    );
    tx.commit().await.map_err(commit_error)?;
    Ok(snapshot)
}

#[derive(Deserialize)]
struct NodeUsage {
    id: String,
    active: bool,
    capacity: u16,
    allocated: i64,
    labels: BTreeMap<String, String>,
    accelerators: Vec<AcceleratorUsage>,
    location_label: Option<String>,
    location_region: Option<String>,
    location_zone: Option<String>,
    latitude_microdegrees: Option<i32>,
    longitude_microdegrees: Option<i32>,
}

#[derive(Deserialize)]
struct AcceleratorUsage {
    resource_name: String,
    model: String,
    memory_mib: Option<u32>,
    total: u16,
    allocated: u16,
    free: u16,
}

impl TryFrom<NodeUsage> for NodeCapacity {
    type Error = StoreError;

    fn try_from(row: NodeUsage) -> Result<Self, Self::Error> {
        let allocated = u16::try_from(row.allocated).map_err(|_| StoreError::Invariant)?;
        Ok(Self {
            id: row.id.parse().map_err(|_| StoreError::Invariant)?,
            available: row.active,
            total: row.capacity,
            allocated,
            free: row
                .capacity
                .checked_sub(allocated)
                .ok_or(StoreError::Invariant)?,
            labels: row.labels,
            accelerators: row
                .accelerators
                .into_iter()
                .map(|pool| AcceleratorCapacity {
                    resource_name: pool.resource_name,
                    model: pool.model,
                    memory_mib: pool.memory_mib,
                    total: pool.total,
                    allocated: pool.allocated,
                    free: pool.free,
                })
                .collect(),
            location: row.location_label.map(|label| NodeLocation {
                label,
                region: row.location_region,
                zone: row.location_zone,
                latitude_microdegrees: row.latitude_microdegrees,
                longitude_microdegrees: row.longitude_microdegrees,
            }),
        })
    }
}

pub(crate) async fn snapshot(
    pool: &PgPool,
    settings: SchedulerSettings,
) -> Result<Snapshot, StoreError> {
    let mut transaction = pool.begin().await.map_err(database_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *transaction)
        .await
        .map_err(database_error)?;
    let (Json(tasks), Json(nodes)): (Json<Vec<TaskRow>>, Json<Vec<NodeUsage>>) =
            sqlx::query_as(
                "WITH usage_by_node AS (
                    SELECT assigned_node_id, sum(gpu_count) AS allocated
                    FROM tasks WHERE status = 'RUNNING'
                    GROUP BY assigned_node_id
                 ), node_usage AS (
                    SELECT nodes.id, nodes.active, nodes.capacity, coalesce(usage_by_node.allocated, 0) AS allocated,
                           nodes.labels,
                           coalesce((
                             SELECT jsonb_agg(to_jsonb(pool) ORDER BY pool.resource_name, pool.model, pool.memory_mib)
                             FROM (
                               SELECT resource_name, model, memory_mib,
                                      count(*)::SMALLINT AS total,
                                      count(*) FILTER (WHERE task_id IS NOT NULL)::SMALLINT AS allocated,
                                      count(*) FILTER (WHERE task_id IS NULL)::SMALLINT AS free
                               FROM simulated_gpus
                               WHERE node_id = nodes.id
                               GROUP BY resource_name, model, memory_mib
                             ) pool
                           ), '[]'::jsonb) AS accelerators,
                           nodes.location_label, nodes.location_region, nodes.location_zone,
                           nodes.latitude_microdegrees, nodes.longitude_microdegrees
                    FROM nodes LEFT JOIN usage_by_node ON usage_by_node.assigned_node_id = nodes.id
                    WHERE NOT nodes.removed
                 )
                 SELECT
                    (SELECT coalesce(jsonb_agg(to_jsonb(tasks) ORDER BY queue_seq), '[]'::jsonb)
                     FROM tasks),
                    (SELECT coalesce(jsonb_agg(to_jsonb(node_usage) ORDER BY id), '[]'::jsonb)
                     FROM node_usage)",
            )
            .fetch_one(&mut *transaction)
            .await.map_err(database_error)?;
    let tasks = tasks
        .into_iter()
        .map(platform_domain::task::Task::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let nodes = nodes
        .into_iter()
        .map(NodeCapacity::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let (queue, running, history) = estimate_inputs(&mut transaction, settings).await?;
    let estimate_settings = EstimatorSettings {
        min_history_samples: usize::from(settings.queue_eta_min_history),
        history_limit: usize::from(settings.queue_eta_history_limit),
        fallback_runtime_ms: u64::from(settings.queue_eta_fallback_runtime_ms),
        timed_execution_ms: settings.task_duration_ms.map(u64::from),
    };
    let mut queue_estimates = std::collections::HashMap::<String, QueueEstimate>::new();
    for task in &queue {
        let estimate = estimate_start_time(
            task.id,
            &queue,
            &nodes,
            &running,
            &history,
            settings.policy,
            estimate_settings,
        )
        .map_err(|_| StoreError::Invariant)?;
        queue_estimates.insert(task.id.to_string(), estimate);
    }
    let snapshot = Snapshot {
        tasks,
        nodes,
        queue_estimates,
    };
    transaction.commit().await.map_err(commit_error)?;
    Ok(snapshot)
}

#[derive(FromRow)]
struct TaskListRow {
    task: Json<TaskRow>,
    created_at_ms: i64,
    created_at_micros: i64,
}

pub(crate) async fn list_tasks(
    pool: &PgPool,
    settings: SchedulerSettings,
    query: TaskListQuery,
) -> Result<TaskListPage, StoreError> {
    if !(1..=100).contains(&query.limit)
        || query.status.as_deref().is_some_and(|status| {
            !matches!(
                status,
                "QUEUED" | "RUNNING" | "COMPLETED" | "CANCELED" | "FAILED"
            )
        })
    {
        return Err(StoreError::InvalidTaskQuery);
    }
    let cursor = query
        .decode_cursor()
        .map_err(|_| StoreError::InvalidTaskQuery)?;
    let mut sql = QueryBuilder::<Postgres>::new(
        "SELECT to_jsonb(t) AS task,
                floor(extract(epoch FROM t.created_at) * 1000)::BIGINT AS created_at_ms,
                floor(extract(epoch FROM t.created_at) * 1000000)::BIGINT AS created_at_micros
         FROM tasks t WHERE TRUE",
    );
    if let Some(status) = &query.status {
        sql.push(" AND t.status = ").push_bind(status);
    }
    if let Some(name) = &query.name {
        sql.push(" AND POSITION(lower(")
            .push_bind(name.trim())
            .push(" ) IN lower(t.name)) > 0");
    }
    if let Some(node_id) = &query.node_id {
        sql.push(" AND t.assigned_node_id = ").push_bind(node_id);
    }
    if let Some(resource_name) = &query.resource_name {
        sql.push(" AND COALESCE(t.allocated_resource_name, t.resource_name) = ")
            .push_bind(resource_name);
    }
    if let Some(model) = &query.model {
        sql.push(" AND COALESCE(t.allocated_model, t.accelerator_model) = ")
            .push_bind(model);
    }
    if let Some(created_after_ms) = query.created_after_ms {
        sql.push(" AND t.created_at >= TIMESTAMPTZ 'epoch' + ")
            .push_bind(created_after_ms)
            .push("::BIGINT * interval '1 millisecond'");
    }
    if let Some(created_before_ms) = query.created_before_ms {
        sql.push(" AND t.created_at <= TIMESTAMPTZ 'epoch' + ")
            .push_bind(created_before_ms)
            .push("::BIGINT * interval '1 millisecond'");
    }
    if let Some(cursor) = cursor {
        let operator = query.order.comparison();
        match (&cursor.value, query.sort) {
            (TaskCursorValue::TimestampMicros(value), TaskSortField::CreatedAt) => {
                sql.push(" AND (t.created_at, t.id) ")
                    .push(operator)
                    .push(" (TIMESTAMPTZ 'epoch' + ")
                    .push_bind(*value)
                    .push("::BIGINT * interval '1 microsecond', ")
                    .push_bind(cursor.id)
                    .push(")");
            }
            (TaskCursorValue::Integer(value), TaskSortField::Priority) => {
                sql.push(" AND (t.priority, t.id) ")
                    .push(operator)
                    .push(" (")
                    .push_bind(*value)
                    .push("::SMALLINT, ")
                    .push_bind(cursor.id)
                    .push(")");
            }
            (TaskCursorValue::Integer(value), TaskSortField::GpuCount) => {
                sql.push(" AND (t.gpu_count, t.id) ")
                    .push(operator)
                    .push(" (")
                    .push_bind(*value)
                    .push("::SMALLINT, ")
                    .push_bind(cursor.id)
                    .push(")");
            }
            (TaskCursorValue::Text(value), TaskSortField::Status) => {
                sql.push(" AND (t.status, t.id) ")
                    .push(operator)
                    .push(" (")
                    .push_bind(value.clone())
                    .push("::TEXT, ")
                    .push_bind(cursor.id)
                    .push(")");
            }
            (TaskCursorValue::Text(value), TaskSortField::Name) => {
                sql.push(" AND (t.name, t.id) ")
                    .push(operator)
                    .push(" (")
                    .push_bind(value.clone())
                    .push("::TEXT, ")
                    .push_bind(cursor.id)
                    .push(")");
            }
            _ => return Err(StoreError::InvalidTaskQuery),
        }
    }
    let column = match query.sort {
        TaskSortField::CreatedAt => "t.created_at",
        TaskSortField::Priority => "t.priority",
        TaskSortField::GpuCount => "t.gpu_count",
        TaskSortField::Status => "t.status",
        TaskSortField::Name => "t.name",
    };
    let direction = match query.order {
        TaskSortOrder::Asc => "ASC",
        TaskSortOrder::Desc => "DESC",
    };
    sql.push(" ORDER BY ")
        .push(column)
        .push(" ")
        .push(direction)
        .push(", t.id ")
        .push(direction)
        .push(" LIMIT ")
        .push_bind(i64::from(query.limit) + 1);

    let rows = sql
        .build_query_as::<TaskListRow>()
        .fetch_all(pool)
        .await
        .map_err(database_error)?;
    let mut items = rows
        .into_iter()
        .map(|row| {
            Ok((
                TaskListItem {
                    task: Task::try_from(row.task.0)?,
                    created_at_ms: row.created_at_ms,
                    queue_estimate: None,
                },
                row.created_at_micros,
            ))
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let has_more = items.len() > usize::from(query.limit);
    if has_more {
        items.pop();
    }
    let next_cursor = if has_more {
        items.last().map(|(item, created_at_micros)| {
            let value = match query.sort {
                TaskSortField::CreatedAt => TaskCursorValue::TimestampMicros(*created_at_micros),
                TaskSortField::Priority => TaskCursorValue::Integer(i64::from(item.task.priority)),
                TaskSortField::GpuCount => TaskCursorValue::Integer(i64::from(item.task.gpu_count)),
                TaskSortField::Status => {
                    TaskCursorValue::Text(status_name(item.task.status).into())
                }
                TaskSortField::Name => TaskCursorValue::Text(item.task.name.clone()),
            };
            query.encode_cursor(value, item.task.id.as_uuid())
        })
    } else {
        None
    };

    let target_ids = items
        .iter()
        .filter(|(item, _)| item.task.status == platform_domain::task::TaskStatus::Queued)
        .map(|(item, _)| item.task.id)
        .collect::<std::collections::HashSet<_>>();
    if !target_ids.is_empty() {
        let estimates = estimate_queue_for(pool, settings, &target_ids).await?;
        for (item, _) in &mut items {
            item.queue_estimate = estimates.get(&item.task.id.to_string()).copied();
        }
    }
    Ok(TaskListPage {
        items: items.into_iter().map(|(item, _)| item).collect(),
        next_cursor,
    })
}

#[derive(FromRow)]
struct TaskDetailHead {
    task: Json<TaskRow>,
    created_at_ms: i64,
    node_id: Option<String>,
    resource_name: Option<String>,
    model: Option<String>,
}

#[derive(FromRow)]
struct AllocationRow {
    gpu_index: i16,
}

#[derive(FromRow)]
struct TransitionRow {
    from_status: Option<String>,
    to_status: String,
    changed_at_ms: i64,
    node_id: Option<String>,
    attempt_count: i32,
    failure_reason: Option<String>,
}

#[derive(FromRow)]
struct AttemptRow {
    attempt: i32,
    node_id: Option<String>,
    started_at_ms: i64,
    ended_at_ms: Option<i64>,
    status: String,
}

pub(crate) async fn task_detail(
    pool: &PgPool,
    settings: SchedulerSettings,
    id: TaskId,
) -> Result<TaskDetail, StoreError> {
    let head = sqlx::query_as::<_, TaskDetailHead>(
        "SELECT to_jsonb(t) AS task,
                floor(extract(epoch FROM t.created_at) * 1000)::BIGINT AS created_at_ms,
                t.assigned_node_id AS node_id,
                COALESCE(t.allocated_resource_name, t.resource_name) AS resource_name,
                COALESCE(t.allocated_model, t.accelerator_model) AS model
         FROM tasks t WHERE t.id = $1",
    )
    .bind(id.as_uuid())
    .fetch_optional(pool)
    .await
    .map_err(database_error)?
    .ok_or(StoreError::NotFound)?;
    let task = Task::try_from(head.task.0)?;
    let allocations = sqlx::query_as::<_, AllocationRow>(
        "SELECT gpu_index FROM simulated_gpus WHERE task_id = $1 ORDER BY gpu_index",
    )
    .bind(id.as_uuid())
    .fetch_all(pool)
    .await
    .map_err(database_error)?
    .into_iter()
    .map(|row| u16::try_from(row.gpu_index).map_err(|_| StoreError::Invariant))
    .collect::<Result<Vec<_>, _>>()?;
    let transitions = sqlx::query_as::<_, TransitionRow>(
        "SELECT from_status, to_status,
                floor(extract(epoch FROM changed_at) * 1000)::BIGINT AS changed_at_ms,
                node_id, attempt_count, failure_reason
         FROM task_transitions WHERE task_id = $1 ORDER BY sequence",
    )
    .bind(id.as_uuid())
    .fetch_all(pool)
    .await
    .map_err(database_error)?
    .into_iter()
    .map(|row| {
        Ok(TaskTransition {
            from_status: row.from_status.as_deref().map(parse_status).transpose()?,
            to_status: parse_status(&row.to_status)?,
            changed_at_ms: row.changed_at_ms,
            node_id: row.node_id,
            attempt: u16::try_from(row.attempt_count).map_err(|_| StoreError::Invariant)?,
            failure_reason: row.failure_reason,
        })
    })
    .collect::<Result<Vec<_>, StoreError>>()?;
    let attempts = sqlx::query_as::<_, AttemptRow>(
        "WITH history AS (
             SELECT sequence, to_status, attempt_count, node_id, changed_at,
                    lead(changed_at) OVER (ORDER BY sequence) AS ended_at,
                    lead(to_status) OVER (ORDER BY sequence) AS next_status
             FROM task_transitions WHERE task_id = $1
         )
         SELECT attempt_count AS attempt, node_id,
                floor(extract(epoch FROM changed_at) * 1000)::BIGINT AS started_at_ms,
                floor(extract(epoch FROM ended_at) * 1000)::BIGINT AS ended_at_ms,
                COALESCE(next_status, 'RUNNING') AS status
         FROM history WHERE to_status = 'RUNNING' ORDER BY sequence",
    )
    .bind(id.as_uuid())
    .fetch_all(pool)
    .await
    .map_err(database_error)?
    .into_iter()
    .map(|row| {
        Ok(TaskAttempt {
            attempt: u16::try_from(row.attempt).map_err(|_| StoreError::Invariant)?,
            node_id: row.node_id,
            started_at_ms: row.started_at_ms,
            ended_at_ms: row.ended_at_ms,
            status: parse_status(&row.status)?,
        })
    })
    .collect::<Result<Vec<_>, StoreError>>()?;

    let queue_estimate = if task.status == platform_domain::task::TaskStatus::Queued {
        let estimates =
            estimate_queue_for(pool, settings, &[task.id].into_iter().collect()).await?;
        estimates.get(&task.id.to_string()).copied()
    } else {
        None
    };
    Ok(TaskDetail {
        item: TaskListItem {
            task,
            created_at_ms: head.created_at_ms,
            queue_estimate,
        },
        allocation: TaskAllocation {
            node_id: head.node_id,
            resource_name: head.resource_name,
            model: head.model,
            gpu_indices: allocations,
        },
        attempts,
        transitions,
    })
}

fn parse_status(value: &str) -> Result<platform_domain::task::TaskStatus, StoreError> {
    use platform_domain::task::TaskStatus;
    match value {
        "QUEUED" => Ok(TaskStatus::Queued),
        "RUNNING" => Ok(TaskStatus::Running),
        "COMPLETED" => Ok(TaskStatus::Completed),
        "CANCELED" => Ok(TaskStatus::Canceled),
        "FAILED" => Ok(TaskStatus::Failed),
        _ => Err(StoreError::Invariant),
    }
}

fn status_name(status: platform_domain::task::TaskStatus) -> &'static str {
    match status {
        platform_domain::task::TaskStatus::Queued => "QUEUED",
        platform_domain::task::TaskStatus::Running => "RUNNING",
        platform_domain::task::TaskStatus::Completed => "COMPLETED",
        platform_domain::task::TaskStatus::Canceled => "CANCELED",
        platform_domain::task::TaskStatus::Failed => "FAILED",
    }
}

async fn node_capacities(connection: &mut PgConnection) -> Result<Vec<NodeCapacity>, StoreError> {
    let (Json(rows),): (Json<Vec<NodeUsage>>,) = sqlx::query_as(
        "WITH usage_by_node AS (
             SELECT assigned_node_id, sum(gpu_count) AS allocated
             FROM tasks WHERE status = 'RUNNING' GROUP BY assigned_node_id
         ), node_usage AS (
             SELECT nodes.id, nodes.active, nodes.capacity, coalesce(usage_by_node.allocated, 0) AS allocated,
                    nodes.labels,
                    coalesce((
                      SELECT jsonb_agg(to_jsonb(pool) ORDER BY pool.resource_name, pool.model, pool.memory_mib)
                      FROM (
                        SELECT resource_name, model, memory_mib,
                               count(*)::SMALLINT AS total,
                               count(*) FILTER (WHERE task_id IS NOT NULL)::SMALLINT AS allocated,
                               count(*) FILTER (WHERE task_id IS NULL)::SMALLINT AS free
                        FROM simulated_gpus WHERE node_id = nodes.id
                        GROUP BY resource_name, model, memory_mib
                      ) pool
                    ), '[]'::jsonb) AS accelerators,
                    nodes.location_label, nodes.location_region, nodes.location_zone,
                    nodes.latitude_microdegrees, nodes.longitude_microdegrees
             FROM nodes LEFT JOIN usage_by_node ON usage_by_node.assigned_node_id = nodes.id
             WHERE NOT nodes.removed
         )
         SELECT coalesce(jsonb_agg(to_jsonb(node_usage) ORDER BY id), '[]'::jsonb) FROM node_usage",
    )
    .fetch_one(&mut *connection)
    .await
    .map_err(database_error)?;
    rows.into_iter()
        .map(NodeCapacity::try_from)
        .collect::<Result<Vec<_>, _>>()
}

async fn estimate_queue_for(
    pool: &PgPool,
    settings: SchedulerSettings,
    target_ids: &std::collections::HashSet<TaskId>,
) -> Result<std::collections::HashMap<String, QueueEstimate>, StoreError> {
    let mut transaction = pool.begin().await.map_err(database_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *transaction)
        .await
        .map_err(database_error)?;
    let nodes = node_capacities(&mut transaction).await?;
    let (queue, running, history) = estimate_inputs(&mut transaction, settings).await?;
    let estimate_settings = EstimatorSettings {
        min_history_samples: usize::from(settings.queue_eta_min_history),
        history_limit: usize::from(settings.queue_eta_history_limit),
        fallback_runtime_ms: u64::from(settings.queue_eta_fallback_runtime_ms),
        timed_execution_ms: settings.task_duration_ms.map(u64::from),
    };
    let estimates = queue
        .iter()
        .filter(|task| target_ids.contains(&task.id))
        .map(|task| {
            let estimate = estimate_start_time(
                task.id,
                &queue,
                &nodes,
                &running,
                &history,
                settings.policy,
                estimate_settings,
            )
            .map_err(|_| StoreError::Invariant)?;
            Ok((task.id.to_string(), estimate))
        })
        .collect::<Result<std::collections::HashMap<_, _>, StoreError>>()?;
    transaction.commit().await.map_err(commit_error)?;
    Ok(estimates)
}

#[derive(FromRow)]
struct EstimateQueueRow {
    id: uuid::Uuid,
    gpu_count: i16,
    queue_seq: i64,
    priority: i16,
    waited_ms: i64,
    resource_name: Option<String>,
    model: Option<String>,
    min_memory_mib: Option<i32>,
    required_labels: sqlx::types::Json<BTreeMap<String, String>>,
    runtime_estimate_ms: Option<i64>,
    transient_contention: bool,
}

#[derive(FromRow)]
struct RunningRow {
    node_id: String,
    resource_name: String,
    model: String,
    gpu_count: i16,
    elapsed_ms: i64,
    runtime_estimate_ms: Option<i64>,
}

#[derive(FromRow)]
struct HistoryRow {
    resource_name: String,
    model: String,
    gpu_count: i16,
    runtime_ms: i64,
}

async fn estimate_inputs(
    connection: &mut PgConnection,
    settings: SchedulerSettings,
) -> Result<
    (
        Vec<QueuedTask>,
        Vec<RunningTaskPrediction>,
        Vec<RuntimeSample>,
    ),
    StoreError,
> {
    let rows = sqlx::query_as::<_, EstimateQueueRow>(
        "SELECT id, gpu_count, queue_seq, priority,
                GREATEST(0, floor(extract(epoch FROM (statement_timestamp() - queued_at)) * 1000))::BIGINT AS waited_ms,
                resource_name, accelerator_model AS model, min_memory_mib, required_labels,
                runtime_estimate_ms,
                (transient_contention AND transient_contention_at >= statement_timestamp()
                    - ($1::BIGINT * interval '1 millisecond')) AS transient_contention
         FROM tasks WHERE status = 'QUEUED' ORDER BY queue_seq",
    )
    .bind(i64::from(settings.queue_eta_contention_ttl_ms))
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?;
    let queue = rows
        .into_iter()
        .map(|row| {
            Ok(QueuedTask {
                id: TaskId::from(row.id),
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
                required_labels: row.required_labels.0,
                runtime_estimate_ms: row
                    .runtime_estimate_ms
                    .map(u64::try_from)
                    .transpose()
                    .map_err(|_| StoreError::Invariant)?,
                transient_contention: row.transient_contention,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let running_rows = sqlx::query_as::<_, RunningRow>(
        "SELECT t.assigned_node_id AS node_id, g.resource_name, g.model, count(*)::SMALLINT AS gpu_count,
                GREATEST(0, floor(extract(epoch FROM (statement_timestamp() - t.run_started_at)) * 1000))::BIGINT AS elapsed_ms,
                t.runtime_estimate_ms
         FROM tasks t JOIN simulated_gpus g ON g.task_id = t.id
         WHERE t.status = 'RUNNING' AND t.run_started_at IS NOT NULL
         GROUP BY t.id, t.assigned_node_id, g.resource_name, g.model, t.gpu_count, t.run_started_at, t.runtime_estimate_ms
         HAVING count(*) = t.gpu_count",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?;
    let running = running_rows
        .into_iter()
        .map(|row| {
            Ok(RunningTaskPrediction {
                node_id: row.node_id.parse().map_err(|_| StoreError::Invariant)?,
                resource_name: row.resource_name,
                model: row.model,
                gpu_count: row
                    .gpu_count
                    .try_into()
                    .map_err(|_| StoreError::Invariant)?,
                elapsed_ms: row
                    .elapsed_ms
                    .try_into()
                    .map_err(|_| StoreError::Invariant)?,
                runtime_estimate_ms: row
                    .runtime_estimate_ms
                    .map(u64::try_from)
                    .transpose()
                    .map_err(|_| StoreError::Invariant)?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let history_rows = sqlx::query_as::<_, HistoryRow>(
        "WITH ordered_history AS (
             SELECT allocated_resource_name AS resource_name, allocated_model AS model, gpu_count,
                    GREATEST(1, floor(extract(epoch FROM (terminal_at - run_started_at)) * 1000))::BIGINT AS runtime_ms,
                    row_number() OVER (
                        PARTITION BY allocated_resource_name, allocated_model, gpu_count
                        ORDER BY terminal_at DESC
                    ) AS bucket_rank
             FROM tasks
             WHERE status = 'COMPLETED' AND run_started_at IS NOT NULL AND terminal_at IS NOT NULL
               AND allocated_resource_name IS NOT NULL AND allocated_model IS NOT NULL
         )
         SELECT resource_name, model, gpu_count, runtime_ms
         FROM ordered_history WHERE bucket_rank <= $1
         ORDER BY resource_name, model, gpu_count, bucket_rank",
    )
    .bind(i64::from(settings.queue_eta_history_limit))
    .fetch_all(&mut *connection)
    .await
    .map_err(database_error)?;
    let history = history_rows
        .into_iter()
        .map(|row| {
            Ok(RuntimeSample {
                resource_name: row.resource_name,
                model: row.model,
                gpu_count: row
                    .gpu_count
                    .try_into()
                    .map_err(|_| StoreError::Invariant)?,
                runtime_ms: row
                    .runtime_ms
                    .try_into()
                    .map_err(|_| StoreError::Invariant)?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok((queue, running, history))
}

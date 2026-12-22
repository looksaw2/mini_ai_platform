use serde::Deserialize;
use sqlx::FromRow;
use sqlx::types::Json;
use std::collections::BTreeMap;

use crate::mutations::SchedulerSettings;
use platform_application::{StoreError, simulation::Snapshot};
use platform_domain::{
    cluster::{AcceleratorCapacity, NodeCapacity, NodeLocation},
    task::{QueueEstimate, TaskId},
};
use platform_scheduler::{
    estimator::{EstimatorSettings, RunningTaskPrediction, RuntimeSample, estimate_start_time},
    queue::QueuedTask,
};
use sqlx::PgPool;

use crate::{database_error, mutations::TaskRow};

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
            .fetch_one(pool)
            .await.map_err(database_error)?;
    let tasks = tasks
        .into_iter()
        .map(platform_domain::task::Task::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let nodes = nodes
        .into_iter()
        .map(NodeCapacity::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let (queue, running, history) = estimate_inputs(pool, settings).await?;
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
    Ok(Snapshot {
        tasks,
        nodes,
        queue_estimates,
    })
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
    pool: &PgPool,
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
    .fetch_all(pool)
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
    .fetch_all(pool)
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
    .fetch_all(pool)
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

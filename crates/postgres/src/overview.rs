use serde::Deserialize;
use sqlx::types::Json;
use std::collections::BTreeMap;

use platform_application::{StoreError, simulation::Snapshot};
use platform_domain::cluster::{AcceleratorCapacity, NodeCapacity, NodeLocation};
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

pub(crate) async fn snapshot(pool: &PgPool) -> Result<Snapshot, StoreError> {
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
    Ok(Snapshot {
        tasks: tasks
            .into_iter()
            .map(platform_domain::task::Task::try_from)
            .collect::<Result<_, _>>()?,
        nodes: nodes
            .into_iter()
            .map(NodeCapacity::try_from)
            .collect::<Result<_, _>>()?,
    })
}

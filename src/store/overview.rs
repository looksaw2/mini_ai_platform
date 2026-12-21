use serde::Deserialize;
use sqlx::types::Json;

use super::{PgStore, StoreError, mutations::TaskRow};
use crate::domain::{cluster::NodeCapacity, task::Task};

#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub tasks: Vec<Task>,
    pub nodes: Vec<NodeCapacity>,
}

#[derive(Deserialize)]
struct NodeUsage {
    id: String,
    capacity: u16,
    allocated: i64,
}

impl TryFrom<NodeUsage> for NodeCapacity {
    type Error = StoreError;

    fn try_from(row: NodeUsage) -> Result<Self, Self::Error> {
        let allocated = u16::try_from(row.allocated).map_err(|_| StoreError::Invariant)?;
        Ok(Self {
            id: row.id.parse().map_err(|_| StoreError::Invariant)?,
            total: row.capacity,
            allocated,
            free: row
                .capacity
                .checked_sub(allocated)
                .ok_or(StoreError::Invariant)?,
        })
    }
}

impl PgStore {
    pub async fn snapshot(&self) -> Result<Snapshot, StoreError> {
        let (Json(tasks), Json(nodes)): (Json<Vec<TaskRow>>, Json<Vec<NodeUsage>>) =
            sqlx::query_as(
                "WITH usage_by_node AS (
                    SELECT assigned_node_id, sum(gpu_count) AS allocated
                    FROM tasks WHERE status = 'RUNNING'
                    GROUP BY assigned_node_id
                 ), node_usage AS (
                    SELECT nodes.id, nodes.capacity, coalesce(usage_by_node.allocated, 0) AS allocated
                    FROM nodes LEFT JOIN usage_by_node ON usage_by_node.assigned_node_id = nodes.id
                    WHERE nodes.active
                 )
                 SELECT
                    (SELECT coalesce(jsonb_agg(to_jsonb(tasks) ORDER BY queue_seq), '[]'::jsonb)
                     FROM tasks),
                    (SELECT coalesce(jsonb_agg(to_jsonb(node_usage) ORDER BY id), '[]'::jsonb)
                     FROM node_usage)",
            )
            .fetch_one(&self.pool)
            .await?;
        Ok(Snapshot {
            tasks: tasks
                .into_iter()
                .map(Task::try_from)
                .collect::<Result<_, _>>()?,
            nodes: nodes
                .into_iter()
                .map(NodeCapacity::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

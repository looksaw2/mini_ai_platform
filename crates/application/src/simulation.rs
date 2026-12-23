use async_trait::async_trait;
use platform_domain::{
    cluster::{NodeCapacity, NodeId, NodeLocation, NodeSpec},
    task::{EndDecision, FinishAction, QueueEstimate, Task, TaskId, ValidatedSubmit},
};
use std::collections::HashMap;

use crate::StoreError;
use crate::metrics::ClusterMetrics;
use crate::task_queries::{TaskDetail, TaskListPage, TaskListQuery};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndResult {
    pub decision: EndDecision,
    pub task: Task,
}

pub enum SubmitResult {
    Created(Task),
    Replayed(Task),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub tasks: Vec<Task>,
    pub nodes: Vec<NodeCapacity>,
    pub queue_estimates: HashMap<String, QueueEstimate>,
}

#[async_trait]
pub trait SimulationStore: Send + Sync {
    async fn snapshot(&self) -> Result<Snapshot, StoreError>;
    async fn list_tasks(&self, query: TaskListQuery) -> Result<TaskListPage, StoreError>;
    async fn task_detail(&self, id: TaskId) -> Result<TaskDetail, StoreError>;
    async fn submit(&self, request: ValidatedSubmit) -> Result<Task, StoreError>;
    async fn submit_with_key(
        &self,
        key: &str,
        body: Option<&str>,
        request: Result<ValidatedSubmit, StoreError>,
    ) -> Result<SubmitResult, StoreError>;
    async fn end(&self, id: TaskId, action: FinishAction) -> Result<EndResult, StoreError>;
    async fn change_node(
        &self,
        id: &NodeId,
        capacity: Option<u16>,
        location: Option<NodeLocation>,
    ) -> Result<(), StoreError>;
    async fn set_node_available(&self, id: &NodeId, available: bool) -> Result<(), StoreError>;

    async fn metrics(&self, cluster_id: &str) -> Result<ClusterMetrics, StoreError> {
        Ok(ClusterMetrics::empty(cluster_id))
    }

    async fn change_node_inventory(&self, node: NodeSpec) -> Result<(), StoreError> {
        let capacity = node
            .accelerators
            .iter()
            .try_fold(0u16, |sum, pool| sum.checked_add(pool.count))
            .ok_or(StoreError::InvalidNodeCapacity)?;
        self.change_node(&node.id, Some(capacity), node.location)
            .await
    }
}

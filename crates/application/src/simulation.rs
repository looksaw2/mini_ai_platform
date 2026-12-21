use async_trait::async_trait;
use platform_domain::{
    cluster::{NodeCapacity, NodeId, NodeLocation},
    task::{EndDecision, FinishAction, Task, TaskId, ValidatedSubmit},
};

use crate::StoreError;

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
}

#[async_trait]
pub trait SimulationStore: Send + Sync {
    async fn snapshot(&self) -> Result<Snapshot, StoreError>;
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
}

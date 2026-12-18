use axum::{Json, extract::State};
use serde::Serialize;

use super::{error::ApiError, tasks::TaskView};
use crate::{domain::cluster::NodeCapacity, store::PgStore};

#[derive(Serialize)]
struct NodeView {
    name: &'static str,
    total: u16,
    allocated: u16,
    free: u16,
}

impl From<NodeCapacity> for NodeView {
    fn from(node: NodeCapacity) -> Self {
        Self {
            name: node.id.as_str(),
            total: node.total,
            allocated: node.allocated,
            free: node.free,
        }
    }
}

#[derive(Serialize)]
pub(super) struct Overview {
    tasks: Vec<TaskView>,
    nodes: Vec<NodeView>,
}

pub(super) async fn get(State(store): State<PgStore>) -> Result<Json<Overview>, ApiError> {
    let snapshot = store.snapshot().await?;
    Ok(Json(Overview {
        tasks: snapshot.tasks.into_iter().map(TaskView::from).collect(),
        nodes: snapshot.nodes.into_iter().map(NodeView::from).collect(),
    }))
}

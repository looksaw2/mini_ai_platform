use axum::{Json, extract::State};
use serde::Serialize;

use super::{error::ApiError, tasks::TaskView};
use platform_application::simulation::SimulationStore;
use platform_domain::cluster::{NodeCapacity, NodeLocation};
use std::sync::Arc;

#[derive(Serialize)]
struct NodeView {
    name: String,
    total: u16,
    allocated: u16,
    free: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<LocationView>,
}

#[derive(Serialize)]
struct LocationView {
    label: String,
    region: Option<String>,
    zone: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
}

impl From<NodeLocation> for LocationView {
    fn from(location: NodeLocation) -> Self {
        Self {
            label: location.label,
            region: location.region,
            zone: location.zone,
            latitude: location
                .latitude_microdegrees
                .map(|value| f64::from(value) / 1_000_000.0),
            longitude: location
                .longitude_microdegrees
                .map(|value| f64::from(value) / 1_000_000.0),
        }
    }
}

impl From<NodeCapacity> for NodeView {
    fn from(node: NodeCapacity) -> Self {
        Self {
            name: node.id.to_string(),
            total: node.total,
            allocated: node.allocated,
            free: node.free,
            location: node.location.map(LocationView::from),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Overview {
    tasks: Vec<TaskView>,
    nodes: Vec<NodeView>,
}

pub(super) async fn get(
    State(store): State<Arc<dyn SimulationStore>>,
) -> Result<Json<Overview>, ApiError> {
    let snapshot = store.snapshot().await?;
    Ok(Json(Overview {
        tasks: snapshot.tasks.into_iter().map(TaskView::from).collect(),
        nodes: snapshot.nodes.into_iter().map(NodeView::from).collect(),
    }))
}

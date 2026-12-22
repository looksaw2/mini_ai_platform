use axum::{Json, extract::State};
use serde::Serialize;

use super::{error::ApiError, tasks::TaskView};
use platform_application::simulation::SimulationStore;
use platform_domain::cluster::{AcceleratorCapacity, NodeCapacity, NodeLocation};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Serialize)]
struct NodeView {
    name: String,
    total: u16,
    allocated: u16,
    free: u16,
    available: bool,
    labels: BTreeMap<String, String>,
    accelerators: Vec<AcceleratorView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<LocationView>,
}

#[derive(Serialize)]
struct AcceleratorView {
    resource_name: String,
    model: String,
    memory_mib: Option<u32>,
    total: u16,
    allocated: u16,
    free: u16,
}

impl From<AcceleratorCapacity> for AcceleratorView {
    fn from(pool: AcceleratorCapacity) -> Self {
        Self {
            resource_name: pool.resource_name,
            model: pool.model,
            memory_mib: pool.memory_mib,
            total: pool.total,
            allocated: pool.allocated,
            free: pool.free,
        }
    }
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
            available: node.available,
            labels: node.labels,
            accelerators: node
                .accelerators
                .into_iter()
                .map(AcceleratorView::from)
                .collect(),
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
    let estimates = snapshot.queue_estimates;
    Ok(Json(Overview {
        tasks: snapshot
            .tasks
            .into_iter()
            .map(|task| {
                let estimate = estimates.get(&task.id.to_string()).copied();
                TaskView::with_estimate(task, estimate)
            })
            .collect(),
        nodes: snapshot.nodes.into_iter().map(NodeView::from).collect(),
    }))
}

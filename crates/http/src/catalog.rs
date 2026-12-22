use axum::{Json, extract::State};
use serde::Serialize;

use super::ConsoleState;

#[derive(Clone, Serialize)]
pub struct Cluster {
    pub id: String,
    pub label: String,
    pub kind: ClusterKind,
    pub provider: Option<String>,
    pub region: Option<String>,
    pub default_namespace: Option<String>,
    pub read_only: bool,
    pub refresh_interval_ms: u32,
    pub gpu_resource: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterKind {
    Simulation,
    Kubernetes,
}

pub(super) async fn list(State(state): State<ConsoleState>) -> Json<Vec<Cluster>> {
    Json(state.catalog.to_vec())
}

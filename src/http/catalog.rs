use std::{
    collections::{BTreeMap, BTreeSet},
    env,
};

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};

use super::ConsoleState;
use crate::{domain::cluster::NodeId, store::valid_schema_name};

#[derive(Clone, Serialize)]
pub(super) struct Cluster {
    pub id: String,
    pub label: String,
    pub kind: ClusterKind,
    pub provider: Option<String>,
    pub region: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ClusterKind {
    Simulation,
    Kubernetes,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Simulation {
    pub label: String,
    pub schema: String,
    pub provider: Option<String>,
    pub region: Option<String>,
    pub initial_nodes: Option<BTreeMap<String, u16>>,
}

impl Simulation {
    pub fn from_env(default_schema: &str) -> Result<BTreeMap<String, Self>, &'static str> {
        let entries = match env::var("SIM_CLUSTERS_JSON") {
            Ok(value) => serde_json::from_str::<BTreeMap<String, Self>>(&value)
                .map_err(|_| "invalid SIM_CLUSTERS_JSON")?,
            Err(env::VarError::NotPresent) => {
                return Ok(BTreeMap::from([(
                    "simulation".into(),
                    Self {
                        label: "模拟集群".into(),
                        schema: default_schema.into(),
                        provider: None,
                        region: None,
                        initial_nodes: None,
                    },
                )]));
            }
            Err(_) => return Err("invalid SIM_CLUSTERS_JSON"),
        };
        let mut schemas = BTreeSet::new();
        for (id, entry) in &entries {
            if id.parse::<NodeId>().is_err()
                || entry.label.trim().is_empty()
                || !valid_schema_name(&entry.schema)
                || !schemas.insert(entry.schema.as_str())
                || entry.initial_nodes.as_ref().is_some_and(|nodes| {
                    nodes.iter().any(|(name, &capacity)| {
                        name.parse::<NodeId>().is_err()
                            || capacity == 0
                            || capacity > i16::MAX as u16
                    })
                })
            {
                return Err("invalid cluster, schema or initial_nodes in SIM_CLUSTERS_JSON");
            }
        }
        Ok(entries)
    }
}

pub(super) async fn list(State(state): State<ConsoleState>) -> Json<Vec<Cluster>> {
    Json(state.catalog.to_vec())
}

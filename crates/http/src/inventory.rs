use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;

use super::{
    auth::forbidden,
    error::{ApiError, ApiErrorCode},
};
use platform_application::{StoreError, identity::Identity, simulation::SimulationStore};
use platform_domain::cluster::{NodeId, NodeLocation};
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct Capacity {
    capacity: u16,
    location: Option<LocationInput>,
}

#[derive(Deserialize)]
struct LocationInput {
    label: String,
    region: Option<String>,
    zone: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct NodeManifestRequest {
    manifest_yaml: String,
    existing_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct NodeManifest {
    api_version: String,
    kind: String,
    metadata: NodeMetadata,
    spec: NodeSpec,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeMetadata {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct NodeSpec {
    gpu_capacity: u16,
    #[serde(default)]
    location: Option<LocationInput>,
}

impl LocationInput {
    fn convert(self) -> Result<NodeLocation, StoreError> {
        let (latitude_microdegrees, longitude_microdegrees) = match (self.latitude, self.longitude)
        {
            (Some(latitude), Some(longitude))
                if latitude.is_finite()
                    && (-90.0..=90.0).contains(&latitude)
                    && longitude.is_finite()
                    && (-180.0..=180.0).contains(&longitude) =>
            {
                (
                    Some((latitude * 1_000_000.0).round() as i32),
                    Some((longitude * 1_000_000.0).round() as i32),
                )
            }
            (None, None) => (None, None),
            _ => return Err(StoreError::InvalidNodeLocation),
        };
        let label = self.label.trim();
        if label.is_empty() || label.len() > 128 {
            return Err(StoreError::InvalidNodeLocation);
        }
        Ok(NodeLocation {
            label: label.to_owned(),
            region: self
                .region
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            zone: self
                .zone
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            latitude_microdegrees,
            longitude_microdegrees,
        })
    }
}

fn admin(identity: Option<Extension<Identity>>) -> Result<(), ApiError> {
    if identity.is_some_and(|Extension(user)| user.admin) {
        Ok(())
    } else {
        Err(forbidden())
    }
}

fn invalid_manifest() -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        ApiErrorCode::InvalidNode,
        "节点 YAML 须是 mini-ai-platform/v1 的 SimulatedNode，并包含 metadata.name 和 spec.gpuCapacity。",
    )
}

fn node_id(value: &str) -> Result<NodeId, ApiError> {
    value.parse().map_err(|_| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorCode::InvalidNode,
            "节点名称须为 1–63 个小写字母、数字或连字符，首尾须为字母或数字。",
        )
    })
}

async fn change(
    store: Arc<dyn SimulationStore>,
    name: String,
    capacity: Option<u16>,
    location: Option<NodeLocation>,
) -> Result<StatusCode, ApiError> {
    store
        .change_node(&node_id(&name)?, capacity, location)
        .await
        .map_err(|error| match error {
            StoreError::NodeNotFound => ApiError::new(
                StatusCode::NOT_FOUND,
                ApiErrorCode::NodeNotFound,
                "未找到该节点。",
            ),
            StoreError::InvalidNodeCapacity => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidNode,
                "节点容量须为 1 到 32767 卡。",
            ),
            StoreError::NodeInUse => ApiError::new(
                StatusCode::CONFLICT,
                ApiErrorCode::NodeInUse,
                "该节点仍有运行中的任务，调整后的容量必须覆盖当前分配。",
            ),
            StoreError::QueueWouldStrand => ApiError::new(
                StatusCode::CONFLICT,
                ApiErrorCode::QueueWouldStrand,
                "调整后的节点无法容纳已有排队任务。",
            ),
            StoreError::InvalidNodeLocation => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidNode,
                "节点地点须包含名称；纬度范围为 -90 到 90，经度范围为 -180 到 180。",
            ),
            other => other.into(),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn put(
    State(store): State<Arc<dyn SimulationStore>>,
    identity: Option<Extension<Identity>>,
    Path(name): Path<String>,
    Json(input): Json<Capacity>,
) -> Result<StatusCode, ApiError> {
    admin(identity)?;
    let location = input
        .location
        .map(LocationInput::convert)
        .transpose()
        .map_err(|_| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidNode,
                "节点地点须包含名称；纬度范围为 -90 到 90，经度范围为 -180 到 180。",
            )
        })?;
    change(store, name, Some(input.capacity), location).await
}

pub(super) async fn put_manifest(
    State(store): State<Arc<dyn SimulationStore>>,
    identity: Option<Extension<Identity>>,
    Json(input): Json<NodeManifestRequest>,
) -> Result<StatusCode, ApiError> {
    admin(identity)?;
    if input.manifest_yaml.trim().is_empty() || input.manifest_yaml.len() > 16 * 1024 {
        return Err(invalid_manifest());
    }
    let yaml: yaml_serde::Value =
        yaml_serde::from_str(&input.manifest_yaml).map_err(|_| invalid_manifest())?;
    let value = serde_json::to_value(yaml).map_err(|_| invalid_manifest())?;
    let manifest: NodeManifest = serde_json::from_value(value).map_err(|_| invalid_manifest())?;
    if manifest.api_version != "mini-ai-platform/v1" || manifest.kind != "SimulatedNode" {
        return Err(invalid_manifest());
    }
    if input
        .existing_name
        .as_deref()
        .is_some_and(|name| name != manifest.metadata.name)
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorCode::InvalidNode,
            "编辑现有节点时不能更改 metadata.name；如需改名，请新增节点后移除旧节点。",
        ));
    }
    let location = manifest
        .spec
        .location
        .map(LocationInput::convert)
        .transpose()
        .map_err(|_| invalid_manifest())?;
    change(
        store,
        manifest.metadata.name,
        Some(manifest.spec.gpu_capacity),
        location,
    )
    .await
}

pub(super) async fn remove(
    State(store): State<Arc<dyn SimulationStore>>,
    identity: Option<Extension<Identity>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    admin(identity)?;
    change(store, name, None, None).await
}

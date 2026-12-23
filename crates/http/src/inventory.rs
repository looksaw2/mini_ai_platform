use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use std::collections::BTreeMap;

use super::{
    auth::forbidden,
    error::{ApiError, ApiErrorCode},
};
use platform_application::{StoreError, identity::Identity, simulation::SimulationStore};
use platform_domain::cluster::{AcceleratorSpec, NodeId, NodeLocation, NodeSpec};
use std::sync::Arc;

use super::tasks::SimulationResource;

#[derive(Deserialize)]
pub(super) struct Capacity {
    capacity: u16,
    location: Option<LocationInput>,
}

#[derive(Deserialize)]
pub(super) struct AvailabilityInput {
    available: bool,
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
    spec: ManifestSpec,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeMetadata {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ManifestSpec {
    gpu_capacity: Option<u16>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    accelerators: Option<Vec<AcceleratorInput>>,
    #[serde(default)]
    location: Option<LocationInput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AcceleratorInput {
    #[serde(alias = "resource_name")]
    resource_name: String,
    model: String,
    count: u16,
    #[serde(rename = "memoryMiB", alias = "memory_mib")]
    memory_mib: Option<u32>,
}

struct ParsedNodeManifest {
    id: NodeId,
    labels: BTreeMap<String, String>,
    accelerators: Vec<AcceleratorSpec>,
    location: Option<NodeLocation>,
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
        "节点 YAML 须是 mini-ai-platform/v1 的 SimulatedNode，并包含正数 gpuCapacity 或非空 accelerators。",
    )
}

fn parse_node_manifest(yaml: &str, default_resource: &str) -> Result<ParsedNodeManifest, ()> {
    if yaml.trim().is_empty() || yaml.len() > 16 * 1024 {
        return Err(());
    }
    let yaml: yaml_serde::Value = yaml_serde::from_str(yaml).map_err(|_| ())?;
    let value = serde_json::to_value(yaml).map_err(|_| ())?;
    let manifest: NodeManifest = serde_json::from_value(value).map_err(|_| ())?;
    if manifest.api_version != "mini-ai-platform/v1" || manifest.kind != "SimulatedNode" {
        return Err(());
    }
    let id = manifest.metadata.name.parse().map_err(|_| ())?;
    if manifest.spec.labels.len() > 64
        || manifest.spec.labels.iter().any(|(key, value)| {
            key.is_empty()
                || key.len() > 253
                || value.len() > 63
                || !key.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/')
                })
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
    {
        return Err(());
    }
    let accelerators = match (manifest.spec.gpu_capacity, manifest.spec.accelerators) {
        (Some(_), Some(_)) => return Err(()),
        (Some(count), None) if count > 0 && !default_resource.is_empty() => vec![AcceleratorSpec {
            resource_name: default_resource.to_owned(),
            model: "unspecified".into(),
            count,
            memory_mib: None,
        }],
        (None, Some(inputs)) if !inputs.is_empty() => {
            let mut accelerators = Vec::with_capacity(inputs.len());
            let mut keys = std::collections::BTreeSet::new();
            let mut total = 0u32;
            for input in inputs {
                total = total.checked_add(u32::from(input.count)).ok_or(())?;
                let valid_resource = !input.resource_name.is_empty()
                    && input.resource_name.len() <= 253
                    && input.resource_name.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'.' | b'-' | b'/' | b'_')
                    });
                if !valid_resource
                    || input.model.trim().is_empty()
                    || input.model.len() > 128
                    || input.count == 0
                    || input.memory_mib == Some(0)
                    || !keys.insert((input.resource_name.clone(), input.model.clone()))
                {
                    return Err(());
                }
                accelerators.push(AcceleratorSpec {
                    resource_name: input.resource_name,
                    model: input.model,
                    count: input.count,
                    memory_mib: input.memory_mib,
                });
            }
            if total > i32::from(platform_domain::task::MAX_GPU_COUNT) as u32 {
                return Err(());
            }
            accelerators
        }
        _ => return Err(()),
    };
    let location = manifest
        .spec
        .location
        .map(LocationInput::convert)
        .transpose()
        .map_err(|_| ())?;
    Ok(ParsedNodeManifest {
        id,
        labels: manifest.spec.labels,
        accelerators,
        location,
    })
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
        .map_err(map_node_change_error)?;
    Ok(StatusCode::NO_CONTENT)
}

fn map_node_change_error(error: StoreError) -> ApiError {
    match error {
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
    }
}

pub(super) async fn put(
    State(store): State<Arc<dyn SimulationStore>>,
    Extension(SimulationResource(resource)): Extension<SimulationResource>,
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
    store
        .change_node_inventory(NodeSpec {
            id: node_id(&name)?,
            labels: BTreeMap::new(),
            accelerators: vec![AcceleratorSpec {
                resource_name: resource
                    .as_deref()
                    .filter(|resource| *resource != "auto")
                    .unwrap_or("nvidia.com/gpu")
                    .to_owned(),
                model: "unspecified".into(),
                count: input.capacity,
                memory_mib: None,
            }],
            location,
        })
        .await
        .map_err(map_node_change_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn set_availability(
    State(store): State<Arc<dyn SimulationStore>>,
    identity: Option<Extension<Identity>>,
    Path(name): Path<String>,
    Json(input): Json<AvailabilityInput>,
) -> Result<StatusCode, ApiError> {
    admin(identity)?;
    store
        .set_node_available(&node_id(&name)?, input.available)
        .await
        .map_err(map_node_change_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn put_manifest(
    State(store): State<Arc<dyn SimulationStore>>,
    Extension(SimulationResource(resource)): Extension<SimulationResource>,
    identity: Option<Extension<Identity>>,
    Json(input): Json<NodeManifestRequest>,
) -> Result<StatusCode, ApiError> {
    admin(identity)?;
    let default_resource = resource
        .as_deref()
        .filter(|resource| *resource != "auto")
        .unwrap_or("nvidia.com/gpu");
    let manifest = parse_node_manifest(&input.manifest_yaml, default_resource)
        .map_err(|_| invalid_manifest())?;
    if input
        .existing_name
        .as_deref()
        .is_some_and(|name| name != manifest.id.as_str())
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorCode::InvalidNode,
            "编辑现有节点时不能更改 metadata.name；如需改名，请新增节点后移除旧节点。",
        ));
    }
    store
        .change_node_inventory(NodeSpec {
            id: manifest.id,
            labels: manifest.labels,
            accelerators: manifest.accelerators,
            location: manifest.location,
        })
        .await
        .map_err(|error| match error {
            StoreError::NodeInUse => ApiError::new(
                StatusCode::CONFLICT,
                ApiErrorCode::NodeInUse,
                "节点已有运行分配；移除或缩减 GPU 型号时不能删掉正在使用的卡。",
            ),
            StoreError::QueueWouldStrand => ApiError::new(
                StatusCode::CONFLICT,
                ApiErrorCode::QueueWouldStrand,
                "调整后的节点无法容纳已有排队任务。",
            ),
            other => other.into(),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn remove(
    State(store): State<Arc<dyn SimulationStore>>,
    identity: Option<Extension<Identity>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    admin(identity)?;
    change(store, name, None, None).await
}

#[cfg(test)]
mod manifest_tests {
    use super::parse_node_manifest;
    use platform_domain::cluster::AcceleratorSpec;
    use std::collections::BTreeMap;

    #[test]
    fn simulated_node_yaml_parses_multiple_gpu_models() {
        let yaml = "apiVersion: mini-ai-platform/v1\nkind: SimulatedNode\nmetadata:\n  name: mixed-node\nspec:\n  labels:\n    zone: east\n  accelerators:\n    - resourceName: vendor.test/gpu\n      model: A100\n      count: 2\n      memoryMiB: 81920\n    - resourceName: vendor.test/gpu\n      model: H100\n      count: 4\n      memoryMiB: 81920\n";

        let node = parse_node_manifest(yaml, "nvidia.com/gpu")
            .unwrap_or_else(|_| panic!("valid heterogeneous node YAML should parse"));

        assert_eq!(node.id.as_str(), "mixed-node");
        assert_eq!(
            node.labels,
            BTreeMap::from([("zone".into(), "east".into())])
        );
        assert_eq!(
            node.accelerators,
            vec![
                AcceleratorSpec {
                    resource_name: "vendor.test/gpu".into(),
                    model: "A100".into(),
                    count: 2,
                    memory_mib: Some(81_920),
                },
                AcceleratorSpec {
                    resource_name: "vendor.test/gpu".into(),
                    model: "H100".into(),
                    count: 4,
                    memory_mib: Some(81_920),
                },
            ]
        );
    }

    #[test]
    fn legacy_gpu_capacity_maps_to_default_resource() {
        let yaml = "apiVersion: mini-ai-platform/v1\nkind: SimulatedNode\nmetadata:\n  name: legacy-node\nspec:\n  gpuCapacity: 4\n";

        let node = parse_node_manifest(yaml, "vendor.test/accelerator")
            .unwrap_or_else(|_| panic!("legacy gpuCapacity YAML should parse"));

        assert_eq!(
            node.accelerators,
            vec![AcceleratorSpec {
                resource_name: "vendor.test/accelerator".into(),
                model: "unspecified".into(),
                count: 4,
                memory_mib: None,
            }]
        );
    }
}

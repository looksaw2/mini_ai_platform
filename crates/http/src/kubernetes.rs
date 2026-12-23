use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use platform_application::{
    identity::Identity,
    jobs::{JobError, JobStatus, JobView, Node, WorkloadKind, Workloads},
};
use platform_domain::cluster::NodeLocation;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    ConsoleState,
    auth::login_required,
    error::{ApiError, ApiErrorCode},
};

impl From<JobError> for ApiError {
    fn from(error: JobError) -> Self {
        let message = match error {
            JobError::Store(error) => return error.into(),
            JobError::InvalidInput(error) => return error.into(),
            JobError::InvalidManifest => {
                return Self::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    ApiErrorCode::InvalidManifest,
                    "YAML 须为受管的 batch/v1 Job 或 apps/v1 Deployment，并申请已配置的 GPU 资源。",
                );
            }
            JobError::Unavailable => {
                return Self::new(
                    StatusCode::BAD_GATEWAY,
                    ApiErrorCode::ClusterUnavailable,
                    "Kubernetes 暂时未能确认请求结果，请刷新或重试。",
                );
            }
            JobError::NotFound => {
                return Self::new(
                    StatusCode::NOT_FOUND,
                    ApiErrorCode::TaskNotFound,
                    "未找到该集群或任务。",
                );
            }
            JobError::RequestConflict => "请求 ID 已用于其他任务参数。",
            JobError::JobReplaced => "集群中的工作负载已被替换，无法取消。",
            JobError::AlreadyFinished => "该 Kubernetes 工作负载已结束。",
            JobError::Unconfirmed => "工作负载创建结果尚未确认，请用相同参数重试提交。",
        };
        Self::new(
            StatusCode::CONFLICT,
            ApiErrorCode::TaskStateConflict,
            message,
        )
    }
}

fn workloads<'a>(
    state: &'a ConsoleState,
    cluster: &'a str,
    identity: &'a Identity,
) -> Result<Workloads<'a>, ApiError> {
    let backend = state.clusters.get(cluster).ok_or(JobError::NotFound)?;
    Ok(Workloads {
        store: state.jobs.as_ref(),
        backend: backend.as_ref(),
        cluster,
        owner: &identity.subject,
    })
}

#[derive(Serialize)]
struct Task {
    id: Uuid,
    name: String,
    gpu_count: u16,
    kind: &'static str,
    status: &'static str,
    current_node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority_class_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_reconciliation_error: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    reconciliation_dead: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl From<JobView> for Task {
    fn from(job: JobView) -> Self {
        let status = match job.status {
            JobStatus::Queued => "QUEUED",
            JobStatus::Running => "RUNNING",
            JobStatus::Completed => "COMPLETED",
            JobStatus::Failed => "FAILED",
            JobStatus::Canceled => "CANCELED",
            JobStatus::Unknown => "UNKNOWN",
            JobStatus::Unconfirmed => "UNCONFIRMED",
            JobStatus::Canceling => "CANCELING",
        };
        Self {
            id: job.id,
            name: job.name,
            gpu_count: job.gpu_count,
            kind: match job.kind {
                WorkloadKind::Job => "Job",
                WorkloadKind::Deployment => "Deployment",
            },
            status,
            current_node: None,
            priority_class_name: job.priority_class_name,
            last_reconciliation_error: job.last_error,
            reconciliation_dead: job.reconciliation_dead,
        }
    }
}

#[derive(Serialize)]
struct NodeView {
    name: String,
    total: u32,
    labels: std::collections::BTreeMap<String, String>,
    accelerators: Vec<KubernetesAcceleratorView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<LocationView>,
}

#[derive(Serialize)]
struct KubernetesAcceleratorView {
    resource_name: String,
    model: String,
    total: u32,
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

impl From<Node> for NodeView {
    fn from(node: Node) -> Self {
        Self {
            name: node.name,
            total: node.total,
            labels: node.labels,
            accelerators: node
                .accelerators
                .into_iter()
                .map(|pool| KubernetesAcceleratorView {
                    resource_name: pool.resource_name,
                    model: pool.model,
                    total: pool.total,
                })
                .collect(),
            location: node.location.map(LocationView::from),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Overview {
    tasks: Vec<Task>,
    nodes: Vec<NodeView>,
}

pub(super) async fn overview(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path(id): Path<String>,
) -> Result<Json<Overview>, ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    let overview = workloads(&state, &id, &user)?.overview().await?;
    Ok(Json(Overview {
        tasks: overview.tasks.into_iter().map(Task::from).collect(),
        nodes: overview.nodes.into_iter().map(NodeView::from).collect(),
    }))
}

#[derive(Deserialize)]
pub(super) struct Submission {
    name: Option<String>,
    gpu_count: Option<i64>,
    manifest_yaml: Option<String>,
    priority_class_name: Option<String>,
    request_id: Uuid,
}

#[derive(Serialize)]
pub(super) struct Submitted {
    task: Task,
}

pub(super) async fn submit(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path(id): Path<String>,
    Json(input): Json<Submission>,
) -> Result<(StatusCode, Json<Submitted>), ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    let read_only = state
        .kubernetes_console
        .get(&id)
        .is_some_and(|backend| backend.is_read_only());
    super::kubernetes_console::ensure_writable(read_only)?;
    let workloads = workloads(&state, &id, &user)?;
    let (task, created) = match (input.manifest_yaml, input.name, input.gpu_count) {
        (Some(yaml), None, None) => {
            let yaml = match input.priority_class_name.as_deref() {
                Some(priority_class_name) => apply_priority_class(&yaml, priority_class_name)?,
                None => yaml,
            };
            workloads.submit_yaml(&yaml, input.request_id).await?
        }
        (None, name, gpu_count) if input.priority_class_name.is_none() => {
            workloads
                .submit(
                    &name.unwrap_or_default(),
                    gpu_count.unwrap_or_default(),
                    input.request_id,
                )
                .await?
        }
        _ => return Err(JobError::InvalidManifest.into()),
    };
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(Submitted { task: task.into() })))
}

fn apply_priority_class(yaml: &str, priority_class_name: &str) -> Result<String, ApiError> {
    if priority_class_name.is_empty()
        || priority_class_name.len() > 253
        || !priority_class_name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
        })
        || !priority_class_name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !priority_class_name
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
    {
        return Err(JobError::InvalidManifest.into());
    }
    let value: yaml_serde::Value =
        yaml_serde::from_str(yaml).map_err(|_| JobError::InvalidManifest)?;
    let mut manifest = serde_json::to_value(value).map_err(|_| JobError::InvalidManifest)?;
    let pod_spec = manifest
        .get_mut("spec")
        .and_then(|spec| spec.get_mut("template"))
        .and_then(|template| template.get_mut("spec"))
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(JobError::InvalidManifest)?;
    pod_spec.insert(
        "priorityClassName".into(),
        serde_json::Value::String(priority_class_name.to_owned()),
    );
    yaml_serde::to_string(&manifest).map_err(|_| JobError::InvalidManifest.into())
}

#[derive(Serialize)]
pub(super) struct Ended {
    task: Task,
    outcome: &'static str,
}

pub(super) async fn cancel(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path((cluster, id)): Path<(String, Uuid)>,
) -> Result<Json<Ended>, ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    let read_only = state
        .kubernetes_console
        .get(&cluster)
        .is_some_and(|backend| backend.is_read_only());
    super::kubernetes_console::ensure_writable(read_only)?;
    let (task, applied) = workloads(&state, &cluster, &user)?.cancel(id).await?;
    let outcome = if applied {
        "applied"
    } else {
        "already_applied"
    };
    Ok(Json(Ended {
        task: task.into(),
        outcome,
    }))
}

pub(super) async fn replay_dead(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path((cluster, id)): Path<(String, Uuid)>,
) -> Result<Json<Ended>, ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    let read_only = state
        .kubernetes_console
        .get(&cluster)
        .is_some_and(|backend| backend.is_read_only());
    super::kubernetes_console::ensure_writable(read_only)?;
    let task = workloads(&state, &cluster, &user)?.replay_dead(id).await?;
    Ok(Json(Ended {
        task: task.into(),
        outcome: "replay_queued",
    }))
}

#[cfg(test)]
mod priority_class_tests {
    use super::apply_priority_class;

    #[test]
    fn selected_priority_class_is_written_to_pod_template() {
        let yaml = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: train\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      containers: []\n";
        let rendered = match apply_priority_class(yaml, "high-priority") {
            Ok(rendered) => rendered,
            Err(_) => panic!("valid priority class should be inserted into a valid pod template"),
        };
        let value: yaml_serde::Value = yaml_serde::from_str(&rendered).unwrap();
        let value = serde_json::to_value(value).unwrap();
        assert_eq!(
            value["spec"]["template"]["spec"]["priorityClassName"],
            "high-priority"
        );
        assert!(value["metadata"]["priorityClassName"].is_null());
    }

    #[test]
    fn selected_priority_class_rejects_invalid_name() {
        let yaml = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: train\nspec:\n  template:\n    spec: {}\n";
        assert!(apply_priority_class(yaml, "Bad Class").is_err());
    }
}

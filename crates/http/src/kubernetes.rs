use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use platform_application::{
    identity::Identity,
    jobs::{JobError, JobStatus, JobTaskDetail, JobView, Node, WorkloadKind, Workloads},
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
    priority: i32,
    resource_name: Option<String>,
    model: Option<String>,
    created_at_ms: i64,
    attempt_count: u16,
    job_uid: Option<String>,
    job_generation: Option<i64>,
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
            current_node: job.current_node,
            priority: job.priority,
            resource_name: job.resource_name,
            model: job.model,
            created_at_ms: job.created_at_ms,
            attempt_count: job.attempt_count,
            job_uid: job.job_uid,
            job_generation: job.job_generation,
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

#[derive(Serialize)]
pub(super) struct TaskPage {
    items: Vec<Task>,
    next_cursor: Option<String>,
}

pub(super) async fn list_tasks(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path(id): Path<String>,
    Query(params): Query<super::tasks::TaskListParams>,
) -> Result<Json<TaskPage>, ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    if !state.clusters.contains_key(&id) {
        return Err(JobError::NotFound.into());
    }
    let query = super::tasks::parse_task_query(params)?;
    let page = state.jobs.list_tasks(&id, &user.subject, query).await?;
    Ok(Json(TaskPage {
        items: page
            .items
            .into_iter()
            .map(|item| item.task.into())
            .collect(),
        next_cursor: page.next_cursor,
    }))
}

#[derive(Serialize)]
pub(super) struct TaskDetailResponse {
    task: Task,
    allocation: TaskAllocation,
    attempts: Vec<TaskAttempt>,
    transitions: Vec<TaskTransition>,
    kubernetes: KubernetesIdentity,
}

#[derive(Serialize)]
struct TaskAllocation {
    node_id: Option<String>,
    resource_name: Option<String>,
    model: Option<String>,
    gpu_indices: Vec<u16>,
}
#[derive(Serialize)]
struct TaskAttempt {
    attempt: u16,
    node_id: Option<String>,
    started_at_ms: i64,
    ended_at_ms: Option<i64>,
    status: &'static str,
}
#[derive(Serialize)]
struct TaskTransition {
    from_status: Option<&'static str>,
    to_status: &'static str,
    changed_at_ms: i64,
    node_id: Option<String>,
    attempt: u16,
    failure_reason: Option<String>,
}
#[derive(Serialize)]
struct KubernetesIdentity {
    uid: Option<String>,
    generation: Option<i64>,
}

pub(super) async fn task_detail(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path((cluster, raw_id)): Path<(String, String)>,
) -> Result<Json<TaskDetailResponse>, ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    if !state.clusters.contains_key(&cluster) {
        return Err(JobError::NotFound.into());
    }
    let id = Uuid::parse_str(&raw_id).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidTaskId,
            "任务 ID 格式无效。",
        )
    })?;
    let detail = state.jobs.task_detail(&cluster, &user.subject, id).await?;
    Ok(Json(job_detail(detail)))
}

fn job_detail(detail: JobTaskDetail) -> TaskDetailResponse {
    let kubernetes = KubernetesIdentity {
        uid: detail.task.job_uid.clone(),
        generation: detail.task.job_generation,
    };
    TaskDetailResponse {
        allocation: TaskAllocation {
            node_id: detail.task.current_node.clone(),
            resource_name: detail.task.resource_name.clone(),
            model: detail.task.model.clone(),
            gpu_indices: Vec::new(),
        },
        task: detail.task.into(),
        attempts: detail
            .attempts
            .into_iter()
            .map(|attempt| TaskAttempt {
                attempt: attempt.attempt,
                node_id: attempt.node_id,
                started_at_ms: attempt.started_at_ms,
                ended_at_ms: attempt.ended_at_ms,
                status: job_status(attempt.status),
            })
            .collect(),
        transitions: detail
            .transitions
            .into_iter()
            .map(|transition| TaskTransition {
                from_status: transition.from_status.map(job_status),
                to_status: job_status(transition.to_status),
                changed_at_ms: transition.changed_at_ms,
                node_id: transition.node_id,
                attempt: transition.attempt,
                failure_reason: None,
            })
            .collect(),
        kubernetes,
    }
}

fn job_status(status: JobStatus) -> &'static str {
    match status {
        JobStatus::Queued => "QUEUED",
        JobStatus::Running => "RUNNING",
        JobStatus::Completed => "COMPLETED",
        JobStatus::Failed => "FAILED",
        JobStatus::Canceled => "CANCELED",
        JobStatus::Unknown => "UNKNOWN",
        JobStatus::Unconfirmed => "UNCONFIRMED",
        JobStatus::Canceling => "CANCELING",
    }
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

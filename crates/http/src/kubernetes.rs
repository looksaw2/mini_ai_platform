use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use platform_application::{
    identity::Identity,
    jobs::{JobError, JobStatus, JobView, Node, Workloads},
};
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
            JobError::JobReplaced => "集群中的 Job 已被替换，无法取消。",
            JobError::AlreadyFinished => "该 Kubernetes Job 已结束。",
            JobError::Unconfirmed => "Job 创建结果尚未确认，请用相同参数重试提交。",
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
    status: &'static str,
    current_node: Option<String>,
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
        };
        Self {
            id: job.id,
            name: job.name,
            gpu_count: job.gpu_count,
            status,
            current_node: None,
        }
    }
}

#[derive(Serialize)]
struct NodeView {
    name: String,
    total: u32,
}

impl From<Node> for NodeView {
    fn from(node: Node) -> Self {
        Self {
            name: node.name,
            total: node.total,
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
    name: String,
    gpu_count: i64,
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
    let (task, created) = workloads(&state, &id, &user)?
        .submit(&input.name, input.gpu_count, input.request_id)
        .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(Submitted { task: task.into() })))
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

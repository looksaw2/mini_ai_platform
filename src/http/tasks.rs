use axum::{
    Json,
    body::Bytes,
    extract::{Path, State, rejection::BytesRejection},
    http::StatusCode,
};
use serde::Serialize;
use serde_json::Value;

use super::error::{ApiError, ApiErrorCode};
use crate::{
    domain::{
        cluster::{FIXED_NODES, max_node_capacity},
        task::{EndDecision, FinishAction, Task, TaskId, TaskStatus, validate_submit},
    },
    store::PgStore,
};

#[derive(Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ApiTaskStatus {
    Queued,
    Running,
    Completed,
    Canceled,
}

#[derive(Serialize)]
pub(super) struct TaskView {
    id: String,
    name: String,
    gpu_count: u16,
    status: ApiTaskStatus,
    current_node: Option<&'static str>,
}

impl From<Task> for TaskView {
    fn from(task: Task) -> Self {
        let current_node = task.current_node().map(|node| node.as_str());
        Self {
            id: task.id.to_string(),
            name: task.name,
            gpu_count: task.gpu_count,
            status: match task.status {
                TaskStatus::Queued => ApiTaskStatus::Queued,
                TaskStatus::Running => ApiTaskStatus::Running,
                TaskStatus::Completed => ApiTaskStatus::Completed,
                TaskStatus::Canceled => ApiTaskStatus::Canceled,
            },
            current_node,
        }
    }
}

#[derive(Serialize)]
pub(super) struct SubmittedTask {
    task: TaskView,
}

pub(super) async fn submit(
    State(store): State<PgStore>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<SubmittedTask>), ApiError> {
    let body = body.map_err(|_| ApiError::invalid_json())?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| ApiError::invalid_json())?;
    let object = value.as_object().ok_or_else(ApiError::invalid_json)?;
    // Missing or wrongly typed fields use the domain's invalid empty/zero inputs.
    // This keeps the name-before-count validation order for malformed field pairs.
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let count = object
        .get("gpu_count")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let request = validate_submit(name, count, max_node_capacity(&FIXED_NODES))?;
    let task = store.submit(request).await?;
    Ok((
        StatusCode::CREATED,
        Json(SubmittedTask { task: task.into() }),
    ))
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum EndOutcome {
    Applied,
    AlreadyApplied,
}

#[derive(Serialize)]
pub(super) struct EndedTask {
    outcome: EndOutcome,
    task: TaskView,
}

pub(super) async fn complete(
    State(store): State<PgStore>,
    Path(id): Path<String>,
) -> Result<Json<EndedTask>, ApiError> {
    end(store, id, FinishAction::Complete).await
}

pub(super) async fn cancel(
    State(store): State<PgStore>,
    Path(id): Path<String>,
) -> Result<Json<EndedTask>, ApiError> {
    end(store, id, FinishAction::Cancel).await
}

async fn end(
    store: PgStore,
    id: String,
    action: FinishAction,
) -> Result<Json<EndedTask>, ApiError> {
    let id: TaskId = id.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidTaskId,
            "任务 ID 格式无效。",
        )
    })?;
    let result = store.end(id, action).await?;
    let task = TaskView::from(result.task);
    let outcome = match result.decision {
        EndDecision::Apply(_) => EndOutcome::Applied,
        EndDecision::AlreadyApplied => EndOutcome::AlreadyApplied,
        EndDecision::Conflict => return Err(ApiError::conflict(task)),
    };
    Ok(Json(EndedTask { outcome, task }))
}

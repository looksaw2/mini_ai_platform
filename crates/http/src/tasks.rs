use axum::{
    Json,
    body::Bytes,
    extract::{Path, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode},
};
use serde::Serialize;
use serde_json::Value;

use super::error::{ApiError, ApiErrorCode};
use platform_application::{
    StoreError,
    simulation::{SimulationStore, SubmitResult},
};
use platform_domain::task::{
    EndDecision, FinishAction, MAX_GPU_COUNT, Task, TaskId, TaskStatus, ValidatedSubmit,
    validate_submit,
};
use std::sync::Arc;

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
    current_node: Option<String>,
}

impl From<Task> for TaskView {
    fn from(task: Task) -> Self {
        let current_node = task.current_node().map(|node| node.to_string());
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
    State(store): State<Arc<dyn SimulationStore>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<SubmittedTask>), ApiError> {
    let key = submission_key(&headers)?;
    let body = body.map_err(|_| ApiError::invalid_json())?;
    let value = serde_json::from_slice::<Value>(&body).ok();
    let request = value
        .as_ref()
        .ok_or(StoreError::InvalidSubmissionJson)
        .and_then(parse_submission);
    let (status, task) = if let Some(key) = key {
        // Formatting and object field order do not change the parsed request.
        let canonical = value.map(|mut value| {
            value.sort_all_objects();
            value.to_string()
        });
        match store
            .submit_with_key(key, canonical.as_deref(), request)
            .await?
        {
            SubmitResult::Created(task) => (StatusCode::CREATED, task),
            SubmitResult::Replayed(task) => (StatusCode::OK, task),
        }
    } else {
        (StatusCode::CREATED, store.submit(request?).await?)
    };
    Ok((status, Json(SubmittedTask { task: task.into() })))
}

fn submission_key(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    let mut values = headers.get_all("idempotency-key").iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    first
        .to_str()
        .ok()
        .filter(|key| !key.trim().is_empty() && key.len() <= 255 && values.next().is_none())
        .map(Some)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                ApiErrorCode::InvalidIdempotencyKey,
                "Idempotency-Key 必须是一个非空标头，长度不能超过 255 字节。",
            )
        })
}

fn parse_submission(value: &Value) -> Result<ValidatedSubmit, StoreError> {
    let object = value.as_object().ok_or(StoreError::InvalidSubmissionJson)?;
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
    validate_submit(name, count, MAX_GPU_COUNT).map_err(StoreError::InvalidSubmission)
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
    State(store): State<Arc<dyn SimulationStore>>,
    Path(id): Path<String>,
) -> Result<Json<EndedTask>, ApiError> {
    end(store, id, FinishAction::Complete).await
}

pub(super) async fn cancel(
    State(store): State<Arc<dyn SimulationStore>>,
    Path(id): Path<String>,
) -> Result<Json<EndedTask>, ApiError> {
    end(store, id, FinishAction::Cancel).await
}

async fn end(
    store: Arc<dyn SimulationStore>,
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

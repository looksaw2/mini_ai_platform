use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

use super::tasks::TaskView;
use crate::{domain::task::InputError, store::StoreError};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum ApiErrorCode {
    InvalidJson,
    LoginRequired,
    Forbidden,
    InvalidLogin,
    IdentityUnavailable,
    InvalidNode,
    NodeNotFound,
    NodeInUse,
    QueueWouldStrand,
    ClusterUnavailable,
    InvalidTaskId,
    InvalidIdempotencyKey,
    IdempotencyKeyConflict,
    TaskNotFound,
    TaskStateConflict,
    InvalidName,
    InvalidGpuCount,
    GpuRequestExceedsNode,
    ServiceUnavailable,
    InternalError,
}

#[derive(Serialize)]
pub(super) struct ApiErrorBody {
    code: ApiErrorCode,
    message: &'static str,
    task: Option<TaskView>,
}

#[derive(Serialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

pub(super) struct ApiError {
    status: StatusCode,
    body: ApiErrorBody,
}

impl ApiError {
    pub fn new(status: StatusCode, code: ApiErrorCode, message: &'static str) -> Self {
        Self {
            status,
            body: ApiErrorBody {
                code,
                message,
                task: None,
            },
        }
    }

    pub fn conflict(task: TaskView) -> Self {
        let mut error = Self::new(
            StatusCode::CONFLICT,
            ApiErrorCode::TaskStateConflict,
            "当前任务状态不允许此操作。",
        );
        error.body.task = Some(task);
        error
    }

    pub fn invalid_json() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidJson,
            "请求体必须是有效的 JSON 对象。",
        )
    }
}

impl From<InputError> for ApiError {
    fn from(error: InputError) -> Self {
        let (code, message) = match error {
            InputError::InvalidName => (ApiErrorCode::InvalidName, "请输入任务名称。"),
            InputError::InvalidGpuCount => {
                (ApiErrorCode::InvalidGpuCount, "GPU 卡数必须为正整数。")
            }
            InputError::GpuRequestExceedsNode => (
                ApiErrorCode::GpuRequestExceedsNode,
                "申请的 GPU 卡数超过单节点容量。",
            ),
        };
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::InvalidSubmission(error) => return error.into(),
            StoreError::InvalidSubmissionJson => return Self::invalid_json(),
            StoreError::IdempotencyKeyConflict => {
                return Self::new(
                    StatusCode::CONFLICT,
                    ApiErrorCode::IdempotencyKeyConflict,
                    "此 Idempotency-Key 已用于不同的提交请求体。",
                );
            }
            _ => {}
        }
        if matches!(error, StoreError::NotFound) {
            return Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorCode::TaskNotFound,
                "未找到该任务。",
            );
        }
        if matches!(error, StoreError::Commit(_)) {
            return Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                ApiErrorCode::ServiceUnavailable,
                "未能确认数据库是否已提交。请刷新核对任务状态。",
            );
        }
        let unavailable = match &error {
            StoreError::Database(db) => match db {
                sqlx::Error::Io(_)
                | sqlx::Error::Tls(_)
                | sqlx::Error::PoolTimedOut
                | sqlx::Error::PoolClosed => true,
                sqlx::Error::Database(db) => db.code().is_some_and(|code| {
                    code.starts_with("08") || matches!(code.as_ref(), "57P01" | "57P02" | "57P03")
                }),
                _ => false,
            },
            _ => false,
        };
        if unavailable {
            return Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                ApiErrorCode::ServiceUnavailable,
                "服务暂时无法访问数据库。请刷新核对任务状态。",
            );
        }
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::InternalError,
            "服务未能处理请求。",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(ApiErrorEnvelope { error: self.body })).into_response()
    }
}

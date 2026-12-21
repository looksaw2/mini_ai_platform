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
use platform_domain::cluster::NodeId;
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct Capacity {
    capacity: u16,
}

fn admin(identity: Option<Extension<Identity>>) -> Result<(), ApiError> {
    if identity.is_some_and(|Extension(user)| user.admin) {
        Ok(())
    } else {
        Err(forbidden())
    }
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
) -> Result<StatusCode, ApiError> {
    store
        .change_node(&node_id(&name)?, capacity)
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
    change(store, name, Some(input.capacity)).await
}

pub(super) async fn remove(
    State(store): State<Arc<dyn SimulationStore>>,
    identity: Option<Extension<Identity>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    admin(identity)?;
    change(store, name, None).await
}

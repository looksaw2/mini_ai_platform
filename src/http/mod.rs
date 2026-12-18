use axum::{Router, routing::post};
use sqlx::PgPool;

use crate::store::PgStore;

mod error;
mod tasks;

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/api/v1/tasks", post(tasks::submit))
        .route("/api/v1/tasks/{id}/complete", post(tasks::complete))
        .route("/api/v1/tasks/{id}/cancel", post(tasks::cancel))
        .with_state(PgStore::new(pool))
}

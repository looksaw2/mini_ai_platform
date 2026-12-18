use axum::{
    Router,
    routing::{get, post},
};
use sqlx::PgPool;

use crate::store::PgStore;

mod error;
mod overview;
mod tasks;

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/api/v1/tasks", post(tasks::submit))
        .route("/api/v1/tasks/{id}/complete", post(tasks::complete))
        .route("/api/v1/tasks/{id}/cancel", post(tasks::cancel))
        .route("/api/v1/overview", get(overview::get))
        .with_state(PgStore::new(pool))
}

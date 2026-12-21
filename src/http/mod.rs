use axum::{
    Router,
    extract::FromRef,
    middleware,
    routing::{get, post, put},
};
use sqlx::PgPool;

use crate::store::PgStore;

mod auth;
mod error;
mod inventory;
mod kubernetes;
mod overview;
mod tasks;

#[derive(Clone)]
struct ConsoleState {
    pool: PgPool,
    oidc: Option<auth::Oidc>,
    clusters: kubernetes::Clusters,
}

impl FromRef<ConsoleState> for PgStore {
    fn from_ref(state: &ConsoleState) -> Self {
        Self::new(state.pool.clone())
    }
}

pub fn router(pool: PgPool) -> Router {
    build_router(ConsoleState {
        pool,
        oidc: None,
        clusters: Default::default(),
    })
}

pub fn configured_router(pool: PgPool) -> Result<Router, &'static str> {
    let oidc = auth::Oidc::from_env()?;
    let clusters = kubernetes::Clusters::from_env()?;
    if oidc.is_none() && std::env::var_os("KUBE_CLUSTERS_JSON").is_some() {
        return Err("KUBE_CLUSTERS_JSON requires OIDC configuration");
    }
    Ok(build_router(ConsoleState {
        pool,
        oidc,
        clusters,
    }))
}

fn build_router(state: ConsoleState) -> Router {
    Router::new()
        .route("/api/v1/tasks", post(tasks::submit))
        .route("/api/v1/tasks/{id}/complete", post(tasks::complete))
        .route("/api/v1/tasks/{id}/cancel", post(tasks::cancel))
        .route("/api/v1/overview", get(overview::get))
        .route(
            "/api/v1/nodes/{name}",
            put(inventory::put).delete(inventory::remove),
        )
        .route("/api/v1/clusters", get(kubernetes::list))
        .route("/api/v1/clusters/{id}/overview", get(kubernetes::overview))
        .route("/api/v1/clusters/{id}/tasks", post(kubernetes::submit))
        .route(
            "/api/v1/clusters/{id}/tasks/{job}/cancel",
            post(kubernetes::cancel),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_session,
        ))
        .route("/api/v1/auth/session", get(auth::session))
        .route("/api/v1/auth/login", get(auth::login))
        .route("/api/v1/auth/callback", get(auth::callback))
        .route("/api/v1/auth/logout", post(auth::logout))
        .with_state(state)
}

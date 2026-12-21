use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Router, middleware,
    routing::{get, post, put},
};
use platform_application::{
    jobs::{JobBackend, JobStore},
    simulation::SimulationStore,
};

mod auth;
mod catalog;
mod error;
mod inventory;
mod kubernetes;
mod overview;
mod tasks;

pub use auth::Authentication;
pub use catalog::{Cluster, ClusterKind};

pub struct RouterConfig {
    pub auth: Option<Authentication>,
    pub jobs: Arc<dyn JobStore>,
    pub simulations: BTreeMap<String, Arc<dyn SimulationStore>>,
    pub kubernetes: BTreeMap<String, Arc<dyn JobBackend>>,
    pub catalog: Vec<Cluster>,
    pub legacy_cluster: Option<String>,
    pub simulation_resource: Option<String>,
}

#[derive(Clone)]
struct ConsoleState {
    auth: Option<Arc<Authentication>>,
    jobs: Arc<dyn JobStore>,
    clusters: Arc<BTreeMap<String, Arc<dyn JobBackend>>>,
    catalog: Arc<[Cluster]>,
}

fn simulated_routes(
    store: Arc<dyn SimulationStore>,
    resource: Option<String>,
) -> Router<ConsoleState> {
    Router::new()
        .route("/tasks", post(tasks::submit))
        .route("/tasks/{id}/complete", post(tasks::complete))
        .route("/tasks/{id}/cancel", post(tasks::cancel))
        .route("/overview", get(overview::get))
        .route(
            "/nodes/{name}",
            put(inventory::put).delete(inventory::remove),
        )
        .route("/nodes", put(inventory::put_manifest))
        .layer(axum::Extension(tasks::SimulationResource(resource)))
        .with_state(store)
}

pub fn router(config: RouterConfig) -> Router {
    let state = ConsoleState {
        auth: config.auth.map(Arc::new),
        jobs: config.jobs,
        clusters: Arc::new(config.kubernetes),
        catalog: config.catalog.into(),
    };
    let mut router = Router::new()
        .route("/api/v1/clusters", get(catalog::list))
        .route("/api/v1/clusters/{id}/overview", get(kubernetes::overview))
        .route("/api/v1/clusters/{id}/tasks", post(kubernetes::submit))
        .route(
            "/api/v1/clusters/{id}/tasks/{job}/cancel",
            post(kubernetes::cancel),
        );

    for (id, store) in config.simulations {
        if config.legacy_cluster.as_deref() == Some(id.as_str()) {
            router = router.nest(
                "/api/v1",
                simulated_routes(store.clone(), config.simulation_resource.clone()),
            );
        }
        router = router.nest(
            &format!("/api/v1/clusters/{id}"),
            simulated_routes(store, config.simulation_resource.clone()),
        );
    }
    router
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

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Router, middleware,
    routing::{get, post, put},
};
use platform_application::{
    jobs::{JobBackend, JobStore},
    kubernetes_console::KubernetesConsoleBackend,
    simulation::SimulationStore,
};

mod auth;
mod catalog;
mod error;
mod health;
mod inventory;
mod kubernetes;
mod kubernetes_console;
mod overview;
mod tasks;

pub use auth::Authentication;
pub use catalog::{Cluster, ClusterKind};
pub use health::{HealthConfig, MetricsSource, ReadinessProbe};

pub struct RouterConfig {
    pub auth: Option<Authentication>,
    pub jobs: Arc<dyn JobStore>,
    pub simulations: BTreeMap<String, Arc<dyn SimulationStore>>,
    pub kubernetes: BTreeMap<String, Arc<dyn JobBackend>>,
    pub kubernetes_console: BTreeMap<String, Arc<dyn KubernetesConsoleBackend>>,
    pub catalog: Vec<Cluster>,
    pub legacy_cluster: Option<String>,
    pub simulation_resource: Option<String>,
    pub health: HealthConfig,
}

#[derive(Clone)]
struct ConsoleState {
    auth: Option<Arc<Authentication>>,
    jobs: Arc<dyn JobStore>,
    clusters: Arc<BTreeMap<String, Arc<dyn JobBackend>>>,
    kubernetes_console: Arc<BTreeMap<String, Arc<dyn KubernetesConsoleBackend>>>,
    catalog: Arc<[Cluster]>,
    health: HealthConfig,
    http_metrics: Arc<health::HttpMetrics>,
}

fn simulated_routes(
    store: Arc<dyn SimulationStore>,
    resource: Option<String>,
) -> Router<ConsoleState> {
    Router::new()
        .route("/tasks", post(tasks::submit).get(tasks::list))
        .route("/tasks/{id}", get(tasks::detail))
        .route("/tasks/{id}/complete", post(tasks::complete))
        .route("/tasks/{id}/cancel", post(tasks::cancel))
        .route("/overview", get(overview::get))
        .route(
            "/nodes/{name}",
            put(inventory::put).delete(inventory::remove),
        )
        .route("/nodes", put(inventory::put_manifest))
        .route(
            "/nodes/{name}/availability",
            put(inventory::set_availability),
        )
        .layer(axum::Extension(tasks::SimulationResource(resource)))
        .with_state(store)
}

pub fn router(config: RouterConfig) -> Router {
    let state = ConsoleState {
        auth: config.auth.map(Arc::new),
        jobs: config.jobs,
        clusters: Arc::new(config.kubernetes),
        kubernetes_console: Arc::new(config.kubernetes_console),
        catalog: config.catalog.into(),
        health: config.health,
        http_metrics: Arc::new(health::HttpMetrics::default()),
    };
    let mut router = Router::new()
        .route("/api/v1/clusters", get(catalog::list))
        .route("/api/v1/clusters/{id}/overview", get(kubernetes::overview))
        .route(
            "/api/v1/clusters/{id}/resources",
            get(kubernetes_console::resources),
        )
        .route(
            "/api/v1/clusters/{id}/pulses",
            get(kubernetes_console::pulses),
        )
        .route(
            "/api/v1/clusters/{id}/authorization",
            post(kubernetes_console::review_access),
        )
        .route(
            "/api/v1/clusters/{id}/authorization/rules",
            post(kubernetes_console::review_rules),
        )
        .route(
            "/api/v1/clusters/{id}/resources/{group}/{version}/{resource}",
            get(kubernetes_console::list_resources).put(kubernetes_console::apply_resource),
        )
        .route(
            "/api/v1/clusters/{id}/watch/{group}/{version}/{resource}",
            get(kubernetes_console::watch_resources),
        )
        .route(
            "/api/v1/clusters/{id}/resources/{group}/{version}/{resource}/{name}",
            get(kubernetes_console::get_resource).delete(kubernetes_console::delete_resource),
        )
        .route(
            "/api/v1/clusters/{id}/resources/{group}/{version}/{resource}/{name}/xray",
            get(kubernetes_console::xray_resource),
        )
        .route(
            "/api/v1/clusters/{id}/resources/{group}/{version}/{resource}/{name}/used-by",
            get(kubernetes_console::used_by_resource),
        )
        .route(
            "/api/v1/clusters/{id}/resources/core/v1/nodes/{name}/scheduling",
            put(kubernetes_console::set_node_scheduling),
        )
        .route(
            "/api/v1/clusters/{id}/nodes/{name}/drain",
            post(kubernetes_console::drain_node),
        )
        .route(
            "/api/v1/clusters/{id}/pods/{namespace}/{name}/logs",
            get(kubernetes_console::pod_logs),
        )
        .route(
            "/api/v1/clusters/{id}/pods/{namespace}/{name}/remote/{mode}",
            get(kubernetes_console::remote_command),
        )
        .route(
            "/api/v1/clusters/{id}/{kind}/{namespace}/{name}/port-forward/{port}",
            get(kubernetes_console::port_forward),
        )
        .route(
            "/api/v1/clusters/{id}/{kind}/{namespace}/{name}/port-forward/{port}/http",
            get(kubernetes_console::port_forward_http)
                .post(kubernetes_console::port_forward_http)
                .put(kubernetes_console::port_forward_http)
                .patch(kubernetes_console::port_forward_http)
                .delete(kubernetes_console::port_forward_http),
        )
        .route(
            "/api/v1/clusters/{id}/tasks",
            get(kubernetes::list_tasks).post(kubernetes::submit),
        )
        .route(
            "/api/v1/clusters/{id}/tasks/{job}",
            get(kubernetes::task_detail),
        )
        .route(
            "/api/v1/clusters/{id}/tasks/{job}/cancel",
            post(kubernetes::cancel),
        )
        .route(
            "/api/v1/clusters/{id}/tasks/{job}/replay",
            post(kubernetes::replay_dead),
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
    let router = router
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_session,
        ))
        .route("/api/v1/auth/session", get(auth::session))
        .route("/api/v1/auth/login", get(auth::login))
        .route("/api/v1/auth/callback", get(auth::callback))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/livez", get(health::livez))
        .route("/readyz", get(health::readyz));
    let router = if state.health.metrics_enabled {
        router.route(&state.health.metrics_path, get(health::metrics))
    } else {
        router
    };
    router
        .layer(middleware::from_fn_with_state(
            state.clone(),
            health::track_requests,
        ))
        .with_state(state)
}

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Router, middleware,
    routing::{get, post, put},
};
use sqlx::{PgPool, postgres::PgConnectOptions};

use crate::store::{self, PgStore};

mod auth;
mod catalog;
mod error;
mod inventory;
mod kubernetes;
mod overview;
mod tasks;

use catalog::{Cluster, ClusterKind, Simulation};

#[derive(Clone)]
struct ConsoleState {
    pool: PgPool,
    oidc: Option<auth::Oidc>,
    clusters: kubernetes::Clusters,
    catalog: Arc<[Cluster]>,
}

pub fn router(pool: PgPool) -> Router {
    let catalog = vec![Cluster {
        id: "simulation".into(),
        label: "模拟集群".into(),
        kind: ClusterKind::Simulation,
        provider: None,
        region: None,
    }];
    let simulations = BTreeMap::from([("simulation".to_owned(), PgStore::new(pool.clone()))]);
    build_router(
        ConsoleState {
            pool,
            oidc: None,
            clusters: Default::default(),
            catalog: catalog.into(),
        },
        simulations,
    )
}

pub async fn configured_router(
    pool: PgPool,
    database: PgConnectOptions,
    default_schema: &str,
) -> Result<Router, &'static str> {
    let oidc = auth::Oidc::from_env()?;
    let clusters = kubernetes::Clusters::from_env()?;
    if oidc.is_none() && !clusters.is_empty() {
        return Err("KUBE_CLUSTERS_JSON requires OIDC configuration");
    }
    let definitions = Simulation::from_env(default_schema)?;
    if clusters
        .catalog()
        .any(|cluster| definitions.contains_key(&cluster.id))
    {
        return Err("duplicate cluster ID in SIM_CLUSTERS_JSON and KUBE_CLUSTERS_JSON");
    }
    let bind_explicit_inventory = std::env::var_os("SIM_CLUSTERS_JSON").is_some();
    let mut simulations = BTreeMap::new();
    let mut catalog = Vec::new();

    for (id, definition) in definitions {
        let simulation_pool = if definition.schema == default_schema {
            pool.clone()
        } else {
            store::connect(database.clone(), &definition.schema)
                .await
                .map_err(|_| "SIM_CLUSTERS_JSON: could not open or migrate configured schema")?
        };
        let store = PgStore::new(simulation_pool);
        store.bind_simulation(&id, definition.initial_nodes.as_ref(), bind_explicit_inventory).await
            .map_err(|_| "SIM_CLUSTERS_JSON: schema is bound to another cluster or its inventory could not be initialized")?;
        catalog.push(Cluster {
            id: id.clone(),
            label: definition.label,
            kind: ClusterKind::Simulation,
            provider: definition.provider,
            region: definition.region,
        });
        simulations.insert(id, store);
    }
    catalog.extend(clusters.catalog());
    Ok(build_router(
        ConsoleState {
            pool,
            oidc,
            clusters,
            catalog: catalog.into(),
        },
        simulations,
    ))
}

fn simulated_routes(store: PgStore) -> Router<ConsoleState> {
    Router::new()
        .route("/tasks", post(tasks::submit))
        .route("/tasks/{id}/complete", post(tasks::complete))
        .route("/tasks/{id}/cancel", post(tasks::cancel))
        .route("/overview", get(overview::get))
        .route(
            "/nodes/{name}",
            put(inventory::put).delete(inventory::remove),
        )
        .with_state(store)
}

fn build_router(state: ConsoleState, simulations: BTreeMap<String, PgStore>) -> Router {
    let mut router = Router::new()
        .route("/api/v1/clusters", get(catalog::list))
        .route("/api/v1/clusters/{id}/overview", get(kubernetes::overview))
        .route("/api/v1/clusters/{id}/tasks", post(kubernetes::submit))
        .route(
            "/api/v1/clusters/{id}/tasks/{job}/cancel",
            post(kubernetes::cancel),
        );
    for (id, store) in simulations {
        if id == "simulation" {
            router = router.nest("/api/v1", simulated_routes(store.clone()));
        }
        router = router.nest(&format!("/api/v1/clusters/{id}"), simulated_routes(store));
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

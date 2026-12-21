use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    sync::Arc,
    time::Duration,
};

use platform_application::{jobs::JobBackend, simulation::SimulationStore};
use platform_domain::{cluster::NodeId, task::MAX_GPU_COUNT};
use platform_http::{Authentication, Cluster, ClusterKind, RouterConfig};
use platform_kubernetes::{Kubernetes, KubernetesConfig};
use platform_oidc::{OidcConfig, OidcProvider, endpoint};
use platform_postgres::{
    PgJobs, PgSessions, PgStore, PoolSettings, connect_with_settings, valid_schema_name,
};
use serde::Deserialize;
use sqlx::{PgPool, postgres::PgConnectOptions};
use url::Url;

use crate::config::positive_env;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Simulation {
    label: String,
    schema: String,
    provider: Option<String>,
    region: Option<String>,
    initial_nodes: Option<BTreeMap<String, u16>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RealCluster {
    label: String,
    provider: Option<String>,
    region: Option<String>,
    api_url: Url,
    namespace: String,
    gpu_resource: String,
    job_image: String,
    job_command: Option<Vec<String>>,
    job_args: Option<Vec<String>>,
    request_timeout_seconds: Option<u32>,
    #[serde(default)]
    job_backoff_limit: i32,
    token_env: String,
    ca_pem_env: Option<String>,
}

fn cluster_definitions<T: serde::de::DeserializeOwned>(
    name: &'static str,
    invalid: &'static str,
) -> Result<BTreeMap<String, T>, &'static str> {
    match env::var(name) {
        Ok(value) => serde_json::from_str(&value).map_err(|_| invalid),
        Err(env::VarError::NotPresent) => Ok(BTreeMap::new()),
        Err(_) => Err(invalid),
    }
}

fn simulations() -> Result<BTreeMap<String, Simulation>, &'static str> {
    let entries =
        cluster_definitions::<Simulation>("SIM_CLUSTERS_JSON", "invalid SIM_CLUSTERS_JSON")?;
    let mut schemas = BTreeSet::new();
    for (id, entry) in &entries {
        if id.parse::<NodeId>().is_err()
            || entry.label.trim().is_empty()
            || !valid_schema_name(&entry.schema)
            || !schemas.insert(entry.schema.as_str())
            || entry.initial_nodes.as_ref().is_some_and(|nodes| {
                nodes.iter().any(|(name, &capacity)| {
                    name.parse::<NodeId>().is_err() || capacity == 0 || capacity > MAX_GPU_COUNT
                })
            })
        {
            return Err("invalid cluster, schema or initial_nodes in SIM_CLUSTERS_JSON");
        }
    }
    Ok(entries)
}

type Backends = BTreeMap<String, Arc<dyn JobBackend>>;

fn kubernetes() -> Result<(Vec<Cluster>, Backends), &'static str> {
    let mut catalog = Vec::new();
    let mut backends = Backends::new();
    if env::var_os("KUBE_CLUSTERS_JSON").is_none() {
        return Ok((catalog, backends));
    }
    let entries =
        cluster_definitions::<RealCluster>("KUBE_CLUSTERS_JSON", "invalid KUBE_CLUSTERS_JSON")?;
    let default_timeout = positive_env("KUBE_HTTP_TIMEOUT_SECONDS", 10)?;
    let invalid = "invalid cluster entry in KUBE_CLUSTERS_JSON";
    for (id, entry) in entries {
        if id.parse::<NodeId>().is_err() || entry.label.trim().is_empty() {
            return Err(invalid);
        }
        let token = env::var(&entry.token_env)
            .ok()
            .filter(|token| !token.trim().is_empty())
            .ok_or("missing Kubernetes token environment value")?;
        let ca = entry
            .ca_pem_env
            .map(env::var)
            .transpose()
            .map_err(|_| "missing Kubernetes CA environment value")?;
        let config = KubernetesConfig {
            api_url: entry.api_url,
            namespace: entry.namespace,
            gpu_resource: entry.gpu_resource,
            job_image: entry.job_image,
            job_command: entry.job_command,
            job_args: entry.job_args,
            job_backoff_limit: entry.job_backoff_limit,
            request_timeout: Duration::from_secs(u64::from(
                entry.request_timeout_seconds.unwrap_or(default_timeout),
            )),
        };
        let backend = Kubernetes::new(config, token, ca.as_deref())?;
        catalog.push(Cluster {
            id: id.clone(),
            label: entry.label,
            kind: ClusterKind::Kubernetes,
            provider: entry.provider,
            region: entry.region,
        });
        backends.insert(id, Arc::new(backend));
    }
    Ok((catalog, backends))
}

fn authentication(pool: &PgPool) -> Result<Option<Authentication>, &'static str> {
    let issuer = match env::var("OIDC_ISSUER_URL") {
        Ok(issuer) if !issuer.is_empty() => issuer,
        Ok(_) | Err(env::VarError::NotPresent) => {
            if ["OIDC_CLIENT_ID", "OIDC_CLIENT_SECRET", "OIDC_ADMIN_GROUP"]
                .iter()
                .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
            {
                return Err("OIDC_ISSUER_URL is required when OIDC client settings are present");
            }
            return Ok(None);
        }
        Err(_) => return Err("OIDC_ISSUER_URL must be UTF-8"),
    };
    let required = |name| {
        env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or(name)
    };
    let public = endpoint(&required("APP_PUBLIC_URL")?)
        .filter(|url| url.path() == "/")
        .ok_or("invalid APP_PUBLIC_URL")?;
    let groups_claim = match env::var("OIDC_GROUPS_CLAIM") {
        Ok(value) if !value.trim().is_empty() => value,
        Err(env::VarError::NotPresent) => "groups".into(),
        _ => return Err("OIDC_GROUPS_CLAIM"),
    };
    let provider = OidcProvider::new(OidcConfig {
        issuer,
        client_id: required("OIDC_CLIENT_ID")?,
        client_secret: required("OIDC_CLIENT_SECRET")?,
        redirect_url: public
            .join("api/v1/auth/callback")
            .map_err(|_| "invalid APP_PUBLIC_URL")?,
        admin_group: required("OIDC_ADMIN_GROUP")?,
        groups_claim,
        timeout: Duration::from_secs(u64::from(positive_env("OIDC_HTTP_TIMEOUT_SECONDS", 10)?)),
    })?;
    Ok(Some(Authentication {
        provider: Arc::new(provider),
        sessions: Arc::new(PgSessions::new(pool.clone())),
        origin: public.origin().ascii_serialization(),
        secure: public.scheme() == "https",
        login_ttl: positive_env("OIDC_LOGIN_TTL_SECONDS", 600)?,
        session_ttl: positive_env("OIDC_SESSION_TTL_SECONDS", 3600)?,
    }))
}

fn optional_env(name: &'static str) -> Result<Option<String>, &'static str> {
    match env::var(name) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        _ => Err(name),
    }
}

pub async fn router(
    pool: PgPool,
    database: PgConnectOptions,
    default_schema: &str,
    settings: PoolSettings,
) -> Result<axum::Router, &'static str> {
    let auth = authentication(&pool)?;
    let (real_catalog, kubernetes) = kubernetes()?;
    if auth.is_none() && !kubernetes.is_empty() {
        return Err("KUBE_CLUSTERS_JSON requires OIDC configuration");
    }
    let definitions = simulations()?;
    if kubernetes.keys().any(|id| definitions.contains_key(id)) {
        return Err("duplicate cluster ID in SIM_CLUSTERS_JSON and KUBE_CLUSTERS_JSON");
    }
    let legacy_cluster = optional_env("SIM_LEGACY_CLUSTER_ID")?;
    if legacy_cluster
        .as_ref()
        .is_some_and(|id| !definitions.contains_key(id))
    {
        return Err("SIM_LEGACY_CLUSTER_ID must name a configured simulation");
    }
    let default_cluster = optional_env("DEFAULT_CLUSTER_ID")?;
    if default_cluster
        .as_ref()
        .is_some_and(|id| !definitions.contains_key(id) && !kubernetes.contains_key(id))
    {
        return Err("DEFAULT_CLUSTER_ID must name a configured cluster");
    }

    let mut simulations = BTreeMap::<String, Arc<dyn SimulationStore>>::new();
    let mut catalog = Vec::new();
    for (id, definition) in definitions {
        let simulation_pool = if definition.schema == default_schema {
            pool.clone()
        } else {
            connect_with_settings(database.clone(), &definition.schema, settings)
                .await
                .map_err(|_| "SIM_CLUSTERS_JSON: could not open or migrate configured schema")?
        };
        let store = PgStore::new(simulation_pool);
        store.bind_simulation(&id, definition.initial_nodes.as_ref()).await
            .map_err(|_| "SIM_CLUSTERS_JSON: schema is bound to another cluster or its inventory could not be initialized")?;
        catalog.push(Cluster {
            id: id.clone(),
            label: definition.label,
            kind: ClusterKind::Simulation,
            provider: definition.provider,
            region: definition.region,
        });
        simulations.insert(id, Arc::new(store));
    }
    catalog.extend(real_catalog);
    if let Some(preferred) = default_cluster {
        catalog.sort_by_key(|cluster| cluster.id != preferred);
    }
    Ok(platform_http::router(RouterConfig {
        auth,
        jobs: Arc::new(PgJobs::new(pool)),
        simulations,
        kubernetes,
        catalog,
        legacy_cluster,
    }))
}

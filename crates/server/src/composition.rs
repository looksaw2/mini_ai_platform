use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use platform_application::{
    jobs::{JobBackend, JobStore, OutboxSettings, Workloads},
    kubernetes_console::KubernetesConsoleBackend,
    metrics::PlatformMetricsSnapshot,
    simulation::SimulationStore,
};
use platform_domain::{
    cluster::{NodeId, NodeLocation},
    task::MAX_GPU_COUNT,
};
use platform_http::{
    Authentication, Cluster, ClusterKind, HealthConfig, MetricsSource, ReadinessProbe, RouterConfig,
};
use platform_kubernetes::{Kubernetes, KubernetesConfig};
use platform_oidc::{OidcConfig, OidcProvider, endpoint};
use platform_postgres::{
    PgJobs, PgSessions, PgStore, SchedulerConcurrencyStrategy, connect_with_settings,
    valid_schema_name,
};
use serde::Deserialize;
use sqlx::{PgPool, postgres::PgConnectOptions};
use url::Url;

use crate::config::positive_env;

struct PgReadinessProbe {
    pool: PgPool,
    timeout: Duration,
}

#[async_trait]
impl ReadinessProbe for PgReadinessProbe {
    async fn database_ready(&self) -> bool {
        tokio::time::timeout(
            self.timeout,
            sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&self.pool),
        )
        .await
        .is_ok_and(|result| result.is_ok())
    }
}

struct PlatformMetricsProvider {
    jobs: Arc<PgJobs>,
    simulations: BTreeMap<String, Arc<dyn SimulationStore>>,
    kubernetes: BTreeMap<String, Arc<dyn JobBackend>>,
    catalog: Vec<Cluster>,
}

#[async_trait]
impl MetricsSource for PlatformMetricsProvider {
    async fn snapshot(&self) -> Result<PlatformMetricsSnapshot, ()> {
        let mut result = PlatformMetricsSnapshot::default();
        for cluster in &self.catalog {
            let mut metrics = if let Some(simulation) = self.simulations.get(&cluster.id) {
                simulation.metrics(&cluster.id).await.map_err(|_| ())?
            } else {
                self.jobs.metrics(&cluster.id).await.map_err(|_| ())?
            };
            if let Some(backend) = self.kubernetes.get(&cluster.id) {
                metrics.gpu = backend.gpu_usage().await.map_err(|_| ())?;
            }
            result.clusters.push(metrics);
        }
        Ok(result)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Simulation {
    label: String,
    schema: String,
    provider: Option<String>,
    region: Option<String>,
    initial_nodes: Option<BTreeMap<String, u16>>,
    node_locations: Option<BTreeMap<String, LocationDefinition>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocationDefinition {
    label: String,
    region: Option<String>,
    zone: Option<String>,
    latitude: f64,
    longitude: f64,
}

impl LocationDefinition {
    fn convert(&self) -> Option<NodeLocation> {
        if self.label.trim().is_empty()
            || self.label.trim().len() > 128
            || !self.latitude.is_finite()
            || !(-90.0..=90.0).contains(&self.latitude)
            || !self.longitude.is_finite()
            || !(-180.0..=180.0).contains(&self.longitude)
        {
            return None;
        }
        Some(NodeLocation {
            label: self.label.trim().to_owned(),
            region: self
                .region
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            zone: self
                .zone
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            latitude_microdegrees: Some((self.latitude * 1_000_000.0).round() as i32),
            longitude_microdegrees: Some((self.longitude * 1_000_000.0).round() as i32),
        })
    }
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
    scheduler_name: Option<String>,
    job_image: String,
    job_command: Option<Vec<String>>,
    job_args: Option<Vec<String>>,
    request_timeout_seconds: Option<u32>,
    #[serde(default)]
    job_backoff_limit: i32,
    #[serde(default)]
    gpu_workload_controller: bool,
    #[serde(default)]
    read_only: bool,
    token_env: String,
    ca_pem_env: Option<String>,
    node_locations: Option<BTreeMap<String, LocationDefinition>>,
    #[serde(default)]
    resource_aliases: BTreeMap<String, String>,
    #[serde(default)]
    resource_columns:
        BTreeMap<String, Vec<platform_application::kubernetes_console::ResourceColumn>>,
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

fn valid_kubernetes_node_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
        })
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
            || entry.node_locations.as_ref().is_some_and(|locations| {
                locations.iter().any(|(name, location)| {
                    name.parse::<NodeId>().is_err() || location.convert().is_none()
                })
            })
            || entry
                .initial_nodes
                .as_ref()
                .zip(entry.node_locations.as_ref())
                .is_some_and(|(nodes, locations)| {
                    locations.keys().any(|name| !nodes.contains_key(name))
                })
        {
            return Err("invalid cluster, schema or initial_nodes in SIM_CLUSTERS_JSON");
        }
    }
    Ok(entries)
}

type Backends = BTreeMap<String, Arc<dyn JobBackend>>;
type ConsoleBackends = BTreeMap<String, Arc<dyn KubernetesConsoleBackend>>;

fn kubernetes(
    refresh_interval_ms: u32,
) -> Result<(Vec<Cluster>, Backends, ConsoleBackends), &'static str> {
    let mut catalog = Vec::new();
    let mut backends = Backends::new();
    let mut console_backends = ConsoleBackends::new();
    if env::var_os("KUBE_CLUSTERS_JSON").is_none() {
        return Ok((catalog, backends, console_backends));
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
        let node_locations = entry
            .node_locations
            .as_ref()
            .map(|locations| {
                locations
                    .iter()
                    .map(|(name, value)| {
                        if !valid_kubernetes_node_name(name) {
                            return Err(invalid);
                        }
                        value
                            .convert()
                            .map(|location| (name.clone(), location))
                            .ok_or(invalid)
                    })
                    .collect::<Result<BTreeMap<_, _>, _>>()
            })
            .transpose()?;
        let default_namespace = entry.namespace.clone();
        let config = KubernetesConfig {
            api_url: entry.api_url,
            namespace: entry.namespace,
            gpu_resource: entry.gpu_resource.clone(),
            scheduler_name: entry.scheduler_name,
            job_image: entry.job_image,
            job_command: entry.job_command,
            job_args: entry.job_args,
            job_backoff_limit: entry.job_backoff_limit,
            gpu_workload_controller: entry.gpu_workload_controller,
            read_only: entry.read_only,
            node_locations: node_locations.unwrap_or_default(),
            resource_aliases: entry.resource_aliases,
            resource_columns: entry.resource_columns,
            request_timeout: Duration::from_secs(u64::from(
                entry.request_timeout_seconds.unwrap_or(default_timeout),
            )),
        };
        let backend = Arc::new(Kubernetes::new(config, token, ca.as_deref())?);
        catalog.push(Cluster {
            id: id.clone(),
            label: entry.label,
            kind: ClusterKind::Kubernetes,
            provider: entry.provider,
            region: entry.region,
            default_namespace: Some(default_namespace),
            read_only: entry.read_only,
            refresh_interval_ms,
            gpu_resource: Some(entry.gpu_resource),
        });
        backends.insert(id.clone(), backend.clone() as Arc<dyn JobBackend>);
        console_backends.insert(id, backend as Arc<dyn KubernetesConsoleBackend>);
    }
    Ok((catalog, backends, console_backends))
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
    config: &crate::config::AppConfig,
) -> Result<axum::Router, &'static str> {
    let auth = authentication(&pool)?;
    let (real_catalog, kubernetes, kubernetes_console) = kubernetes(config.refresh_interval_ms)?;
    if auth.is_none() && !kubernetes.is_empty() {
        return Err("KUBE_CLUSTERS_JSON requires OIDC configuration");
    }
    let definitions = simulations()?;
    let reconcile_interval = Duration::from_millis(u64::from(positive_env(
        "SCHEDULER_RECONCILE_INTERVAL_MS",
        100,
    )?));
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
        let simulation_pool = if definition.schema == config.db_schema {
            pool.clone()
        } else {
            connect_with_settings(database.clone(), &definition.schema, config.pool)
                .await
                .map_err(|_| "SIM_CLUSTERS_JSON: could not open or migrate configured schema")?
        };
        let store = PgStore::with_settings(simulation_pool, config.scheduler);
        let node_locations = definition
            .node_locations
            .as_ref()
            .map(|locations| {
                locations
                    .iter()
                    .map(|(name, value)| {
                        value
                            .convert()
                            .map(|location| (name.clone(), location))
                            .ok_or("invalid node_locations")
                    })
                    .collect::<Result<BTreeMap<_, _>, _>>()
            })
            .transpose()?;
        store.bind_simulation(
            &id,
            definition.initial_nodes.as_ref(),
            node_locations.as_ref(),
            config.simulation_resource.as_deref(),
        ).await
            .map_err(|_| "SIM_CLUSTERS_JSON: schema is bound to another cluster or its inventory could not be initialized")?;
        // A policy change may unblock tasks even if the next request is a read.
        store
            .reconcile_pending()
            .await
            .map_err(|_| "SIM_CLUSTERS_JSON: initial scheduling failed")?;
        if config.scheduler.concurrency != SchedulerConcurrencyStrategy::Global
            || config.scheduler.task_duration_ms.is_some()
        {
            let reconciler = store.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(reconcile_interval).await;
                    if let Err(error) = reconciler.reconcile_pending().await {
                        eprintln!("scheduler queue reconciliation failed: {error:?}");
                    }
                }
            });
        }
        catalog.push(Cluster {
            id: id.clone(),
            label: definition.label,
            kind: ClusterKind::Simulation,
            provider: definition.provider,
            region: definition.region,
            default_namespace: None,
            read_only: false,
            refresh_interval_ms: config.refresh_interval_ms,
            gpu_resource: config.simulation_resource.clone(),
        });
        simulations.insert(id, Arc::new(store));
    }
    catalog.extend(real_catalog);
    if let Some(preferred) = default_cluster {
        catalog.sort_by_key(|cluster| cluster.id != preferred);
    }
    let outbox_interval = Duration::from_millis(u64::from(positive_env(
        "KUBE_OUTBOX_RECONCILE_INTERVAL_MS",
        500,
    )?));
    let outbox_settings = OutboxSettings {
        lease_ms: positive_env("KUBE_OUTBOX_LEASE_MS", 30_000)?,
        max_attempts: positive_env("KUBE_OUTBOX_MAX_ATTEMPTS", 8)?,
        retry_base_ms: positive_env("KUBE_OUTBOX_RETRY_BASE_MS", 1_000)?,
        retry_max_ms: positive_env("KUBE_OUTBOX_RETRY_MAX_MS", 300_000)?,
    };
    if outbox_settings.retry_max_ms < outbox_settings.retry_base_ms {
        return Err("KUBE_OUTBOX_RETRY_MAX_MS must be at least KUBE_OUTBOX_RETRY_BASE_MS");
    }
    let jobs = Arc::new(PgJobs::new(pool.clone()));
    for (cluster, backend) in &kubernetes {
        let cluster = cluster.clone();
        let backend = backend.clone();
        let jobs = jobs.clone();
        tokio::spawn(async move {
            loop {
                let workloads = Workloads {
                    store: jobs.as_ref(),
                    backend: backend.as_ref(),
                    cluster: &cluster,
                    owner: "",
                };
                match workloads.reconcile_once(outbox_settings).await {
                    Ok(true) => continue,
                    Ok(false) => tokio::time::sleep(outbox_interval).await,
                    Err(error) => {
                        eprintln!("Kubernetes outbox reconciliation failed: {error:?}");
                        tokio::time::sleep(outbox_interval).await;
                    }
                }
            }
        });
    }
    let readiness = Arc::new(PgReadinessProbe {
        pool: pool.clone(),
        timeout: Duration::from_millis(u64::from(config.health_db_timeout_ms)),
    });
    let metric_source = Arc::new(PlatformMetricsProvider {
        jobs: jobs.clone(),
        simulations: simulations.clone(),
        kubernetes: kubernetes.clone(),
        catalog: catalog.clone(),
    });
    let health = HealthConfig::new(
        readiness,
        metric_source,
        config.metrics_enabled,
        config.metrics_path.clone(),
        config.metrics_max_gpu_series,
    );
    Ok(platform_http::router(RouterConfig {
        auth,
        jobs,
        simulations,
        kubernetes,
        kubernetes_console,
        catalog,
        legacy_cluster,
        simulation_resource: config.simulation_resource.clone(),
        health,
    }))
}

#![allow(dead_code)]

use std::{env, future::Future, time::Duration};

use sqlx::PgPool;
use uuid::Uuid;

pub async fn with_empty_database<Test, Run>(test: Test)
where
    Test: FnOnce(String, String) -> Run + Send + 'static,
    Run: Future<Output = ()> + Send + 'static,
{
    let url = env::var("TEST_DATABASE_URL").expect("set TEST_DATABASE_URL to a dedicated database");
    let admin = PgPool::connect(&url)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to TEST_DATABASE_URL"));
    let schema = format!("test_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .expect("create unique test schema");
    let result = tokio::spawn(test(url, schema.clone())).await;
    let application_name_prefix = format!("{schema}_");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let active: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE left(application_name, char_length($1)) = $1",
            )
            .bind(&application_name_prefix)
            .fetch_one(&admin)
            .await
            .expect("check for remaining API test database sessions");
            if active == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("API test database sessions should exit before dropping the test schema");
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .expect("drop test schema");
    admin.close().await;
    if let Err(error) = result {
        if error.is_panic() {
            std::panic::resume_unwind(error.into_panic());
        }
        panic!("test task canceled");
    }
}

pub async fn with_database<Test, Run>(test: Test)
where
    Test: FnOnce(String, String) -> Run + Send + 'static,
    Run: Future<Output = ()> + Send + 'static,
{
    with_empty_database(move |url, schema| async move {
        let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
            .await
            .unwrap();
        sqlx::query("INSERT INTO nodes (id, capacity) VALUES ('node-a', 4), ('node-b', 2)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO simulated_gpus (node_id, gpu_index)
             SELECT nodes.id, slots.gpu_index::SMALLINT
             FROM nodes
             CROSS JOIN LATERAL generate_series(0, nodes.capacity::INTEGER - 1) AS slots(gpu_index)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        test(url, schema).await;
    })
    .await;
}

pub fn simulation_fixture(schema: &str) -> String {
    serde_json::json!({ "simulation": { "label": "测试模拟集群", "schema": schema } }).to_string()
}

pub fn simulation_router(pool: PgPool) -> axum::Router {
    simulation_router_with_controls(pool).0
}

pub fn simulation_router_with_controls(
    pool: PgPool,
) -> (
    axum::Router,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    simulation_router_with_metrics(pool, true, "/metrics")
}

pub fn simulation_router_with_metrics(
    pool: PgPool,
    metrics_enabled: bool,
    metrics_path: &str,
) -> (
    axum::Router,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use async_trait::async_trait;
    use platform_application::{
        jobs::JobStore, metrics::PlatformMetricsSnapshot, simulation::SimulationStore,
    };
    use platform_http::{
        Cluster, ClusterKind, HealthConfig, MetricsSource, ReadinessProbe, RouterConfig,
    };
    use platform_postgres::{PgJobs, PgStore};
    use std::{collections::BTreeMap, sync::Arc};

    struct Probe(PgPool, Arc<std::sync::atomic::AtomicBool>);
    #[async_trait]
    impl ReadinessProbe for Probe {
        async fn database_ready(&self) -> bool {
            self.1.load(std::sync::atomic::Ordering::Acquire)
                && sqlx::query_scalar::<_, i32>("SELECT 1")
                    .fetch_one(&self.0)
                    .await
                    .is_ok()
        }
    }

    struct Metrics(Arc<dyn SimulationStore>, Arc<PgJobs>);
    #[async_trait]
    impl MetricsSource for Metrics {
        async fn snapshot(&self) -> Result<PlatformMetricsSnapshot, ()> {
            let simulation = self.0.metrics("simulation").await.map_err(|_| ())?;
            let mut remote = self.1.metrics("remote").await.map_err(|_| ())?;
            for gpu in &mut remote.gpu {
                if gpu.resource_name == "unspecified" {
                    gpu.resource_name = "nvidia.com/gpu".into();
                }
            }
            Ok(PlatformMetricsSnapshot {
                clusters: vec![simulation, remote],
            })
        }
    }

    let id = "simulation".to_owned();
    let store = Arc::new(PgStore::new(pool.clone())) as Arc<dyn SimulationStore>;
    let simulations = BTreeMap::from([(id.clone(), store.clone())]);
    let simulated_database_available = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let jobs = Arc::new(PgJobs::new(pool.clone()));
    let health = HealthConfig::new(
        Arc::new(Probe(pool.clone(), simulated_database_available.clone())),
        Arc::new(Metrics(store, jobs.clone())),
        metrics_enabled,
        metrics_path.into(),
        32,
    );
    let startup_ready = health.startup_ready.clone();
    let router = platform_http::router(RouterConfig {
        auth: None,
        jobs,
        simulations,
        kubernetes: BTreeMap::new(),
        kubernetes_console: BTreeMap::new(),
        catalog: vec![
            Cluster {
                id: id.clone(),
                label: "测试模拟集群".to_owned(),
                kind: ClusterKind::Simulation,
                refresh_interval_ms: 0,
                gpu_resource: None,
                provider: None,
                region: None,
                default_namespace: None,
                read_only: false,
            },
            Cluster {
                id: "remote".into(),
                label: "测试远程集群".into(),
                kind: ClusterKind::Kubernetes,
                refresh_interval_ms: 0,
                gpu_resource: Some("nvidia.com/gpu".into()),
                provider: Some("test".into()),
                region: None,
                default_namespace: Some("jobs".into()),
                read_only: false,
            },
        ],
        legacy_cluster: Some(id),
        simulation_resource: None,
        health,
    });
    (router, startup_ready, simulated_database_available)
}

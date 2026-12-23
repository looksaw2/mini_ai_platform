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
    use platform_application::simulation::SimulationStore;
    use platform_http::{Cluster, ClusterKind, RouterConfig};
    use platform_postgres::{PgJobs, PgStore};
    use std::{collections::BTreeMap, sync::Arc};

    let id = "simulation".to_owned();
    let simulations = BTreeMap::from([(
        id.clone(),
        Arc::new(PgStore::new(pool.clone())) as Arc<dyn SimulationStore>,
    )]);
    platform_http::router(RouterConfig {
        auth: None,
        jobs: Arc::new(PgJobs::new(pool)),
        simulations,
        kubernetes: BTreeMap::new(),
        kubernetes_console: BTreeMap::new(),
        catalog: vec![Cluster {
            id: id.clone(),
            label: "测试模拟集群".to_owned(),
            kind: ClusterKind::Simulation,
            refresh_interval_ms: 0,
            gpu_resource: None,
            provider: None,
            region: None,
            default_namespace: None,
            read_only: false,
        }],
        legacy_cluster: Some(id),
        simulation_resource: None,
    })
}

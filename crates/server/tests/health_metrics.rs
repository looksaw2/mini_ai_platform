mod common;

use common::with_database;
use platform_postgres as store;
use serde_json::json;
use sqlx::PgPool;
use std::sync::atomic::Ordering;
use tokio::{net::TcpListener, task::JoinHandle};

async fn start(
    pool: PgPool,
) -> (
    String,
    JoinHandle<()>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let address = std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR");
    let listener = TcpListener::bind(address).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (router, startup_ready, database_available) = common::simulation_router_with_controls(pool);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (origin, server, startup_ready, database_available)
}

async fn start_router(router: axum::Router) -> (String, JoinHandle<()>) {
    let address = std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR");
    let listener = TcpListener::bind(address).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (origin, server)
}

#[tokio::test]
async fn metrics_route_can_be_disabled_or_moved_without_disabling_health() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let (router, _, _) =
            common::simulation_router_with_metrics(pool.clone(), false, "/internal/metrics");
        let (origin, server) = start_router(router).await;
        let client = reqwest::Client::new();
        assert_eq!(
            client
                .get(format!("{origin}/livez"))
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::OK
        );
        assert_eq!(
            client
                .get(format!("{origin}/internal/metrics"))
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::NOT_FOUND
        );
        server.abort();

        let (router, _, _) =
            common::simulation_router_with_metrics(pool, true, "/internal/metrics");
        let (origin, server) = start_router(router).await;
        assert_eq!(
            client
                .get(format!("{origin}/metrics"))
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::NOT_FOUND
        );
        assert_eq!(
            client
                .get(format!("{origin}/internal/metrics"))
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::OK
        );
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn probes_and_metrics_follow_startup_database_and_sql_state() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let (origin, server, startup_ready, database_available) = start(pool.clone()).await;
        let client = reqwest::Client::new();

        startup_ready.store(false, Ordering::Release);
        assert_eq!(
            client.get(format!("{origin}/livez")).send().await.unwrap().status(),
            reqwest::StatusCode::OK
        );
        assert_eq!(
            client.get(format!("{origin}/readyz")).send().await.unwrap().status(),
            reqwest::StatusCode::SERVICE_UNAVAILABLE
        );
        let metrics = client
            .get(format!("{origin}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(metrics.contains("mini_ai_ready 0"));

        startup_ready.store(true, Ordering::Release);
        database_available.store(false, Ordering::Release);
        assert_eq!(
            client.get(format!("{origin}/readyz")).send().await.unwrap().status(),
            reqwest::StatusCode::SERVICE_UNAVAILABLE
        );
        let metrics = client
            .get(format!("{origin}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(metrics.contains("mini_ai_database_up 0"));
        assert!(metrics.contains("mini_ai_ready 0"));

        database_available.store(true, Ordering::Release);
        assert_eq!(
            client.get(format!("{origin}/readyz")).send().await.unwrap().status(),
            reqwest::StatusCode::OK
        );
        let api = format!("{origin}/api/v1");
        let first: serde_json::Value = client
            .post(format!("{api}/tasks"))
            .json(&json!({"name":"指标运行任务", "gpu_count":4}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let queued = client
            .post(format!("{api}/tasks"))
            .json(&json!({"name":"指标排队任务", "gpu_count":3}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(queued.json::<serde_json::Value>().await.unwrap()["task"]["status"], "QUEUED");

        let job_id = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO cluster_jobs (id, cluster_id, owner, request_id, name, gpu_count, observed_status)
             VALUES ($1, 'remote', 'test-owner', $2, 'private workload name', 2, 'RUNNING')",
        )
        .bind(job_id)
        .bind(uuid::Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO kubernetes_outbox (id, cluster_id, job_id, action, attempts, last_error)
             VALUES ($1, 'remote', $2, 'cancel', 1, 'transient test failure')",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(job_id)
        .execute(&pool)
        .await
        .unwrap();

        let metrics = client
            .get(format!("{origin}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            metrics.contains("mini_ai_metrics_collection_success 1"),
            "unexpected scrape body: {metrics}"
        );
        assert!(metrics.contains("mini_ai_task_queue_depth{cluster=\"simulation\"} 1"));
        assert!(metrics.contains("mini_ai_tasks_running{cluster=\"simulation\"} 1"));
        assert!(metrics.contains("mini_ai_gpu_capacity{cluster=\"simulation\",resource=\"nvidia.com/gpu\",model=\"unspecified\"} 6"));
        assert!(metrics.contains("mini_ai_gpu_allocated{cluster=\"simulation\",resource=\"nvidia.com/gpu\",model=\"unspecified\"} 4"));
        assert!(metrics.contains("mini_ai_tasks_running{cluster=\"remote\"} 1"));
        assert!(metrics.contains("mini_ai_reconciliation_backlog{cluster=\"remote\"} 1"));
        assert!(metrics.contains("mini_ai_http_request_duration_seconds_bucket"));
        assert!(!metrics.contains(first["task"]["id"].as_str().unwrap()));
        assert!(!metrics.contains("指标运行任务"));
        assert!(!metrics.contains("private workload name"));

        let id = first["task"]["id"].as_str().unwrap();
        client
            .post(format!("{api}/tasks/{id}/complete"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let metrics = client
            .get(format!("{origin}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(metrics.contains("mini_ai_task_queue_depth{cluster=\"simulation\"} 0"));
        assert!(metrics.contains("mini_ai_queue_wait_seconds_count{cluster=\"simulation\"} 2"));
        assert!(metrics.contains("mini_ai_http_requests_total{route=\"task_collection\",method=\"POST\",status_class=\"2xx\"}"));
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn concurrent_submissions_match_prometheus_and_postgres_snapshots() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let (origin, server, _, _) = start(pool.clone()).await;
        let client = reqwest::Client::new();
        let api = format!("{origin}/api/v1/tasks");
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(17));
        let mut requests = tokio::task::JoinSet::new();
        for index in 0..16 {
            let client = client.clone();
            let api = api.clone();
            let barrier = barrier.clone();
            requests.spawn(async move {
                barrier.wait().await;
                client
                    .post(api)
                    .json(&json!({"name":format!("parallel-{index}"), "gpu_count":1}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
            });
        }
        barrier.wait().await;
        let during_writes = client
            .get(format!("{origin}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let metric = |prefix: &str| {
            during_writes
                .lines()
                .find_map(|line| {
                    line.strip_prefix(prefix)
                        .and_then(|line| line.strip_prefix(" "))
                })
                .unwrap_or_else(|| panic!("missing metric {prefix}: {during_writes}"))
                .parse::<i64>()
                .unwrap()
        };
        let live_running = metric("mini_ai_tasks_running{cluster=\"simulation\"}");
        let live_queue = metric("mini_ai_task_queue_depth{cluster=\"simulation\"}");
        let live_allocated = metric(
            "mini_ai_gpu_allocated{cluster=\"simulation\",resource=\"nvidia.com/gpu\",model=\"unspecified\"}",
        );
        assert!(live_running + live_queue <= 16);
        assert_eq!(live_running, live_allocated);
        assert!(live_running <= 6);

        while let Some(result) = requests.join_next().await {
            result.unwrap();
        }

        let (queued, running, allocated): (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE status = 'QUEUED'),
                    count(*) FILTER (WHERE status = 'RUNNING'),
                    (SELECT count(*) FROM simulated_gpus WHERE task_id IS NOT NULL)
             FROM tasks",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((queued, running, allocated), (10, 6, 6));

        let body = client
            .get(format!("{origin}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains(&format!("mini_ai_task_queue_depth{{cluster=\"simulation\"}} {queued}")));
        assert!(body.contains(&format!("mini_ai_tasks_running{{cluster=\"simulation\"}} {running}")));
        assert!(body.contains("mini_ai_gpu_allocated{cluster=\"simulation\",resource=\"nvidia.com/gpu\",model=\"unspecified\"} 6"));
        assert!(body.contains("method=\"POST\",status_class=\"2xx\"} 16"));
        server.abort();
    })
    .await;
}

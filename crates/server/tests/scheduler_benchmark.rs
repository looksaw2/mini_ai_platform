mod common;
#[allow(dead_code)]
#[path = "support/process.rs"]
mod process;

use common::with_empty_database;
use process::ApiProcess;
use reqwest::{Client, StatusCode};
use serde_json::json;
use sqlx::PgPool;
use std::{env, time::Instant};

fn positive_env(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .map(|value| {
            value
                .parse::<usize>()
                .expect("positive integer benchmark setting")
        })
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn percentile(samples: &mut [u128], percentile: usize) -> u128 {
    samples.sort_unstable();
    samples[(samples.len() - 1) * percentile / 100]
}

async fn wait_until_running(pool: &PgPool, id: uuid::Uuid) -> u128 {
    let started = Instant::now();
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
            if status == "RUNNING" {
                break;
            }
            assert_eq!(
                status, "QUEUED",
                "benchmark task entered an unexpected state"
            );
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("queued benchmark task should eventually run");
    started.elapsed().as_millis()
}

#[tokio::test]
#[ignore = "manual PostgreSQL scheduler throughput benchmark"]
async fn scheduler_submit_complete_throughput() {
    let strategy = env::var("SCHEDULER_CONCURRENCY_STRATEGY").unwrap_or_else(|_| "node".into());
    assert!(matches!(strategy.as_str(), "global" | "node" | "gpu"));
    let clients = positive_env("SCHEDULER_BENCH_CONCURRENCY", 64);
    let operations_per_client = positive_env("SCHEDULER_BENCH_OPERATIONS_PER_CLIENT", 10);
    let node_count = positive_env("SCHEDULER_BENCH_NODE_COUNT", clients);
    let total = clients * operations_per_client;

    with_empty_database(move |url, schema| async move {
        let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO nodes (id, capacity)
             SELECT 'bench-node-' || lpad(number::TEXT, 4, '0'), 4
             FROM generate_series(1, $1::INTEGER) AS nodes(number)",
        )
        .bind(i32::try_from(node_count).expect("node count fits i32"))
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
        let options = [
            ("SCHEDULER_PLACEMENT_STRATEGY", "best_fit"),
            ("SCHEDULER_QUEUE_POLICY", "backfill"),
            ("SCHEDULER_TIE_BREAK", "name_asc"),
            ("SCHEDULER_GPU_ORDER", "lowest_first"),
            ("SCHEDULER_RECONCILE_INTERVAL_MS", "100"),
        ].map(|(key, default)| (key, env::var(key).unwrap_or_else(|_| default.to_owned())));
        let mut settings = vec![("SCHEDULER_CONCURRENCY_STRATEGY", strategy.as_str())];
        settings.extend(options.iter().map(|(key, value)| (*key, value.as_str())));
        println!("benchmark settings {settings:?}");
        let first = ApiProcess::launch_configured(&url, &schema, &settings).await;
        let second = ApiProcess::launch_configured(&url, &schema, &settings).await;
        let bases = [first.base_url.clone(), second.base_url.clone()];
        let client = Client::new();
        let query_pool = pool.clone();
        let started = Instant::now();
        let mut jobs = tokio::task::JoinSet::new();

        for worker in 0..clients {
            let client = client.clone();
            let query_pool = query_pool.clone();
            let base = bases[worker % bases.len()].clone();
            jobs.spawn(async move {
                let mut submission_ms = Vec::with_capacity(operations_per_client);
                let mut completion_ms = Vec::with_capacity(operations_per_client);
                let mut queue_wait_ms = Vec::with_capacity(operations_per_client);
                for operation in 0..operations_per_client {
                    let submitted_at = Instant::now();
                    let response = client
                        .post(format!("{base}/tasks"))
                        .json(&json!({
                            "name": format!("bench-{worker}-{operation}"),
                            "gpu_count": 1
                        }))
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::CREATED);
                    let body: serde_json::Value = response.json().await.unwrap();
                    let task_id = body["task"]["id"].as_str().unwrap();
                    submission_ms.push(submitted_at.elapsed().as_millis());
                    let queue_wait = if body["task"]["status"] == "RUNNING" {
                        0
                    } else {
                        assert_eq!(body["task"]["status"], "QUEUED");
                        wait_until_running(
                            &query_pool,
                            uuid::Uuid::parse_str(task_id).unwrap(),
                        )
                        .await
                    };
                    queue_wait_ms.push(queue_wait);

                    let completed_at = Instant::now();
                    let response = client
                        .post(format!("{base}/tasks/{task_id}/complete"))
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    completion_ms.push(completed_at.elapsed().as_millis());
                }
                (submission_ms, completion_ms, queue_wait_ms)
            });
        }

        let mut submission_ms = Vec::with_capacity(total);
        let mut completion_ms = Vec::with_capacity(total);
        let mut queue_wait_ms = Vec::with_capacity(total);
        while let Some(result) = jobs.join_next().await {
            let (submissions, completions, queue_waits) = result.unwrap();
            submission_ms.extend(submissions);
            completion_ms.extend(completions);
            queue_wait_ms.extend(queue_waits);
        }
        let elapsed = started.elapsed();
        let results: (i64,i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM tasks WHERE status = 'COMPLETED'),
                    (SELECT count(*) FROM simulated_gpus WHERE task_id IS NOT NULL)"
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(results,(total as i64,0));
        let mut submission_p50 = submission_ms.clone();
        let mut submission_p95 = submission_ms.clone();
        let mut completion_p50 = completion_ms.clone();
        let mut completion_p95 = completion_ms.clone();
        let mut queue_wait_p95 = queue_wait_ms.clone();
        println!(
            "scheduler_benchmark strategy={strategy} concurrency={clients} nodes={node_count} cycles={total} writes={} elapsed_ms={} cycles_per_second={:.2} writes_per_second={:.2} submit_p50_ms={} submit_p95_ms={} queue_wait_p95_ms={} complete_p50_ms={} complete_p95_ms={}",
            total * 2,
            elapsed.as_millis(),
            total as f64 / elapsed.as_secs_f64(),
            (total * 2) as f64 / elapsed.as_secs_f64(),
            percentile(&mut submission_p50, 50),
            percentile(&mut submission_p95, 95),
            percentile(&mut queue_wait_p95, 95),
            percentile(&mut completion_p50, 50),
            percentile(&mut completion_p95, 95),
        );
    })
    .await;
}

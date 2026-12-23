mod common;
#[allow(dead_code)]
#[path = "support/process.rs"]
mod process;

use common::with_empty_database;
use process::ApiProcess;
use reqwest::{Client, StatusCode};
use serde_json::json;
use sqlx::PgPool;
use std::{
    collections::BTreeMap,
    env,
    sync::{Arc, Mutex},
    time::Instant,
};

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
        let postgres_version: String = sqlx::query_scalar("SHOW server_version")
            .fetch_one(&pool)
            .await
            .unwrap();
        let mut submission_p50 = submission_ms.clone();
        let mut submission_p95 = submission_ms.clone();
        let mut completion_p50 = completion_ms.clone();
        let mut completion_p95 = completion_ms.clone();
        let mut queue_wait_p95 = queue_wait_ms.clone();
        println!(
            "scheduler_benchmark strategy={strategy} concurrency={clients} nodes={node_count} cycles={total} writes={} elapsed_ms={} cycles_per_second={:.2} writes_per_second={:.2} submit_p50_ms={} submit_p95_ms={} queue_wait_p95_ms={} complete_p50_ms={} complete_p95_ms={} postgres_version={}",
            total * 2,
            elapsed.as_millis(),
            total as f64 / elapsed.as_secs_f64(),
            (total * 2) as f64 / elapsed.as_secs_f64(),
            percentile(&mut submission_p50, 50),
            percentile(&mut submission_p95, 95),
            percentile(&mut queue_wait_p95, 95),
            percentile(&mut completion_p50, 50),
            percentile(&mut completion_p95, 95),
            postgres_version,
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "manual seeded scheduler policy comparison across all placement and queue policies"]
async fn scheduler_seeded_policy_matrix() {
    let seed = env::var("SCHEDULER_BENCH_SEED")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(20_261_222);
    let clients = positive_env("SCHEDULER_BENCH_CONCURRENCY", 64);
    let operations_per_client = positive_env("SCHEDULER_BENCH_OPERATIONS_PER_CLIENT", 4);
    let hold_ms = positive_env("SCHEDULER_BENCH_HOLD_MS", 10) as u64;
    let starvation_threshold_ms = positive_env("SCHEDULER_BENCH_STARVATION_MS", 5_000) as u128;
    let concurrency = env::var("SCHEDULER_CONCURRENCY_STRATEGY").unwrap_or_else(|_| "node".into());
    assert!(matches!(concurrency.as_str(), "global" | "node" | "gpu"));
    let results = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));

    for placement in ["best_fit", "first_fit", "worst_fit"] {
        for queue in ["backfill", "strict_fifo", "smallest_first", "largest_first"] {
            let results = results.clone();
            let placement = placement.to_owned();
            let queue = queue.to_owned();
            let concurrency = concurrency.clone();
            with_empty_database(move |url, schema| async move {
                let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
                    .await
                    .unwrap();
                sqlx::query(
                    "INSERT INTO nodes (id, capacity, labels)
                     SELECT 'bench-node-' || lpad(number::TEXT, 4, '0'), 4,
                            jsonb_build_object('zone', CASE WHEN number <= 5 THEN 'west' ELSE 'east' END)
                     FROM generate_series(1, 10) AS nodes(number)",
                )
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO simulated_gpus (node_id, resource_name, model, memory_mib, gpu_index)
                     SELECT nodes.id, 'vendor.test/gpu',
                            CASE WHEN split_part(nodes.id, '-', 3)::INTEGER <= 5 THEN 'A100' ELSE 'H100' END,
                            CASE WHEN split_part(nodes.id, '-', 3)::INTEGER <= 5 THEN 40960 ELSE 81920 END,
                            slots.gpu_index::SMALLINT
                     FROM nodes
                     CROSS JOIN LATERAL generate_series(0, nodes.capacity::INTEGER - 1) AS slots(gpu_index)",
                )
                .execute(&pool)
                .await
                .unwrap();

                let settings = [
                    ("SCHEDULER_CONCURRENCY_STRATEGY", concurrency.as_str()),
                    ("SCHEDULER_PLACEMENT_STRATEGY", placement.as_str()),
                    ("SCHEDULER_QUEUE_POLICY", queue.as_str()),
                    ("SCHEDULER_RECONCILE_INTERVAL_MS", "25"),
                ];
                let mut first = ApiProcess::launch_configured(&url, &schema, &settings).await;
                let mut second = ApiProcess::launch_configured(&url, &schema, &settings).await;
                let bases = [first.base_url.clone(), second.base_url.clone()];
                let client = Client::new();
                let total = clients * operations_per_client;
                let started = Instant::now();
                let mut jobs = tokio::task::JoinSet::new();
                for worker in 0..clients {
                    let client = client.clone();
                    let query_pool = pool.clone();
                    let base = bases[worker % bases.len()].clone();
                    jobs.spawn(async move {
                        let mut samples = Vec::with_capacity(operations_per_client);
                        for operation in 0..operations_per_client {
                            let mixed = seed
                                .wrapping_add((worker as u64) << 32)
                                .wrapping_add(operation as u64)
                                .wrapping_mul(0x9e37_79b9_7f4a_7c15);
                            let scenario = worker % 4;
                            let model = match scenario {
                                0 | 2 => "A100",
                                1 => "H100",
                                _ if mixed & 1 == 0 => "A100",
                                _ => "H100",
                            };
                            let zone = if model == "A100" { "west" } else { "east" };
                            let gpu_count = match scenario {
                                0 => 1,
                                1 => 2,
                                2 => 4,
                                _ => (mixed % 4 + 1) as u32,
                            };
                            let category = match scenario {
                                0 => "homogeneous-a100",
                                1 => "homogeneous-h100",
                                2 => "large-fragmentation-pressure",
                                _ => "mixed-size-heterogeneous",
                            };
                            let submitted_at = Instant::now();
                            let response = client
                                .post(format!("{base}/tasks"))
                                .json(&json!({
                                    "name": format!("seed-{seed}-{worker}-{operation}"),
                                    "gpu_count": gpu_count,
                                    "resource_name": "vendor.test/gpu",
                                    "model": model,
                                    "min_memory_mib": if model == "A100" { 40_000 } else { 80_000 },
                                    "required_labels": {"zone": zone}
                                }))
                                .send()
                                .await
                                .unwrap();
                            let status = response.status();
                            let response_body = response.text().await.unwrap();
                            assert_eq!(
                                status,
                                StatusCode::CREATED,
                                "seeded request worker={worker} operation={operation}: {response_body}"
                            );
                            let body: serde_json::Value =
                                serde_json::from_str(&response_body).unwrap();
                            let task_id = body["task"]["id"].as_str().unwrap();
                            let (wait_ms, running_at, node_id) =
                                if body["task"]["status"] == "RUNNING" {
                                    (
                                        0,
                                        Instant::now(),
                                        body["task"]["current_node"]
                                            .as_str()
                                            .unwrap()
                                            .to_owned(),
                                    )
                            } else {
                                assert_eq!(body["task"]["status"], "QUEUED");
                                let wait = wait_until_running(
                                    &query_pool,
                                    uuid::Uuid::parse_str(task_id).unwrap(),
                                )
                                .await;
                                let node_id: String = sqlx::query_scalar(
                                    "SELECT assigned_node_id FROM tasks WHERE id = $1",
                                )
                                .bind(uuid::Uuid::parse_str(task_id).unwrap())
                                .fetch_one(&query_pool)
                                .await
                                .unwrap();
                                (wait, Instant::now(), node_id)
                            };
                            let occupied: i64 = sqlx::query_scalar(
                                "SELECT count(*) FROM simulated_gpus WHERE task_id IS NOT NULL",
                            )
                            .fetch_one(&query_pool)
                            .await
                            .unwrap();
                            tokio::time::sleep(std::time::Duration::from_millis(hold_ms)).await;
                            let finish_at = Instant::now();
                            let response = client
                                .post(format!("{base}/tasks/{task_id}/complete"))
                                .send()
                                .await
                                .unwrap();
                            assert_eq!(response.status(), StatusCode::OK);
                            samples.push((
                                category.to_owned(),
                                wait_ms,
                                running_at.elapsed().as_millis(),
                                submitted_at.elapsed().as_millis(),
                                finish_at.elapsed().as_millis(),
                                gpu_count,
                                occupied,
                                node_id,
                            ));
                        }
                        samples
                    });
                }

                let mut samples = Vec::with_capacity(total);
                while let Some(result) = jobs.join_next().await {
                    samples.extend(result.unwrap());
                }
                let elapsed = started.elapsed();
                let waits = samples.iter().map(|sample| sample.1).collect::<Vec<_>>();
                let gpu_ms = samples
                    .iter()
                    .map(|sample| u128::from(sample.5) * sample.2)
                    .sum::<u128>();
                let max_occupied = samples.iter().map(|sample| sample.6).max().unwrap_or(0);
                let mut scenarios = BTreeMap::<String, Vec<u128>>::new();
                let mut placements = BTreeMap::<String, BTreeMap<String, usize>>::new();
                for sample in &samples {
                    scenarios.entry(sample.0.clone()).or_default().push(sample.1);
                    *placements
                        .entry(sample.0.clone())
                        .or_default()
                        .entry(sample.7.clone())
                        .or_default() += 1;
                }
                let scenario_results = scenarios
                    .into_iter()
                    .map(|(name, values)| {
                        let max = values.iter().copied().max().unwrap_or(0);
                        let starved = values.iter().filter(|value| **value > starvation_threshold_ms).count();
                        let placements_by_node = placements.get(&name).cloned().unwrap_or_default();
                        (name, json!({
                            "tasks": values.len(),
                            "queue_wait_p50_ms": percentile(&mut values.clone(), 50),
                            "queue_wait_p95_ms": percentile(&mut values.clone(), 95),
                            "queue_wait_max_ms": max,
                            "starvation_count": starved,
                            "placements_by_node": placements_by_node,
                        }))
                    })
                    .collect::<serde_json::Map<_, _>>();
                let completed: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE status = 'COMPLETED'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                let allocated: i64 = sqlx::query_scalar("SELECT count(*) FROM simulated_gpus WHERE task_id IS NOT NULL")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                let postgres_version: String = sqlx::query_scalar("SHOW server_version")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(completed, total as i64);
                assert_eq!(allocated, 0);
                let result = json!({
                    "seed": seed,
                    "placement": placement,
                    "queue_policy": queue,
                    "concurrency": concurrency,
                    "postgres_version": postgres_version,
                    "os": env::consts::OS,
                    "architecture": env::consts::ARCH,
                    "available_parallelism": std::thread::available_parallelism().map(|count| count.get()).unwrap_or(0),
                    "nodes": 10,
                    "gpus": 40,
                    "clients": clients,
                    "operations_per_client": operations_per_client,
                    "tasks": total,
                    "hold_ms": hold_ms,
                    "starvation_threshold_ms": starvation_threshold_ms,
                    "elapsed_ms": elapsed.as_millis(),
                    "makespan_ms": elapsed.as_millis(),
                    "gpu_utilization_pct": (gpu_ms as f64 / (40.0 * elapsed.as_millis().max(1) as f64)) * 100.0,
                    "max_observed_gpu_utilization_pct": (max_occupied as f64 / 40.0) * 100.0,
                    "queue_wait_p50_ms": percentile(&mut waits.clone(), 50),
                    "queue_wait_p95_ms": percentile(&mut waits.clone(), 95),
                    "queue_wait_max_ms": waits.iter().copied().max().unwrap_or(0),
                    "starvation_count": waits.iter().filter(|value| **value > starvation_threshold_ms).count(),
                    "write_count": total * 2,
                    "write_throughput_per_second": (total * 2) as f64 / elapsed.as_secs_f64(),
                    "scenarios": scenario_results,
                });
                results.lock().unwrap().push(result);
                first.child.kill().await.unwrap();
                let _ = first.child.wait().await;
                second.child.kill().await.unwrap();
                let _ = second.child.wait().await;
                pool.close().await;
            })
            .await;
        }
    }
    let output = serde_json::to_vec_pretty(&json!({
        "benchmark": "m12_seeded_policy_matrix",
        "run_at_utc": env::var("SCHEDULER_BENCH_RUN_AT").unwrap_or_default(),
        "runtime": {
            "os": env::consts::OS,
            "architecture": env::consts::ARCH,
            "kernel": std::process::Command::new("uname").args(["-srvo"]).output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned()).unwrap_or_default(),
            "cpu_model": std::fs::read_to_string("/proc/cpuinfo").ok()
                .and_then(|contents| contents.lines().find_map(|line| line.strip_prefix("model name\t: ").map(str::to_owned)))
                .unwrap_or_default(),
            "available_parallelism": std::thread::available_parallelism().map(|count| count.get()).unwrap_or(0),
            "rustc": std::process::Command::new("rustc").arg("--version").output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned()).unwrap_or_default(),
        },
        "results": &*results.lock().unwrap(),
    })).unwrap();
    if let Ok(path) = env::var("SCHEDULER_BENCH_OUTPUT") {
        let path = std::path::PathBuf::from(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, output).unwrap();
    } else {
        println!("{}", String::from_utf8(output).unwrap());
    }
}

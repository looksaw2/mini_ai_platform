mod common;
#[path = "support/process.rs"]
mod process;

use common::with_database;
use platform_postgres as store;
use process::ApiProcess;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;

async fn submit(client: &Client, base: &str, count: u16) -> Value {
    let response = request(
        client
            .post(format!("{base}/tasks"))
            .json(&json!({"name":"T9","gpu_count":count})),
    )
    .await;
    assert_eq!(response.0, StatusCode::CREATED, "{}", response.1);
    response.1["task"].clone()
}

async fn request(builder: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let response = builder.send().await.unwrap();
    (response.status(), response.json().await.unwrap())
}

async fn hold_guard(pool: &PgPool) -> Transaction<'_, Postgres> {
    let mut guard = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM scheduler_guard WHERE id = 1 FOR UPDATE")
        .execute(&mut *guard)
        .await
        .unwrap();
    guard
}

async fn hold_node<'a>(pool: &'a PgPool, id: &str) -> Transaction<'a, Postgres> {
    let mut guard = pool.begin().await.unwrap();
    sqlx::query("SELECT id, capacity FROM nodes WHERE id = $1 AND active FOR UPDATE")
        .bind(id)
        .execute(&mut *guard)
        .await
        .unwrap();
    guard
}

async fn hold_gpu<'a>(pool: &'a PgPool, node: &str, index: i16) -> Transaction<'a, Postgres> {
    hold_gpus(pool, node, &[index]).await
}

async fn hold_gpus<'a>(pool: &'a PgPool, node: &str, indices: &[i16]) -> Transaction<'a, Postgres> {
    let mut guard = pool.begin().await.unwrap();
    for index in indices {
        sqlx::query(
            "SELECT node_id, gpu_index FROM simulated_gpus
             WHERE node_id = $1 AND gpu_index = $2 FOR UPDATE",
        )
        .bind(node)
        .bind(index)
        .execute(&mut *guard)
        .await
        .unwrap();
    }
    guard
}

async fn hold_task<'a>(pool: &'a PgPool, id: uuid::Uuid) -> Transaction<'a, Postgres> {
    let mut guard = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM tasks WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *guard)
        .await
        .unwrap();
    guard
}

async fn hold_submission_key<'a>(pool: &'a PgPool, key: &str) -> Transaction<'a, Postgres> {
    let mut guard = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(&mut *guard)
        .await
        .unwrap();
    guard
}

async fn wait_for_both(pool: &PgPool, markers: &[String]) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: (i64, i64) = sqlx::query_as(
                "SELECT count(*), count(DISTINCT application_name) FROM pg_stat_activity
                 WHERE application_name = ANY($1) AND wait_event_type = 'Lock'
                   AND cardinality(pg_blocking_pids(pid)) > 0
                   AND query LIKE 'SELECT id FROM scheduler_guard%'",
            )
            .bind(markers)
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting == (2, markers.len() as i64) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both writers must reach the shared guard before release");
}

async fn wait_for_both_queries(pool: &PgPool, markers: &[String], query_prefix: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: (i64, i64) = sqlx::query_as(
                "SELECT count(*), count(DISTINCT application_name) FROM pg_stat_activity
                 WHERE application_name = ANY($1) AND wait_event_type = 'Lock'
                   AND cardinality(pg_blocking_pids(pid)) > 0
                   AND query LIKE $2",
            )
            .bind(markers)
            .bind(format!("{query_prefix}%"))
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting == (2, markers.len() as i64) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both API processes should wait on the expected per-key or per-task lock");
}

async fn processes(
    url: &str,
    schema: &str,
    dual: bool,
) -> (ApiProcess, Option<ApiProcess>, Vec<String>) {
    processes_with_strategy(url, schema, dual, "global").await
}

async fn processes_with_strategy(
    url: &str,
    schema: &str,
    dual: bool,
    strategy: &str,
) -> (ApiProcess, Option<ApiProcess>, Vec<String>) {
    processes_with_settings(
        url,
        schema,
        dual,
        &[("SCHEDULER_CONCURRENCY_STRATEGY", strategy)],
    )
    .await
}

async fn processes_with_settings(
    url: &str,
    schema: &str,
    dual: bool,
    settings: &[(&str, &str)],
) -> (ApiProcess, Option<ApiProcess>, Vec<String>) {
    let mut markers = Vec::new();
    let mut launch = |suffix| {
        let marker = format!("{schema}_{suffix}");
        let mut dsn = url::Url::parse(url).unwrap();
        dsn.query_pairs_mut()
            .append_pair("application_name", &marker);
        markers.push(marker);
        dsn
    };
    let first_dsn = launch("a");
    let first = ApiProcess::launch_configured(first_dsn.as_str(), schema, settings).await;
    let second = if dual {
        let second_dsn = launch("b");
        Some(ApiProcess::launch_configured(second_dsn.as_str(), schema, settings).await)
    } else {
        None
    };
    if let Some(second) = &second {
        assert_ne!(first.child.id(), second.child.id());
        assert_ne!(first.base_url, second.base_url);
    }
    eprintln!(
        "mode={dual} A={:?} {} B={:?}",
        first.child.id(),
        first.base_url,
        second.as_ref().map(|api| (api.child.id(), &api.base_url))
    );
    (first, second, markers)
}

async fn occupancy(pool: &PgPool) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT assigned_node_id, SUM(gpu_count) FROM tasks
                    WHERE status='RUNNING' GROUP BY assigned_node_id ORDER BY assigned_node_id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn wait_for_task_status(pool: &PgPool, id: uuid::Uuid, expected: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
            if status == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("queued task should be promoted by the scheduler reconciler");
}

#[tokio::test]
async fn strict_fifo_waits_for_an_uncommitted_head_across_replicas() {
    for mode in ["node", "gpu"] {
        with_database(move |url, schema| async move {
            let (first, second, markers) = processes_with_settings(
                &url,
                &schema,
                true,
                &[
                    ("SCHEDULER_CONCURRENCY_STRATEGY", mode),
                    ("SCHEDULER_QUEUE_POLICY", "strict_fifo"),
                ],
            )
            .await;
            let second = second.unwrap();
            let client = Client::new();
            submit(&client, &first.base_url, 4).await;
            let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
            // The new head already has its sequence but other writers cannot see it yet.
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT id FROM scheduler_guard WHERE id = 1 FOR SHARE")
                .execute(&mut *tx)
                .await
                .unwrap();
            let head = uuid::Uuid::new_v4();
            sqlx::query(
                "INSERT INTO tasks(id,name,gpu_count,status) VALUES ($1,'head',4,'QUEUED')",
            )
            .bind(head)
            .execute(&mut *tx)
            .await
            .unwrap();
            let arrivals = [&first.base_url, &second.base_url].map(|base| {
                tokio::spawn(request(
                    client
                        .post(format!("{base}/tasks"))
                        .json(&json!({"name":"later","gpu_count":1})),
                ))
            });
            wait_for_both_queries(
                &pool,
                &markers,
                "SELECT id FROM scheduler_guard WHERE id = 1 FOR UPDATE",
            )
            .await;
            tx.commit().await.unwrap();
            for arrival in arrivals {
                let (status, result) = arrival.await.unwrap();
                assert_eq!(status, StatusCode::CREATED);
                assert_eq!(result["task"]["status"], "QUEUED");
            }
            assert_eq!(occupancy(&pool).await, [("node-a".into(), 4)]);
            let (status, _) =
                request(client.post(format!("{}/tasks/{head}/cancel", first.base_url))).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                occupancy(&pool).await,
                [("node-a".into(), 4), ("node-b".into(), 2)]
            );
        })
        .await;
    }
}

#[tokio::test]
async fn t9a_last_gpu_is_allocated_once() {
    for dual in [false, true] {
        with_database(move |url, schema| async move {
            let (first, second, markers) = processes(&url, &schema, dual).await;
            let a = &first.base_url;
            let b = second.as_ref().map_or(a, |process| &process.base_url);
            let client = Client::new();
            submit(&client, a, 4).await;
            submit(&client, a, 1).await;
            let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
            let guard = hold_guard(&pool).await;
            let both = [a, b].map(|base| {
                tokio::spawn(request(
                    client
                        .post(format!("{base}/tasks"))
                        .json(&json!({"name":"last GPU", "gpu_count":1})),
                ))
            });
            wait_for_both(&pool, &markers).await;
            guard.commit().await.unwrap();
            let [one, two] = both;
            let [one, two] = [one.await.unwrap(), two.await.unwrap()];
            assert_eq!([one.0, two.0], [StatusCode::CREATED; 2]);
            let mut tasks = [&one.1["task"], &two.1["task"]];
            tasks.sort_by_key(|task| task["status"].as_str().unwrap());
            assert_eq!(tasks[0]["status"], "QUEUED");
            assert_eq!(tasks[0]["current_node"], Value::Null);
            assert_eq!(tasks[1]["status"], "RUNNING");
            assert_eq!(tasks[1]["current_node"], "node-b");
            for task in tasks {
                let (status, node): (String, Option<String>) =
                    sqlx::query_as("SELECT status, assigned_node_id FROM tasks WHERE id = $1")
                        .bind(uuid::Uuid::parse_str(task["id"].as_str().unwrap()).unwrap())
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                assert_eq!(task["status"], status);
                assert_eq!(task["current_node"], json!(node));
            }
            assert_eq!(
                occupancy(&pool).await,
                [("node-a".into(), 4), ("node-b".into(), 2)]
            );
        })
        .await;
    }
}

#[tokio::test]
async fn allocation_on_another_node_does_not_wait_for_node_lock() {
    with_database(|url, schema| async move {
        let (first, second, _) = processes_with_strategy(&url, &schema, true, "node").await;
        let second = second.unwrap();
        let client = Client::new();
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let held_node = hold_node(&pool, "node-a").await;

        let node_a_response = tokio::time::timeout(
            Duration::from_secs(2),
            request(
                client
                    .post(format!("{}/tasks", first.base_url))
                    .json(&json!({"name":"node-a contender", "gpu_count":3})),
            ),
        )
        .await
        .expect("node-a contention must not block unrelated scheduler writes");
        assert_eq!(node_a_response.0, StatusCode::CREATED);
        assert_eq!(node_a_response.1["task"]["status"], "QUEUED");
        assert_eq!(
            node_a_response.1["task"]["queue_estimate"]["reason"],
            "TRANSIENT_CONTENTION"
        );

        let node_b_response = tokio::time::timeout(
            Duration::from_secs(2),
            request(
                client
                    .post(format!("{}/tasks", second.base_url))
                    .json(&json!({"name":"node-b independent", "gpu_count":2})),
            ),
        )
        .await
        .expect("node-b write must make progress while node-a is locked");
        assert_eq!(node_b_response.0, StatusCode::CREATED);
        assert_eq!(node_b_response.1["task"]["current_node"], "node-b");

        held_node.commit().await.unwrap();
        wait_for_task_status(
            &pool,
            uuid::Uuid::parse_str(node_a_response.1["task"]["id"].as_str().unwrap()).unwrap(),
            "RUNNING",
        )
        .await;
        assert_eq!(
            occupancy(&pool).await,
            [("node-a".into(), 3), ("node-b".into(), 2)]
        );
    })
    .await;
}

#[tokio::test]
async fn allocation_uses_other_gpu_slots_while_one_slot_is_locked() {
    with_database(|url, schema| async move {
        let (first, _, _) = processes_with_strategy(&url, &schema, false, "gpu").await;
        let client = Client::new();
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let held_gpu = hold_gpu(&pool, "node-a", 0).await;

        let response = tokio::time::timeout(
            Duration::from_secs(2),
            request(
                client
                    .post(format!("{}/tasks", first.base_url))
                    .json(&json!({"name":"three free gpu slots", "gpu_count":3})),
            ),
        )
        .await
        .expect("a locked GPU slot must not block other slots on the same node");
        assert_eq!(response.0, StatusCode::CREATED);
        assert_eq!(response.1["task"]["status"], "RUNNING");
        assert_eq!(response.1["task"]["current_node"], "node-a");

        held_gpu.commit().await.unwrap();
        let allocation_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM simulated_gpus WHERE node_id = 'node-a' AND task_id IS NOT NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(allocation_count, 3);
    })
    .await;
}

#[tokio::test]
async fn gpu_strategy_reconciles_queue_after_slots_unlock() {
    with_database(|url, schema| async move {
        let (api, _, _) = processes_with_strategy(&url, &schema, false, "gpu").await;
        let client = Client::new();
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let held_gpus = hold_gpus(&pool, "node-a", &[0, 1, 2, 3]).await;

        let response = request(
            client
                .post(format!("{}/tasks", api.base_url))
                .json(&json!({"name":"wait for all device slots", "gpu_count":4})),
        )
        .await;
        assert_eq!(response.0, StatusCode::CREATED);
        assert_eq!(response.1["task"]["status"], "QUEUED");
        held_gpus.commit().await.unwrap();

        wait_for_task_status(
            &pool,
            uuid::Uuid::parse_str(response.1["task"]["id"].as_str().unwrap()).unwrap(),
            "RUNNING",
        )
        .await;
        let allocated: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM simulated_gpus WHERE node_id = 'node-a' AND task_id IS NOT NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(allocated, 4);
    })
    .await;
}

#[tokio::test]
async fn all_strategies_serialize_the_last_gpu_without_overallocation() {
    for strategy in ["global", "node", "gpu"] {
        let strategy = strategy.to_owned();
        with_database(move |url, schema| async move {
            let (first, second, _) = processes_with_strategy(&url, &schema, true, &strategy).await;
            let second = second.unwrap();
            let client = Client::new();
            submit(&client, &first.base_url, 4).await;
            submit(&client, &first.base_url, 1).await;

            let responses = [
                tokio::spawn(request(
                    client
                        .post(format!("{}/tasks", first.base_url))
                        .json(&json!({"name":"last gpu race A", "gpu_count":1})),
                )),
                tokio::spawn(request(
                    client
                        .post(format!("{}/tasks", second.base_url))
                        .json(&json!({"name":"last gpu race B", "gpu_count":1})),
                )),
            ];
            let [left, right] = responses;
            let [left, right] = [left.await.unwrap(), right.await.unwrap()];
            assert_eq!([left.0, right.0], [StatusCode::CREATED; 2]);

            let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
            let mut statuses: Vec<String> = sqlx::query_scalar(
                "SELECT status FROM tasks WHERE name LIKE 'last gpu race %' ORDER BY name",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            statuses.sort();
            assert_eq!(statuses, ["QUEUED", "RUNNING"], "strategy={strategy}");
            assert_eq!(
                occupancy(&pool).await,
                [("node-a".into(), 4), ("node-b".into(), 2)],
                "strategy={strategy}"
            );
        })
        .await;
    }
}

#[tokio::test]
async fn t9b_concurrent_end_has_one_winner() {
    for dual in [false, true] {
        with_database(move |url, schema| async move {
            let (first, second, markers) = processes(&url, &schema, dual).await;
            let a = &first.base_url;
            let b = second.as_ref().map_or(a, |process| &process.base_url);
            let client = Client::new();
            let original = submit(&client, a, 4).await;
            submit(&client, a, 2).await;
            let replacement = submit(&client, a, 4).await;
            assert_eq!(replacement["status"], "QUEUED");
            let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
            let guard = hold_guard(&pool).await;
            let id = original["id"].as_str().unwrap();
            let complete = tokio::spawn(request(client.post(format!("{a}/tasks/{id}/complete"))));
            let cancel = tokio::spawn(request(client.post(format!("{b}/tasks/{id}/cancel"))));
            wait_for_both(&pool, &markers).await;
            guard.commit().await.unwrap();
            let results = [complete.await.unwrap(), cancel.await.unwrap()];
            let (success, conflict, action, terminal) = if results[0].0 == StatusCode::OK {
                (&results[0], &results[1], "complete", "COMPLETED")
            } else {
                (&results[1], &results[0], "cancel", "CANCELED")
            };
            assert_eq!(success.0, StatusCode::OK);
            assert_eq!(success.1["outcome"], "applied");
            assert_eq!(success.1["task"]["status"], terminal);
            assert_eq!(conflict.0, StatusCode::CONFLICT);
            assert_eq!(conflict.1["error"]["task"], success.1["task"]);
            assert_eq!(success.1["task"]["current_node"], Value::Null);
            let stored: String = sqlx::query_scalar("SELECT status FROM tasks WHERE id = $1")
                .bind(uuid::Uuid::parse_str(id).unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(stored, terminal);
            let replay = request(client.post(format!("{b}/tasks/{id}/{action}"))).await;
            assert_eq!(
                (replay.0, replay.1["outcome"].as_str()),
                (StatusCode::OK, Some("already_applied"))
            );
            let status: (String, Option<String>) =
                sqlx::query_as("SELECT status, assigned_node_id FROM tasks WHERE id = $1")
                    .bind(uuid::Uuid::parse_str(replacement["id"].as_str().unwrap()).unwrap())
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(status, ("RUNNING".into(), Some("node-a".into())));
            assert_eq!(submit(&client, b, 1).await["status"], "QUEUED");
            assert_eq!(
                occupancy(&pool).await,
                [("node-a".into(), 4), ("node-b".into(), 2)]
            );
        })
        .await;
    }
}

#[tokio::test]
async fn idempotency_same_key_on_two_processes_allocates_once() {
    with_database(|url, schema| async move {
        let (first, second, markers) = processes(&url, &schema, true).await;
        let second = second.unwrap();
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let client = Client::new();
        let guard = hold_guard(&pool).await;
        let both = [&first.base_url, &second.base_url].map(|base| {
            tokio::spawn(request(
                client
                    .post(format!("{base}/tasks"))
                    .header("Idempotency-Key", "two-process-race")
                    .json(&json!({"name":"concurrent retry","gpu_count":1})),
            ))
        });
        wait_for_both(&pool, &markers).await;
        guard.commit().await.unwrap();
        let [one, two] = both;
        let (first_reply, second_reply) = (one.await.unwrap(), two.await.unwrap());
        assert_eq!(first_reply.1["task"]["id"], second_reply.1["task"]["id"]);
        let mut statuses = [first_reply.0, second_reply.0];
        statuses.sort_unstable();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);

        let ids: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM tasks")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            ids,
            [uuid::Uuid::parse_str(first_reply.1["task"]["id"].as_str().unwrap()).unwrap()]
        );
        assert_eq!(occupancy(&pool).await, [("node-b".into(), 1)]);
        for base in [&first.base_url, &second.base_url] {
            let (status, overview) = request(client.get(format!("{base}/overview"))).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(overview["tasks"], json!([first_reply.1["task"]]));
            assert_eq!(overview["nodes"][1]["allocated"], 1);
        }
    })
    .await;
}

#[tokio::test]
async fn per_key_lock_replays_same_submission_under_fine_grained_modes() {
    for strategy in ["node", "gpu"] {
        let strategy = strategy.to_owned();
        with_database(move |url, schema| async move {
            let (first, second, markers) =
                processes_with_strategy(&url, &schema, true, &strategy).await;
            let second = second.unwrap();
            let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
            let client = Client::new();
            let key = "fine-grained-same-key";
            let held_key = hold_submission_key(&pool, key).await;
            let both = [&first.base_url, &second.base_url].map(|base| {
                tokio::spawn(request(
                    client
                        .post(format!("{base}/tasks"))
                        .header("Idempotency-Key", key)
                        .json(&json!({"name":"same-key fine-grained", "gpu_count":1})),
                ))
            });
            wait_for_both_queries(&pool, &markers, "SELECT pg_advisory_xact_lock").await;
            held_key.commit().await.unwrap();
            let [one, two] = both;
            let (one, two) = (one.await.unwrap(), two.await.unwrap());
            assert_eq!(one.1["task"]["id"], two.1["task"]["id"]);
            let mut statuses = [one.0, two.0];
            statuses.sort_unstable();
            assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 1, "strategy={strategy}");
        })
        .await;
    }
}

#[tokio::test]
async fn same_task_end_is_serialized_by_task_row_in_fine_grained_modes() {
    for strategy in ["node", "gpu"] {
        let strategy = strategy.to_owned();
        with_database(move |url, schema| async move {
            let (first, second, markers) =
                processes_with_strategy(&url, &schema, true, &strategy).await;
            let second = second.unwrap();
            let client = Client::new();
            let task = submit(&client, &first.base_url, 1).await;
            let id = uuid::Uuid::parse_str(task["id"].as_str().unwrap()).unwrap();
            let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
            let held_task = hold_task(&pool, id).await;
            let endings = [
                tokio::spawn(request(
                    client.post(format!("{}/tasks/{id}/complete", first.base_url)),
                )),
                tokio::spawn(request(
                    client.post(format!("{}/tasks/{id}/cancel", second.base_url)),
                )),
            ];
            wait_for_both_queries(
                &pool,
                &markers,
                "SELECT id, name, gpu_count, priority, resource_name, accelerator_model, min_memory_mib, required_labels, queue_seq, status, assigned_node_id, retry_on_node_failure, attempt_count, last_failure_reason, runtime_estimate_ms FROM tasks",
            )
            .await;
            held_task.commit().await.unwrap();
            let [one, two] = endings;
            let (one, two) = (one.await.unwrap(), two.await.unwrap());
            assert!(
                [one.0, two.0].contains(&StatusCode::OK),
                "strategy={strategy}: {one:?} {two:?}"
            );
            assert!(
                [one.0, two.0].contains(&StatusCode::CONFLICT),
                "strategy={strategy}: {one:?} {two:?}"
            );
            let status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert!(matches!(status.as_str(), "COMPLETED" | "CANCELED"));
            let allocated: i64 =
                sqlx::query_scalar("SELECT count(*) FROM simulated_gpus WHERE task_id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(allocated, 0, "strategy={strategy}");
        })
        .await;
    }
}

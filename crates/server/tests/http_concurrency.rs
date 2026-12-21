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

async fn processes(
    url: &str,
    schema: &str,
    dual: bool,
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
    let first = ApiProcess::launch(launch("a").as_str(), schema).await;
    let second = if dual {
        Some(ApiProcess::launch(launch("b").as_str(), schema).await)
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

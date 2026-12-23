use platform_application::{StoreError, identity::Identity, simulation::SimulationStore};
use platform_domain::cluster::{AcceleratorSpec, NodeSpec};

mod common;

use axum::http::StatusCode;
use common::with_database;
use platform_postgres as store;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeMap;
use tokio::{net::TcpListener, task::JoinHandle};

async fn serve(pool: PgPool) -> (String, JoinHandle<()>) {
    let bind = std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR");
    let listener = TcpListener::bind(bind).await.unwrap();
    let url = format!("http://{}/api/v1/tasks", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        axum::serve(listener, common::simulation_router(pool))
            .await
            .unwrap();
    });
    (url, handle)
}

#[tokio::test]
async fn submit_reports_running_or_queued() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool).await;
        let client = reqwest::Client::new();

        for (count, status, node) in [
            (4, "RUNNING", json!("node-a")),
            (2, "RUNNING", json!("node-b")),
            (1, "QUEUED", Value::Null),
        ] {
            let response = client
                .post(&url)
                .json(&json!({"name": " 训练 ", "gpu_count": count}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CREATED);
            let task = &response.json::<Value>().await.unwrap()["task"];
            assert!(uuid::Uuid::parse_str(task["id"].as_str().unwrap()).is_ok());
            assert_eq!(task["name"], "训练");
            assert_eq!(task["gpu_count"], count);
            assert_eq!(task["priority"], 0);
            assert_eq!(task["status"], status);
            assert_eq!(task["current_node"], node);
        }
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn queued_task_reports_reason_point_estimate_and_persists_transition_times() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();
        let mut running_ids = Vec::new();
        for (name, gpu_count) in [("large", 4), ("medium", 2)] {
            let response = client
                .post(&url)
                .json(&json!({
                    "name": name,
                    "gpu_count": gpu_count,
                    "runtime_estimate_ms": 5_000
                }))
                .send()
                .await
                .unwrap();
            let body = response.json::<Value>().await.unwrap();
            assert_eq!(body["task"]["status"], "RUNNING");
            assert_eq!(body["task"]["runtime_estimate_ms"], 5_000);
            running_ids.push(body["task"]["id"].as_str().unwrap().to_owned());
        }

        let queued_response = client
            .post(&url)
            .json(&json!({"name":"waiting", "gpu_count":1}))
            .send()
            .await
            .unwrap();
        let queued = queued_response.json::<Value>().await.unwrap()["task"].clone();
        assert_eq!(queued["status"], "QUEUED");
        assert_eq!(queued["queue_estimate"]["reason"], "QUEUE_POLICY_BLOCKED");
        let estimate = queued["queue_estimate"]["estimated_start_in_ms"]
            .as_u64()
            .unwrap();
        assert!(
            (0..=5_000).contains(&estimate),
            "unexpected ETA {estimate} ms"
        );
        assert_eq!(queued["queue_estimate"]["confidence"], "MEDIUM");
        assert_eq!(queued["queue_estimate"]["fallback_runtime_used"], false);

        let running_start: bool =
            sqlx::query_scalar("SELECT run_started_at IS NOT NULL FROM tasks WHERE id = $1")
                .bind(uuid::Uuid::parse_str(&running_ids[0]).unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(running_start);
        let completed = client
            .post(format!("{}/{}/complete", url, running_ids[0]))
            .send()
            .await
            .unwrap();
        assert_eq!(completed.status(), StatusCode::OK);
        let terminal_at: bool =
            sqlx::query_scalar("SELECT terminal_at IS NOT NULL FROM tasks WHERE id = $1")
                .bind(uuid::Uuid::parse_str(&running_ids[0]).unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(terminal_at);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn completed_runtime_history_drives_the_matching_gpu_bucket_forecast() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();

        for (index, runtime_ms) in [50_i64, 100, 150].into_iter().enumerate() {
            let response = client
                .post(&url)
                .json(&json!({"name":format!("history-{index}"), "gpu_count":1}))
                .send()
                .await
                .unwrap();
            let task = response.json::<Value>().await.unwrap()["task"].clone();
            assert_eq!(task["status"], "RUNNING");
            sqlx::query(
                "UPDATE tasks SET run_started_at = statement_timestamp() - $2::BIGINT * interval '1 millisecond' WHERE id = $1",
            )
            .bind(uuid::Uuid::parse_str(task["id"].as_str().unwrap()).unwrap())
            .bind(runtime_ms)
            .execute(&pool)
            .await
            .unwrap();
            let finished = client
                .post(format!("{}/{}/complete", url, task["id"].as_str().unwrap()))
                .send()
                .await
                .unwrap();
            assert_eq!(finished.status(), StatusCode::OK);
        }

        for index in 0..6 {
            let response = client
                .post(&url)
                .json(&json!({"name":format!("occupy-{index}"), "gpu_count":1}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.json::<Value>().await.unwrap()["task"]["status"], "RUNNING");
        }
        let response = client
            .post(&url)
            .json(&json!({"name":"history-backed waiter", "gpu_count":1}))
            .send()
            .await
            .unwrap();
        let queued = response.json::<Value>().await.unwrap()["task"].clone();
        assert_eq!(queued["status"], "QUEUED");
        assert_eq!(queued["queue_estimate"]["reason"], "QUEUE_POLICY_BLOCKED");
        assert_eq!(queued["queue_estimate"]["confidence"], "HIGH");
        assert_eq!(queued["queue_estimate"]["fallback_runtime_used"], false);
        assert!(queued["queue_estimate"]["estimated_start_in_ms"].as_u64().unwrap() <= 200);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn simulated_retry_policy_is_returned_and_node_outage_requires_admin() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (tasks_url, server) = serve(pool).await;
        let client = reqwest::Client::new();
        let submitted = client
            .post(&tasks_url)
            .json(&json!({
                "name": "retryable",
                "gpu_count": 1,
                "retry_on_node_failure": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(submitted.status(), StatusCode::CREATED);
        let task = submitted.json::<Value>().await.unwrap()["task"].clone();
        assert_eq!(task["retry_on_node_failure"], true);
        assert_eq!(task["attempt_count"], 1);
        assert!(task.get("failure_reason").is_none());

        let availability = client
            .put(tasks_url.replace("/tasks", "/nodes/node-a/availability"))
            .json(&json!({ "available": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(availability.status(), StatusCode::FORBIDDEN);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn admin_node_outage_is_visible_and_fails_its_running_task() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let app = common::simulation_router(pool).layer(axum::Extension(Identity {
            subject: "test-admin".into(),
            username: "admin".into(),
            admin: true,
        }));
        let listener =
            TcpListener::bind(std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR"))
                .await
                .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::new();
        let task = client
            .post(format!("{base}/api/v1/tasks"))
            .json(&json!({ "name": "dies with node", "gpu_count": 3 }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["task"]
            .clone();
        assert_eq!(task["current_node"], "node-a");
        let down = client
            .put(format!("{base}/api/v1/nodes/node-a/availability"))
            .json(&json!({ "available": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(down.status(), StatusCode::NO_CONTENT);
        let overview = client
            .get(format!("{base}/api/v1/overview"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(overview["nodes"][0]["name"], "node-a");
        assert_eq!(overview["nodes"][0]["available"], false);
        assert_eq!(overview["tasks"][0]["status"], "FAILED");
        assert_eq!(overview["tasks"][0]["failure_reason"], "NODE_UNAVAILABLE");
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn task_constraints_wait_and_recover_on_matching_pool() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let database = store::PgStore::new(pool.clone());
        database
            .change_node_inventory(NodeSpec {
                id: "node-a".parse().unwrap(),
                labels: BTreeMap::from([("zone".into(), "west".into())]),
                accelerators: vec![AcceleratorSpec {
                    resource_name: "vendor.test/gpu".into(),
                    model: "A100".into(),
                    count: 4,
                    memory_mib: Some(40_000),
                }],
                location: None,
            })
            .await
            .unwrap();
        database
            .change_node_inventory(NodeSpec {
                id: "node-b".parse().unwrap(),
                labels: BTreeMap::from([("zone".into(), "east".into())]),
                accelerators: vec![AcceleratorSpec {
                    resource_name: "vendor.test/gpu".into(),
                    model: "A100".into(),
                    count: 2,
                    memory_mib: Some(80_000),
                }],
                location: None,
            })
            .await
            .unwrap();
        let (url, server) = serve(pool).await;
        let client = reqwest::Client::new();
        let blocker = client
            .post(&url)
            .json(&json!({"name":"occupy east", "gpu_count":2}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(blocker["task"]["current_node"], "node-b");

        let waiting = client
            .post(&url)
            .json(&json!({
                "name":"east memory-bound task",
                "gpu_count":1,
                "resource_name":"vendor.test/gpu",
                "model":"A100",
                "min_memory_mib":64_000,
                "required_labels":{"zone":"east"}
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(waiting["task"]["status"], "QUEUED");

        let released = client
            .post(format!(
                "{url}/{}/complete",
                blocker["task"]["id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(released.status(), StatusCode::OK);

        let snapshot = database.snapshot().await.unwrap();
        let waiting_task = snapshot
            .tasks
            .iter()
            .find(|task| task.id.to_string() == waiting["task"]["id"])
            .unwrap();
        assert_eq!(
            waiting_task.status,
            platform_domain::task::TaskStatus::Running
        );
        assert_eq!(waiting_task.current_node().unwrap().as_str(), "node-b");
        assert_eq!(
            waiting_task.accelerator.resource_name.as_deref(),
            Some("vendor.test/gpu")
        );
        assert_eq!(waiting_task.accelerator.model.as_deref(), Some("A100"));
        assert_eq!(waiting_task.accelerator.min_memory_mib, Some(64_000));
        assert_eq!(
            waiting_task
                .accelerator
                .required_labels
                .get("zone")
                .map(String::as_str),
            Some("east")
        );
        let east = snapshot
            .nodes
            .iter()
            .find(|node| node.id.as_str() == "node-b")
            .unwrap();
        assert_eq!(east.labels.get("zone").map(String::as_str), Some("east"));
        assert_eq!(east.accelerators[0].memory_mib, Some(80_000));
        let overview = client
            .get(format!("{}/overview", url.trim_end_matches("/tasks")))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(overview["nodes"][1]["labels"]["zone"], "east");
        assert_eq!(overview["nodes"][1]["accelerators"][0]["model"], "A100");
        assert_eq!(
            overview["nodes"][1]["accelerators"][0]["memory_mib"],
            80_000
        );
        assert_eq!(overview["tasks"][1]["resource_name"], "vendor.test/gpu");
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn accelerator_pools_are_not_combined_and_inventory_resize_preserves_owners() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let database = store::PgStore::new(pool.clone());
        database
            .change_node_inventory(NodeSpec {
                id: "node-a".parse().unwrap(),
                labels: BTreeMap::from([("region".into(), "west".into())]),
                accelerators: vec![
                    AcceleratorSpec {
                        resource_name: "vendor.test/gpu".into(),
                        model: "A100".into(),
                        count: 2,
                        memory_mib: Some(40_000),
                    },
                    AcceleratorSpec {
                        resource_name: "vendor.test/gpu".into(),
                        model: "H100".into(),
                        count: 2,
                        memory_mib: Some(80_000),
                    },
                ],
                location: None,
            })
            .await
            .unwrap();
        let (url, server) = serve(pool).await;
        let client = reqwest::Client::new();

        let cross_model = client
            .post(&url)
            .json(&json!({
                "name":"must fit one accelerator pool",
                "gpu_count":3,
                "resource_name":"vendor.test/gpu"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(cross_model.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let running = client
            .post(&url)
            .json(&json!({
                "name":"A100 exact fit",
                "gpu_count":2,
                "resource_name":"vendor.test/gpu",
                "model":"A100",
                "required_labels":{"region":"west"}
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(running["task"]["status"], "RUNNING");
        assert_eq!(running["task"]["current_node"], "node-a");

        let shrink = database
            .change_node_inventory(NodeSpec {
                id: "node-a".parse().unwrap(),
                labels: BTreeMap::from([("region".into(), "west".into())]),
                accelerators: vec![
                    AcceleratorSpec {
                        resource_name: "vendor.test/gpu".into(),
                        model: "A100".into(),
                        count: 1,
                        memory_mib: Some(40_000),
                    },
                    AcceleratorSpec {
                        resource_name: "vendor.test/gpu".into(),
                        model: "H100".into(),
                        count: 2,
                        memory_mib: Some(80_000),
                    },
                ],
                location: None,
            })
            .await;
        assert!(matches!(shrink, Err(StoreError::NodeInUse)));
        let before_release = database.snapshot().await.unwrap();
        let node = before_release
            .nodes
            .iter()
            .find(|node| node.id.as_str() == "node-a")
            .unwrap();
        assert_eq!(node.total, 4);
        assert_eq!(node.allocated, 2);

        let released = client
            .post(format!(
                "{url}/{}/complete",
                running["task"]["id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(released.status(), StatusCode::OK);
        database
            .change_node_inventory(NodeSpec {
                id: "node-a".parse().unwrap(),
                labels: BTreeMap::from([("region".into(), "west".into())]),
                accelerators: vec![
                    AcceleratorSpec {
                        resource_name: "vendor.test/gpu".into(),
                        model: "A100".into(),
                        count: 1,
                        memory_mib: Some(40_000),
                    },
                    AcceleratorSpec {
                        resource_name: "vendor.test/gpu".into(),
                        model: "H100".into(),
                        count: 2,
                        memory_mib: Some(80_000),
                    },
                ],
                location: None,
            })
            .await
            .unwrap();
        let after_resize = database.snapshot().await.unwrap();
        let node = after_resize
            .nodes
            .iter()
            .find(|node| node.id.as_str() == "node-a")
            .unwrap();
        assert_eq!(node.total, 3);
        assert_eq!(
            node.accelerators.iter().map(|pool| pool.total).sum::<u16>(),
            3
        );
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn task_priority_schedules_higher_priority_first_after_capacity_release() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool).await;
        let client = reqwest::Client::new();

        let occupying_a = client
            .post(&url)
            .json(&json!({"name":"occupying A", "gpu_count":4}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let occupying_b = client
            .post(&url)
            .json(&json!({"name":"occupying B", "gpu_count":2}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(occupying_a["task"]["status"], "RUNNING");
        assert_eq!(occupying_a["task"]["current_node"], "node-a");
        let low = client
            .post(&url)
            .json(&json!({"name":"older low priority", "gpu_count":1, "priority":-5}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let high = client
            .post(&url)
            .json(&json!({"name":"newer high priority", "gpu_count":2, "priority":5}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(low["task"]["status"], "QUEUED");
        assert_eq!(high["task"]["status"], "QUEUED");

        let released = client
            .post(format!(
                "{url}/{}/complete",
                occupying_b["task"]["id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(released.status(), StatusCode::OK);

        let snapshot = client
            .get(format!("{}/overview", url.trim_end_matches("/tasks")))
            .send()
            .await
            .unwrap();
        assert_eq!(snapshot.status(), StatusCode::OK);
        let snapshot = snapshot.json::<Value>().await.unwrap();
        let tasks = snapshot["tasks"].as_array().unwrap();
        let low = tasks
            .iter()
            .find(|task| task["id"] == low["task"]["id"])
            .unwrap();
        let high = tasks
            .iter()
            .find(|task| task["id"] == high["task"]["id"])
            .unwrap();
        assert_eq!(high["status"], "RUNNING");
        assert_eq!(high["current_node"], "node-b");
        assert_eq!(low["status"], "QUEUED");
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn cluster_scoped_simulation_submission_accepts_cli_priority_and_replays() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let cluster_tasks = format!(
            "{}/clusters/simulation/tasks",
            url.trim_end_matches("/tasks")
        );
        let client = reqwest::Client::new();
        let first = client
            .post(&cluster_tasks)
            .header("Idempotency-Key", "cli-priority-submit")
            .json(&json!({"name":"CLI task", "gpu_count":1, "priority":8}))
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::CREATED);
        let first = first.json::<Value>().await.unwrap();
        assert_eq!(first["task"]["priority"], 8);
        let replay = client
            .post(&cluster_tasks)
            .header("Idempotency-Key", "cli-priority-submit")
            .json(&json!({"name":"CLI task", "gpu_count":1, "priority":8}))
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::OK);
        assert_eq!(
            replay.json::<Value>().await.unwrap()["task"]["id"],
            first["task"]["id"]
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn submit_rejects_priority_outside_supported_range_without_writes() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let response = reqwest::Client::new()
            .post(&url)
            .json(&json!({"name":"invalid priority", "gpu_count":1, "priority":101}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = response.json::<Value>().await.unwrap();
        assert_eq!(body["error"]["code"], "INVALID_PRIORITY");
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn priority_migration_defaults_existing_shape_and_enforces_database_range() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        sqlx::query("INSERT INTO tasks (id, name, gpu_count, status) VALUES ($1, 'legacy task', 1, 'QUEUED')")
            .bind(uuid::Uuid::new_v4())
            .execute(&pool).await.unwrap();
        let (priority, queued_at_present): (i16, bool) = sqlx::query_as(
            "SELECT priority, queued_at IS NOT NULL FROM tasks WHERE name = 'legacy task'",
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(priority, 0);
        assert!(queued_at_present);
        let invalid = sqlx::query(
            "INSERT INTO tasks (id, name, gpu_count, priority, status) VALUES ($1, 'invalid priority', 1, 101, 'QUEUED')",
        ).bind(uuid::Uuid::new_v4()).execute(&pool).await;
        assert!(invalid.is_err(), "PostgreSQL must reject priority outside -100..=100");
    }).await;
}

#[tokio::test]
async fn aged_backfill_reserves_a_node_for_an_older_large_task() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();
        let occupying_b = client
            .post(&url)
            .json(&json!({"name":"occupying B", "gpu_count":2}))
            .send().await.unwrap().json::<Value>().await.unwrap();
        let occupying_a = client
            .post(&url)
            .json(&json!({"name":"occupying A", "gpu_count":4}))
            .send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(occupying_b["task"]["current_node"], "node-b");
        assert_eq!(occupying_a["task"]["current_node"], "node-a");
        let aged = client.post(&url)
            .json(&json!({"name":"aged three GPU task", "gpu_count":3}))
            .send().await.unwrap().json::<Value>().await.unwrap();
        let younger = client.post(&url)
            .json(&json!({"name":"younger one GPU task", "gpu_count":1}))
            .send().await.unwrap().json::<Value>().await.unwrap();
        let aged_id = aged["task"]["id"].as_str().unwrap();
        sqlx::query("UPDATE tasks SET queued_at = statement_timestamp() - interval '6 minutes' WHERE id = $1")
            .bind(uuid::Uuid::parse_str(aged_id).unwrap())
            .execute(&pool).await.unwrap();
        let wait_ms: i64 = sqlx::query_scalar("SELECT floor(extract(epoch FROM (statement_timestamp() - queued_at)) * 1000)::BIGINT FROM tasks WHERE id = $1")
            .bind(uuid::Uuid::parse_str(aged_id).unwrap()).fetch_one(&pool).await.unwrap();
        assert!(wait_ms >= 300_000, "queued age must exceed the backfill reservation limit: {wait_ms}");
        let response = client.post(format!("{url}/{}/complete", occupying_b["task"]["id"].as_str().unwrap()))
            .send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let overview = client.get(format!("{}/overview", url.trim_end_matches("/tasks")))
            .send().await.unwrap().json::<Value>().await.unwrap();
        let tasks = overview["tasks"].as_array().unwrap();
        let aged = tasks.iter().find(|task| task["id"] == aged["task"]["id"]).unwrap();
        let younger = tasks.iter().find(|task| task["id"] == younger["task"]["id"]).unwrap();
        assert_eq!(aged["status"], "QUEUED");
        assert_eq!(younger["status"], "RUNNING");
        assert_eq!(younger["current_node"], "node-b");
        client
            .post(format!(
                "{url}/{}/complete",
                occupying_a["task"]["id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap();
        let overview = client
            .get(format!("{}/overview", url.trim_end_matches("/tasks")))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let aged = overview["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["id"] == aged["id"])
            .unwrap();
        assert_eq!(aged["status"], "RUNNING");
        assert_eq!(aged["current_node"], "node-a");
        server.abort();
    }).await;
}

#[tokio::test]
async fn submit_reports_input_errors_without_writes() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();

        for (body, status, code) in [
            ("{", StatusCode::BAD_REQUEST, "INVALID_JSON"),
            ("[]", StatusCode::BAD_REQUEST, "INVALID_JSON"),
            (
                r#"{"name":" ","gpu_count":1.5}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_NAME",
            ),
            (
                r#"{"name":"训练","gpu_count":1.5}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_GPU_COUNT",
            ),
            (
                r#"{"name":"训练","gpu_count":"1"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_GPU_COUNT",
            ),
            (
                r#"{"name":"训练"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_GPU_COUNT",
            ),
            (
                r#"{"gpu_count":1}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_NAME",
            ),
            (
                r#"{"name":"训练","gpu_count":5}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "GPU_REQUEST_EXCEEDS_NODE",
            ),
            (
                r#"{"name":"训练","gpu_count":1,"priority":1.5}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_PRIORITY",
            ),
            (
                r#"{"name":"训练","gpu_count":1,"runtime_estimate_ms":0}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_RUNTIME_ESTIMATE",
            ),
            (
                r#"{"name":"训练","gpu_count":1,"runtime_estimate_ms":2147483648}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_RUNTIME_ESTIMATE",
            ),
        ] {
            let response = client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{body}");
            let value = response.json::<Value>().await.unwrap();
            assert_eq!(value["error"]["code"], code);
            assert_eq!(
                value["error"].as_object().unwrap().get("task"),
                Some(&Value::Null)
            );
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn end_reports_replay_and_conflict() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool).await;
        let client = reqwest::Client::new();
        let submitted = client
            .post(&url)
            .json(&json!({"name":"训练","gpu_count":4}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let id = submitted["task"]["id"].as_str().unwrap();
        for (action, outcome) in [("complete", "applied"), ("complete", "already_applied")] {
            let response = client
                .post(format!("{url}/{id}/{action}"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = response.json::<Value>().await.unwrap();
            assert_eq!(body["outcome"], outcome);
            assert_eq!(body["task"]["status"], "COMPLETED");
            assert_eq!(body["task"]["current_node"], Value::Null);
        }
        let response = client
            .post(format!("{url}/{id}/cancel"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = response.json::<Value>().await.unwrap();
        assert_eq!(body["error"]["code"], "TASK_STATE_CONFLICT");
        assert_eq!(body["error"]["task"]["id"], id);
        assert_eq!(body["error"]["task"]["status"], "COMPLETED");
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn end_rejects_missing_id() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool).await;
        let client = reqwest::Client::new();
        let unknown = uuid::Uuid::new_v4().to_string();
        for action in ["complete", "cancel"] {
            for (id, status, code) in [
                ("broken", StatusCode::BAD_REQUEST, "INVALID_TASK_ID"),
                (unknown.as_str(), StatusCode::NOT_FOUND, "TASK_NOT_FOUND"),
            ] {
                let response = client
                    .post(format!("{url}/{id}/{action}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), status);
                let body = response.json::<Value>().await.unwrap();
                assert_eq!(body["error"]["code"], code);
                assert_eq!(
                    body["error"].as_object().unwrap().get("task"),
                    Some(&Value::Null)
                );
            }
        }
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn idempotency_replay_returns_original_task_after_it_completes() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();
        let original = client
            .post(&url)
            .header("Idempotency-Key", "replay-completed")
            .json(&json!({"name":"训练甲","gpu_count":1}))
            .send()
            .await
            .unwrap();
        assert_eq!(original.status(), StatusCode::CREATED);
        let original: Value = original.json().await.unwrap();
        let id = original["task"]["id"].as_str().unwrap();
        let complete = client
            .post(format!("{url}/{id}/complete"))
            .send()
            .await
            .unwrap();
        assert_eq!(complete.status(), StatusCode::OK);

        let replay = client
            .post(&url)
            .header("Idempotency-Key", "replay-completed")
            .header("Content-Type", "application/json")
            .body(r#"{ "gpu_count": 1, "name": "训练甲" }"#)
            .send()
            .await
            .unwrap();
        let status = replay.status();
        let replay: Value = replay.json().await.unwrap();
        assert_eq!(replay["task"]["id"], id);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(replay["task"]["status"], "COMPLETED");
        assert_eq!(replay["task"]["current_node"], Value::Null);
        let counts: (i64, i64) =
            sqlx::query_as("SELECT count(*), count(*) FILTER (WHERE status='RUNNING') FROM tasks")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(counts, (1, 0));
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn idempotency_rejects_different_body_without_creating_task() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();
        let submit = |body| {
            client
                .post(&url)
                .header("Idempotency-Key", "conflicting-body")
                .json(&body)
                .send()
        };
        let original = submit(json!({"name":"训练甲","gpu_count":1}))
            .await
            .unwrap();
        assert_eq!(original.status(), StatusCode::CREATED);
        let original: Value = original.json().await.unwrap();
        for changed in [
            json!({"name":"训练乙","gpu_count":1}),
            json!({"name":"训练甲","gpu_count":2}),
            json!({"name":"训练甲","gpu_count":0}),
            json!([]),
            json!({"name":"训练甲","gpu_count":1,"metadata":{"version":2}}),
        ] {
            let conflict = submit(changed).await.unwrap();
            assert_eq!(conflict.status(), StatusCode::CONFLICT);
            let conflict: Value = conflict.json().await.unwrap();
            assert_eq!(conflict["error"]["code"], "IDEMPOTENCY_KEY_CONFLICT");
            assert!(conflict["error"]["task"].is_null());
        }
        let malformed = client
            .post(&url)
            .header("Idempotency-Key", "conflicting-body")
            .header("Content-Type", "application/json")
            .body("{")
            .send()
            .await
            .unwrap();
        assert_eq!(malformed.status(), StatusCode::CONFLICT);
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM tasks")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            ids,
            [uuid::Uuid::parse_str(original["task"]["id"].as_str().unwrap()).unwrap()]
        );
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn idempotency_key_conflicts_when_priority_changes() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();
        let first = client
            .post(&url)
            .header("Idempotency-Key", "priority-change")
            .json(&json!({"name":"train", "gpu_count":1, "priority":0}))
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::CREATED);
        let second = client
            .post(&url)
            .header("Idempotency-Key", "priority-change")
            .json(&json!({"name":"train", "gpu_count":1, "priority":1}))
            .send()
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::CONFLICT);
        assert_eq!(
            second.json::<Value>().await.unwrap()["error"]["code"],
            "IDEMPOTENCY_KEY_CONFLICT"
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn idempotency_key_can_be_reused_after_invalid_submission() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool).await;
        let client = reqwest::Client::new();
        for (count, expected) in [(0, 422), (1, 201), (1, 200)] {
            let response = client
                .post(&url)
                .header("Idempotency-Key", "retry-after-validation")
                .json(&json!({"name":"训练","gpu_count":count}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), expected);
        }
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn simulated_inventory_names_and_limits_come_from_the_database() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        sqlx::query("INSERT INTO nodes (id, capacity) VALUES ('gpu-worker-west', 8)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO simulated_gpus (node_id, gpu_index)
             SELECT 'gpu-worker-west', gpu_index::SMALLINT
             FROM generate_series(0, 7) AS gpu(gpu_index)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (url, server) = serve(pool).await;
        let response = reqwest::Client::new()
            .post(&url)
            .json(&json!({"name":"八卡训练","gpu_count":8}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let task: Value = response.json().await.unwrap();
        assert_eq!(task["task"]["current_node"], "gpu-worker-west");
        assert_eq!(task["task"]["status"], "RUNNING");
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn simulated_cluster_accepts_job_and_deployment_yaml_as_gpu_tasks() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();
        let job_yaml = r#"apiVersion: batch/v1
kind: Job
metadata:
  name: mock-training
spec:
  parallelism: 2
  template:
    spec:
      containers:
        - name: trainer
          image: example/trainer:latest
          resources:
            limits:
              nvidia.com/gpu: 1
      restartPolicy: Never
"#;
        let job_response = client
            .post(&url)
            .header("Idempotency-Key", "mock-yaml-job")
            .json(&json!({"manifest_yaml": job_yaml}))
            .send()
            .await
            .unwrap();
        assert_eq!(job_response.status(), StatusCode::CREATED);
        let job: Value = job_response.json().await.unwrap();
        assert_eq!(job["task"]["name"], "mock-training");
        assert_eq!(job["task"]["gpu_count"], 2);
        assert_eq!(job["task"]["status"], "RUNNING");
        assert_eq!(job["task"]["current_node"], "node-b");
        let replay = client
            .post(&url)
            .header("Idempotency-Key", "mock-yaml-job")
            .json(&json!({"manifest_yaml": job_yaml}))
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::OK);
        assert_eq!(
            replay.json::<Value>().await.unwrap()["task"]["id"],
            job["task"]["id"]
        );

        let deployment_yaml = r#"apiVersion: apps/v1
kind: Deployment
metadata:
  name: mock-inference
spec:
  replicas: 3
  selector:
    matchLabels:
      app: mock-inference
  template:
    metadata:
      labels:
        app: mock-inference
    spec:
      containers:
        - name: server
          image: example/server:latest
          resources:
            requests:
              nvidia.com/gpu: 1
      restartPolicy: Always
"#;
        let deployment_response = client
            .post(&url)
            .json(&json!({"manifest_yaml": deployment_yaml}))
            .send()
            .await
            .unwrap();
        assert_eq!(deployment_response.status(), StatusCode::CREATED);
        let deployment: Value = deployment_response.json().await.unwrap();
        assert_eq!(deployment["task"]["name"], "mock-inference");
        assert_eq!(deployment["task"]["gpu_count"], 3);
        assert_eq!(deployment["task"]["status"], "RUNNING");
        assert_eq!(deployment["task"]["current_node"], "node-a");

        let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tasks, 2);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn simulated_cluster_rejects_unsupported_yaml_without_writing_a_task() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (url, server) = serve(pool.clone()).await;
        let response = reqwest::Client::new()
            .post(&url)
            .json(&json!({"manifest_yaml": "apiVersion: v1\nkind: Service\nmetadata:\n  name: unsupported\n"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], "INVALID_MANIFEST");
        let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tasks, 0);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn inventory_changes_preserve_allocations_and_history() {
    common::with_database(|url, schema| async move {
        let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let store = platform_postgres::PgStore::new(pool);
        use platform_application::StoreError;
        use platform_domain::task::{FinishAction, TaskStatus, validate_submit};
        let node = "gpu-test-west".parse().unwrap();
        store.change_node(&node, Some(8), None).await.unwrap();
        let first = store
            .submit(validate_submit("占用", 8, 8).unwrap())
            .await
            .unwrap();
        let second = store
            .submit(validate_submit("排队", 8, 8).unwrap())
            .await
            .unwrap();
        assert_eq!(second.status, TaskStatus::Queued);
        assert!(matches!(
            store.change_node(&node, Some(7), None).await,
            Err(StoreError::NodeInUse)
        ));
        assert!(matches!(
            store.change_node(&node, None, None).await,
            Err(StoreError::NodeInUse)
        ));
        store
            .change_node(&"gpu-test-east".parse().unwrap(), Some(8), None)
            .await
            .unwrap();
        store.end(first.id, FinishAction::Complete).await.unwrap();
        store.change_node(&node, None, None).await.unwrap();
        let snapshot = store.snapshot().await.unwrap();
        assert!(snapshot.nodes.iter().all(|item| item.id != node));
        assert_eq!(snapshot.tasks[0].assigned_node_id, Some(node));
        assert_eq!(snapshot.tasks[1].status, TaskStatus::Running);
    })
    .await;
}

#[tokio::test]
async fn inventory_resize_and_submission_cannot_overallocate_a_node() {
    common::with_database(|url, schema| async move {
        use platform_application::StoreError;
        use platform_domain::task::{InputError, TaskStatus, validate_submit};
        use platform_postgres::PgStore;
        let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool);
        let node = "gpu-test-race".parse().unwrap();
        store.change_node(&node, Some(8), None).await.unwrap();
        let (resized, submitted) = tokio::join!(
            store.change_node(&node, Some(5), None),
            store.submit(validate_submit("并发申请", 8, 8).unwrap()),
        );
        let snapshot = store.snapshot().await.unwrap();
        let capacity = snapshot
            .nodes
            .iter()
            .find(|entry| entry.id == node)
            .unwrap();
        match (resized, submitted) {
            (Err(StoreError::NodeInUse), Ok(task)) => {
                assert_eq!(task.status, TaskStatus::Running);
                assert_eq!((capacity.total, capacity.allocated), (8, 8));
            }
            (Ok(()), Err(StoreError::InvalidSubmission(InputError::GpuRequestExceedsNode))) => {
                assert!(snapshot.tasks.is_empty());
                assert_eq!((capacity.total, capacity.allocated), (5, 0));
            }
            other => panic!("unexpected concurrent results: {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn simulation_inventory_persists_location_with_gpu_capacity() {
    common::with_database(|url, schema| async move {
        use platform_domain::cluster::NodeLocation;
        use platform_postgres::PgStore;
        let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool);
        let node = "gpu-london".parse().unwrap();
        let location = NodeLocation {
            label: "London".into(),
            region: Some("eu-west".into()),
            zone: Some("eu-west-2a".into()),
            latitude_microdegrees: Some(51_500_000),
            longitude_microdegrees: Some(-120_000),
        };
        store
            .change_node(&node, Some(8), Some(location.clone()))
            .await
            .unwrap();
        let snapshot = store.snapshot().await.unwrap();
        assert_eq!(snapshot.nodes[0].location, Some(location));
        assert_eq!(snapshot.nodes[0].total, 8);
    })
    .await;
}

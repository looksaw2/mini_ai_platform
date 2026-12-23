mod common;

use common::with_database;
use platform_postgres as store;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::{net::TcpListener, task::JoinHandle};

async fn start(pool: PgPool) -> (String, JoinHandle<()>) {
    let address = std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR");
    let listener = TcpListener::bind(address).await.unwrap();
    let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, common::simulation_router(pool))
            .await
            .unwrap();
    });
    (url, server)
}

#[tokio::test]
async fn overview_projects_history_and_idle_nodes() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let (url, server) = start(pool).await;
        let client = reqwest::Client::new();
        let first = client
            .post(format!("{url}/tasks"))
            .json(&json!({"name":"A", "gpu_count":4}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let original = first["task"]["id"].as_str().unwrap();
        let second = client
            .post(format!("{url}/tasks"))
            .json(&json!({"name":"候补", "gpu_count":3}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let queued = second["task"]["id"].as_str().unwrap();
        let ended = client
            .post(format!("{url}/tasks/{original}/complete"))
            .send()
            .await
            .unwrap();
        assert_eq!(ended.status(), reqwest::StatusCode::OK);
        let response = client.get(format!("{url}/overview")).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.json::<Value>().await.unwrap();
        assert_eq!(
            body["tasks"],
            json!([
                {"id":original,"name":"A","gpu_count":4,"priority":0,"resource_name":null,"model":null,"min_memory_mib":null,"required_labels":{},"current_node":null,"status":"COMPLETED"},
                {"id":queued,"name":"候补","gpu_count":3,"priority":0,"resource_name":null,"model":null,"min_memory_mib":null,"required_labels":{},"current_node":"node-a","status":"RUNNING"}
            ])
        );
        assert_eq!(
            body["nodes"],
            json!([
                {"name":"node-a","total":4,"allocated":3,"free":1,"available":true,"labels":{},"accelerators":[{"resource_name":"nvidia.com/gpu","model":"unspecified","memory_mib":null,"total":4,"allocated":3,"free":1}]},
                {"name":"node-b","total":2,"allocated":0,"free":2,"available":true,"labels":{},"accelerators":[{"resource_name":"nvidia.com/gpu","model":"unspecified","memory_mib":null,"total":2,"allocated":0,"free":2}]}
            ])
        );
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn overview_rejects_unavailable_or_invalid_state() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let (url, server) = start(pool.clone()).await;
        for _ in 0..2 {
            sqlx::query(
                "INSERT INTO tasks (id, name, gpu_count, status, assigned_node_id)
                 VALUES ($1, 'test', 3, 'RUNNING', 'node-a')",
            )
            .bind(uuid::Uuid::new_v4())
            .execute(&pool)
            .await
            .unwrap();
        }
        let client = reqwest::Client::new();
        let invalid = client.get(format!("{url}/overview")).send().await.unwrap();
        assert_eq!(invalid.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
        let invalid = invalid.json::<Value>().await.unwrap();
        assert_eq!(invalid["error"]["code"], "INTERNAL_ERROR");
        pool.close().await;
        let unavailable = client.get(format!("{url}/overview")).send().await.unwrap();
        assert_eq!(
            unavailable.status(),
            reqwest::StatusCode::SERVICE_UNAVAILABLE
        );
        let unavailable = unavailable.json::<Value>().await.unwrap();
        assert_eq!(unavailable["error"]["code"], "SERVICE_UNAVAILABLE");
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn overview_reads_consistent_snapshot_during_writes() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let (url, server) = start(pool).await;
        let client = reqwest::Client::new();
        let (first_running, ready) = tokio::sync::oneshot::channel();
        let (first_read, read_done) = tokio::sync::oneshot::channel();
        let writer = tokio::spawn({
            let client = client.clone();
            let url = url.clone();
            async move {
                let mut rendezvous = Some((first_running, read_done));
                for index in 0..24 {
                    let submitted: Value = client
                        .post(format!("{url}/tasks"))
                        .json(&json!({"name":format!("并行轮次 {index}"),"gpu_count":1}))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
                    if let Some((started, observed)) = rendezvous.take() {
                        started.send(()).unwrap();
                        observed.await.unwrap();
                    }
                    let id = submitted["task"]["id"].as_str().unwrap();
                    client
                        .post(format!("{url}/tasks/{id}/complete"))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                }
            }
        });

        tokio::time::timeout(std::time::Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        let mut release = Some(first_read);
        let mut active_during_read = false;
        for _ in 0..64 {
            let snapshot: Value = client
                .get(format!("{url}/overview"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let mut running = [0u64; 2];
            for task in snapshot["tasks"].as_array().unwrap() {
                if task["status"] == "RUNNING" {
                    let slot = match task["current_node"].as_str() {
                        Some("node-a") => 0,
                        Some("node-b") => 1,
                        _ => panic!("invalid node in running row"),
                    };
                    running[slot] += task["gpu_count"].as_u64().unwrap();
                } else {
                    assert!(task["current_node"].is_null());
                }
            }
            active_during_read |= running != [0, 0];
            if let Some(release) = release.take() {
                release.send(()).unwrap();
            }
            for (index, capacity) in [4, 2].into_iter().enumerate() {
                assert!(running[index] <= capacity);
                assert_eq!(snapshot["nodes"][index]["allocated"], running[index]);
                assert_eq!(snapshot["nodes"][index]["free"], capacity - running[index]);
            }
        }
        assert!(
            active_during_read,
            "the read loop must overlap an active allocation"
        );
        writer.await.unwrap();
        let after: Value = client
            .get(format!("{url}/overview"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(after["tasks"].as_array().unwrap().len(), 24);
        assert_eq!(after["nodes"][0]["allocated"], 0);
        assert_eq!(after["nodes"][1]["allocated"], 0);
        server.abort();
    })
    .await;
}

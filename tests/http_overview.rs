mod common;

use common::with_database;
use mini_ai_platform::{http, store};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::{net::TcpListener, task::JoinHandle};

async fn start(pool: PgPool) -> (String, JoinHandle<()>) {
    let address = std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR");
    let listener = TcpListener::bind(address).await.unwrap();
    let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, http::router(pool)).await.unwrap();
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
                {"id":original,"name":"A","gpu_count":4,"current_node":null,"status":"COMPLETED"},
                {"id":queued,"name":"候补","gpu_count":3,"current_node":"node-a","status":"RUNNING"}
            ])
        );
        assert_eq!(
            body["nodes"],
            json!([
                {"name":"node-a","total":4,"allocated":3,"free":1},
                {"name":"node-b","total":2,"allocated":0,"free":2}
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

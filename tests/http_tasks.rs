mod common;

use axum::http::StatusCode;
use common::with_database;
use mini_ai_platform::{http, store};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::{net::TcpListener, task::JoinHandle};

async fn serve(pool: PgPool) -> (String, JoinHandle<()>) {
    let bind = std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR");
    let listener = TcpListener::bind(bind).await.unwrap();
    let url = format!("http://{}/api/v1/tasks", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        axum::serve(listener, http::router(pool)).await.unwrap();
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
            assert_eq!(task["status"], status);
            assert_eq!(task["current_node"], node);
        }
        server.abort();
    })
    .await;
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

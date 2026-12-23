use axum::http::StatusCode;
use common::with_database;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::{net::TcpListener, task::JoinHandle};

mod common;

async fn serve(pool: PgPool) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind(std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR"))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        axum::serve(listener, common::simulation_router(pool))
            .await
            .unwrap();
    });
    (base, handle)
}

async fn submit(
    client: &reqwest::Client,
    base: &str,
    name: &str,
    gpu_count: u8,
    priority: i16,
) -> Value {
    let response = client
        .post(format!("{base}/api/v1/tasks"))
        .json(&json!({
            "name": name,
            "gpu_count": gpu_count,
            "priority": priority,
            "resource_name": "nvidia.com/gpu",
            "model": "unspecified"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json::<Value>().await.unwrap()["task"].clone()
}

#[tokio::test]
async fn task_list_applies_every_filter_and_allowlisted_sort() {
    with_database(|database_url, schema| async move {
        let pool = platform_postgres::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (base, server) = serve(pool.clone()).await;
        let client = reqwest::Client::new();
        let alpha = submit(&client, &base, "alpha", 4, 1).await;
        let beta = submit(&client, &base, "beta", 2, 10).await;
        let gamma = submit(&client, &base, "gamma", 1, -5).await;

        let set_created_at = |id: String, at: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query("UPDATE tasks SET created_at = $2::timestamptz WHERE id = $1")
                    .bind(uuid::Uuid::parse_str(&id).unwrap())
                    .bind(at)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        };
        set_created_at(
            alpha["id"].as_str().unwrap().to_owned(),
            "2020-01-01T00:00:00Z",
        )
        .await;
        set_created_at(
            beta["id"].as_str().unwrap().to_owned(),
            "2020-01-02T00:00:00Z",
        )
        .await;
        set_created_at(
            gamma["id"].as_str().unwrap().to_owned(),
            "2020-01-03T00:00:00Z",
        )
        .await;

        let cases = [
            ("status=QUEUED", vec!["gamma"]),
            ("name=bet", vec!["beta"]),
            ("node_id=node-b", vec!["beta"]),
            (
                "resource_name=nvidia.com%2Fgpu",
                vec!["alpha", "beta", "gamma"],
            ),
            ("model=unspecified", vec!["alpha", "beta", "gamma"]),
            (
                "created_after=2020-01-01T12%3A00%3A00Z&created_before=2020-01-03T12%3A00%3A00Z",
                vec!["beta", "gamma"],
            ),
        ];
        for (query, expected) in cases {
            let response = client
                .get(format!("{base}/api/v1/tasks?{query}&sort=name&order=asc"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "query {query}");
            let body = response.json::<Value>().await.unwrap();
            let names: Vec<_> = body["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, expected, "query {query}");
        }

        let sorted = client
            .get(format!("{base}/api/v1/tasks?sort=priority&order=desc"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let names: Vec<_> = sorted["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["beta", "alpha", "gamma"]);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn task_cursor_does_not_repeat_or_skip_existing_rows_after_an_insert() {
    with_database(|database_url, schema| async move {
        let pool = platform_postgres::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (base, server) = serve(pool).await;
        let client = reqwest::Client::new();
        submit(&client, &base, "alpha", 1, 0).await;
        submit(&client, &base, "bravo", 1, 0).await;
        submit(&client, &base, "charlie", 1, 0).await;

        let first = client
            .get(format!("{base}/api/v1/tasks?sort=name&order=asc&limit=2"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(first["items"][0]["name"], "alpha");
        assert_eq!(first["items"][1]["name"], "bravo");
        let cursor = first["next_cursor"].as_str().expect("second page cursor");

        submit(&client, &base, "aardvark", 1, 0).await;
        let second = client
            .get(format!(
                "{base}/api/v1/tasks?sort=name&order=asc&limit=2&cursor={cursor}"
            ))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let names: Vec<_> = second["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["charlie"]);
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn task_list_rejects_unknown_sort_and_malformed_cursor_and_returns_empty_pages() {
    with_database(|database_url, schema| async move {
        let pool = platform_postgres::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (base, server) = serve(pool).await;
        let client = reqwest::Client::new();
        for query in [
            "sort=assigned_node_id",
            "cursor=not-a-valid-cursor",
            "limit=0",
            "limit=101",
        ] {
            let response = client
                .get(format!("{base}/api/v1/tasks?{query}"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "query {query}");
        }
        let empty = client
            .get(format!("{base}/api/v1/tasks?name=no-such-task"))
            .send()
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::OK);
        let body = empty.json::<Value>().await.unwrap();
        assert_eq!(body["items"], json!([]));
        assert!(body["next_cursor"].is_null());
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn task_detail_returns_allocated_slots_attempts_and_status_history() {
    with_database(|database_url, schema| async move {
        let pool = platform_postgres::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (base, server) = serve(pool).await;
        let client = reqwest::Client::new();
        let task = submit(&client, &base, "detail-task", 2, 7).await;
        let id = task["id"].as_str().unwrap();

        let running = client
            .get(format!("{base}/api/v1/tasks/{id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(running.status(), StatusCode::OK);
        let detail = running.json::<Value>().await.unwrap();
        assert_eq!(detail["task"]["status"], "RUNNING");
        assert_eq!(detail["allocation"]["node_id"], "node-b");
        assert_eq!(detail["allocation"]["gpu_indices"], json!([0, 1]));
        assert_eq!(detail["attempts"][0]["attempt"], 1);
        assert_eq!(detail["attempts"][0]["node_id"], "node-b");
        let transitions: Vec<_> = detail["transitions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["to_status"].as_str().unwrap())
            .collect();
        assert_eq!(transitions, ["QUEUED", "RUNNING"]);

        let completed = client
            .post(format!("{base}/api/v1/tasks/{id}/complete"))
            .send()
            .await
            .unwrap();
        assert_eq!(completed.status(), StatusCode::OK);
        let finished = client
            .get(format!("{base}/api/v1/tasks/{id}"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(finished["task"]["status"], "COMPLETED");
        assert_eq!(finished["attempts"][0]["status"], "COMPLETED");
        assert_eq!(finished["allocation"]["gpu_indices"], json!([]));
        assert_eq!(finished["transitions"][2]["to_status"], "COMPLETED");
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn missing_task_detail_returns_not_found() {
    with_database(|database_url, schema| async move {
        let pool = platform_postgres::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let (base, server) = serve(pool).await;
        let response = reqwest::Client::new()
            .get(format!(
                "{base}/api/v1/tasks/00000000-0000-0000-0000-000000000000"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        server.abort();
    })
    .await;
}

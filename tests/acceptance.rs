mod common;
#[path = "support/process.rs"]
mod process;

use common::with_database;
use process::ApiProcess;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

struct Scenario {
    api: ApiProcess,
    client: Client,
}

impl Scenario {
    async fn start(url: &str, schema: &str) -> Self {
        let api = ApiProcess::launch(url, schema).await;
        assert!(api.child.id().is_some(), "fixture API process is running");
        Self {
            api,
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap(),
        }
    }

    async fn submit(&self, name: &str, count: u16) -> Value {
        let response = self
            .client
            .post(format!("{}/tasks", self.api.base_url))
            .json(&json!({ "name": name, "gpu_count": count }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json::<Value>().await.unwrap()["task"].clone()
    }

    async fn end(&self, id: &str, action: &str) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}/tasks/{id}/{action}", self.api.base_url))
            .send()
            .await
            .unwrap();
        (response.status(), response.json().await.unwrap())
    }

    async fn snapshot(&self) -> Value {
        self.client
            .get(format!("{}/overview", self.api.base_url))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn verify(&self, a: u16, b: u16) -> Value {
        let overview = self.snapshot().await;
        assert_eq!(
            overview["nodes"],
            json!([
                {"name":"node-a","total":4,"allocated":a,"free":4-a},
                {"name":"node-b","total":2,"allocated":b,"free":2-b}
            ])
        );
        let mut counts = [0u64; 2];
        for task in overview["tasks"].as_array().unwrap() {
            if task["status"] == "RUNNING" {
                let index = match task["current_node"].as_str() {
                    Some("node-a") => 0,
                    Some("node-b") => 1,
                    other => panic!("running task has invalid allocation {other:?}"),
                };
                counts[index] += task["gpu_count"].as_u64().unwrap();
            } else {
                assert!(task["current_node"].is_null());
            }
        }
        assert_eq!(counts, [u64::from(a), u64::from(b)]);
        overview
    }
}

fn id(task: &Value) -> &str {
    task["id"].as_str().unwrap()
}

fn task_at<'a>(overview: &'a Value, task: &Value, status: &str, node: Option<&str>) -> &'a Value {
    let current = overview["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["id"] == task["id"])
        .expect("task exists in the snapshot");
    assert_eq!(current["status"], status);
    assert_eq!(current["current_node"], json!(node));
    current
}

#[tokio::test]
async fn t1_to_t4_submission_and_backfill() {
    with_database(|url, schema| async move {
        let scenario = Scenario::start(&url, &schema).await;
        let a = scenario.submit("甲", 4).await;
        task_at(&scenario.verify(4, 0).await, &a, "RUNNING", Some("node-a"));
        let b = scenario.submit("乙", 2).await;
        task_at(&scenario.verify(4, 2).await, &b, "RUNNING", Some("node-b"));
        let c = scenario.submit("丙", 1).await;
        task_at(&scenario.verify(4, 2).await, &c, "QUEUED", None);
        assert_eq!(scenario.end(id(&a), "complete").await.0, StatusCode::OK);
        let result = scenario.verify(1, 2).await;
        task_at(&result, &a, "COMPLETED", None);
        task_at(&result, &c, "RUNNING", Some("node-a"));
    })
    .await;
}

#[tokio::test]
async fn t5_replay_after_reassignment() {
    with_database(|url, schema| async move {
        let s = Scenario::start(&url, &schema).await;
        let a = s.submit("甲", 4).await;
        let b = s.submit("乙", 2).await;
        let c = s.submit("丙", 1).await;
        assert_eq!(s.end(id(&a), "complete").await.0, StatusCode::OK);
        let before = s.verify(1, 2).await;
        task_at(&before, &c, "RUNNING", Some("node-a"));
        let completed_again = s.end(id(&a), "complete").await;
        assert_eq!(completed_again.1["outcome"], "already_applied");
        assert_eq!(s.verify(1, 2).await, before);
        s.submit("补满 A", 3).await;
        let d = s.submit("丁", 2).await;
        assert_eq!(d["status"], "QUEUED");
        assert_eq!(s.end(id(&b), "cancel").await.0, StatusCode::OK);
        let before = s.verify(4, 2).await;
        task_at(&before, &d, "RUNNING", Some("node-b"));
        let canceled_again = s.end(id(&b), "cancel").await;
        assert_eq!(canceled_again.1["outcome"], "already_applied");
        let conflict = s.end(id(&b), "complete").await;
        assert_eq!(conflict.0, StatusCode::CONFLICT);
        assert_eq!(conflict.1["error"]["task"]["status"], "CANCELED");
        assert_eq!(s.verify(4, 2).await, before);
    })
    .await;
}

#[tokio::test]
async fn t6_invalid_and_missing_are_unchanged() {
    with_database(|url, schema| async move {
        let s = Scenario::start(&url, &schema).await;
        s.submit("保留任务", 2).await;
        let before = s.verify(0, 2).await;
        for (body, status, code) in [
            ("{", 400, "INVALID_JSON"),
            (r#"{"name":" ","gpu_count":1}"#, 422, "INVALID_NAME"),
            (r#"{"name":"非法","gpu_count":0}"#, 422, "INVALID_GPU_COUNT"),
            (
                r#"{"name":"非法","gpu_count":1.5}"#,
                422,
                "INVALID_GPU_COUNT",
            ),
            (
                r#"{"name":"非法","gpu_count":5}"#,
                422,
                "GPU_REQUEST_EXCEEDS_NODE",
            ),
        ] {
            let response = s
                .client
                .post(format!("{}/tasks", s.api.base_url))
                .header("Content-Type", "application/json")
                .body(body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), status);
            assert_eq!(
                response.json::<Value>().await.unwrap()["error"]["code"],
                code
            );
            assert_eq!(s.snapshot().await, before);
        }
        let missing = uuid::Uuid::new_v4().to_string();
        for action in ["complete", "cancel"] {
            for (id, status, code) in [
                ("bad-id", 400, "INVALID_TASK_ID"),
                (&missing, 404, "TASK_NOT_FOUND"),
            ] {
                let response = s.end(id, action).await;
                assert_eq!(response.0.as_u16(), status);
                assert_eq!(response.1["error"]["code"], code);
                assert_eq!(s.snapshot().await, before);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn t7_fragmentation_and_queued_cancel() {
    with_database(|url, schema| async move {
        let s = Scenario::start(&url, &schema).await;
        let b = s.submit("先占 B", 2).await;
        s.submit("再占 A", 2).await;
        assert_eq!(s.end(id(&b), "complete").await.0, StatusCode::OK);
        s.verify(2, 0).await;
        let waiting = s.submit("碎片无法容纳", 4).await;
        task_at(&s.verify(2, 0).await, &waiting, "QUEUED", None);
        let conflict = s.end(id(&waiting), "complete").await;
        assert_eq!(conflict.0, StatusCode::CONFLICT);
        assert_eq!(conflict.1["error"]["task"]["status"], "QUEUED");
        assert_eq!(s.end(id(&waiting), "cancel").await.0, StatusCode::OK);
        task_at(&s.verify(2, 0).await, &waiting, "CANCELED", None);
    })
    .await;
}

#[tokio::test]
async fn t8_release_fills_multiple() {
    with_database(|url, schema| async move {
        let s = Scenario::start(&url, &schema).await;
        let a = s.submit("满 A", 4).await;
        s.submit("满 B", 2).await;
        let x = s.submit("第一项", 1).await;
        let y = s.submit("第二项", 1).await;
        assert_eq!(s.end(id(&a), "cancel").await.0, StatusCode::OK);
        let snapshot = s.verify(2, 2).await;
        task_at(&snapshot, &x, "RUNNING", Some("node-a"));
        task_at(&snapshot, &y, "RUNNING", Some("node-a"));
    })
    .await;
}

#[tokio::test]
async fn t10_skip_head_then_recover() {
    with_database(|url, schema| async move {
        let s = Scenario::start(&url, &schema).await;
        let a = s.submit("满 A", 4).await;
        let b = s.submit("满 B", 2).await;
        let first = s.submit("队首", 4).await;
        let later = s.submit("后到", 1).await;
        assert_eq!(s.end(id(&b), "complete").await.0, StatusCode::OK);
        let after_b = s.verify(4, 1).await;
        task_at(&after_b, &first, "QUEUED", None);
        task_at(&after_b, &later, "RUNNING", Some("node-b"));
        assert_eq!(s.end(id(&a), "complete").await.0, StatusCode::OK);
        let result = s.verify(4, 1).await;
        task_at(&result, &first, "RUNNING", Some("node-a"));
        task_at(&result, &later, "RUNNING", Some("node-b"));
        assert_eq!(result["tasks"][2]["id"], first["id"]);
        assert_eq!(result["tasks"][3]["id"], later["id"]);
    })
    .await;
}

#[tokio::test]
async fn t11_best_fit() {
    with_database(|url, schema| async move {
        let s = Scenario::start(&url, &schema).await;
        let b = s.submit("优先选较紧凑节点", 2).await;
        task_at(&s.verify(0, 2).await, &b, "RUNNING", Some("node-b"));
        let a = s.submit("保留整节点", 4).await;
        task_at(&s.verify(4, 2).await, &a, "RUNNING", Some("node-a"));
    })
    .await;
}

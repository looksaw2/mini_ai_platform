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
        Self {
            api: ApiProcess::launch(url, schema).await,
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

mod common;
#[path = "support/process.rs"]
mod process;

use common::with_database;
use process::ApiProcess;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::collections::HashSet;

async fn snapshot(client: &Client, api: &ApiProcess) -> Value {
    client
        .get(format!("{}/overview", api.base_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn submit(client: &Client, api: &ApiProcess, count: u16) -> Value {
    let response = client
        .post(format!("{}/tasks", api.base_url))
        .json(&json!({ "name": "M8 restart acceptance", "gpu_count": count }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json::<Value>().await.unwrap()["task"].clone()
}

fn stable_state(overview: &Value) -> Value {
    let mut tasks = overview["tasks"].as_array().unwrap().clone();
    let ids = tasks
        .iter()
        .map(|task| task["id"].as_str().unwrap())
        .collect::<HashSet<_>>();
    assert_eq!(ids.len(), tasks.len(), "task ids must be unique");
    for task in &mut tasks {
        task.as_object_mut().unwrap().remove("queue_estimate");
    }
    json!({ "tasks": tasks, "nodes": overview["nodes"] })
}

fn task<'a>(overview: &'a Value, id: &str) -> &'a Value {
    overview["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == id)
        .expect("task remains visible after process restart")
}

fn assert_usage(overview: &Value, node_a: u64, node_b: u64) {
    let nodes = overview["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    for (node, name, total, allocated) in [
        (&nodes[0], "node-a", 4u64, node_a),
        (&nodes[1], "node-b", 2u64, node_b),
    ] {
        assert_eq!(node["name"], name);
        assert_eq!(node["total"], total);
        assert_eq!(node["allocated"], allocated);
        assert_eq!(node["free"], total - allocated);
    }
}

#[tokio::test]
async fn m8_process_restart_preserves_queue_and_resumes_backfill() {
    with_database(|url, schema| async move {
        let client = Client::new();
        let mut before = ApiProcess::launch(&url, &schema).await;
        let first = submit(&client, &before, 4).await;
        let second = submit(&client, &before, 2).await;
        let queued_four = submit(&client, &before, 4).await;
        let queued_one = submit(&client, &before, 1).await;
        assert_eq!(first["status"], "RUNNING");
        assert_eq!(first["current_node"], "node-a");
        assert_eq!(second["status"], "RUNNING");
        assert_eq!(second["current_node"], "node-b");
        assert_eq!(queued_four["status"], "QUEUED");
        assert_eq!(queued_one["status"], "QUEUED");

        let saved = snapshot(&client, &before).await;
        assert_usage(&saved, 4, 2);
        let old_pid = before.child.id().expect("API process has a pid");
        before.child.kill().await.unwrap();

        let after = ApiProcess::launch(&url, &schema).await;
        assert_ne!(old_pid, after.child.id().expect("replacement has a pid"));
        let restored = snapshot(&client, &after).await;
        assert_eq!(stable_state(&restored), stable_state(&saved));
        assert_usage(&restored, 4, 2);

        let completed = client
            .post(format!(
                "{}/tasks/{}/complete",
                after.base_url,
                first["id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(completed.status(), StatusCode::OK);
        let resumed = snapshot(&client, &after).await;
        assert_eq!(
            task(&resumed, first["id"].as_str().unwrap())["status"],
            "COMPLETED"
        );
        assert_eq!(
            task(&resumed, queued_four["id"].as_str().unwrap())["status"],
            "RUNNING"
        );
        assert_eq!(
            task(&resumed, queued_four["id"].as_str().unwrap())["current_node"],
            "node-a"
        );
        assert_eq!(
            task(&resumed, queued_one["id"].as_str().unwrap())["status"],
            "QUEUED"
        );
        assert_usage(&resumed, 4, 2);
    })
    .await;
}

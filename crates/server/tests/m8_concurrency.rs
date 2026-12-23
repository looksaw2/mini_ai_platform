mod common;
#[path = "support/process.rs"]
mod process;

use common::with_database;
use process::ApiProcess;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};

const SEED: u64 = 46_675;
const CLIENTS: usize = 8;
const OPERATIONS: usize = 32;

fn next_random(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn verify_snapshot(overview: &Value) {
    let tasks = overview["tasks"].as_array().unwrap();
    let mut ids = HashSet::new();
    let mut usage = [0u64; 2];
    for task in tasks {
        assert!(ids.insert(task["id"].as_str().unwrap().to_owned()));
        let count = task["gpu_count"].as_u64().unwrap();
        assert!((1..=4).contains(&count));
        match task["status"].as_str() {
            Some("RUNNING") => {
                let index = match task["current_node"].as_str() {
                    Some("node-a") => 0,
                    Some("node-b") => 1,
                    other => panic!("running task has invalid node {other:?}: {task}"),
                };
                usage[index] += count;
            }
            Some("QUEUED" | "COMPLETED" | "CANCELED") => {
                assert!(
                    task["current_node"].is_null(),
                    "non-running task owns a node"
                );
            }
            other => panic!("unexpected task status {other:?}: {task}"),
        }
    }
    assert!(usage[0] <= 4, "node-a is over capacity: {}", usage[0]);
    assert!(usage[1] <= 2, "node-b is over capacity: {}", usage[1]);

    let nodes = overview["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    for (index, (name, capacity)) in [("node-a", 4u64), ("node-b", 2u64)].into_iter().enumerate() {
        assert_eq!(nodes[index]["name"], name);
        assert_eq!(nodes[index]["total"], capacity);
        assert_eq!(nodes[index]["allocated"], usage[index]);
        assert_eq!(nodes[index]["free"], capacity - usage[index]);
    }
}

#[tokio::test]
async fn m8_mixed_load_preserves_gpu_capacity_and_task_identity() {
    with_database(|url, schema| async move {
        let mut api = ApiProcess::launch(&url, &schema).await;
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let mut workers = tokio::task::JoinSet::new();

        for worker in 0..CLIENTS {
            let base = api.base_url.clone();
            let client = client.clone();
            workers.spawn(async move {
                let mut seed = SEED + worker as u64;
                let mut task_ids = Vec::new();
                let (mut submissions, mut accepted_ends, mut conflicts) = (0, 0, 0);
                for _ in 0..OPERATIONS {
                    let draw = next_random(&mut seed);
                    if draw % 5 < 3 || task_ids.is_empty() {
                        let response = client
                            .post(format!("{base}/tasks"))
                            .json(&json!({
                                "name": format!("M8 worker {worker}"),
                                "gpu_count": draw % 4 + 1
                            }))
                            .send()
                            .await
                            .unwrap();
                        assert_eq!(response.status(), StatusCode::CREATED);
                        let body = response.json::<Value>().await.unwrap();
                        task_ids.push(body["task"]["id"].as_str().unwrap().to_owned());
                        submissions += 1;
                    } else {
                        let id = &task_ids[(next_random(&mut seed) % task_ids.len() as u64) as usize];
                        let action = if draw.is_multiple_of(2) {
                            "complete"
                        } else {
                            "cancel"
                        };
                        let response = client
                            .post(format!("{base}/tasks/{id}/{action}"))
                            .send()
                            .await
                            .unwrap();
                        match response.status() {
                            StatusCode::OK => accepted_ends += 1,
                            StatusCode::CONFLICT => conflicts += 1,
                            status => panic!("unexpected end response for {action}: {status}"),
                        }
                    }
                    let overview = client
                        .get(format!("{base}/overview"))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap()
                        .json::<Value>()
                        .await
                        .unwrap();
                    verify_snapshot(&overview);
                }
                (task_ids, submissions, accepted_ends, conflicts)
            });
        }

        let (task_ids, submissions, accepted_ends, conflicts) =
            tokio::time::timeout(Duration::from_secs(60), async {
                let mut all_ids = Vec::new();
                let (mut submissions, mut accepted_ends, mut conflicts) = (0, 0, 0);
                while let Some(result) = workers.join_next().await {
                    let (ids, added, ended, conflicted) = result.unwrap();
                    all_ids.extend(ids);
                    submissions += added;
                    accepted_ends += ended;
                    conflicts += conflicted;
                }
                (all_ids, submissions, accepted_ends, conflicts)
            })
            .await
            .expect("mixed workload should finish within one minute");
        assert_eq!(submissions + accepted_ends + conflicts, CLIENTS * OPERATIONS);
        assert!(submissions > 0 && accepted_ends > 0);

        let unique_ids = task_ids.iter().cloned().collect::<HashSet<_>>();
        assert_eq!(unique_ids.len(), submissions, "each submit creates one task");
        let final_state = client
            .get(format!("{}/overview", api.base_url))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        verify_snapshot(&final_state);
        let persisted_ids = final_state["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|task| task["id"].as_str().unwrap().to_owned())
            .collect::<HashSet<_>>();
        assert_eq!(persisted_ids, unique_ids, "all accepted tasks persist exactly once");
        api.child.kill().await.unwrap();
        eprintln!(
            "seed={SEED} clients={CLIENTS} operations={} submits={submissions} accepted_ends={accepted_ends} conflicts={conflicts} invariant_failures=0",
            CLIENTS * OPERATIONS
        );
    })
    .await;
}

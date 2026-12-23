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
        Self::from_api(api)
    }

    fn from_api(api: ApiProcess) -> Self {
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
        let mut snapshot: Value = self
            .client
            .get(format!("{}/overview", self.api.base_url))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(tasks) = snapshot["tasks"].as_array_mut() {
            for task in tasks {
                task.as_object_mut().unwrap().remove("queue_estimate");
            }
        }
        snapshot
    }

    async fn verify(&self, a: u16, b: u16) -> Value {
        let overview = self.snapshot().await;
        let nodes = overview["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        for (index, (name, total, allocated)) in [("node-a", 4u16, a), ("node-b", 2u16, b)]
            .into_iter()
            .enumerate()
        {
            let node = &nodes[index];
            assert_eq!(node["name"], name);
            assert_eq!(node["total"], total);
            assert_eq!(node["allocated"], allocated);
            assert_eq!(node["free"], total - allocated);
            assert_eq!(node["labels"], json!({}));
            assert_eq!(
                node["accelerators"],
                json!([{
                    "resource_name":"nvidia.com/gpu",
                    "model":"unspecified",
                    "memory_mib":null,
                    "total":total,
                    "allocated":allocated,
                    "free":total - allocated,
                }])
            );
        }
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

async fn configured(url: &str, schema: &str, settings: &[(&str, &str)]) -> Scenario {
    Scenario::from_api(ApiProcess::launch_configured(url, schema, settings).await)
}

async fn assert_slots(pool: &sqlx::PgPool) {
    let mismatches: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks t WHERE
         (SELECT count(*) FROM simulated_gpus g WHERE g.task_id = t.id)
             <> CASE WHEN t.status = 'RUNNING' THEN t.gpu_count ELSE 0 END
         OR EXISTS (SELECT FROM simulated_gpus g WHERE g.task_id = t.id
                    AND g.node_id IS DISTINCT FROM t.assigned_node_id)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        mismatches, 0,
        "each running task must own its exact slots on one node"
    );
}

#[tokio::test]
async fn placement_comparison_in_every_lock_mode() {
    for lock in ["global", "node", "gpu"] {
        for (algorithm, nodes, last, used) in [
            (
                "best_fit",
                ["node-b", "node-b", "node-a", "node-a"],
                "RUNNING",
                [4, 2],
            ),
            ("first_fit", ["node-a"; 4], "RUNNING", [4, 2]),
            (
                "worst_fit",
                ["node-a", "node-a", "node-a", "node-b"],
                "QUEUED",
                [3, 1],
            ),
        ] {
            with_database(move |url, schema| async move {
                let s = configured(
                    &url,
                    &schema,
                    &[
                        ("SCHEDULER_CONCURRENCY_STRATEGY", lock),
                        ("SCHEDULER_PLACEMENT_STRATEGY", algorithm),
                    ],
                )
                .await;
                for node in nodes {
                    assert_eq!(
                        s.submit("one", 1).await["current_node"],
                        node,
                        "{lock}/{algorithm}"
                    );
                }
                assert_eq!(
                    s.submit("pair", 2).await["status"],
                    last,
                    "{lock}/{algorithm}"
                );
                s.verify(used[0], used[1]).await;
                let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
                    .await
                    .unwrap();
                assert_slots(&pool).await;
                println!(
                    "{lock}/{algorithm} [1,1,1,1,2] allocated={}/6 last={last}",
                    used[0] + used[1]
                );
            })
            .await;
        }
    }
}

#[tokio::test]
async fn queue_policy_controls_head_blocking_and_resource_order() {
    for lock in ["global", "node", "gpu"] {
        for (policy, first, second, after_release) in [
            ("strict_fifo", 1, 2, 0),
            ("backfill", 1, 2, 1),
            ("largest_first", 1, 2, 2),
            ("smallest_first", 2, 1, 1),
        ] {
            with_database(move |url, schema| async move {
                let s = configured(
                    &url,
                    &schema,
                    &[
                        ("SCHEDULER_CONCURRENCY_STRATEGY", lock),
                        ("SCHEDULER_QUEUE_POLICY", policy),
                        ("SCHEDULER_RECONCILE_INTERVAL_MS", "20"),
                    ],
                )
                .await;
                let a = s.submit("A", 4).await;
                let b = s.submit("B", 2).await;
                let head = s.submit("head", 4).await;
                let x = s.submit("x", first).await;
                let y = s.submit("y", second).await;
                assert_eq!(s.end(id(&b), "cancel").await.0, StatusCode::OK);
                let view = s.verify(4, after_release).await;
                task_at(&view, &head, "QUEUED", None);
                for (task, size) in [(&x, first), (&y, second)] {
                    if size == after_release {
                        task_at(&view, task, "RUNNING", Some("node-b"));
                    } else {
                        task_at(&view, task, "QUEUED", None);
                    }
                }
                if policy == "strict_fifo" {
                    assert_eq!(s.submit("late", 1).await["status"], "QUEUED");
                    let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
                        .await
                        .unwrap();
                    assert_slots(&pool).await;
                    s.verify(4, 0).await;
                }
                assert_eq!(s.end(id(&a), "complete").await.0, StatusCode::OK);
                let view = s.snapshot().await;
                if policy == "smallest_first" {
                    task_at(&view, &x, "RUNNING", Some("node-a"));
                    task_at(&view, &head, "QUEUED", None);
                } else {
                    task_at(&view, &head, "RUNNING", Some("node-a"));
                }
                assert_eq!(
                    s.end(id(&a), "complete").await.1["outcome"],
                    "already_applied"
                );
                assert_eq!(s.snapshot().await, view);
                let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
                    .await
                    .unwrap();
                assert_slots(&pool).await;
            })
            .await;
        }
    }
}

#[tokio::test]
async fn ties_and_device_order_are_injected_for_keyed_submissions() {
    for lock in ["global", "node", "gpu"] {
        with_database(move |url, schema| async move {
            let s = configured(&url, &schema, &[
                ("SCHEDULER_CONCURRENCY_STRATEGY", lock),
                ("SCHEDULER_TIE_BREAK", "name_desc"),
                ("SCHEDULER_GPU_ORDER", "highest_first"),
            ]).await;
            let b = s.submit("B", 2).await;
            s.submit("half A", 2).await;
            s.end(id(&b),"complete").await;
            for expected in [201,200] {
                let response=s.client.post(format!("{}/tasks",s.api.base_url))
                    .header("Idempotency-Key","retry")
                    .json(&json!({"name":"tie","gpu_count":1})).send().await.unwrap();
                assert_eq!(response.status().as_u16(),expected);
                assert_eq!(response.json::<Value>().await.unwrap()["task"]["current_node"],"node-b");
            }
            let pool = platform_postgres::connect(url.parse().unwrap(), &schema).await.unwrap();
            let slots:Vec<(String,i16)> = sqlx::query_as("SELECT node_id,gpu_index FROM simulated_gpus WHERE task_id IS NOT NULL ORDER BY 1,2")
                .fetch_all(&pool).await.unwrap();
            assert_eq!(slots,[("node-a".into(),2),("node-a".into(),3),("node-b".into(),1)]);
            use platform_application::simulation::SimulationStore;
            use platform_postgres::{PgStore, SchedulerConcurrencyStrategy, SchedulerSettings};
            use platform_scheduler::{GpuOrder, SchedulingPolicy};
            let store=PgStore::with_settings(pool.clone(),SchedulerSettings{
                concurrency:SchedulerConcurrencyStrategy::parse(lock).unwrap(),
                policy:SchedulingPolicy{gpu_order:GpuOrder::HighestFirst,..Default::default()},
                task_duration_ms:None,
                node_failure_retry_count: 1,
                queue_eta_min_history: 3,
                queue_eta_history_limit: 50,
                queue_eta_fallback_runtime_ms: 60_000,
                queue_eta_contention_ttl_ms: 5_000,
            });
            store.change_node(&"node-a".parse().unwrap(), Some(3), None).await.unwrap();
            let resized:Vec<i16> = sqlx::query_scalar("SELECT gpu_index FROM simulated_gpus WHERE node_id='node-a' AND task_id IS NOT NULL ORDER BY 1")
                .fetch_all(&pool).await.unwrap();
            assert_eq!(resized,[1,2]);
            assert_slots(&pool).await;
        }).await;
    }
}

#[tokio::test]
async fn timed_executor_recovers_after_restart_and_only_times_running_tasks() {
    use std::time::Duration;
    for lock in ["global", "node", "gpu"] {
        with_database(move |url, schema| async move {
            let settings = [
                ("SCHEDULER_CONCURRENCY_STRATEGY", lock),
                ("SIM_EXECUTION_MODE", "timed"),
                ("SIM_TASK_DURATION_MS", "1000"),
                ("SCHEDULER_RECONCILE_INTERVAL_MS", "25"),
            ];
            let mut s = configured(&url, &schema, &settings).await;
            let first = s.submit("timer", 4).await;
            let canceled = s.submit("canceled", 2).await;
            let next = s.submit("next", 4).await;
            assert_eq!(next["status"], "QUEUED");
            assert_eq!(s.end(id(&canceled), "cancel").await.0, StatusCode::OK);
            s.api.child.kill().await.unwrap();
            let pool = platform_postgres::connect(url.parse().unwrap(), &schema)
                .await
                .unwrap();
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM tasks WHERE auto_complete_at IS NOT NULL")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(count, 1);
            tokio::time::sleep(Duration::from_millis(1050)).await;
            let (one, two) = tokio::join!(
                configured(&url, &schema, &settings),
                configured(&url, &schema, &settings)
            );
            tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    let view = one.snapshot().await;
                    if view["tasks"][0]["status"] == "COMPLETED" {
                        task_at(&view, &canceled, "CANCELED", None);
                        task_at(&view, &next, "RUNNING", Some("node-a"));
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("restart must release and backfill overdue tasks");
            assert_eq!(
                two.end(id(&first), "complete").await.1["outcome"],
                "already_applied"
            );
            assert_slots(&pool).await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while two.snapshot().await["tasks"][2]["status"] != "COMPLETED" {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("promoted task receives its own deadline");
            two.verify(0, 0).await;
            assert_slots(&pool).await;
        })
        .await;
    }
}

#[tokio::test]
async fn restart_rechecks_existing_queue_when_switching_policy() {
    with_database(|url, schema| async move {
        let mut s = configured(
            &url,
            &schema,
            &[
                ("SCHEDULER_CONCURRENCY_STRATEGY", "global"),
                ("SCHEDULER_QUEUE_POLICY", "strict_fifo"),
            ],
        )
        .await;
        let a = s.submit("running", 4).await;
        let head = s.submit("blocked", 4).await;
        let b = s.submit("fits", 1).await;
        assert_eq!(b["status"], "QUEUED");
        s.api.child.kill().await.unwrap();
        let s = Scenario::start(&url, &schema).await;
        let view = s.verify(4, 1).await;
        task_at(&view, &a, "RUNNING", Some("node-a"));
        task_at(&view, &head, "QUEUED", None);
        task_at(&view, &b, "RUNNING", Some("node-b"));
    })
    .await;
}

#[tokio::test]
async fn simulated_manifest_can_require_an_exact_accelerator_resource() {
    with_database(|url, schema| async move {
        let s = configured(&url, &schema, &[("SIM_GPU_RESOURCE", "vendor.test/accel")]).await;
        for invalid in ["-1", "1.5", "false", "null"] {
            let yaml = include_str!("../../../examples/kubernetes/gpu-job.yaml")
                .replace("nvidia.com/gpu", "vendor.test/accel")
                .replace("parallelism: 1", &format!("parallelism: {invalid}"));
            let reply = s
                .client
                .post(format!("{}/tasks", s.api.base_url))
                .json(&json!({"manifest_yaml":yaml}))
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status().as_u16(), 422);
        }
        for (resource, status) in [("nvidia.com/gpu", 422), ("vendor.test/accel", 201)] {
            let yaml = include_str!("../../../examples/kubernetes/gpu-job.yaml")
                .replace("nvidia.com/gpu", resource);
            let reply = s
                .client
                .post(format!("{}/clusters/simulation/tasks", s.api.base_url))
                .json(&json!({"manifest_yaml":yaml}))
                .send()
                .await
                .unwrap();
            let actual = reply.status();
            let body = reply.text().await.unwrap();
            assert_eq!(actual.as_u16(), status, "unexpected response body: {body}");
        }
        let view = s.snapshot().await;
        assert_eq!(view["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(view["tasks"][0]["status"], "RUNNING");
        assert_eq!(view["tasks"][0]["current_node"], "node-b");
        assert_eq!(
            view["nodes"][1]["accelerators"][0]["resource_name"],
            "vendor.test/accel"
        );
        assert_eq!(view["nodes"][1]["allocated"], 2);
    })
    .await;
}

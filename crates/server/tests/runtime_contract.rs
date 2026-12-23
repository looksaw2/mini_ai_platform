use platform_application::simulation::SimulationStore;

mod common;

use std::process::Stdio;

use common::with_database;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::{Duration, timeout},
};

fn application(database_url: &str, schema: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mini_ai_platform"));
    command
        .env_clear()
        .env("DATABASE_URL", database_url)
        .env("MINI_AI_DISABLE_DOTENV", "1")
        .env("DB_SCHEMA", schema)
        .env(
            "SIM_CLUSTERS_JSON",
            crate::common::simulation_fixture(schema),
        )
        .env("SIM_LEGACY_CLUSTER_ID", "simulation")
        .env(
            "BIND_ADDR",
            std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR"),
        )
        .kill_on_drop(true);
    command
}

#[tokio::test]
async fn t12a_backend_requires_environment() {
    with_database(|url, schema| async move {
        let directory = tempfile::tempdir().unwrap();
        let parsed_url = url::Url::parse(&url).unwrap();
        let password = parsed_url.password().expect("test DSN includes a password");
        for (variable, invalid) in [
            ("DATABASE_URL", "invalid-dsn"),
            ("DB_SCHEMA", "pg_catalog"),
            ("BIND_ADDR", "invalid-address"),
        ] {
            for value in [None, Some(""), Some(invalid)] {
                let mut command = application(&url, &schema);
                command.current_dir(directory.path());
                match value {
                    None => {
                        command.env_remove(variable);
                    }
                    Some(value) => {
                        command.env(variable, value);
                    }
                }
                let output = timeout(Duration::from_secs(10), command.output())
                    .await
                    .expect("bad configuration must not serve")
                    .unwrap();
                assert!(!output.status.success(), "{variable} {value:?}");
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(!stdout.contains("LISTENING"));
                assert!(stderr.contains(variable), "{stderr}");
                assert!(!stderr.contains(password));
            }
        }
    })
    .await;
}

#[tokio::test]
async fn t12a_backend_binds_from_environment() {
    with_database(|url, decoy_schema| async move {
        let decoy = store_for_probe(&url, &decoy_schema).await;
        insert_marker(&decoy, "其他 schema").await;
        with_database(move |url, schema| async move {
            let selected = store_for_probe(&url, &schema).await;
            insert_marker(&selected, "所选 schema").await;
            let directory = tempfile::tempdir().unwrap();
            let mut child = application(&url, &schema)
                .current_dir(directory.path())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let line = timeout(Duration::from_secs(10), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .expect("ready line");
            let address: std::net::SocketAddr = line
                .strip_prefix("LISTENING ")
                .expect("ready address in startup output")
                .parse()
                .unwrap();
            let requested: std::net::SocketAddr =
                std::env::var("TEST_BIND_ADDR").unwrap().parse().unwrap();
            assert_eq!(address.ip(), requested.ip());
            if requested.port() != 0 {
                assert_eq!(address.port(), requested.port());
            }
            let client = reqwest::Client::new();
            let base = format!("http://{address}/api/v1");
            let before = overview(&client, &base).await;
            assert_eq!(before["tasks"].as_array().unwrap().len(), 1);
            assert_eq!(before["tasks"][0]["name"], "所选 schema");
            let response = client
                .post(format!("{base}/tasks"))
                .json(&serde_json::json!({"name":"真实API", "gpu_count":1}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::CREATED);
            child.kill().await.unwrap();

            let stored: Vec<String> =
                sqlx::query_scalar("SELECT name FROM tasks ORDER BY queue_seq")
                    .fetch_all(&selected)
                    .await
                    .unwrap();
            assert_eq!(stored, ["所选 schema", "真实API"]);
        })
        .await;
        let untouched: Vec<String> = sqlx::query_scalar("SELECT name FROM tasks")
            .fetch_all(&decoy)
            .await
            .unwrap();
        assert_eq!(untouched, ["其他 schema"]);
    })
    .await;
}

async fn insert_marker(pool: &sqlx::PgPool, name: &str) {
    sqlx::query("INSERT INTO tasks (id, name, gpu_count, status) VALUES ($1, $2, 1, 'CANCELED')")
        .bind(uuid::Uuid::new_v4())
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
}

async fn store_for_probe(url: &str, schema: &str) -> sqlx::PgPool {
    platform_postgres::connect(url.parse().expect("test DSN"), schema)
        .await
        .unwrap()
}

#[tokio::test]
async fn t12a_backend_rejects_missing_schema() {
    with_database(|url, schema| async move {
        let absent = format!("{schema}_absent");
        let output = timeout(Duration::from_secs(4), application(&url, &absent).output())
            .await
            .expect("missing schema must fail during startup")
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("DB_SCHEMA"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("LISTENING"));
    })
    .await;
}

#[path = "support/process.rs"]
mod process;

#[tokio::test]
async fn t12b_two_processes_share_state() {
    with_database(|url, schema| async move {
        let mut a = process::ApiProcess::launch(&url, &schema).await;
        let client = reqwest::Client::new();
        let mut submitted = Vec::new();
        for count in [4, 2, 1] {
            let response = client
                .post(format!("{}/tasks", a.base_url))
                .json(&serde_json::json!({"name":"handoff", "gpu_count":count}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::CREATED);
            submitted.push(response.json::<serde_json::Value>().await.unwrap()["task"].clone());
        }
        let original = submitted[0]["id"].as_str().unwrap();
        let original_b = submitted[1]["id"].as_str().unwrap();
        let waiting = submitted[2]["id"].as_str().unwrap();
        assert_eq!(submitted[2]["status"], "QUEUED");

        let mut b = process::ApiProcess::launch(&url, &schema).await;
        assert_ne!(a.child.id(), b.child.id());
        assert_ne!(a.base_url, b.base_url);
        eprintln!(
            "T12b A={:?} {} B={:?} {}",
            a.child.id(),
            a.base_url,
            b.child.id(),
            b.base_url
        );

        let before = overview(&client, &b.base_url).await;
        let submitted = without_queue_estimates(serde_json::json!(submitted));
        assert_eq!(without_queue_estimates(before["tasks"].clone()), submitted);
        let complete = client
            .post(format!("{}/tasks/{original}/complete", b.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(complete.status(), reqwest::StatusCode::OK);
        let after_a = overview(&client, &a.base_url).await;
        assert_eq!(
            without_queue_estimates(after_a.clone()),
            without_queue_estimates(overview(&client, &b.base_url).await)
        );
        assert_eq!(after_a["tasks"][0]["status"], "COMPLETED");
        assert_eq!(after_a["tasks"][2]["id"], waiting);
        assert_eq!(after_a["tasks"][2]["status"], "RUNNING");
        assert_eq!(after_a["tasks"][2]["current_node"], "node-a");

        a.child.kill().await.unwrap();
        let cancel = client
            .post(format!("{}/tasks/{original_b}/cancel", b.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(cancel.status(), reqwest::StatusCode::OK);
        let final_view = overview(&client, &b.base_url).await;
        assert_eq!(final_view["tasks"][1]["status"], "CANCELED");
        assert_eq!(final_view["tasks"][2], after_a["tasks"][2]);
        assert_eq!(
            final_view["nodes"],
            serde_json::json!([
                {"name":"node-a","available":true,"total":4,"allocated":1,"free":3,"labels":{},"accelerators":[{"resource_name":"nvidia.com/gpu","model":"unspecified","memory_mib":null,"total":4,"allocated":1,"free":3}]},
                {"name":"node-b","available":true,"total":2,"allocated":0,"free":2,"labels":{},"accelerators":[{"resource_name":"nvidia.com/gpu","model":"unspecified","memory_mib":null,"total":2,"allocated":0,"free":2}]}
            ])
        );
        b.child.kill().await.unwrap();
    })
    .await;
}

fn without_queue_estimates(mut value: serde_json::Value) -> serde_json::Value {
    let tasks = if let Some(tasks) = value.as_array_mut() {
        Some(tasks)
    } else {
        value
            .get_mut("tasks")
            .and_then(serde_json::Value::as_array_mut)
    };
    if let Some(tasks) = tasks {
        for task in tasks {
            if let Some(object) = task.as_object_mut() {
                object.remove("queue_estimate");
            }
        }
    }
    value
}

async fn overview(client: &reqwest::Client, base_url: &str) -> serde_json::Value {
    client
        .get(format!("{base_url}/overview"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn configured_simulated_clusters_isolate_nodes_tasks_and_idempotency() {
    common::with_empty_database(|url, primary| async move {
        common::with_empty_database(move |_, secondary| async move {
            let mut inventory = serde_json::json!({
                "simulation": {"schema":primary, "label":"模拟一区", "provider":"local", "initial_nodes":{"worker": 2}},
                "sim-edge": {"schema":secondary, "label":"模拟边缘", "provider":"volcengine", "region":"cn-beijing", "initial_nodes":{"worker": 8}}
            });
            let launch = async |config: &serde_json::Value| {
                let mut child = application(&url, &primary)
                    .env("SIM_CLUSTERS_JSON", config.to_string())
                    .env("SIM_LEGACY_CLUSTER_ID", "sim-edge")
                    .env("DEFAULT_CLUSTER_ID", "sim-edge")
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
                let line = timeout(Duration::from_secs(10), lines.next_line())
                    .await.unwrap().unwrap().expect("startup address");
                let address = line.strip_prefix("LISTENING ").unwrap();
                (child, format!("http://{address}/api/v1"))
            };
            let (mut child, base) = launch(&inventory).await;
            let client = reqwest::Client::new();
            let catalog: serde_json::Value = client.get(format!("{base}/clusters")).send().await.unwrap().json().await.unwrap();
            let edge = catalog.as_array().unwrap().iter().find(|item| item["id"] == "sim-edge").unwrap();
            assert_eq!(catalog[0]["id"], "sim-edge");
            assert_eq!(edge["kind"], "simulation");
            assert_eq!(edge["provider"], "volcengine");
            assert_eq!(edge["region"], "cn-beijing");

            let first = format!("{base}/clusters/simulation");
            let second = format!("{base}/clusters/sim-edge");
            assert_eq!(overview(&client, &first).await["nodes"][0]["total"], 2);
            assert_eq!(overview(&client, &second).await["nodes"][0]["total"], 8);
            let mut ids = Vec::new();
            for cluster in [&first, &second] {
                let response = client.post(format!("{cluster}/tasks"))
                    .header("idempotency-key", "same-key")
                    .json(&serde_json::json!({"name":"isolated", "gpu_count":2}))
                    .send().await.unwrap();
                assert_eq!(response.status(), reqwest::StatusCode::CREATED);
                ids.push(response.json::<serde_json::Value>().await.unwrap()["task"]["id"].clone());
            }
            assert_ne!(ids[0], ids[1]);
            let id = ids[0].as_str().unwrap();
            let wrong_cluster = client.post(format!("{second}/tasks/{id}/cancel")).send().await.unwrap();
            assert_eq!(wrong_cluster.status(), reqwest::StatusCode::NOT_FOUND);
            assert_eq!(overview(&client, &first).await["nodes"][0]["free"], 0);
            assert_eq!(overview(&client, &second).await["nodes"][0]["free"], 6);
            assert_eq!(overview(&client, &base).await, overview(&client, &second).await);
            child.kill().await.unwrap();

            let store = platform_postgres::PgStore::new(store_for_probe(&url, &secondary).await);
            store.change_node(&"worker".parse().unwrap(), Some(10), None).await.unwrap();
            inventory["sim-edge"]["initial_nodes"]["worker"] = serde_json::json!(16);

            let (mut restarted, base) = launch(&inventory).await;
            let reloaded = overview(&client, &format!("{base}/clusters/sim-edge")).await;
            assert_eq!(reloaded["nodes"][0]["total"], 10);
            assert_eq!(reloaded["nodes"][0]["allocated"], 2);
            assert_eq!(reloaded["tasks"][0]["id"], ids[1]);
            restarted.kill().await.unwrap();
        }).await;
    }).await;
}

#[tokio::test]
async fn startup_without_cluster_environment_has_no_catalog_or_seeded_inventory() {
    common::with_empty_database(|url, schema| async move {
        let mut child = application(&url, &schema)
            .env_remove("SIM_CLUSTERS_JSON")
            .env_remove("SIM_LEGACY_CLUSTER_ID")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("startup address");
        let base = format!("http://{}/api/v1", line.strip_prefix("LISTENING ").unwrap());
        let client = reqwest::Client::new();
        let catalog: serde_json::Value = client
            .get(format!("{base}/clusters"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(catalog, serde_json::json!([]));
        assert_eq!(
            client
                .get(format!("{base}/overview"))
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::NOT_FOUND
        );
        let pool = store_for_probe(&url, &schema).await;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM nodes")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        child.kill().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn migration_preserves_simulated_nodes_with_existing_tasks() {
    common::with_empty_database(|url, schema| async move {
        use sqlx::{Connection, migrate::Migrate, postgres::PgConnection};
        let mut old = PgConnection::connect(&url).await.unwrap();
        sqlx::query("SELECT set_config('search_path', quote_ident($1), false)")
            .bind(&schema)
            .execute(&mut old)
            .await
            .unwrap();
        old.ensure_migrations_table().await.unwrap();
        for migration in sqlx::migrate!("../../migrations")
            .iter()
            .filter(|migration| migration.version <= 5)
        {
            old.apply(migration).await.unwrap();
        }
        let task = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO tasks (id, name, gpu_count, status, assigned_node_id)
             VALUES ($1, 'existing', 3, 'RUNNING', 'node-a')",
        )
        .bind(task)
        .execute(&mut old)
        .await
        .unwrap();
        old.close().await.unwrap();

        let pool = store_for_probe(&url, &schema).await;
        let store = platform_postgres::PgStore::new(pool.clone());
        let snapshot = store.snapshot().await.unwrap();
        assert_eq!(snapshot.nodes.len(), 2);
        assert_eq!(
            (snapshot.nodes[0].total, snapshot.nodes[0].allocated),
            (4, 3)
        );
        assert_eq!(snapshot.tasks[0].id.as_uuid(), task);
        let allocated_slots: Vec<(String, i16)> = sqlx::query_as(
            "SELECT node_id, gpu_index FROM simulated_gpus
             WHERE task_id = $1 ORDER BY node_id, gpu_index",
        )
        .bind(task)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            allocated_slots,
            [
                ("node-a".into(), 0),
                ("node-a".into(), 1),
                ("node-a".into(), 2)
            ]
        );
    })
    .await;
}

#[tokio::test]
async fn invalid_policy_environment_prevents_startup() {
    with_database(|url, schema| async move {
        for (key, value) in [
            ("SCHEDULER_PLACEMENT_STRATEGY", "roundish"),
            ("SCHEDULER_QUEUE_POLICY", ""),
            ("SCHEDULER_TIE_BREAK", "random"),
            ("SCHEDULER_GPU_ORDER", "random"),
            ("SIM_EXECUTION_MODE", "fast"),
            ("SIM_TASK_DURATION_MS", "0"),
            ("WEB_REFRESH_INTERVAL_MS", "-1"),
            ("WEB_REFRESH_INTERVAL_MS", "2147483648"),
            ("SIM_GPU_RESOURCE", "bad key"),
        ] {
            let output = timeout(
                Duration::from_secs(2),
                application(&url, &schema).env(key, value).output(),
            )
            .await
            .unwrap_or_else(|_| panic!("server accepted {key}={value}"))
            .unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains(key));
            assert!(!String::from_utf8_lossy(&output.stdout).contains("LISTENING"));
        }
    })
    .await;
}

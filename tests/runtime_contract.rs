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
        .env("DB_SCHEMA", schema)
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
    with_database(|url, schema| async move {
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
        let response = reqwest::Client::new()
            .post(format!("http://{address}/api/v1/tasks"))
            .json(&serde_json::json!({"name":"真实API", "gpu_count":1}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::CREATED);
        child.kill().await.unwrap();

        let pool = store_for_probe(&url, &schema).await;
        let stored: String = sqlx::query_scalar("SELECT name FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored, "真实API");
    })
    .await;
}

async fn store_for_probe(url: &str, schema: &str) -> sqlx::PgPool {
    mini_ai_platform::store::connect(url.parse().expect("test DSN"), schema)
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

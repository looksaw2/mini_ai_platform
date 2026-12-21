mod common;
#[path = "support/process.rs"]
mod process;

use common::with_database;
use process::ApiProcess;
use std::time::Duration;
use tokio::{process::Command, time::timeout};

#[tokio::test]
async fn t12a_web_runtime_configuration() {
    with_database(|url, schema| async move {
        let mut api = ApiProcess::launch(&url, &schema).await;
        let created = reqwest::Client::new()
            .post(format!("{}/tasks", api.base_url))
            .json(&serde_json::json!({"name":"runtime-env-fixture", "gpu_count":1}))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), reqwest::StatusCode::CREATED);
        let output = timeout(
            Duration::from_secs(60),
            Command::new("npm")
                .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
                .args(["--prefix", "web", "run", "test:runtime-env"])
                .kill_on_drop(true)
                .env("E2E_API_BASE_URL", &api.base_url)
                .output(),
        )
        .await
        .expect("Web runtime test timeout")
        .expect("run Web runtime test");
        println!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        api.child.kill().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn browser_drives_real_scheduler() {
    with_database(|url, schema| async move {
        let mut api = ApiProcess::launch(&url, &schema).await;
        let output = timeout(
            Duration::from_secs(90),
            Command::new("npm")
                .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
                .args(["--prefix", "web", "run", "test:e2e"])
                .kill_on_drop(true)
                .env("E2E_API_BASE_URL", &api.base_url)
                .output(),
        )
        .await
        .expect("Browser test timeout")
        .expect("run browser test");
        println!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        api.child.kill().await.unwrap();
    })
    .await;
}

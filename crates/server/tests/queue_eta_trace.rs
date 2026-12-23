mod common;
#[path = "support/process.rs"]
mod process;

use common::with_database;
use process::ApiProcess;
use serde_json::Value;
use std::time::{Duration, Instant};

#[tokio::test]
async fn replays_saved_timed_trace_and_measures_high_confidence_forecast_error() {
    let trace: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/queue_eta_trace.json"))
            .expect("saved queue ETA trace is valid JSON");
    let timed_ms = trace["timed_execution_ms"].as_u64().unwrap();
    let reconcile_ms = trace["reconcile_interval_ms"].as_u64().unwrap();
    let maximum_error_ms = trace["maximum_forecast_error_ms"].as_u64().unwrap();

    with_database(move |database_url, schema| async move {
        let reconcile = reconcile_ms.to_string();
        let duration = timed_ms.to_string();
        let settings = [
                ("SCHEDULER_CONCURRENCY_STRATEGY", "global"),
                ("SCHEDULER_RECONCILE_INTERVAL_MS", reconcile.as_str()),
                ("SIM_EXECUTION_MODE", "timed"),
                ("SIM_TASK_DURATION_MS", duration.as_str()),
                ("QUEUE_ETA_FALLBACK_RUNTIME_MS", "60000"),
        ];
        let api = ApiProcess::launch_configured(&database_url, &schema, &settings).await;
        assert!(api.child.id().is_some(), "forecast API process should stay running");
        let client = reqwest::Client::new();
        let tasks = trace["tasks"].as_array().unwrap();
        for task in &tasks[..2] {
            let response = client
                .post(format!("{}/tasks", api.base_url))
                .json(task)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::CREATED);
            assert_eq!(response.json::<Value>().await.unwrap()["task"]["status"], "RUNNING");
        }
        let started = Instant::now();
        let response = client
            .post(format!("{}/tasks", api.base_url))
            .json(&tasks[2])
            .send()
            .await
            .unwrap();
        let queued = response.json::<Value>().await.unwrap()["task"].clone();
        assert_eq!(queued["status"], "QUEUED");
        let forecast_ms = queued["queue_estimate"]["estimated_start_in_ms"]
            .as_u64()
            .expect("a finite running-task release has a point estimate");
        assert_eq!(queued["queue_estimate"]["confidence"], "HIGH");

        let task_id = queued["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let response = client
                .get(format!("{}/overview", api.base_url))
                .send()
                .await
                .unwrap();
            let snapshot = response.json::<Value>().await.unwrap();
            let task = snapshot["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["id"] == task_id)
                .unwrap();
            if task["status"] == "RUNNING" {
                break;
            }
            assert!(Instant::now() < deadline, "trace waiter was not scheduled");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let actual_ms = started.elapsed().as_millis() as u64;
        let error_ms = actual_ms.abs_diff(forecast_ms);
        eprintln!(
            "queue ETA trace confidence=HIGH forecast_ms={forecast_ms} actual_ms={actual_ms} absolute_error_ms={error_ms}"
        );
        assert!(
            error_ms <= maximum_error_ms + reconcile_ms,
            "forecast error {error_ms} ms exceeds one reconcile tick plus {maximum_error_ms} ms allowance"
        );
    })
    .await;
}

#[tokio::test]
async fn observes_low_confidence_fallback_error_on_a_manually_finished_trace() {
    let trace: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/queue_eta_trace.json"))
            .expect("saved queue ETA trace is valid JSON");
    let fallback_ms = trace["manual_fallback_runtime_ms"].as_u64().unwrap();
    let reconcile_ms = trace["manual_reconcile_interval_ms"].as_u64().unwrap();
    let maximum_error_ms = trace["manual_maximum_forecast_error_ms"].as_u64().unwrap();

    with_database(move |database_url, schema| async move {
        let fallback = fallback_ms.to_string();
        let reconcile = reconcile_ms.to_string();
        let settings = [
            ("SCHEDULER_CONCURRENCY_STRATEGY", "global"),
            ("SCHEDULER_RECONCILE_INTERVAL_MS", reconcile.as_str()),
            ("SIM_EXECUTION_MODE", "manual"),
            ("QUEUE_ETA_FALLBACK_RUNTIME_MS", fallback.as_str()),
            ("QUEUE_ETA_MIN_HISTORY", "3"),
        ];
        let api = ApiProcess::launch_configured(&database_url, &schema, &settings).await;
        assert!(api.child.id().is_some(), "forecast API process should stay running");
        let pool = platform_postgres::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let client = reqwest::Client::new();
        let tasks = trace["tasks"].as_array().unwrap();
        let mut first_id = String::new();
        for (index, task) in tasks.iter().take(2).enumerate() {
            let response = client
                .post(format!("{}/tasks", api.base_url))
                .json(task)
                .send()
                .await
                .unwrap();
            let body = response.json::<Value>().await.unwrap();
            assert_eq!(body["task"]["status"], "RUNNING");
            if index == 0 {
                first_id = body["task"]["id"].as_str().unwrap().to_owned();
            }
        }
        let started = Instant::now();
        let response = client
            .post(format!("{}/tasks", api.base_url))
            .json(&tasks[2])
            .send()
            .await
            .unwrap();
        let queued = response.json::<Value>().await.unwrap()["task"].clone();
        assert_eq!(queued["queue_estimate"]["confidence"], "LOW");
        assert_eq!(queued["queue_estimate"]["fallback_runtime_used"], true);
        let forecast_ms = queued["queue_estimate"]["estimated_start_in_ms"]
            .as_u64()
            .expect("configured fallback yields a finite estimate");

        let first_uuid = uuid::Uuid::parse_str(&first_id).unwrap();
        loop {
            let elapsed: i64 = sqlx::query_scalar(
                "SELECT floor(extract(epoch FROM (statement_timestamp() - run_started_at)) * 1000)::BIGINT FROM tasks WHERE id = $1",
            )
            .bind(first_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
            if elapsed >= fallback_ms as i64 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let response = client
            .post(format!("{}/tasks/{}/complete", api.base_url, first_id))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let task_id = queued["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let response = client
                .get(format!("{}/overview", api.base_url))
                .send()
                .await
                .unwrap();
            let snapshot = response.json::<Value>().await.unwrap();
            if snapshot["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|task| task["id"] == task_id && task["status"] == "RUNNING")
            {
                break;
            }
            assert!(Instant::now() < deadline, "fallback trace waiter was not scheduled");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let actual_ms = started.elapsed().as_millis() as u64;
        let error_ms = actual_ms.abs_diff(forecast_ms);
        eprintln!(
            "queue ETA trace confidence=LOW forecast_ms={forecast_ms} actual_ms={actual_ms} absolute_error_ms={error_ms}"
        );
        assert!(
            error_ms <= maximum_error_ms + reconcile_ms,
            "forecast error {error_ms} ms exceeds one reconcile tick plus {maximum_error_ms} ms allowance"
        );
    })
    .await;
}

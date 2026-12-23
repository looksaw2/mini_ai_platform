use platform_application::simulation::SimulationStore;

mod common;

use common::with_database;
use platform_domain::{
    cluster::{AcceleratorSpec, NodeId, NodeSpec},
    task::{EndDecision, FinishAction, TaskId, TaskStatus, validate_submit},
};
use platform_postgres::{self as store, PgStore, SchedulerConcurrencyStrategy, SchedulerSettings};
use uuid::Uuid;

#[tokio::test]
async fn node_failure_retries_once_on_another_node_then_fails_without_leaking_gpus() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .expect("open migrated store");
        let platform = PgStore::with_settings(
            pool.clone(),
            SchedulerSettings {
                concurrency: SchedulerConcurrencyStrategy::Node,
                policy: platform_scheduler::SchedulingPolicy::default(),
                task_duration_ms: None,
                node_failure_retry_count: 1,
                queue_eta_min_history: 3,
                queue_eta_history_limit: 50,
                queue_eta_fallback_runtime_ms: 60_000,
                queue_eta_contention_ttl_ms: 5_000,
            },
        );
        platform
            .change_node_inventory(NodeSpec {
                id: "node-c".parse().unwrap(),
                labels: Default::default(),
                accelerators: vec![AcceleratorSpec {
                    resource_name: "nvidia.com/gpu".into(),
                    model: "unspecified".into(),
                    count: 4,
                    memory_mib: None,
                }],
                location: None,
            })
            .await
            .unwrap();
        let mut request = validate_submit("retry", 4, 4).unwrap();
        request.retry_on_node_failure = true;
        let first = platform.submit(request).await.unwrap();
        assert_eq!(first.status, TaskStatus::Running);
        assert_eq!(first.assigned_node_id.as_ref().unwrap().as_str(), "node-a");
        assert_eq!(first.attempt_count, 1);

        platform
            .set_node_available(&"node-a".parse::<NodeId>().unwrap(), false)
            .await
            .unwrap();
        let retried = platform
            .snapshot()
            .await
            .unwrap()
            .tasks
            .into_iter()
            .find(|task| task.id == first.id)
            .unwrap();
        assert_eq!(retried.status, TaskStatus::Running);
        assert_eq!(
            retried.assigned_node_id.as_ref().unwrap().as_str(),
            "node-c"
        );
        assert_eq!(retried.attempt_count, 2);
        assert_eq!(
            retried.failure_reason,
            Some(platform_domain::task::FailureReason::NodeUnavailable)
        );

        platform
            .set_node_available(&"node-c".parse::<NodeId>().unwrap(), false)
            .await
            .unwrap();
        platform
            .set_node_available(&"node-c".parse::<NodeId>().unwrap(), false)
            .await
            .unwrap();
        let snapshot = platform.snapshot().await.unwrap();
        let failed = snapshot
            .tasks
            .iter()
            .find(|task| task.id == first.id)
            .unwrap();
        assert_eq!(failed.status, TaskStatus::Failed);
        assert_eq!(failed.attempt_count, 2);
        assert_eq!(
            failed.failure_reason,
            Some(platform_domain::task::FailureReason::NodeUnavailable)
        );
        let owners: i64 =
            sqlx::query_scalar("SELECT count(*) FROM simulated_gpus WHERE task_id = $1")
                .bind(first.id.as_uuid())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(owners, 0);
        assert!(
            snapshot
                .nodes
                .iter()
                .any(|node| node.id.as_str() == "node-a" && !node.available)
        );
        let waiting_during_outage = platform
            .submit(validate_submit("wait for recovered node", 4, 4).unwrap())
            .await
            .unwrap();
        assert_eq!(waiting_during_outage.status, TaskStatus::Queued);
        platform
            .set_node_available(&"node-a".parse::<NodeId>().unwrap(), true)
            .await
            .unwrap();
        let recovered = platform.snapshot().await.unwrap();
        assert!(
            recovered
                .nodes
                .iter()
                .any(|node| node.id.as_str() == "node-a" && node.available)
        );
        let queued = recovered
            .tasks
            .iter()
            .find(|task| task.id == waiting_during_outage.id)
            .unwrap();
        assert_eq!(queued.status, TaskStatus::Running);
        assert_eq!(queued.current_node().unwrap().as_str(), "node-a");
    })
    .await;
}

#[tokio::test]
async fn failed_node_releases_once_and_runs_the_old_queued_task() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .expect("open migrated store");
        let platform = PgStore::new(pool.clone());
        let failed = platform
            .submit(validate_submit("node-a task", 4, 4).unwrap())
            .await
            .unwrap();
        let other = platform
            .submit(validate_submit("node-b task", 2, 4).unwrap())
            .await
            .unwrap();
        let queued = platform
            .submit(validate_submit("waiting", 1, 4).unwrap())
            .await
            .unwrap();
        assert_eq!(queued.status, TaskStatus::Queued);

        platform
            .set_node_available(&"node-a".parse::<NodeId>().unwrap(), false)
            .await
            .unwrap();
        let snapshot = platform.snapshot().await.unwrap();
        let failed_task = snapshot
            .tasks
            .iter()
            .find(|task| task.id == failed.id)
            .unwrap();
        assert_eq!(failed_task.status, TaskStatus::Failed);
        assert_eq!(
            failed_task.failure_reason,
            Some(platform_domain::task::FailureReason::NodeUnavailable)
        );
        let queued_task = snapshot
            .tasks
            .iter()
            .find(|task| task.id == queued.id)
            .unwrap();
        assert_eq!(queued_task.status, TaskStatus::Running);
        assert_eq!(queued_task.current_node().unwrap().as_str(), "node-a");
        assert_eq!(
            snapshot
                .nodes
                .iter()
                .map(|node| node.allocated)
                .sum::<u16>(),
            3
        );
        assert_eq!(
            platform
                .end(failed.id, FinishAction::Complete)
                .await
                .unwrap()
                .decision,
            platform_domain::task::EndDecision::Conflict
        );
        assert_eq!(
            platform
                .end(other.id, FinishAction::Complete)
                .await
                .unwrap()
                .decision,
            platform_domain::task::EndDecision::Apply(TaskStatus::Completed)
        );
    })
    .await;
}

#[tokio::test]
async fn concurrent_node_failure_and_completion_have_one_terminal_winner() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .expect("open migrated store");
        let platform = PgStore::with_strategy(pool.clone(), SchedulerConcurrencyStrategy::Node);
        let task = platform
            .submit(validate_submit("race", 1, 4).unwrap())
            .await
            .unwrap();
        let node = task.assigned_node_id.clone().unwrap();
        let (completed, failed) = tokio::join!(
            platform.end(task.id, FinishAction::Complete),
            platform.set_node_available(&node, false),
        );
        assert!(failed.is_ok());
        let final_task = platform
            .snapshot()
            .await
            .unwrap()
            .tasks
            .into_iter()
            .find(|candidate| candidate.id == task.id)
            .unwrap();
        assert!(matches!(
            final_task.status,
            TaskStatus::Completed | TaskStatus::Failed
        ));
        assert!(matches!(
            completed.unwrap().decision,
            EndDecision::Apply(TaskStatus::Completed) | EndDecision::Conflict
        ));
        let allocated: i64 =
            sqlx::query_scalar("SELECT count(*) FROM simulated_gpus WHERE task_id = $1")
                .bind(task.id.as_uuid())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(allocated, 0);
    })
    .await;
}

#[tokio::test]
async fn database_exposes_the_configured_fixture_inventory() {
    with_database(|url, schema| async move {
        for _ in 0..2 {
            let pool = store::connect(url.parse().expect("test DSN"), &schema)
                .await
                .expect("open migrated store");
            let nodes: Vec<(String, i16)> =
                sqlx::query_as("SELECT id, capacity FROM nodes ORDER BY id")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(nodes, [("node-a".into(), 4), ("node-b".into(), 2)]);
            let guard: Vec<i16> = sqlx::query_scalar("SELECT id FROM scheduler_guard")
                .fetch_all(&pool)
                .await
                .unwrap();
            assert_eq!(guard, [1]);
            pool.close().await;
        }
    })
    .await;
}

#[tokio::test]
async fn db_rejects_invalid_state_node_pair() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .expect("open migrated store");
        let rejected = sqlx::query(
            "INSERT INTO tasks (id, name, gpu_count, status) VALUES ($1, '训练', 4, 'RUNNING')",
        )
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap_err();
        assert_eq!(
            rejected
                .as_database_error()
                .and_then(|err| err.code())
                .as_deref(),
            Some("23514"),
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    })
    .await;
}

#[tokio::test]
async fn stored_history_survives_reopening_schema() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .expect("open migrated store");
        let id = Uuid::new_v4();
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (id, name, gpu_count, status, assigned_node_id)
             VALUES ($1, '训练', 4, 'COMPLETED', 'node-a') RETURNING queue_seq",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        pool.close().await;
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .expect("reopen migrated store");
        let row: (i64, String, Option<String>) =
            sqlx::query_as("SELECT queue_seq, status, assigned_node_id FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row, (seq, "COMPLETED".into(), Some("node-a".into())));
    })
    .await;
}

use sqlx::PgPool;

async fn row(pool: &PgPool, id: TaskId) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, assigned_node_id FROM tasks WHERE id = $1::uuid")
        .bind(id.to_string())
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn valid_submissions_run_or_queue_after_commit() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool.clone());
        let mut last_seq = 0;
        for (count, status, node, expected_row) in [
            (
                4,
                TaskStatus::Running,
                Some("node-a".parse::<NodeId>().unwrap()),
                ("RUNNING", Some("node-a")),
            ),
            (
                2,
                TaskStatus::Running,
                Some("node-b".parse::<NodeId>().unwrap()),
                ("RUNNING", Some("node-b")),
            ),
            (1, TaskStatus::Queued, None, ("QUEUED", None)),
        ] {
            let task = store
                .submit(validate_submit("训练", count, 4).unwrap())
                .await
                .unwrap();
            assert_eq!(task.status, status);
            assert_eq!(task.current_node(), node);
            assert!(task.queue_seq > last_seq);
            last_seq = task.queue_seq;
            let (status, assigned) = row(&pool, task.id).await;
            assert_eq!((status.as_str(), assigned.as_deref()), expected_row);
        }
    })
    .await;
}

#[tokio::test]
async fn schedule_rollback_preserves_original_state() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool.clone());
        let first = TaskId::new();
        let queued = TaskId::new();
        for (id, count, status, node) in [
            (first, 4i16, "RUNNING", Some("node-a")),
            (TaskId::new(), 2i16, "RUNNING", Some("node-b")),
            (queued, 4i16, "QUEUED", None),
        ] {
            sqlx::query(
                "INSERT INTO tasks (id, name, gpu_count, status, assigned_node_id)
                         VALUES ($1::uuid, 'fixture', $2, $3, $4)",
            )
            .bind(id.to_string())
            .bind(count)
            .bind(status)
            .bind(node)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::raw_sql(
            "CREATE FUNCTION fail_backfill() RETURNS trigger AS $$
             BEGIN
                IF OLD.status = 'QUEUED' AND NEW.status = 'RUNNING' THEN
                    RAISE EXCEPTION 'test backfill failure';
                END IF;
                RETURN NEW;
             END; $$ LANGUAGE plpgsql;
             CREATE TRIGGER fail_backfill BEFORE UPDATE ON tasks
             FOR EACH ROW EXECUTE FUNCTION fail_backfill();",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(store.end(first, FinishAction::Complete).await.is_err());
        assert_eq!(
            row(&pool, first).await,
            ("RUNNING".into(), Some("node-a".into()))
        );
        assert_eq!(row(&pool, queued).await, ("QUEUED".into(), None));

        sqlx::query("DROP TRIGGER fail_backfill ON tasks")
            .execute(&pool)
            .await
            .unwrap();
        let applied = store.end(first, FinishAction::Complete).await.unwrap();
        assert_eq!(applied.decision, EndDecision::Apply(TaskStatus::Completed));
        assert_eq!(
            row(&pool, first).await,
            ("COMPLETED".into(), Some("node-a".into()))
        );
        assert_eq!(
            row(&pool, queued).await,
            ("RUNNING".into(), Some("node-a".into()))
        );
    })
    .await;
}

#[tokio::test]
async fn release_starts_all_fitting_jobs() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool.clone());
        let first = store
            .submit(validate_submit("原任务", 4, 4).unwrap())
            .await
            .unwrap();
        let other = store
            .submit(validate_submit("节点 B", 2, 4).unwrap())
            .await
            .unwrap();
        let queued_one = store
            .submit(validate_submit("候补一", 1, 4).unwrap())
            .await
            .unwrap();
        let queued_two = store
            .submit(validate_submit("候补二", 1, 4).unwrap())
            .await
            .unwrap();
        assert_eq!(queued_one.status, TaskStatus::Queued);
        assert_eq!(queued_two.status, TaskStatus::Queued);

        store.end(first.id, FinishAction::Cancel).await.unwrap();
        for id in [queued_one.id, queued_two.id] {
            assert_eq!(
                row(&pool, id).await,
                ("RUNNING".into(), Some("node-a".into()))
            );
        }
        assert_eq!(
            row(&pool, other.id).await,
            ("RUNNING".into(), Some("node-b".into()))
        );
        let occupied: Vec<(String, i64)> = sqlx::query_as(
            "SELECT assigned_node_id, SUM(gpu_count) FROM tasks
             WHERE status = 'RUNNING' GROUP BY assigned_node_id ORDER BY assigned_node_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(occupied, [("node-a".into(), 2), ("node-b".into(), 2)]);
    })
    .await;
}

#[tokio::test]
async fn replay_keeps_replacement_allocation() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool.clone());
        store
            .submit(validate_submit("节点 A", 4, 4).unwrap())
            .await
            .unwrap();
        let original = store
            .submit(validate_submit("节点 B", 2, 4).unwrap())
            .await
            .unwrap();
        let queued = store
            .submit(validate_submit("候补", 2, 4).unwrap())
            .await
            .unwrap();
        assert_eq!(queued.status, TaskStatus::Queued);

        let applied = store.end(original.id, FinishAction::Cancel).await.unwrap();
        assert_eq!(applied.decision, EndDecision::Apply(TaskStatus::Canceled));
        assert_eq!(
            applied.task.assigned_node_id,
            Some("node-b".parse::<NodeId>().unwrap())
        );

        sqlx::raw_sql(
            "CREATE FUNCTION forbid_task_update() RETURNS trigger AS $$
             BEGIN RAISE EXCEPTION 'task updates forbidden during replay'; END;
             $$ LANGUAGE plpgsql;
             CREATE TRIGGER forbid_task_update BEFORE UPDATE ON tasks
             FOR EACH ROW EXECUTE FUNCTION forbid_task_update();",
        )
        .execute(&pool)
        .await
        .unwrap();

        let replay = store.end(original.id, FinishAction::Cancel).await.unwrap();
        assert_eq!(replay.decision, EndDecision::AlreadyApplied);
        assert_eq!(replay.task, applied.task);
        let conflict = store
            .end(original.id, FinishAction::Complete)
            .await
            .unwrap();
        assert_eq!(conflict.decision, EndDecision::Conflict);
        assert_eq!(conflict.task, applied.task);
        assert_eq!(
            row(&pool, queued.id).await,
            ("RUNNING".into(), Some("node-b".into()))
        );
    })
    .await;
}

#[tokio::test]
async fn cancel_queued_does_not_release() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool.clone());
        let a = store
            .submit(validate_submit("节点 A", 4, 4).unwrap())
            .await
            .unwrap();
        let b = store
            .submit(validate_submit("节点 B", 2, 4).unwrap())
            .await
            .unwrap();
        let queued = store
            .submit(validate_submit("候补一", 1, 4).unwrap())
            .await
            .unwrap();
        let other = store
            .submit(validate_submit("候补二", 1, 4).unwrap())
            .await
            .unwrap();
        assert_eq!(queued.status, TaskStatus::Queued);
        let canceled = store.end(queued.id, FinishAction::Cancel).await.unwrap();
        assert_eq!(canceled.decision, EndDecision::Apply(TaskStatus::Canceled));
        assert_eq!(canceled.task.assigned_node_id, None);
        assert_eq!(
            row(&pool, a.id).await,
            ("RUNNING".into(), Some("node-a".into()))
        );
        assert_eq!(
            row(&pool, b.id).await,
            ("RUNNING".into(), Some("node-b".into()))
        );
        assert_eq!(row(&pool, other.id).await, ("QUEUED".into(), None));
    })
    .await;
}

#[tokio::test]
async fn snapshot_reports_history_and_idle_node() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .unwrap();
        let store = PgStore::new(pool);
        let finished = store
            .submit(validate_submit("原任务", 4, 4).unwrap())
            .await
            .unwrap();
        let current = store
            .submit(validate_submit("候补", 3, 4).unwrap())
            .await
            .unwrap();
        store
            .end(finished.id, FinishAction::Complete)
            .await
            .unwrap();

        let snapshot = store.snapshot().await.unwrap();
        let nodes: Vec<_> = snapshot
            .nodes
            .iter()
            .map(|node| (node.id.clone(), node.total, node.allocated, node.free))
            .collect();
        assert_eq!(
            nodes,
            [
                ("node-a".parse::<NodeId>().unwrap(), 4, 3, 1),
                ("node-b".parse::<NodeId>().unwrap(), 2, 0, 2)
            ]
        );
        assert_eq!(snapshot.tasks[0].id, finished.id);
        assert_eq!(snapshot.tasks[0].status, TaskStatus::Completed);
        assert_eq!(
            snapshot.tasks[0].assigned_node_id,
            Some("node-a".parse::<NodeId>().unwrap())
        );
        assert_eq!(snapshot.tasks[0].current_node(), None);
        assert_eq!(snapshot.tasks[1].id, current.id);
        assert_eq!(
            snapshot.tasks[1].current_node(),
            Some("node-a".parse::<NodeId>().unwrap())
        );
    })
    .await;
}

#[tokio::test]
async fn snapshot_rejects_overallocated_node() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().expect("test DSN"), &schema)
            .await
            .unwrap();
        for name in ["one", "two"] {
            sqlx::query(
                "INSERT INTO tasks (id, name, gpu_count, status, assigned_node_id)
                 VALUES ($1, $2, 3, 'RUNNING', 'node-a')",
            )
            .bind(Uuid::new_v4())
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
        }
        let result = PgStore::new(pool).snapshot().await;
        assert!(matches!(
            result,
            Err(platform_application::StoreError::Invariant)
        ));
    })
    .await;
}

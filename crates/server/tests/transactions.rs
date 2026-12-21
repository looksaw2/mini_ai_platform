use platform_application::simulation::SimulationStore;

mod common;

use common::with_database;
use platform_postgres as store;
use uuid::Uuid;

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

use platform_domain::{
    cluster::NodeId,
    task::{EndDecision, FinishAction, TaskId, TaskStatus, validate_submit},
};
use platform_postgres::PgStore;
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

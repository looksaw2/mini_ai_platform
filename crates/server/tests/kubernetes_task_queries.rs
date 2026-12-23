mod common;

use axum::http::StatusCode;
use common::with_database;
use platform_application::{
    jobs::{
        JobStatus, JobStore, JobUpdate, LiveJob, OutboxOutcome, OutboxSettings, WorkloadKind,
        WorkloadSpec,
    },
    task_queries::{TaskListQuery, TaskSortField, TaskSortOrder},
};
use platform_http::{
    Cluster, ClusterKind, HealthConfig, MetricsSource, ReadinessProbe, RouterConfig,
};
use platform_kubernetes::{Kubernetes, KubernetesConfig};
use platform_postgres::{self as store, PgJobs};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};
use url::Url;
use uuid::Uuid;

struct AlwaysReady;

#[async_trait::async_trait]
impl ReadinessProbe for AlwaysReady {
    async fn database_ready(&self) -> bool {
        true
    }
}

struct EmptyMetrics;

#[async_trait::async_trait]
impl MetricsSource for EmptyMetrics {
    async fn snapshot(&self) -> Result<platform_application::metrics::PlatformMetricsSnapshot, ()> {
        Ok(Default::default())
    }
}

async fn serve(app: axum::Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind(std::env::var("TEST_BIND_ADDR").expect("set TEST_BIND_ADDR"))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (base, handle)
}

fn query() -> TaskListQuery {
    TaskListQuery {
        status: None,
        name: None,
        node_id: None,
        resource_name: None,
        model: None,
        created_after_ms: None,
        created_before_ms: None,
        sort: TaskSortField::CreatedAt,
        order: TaskSortOrder::Desc,
        limit: 50,
        cursor: None,
    }
}

async fn submitted(jobs: &PgJobs, name: &str, priority: i32, resource: &str, model: &str) -> Uuid {
    let spec = WorkloadSpec {
        name: name.into(),
        gpu_count: 2,
        kind: WorkloadKind::Deployment,
        manifest_yaml: Some(format!("manifest-{name}")),
        resource_name: Some(resource.into()),
        model: Some(model.into()),
        priority,
        priority_class_name: Some(format!("priority-{priority}")),
    };
    let lock = jobs
        .reserve("cluster", "owner", Uuid::new_v4(), &spec)
        .await
        .unwrap();
    let id = lock.record().id;
    lock.commit(JobUpdate::EnqueueCreate).await.unwrap();
    id
}

async fn observed(jobs: &PgJobs, id: Uuid, status: JobStatus, node: Option<&str>, generation: i64) {
    let record = jobs
        .list_cluster("cluster")
        .await
        .unwrap()
        .into_iter()
        .find(|record| record.id == id)
        .unwrap();
    if record.job_uid.is_none() {
        let outbox = jobs
            .claim("cluster", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outbox.record.id, id);
        jobs.complete(
            &outbox,
            OutboxOutcome::Observed(LiveJob {
                uid: format!("uid-{id}"),
                generation,
                status,
                deleting: false,
                current_node: node.map(str::to_owned),
            }),
        )
        .await
        .unwrap();
    } else {
        jobs.observe(
            "cluster",
            &record,
            Some(LiveJob {
                uid: record.job_uid.clone().unwrap(),
                generation,
                status,
                deleting: false,
                current_node: node.map(str::to_owned),
            }),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn kubernetes_task_filters_cursor_and_history_use_postgres() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema).await.unwrap();
        let jobs = PgJobs::new(pool.clone());
        let alpha = submitted(&jobs, "alpha", 10, "nvidia.com/gpu", "A100").await;
        let beta = submitted(&jobs, "beta", 20, "amd.com/gpu", "MI300").await;
        let gamma = submitted(&jobs, "gamma", 5, "nvidia.com/gpu", "H100").await;
        observed(&jobs, alpha, JobStatus::Running, Some("node-a,node-c"), 3).await;
        observed(&jobs, beta, JobStatus::Queued, None, 1).await;
        observed(&jobs, gamma, JobStatus::Failed, Some("node-b"), 4).await;
        sqlx::query("UPDATE cluster_jobs SET created_at = CASE id WHEN $1 THEN '2020-01-01T00:00:00Z'::timestamptz WHEN $2 THEN '2020-01-02T00:00:00Z'::timestamptz ELSE '2020-01-03T00:00:00Z'::timestamptz END WHERE id IN ($1,$2,$3)")
            .bind(alpha).bind(beta).bind(gamma).execute(&pool).await.unwrap();

        let mut q = query(); q.status = Some("QUEUED".into());
        assert_eq!(jobs.list_tasks("cluster", "owner", q).await.unwrap().items.iter().map(|item| item.task.name.as_str()).collect::<Vec<_>>(), ["beta"]);
        let mut q = query(); q.name = Some("et".into());
        assert_eq!(jobs.list_tasks("cluster", "owner", q).await.unwrap().items[0].task.name, "beta");
        let mut q = query(); q.node_id = Some("node-a".into());
        assert_eq!(jobs.list_tasks("cluster", "owner", q).await.unwrap().items[0].task.id, alpha);
        let mut q = query(); q.resource_name = Some("amd.com/gpu".into());
        assert_eq!(jobs.list_tasks("cluster", "owner", q).await.unwrap().items[0].task.id, beta);
        let mut q = query(); q.model = Some("MI300".into());
        assert_eq!(jobs.list_tasks("cluster", "owner", q).await.unwrap().items[0].task.id, beta);
        let mut q = query(); q.created_after_ms = Some(1_577_923_200_000); q.created_before_ms = Some(1_578_096_000_000);
        assert_eq!(jobs.list_tasks("cluster", "owner", q).await.unwrap().items.len(), 2);
        let mut q = query(); q.sort = TaskSortField::Priority; q.order = TaskSortOrder::Desc;
        assert_eq!(jobs.list_tasks("cluster", "owner", q).await.unwrap().items.iter().map(|item| item.task.name.as_str()).collect::<Vec<_>>(), ["beta", "alpha", "gamma"]);

        let mut q = query(); q.sort = TaskSortField::Name; q.order = TaskSortOrder::Asc; q.limit = 2;
        let first = jobs.list_tasks("cluster", "owner", q.clone()).await.unwrap();
        assert_eq!(first.items.iter().map(|item| item.task.name.as_str()).collect::<Vec<_>>(), ["alpha", "beta"]);
        let cursor = first.next_cursor.unwrap();
        let added = submitted(&jobs, "aardvark", 0, "nvidia.com/gpu", "A100").await;
        let mut next = q.clone(); next.cursor = Some(cursor.clone());
        let second = jobs.list_tasks("cluster", "owner", next.clone()).await.unwrap();
        assert_eq!(second.items.iter().map(|item| item.task.name.as_str()).collect::<Vec<_>>(), ["gamma"]);
        next.model = Some("A100".into());
        assert!(matches!(jobs.list_tasks("cluster", "owner", next).await, Err(platform_application::StoreError::InvalidTaskQuery)));

        let detail = jobs.task_detail("cluster", "owner", alpha).await.unwrap();
        assert_eq!(detail.task.job_uid.as_deref(), Some(format!("uid-{alpha}").as_str()));
        assert_eq!(detail.task.job_generation, Some(3));
        assert_eq!(detail.attempts.len(), 1);
        assert_eq!(detail.attempts[0].node_id.as_deref(), Some("node-a,node-c"));
        assert_eq!(detail.transitions.len(), 2);
        assert!(matches!(jobs.task_detail("cluster", "someone-else", alpha).await, Err(platform_application::StoreError::NotFound)));

        sqlx::query(
            "INSERT INTO cluster_jobs (id, cluster_id, owner, request_id, name, gpu_count, current_node, resource_name, model, created_at)
             SELECT md5('query-plan-task-' || n)::uuid, 'cluster', 'owner', md5('query-plan-request-' || n)::uuid,
                    'query-plan-' || n, 1, CASE WHEN n = 1 THEN 'node-a' ELSE 'node-z' END,
                    CASE WHEN n = 1 THEN 'nvidia.com/gpu' ELSE 'vendor.test/gpu' END,
                    CASE WHEN n = 1 THEN 'A100' ELSE 'V100' END,
                    TIMESTAMPTZ '2020-01-01 00:00:00+00' + n * interval '20 seconds'
             FROM generate_series(1, 5000) AS generated(n)",
        ).execute(&pool).await.unwrap();
        sqlx::query("ANALYZE cluster_jobs").execute(&pool).await.unwrap();

        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SET LOCAL enable_seqscan = off").execute(&mut *tx).await.unwrap();
        for (sql, expected) in [
            ("EXPLAIN SELECT id FROM cluster_jobs WHERE cluster_id = $1 AND owner = $2 AND observed_status = 'RUNNING' ORDER BY created_at DESC, id DESC LIMIT 50", "cluster_jobs_status_created_at_id_idx"),
            ("EXPLAIN SELECT id FROM cluster_jobs WHERE cluster_id = $1 AND owner = $2 AND current_node IS NOT NULL AND string_to_array(current_node, ',') @> ARRAY[$3]::text[]", "cluster_jobs_node_gin_idx"),
            ("EXPLAIN SELECT id FROM cluster_jobs WHERE cluster_id = $1 AND owner = $2 AND resource_name = $3 AND model = $4", "cluster_jobs_resource_model_created_at_id_idx"),
            ("EXPLAIN SELECT id FROM cluster_jobs WHERE cluster_id = $1 AND owner = $2 AND created_at >= to_timestamp($3::double precision / 1000.0)", "cluster_jobs_overview"),
        ] {
            if expected == "cluster_jobs_node_gin_idx" {
                sqlx::query("SET LOCAL enable_bitmapscan = on").execute(&mut *tx).await.unwrap();
                sqlx::query("SET LOCAL enable_indexscan = off").execute(&mut *tx).await.unwrap();
            } else {
                sqlx::query("SET LOCAL enable_bitmapscan = off").execute(&mut *tx).await.unwrap();
                sqlx::query("SET LOCAL enable_indexscan = on").execute(&mut *tx).await.unwrap();
            }
            let plan: Vec<(String,)> = if sql.contains("$4") {
                sqlx::query_as(sql).bind("cluster").bind("owner").bind("nvidia.com/gpu").bind("A100").fetch_all(&mut *tx).await.unwrap()
            } else if sql.contains("to_timestamp") {
                sqlx::query_as(sql).bind("cluster").bind("owner").bind(1_577_923_200_000_i64).fetch_all(&mut *tx).await.unwrap()
            } else if sql.contains("$3") {
                sqlx::query_as(sql).bind("cluster").bind("owner").bind("node-a").fetch_all(&mut *tx).await.unwrap()
            } else {
                sqlx::query_as(sql).bind("cluster").bind("owner").fetch_all(&mut *tx).await.unwrap()
            };
            assert!(plan.iter().any(|(line,)| line.contains(expected)), "query plan did not use {expected}: {plan:?}");
        }
        tx.rollback().await.unwrap();
        let _ = added;
    }).await;
}

#[tokio::test]
async fn kubernetes_task_list_and_detail_routes_require_a_session() {
    with_database(|database_url, schema| async move {
        let pool = store::connect(database_url.parse().unwrap(), &schema)
            .await
            .unwrap();
        let backend = Arc::new(
            Kubernetes::new(
                KubernetesConfig {
                    api_url: Url::parse("https://127.0.0.1:9").unwrap(),
                    namespace: "tasks".into(),
                    gpu_resource: "nvidia.com/gpu".into(),
                    scheduler_name: None,
                    job_image: "busybox:1.37.0".into(),
                    job_command: None,
                    job_args: None,
                    job_backoff_limit: 0,
                    gpu_workload_controller: false,
                    read_only: false,
                    node_locations: BTreeMap::new(),
                    resource_aliases: BTreeMap::new(),
                    resource_columns: BTreeMap::new(),
                    request_timeout: Duration::from_secs(1),
                },
                "unused-test-token".into(),
                None,
            )
            .unwrap(),
        );
        let app = platform_http::router(RouterConfig {
            auth: None,
            jobs: Arc::new(PgJobs::new(pool)),
            simulations: BTreeMap::new(),
            kubernetes: BTreeMap::from([(
                "kind-test".into(),
                backend as Arc<dyn platform_application::jobs::JobBackend>,
            )]),
            kubernetes_console: BTreeMap::new(),
            catalog: vec![Cluster {
                id: "kind-test".into(),
                label: "Kubernetes test".into(),
                kind: ClusterKind::Kubernetes,
                refresh_interval_ms: 0,
                gpu_resource: Some("nvidia.com/gpu".into()),
                provider: None,
                region: None,
                default_namespace: Some("tasks".into()),
                read_only: false,
            }],
            legacy_cluster: None,
            simulation_resource: None,
            health: HealthConfig::new(
                Arc::new(AlwaysReady),
                Arc::new(EmptyMetrics),
                true,
                "/metrics".into(),
                32,
            ),
        });
        let (base, server) = serve(app).await;
        let client = reqwest::Client::new();
        for path in [
            "/api/v1/clusters/kind-test/tasks",
            "/api/v1/clusters/kind-test/tasks/00000000-0000-0000-0000-000000000000",
        ] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
        server.abort();
    })
    .await;
}

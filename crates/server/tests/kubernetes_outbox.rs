mod common;

use common::with_database;
use platform_application::jobs::{
    JobBackend, JobStatus, JobStore, JobUpdate, LiveJob, OutboxOutcome, OutboxSettings,
    WorkloadKind, WorkloadSpec, Workloads,
};
use platform_kubernetes::{Kubernetes, KubernetesConfig};
use platform_postgres::{self as store, PgJobs};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use url::Url;
use uuid::Uuid;

async fn enqueue_create(jobs: &PgJobs, request_id: Uuid) -> Uuid {
    let spec = WorkloadSpec {
        name: "training".into(),
        gpu_count: 2,
        kind: WorkloadKind::Job,
        manifest_yaml: None,
        resource_name: Some("nvidia.com/gpu".into()),
        model: None,
        priority: 0,
        priority_class_name: None,
    };
    let lock = jobs
        .reserve("gpu", "user", request_id, &spec)
        .await
        .unwrap();
    let id = lock.record().id;
    lock.commit(JobUpdate::EnqueueCreate).await.unwrap();
    id
}

#[tokio::test]
async fn task_and_create_intent_commit_together() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let jobs = PgJobs::new(pool.clone());
        let spec = WorkloadSpec {
            name: "transactional-training".into(),
            gpu_count: 1,
            kind: WorkloadKind::Job,
            manifest_yaml: None,
            resource_name: Some("nvidia.com/gpu".into()),
            model: None,
            priority: 0,
            priority_class_name: None,
        };
        let lock = jobs
            .reserve("gpu", "user", Uuid::new_v4(), &spec)
            .await
            .unwrap();
        let id = lock.record().id;
        let visible_before_commit: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM cluster_jobs WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(visible_before_commit, 0);

        lock.commit(JobUpdate::EnqueueCreate).await.unwrap();
        let (tasks, intents): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM cluster_jobs WHERE id = $1),
                    (SELECT count(*) FROM kubernetes_outbox WHERE job_id = $1 AND action = 'create')",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((tasks, intents), (1, 1));
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn two_stateless_replicas_share_a_leased_outbox_and_reclaim_expired_work() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let first_replica = PgJobs::new(pool.clone());
        let second_replica = PgJobs::new(pool.clone());
        let id = enqueue_create(&first_replica, Uuid::new_v4()).await;

        let (left, right) = tokio::join!(
            first_replica.claim("gpu", OutboxSettings::default()),
            second_replica.claim("gpu", OutboxSettings::default())
        );
        let claimed = [left.unwrap(), right.unwrap()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        assert_eq!(claimed.len(), 1, "only one replica owns the lease");
        let old_lease = claimed.into_iter().next().unwrap();
        assert_eq!(old_lease.record.id, id);
        assert_eq!(old_lease.attempt, 1);

        sqlx::query("UPDATE kubernetes_outbox SET lease_until = now() - interval '1 second' WHERE id = $1")
            .bind(old_lease.id)
            .execute(&pool)
            .await
            .unwrap();
        let new_lease = second_replica
            .claim("gpu", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(new_lease.id, old_lease.id);
        assert_eq!(new_lease.attempt, 2);
        assert_ne!(new_lease.lease_token, old_lease.lease_token);

        first_replica
            .complete(
                &old_lease,
                OutboxOutcome::Observed(LiveJob {
                    uid: "stale-worker-uid".into(),
                    generation: 1,
                    status: JobStatus::Running,
                    deleting: false,
                    current_node: None,
                }),
            )
            .await
            .unwrap();
        let uid: Option<String> = sqlx::query_scalar("SELECT job_uid FROM cluster_jobs WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(uid, None, "a worker with an expired lease cannot publish state");

        second_replica
            .complete(
                &new_lease,
                OutboxOutcome::Observed(LiveJob {
                    uid: "current-uid".into(),
                    generation: 7,
                    status: JobStatus::Running,
                    deleting: false,
                    current_node: None,
                }),
            )
            .await
            .unwrap();
        let (uid, generation, state): (Option<String>, Option<i64>, String) = sqlx::query_as(
            "SELECT job_uid, job_generation,
                    (SELECT state FROM kubernetes_outbox WHERE job_id = cluster_jobs.id AND action = 'create')
             FROM cluster_jobs WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(uid.as_deref(), Some("current-uid"));
        assert_eq!(generation, Some(7));
        assert_eq!(state, "done");
        assert!(second_replica
            .claim("gpu", OutboxSettings::default())
            .await
            .unwrap()
            .is_none());
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn dead_letter_is_visible_and_can_be_replayed_by_job_owner() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let jobs = PgJobs::new(pool.clone());
        let id = enqueue_create(&jobs, Uuid::new_v4()).await;
        let item = jobs
            .claim("gpu", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        jobs.retry(
            &item,
            "Kubernetes refused the object",
            OutboxSettings {
                max_attempts: 1,
                ..OutboxSettings::default()
            },
        )
        .await
        .unwrap();

        let (dead, message): (bool, Option<String>) =
            sqlx::query_as("SELECT outbox_dead, last_error FROM cluster_jobs WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(dead);
        assert_eq!(message.as_deref(), Some("Kubernetes refused the object"));
        assert!(
            jobs.claim("gpu", OutboxSettings::default())
                .await
                .unwrap()
                .is_none()
        );

        assert!(!jobs.replay_dead("gpu", "someone-else", id).await.unwrap());
        assert!(jobs.replay_dead("gpu", "user", id).await.unwrap());
        let replayed = jobs
            .claim("gpu", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replayed.record.id, id);
        assert_eq!(replayed.attempt, 1);
        assert!(!replayed.record.outbox_dead);
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn repeated_worker_crashes_exhaust_the_attempt_budget_without_an_ack() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let jobs = PgJobs::new(pool.clone());
        let id = enqueue_create(&jobs, Uuid::new_v4()).await;
        let settings = OutboxSettings {
            max_attempts: 1,
            ..OutboxSettings::default()
        };
        let abandoned = jobs.claim("gpu", settings).await.unwrap().unwrap();
        sqlx::query("UPDATE kubernetes_outbox SET lease_until = now() - interval '1 second' WHERE id = $1")
            .bind(abandoned.id)
            .execute(&pool)
            .await
            .unwrap();

        assert!(jobs.claim("gpu", settings).await.unwrap().is_none());
        let (state, dead): (String, bool) = sqlx::query_as(
            "SELECT (SELECT state FROM kubernetes_outbox WHERE job_id = cluster_jobs.id AND action = 'create'),
                    outbox_dead FROM cluster_jobs WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, "dead");
        assert!(dead);
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn cancellation_intent_waits_until_create_intent_is_resolved() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let jobs = PgJobs::new(pool.clone());
        let id = enqueue_create(&jobs, Uuid::new_v4()).await;
        let lock = jobs.lock("gpu", "user", id).await.unwrap().unwrap();
        lock.commit(JobUpdate::EnqueueCancel).await.unwrap();

        let create = jobs
            .claim("gpu", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            create.action,
            platform_application::jobs::OutboxAction::Create
        );
        assert!(
            jobs.claim("gpu", OutboxSettings::default())
                .await
                .unwrap()
                .is_none()
        );
        jobs.complete(
            &create,
            OutboxOutcome::Observed(LiveJob {
                uid: "created-uid".into(),
                generation: 1,
                status: JobStatus::Running,
                deleting: false,
                current_node: None,
            }),
        )
        .await
        .unwrap();

        let cancel = jobs
            .claim("gpu", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cancel.action,
            platform_application::jobs::OutboxAction::Cancel
        );
        assert_eq!(cancel.record.job_uid.as_deref(), Some("created-uid"));
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn observed_status_is_conditional_on_uid_and_terminal_states_do_not_regress() {
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let jobs = PgJobs::new(pool.clone());
        let id = enqueue_create(&jobs, Uuid::new_v4()).await;
        let item = jobs
            .claim(
                "gpu",
                OutboxSettings {
                    max_attempts: 1,
                    ..OutboxSettings::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        jobs.complete(
            &item,
            OutboxOutcome::Observed(LiveJob {
                uid: "stable-uid".into(),
                generation: 1,
                status: JobStatus::Running,
                deleting: false,
                current_node: None,
            }),
        )
        .await
        .unwrap();
        let record = jobs.list_cluster("gpu").await.unwrap().remove(0);

        jobs.observe(
            "gpu",
            &record,
            Some(LiveJob {
                uid: "replacement-uid".into(),
                generation: 99,
                status: JobStatus::Running,
                deleting: false,
                current_node: None,
            }),
        )
        .await
        .unwrap();
        let (uid, status, error): (Option<String>, String, Option<String>) = sqlx::query_as(
            "SELECT job_uid, observed_status, last_error FROM cluster_jobs WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(uid.as_deref(), Some("stable-uid"));
        assert_eq!(status, "UNKNOWN");
        assert_eq!(error.as_deref(), Some("Kubernetes workload UID changed"));

        jobs.observe(
            "gpu",
            &record,
            Some(LiveJob {
                uid: "stable-uid".into(),
                generation: 2,
                status: JobStatus::Completed,
                deleting: false,
                current_node: None,
            }),
        )
        .await
        .unwrap();
        let completed = jobs.list_cluster("gpu").await.unwrap().remove(0);
        jobs.observe(
            "gpu",
            &completed,
            Some(LiveJob {
                uid: "stable-uid".into(),
                generation: 3,
                status: JobStatus::Running,
                deleting: false,
                current_node: None,
            }),
        )
        .await
        .unwrap();
        let (status, generation): (String, Option<i64>) = sqlx::query_as(
            "SELECT observed_status, job_generation FROM cluster_jobs WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "COMPLETED");
        assert_eq!(generation, Some(3));
        pool.close().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated kind cluster and a disposable PostgreSQL database"]
async fn kind_outbox_replays_after_kubernetes_accepts_create_and_delete() {
    let api_url = std::env::var("M13_KIND_API_URL").expect("M13_KIND_API_URL");
    let token = std::env::var("M13_KIND_TOKEN").expect("M13_KIND_TOKEN");
    let ca_pem = std::env::var("M13_KIND_CA_PEM").expect("M13_KIND_CA_PEM");
    let backend = Arc::new(
        Kubernetes::new(
            KubernetesConfig {
                api_url: Url::parse(&api_url).unwrap(),
                namespace: "console-jobs".into(),
                gpu_resource: "example.test/mock-gpu".into(),
                scheduler_name: Some("default-scheduler".into()),
                job_image: "busybox:1.37.0".into(),
                job_command: Some(vec!["sh".into(), "-c".into(), "sleep 300".into()]),
                job_args: None,
                job_backoff_limit: 0,
                gpu_workload_controller: false,
                read_only: false,
                node_locations: BTreeMap::new(),
                resource_aliases: BTreeMap::new(),
                resource_columns: BTreeMap::new(),
                request_timeout: Duration::from_secs(10),
            },
            token,
            Some(&ca_pem),
        )
        .unwrap(),
    );
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let first_replica = PgJobs::new(pool.clone());
        let second_replica = PgJobs::new(pool.clone());
        let submitter = Workloads {
            store: &first_replica,
            backend: backend.as_ref(),
            cluster: "kind-console",
            owner: "kind-test-user",
        };
        let manifest = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: outbox-proof\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      terminationGracePeriodSeconds: 0\n      containers:\n      - name: worker\n        image: busybox:1.37.0\n        command: [\"sh\", \"-c\", \"sleep 300\"]\n        resources:\n          limits:\n            example.test/mock-gpu: 1\n";
        let (submitted, fresh) = submitter
            .submit_yaml(manifest, Uuid::new_v4())
            .await
            .unwrap();
        assert!(fresh);
        assert_eq!(submitted.status, JobStatus::Unconfirmed);

        // Model a worker dying after Kubernetes created the stable object but before
        // the PostgreSQL transaction recorded its UID.
        let crashed_worker = first_replica
            .claim("kind-console", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(crashed_worker.record.id, submitted.id);
        let spec = WorkloadSpec {
            name: crashed_worker.record.name.clone(),
            gpu_count: crashed_worker.record.gpu_count,
            kind: crashed_worker.record.kind,
            manifest_yaml: crashed_worker.record.manifest_yaml.clone(),
            resource_name: crashed_worker.record.resource_name.clone(),
            model: crashed_worker.record.model.clone(),
            priority: crashed_worker.record.priority,
            priority_class_name: crashed_worker.record.priority_class_name.clone(),
        };
        let accepted = backend.create(submitted.id, &spec).await.unwrap();
        sqlx::query("UPDATE kubernetes_outbox SET lease_until = now() - interval '1 second' WHERE id = $1")
            .bind(crashed_worker.id)
            .execute(&pool)
            .await
            .unwrap();

        let worker = Workloads {
            store: &second_replica,
            backend: backend.as_ref(),
            cluster: "kind-console",
            owner: "",
        };
        let quick_retry = OutboxSettings {
            lease_ms: 30_000,
            retry_base_ms: 10,
            retry_max_ms: 100,
            // Kubernetes removes the Job asynchronously after accepting DELETE.
            // Keep retrying through the Pod termination window instead of
            // dead-lettering the response-loss recovery test after five attempts.
            max_attempts: 100,
        };
        assert!(worker.reconcile_once(quick_retry).await.unwrap());
        let observed = backend
            .job(submitted.id, WorkloadKind::Job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(observed.uid, accepted.uid);
        let saved = first_replica.list("kind-console", "kind-test-user").await.unwrap();
        assert_eq!(saved[0].job_uid.as_deref(), Some(accepted.uid.as_str()));
        assert_eq!(backend.jobs().await.unwrap().len(), 1);

        let (second_task, fresh) = submitter
            .submit_yaml(manifest, Uuid::new_v4())
            .await
            .unwrap();
        assert!(fresh);
        let first_worker = Workloads {
            store: &first_replica,
            backend: backend.as_ref(),
            cluster: "kind-console",
            owner: "",
        };
        let (first_result, second_result) = tokio::join!(
            first_worker.reconcile_once(quick_retry),
            worker.reconcile_once(quick_retry)
        );
        assert!(first_result.is_ok());
        assert!(second_result.is_ok());
        assert_eq!(backend.jobs().await.unwrap().len(), 2);
        assert!(first_replica
            .list("kind-console", "kind-test-user")
            .await
            .unwrap()
            .iter()
            .any(|record| record.id == second_task.id && record.job_uid.is_some()));

        submitter.cancel(submitted.id).await.unwrap();
        let crashed_delete = first_replica
            .claim("kind-console", OutboxSettings::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(crashed_delete.action, platform_application::jobs::OutboxAction::Cancel);
        backend
            .delete(submitted.id, &accepted.uid, WorkloadKind::Job)
            .await
            .unwrap();
        sqlx::query("UPDATE kubernetes_outbox SET lease_until = now() - interval '1 second' WHERE id = $1")
            .bind(crashed_delete.id)
            .execute(&pool)
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match worker.reconcile_once(quick_retry).await {
                    Ok(true) => {
                        let record = first_replica.list("kind-console", "kind-test-user").await.unwrap();
                        if record[0].canceled {
                            break;
                        }
                    }
                    Ok(false) | Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        })
        .await
        .expect("cancellation must converge after delete response loss");
        assert!(backend.job(submitted.id, WorkloadKind::Job).await.unwrap().is_none());
        let second = first_replica
            .list("kind-console", "kind-test-user")
            .await
            .unwrap()
            .into_iter()
            .find(|record| record.id == second_task.id)
            .unwrap();
        backend
            .delete(
                second_task.id,
                second.job_uid.as_deref().unwrap(),
                WorkloadKind::Job,
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if backend
                    .job(second_task.id, WorkloadKind::Job)
                    .await
                    .unwrap()
                    .is_none()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("test workload cleanup must finish");
        pool.close().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated kind cluster with the GpuWorkload controller and a disposable PostgreSQL database"]
async fn kind_controller_outbox_tracks_job_deployment_and_cancellation() {
    let api_url = std::env::var("M14_KIND_API_URL").expect("M14_KIND_API_URL");
    let token = std::env::var("M14_KIND_TOKEN").expect("M14_KIND_TOKEN");
    let ca_pem = std::env::var("M14_KIND_CA_PEM").expect("M14_KIND_CA_PEM");
    let backend = Arc::new(
        Kubernetes::new(
            KubernetesConfig {
                api_url: Url::parse(&api_url).unwrap(),
                namespace: "mini-ai-platform".into(),
                gpu_resource: "example.test/mock-gpu".into(),
                scheduler_name: None,
                job_image: "busybox:1.37.0".into(),
                job_command: Some(vec!["sh".into(), "-c".into(), "sleep 300".into()]),
                job_args: None,
                job_backoff_limit: 0,
                gpu_workload_controller: true,
                read_only: false,
                node_locations: BTreeMap::new(),
                resource_aliases: BTreeMap::new(),
                resource_columns: BTreeMap::new(),
                request_timeout: Duration::from_secs(10),
            },
            token,
            Some(&ca_pem),
        )
        .unwrap(),
    );
    with_database(|url, schema| async move {
        let pool = store::connect(url.parse().unwrap(), &schema).await.unwrap();
        let jobs = PgJobs::new(pool.clone());
        let workloads = Workloads {
            store: &jobs,
            backend: backend.as_ref(),
            cluster: "kind-controller",
            owner: "kind-test-user",
        };
        let job_yaml = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: m14-job\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      containers:\n      - name: worker\n        image: busybox:1.37.0\n        command: [\"sh\", \"-c\", \"sleep 300\"]\n        resources:\n          limits:\n            example.test/mock-gpu: 1\n";
        let deployment_yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: m14-deployment\nspec:\n  replicas: 1\n  selector:\n    matchLabels:\n      app: m14\n  template:\n    metadata:\n      labels:\n        app: m14\n    spec:\n      containers:\n      - name: worker\n        image: busybox:1.37.0\n        command: [\"sh\", \"-c\", \"sleep 300\"]\n        resources:\n          limits:\n            example.test/mock-gpu: 1\n";
        let job_request_id = Uuid::new_v4();
        let (job, job_created) = workloads
            .submit_yaml(job_yaml, job_request_id)
            .await
            .unwrap();
        let (replayed, replay_created) = workloads
            .submit_yaml(job_yaml, job_request_id)
            .await
            .unwrap();
        assert!(!replay_created);
        assert_eq!(replayed.id, job.id);
        let (deployment, deployment_created) = workloads
            .submit_yaml(deployment_yaml, Uuid::new_v4())
            .await
            .unwrap();
        assert!(job_created && deployment_created);
        assert_eq!(job.status, JobStatus::Unconfirmed);
        assert_eq!(deployment.status, JobStatus::Unconfirmed);

        let worker = Workloads {
            store: &jobs,
            backend: backend.as_ref(),
            cluster: "kind-controller",
            owner: "",
        };
        let settings = OutboxSettings {
            lease_ms: 30_000,
            retry_base_ms: 10,
            retry_max_ms: 100,
            max_attempts: 5,
        };
        worker.reconcile_once(settings).await.unwrap();
        worker.reconcile_once(settings).await.unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let overview = workloads.overview().await.unwrap();
                let job_status = overview.tasks.iter().find(|task| task.id == job.id).unwrap().status;
                let deployment_status = overview
                    .tasks
                    .iter()
                    .find(|task| task.id == deployment.id)
                    .unwrap()
                    .status;
                if matches!(job_status, JobStatus::Queued | JobStatus::Running)
                    && matches!(deployment_status, JobStatus::Queued | JobStatus::Running)
                {
                    let observed = backend.jobs().await.unwrap();
                    assert!(observed.contains_key(&job.id));
                    assert!(observed.contains_key(&deployment.id));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("task reads must reflect controller-accepted Kubernetes workloads");

        workloads.cancel(job.id).await.unwrap();
        workloads.cancel(deployment.id).await.unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Err(error) = worker.reconcile_once(settings).await {
                    assert!(matches!(error, platform_application::jobs::JobError::Unavailable));
                }
                let records = jobs.list("kind-controller", "kind-test-user").await.unwrap();
                if records.iter().all(|record| record.canceled) {
                    assert_eq!(backend.job(job.id, WorkloadKind::Job).await.unwrap().unwrap().status, JobStatus::Canceled);
                    assert_eq!(backend.job(deployment.id, WorkloadKind::Deployment).await.unwrap().unwrap().status, JobStatus::Canceled);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("Job and Deployment cancellation must settle through the outbox");
        pool.close().await;
    })
    .await;
}

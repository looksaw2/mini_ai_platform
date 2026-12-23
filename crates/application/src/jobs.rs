use std::collections::BTreeMap;

use async_trait::async_trait;
use platform_domain::{
    cluster::NodeLocation,
    task::{InputError, MAX_GPU_COUNT, validate_submit},
};
use uuid::Uuid;

use crate::StoreError;

#[derive(Clone)]
pub struct JobRecord {
    pub id: Uuid,
    pub name: String,
    pub gpu_count: u16,
    pub kind: WorkloadKind,
    pub manifest_yaml: Option<String>,
    pub job_uid: Option<String>,
    pub canceled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadKind {
    Job,
    Deployment,
}

impl WorkloadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::Deployment => "deployment",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadSpec {
    pub name: String,
    pub gpu_count: u16,
    pub kind: WorkloadKind,
    pub manifest_yaml: Option<String>,
}

impl WorkloadSpec {
    fn form_job(name: String, gpu_count: u16) -> Self {
        Self {
            name,
            gpu_count,
            kind: WorkloadKind::Job,
            manifest_yaml: None,
        }
    }
}

pub enum JobUpdate {
    Unchanged,
    Created(String),
    Canceled,
}

/// Holds the record's exclusive write lock across one Kubernetes operation.
#[async_trait]
pub trait LockedJob: Send {
    fn record(&self) -> &JobRecord;
    async fn commit(self: Box<Self>, update: JobUpdate) -> Result<(), StoreError>;
}

#[async_trait]
pub trait JobStore: Send + Sync {
    async fn list(&self, cluster: &str, owner: &str) -> Result<Vec<JobRecord>, StoreError>;
    async fn reserve(
        &self,
        cluster: &str,
        owner: &str,
        request_id: Uuid,
        request: &WorkloadSpec,
    ) -> Result<Box<dyn LockedJob>, StoreError>;
    async fn lock(
        &self,
        cluster: &str,
        owner: &str,
        id: Uuid,
    ) -> Result<Option<Box<dyn LockedJob>>, StoreError>;
}

pub struct Node {
    pub name: String,
    pub total: u32,
    pub labels: BTreeMap<String, String>,
    pub accelerators: Vec<NodeAccelerator>,
    pub location: Option<NodeLocation>,
}

pub struct NodeAccelerator {
    pub resource_name: String,
    pub model: String,
    pub total: u32,
}

#[derive(Clone, Copy)]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Canceled,
    Unknown,
    Unconfirmed,
}

pub struct LiveJob {
    pub uid: String,
    pub status: JobStatus,
    pub deleting: bool,
}

#[derive(Debug)]
pub struct BackendUnavailable;

#[async_trait]
pub trait JobBackend: Send + Sync {
    async fn nodes(&self) -> Result<Vec<Node>, BackendUnavailable>;
    async fn jobs(&self) -> Result<BTreeMap<Uuid, LiveJob>, BackendUnavailable>;
    async fn job(
        &self,
        id: Uuid,
        kind: WorkloadKind,
    ) -> Result<Option<LiveJob>, BackendUnavailable>;
    async fn create(&self, id: Uuid, spec: &WorkloadSpec) -> Result<LiveJob, BackendUnavailable>;
    async fn delete(
        &self,
        id: Uuid,
        uid: &str,
        kind: WorkloadKind,
    ) -> Result<(), BackendUnavailable>;
    fn prepare_manifest(&self, yaml: &str) -> Result<WorkloadSpec, ManifestError>;
}

#[derive(Debug, Clone, Copy)]
pub struct ManifestError;

#[derive(Debug)]
pub enum JobError {
    Store(StoreError),
    InvalidInput(InputError),
    InvalidManifest,
    Unavailable,
    NotFound,
    RequestConflict,
    JobReplaced,
    AlreadyFinished,
    Unconfirmed,
}

impl From<StoreError> for JobError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<BackendUnavailable> for JobError {
    fn from(_: BackendUnavailable) -> Self {
        Self::Unavailable
    }
}

pub struct JobView {
    pub id: Uuid,
    pub name: String,
    pub gpu_count: u16,
    pub kind: WorkloadKind,
    pub status: JobStatus,
    pub priority_class_name: Option<String>,
}

pub struct Overview {
    pub tasks: Vec<JobView>,
    pub nodes: Vec<Node>,
}

pub struct Workloads<'a> {
    pub store: &'a dyn JobStore,
    pub backend: &'a dyn JobBackend,
    pub cluster: &'a str,
    pub owner: &'a str,
}

impl Workloads<'_> {
    pub async fn overview(&self) -> Result<Overview, JobError> {
        let records = self.store.list(self.cluster, self.owner).await?;
        let nodes = self.backend.nodes().await?;
        let jobs = if records.iter().any(|record| !record.canceled) {
            self.backend.jobs().await?
        } else {
            BTreeMap::new()
        };
        let tasks = records
            .into_iter()
            .map(|record| {
                let live = jobs.get(&record.id).filter(|job| {
                    record
                        .job_uid
                        .as_deref()
                        .is_none_or(|saved| job.uid == saved)
                });
                view(record, live)
            })
            .collect();
        Ok(Overview { tasks, nodes })
    }

    pub async fn submit(
        &self,
        name: &str,
        gpu_count: i64,
        request_id: Uuid,
    ) -> Result<(JobView, bool), JobError> {
        let request =
            validate_submit(name, gpu_count, MAX_GPU_COUNT).map_err(JobError::InvalidInput)?;
        self.submit_spec(
            WorkloadSpec::form_job(request.name, request.gpu_count),
            request_id,
        )
        .await
    }

    pub async fn submit_yaml(
        &self,
        yaml: &str,
        request_id: Uuid,
    ) -> Result<(JobView, bool), JobError> {
        let request = self
            .backend
            .prepare_manifest(yaml)
            .map_err(|_| JobError::InvalidManifest)?;
        self.submit_spec(request, request_id).await
    }

    async fn submit_spec(
        &self,
        request: WorkloadSpec,
        request_id: Uuid,
    ) -> Result<(JobView, bool), JobError> {
        let lock = self
            .store
            .reserve(self.cluster, self.owner, request_id, &request)
            .await?;
        let record = lock.record().clone();
        if record.name != request.name
            || record.gpu_count != request.gpu_count
            || record.kind != request.kind
            || record.manifest_yaml != request.manifest_yaml
        {
            return Err(JobError::RequestConflict);
        }
        if record.canceled {
            return Ok((view(record, None), false));
        }

        let (job, update, created) = if let Some(saved) = &record.job_uid {
            let existing = self
                .backend
                .job(record.id, record.kind)
                .await?
                .filter(|job| &job.uid == saved);
            (existing, JobUpdate::Unchanged, false)
        } else {
            let job = self.backend.create(record.id, &request).await?;
            let uid = job.uid.clone();
            (Some(job), JobUpdate::Created(uid), true)
        };
        lock.commit(update).await?;
        Ok((view(record, job.as_ref()), created))
    }

    pub async fn cancel(&self, id: Uuid) -> Result<(JobView, bool), JobError> {
        let lock = self
            .store
            .lock(self.cluster, self.owner, id)
            .await?
            .ok_or(JobError::NotFound)?;
        let mut record = lock.record().clone();
        if record.canceled {
            return Ok((view(record, None), false));
        }
        if let Some(job) = self.backend.job(id, record.kind).await? {
            if record
                .job_uid
                .as_deref()
                .is_some_and(|saved| saved != job.uid)
            {
                return Err(JobError::JobReplaced);
            }
            if matches!(job.status, JobStatus::Completed | JobStatus::Failed) && !job.deleting {
                return Err(JobError::AlreadyFinished);
            }
            self.backend.delete(id, &job.uid, record.kind).await?;
        } else if record.job_uid.is_none() {
            return Err(JobError::Unconfirmed);
        }
        lock.commit(JobUpdate::Canceled).await?;
        record.canceled = true;
        Ok((view(record, None), true))
    }
}

fn view(record: JobRecord, job: Option<&LiveJob>) -> JobView {
    let status = if record.canceled {
        JobStatus::Canceled
    } else if let Some(job) = job {
        job.status
    } else if record.job_uid.is_some() {
        JobStatus::Unknown
    } else {
        JobStatus::Unconfirmed
    };
    JobView {
        id: record.id,
        name: record.name,
        gpu_count: record.gpu_count,
        kind: record.kind,
        status,
        priority_class_name: record.manifest_yaml.as_deref().and_then(|yaml| {
            let parsed: yaml_serde::Value = yaml_serde::from_str(yaml).ok()?;
            let value = serde_json::to_value(parsed).ok()?;
            value["spec"]["template"]["spec"]["priorityClassName"]
                .as_str()
                .map(str::to_owned)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Fixture {
        saved: Arc<Mutex<Option<JobRecord>>>,
        live: Mutex<Option<LiveJob>>,
        creates: AtomicUsize,
        deletes: AtomicUsize,
    }

    #[test]
    fn job_view_reports_priority_class_from_persisted_manifest() {
        let yaml = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: train\nspec:\n  template:\n    spec:\n      priorityClassName: high-priority\n";
        let task = view(
            JobRecord {
                id: Uuid::nil(),
                name: "train".into(),
                gpu_count: 1,
                kind: WorkloadKind::Job,
                manifest_yaml: Some(yaml.into()),
                job_uid: Some("uid-1".into()),
                canceled: false,
            },
            None,
        );
        assert_eq!(task.priority_class_name.as_deref(), Some("high-priority"));
    }

    struct Lock {
        saved: Arc<Mutex<Option<JobRecord>>>,
        record: JobRecord,
    }

    #[async_trait]
    impl LockedJob for Lock {
        fn record(&self) -> &JobRecord {
            &self.record
        }

        async fn commit(mut self: Box<Self>, update: JobUpdate) -> Result<(), StoreError> {
            match update {
                JobUpdate::Unchanged => {}
                JobUpdate::Created(uid) => self.record.job_uid = Some(uid),
                JobUpdate::Canceled => self.record.canceled = true,
            }
            *self.saved.lock().unwrap() = Some(self.record);
            Ok(())
        }
    }

    #[async_trait]
    impl JobStore for Fixture {
        async fn list(&self, _: &str, _: &str) -> Result<Vec<JobRecord>, StoreError> {
            Ok(self.saved.lock().unwrap().clone().into_iter().collect())
        }

        async fn reserve(
            &self,
            _: &str,
            _: &str,
            _: Uuid,
            request: &WorkloadSpec,
        ) -> Result<Box<dyn LockedJob>, StoreError> {
            let record = self
                .saved
                .lock()
                .unwrap()
                .get_or_insert_with(|| JobRecord {
                    id: Uuid::new_v4(),
                    name: request.name.clone(),
                    gpu_count: request.gpu_count,
                    kind: request.kind,
                    manifest_yaml: request.manifest_yaml.clone(),
                    job_uid: None,
                    canceled: false,
                })
                .clone();
            Ok(Box::new(Lock {
                saved: self.saved.clone(),
                record,
            }))
        }

        async fn lock(
            &self,
            _: &str,
            _: &str,
            id: Uuid,
        ) -> Result<Option<Box<dyn LockedJob>>, StoreError> {
            Ok(self
                .saved
                .lock()
                .unwrap()
                .clone()
                .filter(|record| record.id == id)
                .map(|record| {
                    Box::new(Lock {
                        saved: self.saved.clone(),
                        record,
                    }) as Box<dyn LockedJob>
                }))
        }
    }

    #[async_trait]
    impl JobBackend for Fixture {
        async fn nodes(&self) -> Result<Vec<Node>, BackendUnavailable> {
            Ok(Vec::new())
        }

        async fn jobs(&self) -> Result<BTreeMap<Uuid, LiveJob>, BackendUnavailable> {
            let id = self.saved.lock().unwrap().as_ref().unwrap().id;
            Ok(self
                .job(id, WorkloadKind::Job)
                .await?
                .map(|job| (id, job))
                .into_iter()
                .collect())
        }

        async fn job(
            &self,
            id: Uuid,
            _: WorkloadKind,
        ) -> Result<Option<LiveJob>, BackendUnavailable> {
            assert_eq!(self.saved.lock().unwrap().as_ref().unwrap().id, id);
            Ok(self.live.lock().unwrap().as_ref().map(|job| LiveJob {
                uid: job.uid.clone(),
                status: job.status,
                deleting: job.deleting,
            }))
        }

        async fn create(
            &self,
            id: Uuid,
            request: &WorkloadSpec,
        ) -> Result<LiveJob, BackendUnavailable> {
            assert_eq!(request.gpu_count, 2);
            assert_eq!(self.saved.lock().unwrap().as_ref().unwrap().id, id);
            if self.creates.fetch_add(1, Ordering::Relaxed) == 0 {
                *self.live.lock().unwrap() = Some(LiveJob {
                    uid: "job-uid".to_owned(),
                    status: JobStatus::Running,
                    deleting: false,
                });
                return Err(BackendUnavailable);
            }
            self.job(id, WorkloadKind::Job)
                .await?
                .ok_or(BackendUnavailable)
        }

        async fn delete(
            &self,
            id: Uuid,
            uid: &str,
            _: WorkloadKind,
        ) -> Result<(), BackendUnavailable> {
            let job = self
                .job(id, WorkloadKind::Job)
                .await?
                .ok_or(BackendUnavailable)?;
            assert_eq!(uid, job.uid);
            self.live.lock().unwrap().take();
            self.deletes.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn prepare_manifest(&self, yaml: &str) -> Result<WorkloadSpec, ManifestError> {
            matches!(yaml, "deployment-yaml" | "deployment-yaml-changed")
                .then(|| WorkloadSpec {
                    name: "serve".to_owned(),
                    gpu_count: 2,
                    kind: WorkloadKind::Deployment,
                    manifest_yaml: Some(yaml.to_owned()),
                })
                .ok_or(ManifestError)
        }
    }

    #[tokio::test]
    async fn retries_recover_the_reserved_id_and_cancellation_only_deletes_once() {
        let fixture = Fixture::default();
        let workloads = Workloads {
            store: &fixture,
            backend: &fixture,
            cluster: "gpu",
            owner: "user",
        };
        let request = Uuid::new_v4();
        assert!(matches!(
            workloads.submit("training", 2, request).await,
            Err(JobError::Unavailable)
        ));
        let reserved_id = fixture.saved.lock().unwrap().as_ref().unwrap().id;

        let (job, created) = workloads.submit("training", 2, request).await.unwrap();
        assert!(created);
        assert_eq!(job.id, reserved_id);
        let (replay, created) = workloads.submit("training", 2, request).await.unwrap();
        assert!(!created);
        assert_eq!(replay.id, reserved_id);
        assert_eq!(fixture.creates.load(Ordering::Relaxed), 2);

        assert!(workloads.cancel(reserved_id).await.unwrap().1);
        let (canceled, applied) = workloads.cancel(reserved_id).await.unwrap();
        assert!(matches!(canceled.status, JobStatus::Canceled));
        assert!(!applied);
        assert_eq!(fixture.deletes.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn yaml_deployment_retry_reuses_the_record_and_rejects_changed_manifest() {
        let fixture = Fixture::default();
        let workloads = Workloads {
            store: &fixture,
            backend: &fixture,
            cluster: "gpu",
            owner: "user",
        };
        let request = Uuid::new_v4();
        assert!(matches!(
            workloads.submit_yaml("deployment-yaml", request).await,
            Err(JobError::Unavailable)
        ));
        let id = fixture.saved.lock().unwrap().as_ref().unwrap().id;
        assert_eq!(
            fixture.saved.lock().unwrap().as_ref().unwrap().kind,
            WorkloadKind::Deployment
        );

        let (created, fresh) = workloads
            .submit_yaml("deployment-yaml", request)
            .await
            .unwrap();
        assert!(fresh);
        assert_eq!(created.id, id);
        let (replayed, fresh) = workloads
            .submit_yaml("deployment-yaml", request)
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(replayed.id, id);
        assert!(matches!(
            workloads
                .submit_yaml("deployment-yaml-changed", request)
                .await,
            Err(JobError::RequestConflict)
        ));
        assert_eq!(fixture.creates.load(Ordering::Relaxed), 2);
    }
}

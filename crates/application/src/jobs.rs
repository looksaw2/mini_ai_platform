use std::collections::BTreeMap;

use async_trait::async_trait;
use platform_domain::task::{InputError, MAX_GPU_COUNT, ValidatedSubmit, validate_submit};
use uuid::Uuid;

use crate::StoreError;

#[derive(Clone)]
pub struct JobRecord {
    pub id: Uuid,
    pub name: String,
    pub gpu_count: u16,
    pub job_uid: Option<String>,
    pub canceled: bool,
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
        request: &ValidatedSubmit,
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
    async fn job(&self, id: Uuid) -> Result<Option<LiveJob>, BackendUnavailable>;
    async fn create(&self, id: Uuid, gpu_count: u16) -> Result<LiveJob, BackendUnavailable>;
    async fn delete(&self, id: Uuid, uid: &str) -> Result<(), BackendUnavailable>;
}

#[derive(Debug)]
pub enum JobError {
    Store(StoreError),
    InvalidInput(InputError),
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
    pub status: JobStatus,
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
        let lock = self
            .store
            .reserve(self.cluster, self.owner, request_id, &request)
            .await?;
        let record = lock.record().clone();
        if record.name != request.name || record.gpu_count != request.gpu_count {
            return Err(JobError::RequestConflict);
        }
        if record.canceled {
            return Ok((view(record, None), false));
        }

        let (job, update, created) = if let Some(saved) = &record.job_uid {
            let existing = self
                .backend
                .job(record.id)
                .await?
                .filter(|job| &job.uid == saved);
            (existing, JobUpdate::Unchanged, false)
        } else {
            let job = self.backend.create(record.id, record.gpu_count).await?;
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
        if let Some(job) = self.backend.job(id).await? {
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
            self.backend.delete(id, &job.uid).await?;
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
        status,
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
            request: &ValidatedSubmit,
        ) -> Result<Box<dyn LockedJob>, StoreError> {
            let record = self
                .saved
                .lock()
                .unwrap()
                .get_or_insert_with(|| JobRecord {
                    id: Uuid::new_v4(),
                    name: request.name.clone(),
                    gpu_count: request.gpu_count,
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
                .job(id)
                .await?
                .map(|job| (id, job))
                .into_iter()
                .collect())
        }

        async fn job(&self, id: Uuid) -> Result<Option<LiveJob>, BackendUnavailable> {
            assert_eq!(self.saved.lock().unwrap().as_ref().unwrap().id, id);
            Ok(self.live.lock().unwrap().as_ref().map(|job| LiveJob {
                uid: job.uid.clone(),
                status: job.status,
                deleting: job.deleting,
            }))
        }

        async fn create(&self, id: Uuid, gpu_count: u16) -> Result<LiveJob, BackendUnavailable> {
            assert_eq!(gpu_count, 2);
            assert_eq!(self.saved.lock().unwrap().as_ref().unwrap().id, id);
            if self.creates.fetch_add(1, Ordering::Relaxed) == 0 {
                *self.live.lock().unwrap() = Some(LiveJob {
                    uid: "job-uid".to_owned(),
                    status: JobStatus::Running,
                    deleting: false,
                });
                return Err(BackendUnavailable);
            }
            self.job(id).await?.ok_or(BackendUnavailable)
        }

        async fn delete(&self, id: Uuid, uid: &str) -> Result<(), BackendUnavailable> {
            let job = self.job(id).await?.ok_or(BackendUnavailable)?;
            assert_eq!(uid, job.uid);
            self.live.lock().unwrap().take();
            self.deletes.fetch_add(1, Ordering::Relaxed);
            Ok(())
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
}

use std::collections::BTreeMap;

use async_trait::async_trait;
use platform_domain::{
    cluster::NodeLocation,
    task::{InputError, MAX_GPU_COUNT, validate_submit},
};
use uuid::Uuid;

use crate::StoreError;
use crate::metrics::{ClusterMetrics, GpuUsageMetric};
use crate::task_queries::{TaskCursorValue, TaskListQuery};

#[derive(Clone)]
pub struct JobRecord {
    pub id: Uuid,
    pub name: String,
    pub gpu_count: u16,
    pub kind: WorkloadKind,
    pub manifest_yaml: Option<String>,
    pub job_uid: Option<String>,
    pub canceled: bool,
    pub cancel_requested: bool,
    pub job_generation: Option<i64>,
    pub observed_status: String,
    pub last_error: Option<String>,
    pub outbox_dead: bool,
    pub created_at_ms: i64,
    pub current_node: Option<String>,
    pub resource_name: Option<String>,
    pub model: Option<String>,
    pub priority: i32,
    pub priority_class_name: Option<String>,
    pub attempt_count: u16,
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
    pub resource_name: Option<String>,
    pub model: Option<String>,
    pub priority: i32,
    pub priority_class_name: Option<String>,
}

impl WorkloadSpec {
    fn form_job(name: String, gpu_count: u16) -> Self {
        Self {
            name,
            gpu_count,
            kind: WorkloadKind::Job,
            manifest_yaml: None,
            resource_name: None,
            model: None,
            priority: 0,
            priority_class_name: None,
        }
    }
}

pub enum JobUpdate {
    Unchanged,
    EnqueueCreate,
    EnqueueCancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxAction {
    Create,
    Cancel,
}

#[derive(Clone)]
pub struct OutboxItem {
    pub id: Uuid,
    pub lease_token: Uuid,
    pub attempt: u32,
    pub action: OutboxAction,
    pub record: JobRecord,
}

#[derive(Debug, Clone, Copy)]
pub struct OutboxSettings {
    pub lease_ms: u32,
    pub max_attempts: u32,
    pub retry_base_ms: u32,
    pub retry_max_ms: u32,
}

impl Default for OutboxSettings {
    fn default() -> Self {
        Self {
            lease_ms: 30_000,
            max_attempts: 8,
            retry_base_ms: 1_000,
            retry_max_ms: 300_000,
        }
    }
}

pub enum OutboxOutcome {
    Observed(LiveJob),
    Canceled,
    Skipped,
}

/// Holds the record's exclusive write lock across one Kubernetes operation.
#[async_trait]
pub trait LockedJob: Send {
    fn record(&self) -> &JobRecord;
    fn newly_inserted(&self) -> bool;
    async fn commit(self: Box<Self>, update: JobUpdate) -> Result<(), StoreError>;
}

#[async_trait]
pub trait JobStore: Send + Sync {
    async fn list(&self, cluster: &str, owner: &str) -> Result<Vec<JobRecord>, StoreError>;
    async fn list_tasks(
        &self,
        cluster: &str,
        owner: &str,
        query: TaskListQuery,
    ) -> Result<JobListPage, StoreError>;
    async fn task_detail(
        &self,
        cluster: &str,
        owner: &str,
        id: Uuid,
    ) -> Result<JobTaskDetail, StoreError>;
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
    async fn claim(
        &self,
        cluster: &str,
        settings: OutboxSettings,
    ) -> Result<Option<OutboxItem>, StoreError>;
    async fn complete(&self, item: &OutboxItem, outcome: OutboxOutcome) -> Result<(), StoreError>;
    async fn retry(
        &self,
        item: &OutboxItem,
        error: &str,
        settings: OutboxSettings,
    ) -> Result<(), StoreError>;
    async fn replay_dead(&self, cluster: &str, owner: &str, id: Uuid) -> Result<bool, StoreError>;
    async fn list_cluster(&self, cluster: &str) -> Result<Vec<JobRecord>, StoreError>;
    async fn metrics(&self, cluster: &str) -> Result<ClusterMetrics, StoreError> {
        Ok(ClusterMetrics::empty(cluster))
    }
    async fn observe(
        &self,
        cluster: &str,
        record: &JobRecord,
        live: Option<LiveJob>,
    ) -> Result<(), StoreError>;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Canceled,
    Unknown,
    Unconfirmed,
    Canceling,
}

#[derive(Clone)]
pub struct LiveJob {
    pub uid: String,
    pub generation: i64,
    pub status: JobStatus,
    pub deleting: bool,
    pub current_node: Option<String>,
}

#[derive(Debug)]
pub struct BackendUnavailable;

#[async_trait]
pub trait JobBackend: Send + Sync {
    async fn nodes(&self) -> Result<Vec<Node>, BackendUnavailable>;
    async fn gpu_usage(&self) -> Result<Vec<GpuUsageMetric>, BackendUnavailable> {
        let mut usage = BTreeMap::<(String, String), GpuUsageMetric>::new();
        for node in self.nodes().await? {
            for accelerator in node.accelerators {
                let key = (accelerator.resource_name.clone(), accelerator.model.clone());
                let metric = usage.entry(key).or_insert_with(|| GpuUsageMetric {
                    resource_name: accelerator.resource_name,
                    model: accelerator.model,
                    capacity: 0,
                    allocated: 0,
                });
                metric.capacity = metric.capacity.saturating_add(u64::from(accelerator.total));
            }
        }
        Ok(usage.into_values().collect())
    }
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
    fn default_gpu_resource(&self) -> Option<String> {
        None
    }
    async fn priority_class_value(&self, _name: &str) -> Result<Option<i32>, BackendUnavailable> {
        Ok(None)
    }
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
    pub last_error: Option<String>,
    pub reconciliation_dead: bool,
    pub created_at_ms: i64,
    pub resource_name: Option<String>,
    pub model: Option<String>,
    pub current_node: Option<String>,
    pub priority: i32,
    pub job_uid: Option<String>,
    pub job_generation: Option<i64>,
    pub attempt_count: u16,
}

pub struct JobListItem {
    pub task: JobView,
    pub cursor_value: TaskCursorValue,
}

pub struct JobListPage {
    pub items: Vec<JobListItem>,
    pub next_cursor: Option<String>,
}

pub struct JobTaskAttempt {
    pub attempt: u16,
    pub node_id: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub status: JobStatus,
}

pub struct JobTaskTransition {
    pub from_status: Option<JobStatus>,
    pub to_status: JobStatus,
    pub changed_at_ms: i64,
    pub node_id: Option<String>,
    pub attempt: u16,
    pub job_uid: Option<String>,
    pub job_generation: Option<i64>,
}

pub struct JobTaskDetail {
    pub task: JobView,
    pub attempts: Vec<JobTaskAttempt>,
    pub transitions: Vec<JobTaskTransition>,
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
        let mut spec = WorkloadSpec::form_job(request.name, request.gpu_count);
        spec.resource_name = self.backend.default_gpu_resource();
        self.submit_spec(spec, request_id).await
    }

    pub async fn submit_yaml(
        &self,
        yaml: &str,
        request_id: Uuid,
    ) -> Result<(JobView, bool), JobError> {
        let mut request = self
            .backend
            .prepare_manifest(yaml)
            .map_err(|_| JobError::InvalidManifest)?;
        if let Some(class_name) = request.priority_class_name.as_deref() {
            request.priority = self
                .backend
                .priority_class_value(class_name)
                .await?
                .ok_or(JobError::InvalidManifest)?;
        }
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
            || record.resource_name != request.resource_name
            || record.model != request.model
            || record.priority != request.priority
            || record.priority_class_name != request.priority_class_name
        {
            return Err(JobError::RequestConflict);
        }
        if record.canceled {
            return Ok((view(record, None), false));
        }

        let created = lock.newly_inserted();
        if record.job_uid.is_none() && !record.canceled {
            lock.commit(JobUpdate::EnqueueCreate).await?;
        } else {
            lock.commit(JobUpdate::Unchanged).await?;
        }
        let observed = if let Some(saved) = record.job_uid.as_deref() {
            self.backend
                .job(record.id, record.kind)
                .await?
                .filter(|job| job.uid == saved)
        } else {
            None
        };
        let view = view(record, observed.as_ref());
        Ok((view, created))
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
        if record.cancel_requested {
            lock.commit(JobUpdate::Unchanged).await?;
            return Ok((view(record, None), false));
        }
        lock.commit(JobUpdate::EnqueueCancel).await?;
        record.cancel_requested = true;
        Ok((view(record, None), true))
    }

    /// Processes one durable intent. The PostgreSQL lease prevents another replica from
    /// working the same item until it expires; all Kubernetes operations are idempotent.
    pub async fn reconcile_once(&self, settings: OutboxSettings) -> Result<bool, JobError> {
        let Some(item) = self.store.claim(self.cluster, settings).await? else {
            self.reconcile_observed().await?;
            return Ok(false);
        };
        let result: Result<OutboxOutcome, JobError> = async {
            match item.action {
                OutboxAction::Create => {
                    let record = &item.record;
                    if record.cancel_requested {
                        return Ok(OutboxOutcome::Skipped);
                    }
                    let observed = match self.backend.job(record.id, record.kind).await? {
                        Some(job) => job,
                        None => {
                            let spec = WorkloadSpec {
                                name: record.name.clone(),
                                gpu_count: record.gpu_count,
                                kind: record.kind,
                                manifest_yaml: record.manifest_yaml.clone(),
                                resource_name: record.resource_name.clone(),
                                model: record.model.clone(),
                                priority: record.priority,
                                priority_class_name: record.priority_class_name.clone(),
                            };
                            self.backend.create(record.id, &spec).await?
                        }
                    };
                    if record
                        .job_uid
                        .as_deref()
                        .is_some_and(|expected| expected != observed.uid)
                    {
                        return Err(JobError::JobReplaced);
                    }
                    Ok(OutboxOutcome::Observed(observed))
                }
                OutboxAction::Cancel => {
                    let record = &item.record;
                    if let Some(job) = self.backend.job(record.id, record.kind).await? {
                        if job.status == JobStatus::Canceled {
                            return Ok(OutboxOutcome::Canceled);
                        }
                        if record
                            .job_uid
                            .as_deref()
                            .is_some_and(|expected| expected != job.uid)
                        {
                            return Err(JobError::JobReplaced);
                        }
                        if matches!(job.status, JobStatus::Completed | JobStatus::Failed)
                            && !job.deleting
                        {
                            return Err(JobError::AlreadyFinished);
                        }
                        self.backend
                            .delete(record.id, &job.uid, record.kind)
                            .await?;
                        if let Some(after) = self.backend.job(record.id, record.kind).await?
                            && after.status != JobStatus::Canceled
                        {
                            return Err(JobError::Unavailable);
                        }
                    }
                    Ok(OutboxOutcome::Canceled)
                }
            }
        }
        .await;
        match result {
            Ok(outcome) => self.store.complete(&item, outcome).await?,
            Err(error) => {
                let message = match error {
                    JobError::JobReplaced => "Kubernetes workload UID changed",
                    JobError::AlreadyFinished => {
                        "workload reached a terminal state before cancellation"
                    }
                    _ => "Kubernetes operation is not yet confirmed",
                };
                self.store.retry(&item, message, settings).await?;
                return Err(error);
            }
        }
        Ok(true)
    }

    async fn reconcile_observed(&self) -> Result<(), JobError> {
        for record in self.store.list_cluster(self.cluster).await? {
            if record.canceled || record.cancel_requested || record.job_uid.is_none() {
                continue;
            }
            let live = self.backend.job(record.id, record.kind).await?;
            self.store.observe(self.cluster, &record, live).await?;
        }
        Ok(())
    }

    pub async fn replay_dead(&self, id: Uuid) -> Result<JobView, JobError> {
        if self.store.replay_dead(self.cluster, self.owner, id).await? {
            self.store
                .list(self.cluster, self.owner)
                .await?
                .into_iter()
                .find(|record| record.id == id)
                .map(|record| view(record, None))
                .ok_or(JobError::NotFound)
        } else {
            Err(JobError::NotFound)
        }
    }
}

fn view(record: JobRecord, job: Option<&LiveJob>) -> JobView {
    let status = if record.canceled {
        JobStatus::Canceled
    } else if record.cancel_requested {
        JobStatus::Canceling
    } else if let Some(job) = job {
        job.status
    } else {
        parse_status(&record.observed_status)
    };
    JobView {
        id: record.id,
        name: record.name,
        gpu_count: record.gpu_count,
        kind: record.kind,
        status,
        priority_class_name: record.priority_class_name,
        last_error: record.last_error,
        reconciliation_dead: record.outbox_dead,
        created_at_ms: record.created_at_ms,
        resource_name: record.resource_name,
        model: record.model,
        current_node: job
            .and_then(|live| live.current_node.clone())
            .or(record.current_node),
        priority: record.priority,
        job_uid: job.map(|live| live.uid.clone()).or(record.job_uid),
        job_generation: job.map(|live| live.generation).or(record.job_generation),
        attempt_count: record.attempt_count,
    }
}

pub fn job_view(record: JobRecord, job: Option<&LiveJob>) -> JobView {
    view(record, job)
}

fn parse_status(status: &str) -> JobStatus {
    match status {
        "QUEUED" => JobStatus::Queued,
        "RUNNING" => JobStatus::Running,
        "COMPLETED" => JobStatus::Completed,
        "FAILED" => JobStatus::Failed,
        "CANCELED" => JobStatus::Canceled,
        "CANCELING" => JobStatus::Canceling,
        "UNKNOWN" => JobStatus::Unknown,
        _ => JobStatus::Unconfirmed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Fixture {
        saved: Arc<Mutex<Option<JobRecord>>>,
        live: Mutex<Option<LiveJob>>,
        outbox: Arc<Mutex<VecDeque<OutboxItem>>>,
        pending_delete: std::sync::atomic::AtomicBool,
        fail_completion_once: std::sync::atomic::AtomicBool,
        lose_create_response: std::sync::atomic::AtomicBool,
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
                cancel_requested: false,
                job_generation: Some(1),
                observed_status: "RUNNING".into(),
                last_error: None,
                outbox_dead: false,
                created_at_ms: 0,
                current_node: None,
                resource_name: None,
                model: None,
                priority: 0,
                priority_class_name: Some("high-priority".into()),
                attempt_count: 1,
            },
            None,
        );
        assert_eq!(task.priority_class_name.as_deref(), Some("high-priority"));
    }

    struct Lock {
        saved: Arc<Mutex<Option<JobRecord>>>,
        outbox: Arc<Mutex<VecDeque<OutboxItem>>>,
        record: JobRecord,
        new: bool,
    }

    #[async_trait]
    impl LockedJob for Lock {
        fn record(&self) -> &JobRecord {
            &self.record
        }

        fn newly_inserted(&self) -> bool {
            self.new
        }

        async fn commit(self: Box<Self>, update: JobUpdate) -> Result<(), StoreError> {
            let mut record = self.record;
            match update {
                JobUpdate::Unchanged => {}
                JobUpdate::EnqueueCreate => enqueue(&self.outbox, &record, OutboxAction::Create),
                JobUpdate::EnqueueCancel => {
                    record.cancel_requested = true;
                    enqueue(&self.outbox, &record, OutboxAction::Cancel);
                }
            }
            *self.saved.lock().unwrap() = Some(record);
            Ok(())
        }
    }

    fn enqueue(
        outbox: &Arc<Mutex<VecDeque<OutboxItem>>>,
        record: &JobRecord,
        action: OutboxAction,
    ) {
        let mut queue = outbox.lock().unwrap();
        if !queue
            .iter()
            .any(|item| item.record.id == record.id && item.action == action)
        {
            queue.push_back(OutboxItem {
                id: Uuid::new_v4(),
                lease_token: Uuid::new_v4(),
                attempt: 0,
                action,
                record: record.clone(),
            });
        }
    }

    #[async_trait]
    impl JobStore for Fixture {
        async fn list(&self, _: &str, _: &str) -> Result<Vec<JobRecord>, StoreError> {
            Ok(self.saved.lock().unwrap().clone().into_iter().collect())
        }

        async fn list_tasks(
            &self,
            _: &str,
            _: &str,
            query: TaskListQuery,
        ) -> Result<JobListPage, StoreError> {
            let mut records = self
                .saved
                .lock()
                .unwrap()
                .clone()
                .into_iter()
                .collect::<Vec<_>>();
            if let Some(status) = query.status.as_deref() {
                records.retain(|record| {
                    format!("{:?}", parse_status(&record.observed_status)).to_ascii_uppercase()
                        == status
                });
            }
            records.truncate(usize::from(query.limit));
            let items = records
                .into_iter()
                .map(|record| {
                    let cursor_value = match query.sort {
                        crate::task_queries::TaskSortField::CreatedAt => {
                            TaskCursorValue::TimestampMicros(record.created_at_ms * 1000)
                        }
                        crate::task_queries::TaskSortField::Priority => {
                            TaskCursorValue::Integer(i64::from(record.priority))
                        }
                        crate::task_queries::TaskSortField::GpuCount => {
                            TaskCursorValue::Integer(i64::from(record.gpu_count))
                        }
                        crate::task_queries::TaskSortField::Status => {
                            TaskCursorValue::Text(record.observed_status.clone())
                        }
                        crate::task_queries::TaskSortField::Name => {
                            TaskCursorValue::Text(record.name.clone())
                        }
                    };
                    JobListItem {
                        task: view(record, None),
                        cursor_value,
                    }
                })
                .collect();
            Ok(JobListPage {
                items,
                next_cursor: None,
            })
        }

        async fn task_detail(
            &self,
            _: &str,
            _: &str,
            id: Uuid,
        ) -> Result<JobTaskDetail, StoreError> {
            let record = self
                .saved
                .lock()
                .unwrap()
                .clone()
                .filter(|record| record.id == id)
                .ok_or(StoreError::NotFound)?;
            Ok(JobTaskDetail {
                task: view(record, None),
                attempts: Vec::new(),
                transitions: Vec::new(),
            })
        }

        async fn reserve(
            &self,
            _: &str,
            _: &str,
            _: Uuid,
            request: &WorkloadSpec,
        ) -> Result<Box<dyn LockedJob>, StoreError> {
            let mut saved = self.saved.lock().unwrap();
            let new = saved.is_none();
            let record = saved
                .get_or_insert_with(|| JobRecord {
                    id: Uuid::new_v4(),
                    name: request.name.clone(),
                    gpu_count: request.gpu_count,
                    kind: request.kind,
                    manifest_yaml: request.manifest_yaml.clone(),
                    job_uid: None,
                    canceled: false,
                    cancel_requested: false,
                    job_generation: None,
                    observed_status: "UNCONFIRMED".into(),
                    last_error: None,
                    outbox_dead: false,
                    created_at_ms: 0,
                    current_node: None,
                    resource_name: request.resource_name.clone(),
                    model: request.model.clone(),
                    priority: request.priority,
                    priority_class_name: request.priority_class_name.clone(),
                    attempt_count: 0,
                })
                .clone();
            drop(saved);
            Ok(Box::new(Lock {
                saved: self.saved.clone(),
                outbox: self.outbox.clone(),
                record,
                new,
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
                        outbox: self.outbox.clone(),
                        record,
                        new: false,
                    }) as Box<dyn LockedJob>
                }))
        }

        async fn claim(
            &self,
            _: &str,
            _: OutboxSettings,
        ) -> Result<Option<OutboxItem>, StoreError> {
            let mut item = self.outbox.lock().unwrap().pop_front();
            if let Some(item) = &mut item {
                item.lease_token = Uuid::new_v4();
                item.attempt = item.attempt.saturating_add(1);
                if let Some(record) = self.saved.lock().unwrap().as_ref()
                    && record.id == item.record.id
                {
                    item.record = record.clone();
                }
            }
            Ok(item)
        }

        async fn complete(
            &self,
            item: &OutboxItem,
            outcome: OutboxOutcome,
        ) -> Result<(), StoreError> {
            if self.fail_completion_once.swap(false, Ordering::Relaxed) {
                self.outbox.lock().unwrap().push_back(item.clone());
                return Err(StoreError::Invariant);
            }
            if let Some(record) = self.saved.lock().unwrap().as_mut() {
                match outcome {
                    OutboxOutcome::Observed(job) => {
                        record.job_uid = Some(job.uid);
                        record.job_generation = Some(job.generation);
                        record.observed_status = match job.status {
                            JobStatus::Queued => "QUEUED",
                            JobStatus::Running => "RUNNING",
                            JobStatus::Completed => "COMPLETED",
                            JobStatus::Failed => "FAILED",
                            JobStatus::Canceled => "CANCELED",
                            JobStatus::Unknown => "UNKNOWN",
                            JobStatus::Unconfirmed => "UNCONFIRMED",
                            JobStatus::Canceling => "CANCELING",
                        }
                        .to_owned();
                    }
                    OutboxOutcome::Canceled => {
                        record.canceled = true;
                        record.cancel_requested = false;
                        record.observed_status = "CANCELED".into();
                    }
                    OutboxOutcome::Skipped => {}
                }
            }
            Ok(())
        }

        async fn retry(
            &self,
            item: &OutboxItem,
            error: &str,
            _: OutboxSettings,
        ) -> Result<(), StoreError> {
            let mut retry = item.clone();
            retry.attempt = retry.attempt.saturating_add(1);
            retry.lease_token = Uuid::new_v4();
            retry.record.last_error = Some(error.to_owned());
            self.outbox.lock().unwrap().push_back(retry);
            Ok(())
        }

        async fn replay_dead(&self, _: &str, _: &str, _: Uuid) -> Result<bool, StoreError> {
            Ok(false)
        }

        async fn list_cluster(&self, _: &str) -> Result<Vec<JobRecord>, StoreError> {
            Ok(self.saved.lock().unwrap().clone().into_iter().collect())
        }

        async fn observe(
            &self,
            _: &str,
            _: &JobRecord,
            _: Option<LiveJob>,
        ) -> Result<(), StoreError> {
            Ok(())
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
                generation: job.generation,
                status: job.status,
                deleting: job.deleting,
                current_node: job.current_node.clone(),
            }))
        }

        async fn create(
            &self,
            id: Uuid,
            request: &WorkloadSpec,
        ) -> Result<LiveJob, BackendUnavailable> {
            assert_eq!(request.gpu_count, 2);
            assert_eq!(self.saved.lock().unwrap().as_ref().unwrap().id, id);
            self.creates.fetch_add(1, Ordering::Relaxed);
            if self.live.lock().unwrap().is_none() {
                *self.live.lock().unwrap() = Some(LiveJob {
                    uid: "job-uid".to_owned(),
                    generation: 1,
                    status: JobStatus::Running,
                    deleting: false,
                    current_node: None,
                });
                if self.lose_create_response.swap(false, Ordering::Relaxed) {
                    return Err(BackendUnavailable);
                }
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
            if self.pending_delete.load(Ordering::Relaxed) {
                if let Some(job) = self.live.lock().unwrap().as_mut() {
                    job.deleting = true;
                }
            } else {
                self.live.lock().unwrap().take();
            }
            self.deletes.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn priority_class_value(
            &self,
            name: &str,
        ) -> Result<Option<i32>, BackendUnavailable> {
            Ok((name == "test-priority").then_some(10))
        }

        fn prepare_manifest(&self, yaml: &str) -> Result<WorkloadSpec, ManifestError> {
            matches!(yaml, "deployment-yaml" | "deployment-yaml-changed")
                .then(|| WorkloadSpec {
                    name: "serve".to_owned(),
                    gpu_count: 2,
                    kind: WorkloadKind::Deployment,
                    manifest_yaml: Some(yaml.to_owned()),
                    resource_name: Some("nvidia.com/gpu".into()),
                    model: None,
                    priority: 0,
                    priority_class_name: Some("test-priority".into()),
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
        fixture.lose_create_response.store(true, Ordering::Relaxed);
        let (pending, fresh) = workloads.submit("training", 2, request).await.unwrap();
        assert!(fresh);
        assert!(matches!(pending.status, JobStatus::Unconfirmed));
        let reserved_id = fixture.saved.lock().unwrap().as_ref().unwrap().id;
        assert!(matches!(
            workloads.reconcile_once(fast_settings()).await,
            Err(JobError::Unavailable)
        ));
        assert!(workloads.reconcile_once(fast_settings()).await.unwrap());

        let (job, created) = workloads.submit("training", 2, request).await.unwrap();
        assert!(!created);
        assert_eq!(job.id, reserved_id);
        assert!(matches!(job.status, JobStatus::Running));
        let (replay, created) = workloads.submit("training", 2, request).await.unwrap();
        assert!(!created);
        assert_eq!(replay.id, reserved_id);
        assert_eq!(fixture.creates.load(Ordering::Relaxed), 1);

        let (canceling, applied) = workloads.cancel(reserved_id).await.unwrap();
        assert!(applied);
        assert!(matches!(canceling.status, JobStatus::Canceling));
        assert!(workloads.reconcile_once(fast_settings()).await.unwrap());
        let (canceled, applied) = workloads.cancel(reserved_id).await.unwrap();
        assert!(matches!(canceled.status, JobStatus::Canceled));
        assert!(!applied);
        assert_eq!(fixture.deletes.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn submission_persists_intent_without_calling_kubernetes_inline() {
        let fixture = Fixture::default();
        let workloads = Workloads {
            store: &fixture,
            backend: &fixture,
            cluster: "gpu",
            owner: "user",
        };

        let submitted = workloads.submit("training", 2, Uuid::new_v4()).await;

        assert!(
            submitted.is_ok(),
            "the durable intent must be accepted before Kubernetes is called"
        );
        assert_eq!(fixture.creates.load(Ordering::Relaxed), 0);
        assert!(matches!(
            submitted.unwrap().0.status,
            JobStatus::Unconfirmed
        ));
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
        let (pending, fresh) = workloads
            .submit_yaml("deployment-yaml", request)
            .await
            .unwrap();
        assert!(fresh);
        assert!(matches!(pending.status, JobStatus::Unconfirmed));
        assert!(workloads.reconcile_once(fast_settings()).await.unwrap());
        let id = fixture.saved.lock().unwrap().as_ref().unwrap().id;
        assert_eq!(
            fixture.saved.lock().unwrap().as_ref().unwrap().kind,
            WorkloadKind::Deployment
        );

        let (created, fresh) = workloads
            .submit_yaml("deployment-yaml", request)
            .await
            .unwrap();
        assert!(!fresh);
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
        assert_eq!(fixture.creates.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn accepted_create_is_not_repeated_when_database_acknowledgment_fails() {
        let fixture = Fixture::default();
        fixture.fail_completion_once.store(true, Ordering::Relaxed);
        let workloads = Workloads {
            store: &fixture,
            backend: &fixture,
            cluster: "gpu",
            owner: "user",
        };

        let (pending, _) = workloads
            .submit("training", 2, Uuid::new_v4())
            .await
            .unwrap();
        assert!(matches!(pending.status, JobStatus::Unconfirmed));
        assert!(matches!(
            workloads.reconcile_once(fast_settings()).await,
            Err(JobError::Store(_))
        ));
        assert!(workloads.reconcile_once(fast_settings()).await.unwrap());

        let record = fixture.saved.lock().unwrap().clone().unwrap();
        assert_eq!(record.job_uid.as_deref(), Some("job-uid"));
        assert_eq!(fixture.creates.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn delete_acceptance_does_not_mark_canceled_until_kubernetes_removes_the_object() {
        let fixture = Fixture::default();
        let workloads = Workloads {
            store: &fixture,
            backend: &fixture,
            cluster: "gpu",
            owner: "user",
        };
        let (pending, _) = workloads
            .submit("training", 2, Uuid::new_v4())
            .await
            .unwrap();
        assert!(matches!(pending.status, JobStatus::Unconfirmed));
        workloads.reconcile_once(fast_settings()).await.unwrap();
        let id = fixture.saved.lock().unwrap().as_ref().unwrap().id;
        fixture.pending_delete.store(true, Ordering::Relaxed);

        workloads.cancel(id).await.unwrap();
        assert!(matches!(
            workloads.reconcile_once(fast_settings()).await,
            Err(JobError::Unavailable)
        ));
        let (still_canceling, _) = workloads.cancel(id).await.unwrap();
        assert!(matches!(still_canceling.status, JobStatus::Canceling));

        fixture.live.lock().unwrap().take();
        assert!(workloads.reconcile_once(fast_settings()).await.unwrap());
        let (canceled, _) = workloads.cancel(id).await.unwrap();
        assert!(matches!(canceled.status, JobStatus::Canceled));
    }

    #[tokio::test]
    async fn cancellation_before_worker_claim_skips_creating_the_kubernetes_object() {
        let fixture = Fixture::default();
        let workloads = Workloads {
            store: &fixture,
            backend: &fixture,
            cluster: "gpu",
            owner: "user",
        };
        let (_, _) = workloads
            .submit("training", 2, Uuid::new_v4())
            .await
            .unwrap();
        let id = fixture.saved.lock().unwrap().as_ref().unwrap().id;
        workloads.cancel(id).await.unwrap();

        assert!(workloads.reconcile_once(fast_settings()).await.unwrap());
        assert!(fixture.live.lock().unwrap().is_none());
        assert_eq!(fixture.creates.load(Ordering::Relaxed), 0);
        assert!(workloads.reconcile_once(fast_settings()).await.unwrap());
        let record = fixture.saved.lock().unwrap().clone().unwrap();
        assert!(record.canceled);
        assert_eq!(record.job_uid, None);
    }

    fn fast_settings() -> OutboxSettings {
        OutboxSettings {
            max_attempts: 5,
            retry_base_ms: 1,
            retry_max_ms: 10,
            ..OutboxSettings::default()
        }
    }
}

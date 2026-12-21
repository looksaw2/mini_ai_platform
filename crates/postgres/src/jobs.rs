use async_trait::async_trait;
use platform_application::{
    StoreError,
    jobs::{JobRecord, JobStore, JobUpdate, LockedJob, WorkloadKind, WorkloadSpec},
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{commit_error, database_error};

pub struct PgJobs {
    pool: PgPool,
}

impl PgJobs {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    name: String,
    gpu_count: i16,
    workload_kind: String,
    manifest_yaml: Option<String>,
    job_uid: Option<String>,
    canceled: bool,
}

impl JobRow {
    fn record(self) -> Result<JobRecord, StoreError> {
        let kind = match self.workload_kind.as_str() {
            "job" => WorkloadKind::Job,
            "deployment" => WorkloadKind::Deployment,
            _ => return Err(StoreError::Invariant),
        };
        Ok(JobRecord {
            id: self.id,
            name: self.name,
            gpu_count: self
                .gpu_count
                .try_into()
                .map_err(|_| StoreError::Invariant)?,
            kind,
            manifest_yaml: self.manifest_yaml,
            job_uid: self.job_uid,
            canceled: self.canceled,
        })
    }
}

struct PgJobLock {
    tx: Transaction<'static, Postgres>,
    record: JobRecord,
}

#[async_trait]
impl LockedJob for PgJobLock {
    fn record(&self) -> &JobRecord {
        &self.record
    }

    async fn commit(mut self: Box<Self>, update: JobUpdate) -> Result<(), StoreError> {
        match update {
            JobUpdate::Unchanged => {}
            JobUpdate::Created(uid) => {
                sqlx::query("UPDATE cluster_jobs SET job_uid = $2 WHERE id = $1")
                    .bind(self.record.id)
                    .bind(uid)
                    .execute(&mut *self.tx)
                    .await
                    .map_err(database_error)?;
            }
            JobUpdate::Canceled => {
                sqlx::query("UPDATE cluster_jobs SET canceled = TRUE WHERE id = $1")
                    .bind(self.record.id)
                    .execute(&mut *self.tx)
                    .await
                    .map_err(database_error)?;
            }
        }
        self.tx.commit().await.map_err(commit_error)
    }
}

#[async_trait]
impl JobStore for PgJobs {
    async fn list(&self, cluster: &str, owner: &str) -> Result<Vec<JobRecord>, StoreError> {
        let rows: Vec<JobRow> = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled FROM cluster_jobs
             WHERE cluster_id = $1 AND owner = $2 ORDER BY created_at, id",
        )
        .bind(cluster)
        .bind(owner)
        .fetch_all(&self.pool)
        .await
        .map_err(database_error)?;
        rows.into_iter().map(JobRow::record).collect()
    }

    async fn reserve(
        &self,
        cluster: &str,
        owner: &str,
        request_id: Uuid,
        request: &WorkloadSpec,
    ) -> Result<Box<dyn LockedJob>, StoreError> {
        // Persist the stable ID before talking to Kubernetes so retries can recover it.
        sqlx::query(
            "INSERT INTO cluster_jobs (id, cluster_id, owner, request_id, name, gpu_count, workload_kind, manifest_yaml)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (cluster_id, owner, request_id) DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(cluster)
        .bind(owner)
        .bind(request_id)
        .bind(&request.name)
        .bind(i16::try_from(request.gpu_count).map_err(|_| StoreError::Invariant)?)
        .bind(request.kind.as_str())
        .bind(&request.manifest_yaml)
        .execute(&self.pool)
        .await.map_err(database_error)?;
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let row: JobRow = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled FROM cluster_jobs
             WHERE cluster_id = $1 AND owner = $2 AND request_id = $3 FOR UPDATE",
        )
        .bind(cluster)
        .bind(owner)
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(database_error)?;
        Ok(Box::new(PgJobLock {
            tx,
            record: row.record()?,
        }))
    }

    async fn lock(
        &self,
        cluster: &str,
        owner: &str,
        id: Uuid,
    ) -> Result<Option<Box<dyn LockedJob>>, StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        let row: Option<JobRow> = sqlx::query_as(
            "SELECT id, name, gpu_count, workload_kind, manifest_yaml, job_uid, canceled FROM cluster_jobs
             WHERE id = $1 AND cluster_id = $2 AND owner = $3 FOR UPDATE",
        )
        .bind(id)
        .bind(cluster)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
        if let Some(row) = row {
            return Ok(Some(Box::new(PgJobLock {
                tx,
                record: row.record()?,
            })));
        }
        Ok(None)
    }
}

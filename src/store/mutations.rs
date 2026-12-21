use sqlx::{FromRow, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::StoreError;
use crate::{
    domain::{
        cluster::{NodeId, NodeSpec, node_capacities},
        task::{
            EndDecision, FinishAction, InputError, Task, TaskId, TaskStatus, ValidatedSubmit,
            decide_end,
        },
    },
    scheduler::queue::{QueuedTask, plan_queue},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndResult {
    pub decision: EndDecision,
    pub task: Task,
}

pub enum SubmitResult {
    Created(Task),
    Replayed(Task),
}

#[derive(Clone)]
pub struct PgStore {
    pub(super) pool: PgPool,
}

impl PgStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn begin_write(&self) -> Result<Transaction<'_, Postgres>, StoreError> {
        let mut transaction = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *transaction)
            .await?;
        let guard: Option<i16> =
            sqlx::query_scalar("SELECT id FROM scheduler_guard WHERE id = 1 FOR UPDATE")
                .fetch_optional(&mut *transaction)
                .await?;
        if guard != Some(1) {
            return Err(StoreError::Invariant);
        }
        Ok(transaction)
    }

    pub async fn submit(&self, request: ValidatedSubmit) -> Result<Task, StoreError> {
        let mut transaction = self.begin_write().await?;
        let result = insert_task(&mut transaction, request).await;
        finish_transaction(transaction, result).await
    }

    pub async fn submit_with_key(
        &self,
        key: &str,
        body: Option<&str>,
        request: Result<ValidatedSubmit, StoreError>,
    ) -> Result<SubmitResult, StoreError> {
        let mut transaction = self.begin_write().await?;
        // Look up the key under the same transaction guard as GPU allocation.
        let result = async {
            let previous: Option<(Uuid, bool)> = sqlx::query_as(
                "SELECT task_id, COALESCE(request_body = $2, false) FROM task_submission_keys
                 WHERE idempotency_key = $1",
            )
            .bind(key)
            .bind(body)
            .fetch_optional(&mut *transaction)
            .await?;
            if let Some((id, same_body)) = previous {
                if !same_body {
                    return Err(StoreError::IdempotencyKeyConflict);
                }
                let task = read_task(&mut transaction, id.into()).await?;
                return Ok(SubmitResult::Replayed(task));
            }

            let request = request?;
            let body = body.ok_or(StoreError::InvalidSubmissionJson)?;
            let task = insert_task(&mut transaction, request).await?;
            sqlx::query(
                "INSERT INTO task_submission_keys (idempotency_key, request_body, task_id)
                 VALUES ($1, $2, $3)",
            )
            .bind(key)
            .bind(body)
            .bind(task.id.as_uuid())
            .execute(&mut *transaction)
            .await?;
            Ok(SubmitResult::Created(task))
        }
        .await;
        finish_transaction(transaction, result).await
    }

    pub async fn bind_simulation(
        &self,
        cluster_id: &str,
        initial_nodes: Option<&std::collections::BTreeMap<String, u16>>,
        bind: bool,
    ) -> Result<(), StoreError> {
        let mut transaction = self.begin_write().await?;
        let registered: Option<String> = sqlx::query_scalar(
            "SELECT cluster_id FROM simulation_inventory_binding WHERE singleton",
        )
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(registered) = registered {
            if registered != cluster_id {
                return Err(StoreError::Invariant);
            }
            return Ok(());
        }

        if !bind {
            return Ok(());
        }

        if let Some(initial_nodes) = initial_nodes {
            let nodes: Vec<(String, i16, bool)> =
                sqlx::query_as("SELECT id, capacity, active FROM nodes ORDER BY id COLLATE \"C\"")
                    .fetch_all(&mut *transaction)
                    .await?;
            let has_tasks: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tasks)")
                .fetch_one(&mut *transaction)
                .await?;
            let untouched = nodes
                .iter()
                .map(|(id, cards, active)| (id.as_str(), *cards, *active))
                .eq([("node-a", 4, true), ("node-b", 2, true)]);
            if !has_tasks && untouched {
                sqlx::query("DELETE FROM nodes")
                    .execute(&mut *transaction)
                    .await?;
                for (name, &capacity) in initial_nodes {
                    let capacity =
                        i16::try_from(capacity).map_err(|_| StoreError::InvalidNodeCapacity)?;
                    sqlx::query("INSERT INTO nodes (id, capacity) VALUES ($1, $2)")
                        .bind(name)
                        .bind(capacity)
                        .execute(&mut *transaction)
                        .await?;
                }
            }
        }
        sqlx::query("INSERT INTO simulation_inventory_binding (cluster_id) VALUES ($1)")
            .bind(cluster_id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await.map_err(StoreError::Commit)
    }

    pub async fn change_node(&self, id: &NodeId, capacity: Option<u16>) -> Result<(), StoreError> {
        let capacity = capacity
            .map(|value| {
                i16::try_from(value)
                    .ok()
                    .filter(|value| *value > 0)
                    .ok_or(StoreError::InvalidNodeCapacity)
            })
            .transpose()?;
        let mut transaction = self.begin_write().await?;
        let result = async {
            let allocated: i64 = sqlx::query_scalar(
                "SELECT coalesce(sum(gpu_count), 0) FROM tasks WHERE assigned_node_id = $1 AND status = 'RUNNING'",
            ).bind(id.as_str()).fetch_one(&mut *transaction).await?;
            if allocated > i64::from(capacity.unwrap_or(0)) {
                return Err(StoreError::NodeInUse);
            }
            if let Some(capacity) = capacity {
                sqlx::query(
                    "INSERT INTO nodes (id, capacity) VALUES ($1, $2)
                     ON CONFLICT (id) DO UPDATE SET capacity = EXCLUDED.capacity, active = TRUE",
                ).bind(id.as_str()).bind(capacity).execute(&mut *transaction).await?;
            } else if sqlx::query("UPDATE nodes SET active = FALSE WHERE id = $1")
                .bind(id.as_str()).execute(&mut *transaction).await?.rows_affected() == 0
            {
                return Err(StoreError::NodeNotFound);
            }

            let largest = max_capacity(&mut transaction).await?;
            let would_strand: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE status = 'QUEUED' AND gpu_count > $1)",
            ).bind(largest).fetch_one(&mut *transaction).await?;
            if would_strand {
                return Err(StoreError::QueueWouldStrand);
            }
            schedule_pending(&mut transaction).await
        }.await;
        finish_transaction(transaction, result).await
    }

    pub async fn end(&self, id: TaskId, action: FinishAction) -> Result<EndResult, StoreError> {
        let mut transaction = self.begin_write().await?;
        let result = async {
            let mut task = read_task(&mut transaction, id).await?;
            let decision = decide_end(task.status, action);
            if let EndDecision::Apply(next_status) = decision {
                let result =
                    sqlx::query("UPDATE tasks SET status = $1 WHERE id = $2 AND status = $3")
                        .bind(status_name(next_status))
                        .bind(id.as_uuid())
                        .bind(status_name(task.status))
                        .execute(&mut *transaction)
                        .await?;
                if result.rows_affected() != 1 {
                    return Err(StoreError::Invariant);
                }
                task.status = next_status;
                schedule_pending(&mut transaction).await?;
            }
            Ok(EndResult { decision, task })
        }
        .await;
        finish_transaction(transaction, result).await
    }
}

async fn max_capacity(connection: &mut PgConnection) -> Result<i16, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT coalesce(max(capacity), 0::smallint) FROM nodes WHERE active")
            .fetch_one(connection)
            .await?,
    )
}

async fn insert_task(
    connection: &mut PgConnection,
    request: ValidatedSubmit,
) -> Result<Task, StoreError> {
    if request.gpu_count > max_capacity(connection).await? as u16 {
        return Err(StoreError::InvalidSubmission(
            InputError::GpuRequestExceedsNode,
        ));
    }
    let id = TaskId::new();
    sqlx::query("INSERT INTO tasks (id, name, gpu_count, status) VALUES ($1, $2, $3, 'QUEUED')")
        .bind(id.as_uuid())
        .bind(request.name)
        .bind(i16::try_from(request.gpu_count).map_err(|_| StoreError::Invariant)?)
        .execute(&mut *connection)
        .await?;
    schedule_pending(connection).await?;
    read_task(connection, id).await
}

async fn finish_transaction<T>(
    transaction: Transaction<'_, Postgres>,
    result: Result<T, StoreError>,
) -> Result<T, StoreError> {
    match result {
        Ok(value) => {
            transaction.commit().await.map_err(StoreError::Commit)?;
            Ok(value)
        }
        Err(error) => {
            transaction.rollback().await?;
            Err(error)
        }
    }
}

pub(super) fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "QUEUED",
        TaskStatus::Running => "RUNNING",
        TaskStatus::Completed => "COMPLETED",
        TaskStatus::Canceled => "CANCELED",
    }
}

#[derive(FromRow, serde::Deserialize)]
pub(super) struct TaskRow {
    id: Uuid,
    name: String,
    gpu_count: i16,
    queue_seq: i64,
    status: String,
    assigned_node_id: Option<String>,
}

impl TryFrom<TaskRow> for Task {
    type Error = StoreError;

    fn try_from(row: TaskRow) -> Result<Self, Self::Error> {
        let status = match row.status.as_str() {
            "QUEUED" => TaskStatus::Queued,
            "RUNNING" => TaskStatus::Running,
            "COMPLETED" => TaskStatus::Completed,
            "CANCELED" => TaskStatus::Canceled,
            _ => return Err(StoreError::Invariant),
        };
        let task = Task {
            id: row.id.into(),
            name: row.name,
            gpu_count: row
                .gpu_count
                .try_into()
                .map_err(|_| StoreError::Invariant)?,
            queue_seq: row.queue_seq,
            status,
            assigned_node_id: row
                .assigned_node_id
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(|_| StoreError::Invariant)?,
        };
        task.validate_assignment()
            .map_err(|_| StoreError::Invariant)?;
        Ok(task)
    }
}

async fn read_task(connection: &mut PgConnection, id: TaskId) -> Result<Task, StoreError> {
    sqlx::query_as::<_, TaskRow>(
        "SELECT id, name, gpu_count, queue_seq, status, assigned_node_id FROM tasks WHERE id = $1",
    )
    .bind(id.as_uuid())
    .fetch_optional(connection)
    .await?
    .ok_or(StoreError::NotFound)?
    .try_into()
}

async fn schedule_pending(connection: &mut PgConnection) -> Result<(), StoreError> {
    let nodes = sqlx::query_as::<_, (String, i16)>("SELECT id, capacity FROM nodes WHERE active")
        .fetch_all(&mut *connection)
        .await?
        .into_iter()
        .map(|(id, capacity)| {
            Ok(NodeSpec {
                id: id.parse().map_err(|_| StoreError::Invariant)?,
                capacity: capacity.try_into().map_err(|_| StoreError::Invariant)?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let tasks = sqlx::query_as::<_, TaskRow>(
        "SELECT id, name, gpu_count, queue_seq, status, assigned_node_id
         FROM tasks WHERE status IN ('QUEUED', 'RUNNING')",
    )
    .fetch_all(&mut *connection)
    .await?
    .into_iter()
    .map(Task::try_from)
    .collect::<Result<Vec<_>, _>>()?;
    let queue = tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Queued)
        .map(|task| QueuedTask {
            id: task.id,
            queue_seq: task.queue_seq,
            gpu_count: task.gpu_count,
        })
        .collect::<Vec<_>>();
    let capacities = node_capacities(&nodes, &tasks).map_err(|_| StoreError::Invariant)?;

    for placement in plan_queue(&queue, &capacities) {
        let result = sqlx::query(
            "UPDATE tasks SET status = 'RUNNING', assigned_node_id = $1
             WHERE id = $2 AND status = 'QUEUED'",
        )
        .bind(placement.node_id.as_str())
        .bind(placement.task_id.as_uuid())
        .execute(&mut *connection)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Invariant);
        }
    }
    Ok(())
}

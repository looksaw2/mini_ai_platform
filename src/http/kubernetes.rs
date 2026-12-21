use std::{collections::BTreeMap, env, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use reqwest::{Method, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

use super::{
    ConsoleState,
    auth::{Identity, login_required},
    catalog::{Cluster, ClusterKind},
    error::{ApiError, ApiErrorCode},
};
use crate::{
    config::positive_env,
    domain::{cluster::NodeId, task::validate_submit},
    store::StoreError,
};

#[derive(Clone, Default)]
pub(super) struct Clusters(BTreeMap<String, Kubernetes>);

#[derive(Clone)]
struct Kubernetes {
    config: ClusterConfig,
    token: String,
    http: reqwest::Client,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterConfig {
    label: String,
    provider: Option<String>,
    region: Option<String>,
    api_url: Url,
    namespace: String,
    gpu_resource: String,
    job_image: String,
    job_command: Option<Vec<String>>,
    job_args: Option<Vec<String>>,
    request_timeout_seconds: Option<u32>,
    #[serde(default)]
    job_backoff_limit: i32,
    token_env: String,
    ca_pem_env: Option<String>,
}

impl Clusters {
    pub fn catalog(&self) -> impl Iterator<Item = Cluster> + '_ {
        self.0.iter().map(|(id, target)| Cluster {
            id: id.clone(),
            label: target.config.label.clone(),
            kind: ClusterKind::Kubernetes,
            provider: target.config.provider.clone(),
            region: target.config.region.clone(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn from_env() -> Result<Self, &'static str> {
        let entries = match env::var("KUBE_CLUSTERS_JSON") {
            Ok(value) => serde_json::from_str::<BTreeMap<String, ClusterConfig>>(&value)
                .map_err(|_| "invalid KUBE_CLUSTERS_JSON")?,
            Err(env::VarError::NotPresent) => return Ok(Self::default()),
            Err(_) => return Err("invalid KUBE_CLUSTERS_JSON"),
        };
        let default_timeout = positive_env("KUBE_HTTP_TIMEOUT_SECONDS", 10)?;
        let mut clusters = BTreeMap::new();
        for (id, config) in entries {
            if id.parse::<NodeId>().is_err()
                || config.namespace.parse::<NodeId>().is_err()
                || config.api_url.scheme() != "https"
                || config.api_url.host().is_none()
                || config.api_url.path() != "/"
                || config.api_url.query().is_some()
                || config.api_url.fragment().is_some()
                || !config.api_url.username().is_empty()
                || config.api_url.password().is_some()
                || config.label.trim().is_empty()
                || !config.gpu_resource.contains('/')
                || config.job_image.trim().is_empty()
                || config.request_timeout_seconds == Some(0)
                || config.job_backoff_limit < 0
            {
                return Err("invalid cluster entry in KUBE_CLUSTERS_JSON");
            }
            let token = env::var(&config.token_env)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .ok_or("missing Kubernetes token environment value")?;
            let mut builder = reqwest::Client::builder()
                .timeout(Duration::from_secs(u64::from(
                    config.request_timeout_seconds.unwrap_or(default_timeout),
                )))
                .redirect(reqwest::redirect::Policy::none());
            if let Some(name) = &config.ca_pem_env {
                let pem = env::var(name).map_err(|_| "missing Kubernetes CA environment value")?;
                let roots = reqwest::Certificate::from_pem_bundle(pem.as_bytes())
                    .map_err(|_| "invalid Kubernetes CA")?;
                if roots.is_empty() {
                    return Err("empty Kubernetes CA");
                }
                builder = builder.tls_built_in_root_certs(false);
                for cert in roots {
                    builder = builder.add_root_certificate(cert);
                }
            }
            let http = builder
                .build()
                .map_err(|_| "cannot initialize Kubernetes HTTP client")?;
            clusters.insert(
                id,
                Kubernetes {
                    config,
                    token,
                    http,
                },
            );
        }
        Ok(Self(clusters))
    }
}

impl Kubernetes {
    fn job_path(&self) -> String {
        format!("apis/batch/v1/namespaces/{}/jobs", self.config.namespace)
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(
                method,
                self.config
                    .api_url
                    .join(path)
                    .expect("static Kubernetes API route"),
            )
            .bearer_auth(&self.token)
    }

    async fn nodes(&self) -> Result<Vec<Node>, ApiError> {
        let data = response_json(self.request(Method::GET, "api/v1/nodes").send().await).await?;
        let mut nodes = Vec::new();
        for node in items(&data)? {
            let count = node["status"]["allocatable"][&self.config.gpu_resource]
                .as_str()
                .map(str::parse::<u32>)
                .transpose()
                .map_err(|_| unavailable())?
                .unwrap_or(0);
            if count > 0 {
                let name = node["metadata"]["name"].as_str().ok_or_else(unavailable)?;
                nodes.push(Node {
                    name: name.to_owned(),
                    total: count,
                });
            }
        }
        nodes.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(nodes)
    }

    async fn job(&self, id: Uuid) -> Result<Option<Value>, ApiError> {
        let response = self
            .request(
                Method::GET,
                &format!("{}/{}", self.job_path(), job_name(id)),
            )
            .send()
            .await
            .map_err(|_| unavailable())?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let job = response_json(Ok(response)).await?;
        checked_uid(&job, id)?;
        Ok(Some(job))
    }

    async fn create(&self, job: &JobRecord) -> Result<Value, ApiError> {
        let count = job.gpu_count.to_string();
        let resources = BTreeMap::from([(self.config.gpu_resource.as_str(), count)]);
        let mut container = json!({"name": "workload", "image": self.config.job_image,
            "resources": {"requests": resources, "limits": resources}});
        if let Some(command) = &self.config.job_command {
            container["command"] = json!(command);
        }
        if let Some(args) = &self.config.job_args {
            container["args"] = json!(args);
        }
        let manifest = json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": {
                "name": job_name(job.id),
                "labels": {"app.kubernetes.io/managed-by": "mini-ai-platform", "mini-ai-platform-task": job.id.to_string()}
            },
            "spec": {
                "backoffLimit": self.config.job_backoff_limit, "template": { "spec": {
                    "restartPolicy": "Never", "automountServiceAccountToken": false,
                    "containers": [container]
                } }
            }
        });
        let response = self
            .request(Method::POST, &self.job_path())
            .json(&manifest)
            .send()
            .await
            .map_err(|_| unavailable())?;
        if response.status() == StatusCode::CONFLICT {
            return self.job(job.id).await?.ok_or_else(unavailable);
        }
        let data = response_json(Ok(response)).await?;
        checked_uid(&data, job.id)?;
        Ok(data)
    }

    async fn delete(&self, id: Uuid, uid: &str) -> Result<(), ApiError> {
        let response = self
            .request(
                Method::DELETE,
                &format!("{}/{}", self.job_path(), job_name(id)),
            )
            .json(
                &json!({"kind":"DeleteOptions","apiVersion":"v1","propagationPolicy":"Foreground",
                          "preconditions":{"uid":uid}}),
            )
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            return Err(unavailable());
        }
        Ok(())
    }
}

fn job_name(id: Uuid) -> String {
    format!("mini-ai-{}", id.simple())
}

fn checked_uid(job: &Value, id: Uuid) -> Result<&str, ApiError> {
    let labels = &job["metadata"]["labels"];
    if labels["app.kubernetes.io/managed-by"] != "mini-ai-platform"
        || labels["mini-ai-platform-task"] != id.to_string()
    {
        return Err(unavailable());
    }
    job["metadata"]["uid"].as_str().ok_or_else(unavailable)
}

fn items(value: &Value) -> Result<&[Value], ApiError> {
    value["items"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(unavailable)
}

async fn response_json(response: reqwest::Result<Response>) -> Result<Value, ApiError> {
    response
        .and_then(Response::error_for_status)
        .map_err(|_| unavailable())?
        .json()
        .await
        .map_err(|_| unavailable())
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        ApiErrorCode::ClusterUnavailable,
        "Kubernetes 暂时未能确认请求结果，请刷新或重试。",
    )
}

fn not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ApiErrorCode::TaskNotFound,
        "未找到该集群或任务。",
    )
}

fn conflict(message: &'static str) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        ApiErrorCode::TaskStateConflict,
        message,
    )
}

fn target(state: &ConsoleState, id: &str) -> Result<Kubernetes, ApiError> {
    state.clusters.0.get(id).cloned().ok_or_else(not_found)
}

#[derive(Serialize)]
struct Node {
    name: String,
    total: u32,
}

#[derive(sqlx::FromRow)]
struct JobRecord {
    id: Uuid,
    name: String,
    gpu_count: i16,
    job_uid: Option<String>,
    canceled: bool,
}

#[derive(Serialize)]
struct Task {
    id: Uuid,
    name: String,
    gpu_count: i16,
    status: &'static str,
    current_node: Option<String>,
}

fn job_status(job: &Value) -> &'static str {
    if let Some(conditions) = job["status"]["conditions"].as_array() {
        for condition in conditions {
            if condition["status"] == "True" {
                match condition["type"].as_str() {
                    Some("Complete") => return "COMPLETED",
                    Some("Failed") => return "FAILED",
                    _ => {}
                }
            }
        }
    }
    if job["status"]["ready"].as_u64().unwrap_or_default() > 0 {
        "RUNNING"
    } else {
        "QUEUED"
    }
}

fn view(record: JobRecord, job: Option<&Value>) -> Task {
    let status = if record.canceled {
        "CANCELED"
    } else if let Some(job) = job {
        job_status(job)
    } else if record.job_uid.is_some() {
        "UNKNOWN"
    } else {
        "UNCONFIRMED"
    };
    Task {
        id: record.id,
        name: record.name,
        gpu_count: record.gpu_count,
        status,
        current_node: None,
    }
}

#[derive(Serialize)]
pub(super) struct Overview {
    tasks: Vec<Task>,
    nodes: Vec<Node>,
}

pub(super) async fn overview(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path(id): Path<String>,
) -> Result<Json<Overview>, ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    let cluster = target(&state, &id)?;
    let records: Vec<JobRecord> = sqlx::query_as(
        "SELECT id, name, gpu_count, job_uid, canceled FROM cluster_jobs
         WHERE cluster_id = $1 AND owner = $2 ORDER BY created_at, id",
    )
    .bind(id)
    .bind(user.subject)
    .fetch_all(&state.pool)
    .await
    .map_err(StoreError::from)?;
    let nodes = cluster.nodes().await?;
    let mut jobs = BTreeMap::new();
    if records.iter().any(|record| !record.canceled) {
        let manifest = response_json(
            cluster
                .request(Method::GET, &cluster.job_path())
                .query(&[(
                    "labelSelector",
                    "app.kubernetes.io/managed-by=mini-ai-platform",
                )])
                .send()
                .await,
        )
        .await?;
        for job in items(&manifest)? {
            let id = job["metadata"]["labels"]["mini-ai-platform-task"]
                .as_str()
                .and_then(|value| value.parse::<Uuid>().ok());
            if let Some(id) = id {
                jobs.insert(id, job.clone());
            }
        }
    }
    let tasks = records
        .into_iter()
        .map(|record| {
            let live = jobs.get(&record.id).filter(|job| {
                checked_uid(job, record.id)
                    .is_ok_and(|uid| record.job_uid.as_deref().is_none_or(|saved| uid == saved))
            });
            view(record, live)
        })
        .collect();
    Ok(Json(Overview { tasks, nodes }))
}

#[derive(Deserialize)]
pub(super) struct Submission {
    name: String,
    gpu_count: i64,
    request_id: Uuid,
}

#[derive(Serialize)]
pub(super) struct Submitted {
    task: Task,
}

pub(super) async fn submit(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path(id): Path<String>,
    Json(input): Json<Submission>,
) -> Result<(StatusCode, Json<Submitted>), ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    let cluster = target(&state, &id)?;
    let request = validate_submit(&input.name, input.gpu_count, i16::MAX as u16)?;
    sqlx::query(
        "INSERT INTO cluster_jobs (id, cluster_id, owner, request_id, name, gpu_count)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (cluster_id, owner, request_id) DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(&id)
    .bind(&user.subject)
    .bind(input.request_id)
    .bind(&request.name)
    .bind(request.gpu_count as i16)
    .execute(&state.pool)
    .await
    .map_err(StoreError::from)?;
    let mut tx = state.pool.begin().await.map_err(StoreError::from)?;
    let record: JobRecord = sqlx::query_as(
        "SELECT id, name, gpu_count, job_uid, canceled FROM cluster_jobs
         WHERE cluster_id = $1 AND owner = $2 AND request_id = $3 FOR UPDATE",
    )
    .bind(&id)
    .bind(&user.subject)
    .bind(input.request_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(StoreError::from)?;
    if record.name != request.name || record.gpu_count != request.gpu_count as i16 {
        return Err(conflict("请求 ID 已用于其他任务参数。"));
    }
    if record.canceled {
        return Ok((
            StatusCode::OK,
            Json(Submitted {
                task: view(record, None),
            }),
        ));
    }
    let (status, job) = if record.job_uid.is_some() {
        let live = cluster
            .job(record.id)
            .await?
            .filter(|job| checked_uid(job, record.id).ok() == record.job_uid.as_deref());
        (StatusCode::OK, live)
    } else {
        let job = cluster.create(&record).await?;
        sqlx::query("UPDATE cluster_jobs SET job_uid = $2 WHERE id = $1")
            .bind(record.id)
            .bind(checked_uid(&job, record.id)?)
            .execute(&mut *tx)
            .await
            .map_err(StoreError::from)?;
        (StatusCode::CREATED, Some(job))
    };
    tx.commit().await.map_err(StoreError::Commit)?;
    Ok((
        status,
        Json(Submitted {
            task: view(record, job.as_ref()),
        }),
    ))
}

#[derive(Serialize)]
pub(super) struct Ended {
    task: Task,
    outcome: &'static str,
}

pub(super) async fn cancel(
    State(state): State<ConsoleState>,
    identity: Option<Extension<Identity>>,
    Path((cluster_id, job_id)): Path<(String, Uuid)>,
) -> Result<Json<Ended>, ApiError> {
    let Extension(user) = identity.ok_or_else(login_required)?;
    let cluster = target(&state, &cluster_id)?;
    let mut tx = state.pool.begin().await.map_err(StoreError::from)?;
    let mut record: JobRecord = sqlx::query_as(
        "SELECT id, name, gpu_count, job_uid, canceled FROM cluster_jobs
         WHERE id = $1 AND cluster_id = $2 AND owner = $3 FOR UPDATE",
    )
    .bind(job_id)
    .bind(cluster_id)
    .bind(user.subject)
    .fetch_optional(&mut *tx)
    .await
    .map_err(StoreError::from)?
    .ok_or_else(not_found)?;
    if record.canceled {
        return Ok(Json(Ended {
            task: view(record, None),
            outcome: "already_applied",
        }));
    }
    if let Some(job) = cluster.job(job_id).await? {
        let uid = checked_uid(&job, job_id)?;
        if record.job_uid.as_deref().is_some_and(|saved| saved != uid) {
            return Err(conflict("集群中的 Job 已被替换，无法取消。"));
        }
        if matches!(job_status(&job), "COMPLETED" | "FAILED")
            && job["metadata"]["deletionTimestamp"].is_null()
        {
            return Err(conflict("该 Kubernetes Job 已结束。"));
        }
        cluster.delete(job_id, uid).await?;
    } else if record.job_uid.is_none() {
        return Err(conflict("Job 创建结果尚未确认，请用相同参数重试提交。"));
    }
    sqlx::query("UPDATE cluster_jobs SET canceled = TRUE WHERE id = $1")
        .bind(job_id)
        .execute(&mut *tx)
        .await
        .map_err(StoreError::from)?;
    tx.commit().await.map_err(StoreError::Commit)?;
    record.canceled = true;
    Ok(Json(Ended {
        task: view(record, None),
        outcome: "applied",
    }))
}

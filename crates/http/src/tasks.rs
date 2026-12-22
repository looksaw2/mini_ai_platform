use axum::{
    Json,
    body::Bytes,
    extract::{Path, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode},
};
use serde::Serialize;
use serde_json::Value;

use super::error::{ApiError, ApiErrorCode};
use platform_application::{
    StoreError,
    simulation::{SimulationStore, SubmitResult},
};
use platform_domain::task::{
    AcceleratorRequest, EndDecision, FailureReason, FinishAction, InputError, MAX_GPU_COUNT,
    QueueEstimate, Task, TaskId, TaskStatus, ValidatedSubmit, validate_runtime_estimate,
    validate_submit_with_accelerator,
};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ApiTaskStatus {
    Queued,
    Running,
    Completed,
    Canceled,
    Failed,
}

#[derive(Serialize)]
pub(super) struct TaskView {
    id: String,
    name: String,
    gpu_count: u16,
    priority: i16,
    status: ApiTaskStatus,
    current_node: Option<String>,
    resource_name: Option<String>,
    model: Option<String>,
    min_memory_mib: Option<u32>,
    required_labels: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_on_node_failure: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt_count: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime_estimate_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    queue_estimate: Option<QueueEstimateView>,
}

#[derive(Serialize)]
struct QueueEstimateView {
    reason: &'static str,
    estimated_start_in_ms: Option<u64>,
    confidence: &'static str,
    fallback_runtime_used: bool,
}

impl From<Task> for TaskView {
    fn from(task: Task) -> Self {
        Self::with_estimate(task, None)
    }
}

impl TaskView {
    pub(super) fn with_estimate(task: Task, estimate: Option<QueueEstimate>) -> Self {
        let current_node = task.current_node().map(|node| node.to_string());
        Self {
            id: task.id.to_string(),
            name: task.name,
            gpu_count: task.gpu_count,
            priority: task.priority,
            status: match task.status {
                TaskStatus::Queued => ApiTaskStatus::Queued,
                TaskStatus::Running => ApiTaskStatus::Running,
                TaskStatus::Completed => ApiTaskStatus::Completed,
                TaskStatus::Canceled => ApiTaskStatus::Canceled,
                TaskStatus::Failed => ApiTaskStatus::Failed,
            },
            current_node,
            resource_name: task.accelerator.resource_name,
            model: task.accelerator.model,
            min_memory_mib: task.accelerator.min_memory_mib,
            required_labels: task.accelerator.required_labels,
            retry_on_node_failure: task.retry_on_node_failure.then_some(true),
            attempt_count: (task.retry_on_node_failure
                || task.attempt_count > 1
                || task.status == TaskStatus::Failed)
                .then_some(task.attempt_count),
            failure_reason: task.failure_reason.map(|reason| match reason {
                FailureReason::NodeUnavailable => "NODE_UNAVAILABLE",
            }),
            kind: None,
            runtime_estimate_ms: task.runtime_estimate_ms,
            queue_estimate: estimate.map(|estimate| QueueEstimateView {
                reason: estimate.reason.as_str(),
                estimated_start_in_ms: estimate.estimated_start_in_ms,
                confidence: estimate.confidence.as_str(),
                fallback_runtime_used: estimate.fallback_runtime_used,
            }),
        }
    }
}

#[derive(Serialize)]
pub(super) struct SubmittedTask {
    task: TaskView,
}

#[derive(Clone)]
pub(super) struct SimulationResource(pub Option<String>);

pub(super) async fn submit(
    axum::Extension(SimulationResource(resource)): axum::Extension<SimulationResource>,
    State(store): State<Arc<dyn SimulationStore>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<SubmittedTask>), ApiError> {
    let key = submission_key(&headers)?;
    let body = body.map_err(|_| ApiError::invalid_json())?;
    let value = serde_json::from_slice::<Value>(&body).ok();
    let request = value
        .as_ref()
        .ok_or(StoreError::InvalidSubmissionJson)
        .and_then(|value| parse_submission(value, resource.as_deref()));
    let (status, task) = if let Some(key) = key {
        // Formatting and object field order do not change the parsed request.
        let canonical = value.map(|mut value| {
            value.sort_all_objects();
            value.to_string()
        });
        match store
            .submit_with_key(key, canonical.as_deref(), request)
            .await?
        {
            SubmitResult::Created(task) => (StatusCode::CREATED, task),
            SubmitResult::Replayed(task) => (StatusCode::OK, task),
        }
    } else {
        (StatusCode::CREATED, store.submit(request?).await?)
    };
    let task_id = task.id.to_string();
    let snapshot = store.snapshot().await?;
    let estimate = snapshot.queue_estimates.get(&task_id).copied();
    Ok((
        status,
        Json(SubmittedTask {
            task: TaskView::with_estimate(task, estimate),
        }),
    ))
}

fn submission_key(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    let mut values = headers.get_all("idempotency-key").iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    first
        .to_str()
        .ok()
        .filter(|key| !key.trim().is_empty() && key.len() <= 255 && values.next().is_none())
        .map(Some)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                ApiErrorCode::InvalidIdempotencyKey,
                "Idempotency-Key 必须是一个非空标头，长度不能超过 255 字节。",
            )
        })
}

fn parse_submission(value: &Value, resource: Option<&str>) -> Result<ValidatedSubmit, StoreError> {
    let object = value.as_object().ok_or(StoreError::InvalidSubmissionJson)?;
    let retry_on_node_failure = match object.get("retry_on_node_failure") {
        None => false,
        Some(value) => value.as_bool().ok_or(StoreError::InvalidSubmissionJson)?,
    };
    let priority = match object.get("priority") {
        None => 0,
        Some(value) => value.as_i64().unwrap_or(i64::MAX),
    };
    let runtime_estimate_ms = match object.get("runtime_estimate_ms") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64().ok_or(StoreError::InvalidSubmission(
            InputError::InvalidRuntimeEstimate,
        ))?),
    };
    let runtime_estimate_ms =
        validate_runtime_estimate(runtime_estimate_ms).map_err(StoreError::InvalidSubmission)?;
    let mut accelerator = parse_accelerator_request(object)?;
    if let Some(manifest) = object.get("manifest_yaml") {
        if object.contains_key("name") || object.contains_key("gpu_count") {
            return Err(StoreError::InvalidSubmissionJson);
        }
        let manifest = manifest.as_str().ok_or(StoreError::InvalidManifest)?;
        let (name, count, manifest_accelerator) = parse_simulation_manifest(manifest, resource)?;
        if accelerator.resource_name.is_some()
            && accelerator.resource_name != manifest_accelerator.resource_name
        {
            return Err(StoreError::InvalidSubmission(
                InputError::InvalidAcceleratorConstraint,
            ));
        }
        if !manifest_accelerator.required_labels.is_empty() {
            for (key, value) in &manifest_accelerator.required_labels {
                if accelerator
                    .required_labels
                    .get(key)
                    .is_some_and(|existing| existing != value)
                {
                    return Err(StoreError::InvalidSubmission(
                        InputError::InvalidAcceleratorConstraint,
                    ));
                }
                accelerator
                    .required_labels
                    .insert(key.clone(), value.clone());
            }
        }
        if accelerator.resource_name.is_none() {
            accelerator.resource_name = manifest_accelerator.resource_name;
        }
        let mut request =
            validate_submit_with_accelerator(&name, count, MAX_GPU_COUNT, priority, accelerator)
                .map_err(StoreError::InvalidSubmission)?;
        request.retry_on_node_failure = retry_on_node_failure;
        request.runtime_estimate_ms = runtime_estimate_ms;
        return Ok(request);
    }
    // Missing or wrongly typed fields use the domain's invalid empty/zero inputs.
    // This keeps the name-before-count validation order for malformed field pairs.
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let count = object
        .get("gpu_count")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let mut request =
        validate_submit_with_accelerator(name, count, MAX_GPU_COUNT, priority, accelerator)
            .map_err(StoreError::InvalidSubmission)?;
    request.retry_on_node_failure = retry_on_node_failure;
    request.runtime_estimate_ms = runtime_estimate_ms;
    Ok(request)
}

fn parse_accelerator_request(
    object: &serde_json::Map<String, Value>,
) -> Result<AcceleratorRequest, StoreError> {
    let text = |field: &str| -> Result<Option<String>, StoreError> {
        match object.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(StoreError::InvalidSubmission(
                InputError::InvalidAcceleratorConstraint,
            )),
        }
    };
    let min_memory_mib = match object.get("min_memory_mib") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or(StoreError::InvalidSubmission(
                    InputError::InvalidAcceleratorConstraint,
                ))?,
        ),
    };
    let required_labels = match object.get("required_labels") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(labels)) => labels
            .iter()
            .map(|(key, value)| {
                value
                    .as_str()
                    .map(|value| (key.clone(), value.to_owned()))
                    .ok_or(StoreError::InvalidSubmission(
                        InputError::InvalidAcceleratorConstraint,
                    ))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?,
        Some(_) => {
            return Err(StoreError::InvalidSubmission(
                InputError::InvalidAcceleratorConstraint,
            ));
        }
    };
    Ok(AcceleratorRequest {
        resource_name: text("resource_name")?,
        model: text("model")?,
        min_memory_mib,
        required_labels,
    })
}

fn parse_simulation_manifest(
    yaml: &str,
    configured_resource: Option<&str>,
) -> Result<(String, i64, AcceleratorRequest), StoreError> {
    if yaml.trim().is_empty() || yaml.len() > 128 * 1024 {
        return Err(StoreError::InvalidManifest);
    }
    let yaml: yaml_serde::Value =
        yaml_serde::from_str(yaml).map_err(|_| StoreError::InvalidManifest)?;
    let manifest = serde_json::to_value(yaml).map_err(|_| StoreError::InvalidManifest)?;
    let replicas_key = match (manifest["apiVersion"].as_str(), manifest["kind"].as_str()) {
        (Some("batch/v1"), Some("Job")) => "parallelism",
        (Some("apps/v1"), Some("Deployment")) => "replicas",
        _ => return Err(StoreError::InvalidManifest),
    };
    let name = manifest["metadata"]["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or(StoreError::InvalidManifest)?;
    let spec = &manifest["spec"];
    let pod_spec = &spec["template"]["spec"];
    let containers = pod_spec["containers"]
        .as_array()
        .filter(|containers| !containers.is_empty())
        .ok_or(StoreError::InvalidManifest)?;

    let mut gpu_per_pod = 0u64;
    let mut gpu_resources = std::collections::BTreeSet::new();
    for container in containers {
        let requests = container["resources"]["requests"].as_object();
        let limits = container["resources"]["limits"].as_object();
        let mut resources = std::collections::BTreeSet::new();
        for key in requests
            .into_iter()
            .flat_map(|items| items.keys())
            .chain(limits.into_iter().flat_map(|items| items.keys()))
            .filter(|key| match configured_resource {
                None => key.to_ascii_lowercase().contains("gpu"),
                Some(resource) => key.as_str() == resource,
            })
        {
            resources.insert(key.clone());
        }
        for resource in resources {
            gpu_resources.insert(resource.clone());
            let requested = requests.and_then(|items| items.get(&resource));
            let limited = limits.and_then(|items| items.get(&resource));
            let request_count = requested.map(gpu_quantity).transpose()?;
            let limit_count = limited.map(gpu_quantity).transpose()?;
            if request_count.is_some() && limit_count.is_some() && request_count != limit_count {
                return Err(StoreError::InvalidManifest);
            }
            let count = request_count
                .or(limit_count)
                .ok_or(StoreError::InvalidManifest)?;
            gpu_per_pod = gpu_per_pod
                .checked_add(count)
                .ok_or(StoreError::InvalidManifest)?;
        }
    }
    if gpu_per_pod == 0 {
        return Err(StoreError::InvalidManifest);
    }
    if gpu_resources.len() != 1 {
        return Err(StoreError::InvalidManifest);
    }
    let required_labels = match pod_spec.get("nodeSelector") {
        None => BTreeMap::new(),
        Some(Value::Object(labels)) => labels
            .iter()
            .map(|(key, value)| {
                value
                    .as_str()
                    .map(|value| (key.clone(), value.to_owned()))
                    .ok_or(StoreError::InvalidManifest)
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?,
        Some(_) => return Err(StoreError::InvalidManifest),
    };
    let resource_name = gpu_resources.into_iter().next();
    let replicas = match spec.get(replicas_key) {
        None => 1,
        Some(value) => value.as_u64().ok_or(StoreError::InvalidManifest)?,
    };
    let total = gpu_per_pod
        .checked_mul(replicas)
        .filter(|count| *count > 0 && *count <= i64::MAX as u64)
        .ok_or(StoreError::InvalidManifest)?;
    Ok((
        name.to_owned(),
        total as i64,
        AcceleratorRequest {
            resource_name,
            model: None,
            min_memory_mib: None,
            required_labels,
        },
    ))
}

fn gpu_quantity(value: &Value) -> Result<u64, StoreError> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|count| count.parse::<u64>().ok()))
        .filter(|count| *count > 0)
        .ok_or(StoreError::InvalidManifest)
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum EndOutcome {
    Applied,
    AlreadyApplied,
}

#[derive(Serialize)]
pub(super) struct EndedTask {
    outcome: EndOutcome,
    task: TaskView,
}

pub(super) async fn complete(
    State(store): State<Arc<dyn SimulationStore>>,
    Path(id): Path<String>,
) -> Result<Json<EndedTask>, ApiError> {
    end(store, id, FinishAction::Complete).await
}

pub(super) async fn cancel(
    State(store): State<Arc<dyn SimulationStore>>,
    Path(id): Path<String>,
) -> Result<Json<EndedTask>, ApiError> {
    end(store, id, FinishAction::Cancel).await
}

async fn end(
    store: Arc<dyn SimulationStore>,
    id: String,
    action: FinishAction,
) -> Result<Json<EndedTask>, ApiError> {
    let id: TaskId = id.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidTaskId,
            "任务 ID 格式无效。",
        )
    })?;
    let result = store.end(id, action).await?;
    let task = TaskView::from(result.task);
    let outcome = match result.decision {
        EndDecision::Apply(_) => EndOutcome::Applied,
        EndDecision::AlreadyApplied => EndOutcome::AlreadyApplied,
        EndDecision::Conflict => return Err(ApiError::conflict(task)),
    };
    Ok(Json(EndedTask { outcome, task }))
}

use std::{collections::BTreeSet, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use axum::{
    Json,
    body::Body,
    extract::{
        Path, Query, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use platform_application::{
    identity::Identity,
    jobs::BackendUnavailable,
    kubernetes_console::{
        AccessReviewRequest, AccessRulesResponse, ApiResource, NodePulse, PodPulse,
        PortForwardRequest, PortForwardTargetKind, PulseResponse, RemoteCommandKind,
        RemoteCommandRequest, ResourceColumn, ResourceQuery, WorkloadPulse, XRayObject,
        XRayResponse,
    },
};
use serde::{Deserialize, Serialize};

use super::{
    ConsoleState,
    auth::forbidden,
    error::{ApiError, ApiErrorCode},
};

#[derive(Serialize)]
pub(super) struct ResourceView {
    group: String,
    version: String,
    resource: String,
    kind: String,
    namespaced: bool,
    short_names: Vec<String>,
    verbs: Vec<String>,
    columns: Vec<ResourceColumn>,
}

impl From<ApiResource> for ResourceView {
    fn from(value: ApiResource) -> Self {
        Self {
            group: if value.api_group.is_empty() {
                "core".to_owned()
            } else {
                value.api_group
            },
            version: value.version,
            resource: value.resource,
            kind: value.kind,
            namespaced: value.namespaced,
            short_names: value.short_names,
            verbs: value.verbs,
            columns: value.columns,
        }
    }
}

fn backend(
    state: &ConsoleState,
    cluster: &str,
) -> Result<Arc<dyn platform_application::kubernetes_console::KubernetesConsoleBackend>, ApiError> {
    state
        .kubernetes_console
        .get(cluster)
        .cloned()
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                ApiErrorCode::ResourceNotFound,
                "未找到 Kubernetes 集群。",
            )
        })
}

fn api_resource(
    resources: Vec<ApiResource>,
    group: &str,
    version: &str,
    resource: &str,
) -> Result<ApiResource, ApiError> {
    let api_group = if group == "core" { "" } else { group };
    resources
        .into_iter()
        .find(|entry| {
            entry.api_group == api_group && entry.version == version && entry.resource == resource
        })
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                ApiErrorCode::ResourceNotFound,
                "集群中不存在此 API resource，或当前凭证没有发现权限。",
            )
        })
}

fn unavailable(_: BackendUnavailable) -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        ApiErrorCode::ClusterUnavailable,
        "Kubernetes API 请求失败，请检查集群连通性和 RBAC 权限。",
    )
}

fn summarize_nodes(items: &[serde_json::Value]) -> NodePulse {
    NodePulse {
        total: u32::try_from(items.len()).unwrap_or(u32::MAX),
        ready: u32::try_from(
            items
                .iter()
                .filter(|node| {
                    node["status"]["conditions"]
                        .as_array()
                        .is_some_and(|conditions| {
                            conditions.iter().any(|condition| {
                                condition["type"] == "Ready" && condition["status"] == "True"
                            })
                        })
                })
                .count(),
        )
        .unwrap_or(u32::MAX),
        unschedulable: u32::try_from(
            items
                .iter()
                .filter(|node| node["spec"]["unschedulable"] == true)
                .count(),
        )
        .unwrap_or(u32::MAX),
    }
}

fn summarize_pods(items: &[serde_json::Value]) -> PodPulse {
    let mut summary = PodPulse {
        total: u32::try_from(items.len()).unwrap_or(u32::MAX),
        ..PodPulse::default()
    };
    for item in items {
        match item["status"]["phase"].as_str() {
            Some("Running") => summary.running = summary.running.saturating_add(1),
            Some("Pending") => summary.pending = summary.pending.saturating_add(1),
            Some("Failed") => summary.failed = summary.failed.saturating_add(1),
            Some("Succeeded") => summary.succeeded = summary.succeeded.saturating_add(1),
            _ => summary.unknown = summary.unknown.saturating_add(1),
        }
    }
    summary
}

fn json_u32(value: &serde_json::Value) -> u32 {
    value
        .as_u64()
        .map(|count| u32::try_from(count).unwrap_or(u32::MAX))
        .unwrap_or_default()
}

fn summarize_workloads(kind: &str, items: &[serde_json::Value]) -> WorkloadPulse {
    let mut summary = WorkloadPulse {
        kind: kind.to_owned(),
        total: u32::try_from(items.len()).unwrap_or(u32::MAX),
        ..WorkloadPulse::default()
    };
    for item in items {
        let desired = if kind == "DaemonSet" {
            json_u32(&item["status"]["desiredNumberScheduled"])
        } else {
            item["spec"]["replicas"]
                .as_u64()
                .map(|_| json_u32(&item["spec"]["replicas"]))
                .unwrap_or(1)
        };
        let ready = if kind == "DaemonSet" {
            json_u32(&item["status"]["numberReady"])
        } else if kind == "Deployment" {
            item["status"]["availableReplicas"]
                .as_u64()
                .map(|_| json_u32(&item["status"]["availableReplicas"]))
                .unwrap_or_else(|| json_u32(&item["status"]["readyReplicas"]))
        } else {
            json_u32(&item["status"]["readyReplicas"])
        };
        summary.desired = summary.desired.saturating_add(desired);
        summary.ready = summary.ready.saturating_add(ready);
    }
    summary.unavailable = summary.desired.saturating_sub(summary.ready);
    summary
}

pub(super) fn ensure_writable(read_only: bool) -> Result<(), ApiError> {
    if read_only { Err(forbidden()) } else { Ok(()) }
}

pub(super) fn ensure_admin(identity: Option<&Identity>) -> Result<(), ApiError> {
    if identity.is_some_and(|user| user.admin) {
        Ok(())
    } else {
        Err(forbidden())
    }
}

pub(super) async fn resources(
    State(state): State<ConsoleState>,
    Path(cluster): Path<String>,
) -> Result<Json<Vec<ResourceView>>, ApiError> {
    let backend = backend(&state, &cluster)?;
    let resources = backend.api_resources().await.map_err(unavailable)?;
    Ok(Json(
        resources.into_iter().map(ResourceView::from).collect(),
    ))
}

async fn list_pulse_items(
    backend: &dyn platform_application::kubernetes_console::KubernetesConsoleBackend,
    resource: &ApiResource,
) -> Result<(Vec<serde_json::Value>, bool), BackendUnavailable> {
    const PAGE_SIZE: u32 = 200;
    const MAX_PAGES: usize = 10;
    let mut items = Vec::new();
    let mut continue_token = None;
    for page_index in 0..MAX_PAGES {
        let page = backend
            .list_resources(
                resource,
                &ResourceQuery {
                    limit: Some(PAGE_SIZE),
                    continue_token,
                    ..ResourceQuery::default()
                },
            )
            .await?;
        items.extend(page.items);
        continue_token = page.continue_token;
        if continue_token.is_none() {
            return Ok((items, false));
        }
        if page_index + 1 == MAX_PAGES {
            return Ok((items, true));
        }
    }
    Ok((items, false))
}

fn pulse_resource<'a>(
    resources: &'a [ApiResource],
    group: &str,
    kind: &str,
) -> Option<&'a ApiResource> {
    resources
        .iter()
        .find(|resource| resource.api_group == group && resource.kind == kind)
}

pub(super) async fn pulses(
    State(state): State<ConsoleState>,
    Path(cluster): Path<String>,
) -> Result<Json<PulseResponse>, ApiError> {
    let backend = backend(&state, &cluster)?;
    let resources = backend.api_resources().await.map_err(unavailable)?;
    let mut response = PulseResponse::default();

    match pulse_resource(&resources, "", "Node") {
        Some(resource) => match list_pulse_items(backend.as_ref(), resource).await {
            Ok((items, truncated)) => {
                response.nodes = Some(summarize_nodes(&items));
                if truncated {
                    response
                        .warnings
                        .push("Node summary is limited to the first 2,000 objects.".into());
                }
            }
            Err(_) => response
                .warnings
                .push("Could not list Nodes; check Node list RBAC access.".into()),
        },
        None => response
            .warnings
            .push("Node API is not visible in API discovery.".into()),
    }

    match pulse_resource(&resources, "", "Pod") {
        Some(resource) => match list_pulse_items(backend.as_ref(), resource).await {
            Ok((items, truncated)) => {
                response.pods = Some(summarize_pods(&items));
                if truncated {
                    response
                        .warnings
                        .push("Pod summary is limited to the first 2,000 objects.".into());
                }
            }
            Err(_) => response
                .warnings
                .push("Could not list Pods; check Pod list RBAC access.".into()),
        },
        None => response
            .warnings
            .push("Pod API is not visible in API discovery.".into()),
    }

    for kind in ["Deployment", "StatefulSet", "DaemonSet", "ReplicaSet"] {
        match pulse_resource(&resources, "apps", kind) {
            Some(resource) => match list_pulse_items(backend.as_ref(), resource).await {
                Ok((items, truncated)) => {
                    response.workloads.push(summarize_workloads(kind, &items));
                    if truncated {
                        response.warnings.push(format!(
                            "{kind} summary is limited to the first 2,000 objects."
                        ));
                    }
                }
                Err(_) => response.warnings.push(format!(
                    "Could not list {kind} resources; check {} list RBAC access.",
                    resource.resource
                )),
            },
            None => response
                .warnings
                .push(format!("{kind} API is not visible in API discovery.")),
        }
    }

    Ok(Json(response))
}

#[derive(Deserialize)]
pub(super) struct AccessReviewInput {
    verb: String,
    api_group: String,
    resource: String,
    #[serde(default)]
    subresource: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

fn valid_dns_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
        })
}

fn valid_access_review_input(input: &AccessReviewInput) -> bool {
    let valid_verb = input.verb == "*"
        || (!input.verb.is_empty()
            && input.verb.len() <= 64
            && input
                .verb
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'-'));
    let valid_resource = input.resource == "*" || valid_dns_name(&input.resource);
    let valid_group = input.api_group.is_empty() || valid_dns_name(&input.api_group);
    valid_verb
        && valid_resource
        && valid_group
        && input.subresource.as_deref().is_none_or(valid_dns_name)
        && input.namespace.as_deref().is_none_or(valid_dns_name)
        && input.name.as_deref().is_none_or(valid_dns_name)
}

pub(super) async fn review_access(
    State(state): State<ConsoleState>,
    Path(cluster): Path<String>,
    Json(input): Json<AccessReviewInput>,
) -> Result<Json<platform_application::kubernetes_console::AccessReviewResponse>, ApiError> {
    if !valid_access_review_input(&input) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorCode::InvalidResource,
            "权限检查中的 verb、group、resource、namespace 或 name 格式无效。",
        ));
    }
    let backend = backend(&state, &cluster)?;
    let review = backend
        .review_access(&AccessReviewRequest {
            verb: input.verb,
            api_group: input.api_group,
            resource: input.resource,
            subresource: input.subresource,
            namespace: input.namespace,
            name: input.name,
        })
        .await
        .map_err(unavailable)?;
    Ok(Json(review))
}

#[derive(Deserialize)]
pub(super) struct AccessRulesInput {
    namespace: String,
}

pub(super) async fn review_rules(
    State(state): State<ConsoleState>,
    Path(cluster): Path<String>,
    Json(input): Json<AccessRulesInput>,
) -> Result<Json<AccessRulesResponse>, ApiError> {
    if !valid_dns_name(&input.namespace) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorCode::InvalidResource,
            "RBAC rules 查询需要有效的 namespace。",
        ));
    }
    let backend = backend(&state, &cluster)?;
    let rules = backend
        .review_rules(&input.namespace)
        .await
        .map_err(unavailable)?;
    Ok(Json(rules))
}

#[derive(Deserialize)]
pub(super) struct ListQuery {
    namespace: Option<String>,
    label_selector: Option<String>,
    field_selector: Option<String>,
    limit: Option<u32>,
    continue_token: Option<String>,
}

#[derive(Serialize)]
pub(super) struct ResourceList {
    items: Vec<serde_json::Value>,
    continue_token: Option<String>,
    resource_version: Option<String>,
}

pub(super) async fn list_resources(
    State(state): State<ConsoleState>,
    Path((cluster, group, version, resource)): Path<(String, String, String, String)>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ResourceList>, ApiError> {
    if query.namespace.as_deref().is_some_and(str::is_empty)
        || query
            .label_selector
            .as_ref()
            .is_some_and(|value| value.len() > 4096)
        || query
            .field_selector
            .as_ref()
            .is_some_and(|value| value.len() > 4096)
        || query
            .continue_token
            .as_ref()
            .is_some_and(|value| value.len() > 4096)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "namespace、selector 或分页游标无效。",
        ));
    }
    let backend = backend(&state, &cluster)?;
    let resource = api_resource(
        backend.api_resources().await.map_err(unavailable)?,
        &group,
        &version,
        &resource,
    )?;
    let page = backend
        .list_resources(
            &resource,
            &ResourceQuery {
                namespace: query.namespace,
                label_selector: query.label_selector,
                field_selector: query.field_selector,
                limit: query.limit,
                continue_token: query.continue_token,
            },
        )
        .await
        .map_err(unavailable)?;
    Ok(Json(ResourceList {
        items: page.items,
        continue_token: page.continue_token,
        resource_version: page.resource_version,
    }))
}

#[derive(Deserialize)]
pub(super) struct WatchQuery {
    namespace: Option<String>,
    label_selector: Option<String>,
    field_selector: Option<String>,
    resource_version: Option<String>,
}

pub(super) async fn watch_resources(
    State(state): State<ConsoleState>,
    Path((cluster, group, version, resource)): Path<(String, String, String, String)>,
    Query(query): Query<WatchQuery>,
) -> Result<Response, ApiError> {
    if query.namespace.as_deref().is_some_and(str::is_empty)
        || query
            .label_selector
            .as_ref()
            .is_some_and(|value| value.len() > 4096)
        || query
            .field_selector
            .as_ref()
            .is_some_and(|value| value.len() > 4096)
        || query
            .resource_version
            .as_ref()
            .is_some_and(|value| value.len() > 256)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "namespace、selector 或 resourceVersion 无效。",
        ));
    }
    let backend = backend(&state, &cluster)?;
    let definition = api_resource(
        backend.api_resources().await.map_err(unavailable)?,
        &group,
        &version,
        &resource,
    )?;
    if !definition.verbs.iter().any(|verb| verb == "watch") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            ApiErrorCode::Forbidden,
            "当前 Kubernetes 凭证没有 watch 此资源的权限。",
        ));
    }
    let stream = backend
        .watch_resources(
            &definition,
            &ResourceQuery {
                namespace: query.namespace,
                label_selector: query.label_selector,
                field_selector: query.field_selector,
                ..ResourceQuery::default()
            },
            query.resource_version.as_deref(),
        )
        .await
        .map_err(unavailable)?;
    let body = Body::from_stream(
        stream.map_err(|_| std::io::Error::other("Kubernetes watch stream ended")),
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
        .header(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        )
        .body(body)
        .map_err(|_| unavailable(BackendUnavailable))
}

#[derive(Deserialize)]
pub(super) struct GetQuery {
    namespace: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct XRayQuery {
    namespace: Option<String>,
    depth: Option<u8>,
}

pub(super) async fn get_resource(
    State(state): State<ConsoleState>,
    Path((cluster, group, version, resource, name)): Path<(String, String, String, String, String)>,
    Query(query): Query<GetQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let backend = backend(&state, &cluster)?;
    let resource = api_resource(
        backend.api_resources().await.map_err(unavailable)?,
        &group,
        &version,
        &resource,
    )?;
    let value = backend
        .get_resource(&resource, query.namespace.as_deref(), &name)
        .await
        .map_err(unavailable)?;
    Ok(Json(value))
}

pub(super) async fn used_by_resource(
    State(state): State<ConsoleState>,
    Path((cluster, group, version, resource, name)): Path<(String, String, String, String, String)>,
    Query(query): Query<GetQuery>,
) -> Result<Json<XRayResponse>, ApiError> {
    if query.namespace.as_deref().is_some_and(str::is_empty) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "namespace 不能为空。",
        ));
    }
    let backend = backend(&state, &cluster)?;
    let resources = backend.api_resources().await.map_err(unavailable)?;
    let definition = api_resource(resources.clone(), &group, &version, &resource)?;
    if !definition.namespaced
        || !matches!(
            definition.kind.as_str(),
            "Secret" | "ConfigMap" | "PersistentVolumeClaim" | "ServiceAccount"
        )
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorCode::InvalidResource,
            "UsedBy 仅支持 Secret、ConfigMap、PersistentVolumeClaim 和 ServiceAccount。",
        ));
    }
    let root = backend
        .get_resource(&definition, query.namespace.as_deref(), &name)
        .await
        .map_err(unavailable)?;
    let namespace = object_namespace(&root)
        .or(query.namespace.as_deref())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidResource,
                "此 namespaced resource 需要指定 namespace。",
            )
        })?;
    let root_view = xray_object("root", &definition, Some(namespace), &name, root.clone());
    let mut response = XRayResponse {
        root: root_view,
        related: Vec::new(),
        warnings: Vec::new(),
    };
    let root_key = xray_object_key(&response.root);
    let Some(pods) = resources
        .iter()
        .find(|candidate| candidate.api_group.is_empty() && candidate.resource == "pods")
    else {
        response
            .warnings
            .push("The Pod API is not visible in discovery.".into());
        return Ok(Json(response));
    };
    let page = match backend
        .list_resources(
            pods,
            &ResourceQuery {
                namespace: Some(namespace.to_owned()),
                limit: Some(200),
                ..ResourceQuery::default()
            },
        )
        .await
    {
        Ok(page) => page,
        Err(_) => {
            response
                .warnings
                .push("Could not list Pods in this namespace; check Pod list RBAC access.".into());
            return Ok(Json(response));
        }
    };
    if page.continue_token.is_some() {
        response.warnings.push(
            "More than 200 Pods exist in this namespace; UsedBy results are truncated.".into(),
        );
    }
    for object in page
        .items
        .into_iter()
        .filter(|pod| pod_uses_resource(pod, &definition.kind, &name))
    {
        let Some(pod_name) = object["metadata"]["name"].as_str().map(str::to_owned) else {
            continue;
        };
        let mut view = xray_object("used-by", pods, Some(namespace), &pod_name, object);
        view.parent = Some(root_key.clone());
        response.related.push(view);
    }
    Ok(Json(response))
}

fn pod_uses_resource(pod: &serde_json::Value, kind: &str, name: &str) -> bool {
    let spec = &pod["spec"];
    match kind {
        "ServiceAccount" => spec["serviceAccountName"].as_str().unwrap_or("default") == name,
        "PersistentVolumeClaim" => spec["volumes"].as_array().is_some_and(|volumes| {
            volumes
                .iter()
                .any(|volume| volume["persistentVolumeClaim"]["claimName"].as_str() == Some(name))
        }),
        "Secret" | "ConfigMap" => {
            let (direct_key, projected_key, env_key, env_from_key) = if kind == "Secret" {
                ("secret", "secret", "secretKeyRef", "secretRef")
            } else {
                ("configMap", "configMap", "configMapKeyRef", "configMapRef")
            };
            let volume_reference = spec["volumes"].as_array().is_some_and(|volumes| {
                volumes.iter().any(|volume| {
                    volume[direct_key][if kind == "Secret" {
                        "secretName"
                    } else {
                        "name"
                    }]
                    .as_str()
                        == Some(name)
                        || volume["projected"]["sources"]
                            .as_array()
                            .is_some_and(|sources| {
                                sources.iter().any(|source| {
                                    source[projected_key]["name"].as_str() == Some(name)
                                })
                            })
                })
            });
            let image_pull_reference = kind == "Secret"
                && spec["imagePullSecrets"].as_array().is_some_and(|secrets| {
                    secrets
                        .iter()
                        .any(|secret| secret["name"].as_str() == Some(name))
                });
            let container_reference = ["containers", "initContainers", "ephemeralContainers"]
                .into_iter()
                .filter_map(|key| spec[key].as_array())
                .flatten()
                .any(|container| {
                    container["env"].as_array().is_some_and(|variables| {
                        variables.iter().any(|variable| {
                            variable["valueFrom"][env_key]["name"].as_str() == Some(name)
                        })
                    }) || container["envFrom"].as_array().is_some_and(|sources| {
                        sources
                            .iter()
                            .any(|source| source[env_from_key]["name"].as_str() == Some(name))
                    })
                });
            volume_reference || image_pull_reference || container_reference
        }
        _ => false,
    }
}

fn xray_object(
    relation: &str,
    resource: &ApiResource,
    namespace: Option<&str>,
    name: &str,
    object: serde_json::Value,
) -> XRayObject {
    XRayObject {
        relation: relation.to_owned(),
        parent: None,
        depth: if relation == "root" { 0 } else { 1 },
        group: if resource.api_group.is_empty() {
            "core".to_owned()
        } else {
            resource.api_group.clone()
        },
        version: resource.version.clone(),
        resource: resource.resource.clone(),
        kind: resource.kind.clone(),
        namespace: namespace.map(str::to_owned),
        name: name.to_owned(),
        object,
    }
}

fn xray_object_key(object: &XRayObject) -> String {
    format!(
        "{}/{}/{}/{}/{}",
        object.group,
        object.version,
        object.resource,
        object.namespace.as_deref().unwrap_or_default(),
        object.name
    )
}

fn object_namespace(object: &serde_json::Value) -> Option<&str> {
    object["metadata"]["namespace"].as_str()
}

fn selector_labels(object: &serde_json::Value) -> Option<Vec<(String, String)>> {
    let selector = match object["kind"].as_str()? {
        "Service" => &object["spec"]["selector"],
        "CronJob" => &object["spec"]["jobTemplate"]["metadata"]["labels"],
        _ => &object["spec"]["selector"]["matchLabels"],
    };
    let labels = selector.as_object()?;
    let mut pairs = labels
        .iter()
        .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_owned())))
        .collect::<Vec<_>>();
    pairs.sort();
    (!pairs.is_empty()).then_some(pairs)
}

fn selector_expression(object: &serde_json::Value) -> Option<String> {
    let kind = object["kind"].as_str()?;
    let mut terms = selector_labels(object)
        .unwrap_or_default()
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>();
    if !matches!(kind, "Service" | "CronJob")
        && let Some(expressions) = object["spec"]["selector"]["matchExpressions"].as_array()
    {
        for expression in expressions {
            let Some(key) = expression["key"].as_str() else {
                continue;
            };
            match expression["operator"].as_str() {
                Some("In" | "NotIn") => {
                    let mut values = expression["values"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>();
                    if values.is_empty() {
                        continue;
                    }
                    values.sort_unstable();
                    let operator = if expression["operator"] == "In" {
                        "in"
                    } else {
                        "notin"
                    };
                    terms.push(format!("{key} {operator} ({})", values.join(",")));
                }
                Some("Exists") => terms.push(key.to_owned()),
                Some("DoesNotExist") => terms.push(format!("!{key}")),
                _ => {}
            }
        }
    }
    terms.sort();
    (!terms.is_empty()).then(|| terms.join(","))
}

fn xray_target_kind(kind: &str) -> Option<(&'static str, bool)> {
    match kind {
        "Deployment" => Some(("ReplicaSet", true)),
        "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Job" => Some(("Pod", true)),
        "CronJob" => Some(("Job", true)),
        "Service" => Some(("Pod", false)),
        _ => None,
    }
}

fn owner_references(object: &serde_json::Value) -> Vec<&serde_json::Value> {
    object["metadata"]["ownerReferences"]
        .as_array()
        .map(|values| values.iter().collect())
        .unwrap_or_default()
}

fn is_owned_by(object: &serde_json::Value, owner: &serde_json::Value) -> bool {
    let owner_metadata = &owner["metadata"];
    let owner_name = owner_metadata["name"].as_str();
    let owner_uid = owner_metadata["uid"].as_str();
    let owner_kind = owner["kind"].as_str();
    owner_references(object).into_iter().any(|reference| {
        reference["name"].as_str() == owner_name
            && reference["kind"].as_str() == owner_kind
            && owner_uid.is_none_or(|uid| reference["uid"].as_str() == Some(uid))
    })
}

pub(super) async fn xray_resource(
    State(state): State<ConsoleState>,
    Path((cluster, group, version, resource, name)): Path<(String, String, String, String, String)>,
    Query(query): Query<XRayQuery>,
) -> Result<Json<XRayResponse>, ApiError> {
    let depth = query.depth.unwrap_or(3);
    if !(1..=4).contains(&depth) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "XRay depth 必须在 1 到 4 之间。",
        ));
    }
    if query.namespace.as_deref().is_some_and(str::is_empty) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "namespace 不能为空。",
        ));
    }
    let backend = backend(&state, &cluster)?;
    let resources = backend.api_resources().await.map_err(unavailable)?;
    let definition = api_resource(resources.clone(), &group, &version, &resource)?;
    let root = backend
        .get_resource(&definition, query.namespace.as_deref(), &name)
        .await
        .map_err(unavailable)?;
    let namespace = object_namespace(&root).or(query.namespace.as_deref());
    let mut response = XRayResponse {
        root: xray_object("root", &definition, namespace, &name, root.clone()),
        related: Vec::new(),
        warnings: Vec::new(),
    };
    let mut seen = std::collections::BTreeSet::new();

    for reference in owner_references(&root) {
        let Some(owner_name) = reference["name"].as_str() else {
            continue;
        };
        let Some(owner_kind) = reference["kind"].as_str() else {
            continue;
        };
        let Some(api_version) = reference["apiVersion"].as_str() else {
            continue;
        };
        let (owner_group, owner_version) = api_version
            .split_once('/')
            .map_or(("", api_version), |(group, version)| (group, version));
        let Some(owner_definition) = resources.iter().find(|candidate| {
            candidate.api_group == owner_group
                && candidate.version == owner_version
                && candidate.kind == owner_kind
        }) else {
            response.warnings.push(format!(
                "Owner {owner_kind}/{owner_name} is not visible in API discovery."
            ));
            continue;
        };
        let owner_namespace = owner_definition.namespaced.then_some(namespace).flatten();
        match backend
            .get_resource(owner_definition, owner_namespace, owner_name)
            .await
        {
            Ok(object) => {
                let key = (
                    owner_definition.api_group.clone(),
                    owner_definition.version.clone(),
                    owner_definition.resource.clone(),
                    owner_namespace.unwrap_or_default().to_owned(),
                    owner_name.to_owned(),
                );
                if seen.insert(key) {
                    response.related.push(xray_object(
                        "owned-by",
                        owner_definition,
                        owner_namespace,
                        owner_name,
                        object,
                    ));
                }
            }
            Err(_) => response.warnings.push(format!(
                "Could not read owner {owner_kind}/{owner_name}; check its RBAC access."
            )),
        }
    }

    if let Some((target_kind, require_owner)) = xray_target_kind(&definition.kind)
        && let Some(selector) = selector_expression(&root)
    {
        let Some(target_definition) = resources.iter().find(|candidate| {
            candidate.kind == target_kind
                && candidate.api_group
                    == match target_kind {
                        "ReplicaSet" | "StatefulSet" | "DaemonSet" => "apps",
                        "Job" => "batch",
                        _ => "",
                    }
        }) else {
            response.warnings.push(format!(
                "The {target_kind} API is not visible in discovery."
            ));
            return Ok(Json(response));
        };
        match backend
            .list_resources(
                target_definition,
                &ResourceQuery {
                    namespace: target_definition
                        .namespaced
                        .then_some(namespace)
                        .flatten()
                        .map(str::to_owned),
                    label_selector: Some(selector),
                    limit: Some(200),
                    ..ResourceQuery::default()
                },
            )
            .await
        {
            Ok(page) => {
                if page.continue_token.is_some() {
                    response.warnings.push(format!(
                        "More than 200 matching {target_kind} resources exist; XRay results are truncated."
                    ));
                }
                for object in page
                    .items
                    .into_iter()
                    .filter(|object| !require_owner || is_owned_by(object, &root))
                {
                    let Some(child_name) = object["metadata"]["name"].as_str().map(str::to_owned)
                    else {
                        continue;
                    };
                    let child_namespace = object_namespace(&object).map(str::to_owned);
                    let key = (
                        target_definition.api_group.clone(),
                        target_definition.version.clone(),
                        target_definition.resource.clone(),
                        child_namespace.clone().unwrap_or_default(),
                        child_name.to_owned(),
                    );
                    if seen.insert(key) {
                        response.related.push(xray_object(
                            "selects",
                            target_definition,
                            child_namespace.as_deref(),
                            &child_name,
                            object,
                        ));
                    }
                }
            }
            Err(_) => response.warnings.push(format!(
                "Could not list matching {target_kind} resources; check its RBAC access."
            )),
        }
    }

    if definition.kind == "Node"
        && let Some(pods) = resources
            .iter()
            .find(|candidate| candidate.api_group.is_empty() && candidate.resource == "pods")
    {
        match backend
            .list_resources(
                pods,
                &ResourceQuery {
                    field_selector: Some(format!("spec.nodeName={name}")),
                    limit: Some(200),
                    ..ResourceQuery::default()
                },
            )
            .await
        {
            Ok(page) => {
                if page.continue_token.is_some() {
                    response.warnings.push(
                        "More than 200 Pods are assigned to this node; XRay results are truncated."
                            .into(),
                    );
                }
                for object in page.items {
                    let Some(pod_name) = object["metadata"]["name"].as_str().map(str::to_owned)
                    else {
                        continue;
                    };
                    let pod_namespace = object_namespace(&object).map(str::to_owned);
                    let key = (
                        pods.api_group.clone(),
                        pods.version.clone(),
                        pods.resource.clone(),
                        pod_namespace.clone().unwrap_or_default(),
                        pod_name.to_owned(),
                    );
                    if seen.insert(key) {
                        response.related.push(xray_object(
                            "scheduled-here",
                            pods,
                            pod_namespace.as_deref(),
                            &pod_name,
                            object,
                        ));
                    }
                }
            }
            Err(_) => response.warnings.push(
                "Could not list Pods assigned to this node; check Pod list RBAC access.".into(),
            ),
        }
    }

    if definition.kind == "Pod"
        && let Some(node_name) = root["spec"]["nodeName"].as_str()
        && let Some(node_definition) = resources
            .iter()
            .find(|candidate| candidate.api_group.is_empty() && candidate.kind == "Node")
    {
        match backend.get_resource(node_definition, None, node_name).await {
            Ok(object) => response.related.push(xray_object(
                "scheduled-on",
                node_definition,
                None,
                node_name,
                object,
            )),
            Err(_) => response.warnings.push(format!(
                "Could not read scheduled Node/{node_name}; check Node get RBAC access."
            )),
        }
    }

    let root_key = xray_object_key(&response.root);
    for related in &mut response.related {
        related.parent = Some(root_key.clone());
    }
    let mut traversal_seen = std::collections::BTreeSet::from([root_key]);
    traversal_seen.extend(response.related.iter().map(xray_object_key));
    let mut frontier = response.related.clone();
    let mut current_depth = 1;
    let mut truncated = false;
    while current_depth < depth && !frontier.is_empty() {
        let next_depth = current_depth + 1;
        let mut next_frontier = Vec::new();
        for parent in frontier {
            if response.related.len() >= 200 {
                truncated = true;
                break;
            }
            let nested = Box::pin(xray_resource(
                State(state.clone()),
                Path((
                    cluster.clone(),
                    parent.group.clone(),
                    parent.version.clone(),
                    parent.resource.clone(),
                    parent.name.clone(),
                )),
                Query(XRayQuery {
                    namespace: parent.namespace.clone(),
                    depth: Some(1),
                }),
            ))
            .await;
            match nested {
                Ok(Json(nested)) => {
                    response.warnings.extend(nested.warnings);
                    for mut child in nested.related {
                        let key = xray_object_key(&child);
                        if traversal_seen.insert(key) {
                            if response.related.len() >= 200 {
                                truncated = true;
                                break;
                            }
                            child.parent = Some(xray_object_key(&parent));
                            child.depth = next_depth;
                            next_frontier.push(child.clone());
                            response.related.push(child);
                        }
                    }
                }
                Err(_) => response.warnings.push(format!(
                    "Could not expand {}/{} at depth {}; check Kubernetes RBAC access.",
                    parent.kind, parent.name, next_depth
                )),
            }
            if truncated {
                break;
            }
        }
        frontier = next_frontier;
        current_depth = next_depth;
    }
    if truncated {
        response.warnings.push(
            "XRay results reached the 200-object limit; deeper relationships are truncated.".into(),
        );
    }
    response.warnings.sort();
    response.warnings.dedup();

    Ok(Json(response))
}

#[derive(Deserialize)]
pub(super) struct PodLogQuery {
    container: Option<String>,
    all_containers: Option<bool>,
    previous: Option<bool>,
    timestamps: Option<bool>,
    tail_lines: Option<u32>,
}

#[derive(Serialize)]
pub(super) struct PodLogView {
    logs: String,
}

pub(super) async fn pod_logs(
    State(state): State<ConsoleState>,
    Path((cluster, namespace, name)): Path<(String, String, String)>,
    Query(query): Query<PodLogQuery>,
) -> Result<Json<PodLogView>, ApiError> {
    let backend = backend(&state, &cluster)?;
    if query.all_containers.unwrap_or(false) {
        if query.container.is_some() {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidResource,
                "all_containers 不能与 container 同时使用。",
            ));
        }
        let resources = backend.api_resources().await.map_err(unavailable)?;
        let pods = api_resource(resources, "core", "v1", "pods")?;
        let pod = backend
            .get_resource(&pods, Some(&namespace), &name)
            .await
            .map_err(unavailable)?;
        let mut containers = BTreeSet::new();
        for key in ["containers", "initContainers", "ephemeralContainers"] {
            if let Some(specs) = pod["spec"][key].as_array() {
                containers.extend(
                    specs
                        .iter()
                        .filter_map(|container| container["name"].as_str().map(str::to_owned)),
                );
            }
        }
        if containers.is_empty() {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidResource,
                "Pod 没有可读取日志的容器。",
            ));
        }
        let mut output = String::new();
        for container in containers {
            let logs = backend
                .pod_logs(
                    &namespace,
                    &name,
                    Some(&container),
                    query.previous.unwrap_or(false),
                    query.timestamps.unwrap_or(false),
                    query.tail_lines,
                )
                .await
                .map_err(unavailable)?;
            output.push_str(&format!("--- container: {container} ---\n{logs}"));
            if !logs.is_empty() && !logs.ends_with('\n') {
                output.push('\n');
            }
        }
        return Ok(Json(PodLogView { logs: output }));
    }
    let logs = backend
        .pod_logs(
            &namespace,
            &name,
            query.container.as_deref(),
            query.previous.unwrap_or(false),
            query.timestamps.unwrap_or(false),
            query.tail_lines,
        )
        .await
        .map_err(unavailable)?;
    Ok(Json(PodLogView { logs }))
}

#[derive(Deserialize)]
pub(super) struct RemoteCommandQuery {
    container: Option<String>,
    command: Option<String>,
    #[serde(default)]
    stdin: bool,
    #[serde(default)]
    tty: bool,
}

fn parse_remote_command(value: Option<&str>) -> Result<Vec<String>, ApiError> {
    value
        .map(serde_json::from_str::<Vec<String>>)
        .transpose()
        .map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                ApiErrorCode::InvalidResource,
                "command 必须是 JSON 字符串数组。",
            )
        })
        .map(Option::unwrap_or_default)
}

pub(super) async fn remote_command(
    State(state): State<ConsoleState>,
    identity: Option<axum::Extension<Identity>>,
    Path((cluster, namespace, pod, mode)): Path<(String, String, String, String)>,
    Query(query): Query<RemoteCommandQuery>,
    websocket: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    ensure_admin(identity.as_ref().map(|axum::Extension(user)| user))?;
    let backend = backend(&state, &cluster)?;
    ensure_writable(backend.is_read_only())?;
    let kind = match mode.as_str() {
        "exec" => RemoteCommandKind::Exec,
        "attach" => RemoteCommandKind::Attach,
        _ => {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                ApiErrorCode::ResourceNotFound,
                "远程命令模式只支持 exec 或 attach。",
            ));
        }
    };
    let command = parse_remote_command(query.command.as_deref())?;
    if command.len() > 64 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "容器命令参数超过上限。",
        ));
    }
    let session = backend
        .open_remote_command(RemoteCommandRequest {
            kind,
            namespace,
            pod,
            container: query.container,
            command,
            stdin: query.stdin,
            tty: query.tty,
        })
        .await
        .map_err(unavailable)?;
    let response = websocket
        .max_message_size(1024 * 1024)
        .max_frame_size(1024 * 1024)
        .on_upgrade(move |socket| proxy_remote_command(socket, session));
    Ok(response.into_response())
}

async fn proxy_remote_command(
    socket: WebSocket,
    session: platform_application::kubernetes_console::KubernetesSession,
) {
    let (mut client_sink, mut client_stream) = socket.split();
    let to_cluster = session.to_cluster;
    let mut from_cluster = session.from_cluster;
    let client_to_cluster = async {
        while let Some(message) = client_stream.next().await {
            match message {
                Ok(Message::Binary(frame)) => {
                    if to_cluster.send(frame).await.is_err() {
                        break;
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(Message::Ping(_)) => {}
                Ok(Message::Text(_)) | Ok(Message::Pong(_)) => {}
            }
        }
    };
    let cluster_to_client = async {
        while let Some(frame) = from_cluster.recv().await {
            match frame {
                Ok(frame) => {
                    if client_sink.send(Message::Binary(frame)).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    };
    tokio::select! {
        _ = client_to_cluster => {},
        _ = cluster_to_client => {},
    }
    let _ = client_sink.send(Message::Close(None)).await;
}

pub(super) async fn port_forward(
    State(state): State<ConsoleState>,
    identity: Option<axum::Extension<Identity>>,
    Path((cluster, kind, namespace, target, port)): Path<(String, String, String, String, u16)>,
    websocket: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    ensure_admin(identity.as_ref().map(|axum::Extension(user)| user))?;
    let backend = backend(&state, &cluster)?;
    ensure_writable(backend.is_read_only())?;
    if port == 0 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "远端端口必须介于 1 到 65535。",
        ));
    }
    let target_kind = port_forward_target_kind(&kind)?;
    let stream = backend
        .open_port_forward(PortForwardRequest {
            namespace,
            target_kind,
            target,
            port,
        })
        .await
        .map_err(unavailable)?;
    Ok(websocket
        .max_message_size(1024 * 1024)
        .max_frame_size(1024 * 1024)
        .on_upgrade(move |socket| proxy_port_forward(socket, stream))
        .into_response())
}

fn port_forward_target_kind(kind: &str) -> Result<PortForwardTargetKind, ApiError> {
    match kind {
        "pods" => Ok(PortForwardTargetKind::Pod),
        "services" => Ok(PortForwardTargetKind::Service),
        "deployments" => Ok(PortForwardTargetKind::Deployment),
        "statefulsets" => Ok(PortForwardTargetKind::StatefulSet),
        "daemonsets" => Ok(PortForwardTargetKind::DaemonSet),
        "replicasets" => Ok(PortForwardTargetKind::ReplicaSet),
        _ => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            ApiErrorCode::ResourceNotFound,
            "端口转发仅支持 Pod、Service、Deployment、StatefulSet、DaemonSet 和 ReplicaSet。",
        )),
    }
}

async fn proxy_port_forward(
    socket: WebSocket,
    stream: platform_application::kubernetes_console::KubernetesPortStream,
) {
    let (mut client_sink, mut client_stream) = socket.split();
    let (mut pod_reader, mut pod_writer) = tokio::io::split(stream);
    let client_to_pod = async {
        while let Some(message) = client_stream.next().await {
            match message {
                Ok(Message::Binary(frame)) => {
                    if pod_writer.write_all(&frame).await.is_err() {
                        break;
                    }
                }
                Ok(Message::Close(_)) | Err(_) | Ok(Message::Text(_)) => break,
                Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
            }
        }
    };
    let pod_to_client = async {
        let mut buffer = vec![0; 16 * 1024];
        loop {
            let read = match pod_reader.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            if client_sink
                .send(Message::Binary(buffer[..read].to_vec().into()))
                .await
                .is_err()
            {
                break;
            }
        }
        let _ = client_sink.send(Message::Close(None)).await;
    };
    tokio::select! {
        _ = client_to_pod => {},
        _ = pod_to_client => {},
    }
}

#[derive(Deserialize)]
pub(super) struct PortForwardHttpQuery {
    path: Option<String>,
}

fn forward_request_header(name: &axum::http::HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "authorization"
            | "connection"
            | "cookie"
            | "host"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn forward_response_header(name: &axum::http::HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "set-cookie"
            | "set-cookie2"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

pub(super) async fn port_forward_http(
    State(state): State<ConsoleState>,
    identity: Option<axum::Extension<Identity>>,
    Path((cluster, kind, namespace, target, port)): Path<(String, String, String, String, u16)>,
    Query(query): Query<PortForwardHttpQuery>,
    request: Request,
) -> Result<Response, ApiError> {
    ensure_admin(identity.as_ref().map(|axum::Extension(user)| user))?;
    let backend = backend(&state, &cluster)?;
    ensure_writable(backend.is_read_only())?;
    let target_kind = port_forward_target_kind(&kind)?;
    let path = query.path.unwrap_or_else(|| "/".to_owned());
    if port == 0
        || path.len() > 4096
        || !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\r')
        || path.contains('\n')
        || request.headers().contains_key(axum::http::header::UPGRADE)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "HTTP 预览需要有效端口和以 / 开头的请求路径，且不支持协议升级。",
        ));
    }
    let stream = backend
        .open_port_forward(PortForwardRequest {
            namespace,
            target_kind,
            target,
            port,
        })
        .await
        .map_err(unavailable)?;
    let (mut client, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| unavailable(BackendUnavailable))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let (parts, body) = request.into_parts();
    let uri = path.parse::<axum::http::Uri>().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidResource,
            "HTTP 预览路径无效。",
        )
    })?;
    let mut upstream = hyper::Request::builder()
        .method(parts.method)
        .uri(uri)
        .body(body)
        .map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                ApiErrorCode::InvalidResource,
                "HTTP 预览请求无效。",
            )
        })?;
    for (name, value) in &parts.headers {
        if forward_request_header(name) {
            upstream.headers_mut().append(name.clone(), value.clone());
        }
    }
    upstream.headers_mut().insert(
        axum::http::header::HOST,
        HeaderValue::from_static("kubernetes-port-forward"),
    );
    upstream.headers_mut().insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("close"),
    );
    let response = client
        .send_request(upstream)
        .await
        .map_err(|_| unavailable(BackendUnavailable))?;
    let (parts, body) = response.into_parts();
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = parts.status;
    *response.version_mut() = parts.version;
    for (name, value) in &parts.headers {
        if forward_response_header(name) {
            response.headers_mut().append(name.clone(), value.clone());
        }
    }
    Ok(response)
}

#[derive(Deserialize)]
pub(super) struct ApplyInput {
    namespace: Option<String>,
    manifest_yaml: String,
}

pub(super) async fn apply_resource(
    State(state): State<ConsoleState>,
    identity: Option<axum::Extension<Identity>>,
    Path((cluster, group, version, resource)): Path<(String, String, String, String)>,
    Json(input): Json<ApplyInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_admin(identity.as_ref().map(|axum::Extension(user)| user))?;
    let backend = backend(&state, &cluster)?;
    ensure_writable(backend.is_read_only())?;
    let resource = api_resource(
        backend.api_resources().await.map_err(unavailable)?,
        &group,
        &version,
        &resource,
    )?;
    let value = backend
        .apply_resource(&resource, input.namespace.as_deref(), &input.manifest_yaml)
        .await
        .map_err(unavailable)?;
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct DeleteQuery {
    namespace: Option<String>,
    uid: String,
}

pub(super) async fn delete_resource(
    State(state): State<ConsoleState>,
    identity: Option<axum::Extension<Identity>>,
    Path((cluster, group, version, resource, name)): Path<(String, String, String, String, String)>,
    Query(query): Query<DeleteQuery>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(identity.as_ref().map(|axum::Extension(user)| user))?;
    let backend = backend(&state, &cluster)?;
    ensure_writable(backend.is_read_only())?;
    let resource = api_resource(
        backend.api_resources().await.map_err(unavailable)?,
        &group,
        &version,
        &resource,
    )?;
    backend
        .delete_resource(&resource, query.namespace.as_deref(), &name, &query.uid)
        .await
        .map_err(unavailable)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct NodeSchedulingInput {
    unschedulable: bool,
}

pub(super) async fn set_node_scheduling(
    State(state): State<ConsoleState>,
    identity: Option<axum::Extension<Identity>>,
    Path((cluster, name)): Path<(String, String)>,
    Json(input): Json<NodeSchedulingInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_admin(identity.as_ref().map(|axum::Extension(user)| user))?;
    let backend = backend(&state, &cluster)?;
    ensure_writable(backend.is_read_only())?;
    let node = api_resource(
        backend.api_resources().await.map_err(unavailable)?,
        "core",
        "v1",
        "nodes",
    )?;
    if !node.verbs.iter().any(|verb| verb == "patch") {
        return Err(unavailable(BackendUnavailable));
    }
    let value = backend
        .set_node_unschedulable(&name, input.unschedulable)
        .await
        .map_err(unavailable)?;
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct DrainNodeInput {
    #[serde(default)]
    force: bool,
    #[serde(default)]
    delete_emptydir_data: bool,
}

pub(super) async fn drain_node(
    State(state): State<ConsoleState>,
    identity: Option<axum::Extension<Identity>>,
    Path((cluster, name)): Path<(String, String)>,
    Json(input): Json<DrainNodeInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_admin(identity.as_ref().map(|axum::Extension(user)| user))?;
    let backend = backend(&state, &cluster)?;
    ensure_writable(backend.is_read_only())?;
    let resources = backend.api_resources().await.map_err(unavailable)?;
    let node = api_resource(resources.clone(), "core", "v1", "nodes")?;
    let pods = api_resource(resources, "core", "v1", "pods")?;
    if !node.verbs.iter().any(|verb| verb == "patch")
        || !pods.verbs.iter().any(|verb| verb == "list")
    {
        return Err(unavailable(BackendUnavailable));
    }
    let report = backend
        .drain_node(&name, input.force, input.delete_emptydir_data)
        .await
        .map_err(unavailable)?;
    if report["cordoned"] == false
        && report["blocked"]
            .as_array()
            .is_some_and(|blocked| !blocked.is_empty())
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            ApiErrorCode::InvalidResource,
            format!("Drain 未开始；需处理以下 Pod: {}", report["blocked"]),
        ));
    }
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    #[test]
    fn core_group_is_an_explicit_route_name_and_groups_are_matched_exactly() {
        let resources = vec![
            ApiResource {
                api_group: String::new(),
                version: "v1".into(),
                resource: "pods".into(),
                kind: "Pod".into(),
                namespaced: true,
                short_names: vec!["po".into()],
                verbs: vec!["list".into()],
                columns: vec![],
            },
            ApiResource {
                api_group: "apps".into(),
                version: "v1".into(),
                resource: "deployments".into(),
                kind: "Deployment".into(),
                namespaced: true,
                short_names: vec!["deploy".into()],
                verbs: vec!["list".into()],
                columns: vec![],
            },
        ];
        assert!(
            api_resource(resources.clone(), "core", "v1", "pods")
                .is_ok_and(|resource| resource.kind == "Pod")
        );
        assert!(
            api_resource(resources.clone(), "apps", "v1", "deployments")
                .is_ok_and(|resource| resource.kind == "Deployment")
        );
        assert!(api_resource(resources, "batch", "v1", "deployments").is_err());
    }

    #[test]
    fn access_review_validates_kubernetes_resource_attributes_without_conflating_namespace_scope() {
        assert!(valid_access_review_input(&AccessReviewInput {
            verb: "get".into(),
            api_group: "".into(),
            resource: "pods".into(),
            subresource: Some("log".into()),
            namespace: Some("training".into()),
            name: Some("worker-0".into()),
        }));
        assert!(valid_access_review_input(&AccessReviewInput {
            verb: "list".into(),
            api_group: "apps.example.test".into(),
            resource: "deployments".into(),
            subresource: None,
            namespace: None,
            name: None,
        }));
        assert!(!valid_access_review_input(&AccessReviewInput {
            verb: "get\n".into(),
            api_group: "".into(),
            resource: "pods".into(),
            subresource: None,
            namespace: None,
            name: None,
        }));
        assert!(!valid_access_review_input(&AccessReviewInput {
            verb: "get".into(),
            api_group: "".into(),
            resource: "../../secrets".into(),
            subresource: None,
            namespace: None,
            name: None,
        }));
    }

    #[test]
    fn xray_uses_workload_selectors_and_requires_owner_uid_for_controller_children() {
        let deployment = serde_json::json!({
            "kind": "Deployment",
            "metadata": {"name": "trainer", "uid": "deployment-1"},
            "spec": {"selector": {"matchLabels": {"app": "trainer", "tier": "gpu"}}}
        });
        assert_eq!(
            selector_labels(&deployment),
            Some(vec![
                ("app".into(), "trainer".into()),
                ("tier".into(), "gpu".into())
            ])
        );
        assert_eq!(xray_target_kind("Deployment"), Some(("ReplicaSet", true)));

        let matching = serde_json::json!({"metadata": {"ownerReferences": [
            {"kind": "Deployment", "name": "trainer", "uid": "deployment-1"}
        ]}});
        let stale_owner = serde_json::json!({"metadata": {"ownerReferences": [
            {"kind": "Deployment", "name": "trainer", "uid": "old-deployment"}
        ]}});
        assert!(is_owned_by(&matching, &deployment));
        assert!(!is_owned_by(&stale_owner, &deployment));
    }

    #[test]
    fn xray_handles_service_selectors_cronjob_templates_and_node_pods() {
        let service = serde_json::json!({"kind": "Service", "spec": {"selector": {"app": "api"}}});
        let cronjob = serde_json::json!({"kind": "CronJob", "spec": {"jobTemplate": {
            "metadata": {"labels": {"batch": "nightly"}}
        }}});
        assert_eq!(
            selector_labels(&service),
            Some(vec![("app".into(), "api".into())])
        );
        assert_eq!(
            selector_labels(&cronjob),
            Some(vec![("batch".into(), "nightly".into())])
        );
        assert_eq!(xray_target_kind("Service"), Some(("Pod", false)));
        assert_eq!(xray_target_kind("CronJob"), Some(("Job", true)));
    }

    #[test]
    fn xray_builds_label_selector_from_match_expressions() {
        let workload = serde_json::json!({
            "kind": "Deployment",
            "spec": {"selector": {
                "matchLabels": {"app": "trainer"},
                "matchExpressions": [
                    {"key": "accelerator", "operator": "In", "values": ["gpu", "tpu"]},
                    {"key": "zone", "operator": "Exists"}
                ]
            }}
        });
        assert_eq!(
            selector_expression(&workload).as_deref(),
            Some("accelerator in (gpu,tpu),app=trainer,zone")
        );
    }

    #[test]
    fn used_by_matches_direct_projected_environment_image_pull_and_identity_references() {
        let pod = serde_json::json!({
            "spec": {
                "serviceAccountName": "trainer",
                "imagePullSecrets": [{"name": "registry-creds"}],
                "volumes": [
                    {"secret": {"secretName": "tls-secret"}},
                    {"configMap": {"name": "model-config"}},
                    {"persistentVolumeClaim": {"claimName": "model-cache"}},
                    {"projected": {"sources": [
                        {"secret": {"name": "projected-secret"}},
                        {"configMap": {"name": "projected-config"}}
                    ]}}
                ],
                "containers": [{
                    "env": [
                        {"name": "SECRET_VALUE", "valueFrom": {"secretKeyRef": {"name": "env-secret"}}},
                        {"name": "CONFIG_VALUE", "valueFrom": {"configMapKeyRef": {"name": "env-config"}}}
                    ],
                    "envFrom": [
                        {"secretRef": {"name": "envfrom-secret"}},
                        {"configMapRef": {"name": "envfrom-config"}}
                    ]
                }]
            }
        });
        for (kind, name) in [
            ("Secret", "registry-creds"),
            ("Secret", "tls-secret"),
            ("Secret", "projected-secret"),
            ("Secret", "env-secret"),
            ("Secret", "envfrom-secret"),
            ("ConfigMap", "model-config"),
            ("ConfigMap", "projected-config"),
            ("ConfigMap", "env-config"),
            ("ConfigMap", "envfrom-config"),
            ("PersistentVolumeClaim", "model-cache"),
            ("ServiceAccount", "trainer"),
        ] {
            assert!(pod_uses_resource(&pod, kind, name), "missed {kind}/{name}");
        }
        assert!(!pod_uses_resource(&pod, "Secret", "unused-secret"));
    }

    #[test]
    fn default_service_account_is_used_when_pod_omits_its_name() {
        let pod = serde_json::json!({"spec": {}});
        assert!(pod_uses_resource(&pod, "ServiceAccount", "default"));
        assert!(!pod_uses_resource(&pod, "ServiceAccount", "trainer"));
    }

    #[test]
    fn pulses_classify_nodes_pods_and_workload_availability() {
        let nodes = vec![
            serde_json::json!({"spec": {}, "status": {"conditions": [{"type":"Ready","status":"True"}]}}),
            serde_json::json!({"spec": {"unschedulable": true}, "status": {"conditions": [{"type":"Ready","status":"False"}]}}),
        ];
        assert_eq!(
            summarize_nodes(&nodes),
            NodePulse {
                total: 2,
                ready: 1,
                unschedulable: 1
            }
        );

        let pods = ["Running", "Pending", "Failed", "Succeeded", ""]
            .map(|phase| serde_json::json!({"status": {"phase": phase}}));
        assert_eq!(
            summarize_pods(&pods),
            PodPulse {
                total: 5,
                running: 1,
                pending: 1,
                failed: 1,
                succeeded: 1,
                unknown: 1
            }
        );

        let deployments = [
            serde_json::json!({"spec": {"replicas": 3}, "status": {"readyReplicas": 2}}),
            serde_json::json!({"spec": {"replicas": 0}, "status": {}}),
        ];
        assert_eq!(
            summarize_workloads("Deployment", &deployments),
            WorkloadPulse {
                kind: "Deployment".into(),
                total: 2,
                desired: 3,
                ready: 2,
                unavailable: 1
            }
        );
    }

    #[test]
    fn read_only_policy_rejects_direct_write_requests() {
        let response = ensure_writable(true).err().unwrap().into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(ensure_writable(false).is_ok());
    }

    #[test]
    fn http_preview_does_not_forward_platform_credentials_or_set_cookies() {
        assert!(!forward_request_header(&axum::http::header::COOKIE));
        assert!(!forward_request_header(&axum::http::header::AUTHORIZATION));
        assert!(forward_request_header(&axum::http::header::ACCEPT));
        assert!(!forward_response_header(&axum::http::header::SET_COOKIE));
        assert!(forward_response_header(&axum::http::header::CONTENT_TYPE));
    }

    #[test]
    fn port_forward_routes_accept_pods_services_and_workloads() {
        assert!(
            port_forward_target_kind("pods").is_ok_and(|kind| kind == PortForwardTargetKind::Pod)
        );
        assert!(
            port_forward_target_kind("services")
                .is_ok_and(|kind| kind == PortForwardTargetKind::Service)
        );
        for (resource, expected) in [
            ("deployments", PortForwardTargetKind::Deployment),
            ("statefulsets", PortForwardTargetKind::StatefulSet),
            ("daemonsets", PortForwardTargetKind::DaemonSet),
            ("replicasets", PortForwardTargetKind::ReplicaSet),
        ] {
            assert!(port_forward_target_kind(resource).is_ok_and(|kind| kind == expected));
        }
    }

    #[test]
    fn generic_resource_writes_require_an_administrator_identity() {
        use platform_application::identity::Identity;

        let user = Identity {
            subject: "user-1".into(),
            username: "ordinary".into(),
            admin: false,
        };
        let admin = Identity {
            admin: true,
            ..user.clone()
        };
        assert!(ensure_admin(None).is_err());
        assert!(ensure_admin(Some(&user)).is_err());
        assert!(ensure_admin(Some(&admin)).is_ok());
    }

    #[test]
    fn parses_exec_command_as_a_single_json_query_value() {
        assert!(
            parse_remote_command(Some(r#"["/bin/sh","-c","echo ready"]"#))
                .is_ok_and(|command| command == ["/bin/sh", "-c", "echo ready"])
        );
        assert!(parse_remote_command(Some(r#"["/bin/sh",1]"#)).is_err());
        assert!(parse_remote_command(Some("not-json")).is_err());
        assert!(parse_remote_command(None).is_ok_and(|command| command.is_empty()));
    }
}

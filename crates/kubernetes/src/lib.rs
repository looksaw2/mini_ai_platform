use std::{
    collections::BTreeMap,
    io::BufReader,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::{Api, Client, Config as KubeClientConfig};
use platform_application::jobs::{
    BackendUnavailable, JobBackend, JobStatus, LiveJob, ManifestError, Node, NodeAccelerator,
    WorkloadKind, WorkloadSpec,
};
use platform_application::kubernetes_console::{
    AccessReviewRequest, AccessReviewResponse, AccessRulesResponse, ApiResource,
    KubernetesConsoleBackend, KubernetesPortStream, KubernetesSession, NonResourceAccessRule,
    PortForwardRequest, PortForwardTargetKind, RemoteCommandKind, RemoteCommandRequest,
    ResourceAccessRule, ResourceColumn, ResourcePage, ResourceQuery, ResourceWatch,
};
use platform_application::metrics::GpuUsageMetric;
use platform_domain::cluster::NodeLocation;
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};
use tokio::sync::{OnceCell, mpsc};
use tokio_tungstenite::{
    Connector, connect_async_tls_with_config,
    tungstenite::{Message, client::IntoClientRequest},
};
use url::Url;
use uuid::Uuid;

pub struct KubernetesConfig {
    pub api_url: Url,
    pub namespace: String,
    pub gpu_resource: String,
    pub scheduler_name: Option<String>,
    pub job_image: String,
    pub job_command: Option<Vec<String>>,
    pub job_args: Option<Vec<String>>,
    pub job_backoff_limit: i32,
    pub gpu_workload_controller: bool,
    pub read_only: bool,
    pub node_locations: BTreeMap<String, NodeLocation>,
    pub resource_aliases: BTreeMap<String, String>,
    pub resource_columns: BTreeMap<String, Vec<ResourceColumn>>,
    pub request_timeout: Duration,
}

pub struct Kubernetes {
    config: KubernetesConfig,
    token: String,
    ca_pem: Option<String>,
    http: reqwest::Client,
    kube_config: KubeClientConfig,
    kube_client: OnceCell<Client>,
    discovery: RwLock<Option<(Instant, Vec<ApiResource>)>>,
}

impl Kubernetes {
    pub fn new(
        config: KubernetesConfig,
        token: String,
        ca_pem: Option<&str>,
    ) -> Result<Self, &'static str> {
        let api_url = &config.api_url;
        let local_test_http = cfg!(test)
            && api_url.scheme() == "http"
            && matches!(api_url.host_str(), Some("localhost" | "127.0.0.1"));
        if (api_url.scheme() != "https" && !local_test_http)
            || api_url.host().is_none()
            || api_url.path() != "/"
            || api_url.query().is_some()
            || api_url.fragment().is_some()
            || !api_url.username().is_empty()
            || api_url.password().is_some()
            || !valid_namespace(&config.namespace)
            || config
                .scheduler_name
                .as_deref()
                .is_some_and(|name| name.len() > 253 || !name.split('.').all(valid_namespace))
            || !config.gpu_resource.contains('/')
            || config.job_image.trim().is_empty()
            || config.request_timeout.is_zero()
            || config.job_backoff_limit < 0
            || !valid_resource_aliases(&config.resource_aliases)
            || !valid_resource_columns(&config.resource_columns)
        {
            return Err("invalid cluster entry in KUBE_CLUSTERS_JSON");
        }
        let mut builder = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(pem) = ca_pem {
            let roots = reqwest::Certificate::from_pem_bundle(pem.as_bytes())
                .map_err(|_| "invalid Kubernetes CA")?;
            if roots.is_empty() {
                return Err("empty Kubernetes CA");
            }
            builder = builder.tls_built_in_root_certs(false);
            for root in roots {
                builder = builder.add_root_certificate(root);
            }
        }
        let http = builder
            .build()
            .map_err(|_| "cannot initialize Kubernetes HTTP client")?;
        let kube_api_uri = api_url
            .as_str()
            .parse::<http::Uri>()
            .map_err(|_| "invalid Kubernetes API URL")?;
        let mut kube_config = KubeClientConfig::new(kube_api_uri);
        kube_config.default_namespace.clone_from(&config.namespace);
        kube_config.auth_info.token = Some(token.clone().into());
        if let Some(pem) = ca_pem {
            let certificates = rustls_pemfile::certs(&mut BufReader::new(pem.as_bytes()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "invalid Kubernetes CA")?;
            if certificates.is_empty() {
                return Err("empty Kubernetes CA");
            }
            kube_config.root_cert = Some(
                certificates
                    .into_iter()
                    .map(|certificate| certificate.as_ref().to_vec())
                    .collect(),
            );
        }
        Ok(Self {
            config,
            token,
            ca_pem: ca_pem.map(str::to_owned),
            http,
            kube_config,
            kube_client: OnceCell::new(),
            discovery: RwLock::new(None),
        })
    }

    fn resource_path(&self, kind: WorkloadKind) -> String {
        let (group, resource) = match kind {
            WorkloadKind::Job => ("batch", "jobs"),
            WorkloadKind::Deployment => ("apps", "deployments"),
        };
        format!(
            "apis/{group}/v1/namespaces/{}/{resource}",
            self.config.namespace
        )
    }

    fn gpu_workload_path(&self) -> String {
        format!(
            "apis/platform.mini-ai.io/v1alpha1/namespaces/{}/gpuworkloads",
            self.config.namespace
        )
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

    async fn current_nodes(&self) -> Result<BTreeMap<Uuid, String>, BackendUnavailable> {
        let path = format!("api/v1/namespaces/{}/pods", self.config.namespace);
        let selector = "app.kubernetes.io/managed-by=mini-ai-platform";
        let data = response_json(
            self.request(Method::GET, &path)
                .query(&[("labelSelector", selector)])
                .send()
                .await,
        )
        .await?;
        let mut nodes = BTreeMap::<Uuid, std::collections::BTreeSet<String>>::new();
        for pod in items(&data)? {
            let id = pod["metadata"]["labels"]["mini-ai-platform-task"]
                .as_str()
                .and_then(|value| value.parse::<Uuid>().ok());
            let node = pod["spec"]["nodeName"].as_str();
            if let (Some(id), Some(node)) = (id, node) {
                nodes.entry(id).or_default().insert(node.to_owned());
            }
        }
        Ok(nodes
            .into_iter()
            .map(|(id, names)| (id, names.into_iter().collect::<Vec<_>>().join(",")))
            .collect())
    }
}

fn with_nodes(
    mut jobs: BTreeMap<Uuid, LiveJob>,
    nodes: BTreeMap<Uuid, String>,
) -> BTreeMap<Uuid, LiveJob> {
    for (id, node) in nodes {
        if let Some(job) = jobs.get_mut(&id) {
            job.current_node = Some(node);
        }
    }
    jobs
}

#[async_trait]
impl JobBackend for Kubernetes {
    async fn nodes(&self) -> Result<Vec<Node>, BackendUnavailable> {
        let data = response_json(self.request(Method::GET, "api/v1/nodes").send().await).await?;
        let mut nodes = Vec::new();
        for node in items(&data)? {
            let allocatable = node["status"]["allocatable"]
                .as_object()
                .ok_or(BackendUnavailable)?;
            let count = allocatable
                .get(&self.config.gpu_resource)
                .and_then(Value::as_str)
                .map(str::parse::<u32>)
                .transpose()
                .map_err(|_| BackendUnavailable)?
                .unwrap_or(0);
            let name = node["metadata"]["name"]
                .as_str()
                .ok_or(BackendUnavailable)?;
            let labels = node["metadata"]["labels"]
                .as_object()
                .into_iter()
                .flat_map(|labels| labels.iter())
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_owned()))
                })
                .collect::<BTreeMap<_, _>>();
            let accelerators = allocatable
                .iter()
                .filter_map(|(resource_name, quantity)| {
                    if !resource_name.contains('/') {
                        return None;
                    }
                    let total = quantity.as_str()?.parse::<u32>().ok()?;
                    let model_label = match resource_name.split('/').next().unwrap_or_default() {
                        "nvidia.com" => labels.get("nvidia.com/gpu.product"),
                        "amd.com" => labels.get("amd.com/gpu.model"),
                        _ => labels.get("accelerator-model"),
                    };
                    (total > 0).then(|| NodeAccelerator {
                        resource_name: resource_name.clone(),
                        model: model_label.cloned().unwrap_or_else(|| "unspecified".into()),
                        total,
                    })
                })
                .collect::<Vec<_>>();
            if count > 0 || !accelerators.is_empty() {
                let region = labels.get("topology.kubernetes.io/region").cloned();
                let zone = labels.get("topology.kubernetes.io/zone").cloned();
                let location = self
                    .config
                    .node_locations
                    .get(name)
                    .map(|configured| NodeLocation {
                        label: configured.label.clone(),
                        region: configured.region.clone().or(region.clone()),
                        zone: configured.zone.clone().or(zone.clone()),
                        latitude_microdegrees: configured.latitude_microdegrees,
                        longitude_microdegrees: configured.longitude_microdegrees,
                    })
                    .or_else(|| {
                        let label = zone.clone().or(region.clone())?;
                        Some(NodeLocation {
                            label,
                            region,
                            zone,
                            latitude_microdegrees: None,
                            longitude_microdegrees: None,
                        })
                    });
                nodes.push(Node {
                    name: name.to_owned(),
                    total: count,
                    labels,
                    accelerators,
                    location,
                });
            }
        }
        nodes.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(nodes)
    }

    async fn gpu_usage(&self) -> Result<Vec<GpuUsageMetric>, BackendUnavailable> {
        let nodes = self.nodes().await?;
        let pods = response_json(
            self.request(
                Method::GET,
                &format!("api/v1/namespaces/{}/pods", self.config.namespace),
            )
            .query(&[(
                "labelSelector",
                "app.kubernetes.io/managed-by=mini-ai-platform",
            )])
            .send()
            .await,
        )
        .await?;
        Ok(gpu_usage_from_pods(nodes, items(&pods)?))
    }

    async fn job(
        &self,
        id: Uuid,
        kind: WorkloadKind,
    ) -> Result<Option<LiveJob>, BackendUnavailable> {
        if self.config.gpu_workload_controller {
            let response = self
                .request(
                    Method::GET,
                    &format!("{}/{}", self.gpu_workload_path(), resource_name(id)),
                )
                .send()
                .await
                .map_err(|_| BackendUnavailable)?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let mut live = parse_gpu_workload(&response_json(Ok(response)).await?, id, kind)?;
            live.current_node = self
                .current_nodes()
                .await
                .ok()
                .and_then(|nodes| nodes.get(&id).cloned());
            return Ok(Some(live));
        }
        let response = self
            .request(
                Method::GET,
                &format!("{}/{}", self.resource_path(kind), resource_name(id)),
            )
            .send()
            .await
            .map_err(|_| BackendUnavailable)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let job = response_json(Ok(response)).await?;
        let mut live = parse_workload(&job, id, kind)?;
        live.current_node = self
            .current_nodes()
            .await
            .ok()
            .and_then(|nodes| nodes.get(&id).cloned());
        Ok(Some(live))
    }

    async fn create(&self, id: Uuid, spec: &WorkloadSpec) -> Result<LiveJob, BackendUnavailable> {
        if self.config.read_only {
            return Err(BackendUnavailable);
        }
        let manifest = self.workload_manifest(id, spec)?;
        if self.config.gpu_workload_controller {
            let gpu_workload = json!({
                "apiVersion": "platform.mini-ai.io/v1alpha1",
                "kind": "GpuWorkload",
                "metadata": {"name": resource_name(id), "labels": managed_labels(id)},
                "spec": {
                    "taskId": id.to_string(),
                    "targetKind": match spec.kind { WorkloadKind::Job => "Job", WorkloadKind::Deployment => "Deployment" },
                    "gpuCount": spec.gpu_count,
                    "gpuResource": self.config.gpu_resource,
                    "workloadTemplate": manifest,
                    "cancelRequested": false
                }
            });
            let response = self
                .request(Method::POST, &self.gpu_workload_path())
                .json(&gpu_workload)
                .send()
                .await
                .map_err(|_| BackendUnavailable)?;
            if response.status() == StatusCode::CONFLICT {
                return self.job(id, spec.kind).await?.ok_or(BackendUnavailable);
            }
            return parse_gpu_workload(&response_json(Ok(response)).await?, id, spec.kind);
        }
        let kind = spec.kind;
        let response = self
            .request(Method::POST, &self.resource_path(kind))
            .json(&manifest)
            .send()
            .await
            .map_err(|_| BackendUnavailable)?;
        if response.status() == StatusCode::CONFLICT {
            return self.job(id, kind).await?.ok_or(BackendUnavailable);
        }
        let data = response_json(Ok(response)).await?;
        parse_workload(&data, id, kind)
    }

    async fn jobs(&self) -> Result<BTreeMap<Uuid, LiveJob>, BackendUnavailable> {
        let mut jobs = BTreeMap::new();
        if self.config.gpu_workload_controller {
            let manifest = response_json(
                self.request(Method::GET, &self.gpu_workload_path())
                    .query(&[(
                        "labelSelector",
                        "app.kubernetes.io/managed-by=mini-ai-platform",
                    )])
                    .send()
                    .await,
            )
            .await?;
            for resource in items(&manifest)? {
                let id = resource["metadata"]["labels"]["mini-ai-platform-task"]
                    .as_str()
                    .and_then(|value| value.parse::<Uuid>().ok());
                if let Some(id) = id {
                    let kind = match resource["spec"]["targetKind"].as_str() {
                        Some("Job") => WorkloadKind::Job,
                        Some("Deployment") => WorkloadKind::Deployment,
                        _ => continue,
                    };
                    if let Ok(job) = parse_gpu_workload(resource, id, kind) {
                        jobs.insert(id, job);
                    }
                }
            }
            let nodes = self.current_nodes().await.unwrap_or_default();
            return Ok(with_nodes(jobs, nodes));
        }
        for kind in [WorkloadKind::Job, WorkloadKind::Deployment] {
            let manifest = response_json(
                self.request(Method::GET, &self.resource_path(kind))
                    .query(&[(
                        "labelSelector",
                        "app.kubernetes.io/managed-by=mini-ai-platform",
                    )])
                    .send()
                    .await,
            )
            .await?;
            for resource in items(&manifest)? {
                let id = resource["metadata"]["labels"]["mini-ai-platform-task"]
                    .as_str()
                    .and_then(|value| value.parse::<Uuid>().ok());
                if let Some(id) = id
                    && let Ok(job) = parse_workload(resource, id, kind)
                {
                    jobs.insert(id, job);
                }
            }
        }
        let nodes = self.current_nodes().await.unwrap_or_default();
        Ok(with_nodes(jobs, nodes))
    }

    async fn delete(
        &self,
        id: Uuid,
        uid: &str,
        kind: WorkloadKind,
    ) -> Result<(), BackendUnavailable> {
        if self.config.read_only {
            return Err(BackendUnavailable);
        }
        if self.config.gpu_workload_controller {
            let response = self
                .request(
                    Method::PATCH,
                    &format!("{}/{}", self.gpu_workload_path(), resource_name(id)),
                )
                .header("content-type", "application/merge-patch+json")
                .json(&json!({"spec":{"cancelRequested":true}}))
                .send()
                .await
                .map_err(|_| BackendUnavailable)?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(());
            }
            let resource = response_json(Ok(response)).await?;
            let workload = parse_gpu_workload(&resource, id, kind)?;
            return if workload.uid == uid {
                Ok(())
            } else {
                Err(BackendUnavailable)
            };
        }
        let response = self
            .request(
                Method::DELETE,
                &format!("{}/{}", self.resource_path(kind), resource_name(id)),
            )
            .json(
                &json!({"kind":"DeleteOptions","apiVersion":"v1","propagationPolicy":"Foreground",
                          "preconditions":{"uid":uid}}),
            )
            .send()
            .await
            .map_err(|_| BackendUnavailable)?;
        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            return Err(BackendUnavailable);
        }
        Ok(())
    }

    fn prepare_manifest(&self, yaml: &str) -> Result<WorkloadSpec, ManifestError> {
        parse_manifest(yaml, &self.config.gpu_resource)
    }

    fn default_gpu_resource(&self) -> Option<String> {
        Some(self.config.gpu_resource.clone())
    }

    async fn priority_class_value(&self, name: &str) -> Result<Option<i32>, BackendUnavailable> {
        if !valid_resource_name(name) {
            return Err(BackendUnavailable);
        }
        let response = self
            .request(
                Method::GET,
                &format!("apis/scheduling.k8s.io/v1/priorityclasses/{name}"),
            )
            .send()
            .await
            .map_err(|_| BackendUnavailable)?;
        let class = response_json(Ok(response)).await?;
        Ok(class["value"]
            .as_i64()
            .and_then(|value| i32::try_from(value).ok()))
    }
}

#[async_trait]
impl KubernetesConsoleBackend for Kubernetes {
    fn is_read_only(&self) -> bool {
        self.config.read_only
    }

    async fn api_resources(&self) -> Result<Vec<ApiResource>, BackendUnavailable> {
        if let Some((created, resources)) = self
            .discovery
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            && created.elapsed() < Duration::from_secs(60)
        {
            return Ok(resources.clone());
        }
        let resources = self.discover_api_resources().await?;
        *self
            .discovery
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((Instant::now(), resources.clone()));
        Ok(resources)
    }

    async fn review_access(
        &self,
        review: &AccessReviewRequest,
    ) -> Result<AccessReviewResponse, BackendUnavailable> {
        if !valid_review_value(&review.verb, 64)
            || !valid_review_value(&review.resource, 253)
            || review.api_group.len() > 253
            || (!review.api_group.is_empty() && !valid_api_group(&review.api_group))
            || review
                .subresource
                .as_deref()
                .is_some_and(|value| !valid_api_resource_name(value))
            || review
                .namespace
                .as_deref()
                .is_some_and(|value| !valid_namespace(value))
            || review
                .name
                .as_deref()
                .is_some_and(|value| !valid_object_name(value))
        {
            return Err(BackendUnavailable);
        }
        let mut attributes = json!({
            "verb": review.verb,
            "group": review.api_group,
            "resource": review.resource,
        });
        if let Some(subresource) = &review.subresource {
            attributes["subresource"] = json!(subresource);
        }
        if let Some(namespace) = &review.namespace {
            attributes["namespace"] = json!(namespace);
        }
        if let Some(name) = &review.name {
            attributes["name"] = json!(name);
        }
        let data = response_json(
            self.request(
                Method::POST,
                "apis/authorization.k8s.io/v1/selfsubjectaccessreviews",
            )
            .json(&json!({
                "apiVersion": "authorization.k8s.io/v1",
                "kind": "SelfSubjectAccessReview",
                "spec": {"resourceAttributes": attributes}
            }))
            .send()
            .await,
        )
        .await?;
        Ok(AccessReviewResponse {
            allowed: data["status"]["allowed"].as_bool().unwrap_or(false),
            denied: data["status"]["denied"].as_bool().unwrap_or(false),
            reason: data["status"]["reason"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            evaluation_error: data["status"]["evaluationError"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        })
    }

    async fn review_rules(
        &self,
        namespace: &str,
    ) -> Result<AccessRulesResponse, BackendUnavailable> {
        if !valid_namespace(namespace) {
            return Err(BackendUnavailable);
        }
        let data = response_json(
            self.request(
                Method::POST,
                "apis/authorization.k8s.io/v1/selfsubjectrulesreviews",
            )
            .json(&json!({
                "apiVersion": "authorization.k8s.io/v1",
                "kind": "SelfSubjectRulesReview",
                "spec": {"namespace": namespace}
            }))
            .send()
            .await,
        )
        .await?;
        let status = &data["status"];
        let resource_rules = status["resourceRules"]
            .as_array()
            .ok_or(BackendUnavailable)?
            .iter()
            .map(|rule| {
                Ok(ResourceAccessRule {
                    verbs: string_values_or_empty(&rule["verbs"])?
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                    api_groups: string_values_or_empty(&rule["apiGroups"])?
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                    resources: string_values_or_empty(&rule["resources"])?
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                    resource_names: string_values_or_empty(&rule["resourceNames"])?
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                })
            })
            .collect::<Result<Vec<_>, BackendUnavailable>>()?;
        let empty_rules = Vec::new();
        let non_resource_rules = status["nonResourceRules"]
            .as_array()
            .unwrap_or(&empty_rules)
            .iter()
            .map(|rule| {
                Ok(NonResourceAccessRule {
                    verbs: string_values_or_empty(&rule["verbs"])?
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                    non_resource_urls: string_values_or_empty(&rule["nonResourceURLs"])?
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                })
            })
            .collect::<Result<Vec<_>, BackendUnavailable>>()?;
        Ok(AccessRulesResponse {
            resource_rules,
            non_resource_rules,
            incomplete: status["incomplete"].as_bool().unwrap_or(false),
            evaluation_error: status["evaluationError"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        })
    }

    async fn list_resources(
        &self,
        resource: &ApiResource,
        query: &ResourceQuery,
    ) -> Result<ResourcePage, BackendUnavailable> {
        let resource = self.discovered_resource(resource).await?;
        let path = resource_path(&resource, query.namespace.as_deref(), None)?;
        let limit = query.limit.unwrap_or(200).clamp(1, 1000);
        let mut request = self.request(Method::GET, &path).query(&[("limit", limit)]);
        if let Some(value) = &query.label_selector {
            request = request.query(&[("labelSelector", value)]);
        }
        if let Some(value) = &query.field_selector {
            request = request.query(&[("fieldSelector", value)]);
        }
        if let Some(value) = &query.continue_token {
            if value.len() > 4096 {
                return Err(BackendUnavailable);
            }
            request = request.query(&[("continue", value)]);
        }
        let data = response_json(request.send().await).await?;
        Ok(ResourcePage {
            items: items(&data)?.to_vec(),
            continue_token: data["metadata"]["continue"].as_str().map(str::to_owned),
            resource_version: data["metadata"]["resourceVersion"]
                .as_str()
                .map(str::to_owned),
        })
    }

    async fn watch_resources(
        &self,
        resource: &ApiResource,
        query: &ResourceQuery,
        resource_version: Option<&str>,
    ) -> Result<ResourceWatch, BackendUnavailable> {
        let resource = self.discovered_resource(resource).await?;
        if !resource.verbs.iter().any(|verb| verb == "watch") {
            return Err(BackendUnavailable);
        }
        let path = resource_path(&resource, query.namespace.as_deref(), None)?;
        let mut request = self
            .request(Method::GET, &path)
            .query(&[("watch", "true"), ("allowWatchBookmarks", "true")]);
        if let Some(selector) = query.label_selector.as_deref() {
            request = request.query(&[("labelSelector", selector)]);
        }
        if let Some(selector) = query.field_selector.as_deref() {
            request = request.query(&[("fieldSelector", selector)]);
        }
        if let Some(resource_version) = resource_version {
            if resource_version.len() > 256 {
                return Err(BackendUnavailable);
            }
            request = request.query(&[("resourceVersion", resource_version)]);
        }
        let response = request
            .timeout(Duration::from_secs(5 * 60))
            .send()
            .await
            .map_err(|_| BackendUnavailable)?;
        if !response.status().is_success() {
            response_json(Ok(response)).await?;
            return Err(BackendUnavailable);
        }
        let stream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|_| BackendUnavailable));
        Ok(Box::pin(stream))
    }

    async fn get_resource(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<Value, BackendUnavailable> {
        let resource = self.discovered_resource(resource).await?;
        let path = resource_path(&resource, namespace, Some(name))?;
        response_json(self.request(Method::GET, &path).send().await).await
    }

    async fn pod_logs(
        &self,
        namespace: &str,
        name: &str,
        container: Option<&str>,
        previous: bool,
        timestamps: bool,
        tail_lines: Option<u32>,
    ) -> Result<String, BackendUnavailable> {
        if !valid_namespace(namespace)
            || !valid_object_name(name)
            || container.is_some_and(|value| !valid_object_name(value))
            || tail_lines.is_some_and(|value| value == 0 || value > 10_000)
        {
            return Err(BackendUnavailable);
        }
        let mut request = self
            .request(
                Method::GET,
                &format!("api/v1/namespaces/{namespace}/pods/{name}/log"),
            )
            .query(&[
                ("previous", previous.to_string()),
                ("timestamps", timestamps.to_string()),
            ]);
        if let Some(container) = container {
            request = request.query(&[("container", container)]);
        }
        if let Some(tail_lines) = tail_lines {
            request = request.query(&[("tailLines", tail_lines)]);
        }
        let response = request.send().await.map_err(|_| BackendUnavailable)?;
        if !response.status().is_success() {
            response_json(Ok(response)).await?;
            return Err(BackendUnavailable);
        }
        let bytes = response.bytes().await.map_err(|_| BackendUnavailable)?;
        if bytes.len() > 10 * 1024 * 1024 {
            return Err(BackendUnavailable);
        }
        String::from_utf8(bytes.to_vec()).map_err(|_| BackendUnavailable)
    }

    async fn open_remote_command(
        &self,
        request: RemoteCommandRequest,
    ) -> Result<KubernetesSession, BackendUnavailable> {
        let url = remote_command_url(&self.config.api_url, &request)?;
        let mut websocket_request = url
            .as_str()
            .into_client_request()
            .map_err(|_| BackendUnavailable)?;
        let authorization = format!("Bearer {}", self.token)
            .parse()
            .map_err(|_| BackendUnavailable)?;
        websocket_request.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::header::AUTHORIZATION,
            authorization,
        );
        websocket_request.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL,
            tokio_tungstenite::tungstenite::http::HeaderValue::from_static("v5.channel.k8s.io"),
        );
        let connector = websocket_tls_connector(self.ca_pem.as_deref())?;
        let (websocket, _) =
            connect_async_tls_with_config(websocket_request, None, true, connector)
                .await
                .map_err(|_| BackendUnavailable)?;
        let (mut sink, mut stream) = websocket.split();
        let (to_cluster, mut outbound) = mpsc::channel::<Bytes>(64);
        let (inbound, from_cluster) = mpsc::channel(64);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    frame = outbound.recv() => match frame {
                        Some(frame) => {
                            if sink.send(Message::Binary(frame)).await.is_err() {
                                break;
                            }
                        }
                        None => {
                            let _ = sink.send(Message::Close(None)).await;
                            break;
                        }
                    },
                    message = stream.next() => match message {
                        Some(Ok(Message::Binary(frame))) => {
                            if inbound.send(Ok(frame)).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Text(frame))) => {
                            if inbound.send(Ok(Bytes::copy_from_slice(frame.as_bytes()))).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if sink.send(Message::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Ok(_)) => {},
                        Some(Err(_)) => {
                            let _ = inbound.send(Err(BackendUnavailable)).await;
                            break;
                        }
                    }
                }
            }
        });
        Ok(KubernetesSession {
            to_cluster,
            from_cluster,
        })
    }

    async fn open_port_forward(
        &self,
        request: PortForwardRequest,
    ) -> Result<KubernetesPortStream, BackendUnavailable> {
        if !valid_namespace(&request.namespace)
            || !valid_object_name(&request.target)
            || request.port == 0
        {
            return Err(BackendUnavailable);
        }
        let (pod, port) = match request.target_kind {
            PortForwardTargetKind::Pod => (request.target, request.port),
            PortForwardTargetKind::Service => {
                let service = response_json(
                    self.request(
                        Method::GET,
                        &format!(
                            "api/v1/namespaces/{}/services/{}",
                            request.namespace, request.target
                        ),
                    )
                    .send()
                    .await,
                )
                .await?;
                let selector = service_selector(&service)?;
                let pods = response_json(
                    self.request(
                        Method::GET,
                        &format!("api/v1/namespaces/{}/pods", request.namespace),
                    )
                    .query(&[("labelSelector", selector)])
                    .send()
                    .await,
                )
                .await?;
                service_port_target(&service, &pods, request.port)?
            }
            kind => {
                let resource = workload_resource_name(kind);
                let workload = response_json(
                    self.request(
                        Method::GET,
                        &format!(
                            "apis/apps/v1/namespaces/{}/{resource}/{}",
                            request.namespace, request.target
                        ),
                    )
                    .send()
                    .await,
                )
                .await?;
                let selector = workload_selector(&workload)?;
                let pods = response_json(
                    self.request(
                        Method::GET,
                        &format!("api/v1/namespaces/{}/pods", request.namespace),
                    )
                    .query(&[("labelSelector", selector)])
                    .send()
                    .await,
                )
                .await?;
                (ready_pod_name(&pods)?, request.port)
            }
        };
        let client = self
            .kube_client
            .get_or_try_init(|| async {
                Client::try_from(self.kube_config.clone()).map_err(|_| BackendUnavailable)
            })
            .await?
            .clone();
        let pods = Api::<Pod>::namespaced(client, &request.namespace);
        let mut forwarder = pods
            .portforward(&pod, &[port])
            .await
            .map_err(|_| BackendUnavailable)?;
        let mut pod_stream = forwarder.take_stream(port).ok_or(BackendUnavailable)?;
        let (client_stream, mut platform_stream) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut platform_stream, &mut pod_stream).await;
            drop(pod_stream);
            let _ = forwarder.join().await;
        });
        Ok(client_stream)
    }

    async fn apply_resource(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        manifest_yaml: &str,
    ) -> Result<Value, BackendUnavailable> {
        if self.config.read_only || !resource.verbs.iter().any(|verb| verb == "patch") {
            return Err(BackendUnavailable);
        }
        let resource = self.discovered_resource(resource).await?;
        let (manifest, effective_namespace) =
            prepare_resource_manifest(&resource, namespace, manifest_yaml)?;
        let name = manifest["metadata"]["name"]
            .as_str()
            .ok_or(BackendUnavailable)?;
        let path = resource_path(&resource, effective_namespace.as_deref(), Some(name))?;
        let yaml = yaml_serde::to_string(&manifest).map_err(|_| BackendUnavailable)?;
        response_json(
            self.request(Method::PATCH, &path)
                .header("Content-Type", "application/apply-patch+yaml")
                .query(&[("fieldManager", "mini-ai-platform-console")])
                .body(yaml)
                .send()
                .await,
        )
        .await
    }

    async fn delete_resource(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        uid: &str,
    ) -> Result<(), BackendUnavailable> {
        if self.config.read_only
            || uid.is_empty()
            || uid.len() > 256
            || !resource.verbs.iter().any(|verb| verb == "delete")
        {
            return Err(BackendUnavailable);
        }
        let resource = self.discovered_resource(resource).await?;
        let path = resource_path(&resource, namespace, Some(name))?;
        let response = self
            .request(Method::DELETE, &path)
            .json(&json!({
                "apiVersion": "v1",
                "kind": "DeleteOptions",
                "preconditions": {"uid": uid}
            }))
            .send()
            .await
            .map_err(|_| BackendUnavailable)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        response_json(Ok(response)).await?;
        Ok(())
    }

    async fn set_node_unschedulable(
        &self,
        name: &str,
        unschedulable: bool,
    ) -> Result<Value, BackendUnavailable> {
        if self.config.read_only {
            return Err(BackendUnavailable);
        }
        let node = self
            .api_resources()
            .await?
            .into_iter()
            .find(|resource| {
                resource.api_group.is_empty()
                    && resource.version == "v1"
                    && resource.resource == "nodes"
                    && resource.kind == "Node"
            })
            .ok_or(BackendUnavailable)?;
        if !node.verbs.iter().any(|verb| verb == "patch") {
            return Err(BackendUnavailable);
        }
        let path = resource_path(&node, None, Some(name))?;
        response_json(
            self.request(Method::PATCH, &path)
                .header("Content-Type", "application/merge-patch+json")
                .json(&json!({"spec": {"unschedulable": unschedulable}}))
                .send()
                .await,
        )
        .await
    }

    async fn drain_node(
        &self,
        name: &str,
        force: bool,
        delete_emptydir_data: bool,
    ) -> Result<Value, BackendUnavailable> {
        if self.config.read_only || !valid_object_name(name) {
            return Err(BackendUnavailable);
        }
        let resources = self.api_resources().await?;
        let node = resources
            .iter()
            .find(|resource| {
                resource.api_group.is_empty()
                    && resource.version == "v1"
                    && resource.resource == "nodes"
            })
            .ok_or(BackendUnavailable)?;
        let pods = resources
            .iter()
            .find(|resource| {
                resource.api_group.is_empty()
                    && resource.version == "v1"
                    && resource.resource == "pods"
            })
            .ok_or(BackendUnavailable)?;
        if !node.verbs.iter().any(|verb| verb == "patch")
            || !pods.verbs.iter().any(|verb| verb == "list")
        {
            return Err(BackendUnavailable);
        }
        let mut pod_items = Vec::new();
        let mut continue_token = None;
        loop {
            let page = self
                .list_resources(
                    pods,
                    &ResourceQuery {
                        field_selector: Some(format!("spec.nodeName={name}")),
                        limit: Some(500),
                        continue_token,
                        ..ResourceQuery::default()
                    },
                )
                .await?;
            pod_items.extend(page.items);
            continue_token = page.continue_token;
            if continue_token.is_none() {
                break;
            }
        }
        let (evict, skipped, mut blocked) = drain_plan(&pod_items, force, delete_emptydir_data)?;
        if !blocked.is_empty() {
            return Ok(json!({
                "node": name,
                "cordoned": false,
                "evicted": [],
                "skipped": skipped,
                "blocked": blocked,
            }));
        }
        self.set_node_unschedulable(name, true).await?;
        let mut evicted = Vec::new();
        for pod in evict {
            let pod_name = pod["metadata"]["name"].as_str().ok_or(BackendUnavailable)?;
            let namespace = pod["metadata"]["namespace"]
                .as_str()
                .ok_or(BackendUnavailable)?;
            let uid = pod["metadata"]["uid"].as_str();
            if !valid_namespace(namespace) || !valid_object_name(pod_name) {
                return Err(BackendUnavailable);
            }
            let mut delete_options = serde_json::Map::new();
            if let Some(uid) = uid {
                delete_options.insert("preconditions".into(), json!({"uid":uid}));
            }
            let eviction = json!({
                "apiVersion":"policy/v1",
                "kind":"Eviction",
                "metadata":{"name":pod_name,"namespace":namespace},
                "deleteOptions":delete_options,
            });
            let response = self
                .request(
                    Method::POST,
                    &format!("api/v1/namespaces/{namespace}/pods/{pod_name}/eviction"),
                )
                .json(&eviction)
                .send()
                .await
                .map_err(|_| BackendUnavailable)?;
            let id = format!("{namespace}/{pod_name}");
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                blocked.push(json!({"pod":id,"reason":"PodDisruptionBudget"}));
                continue;
            }
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            response_json(Ok(response)).await?;
            evicted.push(id);
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut remaining = evicted.clone();
        while !remaining.is_empty() && Instant::now() < deadline {
            let mut next = Vec::new();
            for id in remaining {
                let (namespace, pod_name) = id.split_once('/').ok_or(BackendUnavailable)?;
                let response = self
                    .request(
                        Method::GET,
                        &format!("api/v1/namespaces/{namespace}/pods/{pod_name}"),
                    )
                    .send()
                    .await
                    .map_err(|_| BackendUnavailable)?;
                if response.status() != StatusCode::NOT_FOUND {
                    response_json(Ok(response)).await?;
                    next.push(id);
                }
            }
            remaining = next;
            if !remaining.is_empty() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        for id in remaining {
            blocked.push(json!({"pod":id,"reason":"TerminationTimeout"}));
        }
        Ok(json!({
            "node": name,
            "cordoned": true,
            "evicted": evicted,
            "skipped": skipped,
            "blocked": blocked,
        }))
    }
}

fn valid_review_value(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.' | b'*')
        })
}

fn service_selector(service: &Value) -> Result<String, BackendUnavailable> {
    let selector = service["spec"]["selector"]
        .as_object()
        .filter(|values| !values.is_empty())
        .ok_or(BackendUnavailable)?;
    selector
        .iter()
        .map(|(key, value)| {
            let value = value.as_str().ok_or(BackendUnavailable)?;
            if key.is_empty()
                || key
                    .chars()
                    .any(|character| matches!(character, ',' | '\n' | '\r'))
                || value
                    .chars()
                    .any(|character| matches!(character, ',' | '\n' | '\r'))
            {
                return Err(BackendUnavailable);
            }
            Ok(format!("{key}={value}"))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|labels| labels.join(","))
}

fn workload_resource_name(kind: PortForwardTargetKind) -> &'static str {
    match kind {
        PortForwardTargetKind::Deployment => "deployments",
        PortForwardTargetKind::StatefulSet => "statefulsets",
        PortForwardTargetKind::DaemonSet => "daemonsets",
        PortForwardTargetKind::ReplicaSet => "replicasets",
        PortForwardTargetKind::Pod | PortForwardTargetKind::Service => "",
    }
}

fn workload_selector(workload: &Value) -> Result<String, BackendUnavailable> {
    let selector = workload["spec"]["selector"]
        .as_object()
        .ok_or(BackendUnavailable)?;
    let mut expressions = Vec::new();
    if let Some(labels) = selector.get("matchLabels") {
        let labels = labels.as_object().ok_or(BackendUnavailable)?;
        for (key, value) in labels {
            let value = value.as_str().ok_or(BackendUnavailable)?;
            if key.is_empty() || !valid_selector_piece(key) || !valid_selector_piece(value) {
                return Err(BackendUnavailable);
            }
            expressions.push(format!("{key}={value}"));
        }
    }
    if let Some(requirements) = selector.get("matchExpressions") {
        for requirement in requirements.as_array().ok_or(BackendUnavailable)? {
            let key = requirement["key"].as_str().ok_or(BackendUnavailable)?;
            if key.is_empty() || !valid_selector_piece(key) {
                return Err(BackendUnavailable);
            }
            let values = requirement
                .get("values")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .map(|value| {
                            let value = value.as_str().ok_or(BackendUnavailable)?;
                            if !valid_selector_piece(value) {
                                return Err(BackendUnavailable);
                            }
                            Ok(value.to_owned())
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?
                .unwrap_or_default();
            let operator = requirement["operator"].as_str().ok_or(BackendUnavailable)?;
            let expression = match operator {
                "In" if !values.is_empty() => format!("{key} in ({})", values.join(",")),
                "NotIn" if !values.is_empty() => format!("{key} notin ({})", values.join(",")),
                "Exists" if values.is_empty() => key.to_owned(),
                "DoesNotExist" if values.is_empty() => format!("!{key}"),
                _ => return Err(BackendUnavailable),
            };
            expressions.push(expression);
        }
    }
    if expressions.is_empty() {
        return Err(BackendUnavailable);
    }
    Ok(expressions.join(","))
}

fn valid_selector_piece(value: &str) -> bool {
    !value
        .chars()
        .any(|character| matches!(character, ',' | '(' | ')' | '\n' | '\r'))
}

fn ready_pod_name(pods: &Value) -> Result<String, BackendUnavailable> {
    items(pods)?
        .iter()
        .find(|pod| {
            pod["status"]["phase"] == "Running"
                && pod["status"]["conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition["type"] == "Ready" && condition["status"] == "True"
                        })
                    })
        })
        .and_then(|pod| pod["metadata"]["name"].as_str())
        .filter(|name| valid_object_name(name))
        .map(str::to_owned)
        .ok_or(BackendUnavailable)
}

fn service_port_target(
    service: &Value,
    pods: &Value,
    service_port: u16,
) -> Result<(String, u16), BackendUnavailable> {
    let service_ports = service["spec"]["ports"]
        .as_array()
        .ok_or(BackendUnavailable)?;
    let entry = service_ports
        .iter()
        .find(|entry| {
            entry["port"].as_u64() == Some(u64::from(service_port))
                && entry["protocol"].as_str().unwrap_or("TCP") == "TCP"
        })
        .ok_or(BackendUnavailable)?;
    let target_port = entry.get("targetPort").unwrap_or(&Value::Null);
    let requested_target = match target_port {
        Value::Null => TargetPort::Number(service_port),
        Value::Number(number) => TargetPort::Number(
            number
                .as_u64()
                .and_then(|value| u16::try_from(value).ok())
                .filter(|value| *value > 0)
                .ok_or(BackendUnavailable)?,
        ),
        Value::String(name) if !name.is_empty() => TargetPort::Name(name),
        _ => return Err(BackendUnavailable),
    };
    let pod = items(pods)?
        .iter()
        .find(|pod| {
            pod["status"]["phase"] == "Running"
                && pod["status"]["conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition["type"] == "Ready" && condition["status"] == "True"
                        })
                    })
        })
        .ok_or(BackendUnavailable)?;
    let pod_name = pod["metadata"]["name"]
        .as_str()
        .filter(|name| valid_object_name(name))
        .ok_or(BackendUnavailable)?
        .to_owned();
    let port = match requested_target {
        TargetPort::Number(port) => port,
        TargetPort::Name(name) => pod["spec"]["containers"]
            .as_array()
            .ok_or(BackendUnavailable)?
            .iter()
            .flat_map(|container| container["ports"].as_array().into_iter().flatten())
            .find(|port| {
                port["name"] == *name && port["protocol"].as_str().unwrap_or("TCP") == "TCP"
            })
            .and_then(|port| port["containerPort"].as_u64())
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port > 0)
            .ok_or(BackendUnavailable)?,
    };
    Ok((pod_name, port))
}

enum TargetPort<'a> {
    Number(u16),
    Name(&'a str),
}

#[cfg(test)]
mod port_forward_tests {
    use super::*;

    fn ready_pod(port: Value) -> Value {
        json!({
            "metadata": {"name": "trainer-0"},
            "spec": {"containers": [{"name": "server", "ports": [port]}]},
            "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}
        })
    }

    #[test]
    fn resolves_service_number_to_ready_pod_and_numeric_target_port() {
        let service = json!({
            "spec": {
                "selector": {"app": "trainer"},
                "ports": [{"port": 80, "targetPort": 8080}]
            }
        });
        let pods = json!({"items": [ready_pod(json!({"containerPort": 8080}))]});
        assert_eq!(service_selector(&service).unwrap(), "app=trainer");
        assert_eq!(
            service_port_target(&service, &pods, 80).unwrap(),
            ("trainer-0".into(), 8080)
        );
    }

    #[test]
    fn resolves_named_service_target_port_from_pod_container_ports() {
        let service = json!({
            "spec": {
                "selector": {"app": "trainer"},
                "ports": [{"port": 80, "targetPort": "http"}]
            }
        });
        let pods = json!({"items": [ready_pod(json!({"name": "http", "containerPort": 8080}))]});
        assert_eq!(
            service_port_target(&service, &pods, 80).unwrap(),
            ("trainer-0".into(), 8080)
        );
    }

    #[test]
    fn rejects_service_without_ready_pods_or_tcp_port() {
        let service = json!({
            "spec": {"selector": {"app": "trainer"}, "ports": [{"port": 80, "protocol": "UDP", "targetPort": 8080}]}
        });
        let pods = json!({"items": [ready_pod(json!({"containerPort": 8080}))]});
        assert!(service_port_target(&service, &pods, 80).is_err());
        assert!(service_port_target(&service, &json!({"items": []}), 80).is_err());
        assert!(service_selector(&json!({"spec": {"ports": []}})).is_err());
    }

    #[test]
    fn builds_workload_pod_selectors_from_match_labels_and_expressions() {
        let workload = json!({"spec": {"selector": {
            "matchLabels": {"app": "trainer"},
            "matchExpressions": [
                {"key": "tier", "operator": "In", "values": ["api", "worker"]},
                {"key": "paused", "operator": "DoesNotExist"}
            ]
        }}});
        assert_eq!(
            workload_selector(&workload).unwrap(),
            "app=trainer,tier in (api,worker),!paused"
        );
    }

    #[test]
    fn workload_port_forward_requires_valid_selector_and_ready_pod() {
        let workload = json!({"spec": {"selector": {"matchLabels": {"app": "trainer"}}}});
        assert_eq!(
            workload_resource_name(PortForwardTargetKind::Deployment),
            "deployments"
        );
        assert_eq!(
            workload_resource_name(PortForwardTargetKind::StatefulSet),
            "statefulsets"
        );
        assert_eq!(
            workload_resource_name(PortForwardTargetKind::DaemonSet),
            "daemonsets"
        );
        assert_eq!(
            workload_resource_name(PortForwardTargetKind::ReplicaSet),
            "replicasets"
        );
        assert_eq!(workload_selector(&workload).unwrap(), "app=trainer");
        assert_eq!(
            workload_selector(&json!({"spec": {"selector": {"matchLabels": {"app": ""}}}}))
                .unwrap(),
            "app="
        );
        assert_eq!(
            ready_pod_name(&json!({"items": [ready_pod(json!({"containerPort": 8080}))]})).unwrap(),
            "trainer-0"
        );
        assert!(workload_selector(&json!({"spec": {"selector": {}}})).is_err());
        assert!(ready_pod_name(&json!({"items": []})).is_err());
        assert!(
            workload_selector(&json!({"spec": {"selector": {
                "matchExpressions": [{"key": "app", "operator": "In", "values": ["bad,value"]}]
            }}}))
            .is_err()
        );
    }
}

type DrainPlan = (Vec<Value>, Vec<Value>, Vec<Value>);

fn drain_plan(
    pods: &[Value],
    force: bool,
    delete_emptydir_data: bool,
) -> Result<DrainPlan, BackendUnavailable> {
    let mut evict = Vec::new();
    let mut skipped = Vec::new();
    let mut blocked = Vec::new();
    for pod in pods {
        let name = pod["metadata"]["name"].as_str().ok_or(BackendUnavailable)?;
        let namespace = pod["metadata"]["namespace"]
            .as_str()
            .ok_or(BackendUnavailable)?;
        let id = format!("{namespace}/{name}");
        let annotations = &pod["metadata"]["annotations"];
        let owner_references = pod["metadata"]["ownerReferences"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if annotations["kubernetes.io/config.mirror"].is_string() {
            skipped.push(json!({"pod":id,"reason":"StaticPod"}));
            continue;
        }
        if owner_references
            .iter()
            .any(|owner| owner["kind"] == "DaemonSet")
        {
            skipped.push(json!({"pod":id,"reason":"DaemonSet"}));
            continue;
        }
        if matches!(
            pod["status"]["phase"].as_str(),
            Some("Succeeded" | "Failed")
        ) {
            skipped.push(json!({"pod":id,"reason":"Terminal"}));
            continue;
        }
        let has_emptydir = pod["spec"]["volumes"]
            .as_array()
            .is_some_and(|volumes| volumes.iter().any(|volume| !volume["emptyDir"].is_null()));
        let mut reasons = Vec::new();
        if owner_references.is_empty() && !force {
            reasons.push("UnmanagedPod");
        }
        if has_emptydir && !delete_emptydir_data {
            reasons.push("EmptyDirData");
        }
        if reasons.is_empty() {
            evict.push(pod.clone());
        } else {
            blocked.push(json!({"pod":id,"reason":reasons}));
        }
    }
    Ok((evict, skipped, blocked))
}

impl Kubernetes {
    async fn discover_api_resources(&self) -> Result<Vec<ApiResource>, BackendUnavailable> {
        let core = response_json(self.request(Method::GET, "api").send().await).await?;
        let mut resources = Vec::new();
        for version in string_values(&core["versions"])? {
            let list = response_json(
                self.request(Method::GET, &format!("api/{version}"))
                    .send()
                    .await,
            )
            .await?;
            resources.extend(parse_api_resource_list("", version, &list)?);
        }

        let groups = response_json(self.request(Method::GET, "apis").send().await).await?;
        let entries = groups["groups"].as_array().ok_or(BackendUnavailable)?;
        for group in entries {
            let name = group["name"].as_str().ok_or(BackendUnavailable)?;
            let versions = group["versions"].as_array().ok_or(BackendUnavailable)?;
            for version in versions {
                let group_version = version["groupVersion"].as_str().ok_or(BackendUnavailable)?;
                let Some((api_group, api_version)) = group_version.split_once('/') else {
                    return Err(BackendUnavailable);
                };
                if api_group != name || !valid_api_version(api_version) {
                    return Err(BackendUnavailable);
                }
                let Some(list) = optional_discovery_json(
                    self.request(Method::GET, &format!("apis/{group_version}"))
                        .send()
                        .await,
                )
                .await?
                else {
                    continue;
                };
                resources.extend(parse_api_resource_list(api_group, api_version, &list)?);
            }
        }
        resources.sort_unstable_by(|left, right| {
            (&left.api_group, &left.version, &left.resource).cmp(&(
                &right.api_group,
                &right.version,
                &right.resource,
            ))
        });
        resources.dedup_by(|left, right| {
            left.api_group == right.api_group
                && left.version == right.version
                && left.resource == right.resource
        });
        apply_resource_aliases(&mut resources, &self.config.resource_aliases);
        apply_resource_columns(&mut resources, &self.config.resource_columns);
        Ok(resources)
    }
    async fn discovered_resource(
        &self,
        requested: &ApiResource,
    ) -> Result<ApiResource, BackendUnavailable> {
        self.api_resources()
            .await?
            .into_iter()
            .find(|resource| {
                resource.api_group == requested.api_group
                    && resource.version == requested.version
                    && resource.resource == requested.resource
            })
            .ok_or(BackendUnavailable)
    }

    fn workload_manifest(
        &self,
        id: Uuid,
        spec: &WorkloadSpec,
    ) -> Result<Value, BackendUnavailable> {
        let mut manifest = match &spec.manifest_yaml {
            Some(yaml) => {
                let prepared = parse_manifest(yaml, &self.config.gpu_resource)
                    .map_err(|_| BackendUnavailable)?;
                if prepared.kind != spec.kind
                    || prepared.name != spec.name
                    || prepared.gpu_count != spec.gpu_count
                {
                    return Err(BackendUnavailable);
                }
                managed_manifest(yaml, &self.config.gpu_resource, id)?
            }
            None if spec.kind == WorkloadKind::Job => self.form_job_manifest(id, spec.gpu_count),
            None => return Err(BackendUnavailable),
        };
        if let Some(scheduler) = &self.config.scheduler_name {
            manifest["spec"]["template"]["spec"]["schedulerName"] = json!(scheduler);
        }
        Ok(manifest)
    }

    fn form_job_manifest(&self, id: Uuid, gpu_count: u16) -> Value {
        let count = gpu_count.to_string();
        let resources = BTreeMap::from([(self.config.gpu_resource.as_str(), count)]);
        let mut container = json!({"name": "workload", "image": self.config.job_image,
            "resources": {"requests": resources, "limits": resources}});
        if let Some(command) = &self.config.job_command {
            container["command"] = json!(command);
        }
        if let Some(args) = &self.config.job_args {
            container["args"] = json!(args);
        }
        json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": {
                "name": resource_name(id),
                "labels": managed_labels(id)
            },
            "spec": {
                "backoffLimit": self.config.job_backoff_limit, "template": { "spec": {
                    "restartPolicy": "Never", "automountServiceAccountToken": false,
                    "containers": [container]
                } }
            }
        })
    }
}

fn remote_command_url(
    api_url: &Url,
    request: &RemoteCommandRequest,
) -> Result<Url, BackendUnavailable> {
    if !valid_namespace(&request.namespace)
        || !valid_object_name(&request.pod)
        || request
            .container
            .as_deref()
            .is_some_and(|container| !valid_object_name(container))
        || request.tty && !request.stdin
        || request.command.iter().any(|argument| argument.len() > 4096)
        || request.command.iter().map(String::len).sum::<usize>() > 16 * 1024
        || match request.kind {
            RemoteCommandKind::Exec => request.command.is_empty(),
            RemoteCommandKind::Attach => !request.command.is_empty(),
        }
    {
        return Err(BackendUnavailable);
    }
    let subresource = match request.kind {
        RemoteCommandKind::Exec => "exec",
        RemoteCommandKind::Attach => "attach",
    };
    let path = format!(
        "api/v1/namespaces/{}/pods/{}/{subresource}",
        request.namespace, request.pod
    );
    let mut url = api_url.join(&path).map_err(|_| BackendUnavailable)?;
    let websocket_scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err(BackendUnavailable),
    };
    url.set_scheme(websocket_scheme)
        .map_err(|_| BackendUnavailable)?;
    {
        let mut query = url.query_pairs_mut();
        if let Some(container) = request.container.as_deref() {
            query.append_pair("container", container);
        }
        for argument in &request.command {
            query.append_pair("command", argument);
        }
        query
            .append_pair("stdin", if request.stdin { "true" } else { "false" })
            .append_pair("stdout", "true")
            .append_pair("stderr", if request.tty { "false" } else { "true" })
            .append_pair("tty", if request.tty { "true" } else { "false" });
    }
    Ok(url)
}

fn websocket_tls_connector(ca_pem: Option<&str>) -> Result<Option<Connector>, BackendUnavailable> {
    let Some(pem) = ca_pem else {
        return Ok(None);
    };
    let certificates = rustls_pemfile::certs(&mut BufReader::new(pem.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| BackendUnavailable)?;
    if certificates.is_empty() {
        return Err(BackendUnavailable);
    }
    let mut roots = rustls::RootCertStore::empty();
    for certificate in certificates {
        roots.add(certificate).map_err(|_| BackendUnavailable)?;
    }
    #[allow(deprecated)] // rustls currently exposes ring without post-quantum algorithms.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| BackendUnavailable)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Some(Connector::Rustls(Arc::new(tls))))
}

fn valid_namespace(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_api_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_api_group(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_lowercase()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
        })
}

fn valid_api_resource_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn valid_resource_aliases(aliases: &BTreeMap<String, String>) -> bool {
    aliases.iter().all(|(alias, target)| {
        if !valid_api_resource_name(alias) {
            return false;
        }
        let parts = target.split('/').collect::<Vec<_>>();
        match parts.as_slice() {
            [version, resource] => valid_api_version(version) && valid_api_resource_name(resource),
            [group, version, resource] => {
                (*group == "core" || valid_api_group(group))
                    && valid_api_version(version)
                    && valid_api_resource_name(resource)
            }
            _ => false,
        }
    })
}

fn valid_resource_columns(columns: &BTreeMap<String, Vec<ResourceColumn>>) -> bool {
    columns.len() <= 256
        && columns.iter().all(|(gvr, definitions)| {
            let parts = gvr.split('/').collect::<Vec<_>>();
            let valid_gvr = match parts.as_slice() {
                [version, resource] => {
                    valid_api_version(version) && valid_api_resource_name(resource)
                }
                [group, version, resource] => {
                    (*group == "core" || valid_api_group(group))
                        && valid_api_version(version)
                        && valid_api_resource_name(resource)
                }
                _ => false,
            };
            if !valid_gvr || definitions.is_empty() || definitions.len() > 32 {
                return false;
            }
            let mut names = std::collections::BTreeSet::new();
            let mut visible_by_namespace = BTreeMap::<Option<String>, bool>::new();
            definitions.iter().all(|column| {
                let valid = !column.name.trim().is_empty()
                    && column.name.len() <= 64
                    && !column.name.chars().any(char::is_control)
                    && column.namespace.as_deref().is_none_or(valid_namespace)
                    && names.insert((column.namespace.clone(), column.name.to_ascii_lowercase()))
                    && valid_resource_column_path(&column.path)
                    && column.width.is_none_or(|width| (1..=128).contains(&width))
                    && column
                        .align
                        .as_deref()
                        .is_none_or(|align| matches!(align, "left" | "center" | "right"));
                if valid && !column.hidden {
                    visible_by_namespace.insert(column.namespace.clone(), true);
                } else {
                    visible_by_namespace
                        .entry(column.namespace.clone())
                        .or_insert(false);
                }
                valid
            }) && visible_by_namespace
                .values()
                .all(|has_visible| *has_visible)
        })
}

fn valid_resource_column_path(path: &str) -> bool {
    let path = path.strip_prefix('.').unwrap_or(path);
    if path.is_empty() || path.len() > 256 {
        return false;
    }
    path.split('.').all(|component| {
        if component.is_empty() {
            return false;
        }
        let field_end = component.find('[').unwrap_or(component.len());
        let field = &component[..field_end];
        if field.is_empty()
            || !field
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return false;
        }
        let mut rest = &component[field_end..];
        while !rest.is_empty() {
            if !rest.starts_with('[') {
                return false;
            }
            let Some(end) = rest.find(']') else {
                return false;
            };
            let index = &rest[1..end];
            if index.is_empty()
                || !index.bytes().all(|byte| byte.is_ascii_digit())
                || index.parse::<usize>().is_err()
            {
                return false;
            }
            rest = &rest[end + 1..];
        }
        true
    })
}

fn apply_resource_aliases(resources: &mut [ApiResource], aliases: &BTreeMap<String, String>) {
    for (alias, target) in aliases {
        let parts = target.split('/').collect::<Vec<_>>();
        let (group, version, resource) = match parts.as_slice() {
            [version, resource] => ("", *version, *resource),
            [group, version, resource] => (
                if *group == "core" { "" } else { *group },
                *version,
                *resource,
            ),
            _ => continue,
        };
        let Some(index) = resources.iter().position(|entry| {
            entry.api_group == group && entry.version == version && entry.resource == resource
        }) else {
            continue;
        };
        let collides = resources.iter().enumerate().any(|(other_index, entry)| {
            other_index != index
                && (entry.resource.eq_ignore_ascii_case(alias)
                    || entry.kind.eq_ignore_ascii_case(alias)
                    || entry
                        .short_names
                        .iter()
                        .any(|short_name| short_name.eq_ignore_ascii_case(alias)))
        });
        if !collides
            && !resources[index]
                .short_names
                .iter()
                .any(|short_name| short_name.eq_ignore_ascii_case(alias))
        {
            resources[index].short_names.push(alias.clone());
        }
    }
}

fn resource_gvr(resource: &ApiResource) -> String {
    if resource.api_group.is_empty() {
        format!("{}/{}", resource.version, resource.resource)
    } else {
        format!(
            "{}/{}/{}",
            resource.api_group, resource.version, resource.resource
        )
    }
}

fn apply_resource_columns(
    resources: &mut [ApiResource],
    configured: &BTreeMap<String, Vec<ResourceColumn>>,
) {
    for resource in resources {
        let key = resource_gvr(resource);
        if let Some(columns) = configured.get(&key) {
            resource.columns.clone_from(columns);
        } else if resource.api_group.is_empty()
            && let Some(columns) =
                configured.get(&format!("core/{}/{}", resource.version, resource.resource))
        {
            resource.columns.clone_from(columns);
        }
    }
}

fn valid_object_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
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

fn string_values(value: &Value) -> Result<Vec<&str>, BackendUnavailable> {
    value
        .as_array()
        .ok_or(BackendUnavailable)?
        .iter()
        .map(|entry| entry.as_str().ok_or(BackendUnavailable))
        .collect()
}

fn string_values_or_empty(value: &Value) -> Result<Vec<&str>, BackendUnavailable> {
    if value.is_null() {
        Ok(Vec::new())
    } else {
        string_values(value)
    }
}

fn parse_api_resource_list(
    api_group: &str,
    version: &str,
    response: &Value,
) -> Result<Vec<ApiResource>, BackendUnavailable> {
    if (!api_group.is_empty() && !valid_api_group(api_group)) || !valid_api_version(version) {
        return Err(BackendUnavailable);
    }
    let entries = response["resources"].as_array().ok_or(BackendUnavailable)?;
    let mut resources = Vec::new();
    for entry in entries {
        let name = entry["name"].as_str().ok_or(BackendUnavailable)?;
        if name.contains('/') {
            continue;
        }
        if !valid_api_resource_name(name) {
            return Err(BackendUnavailable);
        }
        let kind = entry["kind"].as_str().ok_or(BackendUnavailable)?;
        let namespaced = entry["namespaced"].as_bool().ok_or(BackendUnavailable)?;
        let strings = |key| -> Result<Vec<String>, BackendUnavailable> {
            entry[key]
                .as_array()
                .map(|values| {
                    values
                        .iter()
                        .map(|value| value.as_str().map(str::to_owned).ok_or(BackendUnavailable))
                        .collect()
                })
                .transpose()
                .map(|values| values.unwrap_or_default())
        };
        resources.push(ApiResource {
            api_group: api_group.to_owned(),
            version: version.to_owned(),
            resource: name.to_owned(),
            kind: kind.to_owned(),
            namespaced,
            short_names: strings("shortNames")?,
            verbs: strings("verbs")?,
            columns: Vec::new(),
        });
    }
    Ok(resources)
}

fn resource_path(
    resource: &ApiResource,
    namespace: Option<&str>,
    name: Option<&str>,
) -> Result<String, BackendUnavailable> {
    if (!resource.api_group.is_empty() && !valid_api_group(&resource.api_group))
        || !valid_api_version(&resource.version)
        || !valid_api_resource_name(&resource.resource)
        || namespace.is_some_and(|value| !valid_namespace(value))
        || name.is_some_and(|value| !valid_object_name(value))
        || (!resource.namespaced && namespace.is_some())
        || (resource.namespaced && name.is_some() && namespace.is_none())
    {
        return Err(BackendUnavailable);
    }
    let prefix = if resource.api_group.is_empty() {
        format!("api/{}", resource.version)
    } else {
        format!("apis/{}/{}", resource.api_group, resource.version)
    };
    let scope = match (resource.namespaced, namespace) {
        (true, Some(namespace)) => format!("namespaces/{namespace}/"),
        _ => String::new(),
    };
    let suffix = name.map(|value| format!("/{value}")).unwrap_or_default();
    Ok(format!("{prefix}/{scope}{}{suffix}", resource.resource))
}

fn prepare_resource_manifest(
    resource: &ApiResource,
    namespace: Option<&str>,
    manifest_yaml: &str,
) -> Result<(Value, Option<String>), BackendUnavailable> {
    if manifest_yaml.trim().is_empty() || manifest_yaml.len() > 1024 * 1024 {
        return Err(BackendUnavailable);
    }
    let yaml: yaml_serde::Value =
        yaml_serde::from_str(manifest_yaml).map_err(|_| BackendUnavailable)?;
    let mut manifest = serde_json::to_value(yaml).map_err(|_| BackendUnavailable)?;
    let api_version = if resource.api_group.is_empty() {
        resource.version.clone()
    } else {
        format!("{}/{}", resource.api_group, resource.version)
    };
    if manifest["apiVersion"] != api_version
        || manifest["kind"] != resource.kind
        || !manifest["metadata"].is_object()
    {
        return Err(BackendUnavailable);
    }
    let name = manifest["metadata"]["name"]
        .as_str()
        .ok_or(BackendUnavailable)?;
    if !valid_object_name(name) {
        return Err(BackendUnavailable);
    }
    let manifest_namespace = manifest["metadata"]["namespace"]
        .as_str()
        .map(str::to_owned);
    let effective_namespace = if resource.namespaced {
        if namespace.is_some_and(|selected| {
            !valid_namespace(selected)
                || manifest_namespace
                    .as_deref()
                    .is_some_and(|actual| actual != selected)
        }) {
            return Err(BackendUnavailable);
        }
        namespace
            .map(str::to_owned)
            .or(manifest_namespace)
            .ok_or(BackendUnavailable)?
    } else {
        if namespace.is_some() || manifest_namespace.is_some() {
            return Err(BackendUnavailable);
        }
        String::new()
    };
    if resource.namespaced {
        manifest["metadata"]["namespace"] = json!(effective_namespace);
        Ok((manifest, Some(effective_namespace)))
    } else {
        Ok((manifest, None))
    }
}

fn resource_name(id: Uuid) -> String {
    format!("mini-ai-{}", id.simple())
}

fn managed_labels(id: Uuid) -> Value {
    json!({"app.kubernetes.io/managed-by": "mini-ai-platform", "mini-ai-platform-task": id.to_string()})
}

fn parse_workload(
    resource: &Value,
    id: Uuid,
    kind: WorkloadKind,
) -> Result<LiveJob, BackendUnavailable> {
    let labels = &resource["metadata"]["labels"];
    if labels["app.kubernetes.io/managed-by"] != "mini-ai-platform"
        || labels["mini-ai-platform-task"] != id.to_string()
    {
        return Err(BackendUnavailable);
    }
    let uid = resource["metadata"]["uid"]
        .as_str()
        .ok_or(BackendUnavailable)?
        .to_owned();
    Ok(LiveJob {
        uid,
        generation: resource["metadata"]["generation"].as_i64().unwrap_or(0),
        status: workload_status(resource, kind),
        deleting: !resource["metadata"]["deletionTimestamp"].is_null(),
        current_node: None,
    })
}

fn parse_gpu_workload(
    resource: &Value,
    id: Uuid,
    kind: WorkloadKind,
) -> Result<LiveJob, BackendUnavailable> {
    let labels = &resource["metadata"]["labels"];
    let expected_kind = match kind {
        WorkloadKind::Job => "Job",
        WorkloadKind::Deployment => "Deployment",
    };
    if labels["app.kubernetes.io/managed-by"] != "mini-ai-platform"
        || labels["mini-ai-platform-task"] != id.to_string()
        || resource["spec"]["taskId"] != id.to_string()
        || resource["spec"]["targetKind"] != expected_kind
    {
        return Err(BackendUnavailable);
    }
    let uid = resource["metadata"]["uid"]
        .as_str()
        .ok_or(BackendUnavailable)?
        .to_owned();
    let conditions = resource["status"]["conditions"].as_array();
    let observed_phase = conditions
        .and_then(|conditions| {
            conditions
                .iter()
                .find(|condition| condition["status"] == "True" && condition["type"] != "Accepted")
        })
        .and_then(|condition| condition["type"].as_str());
    let status = observed_phase
        .map(|condition| match condition {
            "Scheduled" => JobStatus::Queued,
            "Running" => JobStatus::Running,
            "Succeeded" => JobStatus::Completed,
            "Failed" => JobStatus::Failed,
            "Canceling" => JobStatus::Canceling,
            "Canceled" => JobStatus::Canceled,
            "Unknown" => JobStatus::Unknown,
            _ => JobStatus::Queued,
        })
        .unwrap_or_else(|| {
            if conditions.is_some_and(|conditions| {
                conditions.iter().any(|condition| {
                    condition["type"] == "Accepted" && condition["status"] == "True"
                })
            }) {
                JobStatus::Queued
            } else {
                JobStatus::Unconfirmed
            }
        });
    Ok(LiveJob {
        uid,
        generation: resource["metadata"]["generation"]
            .as_i64()
            .unwrap_or_default(),
        status,
        deleting: !resource["metadata"]["deletionTimestamp"].is_null(),
        current_node: None,
    })
}

fn parse_manifest(yaml: &str, gpu_resource: &str) -> Result<WorkloadSpec, ManifestError> {
    if yaml.trim().is_empty() || yaml.len() > 128 * 1024 || !gpu_resource.contains('/') {
        return Err(ManifestError);
    }
    let yaml_value: yaml_serde::Value = yaml_serde::from_str(yaml).map_err(|_| ManifestError)?;
    let manifest = serde_json::to_value(yaml_value).map_err(|_| ManifestError)?;
    let kind = match (manifest["apiVersion"].as_str(), manifest["kind"].as_str()) {
        (Some("batch/v1"), Some("Job")) => WorkloadKind::Job,
        (Some("apps/v1"), Some("Deployment")) => WorkloadKind::Deployment,
        _ => return Err(ManifestError),
    };
    if !manifest.is_object() || !manifest["status"].is_null() {
        return Err(ManifestError);
    }
    let metadata = &manifest["metadata"];
    let name = metadata["name"].as_str().ok_or(ManifestError)?;
    if !metadata.is_object()
        || !valid_resource_name(name)
        || !metadata["namespace"].is_null()
        || !object_or_null(&metadata["labels"])
    {
        return Err(ManifestError);
    }
    let spec = &manifest["spec"];
    let pod_spec = &spec["template"]["spec"];
    let template_metadata = &spec["template"]["metadata"];
    if !spec.is_object()
        || !pod_spec.is_object()
        || !object_or_null(template_metadata)
        || !object_or_null(&template_metadata["labels"])
        || !safe_pod_spec(pod_spec)
    {
        return Err(ManifestError);
    }
    if kind == WorkloadKind::Deployment
        && (!object_or_null(&spec["selector"])
            || !object_or_null(&spec["selector"]["matchLabels"])
            || (!spec["selector"]["matchExpressions"].is_null()
                && !spec["selector"]["matchExpressions"].is_array()))
    {
        return Err(ManifestError);
    }
    let containers = pod_spec["containers"].as_array().ok_or(ManifestError)?;
    if containers.is_empty() {
        return Err(ManifestError);
    }
    if pod_spec["initContainers"]
        .as_array()
        .is_some_and(|items| !items.is_empty())
    {
        return Err(ManifestError);
    }
    let mut gpu_per_pod = 0u64;
    for container in containers {
        if container["image"].as_str().is_none_or(str::is_empty)
            || container["name"].as_str().is_none_or(str::is_empty)
            || !safe_container(container)
        {
            return Err(ManifestError);
        }
        if !safe_secret_references(container) {
            return Err(ManifestError);
        }
        let requests = container["resources"]["requests"][gpu_resource]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                container["resources"]["requests"][gpu_resource]
                    .as_u64()
                    .map(|n| n.to_string())
            });
        let limits = container["resources"]["limits"][gpu_resource]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                container["resources"]["limits"][gpu_resource]
                    .as_u64()
                    .map(|n| n.to_string())
            });
        if requests.is_some() && limits.is_some() && requests != limits {
            return Err(ManifestError);
        }
        let count = requests
            .or(limits)
            .ok_or(ManifestError)?
            .parse::<u64>()
            .map_err(|_| ManifestError)?;
        if count == 0 {
            return Err(ManifestError);
        }
        gpu_per_pod = gpu_per_pod.checked_add(count).ok_or(ManifestError)?;
    }
    let replicas_key = match kind {
        WorkloadKind::Job => "parallelism",
        WorkloadKind::Deployment => "replicas",
    };
    let replicas = match spec.get(replicas_key) {
        None => 1,
        Some(value) => value.as_u64().ok_or(ManifestError)?,
    };
    if replicas == 0 {
        return Err(ManifestError);
    }
    let gpu_count = gpu_per_pod
        .checked_mul(replicas)
        .filter(|count| *count <= i16::MAX as u64)
        .ok_or(ManifestError)? as u16;
    let model = [
        "nvidia.com/gpu.product",
        "amd.com/gpu.model",
        "accelerator-model",
    ]
    .iter()
    .find_map(|key| pod_spec["nodeSelector"][*key].as_str().map(str::to_owned));
    Ok(WorkloadSpec {
        name: name.to_owned(),
        gpu_count,
        kind,
        manifest_yaml: Some(yaml.to_owned()),
        resource_name: Some(gpu_resource.to_owned()),
        model,
        priority: 0,
        priority_class_name: pod_spec["priorityClassName"].as_str().map(str::to_owned),
    })
}

fn valid_resource_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
        })
}

fn object_or_null(value: &Value) -> bool {
    value.is_null() || value.is_object()
}

fn safe_pod_spec(spec: &Value) -> bool {
    !["hostNetwork", "hostPID", "hostIPC"]
        .iter()
        .any(|key| spec[key] == true)
        && spec["nodeName"].is_null()
        && spec["hostUsers"] != true
        && spec["serviceAccountName"].is_null()
        && spec["automountServiceAccountToken"] != true
        && spec["imagePullSecrets"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && !spec["volumes"].as_array().is_some_and(|volumes| {
            volumes.iter().any(|volume| {
                !volume["hostPath"].is_null()
                    || !volume["secret"].is_null()
                    || volume["projected"]["sources"]
                        .as_array()
                        .is_some_and(|sources| {
                            sources.iter().any(|source| {
                                !source["serviceAccountToken"].is_null()
                                    || !source["secret"].is_null()
                            })
                        })
            })
        })
}

fn safe_container(container: &Value) -> bool {
    let security = &container["securityContext"];
    security["privileged"] != true
        && security["allowPrivilegeEscalation"] != true
        && security["capabilities"]["add"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && security["windowsOptions"]["hostProcess"] != true
        && !container["ports"].as_array().is_some_and(|ports| {
            ports
                .iter()
                .any(|port| port["hostPort"].as_u64().is_some_and(|n| n > 0))
        })
}

fn safe_secret_references(container: &Value) -> bool {
    !container["envFrom"]
        .as_array()
        .is_some_and(|entries| entries.iter().any(|entry| !entry["secretRef"].is_null()))
        && !container["env"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| !entry["valueFrom"]["secretKeyRef"].is_null())
        })
}

fn managed_manifest(yaml: &str, gpu_resource: &str, id: Uuid) -> Result<Value, BackendUnavailable> {
    let prepared = parse_manifest(yaml, gpu_resource).map_err(|_| BackendUnavailable)?;
    let yaml_value: yaml_serde::Value =
        yaml_serde::from_str(yaml).map_err(|_| BackendUnavailable)?;
    let mut manifest = serde_json::to_value(yaml_value).map_err(|_| BackendUnavailable)?;
    manifest["metadata"]["name"] = json!(resource_name(id));
    manifest["metadata"]["labels"]["app.kubernetes.io/managed-by"] = json!("mini-ai-platform");
    manifest["metadata"]["labels"]["mini-ai-platform-task"] = json!(id.to_string());
    let template = &mut manifest["spec"]["template"];
    template["metadata"]["labels"]["app.kubernetes.io/managed-by"] = json!("mini-ai-platform");
    template["metadata"]["labels"]["mini-ai-platform-task"] = json!(id.to_string());
    template["spec"]["automountServiceAccountToken"] = json!(false);
    if prepared.kind == WorkloadKind::Deployment {
        manifest["spec"]["selector"]["matchLabels"]["app.kubernetes.io/managed-by"] =
            json!("mini-ai-platform");
        manifest["spec"]["selector"]["matchLabels"]["mini-ai-platform-task"] =
            json!(id.to_string());
    } else {
        template["spec"]["restartPolicy"] = json!("Never");
    }
    Ok(manifest)
}

fn gpu_usage_from_pods(nodes: Vec<Node>, pods: &[Value]) -> Vec<GpuUsageMetric> {
    let mut node_accelerators = BTreeMap::<String, Vec<NodeAccelerator>>::new();
    let mut usage = BTreeMap::<(String, String), GpuUsageMetric>::new();
    for node in nodes {
        for accelerator in &node.accelerators {
            let key = (accelerator.resource_name.clone(), accelerator.model.clone());
            let metric = usage.entry(key).or_insert_with(|| GpuUsageMetric {
                resource_name: accelerator.resource_name.clone(),
                model: accelerator.model.clone(),
                capacity: 0,
                allocated: 0,
            });
            metric.capacity = metric.capacity.saturating_add(u64::from(accelerator.total));
        }
        node_accelerators.insert(node.name, node.accelerators);
    }

    for pod in pods {
        if !matches!(pod["status"]["phase"].as_str(), Some("Pending" | "Running")) {
            continue;
        }
        let Some(node_name) = pod["spec"]["nodeName"].as_str() else {
            continue;
        };
        let Some(accelerators) = node_accelerators.get(node_name) else {
            continue;
        };
        for (resource, count) in pod_gpu_requests(pod) {
            let matching = accelerators
                .iter()
                .filter(|accelerator| accelerator.resource_name == resource)
                .collect::<Vec<_>>();
            let model = if matching.len() == 1 {
                matching[0].model.as_str()
            } else {
                "unspecified"
            };
            let key = (resource.clone(), model.to_owned());
            let metric = usage.entry(key).or_insert_with(|| GpuUsageMetric {
                resource_name: resource,
                model: model.to_owned(),
                capacity: 0,
                allocated: 0,
            });
            metric.allocated = metric.allocated.saturating_add(u64::from(count));
        }
    }
    usage.into_values().collect()
}

fn pod_gpu_requests(pod: &Value) -> BTreeMap<String, u32> {
    let spec = &pod["spec"];
    let regular = container_gpu_requests(spec["containers"].as_array().map(Vec::as_slice));
    let mut init = BTreeMap::<String, u32>::new();
    if let Some(containers) = spec["initContainers"].as_array() {
        for container in containers {
            for (resource, count) in container_gpu_requests(Some(std::slice::from_ref(container))) {
                init.entry(resource)
                    .and_modify(|current| *current = (*current).max(count))
                    .or_insert(count);
            }
        }
    }
    let mut result = regular;
    for (resource, count) in init {
        result
            .entry(resource)
            .and_modify(|current| *current = (*current).max(count))
            .or_insert(count);
    }
    if let Some(overhead) = spec["overhead"].as_object() {
        for (resource, quantity) in overhead {
            if resource.contains('/')
                && let Some(count) = gpu_quantity(quantity)
            {
                result
                    .entry(resource.clone())
                    .and_modify(|current| *current = current.saturating_add(count))
                    .or_insert(count);
            }
        }
    }
    result
}

fn container_gpu_requests(containers: Option<&[Value]>) -> BTreeMap<String, u32> {
    let mut result = BTreeMap::<String, u32>::new();
    for container in containers.into_iter().flatten() {
        let resources = &container["resources"];
        let mut container_requests = BTreeMap::<String, u32>::new();
        for section in [&resources["requests"], &resources["limits"]] {
            let Some(values) = section.as_object() else {
                continue;
            };
            for (resource, quantity) in values {
                if resource.contains('/')
                    && let Some(count) = gpu_quantity(quantity)
                {
                    container_requests
                        .entry(resource.clone())
                        .and_modify(|current| *current = (*current).max(count))
                        .or_insert(count);
                }
            }
        }
        for (resource, count) in container_requests {
            result
                .entry(resource)
                .and_modify(|current| *current = current.saturating_add(count))
                .or_insert(count);
        }
    }
    result
}

fn gpu_quantity(value: &Value) -> Option<u32> {
    value
        .as_str()
        .and_then(|value| value.parse().ok())
        .or_else(|| value.as_u64().and_then(|value| value.try_into().ok()))
}

#[cfg(test)]
mod gpu_usage_metrics_tests {
    use super::*;

    #[test]
    fn gpu_metrics_join_configured_model_capacity_with_scheduled_platform_pods() {
        let nodes = vec![
            Node {
                name: "node-a".into(),
                total: 4,
                labels: BTreeMap::new(),
                accelerators: vec![NodeAccelerator {
                    resource_name: "nvidia.com/gpu".into(),
                    model: "A100".into(),
                    total: 4,
                }],
                location: None,
            },
            Node {
                name: "node-b".into(),
                total: 2,
                labels: BTreeMap::new(),
                accelerators: vec![NodeAccelerator {
                    resource_name: "nvidia.com/gpu".into(),
                    model: "H100".into(),
                    total: 2,
                }],
                location: None,
            },
        ];
        let pods = vec![
            json!({
                "metadata": {},
                "status": {"phase":"Running"},
                "spec": {
                    "nodeName":"node-a",
                    "containers":[
                        {"resources":{"requests":{"nvidia.com/gpu":"2"},"limits":{"nvidia.com/gpu":"2"}}},
                        {"resources":{"requests":{"nvidia.com/gpu":"1"}}}
                    ],
                    "initContainers":[{"resources":{"requests":{"nvidia.com/gpu":"4"}}}]
                }
            }),
            json!({
                "metadata": {},
                "status": {"phase":"Pending"},
                "spec": {"nodeName":"node-b", "containers":[{"resources":{"requests":{"nvidia.com/gpu":"1"}}}]}
            }),
            json!({
                "metadata": {},
                "status": {"phase":"Succeeded"},
                "spec": {"nodeName":"node-a", "containers":[{"resources":{"requests":{"nvidia.com/gpu":"1"}}}]}
            }),
            json!({
                "metadata": {},
                "status": {"phase":"Pending"},
                "spec": {"nodeName":"", "containers":[{"resources":{"requests":{"nvidia.com/gpu":"1"}}}]}
            }),
        ];
        let usage = gpu_usage_from_pods(nodes, &pods);
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[0].model, "A100");
        assert_eq!((usage[0].capacity, usage[0].allocated), (4, 4));
        assert_eq!(usage[1].model, "H100");
        assert_eq!((usage[1].capacity, usage[1].allocated), (2, 1));
    }
}

fn items(value: &Value) -> Result<&[Value], BackendUnavailable> {
    value["items"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(BackendUnavailable)
}

async fn response_json(response: reqwest::Result<Response>) -> Result<Value, BackendUnavailable> {
    let response = response.map_err(|error| {
        eprintln!("Kubernetes API connection failed: {error}");
        BackendUnavailable
    })?;
    if !response.status().is_success() {
        let status = response.status();
        let summary = response
            .json::<Value>()
            .await
            .ok()
            .map(|body| {
                let reason = body["reason"].as_str().unwrap_or("Unknown");
                let message = body["message"].as_str().unwrap_or("no status message");
                format!("{reason}: {message}")
            })
            .unwrap_or_else(|| "no Kubernetes Status response".to_owned());
        eprintln!("Kubernetes API returned HTTP {status}: {summary}");
        return Err(BackendUnavailable);
    }
    response.json().await.map_err(|error| {
        eprintln!("Kubernetes API returned invalid JSON: {error}");
        BackendUnavailable
    })
}

async fn optional_discovery_json(
    response: reqwest::Result<Response>,
) -> Result<Option<Value>, BackendUnavailable> {
    let response = response.map_err(|error| {
        eprintln!("Kubernetes API discovery connection failed: {error}");
        BackendUnavailable
    })?;
    if matches!(
        response.status(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ) {
        eprintln!(
            "Optional Kubernetes API group discovery returned HTTP {}",
            response.status()
        );
        return Ok(None);
    }
    response_json(Ok(response)).await.map(Some)
}

fn workload_status(resource: &Value, kind: WorkloadKind) -> JobStatus {
    if let Some(conditions) = resource["status"]["conditions"].as_array() {
        for condition in conditions {
            if condition["status"] == "True" {
                match condition["type"].as_str() {
                    Some("Complete") => return JobStatus::Completed,
                    Some("Failed") => return JobStatus::Failed,
                    _ => {}
                }
            }
        }
    }
    match kind {
        WorkloadKind::Job => {
            if resource["status"]["ready"].as_u64().unwrap_or_default() > 0 {
                JobStatus::Running
            } else {
                JobStatus::Queued
            }
        }
        WorkloadKind::Deployment => {
            let desired = resource["spec"]["replicas"].as_u64().unwrap_or(1);
            let available = resource["status"]["availableReplicas"]
                .as_u64()
                .unwrap_or_default();
            if available >= desired {
                JobStatus::Running
            } else {
                JobStatus::Queued
            }
        }
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use platform_application::jobs::WorkloadKind;

    #[tokio::test]
    async fn nodes_discover_allocatable_vendor_resources_and_labels_from_kubernetes() {
        use axum::{Json, Router, routing::get};
        use std::future::IntoFuture;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/api/v1/nodes",
            get(|| async {
                Json(json!({"items": [{
                    "metadata": {"name":"gpu-worker","labels": {
                        "topology.kubernetes.io/region":"us-west-2",
                        "nvidia.com/gpu.product":"NVIDIA-A100-SXM4-80GB",
                        "amd.com/gpu.model":"MI300X"
                    }},
                    "status": {"allocatable": {
                        "cpu":"64", "nvidia.com/gpu":"4", "amd.com/gpu":"2"
                    }}
                }]}))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let backend = Kubernetes::new(
            KubernetesConfig {
                api_url: format!("http://{address}/").parse().unwrap(),
                namespace: "training".into(),
                gpu_resource: "nvidia.com/gpu".into(),
                scheduler_name: None,
                job_image: "trainer:v1".into(),
                job_command: None,
                job_args: None,
                job_backoff_limit: 0,
                gpu_workload_controller: false,
                read_only: false,
                node_locations: BTreeMap::new(),
                resource_aliases: BTreeMap::new(),
                resource_columns: BTreeMap::new(),
                request_timeout: Duration::from_secs(2),
            },
            "test-token".into(),
            None,
        )
        .unwrap();
        let nodes = backend.nodes().await.unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].total, 4);
        assert_eq!(
            nodes[0]
                .labels
                .get("topology.kubernetes.io/region")
                .unwrap(),
            "us-west-2"
        );
        assert_eq!(nodes[0].accelerators.len(), 2);
        assert!(nodes[0].accelerators.iter().any(|pool| {
            pool.resource_name == "nvidia.com/gpu"
                && pool.model == "NVIDIA-A100-SXM4-80GB"
                && pool.total == 4
        }));
        assert!(nodes[0].accelerators.iter().any(|pool| {
            pool.resource_name == "amd.com/gpu" && pool.model == "MI300X" && pool.total == 2
        }));
        server.abort();
    }

    #[tokio::test]
    async fn nodes_without_the_selected_gpu_resource_are_skipped_without_panicking() {
        use axum::{Json, Router, routing::get};
        use std::future::IntoFuture;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/api/v1/nodes",
            get(|| async {
                Json(json!({"items":[{
                    "metadata":{"name":"cpu-only"},
                    "status":{"allocatable":{"cpu":"4","memory":"8Gi"}}
                }]}))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let backend = Kubernetes::new(
            KubernetesConfig {
                api_url: format!("http://{address}/").parse().unwrap(),
                namespace: "training".into(),
                gpu_resource: "nvidia.com/gpu".into(),
                scheduler_name: None,
                job_image: "trainer:v1".into(),
                job_command: None,
                job_args: None,
                job_backoff_limit: 0,
                gpu_workload_controller: false,
                read_only: false,
                node_locations: BTreeMap::new(),
                resource_aliases: BTreeMap::new(),
                resource_columns: BTreeMap::new(),
                request_timeout: Duration::from_secs(2),
            },
            "test-token".into(),
            None,
        )
        .unwrap();

        assert!(backend.nodes().await.unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn priority_class_value_is_read_from_the_configured_cluster() {
        use axum::{Json, Router, routing::get};
        use std::future::IntoFuture;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/apis/scheduling.k8s.io/v1/priorityclasses/batch-high",
            get(|| async { Json(json!({"value": 900})) }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let backend = Kubernetes::new(
            KubernetesConfig {
                api_url: format!("http://{address}/").parse().unwrap(),
                namespace: "training".into(),
                gpu_resource: "nvidia.com/gpu".into(),
                scheduler_name: None,
                job_image: "trainer:v1".into(),
                job_command: None,
                job_args: None,
                job_backoff_limit: 0,
                gpu_workload_controller: false,
                read_only: false,
                node_locations: BTreeMap::new(),
                resource_aliases: BTreeMap::new(),
                resource_columns: BTreeMap::new(),
                request_timeout: Duration::from_secs(2),
            },
            "test-token".into(),
            None,
        )
        .unwrap();

        assert_eq!(
            backend.priority_class_value("batch-high").await.unwrap(),
            Some(900)
        );
        assert!(
            backend
                .priority_class_value("not a valid name")
                .await
                .is_err()
        );
        server.abort();
    }

    #[test]
    fn cluster_scheduler_applies_to_forms_and_uploaded_workloads() {
        let config = |name: Option<&str>| KubernetesConfig {
            api_url: "https://cluster.test".parse().unwrap(),
            namespace: "training".into(),
            gpu_resource: "nvidia.com/gpu".into(),
            scheduler_name: name.map(str::to_owned),
            job_image: "trainer:v1".into(),
            job_command: None,
            job_args: None,
            job_backoff_limit: 0,
            gpu_workload_controller: false,
            read_only: false,
            node_locations: BTreeMap::new(),
            resource_aliases: BTreeMap::new(),
            resource_columns: BTreeMap::new(),
            request_timeout: Duration::from_secs(2),
        };
        for name in ["bad scheduler", "a..b", ""] {
            assert!(Kubernetes::new(config(Some(name)), "test".into(), None).is_err());
        }
        let form = WorkloadSpec {
            name: "train".into(),
            gpu_count: 1,
            kind: WorkloadKind::Job,
            manifest_yaml: None,
            resource_name: Some("nvidia.com/gpu".into()),
            model: None,
            priority: 0,
            priority_class_name: None,
        };
        let path = "/spec/template/spec/schedulerName";
        for name in [None, Some("batch.gpu-scheduler")] {
            let backend = Kubernetes::new(config(name), "test".into(), None).unwrap();
            let manifest = backend.workload_manifest(Uuid::nil(), &form).unwrap();
            assert_eq!(manifest.pointer(path).and_then(Value::as_str), name);
            for (version, kind) in [("batch/v1", "Job"), ("apps/v1", "Deployment")] {
                let yaml = json!({
                    "apiVersion":version, "kind": kind, "metadata":{"name":"test"},
                    "spec":{"template":{"spec":{"schedulerName":"submitted", "priorityClassName":"submitted-priority", "nodeSelector":{"nvidia.com/gpu.product":"A100"}, "containers":[{
                        "image":"trainer:v1", "name":"test", "resources":{"limits":{"nvidia.com/gpu":1}}
                    }]}}}
                }).to_string();
                let spec = backend.prepare_manifest(&yaml).unwrap();
                assert_eq!(spec.resource_name.as_deref(), Some("nvidia.com/gpu"));
                assert_eq!(spec.model.as_deref(), Some("A100"));
                assert_eq!(
                    spec.priority_class_name.as_deref(),
                    Some("submitted-priority")
                );
                let managed = backend.workload_manifest(Uuid::nil(), &spec).unwrap();
                assert_eq!(managed.pointer(path).unwrap(), name.unwrap_or("submitted"));
                assert_eq!(
                    managed
                        .pointer("/spec/template/spec/priorityClassName")
                        .unwrap(),
                    "submitted-priority"
                );
                assert!(managed.pointer("/spec/template/spec/nodeName").is_none());
            }
        }
    }

    #[test]
    fn invalid_replica_counts_are_not_treated_as_one() {
        let job = include_str!("../../../examples/kubernetes/gpu-job.yaml");
        for invalid in ["-1", "1.5", "false", "null"] {
            let yaml = job.replace("parallelism: 1", &format!("parallelism: {invalid}"));
            assert!(
                parse_manifest(&yaml, "nvidia.com/gpu").is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn checked_in_gpu_job_yaml_is_accepted_by_the_workload_parser() {
        let job = parse_manifest(
            include_str!("../../../examples/kubernetes/gpu-job.yaml"),
            "nvidia.com/gpu",
        )
        .unwrap();
        assert_eq!(job.kind, WorkloadKind::Job);
        assert_eq!(job.name, "gpu-training-example");
        assert_eq!(job.gpu_count, 2);
    }

    #[test]
    fn drain_preflight_skips_static_daemonset_and_terminal_pods_and_guards_data_loss() {
        let pods = vec![
            json!({"metadata":{"name":"static","namespace":"training","annotations":{"kubernetes.io/config.mirror":"hash"}}}),
            json!({"metadata":{"name":"daemon","namespace":"training","ownerReferences":[{"kind":"DaemonSet"}]}}),
            json!({"metadata":{"name":"done","namespace":"training"},"status":{"phase":"Succeeded"}}),
            json!({"metadata":{"name":"loose","namespace":"training"},"spec":{"volumes":[{"emptyDir":{}}]}}),
            json!({"metadata":{"name":"managed","namespace":"training","ownerReferences":[{"kind":"ReplicaSet"}]}}),
        ];
        let (evict, skipped, blocked) = drain_plan(&pods, false, false).unwrap();
        assert_eq!(evict.len(), 1);
        assert_eq!(evict[0]["metadata"]["name"], "managed");
        assert_eq!(skipped.len(), 3);
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0]["pod"], "training/loose");
        assert_eq!(blocked[0]["reason"][0], "UnmanagedPod");
        assert_eq!(blocked[0]["reason"][1], "EmptyDirData");

        let (evict, skipped, blocked) = drain_plan(&pods[3..4], true, true).unwrap();
        assert_eq!(evict.len(), 1);
        assert!(skipped.is_empty());
        assert!(blocked.is_empty());
    }

    #[test]
    fn accepts_gpu_jobs_and_deployments_and_counts_replicas() {
        let job = parse_manifest(
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: train\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      containers:\n        - name: train\n          image: trainer:v1\n          resources:\n            requests:\n              nvidia.com/gpu: 2\n",
            "nvidia.com/gpu",
        )
        .unwrap();
        assert_eq!(job.kind, WorkloadKind::Job);
        assert_eq!(job.name, "train");
        assert_eq!(job.gpu_count, 2);

        let deployment = parse_manifest(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: serve\nspec:\n  replicas: 3\n  selector:\n    matchLabels:\n      app: serve\n  template:\n    metadata:\n      labels:\n        app: serve\n    spec:\n      containers:\n        - name: serve\n          image: trainer:v1\n          resources:\n            limits:\n              nvidia.com/gpu: 1\n",
            "nvidia.com/gpu",
        )
        .unwrap();
        assert_eq!(deployment.kind, WorkloadKind::Deployment);
        assert_eq!(deployment.name, "serve");
        assert_eq!(deployment.gpu_count, 3);
    }

    #[test]
    fn rejects_unsupported_resources_missing_gpu_and_privileged_pods() {
        for yaml in [
            "apiVersion: v1\nkind: Service\nmetadata:\n  name: outside-scope\n",
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: cpu-only\nspec:\n  template:\n    spec:\n      containers:\n        - name: cpu\n          image: trainer:v1\n",
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: root\nspec:\n  template:\n    spec:\n      containers:\n        - name: root\n          image: trainer:v1\n          securityContext:\n            privileged: true\n          resources:\n            requests:\n              nvidia.com/gpu: 1\n",
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: host-volume\nspec:\n  template:\n    spec:\n      volumes:\n        - name: host\n          hostPath:\n            path: /\n      containers:\n        - name: workload\n          image: trainer:v1\n          resources:\n            requests:\n              nvidia.com/gpu: 1\n",
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: service-account\nspec:\n  template:\n    spec:\n      serviceAccountName: privileged\n      containers:\n        - name: workload\n          image: trainer:v1\n          resources:\n            requests:\n              nvidia.com/gpu: 1\n",
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: secret-volume\nspec:\n  template:\n    spec:\n      volumes:\n        - name: secret\n          secret:\n            secretName: shared-secret\n      containers:\n        - name: workload\n          image: trainer:v1\n          resources:\n            requests:\n              nvidia.com/gpu: 1\n",
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: projected-secret\nspec:\n  template:\n    spec:\n      volumes:\n        - name: secret\n          projected:\n            sources:\n              - secret:\n                  name: shared-secret\n      containers:\n        - name: workload\n          image: trainer:v1\n          resources:\n            requests:\n              nvidia.com/gpu: 1\n",
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: env-secret\nspec:\n  template:\n    spec:\n      containers:\n        - name: workload\n          image: trainer:v1\n          envFrom:\n            - secretRef:\n                name: shared-secret\n          resources:\n            requests:\n              nvidia.com/gpu: 1\n",
        ] {
            assert!(parse_manifest(yaml, "nvidia.com/gpu").is_err());
        }
    }

    #[test]
    fn managed_deployment_gets_a_stable_name_and_scoped_selector() {
        let yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: serve\nspec:\n  replicas: 2\n  selector:\n    matchLabels:\n      app: serve\n  template:\n    metadata:\n      labels:\n        app: serve\n    spec:\n      containers:\n        - name: serve\n          image: trainer:v1\n          resources:\n            requests:\n              nvidia.com/gpu: 1\n";
        let id = Uuid::nil();
        let manifest = managed_manifest(yaml, "nvidia.com/gpu", id).unwrap();
        assert_eq!(
            manifest["metadata"]["name"],
            "mini-ai-00000000000000000000000000000000"
        );
        assert_eq!(
            manifest["metadata"]["labels"]["mini-ai-platform-task"],
            id.to_string()
        );
        assert_eq!(
            manifest["spec"]["selector"]["matchLabels"]["mini-ai-platform-task"],
            id.to_string()
        );
        assert_eq!(
            manifest["spec"]["template"]["metadata"]["labels"]["mini-ai-platform-task"],
            id.to_string()
        );
        assert_eq!(
            manifest["spec"]["template"]["spec"]["automountServiceAccountToken"],
            false
        );
    }
}

#[cfg(test)]
mod gpu_workload_api_tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Path, State},
        routing::{get, post},
    };
    use platform_application::jobs::WorkloadKind;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    #[derive(Clone, Default)]
    struct ApiState {
        workload: Arc<Mutex<Option<Value>>>,
        created: Arc<Mutex<Vec<Value>>>,
        patches: Arc<Mutex<Vec<Value>>>,
    }

    async fn create_workload(
        State(state): State<ApiState>,
        Json(mut workload): Json<Value>,
    ) -> Json<Value> {
        workload["metadata"]["uid"] = json!("gpu-workload-uid");
        workload["metadata"]["generation"] = json!(1);
        workload["status"] = json!({"conditions":[{
            "type":"Accepted", "status":"True", "reason":"Accepted", "message":"accepted"
        }]});
        state.created.lock().unwrap().push(workload.clone());
        *state.workload.lock().unwrap() = Some(workload.clone());
        Json(workload)
    }

    async fn list_workloads(State(state): State<ApiState>) -> Json<Value> {
        Json(
            json!({"items": state.workload.lock().unwrap().clone().into_iter().collect::<Vec<_>>()}),
        )
    }

    async fn get_workload(State(state): State<ApiState>, Path(_name): Path<String>) -> Json<Value> {
        Json(
            state
                .workload
                .lock()
                .unwrap()
                .clone()
                .expect("created workload"),
        )
    }

    async fn patch_workload(
        State(state): State<ApiState>,
        Path(_name): Path<String>,
        Json(patch): Json<Value>,
    ) -> Json<Value> {
        state.patches.lock().unwrap().push(patch.clone());
        let mut workload = state.workload.lock().unwrap();
        let value = workload.as_mut().expect("created workload");
        value["spec"]["cancelRequested"] = patch["spec"]["cancelRequested"].clone();
        Json(value.clone())
    }

    async fn backend(
        state: ApiState,
        controller_enabled: bool,
    ) -> (
        Kubernetes,
        tokio::task::JoinHandle<Result<(), std::io::Error>>,
    ) {
        use std::future::IntoFuture;

        let app = Router::new()
            .route(
                "/apis/platform.mini-ai.io/v1alpha1/namespaces/training/gpuworkloads",
                post(create_workload).get(list_workloads),
            )
            .route(
                "/apis/platform.mini-ai.io/v1alpha1/namespaces/training/gpuworkloads/{name}",
                get(get_workload).patch(patch_workload),
            )
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let backend = Kubernetes::new(
            KubernetesConfig {
                api_url: format!("http://{address}/").parse().unwrap(),
                namespace: "training".into(),
                gpu_resource: "nvidia.com/gpu".into(),
                scheduler_name: None,
                job_image: "trainer:v1".into(),
                job_command: None,
                job_args: None,
                job_backoff_limit: 0,
                gpu_workload_controller: controller_enabled,
                read_only: false,
                node_locations: BTreeMap::new(),
                resource_aliases: BTreeMap::new(),
                resource_columns: BTreeMap::new(),
                request_timeout: Duration::from_secs(2),
            },
            "test-token".into(),
            None,
        )
        .unwrap();
        (backend, server)
    }

    fn job_spec() -> WorkloadSpec {
        WorkloadSpec {
            name: "gpu-training-example".into(),
            gpu_count: 2,
            kind: WorkloadKind::Job,
            manifest_yaml: Some(include_str!("../../../examples/kubernetes/gpu-job.yaml").into()),
            resource_name: Some("nvidia.com/gpu".into()),
            model: None,
            priority: 0,
            priority_class_name: None,
        }
    }

    #[tokio::test]
    async fn controller_mode_creates_a_stable_gpu_workload_with_validated_template() {
        let state = ApiState::default();
        let (backend, server) = backend(state.clone(), true).await;
        let id = Uuid::new_v4();

        let created = backend.create(id, &job_spec()).await.unwrap();

        assert_eq!(created.uid, "gpu-workload-uid");
        assert_eq!(created.status, JobStatus::Queued);
        let submitted = state.created.lock().unwrap();
        assert_eq!(submitted.len(), 1);
        assert_eq!(submitted[0]["kind"], "GpuWorkload");
        assert_eq!(submitted[0]["metadata"]["name"], resource_name(id));
        assert_eq!(
            submitted[0]["metadata"]["labels"]["mini-ai-platform-task"],
            id.to_string()
        );
        assert_eq!(submitted[0]["spec"]["taskId"], id.to_string());
        assert_eq!(submitted[0]["spec"]["targetKind"], "Job");
        assert_eq!(submitted[0]["spec"]["gpuCount"], 2);
        assert_eq!(submitted[0]["spec"]["workloadTemplate"]["kind"], "Job");
        drop(submitted);

        server.abort();
    }

    #[tokio::test]
    async fn controller_mode_reads_status_from_workload_and_lists_managed_tasks() {
        let state = ApiState::default();
        let (backend, server) = backend(state.clone(), true).await;
        let id = Uuid::new_v4();
        backend.create(id, &job_spec()).await.unwrap();
        {
            let mut stored = state.workload.lock().unwrap();
            let workload = stored.as_mut().unwrap();
            workload["status"]["conditions"] = json!([
                {"type":"Accepted", "status":"True"},
                {"type":"Running", "status":"True"}
            ]);
        }

        let live = backend.job(id, WorkloadKind::Job).await.unwrap().unwrap();
        assert_eq!(live.status, JobStatus::Running);
        let listed = backend.jobs().await.unwrap();
        assert_eq!(listed.get(&id).unwrap().status, JobStatus::Running);

        server.abort();
    }

    #[tokio::test]
    async fn controller_mode_cancel_patches_intent_and_keeps_uid_guard() {
        let state = ApiState::default();
        let (backend, server) = backend(state.clone(), true).await;
        let id = Uuid::new_v4();
        let created = backend.create(id, &job_spec()).await.unwrap();

        backend
            .delete(id, &created.uid, WorkloadKind::Job)
            .await
            .unwrap();

        assert_eq!(
            state.patches.lock().unwrap().as_slice(),
            &[json!({"spec":{"cancelRequested":true}})]
        );
        assert_eq!(
            state.workload.lock().unwrap().as_ref().unwrap()["spec"]["cancelRequested"],
            true
        );
        assert!(
            backend
                .delete(id, "replacement-uid", WorkloadKind::Job)
                .await
                .is_err()
        );

        server.abort();
    }
}

#[cfg(test)]
mod remote_command_tests {
    use super::*;
    use platform_application::kubernetes_console::{RemoteCommandKind, RemoteCommandRequest};

    #[test]
    fn builds_exec_url_with_repeated_command_arguments_and_tty_flags() {
        let api_url: Url = "https://cluster.test/".parse().unwrap();
        let request = RemoteCommandRequest {
            kind: RemoteCommandKind::Exec,
            namespace: "training".into(),
            pod: "trainer-0".into(),
            container: Some("worker".into()),
            command: vec!["sh".into(), "-c".into(), "echo ready".into()],
            stdin: true,
            tty: true,
        };
        let url = remote_command_url(&api_url, &request).unwrap();
        let pairs = url.query_pairs().collect::<Vec<_>>();
        assert_eq!(
            url.path(),
            "/api/v1/namespaces/training/pods/trainer-0/exec"
        );
        assert_eq!(pairs[0], ("container".into(), "worker".into()));
        assert_eq!(pairs[1], ("command".into(), "sh".into()));
        assert_eq!(pairs[2], ("command".into(), "-c".into()));
        assert_eq!(pairs[3], ("command".into(), "echo ready".into()));
        assert!(pairs.contains(&("stdin".into(), "true".into())));
        assert!(pairs.contains(&("stdout".into(), "true".into())));
        assert!(pairs.contains(&("stderr".into(), "false".into())));
        assert!(pairs.contains(&("tty".into(), "true".into())));
        assert_eq!(url.scheme(), "wss");
    }

    #[test]
    fn rejects_invalid_targets_and_exec_without_a_command() {
        let api_url: Url = "https://cluster.test/".parse().unwrap();
        let request = RemoteCommandRequest {
            kind: RemoteCommandKind::Exec,
            namespace: "../training".into(),
            pod: "trainer-0".into(),
            container: None,
            command: vec!["sh".into()],
            stdin: false,
            tty: false,
        };
        assert!(remote_command_url(&api_url, &request).is_err());
        let empty_command = RemoteCommandRequest {
            namespace: "training".into(),
            command: Vec::new(),
            ..request
        };
        assert!(remote_command_url(&api_url, &empty_command).is_err());
    }
}

#[cfg(test)]
mod api_discovery_tests {
    use super::*;

    async fn discovery_core() -> axum::Json<Value> {
        axum::Json(json!({"versions":["v1"]}))
    }

    async fn discovery_core_v1() -> axum::Json<Value> {
        axum::Json(json!({"resources":[
            {"name":"pods","kind":"Pod","namespaced":true,"verbs":["get","list","watch","patch","delete"],"shortNames":["po"]},
            {"name":"pods/log","kind":"Pod","namespaced":true,"verbs":["get"]},
            {"name":"namespaces","kind":"Namespace","namespaced":false,"verbs":["get","list"]}
        ]}))
    }

    async fn discovery_groups() -> axum::Json<Value> {
        axum::Json(json!({"groups":[
            {"name":"metrics.k8s.io","versions":[
                {"groupVersion":"metrics.k8s.io/v1beta1","version":"v1beta1"}
            ]},
            {"name":"widgets.example.test","versions":[
                {"groupVersion":"widgets.example.test/v1alpha1","version":"v1alpha1"}
            ]}
        ]}))
    }

    async fn discovery_custom() -> axum::Json<Value> {
        axum::Json(json!({"resources":[
            {"name":"widgets","kind":"Widget","namespaced":true,"verbs":["get","list"],"shortNames":["wd"]}
        ]}))
    }

    async fn discovery_metrics_denied() -> axum::response::Response {
        axum::response::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .header("Content-Type", "application/json")
            .body(axum::body::Body::from(
                json!({"reason":"Forbidden","message":"metrics are not granted"}).to_string(),
            ))
            .unwrap()
    }

    async fn list_pods(
        axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
    ) -> axum::response::Response {
        use axum::{body::Body, http::StatusCode};
        let value = if query.get("watch").is_some_and(|value| value == "true") {
            json!({"type":"ADDED","query":query})
        } else {
            json!({"metadata":{"continue":"","resourceVersion":"21","received":query},"items":[
                {"apiVersion":"v1","kind":"Pod","metadata":{"name":"trainer","namespace":"training"},"status":{"phase":"Running","received":query}}
            ]})
        };
        let body = if query.get("watch").is_some_and(|value| value == "true") {
            format!("{value}\n")
        } else {
            value.to_string()
        };
        axum::response::Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "application/json")
            .body(Body::from(body))
            .unwrap()
    }

    async fn get_pod() -> axum::Json<Value> {
        axum::Json(
            json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"trainer","namespace":"training","uid":"pod-uid"}}),
        )
    }

    async fn pod_logs(
        axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
    ) -> axum::response::Response {
        use axum::{body::Body, http::StatusCode};
        let body = format!(
            "container={} previous={} timestamps={} tailLines={}",
            query.get("container").map(String::as_str).unwrap_or(""),
            query.get("previous").map(String::as_str).unwrap_or(""),
            query.get("timestamps").map(String::as_str).unwrap_or(""),
            query.get("tailLines").map(String::as_str).unwrap_or(""),
        );
        axum::response::Response::builder()
            .status(StatusCode::OK)
            .body(Body::from(body))
            .unwrap()
    }

    async fn access_review(axum::Json(request): axum::Json<Value>) -> axum::Json<Value> {
        let attributes = &request["spec"]["resourceAttributes"];
        let allowed = attributes["verb"] == "get" && attributes["resource"] == "pods";
        axum::Json(json!({"status": {
            "allowed": allowed,
            "denied": false,
            "reason": format!("{} {} {} {} {}", attributes["verb"].as_str().unwrap_or(""), attributes["resource"].as_str().unwrap_or(""), attributes["subresource"].as_str().unwrap_or(""), attributes["namespace"].as_str().unwrap_or(""), attributes["name"].as_str().unwrap_or("")),
            "evaluationError": ""
        }}))
    }

    async fn rules_review(axum::Json(request): axum::Json<Value>) -> axum::Json<Value> {
        let namespace = request["spec"]["namespace"].as_str().unwrap_or("");
        axum::Json(json!({"status": {
            "resourceRules": [{"verbs":["get","list"],"apiGroups":[""],"resources":["pods"],"resourceNames":[]}],
            "nonResourceRules": [{"verbs":["get"],"nonResourceURLs":["/healthz"]}],
            "incomplete": false,
            "evaluationError": format!("reviewed {namespace}")
        }}))
    }

    fn test_config(api_url: Url) -> KubernetesConfig {
        KubernetesConfig {
            api_url,
            namespace: "training".into(),
            gpu_resource: "nvidia.com/gpu".into(),
            scheduler_name: None,
            job_image: "trainer:v1".into(),
            job_command: None,
            job_args: None,
            job_backoff_limit: 0,
            gpu_workload_controller: false,
            read_only: false,
            node_locations: BTreeMap::new(),
            resource_aliases: BTreeMap::new(),
            resource_columns: BTreeMap::new(),
            request_timeout: Duration::from_secs(2),
        }
    }

    #[test]
    fn parses_core_and_grouped_api_resources_without_subresources() {
        let core = parse_api_resource_list(
            "",
            "v1",
            &json!({"resources":[
                {"name":"pods","kind":"Pod","namespaced":true,"verbs":["get","list","watch"],"shortNames":["po"]},
                {"name":"pods/log","kind":"Pod","namespaced":true,"verbs":["get"]}
            ]}),
        )
        .unwrap();
        assert_eq!(
            core,
            vec![ApiResource {
                api_group: "".into(),
                version: "v1".into(),
                resource: "pods".into(),
                kind: "Pod".into(),
                namespaced: true,
                short_names: vec!["po".into()],
                verbs: vec!["get".into(), "list".into(), "watch".into()],
                columns: vec![],
            }]
        );

        let apps = parse_api_resource_list(
            "apps",
            "v1",
            &json!({"resources":[
                {"name":"deployments","kind":"Deployment","namespaced":true,"verbs":["get","list","patch"],"shortNames":["deploy"]}
            ]}),
        )
        .unwrap();
        assert_eq!(apps[0].api_group, "apps");
        assert_eq!(apps[0].resource, "deployments");
        assert_eq!(apps[0].short_names, ["deploy"]);

        let metrics = parse_api_resource_list(
            "metrics.k8s.io",
            "v1beta1",
            &json!({"resources":[
                {"name":"nodes","kind":"NodeMetrics","namespaced":false,"verbs":["get","list"]},
                {"name":"pods","kind":"PodMetrics","namespaced":true,"verbs":["get","list"]}
            ]}),
        )
        .unwrap();
        assert_eq!(metrics.len(), 2);
        assert!(
            metrics
                .iter()
                .all(|resource| resource.api_group == "metrics.k8s.io")
        );
    }

    #[test]
    fn validates_custom_resource_aliases_and_keeps_discovery_unambiguous() {
        let valid = BTreeMap::from([
            ("pp".to_owned(), "v1/pods".to_owned()),
            ("dep".to_owned(), "apps/v1/deployments".to_owned()),
            (
                "crb".to_owned(),
                "rbac.authorization.k8s.io/v1/clusterrolebindings".to_owned(),
            ),
        ]);
        assert!(valid_resource_aliases(&valid));
        for (alias, target) in [
            ("UPPER", "v1/pods"),
            ("ok", "pods"),
            ("ok", "apps/v1/deployments/extra"),
            ("ok", "Apps/v1/deployments"),
        ] {
            assert!(!valid_resource_aliases(&BTreeMap::from([(
                alias.to_owned(),
                target.to_owned(),
            )])));
        }

        let mut resources = vec![
            ApiResource {
                api_group: "".into(),
                version: "v1".into(),
                resource: "pods".into(),
                kind: "Pod".into(),
                namespaced: true,
                short_names: vec!["po".into()],
                verbs: vec![],
                columns: vec![],
            },
            ApiResource {
                api_group: "apps".into(),
                version: "v1".into(),
                resource: "deployments".into(),
                kind: "Deployment".into(),
                namespaced: true,
                short_names: vec!["deploy".into()],
                verbs: vec![],
                columns: vec![],
            },
        ];
        apply_resource_aliases(
            &mut resources,
            &BTreeMap::from([
                ("pp".into(), "v1/pods".into()),
                ("dp".into(), "apps/v1/deployments".into()),
                ("po".into(), "apps/v1/deployments".into()),
                ("unknown".into(), "example.test/v1/widgets".into()),
            ]),
        );
        assert_eq!(resources[0].short_names, ["po", "pp"]);
        assert_eq!(resources[1].short_names, ["deploy", "dp"]);
    }

    #[test]
    fn validates_and_applies_custom_columns_by_kubernetes_gvr() {
        let configured = BTreeMap::from([
            (
                "v1/pods".to_owned(),
                vec![
                    ResourceColumn {
                        name: "NODE".into(),
                        path: ".spec.nodeName".into(),
                        namespace: None,
                        width: None,
                        align: None,
                        hidden: false,
                        wide: false,
                        always_visible: false,
                    },
                    ResourceColumn {
                        name: "IMAGE".into(),
                        path: ".spec.containers[0].image".into(),
                        namespace: None,
                        width: None,
                        align: None,
                        hidden: false,
                        wide: false,
                        always_visible: false,
                    },
                ],
            ),
            (
                "apps/v1/deployments".to_owned(),
                vec![ResourceColumn {
                    name: "READY".into(),
                    path: ".status.readyReplicas".into(),
                    namespace: None,
                    width: None,
                    align: None,
                    hidden: false,
                    wide: false,
                    always_visible: false,
                }],
            ),
        ]);
        assert!(valid_resource_columns(&configured));
        for (gvr, columns) in [
            (
                "pods",
                vec![ResourceColumn {
                    name: "NAME".into(),
                    path: ".metadata.name".into(),
                    namespace: None,
                    width: None,
                    align: None,
                    hidden: false,
                    wide: false,
                    always_visible: false,
                }],
            ),
            (
                "v1/pods",
                vec![ResourceColumn {
                    name: "BAD".into(),
                    path: ".metadata..name".into(),
                    namespace: None,
                    width: None,
                    align: None,
                    hidden: false,
                    wide: false,
                    always_visible: false,
                }],
            ),
            (
                "v1/pods",
                vec![
                    ResourceColumn {
                        name: "DUP".into(),
                        path: ".metadata.name".into(),
                        namespace: None,
                        width: None,
                        align: None,
                        hidden: false,
                        wide: false,
                        always_visible: false,
                    },
                    ResourceColumn {
                        name: "dup".into(),
                        path: ".metadata.namespace".into(),
                        namespace: None,
                        width: None,
                        align: None,
                        hidden: false,
                        wide: false,
                        always_visible: false,
                    },
                ],
            ),
        ] {
            assert!(!valid_resource_columns(&BTreeMap::from([(
                gvr.to_owned(),
                columns,
            )])));
        }

        let mut resources = vec![
            ApiResource {
                api_group: String::new(),
                version: "v1".into(),
                resource: "pods".into(),
                kind: "Pod".into(),
                namespaced: true,
                short_names: vec![],
                verbs: vec!["list".into()],
                columns: vec![],
            },
            ApiResource {
                api_group: "apps".into(),
                version: "v1".into(),
                resource: "deployments".into(),
                kind: "Deployment".into(),
                namespaced: true,
                short_names: vec![],
                verbs: vec!["list".into()],
                columns: vec![],
            },
        ];
        apply_resource_columns(&mut resources, &configured);
        assert_eq!(resources[0].columns, configured["v1/pods"]);
        assert_eq!(resources[1].columns, configured["apps/v1/deployments"]);
    }

    #[test]
    fn custom_column_options_round_trip_through_resource_discovery() {
        let configured = serde_json::json!({
            "name": "READY",
            "path": ".status.readyReplicas",
            "width": 8,
            "align": "right",
            "hidden": true
        });
        let column: ResourceColumn = serde_json::from_value(configured.clone()).unwrap();
        assert_eq!(serde_json::to_value(column).unwrap(), configured);
    }

    #[test]
    fn custom_columns_retain_namespace_overrides_through_resource_discovery() {
        let configured = serde_json::json!({
            "name": "OWNER",
            "path": ".data.owner",
            "namespace": "training"
        });
        let column: ResourceColumn = serde_json::from_value(configured.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(column).unwrap()["namespace"],
            "training"
        );
    }

    #[test]
    fn custom_columns_retain_wide_visibility_attributes_through_discovery() {
        let column: ResourceColumn = serde_json::from_value(serde_json::json!({
            "name": "GPU",
            "path": ".metadata.labels.gpu",
            "wide": true,
            "always_visible": true
        }))
        .unwrap();
        let rendered = serde_json::to_value(column).unwrap();
        assert_eq!(rendered["wide"], true);
        assert_eq!(rendered["always_visible"], true);
    }

    #[test]
    fn validates_namespace_column_scopes_independently() {
        let column = |name: &str, namespace: Option<&str>, hidden| ResourceColumn {
            name: name.into(),
            path: ".metadata.name".into(),
            namespace: namespace.map(str::to_owned),
            width: None,
            align: None,
            hidden,
            wide: false,
            always_visible: false,
        };
        assert!(valid_resource_columns(&BTreeMap::from([(
            "v1/pods".into(),
            vec![
                column("NAME", None, false),
                column("OWNER", Some("training"), false),
                column("OWNER", Some("inference"), false),
            ],
        )])));
        assert!(!valid_resource_columns(&BTreeMap::from([(
            "v1/pods".into(),
            vec![
                column("OWNER", Some("training"), false),
                column("owner", Some("training"), false),
            ],
        )])));
        assert!(!valid_resource_columns(&BTreeMap::from([(
            "v1/pods".into(),
            vec![
                column("NAME", None, false),
                column("OWNER", Some("training"), true)
            ],
        )])));
    }

    #[test]
    fn custom_column_options_reject_invalid_width_alignment_and_all_hidden_views() {
        for column in [
            ResourceColumn {
                name: "GPU".into(),
                path: ".status.readyReplicas".into(),
                namespace: None,
                width: Some(0),
                align: None,
                hidden: false,
                wide: false,
                always_visible: false,
            },
            ResourceColumn {
                name: "GPU".into(),
                path: ".status.readyReplicas".into(),
                namespace: None,
                width: Some(129),
                align: Some("right".into()),
                hidden: false,
                wide: false,
                always_visible: false,
            },
            ResourceColumn {
                name: "GPU".into(),
                path: ".status.readyReplicas".into(),
                namespace: None,
                width: None,
                align: Some("justify".into()),
                hidden: false,
                wide: false,
                always_visible: false,
            },
            ResourceColumn {
                name: "GPU".into(),
                path: ".status.readyReplicas".into(),
                namespace: None,
                width: None,
                align: None,
                hidden: true,
                wide: false,
                always_visible: false,
            },
        ] {
            assert!(!valid_resource_columns(&BTreeMap::from([(
                "v1/pods".into(),
                vec![column]
            )])));
        }
    }

    #[test]
    fn builds_scoped_paths_and_rejects_path_segments_from_user_input() {
        let pods = ApiResource {
            api_group: "".into(),
            version: "v1".into(),
            resource: "pods".into(),
            kind: "Pod".into(),
            namespaced: true,
            short_names: vec![],
            verbs: vec![],
            columns: vec![],
        };
        let nodes = ApiResource {
            api_group: "".into(),
            version: "v1".into(),
            resource: "nodes".into(),
            kind: "Node".into(),
            namespaced: false,
            short_names: vec![],
            verbs: vec![],
            columns: vec![],
        };
        assert_eq!(
            resource_path(&pods, Some("training"), Some("worker-1")).unwrap(),
            "api/v1/namespaces/training/pods/worker-1"
        );
        assert_eq!(resource_path(&pods, None, None).unwrap(), "api/v1/pods");
        assert_eq!(
            resource_path(&nodes, None, Some("worker-1")).unwrap(),
            "api/v1/nodes/worker-1"
        );
        assert!(resource_path(&pods, Some("../default"), None).is_err());
        assert!(resource_path(&nodes, Some("training"), None).is_err());
        assert!(resource_path(&pods, Some("training"), Some("x/y")).is_err());
    }

    #[test]
    fn prepares_server_side_apply_only_for_the_selected_gvr_and_namespace() {
        let pods = ApiResource {
            api_group: "".into(),
            version: "v1".into(),
            resource: "pods".into(),
            kind: "Pod".into(),
            namespaced: true,
            short_names: vec![],
            verbs: vec!["patch".into()],
            columns: vec![],
        };
        let prepared = prepare_resource_manifest(
            &pods,
            Some("training"),
            "apiVersion: v1\nkind: Pod\nmetadata:\n  name: trainer\n",
        )
        .unwrap();
        assert_eq!(prepared.0["metadata"]["namespace"], "training");
        assert!(
            prepare_resource_manifest(
                &pods,
                Some("training"),
                "apiVersion: v1\nkind: Service\nmetadata:\n  name: trainer\n"
            )
            .is_err()
        );
        assert!(
            prepare_resource_manifest(
                &pods,
                Some("training"),
                "apiVersion: v1\nkind: Pod\nmetadata:\n  name: trainer\n  namespace: default\n"
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn discovers_crds_and_lists_a_scoped_resource_with_selectors_and_pagination() {
        use axum::{Router, routing::get};
        use std::future::IntoFuture;
        use tokio::net::TcpListener;

        let app = Router::new()
            .route("/api", get(discovery_core))
            .route("/api/v1", get(discovery_core_v1))
            .route("/apis", get(discovery_groups))
            .route(
                "/apis/metrics.k8s.io/v1beta1",
                get(discovery_metrics_denied),
            )
            .route("/apis/widgets.example.test/v1alpha1", get(discovery_custom))
            .route("/api/v1/namespaces/training/pods", get(list_pods))
            .route("/api/v1/namespaces/training/pods/trainer", get(get_pod))
            .route(
                "/api/v1/namespaces/training/pods/trainer/log",
                get(pod_logs),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let mut config = test_config(format!("http://{address}/").parse().unwrap());
        config
            .resource_aliases
            .insert("pp".into(), "v1/pods".into());
        config
            .resource_aliases
            .insert("wd".into(), "widgets.example.test/v1alpha1/widgets".into());
        let backend = Kubernetes::new(config, "test-token".into(), None).unwrap();

        let resources = backend.api_resources().await.unwrap();
        assert!(resources.iter().any(|resource| {
            resource.api_group == "widgets.example.test" && resource.resource == "widgets"
        }));
        assert!(
            !resources
                .iter()
                .any(|resource| resource.api_group == "metrics.k8s.io")
        );
        let pods = resources
            .iter()
            .find(|resource| resource.resource == "pods")
            .unwrap();
        assert!(pods.short_names.iter().any(|alias| alias == "pp"));
        let widgets = resources
            .iter()
            .find(|resource| resource.resource == "widgets")
            .unwrap();
        assert!(widgets.short_names.iter().any(|alias| alias == "wd"));
        let page = backend
            .list_resources(
                pods,
                &ResourceQuery {
                    namespace: Some("training".into()),
                    label_selector: Some("app=trainer".into()),
                    field_selector: None,
                    limit: Some(25),
                    continue_token: Some("next-page".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(page.items[0]["metadata"]["name"], "trainer");
        assert_eq!(
            page.items[0]["status"]["received"]["labelSelector"],
            "app=trainer"
        );
        assert_eq!(page.items[0]["status"]["received"]["limit"], "25");
        assert_eq!(page.items[0]["status"]["received"]["continue"], "next-page");
        assert_eq!(page.resource_version.as_deref(), Some("21"));
        assert_eq!(page.items.len(), 1);
        let mut watch = backend
            .watch_resources(
                pods,
                &ResourceQuery {
                    namespace: Some("training".into()),
                    label_selector: Some("app=trainer".into()),
                    field_selector: Some("status.phase=Running".into()),
                    ..ResourceQuery::default()
                },
                Some("21"),
            )
            .await
            .unwrap();
        let event = futures_util::StreamExt::next(&mut watch)
            .await
            .unwrap()
            .unwrap();
        let event: Value = serde_json::from_slice(&event).unwrap();
        assert_eq!(event["type"], "ADDED");
        assert_eq!(event["query"]["watch"], "true");
        assert_eq!(event["query"]["allowWatchBookmarks"], "true");
        assert_eq!(event["query"]["resourceVersion"], "21");
        assert_eq!(event["query"]["labelSelector"], "app=trainer");
        assert_eq!(event["query"]["fieldSelector"], "status.phase=Running");
        let object = backend
            .get_resource(pods, Some("training"), "trainer")
            .await
            .unwrap();
        assert_eq!(object["metadata"]["uid"], "pod-uid");
        let logs = backend
            .pod_logs("training", "trainer", Some("worker"), true, true, Some(20))
            .await
            .unwrap();
        assert_eq!(
            logs,
            "container=worker previous=true timestamps=true tailLines=20"
        );
        assert!(
            backend
                .pod_logs("../training", "trainer", None, false, false, None)
                .await
                .is_err()
        );
        server.abort();
    }

    #[tokio::test]
    async fn self_subject_access_review_preserves_resource_scope_and_returns_denial() {
        use axum::{Router, routing::post};
        use std::future::IntoFuture;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews",
            post(access_review),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let backend = Kubernetes::new(
            test_config(format!("http://{address}/").parse().unwrap()),
            "test-token".into(),
            None,
        )
        .unwrap();
        let allowed = backend
            .review_access(&AccessReviewRequest {
                verb: "get".into(),
                api_group: "".into(),
                resource: "pods".into(),
                subresource: Some("log".into()),
                namespace: Some("training".into()),
                name: Some("trainer".into()),
            })
            .await
            .unwrap();
        assert!(allowed.allowed);
        assert_eq!(
            allowed.reason.as_deref(),
            Some("get pods log training trainer")
        );

        let denied = backend
            .review_access(&AccessReviewRequest {
                verb: "delete".into(),
                api_group: "apps".into(),
                resource: "deployments".into(),
                subresource: None,
                namespace: None,
                name: None,
            })
            .await
            .unwrap();
        assert!(!denied.allowed);
        assert!(!denied.denied);
        server.abort();
    }

    #[tokio::test]
    async fn self_subject_rules_review_lists_resource_and_non_resource_rules() {
        use axum::{Router, routing::post};
        use std::future::IntoFuture;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/apis/authorization.k8s.io/v1/selfsubjectrulesreviews",
            post(rules_review),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let backend = Kubernetes::new(
            test_config(format!("http://{address}/").parse().unwrap()),
            "test-token".into(),
            None,
        )
        .unwrap();
        let rules = backend.review_rules("training").await.unwrap();
        assert_eq!(rules.resource_rules[0].resources, ["pods"]);
        assert_eq!(rules.resource_rules[0].verbs, ["get", "list"]);
        assert_eq!(rules.non_resource_rules[0].non_resource_urls, ["/healthz"]);
        assert_eq!(rules.evaluation_error.as_deref(), Some("reviewed training"));
        assert!(!rules.incomplete);
        assert!(backend.review_rules("../training").await.is_err());
        server.abort();
    }
}

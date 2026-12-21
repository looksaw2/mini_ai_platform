use std::{collections::BTreeMap, time::Duration};

use async_trait::async_trait;
use platform_application::jobs::{
    BackendUnavailable, JobBackend, JobStatus, LiveJob, ManifestError, Node, WorkloadKind,
    WorkloadSpec,
};
use platform_domain::cluster::NodeLocation;
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};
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
    pub node_locations: BTreeMap<String, NodeLocation>,
    pub request_timeout: Duration,
}

pub struct Kubernetes {
    config: KubernetesConfig,
    token: String,
    http: reqwest::Client,
}

impl Kubernetes {
    pub fn new(
        config: KubernetesConfig,
        token: String,
        ca_pem: Option<&str>,
    ) -> Result<Self, &'static str> {
        let api_url = &config.api_url;
        if api_url.scheme() != "https"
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
        Ok(Self {
            config,
            token,
            http,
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
}

#[async_trait]
impl JobBackend for Kubernetes {
    async fn nodes(&self) -> Result<Vec<Node>, BackendUnavailable> {
        let data = response_json(self.request(Method::GET, "api/v1/nodes").send().await).await?;
        let mut nodes = Vec::new();
        for node in items(&data)? {
            let count = node["status"]["allocatable"][&self.config.gpu_resource]
                .as_str()
                .map(str::parse::<u32>)
                .transpose()
                .map_err(|_| BackendUnavailable)?
                .unwrap_or(0);
            if count > 0 {
                let name = node["metadata"]["name"]
                    .as_str()
                    .ok_or(BackendUnavailable)?;
                let labels = &node["metadata"]["labels"];
                let region = labels["topology.kubernetes.io/region"]
                    .as_str()
                    .map(str::to_owned);
                let zone = labels["topology.kubernetes.io/zone"]
                    .as_str()
                    .map(str::to_owned);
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
                    location,
                });
            }
        }
        nodes.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(nodes)
    }

    async fn job(
        &self,
        id: Uuid,
        kind: WorkloadKind,
    ) -> Result<Option<LiveJob>, BackendUnavailable> {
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
        Ok(Some(parse_workload(&job, id, kind)?))
    }

    async fn create(&self, id: Uuid, spec: &WorkloadSpec) -> Result<LiveJob, BackendUnavailable> {
        let manifest = self.workload_manifest(id, spec)?;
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
        Ok(jobs)
    }

    async fn delete(
        &self,
        id: Uuid,
        uid: &str,
        kind: WorkloadKind,
    ) -> Result<(), BackendUnavailable> {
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
}

impl Kubernetes {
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

fn valid_namespace(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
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
        status: workload_status(resource, kind),
        deleting: !resource["metadata"]["deletionTimestamp"].is_null(),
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
    Ok(WorkloadSpec {
        name: name.to_owned(),
        gpu_count,
        kind,
        manifest_yaml: Some(yaml.to_owned()),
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

fn items(value: &Value) -> Result<&[Value], BackendUnavailable> {
    value["items"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(BackendUnavailable)
}

async fn response_json(response: reqwest::Result<Response>) -> Result<Value, BackendUnavailable> {
    response
        .and_then(Response::error_for_status)
        .map_err(|_| BackendUnavailable)?
        .json()
        .await
        .map_err(|_| BackendUnavailable)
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
            node_locations: BTreeMap::new(),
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
        };
        let path = "/spec/template/spec/schedulerName";
        for name in [None, Some("batch.gpu-scheduler")] {
            let backend = Kubernetes::new(config(name), "test".into(), None).unwrap();
            let manifest = backend.workload_manifest(Uuid::nil(), &form).unwrap();
            assert_eq!(manifest.pointer(path).and_then(Value::as_str), name);
            for (version, kind) in [("batch/v1", "Job"), ("apps/v1", "Deployment")] {
                let yaml = json!({
                    "apiVersion":version, "kind": kind, "metadata":{"name":"test"},
                    "spec":{"template":{"spec":{"schedulerName":"submitted", "containers":[{
                        "image":"trainer:v1", "name":"test", "resources":{"limits":{"nvidia.com/gpu":1}}
                    }]}}}
                }).to_string();
                let spec = backend.prepare_manifest(&yaml).unwrap();
                let managed = backend.workload_manifest(Uuid::nil(), &spec).unwrap();
                assert_eq!(managed.pointer(path).unwrap(), name.unwrap_or("submitted"));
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

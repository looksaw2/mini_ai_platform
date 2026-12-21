use std::{collections::BTreeMap, time::Duration};

use async_trait::async_trait;
use platform_application::jobs::{BackendUnavailable, JobBackend, JobStatus, LiveJob, Node};
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

pub struct KubernetesConfig {
    pub api_url: Url,
    pub namespace: String,
    pub gpu_resource: String,
    pub job_image: String,
    pub job_command: Option<Vec<String>>,
    pub job_args: Option<Vec<String>>,
    pub job_backoff_limit: i32,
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
                nodes.push(Node {
                    name: name.to_owned(),
                    total: count,
                });
            }
        }
        nodes.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(nodes)
    }

    async fn job(&self, id: Uuid) -> Result<Option<LiveJob>, BackendUnavailable> {
        let response = self
            .request(
                Method::GET,
                &format!("{}/{}", self.job_path(), job_name(id)),
            )
            .send()
            .await
            .map_err(|_| BackendUnavailable)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let job = response_json(Ok(response)).await?;
        Ok(Some(parse_job(&job, id)?))
    }

    async fn create(&self, id: Uuid, gpu_count: u16) -> Result<LiveJob, BackendUnavailable> {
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
        let manifest = json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": {
                "name": job_name(id),
                "labels": {"app.kubernetes.io/managed-by": "mini-ai-platform", "mini-ai-platform-task": id.to_string()}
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
            .map_err(|_| BackendUnavailable)?;
        if response.status() == StatusCode::CONFLICT {
            return self.job(id).await?.ok_or(BackendUnavailable);
        }
        let data = response_json(Ok(response)).await?;
        parse_job(&data, id)
    }

    async fn jobs(&self) -> Result<BTreeMap<Uuid, LiveJob>, BackendUnavailable> {
        let manifest = response_json(
            self.request(Method::GET, &self.job_path())
                .query(&[(
                    "labelSelector",
                    "app.kubernetes.io/managed-by=mini-ai-platform",
                )])
                .send()
                .await,
        )
        .await?;
        let mut jobs = BTreeMap::new();
        for job in items(&manifest)? {
            let id = job["metadata"]["labels"]["mini-ai-platform-task"]
                .as_str()
                .and_then(|value| value.parse::<Uuid>().ok());
            if let Some(id) = id
                && let Ok(job) = parse_job(job, id)
            {
                jobs.insert(id, job);
            }
        }
        Ok(jobs)
    }

    async fn delete(&self, id: Uuid, uid: &str) -> Result<(), BackendUnavailable> {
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
            .map_err(|_| BackendUnavailable)?;
        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            return Err(BackendUnavailable);
        }
        Ok(())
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

fn job_name(id: Uuid) -> String {
    format!("mini-ai-{}", id.simple())
}

fn parse_job(job: &Value, id: Uuid) -> Result<LiveJob, BackendUnavailable> {
    let labels = &job["metadata"]["labels"];
    if labels["app.kubernetes.io/managed-by"] != "mini-ai-platform"
        || labels["mini-ai-platform-task"] != id.to_string()
    {
        return Err(BackendUnavailable);
    }
    let uid = job["metadata"]["uid"]
        .as_str()
        .ok_or(BackendUnavailable)?
        .to_owned();
    Ok(LiveJob {
        uid,
        status: job_status(job),
        deleting: !job["metadata"]["deletionTimestamp"].is_null(),
    })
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

fn job_status(job: &Value) -> JobStatus {
    if let Some(conditions) = job["status"]["conditions"].as_array() {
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
    if job["status"]["ready"].as_u64().unwrap_or_default() > 0 {
        JobStatus::Running
    } else {
        JobStatus::Queued
    }
}

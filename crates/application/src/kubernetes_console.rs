use async_trait::async_trait;
use bytes::Bytes;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::pin::Pin;

use crate::jobs::BackendUnavailable;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteCommandKind {
    Exec,
    Attach,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCommandRequest {
    pub kind: RemoteCommandKind,
    pub namespace: String,
    pub pod: String,
    pub container: Option<String>,
    pub command: Vec<String>,
    pub stdin: bool,
    pub tty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortForwardTargetKind {
    Pod,
    Service,
    Deployment,
    StatefulSet,
    DaemonSet,
    ReplicaSet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortForwardRequest {
    pub namespace: String,
    pub target_kind: PortForwardTargetKind,
    pub target: String,
    pub port: u16,
}

pub type KubernetesPortStream = tokio::io::DuplexStream;

pub struct KubernetesSession {
    pub to_cluster: mpsc::Sender<Bytes>,
    pub from_cluster: mpsc::Receiver<Result<Bytes, BackendUnavailable>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiResource {
    pub api_group: String,
    pub version: String,
    pub resource: String,
    pub kind: String,
    pub namespaced: bool,
    pub short_names: Vec<String>,
    pub verbs: Vec<String>,
    pub columns: Vec<ResourceColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceColumn {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub wide: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub always_visible: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceQuery {
    pub namespace: Option<String>,
    pub label_selector: Option<String>,
    pub field_selector: Option<String>,
    pub limit: Option<u32>,
    pub continue_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResourcePage {
    pub items: Vec<Value>,
    pub continue_token: Option<String>,
    pub resource_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XRayObject {
    pub relation: String,
    pub parent: Option<String>,
    pub depth: u8,
    pub group: String,
    pub version: String,
    pub resource: String,
    pub kind: String,
    pub namespace: Option<String>,
    pub name: String,
    pub object: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XRayResponse {
    pub root: XRayObject,
    pub related: Vec<XRayObject>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodePulse {
    pub total: u32,
    pub ready: u32,
    pub unschedulable: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PodPulse {
    pub total: u32,
    pub running: u32,
    pub pending: u32,
    pub failed: u32,
    pub succeeded: u32,
    pub unknown: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkloadPulse {
    pub kind: String,
    pub total: u32,
    pub desired: u32,
    pub ready: u32,
    pub unavailable: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PulseResponse {
    pub nodes: Option<NodePulse>,
    pub pods: Option<PodPulse>,
    pub workloads: Vec<WorkloadPulse>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccessReviewRequest {
    pub verb: String,
    pub api_group: String,
    pub resource: String,
    pub subresource: Option<String>,
    pub namespace: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccessReviewResponse {
    pub allowed: bool,
    pub denied: bool,
    pub reason: Option<String>,
    pub evaluation_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceAccessRule {
    pub verbs: Vec<String>,
    pub api_groups: Vec<String>,
    pub resources: Vec<String>,
    pub resource_names: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NonResourceAccessRule {
    pub verbs: Vec<String>,
    pub non_resource_urls: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccessRulesResponse {
    pub resource_rules: Vec<ResourceAccessRule>,
    pub non_resource_rules: Vec<NonResourceAccessRule>,
    pub incomplete: bool,
    pub evaluation_error: Option<String>,
}

pub type ResourceWatch =
    Pin<Box<dyn Stream<Item = Result<Bytes, BackendUnavailable>> + Send + 'static>>;

#[async_trait]
pub trait KubernetesConsoleBackend: Send + Sync {
    fn is_read_only(&self) -> bool;

    async fn api_resources(&self) -> Result<Vec<ApiResource>, BackendUnavailable>;

    async fn review_access(
        &self,
        request: &AccessReviewRequest,
    ) -> Result<AccessReviewResponse, BackendUnavailable>;

    async fn review_rules(
        &self,
        namespace: &str,
    ) -> Result<AccessRulesResponse, BackendUnavailable>;

    async fn list_resources(
        &self,
        resource: &ApiResource,
        query: &ResourceQuery,
    ) -> Result<ResourcePage, BackendUnavailable>;

    async fn watch_resources(
        &self,
        resource: &ApiResource,
        query: &ResourceQuery,
        resource_version: Option<&str>,
    ) -> Result<ResourceWatch, BackendUnavailable>;

    async fn get_resource(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<Value, BackendUnavailable>;

    async fn pod_logs(
        &self,
        namespace: &str,
        name: &str,
        container: Option<&str>,
        previous: bool,
        timestamps: bool,
        tail_lines: Option<u32>,
    ) -> Result<String, BackendUnavailable>;

    async fn open_remote_command(
        &self,
        request: RemoteCommandRequest,
    ) -> Result<KubernetesSession, BackendUnavailable>;

    async fn open_port_forward(
        &self,
        request: PortForwardRequest,
    ) -> Result<KubernetesPortStream, BackendUnavailable>;

    async fn apply_resource(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        manifest_yaml: &str,
    ) -> Result<Value, BackendUnavailable>;

    async fn delete_resource(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        uid: &str,
    ) -> Result<(), BackendUnavailable>;

    async fn set_node_unschedulable(
        &self,
        name: &str,
        unschedulable: bool,
    ) -> Result<Value, BackendUnavailable>;

    async fn drain_node(
        &self,
        name: &str,
        force: bool,
        delete_emptydir_data: bool,
    ) -> Result<Value, BackendUnavailable>;
}

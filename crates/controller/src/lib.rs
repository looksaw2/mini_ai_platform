use async_trait::async_trait;
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(CustomResource, Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[kube(
    group = "platform.mini-ai.io",
    version = "v1alpha1",
    kind = "GpuWorkload",
    plural = "gpuworkloads",
    namespaced,
    status = "GpuWorkloadStatus"
)]
#[serde(rename_all = "camelCase")]
pub struct GpuWorkloadSpec {
    pub task_id: String,
    pub target_kind: WorkloadKind,
    pub gpu_count: u16,
    pub gpu_resource: String,
    pub workload_template: Value,
    #[serde(default)]
    pub cancel_requested: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub enum WorkloadKind {
    Job,
    Deployment,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GpuWorkloadStatus {
    pub observed_generation: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_uid: Option<String>,
    pub conditions: Vec<WorkloadCondition>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadCondition {
    #[serde(rename = "type")]
    pub condition_type: String,
    pub status: String,
    pub reason: String,
    pub message: String,
    pub observed_generation: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildObservation {
    pub uid: String,
    pub owner_uid: String,
    pub task_id: String,
    pub desired_hash: String,
    pub scheduled: bool,
    pub running: bool,
    pub ready_replicas: i32,
    pub desired_replicas: i32,
    pub succeeded: bool,
    pub failed: bool,
    pub deleting: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconcileError(pub String);

impl std::fmt::Display for ReconcileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ReconcileError {}

#[async_trait]
pub trait WorkloadApi: Send + Sync {
    async fn get_child(
        &self,
        kind: WorkloadKind,
        name: &str,
    ) -> Result<Option<ChildObservation>, ReconcileError>;
    async fn apply_child(&self, workload: &GpuWorkload)
    -> Result<ChildObservation, ReconcileError>;
    async fn delete_child(
        &self,
        kind: WorkloadKind,
        name: &str,
        uid: &str,
    ) -> Result<(), ReconcileError>;
    async fn write_status(
        &self,
        workload: &GpuWorkload,
        status: GpuWorkloadStatus,
    ) -> Result<(), ReconcileError>;
}

pub mod kube_api;
pub mod reconcile;

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Mutex};

    use kube::{Resource, ResourceExt, core::ObjectMeta};
    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct FakeClient {
        children: Mutex<BTreeMap<String, ChildObservation>>,
        applies: Mutex<usize>,
        deletions: Mutex<Vec<String>>,
        status: Mutex<Option<GpuWorkloadStatus>>,
        retain_deleted_child: Mutex<bool>,
    }

    #[async_trait]
    impl WorkloadApi for FakeClient {
        async fn get_child(
            &self,
            _: WorkloadKind,
            name: &str,
        ) -> Result<Option<ChildObservation>, ReconcileError> {
            Ok(self.children.lock().unwrap().get(name).cloned())
        }

        async fn apply_child(
            &self,
            workload: &GpuWorkload,
        ) -> Result<ChildObservation, ReconcileError> {
            *self.applies.lock().unwrap() += 1;
            let child = ChildObservation {
                uid: self
                    .children
                    .lock()
                    .unwrap()
                    .get(&workload.name_any())
                    .map_or_else(|| "child-uid-1".into(), |child| child.uid.clone()),
                owner_uid: workload.meta().uid.clone().unwrap(),
                task_id: workload.spec.task_id.clone(),
                desired_hash: serde_json::to_string(&workload.spec.workload_template).unwrap(),
                scheduled: false,
                running: false,
                ..Default::default()
            };
            let mut child = child;
            if let Some(existing) = self.children.lock().unwrap().get(&workload.name_any()) {
                child.succeeded = existing.succeeded;
                child.failed = existing.failed;
                child.scheduled = existing.scheduled;
                child.running = existing.running;
                child.ready_replicas = existing.ready_replicas;
                child.desired_replicas = existing.desired_replicas;
            }
            self.children
                .lock()
                .unwrap()
                .insert(workload.name_any(), child.clone());
            Ok(child)
        }

        async fn delete_child(
            &self,
            _: WorkloadKind,
            name: &str,
            uid: &str,
        ) -> Result<(), ReconcileError> {
            *self.deletions.lock().unwrap() = vec![uid.to_owned()];
            if !*self.retain_deleted_child.lock().unwrap()
                && self
                    .children
                    .lock()
                    .unwrap()
                    .get(name)
                    .is_some_and(|child| child.uid == uid)
            {
                self.children.lock().unwrap().remove(name);
            }
            Ok(())
        }

        async fn write_status(
            &self,
            _: &GpuWorkload,
            status: GpuWorkloadStatus,
        ) -> Result<(), ReconcileError> {
            *self.status.lock().unwrap() = Some(status);
            Ok(())
        }
    }

    fn workload(kind: WorkloadKind) -> GpuWorkload {
        let native_kind = match kind {
            WorkloadKind::Job => "Job",
            WorkloadKind::Deployment => "Deployment",
        };
        let api_version = match kind {
            WorkloadKind::Job => "batch/v1",
            WorkloadKind::Deployment => "apps/v1",
        };
        let mut workload = GpuWorkload::new(
            "11111111-1111-4111-8111-111111111111",
            GpuWorkloadSpec {
                task_id: "11111111-1111-4111-8111-111111111111".into(),
                target_kind: kind,
                gpu_count: 2,
                gpu_resource: "nvidia.com/gpu".into(),
                workload_template: json!({
                    "apiVersion": api_version,
                    "kind": native_kind,
                    "spec": {
                        "replicas": 1,
                        "template": {"spec": {"containers": [{"name":"worker","image":"example.test/gpu:1","resources":{"requests":{"nvidia.com/gpu":2},"limits":{"nvidia.com/gpu":2}}}], "restartPolicy":"Never"}}
                    }
                }),
                cancel_requested: false,
            },
        );
        workload.metadata = ObjectMeta {
            name: Some("11111111-1111-4111-8111-111111111111".into()),
            uid: Some("cr-uid-1".into()),
            generation: Some(1),
            ..ObjectMeta::default()
        };
        workload
    }

    #[test]
    fn absent_child_uid_is_omitted_from_status_json() {
        let value = serde_json::to_value(GpuWorkloadStatus::default()).unwrap();
        assert!(value.get("childUid").is_none());
    }

    #[tokio::test]
    async fn creates_idempotently_and_repairs_child_drift() {
        let client = FakeClient::default();
        let workload = workload(WorkloadKind::Job);

        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        client
            .children
            .lock()
            .unwrap()
            .get_mut(&workload.name_any())
            .unwrap()
            .desired_hash = "drifted-template".into();
        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        assert_eq!(*client.applies.lock().unwrap(), 2);
        assert_eq!(
            client
                .children
                .lock()
                .unwrap()
                .get(&workload.name_any())
                .unwrap()
                .desired_hash,
            serde_json::to_string(&workload.spec.workload_template).unwrap()
        );
        assert_eq!(
            client
                .status
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .child_uid
                .as_deref(),
            Some("child-uid-1")
        );
    }

    #[tokio::test]
    async fn invalid_spec_is_rejected_without_creating_a_child() {
        let client = FakeClient::default();
        let mut workload = workload(WorkloadKind::Job);
        workload.spec.gpu_count = 0;

        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        assert_eq!(*client.applies.lock().unwrap(), 0);
        assert_eq!(
            client.status.lock().unwrap().as_ref().unwrap().conditions[0].reason,
            "InvalidSpec"
        );
    }

    #[tokio::test]
    async fn gpu_count_is_the_total_across_containers_and_replicas() {
        let client = FakeClient::default();
        let mut multi_container = workload(WorkloadKind::Job);
        multi_container.spec.workload_template["spec"]["template"]["spec"]["containers"] = json!([
            {"name":"worker-a","image":"example.test/gpu:1","resources":{"requests":{"nvidia.com/gpu":1},"limits":{"nvidia.com/gpu":1}}},
            {"name":"worker-b","image":"example.test/gpu:1","resources":{"requests":{"nvidia.com/gpu":1},"limits":{"nvidia.com/gpu":1}}}
        ]);
        multi_container.spec.gpu_count = 2;
        reconcile::reconcile_workload(&client, &multi_container)
            .await
            .unwrap();

        let mut multi_replica = workload(WorkloadKind::Job);
        multi_replica.spec.workload_template["spec"]["parallelism"] = json!(2);
        multi_replica.spec.workload_template["spec"]["template"]["spec"]["containers"][0]["resources"]
            ["requests"]["nvidia.com/gpu"] = json!(1);
        multi_replica.spec.workload_template["spec"]["template"]["spec"]["containers"][0]["resources"]
            ["limits"]["nvidia.com/gpu"] = json!(1);
        multi_replica.spec.workload_template["spec"]["template"]["spec"]["containers"][0]["resources"]
            ["requests"] = serde_json::Value::Null;
        reconcile::reconcile_workload(&client, &multi_replica)
            .await
            .unwrap();

        assert_eq!(*client.applies.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn job_completion_and_failure_are_observed() {
        for (succeeded, failed, expected) in [(true, false, "Succeeded"), (false, true, "Failed")] {
            let client = FakeClient::default();
            let workload = workload(WorkloadKind::Job);
            client.children.lock().unwrap().insert(
                workload.name_any(),
                ChildObservation {
                    uid: "child-uid-1".into(),
                    owner_uid: "cr-uid-1".into(),
                    task_id: workload.spec.task_id.clone(),
                    succeeded,
                    failed,
                    ..Default::default()
                },
            );
            reconcile::reconcile_workload(&client, &workload)
                .await
                .unwrap();
            let status = client.status.lock().unwrap();
            assert!(
                status
                    .as_ref()
                    .unwrap()
                    .conditions
                    .iter()
                    .any(|condition| condition.condition_type == expected)
            );
        }
    }

    #[tokio::test]
    async fn deployment_availability_and_uid_replacement_are_reported() {
        let client = FakeClient::default();
        let workload = workload(WorkloadKind::Deployment);
        client.children.lock().unwrap().insert(
            workload.name_any(),
            ChildObservation {
                uid: "child-uid-1".into(),
                owner_uid: "cr-uid-1".into(),
                task_id: workload.spec.task_id.clone(),
                ready_replicas: 1,
                desired_replicas: 1,
                running: true,
                ..Default::default()
            },
        );
        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        assert!(
            client
                .status
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .conditions
                .iter()
                .any(|condition| condition.condition_type == "Running")
        );

        let mut replacement = workload;
        replacement.status = Some(GpuWorkloadStatus {
            child_uid: Some("old-uid".into()),
            ..Default::default()
        });
        reconcile::reconcile_workload(&client, &replacement)
            .await
            .unwrap();
        assert!(
            client
                .status
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .conditions
                .iter()
                .any(|condition| condition.condition_type == "Unknown")
        );
    }

    #[tokio::test]
    async fn cancellation_uses_uid_precondition_and_finishes_after_child_disappears() {
        let client = FakeClient::default();
        let mut workload = workload(WorkloadKind::Job);
        workload.spec.cancel_requested = true;
        client.children.lock().unwrap().insert(
            workload.name_any(),
            ChildObservation {
                uid: "child-uid-1".into(),
                owner_uid: "cr-uid-1".into(),
                task_id: workload.spec.task_id.clone(),
                ..Default::default()
            },
        );

        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        assert_eq!(client.deletions.lock().unwrap().as_slice(), ["child-uid-1"]);
        assert!(
            client
                .status
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .conditions
                .iter()
                .any(|condition| condition.condition_type == "Canceled")
        );

        client.children.lock().unwrap().insert(
            workload.name_any(),
            ChildObservation {
                uid: "replacement-uid".into(),
                owner_uid: "cr-uid-1".into(),
                task_id: workload.spec.task_id.clone(),
                ..Default::default()
            },
        );
        workload.status = Some(GpuWorkloadStatus {
            child_uid: Some("child-uid-1".into()),
            ..Default::default()
        });
        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        assert!(
            client
                .status
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .conditions
                .iter()
                .any(|condition| condition.condition_type == "Unknown")
        );
        assert_eq!(client.deletions.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn cancellation_stays_pending_until_the_api_confirms_deletion() {
        let client = FakeClient::default();
        *client.retain_deleted_child.lock().unwrap() = true;
        let mut workload = workload(WorkloadKind::Job);
        workload.spec.cancel_requested = true;
        client.children.lock().unwrap().insert(
            workload.name_any(),
            ChildObservation {
                uid: "child-uid-1".into(),
                owner_uid: "cr-uid-1".into(),
                task_id: workload.spec.task_id.clone(),
                ..Default::default()
            },
        );

        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        assert!(
            client
                .status
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .conditions
                .iter()
                .any(|condition| condition.condition_type == "Canceling")
        );
        assert!(
            !client
                .status
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .conditions
                .iter()
                .any(|condition| condition.condition_type == "Canceled"
                    && condition.status == "True")
        );
    }

    #[tokio::test]
    async fn restarted_reconciler_adopts_the_same_child_instead_of_creating_a_second() {
        let client = FakeClient::default();
        let workload = workload(WorkloadKind::Job);
        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        // A new controller process has no local cache; it uses the API object as the source of truth.
        reconcile::reconcile_workload(&client, &workload)
            .await
            .unwrap();
        assert_eq!(client.children.lock().unwrap().len(), 1);
        assert_eq!(
            client
                .children
                .lock()
                .unwrap()
                .get(&workload.name_any())
                .unwrap()
                .uid,
            "child-uid-1"
        );
    }
}

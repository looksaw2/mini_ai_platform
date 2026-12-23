use k8s_openapi::api::{apps::v1::Deployment, batch::v1::Job, core::v1::Pod};
use kube::{
    Api, Client, Resource, ResourceExt,
    api::{DeleteParams, ListParams, Patch, PatchParams, Preconditions, PropagationPolicy},
    core::NamespaceResourceScope,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    ChildObservation, GpuWorkload, GpuWorkloadStatus, ReconcileError, WorkloadApi, WorkloadKind,
};

pub struct KubernetesApi {
    client: Client,
    namespace: String,
}

impl KubernetesApi {
    pub fn new(client: Client, namespace: String) -> Self {
        Self { client, namespace }
    }

    async fn pods(&self, task_id: &str) -> Result<(bool, bool), ReconcileError> {
        let pods: Api<Pod> = Api::namespaced(self.client.clone(), &self.namespace);
        let list = pods
            .list(&ListParams::default().labels(&format!("mini-ai-platform-task={task_id}")))
            .await
            .map_err(api_error)?;
        let scheduled = list.items.iter().any(|pod| {
            pod.spec
                .as_ref()
                .is_some_and(|spec| spec.node_name.is_some())
                || pod.status.as_ref().is_some_and(|status| {
                    status.conditions.as_ref().is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition.type_ == "PodScheduled" && condition.status == "True"
                        })
                    })
                })
        });
        let running = list.items.iter().any(|pod| {
            pod.status
                .as_ref()
                .is_some_and(|status| status.phase.as_deref() == Some("Running"))
        });
        Ok((scheduled, running))
    }

    fn child_identity<R: Resource<DynamicType = ()> + ResourceExt>(
        resource: &R,
        task_id: &str,
    ) -> Result<(String, String), ReconcileError> {
        let labels = resource.meta().labels.as_ref();
        if labels
            .and_then(|labels| labels.get("app.kubernetes.io/managed-by"))
            .map(String::as_str)
            != Some("mini-ai-platform")
            || labels
                .and_then(|labels| labels.get("mini-ai-platform-task"))
                .map(String::as_str)
                != Some(task_id)
        {
            return Err(ReconcileError(
                "child task labels do not match GpuWorkload".into(),
            ));
        }
        let uid = resource
            .meta()
            .uid
            .clone()
            .ok_or_else(|| ReconcileError("child has no Kubernetes UID".into()))?;
        let owner_uid = resource
            .meta()
            .owner_references
            .as_ref()
            .and_then(|owners| owners.iter().find(|owner| owner.controller == Some(true)))
            .map(|owner| owner.uid.clone())
            .unwrap_or_default();
        Ok((uid, owner_uid))
    }

    async fn get(
        &self,
        kind: WorkloadKind,
        name: &str,
    ) -> Result<Option<ChildObservation>, ReconcileError> {
        match kind {
            WorkloadKind::Job => {
                let api: Api<Job> = Api::namespaced(self.client.clone(), &self.namespace);
                match api.get(name).await {
                    Ok(job) => {
                        let task_id = job
                            .labels()
                            .get("mini-ai-platform-task")
                            .cloned()
                            .unwrap_or_default();
                        let (uid, owner_uid) = Self::child_identity(&job, &task_id)?;
                        let (scheduled, running) = self.pods(&task_id).await?;
                        let succeeded = job
                            .status
                            .as_ref()
                            .and_then(|status| status.conditions.as_ref())
                            .is_some_and(|conditions| {
                                conditions.iter().any(|condition| {
                                    condition.type_ == "Complete" && condition.status == "True"
                                })
                            });
                        let failed = job
                            .status
                            .as_ref()
                            .and_then(|status| status.conditions.as_ref())
                            .is_some_and(|conditions| {
                                conditions.iter().any(|condition| {
                                    condition.type_ == "Failed" && condition.status == "True"
                                })
                            });
                        Ok(Some(ChildObservation {
                            uid,
                            owner_uid,
                            task_id,
                            scheduled,
                            running,
                            succeeded,
                            failed,
                            deleting: job.meta().deletion_timestamp.is_some(),
                            ..ChildObservation::default()
                        }))
                    }
                    Err(kube::Error::Api(error)) if error.code == 404 => Ok(None),
                    Err(error) => Err(api_error(error)),
                }
            }
            WorkloadKind::Deployment => {
                let api: Api<Deployment> = Api::namespaced(self.client.clone(), &self.namespace);
                match api.get(name).await {
                    Ok(deployment) => {
                        let task_id = deployment
                            .labels()
                            .get("mini-ai-platform-task")
                            .cloned()
                            .unwrap_or_default();
                        let (uid, owner_uid) = Self::child_identity(&deployment, &task_id)?;
                        let (scheduled, running) = self.pods(&task_id).await?;
                        Ok(Some(ChildObservation {
                            uid,
                            owner_uid,
                            task_id,
                            scheduled,
                            running,
                            ready_replicas: deployment
                                .status
                                .as_ref()
                                .and_then(|status| status.ready_replicas)
                                .unwrap_or_default(),
                            desired_replicas: deployment
                                .spec
                                .as_ref()
                                .and_then(|spec| spec.replicas)
                                .unwrap_or(1),
                            deleting: deployment.meta().deletion_timestamp.is_some(),
                            ..ChildObservation::default()
                        }))
                    }
                    Err(kube::Error::Api(error)) if error.code == 404 => Ok(None),
                    Err(error) => Err(api_error(error)),
                }
            }
        }
    }

    fn apply_metadata(
        &self,
        workload: &GpuWorkload,
        template: &mut Value,
    ) -> Result<(), ReconcileError> {
        let cr_uid = workload
            .meta()
            .uid
            .clone()
            .ok_or_else(|| ReconcileError("GpuWorkload has no UID".into()))?;
        let name = workload.name_any();
        let mut labels = template["metadata"]["labels"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        labels.insert(
            "app.kubernetes.io/managed-by".into(),
            json!("mini-ai-platform"),
        );
        labels.insert("mini-ai-platform-task".into(), json!(workload.spec.task_id));
        template["metadata"]["name"] = json!(name);
        template["metadata"]["namespace"] = json!(self.namespace);
        template["metadata"]["labels"] = Value::Object(labels);
        template["metadata"]["ownerReferences"] = json!([{
            "apiVersion": "platform.mini-ai.io/v1alpha1",
            "kind": "GpuWorkload",
            "name": name,
            "uid": cr_uid,
            "controller": true,
            "blockOwnerDeletion": false
        }]);
        Ok(())
    }

    async fn apply<R>(&self, workload: &GpuWorkload) -> Result<R, ReconcileError>
    where
        R: Resource<DynamicType = (), Scope = NamespaceResourceScope>
            + ResourceExt
            + DeserializeOwned
            + Serialize
            + Clone
            + std::fmt::Debug
            + Send
            + 'static,
    {
        let mut template = workload.spec.workload_template.clone();
        self.apply_metadata(workload, &mut template)?;
        let resource: R = serde_json::from_value(template).map_err(api_error)?;
        let name = workload.name_any();
        let api: Api<R> = Api::namespaced(self.client.clone(), &self.namespace);
        api.patch(
            &name,
            &PatchParams::apply("mini-ai-platform-controller").force(),
            &Patch::Apply(resource),
        )
        .await
        .map_err(api_error)
    }
}

#[async_trait::async_trait]
impl WorkloadApi for KubernetesApi {
    async fn get_child(
        &self,
        kind: WorkloadKind,
        name: &str,
    ) -> Result<Option<ChildObservation>, ReconcileError> {
        match kind {
            WorkloadKind::Job => self.get(kind, name).await,
            WorkloadKind::Deployment => self.get(kind, name).await,
        }
    }

    async fn apply_child(
        &self,
        workload: &GpuWorkload,
    ) -> Result<ChildObservation, ReconcileError> {
        match workload.spec.target_kind {
            WorkloadKind::Job => {
                let job: Job = self.apply(workload).await?;
                let name = job.name_any();
                self.get_child(WorkloadKind::Job, &name)
                    .await?
                    .ok_or_else(|| ReconcileError("applied Job could not be read back".into()))
            }
            WorkloadKind::Deployment => {
                let deployment: Deployment = self.apply(workload).await?;
                let name = deployment.name_any();
                self.get_child(WorkloadKind::Deployment, &name)
                    .await?
                    .ok_or_else(|| {
                        ReconcileError("applied Deployment could not be read back".into())
                    })
            }
        }
    }

    async fn delete_child(
        &self,
        kind: WorkloadKind,
        name: &str,
        uid: &str,
    ) -> Result<(), ReconcileError> {
        let params = DeleteParams {
            propagation_policy: Some(PropagationPolicy::Foreground),
            preconditions: Some(Preconditions {
                uid: Some(uid.into()),
                ..Preconditions::default()
            }),
            ..DeleteParams::default()
        };
        match kind {
            WorkloadKind::Job => {
                let api: Api<Job> = Api::namespaced(self.client.clone(), &self.namespace);
                api.delete(name, &params)
                    .await
                    .map(|_| ())
                    .or_else(|error| match error {
                        kube::Error::Api(error) if error.code == 404 => Ok(()),
                        error => Err(api_error(error)),
                    })
            }
            WorkloadKind::Deployment => {
                let api: Api<Deployment> = Api::namespaced(self.client.clone(), &self.namespace);
                api.delete(name, &params)
                    .await
                    .map(|_| ())
                    .or_else(|error| match error {
                        kube::Error::Api(error) if error.code == 404 => Ok(()),
                        error => Err(api_error(error)),
                    })
            }
        }
    }

    async fn write_status(
        &self,
        workload: &GpuWorkload,
        status: GpuWorkloadStatus,
    ) -> Result<(), ReconcileError> {
        let api: Api<GpuWorkload> = Api::namespaced(self.client.clone(), &self.namespace);
        let name = workload.name_any();
        let patch = json!({
            "apiVersion": "platform.mini-ai.io/v1alpha1",
            "kind": "GpuWorkload",
            "status": status
        });
        api.patch_status(
            &name,
            &PatchParams::apply("mini-ai-platform-controller").force(),
            &Patch::Apply(patch),
        )
        .await
        .map(|_| ())
        .map_err(api_error)
    }
}

fn api_error(error: impl std::fmt::Display) -> ReconcileError {
    ReconcileError(error.to_string())
}

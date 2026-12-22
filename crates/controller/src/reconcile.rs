use kube::{Resource, ResourceExt};
use serde_json::Value;

use crate::{
    ChildObservation, GpuWorkload, GpuWorkloadStatus, ReconcileError, WorkloadApi,
    WorkloadCondition, WorkloadKind,
};

pub async fn reconcile_workload(
    api: &dyn WorkloadApi,
    workload: &GpuWorkload,
) -> Result<(), ReconcileError> {
    let name = workload.name_any();
    let generation = workload.meta().generation.unwrap_or_default();
    if let Err(error) = validate(workload) {
        return api
            .write_status(
                workload,
                status(
                    generation,
                    workload.status.as_ref().and_then(|s| s.child_uid.clone()),
                    "Unknown",
                    "InvalidSpec",
                    &error.0,
                    false,
                ),
            )
            .await;
    }

    if workload.spec.cancel_requested {
        let Some(child) = api.get_child(workload.spec.target_kind, &name).await? else {
            return api
                .write_status(
                    workload,
                    status(
                        generation,
                        None,
                        "Canceled",
                        "ChildAbsent",
                        "Workload is absent",
                        true,
                    ),
                )
                .await;
        };
        if !is_owned_by(workload, &child)
            || workload
                .status
                .as_ref()
                .and_then(|saved| saved.child_uid.as_deref())
                .is_some_and(|saved| saved != child.uid)
        {
            return unknown(api, workload, generation, Some(child.uid), "ChildReplaced").await;
        }
        api.delete_child(workload.spec.target_kind, &name, &child.uid)
            .await?;
        let remaining = api.get_child(workload.spec.target_kind, &name).await?;
        let (phase, reason, message, uid) = match remaining {
            None => ("Canceled", "ChildAbsent", "Workload is absent", None),
            Some(after) if after.uid != child.uid => {
                return unknown(api, workload, generation, Some(after.uid), "ChildReplaced").await;
            }
            Some(after) => (
                "Canceling",
                "DeletionPending",
                "Kubernetes has not confirmed child deletion",
                Some(after.uid),
            ),
        };
        return api
            .write_status(
                workload,
                status(generation, uid, phase, reason, message, true),
            )
            .await;
    }

    let observed = api.get_child(workload.spec.target_kind, &name).await?;
    if let Some(child) = observed.as_ref()
        && (!is_owned_by(workload, child)
            || workload
                .status
                .as_ref()
                .and_then(|saved| saved.child_uid.as_deref())
                .is_some_and(|saved| saved != child.uid))
    {
        return unknown(
            api,
            workload,
            generation,
            Some(child.uid.clone()),
            "ChildReplaced",
        )
        .await;
    }

    // Server-side apply is intentionally performed on every level-triggered reconcile.
    // It is idempotent when there is no drift and repairs child-spec drift otherwise.
    let child = api.apply_child(workload).await?;
    if !is_owned_by(workload, &child) {
        return unknown(
            api,
            workload,
            generation,
            Some(child.uid),
            "ChildOwnershipMismatch",
        )
        .await;
    }
    let (phase, reason, message) = phase_for(workload.spec.target_kind, &child);
    api.write_status(
        workload,
        status(generation, Some(child.uid), phase, reason, message, true),
    )
    .await
}

fn validate(workload: &GpuWorkload) -> Result<(), ReconcileError> {
    let spec = &workload.spec;
    let name = workload.meta().name.as_deref().unwrap_or_default();
    if name.is_empty()
        || name.len() > 253
        || spec.task_id.trim().is_empty()
        || spec.task_id.len() > 128
    {
        return Err(ReconcileError(
            "metadata.name and taskId are required".into(),
        ));
    }
    if spec.gpu_count == 0 {
        return Err(ReconcileError("gpuCount must be greater than zero".into()));
    }
    if spec.gpu_resource.trim().is_empty()
        || !spec.gpu_resource.contains('/')
        || spec
            .gpu_resource
            .bytes()
            .any(|byte| byte.is_ascii_whitespace())
    {
        return Err(ReconcileError(
            "gpuResource must be a qualified Kubernetes resource name".into(),
        ));
    }
    let expected = match spec.target_kind {
        WorkloadKind::Job => ("Job", "batch/v1"),
        WorkloadKind::Deployment => ("Deployment", "apps/v1"),
    };
    let template = &spec.workload_template;
    if template["kind"] != expected.0 || template["apiVersion"] != expected.1 {
        return Err(ReconcileError(
            "workloadTemplate kind or apiVersion does not match targetKind".into(),
        ));
    }
    let containers = template["spec"]["template"]["spec"]["containers"]
        .as_array()
        .filter(|containers| !containers.is_empty())
        .ok_or_else(|| {
            ReconcileError("workloadTemplate needs at least one pod container".into())
        })?;
    let mut gpu_count_per_pod = 0u32;
    for container in containers {
        if container["name"].as_str().is_none_or(str::is_empty)
            || container["image"].as_str().is_none_or(str::is_empty)
        {
            return Err(ReconcileError(
                "every container needs a name and image".into(),
            ));
        }
        let request = quantity(&container["resources"]["requests"][&spec.gpu_resource]);
        let limit = quantity(&container["resources"]["limits"][&spec.gpu_resource]);
        if request
            .zip(limit)
            .is_some_and(|(request, limit)| request != limit)
        {
            return Err(ReconcileError(format!(
                "GPU request and limit must match for {}",
                spec.gpu_resource
            )));
        }
        let Some(request) = request.or(limit).filter(|request| *request > 0) else {
            return Err(ReconcileError(format!(
                "every container must request or limit a positive {} GPU count",
                spec.gpu_resource
            )));
        };
        gpu_count_per_pod = gpu_count_per_pod
            .checked_add(u32::from(request))
            .ok_or_else(|| ReconcileError("GPU count exceeds the supported range".into()))?;
    }
    let replicas_key = match spec.target_kind {
        WorkloadKind::Job => "parallelism",
        WorkloadKind::Deployment => "replicas",
    };
    let replicas = template["spec"][replicas_key].as_u64().unwrap_or(1);
    let requested = gpu_count_per_pod
        .checked_mul(u32::try_from(replicas).map_err(|_| {
            ReconcileError("workload replica count exceeds the supported range".into())
        })?)
        .ok_or_else(|| ReconcileError("GPU count exceeds the supported range".into()))?;
    if replicas == 0 || requested != u32::from(spec.gpu_count) {
        return Err(ReconcileError(format!(
            "workload requests {requested} total {} GPUs but gpuCount is {}",
            spec.gpu_resource, spec.gpu_count
        )));
    }
    Ok(())
}

fn quantity(value: &Value) -> Option<u16> {
    value
        .as_u64()
        .and_then(|count| u16::try_from(count).ok())
        .or_else(|| value.as_str()?.parse::<u16>().ok())
}

fn is_owned_by(workload: &GpuWorkload, child: &ChildObservation) -> bool {
    workload.meta().uid.as_deref() == Some(child.owner_uid.as_str())
        && workload.spec.task_id == child.task_id
}

fn phase_for(
    kind: WorkloadKind,
    child: &ChildObservation,
) -> (&'static str, &'static str, &'static str) {
    if child.deleting {
        return (
            "Canceling",
            "DeletionPending",
            "Child deletion is in progress",
        );
    }
    match kind {
        WorkloadKind::Job if child.failed => {
            ("Failed", "JobFailed", "Job reported a failed condition")
        }
        WorkloadKind::Job if child.succeeded => {
            ("Succeeded", "JobComplete", "Job completed successfully")
        }
        WorkloadKind::Job if child.running => ("Running", "PodRunning", "Job pod is running"),
        WorkloadKind::Job if child.scheduled => {
            ("Scheduled", "PodScheduled", "Job pod is scheduled")
        }
        WorkloadKind::Job => (
            "Accepted",
            "ChildCreated",
            "Job exists and is waiting for a pod",
        ),
        WorkloadKind::Deployment if child.failed => (
            "Failed",
            "DeploymentFailed",
            "Deployment reported a failure",
        ),
        WorkloadKind::Deployment
            if child.ready_replicas >= child.desired_replicas && child.desired_replicas > 0 =>
        {
            (
                "Running",
                "ReplicasAvailable",
                "Desired deployment replicas are available",
            )
        }
        WorkloadKind::Deployment if child.scheduled => {
            ("Scheduled", "PodScheduled", "Deployment pod is scheduled")
        }
        WorkloadKind::Deployment => ("Accepted", "Reconciling", "Deployment is progressing"),
    }
}

fn status(
    generation: i64,
    child_uid: Option<String>,
    phase: &str,
    reason: &str,
    message: &str,
    accepted: bool,
) -> GpuWorkloadStatus {
    let mut conditions = vec![condition(
        "Accepted",
        if accepted { "True" } else { "False" },
        if accepted { "Validated" } else { reason },
        message,
        generation,
    )];
    for state in [
        "Scheduled",
        "Running",
        "Succeeded",
        "Failed",
        "Canceling",
        "Canceled",
        "Unknown",
    ] {
        conditions.push(condition(
            state,
            if phase == state { "True" } else { "False" },
            if phase == state { reason } else { "NotCurrent" },
            if phase == state {
                message
            } else {
                "This is not the current workload state"
            },
            generation,
        ));
    }
    GpuWorkloadStatus {
        observed_generation: generation,
        child_uid,
        conditions,
    }
}

fn condition(
    condition_type: &str,
    status: &str,
    reason: &str,
    message: &str,
    generation: i64,
) -> WorkloadCondition {
    WorkloadCondition {
        condition_type: condition_type.to_owned(),
        status: status.to_owned(),
        reason: reason.to_owned(),
        message: message.to_owned(),
        observed_generation: generation,
    }
}

async fn unknown(
    api: &dyn WorkloadApi,
    workload: &GpuWorkload,
    generation: i64,
    child_uid: Option<String>,
    reason: &str,
) -> Result<(), ReconcileError> {
    api.write_status(
        workload,
        status(
            generation,
            child_uid,
            "Unknown",
            reason,
            "Child identity could not be confirmed",
            true,
        ),
    )
    .await
}

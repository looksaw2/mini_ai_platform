use platform_domain::{
    cluster::{AcceleratorCapacity, NodeCapacity},
    task::{EstimateConfidence, QueueEstimate, QueueReason, TaskId},
};

use crate::{SchedulingPolicy, queue::QueuedTask};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EstimatorSettings {
    pub min_history_samples: usize,
    pub history_limit: usize,
    pub fallback_runtime_ms: u64,
    pub timed_execution_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningTaskPrediction {
    pub node_id: platform_domain::cluster::NodeId,
    pub resource_name: String,
    pub model: String,
    pub gpu_count: u16,
    pub elapsed_ms: u64,
    pub runtime_estimate_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSample {
    pub resource_name: String,
    pub model: String,
    pub gpu_count: u16,
    pub runtime_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateError {
    Overflow,
    InvalidSettings,
    InconsistentCapacity,
}

#[derive(Clone)]
struct Release {
    at_ms: u64,
    node_id: platform_domain::cluster::NodeId,
    resource_name: String,
    model: String,
    gpu_count: u16,
    confidence: EstimateConfidence,
}

pub fn estimate_start_time(
    target_id: TaskId,
    queue: &[QueuedTask],
    nodes: &[NodeCapacity],
    running: &[RunningTaskPrediction],
    history: &[RuntimeSample],
    policy: SchedulingPolicy,
    settings: EstimatorSettings,
) -> Result<QueueEstimate, EstimateError> {
    if settings.min_history_samples == 0
        || settings.history_limit == 0
        || settings.fallback_runtime_ms == 0
        || settings.timed_execution_ms == Some(0)
        || policy.priority_aging_interval_ms == 0
    {
        return Err(EstimateError::InvalidSettings);
    }
    let target = queue
        .iter()
        .find(|task| task.id == target_id)
        .ok_or(EstimateError::InconsistentCapacity)?;
    let reason = classify_reason(target, nodes, policy);
    if reason == QueueReason::TransientContention {
        return Ok(QueueEstimate {
            reason,
            estimated_start_in_ms: Some(0),
            confidence: EstimateConfidence::Low,
            fallback_runtime_used: false,
        });
    }
    if matches!(
        reason,
        QueueReason::ResourceOrModelUnavailable
            | QueueReason::NodeConstraintMismatch
            | QueueReason::NoSingleNodeFit
    ) {
        return Ok(QueueEstimate {
            reason,
            estimated_start_in_ms: None,
            confidence: EstimateConfidence::Low,
            fallback_runtime_used: false,
        });
    }

    let schedulable_nodes: Vec<_> = nodes
        .iter()
        .filter(|node| node.available)
        .cloned()
        .collect();
    let mut waiting = queue.to_vec();
    if let Some(placement) = policy
        .plan_queue_with_accelerators(&waiting, &schedulable_nodes)
        .into_iter()
        .find(|placement| placement.task_id == target_id)
    {
        let _ = placement;
        return Ok(QueueEstimate {
            reason,
            estimated_start_in_ms: Some(0),
            confidence: EstimateConfidence::High,
            fallback_runtime_used: false,
        });
    }

    let mut capacity = schedulable_nodes;
    let mut releases = Vec::with_capacity(running.len().saturating_add(queue.len()));
    let mut confidence = EstimateConfidence::High;
    let mut fallback_runtime_used = false;
    for task in running {
        if task.gpu_count == 0 {
            return Err(EstimateError::InconsistentCapacity);
        }
        let (duration, task_confidence, fallback_used) = runtime(
            Some((&task.resource_name, &task.model, task.gpu_count)),
            task.runtime_estimate_ms,
            history,
            settings,
        );
        confidence = confidence.min(task_confidence);
        fallback_runtime_used |= fallback_used;
        let at_ms = duration.saturating_sub(task.elapsed_ms);
        releases.push(Release {
            at_ms,
            node_id: task.node_id.clone(),
            resource_name: task.resource_name.clone(),
            model: task.model.clone(),
            gpu_count: task.gpu_count,
            confidence: task_confidence,
        });
    }
    releases.sort_by_key(|release| release.at_ms);

    let mut now_ms = 0u64;
    loop {
        let Some(next_at) = releases.first().map(|release| release.at_ms) else {
            return Ok(QueueEstimate {
                reason,
                estimated_start_in_ms: None,
                confidence,
                fallback_runtime_used,
            });
        };
        let elapsed = next_at.checked_sub(now_ms).ok_or(EstimateError::Overflow)?;
        now_ms = now_ms.checked_add(elapsed).ok_or(EstimateError::Overflow)?;
        for queued in &mut waiting {
            queued.waited_ms = queued
                .waited_ms
                .checked_add(elapsed)
                .ok_or(EstimateError::Overflow)?;
        }
        let split = releases.partition_point(|release| release.at_ms <= next_at);
        let due: Vec<_> = releases.drain(..split).collect();
        for release in due {
            release_capacity(&mut capacity, &release)?;
            confidence = confidence.min(release.confidence);
        }

        let placements = policy.plan_queue_with_accelerators(&waiting, &capacity);
        for placement in placements {
            let Some(index) = waiting.iter().position(|task| task.id == placement.task_id) else {
                return Err(EstimateError::InconsistentCapacity);
            };
            let task = waiting.remove(index);
            allocate_capacity(
                &mut capacity,
                &placement.node_id,
                &placement.resource_name,
                &placement.model,
                task.gpu_count,
            )?;
            if task.id == target_id {
                return Ok(QueueEstimate {
                    reason,
                    estimated_start_in_ms: Some(now_ms),
                    confidence,
                    fallback_runtime_used,
                });
            }
            let (duration, task_confidence, fallback_used) = runtime(
                Some((&placement.resource_name, &placement.model, task.gpu_count)),
                task.runtime_estimate_ms,
                history,
                settings,
            );
            confidence = confidence.min(task_confidence);
            fallback_runtime_used |= fallback_used;
            let at_ms = now_ms
                .checked_add(duration)
                .ok_or(EstimateError::Overflow)?;
            releases.push(Release {
                at_ms,
                node_id: placement.node_id,
                resource_name: placement.resource_name,
                model: placement.model,
                gpu_count: task.gpu_count,
                confidence: task_confidence,
            });
        }
        releases.sort_by_key(|release| release.at_ms);
    }
}

fn classify_reason(
    target: &QueuedTask,
    nodes: &[NodeCapacity],
    _policy: SchedulingPolicy,
) -> QueueReason {
    if target.transient_contention {
        return QueueReason::TransientContention;
    }
    let available: Vec<_> = nodes.iter().filter(|node| node.available).collect();
    let has_resource_model = available.iter().any(|node| {
        node.accelerators.iter().any(|pool| {
            target
                .resource_name
                .as_ref()
                .is_none_or(|value| value == &pool.resource_name)
                && target
                    .model
                    .as_ref()
                    .is_none_or(|value| value == &pool.model)
        })
    });
    if !has_resource_model {
        return QueueReason::ResourceOrModelUnavailable;
    }
    let has_matching_constraints = available.iter().any(|node| {
        let labels_match = target
            .required_labels
            .iter()
            .all(|(key, value)| node.labels.get(key) == Some(value));
        labels_match
            && node.accelerators.iter().any(|pool| {
                target
                    .resource_name
                    .as_ref()
                    .is_none_or(|value| value == &pool.resource_name)
                    && target
                        .model
                        .as_ref()
                        .is_none_or(|value| value == &pool.model)
                    && target.min_memory_mib.is_none_or(|minimum| {
                        pool.memory_mib.is_some_and(|memory| memory >= minimum)
                    })
            })
    });
    if !has_matching_constraints {
        return QueueReason::NodeConstraintMismatch;
    }
    let full_node_fit = available.iter().any(|node| {
        let labels_match = target
            .required_labels
            .iter()
            .all(|(key, value)| node.labels.get(key) == Some(value));
        labels_match
            && node.accelerators.iter().any(|pool| {
                target
                    .resource_name
                    .as_ref()
                    .is_none_or(|value| value == &pool.resource_name)
                    && target
                        .model
                        .as_ref()
                        .is_none_or(|value| value == &pool.model)
                    && target.min_memory_mib.is_none_or(|minimum| {
                        pool.memory_mib.is_some_and(|memory| memory >= minimum)
                    })
                    && pool.total >= target.gpu_count
            })
    });
    if !full_node_fit {
        return QueueReason::NoSingleNodeFit;
    }
    QueueReason::QueuePolicyBlocked
}

fn runtime(
    bucket: Option<(&str, &str, u16)>,
    estimate_ms: Option<u64>,
    history: &[RuntimeSample],
    settings: EstimatorSettings,
) -> (u64, EstimateConfidence, bool) {
    if let Some(duration) = settings.timed_execution_ms {
        return (duration, EstimateConfidence::High, false);
    }
    if let Some(duration) = estimate_ms.filter(|duration| *duration > 0) {
        return (duration, EstimateConfidence::Medium, false);
    }
    let Some((resource_name, model, gpu_count)) = bucket else {
        return (settings.fallback_runtime_ms, EstimateConfidence::Low, true);
    };
    let mut matching = history
        .iter()
        .filter(|sample| {
            sample.resource_name == resource_name
                && sample.model == model
                && sample.gpu_count == gpu_count
                && sample.runtime_ms > 0
        })
        .take(settings.history_limit)
        .map(|sample| sample.runtime_ms)
        .collect::<Vec<_>>();
    if matching.len() < settings.min_history_samples {
        return (settings.fallback_runtime_ms, EstimateConfidence::Low, true);
    }
    matching.sort_unstable();
    let middle = matching.len() / 2;
    let median = if matching.len() % 2 == 1 {
        matching[middle]
    } else {
        matching[middle - 1] / 2
            + matching[middle] / 2
            + (matching[middle - 1] % 2 + matching[middle] % 2) / 2
    };
    (median, EstimateConfidence::High, false)
}

fn release_capacity(nodes: &mut [NodeCapacity], release: &Release) -> Result<(), EstimateError> {
    let node = nodes
        .iter_mut()
        .find(|node| node.id == release.node_id)
        .ok_or(EstimateError::InconsistentCapacity)?;
    let pool = node
        .accelerators
        .iter_mut()
        .find(|pool| pool.resource_name == release.resource_name && pool.model == release.model)
        .ok_or(EstimateError::InconsistentCapacity)?;
    release_pool(pool, release.gpu_count)?;
    node.allocated = node
        .allocated
        .checked_sub(release.gpu_count)
        .ok_or(EstimateError::InconsistentCapacity)?;
    node.free = node
        .free
        .checked_add(release.gpu_count)
        .ok_or(EstimateError::Overflow)?;
    Ok(())
}

fn allocate_capacity(
    nodes: &mut [NodeCapacity],
    node_id: &platform_domain::cluster::NodeId,
    resource_name: &str,
    model: &str,
    count: u16,
) -> Result<(), EstimateError> {
    let node = nodes
        .iter_mut()
        .find(|node| node.id == *node_id)
        .ok_or(EstimateError::InconsistentCapacity)?;
    let pool = node
        .accelerators
        .iter_mut()
        .find(|pool| pool.resource_name == resource_name && pool.model == model)
        .ok_or(EstimateError::InconsistentCapacity)?;
    if pool.free < count || node.free < count {
        return Err(EstimateError::InconsistentCapacity);
    }
    pool.allocated += count;
    pool.free -= count;
    node.allocated += count;
    node.free -= count;
    Ok(())
}

fn release_pool(pool: &mut AcceleratorCapacity, count: u16) -> Result<(), EstimateError> {
    pool.allocated = pool
        .allocated
        .checked_sub(count)
        .ok_or(EstimateError::InconsistentCapacity)?;
    pool.free = pool
        .free
        .checked_add(count)
        .ok_or(EstimateError::Overflow)?;
    Ok(())
}

use platform_domain::{
    cluster::{AcceleratorCapacity, NodeCapacity},
    task::{EstimateConfidence, QueueReason, TaskId},
};
use platform_scheduler::QueuePolicy;
use platform_scheduler::{
    GpuOrder, PlacementStrategy, SchedulingPolicy, TieBreak,
    estimator::{EstimatorSettings, RunningTaskPrediction, RuntimeSample, estimate_start_time},
    queue::QueuedTask,
};
use std::collections::BTreeMap;

fn task(queue_seq: i64, gpu_count: u16) -> QueuedTask {
    QueuedTask {
        id: TaskId::new(),
        queue_seq,
        gpu_count,
        priority: 0,
        waited_ms: 0,
        resource_name: None,
        model: None,
        min_memory_mib: None,
        required_labels: BTreeMap::new(),
        runtime_estimate_ms: None,
        transient_contention: false,
    }
}

fn node(
    name: &str,
    resource_name: &str,
    model: &str,
    total: u16,
    allocated: u16,
    labels: &[(&str, &str)],
) -> NodeCapacity {
    NodeCapacity {
        id: name.parse().unwrap(),
        available: true,
        total,
        allocated,
        free: total - allocated,
        labels: labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        accelerators: vec![AcceleratorCapacity {
            resource_name: resource_name.to_owned(),
            model: model.to_owned(),
            memory_mib: Some(80_000),
            total,
            allocated,
            free: total - allocated,
        }],
        location: None,
    }
}

fn policy(queue: QueuePolicy) -> SchedulingPolicy {
    SchedulingPolicy {
        placement: PlacementStrategy::BestFit,
        tie_break: TieBreak::NameAsc,
        queue,
        gpu_order: GpuOrder::LowestFirst,
        priority_aging_interval_ms: 10,
        max_backfill_wait_ms: 100,
    }
}

fn settings() -> EstimatorSettings {
    EstimatorSettings {
        min_history_samples: 3,
        history_limit: 20,
        fallback_runtime_ms: 10_000,
        timed_execution_ms: None,
    }
}

#[test]
fn identifies_no_single_node_fit_without_combining_nodes() {
    let target = task(1, 3);
    let estimate = estimate_start_time(
        target.id,
        &[target],
        &[
            node("node-a", "gpu", "A100", 2, 0, &[]),
            node("node-b", "gpu", "A100", 2, 0, &[]),
        ],
        &[],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::NoSingleNodeFit);
    assert_eq!(estimate.estimated_start_in_ms, None);
}

#[test]
fn heterogeneous_models_are_not_combined_into_a_single_node_fit() {
    let target = task(1, 3);
    let estimate = estimate_start_time(
        target.id,
        &[target],
        &[
            node("node-a", "gpu", "A100", 2, 0, &[]),
            node("node-b", "gpu", "H100", 2, 0, &[]),
        ],
        &[],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::NoSingleNodeFit);
    assert_eq!(estimate.estimated_start_in_ms, None);
}

#[test]
fn identifies_an_unavailable_requested_accelerator_model() {
    let mut target = task(1, 1);
    target.resource_name = Some("gpu".into());
    target.model = Some("H100".into());
    let estimate = estimate_start_time(
        target.id,
        &[target],
        &[node("node-a", "gpu", "A100", 2, 0, &[])],
        &[],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::ResourceOrModelUnavailable);
}

#[test]
fn identifies_node_constraint_mismatch_for_matching_gpu_inventory() {
    let mut target = task(1, 1);
    target.resource_name = Some("gpu".into());
    target.model = Some("A100".into());
    target.required_labels = BTreeMap::from([("zone".into(), "east".into())]);
    let estimate = estimate_start_time(
        target.id,
        &[target],
        &[node("node-a", "gpu", "A100", 2, 0, &[("zone", "west")])],
        &[],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::NodeConstraintMismatch);
}

#[test]
fn reports_strict_fifo_policy_blocking_when_a_later_task_would_fit() {
    let head = task(1, 4);
    let target = task(2, 1);
    let estimate = estimate_start_time(
        target.id,
        &[head, target.clone()],
        &[node("node-a", "gpu", "A100", 2, 0, &[])],
        &[],
        &[],
        policy(QueuePolicy::StrictFifo),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::QueuePolicyBlocked);
    assert_eq!(estimate.estimated_start_in_ms, None);
}

#[test]
fn aged_backfill_reservation_waits_for_the_reserved_large_task() {
    let mut head = task(1, 4);
    head.waited_ms = 100;
    head.runtime_estimate_ms = Some(10_000);
    let target = task(2, 1);
    let estimate = estimate_start_time(
        target.id,
        &[head, target.clone()],
        &[node("node-a", "gpu", "A100", 4, 2, &[])],
        &[RunningTaskPrediction {
            node_id: "node-a".parse().unwrap(),
            resource_name: "gpu".into(),
            model: "A100".into(),
            gpu_count: 2,
            elapsed_ms: 0,
            runtime_estimate_ms: Some(5_000),
        }],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::QueuePolicyBlocked);
    assert_eq!(estimate.estimated_start_in_ms, Some(15_000));
}

#[test]
fn priority_aging_changes_the_replayed_start_order() {
    let mut target = task(1, 1);
    target.waited_ms = 120;
    let mut newer = task(2, 1);
    newer.priority = 1;
    let estimate = estimate_start_time(
        target.id,
        &[target.clone(), newer],
        &[node("node-a", "gpu", "A100", 1, 1, &[])],
        &[RunningTaskPrediction {
            node_id: "node-a".parse().unwrap(),
            resource_name: "gpu".into(),
            model: "A100".into(),
            gpu_count: 1,
            elapsed_ms: 0,
            runtime_estimate_ms: Some(5_000),
        }],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.estimated_start_in_ms, Some(5_000));
}

#[test]
fn unavailable_down_node_is_not_counted_as_schedulable_capacity() {
    let mut down = node("node-a", "gpu", "A100", 2, 0, &[]);
    down.available = false;
    let mut target = task(1, 1);
    target.resource_name = Some("gpu".into());
    target.model = Some("A100".into());
    let estimate = estimate_start_time(
        target.id,
        &[target],
        &[down],
        &[],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::ResourceOrModelUnavailable);
    assert_eq!(estimate.estimated_start_in_ms, None);
}

#[test]
fn uses_history_median_and_marks_history_backed_forecast_confident() {
    let target = task(1, 1);
    let samples = [100, 200, 300].map(|runtime_ms| RuntimeSample {
        resource_name: "gpu".into(),
        model: "A100".into(),
        gpu_count: 1,
        runtime_ms,
    });
    let estimate = estimate_start_time(
        target.id,
        &[target],
        &[node("node-a", "gpu", "A100", 1, 1, &[])],
        &[RunningTaskPrediction {
            node_id: "node-a".parse().unwrap(),
            resource_name: "gpu".into(),
            model: "A100".into(),
            gpu_count: 1,
            elapsed_ms: 0,
            runtime_estimate_ms: None,
        }],
        &samples,
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.estimated_start_in_ms, Some(200));
    assert_eq!(estimate.confidence, EstimateConfidence::High);
}

#[test]
fn timed_executor_duration_is_exact_while_manual_fallback_is_low_confidence() {
    let target = task(1, 1);
    let running = [RunningTaskPrediction {
        node_id: "node-a".parse().unwrap(),
        resource_name: "gpu".into(),
        model: "A100".into(),
        gpu_count: 1,
        elapsed_ms: 0,
        runtime_estimate_ms: None,
    }];
    let timed = estimate_start_time(
        target.id,
        std::slice::from_ref(&target),
        &[node("node-a", "gpu", "A100", 1, 1, &[])],
        &running,
        &[],
        policy(QueuePolicy::Backfill),
        EstimatorSettings {
            timed_execution_ms: Some(5_000),
            ..settings()
        },
    )
    .unwrap();
    assert_eq!(timed.estimated_start_in_ms, Some(5_000));
    assert_eq!(timed.confidence, EstimateConfidence::High);

    let manual = estimate_start_time(
        target.id,
        &[target],
        &[node("node-a", "gpu", "A100", 1, 1, &[])],
        &running,
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(manual.estimated_start_in_ms, Some(10_000));
    assert_eq!(manual.confidence, EstimateConfidence::Low);
}

#[test]
fn reports_transient_contention_when_a_candidate_lock_was_skipped() {
    let mut target = task(1, 1);
    target.transient_contention = true;
    let estimate = estimate_start_time(
        target.id,
        &[target],
        &[node("node-a", "gpu", "A100", 1, 0, &[])],
        &[],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    )
    .unwrap();
    assert_eq!(estimate.reason, QueueReason::TransientContention);
    assert_eq!(estimate.estimated_start_in_ms, Some(0));
}

#[test]
fn rejects_wait_time_overflow_during_queue_replay() {
    let mut target = task(1, 1);
    target.waited_ms = u64::MAX;
    let result = estimate_start_time(
        target.id,
        &[target],
        &[node("node-a", "gpu", "A100", 1, 1, &[])],
        &[RunningTaskPrediction {
            node_id: "node-a".parse().unwrap(),
            resource_name: "gpu".into(),
            model: "A100".into(),
            gpu_count: 1,
            elapsed_ms: 0,
            runtime_estimate_ms: Some(1),
        }],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    );
    assert_eq!(
        result,
        Err(platform_scheduler::estimator::EstimateError::Overflow)
    );
}

#[test]
fn rejects_predicted_release_time_overflow() {
    let mut blocker = task(1, 4);
    blocker.waited_ms = 100;
    blocker.runtime_estimate_ms = Some(u64::MAX);
    let target = task(2, 1);
    let result = estimate_start_time(
        target.id,
        &[blocker, target.clone()],
        &[node("node-a", "gpu", "A100", 4, 2, &[])],
        &[RunningTaskPrediction {
            node_id: "node-a".parse().unwrap(),
            resource_name: "gpu".into(),
            model: "A100".into(),
            gpu_count: 2,
            elapsed_ms: 0,
            runtime_estimate_ms: Some(1),
        }],
        &[],
        policy(QueuePolicy::Backfill),
        settings(),
    );
    assert_eq!(
        result,
        Err(platform_scheduler::estimator::EstimateError::Overflow)
    );
}

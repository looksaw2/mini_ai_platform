use std::collections::BTreeMap;
use std::{fmt, str::FromStr};

use uuid::Uuid;

use super::cluster::NodeId;

/// Largest whole-card allocation the platform accepts.
pub const MAX_GPU_COUNT: u16 = 32_767;
pub const MAX_RUNTIME_ESTIMATE_MS: u64 = 2_147_483_647;
pub const MIN_TASK_PRIORITY: i16 = -100;
pub const MAX_TASK_PRIORITY: i16 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId(Uuid);

impl TaskId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for TaskId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for TaskId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_id_roundtrip() {
        let first = TaskId::new();
        let encoded = first.to_string();
        assert_eq!(encoded.parse(), Ok(first));
        assert_eq!(Uuid::parse_str(&encoded).unwrap().get_version_num(), 4);
        assert_ne!(TaskId::new(), first);
        assert!("not-a-task-id".parse::<TaskId>().is_err());
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    InvalidName,
    InvalidGpuCount,
    InvalidPriority,
    InvalidAcceleratorConstraint,
    GpuRequestExceedsNode,
    InvalidRuntimeEstimate,
}

pub fn validate_runtime_estimate(value: Option<u64>) -> Result<Option<u64>, InputError> {
    if value.is_some_and(|duration| duration == 0 || duration > MAX_RUNTIME_ESTIMATE_MS) {
        return Err(InputError::InvalidRuntimeEstimate);
    }
    Ok(value)
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedSubmitFields {
    pub name: String,
    pub gpu_count: i64,
}

pub fn validate_fields(name: &str, gpu_count: i64) -> Result<CheckedSubmitFields, InputError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(InputError::InvalidName);
    }
    if gpu_count <= 0 {
        return Err(InputError::InvalidGpuCount);
    }
    Ok(CheckedSubmitFields {
        name: name.into(),
        gpu_count,
    })
}

#[cfg(test)]
mod field_tests {
    use super::*;

    #[test]
    fn validate_submit_fields_normalizes_name() {
        assert_eq!(
            validate_fields("  训练模型  ", 4),
            Ok(CheckedSubmitFields {
                name: "训练模型".into(),
                gpu_count: 4
            })
        );
    }

    #[test]
    fn validate_submit_fields_checks_name_before_count() {
        assert_eq!(
            validate_fields(" \u{3000}", 0),
            Err(InputError::InvalidName)
        );
    }

    #[test]
    fn validate_submit_fields_rejects_nonpositive_count() {
        for count in [0, -1, i64::MIN] {
            assert_eq!(
                validate_fields("任务", count),
                Err(InputError::InvalidGpuCount)
            );
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValidatedSubmit {
    pub name: String,
    pub gpu_count: u16,
    pub priority: i16,
    pub accelerator: AcceleratorRequest,
    pub retry_on_node_failure: bool,
    pub runtime_estimate_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueReason {
    NoSingleNodeFit,
    ResourceOrModelUnavailable,
    NodeConstraintMismatch,
    QueuePolicyBlocked,
    TransientContention,
}

impl QueueReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoSingleNodeFit => "NO_SINGLE_NODE_FIT",
            Self::ResourceOrModelUnavailable => "RESOURCE_OR_MODEL_UNAVAILABLE",
            Self::NodeConstraintMismatch => "NODE_CONSTRAINT_MISMATCH",
            Self::QueuePolicyBlocked => "QUEUE_POLICY_BLOCKED",
            Self::TransientContention => "TRANSIENT_CONTENTION",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EstimateConfidence {
    Low,
    Medium,
    High,
}

impl EstimateConfidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueEstimate {
    pub reason: QueueReason,
    pub estimated_start_in_ms: Option<u64>,
    pub confidence: EstimateConfidence,
    pub fallback_runtime_used: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcceleratorRequest {
    pub resource_name: Option<String>,
    pub model: Option<String>,
    pub min_memory_mib: Option<u32>,
    pub required_labels: BTreeMap<String, String>,
}

pub fn validate_submit(
    name: &str,
    gpu_count: i64,
    max_node_capacity: u16,
) -> Result<ValidatedSubmit, InputError> {
    validate_submit_with_priority(name, gpu_count, max_node_capacity, 0)
}

pub fn validate_submit_with_priority(
    name: &str,
    gpu_count: i64,
    max_node_capacity: u16,
    priority: i64,
) -> Result<ValidatedSubmit, InputError> {
    validate_submit_with_accelerator(
        name,
        gpu_count,
        max_node_capacity,
        priority,
        AcceleratorRequest::default(),
    )
}

pub fn validate_submit_with_accelerator(
    name: &str,
    gpu_count: i64,
    max_node_capacity: u16,
    priority: i64,
    mut accelerator: AcceleratorRequest,
) -> Result<ValidatedSubmit, InputError> {
    let checked = validate_fields(name, gpu_count)?;
    if !(i64::from(MIN_TASK_PRIORITY)..=i64::from(MAX_TASK_PRIORITY)).contains(&priority) {
        return Err(InputError::InvalidPriority);
    }
    if accelerator
        .resource_name
        .as_ref()
        .is_some_and(|resource| !valid_resource_name(resource.trim()))
        || accelerator.model.as_ref().is_some_and(|model| {
            let model = model.trim();
            model.is_empty() || model.len() > 128 || model.chars().any(char::is_control)
        })
        || accelerator.min_memory_mib == Some(0)
        || accelerator.required_labels.len() > 64
        || accelerator.required_labels.iter().any(|(key, value)| {
            !valid_label_key(key) || value.len() > 63 || !valid_label_value(value)
        })
    {
        return Err(InputError::InvalidAcceleratorConstraint);
    }
    accelerator.resource_name = accelerator
        .resource_name
        .map(|resource| resource.trim().to_owned());
    accelerator.model = accelerator.model.map(|model| model.trim().to_owned());
    if checked.gpu_count > i64::from(max_node_capacity) {
        return Err(InputError::GpuRequestExceedsNode);
    }
    Ok(ValidatedSubmit {
        name: checked.name,
        gpu_count: checked.gpu_count as u16,
        priority: priority as i16,
        accelerator,
        retry_on_node_failure: false,
        runtime_estimate_ms: None,
    })
}

fn valid_resource_name(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 || value.starts_with('/') || value.ends_with('/') {
        return false;
    }
    let mut parts = value.split('/');
    let first = parts.next().unwrap_or_default();
    let second = parts.next();
    if parts.next().is_some() || (second.is_some() && second.unwrap_or_default().is_empty()) {
        return false;
    }
    let valid_segment = |segment: &str| {
        !segment.is_empty()
            && segment.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'-' | b'_')
            })
    };
    if second.is_some() {
        first
            .split('.')
            .all(|part| !part.is_empty() && valid_segment(part))
            && valid_segment(second.unwrap_or_default())
    } else {
        valid_segment(first)
    }
}

fn valid_label_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 253 {
        return false;
    }
    let (prefix, name) = key.rsplit_once('/').unwrap_or(("", key));
    if name.is_empty() || name.len() > 63 || !valid_label_value(name) {
        return false;
    }
    prefix.is_empty()
        || (prefix.len() <= 253
            && prefix.split('.').all(|part| {
                !part.is_empty()
                    && part.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            }))
}

fn valid_label_value(value: &str) -> bool {
    value.is_empty()
        || (value.len() <= 63
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')))
}

#[cfg(test)]
mod submit_tests {
    use super::*;

    #[test]
    fn validate_single_node_limit_accepts_exact_capacity() {
        assert_eq!(
            validate_submit(" 任务 ", 4, 4),
            Ok(ValidatedSubmit {
                name: "任务".into(),
                gpu_count: 4,
                priority: 0,
                accelerator: AcceleratorRequest::default(),
                retry_on_node_failure: false,
                runtime_estimate_ms: None,
            })
        );
    }

    #[test]
    fn validate_single_node_limit_rejects_large_requests() {
        for count in [5, 6, 65_540, i64::MAX] {
            assert_eq!(
                validate_submit("任务", count, 4),
                Err(InputError::GpuRequestExceedsNode)
            );
        }
        assert_eq!(
            validate_submit("任务", 3, 2),
            Err(InputError::GpuRequestExceedsNode)
        );
    }

    #[test]
    fn priority_range_is_validated() {
        for priority in [-100, -1, 0, 1, 100] {
            let submit = validate_submit_with_priority("任务", 1, 4, priority).unwrap();
            assert_eq!(i64::from(submit.priority), priority);
        }
        for priority in [i64::MIN, -101, 101, i64::MAX] {
            assert_eq!(
                validate_submit_with_priority("任务", 1, 4, priority),
                Err(InputError::InvalidPriority)
            );
        }
    }

    #[test]
    fn accelerator_constraints_are_validated_and_normalized() {
        let request = AcceleratorRequest {
            resource_name: Some(" vendor.test/gpu ".into()),
            model: Some(" A100 ".into()),
            min_memory_mib: Some(64_000),
            required_labels: BTreeMap::from([("zone".into(), "east".into())]),
        };
        let validated = validate_submit_with_accelerator("train", 2, 4, 0, request).unwrap();
        assert_eq!(
            validated.accelerator.resource_name.as_deref(),
            Some("vendor.test/gpu")
        );
        assert_eq!(validated.accelerator.model.as_deref(), Some("A100"));
        assert_eq!(validated.accelerator.min_memory_mib, Some(64_000));
        assert_eq!(validated.accelerator.required_labels["zone"], "east");

        for request in [
            AcceleratorRequest {
                resource_name: Some("bad resource".into()),
                ..Default::default()
            },
            AcceleratorRequest {
                model: Some("  ".into()),
                ..Default::default()
            },
            AcceleratorRequest {
                min_memory_mib: Some(0),
                ..Default::default()
            },
            AcceleratorRequest {
                required_labels: BTreeMap::from([("zone".into(), "invalid value".into())]),
                ..Default::default()
            },
        ] {
            assert_eq!(
                validate_submit_with_accelerator("train", 1, 4, 0, request),
                Err(InputError::InvalidAcceleratorConstraint)
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Queued,
    Running,
    Completed,
    Canceled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    NodeUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishAction {
    Complete,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndDecision {
    Apply(TaskStatus),
    AlreadyApplied,
    Conflict,
}

pub fn decide_end(status: TaskStatus, action: FinishAction) -> EndDecision {
    match (status, action) {
        (TaskStatus::Queued, FinishAction::Complete) => EndDecision::Conflict,
        (TaskStatus::Queued | TaskStatus::Running, FinishAction::Cancel) => {
            EndDecision::Apply(TaskStatus::Canceled)
        }
        (TaskStatus::Running, FinishAction::Complete) => EndDecision::Apply(TaskStatus::Completed),
        (TaskStatus::Completed, FinishAction::Complete)
        | (TaskStatus::Canceled, FinishAction::Cancel) => EndDecision::AlreadyApplied,
        (TaskStatus::Completed, FinishAction::Cancel)
        | (TaskStatus::Canceled, FinishAction::Complete)
        | (TaskStatus::Failed, FinishAction::Complete)
        | (TaskStatus::Failed, FinishAction::Cancel) => EndDecision::Conflict,
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn task_transition_matrix() {
        use EndDecision::{Apply, Conflict};
        use FinishAction::{Cancel, Complete};
        use TaskStatus::{Canceled, Completed, Queued, Running};
        for (status, action, expected) in [
            (Queued, Complete, Conflict),
            (Queued, Cancel, Apply(Canceled)),
            (Running, Complete, Apply(Completed)),
            (Running, Cancel, Apply(Canceled)),
        ] {
            assert_eq!(
                decide_end(status, action),
                expected,
                "{status:?}/{action:?}"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn finished_task_decision_matrix() {
    use EndDecision::{AlreadyApplied, Conflict};
    use FinishAction::{Cancel, Complete};
    use TaskStatus::{Canceled, Completed, Failed};
    for (status, action, expected) in [
        (Completed, Complete, AlreadyApplied),
        (Completed, Cancel, Conflict),
        (Canceled, Complete, Conflict),
        (Canceled, Cancel, AlreadyApplied),
        (Failed, Complete, Conflict),
        (Failed, Cancel, Conflict),
    ] {
        assert_eq!(
            decide_end(status, action),
            expected,
            "{status:?}/{action:?}"
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: TaskId,
    pub name: String,
    pub gpu_count: u16,
    pub priority: i16,
    pub accelerator: AcceleratorRequest,
    pub queue_seq: i64,
    pub status: TaskStatus,
    pub assigned_node_id: Option<NodeId>,
    pub retry_on_node_failure: bool,
    pub attempt_count: u16,
    pub failure_reason: Option<FailureReason>,
    pub runtime_estimate_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveAllocation {
    pub task_id: TaskId,
    pub node_id: NodeId,
    pub gpu_count: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvariantError {
    InvalidTaskNode,
    UnknownNode(NodeId),
    CapacityExceeded(NodeId),
}

impl Task {
    pub fn validate_assignment(&self) -> Result<(), InvariantError> {
        match (self.status, self.assigned_node_id.as_ref()) {
            (TaskStatus::Running | TaskStatus::Completed | TaskStatus::Failed, None)
            | (TaskStatus::Queued, Some(_)) => Err(InvariantError::InvalidTaskNode),
            _ => Ok(()),
        }
    }

    pub fn current_node(&self) -> Option<NodeId> {
        if self.status == TaskStatus::Running {
            self.assigned_node_id.clone()
        } else {
            None
        }
    }

    pub fn active_allocation(&self) -> Option<ActiveAllocation> {
        self.current_node().map(|node_id| ActiveAllocation {
            task_id: self.id,
            node_id,
            gpu_count: self.gpu_count,
        })
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::*;

    fn task(status: TaskStatus, assigned_node_id: Option<NodeId>) -> Task {
        Task {
            id: TaskId::new(),
            name: "训练".into(),
            gpu_count: 4,
            priority: 0,
            accelerator: AcceleratorRequest::default(),
            queue_seq: 1,
            status,
            assigned_node_id,
            retry_on_node_failure: false,
            attempt_count: 0,
            failure_reason: None,
            runtime_estimate_ms: None,
        }
    }

    #[test]
    fn running_has_one_full_allocation() {
        let mut task = task(TaskStatus::Running, Some(NodeId::A));
        assert_eq!(task.validate_assignment(), Ok(()));
        assert_eq!(
            task.active_allocation(),
            Some(ActiveAllocation {
                task_id: task.id,
                node_id: NodeId::A,
                gpu_count: 4
            })
        );
        task.status = TaskStatus::Completed;
        assert_eq!(task.validate_assignment(), Ok(()));
        assert_eq!(task.current_node(), None);
        assert_eq!(task.active_allocation(), None);
        assert_eq!(task.assigned_node_id, Some(NodeId::A));
    }

    #[test]
    fn invalid_allocation_fails_for_status_node_mismatch() {
        for (status, node) in [
            (TaskStatus::Running, None),
            (TaskStatus::Completed, None),
            (TaskStatus::Queued, Some(NodeId::A)),
        ] {
            assert_eq!(
                task(status, node).validate_assignment(),
                Err(InvariantError::InvalidTaskNode)
            );
        }
    }

    #[test]
    fn canceled_never_projects_an_active_allocation() {
        for node in [None, Some(NodeId::B)] {
            let task = task(TaskStatus::Canceled, node);
            assert_eq!(task.validate_assignment(), Ok(()));
            assert_eq!(task.active_allocation(), None);
        }
    }
}

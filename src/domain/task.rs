use std::{fmt, str::FromStr};

use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId(Uuid);

impl TaskId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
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
    GpuRequestExceedsNode,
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
}

pub fn validate_submit(
    name: &str,
    gpu_count: i64,
    max_node_capacity: u16,
) -> Result<ValidatedSubmit, InputError> {
    let checked = validate_fields(name, gpu_count)?;
    if checked.gpu_count > i64::from(max_node_capacity) {
        return Err(InputError::GpuRequestExceedsNode);
    }
    Ok(ValidatedSubmit {
        name: checked.name,
        gpu_count: checked.gpu_count as u16,
    })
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
                gpu_count: 4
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Queued,
    Running,
    Completed,
    Canceled,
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
        | (TaskStatus::Canceled, FinishAction::Complete) => EndDecision::Conflict,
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
    use TaskStatus::{Canceled, Completed};
    for (status, action, expected) in [
        (Completed, Complete, AlreadyApplied),
        (Completed, Cancel, Conflict),
        (Canceled, Complete, Conflict),
        (Canceled, Cancel, AlreadyApplied),
    ] {
        assert_eq!(
            decide_end(status, action),
            expected,
            "{status:?}/{action:?}"
        );
    }
}

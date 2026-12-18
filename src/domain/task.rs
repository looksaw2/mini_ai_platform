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

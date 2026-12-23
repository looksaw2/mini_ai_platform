use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use platform_domain::task::{QueueEstimate, Task, TaskStatus};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskSortField {
    CreatedAt,
    Priority,
    GpuCount,
    Status,
    Name,
}

impl TaskSortField {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "created_at" => Some(Self::CreatedAt),
            "priority" => Some(Self::Priority),
            "gpu_count" => Some(Self::GpuCount),
            "status" => Some(Self::Status),
            "name" => Some(Self::Name),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CreatedAt => "created_at",
            Self::Priority => "priority",
            Self::GpuCount => "gpu_count",
            Self::Status => "status",
            Self::Name => "name",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskSortOrder {
    Asc,
    Desc,
}

impl TaskSortOrder {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "asc" => Some(Self::Asc),
            "desc" => Some(Self::Desc),
            _ => None,
        }
    }

    pub const fn comparison(self) -> &'static str {
        match self {
            Self::Asc => ">",
            Self::Desc => "<",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum TaskCursorValue {
    TimestampMicros(i64),
    Integer(i64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCursor {
    pub version: u8,
    pub sort: TaskSortField,
    pub order: TaskSortOrder,
    pub value: TaskCursorValue,
    pub id: Uuid,
    filter_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidTaskCursor;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskListQuery {
    pub status: Option<String>,
    pub name: Option<String>,
    pub node_id: Option<String>,
    pub resource_name: Option<String>,
    pub model: Option<String>,
    pub created_after_ms: Option<i64>,
    pub created_before_ms: Option<i64>,
    pub sort: TaskSortField,
    pub order: TaskSortOrder,
    pub limit: u16,
    pub cursor: Option<String>,
}

impl TaskListQuery {
    pub fn decode_cursor(&self) -> Result<Option<TaskCursor>, InvalidTaskCursor> {
        let Some(encoded) = self.cursor.as_deref() else {
            return Ok(None);
        };
        if encoded.is_empty() || encoded.len() > 1024 {
            return Err(InvalidTaskCursor);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| InvalidTaskCursor)?;
        let cursor = serde_json::from_slice::<TaskCursor>(&bytes).map_err(|_| InvalidTaskCursor)?;
        if cursor.version != 1
            || cursor.sort != self.sort
            || cursor.order != self.order
            || cursor.filter_key != self.filter_key()
            || !cursor.value_matches_sort()
        {
            return Err(InvalidTaskCursor);
        }
        Ok(Some(cursor))
    }

    pub fn encode_cursor(&self, value: TaskCursorValue, id: Uuid) -> String {
        let cursor = TaskCursor {
            version: 1,
            sort: self.sort,
            order: self.order,
            value,
            id,
            filter_key: self.filter_key(),
        };
        URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&cursor).expect("cursor serialization is infallible"))
    }

    fn filter_key(&self) -> String {
        serde_json::to_string(&(
            &self.status,
            &self.name,
            &self.node_id,
            &self.resource_name,
            &self.model,
            self.created_after_ms,
            self.created_before_ms,
        ))
        .expect("filter serialization is infallible")
    }
}

impl TaskCursor {
    fn value_matches_sort(&self) -> bool {
        match (self.sort, &self.value) {
            (TaskSortField::CreatedAt, TaskCursorValue::TimestampMicros(_))
            | (TaskSortField::Priority | TaskSortField::GpuCount, TaskCursorValue::Integer(_)) => {
                true
            }
            (TaskSortField::Name | TaskSortField::Status, TaskCursorValue::Text(value)) => {
                !value.is_empty() && value.len() <= 256
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TaskListItem {
    pub task: Task,
    pub created_at_ms: i64,
    pub queue_estimate: Option<QueueEstimate>,
}

#[derive(Debug, Clone)]
pub struct TaskListPage {
    pub items: Vec<TaskListItem>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TaskAllocation {
    pub node_id: Option<String>,
    pub resource_name: Option<String>,
    pub model: Option<String>,
    pub gpu_indices: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct TaskAttempt {
    pub attempt: u16,
    pub node_id: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub status: TaskStatus,
}

#[derive(Debug, Clone)]
pub struct TaskTransition {
    pub from_status: Option<TaskStatus>,
    pub to_status: TaskStatus,
    pub changed_at_ms: i64,
    pub node_id: Option<String>,
    pub attempt: u16,
    pub failure_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TaskDetail {
    pub item: TaskListItem,
    pub allocation: TaskAllocation,
    pub attempts: Vec<TaskAttempt>,
    pub transitions: Vec<TaskTransition>,
}

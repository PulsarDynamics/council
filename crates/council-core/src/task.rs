//! Task board types.
//!
//! A `Task` is a unit of work tracked per session. The orchestrator owns
//! the canonical state in Redis; agents interact with the board by sending
//! `TaskCommand`s on `council:tasks:commands`, and listen for resulting
//! `task_*` events on `council:events`.
//!
//! See `docs/TASK_BOARD.md` for the full design.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Wire-contract version. Bumped when event kinds or task shapes change.
/// v1 = 14 event kinds. v2 = 20 (task_*). v3 = 29 (workflow/interrupt/artifact/knowledge).
pub const WIRE_CONTRACT_VERSION: u32 = 3;

/// A task on the per-session board. Carries the full snapshot in every
/// `task_*` event so consumers don't have to round-trip Redis to render.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: Uuid,
    pub session_id: Uuid,
    pub title: String,
    pub description: String,
    pub status: TaskStatus,
    pub created_by: String,
    pub owner: Option<String>,
    pub depends_on: Vec<Uuid>,
    pub metadata: serde_json::Value,
    pub output: Option<serde_json::Value>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub claimed_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Claimed,
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => Self::Pending,
            "claimed" => Self::Claimed,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    /// Whether this status is terminal (no further transitions allowed
    /// without an explicit `cancel`).
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// What an agent sends to update a task. All fields optional — only the
/// ones set are applied. The orchestrator rejects writes from non-owners
/// unless the field is metadata (which is open to any agent on the board).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl TaskPatch {
    /// Names of the fields actually being changed. Used by `task_updated`
    /// event payloads so the UI can do targeted re-renders.
    pub fn changed_fields(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.status.is_some() {
            out.push("status".into());
        }
        if self.metadata.is_some() {
            out.push("metadata".into());
        }
        if self.description.is_some() {
            out.push("description".into());
        }
        out
    }
}

// ---------------- commands ----------------

/// What an agent publishes on `council:tasks:commands`. The orchestrator
/// validates each command, applies it atomically to Redis, and emits the
/// corresponding `task_*` state event on `council:events`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskCommand {
    CreateTask {
        session_id: Uuid,
        title: String,
        #[serde(default)]
        description: String,
        created_by: String,
        #[serde(default)]
        depends_on: Vec<Uuid>,
        #[serde(default)]
        metadata: serde_json::Value,
    },
    ClaimTask {
        session_id: Uuid,
        task_id: Uuid,
        agent: String,
    },
    UpdateTask {
        session_id: Uuid,
        task_id: Uuid,
        agent: String,
        patch: TaskPatch,
    },
    CompleteTask {
        session_id: Uuid,
        task_id: Uuid,
        agent: String,
        output: serde_json::Value,
    },
    FailTask {
        session_id: Uuid,
        task_id: Uuid,
        agent: String,
        error: String,
    },
    CancelTask {
        session_id: Uuid,
        task_id: Uuid,
        agent: String,
        reason: String,
    },
}

impl TaskCommand {
    pub fn session_id(&self) -> Uuid {
        match self {
            Self::CreateTask { session_id, .. }
            | Self::ClaimTask { session_id, .. }
            | Self::UpdateTask { session_id, .. }
            | Self::CompleteTask { session_id, .. }
            | Self::FailTask { session_id, .. }
            | Self::CancelTask { session_id, .. } => *session_id,
        }
    }
}

/// Envelope on the `council:tasks:commands` channel. Mirrors the
/// `ControlEnvelope` shape so the orchestrator can use the same parsing
/// helpers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskCommandEnvelope {
    pub command: TaskCommand,
}

impl TaskCommandEnvelope {
    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_status_roundtrips() {
        for s in [
            TaskStatus::Pending,
            TaskStatus::Claimed,
            TaskStatus::InProgress,
            TaskStatus::Completed,
            TaskStatus::Failed,
            TaskStatus::Cancelled,
        ] {
            assert_eq!(TaskStatus::parse(s.as_str()), Some(s));
        }
        assert_eq!(TaskStatus::parse("nope"), None);
    }

    #[test]
    fn task_command_envelope_roundtrips() {
        let cmd = TaskCommand::CreateTask {
            session_id: Uuid::new_v4(),
            title: "wire up the board".into(),
            description: "follow docs/TASK_BOARD.md".into(),
            created_by: "planner".into(),
            depends_on: vec![],
            metadata: serde_json::json!({"priority": "high"}),
        };
        let env = TaskCommandEnvelope { command: cmd };
        let bytes = env.encode().unwrap();
        let back = TaskCommandEnvelope::decode(&bytes).unwrap();
        match back.command {
            TaskCommand::CreateTask {
                title, created_by, ..
            } => {
                assert_eq!(title, "wire up the board");
                assert_eq!(created_by, "planner");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn patch_changed_fields_lists_only_set() {
        let p = TaskPatch {
            status: Some(TaskStatus::InProgress),
            metadata: None,
            description: Some("updated".into()),
        };
        let fields = p.changed_fields();
        assert!(fields.contains(&"status".to_string()));
        assert!(fields.contains(&"description".to_string()));
        assert!(!fields.contains(&"metadata".to_string()));
    }
}

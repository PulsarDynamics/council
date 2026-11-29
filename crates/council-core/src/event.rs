//! The wire-contract event enum. Twenty-nine kinds as of WIRE_CONTRACT_VERSION 3
//! (workflow, HITL interrupt, artifact, and knowledge events add nine). Every event
//! has a stable `id` (UUID v4), a `session_id` it belongs to, an ISO-8601 `timestamp`,
//! and a `kind` discriminator. Adding a new event kind is a breaking change to the wire
//! contract — bump `WIRE_CONTRACT_VERSION` (in `task.rs`) and update the
//! desktop UI formatters in `crates/council-desktop/src/views/mod.rs` in the same PR.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::task::Task;
use crate::workflow::{ArtifactKind, InterruptKind, WorkflowStage};

pub type EventId = Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: EventId,
    pub session_id: Uuid,
    pub kind: EventKind,
    pub timestamp: DateTime<Utc>,
}

impl Event {
    pub fn new(session_id: Uuid, kind: EventKind) -> Self {
        Self {
            id: Uuid::new_v4(),
            session_id,
            kind,
            timestamp: Utc::now(),
        }
    }
}

/// The 29 event kinds that flow over Redis pub/sub and over the WebSocket to the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    /// A message from the human user.
    UserMessage { content: String },
    /// A message emitted by an agent into the conversation.
    AgentMessage { agent: String, content: String },
    /// An incremental text delta from a streaming agent response. The
    /// final, fully-assembled message is still published as an
    /// `AgentMessage` for persistence and non-streaming consumers.
    /// The UI should append the delta to its in-progress buffer for
    /// the (session_id, agent) pair keyed by the surrounding `Event`.
    AgentMessageDelta { agent: String, delta: String },
    /// An agent's intermediate reasoning (shown collapsed in the UI by default).
    AgentThinking { agent: String, content: String },
    /// An agent invoked a tool.
    ToolCall {
        agent: String,
        tool: String,
        args: serde_json::Value,
    },
    /// Result of a tool invocation.
    ToolResult {
        agent: String,
        tool: String,
        result: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A file was created, modified, or deleted.
    FileChange {
        path: String,
        kind: FileChangeKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
    },
    /// Lifecycle status of an agent process.
    AgentStatus {
        agent: String,
        status: AgentLifecycle,
    },
    /// An LLM call was made (token usage + duration for observability).
    LlmCall {
        agent: String,
        model: String,
        prompt_tokens: u32,
        completion_tokens: u32,
        duration_ms: u64,
    },
    /// System-level message (startup, shutdown, config changes, etc.).
    System { message: String },
    /// A new session was created with a goal.
    SessionCreated { goal: String },
    /// A session completed (with a human-readable summary).
    SessionCompleted { summary: String },
    /// A session was cancelled — by the user, or by the system
    /// (e.g. max iterations hit). The reason is for display; the
    /// canonical state is that the session is no longer running.
    SessionCancelled { reason: String },
    /// An error occurred somewhere in the system.
    Error { source: String, message: String },
    // ----- task board (added in WIRE_CONTRACT_VERSION 2) -----
    /// A task was created on the session's board. Full task snapshot.
    TaskCreated { task: Task },
    /// A task was claimed (owner assigned). Full task snapshot.
    TaskClaimed { task: Task },
    /// A task was patched (status / metadata / description changed).
    /// `changes` lists the field names that were touched so the UI can
    /// do targeted re-renders.
    TaskUpdated { task: Task, changes: Vec<String> },
    /// A task was completed. Full task snapshot; `output` is in `task.output`.
    TaskCompleted { task: Task },
    /// A task was marked failed. `error` is in `task.error`.
    TaskFailed { task: Task },
    /// A task was cancelled. `error` field on the task carries the reason.
    TaskCancelled { task: Task },
    // ----- workflow, HITL, artifacts, knowledge (added in WIRE_CONTRACT_VERSION 3) -----
    /// A durable workflow run started.
    WorkflowStarted {
        run_id: Uuid,
        project_id: Uuid,
        template: String,
        idea: String,
    },
    /// The workflow engine assigned an executable stage to its subscribed agent(s).
    WorkflowStageAssigned {
        run_id: Uuid,
        project_id: Uuid,
        stage: WorkflowStage,
        input: serde_json::Value,
    },
    /// A durable workflow transitioned between stages.
    WorkflowStageChanged {
        run_id: Uuid,
        from_stage: WorkflowStage,
        to_stage: WorkflowStage,
        retry_count: u32,
    },
    /// A durable workflow completed successfully.
    WorkflowCompleted { run_id: Uuid, summary: String },
    /// A durable workflow failed at `stage`.
    WorkflowFailed {
        run_id: Uuid,
        stage: WorkflowStage,
        error: String,
    },
    /// A human-in-the-loop interrupt was created and awaits resolution.
    InterruptRequested {
        interrupt_id: Uuid,
        run_id: Uuid,
        kind: InterruptKind,
        payload: serde_json::Value,
    },
    /// A pending human-in-the-loop interrupt was resolved by an operator.
    InterruptResolved {
        interrupt_id: Uuid,
        run_id: Uuid,
        kind: InterruptKind,
        decision: serde_json::Value,
    },
    /// A versioned workflow artifact was stored in PostgreSQL.
    ArtifactCreated {
        artifact_id: Uuid,
        run_id: Uuid,
        kind: ArtifactKind,
        version: i32,
        title: String,
        created_by: String,
    },
    /// A document or artifact was chunked and indexed into Qdrant.
    KnowledgeIndexed {
        doc_id: Uuid,
        collection: String,
        source_uri: String,
        chunk_count: usize,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    Created,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycle {
    Started,
    Idle,
    Working,
    Stopped,
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_roundtrips_through_json() {
        let event = Event::new(
            Uuid::new_v4(),
            EventKind::UserMessage {
                content: "hello".into(),
            },
        );
        let json = serde_json::to_string(&event).unwrap();
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(event.id, back.id);
        assert_eq!(event.session_id, back.session_id);
    }

    #[test]
    fn event_kind_uses_snake_case_tag() {
        let event = Event::new(
            Uuid::new_v4(),
            EventKind::AgentMessage {
                agent: "planner".into(),
                content: "hi".into(),
            },
        );
        let v: serde_json::Value = serde_json::to_value(&event).unwrap();
        assert_eq!(v["kind"]["type"], "agent_message");
    }

    #[test]
    fn v3_workflow_events_use_snake_case_tags_and_roundtrip() {
        let session_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let project_id = Uuid::new_v4();
        let interrupt_id = Uuid::new_v4();
        let artifact_id = Uuid::new_v4();
        let doc_id = Uuid::new_v4();

        let cases = vec![
            (
                "workflow_started",
                EventKind::WorkflowStarted {
                    run_id,
                    project_id,
                    template: "ai_company".into(),
                    idea: "SaaS billing".into(),
                },
            ),
            (
                "workflow_stage_assigned",
                EventKind::WorkflowStageAssigned {
                    run_id,
                    project_id,
                    stage: WorkflowStage::MarketResearch,
                    input: serde_json::json!({ "idea": "SaaS billing" }),
                },
            ),
            (
                "workflow_stage_changed",
                EventKind::WorkflowStageChanged {
                    run_id,
                    from_stage: WorkflowStage::MarketResearch,
                    to_stage: WorkflowStage::PrdPlanner,
                    retry_count: 0,
                },
            ),
            (
                "workflow_completed",
                EventKind::WorkflowCompleted {
                    run_id,
                    summary: "All checks passed".into(),
                },
            ),
            (
                "workflow_failed",
                EventKind::WorkflowFailed {
                    run_id,
                    stage: WorkflowStage::QaRunner,
                    error: "build failed".into(),
                },
            ),
            (
                "interrupt_requested",
                EventKind::InterruptRequested {
                    interrupt_id,
                    run_id,
                    kind: InterruptKind::PrdReview,
                    payload: serde_json::json!({ "prd_markdown": "# PRD" }),
                },
            ),
            (
                "interrupt_resolved",
                EventKind::InterruptResolved {
                    interrupt_id,
                    run_id,
                    kind: InterruptKind::PrdReview,
                    decision: serde_json::json!({ "approved": true }),
                },
            ),
            (
                "artifact_created",
                EventKind::ArtifactCreated {
                    artifact_id,
                    run_id,
                    kind: ArtifactKind::Prd,
                    version: 1,
                    title: "Core PRD".into(),
                    created_by: "prd_planner".into(),
                },
            ),
            (
                "knowledge_indexed",
                EventKind::KnowledgeIndexed {
                    doc_id,
                    collection: "project_1".into(),
                    source_uri: "artifact://prd/v1".into(),
                    chunk_count: 4,
                },
            ),
        ];

        for (expected_tag, kind) in cases {
            let ev = Event::new(session_id, kind);
            let val = serde_json::to_value(&ev).unwrap();
            assert_eq!(val["kind"]["type"], expected_tag);
            let back: Event = serde_json::from_value(val).unwrap();
            assert_eq!(back.id, ev.id);
        }
    }
}

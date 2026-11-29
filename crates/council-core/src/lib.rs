//! `council-core` — shared types for the Council orchestrator and agent processes.
//!
//! Anything that crosses a process boundary (orchestrator ↔ agent, agent ↔ UI over
//! WebSocket, or agent ↔ agent over Redis pub/sub) is defined here so the wire
//! contract has a single source of truth.

pub mod agent;
pub mod board_store;
pub mod bus;
pub mod config;
pub mod control;
pub mod error;
pub mod event;
pub mod providers;
pub mod session;
pub mod task;
pub mod tool;
pub mod workflow;

pub use agent::{AgentSpec, ModelConfig, PromptConfig, SandboxConfig, SandboxNetwork, ToolsConfig};
pub use board_store::{BoardError, BoardStore};
pub use bus::{channels, EventEnvelope, EVENTS_CHANNEL, TASKS_COMMANDS_CHANNEL};
pub use control::{ControlEnvelope, ControlEvent, CONTROL_CHANNEL};
pub use error::{CoreError, Result};
pub use event::{AgentLifecycle, Event, EventId, EventKind, FileChangeKind};
pub use providers::{
    default_providers_path, ProviderConfig, ProviderEntry, ProviderKind, ProvidersFile,
};
pub use session::{Session, SessionId, SessionStatus};
pub use task::{
    Task, TaskCommand, TaskCommandEnvelope, TaskPatch, TaskStatus, WIRE_CONTRACT_VERSION,
};
pub use tool::{Tool, ToolContext, ToolOutput};
pub use workflow::{
    ArtifactKind, BugfixTarget, CompanyState, EngineeringState, InterruptKind, PrdStatus,
    QaEscalationAction, QaOutcome, ResumeDecision, WorkflowCommand, WorkflowCommandEnvelope,
    WorkflowStage, WorkflowStatus, WORKFLOW_COMMANDS_CHANNEL,
};

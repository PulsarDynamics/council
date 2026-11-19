//! Durable AI-Company workflow state, HITL interrupt decisions, artifact kinds,
//! and Redis workflow command envelopes.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::bus::channels;

/// Redis channel that carries [`WorkflowCommandEnvelope`]s from agents to the
/// orchestrator workflow engine.
pub const WORKFLOW_COMMANDS_CHANNEL: &str = "council:workflows:commands";

/// Review outcome of a generated Product Requirements Document (PRD).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrdStatus {
    /// Awaiting human review.
    #[default]
    Pending,
    /// Approved by the operator; engineering may proceed.
    Approved,
    /// Rejected with feedback; PRD planner should revise.
    Rejected,
}

/// Which subset of the engineering subgraph needs to run after a QA failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BugfixTarget {
    /// Run both backend and frontend developers.
    #[default]
    Both,
    /// Only re-run the backend developer.
    BackendOnly,
    /// Only re-run the frontend developer.
    FrontendOnly,
}

impl BugfixTarget {
    /// Canonical lowercase snake-case identifier.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::BackendOnly => "backend_only",
            Self::FrontendOnly => "frontend_only",
        }
    }

    /// Parse a bugfix target string. Returns `None` for unrecognized values.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim() {
            "both" => Self::Both,
            "backend_only" => Self::BackendOnly,
            "frontend_only" => Self::FrontendOnly,
            _ => return None,
        })
    }
}

/// Execution lifecycle status of a workflow run persisted in `workflow_runs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStatus {
    /// Actively executing a stage or awaiting agent completion.
    Running,
    /// Paused at a human-in-the-loop interrupt awaiting `POST /api/workflows/:id/resume`.
    WaitingHuman,
    /// Completed successfully.
    Completed,
    /// Terminated with an unrecoverable stage error.
    Failed,
    /// Aborted explicitly by the operator.
    Aborted,
}

impl WorkflowStatus {
    /// Canonical lowercase snake-case representation stored in PostgreSQL and the wire.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingHuman => "waiting_human",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
        }
    }

    /// Parse a workflow status string. Returns `None` for unrecognized values.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "running" => Self::Running,
            "waiting_human" => Self::WaitingHuman,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "aborted" => Self::Aborted,
            _ => return None,
        })
    }

    /// Returns `true` if no further automated transitions can occur.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Aborted)
    }
}

/// Stage identifier for the AI Company workflow state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStage {
    /// Live web search + Qdrant RAG market research.
    MarketResearch,
    /// PRD authoring from market research + optional human revision feedback.
    PrdPlanner,
    /// HITL gate awaiting operator PRD approval or feedback.
    HumanApproval,
    /// Coarse Phase 3 engineering placeholder replaced by the subgraph in Phase 4.
    ArchitectAndCode,
    /// System architect designing repo layout & API contracts.
    Architect,
    /// Parallel backend developer executing in an isolated Git worktree.
    BackendDev,
    /// Parallel frontend developer executing in an isolated Git worktree.
    FrontendDev,
    /// Worktree merger and cross-stack smoke verifier.
    Integrator,
    /// Automated test, lint, and build verification stage.
    QaRunner,
    /// HITL gate after exhausting `max_retries` QA attempts.
    HumanEscalation,
    /// Terminal success state.
    Completed,
    /// Terminal operator-aborted state.
    Aborted,
}

impl WorkflowStage {
    /// Canonical lowercase snake-case identifier stored in PostgreSQL and events.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MarketResearch => "market_research",
            Self::PrdPlanner => "prd_planner",
            Self::HumanApproval => "human_approval",
            Self::ArchitectAndCode => "architect_and_code",
            Self::Architect => "architect",
            Self::BackendDev => "backend_dev",
            Self::FrontendDev => "frontend_dev",
            Self::Integrator => "integrator",
            Self::QaRunner => "qa_runner",
            Self::HumanEscalation => "human_escalation",
            Self::Completed => "completed",
            Self::Aborted => "aborted",
        }
    }

    /// Parse a stage string. Returns `None` for unrecognized values.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "market_research" => Self::MarketResearch,
            "prd_planner" => Self::PrdPlanner,
            "human_approval" => Self::HumanApproval,
            "architect_and_code" => Self::ArchitectAndCode,
            "architect" => Self::Architect,
            "backend_dev" => Self::BackendDev,
            "frontend_dev" => Self::FrontendDev,
            "integrator" => Self::Integrator,
            "qa_runner" => Self::QaRunner,
            "human_escalation" => Self::HumanEscalation,
            "completed" => Self::Completed,
            "aborted" => Self::Aborted,
            _ => return None,
        })
    }

    /// Routing channel used to trigger an agent for executable stages.
    /// Returns `None` for HITL gates and terminal states.
    pub fn channel(&self) -> Option<&'static str> {
        Some(match self {
            Self::MarketResearch => channels::STAGE_MARKET_RESEARCH,
            Self::PrdPlanner => channels::STAGE_PRD_PLANNER,
            Self::ArchitectAndCode => channels::STAGE_ARCHITECT_AND_CODE,
            Self::Architect => channels::STAGE_ARCHITECT,
            Self::BackendDev => channels::STAGE_BACKEND_DEV,
            Self::FrontendDev => channels::STAGE_FRONTEND_DEV,
            Self::Integrator => channels::STAGE_INTEGRATOR,
            Self::QaRunner => channels::STAGE_QA_RUNNER,
            Self::HumanApproval | Self::HumanEscalation | Self::Completed | Self::Aborted => {
                return None
            }
        })
    }
}

/// Classification of a durable human-in-the-loop interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptKind {
    /// Operator review of the generated PRD before engineering starts.
    PrdReview,
    /// Operator escalation after bounded QA retries are exhausted.
    QaEscalation,
    /// Direct clarification request raised by an agent via `ask_user`.
    AskUser,
}

impl InterruptKind {
    /// Canonical lowercase snake-case identifier.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PrdReview => "prd_review",
            Self::QaEscalation => "qa_escalation",
            Self::AskUser => "ask_user",
        }
    }

    /// Parse an interrupt kind string.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "prd_review" => Self::PrdReview,
            "qa_escalation" => Self::QaEscalation,
            "ask_user" => Self::AskUser,
            _ => return None,
        })
    }
}

/// Kind of versioned Markdown/specification artifact stored in PostgreSQL and Qdrant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// Market research synthesis report.
    MarketResearch,
    /// Product Requirements Document.
    Prd,
    /// System architecture specification.
    ArchitectureSpec,
    /// Backend/frontend HTTP & event API contract.
    ApiContract,
    /// QA verification report and failure trace.
    QaReport,
}

impl ArtifactKind {
    /// Canonical lowercase snake-case identifier.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MarketResearch => "market_research",
            Self::Prd => "prd",
            Self::ArchitectureSpec => "architecture_spec",
            Self::ApiContract => "api_contract",
            Self::QaReport => "qa_report",
        }
    }

    /// Parse an artifact kind string.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "market_research" => Self::MarketResearch,
            "prd" => Self::Prd,
            "architecture_spec" => Self::ArchitectureSpec,
            "api_contract" => Self::ApiContract,
            "qa_report" => Self::QaReport,
            _ => return None,
        })
    }
}

/// Shared outer state for an AI Company workflow run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyState {
    pub project_id: Uuid,
    pub idea: String,
    pub market_research_summary: String,
    pub research_collection_id: String,
    pub prd_artifact_id: Option<Uuid>,
    pub prd_markdown: String,
    pub prd_status: PrdStatus,
    pub human_feedback: Option<String>,
    pub repo_path: Option<String>,
    pub repo_branch: String,
    pub architecture_spec: String,
    pub api_contract: String,
    pub changed_files: Vec<String>,
    pub qa_passed: bool,
    pub qa_error_trace: Option<String>,
    pub retry_count: u32,
    pub max_retries: u32,
}

impl CompanyState {
    /// Create the initial state for a newly started workflow run.
    pub fn new(
        project_id: Uuid,
        idea: impl Into<String>,
        research_collection_id: impl Into<String>,
        repo_path: Option<String>,
        repo_branch: impl Into<String>,
        max_retries: u32,
    ) -> Self {
        Self {
            project_id,
            idea: idea.into(),
            market_research_summary: String::new(),
            research_collection_id: research_collection_id.into(),
            prd_artifact_id: None,
            prd_markdown: String::new(),
            prd_status: PrdStatus::Pending,
            human_feedback: None,
            repo_path,
            repo_branch: repo_branch.into(),
            architecture_spec: String::new(),
            api_contract: String::new(),
            changed_files: Vec::new(),
            qa_passed: false,
            qa_error_trace: None,
            retry_count: 0,
            max_retries,
        }
    }

    /// Reducer helper that appends non-empty file paths without duplicating
    /// entries already tracked in `changed_files`.
    pub fn append_changed_files(&mut self, files: impl IntoIterator<Item = String>) {
        push_unique_paths(&mut self.changed_files, files);
    }
}

/// Inner state for the Phase 4 isolated-worktree engineering subgraph.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EngineeringState {
    pub prd_markdown: String,
    pub repo_branch: String,
    pub architecture_spec: String,
    pub api_contract: String,
    pub qa_error_trace: Option<String>,
    pub changed_files: Vec<String>,
    pub bugfix_target: BugfixTarget,
    #[serde(default)]
    pub integration_worktree: Option<String>,
    pub backend_branch: Option<String>,
    pub frontend_branch: Option<String>,
    pub backend_worktree: Option<String>,
    pub frontend_worktree: Option<String>,
    pub backend_summary: Option<String>,
    pub frontend_summary: Option<String>,
    pub backend_done: bool,
    pub frontend_done: bool,
}

impl EngineeringState {
    /// Append non-empty file paths into `changed_files` without duplicating entries.
    pub fn append_changed_files(&mut self, files: impl IntoIterator<Item = String>) {
        push_unique_paths(&mut self.changed_files, files);
    }
}

fn push_unique_paths(dest: &mut Vec<String>, files: impl IntoIterator<Item = String>) {
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !dest.iter().any(|existing| existing == trimmed) {
            dest.push(trimmed.to_string());
        }
    }
}

/// Action chosen by an operator at a QA escalation interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QaEscalationAction {
    /// Reset retry counter and re-enter engineering with optional guidance.
    Retry,
    /// Abort the workflow run.
    Abort,
}

/// Typed human-in-the-loop decision payload submitted to `POST /api/workflows/:id/resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResumeDecision {
    /// Decision for a `prd_review` interrupt.
    PrdReview {
        approved: bool,
        #[serde(default)]
        feedback: Option<String>,
    },
    /// Decision for a `qa_escalation` interrupt.
    QaEscalation {
        action: QaEscalationAction,
        #[serde(default)]
        guidance: Option<String>,
    },
    /// Answer for an `ask_user` interrupt.
    AskUser { answer: String },
}

/// Command published by an agent on [`WORKFLOW_COMMANDS_CHANNEL`] to advance or
/// pause a workflow run managed by the orchestrator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowCommand {
    /// Mark the active workflow stage completed with structured output.
    CompleteStage {
        run_id: Uuid,
        session_id: Uuid,
        stage: WorkflowStage,
        agent: String,
        #[serde(default)]
        output: serde_json::Value,
    },
    /// Report an unrecoverable error while executing a stage.
    FailStage {
        run_id: Uuid,
        session_id: Uuid,
        stage: WorkflowStage,
        agent: String,
        error: String,
    },
    /// Request durable human clarification and pause the run on `waiting_human`.
    RequestAskUser {
        run_id: Uuid,
        session_id: Uuid,
        agent: String,
        question: String,
    },
}

impl WorkflowCommand {
    /// Identifier of the target workflow run.
    pub fn run_id(&self) -> Uuid {
        match self {
            Self::CompleteStage { run_id, .. }
            | Self::FailStage { run_id, .. }
            | Self::RequestAskUser { run_id, .. } => *run_id,
        }
    }

    /// Event-stream session identifier associated with the command.
    pub fn session_id(&self) -> Uuid {
        match self {
            Self::CompleteStage { session_id, .. }
            | Self::FailStage { session_id, .. }
            | Self::RequestAskUser { session_id, .. } => *session_id,
        }
    }
}

/// Wire envelope published on [`WORKFLOW_COMMANDS_CHANNEL`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowCommandEnvelope {
    pub command: WorkflowCommand,
}

impl WorkflowCommandEnvelope {
    /// Serialize to JSON UTF-8 bytes for Redis pub/sub.
    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    /// Decode from Redis pub/sub payload bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn company_state_roundtrips_and_dedups_changed_files() {
        let project_id = Uuid::new_v4();
        let mut state = CompanyState::new(
            project_id,
            "Build an analytics dashboard",
            format!("project_{project_id}"),
            Some("/tmp/repo".into()),
            "main",
            3,
        );
        state.append_changed_files([
            "src/lib.rs".into(),
            " ".into(),
            "ui/src/App.svelte".into(),
            "src/lib.rs".into(),
        ]);
        assert_eq!(state.changed_files, vec!["src/lib.rs", "ui/src/App.svelte"]);
        assert_eq!(state.prd_status, PrdStatus::Pending);

        let json = serde_json::to_string(&state).unwrap();
        let back: CompanyState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, state);
    }

    #[test]
    fn resume_decision_variants_roundtrip_with_snake_case_kind() {
        let decisions = vec![
            ResumeDecision::PrdReview {
                approved: false,
                feedback: Some("Clarify pricing tiers".into()),
            },
            ResumeDecision::QaEscalation {
                action: QaEscalationAction::Retry,
                guidance: Some("Handle empty input".into()),
            },
            ResumeDecision::AskUser {
                answer: "Use PostgreSQL".into(),
            },
        ];

        for decision in decisions {
            let v = serde_json::to_value(&decision).unwrap();
            let parsed: ResumeDecision = serde_json::from_value(v).unwrap();
            assert_eq!(parsed, decision);
        }
    }

    #[test]
    fn workflow_command_envelope_roundtrips() {
        let run_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let env = WorkflowCommandEnvelope {
            command: WorkflowCommand::CompleteStage {
                run_id,
                session_id,
                stage: WorkflowStage::MarketResearch,
                agent: "market_researcher".into(),
                output: serde_json::json!({ "summary": "Strong demand" }),
            },
        };
        assert_eq!(env.command.run_id(), run_id);
        assert_eq!(env.command.session_id(), session_id);

        let bytes = env.encode().unwrap();
        let decoded = WorkflowCommandEnvelope::decode(&bytes).unwrap();
        assert_eq!(decoded, env);
    }

    #[test]
    fn workflow_stage_channel_mapping_covers_executable_and_non_executable_stages() {
        assert_eq!(
            WorkflowStage::MarketResearch.channel(),
            Some(channels::STAGE_MARKET_RESEARCH)
        );
        assert_eq!(WorkflowStage::HumanApproval.channel(), None);
        assert_eq!(WorkflowStage::HumanEscalation.channel(), None);
        assert_eq!(WorkflowStage::Completed.channel(), None);
        assert_eq!(WorkflowStage::Aborted.channel(), None);
        assert!(WorkflowStatus::Completed.is_terminal());
        assert!(!WorkflowStatus::WaitingHuman.is_terminal());
    }

    #[test]
    fn bugfix_target_and_engineering_state_roundtrip() {
        assert_eq!(BugfixTarget::Both.as_str(), "both");
        assert_eq!(BugfixTarget::parse("backend_only"), Some(BugfixTarget::BackendOnly));
        assert_eq!(BugfixTarget::parse("frontend_only"), Some(BugfixTarget::FrontendOnly));
        assert_eq!(BugfixTarget::parse("unknown"), None);

        let mut eng = EngineeringState {
            repo_branch: "council/abcd1234".into(),
            integration_worktree: Some("/tmp/wt/integration".into()),
            bugfix_target: BugfixTarget::BackendOnly,
            ..Default::default()
        };
        eng.append_changed_files(["src/main.rs".into(), " ".into(), "src/main.rs".into()]);
        assert_eq!(eng.changed_files, vec!["src/main.rs"]);

        let v = serde_json::to_value(&eng).unwrap();
        let back: EngineeringState = serde_json::from_value(v).unwrap();
        assert_eq!(back, eng);
    }
}

//! Durable Rust-native workflow engine backed by PostgreSQL checkpoints and
//! HITL interrupts. Replaces an external graph runtime while preserving the
//! stateful `CompanyState`, bounded QA retry loop, and restart recovery.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use council_core::{
    channels, ArtifactKind, CompanyState, Event, EventEnvelope, EventKind, InterruptKind,
    PrdStatus, QaEscalationAction, ResumeDecision, WorkflowCommand, WorkflowStage, WorkflowStatus,
};
use council_store::{
    HumanInterruptRecord, NewHumanInterrupt, NewProject, NewWorkflowRun, PgStore, UpdateWorkflowRun,
    WorkflowRunRecord,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::bus::Bus;
use crate::state::AppState;

const DEFAULT_MAX_RETRIES: u32 = 3;
const MAX_RETRIES_CAP: u32 = 20;

/// Errors returned by [`WorkflowEngine`].
#[derive(Debug, Error)]
pub enum WorkflowError {
    #[error("workflow run {0} not found")]
    NotFound(Uuid),

    #[error("project {0} not found")]
    ProjectNotFound(Uuid),

    #[error("invalid workflow transition: {0}")]
    InvalidTransition(String),

    #[error("workflow run {0} has no matching pending interrupt")]
    NoPendingInterrupt(Uuid),

    #[error("interrupt mismatch: expected {expected}, got {got}")]
    InterruptMismatch { expected: String, got: String },

    #[error("invalid workflow input: {0}")]
    InvalidInput(String),

    #[error("store error: {0}")]
    Store(#[from] council_store::StoreError),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("event bus error: {0}")]
    Bus(String),
}

/// Sink used by [`WorkflowEngine`] to emit workflow lifecycle events and stage
/// triggers. Implemented for Redis [`Bus`] in production and injectable in tests.
#[async_trait]
pub trait WorkflowEventPublisher: Send + Sync {
    /// Publish a wire event envelope to its target channel.
    async fn publish(&self, env: &EventEnvelope) -> Result<(), String>;
}

#[async_trait]
impl WorkflowEventPublisher for Bus {
    async fn publish(&self, env: &EventEnvelope) -> Result<(), String> {
        Bus::publish(self, env).await.map_err(|e| e.to_string())
    }
}

/// Request payload for starting a new durable workflow run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartWorkflowRequest {
    /// Existing project UUID. When omitted, a new project is created from `idea`.
    #[serde(default)]
    pub project_id: Option<Uuid>,
    /// Optional name used when auto-creating a project.
    #[serde(default)]
    pub name: Option<String>,
    /// Product idea / goal. Required when creating a new project.
    #[serde(default)]
    pub idea: Option<String>,
    /// Optional Git repository path associated with the project.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// Base branch for future worktree engineering (defaults to `"main"`).
    #[serde(default)]
    pub base_branch: Option<String>,
    /// Workflow template name (defaults to `"ai_company"`).
    #[serde(default)]
    pub template: Option<String>,
    /// Maximum automated QA fix iterations before escalating to a human (default `3`).
    #[serde(default)]
    pub max_retries: Option<u32>,
}

/// Summary of active workflow runs discovered when the orchestrator boots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryReport {
    /// Runs paused on `waiting_human` awaiting `/resume` from an operator.
    pub waiting_human_runs: Vec<Uuid>,
    /// Runs in `running` status whose current stage trigger was re-dispatched.
    pub redispatched_runs: Vec<Uuid>,
}

/// Stateful orchestrator for `ai_company` workflow runs, durable checkpoints,
/// and human-in-the-loop resume gates.
pub struct WorkflowEngine {
    store: PgStore,
    publisher: Arc<dyn WorkflowEventPublisher>,
    run_locks: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
}

impl WorkflowEngine {
    /// Construct a new workflow engine backed by `store` and `publisher`.
    pub fn new(store: PgStore, publisher: Arc<dyn WorkflowEventPublisher>) -> Self {
        Self {
            store,
            publisher,
            run_locks: Mutex::new(HashMap::new()),
        }
    }

    /// Borrow the underlying [`PgStore`].
    pub fn store(&self) -> &PgStore {
        &self.store
    }

    async fn lock_run(&self, run_id: Uuid) -> Arc<Mutex<()>> {
        let mut guard = self.run_locks.lock().await;
        Arc::clone(
            guard
                .entry(run_id)
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Start a new workflow run, persist initial checkpoint `#0`, and dispatch
    /// `market_research` on `stage:market_research`.
    pub async fn start_run(
        &self,
        req: StartWorkflowRequest,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let provided_idea = req
            .idea
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let project = match req.project_id {
            Some(pid) => self
                .store
                .get_project(pid)
                .await?
                .ok_or(WorkflowError::ProjectNotFound(pid))?,
            None => {
                let idea = provided_idea.clone().ok_or_else(|| {
                    WorkflowError::InvalidInput(
                        "either project_id or a non-empty idea is required".into(),
                    )
                })?;
                let name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| derive_project_name(&idea));
                self.store
                    .create_project(NewProject {
                        name,
                        idea,
                        repo_path: req.repo_path.clone(),
                        base_branch: req.base_branch.clone(),
                        qdrant_collection: None,
                    })
                    .await?
            }
        };

        let idea = provided_idea.unwrap_or_else(|| project.idea.clone());
        if idea.trim().is_empty() {
            return Err(WorkflowError::InvalidInput("idea must not be empty".into()));
        }

        let max_retries = req
            .max_retries
            .unwrap_or(DEFAULT_MAX_RETRIES)
            .clamp(1, MAX_RETRIES_CAP);
        let template = req
            .template
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("ai_company")
            .to_string();
        let session_id = Uuid::new_v4();

        let company_state = CompanyState::new(
            project.id,
            idea.clone(),
            project.qdrant_collection.clone(),
            req.repo_path.or_else(|| project.repo_path.clone()),
            req.base_branch
                .filter(|b| !b.trim().is_empty())
                .unwrap_or_else(|| project.base_branch.clone()),
            max_retries,
        );
        let company_json = serde_json::to_value(&company_state)?;

        let run = self
            .store
            .create_workflow_run(NewWorkflowRun {
                id: None,
                project_id: project.id,
                session_id,
                template: template.clone(),
                current_stage: WorkflowStage::MarketResearch.as_str().into(),
                status: WorkflowStatus::Running.as_str().into(),
                company_state: company_json.clone(),
                engineering_state: None,
                max_retries: max_retries as i32,
            })
            .await?;

        self.store
            .append_checkpoint(
                run.id,
                WorkflowStage::MarketResearch.as_str(),
                company_json,
            )
            .await?;

        self.emit(
            channels::BROADCAST,
            session_id,
            EventKind::SessionCreated { goal: idea.clone() },
        )
        .await?;
        self.emit(
            channels::WORKFLOW,
            session_id,
            EventKind::WorkflowStarted {
                run_id: run.id,
                project_id: project.id,
                template,
                idea,
            },
        )
        .await?;
        self.dispatch_stage(
            run.id,
            session_id,
            WorkflowStage::MarketResearch,
            &company_state,
            None,
        )
        .await?;

        Ok(run)
    }

    /// Dispatch a [`WorkflowCommand`] received from the Redis workflow commands channel.
    pub async fn handle_command(&self, cmd: WorkflowCommand) -> Result<(), WorkflowError> {
        match cmd {
            WorkflowCommand::CompleteStage {
                run_id,
                stage,
                output,
                ..
            } => self.complete_stage(run_id, stage, output).await.map(|_| ()),
            WorkflowCommand::FailStage {
                run_id,
                stage,
                error,
                ..
            } => self.fail_stage(run_id, stage, error).await.map(|_| ()),
            WorkflowCommand::RequestAskUser {
                run_id,
                agent,
                question,
                ..
            } => self
                .request_ask_user(run_id, agent, question)
                .await
                .map(|_| ()),
        }
    }

    /// Advance a workflow run after an agent completes its assigned stage.
    pub async fn complete_stage(
        &self,
        run_id: Uuid,
        stage: WorkflowStage,
        output: serde_json::Value,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let lock = self.lock_run(run_id).await;
        let _guard = lock.lock().await;

        let run = self
            .store
            .get_workflow_run(run_id)
            .await?
            .ok_or(WorkflowError::NotFound(run_id))?;

        if run.status != WorkflowStatus::Running.as_str() {
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is in status {}, expected running",
                run.status
            )));
        }
        if run.current_stage != stage.as_str() {
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is at stage {}, cannot complete {}",
                run.current_stage,
                stage.as_str()
            )));
        }

        let mut company_state: CompanyState = serde_json::from_value(run.company_state.clone())?;
        let engineering_state = run.engineering_state.clone();

        match stage {
            WorkflowStage::MarketResearch => {
                if let Some(summary) = non_empty_str(&output, "summary") {
                    company_state.market_research_summary = summary;
                } else if let Some(artifact) = self
                    .store
                    .get_latest_artifact(run_id, ArtifactKind::MarketResearch.as_str())
                    .await?
                {
                    company_state.market_research_summary = artifact.content_md;
                }
                if let Some(col) = non_empty_str(&output, "collection") {
                    company_state.research_collection_id = col;
                }

                let next = WorkflowStage::PrdPlanner;
                let updated = self
                    .persist_transition(
                        &run,
                        next,
                        WorkflowStatus::Running,
                        &company_state,
                        engineering_state,
                    )
                    .await?;
                self.emit_stage_changed(run.id, run.session_id, stage, next, company_state.retry_count)
                    .await?;
                self.dispatch_stage(run.id, run.session_id, next, &company_state, None)
                    .await?;
                Ok(updated)
            }
            WorkflowStage::PrdPlanner => {
                let latest_prd = self
                    .store
                    .get_latest_artifact(run_id, ArtifactKind::Prd.as_str())
                    .await?;

                let parsed_artifact_id = output
                    .get("artifact_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .or_else(|| latest_prd.as_ref().map(|a| a.id));

                let prd_md = non_empty_str(&output, "prd_markdown")
                    .or_else(|| non_empty_str(&output, "content_md"))
                    .or_else(|| latest_prd.map(|a| a.content_md))
                    .unwrap_or_default();

                company_state.prd_artifact_id = parsed_artifact_id;
                company_state.prd_markdown = prd_md;
                company_state.prd_status = PrdStatus::Pending;
                company_state.human_feedback = None;

                let next = WorkflowStage::HumanApproval;
                let updated = self
                    .persist_transition(
                        &run,
                        next,
                        WorkflowStatus::WaitingHuman,
                        &company_state,
                        engineering_state,
                    )
                    .await?;

                let payload = serde_json::json!({
                    "run_id": run.id,
                    "prd_artifact_id": company_state.prd_artifact_id,
                    "prd_markdown": company_state.prd_markdown,
                    "market_research_summary": company_state.market_research_summary,
                });
                let interrupt = self
                    .store
                    .create_interrupt(NewHumanInterrupt {
                        id: None,
                        run_id: run.id,
                        session_id: run.session_id,
                        kind: InterruptKind::PrdReview.as_str().into(),
                        payload: payload.clone(),
                    })
                    .await?;

                self.emit_stage_changed(run.id, run.session_id, stage, next, company_state.retry_count)
                    .await?;
                self.emit(
                    channels::WORKFLOW,
                    run.session_id,
                    EventKind::InterruptRequested {
                        interrupt_id: interrupt.id,
                        run_id: run.id,
                        kind: InterruptKind::PrdReview,
                        payload,
                    },
                )
                .await?;
                Ok(updated)
            }
            WorkflowStage::ArchitectAndCode => {
                if let Some(spec) = non_empty_str(&output, "architecture_spec") {
                    company_state.architecture_spec = spec;
                }
                if let Some(contract) = non_empty_str(&output, "api_contract") {
                    company_state.api_contract = contract;
                }
                if let Some(files) = output.get("changed_files").and_then(|v| v.as_array()) {
                    let collected = files
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string));
                    company_state.append_changed_files(collected);
                }
                company_state.qa_error_trace = None;

                let next = WorkflowStage::QaRunner;
                let updated = self
                    .persist_transition(
                        &run,
                        next,
                        WorkflowStatus::Running,
                        &company_state,
                        engineering_state,
                    )
                    .await?;
                self.emit_stage_changed(run.id, run.session_id, stage, next, company_state.retry_count)
                    .await?;
                self.dispatch_stage(run.id, run.session_id, next, &company_state, None)
                    .await?;
                Ok(updated)
            }
            WorkflowStage::QaRunner => {
                let passed = output
                    .get("passed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                if passed {
                    company_state.qa_passed = true;
                    company_state.qa_error_trace = None;
                    let summary = non_empty_str(&output, "summary")
                        .unwrap_or_else(|| format!("Workflow {} passed QA verification", run.id));

                    let next = WorkflowStage::Completed;
                    let updated = self
                        .persist_transition(
                            &run,
                            next,
                            WorkflowStatus::Completed,
                            &company_state,
                            engineering_state,
                        )
                        .await?;
                    self.emit_stage_changed(
                        run.id,
                        run.session_id,
                        stage,
                        next,
                        company_state.retry_count,
                    )
                    .await?;
                    self.emit(
                        channels::WORKFLOW,
                        run.session_id,
                        EventKind::WorkflowCompleted {
                            run_id: run.id,
                            summary: summary.clone(),
                        },
                    )
                    .await?;
                    self.emit(
                        channels::BROADCAST,
                        run.session_id,
                        EventKind::SessionCompleted { summary },
                    )
                    .await?;
                    Ok(updated)
                } else {
                    company_state.qa_passed = false;
                    company_state.retry_count = company_state.retry_count.saturating_add(1);
                    let trace = non_empty_str(&output, "error_trace")
                        .or_else(|| non_empty_str(&output, "summary"))
                        .unwrap_or_else(|| "QA checks failed".to_string());
                    company_state.qa_error_trace = Some(trace.clone());

                    if company_state.retry_count < company_state.max_retries {
                        let next = WorkflowStage::ArchitectAndCode;
                        let updated = self
                            .persist_transition(
                                &run,
                                next,
                                WorkflowStatus::Running,
                                &company_state,
                                engineering_state,
                            )
                            .await?;
                        self.emit_stage_changed(
                            run.id,
                            run.session_id,
                            stage,
                            next,
                            company_state.retry_count,
                        )
                        .await?;
                        self.dispatch_stage(run.id, run.session_id, next, &company_state, None)
                            .await?;
                        Ok(updated)
                    } else {
                        let next = WorkflowStage::HumanEscalation;
                        let updated = self
                            .persist_transition(
                                &run,
                                next,
                                WorkflowStatus::WaitingHuman,
                                &company_state,
                                engineering_state,
                            )
                            .await?;
                        let payload = serde_json::json!({
                            "run_id": run.id,
                            "retry_count": company_state.retry_count,
                            "max_retries": company_state.max_retries,
                            "qa_error_trace": trace,
                            "changed_files": company_state.changed_files,
                        });
                        let interrupt = self
                            .store
                            .create_interrupt(NewHumanInterrupt {
                                id: None,
                                run_id: run.id,
                                session_id: run.session_id,
                                kind: InterruptKind::QaEscalation.as_str().into(),
                                payload: payload.clone(),
                            })
                            .await?;
                        self.emit_stage_changed(
                            run.id,
                            run.session_id,
                            stage,
                            next,
                            company_state.retry_count,
                        )
                        .await?;
                        self.emit(
                            channels::WORKFLOW,
                            run.session_id,
                            EventKind::InterruptRequested {
                                interrupt_id: interrupt.id,
                                run_id: run.id,
                                kind: InterruptKind::QaEscalation,
                                payload,
                            },
                        )
                        .await?;
                        Ok(updated)
                    }
                }
            }
            other => Err(WorkflowError::InvalidTransition(format!(
                "stage {} has no completion handler yet",
                other.as_str()
            ))),
        }
    }

    /// Mark an active workflow stage as failed and halt further automated transitions.
    pub async fn fail_stage(
        &self,
        run_id: Uuid,
        stage: WorkflowStage,
        error: String,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let lock = self.lock_run(run_id).await;
        let _guard = lock.lock().await;

        let run = self
            .store
            .get_workflow_run(run_id)
            .await?
            .ok_or(WorkflowError::NotFound(run_id))?;

        if run.status != WorkflowStatus::Running.as_str() {
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is in status {}, cannot fail stage {}",
                run.status,
                stage.as_str()
            )));
        }
        if run.current_stage != stage.as_str() {
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is at stage {}, cannot fail {}",
                run.current_stage,
                stage.as_str()
            )));
        }

        let company_state: CompanyState = serde_json::from_value(run.company_state.clone())?;
        let updated = self
            .persist_transition(
                &run,
                stage,
                WorkflowStatus::Failed,
                &company_state,
                run.engineering_state.clone(),
            )
            .await?;

        self.emit(
            channels::WORKFLOW,
            run.session_id,
            EventKind::WorkflowFailed {
                run_id,
                stage,
                error: error.clone(),
            },
        )
        .await?;
        self.emit(
            channels::BROADCAST,
            run.session_id,
            EventKind::Error {
                source: format!("workflow:{}", stage.as_str()),
                message: error,
            },
        )
        .await?;

        Ok(updated)
    }

    /// Pause a running workflow with an `ask_user` HITL interrupt.
    pub async fn request_ask_user(
        &self,
        run_id: Uuid,
        agent: String,
        question: String,
    ) -> Result<HumanInterruptRecord, WorkflowError> {
        let trimmed_q = question.trim();
        if trimmed_q.is_empty() {
            return Err(WorkflowError::InvalidInput(
                "question must not be empty".into(),
            ));
        }

        let lock = self.lock_run(run_id).await;
        let _guard = lock.lock().await;

        let run = self
            .store
            .get_workflow_run(run_id)
            .await?
            .ok_or(WorkflowError::NotFound(run_id))?;
        if run.status != WorkflowStatus::Running.as_str() {
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is in status {}, cannot request ask_user",
                run.status
            )));
        }

        let current_stage = WorkflowStage::parse(&run.current_stage).ok_or_else(|| {
            WorkflowError::InvalidTransition(format!("unknown stage {:?}", run.current_stage))
        })?;
        let company_state: CompanyState = serde_json::from_value(run.company_state.clone())?;

        self.persist_transition(
            &run,
            current_stage,
            WorkflowStatus::WaitingHuman,
            &company_state,
            run.engineering_state.clone(),
        )
        .await?;

        let payload = serde_json::json!({
            "run_id": run.id,
            "agent": agent,
            "stage": current_stage.as_str(),
            "question": trimmed_q,
        });
        let interrupt = self
            .store
            .create_interrupt(NewHumanInterrupt {
                id: None,
                run_id: run.id,
                session_id: run.session_id,
                kind: InterruptKind::AskUser.as_str().into(),
                payload: payload.clone(),
            })
            .await?;

        self.emit(
            channels::WORKFLOW,
            run.session_id,
            EventKind::InterruptRequested {
                interrupt_id: interrupt.id,
                run_id: run.id,
                kind: InterruptKind::AskUser,
                payload,
            },
        )
        .await?;

        Ok(interrupt)
    }

    /// Resolve a pending HITL interrupt and advance or abort the workflow run.
    pub async fn resume_run(
        &self,
        run_id: Uuid,
        interrupt_id: Option<Uuid>,
        decision: ResumeDecision,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let lock = self.lock_run(run_id).await;
        let _guard = lock.lock().await;

        let run = self
            .store
            .get_workflow_run(run_id)
            .await?
            .ok_or(WorkflowError::NotFound(run_id))?;

        if run.status != WorkflowStatus::WaitingHuman.as_str() {
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is in status {}, expected waiting_human",
                run.status
            )));
        }

        let interrupt = match interrupt_id {
            Some(iid) => {
                let rec = self
                    .store
                    .get_interrupt(iid)
                    .await?
                    .filter(|i| i.run_id == run_id && i.status == "pending")
                    .ok_or(WorkflowError::NoPendingInterrupt(run_id))?;
                rec
            }
            None => self
                .store
                .get_latest_pending_interrupt(run_id)
                .await?
                .ok_or(WorkflowError::NoPendingInterrupt(run_id))?,
        };

        let intr_kind = InterruptKind::parse(&interrupt.kind).ok_or_else(|| {
            WorkflowError::InvalidTransition(format!("unknown interrupt kind {:?}", interrupt.kind))
        })?;
        let current_stage = WorkflowStage::parse(&run.current_stage).ok_or_else(|| {
            WorkflowError::InvalidTransition(format!("unknown stage {:?}", run.current_stage))
        })?;

        let mut company_state: CompanyState = serde_json::from_value(run.company_state.clone())?;
        let engineering_state = run.engineering_state.clone();

        match (intr_kind, &decision) {
            (InterruptKind::PrdReview, ResumeDecision::PrdReview { approved, feedback }) => {
                let decision_json = serde_json::to_value(&decision)?;
                self.resolve_or_conflict(run_id, interrupt.id, decision_json.clone())
                    .await?;
                self.emit(
                    channels::WORKFLOW,
                    run.session_id,
                    EventKind::InterruptResolved {
                        interrupt_id: interrupt.id,
                        run_id,
                        kind: InterruptKind::PrdReview,
                        decision: decision_json,
                    },
                )
                .await?;

                let next = if *approved {
                    company_state.prd_status = PrdStatus::Approved;
                    company_state.human_feedback = feedback.clone();
                    WorkflowStage::ArchitectAndCode
                } else {
                    company_state.prd_status = PrdStatus::Rejected;
                    company_state.human_feedback = Some(
                        feedback
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Please revise the PRD based on operator feedback.")
                            .to_string(),
                    );
                    WorkflowStage::PrdPlanner
                };

                let updated = self
                    .persist_transition(
                        &run,
                        next,
                        WorkflowStatus::Running,
                        &company_state,
                        engineering_state,
                    )
                    .await?;
                self.emit_stage_changed(
                    run.id,
                    run.session_id,
                    current_stage,
                    next,
                    company_state.retry_count,
                )
                .await?;
                self.dispatch_stage(run.id, run.session_id, next, &company_state, None)
                    .await?;
                Ok(updated)
            }
            (InterruptKind::QaEscalation, ResumeDecision::QaEscalation { action, guidance }) => {
                let decision_json = serde_json::to_value(&decision)?;
                self.resolve_or_conflict(run_id, interrupt.id, decision_json.clone())
                    .await?;
                self.emit(
                    channels::WORKFLOW,
                    run.session_id,
                    EventKind::InterruptResolved {
                        interrupt_id: interrupt.id,
                        run_id,
                        kind: InterruptKind::QaEscalation,
                        decision: decision_json,
                    },
                )
                .await?;

                match action {
                    QaEscalationAction::Retry => {
                        company_state.retry_count = 0;
                        if let Some(g) = guidance
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            company_state.qa_error_trace = Some(g.to_string());
                        }
                        let next = WorkflowStage::ArchitectAndCode;
                        let updated = self
                            .persist_transition(
                                &run,
                                next,
                                WorkflowStatus::Running,
                                &company_state,
                                engineering_state,
                            )
                            .await?;
                        self.emit_stage_changed(
                            run.id,
                            run.session_id,
                            current_stage,
                            next,
                            company_state.retry_count,
                        )
                        .await?;
                        self.dispatch_stage(run.id, run.session_id, next, &company_state, None)
                            .await?;
                        Ok(updated)
                    }
                    QaEscalationAction::Abort => {
                        let next = WorkflowStage::Aborted;
                        let updated = self
                            .persist_transition(
                                &run,
                                next,
                                WorkflowStatus::Aborted,
                                &company_state,
                                engineering_state,
                            )
                            .await?;
                        self.emit_stage_changed(
                            run.id,
                            run.session_id,
                            current_stage,
                            next,
                            company_state.retry_count,
                        )
                        .await?;
                        self.emit(
                            channels::BROADCAST,
                            run.session_id,
                            EventKind::SessionCancelled {
                                reason: guidance
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("aborted by operator at qa_escalation")
                                    .to_string(),
                            },
                        )
                        .await?;
                        Ok(updated)
                    }
                }
            }
            (InterruptKind::AskUser, ResumeDecision::AskUser { answer }) => {
                let trimmed = answer.trim();
                if trimmed.is_empty() {
                    return Err(WorkflowError::InvalidInput(
                        "answer must not be empty".into(),
                    ));
                }
                let decision_json = serde_json::to_value(&decision)?;
                self.resolve_or_conflict(run_id, interrupt.id, decision_json.clone())
                    .await?;
                self.emit(
                    channels::WORKFLOW,
                    run.session_id,
                    EventKind::InterruptResolved {
                        interrupt_id: interrupt.id,
                        run_id,
                        kind: InterruptKind::AskUser,
                        decision: decision_json,
                    },
                )
                .await?;
                self.emit(
                    channels::BROADCAST,
                    run.session_id,
                    EventKind::UserMessage {
                        content: format!("[human_answer] {trimmed}"),
                    },
                )
                .await?;

                let updated = self
                    .persist_transition(
                        &run,
                        current_stage,
                        WorkflowStatus::Running,
                        &company_state,
                        engineering_state,
                    )
                    .await?;
                if current_stage.channel().is_some() {
                    self.dispatch_stage(
                        run.id,
                        run.session_id,
                        current_stage,
                        &company_state,
                        Some(("human_answer", serde_json::json!(trimmed))),
                    )
                    .await?;
                }
                Ok(updated)
            }
            _ => Err(WorkflowError::InterruptMismatch {
                expected: interrupt.kind,
                got: decision_kind_name(&decision).into(),
            }),
        }
    }

    /// Inspect PostgreSQL on orchestrator startup for unfinished workflow runs.
    ///
    /// Runs paused on `waiting_human` remain parked until an operator calls
    /// `/resume` (no duplicate events are fabricated). Runs stuck in `running`
    /// have their current stage assignment re-dispatched.
    pub async fn recover_on_startup(&self) -> Result<RecoveryReport, WorkflowError> {
        let active = self.store.list_active_workflow_runs().await?;
        let mut report = RecoveryReport::default();

        for run in active {
            if run.status == WorkflowStatus::WaitingHuman.as_str() {
                info!(
                    run_id = %run.id,
                    stage = %run.current_stage,
                    "recovered workflow run paused at HITL interrupt"
                );
                report.waiting_human_runs.push(run.id);
                continue;
            }

            if run.status == WorkflowStatus::Running.as_str() {
                let Some(stage) = WorkflowStage::parse(&run.current_stage) else {
                    warn!(
                        run_id = %run.id,
                        stage = %run.current_stage,
                        "skipping startup recovery for unknown workflow stage"
                    );
                    continue;
                };
                if stage.channel().is_some() {
                    let company_state: CompanyState =
                        serde_json::from_value(run.company_state.clone())?;
                    self.dispatch_stage(run.id, run.session_id, stage, &company_state, None)
                        .await?;
                    info!(
                        run_id = %run.id,
                        stage = stage.as_str(),
                        "re-dispatched active workflow stage on startup recovery"
                    );
                    report.redispatched_runs.push(run.id);
                }
            }
        }

        Ok(report)
    }

    async fn resolve_or_conflict(
        &self,
        run_id: Uuid,
        interrupt_id: Uuid,
        decision: serde_json::Value,
    ) -> Result<(), WorkflowError> {
        let resolved = self.store.resolve_interrupt(interrupt_id, decision).await?;
        if resolved.is_none() {
            return Err(WorkflowError::NoPendingInterrupt(run_id));
        }
        Ok(())
    }

    async fn persist_transition(
        &self,
        run: &WorkflowRunRecord,
        next_stage: WorkflowStage,
        next_status: WorkflowStatus,
        company_state: &CompanyState,
        engineering_state: Option<serde_json::Value>,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let company_json = serde_json::to_value(company_state)?;
        let updated = self
            .store
            .update_workflow_run(
                run.id,
                UpdateWorkflowRun {
                    current_stage: next_stage.as_str().into(),
                    status: next_status.as_str().into(),
                    company_state: company_json.clone(),
                    engineering_state,
                    retry_count: company_state.retry_count as i32,
                },
            )
            .await?
            .ok_or(WorkflowError::NotFound(run.id))?;

        self.store
            .append_checkpoint(run.id, next_stage.as_str(), company_json)
            .await?;

        Ok(updated)
    }

    async fn emit(
        &self,
        channel: &str,
        session_id: Uuid,
        kind: EventKind,
    ) -> Result<(), WorkflowError> {
        let env = EventEnvelope::new(channel, Event::new(session_id, kind));
        self.publisher
            .publish(&env)
            .await
            .map_err(WorkflowError::Bus)
    }

    async fn emit_stage_changed(
        &self,
        run_id: Uuid,
        session_id: Uuid,
        from_stage: WorkflowStage,
        to_stage: WorkflowStage,
        retry_count: u32,
    ) -> Result<(), WorkflowError> {
        self.emit(
            channels::WORKFLOW,
            session_id,
            EventKind::WorkflowStageChanged {
                run_id,
                from_stage,
                to_stage,
                retry_count,
            },
        )
        .await
    }

    async fn dispatch_stage(
        &self,
        run_id: Uuid,
        session_id: Uuid,
        stage: WorkflowStage,
        company_state: &CompanyState,
        extra: Option<(&str, serde_json::Value)>,
    ) -> Result<(), WorkflowError> {
        let Some(channel) = stage.channel() else {
            return Ok(());
        };
        let input = build_stage_input(stage, company_state, extra);
        self.emit(
            channel,
            session_id,
            EventKind::WorkflowStageAssigned {
                run_id,
                project_id: company_state.project_id,
                stage,
                input,
            },
        )
        .await
    }
}

/// Subscribe to `council:workflows:commands` and route commands into
/// `state.workflow_engine`.
pub async fn run_command_listener(state: Arc<AppState>) -> anyhow::Result<()> {
    let mut stream = state.bus.subscribe_workflow_commands().await?;
    while let Some(env) = stream.next().await {
        let state = state.clone();
        tokio::spawn(async move {
            let Some(engine) = &state.workflow_engine else {
                warn!("received workflow command without configured workflow engine");
                return;
            };
            let session_id = env.command.session_id();
            let run_id = env.command.run_id();
            if let Err(e) = engine.handle_command(env.command).await {
                warn!(error = %e, %run_id, "workflow command failed");
                let err_env = EventEnvelope::new(
                    channels::WORKFLOW,
                    Event::new(
                        session_id,
                        EventKind::Error {
                            source: "workflow_engine".into(),
                            message: e.to_string(),
                        },
                    ),
                );
                let _ = state.bus.publish(&err_env).await;
            } else {
                debug!(%run_id, "workflow command handled");
            }
        });
    }
    warn!("workflow command stream ended");
    Ok(())
}

fn non_empty_str(obj: &serde_json::Value, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn derive_project_name(idea: &str) -> String {
    let trimmed = idea.trim();
    if trimmed.is_empty() {
        return "AI Company Project".into();
    }
    let short: String = trimmed.chars().take(60).collect();
    if trimmed.chars().count() > 60 {
        format!("{short}…")
    } else {
        short
    }
}

fn decision_kind_name(decision: &ResumeDecision) -> &'static str {
    match decision {
        ResumeDecision::PrdReview { .. } => "prd_review",
        ResumeDecision::QaEscalation { .. } => "qa_escalation",
        ResumeDecision::AskUser { .. } => "ask_user",
    }
}

fn build_stage_input(
    stage: WorkflowStage,
    state: &CompanyState,
    extra: Option<(&str, serde_json::Value)>,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("stage".into(), serde_json::json!(stage.as_str()));
    map.insert("idea".into(), serde_json::json!(state.idea));
    map.insert(
        "collection".into(),
        serde_json::json!(state.research_collection_id),
    );
    if !state.market_research_summary.is_empty() {
        map.insert(
            "market_research_summary".into(),
            serde_json::json!(state.market_research_summary),
        );
    }
    if !state.prd_markdown.is_empty() {
        map.insert("prd_markdown".into(), serde_json::json!(state.prd_markdown));
    }
    if let Some(id) = state.prd_artifact_id {
        map.insert("prd_artifact_id".into(), serde_json::json!(id));
    }
    if let Some(feedback) = &state.human_feedback {
        map.insert("human_feedback".into(), serde_json::json!(feedback));
    }
    if !state.architecture_spec.is_empty() {
        map.insert(
            "architecture_spec".into(),
            serde_json::json!(state.architecture_spec),
        );
    }
    if !state.api_contract.is_empty() {
        map.insert("api_contract".into(), serde_json::json!(state.api_contract));
    }
    if !state.changed_files.is_empty() {
        map.insert("changed_files".into(), serde_json::json!(state.changed_files));
    }
    if let Some(trace) = &state.qa_error_trace {
        map.insert("qa_error_trace".into(), serde_json::json!(trace));
    }
    if let Some(repo_path) = &state.repo_path {
        map.insert("repo_path".into(), serde_json::json!(repo_path));
    }
    map.insert("repo_branch".into(), serde_json::json!(state.repo_branch));
    map.insert("retry_count".into(), serde_json::json!(state.retry_count));
    map.insert("max_retries".into(), serde_json::json!(state.max_retries));
    if let Some((k, v)) = extra {
        map.insert(k.to_string(), v);
    }
    serde_json::Value::Object(map)
}

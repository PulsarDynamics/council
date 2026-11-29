//! Durable Rust-native workflow engine backed by PostgreSQL checkpoints and
//! HITL interrupts. Replaces an external graph runtime while preserving the
//! stateful `CompanyState`, bounded QA retry loop, and restart recovery.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use council_core::{
    channels, ArtifactKind, BugfixTarget, CompanyState, EngineeringState, Event, EventEnvelope,
    EventKind, InterruptKind, PrdStatus, QaEscalationAction, QaOutcome, ResumeDecision,
    WorkflowCommand, WorkflowStage, WorkflowStatus,
};
use council_store::{
    HumanInterruptRecord, NewHumanInterrupt, NewProject, NewWorkflowRun, PgStore,
    UpdateWorkflowRun, WorkflowRunRecord,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::bus::Bus;
use crate::state::AppState;
use crate::worktree::{WorktreeError, WorktreeManager};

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

    #[error("worktree error: {0}")]
    Worktree(#[from] WorktreeError),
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
    worktrees: WorktreeManager,
    run_locks: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
}

impl WorkflowEngine {
    /// Construct a new workflow engine backed by `store` and `publisher`.
    pub fn new(store: PgStore, publisher: Arc<dyn WorkflowEventPublisher>) -> Self {
        Self::with_worktrees(store, publisher, WorktreeManager::from_env())
    }

    /// Construct a workflow engine with an explicit [`WorktreeManager`].
    pub fn with_worktrees(
        store: PgStore,
        publisher: Arc<dyn WorkflowEventPublisher>,
        worktrees: WorktreeManager,
    ) -> Self {
        Self {
            store,
            publisher,
            worktrees,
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
            .append_checkpoint(run.id, WorkflowStage::MarketResearch.as_str(), company_json)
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
            // A parallel branch can report after its sibling has already
            // failed the run. The report still matters — the work is
            // committed on its branch and the operator needs to see what it
            // produced — so record it instead of discarding it. The run
            // stays failed; its sibling failed.
            if run.status == WorkflowStatus::Failed.as_str()
                && is_engineering_worker(stage)
                && is_parallel_engineering_stage(&run.current_stage)
            {
                return self.record_late_branch_report(&run, stage, &output).await;
            }
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is in status {}, expected running",
                run.status
            )));
        }
        if !is_stage_active(&run.current_stage, stage) {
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
                self.emit_stage_changed(
                    run.id,
                    run.session_id,
                    stage,
                    next,
                    company_state.retry_count,
                )
                .await?;
                self.dispatch_stage(run.id, run.session_id, next, &company_state, None, None)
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
                        kind: InterruptKind::PrdReview,
                        payload,
                    },
                )
                .await?;
                Ok(updated)
            }
            WorkflowStage::Architect => {
                let mut eng = parse_engineering_state(engineering_state.as_ref(), &company_state)?;

                if let Some(spec) = non_empty_str(&output, "architecture_spec") {
                    company_state.architecture_spec = spec.clone();
                    eng.architecture_spec = spec;
                } else if company_state.architecture_spec.is_empty() {
                    if let Some(artifact) = self
                        .store
                        .get_latest_artifact(run_id, ArtifactKind::ArchitectureSpec.as_str())
                        .await?
                    {
                        company_state.architecture_spec = artifact.content_md.clone();
                        eng.architecture_spec = artifact.content_md;
                    }
                }

                if let Some(contract) = non_empty_str(&output, "api_contract") {
                    company_state.api_contract = contract.clone();
                    eng.api_contract = contract;
                } else if company_state.api_contract.is_empty() {
                    if let Some(artifact) = self
                        .store
                        .get_latest_artifact(run_id, ArtifactKind::ApiContract.as_str())
                        .await?
                    {
                        company_state.api_contract = artifact.content_md.clone();
                        eng.api_contract = artifact.content_md;
                    }
                }

                if let Some(plan) = non_empty_str(&output, "implementation_plan") {
                    company_state.implementation_plan = plan;
                } else if company_state.implementation_plan.is_empty()
                    && company_state.qa_outcome.is_some_and(|o| !o.is_pass())
                {
                    // A QA-driven pass: the plan was written as an artifact
                    // even if the agent left it out of its report.
                    if let Some(artifact) = self
                        .store
                        .get_latest_artifact(run_id, ArtifactKind::ImplementationPlan.as_str())
                        .await?
                    {
                        company_state.implementation_plan = artifact.content_md;
                    }
                }

                let bugfix_target = output
                    .get("bugfix_target")
                    .and_then(|v| v.as_str())
                    .and_then(BugfixTarget::parse)
                    .unwrap_or(BugfixTarget::Both);
                eng.bugfix_target = bugfix_target;

                let need_be = matches!(
                    bugfix_target,
                    BugfixTarget::Both | BugfixTarget::BackendOnly
                );
                let need_fe = matches!(
                    bugfix_target,
                    BugfixTarget::Both | BugfixTarget::FrontendOnly
                );
                eng.backend_done = !need_be;
                eng.frontend_done = !need_fe;
                eng.backend_summary = None;
                eng.frontend_summary = None;

                let short = short_run_id(run.id);
                let has_git_integration = company_state
                    .repo_path
                    .as_ref()
                    .filter(|_| eng.integration_worktree.is_some())
                    .cloned();

                if need_be {
                    if let Some(ref repo) = has_git_integration {
                        let wt = self
                            .worktrees
                            .prepare_worker_worktree(
                                Path::new(repo),
                                &eng.repo_branch,
                                run.id,
                                "be",
                            )
                            .await?;
                        eng.backend_branch = Some(wt.branch);
                        eng.backend_worktree = Some(wt.path.to_string_lossy().into_owned());
                    } else {
                        eng.backend_branch = Some(format!("council/{short}-be"));
                        eng.backend_worktree = None;
                    }
                } else {
                    eng.backend_branch = None;
                    eng.backend_worktree = None;
                }

                if need_fe {
                    if let Some(ref repo) = has_git_integration {
                        let wt = self
                            .worktrees
                            .prepare_worker_worktree(
                                Path::new(repo),
                                &eng.repo_branch,
                                run.id,
                                "fe",
                            )
                            .await?;
                        eng.frontend_branch = Some(wt.branch);
                        eng.frontend_worktree = Some(wt.path.to_string_lossy().into_owned());
                    } else {
                        eng.frontend_branch = Some(format!("council/{short}-fe"));
                        eng.frontend_worktree = None;
                    }
                } else {
                    eng.frontend_branch = None;
                    eng.frontend_worktree = None;
                }

                let next_container = match bugfix_target {
                    BugfixTarget::Both => WorkflowStage::ArchitectAndCode,
                    BugfixTarget::BackendOnly => WorkflowStage::BackendDev,
                    BugfixTarget::FrontendOnly => WorkflowStage::FrontendDev,
                };
                let eng_json = serde_json::to_value(&eng)?;
                let updated = self
                    .persist_transition(
                        &run,
                        next_container,
                        WorkflowStatus::Running,
                        &company_state,
                        Some(eng_json),
                    )
                    .await?;

                if need_be {
                    self.emit_stage_changed(
                        run.id,
                        run.session_id,
                        stage,
                        WorkflowStage::BackendDev,
                        company_state.retry_count,
                    )
                    .await?;
                    self.dispatch_stage(
                        run.id,
                        run.session_id,
                        WorkflowStage::BackendDev,
                        &company_state,
                        Some(&eng),
                        None,
                    )
                    .await?;
                }
                if need_fe {
                    self.emit_stage_changed(
                        run.id,
                        run.session_id,
                        stage,
                        WorkflowStage::FrontendDev,
                        company_state.retry_count,
                    )
                    .await?;
                    self.dispatch_stage(
                        run.id,
                        run.session_id,
                        WorkflowStage::FrontendDev,
                        &company_state,
                        Some(&eng),
                        None,
                    )
                    .await?;
                }
                Ok(updated)
            }
            WorkflowStage::BackendDev | WorkflowStage::FrontendDev => {
                let eng = parse_engineering_state(engineering_state.as_ref(), &company_state)?;
                self.complete_engineering_worker(&run, stage, &output, &mut company_state, eng)
                    .await
            }
            WorkflowStage::Integrator => {
                let mut eng = parse_engineering_state(engineering_state.as_ref(), &company_state)?;
                if let Some(files) = extract_string_list(&output, "changed_files") {
                    company_state.append_changed_files(files.clone());
                    eng.append_changed_files(files);
                }
                company_state.qa_error_trace = None;
                eng.qa_error_trace = None;

                if let (Some(ref repo), Some(_)) =
                    (&company_state.repo_path, &eng.integration_worktree)
                {
                    if let Err(e) = self
                        .worktrees
                        .cleanup_worker_worktrees(Path::new(repo), run.id)
                        .await
                    {
                        warn!(run_id = %run.id, error = %e, "failed to clean up worker worktrees after integration");
                    }
                }
                eng.backend_worktree = None;
                eng.frontend_worktree = None;

                let next = WorkflowStage::QaRunner;
                let eng_json = serde_json::to_value(&eng)?;
                let updated = self
                    .persist_transition(
                        &run,
                        next,
                        WorkflowStatus::Running,
                        &company_state,
                        Some(eng_json),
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
                self.dispatch_stage(
                    run.id,
                    run.session_id,
                    next,
                    &company_state,
                    Some(&eng),
                    None,
                )
                .await?;
                Ok(updated)
            }
            WorkflowStage::QaRunner => {
                let outcome = QaOutcome::from_report(
                    output.get("passed").and_then(|v| v.as_bool()),
                    output.get("outcome").and_then(|v| v.as_str()),
                );
                company_state.qa_outcome = Some(outcome);

                if outcome.is_pass() {
                    company_state.qa_passed = true;
                    company_state.qa_error_trace = None;
                    company_state.qa_test_gaps.clear();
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
                    let trace = qa_failure_trace(outcome, &output);
                    company_state.qa_error_trace = Some(trace.clone());
                    company_state.qa_test_gaps = qa_test_gaps(&output);
                    // The planner writes a fresh plan against this report; the
                    // previous one answered a different failure.
                    company_state.implementation_plan.clear();

                    let existing_eng = engineering_state
                        .as_ref()
                        .and_then(|v| serde_json::from_value::<EngineeringState>(v.clone()).ok())
                        .map(|mut e| {
                            e.qa_error_trace = company_state.qa_error_trace.clone();
                            e
                        });

                    if company_state.retry_count < company_state.max_retries {
                        self.emit(
                            channels::WORKFLOW,
                            run.session_id,
                            EventKind::System {
                                message: format!(
                                    "QA reported {} (attempt {}/{}); the architect will plan the \
                                     fixes and the tests to add",
                                    outcome.as_str(),
                                    company_state.retry_count,
                                    company_state.max_retries
                                ),
                            },
                        )
                        .await?;
                        self.enter_architect_stage(
                            &run,
                            WorkflowStage::QaRunner,
                            &mut company_state,
                            existing_eng,
                        )
                        .await
                    } else {
                        let next = WorkflowStage::HumanEscalation;
                        let eng_json = existing_eng
                            .as_ref()
                            .map(serde_json::to_value)
                            .transpose()?
                            .or(engineering_state);
                        let updated = self
                            .persist_transition(
                                &run,
                                next,
                                WorkflowStatus::WaitingHuman,
                                &company_state,
                                eng_json,
                            )
                            .await?;
                        let payload = serde_json::json!({
                            "run_id": run.id,
                            "retry_count": company_state.retry_count,
                            "max_retries": company_state.max_retries,
                            "qa_error_trace": trace,
                            "qa_outcome": outcome.as_str(),
                            "qa_test_gaps": company_state.qa_test_gaps,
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
    ///
    /// The QA stage is the exception. A QA agent that could not finish — it
    /// crashed, ran out of budget, or had no way to run the checks — still has
    /// a verdict to give: verification did not succeed. Failing the run would
    /// throw the whole build away over a verification problem, so the failure
    /// is turned into an `incomplete` QA report and goes through the same
    /// planning loop as failing tests. The loop stays bounded by `max_retries`.
    pub async fn fail_stage(
        &self,
        run_id: Uuid,
        stage: WorkflowStage,
        error: String,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        if stage == WorkflowStage::QaRunner {
            return self
                .complete_stage(run_id, stage, incomplete_qa_report(&error))
                .await;
        }

        let lock = self.lock_run(run_id).await;
        let _guard = lock.lock().await;

        let run = self
            .store
            .get_workflow_run(run_id)
            .await?
            .ok_or(WorkflowError::NotFound(run_id))?;

        if run.status != WorkflowStatus::Running.as_str() {
            // The sibling branch of a parallel fan-out can also give up
            // after the run has already failed. The run is failed either
            // way; the second failure only adds information, so record it
            // instead of rejecting it.
            if run.status == WorkflowStatus::Failed.as_str()
                && is_engineering_worker(stage)
                && is_parallel_engineering_stage(&run.current_stage)
            {
                self.emit(
                    channels::WORKFLOW,
                    run.session_id,
                    EventKind::System {
                        message: format!(
                            "[{}] also failed after the run had failed: {error}",
                            stage.as_str()
                        ),
                    },
                )
                .await?;
                return Ok(run);
            }
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is in status {}, cannot fail stage {}",
                run.status,
                stage.as_str()
            )));
        }
        if !is_stage_active(&run.current_stage, stage) {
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

    /// Re-open a failed run and re-dispatch the work that is still missing.
    ///
    /// A stage agent fails, and the run sits `failed` with the branch's
    /// report discarded. Retrying puts the run back on its feet at the
    /// stage it died on and re-dispatches every branch that has not
    /// reported yet — the agents pick up from their worktrees, so the work
    /// they already did is not thrown away.
    ///
    /// This is an operator action: it is never triggered automatically,
    /// because the usual reason to retry is a judgement call.
    pub async fn retry_run(&self, run_id: Uuid) -> Result<WorkflowRunRecord, WorkflowError> {
        let lock = self.lock_run(run_id).await;
        let _guard = lock.lock().await;

        let run = self
            .store
            .get_workflow_run(run_id)
            .await?
            .ok_or(WorkflowError::NotFound(run_id))?;

        if run.status != WorkflowStatus::Failed.as_str() {
            return Err(WorkflowError::InvalidTransition(format!(
                "run {run_id} is in status {}, only a failed run can be retried",
                run.status
            )));
        }

        let mut company_state: CompanyState = serde_json::from_value(run.company_state.clone())?;
        let mut eng = parse_engineering_state(run.engineering_state.as_ref(), &company_state)?;

        // The stage that failed is where the run stopped. For the parallel
        // engineering stage that is the branch that gave up; the run goes
        // back to the parallel stage and that branch owes a report again.
        let failed = WorkflowStage::parse(&run.current_stage);
        let target = match failed {
            Some(WorkflowStage::BackendDev) => {
                eng.backend_done = false;
                eng.backend_summary = None;
                WorkflowStage::ArchitectAndCode
            }
            Some(WorkflowStage::FrontendDev) => {
                eng.frontend_done = false;
                eng.frontend_summary = None;
                WorkflowStage::ArchitectAndCode
            }
            Some(other) => other,
            None => {
                return Err(WorkflowError::InvalidTransition(format!(
                    "run {run_id} stopped at an unknown stage {}",
                    run.current_stage
                )));
            }
        };

        // A retried branch must not inherit the previous attempt's verdict.
        eng.qa_error_trace = None;
        company_state.qa_error_trace = None;

        let eng_json = serde_json::to_value(&eng)?;
        let updated = self
            .persist_transition(
                &run,
                target,
                WorkflowStatus::Running,
                &company_state,
                Some(eng_json),
            )
            .await?;

        self.emit(
            channels::WORKFLOW,
            run.session_id,
            EventKind::System {
                message: format!(
                    "run retried at stage {}; re-dispatching the work that has not reported",
                    target.as_str()
                ),
            },
        )
        .await?;

        self.dispatch_active_stage(
            run.id,
            run.session_id,
            target,
            &company_state,
            Some(&eng),
            None,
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
        let existing_eng = parse_optional_engineering_state(engineering_state.as_ref())?;

        let interrupt_id = interrupt.id;
        // An async block so `?` and `return` inside the arms end up in `outcome`
        // instead of skipping the interrupt recovery below.
        let outcome = async {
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

                    if *approved {
                        company_state.prd_status = PrdStatus::Approved;
                        company_state.human_feedback = feedback.clone();
                        self.enter_architect_stage(
                            &run,
                            current_stage,
                            &mut company_state,
                            existing_eng,
                        )
                        .await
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
                        self.emit_stage_changed(
                            run.id,
                            run.session_id,
                            current_stage,
                            next,
                            company_state.retry_count,
                        )
                        .await?;
                        self.dispatch_stage(
                            run.id,
                            run.session_id,
                            next,
                            &company_state,
                            None,
                            None,
                        )
                        .await?;
                        Ok(updated)
                    }
                }
                (
                    InterruptKind::QaEscalation,
                    ResumeDecision::QaEscalation { action, guidance },
                ) => {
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
                            if let Some(g) =
                                guidance.as_deref().map(str::trim).filter(|s| !s.is_empty())
                            {
                                company_state.qa_error_trace = Some(g.to_string());
                            }
                            self.enter_architect_stage(
                                &run,
                                current_stage,
                                &mut company_state,
                                existing_eng,
                            )
                            .await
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
                    self.dispatch_active_stage(
                        run.id,
                        run.session_id,
                        current_stage,
                        &company_state,
                        existing_eng.as_ref(),
                        Some(("human_answer", serde_json::json!(trimmed))),
                    )
                    .await?;
                    Ok(updated)
                }
                _ => Err(WorkflowError::InterruptMismatch {
                    expected: interrupt.kind,
                    got: decision_kind_name(&decision).into(),
                }),
            }
        }
        .await;

        if outcome.is_err() {
            self.reopen_after_failed_resume(run_id, interrupt_id, &decision)
                .await;
        }
        outcome
    }

    /// Undo this call's interrupt resolution when the transition that followed it
    /// failed, so the operator can retry instead of finding a run parked on
    /// `waiting_human` with nothing left to resolve.
    ///
    /// Skipped once the run has left `waiting_human`: the transition was then
    /// already persisted and the resolution is part of real history.
    async fn reopen_after_failed_resume(
        &self,
        run_id: Uuid,
        interrupt_id: Uuid,
        decision: &ResumeDecision,
    ) {
        let still_parked = matches!(
            self.store.get_workflow_run(run_id).await,
            Ok(Some(r)) if r.status == WorkflowStatus::WaitingHuman.as_str()
        );
        if !still_parked {
            return;
        }
        let Ok(decision_json) = serde_json::to_value(decision) else {
            return;
        };
        match self
            .store
            .reopen_interrupt(interrupt_id, &decision_json)
            .await
        {
            Ok(true) => warn!(
                run_id = %run_id,
                interrupt_id = %interrupt_id,
                "resume failed after resolving the interrupt; reopened it for retry"
            ),
            Ok(false) => {}
            Err(e) => warn!(
                run_id = %run_id,
                interrupt_id = %interrupt_id,
                error = %e,
                "failed to reopen interrupt after failed resume"
            ),
        }
    }

    /// Inspect PostgreSQL on orchestrator startup for unfinished workflow runs.
    ///
    /// Runs paused on `waiting_human` remain parked until an operator calls
    /// `/resume` (no duplicate events are fabricated). Runs stuck in `running`
    /// have their current stage assignment re-dispatched (including unfinished
    /// parallel branches during `architect_and_code`).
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
                let company_state: CompanyState =
                    serde_json::from_value(run.company_state.clone())?;
                let eng = parse_optional_engineering_state(run.engineering_state.as_ref())?;
                if self
                    .dispatch_active_stage(
                        run.id,
                        run.session_id,
                        stage,
                        &company_state,
                        eng.as_ref(),
                        None,
                    )
                    .await?
                {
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

    async fn enter_architect_stage(
        &self,
        run: &WorkflowRunRecord,
        from_stage: WorkflowStage,
        company_state: &mut CompanyState,
        existing_eng: Option<EngineeringState>,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let mut eng = existing_eng.unwrap_or_else(|| EngineeringState {
            prd_markdown: company_state.prd_markdown.clone(),
            repo_branch: company_state.repo_branch.clone(),
            architecture_spec: company_state.architecture_spec.clone(),
            api_contract: company_state.api_contract.clone(),
            qa_error_trace: company_state.qa_error_trace.clone(),
            changed_files: company_state.changed_files.clone(),
            ..Default::default()
        });
        eng.prd_markdown = company_state.prd_markdown.clone();
        eng.qa_error_trace = company_state.qa_error_trace.clone();
        eng.backend_summary = None;
        eng.frontend_summary = None;
        eng.backend_done = false;
        eng.frontend_done = false;

        if let Some(ref repo) = company_state.repo_path {
            let repo_path = Path::new(repo);
            if repo_path.exists() {
                let handle = self
                    .worktrees
                    .ensure_integration_worktree(repo_path, &company_state.repo_branch, run.id)
                    .await?;
                eng.repo_branch = handle.branch;
                eng.integration_worktree = Some(handle.path.to_string_lossy().into_owned());
            } else {
                warn!(
                    run_id = %run.id,
                    repo = %repo,
                    "project repo_path does not exist on disk; skipping git worktree provisioning"
                );
            }
        }

        let next = WorkflowStage::Architect;
        let eng_json = serde_json::to_value(&eng)?;
        let updated = self
            .persist_transition(
                run,
                next,
                WorkflowStatus::Running,
                company_state,
                Some(eng_json),
            )
            .await?;
        self.emit_stage_changed(
            run.id,
            run.session_id,
            from_stage,
            next,
            company_state.retry_count,
        )
        .await?;
        self.dispatch_stage(
            run.id,
            run.session_id,
            next,
            company_state,
            Some(&eng),
            None,
        )
        .await?;
        Ok(updated)
    }

    /// Record a branch report that arrived after the run had already failed.
    ///
    /// The run stays failed — its sibling failed — but the report is not
    /// thrown away: the branch's summary and changed files are part of what
    /// the operator needs to see to decide what happens next.
    async fn record_late_branch_report(
        &self,
        run: &WorkflowRunRecord,
        stage: WorkflowStage,
        output: &serde_json::Value,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let mut company_state: CompanyState = serde_json::from_value(run.company_state.clone())?;
        let mut eng = parse_engineering_state(run.engineering_state.as_ref(), &company_state)?;
        let summary = non_empty_str(output, "summary");
        match stage {
            WorkflowStage::BackendDev => {
                eng.backend_done = true;
                eng.backend_summary = summary;
            }
            WorkflowStage::FrontendDev => {
                eng.frontend_done = true;
                eng.frontend_summary = summary;
            }
            _ => {
                return Err(WorkflowError::InvalidTransition(format!(
                    "expected backend_dev or frontend_dev, got {}",
                    stage.as_str()
                )));
            }
        }
        if let Some(files) = extract_string_list(output, "changed_files") {
            company_state.append_changed_files(files.clone());
            eng.append_changed_files(files);
        }
        let eng_json = serde_json::to_value(&eng)?;
        let updated = self
            .persist_transition(
                run,
                stage,
                WorkflowStatus::Failed,
                &company_state,
                Some(eng_json),
            )
            .await?;
        self.emit(
            channels::WORKFLOW,
            run.session_id,
            EventKind::System {
                message: format!(
                    "[{}] reported after the run had failed; the report was recorded",
                    stage.as_str()
                ),
            },
        )
        .await?;
        Ok(updated)
    }

    async fn complete_engineering_worker(
        &self,
        run: &WorkflowRunRecord,
        stage: WorkflowStage,
        output: &serde_json::Value,
        company_state: &mut CompanyState,
        mut eng: EngineeringState,
    ) -> Result<WorkflowRunRecord, WorkflowError> {
        let summary = non_empty_str(output, "summary");
        match stage {
            WorkflowStage::BackendDev => {
                if eng.backend_done {
                    return Err(WorkflowError::InvalidTransition(format!(
                        "run {} backend_dev already completed",
                        run.id
                    )));
                }
                eng.backend_done = true;
                eng.backend_summary = summary;
            }
            WorkflowStage::FrontendDev => {
                if eng.frontend_done {
                    return Err(WorkflowError::InvalidTransition(format!(
                        "run {} frontend_dev already completed",
                        run.id
                    )));
                }
                eng.frontend_done = true;
                eng.frontend_summary = summary;
            }
            _ => {
                return Err(WorkflowError::InvalidTransition(format!(
                    "expected backend_dev or frontend_dev, got {}",
                    stage.as_str()
                )));
            }
        }

        if let Some(files) = extract_string_list(output, "changed_files") {
            company_state.append_changed_files(files.clone());
            eng.append_changed_files(files);
        }

        let eng_json = serde_json::to_value(&eng)?;
        if eng.backend_done && eng.frontend_done {
            let next = WorkflowStage::Integrator;
            let updated = self
                .persist_transition(
                    run,
                    next,
                    WorkflowStatus::Running,
                    company_state,
                    Some(eng_json),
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
            self.dispatch_stage(
                run.id,
                run.session_id,
                next,
                company_state,
                Some(&eng),
                None,
            )
            .await?;
            Ok(updated)
        } else {
            let waiting_on = if !eng.backend_done {
                WorkflowStage::BackendDev
            } else {
                WorkflowStage::FrontendDev
            };
            let updated = self
                .persist_transition(
                    run,
                    waiting_on,
                    WorkflowStatus::Running,
                    company_state,
                    Some(eng_json),
                )
                .await?;
            self.emit_stage_changed(
                run.id,
                run.session_id,
                stage,
                waiting_on,
                company_state.retry_count,
            )
            .await?;
            Ok(updated)
        }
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

    async fn dispatch_active_stage(
        &self,
        run_id: Uuid,
        session_id: Uuid,
        stage: WorkflowStage,
        company_state: &CompanyState,
        eng: Option<&EngineeringState>,
        extra: Option<(&str, serde_json::Value)>,
    ) -> Result<bool, WorkflowError> {
        if stage == WorkflowStage::ArchitectAndCode {
            let mut dispatched = false;
            if let Some(e) = eng {
                if !e.backend_done {
                    self.dispatch_stage(
                        run_id,
                        session_id,
                        WorkflowStage::BackendDev,
                        company_state,
                        Some(e),
                        extra.clone(),
                    )
                    .await?;
                    dispatched = true;
                }
                if !e.frontend_done {
                    self.dispatch_stage(
                        run_id,
                        session_id,
                        WorkflowStage::FrontendDev,
                        company_state,
                        Some(e),
                        extra,
                    )
                    .await?;
                    dispatched = true;
                }
            }
            return Ok(dispatched);
        }

        if stage.channel().is_some() {
            self.dispatch_stage(run_id, session_id, stage, company_state, eng, extra)
                .await?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn dispatch_stage(
        &self,
        run_id: Uuid,
        session_id: Uuid,
        stage: WorkflowStage,
        company_state: &CompanyState,
        eng: Option<&EngineeringState>,
        extra: Option<(&str, serde_json::Value)>,
    ) -> Result<(), WorkflowError> {
        let Some(channel) = stage.channel() else {
            return Ok(());
        };
        let input = build_stage_input(stage, company_state, eng, extra);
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

fn is_stage_active(current_stage: &str, candidate: WorkflowStage) -> bool {
    match (candidate, current_stage) {
        (WorkflowStage::BackendDev, "architect_and_code" | "backend_dev") => true,
        (WorkflowStage::FrontendDev, "architect_and_code" | "frontend_dev") => true,
        _ => current_stage == candidate.as_str(),
    }
}

/// The two branches that run in parallel inside `architect_and_code`.
fn is_engineering_worker(stage: WorkflowStage) -> bool {
    matches!(
        stage,
        WorkflowStage::BackendDev | WorkflowStage::FrontendDev
    )
}

/// Is the run inside the parallel engineering fan-out?
///
/// A run that failed inside the fan-out sits on the branch that gave up
/// (`backend_dev` / `frontend_dev`), not on `architect_and_code` — so
/// this is what tells the engine that the sibling branch is still part of
/// the same fan-out.
fn is_parallel_engineering_stage(current_stage: &str) -> bool {
    matches!(
        current_stage,
        "architect_and_code" | "backend_dev" | "frontend_dev"
    )
}

fn short_run_id(run_id: Uuid) -> String {
    let hex = run_id.simple().to_string();
    hex[..8].to_string()
}

fn extract_string_list(obj: &serde_json::Value, key: &str) -> Option<Vec<String>> {
    let arr = obj.get(key)?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
    )
}

pub(crate) fn parse_optional_engineering_state(
    raw: Option<&serde_json::Value>,
) -> Result<Option<EngineeringState>, WorkflowError> {
    match raw {
        Some(v) => Ok(Some(serde_json::from_value(v.clone())?)),
        None => Ok(None),
    }
}

fn parse_engineering_state(
    raw: Option<&serde_json::Value>,
    company: &CompanyState,
) -> Result<EngineeringState, WorkflowError> {
    if let Some(eng) = parse_optional_engineering_state(raw)? {
        return Ok(eng);
    }
    Ok(EngineeringState {
        prd_markdown: company.prd_markdown.clone(),
        repo_branch: company.repo_branch.clone(),
        architecture_spec: company.architecture_spec.clone(),
        api_contract: company.api_contract.clone(),
        qa_error_trace: company.qa_error_trace.clone(),
        changed_files: company.changed_files.clone(),
        ..Default::default()
    })
}

fn workspace_root_for_stage(stage: WorkflowStage, eng: &EngineeringState) -> Option<&str> {
    match stage {
        WorkflowStage::Architect | WorkflowStage::Integrator | WorkflowStage::QaRunner => {
            eng.integration_worktree.as_deref()
        }
        WorkflowStage::BackendDev => eng.backend_worktree.as_deref(),
        WorkflowStage::FrontendDev => eng.frontend_worktree.as_deref(),
        _ => None,
    }
}

/// The QA report an unfinished QA stage stands in for.
///
/// Shaped like the report the QA agent sends, so the engine has one path for
/// every non-passing verification.
fn incomplete_qa_report(error: &str) -> serde_json::Value {
    serde_json::json!({
        "passed": false,
        "outcome": QaOutcome::Incomplete.as_str(),
        "error_trace": format!("QA could not finish verification: {error}"),
    })
}

/// The failure text the planner works from. A report without any detail still
/// has to say *why* the run is going back to planning.
fn qa_failure_trace(outcome: QaOutcome, report: &serde_json::Value) -> String {
    non_empty_str(report, "error_trace")
        .or_else(|| non_empty_str(report, "summary"))
        .unwrap_or_else(|| {
            match outcome {
                QaOutcome::NoTests => "QA found no usable tests for this change",
                QaOutcome::Incomplete => "QA could not finish verification",
                QaOutcome::Passed | QaOutcome::Failed => "QA checks failed",
            }
            .to_string()
        })
}

/// Tests QA reported as missing or too thin.
fn qa_test_gaps(report: &serde_json::Value) -> Vec<String> {
    let mut gaps: Vec<String> = Vec::new();
    for gap in extract_string_list(report, "missing_tests").unwrap_or_default() {
        let gap = gap.trim();
        if !gap.is_empty() && !gaps.iter().any(|g| g == gap) {
            gaps.push(gap.to_string());
        }
    }
    gaps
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
    eng: Option<&EngineeringState>,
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
        map.insert(
            "changed_files".into(),
            serde_json::json!(state.changed_files),
        );
    }
    if let Some(trace) = &state.qa_error_trace {
        map.insert("qa_error_trace".into(), serde_json::json!(trace));
    }
    if let Some(outcome) = state.qa_outcome.filter(|o| !o.is_pass()) {
        map.insert("qa_outcome".into(), serde_json::json!(outcome.as_str()));
    }
    if !state.qa_test_gaps.is_empty() {
        map.insert("qa_test_gaps".into(), serde_json::json!(state.qa_test_gaps));
    }
    if !state.implementation_plan.is_empty() {
        map.insert(
            "implementation_plan".into(),
            serde_json::json!(state.implementation_plan),
        );
    }
    if let Some(repo_path) = &state.repo_path {
        map.insert("repo_path".into(), serde_json::json!(repo_path));
    }
    map.insert("repo_branch".into(), serde_json::json!(state.repo_branch));
    map.insert("retry_count".into(), serde_json::json!(state.retry_count));
    map.insert("max_retries".into(), serde_json::json!(state.max_retries));

    if let Some(e) = eng {
        if let Some(ws) = workspace_root_for_stage(stage, e) {
            map.insert("workspace_root".into(), serde_json::json!(ws));
        }
        map.insert(
            "integration_branch".into(),
            serde_json::json!(e.repo_branch),
        );
        if let Some(wt) = &e.integration_worktree {
            map.insert("integration_worktree".into(), serde_json::json!(wt));
        }
        if let Some(bb) = &e.backend_branch {
            map.insert("backend_branch".into(), serde_json::json!(bb));
            if stage == WorkflowStage::BackendDev {
                map.insert("branch".into(), serde_json::json!(bb));
            }
        }
        if let Some(fb) = &e.frontend_branch {
            map.insert("frontend_branch".into(), serde_json::json!(fb));
            if stage == WorkflowStage::FrontendDev {
                map.insert("branch".into(), serde_json::json!(fb));
            }
        }
        if let Some(bs) = &e.backend_summary {
            map.insert("backend_summary".into(), serde_json::json!(bs));
        }
        if let Some(fs) = &e.frontend_summary {
            map.insert("frontend_summary".into(), serde_json::json!(fs));
        }
        map.insert(
            "bugfix_target".into(),
            serde_json::json!(e.bugfix_target.as_str()),
        );
    }

    if let Some((k, v)) = extra {
        map.insert(k.to_string(), v);
    }
    serde_json::Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state() -> CompanyState {
        CompanyState::new(Uuid::new_v4(), "idea", "collection", None, "main", 3)
    }

    #[test]
    fn an_unfinished_qa_stage_stands_in_as_an_incomplete_non_pass() {
        let report = incomplete_qa_report("agent qa_runner hit MAX_ITERATIONS=400");
        let outcome = QaOutcome::from_report(
            report.get("passed").and_then(|v| v.as_bool()),
            report.get("outcome").and_then(|v| v.as_str()),
        );
        assert_eq!(outcome, QaOutcome::Incomplete);
        assert!(!outcome.is_pass());

        // The planner has to be told what went wrong, not just that it did.
        let trace = qa_failure_trace(outcome, &report);
        assert!(trace.contains("MAX_ITERATIONS=400"), "{trace}");
    }

    #[test]
    fn a_report_without_detail_still_explains_the_replan() {
        let bare = json!({ "passed": false });
        assert_eq!(
            qa_failure_trace(QaOutcome::Failed, &bare),
            "QA checks failed"
        );
        assert!(qa_failure_trace(QaOutcome::NoTests, &bare).contains("no usable tests"));
        assert!(qa_failure_trace(QaOutcome::Incomplete, &bare).contains("could not finish"));

        // A concrete trace beats the summary, and the summary beats the default.
        let both = json!({ "error_trace": "panic at main.rs:3", "summary": "build broke" });
        assert_eq!(
            qa_failure_trace(QaOutcome::Failed, &both),
            "panic at main.rs:3"
        );
        let summary_only = json!({ "summary": "no test runner configured" });
        assert_eq!(
            qa_failure_trace(QaOutcome::NoTests, &summary_only),
            "no test runner configured"
        );
    }

    #[test]
    fn test_gaps_are_trimmed_and_deduplicated() {
        let report = json!({
            "missing_tests": ["  api: empty filter ", "api: empty filter", "", "ui: export"]
        });
        assert_eq!(
            qa_test_gaps(&report),
            vec!["api: empty filter".to_string(), "ui: export".to_string()]
        );
        assert!(qa_test_gaps(&json!({})).is_empty());
    }

    #[test]
    fn the_plan_and_qa_findings_reach_the_agents_that_need_them() {
        let mut s = state();
        s.qa_outcome = Some(QaOutcome::NoTests);
        s.qa_error_trace = Some("no test runner configured".into());
        s.qa_test_gaps = vec!["api: empty filter".into()];
        s.implementation_plan = "1. add vitest\n2. cover the empty filter".into();

        for stage in [WorkflowStage::Architect, WorkflowStage::BackendDev] {
            let input = build_stage_input(stage, &s, None, None);
            assert_eq!(input["qa_outcome"], "no_tests");
            assert_eq!(input["qa_test_gaps"][0], "api: empty filter");
            assert_eq!(
                input["implementation_plan"],
                "1. add vitest\n2. cover the empty filter"
            );
        }
    }

    #[test]
    fn a_clean_state_sends_no_qa_or_plan_fields() {
        let input = build_stage_input(WorkflowStage::Architect, &state(), None, None);
        for key in ["qa_outcome", "qa_test_gaps", "implementation_plan"] {
            assert!(input.get(key).is_none(), "{key} leaked into a fresh run");
        }

        // A pass is not a finding: a later stage must not see one.
        let mut passed = state();
        passed.qa_outcome = Some(QaOutcome::Passed);
        let input = build_stage_input(WorkflowStage::Integrator, &passed, None, None);
        assert!(input.get("qa_outcome").is_none());
    }
}

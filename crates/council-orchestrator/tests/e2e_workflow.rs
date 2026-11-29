//! Live PostgreSQL end-to-end tests for [`council_orchestrator::workflow::WorkflowEngine`]
//! and the `/api/workflows` HTTP endpoints.
//!
//! Connects to `COUNCIL_DATABASE_URL` (default `postgres://council:council@127.0.0.1:5434/council`)
//! and skips cleanly only when PostgreSQL is unreachable.

use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use council_core::{
    channels, CompanyState, EngineeringState, EventEnvelope, EventKind, InterruptKind, PrdStatus,
    QaEscalationAction, ResumeDecision, WorkflowCommand, WorkflowStage,
};
use council_orchestrator::api::workflow_router;
use council_orchestrator::workflow::{
    StartWorkflowRequest, WorkflowEngine, WorkflowEventPublisher,
};
use council_orchestrator::worktree::{MergeOutcome, WorktreeManager};
use council_store::{NewArtifact, PgStore, WorkflowCheckpointRecord, WorkflowRunRecord};
use serde_json::json;
use tower::ServiceExt;
use uuid::Uuid;

const DEFAULT_DATABASE_URL: &str = "postgres://council:council@127.0.0.1:5434/council";

fn database_url() -> String {
    std::env::var("COUNCIL_DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string())
}

#[derive(Default)]
struct RecordingPublisher {
    events: Mutex<Vec<EventEnvelope>>,
}

impl RecordingPublisher {
    fn drain(&self) -> Vec<EventEnvelope> {
        let mut guard = self.events.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    fn snapshot(&self) -> Vec<EventEnvelope> {
        self.events.lock().unwrap().clone()
    }
}

#[async_trait]
impl WorkflowEventPublisher for RecordingPublisher {
    async fn publish(&self, env: &EventEnvelope) -> Result<(), String> {
        self.events.lock().unwrap().push(env.clone());
        Ok(())
    }
}

fn git_sync(args: &[&str]) {
    let out = StdCommand::new("git").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_temp_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_s = repo.to_str().unwrap();
    git_sync(&["-C", repo_s, "init", "-q", "-b", "main"]);
    git_sync(&["-C", repo_s, "config", "user.email", "test@example.com"]);
    git_sync(&["-C", repo_s, "config", "user.name", "Council Test"]);
    std::fs::write(repo.join("README.md"), "# App\n").unwrap();
    git_sync(&["-C", repo_s, "add", "README.md"]);
    git_sync(&["-C", repo_s, "commit", "-q", "-m", "initial commit"]);
    (dir, repo)
}

/// Remove the workflow rows a test created.
///
/// The e2e suite drives real workflows against the real Postgres, so
/// without this every `cargo test` leaves failed runs behind in the
/// console — and the startup recovery may re-dispatch them, spending agent
/// time on a test fixture.
async fn cleanup_runs(store: &PgStore, run_ids: &[Uuid]) {
    for id in run_ids {
        for sql in [
            "DELETE FROM artifacts WHERE run_id = $1",
            "DELETE FROM human_interrupts WHERE run_id = $1",
            "DELETE FROM workflow_checkpoints WHERE run_id = $1",
            "DELETE FROM workflow_runs WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(store.pool()).await;
        }
    }
}

#[tokio::test]
async fn workflow_hitl_crash_recovery_and_bounded_qa_retry() {
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipping e2e_workflow test: postgres unreachable at {url}: {e}");
            return;
        }
    };
    store.migrate().await.expect("migrations");

    let (dir, repo) = init_temp_repo();
    let worktrees = WorktreeManager::new(Some(dir.path().join("worktrees")));
    let pub1 = Arc::new(RecordingPublisher::default());
    let engine1 = WorkflowEngine::with_worktrees(store.clone(), pub1.clone(), worktrees.clone());

    let run = engine1
        .start_run(StartWorkflowRequest {
            project_id: None,
            name: Some(format!("Workflow E2E {}", Uuid::new_v4())),
            idea: Some("Build a multi-tenant audit log explorer".into()),
            repo_path: Some(repo.to_string_lossy().into_owned()),
            base_branch: Some("main".into()),
            template: None,
            max_retries: Some(3),
        })
        .await
        .expect("start_run");
    assert_eq!(run.current_stage, "market_research");
    assert_eq!(run.status, "running");

    let start_events = pub1.drain();
    assert!(start_events.iter().any(
        |e| matches!(e.event.kind, EventKind::WorkflowStarted { run_id, .. } if run_id == run.id)
    ));
    assert!(start_events.iter().any(|e| {
        e.channel == channels::STAGE_MARKET_RESEARCH
            && matches!(
                e.event.kind,
                EventKind::WorkflowStageAssigned {
                    stage: WorkflowStage::MarketResearch,
                    ..
                }
            )
    }));

    let cps0 = store.list_checkpoints(run.id).await.expect("cp0");
    assert_eq!(cps0.len(), 1);
    assert_eq!(cps0[0].seq, 0);
    assert_eq!(cps0[0].stage, "market_research");

    // Step 1: market_research -> prd_planner
    let after_research = engine1
        .complete_stage(
            run.id,
            WorkflowStage::MarketResearch,
            json!({ "summary": "Demand for immutable audit trails is strong." }),
        )
        .await
        .expect("complete market_research");
    assert_eq!(after_research.current_stage, "prd_planner");
    assert_eq!(after_research.status, "running");

    // Persist PRD artifact, then complete prd_planner -> human_approval (waiting_human).
    let prd_v1 = store
        .create_artifact(NewArtifact {
            id: None,
            run_id: run.id,
            kind: "prd".into(),
            title: "Audit Explorer PRD v1".into(),
            content_md: "# PRD v1\nInitial scope".into(),
            created_by: "prd_planner".into(),
        })
        .await
        .expect("prd artifact v1");

    let waiting_prd = engine1
        .complete_stage(run.id, WorkflowStage::PrdPlanner, json!({}))
        .await
        .expect("complete prd_planner");
    assert_eq!(waiting_prd.current_stage, "human_approval");
    assert_eq!(waiting_prd.status, "waiting_human");
    let state_waiting: CompanyState = serde_json::from_value(waiting_prd.company_state).unwrap();
    assert_eq!(state_waiting.prd_artifact_id, Some(prd_v1.id));
    assert_eq!(state_waiting.prd_status, PrdStatus::Pending);

    let pending = store
        .get_latest_pending_interrupt(run.id)
        .await
        .expect("pending interrupt")
        .expect("interrupt exists");
    assert_eq!(pending.kind, "prd_review");

    // Step 2: Simulate orchestrator crash/restart while parked at HITL gate.
    drop(engine1);
    let pub2 = Arc::new(RecordingPublisher::default());
    let engine2 = WorkflowEngine::with_worktrees(store.clone(), pub2.clone(), worktrees.clone());
    let recovery = engine2
        .recover_on_startup()
        .await
        .expect("recover_on_startup");
    assert!(recovery.waiting_human_runs.contains(&run.id));
    // Recovery must not fabricate duplicate InterruptRequested events for waiting runs.
    // Scoped to this run: the DB is shared, and recovery legitimately re-dispatches
    // other runs that are still `running`.
    let run_id_str = run.id.to_string();
    let own_events: Vec<_> = pub2
        .snapshot()
        .into_iter()
        .filter(|e| {
            serde_json::to_value(&e.event.kind)
                .ok()
                .and_then(|v| v.get("run_id").and_then(|r| r.as_str().map(str::to_owned)))
                .as_deref()
                == Some(run_id_str.as_str())
        })
        .collect();
    assert!(
        own_events.is_empty(),
        "recovery published events for a waiting run"
    );

    // Step 3: Reject PRD with human feedback -> routes back to prd_planner.
    let rejected = engine2
        .resume_run(
            run.id,
            None,
            ResumeDecision::PrdReview {
                approved: false,
                feedback: Some("Add enterprise SSO and export filters".into()),
            },
        )
        .await
        .expect("resume reject");
    assert_eq!(rejected.current_stage, "prd_planner");
    assert_eq!(rejected.status, "running");

    let reject_events = pub2.drain();
    assert!(reject_events.iter().any(|e| {
        matches!(
            e.event.kind,
            EventKind::InterruptResolved {
                kind: InterruptKind::PrdReview,
                ..
            }
        )
    }));
    let prd_reassigned = reject_events
        .iter()
        .find_map(|e| match &e.event.kind {
            EventKind::WorkflowStageAssigned {
                stage: WorkflowStage::PrdPlanner,
                input,
                ..
            } => Some(input.clone()),
            _ => None,
        })
        .expect("reassigned to prd_planner");
    assert_eq!(
        prd_reassigned["human_feedback"],
        "Add enterprise SSO and export filters"
    );

    // Complete revised PRD -> waiting_human -> approve -> architect (provisions integration worktree).
    let _waiting_prd_v2 = engine2
        .complete_stage(
            run.id,
            WorkflowStage::PrdPlanner,
            json!({ "prd_markdown": "# PRD v2\nIncludes SSO + filters" }),
        )
        .await
        .expect("complete prd_planner v2");
    pub2.drain();
    let approved = engine2
        .resume_run(
            run.id,
            None,
            ResumeDecision::PrdReview {
                approved: true,
                feedback: None,
            },
        )
        .await
        .expect("resume approve");
    assert_eq!(approved.current_stage, "architect");
    assert_eq!(approved.status, "running");
    let approved_state: CompanyState = serde_json::from_value(approved.company_state).unwrap();
    assert_eq!(approved_state.prd_status, PrdStatus::Approved);
    let eng_after_approve: EngineeringState =
        serde_json::from_value(approved.engineering_state.unwrap()).unwrap();
    let int_wt_path = PathBuf::from(
        eng_after_approve
            .integration_worktree
            .as_ref()
            .expect("integration worktree created"),
    );
    assert!(int_wt_path.join(".git").exists());
    let approve_events = pub2.drain();
    assert!(approve_events.iter().any(|e| {
        e.channel == channels::STAGE_ARCHITECT
            && matches!(
                &e.event.kind,
                EventKind::WorkflowStageAssigned {
                    stage: WorkflowStage::Architect,
                    input,
                    ..
                } if input["workspace_root"] == int_wt_path.to_str().unwrap()
            )
    }));

    // Step 4: Engineering Subgraph + Bounded QA retry loop (max_retries = 3).
    // Attempt 1: bugfix_target="both" -> parallel fan-out (-be || -fe) -> reverse fan-in -> integrator -> QA fail #1.
    let fanout_run = engine2
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({
                "architecture_spec": "Axum + Postgres backend, Svelte UI",
                "api_contract": "GET /api/audit",
                "bugfix_target": "both"
            }),
        )
        .await
        .expect("complete architect round 1");
    assert_eq!(fanout_run.current_stage, "architect_and_code");
    let eng_fanout: EngineeringState =
        serde_json::from_value(fanout_run.engineering_state.unwrap()).unwrap();
    let be_wt = PathBuf::from(eng_fanout.backend_worktree.as_ref().unwrap());
    let fe_wt = PathBuf::from(eng_fanout.frontend_worktree.as_ref().unwrap());
    assert!(be_wt.join(".git").exists());
    assert!(fe_wt.join(".git").exists());
    assert_ne!(be_wt, fe_wt);

    // Commit isolated backend & frontend files in their respective worktrees; main repo untouched.
    std::fs::write(be_wt.join("api.rs"), "pub fn audit() {}\n").unwrap();
    git_sync(&["-C", be_wt.to_str().unwrap(), "add", "api.rs"]);
    git_sync(&[
        "-C",
        be_wt.to_str().unwrap(),
        "commit",
        "-q",
        "-m",
        "add api",
    ]);
    std::fs::write(fe_wt.join("App.svelte"), "<h1>Audit</h1>\n").unwrap();
    git_sync(&["-C", fe_wt.to_str().unwrap(), "add", "App.svelte"]);
    git_sync(&[
        "-C",
        fe_wt.to_str().unwrap(),
        "commit",
        "-q",
        "-m",
        "add ui",
    ]);
    assert!(!repo.join("api.rs").exists());
    assert!(!repo.join("App.svelte").exists());

    // Simulated crash mid-parallel-fanout re-dispatches both unfinished workers with exact worktrees.
    let fanout_rec_pub = Arc::new(RecordingPublisher::default());
    let fanout_rec_eng =
        WorkflowEngine::with_worktrees(store.clone(), fanout_rec_pub.clone(), worktrees.clone());
    let rec_mid = fanout_rec_eng.recover_on_startup().await.unwrap();
    assert!(rec_mid.redispatched_runs.contains(&run.id));
    let mid_events = fanout_rec_pub.drain();
    assert!(mid_events.iter().any(|e| {
        e.channel == channels::STAGE_BACKEND_DEV
            && matches!(&e.event.kind, EventKind::WorkflowStageAssigned { input, .. } if input["workspace_root"] == be_wt.to_str().unwrap())
    }));
    assert!(mid_events.iter().any(|e| {
        e.channel == channels::STAGE_FRONTEND_DEV
            && matches!(&e.event.kind, EventKind::WorkflowStageAssigned { input, .. } if input["workspace_root"] == fe_wt.to_str().unwrap())
    }));

    // Complete frontend_dev FIRST -> run stays running on backend_dev barrier (no integrator yet).
    pub2.drain();
    let after_fe = engine2
        .complete_stage(
            run.id,
            WorkflowStage::FrontendDev,
            json!({ "summary": "Built audit UI", "changed_files": ["App.svelte"] }),
        )
        .await
        .expect("complete frontend_dev");
    assert_eq!(after_fe.current_stage, "backend_dev");
    assert!(!pub2
        .snapshot()
        .iter()
        .any(|e| e.channel == channels::STAGE_INTEGRATOR));
    // Duplicate frontend_dev completion must be rejected cleanly.
    assert!(engine2
        .complete_stage(run.id, WorkflowStage::FrontendDev, json!({}))
        .await
        .is_err());

    // Complete backend_dev -> barrier releases Integrator with both branch summaries.
    let after_be = engine2
        .complete_stage(
            run.id,
            WorkflowStage::BackendDev,
            json!({ "summary": "Built audit API", "changed_files": ["api.rs"] }),
        )
        .await
        .expect("complete backend_dev");
    assert_eq!(after_be.current_stage, "integrator");
    let barrier_events = pub2.drain();
    assert!(barrier_events.iter().any(|e| {
        e.channel == channels::STAGE_INTEGRATOR
            && matches!(
                &e.event.kind,
                EventKind::WorkflowStageAssigned {
                    stage: WorkflowStage::Integrator,
                    input,
                    ..
                } if input["workspace_root"] == int_wt_path.to_str().unwrap()
                    && input["backend_summary"] == "Built audit API"
                    && input["frontend_summary"] == "Built audit UI"
            )
    }));

    // Integrator merges -be and -fe branches into integration worktree cleanly, then completes.
    assert_eq!(
        worktrees
            .merge_branch_into(&int_wt_path, eng_fanout.backend_branch.as_deref().unwrap())
            .await
            .unwrap(),
        MergeOutcome::Clean
    );
    assert_eq!(
        worktrees
            .merge_branch_into(&int_wt_path, eng_fanout.frontend_branch.as_deref().unwrap())
            .await
            .unwrap(),
        MergeOutcome::Clean
    );
    assert!(int_wt_path.join("api.rs").exists());
    assert!(int_wt_path.join("App.svelte").exists());

    let qa_ready1 = engine2
        .complete_stage(run.id, WorkflowStage::Integrator, json!({}))
        .await
        .expect("complete integrator 1");
    assert_eq!(qa_ready1.current_stage, "qa_runner");
    // Temporary worker worktrees removed; integration worktree kept for QA.
    assert!(!be_wt.exists());
    assert!(!fe_wt.exists());
    assert!(int_wt_path.exists());

    let after_fail1 = engine2
        .complete_stage(
            run.id,
            WorkflowStage::QaRunner,
            json!({ "passed": false, "error_trace": "backend panic on empty filter" }),
        )
        .await
        .expect("qa fail 1");
    assert_eq!(after_fail1.retry_count, 1);
    assert_eq!(after_fail1.current_stage, "architect");

    // Attempt 2: smart bugfix_target="backend_only" skips frontend_dev completely.
    pub2.drain();
    let be_only = engine2
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({ "bugfix_target": "backend_only" }),
        )
        .await
        .expect("architect backend_only");
    assert_eq!(be_only.current_stage, "backend_dev");
    let be_only_events = pub2.drain();
    assert!(be_only_events
        .iter()
        .any(|e| e.channel == channels::STAGE_BACKEND_DEV));
    assert!(!be_only_events
        .iter()
        .any(|e| e.channel == channels::STAGE_FRONTEND_DEV));
    assert!(!fe_wt.exists());

    let int_round2 = engine2
        .complete_stage(
            run.id,
            WorkflowStage::BackendDev,
            json!({ "summary": "Fixed panic", "changed_files": ["api.rs"] }),
        )
        .await
        .expect("backend_only dev done");
    assert_eq!(int_round2.current_stage, "integrator");
    let cs_r2: CompanyState = serde_json::from_value(int_round2.company_state).unwrap();
    assert_eq!(cs_r2.changed_files, vec!["App.svelte", "api.rs"]);

    engine2
        .complete_stage(run.id, WorkflowStage::Integrator, json!({}))
        .await
        .unwrap();
    let after_fail2 = engine2
        .complete_stage(
            run.id,
            WorkflowStage::QaRunner,
            json!({ "passed": false, "error_trace": "css overflow on mobile" }),
        )
        .await
        .expect("qa fail 2");
    assert_eq!(after_fail2.retry_count, 2);
    assert_eq!(after_fail2.current_stage, "architect");

    // Attempt 3: frontend_only -> QA fails -> retry_count == 3 -> human_escalation.
    pub2.drain();
    let fe_only = engine2
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({ "bugfix_target": "frontend_only" }),
        )
        .await
        .expect("architect frontend_only");
    assert_eq!(fe_only.current_stage, "frontend_dev");
    let fe_only_events = pub2.drain();
    assert!(fe_only_events
        .iter()
        .any(|e| e.channel == channels::STAGE_FRONTEND_DEV));
    assert!(!fe_only_events
        .iter()
        .any(|e| e.channel == channels::STAGE_BACKEND_DEV));

    let int_round3 = engine2
        .complete_stage(
            run.id,
            WorkflowStage::FrontendDev,
            json!({ "summary": "Adjusted layout" }),
        )
        .await
        .unwrap();
    assert_eq!(int_round3.current_stage, "integrator");
    engine2
        .complete_stage(run.id, WorkflowStage::Integrator, json!({}))
        .await
        .unwrap();
    let after_fail3 = engine2
        .complete_stage(
            run.id,
            WorkflowStage::QaRunner,
            json!({ "passed": false, "error_trace": "export timeout" }),
        )
        .await
        .expect("qa fail 3");
    assert_eq!(after_fail3.retry_count, 3);
    assert_eq!(after_fail3.current_stage, "human_escalation");
    assert_eq!(after_fail3.status, "waiting_human");

    let esc_interrupt = store
        .get_latest_pending_interrupt(run.id)
        .await
        .expect("escalation interrupt")
        .expect("pending escalation exists");
    assert_eq!(esc_interrupt.kind, "qa_escalation");

    // Step 5: Simulate restart while paused at qa_escalation.
    drop(engine2);
    let pub3 = Arc::new(RecordingPublisher::default());
    let engine3 = WorkflowEngine::with_worktrees(store.clone(), pub3.clone(), worktrees.clone());
    let recovery2 = engine3
        .recover_on_startup()
        .await
        .expect("recover_on_startup 2");
    assert!(recovery2.waiting_human_runs.contains(&run.id));

    // Resume qa_escalation with retry + operator guidance -> resets retry_count = 0 at architect.
    let retried = engine3
        .resume_run(
            run.id,
            Some(esc_interrupt.id),
            ResumeDecision::QaEscalation {
                action: QaEscalationAction::Retry,
                guidance: Some("Guard against empty CSV exports".into()),
            },
        )
        .await
        .expect("resume qa_escalation retry");
    assert_eq!(retried.current_stage, "architect");
    assert_eq!(retried.status, "running");
    assert_eq!(retried.retry_count, 0);

    // Final backend_only fix + integrator + passing QA.
    engine3
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({ "bugfix_target": "backend_only" }),
        )
        .await
        .unwrap();
    engine3
        .complete_stage(
            run.id,
            WorkflowStage::BackendDev,
            json!({ "changed_files": ["src/export.rs"] }),
        )
        .await
        .unwrap();
    engine3
        .complete_stage(run.id, WorkflowStage::Integrator, json!({}))
        .await
        .unwrap();

    pub3.drain();
    let completed = engine3
        .complete_stage(
            run.id,
            WorkflowStage::QaRunner,
            json!({ "passed": true, "summary": "All unit and integration tests passed." }),
        )
        .await
        .expect("qa pass");
    assert_eq!(completed.current_stage, "completed");
    assert_eq!(completed.status, "completed");

    let final_events = pub3.drain();
    assert!(final_events.iter().any(
        |e| matches!(e.event.kind, EventKind::WorkflowCompleted { run_id, .. } if run_id == run.id)
    ));
    assert!(final_events
        .iter()
        .any(|e| matches!(e.event.kind, EventKind::SessionCompleted { .. })));

    let cps = store.list_checkpoints(run.id).await.expect("all cps");
    let seqs: Vec<i32> = cps.iter().map(|c| c.seq).collect();
    let expected_seqs: Vec<i32> = (0..cps.len() as i32).collect();
    assert_eq!(seqs, expected_seqs, "checkpoint seqs must be monotonic");
    assert_eq!(cps.last().unwrap().stage, "completed");

    cleanup_runs(&store, &[run.id]).await;
    assert!(store.delete_project(run.project_id).await.unwrap());
}

#[tokio::test]
async fn workflow_qa_abort_and_ask_user_interrupt_and_http_api() {
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipping e2e_workflow http test: postgres unreachable at {url}: {e}");
            return;
        }
    };
    store.migrate().await.expect("migrations");

    let publisher = Arc::new(RecordingPublisher::default());
    let engine = Arc::new(WorkflowEngine::new(store.clone(), publisher.clone()));
    let app = workflow_router(engine.clone());

    // 1. POST /api/workflows creates a new run at market_research.
    let create_req = Request::builder()
        .method("POST")
        .uri("/api/workflows")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": format!("HTTP E2E {}", Uuid::new_v4()),
                "idea": "Build a self-hosted analytics widget",
                "max_retries": 1
            })
            .to_string(),
        ))
        .unwrap();
    let create_resp = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(create_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let run: WorkflowRunRecord = serde_json::from_slice(&body).unwrap();
    assert_eq!(run.current_stage, "market_research");

    // 2. Agent calls ask_user -> workflow pauses with waiting_human.
    engine
        .handle_command(WorkflowCommand::RequestAskUser {
            run_id: run.id,
            session_id: run.session_id,
            agent: "market_researcher".into(),
            question: "Target enterprise or SMB tier?".into(),
        })
        .await
        .expect("ask_user command");

    // Mismatched resume decision kind returns 400 Bad Request and keeps interrupt pending.
    let mismatch_req = Request::builder()
        .method("POST")
        .uri(format!("/api/workflows/{}/resume", run.id))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "kind": "prd_review", "approved": true }).to_string(),
        ))
        .unwrap();
    let mismatch_resp = app.clone().oneshot(mismatch_req).await.unwrap();
    assert_eq!(mismatch_resp.status(), StatusCode::BAD_REQUEST);

    // Valid ask_user answer resumes market_research and passes human_answer to stage input.
    publisher.drain();
    let answer_req = Request::builder()
        .method("POST")
        .uri(format!("/api/workflows/{}/resume", run.id))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "kind": "ask_user", "answer": "Target mid-market B2B SaaS." }).to_string(),
        ))
        .unwrap();
    let answer_resp = app.clone().oneshot(answer_req).await.unwrap();
    assert_eq!(answer_resp.status(), StatusCode::OK);
    let answer_events = publisher.drain();
    assert!(answer_events.iter().any(|e| {
        matches!(
            &e.event.kind,
            EventKind::WorkflowStageAssigned {
                stage: WorkflowStage::MarketResearch,
                input,
                ..
            } if input["human_answer"] == "Target mid-market B2B SaaS."
        )
    }));

    // 3. Test startup recovery re-dispatching an active `running` run.
    let fresh_pub = Arc::new(RecordingPublisher::default());
    let recovered_engine = WorkflowEngine::new(store.clone(), fresh_pub.clone());
    let recovery = recovered_engine
        .recover_on_startup()
        .await
        .expect("recover running");
    assert!(recovery.redispatched_runs.contains(&run.id));
    assert!(fresh_pub.snapshot().iter().any(|e| matches!(
        e.event.kind,
        EventKind::WorkflowStageAssigned {
            run_id,
            stage: WorkflowStage::MarketResearch,
            ..
        } if run_id == run.id
    )));

    // 4. Advance to PRD approval, approve via HTTP, fail QA (max_retries=1 -> immediate escalation), abort via HTTP.
    engine
        .complete_stage(
            run.id,
            WorkflowStage::MarketResearch,
            json!({ "summary": "Mid-market B2B SaaS demand validated" }),
        )
        .await
        .unwrap();
    engine
        .complete_stage(
            run.id,
            WorkflowStage::PrdPlanner,
            json!({ "prd_markdown": "# PRD\nAnalytics widget" }),
        )
        .await
        .unwrap();

    let approve_req = Request::builder()
        .method("POST")
        .uri(format!("/api/workflows/{}/resume", run.id))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "kind": "prd_review", "approved": true }).to_string(),
        ))
        .unwrap();
    let approve_resp = app.clone().oneshot(approve_req).await.unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    engine
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({ "bugfix_target": "backend_only" }),
        )
        .await
        .unwrap();
    engine
        .complete_stage(
            run.id,
            WorkflowStage::BackendDev,
            json!({ "changed_files": ["src/widget.rs"] }),
        )
        .await
        .unwrap();
    engine
        .complete_stage(run.id, WorkflowStage::Integrator, json!({}))
        .await
        .unwrap();
    let escalated = engine
        .complete_stage(
            run.id,
            WorkflowStage::QaRunner,
            json!({ "passed": false, "error_trace": "widget panic" }),
        )
        .await
        .unwrap();
    assert_eq!(escalated.current_stage, "human_escalation");
    assert_eq!(escalated.status, "waiting_human");

    let abort_req = Request::builder()
        .method("POST")
        .uri(format!("/api/workflows/{}/resume", run.id))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "kind": "qa_escalation",
                "action": "abort",
                "guidance": "Defer widget release"
            })
            .to_string(),
        ))
        .unwrap();
    let abort_resp = app.clone().oneshot(abort_req).await.unwrap();
    assert_eq!(abort_resp.status(), StatusCode::OK);
    let aborted_body = axum::body::to_bytes(abort_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let aborted_run: WorkflowRunRecord = serde_json::from_slice(&aborted_body).unwrap();
    assert_eq!(aborted_run.status, "aborted");
    assert_eq!(aborted_run.current_stage, "aborted");

    // Verify GET /checkpoints, /interrupts, /artifacts, and /:id.
    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/workflows/{}", run.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);

    let cp_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/workflows/{}/checkpoints", run.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cp_resp.status(), StatusCode::OK);
    let cp_bytes = axum::body::to_bytes(cp_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let cps: Vec<WorkflowCheckpointRecord> = serde_json::from_slice(&cp_bytes).unwrap();
    assert!(cps.len() >= 8);

    let art_resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/workflows/{}/artifacts", run.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(art_resp.status(), StatusCode::OK);

    cleanup_runs(&store, &[run.id]).await;
    assert!(store.delete_project(run.project_id).await.unwrap());
}

/// Regression: approving a PRD resolves the interrupt and *then* provisions the
/// integration worktree. When that provisioning failed (repo_path not a git
/// repo) the interrupt stayed resolved, stranding the run on `waiting_human`
/// with nothing left to approve.
#[tokio::test]
async fn failed_prd_approval_reopens_interrupt_so_operator_can_retry() {
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipping e2e_workflow test: postgres unreachable at {url}: {e}");
            return;
        }
    };
    store.migrate().await.expect("migrations");

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_s = repo.to_str().unwrap().to_string();

    let publisher = Arc::new(RecordingPublisher::default());
    let worktrees = WorktreeManager::new(Some(dir.path().join("worktrees")));
    let engine = WorkflowEngine::with_worktrees(store.clone(), publisher.clone(), worktrees);

    let run = engine
        .start_run(StartWorkflowRequest {
            project_id: None,
            name: Some(format!("Reopen E2E {}", Uuid::new_v4())),
            idea: Some("CRM".into()),
            repo_path: Some(repo_s.clone()),
            base_branch: Some("main".into()),
            template: None,
            max_retries: Some(3),
        })
        .await
        .expect("start_run");
    engine
        .complete_stage(
            run.id,
            WorkflowStage::MarketResearch,
            json!({ "summary": "s" }),
        )
        .await
        .expect("complete market_research");
    store
        .create_artifact(NewArtifact {
            id: None,
            run_id: run.id,
            kind: "prd".into(),
            title: "PRD".into(),
            content_md: "# PRD".into(),
            created_by: "prd_planner".into(),
        })
        .await
        .expect("prd artifact");
    let parked = engine
        .complete_stage(run.id, WorkflowStage::PrdPlanner, json!({}))
        .await
        .expect("complete prd_planner");
    assert_eq!(parked.status, "waiting_human");

    let approve = || ResumeDecision::PrdReview {
        approved: true,
        feedback: None,
    };

    // repo_path exists but is not a git repo: provisioning fails.
    let failed = engine.resume_run(run.id, None, approve()).await;
    assert!(failed.is_err(), "approval must fail without a git repo");

    let after_fail = store.get_workflow_run(run.id).await.unwrap().unwrap();
    assert_eq!(after_fail.status, "waiting_human");
    assert_eq!(after_fail.current_stage, "human_approval");
    let reopened = store
        .get_latest_pending_interrupt(run.id)
        .await
        .unwrap()
        .expect("interrupt must be pending again");
    assert_eq!(reopened.kind, "prd_review");
    assert!(reopened.decision.is_none());
    assert!(reopened.resolved_at.is_none());

    // Operator fixes the repo and approves again: the same gate now works.
    git_sync(&["-C", &repo_s, "init", "-q", "-b", "main"]);
    git_sync(&["-C", &repo_s, "config", "user.email", "test@example.com"]);
    git_sync(&["-C", &repo_s, "config", "user.name", "Council Test"]);
    git_sync(&[
        "-C",
        &repo_s,
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "initial commit",
    ]);

    let resumed = engine
        .resume_run(run.id, None, approve())
        .await
        .expect("approval succeeds once the repo is valid");
    assert_eq!(resumed.status, "running");
    assert_eq!(resumed.current_stage, "architect");
    assert!(store
        .get_latest_pending_interrupt(run.id)
        .await
        .unwrap()
        .is_none());

    // The DB is shared with other tests (and `recover_on_startup` re-dispatches
    // every `running` run), so leave this run terminal and then remove it —
    // a leftover test run would show up in the console as a failed run.
    engine
        .fail_stage(run.id, WorkflowStage::Architect, "test cleanup".into())
        .await
        .expect("finish run");
    cleanup_runs(&store, &[run.id]).await;
}

#[tokio::test]
async fn sibling_branch_report_survives_a_failed_run_and_retry_re_dispatches() {
    // Two things are covered here:
    //
    //  1. A branch that reports after its sibling failed the run must not
    //     have its report thrown away. The run stays failed, but the
    //     branch's summary and changed files are recorded — the operator
    //     needs them to decide what to do next.
    //  2. `retry_run` puts the run back on its feet at the stage it died
    //     on and re-dispatches every branch that has not reported.
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipping e2e_workflow test: postgres unreachable at {url}: {e}");
            return;
        }
    };
    store.migrate().await.expect("migrations");

    let (dir, repo) = init_temp_repo();
    let worktrees = WorktreeManager::new(Some(dir.path().join("worktrees")));
    let publisher = Arc::new(RecordingPublisher::default());
    let engine =
        WorkflowEngine::with_worktrees(store.clone(), publisher.clone(), worktrees.clone());

    let run = engine
        .start_run(StartWorkflowRequest {
            project_id: None,
            name: Some(format!("Retry E2E {}", Uuid::new_v4())),
            idea: Some("Build a customer relationship system".into()),
            repo_path: Some(repo.to_string_lossy().into_owned()),
            base_branch: Some("main".into()),
            template: None,
            max_retries: Some(3),
        })
        .await
        .expect("start_run");

    engine
        .complete_stage(
            run.id,
            WorkflowStage::MarketResearch,
            json!({ "summary": "In-house CRM is the right call." }),
        )
        .await
        .expect("complete market_research");
    engine
        .complete_stage(
            run.id,
            WorkflowStage::PrdPlanner,
            json!({ "prd_markdown": "# PRD\nTurkish, project-centric" }),
        )
        .await
        .expect("complete prd_planner");
    engine
        .resume_run(
            run.id,
            None,
            ResumeDecision::PrdReview {
                approved: true,
                feedback: None,
            },
        )
        .await
        .expect("approve prd");
    let architect_stage = engine
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({
                "architecture_spec": "Fastify + Drizzle API, React UI",
                "api_contract": "REST under /api/v1",
            }),
        )
        .await
        .expect("complete architect");
    assert_eq!(architect_stage.current_stage, "architect_and_code");

    // One branch fails the run.
    let failed = engine
        .fail_stage(
            run.id,
            WorkflowStage::FrontendDev,
            "frontend incomplete".to_string(),
        )
        .await
        .expect("fail frontend_dev");
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.current_stage, "frontend_dev");
    publisher.drain();

    // The sibling reports afterwards. Its report must be recorded, not
    // rejected with "expected running".
    let late = engine
        .complete_stage(
            run.id,
            WorkflowStage::BackendDev,
            json!({ "summary": "Built the API", "changed_files": ["apps/api/src/server.ts"] }),
        )
        .await
        .expect("late backend report is recorded");
    assert_eq!(late.status, "failed", "the run stays failed");
    let eng_after_late: EngineeringState =
        serde_json::from_value(late.engineering_state.clone().unwrap()).unwrap();
    assert!(eng_after_late.backend_done, "the late report was recorded");
    assert_eq!(
        eng_after_late.backend_summary.as_deref(),
        Some("Built the API")
    );

    // Retry: the run is re-opened and both branches are re-dispatched.
    let retried = engine.retry_run(run.id).await.expect("retry_run");
    assert_eq!(retried.status, "running");
    assert_eq!(retried.current_stage, "architect_and_code");
    let eng_after_retry: EngineeringState =
        serde_json::from_value(retried.engineering_state.clone().unwrap()).unwrap();
    assert!(
        !eng_after_retry.frontend_done,
        "the failed branch owes a report"
    );
    assert!(
        !eng_after_retry.backend_done,
        "the sibling branch is re-dispatched too"
    );

    let retry_events = publisher.drain();
    assert!(retry_events.iter().any(|e| {
        e.channel == channels::STAGE_BACKEND_DEV
            && matches!(
                &e.event.kind,
                EventKind::WorkflowStageAssigned {
                    stage: WorkflowStage::BackendDev,
                    ..
                }
            )
    }));
    assert!(retry_events.iter().any(|e| {
        e.channel == channels::STAGE_FRONTEND_DEV
            && matches!(
                &e.event.kind,
                EventKind::WorkflowStageAssigned {
                    stage: WorkflowStage::FrontendDev,
                    ..
                }
            )
    }));

    // A run that is not failed cannot be retried.
    assert!(engine.retry_run(run.id).await.is_err());

    cleanup_runs(&store, &[run.id]).await;
}

/// Input of the most recent assignment of `stage` that the engine published.
fn last_assigned_input(events: &[EventEnvelope], stage: WorkflowStage) -> serde_json::Value {
    events
        .iter()
        .rev()
        .find_map(|e| match &e.event.kind {
            EventKind::WorkflowStageAssigned {
                stage: assigned,
                input,
                ..
            } if *assigned == stage => Some(input.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {stage:?} assignment was published"))
}

/// Drive a fresh run (no git repo) from `market_research` to the architect.
async fn advance_to_architect(engine: &WorkflowEngine, run_id: Uuid) {
    engine
        .complete_stage(
            run_id,
            WorkflowStage::MarketResearch,
            json!({ "summary": "demand validated" }),
        )
        .await
        .unwrap();
    engine
        .complete_stage(
            run_id,
            WorkflowStage::PrdPlanner,
            json!({ "prd_markdown": "# PRD\nWidget" }),
        )
        .await
        .unwrap();
    engine
        .resume_run(
            run_id,
            None,
            ResumeDecision::PrdReview {
                approved: true,
                feedback: None,
            },
        )
        .await
        .unwrap();
}

/// Drive a run from the architect through a backend-only build to QA.
async fn advance_architect_to_qa(
    engine: &WorkflowEngine,
    run_id: Uuid,
    architect_output: serde_json::Value,
) {
    engine
        .complete_stage(run_id, WorkflowStage::Architect, architect_output)
        .await
        .unwrap();
    engine
        .complete_stage(
            run_id,
            WorkflowStage::BackendDev,
            json!({ "changed_files": ["src/widget.rs"] }),
        )
        .await
        .unwrap();
    engine
        .complete_stage(run_id, WorkflowStage::Integrator, json!({}))
        .await
        .unwrap();
}

/// QA that cannot finish, or that finds nothing to run, reports back instead
/// of killing the run: the architect plans the fixes and the tests to add, and
/// the developer receives that plan.
#[tokio::test]
async fn qa_that_cannot_finish_or_finds_no_tests_replans_instead_of_failing() {
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipping e2e_workflow qa replan test: postgres unreachable at {url}: {e}");
            return;
        }
    };
    store.migrate().await.expect("migrations");

    let publisher = Arc::new(RecordingPublisher::default());
    let engine = WorkflowEngine::new(store.clone(), publisher.clone());
    let run = engine
        .start_run(StartWorkflowRequest {
            project_id: None,
            name: Some(format!("QA Replan E2E {}", Uuid::new_v4())),
            idea: Some("Build a self-hosted analytics widget".into()),
            repo_path: None,
            base_branch: None,
            template: None,
            max_retries: Some(4),
        })
        .await
        .expect("start_run");
    advance_to_architect(&engine, run.id).await;
    advance_architect_to_qa(&engine, run.id, json!({ "bugfix_target": "backend_only" })).await;

    // --- 1. The QA agent dies (budget, crash, watchdog): the engine's
    // `fail_stage` is how every one of those reaches it.
    publisher.drain();
    let replanned = engine
        .fail_stage(
            run.id,
            WorkflowStage::QaRunner,
            "agent qa_runner hit MAX_ITERATIONS=400 without calling complete_stage".into(),
        )
        .await
        .expect("an unfinished QA stage is handled, not rejected");
    assert_eq!(replanned.status, "running", "the run must not be failed");
    assert_eq!(replanned.current_stage, "architect");
    assert_eq!(
        replanned.retry_count, 1,
        "it still counts against the bound"
    );

    let events = publisher.drain();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.event.kind, EventKind::WorkflowFailed { .. })),
        "an unfinished QA stage must not publish workflow_failed"
    );
    let architect_input = last_assigned_input(&events, WorkflowStage::Architect);
    assert_eq!(architect_input["qa_outcome"], "incomplete");
    assert!(architect_input["qa_error_trace"]
        .as_str()
        .unwrap()
        .contains("MAX_ITERATIONS=400"));

    // --- 2. The architect plans; the developer receives the plan.
    engine
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({
                "bugfix_target": "backend_only",
                "implementation_plan": "1. [backend] add the missing `test` script",
            }),
        )
        .await
        .unwrap();
    let dev_input = last_assigned_input(&publisher.drain(), WorkflowStage::BackendDev);
    assert_eq!(
        dev_input["implementation_plan"],
        "1. [backend] add the missing `test` script"
    );
    assert_eq!(dev_input["qa_outcome"], "incomplete");

    engine
        .complete_stage(
            run.id,
            WorkflowStage::BackendDev,
            json!({ "changed_files": ["package.json"] }),
        )
        .await
        .unwrap();
    engine
        .complete_stage(run.id, WorkflowStage::Integrator, json!({}))
        .await
        .unwrap();

    // --- 3. QA runs but there are no tests to run.
    publisher.drain();
    let no_tests = engine
        .complete_stage(
            run.id,
            WorkflowStage::QaRunner,
            json!({
                "passed": false,
                "outcome": "no_tests",
                "error_trace": "no test runner configured",
                "missing_tests": ["api: empty filter", " api: empty filter ", "ui: export"],
            }),
        )
        .await
        .unwrap();
    assert_eq!(no_tests.current_stage, "architect");
    assert_eq!(no_tests.retry_count, 2);

    let architect_input = last_assigned_input(&publisher.drain(), WorkflowStage::Architect);
    assert_eq!(architect_input["qa_outcome"], "no_tests");
    assert_eq!(
        architect_input["qa_test_gaps"],
        json!(["api: empty filter", "ui: export"]),
        "gaps are trimmed and de-duplicated"
    );
    assert!(
        architect_input.get("implementation_plan").is_none(),
        "the previous plan answered a different failure and must not be reused"
    );

    // --- 4. The architect wrote its plan as an artifact but left it out of
    // its report: the engine falls back to the artifact.
    store
        .create_artifact(NewArtifact {
            id: None,
            run_id: run.id,
            kind: "implementation_plan".into(),
            title: "Add the missing tests".into(),
            content_md: "1. [backend] add tests for the empty filter".into(),
            created_by: "architect".into(),
        })
        .await
        .unwrap();
    engine
        .complete_stage(
            run.id,
            WorkflowStage::Architect,
            json!({ "bugfix_target": "backend_only" }),
        )
        .await
        .unwrap();
    let dev_input = last_assigned_input(&publisher.drain(), WorkflowStage::BackendDev);
    assert_eq!(
        dev_input["implementation_plan"],
        "1. [backend] add tests for the empty filter"
    );
    assert_eq!(dev_input["qa_test_gaps"][0], "api: empty filter");

    // --- 5. The tests are in, QA passes, and the run completes.
    engine
        .complete_stage(run.id, WorkflowStage::BackendDev, json!({}))
        .await
        .unwrap();
    engine
        .complete_stage(run.id, WorkflowStage::Integrator, json!({}))
        .await
        .unwrap();
    let done = engine
        .complete_stage(
            run.id,
            WorkflowStage::QaRunner,
            json!({ "passed": true, "outcome": "passed", "summary": "12 tests passed" }),
        )
        .await
        .unwrap();
    assert_eq!(done.status, "completed");
    let state: CompanyState = serde_json::from_value(done.company_state).unwrap();
    assert!(state.qa_passed);
    assert_eq!(state.qa_outcome, Some(council_core::QaOutcome::Passed));
    assert!(state.qa_test_gaps.is_empty(), "a pass clears the gaps");

    cleanup_runs(&store, &[run.id]).await;
    assert!(store.delete_project(run.project_id).await.unwrap());
}

/// An unfinished QA stage is bounded like any other QA failure: once the
/// retries are spent the operator decides, and sees why.
#[tokio::test]
async fn unfinished_qa_escalates_to_the_operator_when_retries_are_exhausted() {
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "skipping e2e_workflow qa escalation test: postgres unreachable at {url}: {e}"
            );
            return;
        }
    };
    store.migrate().await.expect("migrations");

    let publisher = Arc::new(RecordingPublisher::default());
    let engine = WorkflowEngine::new(store.clone(), publisher.clone());
    let run = engine
        .start_run(StartWorkflowRequest {
            project_id: None,
            name: Some(format!("QA Escalation E2E {}", Uuid::new_v4())),
            idea: Some("Build a self-hosted analytics widget".into()),
            repo_path: None,
            base_branch: None,
            template: None,
            max_retries: Some(1),
        })
        .await
        .expect("start_run");
    advance_to_architect(&engine, run.id).await;
    advance_architect_to_qa(&engine, run.id, json!({ "bugfix_target": "backend_only" })).await;

    let escalated = engine
        .fail_stage(
            run.id,
            WorkflowStage::QaRunner,
            "stage watchdog: agent `qa_runner` stopped reporting".into(),
        )
        .await
        .expect("an unfinished QA stage is handled, not rejected");
    assert_eq!(escalated.current_stage, "human_escalation");
    assert_eq!(escalated.status, "waiting_human");

    let interrupt = store
        .get_latest_pending_interrupt(run.id)
        .await
        .unwrap()
        .expect("a qa_escalation interrupt is waiting for the operator");
    assert_eq!(interrupt.kind, InterruptKind::QaEscalation.as_str());
    assert_eq!(interrupt.payload["qa_outcome"], "incomplete");
    assert!(interrupt.payload["qa_error_trace"]
        .as_str()
        .unwrap()
        .contains("stopped reporting"));

    cleanup_runs(&store, &[run.id]).await;
    assert!(store.delete_project(run.project_id).await.unwrap());
}

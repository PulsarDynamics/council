//! Live PostgreSQL end-to-end tests for [`council_orchestrator::workflow::WorkflowEngine`]
//! and the `/api/workflows` HTTP endpoints.
//!
//! Connects to `COUNCIL_DATABASE_URL` (default `postgres://council:council@127.0.0.1:5434/council`)
//! and skips cleanly only when PostgreSQL is unreachable.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use council_core::{
    channels, CompanyState, EventEnvelope, EventKind, InterruptKind, PrdStatus,
    QaEscalationAction, ResumeDecision, WorkflowCommand, WorkflowStage,
};
use council_orchestrator::api::workflow_router;
use council_orchestrator::workflow::{
    StartWorkflowRequest, WorkflowEngine, WorkflowEventPublisher,
};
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

    let pub1 = Arc::new(RecordingPublisher::default());
    let engine1 = WorkflowEngine::new(store.clone(), pub1.clone());

    let run = engine1
        .start_run(StartWorkflowRequest {
            project_id: None,
            name: Some(format!("Workflow E2E {}", Uuid::new_v4())),
            idea: Some("Build a multi-tenant audit log explorer".into()),
            repo_path: Some("/tmp/audit-repo".into()),
            base_branch: Some("main".into()),
            template: None,
            max_retries: Some(3),
        })
        .await
        .expect("start_run");
    assert_eq!(run.current_stage, "market_research");
    assert_eq!(run.status, "running");

    let start_events = pub1.drain();
    assert!(start_events
        .iter()
        .any(|e| matches!(e.event.kind, EventKind::WorkflowStarted { run_id, .. } if run_id == run.id)));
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
    let engine2 = WorkflowEngine::new(store.clone(), pub2.clone());
    let recovery = engine2.recover_on_startup().await.expect("recover_on_startup");
    assert!(recovery.waiting_human_runs.contains(&run.id));
    // Recovery must not fabricate duplicate InterruptRequested events for waiting runs.
    assert!(pub2.snapshot().is_empty());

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

    // Complete revised PRD -> waiting_human -> approve -> architect_and_code.
    let _waiting_prd_v2 = engine2
        .complete_stage(
            run.id,
            WorkflowStage::PrdPlanner,
            json!({ "prd_markdown": "# PRD v2\nIncludes SSO + filters" }),
        )
        .await
        .expect("complete prd_planner v2");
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
    assert_eq!(approved.current_stage, "architect_and_code");
    assert_eq!(approved.status, "running");
    let approved_state: CompanyState = serde_json::from_value(approved.company_state).unwrap();
    assert_eq!(approved_state.prd_status, PrdStatus::Approved);

    // Step 4: Bounded QA retry loop (max_retries = 3).
    // Fail #1 & #2 route back to architect_and_code; Fail #3 triggers human_escalation.
    for attempt in 1..=3 {
        let qa_ready = engine2
            .complete_stage(
                run.id,
                WorkflowStage::ArchitectAndCode,
                json!({
                    "architecture_spec": "Axum + Postgres backend",
                    "changed_files": ["src/api.rs", "ui/src/App.svelte", "src/api.rs"]
                }),
            )
            .await
            .expect("complete architect_and_code");
        assert_eq!(qa_ready.current_stage, "qa_runner");
        let cs: CompanyState = serde_json::from_value(qa_ready.company_state).unwrap();
        assert_eq!(cs.changed_files, vec!["src/api.rs", "ui/src/App.svelte"]);

        let after_fail = engine2
            .complete_stage(
                run.id,
                WorkflowStage::QaRunner,
                json!({
                    "passed": false,
                    "error_trace": format!("test suite failed on attempt {attempt}")
                }),
            )
            .await
            .expect("complete qa_runner failure");
        assert_eq!(after_fail.retry_count, attempt);
        if attempt < 3 {
            assert_eq!(after_fail.current_stage, "architect_and_code");
            assert_eq!(after_fail.status, "running");
        } else {
            assert_eq!(after_fail.current_stage, "human_escalation");
            assert_eq!(after_fail.status, "waiting_human");
        }
    }

    let esc_interrupt = store
        .get_latest_pending_interrupt(run.id)
        .await
        .expect("escalation interrupt")
        .expect("pending escalation exists");
    assert_eq!(esc_interrupt.kind, "qa_escalation");

    // Step 5: Simulate another restart while paused at qa_escalation, plus an
    // active running run to test both recovery branches together.
    drop(engine2);
    let pub3 = Arc::new(RecordingPublisher::default());
    let engine3 = WorkflowEngine::new(store.clone(), pub3.clone());
    let recovery2 = engine3.recover_on_startup().await.expect("recover_on_startup 2");
    assert!(recovery2.waiting_human_runs.contains(&run.id));

    // Resume qa_escalation with retry + operator guidance -> resets retry_count = 0.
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
    assert_eq!(retried.current_stage, "architect_and_code");
    assert_eq!(retried.status, "running");
    assert_eq!(retried.retry_count, 0);

    // Final fix + passing QA.
    let _ = engine3
        .complete_stage(
            run.id,
            WorkflowStage::ArchitectAndCode,
            json!({ "changed_files": ["src/export.rs"] }),
        )
        .await
        .expect("final architect_and_code");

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
    assert!(final_events
        .iter()
        .any(|e| matches!(e.event.kind, EventKind::WorkflowCompleted { run_id, .. } if run_id == run.id)));
    assert!(final_events
        .iter()
        .any(|e| matches!(e.event.kind, EventKind::SessionCompleted { .. })));

    let cps = store.list_checkpoints(run.id).await.expect("all cps");
    let seqs: Vec<i32> = cps.iter().map(|c| c.seq).collect();
    let expected_seqs: Vec<i32> = (0..cps.len() as i32).collect();
    assert_eq!(seqs, expected_seqs, "checkpoint seqs must be monotonic");
    assert_eq!(cps.last().unwrap().stage, "completed");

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
            WorkflowStage::ArchitectAndCode,
            json!({ "changed_files": ["src/widget.rs"] }),
        )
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

    assert!(store.delete_project(run.project_id).await.unwrap());
}

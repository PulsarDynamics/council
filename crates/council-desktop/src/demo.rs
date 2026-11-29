//! Offline and headless demo fixtures mirroring `ui/src/lib/mock.ts` and `ui/src/lib/companyMock.ts`.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use council_core::{
    AgentLifecycle, BugfixTarget, CompanyState, EngineeringState, Event, EventEnvelope, EventKind,
    FileChangeKind, PrdStatus, ProviderEntry, ProviderKind, QaOutcome, Task, TaskStatus,
};
use council_knowledge::{Citation, SearchHit, SourceSummary, SourceType};
use council_orchestrator::api::{AgentDto, ProvidersView, SessionMeta};
use council_store::{
    ArtifactRecord, HumanInterruptRecord, Project, WorkflowCheckpointRecord, WorkflowRunRecord,
};
use serde_json::json;
use uuid::Uuid;

use crate::state::{CouncilApp, DemoScenario, StreamSource};

fn anchor_time() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-20T07:20:00Z")
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn ago(minutes: i64) -> DateTime<Utc> {
    anchor_time() - Duration::minutes(minutes)
}

fn fixed_uuid(n: u128) -> Uuid {
    Uuid::from_u128(0x1111_2222_3333_4444_8555_0000_0000_0000u128 + n)
}

fn mk_event(
    session_id: Uuid,
    id_num: u128,
    channel: &str,
    mins_ago: i64,
    kind: EventKind,
) -> EventEnvelope {
    EventEnvelope {
        channel: channel.to_string(),
        event: Event {
            id: fixed_uuid(1000 + id_num),
            session_id,
            kind,
            timestamp: ago(mins_ago),
        },
    }
}

/// Populate the Console, History, and Settings views with a realistic demo session.
pub fn populate_console_demo(app: &mut CouncilApp) {
    app.stream_source = StreamSource::Mock;
    let sid = fixed_uuid(1);
    let goal = "Add a Stripe webhook handler that records failed payments";

    let t1 = fixed_uuid(101);
    let t2 = fixed_uuid(102);
    let t3 = fixed_uuid(103);

    let make_task = |id: Uuid,
                     title: &str,
                     desc: &str,
                     status: TaskStatus,
                     owner: Option<&str>,
                     deps: Vec<Uuid>,
                     output: Option<serde_json::Value>| Task {
        id,
        session_id: sid,
        title: title.to_string(),
        description: desc.to_string(),
        status,
        created_by: "planner".to_string(),
        owner: owner.map(str::to_string),
        depends_on: deps,
        metadata: json!({}),
        output,
        error: None,
        created_at: ago(8),
        updated_at: ago(2),
        claimed_at: owner.map(|_| ago(5)),
        completed_at: matches!(status, TaskStatus::Completed).then(|| ago(2)),
    };

    let task1_done = make_task(
        t1,
        "Validate Stripe-Signature header on webhook POST",
        "Verify HMAC-SHA256 webhook signature before decoding payload.",
        TaskStatus::Completed,
        Some("designer"),
        vec![],
        Some(json!({ "files_changed": ["crates/council-core/src/event.rs"] })),
    );
    let task2_active = make_task(
        t2,
        "Persist failed_payment records in PostgreSQL",
        "Add idempotent insert on invoice.payment_failed webhook delivery.",
        TaskStatus::InProgress,
        Some("implementer"),
        vec![t1],
        None,
    );
    let task3_pending = make_task(
        t3,
        "Add /healthz endpoint verifying Redis ping",
        "Ensure readiness probe checks bus connection.",
        TaskStatus::Pending,
        None,
        vec![t2],
        None,
    );

    let events = vec![
        mk_event(
            sid,
            1,
            "broadcast",
            10,
            EventKind::SessionCreated {
                goal: goal.to_string(),
            },
        ),
        mk_event(
            sid,
            2,
            "goal",
            10,
            EventKind::UserMessage {
                content: goal.to_string(),
            },
        ),
        mk_event(
            sid,
            3,
            "broadcast",
            9,
            EventKind::AgentStatus {
                agent: "planner".into(),
                status: AgentLifecycle::Working,
            },
        ),
        mk_event(
            sid,
            4,
            "plan",
            8,
            EventKind::AgentMessage {
                agent: "planner".into(),
                content: "Plan:\n  1. Validate Stripe-Signature header on webhook POST\n  2. Persist failed_payment records in PostgreSQL\n  3. Add /healthz endpoint verifying Redis ping".into(),
            },
        ),
        mk_event(
            sid,
            5,
            "tasks",
            8,
            EventKind::TaskCreated {
                task: make_task(t1, &task1_done.title, &task1_done.description, TaskStatus::Pending, None, vec![], None),
            },
        ),
        mk_event(
            sid,
            6,
            "tasks",
            8,
            EventKind::TaskCreated {
                task: make_task(t2, &task2_active.title, &task2_active.description, TaskStatus::Pending, None, vec![t1], None),
            },
        ),
        mk_event(
            sid,
            7,
            "tasks",
            8,
            EventKind::TaskCreated {
                task: task3_pending.clone(),
            },
        ),
        mk_event(
            sid,
            8,
            "plan",
            7,
            EventKind::LlmCall {
                agent: "planner".into(),
                model: "gpt-5.5".into(),
                prompt_tokens: 412,
                completion_tokens: 86,
                duration_ms: 1320,
            },
        ),
        mk_event(
            sid,
            9,
            "broadcast",
            7,
            EventKind::AgentStatus {
                agent: "planner".into(),
                status: AgentLifecycle::Idle,
            },
        ),
        mk_event(
            sid,
            10,
            "broadcast",
            6,
            EventKind::AgentStatus {
                agent: "designer".into(),
                status: AgentLifecycle::Working,
            },
        ),
        mk_event(
            sid,
            11,
            "spec",
            6,
            EventKind::ToolCall {
                agent: "designer".into(),
                tool: "read_file".into(),
                args: json!({ "path": "crates/council-core/src/event.rs" }),
            },
        ),
        mk_event(
            sid,
            12,
            "spec",
            5,
            EventKind::ToolResult {
                agent: "designer".into(),
                tool: "read_file".into(),
                result: json!({ "lines": 142 }),
                error: None,
            },
        ),
        mk_event(
            sid,
            13,
            "spec",
            5,
            EventKind::AgentMessage {
                agent: "designer".into(),
                content: "Spec:\n  - Verify `Stripe-Signature` HMAC within 300s tolerance\n  - Store `payment_intent_id`, `failure_code`, `attempt_count` in `failed_payments`".into(),
            },
        ),
        mk_event(
            sid,
            14,
            "tasks",
            5,
            EventKind::TaskCompleted {
                task: task1_done.clone(),
            },
        ),
        mk_event(
            sid,
            15,
            "broadcast",
            4,
            EventKind::AgentStatus {
                agent: "designer".into(),
                status: AgentLifecycle::Idle,
            },
        ),
        mk_event(
            sid,
            16,
            "broadcast",
            3,
            EventKind::AgentStatus {
                agent: "implementer".into(),
                status: AgentLifecycle::Working,
            },
        ),
        mk_event(
            sid,
            17,
            "tasks",
            3,
            EventKind::TaskClaimed {
                task: task2_active.clone(),
            },
        ),
        mk_event(
            sid,
            18,
            "result",
            2,
            EventKind::FileChange {
                path: "crates/council-core/src/event.rs".into(),
                kind: FileChangeKind::Modified,
                diff: Some("@@ -42,6 +42,10 @@\n+    pub channel: String,\n".into()),
            },
        ),
        mk_event(
            sid,
            19,
            "result",
            2,
            EventKind::AgentMessage {
                agent: "implementer".into(),
                content: "Implemented webhook signature check and failed payment ledger handler; running tests next.".into(),
            },
        ),
    ];

    app.events.clear();
    app.tasks_by_id.clear();
    app.active_session_id = None;
    for env in events {
        app.track_event(env);
    }
    app.selected_event_id = app.events.last().map(|e| e.event.id);
    app.selected_task_id = Some(t2);

    // Seed History & Settings demo records too.
    let sid2 = fixed_uuid(2);
    app.history_sessions = vec![
        SessionMeta {
            id: sid,
            goal: goal.to_string(),
            created_at: ago(10).to_rfc3339(),
            completed_at: None,
            status: "running".into(),
            event_count: app.events.len() as u64,
        },
        SessionMeta {
            id: sid2,
            goal: "Build a habit tracker with streaks".into(),
            created_at: ago(85).to_rfc3339(),
            completed_at: Some(ago(78).to_rfc3339()),
            status: "completed".into(),
            event_count: 14,
        },
    ];
    app.history_active_session_id = Some(sid);
    app.history_active_events = app.events.clone();

    let starter_dtos: Vec<AgentDto> = app
        .loaded_agents
        .iter()
        .map(|a| AgentDto {
            name: a.id.clone(),
            subscribes: a.subscribes.clone(),
            publishes: a.publishes.clone(),
            model: a.model.clone(),
            provider: a.provider.clone(),
            tools: vec![
                "read_file".into(),
                "write_file".into(),
                "run_command".into(),
            ],
            sandbox_enabled: a.sandbox_enabled,
            sandbox_image: a.sandbox_image.clone(),
        })
        .collect();
    if app.settings_agents.is_empty() {
        app.settings_agents = starter_dtos;
        app.sync_agent_drafts();
    }
    if app.providers_view.is_none() {
        let mut custom = BTreeMap::new();
        custom.insert(
            "local-llama".into(),
            ProviderEntry {
                kind: ProviderKind::OpenAiChat,
                base_url: "http://localhost:11434/v1".into(),
                api_key: String::new(),
                default_model: "llama3.2".into(),
            },
        );
        app.providers_view = Some(ProvidersView {
            path: "~/.config/council/providers.toml".into(),
            providers: custom,
        });
    }
}

/// Populate AI Company & Knowledge Base offline demo scenarios.
pub fn populate_company_demo(app: &mut CouncilApp, initial_scenario: DemoScenario) {
    let project_id = fixed_uuid(500);
    let prd_art_id = fixed_uuid(510);

    let prd_md = "# Product Requirements Document - Acme Edge Telemetry\n\n\
## 1. Problem & Goal\n\
Engineers running multi-agent sandboxes lack deterministic build-time metrics and auditable artifact history across retries.\n\n\
## 2. Functional Requirements\n\
- **FR-1**: Stream structured JSON telemetry from each worker worktree into PostgreSQL `workflow_checkpoints`.\n\
- **FR-2**: Enforce container resource caps (`--cap-drop=ALL`, `--network=none`, memory/PID limits) on untrusted test suites.\n\
- **FR-3**: Surface clickable Qdrant citations (`doc_id`, page, line range, section) beside every research synthesis.\n\n\
## 3. Non-Goals\n\
- Multi-tenant billing or external SaaS user accounts.\n\n\
## 4. Acceptance Criteria\n\
1. Backend API exposes `GET /api/metrics/summary` returning p95 latency and retry counts.\n\
2. Frontend dashboard filters events by agent role and displays citation drawers.";

    let market_md = "# Market Research - Developer Agent Observability\n\n\
- **Hybrid Retrieval**: Dense + sparse BM25 Reciprocal Rank Fusion outperforms single-vector cosine search on technical API queries and error traces.\n\
- **Worktree Isolation**: Parallel coding agents require separate filesystem roots (`-be` and `-fe`) before deterministic branch integration.\n\
- **Operator Trust**: Human-in-the-loop gates before architecture commit cut wasted token spend during ambiguous product asks.";

    let arch_md = "# System Architecture & Worktree Layout\n\n\
## Backend (`backend_dev` in `-be`)\n\
- Add `TelemetrySummaryHandler` in `src/telemetry.rs` backed by SQLx runtime queries.\n\
- Emit structured `artifact_created` and `workflow_stage_changed` events onto Redis.\n\n\
## Frontend (`frontend_dev` in `-fe`)\n\
- Add telemetry summary panel consuming `GET /api/metrics/summary`.\n\
- Render reactive Rune UI state with live updates.";

    let api_contract_md = "# API Contract v1\n\n\
```http\n\
GET /api/metrics/summary?run_id=<uuid>\n\
200 OK\n\
{\n  \"run_id\": \"...\",\n  \"retry_count\": 0,\n  \"p95_stage_ms\": 1420,\n  \"sandboxed_commands\": 6\n}\n\
```";

    let qa_report_md = "# QA Verification Report\n\n\
- `cargo test --workspace`: **FAILED** on `telemetry::tests::summary_p95_rounding`\n\
- `cargo clippy --all-targets`: **PASSED** (0 errors, 0 warnings)\n\n\
```\n\
thread 'telemetry::tests::summary_p95_rounding' panicked at src/telemetry.rs:88:9:\n\
assertion failed: left == 1420 (got 1419)\n\
```";

    let project = Project {
        id: project_id,
        name: "Acme Edge Telemetry".into(),
        idea:
            "Build an isolated edge telemetry service with hybrid Qdrant docs & native Rune desktop"
                .into(),
        repo_path: Some("/workspace/acme-telemetry".into()),
        base_branch: "main".into(),
        qdrant_collection: "project_demo_01".into(),
        created_at: ago(120),
        updated_at: ago(2),
    };

    let mut runs = Vec::new();
    let mut checkpoints_by_run: HashMap<Uuid, Vec<WorkflowCheckpointRecord>> = HashMap::new();
    let mut artifacts_by_run: HashMap<Uuid, Vec<ArtifactRecord>> = HashMap::new();
    let mut interrupts_by_run: HashMap<Uuid, Vec<HumanInterruptRecord>> = HashMap::new();

    for (idx, scenario) in DemoScenario::ALL.iter().copied().enumerate() {
        let run_id = fixed_uuid(600 + idx as u128);
        let sess_id = fixed_uuid(700 + idx as u128);
        let mins_ago = match scenario {
            DemoScenario::PrdReview => 2,
            DemoScenario::QaEscalation => 18,
            DemoScenario::AskUser => 35,
            DemoScenario::Completed => 90,
        };

        let retry_count = match scenario {
            DemoScenario::QaEscalation => 3,
            DemoScenario::Completed => 1,
            _ => 0,
        };

        let qa_error_trace = (scenario == DemoScenario::QaEscalation).then(|| {
            "telemetry::tests::summary_p95_rounding panicked at src/telemetry.rs:88: left == 1420 (got 1419)".to_string()
        });

        let changed_files = if scenario == DemoScenario::PrdReview {
            Vec::new()
        } else {
            vec![
                "src/telemetry.rs".into(),
                "src/api/metrics.rs".into(),
                "crates/council-desktop/src/views/console.rs".into(),
            ]
        };

        let company_state = CompanyState {
            project_id,
            idea: project.idea.clone(),
            market_research_summary: "Hybrid dense+sparse retrieval + isolated Git worktrees + HITL PRD gates drive 3x higher first-pass QA accuracy.".into(),
            research_collection_id: "project_demo_01".into(),
            prd_artifact_id: Some(prd_art_id),
            prd_markdown: prd_md.into(),
            prd_status: if scenario == DemoScenario::PrdReview {
                PrdStatus::Pending
            } else {
                PrdStatus::Approved
            },
            human_feedback: (scenario == DemoScenario::Completed)
                .then(|| "Keep API contract backward compatible with v2.".into()),
            repo_path: Some("/workspace/acme-telemetry".into()),
            repo_branch: "main".into(),
            architecture_spec: if scenario == DemoScenario::PrdReview {
                String::new()
            } else {
                arch_md.into()
            },
            api_contract: if scenario == DemoScenario::PrdReview {
                String::new()
            } else {
                api_contract_md.into()
            },
            changed_files: changed_files.clone(),
            qa_passed: scenario == DemoScenario::Completed,
            qa_error_trace: qa_error_trace.clone(),
            qa_outcome: match scenario {
                DemoScenario::QaEscalation => Some(QaOutcome::Failed),
                DemoScenario::Completed => Some(QaOutcome::Passed),
                _ => None,
            },
            qa_test_gaps: Vec::new(),
            implementation_plan: String::new(),
            retry_count,
            max_retries: 3,
        };

        let eng_state = if scenario == DemoScenario::PrdReview {
            None
        } else {
            Some(
                serde_json::to_value(EngineeringState {
                    prd_markdown: prd_md.into(),
                    repo_branch: "main".into(),
                    architecture_spec: arch_md.into(),
                    api_contract: api_contract_md.into(),
                    qa_error_trace,
                    changed_files,
                    bugfix_target: if scenario == DemoScenario::QaEscalation {
                        BugfixTarget::BackendOnly
                    } else {
                        BugfixTarget::Both
                    },
                    integration_worktree: Some(format!(
                        "/tmp/council-worktrees/{}/integration",
                        &run_id.to_string()[..8]
                    )),
                    backend_branch: Some(format!("council/{}/be", &run_id.to_string()[..8])),
                    frontend_branch: Some(format!("council/{}/fe", &run_id.to_string()[..8])),
                    backend_worktree: Some(format!(
                        "/tmp/council-worktrees/{}/be",
                        &run_id.to_string()[..8]
                    )),
                    frontend_worktree: Some(format!(
                        "/tmp/council-worktrees/{}/fe",
                        &run_id.to_string()[..8]
                    )),
                    backend_summary: Some(
                        "Implemented GET /api/metrics/summary handler & SQLx query".into(),
                    ),
                    frontend_summary: (scenario != DemoScenario::AskUser)
                        .then(|| "Added native Rune telemetry panel matching contract v1".into()),
                    backend_done: true,
                    frontend_done: scenario != DemoScenario::AskUser,
                })
                .unwrap_or_default(),
            )
        };

        let current_stage = scenario.stage_label().to_string();
        let status = if scenario == DemoScenario::Completed {
            "completed".to_string()
        } else {
            "waiting_human".to_string()
        };

        runs.push(WorkflowRunRecord {
            id: run_id,
            project_id,
            session_id: sess_id,
            template: "ai_company".into(),
            current_stage,
            status,
            company_state: serde_json::to_value(&company_state).unwrap_or_default(),
            engineering_state: eng_state,
            retry_count: retry_count as i32,
            max_retries: 3,
            created_at: ago(mins_ago + 15),
            updated_at: ago(mins_ago),
        });

        let mut arts = vec![
            ArtifactRecord {
                id: fixed_uuid(800 + idx as u128 * 10),
                run_id,
                kind: "market_research".into(),
                version: 1,
                title: "Market Research - Developer Agent Observability".into(),
                content_md: market_md.into(),
                created_by: "market_researcher".into(),
                created_at: ago(mins_ago + 12),
            },
            ArtifactRecord {
                id: fixed_uuid(801 + idx as u128 * 10),
                run_id,
                kind: "prd".into(),
                version: 1,
                title: "PRD v1 - Edge Telemetry".into(),
                content_md: prd_md.into(),
                created_by: "prd_planner".into(),
                created_at: ago(mins_ago + 9),
            },
        ];

        if scenario != DemoScenario::PrdReview {
            arts.push(ArtifactRecord {
                id: fixed_uuid(802 + idx as u128 * 10),
                run_id,
                kind: "prd".into(),
                version: 2,
                title: "PRD v2 - Edge Telemetry (Revised Scope)".into(),
                content_md: format!("{prd_md}\n\n_Approved for parallel engineering subgraph._"),
                created_by: "prd_planner".into(),
                created_at: ago(mins_ago + 7),
            });
            arts.push(ArtifactRecord {
                id: fixed_uuid(803 + idx as u128 * 10),
                run_id,
                kind: "architecture_spec".into(),
                version: 1,
                title: "Architecture Spec - Worktree Split".into(),
                content_md: arch_md.into(),
                created_by: "architect".into(),
                created_at: ago(mins_ago + 5),
            });
            arts.push(ArtifactRecord {
                id: fixed_uuid(804 + idx as u128 * 10),
                run_id,
                kind: "api_contract".into(),
                version: 1,
                title: "HTTP Metrics Contract".into(),
                content_md: api_contract_md.into(),
                created_by: "architect".into(),
                created_at: ago(mins_ago + 5),
            });
        }
        if scenario == DemoScenario::QaEscalation || scenario == DemoScenario::Completed {
            arts.push(ArtifactRecord {
                id: fixed_uuid(805 + idx as u128 * 10),
                run_id,
                kind: "qa_report".into(),
                version: 1,
                title: if scenario == DemoScenario::Completed {
                    "QA Verification - All Suites Green".into()
                } else {
                    "QA Report - Retry 3 Failure".into()
                },
                content_md: if scenario == DemoScenario::Completed {
                    "# QA Report\n\n- `cargo test --workspace`: **PASSED**\n- `cargo clippy --all-targets`: **PASSED**\n".into()
                } else {
                    qa_report_md.into()
                },
                created_by: "qa_runner".into(),
                created_at: ago(mins_ago + 1),
            });
        }
        artifacts_by_run.insert(run_id, arts);

        let mut cps = vec![
            WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 1),
                run_id,
                seq: 1,
                stage: "market_research".into(),
                state_snapshot: json!({ "note": "Indexed 3 sources into project_demo_01" }),
                created_at: ago(mins_ago + 12),
            },
            WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 2),
                run_id,
                seq: 2,
                stage: "prd_planner".into(),
                state_snapshot: json!({ "prd_artifact_id": prd_art_id }),
                created_at: ago(mins_ago + 9),
            },
            WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 3),
                run_id,
                seq: 3,
                stage: "human_approval".into(),
                state_snapshot: json!({ "prd_status": company_state.prd_status }),
                created_at: ago(mins_ago + 8),
            },
        ];
        if scenario != DemoScenario::PrdReview {
            cps.push(WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 4),
                run_id,
                seq: 4,
                stage: "architect".into(),
                state_snapshot: json!({ "bugfix_target": "both" }),
                created_at: ago(mins_ago + 6),
            });
            cps.push(WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 5),
                run_id,
                seq: 5,
                stage: "backend_dev".into(),
                state_snapshot: json!({ "branch": format!("council/{}/be", &run_id.to_string()[..8]) }),
                created_at: ago(mins_ago + 4),
            });
        }
        if scenario == DemoScenario::QaEscalation || scenario == DemoScenario::Completed {
            cps.push(WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 6),
                run_id,
                seq: 6,
                stage: "frontend_dev".into(),
                state_snapshot: json!({ "branch": format!("council/{}/fe", &run_id.to_string()[..8]) }),
                created_at: ago(mins_ago + 4),
            });
            cps.push(WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 7),
                run_id,
                seq: 7,
                stage: "integrator".into(),
                state_snapshot: json!({ "merged": ["backend_dev", "frontend_dev"] }),
                created_at: ago(mins_ago + 2),
            });
            cps.push(WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 8),
                run_id,
                seq: 8,
                stage: "qa_runner".into(),
                state_snapshot: json!({ "qa_passed": company_state.qa_passed }),
                created_at: ago(mins_ago + 1),
            });
        }
        if scenario == DemoScenario::QaEscalation {
            cps.push(WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 9),
                run_id,
                seq: 9,
                stage: "human_escalation".into(),
                state_snapshot: json!({ "retry_count": 3, "max_retries": 3 }),
                created_at: ago(mins_ago),
            });
        } else if scenario == DemoScenario::Completed {
            cps.push(WorkflowCheckpointRecord {
                id: fixed_uuid(900 + idx as u128 * 20 + 9),
                run_id,
                seq: 9,
                stage: "completed".into(),
                state_snapshot: json!({ "summary": "All tests green in Docker sandbox." }),
                created_at: ago(mins_ago),
            });
        }
        checkpoints_by_run.insert(run_id, cps);

        let mut ints = Vec::new();
        match scenario {
            DemoScenario::PrdReview => {
                ints.push(HumanInterruptRecord {
                    id: fixed_uuid(950),
                    run_id,
                    session_id: sess_id,
                    kind: "prd_review".into(),
                    payload: json!({
                        "run_id": run_id,
                        "prd_artifact_id": prd_art_id,
                        "prd_markdown": prd_md,
                        "market_research_summary": company_state.market_research_summary,
                    }),
                    status: "pending".into(),
                    decision: None,
                    created_at: ago(mins_ago),
                    resolved_at: None,
                });
            }
            DemoScenario::QaEscalation => {
                ints.push(HumanInterruptRecord {
                    id: fixed_uuid(951),
                    run_id,
                    session_id: sess_id,
                    kind: "qa_escalation".into(),
                    payload: json!({
                        "run_id": run_id,
                        "retry_count": 3,
                        "max_retries": 3,
                        "qa_error_trace": company_state.qa_error_trace,
                        "changed_files": company_state.changed_files,
                    }),
                    status: "pending".into(),
                    decision: None,
                    created_at: ago(mins_ago),
                    resolved_at: None,
                });
            }
            DemoScenario::AskUser => {
                ints.push(HumanInterruptRecord {
                    id: fixed_uuid(952),
                    run_id,
                    session_id: sess_id,
                    kind: "ask_user".into(),
                    payload: json!({
                        "run_id": run_id,
                        "agent": "frontend_dev",
                        "stage": "frontend_dev",
                        "question": "Should /api/metrics/summary render latency in milliseconds (ms) or seconds (s) in the console table?",
                    }),
                    status: "pending".into(),
                    decision: None,
                    created_at: ago(mins_ago),
                    resolved_at: None,
                });
            }
            DemoScenario::Completed => {}
        }
        interrupts_by_run.insert(run_id, ints);
    }

    let sources = vec![
        SourceSummary {
            doc_id: fixed_uuid(401),
            title: "Mixedbread Platform Architecture Overview".into(),
            source_uri: "upload://Overview_of_Mixedbread_AI_Platform.pdf".into(),
            source_type: SourceType::Pdf,
            chunk_count: 14,
            ingested_by: "user".into(),
            ingested_at: ago(65),
        },
        SourceSummary {
            doc_id: fixed_uuid(402),
            title: "Qdrant Hybrid Search & RRF Fusion Notes".into(),
            source_uri: "https://qdrant.tech/documentation/concepts/hybrid-queries/".into(),
            source_type: SourceType::Web,
            chunk_count: 8,
            ingested_by: "market_researcher".into(),
            ingested_at: ago(42),
        },
        SourceSummary {
            doc_id: fixed_uuid(403),
            title: "src/telemetry.rs".into(),
            source_uri: "workspace://src/telemetry.rs".into(),
            source_type: SourceType::Code,
            chunk_count: 6,
            ingested_by: "architect".into(),
            ingested_at: ago(15),
        },
    ];

    let search_hits = vec![
        SearchHit {
            score: 0.94,
            text: "Combine dense semantic vectors with sparse BM25 lexical signals via Reciprocal Rank Fusion (RRF), then optionally apply late-interaction ColBERT MaxSim reranking for auditable page-level citations.".into(),
            citation: Citation {
                doc_id: fixed_uuid(401),
                source_type: SourceType::Pdf,
                source_uri: "upload://Overview_of_Mixedbread_AI_Platform.pdf".into(),
                title: "Mixedbread Platform Architecture Overview".into(),
                chunk_index: 3,
                page: Some(4),
                line_start: None,
                line_end: None,
                section: Some("3.2 Hybrid Retrieval & Late Interaction".into()),
                bbox: Some([0.12, 0.24, 0.88, 0.41]),
            },
            ingested_by: "user".into(),
            ingested_at: ago(65),
        },
        SearchHit {
            score: 0.86,
            text: "Prefetch both dense and sparse candidates per shard and fuse rankings deterministically using RRF without calibrating incompatible similarity scales.".into(),
            citation: Citation {
                doc_id: fixed_uuid(402),
                source_type: SourceType::Web,
                source_uri: "https://qdrant.tech/documentation/concepts/hybrid-queries/".into(),
                title: "Qdrant Hybrid Search & RRF Fusion Notes".into(),
                chunk_index: 1,
                page: None,
                line_start: None,
                line_end: None,
                section: Some("Reciprocal Rank Fusion (RRF)".into()),
                bbox: None,
            },
            ingested_by: "market_researcher".into(),
            ingested_at: ago(42),
        },
        SearchHit {
            score: 0.78,
            text: "pub async fn summarize_run(pg: &PgStore, run_id: Uuid) -> Result<TelemetrySummary> { ... }".into(),
            citation: Citation {
                doc_id: fixed_uuid(403),
                source_type: SourceType::Code,
                source_uri: "workspace://src/telemetry.rs".into(),
                title: "src/telemetry.rs".into(),
                chunk_index: 2,
                page: None,
                line_start: Some(42),
                line_end: Some(89),
                section: Some("summarize_run".into()),
                bbox: None,
            },
            ingested_by: "architect".into(),
            ingested_at: ago(15),
        },
    ];

    app.company_demo_mode = true;
    app.projects = vec![project];
    app.existing_project_id = Some(project_id);
    app.runs = runs;
    app.demo_checkpoints_by_run = checkpoints_by_run;
    app.demo_artifacts_by_run = artifacts_by_run;
    app.demo_interrupts_by_run = interrupts_by_run;
    app.demo_sources = sources.clone();
    app.demo_hits = search_hits.clone();
    app.kb_sources = sources;
    app.kb_hits = search_hits;
    app.kb_has_searched = true;

    let pick_idx = DemoScenario::ALL
        .iter()
        .position(|&s| s == initial_scenario)
        .unwrap_or(0);
    if let Some(run_id) = app.runs.get(pick_idx).map(|r| r.id) {
        app.pick_run(run_id);
    }
}

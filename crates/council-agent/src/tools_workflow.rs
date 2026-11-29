//! Durable workflow tools (`artifact_write`, `artifact_read`, `complete_stage`)
//! connecting agents to PostgreSQL artifacts, Qdrant auto-indexing, and the
//! orchestrator workflow engine.

use std::sync::Arc;

use async_trait::async_trait;
use council_core::{
    channels, ArtifactKind, Event, EventEnvelope, EventKind, Tool, ToolContext, ToolOutput,
    WorkflowCommand, WorkflowCommandEnvelope, WorkflowStage,
};
use council_knowledge::{IngestRequest, KnowledgeService, SourceType};
use council_store::{ArtifactRecord, NewArtifact, PgStore};
use serde_json::{json, Value};
use tracing::warn;
use uuid::Uuid;

use crate::tools::Publisher;
use crate::tools_kb::resolve_collection;

fn resolve_run_id(args: &Value, ctx: &ToolContext) -> Result<Uuid, String> {
    if let Some(raw) = args.get("run_id").and_then(|v| v.as_str()) {
        return Uuid::parse_str(raw.trim()).map_err(|e| format!("invalid 'run_id': {e}"));
    }
    ctx.run_id
        .ok_or_else(|| "missing 'run_id' and no active workflow run_id in ToolContext".to_string())
}

fn require_pg_store(pg: &Option<PgStore>, tool_name: &str) -> Result<PgStore, String> {
    pg.clone()
        .ok_or_else(|| format!("{tool_name}: postgres unavailable (set COUNCIL_DATABASE_URL)"))
}

/// Artifact kinds an agent may write or read, straight from the core enum so
/// the tool schemas cannot drift from what the engine understands.
fn artifact_kind_names() -> Vec<&'static str> {
    ArtifactKind::ALL.iter().map(ArtifactKind::as_str).collect()
}

fn non_empty_str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or empty '{key}'"))
}

// ---------------- artifact_write ----------------

/// Persist a versioned Markdown/spec artifact in PostgreSQL, emit an
/// [`EventKind::ArtifactCreated`] event, and optionally index it in Qdrant.
pub struct ArtifactWriteTool {
    pub pg_store: Option<PgStore>,
    pub knowledge: Arc<KnowledgeService>,
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for ArtifactWriteTool {
    fn name(&self) -> &str {
        "artifact_write"
    }

    fn description(&self) -> &str {
        "Persist a versioned Markdown/spec artifact (market_research, prd, architecture_spec, \
         api_contract, qa_report, or implementation_plan) to PostgreSQL and auto-index it \
         into Qdrant."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": artifact_kind_names()
                },
                "title": { "type": "string" },
                "content_md": { "type": "string" },
                "run_id": { "type": "string", "description": "Optional workflow run UUID (defaults to active ToolContext run_id)." },
                "collection": { "type": "string", "description": "Optional Qdrant collection override." },
                "auto_ingest": { "type": "boolean", "description": "Index into Qdrant after storing in Postgres (default true)." }
            },
            "required": ["kind", "title", "content_md"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let pg = require_pg_store(&self.pg_store, "artifact_write")?;
        let run_id = resolve_run_id(&args, ctx)?;
        let kind_raw = non_empty_str_arg(&args, "kind")?;
        let kind = ArtifactKind::parse(kind_raw).ok_or_else(|| {
            format!(
                "invalid kind {kind_raw:?}; expected {}",
                artifact_kind_names().join("|")
            )
        })?;
        let title = non_empty_str_arg(&args, "title")?.to_string();
        let content_md = non_empty_str_arg(&args, "content_md")?.to_string();
        let auto_ingest = args
            .get("auto_ingest")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let artifact = pg
            .create_artifact(NewArtifact {
                id: None,
                run_id,
                kind: kind.as_str().into(),
                title,
                content_md,
                created_by: ctx.agent_name.clone(),
            })
            .await
            .map_err(|e| format!("artifact_write: {e}"))?;

        let _ = self
            .publisher
            .publish(&EventEnvelope::new(
                channels::WORKFLOW,
                Event::new(
                    ctx.session_id,
                    EventKind::ArtifactCreated {
                        artifact_id: artifact.id,
                        run_id,
                        kind,
                        version: artifact.version,
                        title: artifact.title.clone(),
                        created_by: artifact.created_by.clone(),
                    },
                ),
            ))
            .await;

        let mut indexed_chunks = 0usize;
        if auto_ingest {
            let collection = resolve_collection(&args, ctx);
            let source_uri = format!(
                "artifact://{run_id}/{}/v{}",
                kind.as_str(),
                artifact.version
            );
            match self
                .knowledge
                .ingest(IngestRequest {
                    collection,
                    project_id: ctx.project_id,
                    session_id: Some(ctx.session_id),
                    source_type: SourceType::Artifact,
                    source_uri,
                    title: artifact.title.clone(),
                    content: artifact.content_md.clone(),
                    metadata: json!({
                        "artifact_id": artifact.id,
                        "run_id": run_id,
                        "kind": kind.as_str(),
                        "version": artifact.version,
                    }),
                    ingested_by: ctx.agent_name.clone(),
                })
                .await
            {
                Ok(res) => {
                    indexed_chunks = res.chunk_count;
                    let _ = self
                        .publisher
                        .publish(&EventEnvelope::new(
                            channels::WORKFLOW,
                            Event::new(
                                ctx.session_id,
                                EventKind::KnowledgeIndexed {
                                    doc_id: res.doc_id,
                                    collection: res.collection,
                                    source_uri: res.source_uri,
                                    chunk_count: res.chunk_count,
                                },
                            ),
                        ))
                        .await;
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        artifact_id = %artifact.id,
                        "artifact stored in Postgres, but auto-ingest to Qdrant failed"
                    );
                }
            }
        }

        Ok(json!({
            "artifact_id": artifact.id,
            "run_id": artifact.run_id,
            "kind": artifact.kind,
            "version": artifact.version,
            "title": artifact.title,
            "indexed_chunks": indexed_chunks,
        }))
    }
}

// ---------------- artifact_read ----------------

/// Read an artifact from PostgreSQL by ID or by `(run_id, kind[, version])`.
pub struct ArtifactReadTool {
    pub pg_store: Option<PgStore>,
}

#[async_trait]
impl Tool for ArtifactReadTool {
    fn name(&self) -> &str {
        "artifact_read"
    }

    fn description(&self) -> &str {
        "Read a persisted workflow artifact from PostgreSQL by artifact_id, or fetch the \
         latest/specific version for a (run_id, kind) pair."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "artifact_id": { "type": "string", "description": "Optional explicit artifact UUID." },
                "kind": {
                    "type": "string",
                    "enum": artifact_kind_names()
                },
                "version": { "type": "integer", "description": "Optional specific version; defaults to latest." },
                "run_id": { "type": "string", "description": "Optional workflow run UUID (defaults to active ToolContext run_id)." }
            }
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let pg = require_pg_store(&self.pg_store, "artifact_read")?;

        let artifact: Option<ArtifactRecord> = if let Some(raw_id) =
            args.get("artifact_id").and_then(|v| v.as_str())
        {
            let id = Uuid::parse_str(raw_id.trim())
                .map_err(|e| format!("invalid 'artifact_id': {e}"))?;
            pg.get_artifact(id)
                .await
                .map_err(|e| format!("artifact_read: {e}"))?
        } else {
            let run_id = resolve_run_id(&args, ctx)?;
            let kind_raw = non_empty_str_arg(&args, "kind")?;
            let kind = ArtifactKind::parse(kind_raw)
                .ok_or_else(|| format!("invalid kind {kind_raw:?}"))?;
            if let Some(ver) = args.get("version").and_then(|v| v.as_i64()) {
                let ver_i32 = i32::try_from(ver).map_err(|_| format!("invalid version {ver}"))?;
                pg.get_artifact_by_version(run_id, kind.as_str(), ver_i32)
                    .await
                    .map_err(|e| format!("artifact_read: {e}"))?
            } else {
                pg.get_latest_artifact(run_id, kind.as_str())
                    .await
                    .map_err(|e| format!("artifact_read: {e}"))?
            }
        };

        let record = artifact.ok_or_else(|| "artifact not found".to_string())?;
        Ok(json!({
            "artifact_id": record.id,
            "run_id": record.run_id,
            "kind": record.kind,
            "version": record.version,
            "title": record.title,
            "content_md": record.content_md,
            "created_by": record.created_by,
            "created_at": record.created_at,
        }))
    }
}

// ---------------- complete_stage ----------------

/// Emit a [`WorkflowCommand::CompleteStage`] or [`WorkflowCommand::FailStage`] command
/// so the orchestrator workflow engine checkpoints state and advances to the next stage.
pub struct CompleteStageTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for CompleteStageTool {
    fn name(&self) -> &str {
        "complete_stage"
    }

    fn description(&self) -> &str {
        "Report stage completion or unrecoverable failure to the workflow engine so the run \
         checkpoints state and advances (or pauses/escalates). The qa_runner stage reports its \
         verdict in `output` (passed, outcome, error_trace, missing_tests) and is never failed \
         with status='failed': a QA failure is a result, not an error."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "stage": {
                    "type": "string",
                    "enum": [
                        "market_research", "prd_planner", "architect_and_code",
                        "architect", "backend_dev", "frontend_dev", "integrator", "qa_runner"
                    ]
                },
                "status": {
                    "type": "string",
                    "enum": ["completed", "failed"],
                    "description": "Defaults to 'completed'."
                },
                "output": { "type": "object", "description": "Structured output fields consumed by WorkflowEngine." },
                "error": { "type": "string", "description": "Failure reason when status='failed'." },
                "run_id": { "type": "string", "description": "Optional workflow run UUID (defaults to active ToolContext run_id)." }
            },
            "required": ["stage"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let run_id = resolve_run_id(&args, ctx)?;
        let stage_raw = non_empty_str_arg(&args, "stage")?;
        let stage = WorkflowStage::parse(stage_raw)
            .ok_or_else(|| format!("invalid workflow stage {stage_raw:?}"))?;
        let status = args
            .get("status")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("completed");

        let command = match status {
            "completed" => {
                let output = args.get("output").cloned().unwrap_or_else(|| json!({}));
                WorkflowCommand::CompleteStage {
                    run_id,
                    session_id: ctx.session_id,
                    stage,
                    agent: ctx.agent_name.clone(),
                    output,
                }
            }
            "failed" => {
                let error = args
                    .get("error")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("stage reported failure")
                    .to_string();
                WorkflowCommand::FailStage {
                    run_id,
                    session_id: ctx.session_id,
                    stage,
                    agent: ctx.agent_name.clone(),
                    error,
                }
            }
            other => {
                return Err(format!(
                    "invalid status {other:?}; expected 'completed' or 'failed'"
                ))
            }
        };

        let env = WorkflowCommandEnvelope { command };
        self.publisher
            .publish_workflow_command(&env)
            .await
            .map_err(|e| format!("complete_stage: {e}"))?;

        Ok(json!({
            "submitted": true,
            "run_id": run_id,
            "stage": stage.as_str(),
            "status": status,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::AskUserTool;
    use anyhow::Result;
    use council_knowledge::{LocalHashEmbedder, QdrantBackend};
    use council_store::{NewProject, NewWorkflowRun};
    use std::sync::Mutex;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const DEFAULT_DATABASE_URL: &str = "postgres://council:council@127.0.0.1:5434/council";

    #[derive(Default)]
    struct RecordingPublisher {
        events: Mutex<Vec<EventEnvelope>>,
        commands: Mutex<Vec<WorkflowCommandEnvelope>>,
    }

    #[async_trait]
    impl Publisher for RecordingPublisher {
        async fn publish(&self, env: &EventEnvelope) -> Result<()> {
            self.events.lock().unwrap().push(env.clone());
            Ok(())
        }

        async fn publish_workflow_command(&self, env: &WorkflowCommandEnvelope) -> Result<()> {
            self.commands.lock().unwrap().push(env.clone());
            Ok(())
        }
    }

    fn ctx_with(project_id: Option<Uuid>, run_id: Option<Uuid>) -> ToolContext {
        ToolContext {
            session_id: Uuid::new_v4(),
            agent_name: "prd_planner".into(),
            project_id,
            run_id,
            workspace_root: None,
        }
    }

    #[tokio::test]
    async fn complete_stage_publishes_complete_and_fail_commands_with_ctx_run_id() {
        let publisher = Arc::new(RecordingPublisher::default());
        let tool = CompleteStageTool {
            publisher: publisher.clone(),
        };
        let run_id = Uuid::new_v4();
        let ctx = ctx_with(None, Some(run_id));

        let res = tool
            .execute(
                json!({
                    "stage": "market_research",
                    "output": { "summary": "TAM growing 25% YoY" }
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(res["submitted"], true);
        assert_eq!(res["status"], "completed");

        let fail_res = tool
            .execute(
                json!({
                    "stage": "qa_runner",
                    "status": "failed",
                    "error": "compilation error"
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(fail_res["status"], "failed");

        let cmds = publisher.commands.lock().unwrap().clone();
        assert_eq!(cmds.len(), 2);
        assert!(matches!(
            &cmds[0].command,
            WorkflowCommand::CompleteStage {
                run_id: r,
                stage: WorkflowStage::MarketResearch,
                ..
            } if *r == run_id
        ));
        assert!(matches!(
            &cmds[1].command,
            WorkflowCommand::FailStage {
                run_id: r,
                stage: WorkflowStage::QaRunner,
                error,
                ..
            } if *r == run_id && error == "compilation error"
        ));
    }

    #[tokio::test]
    async fn ask_user_emits_workflow_command_only_when_run_id_present() {
        let publisher = Arc::new(RecordingPublisher::default());
        let tool = AskUserTool {
            publisher: publisher.clone(),
        };

        let standalone = tool
            .execute(json!({ "question": "Which port?" }), &ctx_with(None, None))
            .await
            .unwrap();
        assert_eq!(standalone["waiting_for_human"], false);
        assert!(publisher.commands.lock().unwrap().is_empty());

        let run_id = Uuid::new_v4();
        let workflow = tool
            .execute(
                json!({ "question": "Prefer REST or GraphQL?" }),
                &ctx_with(None, Some(run_id)),
            )
            .await
            .unwrap();
        assert_eq!(workflow["waiting_for_human"], true);
        assert_eq!(workflow["run_id"], run_id.to_string());

        let cmds = publisher.commands.lock().unwrap().clone();
        assert_eq!(cmds.len(), 1);
        assert!(matches!(
            &cmds[0].command,
            WorkflowCommand::RequestAskUser {
                run_id: r,
                question,
                ..
            } if *r == run_id && question == "Prefer REST or GraphQL?"
        ));
    }

    #[tokio::test]
    async fn artifact_tools_validate_missing_store_or_run_id_and_roundtrip_live_pg() {
        let qdrant = MockServer::start().await;
        let knowledge = Arc::new(KnowledgeService::new(
            Arc::new(QdrantBackend::new(qdrant.uri(), None)),
            Arc::new(LocalHashEmbedder::default()),
            None,
        ));
        let publisher = Arc::new(RecordingPublisher::default());

        let write_no_pg = ArtifactWriteTool {
            pg_store: None,
            knowledge: knowledge.clone(),
            publisher: publisher.clone(),
        };
        assert!(write_no_pg
            .execute(
                json!({ "kind": "prd", "title": "T", "content_md": "# Hi" }),
                &ctx_with(None, Some(Uuid::new_v4())),
            )
            .await
            .is_err());

        let db_url = std::env::var("COUNCIL_DATABASE_URL")
            .unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string());
        let pg = match PgStore::connect(&db_url).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("skipping live artifact_write roundtrip: postgres unreachable: {e}");
                return;
            }
        };
        pg.migrate().await.expect("migrations");

        let tag = Uuid::new_v4();
        let project = pg
            .create_project(NewProject {
                name: format!("Art Tool {tag}"),
                idea: "Test artifact tool".into(),
                repo_path: None,
                base_branch: None,
                qdrant_collection: None,
            })
            .await
            .expect("create_project");
        let col = project.qdrant_collection.clone();

        let run = pg
            .create_workflow_run(NewWorkflowRun {
                id: None,
                project_id: project.id,
                session_id: Uuid::new_v4(),
                template: "ai_company".into(),
                current_stage: "prd_planner".into(),
                status: "running".into(),
                company_state: json!({}),
                engineering_state: None,
                max_retries: 3,
            })
            .await
            .expect("create_workflow_run");

        Mock::given(method("GET"))
            .and(path(format!("/collections/{col}")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/collections/{col}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/collections/{col}/index")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&qdrant)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/collections/{col}/points/delete")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": {} })))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/collections/{col}/points")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": {} })))
            .expect(1)
            .mount(&qdrant)
            .await;

        let writer = ArtifactWriteTool {
            pg_store: Some(pg.clone()),
            knowledge,
            publisher: publisher.clone(),
        };
        let reader = ArtifactReadTool {
            pg_store: Some(pg.clone()),
        };

        // Missing run_id errors cleanly even when pg_store is available.
        assert!(writer
            .execute(
                json!({ "kind": "prd", "title": "T", "content_md": "# Hi" }),
                &ctx_with(Some(project.id), None),
            )
            .await
            .is_err());

        let ctx = ctx_with(Some(project.id), Some(run.id));
        let written = writer
            .execute(
                json!({
                    "kind": "prd",
                    "title": "Artifact PRD",
                    "content_md": "# Overview\nArtifact auto-indexing works cleanly."
                }),
                &ctx,
            )
            .await
            .expect("artifact_write");
        assert_eq!(written["version"], 1);
        assert!(written["indexed_chunks"].as_u64().unwrap() >= 1);

        let events = publisher.events.lock().unwrap().clone();
        assert!(events
            .iter()
            .any(|e| matches!(e.event.kind, EventKind::ArtifactCreated { .. })));
        assert!(events
            .iter()
            .any(|e| matches!(e.event.kind, EventKind::KnowledgeIndexed { .. })));

        let read_back = reader
            .execute(json!({ "kind": "prd" }), &ctx)
            .await
            .expect("artifact_read");
        assert_eq!(read_back["artifact_id"], written["artifact_id"]);
        assert_eq!(read_back["title"], "Artifact PRD");

        assert!(pg.delete_project(project.id).await.unwrap());
    }
}

//! HTTP API. The scaffold exposes:
//! - GET  /health
//! - GET  /version
//! - GET  /api/agents           — list loaded agent specs
//! - POST /api/sessions         — submit a goal; creates a session, publishes
//!   SessionCreated + UserMessage envelopes.

use std::sync::Arc;

use anyhow::Context;
use axum::{
    extract::{Multipart, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use council_core::{
    channels, default_providers_path, ControlEnvelope, ControlEvent, Event, EventEnvelope,
    ProviderEntry, ProviderKind, ProvidersFile, ResumeDecision, Session,
};
use council_knowledge::{
    IngestFileRequest, IngestResult, KnowledgeError, KnowledgeService, SearchFilter, SearchHit,
    SourceSummary, SourceType,
};
use council_store::{
    ArtifactRecord, HumanInterruptRecord, NewProject, PgStore, Project, WorkflowCheckpointRecord,
    WorkflowRunRecord,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::state::AppState;
use crate::workflow::{StartWorkflowRequest, WorkflowEngine, WorkflowError};

pub async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

pub async fn version() -> impl IntoResponse {
    Json(serde_json::json!({
        "name": "council-orchestrator",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentDto {
    pub name: String,
    pub subscribes: Vec<String>,
    pub publishes: Vec<String>,
    pub model: String,
    pub provider: String,
    pub tools: Vec<String>,
    pub sandbox_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox_image: Option<String>,
}

impl From<&council_core::AgentSpec> for AgentDto {
    fn from(spec: &council_core::AgentSpec) -> Self {
        let active_sandbox = spec.effective_sandbox();
        Self {
            name: spec.name.clone(),
            subscribes: spec.subscribes.clone(),
            publishes: spec.publishes.clone(),
            model: spec.model.name.clone(),
            provider: spec.model.provider.clone(),
            tools: spec.tools.allowed.iter().cloned().collect(),
            sandbox_enabled: active_sandbox.is_some(),
            sandbox_image: active_sandbox.map(|s| s.image.clone()),
        }
    }
}

pub async fn list_agents(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<AgentDto>>, StatusCode> {
    let guard = state
        .agents
        .read()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let list = guard.iter().map(AgentDto::from).collect();
    Ok(Json(list))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitGoalRequest {
    pub goal: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitGoalResponse {
    pub session_id: Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn submit_goal(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SubmitGoalRequest>,
) -> Result<Json<SubmitGoalResponse>, (StatusCode, String)> {
    let goal = req.goal.trim();
    if goal.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "goal must not be empty".into()));
    }

    let session = Session::new(goal);
    let session_id = session.id;

    // SessionCreated -> broadcast
    state
        .bus
        .publish(&EventEnvelope::new(
            channels::BROADCAST,
            Event::new(
                session_id,
                council_core::EventKind::SessionCreated { goal: goal.into() },
            ),
        ))
        .await
        .context("publishing SessionCreated")
        .map_err(internal)?;

    // UserMessage -> goal channel (planner subscribes to "goal")
    state
        .bus
        .publish(&EventEnvelope::new(
            channels::GOAL,
            Event::new(
                session_id,
                council_core::EventKind::UserMessage {
                    content: goal.into(),
                },
            ),
        ))
        .await
        .context("publishing UserMessage")
        .map_err(internal)?;

    Ok(Json(SubmitGoalResponse {
        session_id,
        created_at: session.created_at,
    }))
}

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

// ---------------- session history ----------------

/// Lightweight per-session index. The full event log lives at
/// `council:session:<id>:events` (Redis list, TTL'd). The index at
/// `council:session:<id>:meta` is a Redis hash with the fields below.
const SESSION_EVENTS_TTL_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: Uuid,
    pub goal: String,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub status: String,
    pub event_count: u64,
}

/// Persist a session envelope: pushes onto the events list and
/// upserts the meta hash. Idempotent.
pub async fn persist_event(state: &AppState, envelope: &EventEnvelope) -> Result<(), String> {
    // Streaming deltas are live-UI only — a session can produce hundreds
    // per turn, and the canonical `AgentMessage` lands on the same
    // channel right after. Persisting deltas would bloat the history
    // endpoint and the per-session Redis list with no benefit (the
    // assembled message is already there).
    if matches!(
        envelope.event.kind,
        council_core::EventKind::AgentMessageDelta { .. }
    ) {
        return Ok(());
    }
    use redis::AsyncCommands;
    let mut conn = state.bus.connection_clone().await;
    let bytes = envelope.encode().map_err(|e| format!("encode: {e}"))?;
    let key_events = format!("council:session:{}:events", envelope.event.session_id);
    let key_meta = format!("council:session:{}:meta", envelope.event.session_id);
    let _: () = conn
        .rpush(&key_events, bytes)
        .await
        .map_err(|e| format!("rpush: {e}"))?;
    let _: () = conn
        .expire(&key_events, SESSION_EVENTS_TTL_SECS as i64)
        .await
        .map_err(|e| format!("expire: {e}"))?;
    // On SessionCreated, write the goal + status into the meta hash.
    if let council_core::EventKind::SessionCreated { goal } = &envelope.event.kind {
        let _: () = conn
            .hset_multiple(
                &key_meta,
                &[
                    ("id", envelope.event.session_id.to_string()),
                    ("goal", goal.clone()),
                    ("created_at", envelope.event.timestamp.to_rfc3339()),
                    ("status", "running".to_string()),
                ],
            )
            .await
            .map_err(|e| format!("hset: {e}"))?;
        let _: () = conn
            .expire(&key_meta, SESSION_EVENTS_TTL_SECS as i64)
            .await
            .map_err(|e| format!("expire meta: {e}"))?;
    } else if let council_core::EventKind::SessionCompleted { .. } = &envelope.event.kind {
        let _: () = conn
            .hset(&key_meta, "status", "completed")
            .await
            .map_err(|e| format!("hset status: {e}"))?;
        let _: () = conn
            .hset(
                &key_meta,
                "completed_at",
                envelope.event.timestamp.to_rfc3339(),
            )
            .await
            .map_err(|e| format!("hset completed_at: {e}"))?;
    } else if let council_core::EventKind::SessionCancelled { .. } = &envelope.event.kind {
        let _: () = conn
            .hset(&key_meta, "status", "cancelled")
            .await
            .map_err(|e| format!("hset status: {e}"))?;
        let _: () = conn
            .hset(
                &key_meta,
                "completed_at",
                envelope.event.timestamp.to_rfc3339(),
            )
            .await
            .map_err(|e| format!("hset completed_at: {e}"))?;
    } else {
        // Generic event: bump the count. Cheap.
        let _: i64 = conn
            .hincr(&key_meta, "event_count", 1)
            .await
            .map_err(|e| format!("hincr: {e}"))?;
    }
    // Add to a global recent-sessions sorted set (by created_at ms).
    let _: () = conn
        .zadd(
            "council:sessions:recent",
            envelope.event.session_id.to_string(),
            envelope.event.timestamp.timestamp() as f64,
        )
        .await
        .map_err(|e| format!("zadd: {e}"))?;
    Ok(())
}

pub async fn list_sessions(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<SessionMeta>>, (StatusCode, String)> {
    use redis::AsyncCommands;
    let mut conn = state.bus.connection_clone().await;
    // ZREVRANGE the recent-sessions set; for each, HGETALL the meta.
    let ids: Vec<String> = conn
        .zrevrange("council:sessions:recent", 0, 49)
        .await
        .map_err(internal)?;
    let mut out: Vec<SessionMeta> = Vec::with_capacity(ids.len());
    for id_s in ids {
        let Ok(id) = Uuid::parse_str(&id_s) else {
            continue;
        };
        let key_meta = format!("council:session:{id}:meta");
        let map: std::collections::HashMap<String, String> =
            conn.hgetall(&key_meta).await.map_err(internal)?;
        if map.is_empty() {
            continue;
        }
        let event_count: u64 = conn
            .llen(format!("council:session:{id}:events"))
            .await
            .unwrap_or(0);
        out.push(SessionMeta {
            id,
            goal: map.get("goal").cloned().unwrap_or_default(),
            created_at: map.get("created_at").cloned().unwrap_or_default(),
            completed_at: map.get("completed_at").cloned(),
            status: map
                .get("status")
                .cloned()
                .unwrap_or_else(|| "unknown".into()),
            event_count,
        });
    }
    Ok(Json(out))
}

pub async fn get_session_events(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<EventEnvelope>>, (StatusCode, String)> {
    use redis::AsyncCommands;
    let mut conn = state.bus.connection_clone().await;
    let key = format!("council:session:{id}:events");
    let raw: Vec<Vec<u8>> = conn.lrange(&key, 0, -1).await.map_err(internal)?;
    let mut out: Vec<EventEnvelope> = Vec::with_capacity(raw.len());
    for bytes in raw {
        match EventEnvelope::decode(&bytes) {
            Ok(env) => out.push(env),
            Err(e) => {
                tracing::warn!(error = %e, "skipping malformed event in history");
            }
        }
    }
    Ok(Json(out))
}

/// GET /api/sessions/{id}/tasks — return every task on the session's
/// board, sorted by created_at ascending. Empty list if the session
/// hasn't created any tasks yet. The UI uses this to hydrate the task
/// panel on session load; after that, real-time updates flow over the
/// WebSocket as `task_*` events.
pub async fn get_session_tasks(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<council_core::Task>>, (StatusCode, String)> {
    let tasks = state.board_store.list(id, None).await.map_err(internal)?;
    Ok(Json(tasks))
}

// ---------------- providers file ----------------

/// Return the on-disk path of the providers file plus its current contents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvidersView {
    pub path: String,
    pub providers: std::collections::BTreeMap<String, ProviderEntry>,
}

pub async fn get_providers() -> Result<Json<ProvidersView>, (StatusCode, String)> {
    let path = default_providers_path();
    let f = ProvidersFile::load(&path);
    Ok(Json(ProvidersView {
        path: path.to_string_lossy().to_string(),
        providers: f.providers,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertProviderRequest {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: String,
    pub default_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertProviderResponse {
    pub path: String,
    pub wrote: bool,
}

pub async fn upsert_provider(
    State(state): State<Arc<crate::state::AppState>>,
    Json(req): Json<UpsertProviderRequest>,
) -> Result<Json<UpsertProviderResponse>, (StatusCode, String)> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "name is required".into()));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "name must be alphanumeric, _, or -".into(),
        ));
    }
    let path = default_providers_path();
    let mut f = ProvidersFile::load(&path);
    f.upsert(
        &name,
        ProviderEntry {
            kind: req.kind,
            base_url: req.base_url,
            api_key: req.api_key,
            default_model: req.default_model,
        },
    );
    f.save(&path).map_err(internal)?;
    notify_agents(&state).await;
    Ok(Json(UpsertProviderResponse {
        path: path.to_string_lossy().to_string(),
        wrote: true,
    }))
}

pub async fn delete_provider(
    State(state): State<Arc<crate::state::AppState>>,
    Path(name): Path<String>,
) -> Result<Json<UpsertProviderResponse>, (StatusCode, String)> {
    let path = default_providers_path();
    let mut f = ProvidersFile::load(&path);
    if !f.remove(&name) {
        return Err((StatusCode::NOT_FOUND, format!("no provider named {name:?}")));
    }
    f.save(&path).map_err(internal)?;
    notify_agents(&state).await;
    Ok(Json(UpsertProviderResponse {
        path: path.to_string_lossy().to_string(),
        wrote: true,
    }))
}

/// Tell the agents the providers file changed. Best-effort — the
/// `notify` watcher in each agent would also pick it up, but the
/// control event is a fast-path so a swap that follows immediately
/// after a write doesn't have to wait for the debounce window.
async fn notify_agents(state: &Arc<crate::state::AppState>) {
    let env = ControlEnvelope {
        event: ControlEvent::ProvidersChanged,
    };
    if let Err(e) = state.bus.publish_control(&env).await {
        tracing::warn!(error = %e, "failed to publish ProvidersChanged control event");
    }
}

// ---------------- control plane ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapProviderRequest {
    /// Which agent should swap.
    pub agent: String,
    /// Name of the new provider (matches a registered provider).
    pub provider: String,
    /// Optional model override; otherwise the provider's default is used.
    #[serde(default)]
    pub model: Option<String>,
    /// Optional human-readable reason; surfaces in the UI.
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapProviderResponse {
    pub dispatched: bool,
    pub message: String,
}

/// POST /api/control/swap — switch a running agent's LLM mid-session (or all
/// agents when `agent == "*"`). Publishes a `SwapProvider` control event on
/// `council:control` and updates the orchestrator's in-memory agent roster.
pub async fn swap_provider(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SwapProviderRequest>,
) -> Result<Json<SwapProviderResponse>, (StatusCode, String)> {
    let target_agent = req.agent.trim();
    if target_agent.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "agent is required".into()));
    }
    let provider_name = req.provider.trim();
    if provider_name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "provider is required".into()));
    }
    let clean_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let resolved_default_model = clean_model.clone().unwrap_or_else(|| {
        let path = council_core::default_providers_path();
        let file = council_core::ProvidersFile::load(&path);
        if let Some(entry) = file.providers.get(provider_name) {
            if !entry.default_model.trim().is_empty() {
                return entry.default_model.clone();
            }
        }
        match provider_name {
            "anthropic" | "claude-cli" | "claude_cli" => "claude-sonnet-5-5".to_string(),
            _ => "gpt-5.5".to_string(),
        }
    });

    if let Ok(mut guard) = state.agents.write() {
        for spec in guard.iter_mut() {
            if target_agent == "*" || spec.name == target_agent {
                spec.model.provider = provider_name.to_string();
                spec.model.name = resolved_default_model.clone();
            }
        }
    }

    let env = ControlEnvelope {
        event: ControlEvent::SwapProvider {
            agent: target_agent.to_string(),
            provider: provider_name.to_string(),
            model: Some(resolved_default_model.clone()),
            reason: req.reason.clone(),
        },
    };
    state.bus.publish_control(&env).await.map_err(internal)?;
    Ok(Json(SwapProviderResponse {
        dispatched: true,
        message: format!(
            "swap dispatched: agent={} provider={} model={}",
            target_agent, provider_name, resolved_default_model
        ),
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResetSessionRequest {
    pub agent: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResetSessionResponse {
    pub dispatched: bool,
}

/// POST /api/control/reset — clear a running agent's session state.
pub async fn reset_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ResetSessionRequest>,
) -> Result<Json<ResetSessionResponse>, (StatusCode, String)> {
    if req.agent.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "agent is required".into()));
    }
    let env = ControlEnvelope {
        event: ControlEvent::ResetSession {
            agent: req.agent.clone(),
        },
    };
    state.bus.publish_control(&env).await.map_err(internal)?;
    Ok(Json(ResetSessionResponse { dispatched: true }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelSessionRequest {
    pub session_id: Uuid,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelSessionResponse {
    pub dispatched: bool,
    pub message: String,
}

/// POST /api/control/cancel — signal a running session to stop. The
/// `CancelSession` control event is published on `council:control`;
/// every subscribed agent receives it, and the one (or ones) currently
/// driving that session's LLM loop will drop the in-flight stream and
/// publish a `SessionCancelled` event back on the events channel.
pub async fn cancel_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CancelSessionRequest>,
) -> Result<Json<CancelSessionResponse>, (StatusCode, String)> {
    let env = ControlEnvelope {
        event: ControlEvent::CancelSession {
            session_id: req.session_id,
            reason: req.reason.clone(),
        },
    };
    state.bus.publish_control(&env).await.map_err(internal)?;
    Ok(Json(CancelSessionResponse {
        dispatched: true,
        message: format!(
            "cancel dispatched for session {} ({})",
            req.session_id,
            req.reason.as_deref().unwrap_or("user cancelled")
        ),
    }))
}

// ---------------- projects & knowledge base ----------------

fn require_pg_store(state: &AppState) -> Result<&PgStore, (StatusCode, String)> {
    state.pg_store.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL store unavailable; set COUNCIL_DATABASE_URL and ensure Postgres is running"
                .into(),
        )
    })
}

fn parse_source_type_opt(raw: Option<&str>) -> Result<Option<SourceType>, (StatusCode, String)> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    SourceType::parse(val).map(Some).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            format!("invalid source_type {val:?}; expected web|pdf|markdown|code|artifact"),
        )
    })
}

fn knowledge_err(e: KnowledgeError) -> (StatusCode, String) {
    match e {
        KnowledgeError::InvalidInput(msg) => (StatusCode::BAD_REQUEST, msg),
        other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct ListProjectsQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

/// GET /api/projects — list recent durable projects stored in PostgreSQL.
pub async fn list_projects(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListProjectsQuery>,
) -> Result<Json<Vec<Project>>, (StatusCode, String)> {
    let pg = require_pg_store(&state)?;
    let projects = pg
        .list_projects(query.limit.unwrap_or(50))
        .await
        .map_err(internal)?;
    Ok(Json(projects))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    pub idea: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub qdrant_collection: Option<String>,
}

/// POST /api/projects — create a project and assign its Qdrant collection.
pub async fn create_project(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<Project>), (StatusCode, String)> {
    let name = req.name.trim().to_string();
    let idea = req.idea.trim().to_string();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "name must not be empty".into()));
    }
    if idea.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "idea must not be empty".into()));
    }
    let pg = require_pg_store(&state)?;
    let project = pg
        .create_project(NewProject {
            name,
            idea,
            repo_path: req.repo_path,
            base_branch: req.base_branch,
            qdrant_collection: req.qdrant_collection,
        })
        .await
        .map_err(internal)?;
    Ok((StatusCode::CREATED, Json(project)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchKnowledgeRequest {
    pub collection: String,
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub source_type: Option<String>,
    #[serde(default)]
    pub doc_id: Option<Uuid>,
    #[serde(default)]
    pub ingested_by: Option<String>,
}

/// POST /api/knowledge/search — run hybrid dense + sparse RRF search against Qdrant.
pub async fn search_knowledge(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SearchKnowledgeRequest>,
) -> Result<Json<Vec<SearchHit>>, (StatusCode, String)> {
    let collection = req.collection.trim();
    if collection.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "collection must not be empty".into(),
        ));
    }
    let source_type = parse_source_type_opt(req.source_type.as_deref())?;
    let hits = state
        .knowledge
        .search(
            collection,
            &req.query,
            SearchFilter {
                source_type,
                doc_id: req.doc_id,
                ingested_by: req.ingested_by,
            },
            req.limit.unwrap_or(8).clamp(1, 50),
        )
        .await
        .map_err(knowledge_err)?;
    Ok(Json(hits))
}

#[derive(Debug, Deserialize)]
pub struct ListKnowledgeSourcesQuery {
    pub collection: String,
    #[serde(default)]
    pub source_type: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// GET /api/knowledge/sources — list documents indexed in `collection`.
pub async fn list_knowledge_sources(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListKnowledgeSourcesQuery>,
) -> Result<Json<Vec<SourceSummary>>, (StatusCode, String)> {
    let collection = query.collection.trim();
    if collection.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "collection must not be empty".into(),
        ));
    }
    let source_type = parse_source_type_opt(query.source_type.as_deref())?;
    let sources = state
        .knowledge
        .list_sources(
            collection,
            source_type,
            query.limit.unwrap_or(50).clamp(1, 500),
        )
        .await
        .map_err(knowledge_err)?;
    Ok(Json(sources))
}

struct ParsedUpload {
    filename: String,
    content_type: Option<String>,
    bytes: Vec<u8>,
    title: Option<String>,
    source_uri: Option<String>,
    ingested_by: String,
    collection: Option<String>,
}

async fn read_upload_multipart(
    mut multipart: Multipart,
) -> Result<ParsedUpload, (StatusCode, String)> {
    let mut filename: Option<String> = None;
    let mut content_type: Option<String> = None;
    let mut bytes: Option<Vec<u8>> = None;
    let mut title: Option<String> = None;
    let mut source_uri: Option<String> = None;
    let mut ingested_by: Option<String> = None;
    let mut collection: Option<String> = None;

    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("invalid multipart payload: {e}"),
        )
    })? {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                filename = field
                    .file_name()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| Some("upload.bin".to_string()));
                content_type = field.content_type().map(str::to_string);
                let data = field.bytes().await.map_err(|e| {
                    (
                        StatusCode::BAD_REQUEST,
                        format!("reading multipart file: {e}"),
                    )
                })?;
                bytes = Some(data.to_vec());
            }
            "title" => {
                title = non_empty_text(field).await?;
            }
            "source_uri" => {
                source_uri = non_empty_text(field).await?;
            }
            "ingested_by" => {
                ingested_by = non_empty_text(field).await?;
            }
            "collection" => {
                collection = non_empty_text(field).await?;
            }
            _ => {}
        }
    }

    let bytes = bytes.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "multipart field 'file' is required".into(),
        )
    })?;
    if bytes.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "uploaded file must not be empty".into(),
        ));
    }

    Ok(ParsedUpload {
        filename: filename.unwrap_or_else(|| "upload.bin".to_string()),
        content_type,
        bytes,
        title,
        source_uri,
        ingested_by: ingested_by.unwrap_or_else(|| "user".to_string()),
        collection,
    })
}

async fn non_empty_text(
    field: axum::extract::multipart::Field<'_>,
) -> Result<Option<String>, (StatusCode, String)> {
    let text = field.text().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("reading multipart text field: {e}"),
        )
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

pub(crate) async fn ingest_multipart_upload(
    knowledge: &KnowledgeService,
    forced_collection: Option<String>,
    project_id: Option<Uuid>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<IngestResult>), (StatusCode, String)> {
    let upload = read_upload_multipart(multipart).await?;
    let collection = forced_collection
        .or(upload.collection)
        .unwrap_or_else(|| "company_kb".to_string());

    let res = knowledge
        .ingest_file(IngestFileRequest {
            collection,
            project_id,
            session_id: None,
            filename: upload.filename,
            content_type: upload.content_type,
            title: upload.title,
            source_uri: upload.source_uri,
            bytes: upload.bytes,
            metadata: serde_json::json!({}),
            ingested_by: upload.ingested_by,
        })
        .await
        .map_err(knowledge_err)?;

    Ok((StatusCode::CREATED, Json(res)))
}

/// POST /api/projects/:id/documents — upload a document into the project's Qdrant collection.
pub async fn upload_project_document(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<IngestResult>), (StatusCode, String)> {
    let pg = require_pg_store(&state)?;
    let project = pg
        .get_project(id)
        .await
        .map_err(internal)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("project {id} not found")))?;

    ingest_multipart_upload(
        &state.knowledge,
        Some(project.qdrant_collection),
        Some(project.id),
        multipart,
    )
    .await
}

/// POST /api/knowledge/documents — upload a document into `collection` (default `company_kb`).
pub async fn upload_knowledge_document(
    State(state): State<Arc<AppState>>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<IngestResult>), (StatusCode, String)> {
    ingest_multipart_upload(&state.knowledge, None, None, multipart).await
}

// ---------------- workflows & HITL ----------------

fn require_workflow_engine(state: &AppState) -> Result<&Arc<WorkflowEngine>, (StatusCode, String)> {
    state.workflow_engine.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Workflow engine unavailable; set COUNCIL_DATABASE_URL and ensure Postgres is running"
                .into(),
        )
    })
}

fn workflow_err(e: WorkflowError) -> (StatusCode, String) {
    match e {
        WorkflowError::NotFound(_) | WorkflowError::ProjectNotFound(_) => {
            (StatusCode::NOT_FOUND, e.to_string())
        }
        WorkflowError::InvalidInput(_)
        | WorkflowError::InvalidTransition(_)
        | WorkflowError::InterruptMismatch { .. } => (StatusCode::BAD_REQUEST, e.to_string()),
        WorkflowError::NoPendingInterrupt(_) => (StatusCode::CONFLICT, e.to_string()),
        other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct ListWorkflowsQuery {
    #[serde(default)]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ListWorkflowArtifactsQuery {
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ListWorkflowInterruptsQuery {
    #[serde(default)]
    pub status: Option<String>,
}

/// Request body for `POST /api/workflows/:id/resume`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeWorkflowRequest {
    #[serde(default)]
    pub interrupt_id: Option<Uuid>,
    #[serde(flatten)]
    pub decision: ResumeDecision,
}

async fn handle_create_workflow(
    engine: &WorkflowEngine,
    req: StartWorkflowRequest,
) -> Result<(StatusCode, Json<WorkflowRunRecord>), (StatusCode, String)> {
    let run = engine.start_run(req).await.map_err(workflow_err)?;
    Ok((StatusCode::CREATED, Json(run)))
}

async fn handle_list_workflows(
    engine: &WorkflowEngine,
    query: ListWorkflowsQuery,
) -> Result<Json<Vec<WorkflowRunRecord>>, (StatusCode, String)> {
    let runs = engine
        .store()
        .list_workflow_runs(query.project_id, query.limit.unwrap_or(50))
        .await
        .map_err(internal)?;
    Ok(Json(runs))
}

async fn handle_get_workflow(
    engine: &WorkflowEngine,
    id: Uuid,
) -> Result<Json<WorkflowRunRecord>, (StatusCode, String)> {
    let run = engine
        .store()
        .get_workflow_run(id)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("workflow run {id} not found"),
            )
        })?;
    Ok(Json(run))
}

async fn handle_list_workflow_checkpoints(
    engine: &WorkflowEngine,
    id: Uuid,
) -> Result<Json<Vec<WorkflowCheckpointRecord>>, (StatusCode, String)> {
    let _ = handle_get_workflow(engine, id).await?;
    let checkpoints = engine
        .store()
        .list_checkpoints(id)
        .await
        .map_err(internal)?;
    Ok(Json(checkpoints))
}

async fn handle_list_workflow_artifacts(
    engine: &WorkflowEngine,
    id: Uuid,
    query: ListWorkflowArtifactsQuery,
) -> Result<Json<Vec<ArtifactRecord>>, (StatusCode, String)> {
    let _ = handle_get_workflow(engine, id).await?;
    let artifacts = engine
        .store()
        .list_artifacts(id, query.kind.as_deref())
        .await
        .map_err(internal)?;
    Ok(Json(artifacts))
}

async fn handle_list_workflow_interrupts(
    engine: &WorkflowEngine,
    id: Uuid,
    query: ListWorkflowInterruptsQuery,
) -> Result<Json<Vec<HumanInterruptRecord>>, (StatusCode, String)> {
    let _ = handle_get_workflow(engine, id).await?;
    let interrupts = engine
        .store()
        .list_interrupts(id, query.status.as_deref())
        .await
        .map_err(internal)?;
    Ok(Json(interrupts))
}

async fn handle_resume_workflow(
    engine: &WorkflowEngine,
    id: Uuid,
    req: ResumeWorkflowRequest,
) -> Result<Json<WorkflowRunRecord>, (StatusCode, String)> {
    let run = engine
        .resume_run(id, req.interrupt_id, req.decision)
        .await
        .map_err(workflow_err)?;
    Ok(Json(run))
}

async fn handle_retry_workflow(
    engine: &WorkflowEngine,
    id: Uuid,
) -> Result<Json<WorkflowRunRecord>, (StatusCode, String)> {
    let run = engine.retry_run(id).await.map_err(workflow_err)?;
    Ok(Json(run))
}

/// POST /api/workflows/:id/retry — re-open a failed run and re-dispatch the
/// work that has not reported yet.
pub async fn retry_workflow(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowRunRecord>, (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_retry_workflow(engine, id).await
}

/// POST /api/workflows — start a durable AI Company workflow run.
pub async fn create_workflow(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartWorkflowRequest>,
) -> Result<(StatusCode, Json<WorkflowRunRecord>), (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_create_workflow(engine, req).await
}

/// GET /api/workflows — list workflow runs in descending creation order.
pub async fn list_workflows(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListWorkflowsQuery>,
) -> Result<Json<Vec<WorkflowRunRecord>>, (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_list_workflows(engine, query).await
}

/// GET /api/workflows/:id — inspect a single workflow run.
pub async fn get_workflow(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowRunRecord>, (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_get_workflow(engine, id).await
}

/// GET /api/workflows/:id/checkpoints — list ordered checkpoints for a workflow run.
pub async fn list_workflow_checkpoints(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<WorkflowCheckpointRecord>>, (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_list_workflow_checkpoints(engine, id).await
}

/// GET /api/workflows/:id/artifacts — list versioned artifacts produced during a workflow run.
pub async fn list_workflow_artifacts(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Query(query): Query<ListWorkflowArtifactsQuery>,
) -> Result<Json<Vec<ArtifactRecord>>, (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_list_workflow_artifacts(engine, id, query).await
}

/// GET /api/workflows/:id/interrupts — list HITL interrupts recorded for a workflow run.
pub async fn list_workflow_interrupts(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Query(query): Query<ListWorkflowInterruptsQuery>,
) -> Result<Json<Vec<HumanInterruptRecord>>, (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_list_workflow_interrupts(engine, id, query).await
}

/// POST /api/workflows/:id/resume — submit a human decision to resume a waiting workflow run.
pub async fn resume_workflow(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(req): Json<ResumeWorkflowRequest>,
) -> Result<Json<WorkflowRunRecord>, (StatusCode, String)> {
    let engine = require_workflow_engine(&state)?;
    handle_resume_workflow(engine, id, req).await
}

/// Build an Axum router exposing the workflow HTTP endpoints backed directly by `engine`.
/// Useful for isolated integration testing without standing up Redis.
pub fn workflow_router(engine: Arc<WorkflowEngine>) -> axum::Router {
    use axum::{
        routing::{get, post},
        Router,
    };

    Router::new()
        .route(
            "/api/workflows",
            get(
                |State(e): State<Arc<WorkflowEngine>>, Query(q): Query<ListWorkflowsQuery>| async move {
                    handle_list_workflows(&e, q).await
                },
            )
            .post(
                |State(e): State<Arc<WorkflowEngine>>, Json(r): Json<StartWorkflowRequest>| async move {
                    handle_create_workflow(&e, r).await
                },
            ),
        )
        .route(
            "/api/workflows/:id",
            get(
                |State(e): State<Arc<WorkflowEngine>>, Path(id): Path<Uuid>| async move {
                    handle_get_workflow(&e, id).await
                },
            ),
        )
        .route(
            "/api/workflows/:id/checkpoints",
            get(
                |State(e): State<Arc<WorkflowEngine>>, Path(id): Path<Uuid>| async move {
                    handle_list_workflow_checkpoints(&e, id).await
                },
            ),
        )
        .route(
            "/api/workflows/:id/artifacts",
            get(
                |State(e): State<Arc<WorkflowEngine>>,
                 Path(id): Path<Uuid>,
                 Query(q): Query<ListWorkflowArtifactsQuery>| async move {
                    handle_list_workflow_artifacts(&e, id, q).await
                },
            ),
        )
        .route(
            "/api/workflows/:id/interrupts",
            get(
                |State(e): State<Arc<WorkflowEngine>>,
                 Path(id): Path<Uuid>,
                 Query(q): Query<ListWorkflowInterruptsQuery>| async move {
                    handle_list_workflow_interrupts(&e, id, q).await
                },
            ),
        )
        .route(
            "/api/workflows/:id/resume",
            post(
                |State(e): State<Arc<WorkflowEngine>>,
                 Path(id): Path<Uuid>,
                 Json(r): Json<ResumeWorkflowRequest>| async move {
                    handle_resume_workflow(&e, id, r).await
                },
            ),
        )
        .route(
            "/api/workflows/:id/retry",
            post(|State(e): State<Arc<WorkflowEngine>>, Path(id): Path<Uuid>| async move {
                handle_retry_workflow(&e, id).await
            }),
        )
        .with_state(engine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use council_core::{AgentSpec, ModelConfig, PromptConfig, SandboxConfig, ToolsConfig};
    use std::collections::BTreeSet;

    #[test]
    fn agent_dto_converts_from_spec() {
        let mut allowed = BTreeSet::new();
        allowed.insert("read_file".to_string());
        allowed.insert("list_dir".to_string());
        let mut spec = AgentSpec {
            name: "planner".into(),
            subscribes: vec!["goal".into()],
            publishes: vec!["plan".into(), "broadcast".into()],
            model: ModelConfig {
                provider: "openai".into(),
                name: "gpt-4o".into(),
                temperature: 0.3,
            },
            prompt: PromptConfig {
                system: "plan".into(),
                template: None,
            },
            tools: ToolsConfig { allowed },
            sandbox: None,
        };
        let dto = AgentDto::from(&spec);
        assert_eq!(dto.name, "planner");
        assert_eq!(dto.subscribes, vec!["goal"]);
        assert_eq!(dto.publishes, vec!["plan", "broadcast"]);
        assert_eq!(dto.provider, "openai");
        assert_eq!(dto.model, "gpt-4o");
        assert_eq!(dto.tools, vec!["list_dir", "read_file"]);
        assert!(!dto.sandbox_enabled);
        assert!(dto.sandbox_image.is_none());

        spec.sandbox = Some(SandboxConfig {
            enabled: true,
            image: "rust:1.82-bookworm".into(),
            ..Default::default()
        });
        let sandboxed_dto = AgentDto::from(&spec);
        assert!(sandboxed_dto.sandbox_enabled);
        assert_eq!(
            sandboxed_dto.sandbox_image.as_deref(),
            Some("rust:1.82-bookworm")
        );
    }

    #[test]
    fn parse_source_type_opt_accepts_known_and_rejects_unknown() {
        assert_eq!(parse_source_type_opt(None).unwrap(), None);
        assert_eq!(parse_source_type_opt(Some(" ")).unwrap(), None);
        assert_eq!(
            parse_source_type_opt(Some("markdown")).unwrap(),
            Some(SourceType::Markdown)
        );
        assert!(parse_source_type_opt(Some("spreadsheet")).is_err());
    }

    #[tokio::test]
    async fn multipart_upload_route_ingests_markdown_and_rejects_pdf_without_sidecar() {
        use axum::{body::Body, http::Request, routing::post, Router};
        use council_knowledge::{LocalHashEmbedder, QdrantBackend};
        use tower::ServiceExt;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let qdrant = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/collections/upload_test_col"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path("/collections/upload_test_col"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": true })),
            )
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path("/collections/upload_test_col/index"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": true })),
            )
            .mount(&qdrant)
            .await;
        Mock::given(method("POST"))
            .and(path("/collections/upload_test_col/points/delete"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": {} })),
            )
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path("/collections/upload_test_col/points"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": {} })),
            )
            .expect(1)
            .mount(&qdrant)
            .await;

        let knowledge = Arc::new(KnowledgeService::new(
            Arc::new(QdrantBackend::new(qdrant.uri(), None)),
            Arc::new(LocalHashEmbedder::default()),
            None,
        ));
        let app = Router::new()
            .route(
                "/api/knowledge/documents",
                post(
                    |State(k): State<Arc<KnowledgeService>>, mp: Multipart| async move {
                        ingest_multipart_upload(&k, None, None, mp).await
                    },
                ),
            )
            .with_state(knowledge);

        let boundary = "----councilboundary123";
        let md_body = format!(
            "--{b}\r\n\
             Content-Disposition: form-data; name=\"collection\"\r\n\r\n\
             upload_test_col\r\n\
             --{b}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"notes.md\"\r\n\
             Content-Type: text/markdown\r\n\r\n\
             # Notes\nHybrid search works.\r\n\
             --{b}--\r\n",
            b = boundary
        );
        let req = Request::builder()
            .method("POST")
            .uri("/api/knowledge/documents")
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(md_body))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let res: IngestResult = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(res.collection, "upload_test_col");
        assert!(res.chunk_count >= 1);

        let pdf_body = format!(
            "--{b}\r\n\
             Content-Disposition: form-data; name=\"collection\"\r\n\r\n\
             upload_test_col\r\n\
             --{b}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"deck.pdf\"\r\n\
             Content-Type: application/pdf\r\n\r\n\
             %PDF-1.4\r\n\
             --{b}--\r\n",
            b = boundary
        );
        let pdf_req = Request::builder()
            .method("POST")
            .uri("/api/knowledge/documents")
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(pdf_body))
            .unwrap();
        let pdf_resp = app.oneshot(pdf_req).await.unwrap();
        assert_eq!(pdf_resp.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn resume_workflow_request_deserializes_with_and_without_interrupt_id() {
        let without_id: ResumeWorkflowRequest = serde_json::from_value(serde_json::json!({
            "kind": "prd_review",
            "approved": true
        }))
        .unwrap();
        assert!(without_id.interrupt_id.is_none());
        assert_eq!(
            without_id.decision,
            ResumeDecision::PrdReview {
                approved: true,
                feedback: None,
            }
        );

        let iid = Uuid::new_v4();
        let with_id: ResumeWorkflowRequest = serde_json::from_value(serde_json::json!({
            "interrupt_id": iid,
            "kind": "qa_escalation",
            "action": "retry",
            "guidance": "Check edge case"
        }))
        .unwrap();
        assert_eq!(with_id.interrupt_id, Some(iid));
        assert_eq!(
            with_id.decision,
            ResumeDecision::QaEscalation {
                action: council_core::QaEscalationAction::Retry,
                guidance: Some("Check edge case".into()),
            }
        );
    }
}

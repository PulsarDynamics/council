//! Council orchestrator. Boots an Axum HTTP/WS server, spawns one
//! `council-agent` subprocess per TOML config under `agents/`, forwards
//! Redis pub/sub events to WebSocket clients, and accepts goal
//! submissions on `POST /api/sessions`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    extract::DefaultBodyLimit,
    routing::{get, post},
    Router,
};
use council_core::{BoardStore, EventEnvelope};
use council_knowledge::KnowledgeService;
use council_store::PgStore;
use futures::StreamExt;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

pub mod agents;
pub mod api;
pub mod board;
pub mod bus;
pub mod state;
pub mod watchdog;
pub mod workflow;
pub mod worktree;
mod ws;

use agents::{AgentEvent, ProcessManager};
use bus::Bus;
use state::AppState;

/// Start the orchestrator. Blocks until `bind` errors or `Ctrl+C`.
pub async fn serve(bind: SocketAddr) -> Result<()> {
    let redis_url =
        std::env::var("COUNCIL_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string());
    let bus = Bus::connect(&redis_url)
        .await
        .with_context(|| format!("connecting to redis at {redis_url}"))?;
    let board_store = BoardStore::connect(&redis_url)
        .await
        .with_context(|| format!("opening board store at {redis_url}"))?;

    // Load + spawn agent subprocesses.
    let agents_dir = std::env::var("COUNCIL_AGENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("agents"));
    let agent_bin = std::env::var("COUNCIL_AGENT_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_agent_bin());

    let mut pm = ProcessManager::load(&agents_dir, agent_bin)
        .with_context(|| format!("loading agents from {}", agents_dir.display()))?;
    let specs: Vec<council_core::AgentSpec> = pm.specs().cloned().collect();
    info!(count = pm.len(), dir = %agents_dir.display(), "loaded agents");

    // Subscribe to the event bus BEFORE the agents boot. Each agent
    // announces itself with `AgentStatus::Started` right after it
    // subscribes; a subscription opened later would miss those
    // announcements, and the startup recovery could then re-dispatch a
    // stage into the void — Redis pub/sub has no replay.
    let mut ready_events = bus.subscribe().await.ok();

    let (pm_tx, mut pm_rx) = tokio::sync::mpsc::channel::<AgentEvent>(256);
    pm.start_all(pm_tx);
    spawn_agent_event_logger(&mut pm_rx);

    // Connect optional PostgreSQL store + Qdrant knowledge service.
    let db_url = council_core::config::database_url();
    let pg_store = match PgStore::connect(&db_url).await {
        Ok(store) => match store.migrate().await {
            Ok(()) => {
                info!("connected to postgres and ran migrations");
                Some(store)
            }
            Err(e) => {
                warn!(error = %e, "postgres migrations failed; running without durable store");
                None
            }
        },
        Err(e) => {
            warn!(error = %e, "postgres unavailable; running without durable store");
            None
        }
    };
    let knowledge = Arc::new(KnowledgeService::from_env(pg_store.clone()));

    // Build the shared state and start forwarding Redis events to it.
    let state =
        AppState::with_services(bus.clone(), board_store, specs.clone(), pg_store, knowledge);
    spawn_event_forwarder(bus.clone(), state.events_tx.clone());
    spawn_event_persister(bus.clone(), state.clone());
    spawn_board_handler(state.clone());
    if let Some(engine) = &state.workflow_engine {
        wait_for_agents_ready(&mut ready_events, specs.len(), AGENT_READY_TIMEOUT).await;
        match engine.recover_on_startup().await {
            Ok(report) => info!(
                waiting_human = report.waiting_human_runs.len(),
                redispatched = report.redispatched_runs.len(),
                "workflow startup recovery complete"
            ),
            Err(e) => warn!(error = %e, "workflow startup recovery failed"),
        }
        spawn_workflow_handler(state.clone());
        watchdog::spawn(state.clone());
    }

    // HTTP + WS router.
    const MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
    let app = Router::new()
        .route("/health", get(api::health))
        .route("/version", get(api::version))
        .route("/api/agents", get(api::list_agents))
        .route(
            "/api/projects",
            get(api::list_projects).post(api::create_project),
        )
        .route(
            "/api/projects/:id/documents",
            post(api::upload_project_document).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route(
            "/api/knowledge/documents",
            post(api::upload_knowledge_document).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/knowledge/search", post(api::search_knowledge))
        .route("/api/knowledge/sources", get(api::list_knowledge_sources))
        .route(
            "/api/workflows",
            get(api::list_workflows).post(api::create_workflow),
        )
        .route("/api/workflows/:id", get(api::get_workflow))
        .route(
            "/api/workflows/:id/checkpoints",
            get(api::list_workflow_checkpoints),
        )
        .route(
            "/api/workflows/:id/artifacts",
            get(api::list_workflow_artifacts),
        )
        .route(
            "/api/workflows/:id/interrupts",
            get(api::list_workflow_interrupts),
        )
        .route("/api/workflows/:id/resume", post(api::resume_workflow))
        .route("/api/workflows/:id/retry", post(api::retry_workflow))
        .route(
            "/api/sessions",
            get(api::list_sessions).post(api::submit_goal),
        )
        .route("/api/sessions/:id/events", get(api::get_session_events))
        .route("/api/sessions/:id/tasks", get(api::get_session_tasks))
        .route("/api/control/swap", post(api::swap_provider))
        .route("/api/control/reset", post(api::reset_session))
        .route("/api/control/cancel", post(api::cancel_session))
        .route(
            "/api/providers",
            get(api::get_providers).post(api::upsert_provider),
        )
        .route(
            "/api/providers/:name",
            axum::routing::delete(api::delete_provider),
        )
        .route("/ws", get(ws::ws_handler))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding to {bind}"))?;
    info!(%bind, "Council orchestrator listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("axum serve")?;

    info!("shutting down: stopping agent processes");
    pm.shutdown().await;
    Ok(())
}

/// How long to wait for every agent to announce itself before the startup
/// recovery re-dispatches work.
const AGENT_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Wait until every managed agent has announced itself on the bus.
///
/// The startup recovery re-dispatches each active run's current stage to its
/// agents. Redis pub/sub has no replay: an assignment published before its
/// agent subscribed is gone, and the run silently waits for an agent that
/// never received the work. Each agent publishes `AgentStatus::Started`
/// immediately after subscribing, so that is the readiness signal.
async fn wait_for_agents_ready(
    events: &mut Option<futures::stream::BoxStream<'static, EventEnvelope>>,
    expected: usize,
    timeout: Duration,
) {
    if expected == 0 {
        return;
    }
    let Some(stream) = events.as_mut() else {
        warn!("agent readiness: no event subscription; re-dispatch may be missed");
        return;
    };
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let next = tokio::time::timeout(deadline - now, stream.next()).await;
        let Ok(Some(env)) = next else {
            break;
        };
        if let council_core::EventKind::AgentStatus { agent, status } = &env.event.kind {
            if matches!(status, council_core::AgentLifecycle::Started) {
                seen.insert(agent.clone());
                if seen.len() >= expected {
                    info!(agents = seen.len(), "all agents reported ready");
                    return;
                }
            }
        }
    }
    warn!(
        ready = seen.len(),
        expected, "agent readiness: proceeding without every agent online"
    );
}

/// Subscribe to the bus and forward every envelope to the in-process
/// broadcast channel. Exits if the Redis stream ends.
fn spawn_event_forwarder(bus: Bus, tx: tokio::sync::broadcast::Sender<EventEnvelope>) {
    tokio::spawn(async move {
        let mut stream = match bus.subscribe().await {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, "failed to subscribe to bus");
                return;
            }
        };
        while let Some(env) = stream.next().await {
            // Best-effort: if no WS clients are listening, the send errors
            // and we drop the envelope. That's fine — broadcast is lossy
            // by design and a slow client shouldn't backpressure the bus.
            let _ = tx.send(env);
        }
        warn!("bus subscription stream ended");
    });
}

/// Same subscription, but write each event to Redis so the history
/// endpoints can serve past sessions. TTL'd to 24h; older sessions
/// fall off the sidebar automatically.
fn spawn_event_persister(bus: Bus, state: Arc<state::AppState>) {
    tokio::spawn(async move {
        let mut stream = match bus.subscribe().await {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, "event persister: failed to subscribe");
                return;
            }
        };
        while let Some(env) = stream.next().await {
            if let Err(e) = api::persist_event(&state, &env).await {
                warn!(error = %e, "event persister: persist_event failed");
            }
        }
        warn!("event persister: bus stream ended");
    });
}

/// Log agent lifecycle events to the orchestrator's tracing subscriber.
fn spawn_agent_event_logger(rx: &mut tokio::sync::mpsc::Receiver<AgentEvent>) {
    let mut rx = std::mem::replace(rx, tokio::sync::mpsc::channel(1).1);
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::Started { name } => info!(agent = %name, "agent process started"),
                AgentEvent::Stdout { name, line } => {
                    info!(agent = %name, "{}", line);
                }
                AgentEvent::Exited { name, code } => {
                    warn!(agent = %name, code = ?code, "agent process exited");
                }
                AgentEvent::Restarting {
                    name,
                    attempt,
                    delay_ms,
                } => {
                    info!(agent = %name, attempt, delay_ms, "agent restarting");
                }
                AgentEvent::Failed { name, error } => {
                    tracing::error!(agent = %name, error, "agent process failed");
                }
            }
        }
    });
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("shutdown signal received");
}

/// Spawn the task-board command handler. It subscribes to
/// `council:tasks:commands`, applies commands atomically via `BoardStore`,
/// and emits state events on `council:events`. On disconnect it logs and
/// exits — the caller (orchestrator) is long-running so we just let it
/// stop rather than retry.
fn spawn_board_handler(state: Arc<AppState>) {
    tokio::spawn(async move {
        if let Err(e) = board::run(state).await {
            warn!(error = %e, "task board handler exited");
        }
    });
}

fn spawn_workflow_handler(state: Arc<AppState>) {
    tokio::spawn(async move {
        if let Err(e) = workflow::run_command_listener(state).await {
            warn!(error = %e, "workflow command handler exited");
        }
    });
}

/// Print the version banner. Used by the binary entry point and tests.
pub fn print_banner() {
    println!(
        "council-orchestrator v{} (rust {})",
        env!("CARGO_PKG_VERSION"),
        rustc_version_runtime(),
    );
}

fn rustc_version_runtime() -> &'static str {
    // Compile-time, but cheap to expose.
    env!("CARGO_PKG_RUST_VERSION")
}

/// Resolve the default path to the agent binary, next to the current exe.
pub fn default_agent_bin() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .map(|d| d.join(format!("council-agent{}", std::env::consts::EXE_SUFFIX)))
        .unwrap_or_else(|| PathBuf::from("council-agent"))
}

/// Init tracing once. Idempotent — safe to call from multiple entry points.
pub fn init_tracing() {
    use tracing_subscriber::filter::LevelFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,council_core=debug"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_max_level(LevelFilter::DEBUG)
        .try_init();
}

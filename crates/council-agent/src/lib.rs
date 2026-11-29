//! Council agent process. Loads a TOML spec, subscribes to the channels
//! it cares about (and the control channel), and runs the LLM loop on
//! every incoming event. The provider can be swapped mid-session via a
//! `ControlEvent::SwapProvider` on the control channel — the agent
//! summarizes the session so far with the current LLM, gathers the files
//! it touched, and resumes with the new provider.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use council_core::{
    BoardStore, ControlEnvelope, Event, EventEnvelope, EventKind, WorkflowCommand,
    WorkflowCommandEnvelope, CONTROL_CHANNEL,
};
use futures::{FutureExt, StreamExt};
use std::panic::AssertUnwindSafe;
use tokio::sync::Mutex;
use tracing::{info, warn};
use uuid::Uuid;

mod bus;
mod control;
mod llm;
mod sandbox;
mod session;
mod text;
mod tools;
mod tools_git;
mod tools_kb;
mod tools_web;
mod tools_workflow;

use bus::AgentBus;
use control::{handle_control, spawn_providers_watcher, ControlContext, ProvidersState};
use llm::agent_loop::AgentLoop;
use llm::ProviderRegistry;
use session::{SessionMap, SessionState};
use tools::{builtin_tools, filter_tools};

/// Trait alias for anything that can publish an event envelope. The LLM
/// loop, the control handler, and the tools all use this single definition.
pub use tools::Publisher;

/// Mutable agent state — the things that change at runtime. The provider
/// is behind a Mutex so the swap routine can replace it without a full
/// restart.
struct AgentState {
    provider: Arc<dyn llm::LlmProvider>,
    model: String,
}

pub async fn run(config_path: &Path) -> Result<()> {
    let spec = load_spec(config_path)?;
    let sandbox_summary = spec
        .effective_sandbox()
        .map(|s| format!("{} (network={})", s.image, s.network.as_docker_arg()))
        .unwrap_or_else(|| "disabled".to_string());
    info!(
        agent = %spec.name,
        subscribes = ?spec.subscribes,
        publishes = ?spec.publishes,
        provider = %spec.model.provider,
        model = %spec.model.name,
        sandbox_enabled = spec.effective_sandbox().is_some(),
        "Council agent loaded"
    );
    println!(
        "council-agent v{} — agent: {}",
        env!("CARGO_PKG_VERSION"),
        spec.name
    );
    println!("  subscribes: {}", spec.subscribes.join(", "));
    println!("  publishes:  {}", spec.publishes.join(", "));
    println!(
        "  provider:   {} ({})",
        spec.model.name, spec.model.provider
    );
    println!("  sandbox:    {sandbox_summary}");
    println!(
        "  tools:      {}",
        spec.tools
            .allowed
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!();
    println!("(LLM loop running. Swap providers via POST /api/control/swap.)");

    let redis_url =
        std::env::var("COUNCIL_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string());

    let publisher: Arc<dyn Publisher> = Arc::new(RedisPublisher::new(&redis_url).await?);
    let board_store = BoardStore::connect(&redis_url).await?;
    // The agent's artifact tools need Postgres to read and write the
    // workflow's artifacts. Falling back to the compose default keeps them
    // working when COUNCIL_DATABASE_URL is not exported.
    let pg_store =
        match council_store::PgStore::connect(&council_core::config::database_url()).await {
            Ok(store) => Some(store),
            Err(e) => {
                warn!(
                    error = %e,
                    "postgres unavailable for agent knowledge metadata; continuing without pg_store"
                );
                None
            }
        };
    let knowledge = Arc::new(council_knowledge::KnowledgeService::from_env(
        pg_store.clone(),
    ));
    let all_tools = builtin_tools(
        publisher.clone(),
        board_store,
        knowledge,
        pg_store,
        spec.sandbox.clone(),
    );
    let tools = filter_tools(all_tools, &spec.tools.allowed);

    let registry = ProviderRegistry::new();
    // Watch providers.toml so swaps (and initial custom provider lookups) can pick
    // up customs without restarting the agent.
    let providers_state = Arc::new(ProvidersState::new(
        council_core::ProvidersFile::load(&council_core::default_providers_path()).flatten(),
    ));
    let initial_provider = control::lookup_provider_with(&providers_state, &spec.model.provider)
        .or_else(|| registry.get(&spec.model.provider))
        .ok_or_else(|| anyhow::anyhow!("unknown provider {:?}", spec.model.provider))?;
    let initial_model = if spec.model.name.is_empty() {
        initial_provider.default_model().to_string()
    } else {
        spec.model.name.clone()
    };

    let state = Arc::new(Mutex::new(AgentState {
        provider: initial_provider,
        model: initial_model,
    }));
    let sessions = Arc::new(SessionMap::new());

    let on_change: Arc<dyn Fn(Vec<council_core::ProviderConfig>) + Send + Sync> =
        Arc::new(|list: Vec<council_core::ProviderConfig>| {
            info!(count = list.len(), "providers reloaded (mtime)");
        });
    let _watcher = spawn_providers_watcher(
        council_core::default_providers_path(),
        providers_state.clone(),
        on_change,
    );

    let loop_runner = Arc::new(
        AgentLoop::from_spec(spec.clone(), registry, tools).map_err(|e| anyhow::anyhow!(e))?,
    );

    // Subscribe to the agent's normal channels AND the control channel.
    // We merge them so the event loop only reads from one stream.
    let mut events = AgentBus::subscribe(&redis_url, &spec.subscribes).await?;
    let mut controls = subscribe_control(&redis_url).await?;

    // Publish a "started" event so the UI shows working status.
    // The orchestrator waits for this before it re-dispatches work on
    // startup, so a failure here is not a detail: it means the
    // orchestrator cannot tell that this agent is listening.
    if let Err(e) = publisher
        .publish(&EventEnvelope::new(
            "broadcast",
            council_core::Event::new(
                Uuid::new_v4(),
                council_core::EventKind::AgentStatus {
                    agent: spec.name.clone(),
                    status: council_core::AgentLifecycle::Started,
                },
            ),
        ))
        .await
    {
        warn!(agent = %spec.name, error = %e, "failed to publish the started event");
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("ctrl-c received, shutting down");
                return Ok(());
            }
            ctrl = controls.next() => {
                let Some(env) = ctrl else {
                    warn!("control channel ended; exiting");
                    return Ok(());
                };
                handle_control_event(
                    &env,
                    &spec,
                    &state,
                    &sessions,
                    publisher.clone(),
                    providers_state.clone(),
                ).await;
            }
            evt = events.next() => {
                let Some(env) = evt else {
                    warn!("event stream ended; exiting");
                    return Ok(());
                };
                spawn_event_handler(
                    env,
                    &spec,
                    state.clone(),
                    sessions.clone(),
                    loop_runner.clone(),
                    publisher.clone(),
                );
            }
        }
    }
}

async fn handle_control_event(
    env: &ControlEnvelope,
    spec: &council_core::AgentSpec,
    state: &Arc<Mutex<AgentState>>,
    sessions: &Arc<SessionMap>,
    publisher: Arc<dyn Publisher>,
    providers_state: Arc<ProvidersState>,
) {
    // Snapshot current provider/model for the swap routine.
    let (current_provider, current_model) = {
        let s = state.lock().await;
        (s.provider.clone(), s.model.clone())
    };
    let outcome = handle_control(
        env,
        ControlContext {
            agent_name: spec.name.clone(),
            current_provider,
            current_model,
            sessions: sessions.clone(),
            publisher,
            providers: providers_state,
        },
    )
    .await;
    match outcome {
        Ok(Some(o)) => {
            // Persist the swap.
            {
                let mut s = state.lock().await;
                s.provider = o.new_provider;
                s.model = o.new_model;
            }
            sessions
                .with_mut(o.session_id, |s| {
                    s.pending_history = Some(o.new_history);
                })
                .await;
            info!(agent = %spec.name, "provider swap complete");
        }
        Ok(None) => {
            // Event didn't apply (wrong agent, etc).
        }
        Err(e) => {
            warn!(agent = %spec.name, error = %e, "control handler failed");
        }
    }
}

fn spawn_event_handler(
    env: EventEnvelope,
    spec: &council_core::AgentSpec,
    state: Arc<Mutex<AgentState>>,
    sessions: Arc<SessionMap>,
    loop_runner: Arc<AgentLoop>,
    publisher: Arc<dyn Publisher>,
) {
    // Record the event into the session state.
    {
        let sessions = sessions.clone();
        let env_clone = env.clone();
        tokio::spawn(async move {
            sessions
                .with_mut(env_clone.event.session_id, |s| s.record(&env_clone))
                .await;
        });
    }
    let runner = loop_runner.clone();
    let bus = publisher.clone();
    let spec_name = spec.name.clone();
    let session_id = env.event.session_id;
    let sessions_for_cancel = sessions.clone();
    tokio::spawn(async move {
        let _ = bus
            .publish(&EventEnvelope::new(
                "broadcast",
                council_core::Event::new(
                    env.event.session_id,
                    council_core::EventKind::AgentStatus {
                        agent: spec_name.clone(),
                        status: council_core::AgentLifecycle::Working,
                    },
                ),
            ))
            .await;

        let (provider, model) = {
            let s = state.lock().await;
            (s.provider.clone(), s.model.clone())
        };

        // Get (or lazily create) the per-session cancel token. Both the
        // loop and the cancel control handler go through the same
        // SessionMap method so they share the same Notify.
        let cancel = sessions_for_cancel.cancel_token(session_id).await;

        // A panic must not take the stage down with it. The turn runs in
        // its own task, so an unwind would abort that task silently: no
        // `complete_stage`, no `idle` status, and the run would wait for
        // a report that can never arrive. Catch it and report it.
        let turn = AssertUnwindSafe(runner.run_once_with_provider(
            &env.event,
            bus.as_ref(),
            &cancel,
            &sessions_for_cancel,
            provider,
            model,
        ));
        match turn.catch_unwind().await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                warn!(agent = %spec_name, error = %e, "llm loop failed");
            }
            Err(payload) => {
                let message = panic_message(&payload);
                warn!(agent = %spec_name, "llm loop panicked: {message}");
                report_panicked_stage(&bus, &env.event, &spec_name, &message).await;
            }
        }

        let _ = bus
            .publish(&EventEnvelope::new(
                "broadcast",
                council_core::Event::new(
                    env.event.session_id,
                    council_core::EventKind::AgentStatus {
                        agent: spec_name,
                        status: council_core::AgentLifecycle::Idle,
                    },
                ),
            ))
            .await;
    });
}

/// Extract a readable message from a panic payload.
fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        return (*s).to_string();
    }
    if let Some(s) = payload.downcast_ref::<String>() {
        return s.clone();
    }
    "unknown panic".to_string()
}

/// Report a panicked stage turn to the workflow engine.
///
/// The engine is waiting for a report for this stage. Without one the run
/// sits `running` forever, so a panic is reported as a stage failure — the
/// same path a provider error takes.
async fn report_panicked_stage(
    bus: &Arc<dyn Publisher>,
    trigger: &Event,
    agent: &str,
    message: &str,
) {
    let EventKind::WorkflowStageAssigned { run_id, stage, .. } = &trigger.kind else {
        // Not a stage turn — there is no stage to fail.
        return;
    };
    let command = WorkflowCommandEnvelope {
        command: WorkflowCommand::FailStage {
            run_id: *run_id,
            session_id: trigger.session_id,
            stage: *stage,
            agent: agent.to_string(),
            error: format!("the agent panicked: {message}"),
        },
    };
    if let Err(e) = bus.publish_workflow_command(&command).await {
        warn!(agent, error = %e, "failed to report the panic to the workflow engine");
    }
}

/// Subscribe to the control channel. Returns a stream of `ControlEnvelope`s.
async fn subscribe_control(
    redis_url: &str,
) -> Result<futures::stream::BoxStream<'static, ControlEnvelope>> {
    let client =
        redis::Client::open(redis_url).with_context(|| format!("redis url: {redis_url}"))?;
    let mut pubsub = client.get_async_pubsub().await.context("redis PUBSUB")?;
    pubsub
        .subscribe(CONTROL_CHANNEL)
        .await
        .context("redis SUBSCRIBE control")?;
    let stream = pubsub
        .into_on_message()
        .filter_map(|msg| async move {
            let payload: Vec<u8> = match msg.get_payload() {
                Ok(p) => p,
                Err(_) => return None,
            };
            ControlEnvelope::decode(&payload).ok()
        })
        .boxed();
    Ok(stream)
}

// ---------------- publisher impl backed by Redis ----------------

struct RedisPublisher {
    client: redis::Client,
}

impl RedisPublisher {
    async fn new(url: &str) -> Result<Self> {
        let client = redis::Client::open(url).with_context(|| format!("redis url: {url}"))?;
        Ok(Self { client })
    }
}

#[async_trait]
impl Publisher for RedisPublisher {
    async fn publish(&self, env: &EventEnvelope) -> Result<()> {
        let mut conn = self.client.get_multiplexed_async_connection().await?;
        let bytes = env.encode()?;
        let _: i64 =
            redis::AsyncCommands::publish(&mut conn, council_core::EVENTS_CHANNEL, bytes).await?;
        Ok(())
    }

    async fn publish_workflow_command(
        &self,
        env: &council_core::WorkflowCommandEnvelope,
    ) -> Result<()> {
        let mut conn = self.client.get_multiplexed_async_connection().await?;
        let bytes = env.encode()?;
        let _: i64 = redis::AsyncCommands::publish(
            &mut conn,
            council_core::WORKFLOW_COMMANDS_CHANNEL,
            bytes,
        )
        .await?;
        Ok(())
    }
}

fn load_spec(path: &Path) -> Result<council_core::AgentSpec> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading agent config {}", path.display()))?;
    let mut spec: council_core::AgentSpec = toml::from_str(&text)
        .with_context(|| format!("parsing agent config {}", path.display()))?;
    if spec.name.is_empty() {
        anyhow::bail!("agent config has empty `name` field");
    }
    if let Ok(def_prov) = std::env::var("COUNCIL_DEFAULT_PROVIDER") {
        let trimmed = def_prov.trim();
        if !trimmed.is_empty() {
            spec.model.provider = trimmed.to_string();
        }
    }
    if let Ok(def_model) = std::env::var("COUNCIL_DEFAULT_MODEL") {
        let trimmed = def_model.trim();
        if !trimmed.is_empty() {
            spec.model.name = trimmed.to_string();
        }
    }
    Ok(spec)
}

#[allow(dead_code)]
fn _silence_unused(_: &SessionState) {}

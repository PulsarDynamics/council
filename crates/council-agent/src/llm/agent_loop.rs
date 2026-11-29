//! The agent's LLM loop. Given an incoming event, build a chat history,
//! call the provider, and iterate: if the LLM emits content, publish an
//! `AgentMessage`; if it emits tool calls, run them, publish `ToolCall`
//! and `ToolResult`, then call the LLM again with the results. Ends on
//! `EndTurn` or after a max-iterations safety stop.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use chrono::Utc;
use council_core::{
    AgentSpec, Event, EventEnvelope, EventKind, Task, Tool as ToolTrait, ToolContext,
    WorkflowCommand, WorkflowCommandEnvelope, WorkflowStage,
};
use futures::StreamExt;
use serde_json::json;
use tokio::sync::Notify;
use tracing::{info, warn};
use uuid::Uuid;

use super::{
    registry::load_config, ChatMessage, ChatRole, CompletionRequest, LlmError, LlmProvider,
    ProviderRegistry, StopReason, StreamChunk, ToolCall, ToolSpec,
};
use crate::session::SessionMap;

/// How many iterations before the end of the budget trigger the wrap-up
/// warning.
const WRAP_UP_ITERATIONS: usize = 3;

/// Default number of LLM iterations per incoming event.
///
/// One iteration is one round trip to the model, and a single round trip
/// can carry several tool calls. A stage agent that implements a feature
/// needs enough rounds to read the spec, write the files and verify them —
/// eight was enough for a model that emits a dozen tool calls per turn,
/// and far too few for one that emits two. Override with
/// `COUNCIL_MAX_ITERATIONS`.
pub const MAX_ITERATIONS: usize = 40;

/// Resolve the iteration budget for one agent.
pub fn max_iterations() -> usize {
    std::env::var("COUNCIL_MAX_ITERATIONS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(MAX_ITERATIONS)
}

/// How many further budget windows a stage agent is granted automatically.
///
/// Taking longer than the base budget is not a failure: a big feature, a slow
/// install or a stubborn test suite can legitimately need many more rounds.
/// The window is therefore a checkpoint, not a cutoff — each time it is used
/// up the agent simply carries on, and the extra rounds are announced so the
/// operator can see the stage is still alive. The total is still bounded, as
/// a guard against a model stuck in a loop burning tokens forever; reaching
/// that ceiling forces a report rather than killing the stage. Override with
/// `COUNCIL_MAX_BUDGET_EXTENSIONS` (`0` restores a single hard budget).
const DEFAULT_BUDGET_EXTENSIONS: usize = 9;

/// Resolve how many extra budget windows a stage agent is granted.
pub fn budget_extensions() -> usize {
    std::env::var("COUNCIL_MAX_BUDGET_EXTENSIONS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_BUDGET_EXTENSIONS)
}

/// Total LLM rounds one turn may use.
///
/// Only a stage turn is extended: it owes the engine a report, so running out
/// of rounds mid-work is costly. A turn with nothing to report keeps the
/// plain `window`.
pub fn iteration_limit(window: usize, extensions: usize, is_stage_turn: bool) -> usize {
    if is_stage_turn {
        window.saturating_mul(extensions.saturating_add(1))
    } else {
        window
    }
}

/// How many times a workflow-stage agent is re-prompted after ending a turn
/// without `complete_stage` / `ask_user`, before the stage is failed. A stage
/// that never reports back would otherwise leave the run `running` forever.
const MAX_STAGE_NUDGES: usize = 2;

/// Tools that legitimately end a stage turn: one reports the outcome, the
/// other parks the run on a human interrupt.
const STAGE_SETTLING_TOOLS: [&str; 2] = ["complete_stage", "ask_user"];

/// Prefix `execute_tool` puts on the history message of a failed tool call.
const TOOL_ERROR_PREFIX: &str = "error:";

/// Trait alias used by the LLM loop. We re-export the canonical
/// `Publisher` from `crate::tools` so there's only one definition.
pub use crate::tools::Publisher as BusPublisher;

pub struct AgentLoop {
    pub spec: AgentSpec,
    #[allow(dead_code)]
    pub registry: ProviderRegistry,
    pub tools: Vec<Arc<dyn ToolTrait>>,
    /// LLM rounds allowed for one incoming event.
    pub max_iterations: usize,
}

impl AgentLoop {
    /// Build a loop with a provider looked up from env by the TOML's
    /// `provider` field.
    pub fn from_spec(
        spec: AgentSpec,
        registry: ProviderRegistry,
        tools: Vec<Arc<dyn ToolTrait>>,
    ) -> Result<Self, String> {
        Ok(Self {
            spec,
            registry,
            tools,
            max_iterations: max_iterations(),
        })
    }

    /// Run one inbound event through the LLM loop until EndTurn,
    /// `MAX_ITERATIONS`, or until `cancel` is signalled.
    ///
    /// The cancel signal is checked in two places:
    ///   1. Between iterations — a `select!` decides whether to start
    ///      the next iteration or exit cleanly.
    ///   2. Mid-stream — every `stream.next().await` is wrapped in a
    ///      `select!` so a long-running LLM response can be aborted
    ///      without waiting for the full response.
    ///
    /// On cancel, the loop publishes a `SessionCancelled` event and
    /// returns `Ok(())` (cancellation isn't an error from the caller's
    /// point of view; the `SessionCancelled` event is the signal).
    ///
    /// `sessions` is consulted for a `pending_history` slot (set by
    /// the swap or fork handlers). If present, those messages are
    /// prepended to the trigger, so the LLM sees the seeded context
    /// before the live event for the same session. The slot is
    /// cleared on read (one-shot).
    #[allow(dead_code)]
    pub async fn run_once<P: BusPublisher + ?Sized>(
        &self,
        trigger: &Event,
        bus: &P,
        cancel: &Notify,
        sessions: &SessionMap,
    ) -> Result<(), LlmError> {
        let provider = self.registry.get(&self.spec.model.provider).ok_or_else(|| {
            LlmError::Config(format!(
                "no provider registered for {:?}; add one in settings or set COUNCIL_PROVIDER_{}_KIND",
                self.spec.model.provider,
                self.spec.model.provider.to_uppercase()
            ))
        })?;

        let config = load_config(&self.spec.model.provider).ok_or_else(|| {
            LlmError::Config(format!(
                "missing config for provider {}",
                self.spec.model.provider
            ))
        })?;
        if config.kind.requires_api_key() && config.api_key.is_empty() {
            return Err(LlmError::MissingApiKey(self.spec.model.provider.clone()));
        }

        let model = if !self.spec.model.name.is_empty() {
            self.spec.model.name.clone()
        } else {
            config.default_model.clone()
        };

        self.run_once_with_provider(trigger, bus, cancel, sessions, provider, model)
            .await
    }

    /// Run one inbound event through the LLM loop using an explicit
    /// `provider` and `model` (supporting runtime `SwapProvider`).
    pub async fn run_once_with_provider<P: BusPublisher + ?Sized>(
        &self,
        trigger: &Event,
        bus: &P,
        cancel: &Notify,
        sessions: &SessionMap,
        provider: Arc<dyn LlmProvider>,
        model: String,
    ) -> Result<(), LlmError> {
        // Build the initial chat history. If a swap or fork handler
        // queued a seed for this session, splice it in BEFORE the
        // trigger so the LLM has the prior context already on the
        // first call. The trigger still becomes the last user turn
        // for this call.
        let mut messages: Vec<ChatMessage> = Vec::new();
        if let Some(pending) = sessions.take_pending(trigger.session_id).await {
            info!(
                agent = %self.spec.name,
                session = %trigger.session_id,
                seed_messages = pending.len(),
                "llm loop: consuming pending history (swap/fork seed)"
            );
            messages.extend(pending);
        }
        messages.push(ChatMessage {
            role: ChatRole::User,
            content: render_trigger(trigger, self.spec.prompt.template.as_deref()),
            tool_call_id: None,
            tool_calls: None,
        });

        let tool_specs: Vec<ToolSpec> = self
            .tools
            .iter()
            .map(|t| ToolSpec {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.schema(),
            })
            .collect();

        let (project_id, run_id, workspace_root) = match &trigger.kind {
            EventKind::WorkflowStageAssigned {
                run_id,
                project_id,
                input,
                ..
            } => {
                let ws = input
                    .get("workspace_root")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                (Some(*project_id), Some(*run_id), ws)
            }
            _ => (None, None, None),
        };
        let tool_ctx = ToolContext {
            session_id: trigger.session_id,
            agent_name: self.spec.name.clone(),
            project_id,
            run_id,
            workspace_root,
        };

        // Set only for stage assignments: the run + stage this turn must report on.
        let stage_run = match &trigger.kind {
            EventKind::WorkflowStageAssigned { run_id, stage, .. } => Some((*run_id, *stage)),
            _ => None,
        };
        let mut stage_settled = false;
        let mut stage_nudges = 0usize;
        let mut wrap_up_warned = false;
        let mut wrap_up_mode = false;
        let limit = iteration_limit(
            self.max_iterations,
            budget_extensions(),
            stage_run.is_some(),
        );

        for iteration in 0..limit {
            // Cheap non-destructive cancel check at the iteration
            // boundary. `check_cancel` uses a biased select on the
            // notify so a fired signal is observed here too, not just
            // mid-stream. If the user cancelled between the previous
            // iteration and this one, we exit before starting another
            // LLM call.
            if check_cancel(cancel).await {
                return self
                    .publish_cancelled(bus, trigger.session_id, "user cancelled")
                    .await;
            }

            // Using up a budget window is not a failure: the stage carries
            // on. Say so, so the operator sees the agent is still working
            // rather than wondering whether it has silently died.
            if let Some((_, stage)) = stage_run.filter(|_| !stage_settled && !wrap_up_mode) {
                if iteration > 0 && iteration % self.max_iterations == 0 {
                    info!(
                        agent = %self.spec.name,
                        stage = stage.as_str(),
                        iteration,
                        limit,
                        "budget window used up; the stage is still working, so it continues"
                    );
                    let _ = bus
                        .publish(&EventEnvelope::new(
                            "broadcast",
                            Event::new(
                                trigger.session_id,
                                EventKind::System {
                                    message: format!(
                                        "[{}] still working on `{}` after {iteration} rounds; \
                                         taking longer than usual is fine, the budget extends",
                                        self.spec.name,
                                        stage.as_str(),
                                    ),
                                },
                            ),
                        ))
                        .await;
                }
            }

            // Warn a stage agent that its budget is nearly spent. An agent
            // that keeps iterating — fixing one more error, re-running one
            // more check — never reaches `complete_stage`, and the stage
            // dies with the budget instead of with a report. Telling it to
            // wrap up turns that into a usable result. Only the final window
            // triggers this: the earlier ones extend instead.
            if let Some((_, stage)) = stage_run.filter(|_| !stage_settled) {
                if iteration + WRAP_UP_ITERATIONS >= limit && !wrap_up_warned {
                    wrap_up_warned = true;
                    wrap_up_mode = true;
                    warn!(
                        agent = %self.spec.name,
                        stage = stage.as_str(),
                        iteration,
                        limit,
                        "iteration budget nearly spent; asking the agent to wrap up"
                    );
                    let _ = bus
                        .publish(&EventEnvelope::new(
                            "broadcast",
                            Event::new(
                                trigger.session_id,
                                EventKind::System {
                                    message: format!(
                                        "[{}] iteration budget nearly spent ({}/{}); wrap up now",
                                        self.spec.name,
                                        iteration + 1,
                                        limit
                                    ),
                                },
                            ),
                        ))
                        .await;
                    messages.push(wrap_up_message(stage.as_str()));
                }
            }

            let started = Instant::now();
            // In wrap-up mode the agent may only report. Asking it to stop
            // is not enough — an agent that keeps re-running a failing
            // check will keep going until the budget is gone. Narrowing the
            // tool set makes reporting the only thing left to do.
            let offered_tools: Vec<ToolSpec> = if wrap_up_mode {
                tool_specs
                    .iter()
                    .filter(|t| STAGE_SETTLING_TOOLS.contains(&t.name.as_str()))
                    .cloned()
                    .collect()
            } else {
                tool_specs.clone()
            };
            let req = CompletionRequest {
                model: model.clone(),
                system: self.spec.prompt.system.clone(),
                messages: messages.clone(),
                temperature: self.spec.model.temperature,
                tools: offered_tools,
            };

            // Drive the provider's streaming response. Each `Text` chunk
            // becomes an `AgentMessageDelta` event for the UI to append;
            // the final `Done` carries the assembled content + tool calls
            // + token usage, which we use the same way we used to use
            // `complete()`'s return value. The `select!` inside the
            // loop lets cancel interrupt a long-running stream.
            let mut stream = provider.stream(req);
            let mut accumulated = String::new();
            let mut prompt_tokens: u32 = 0;
            let mut completion_tokens: u32 = 0;
            let mut stop_reason = StopReason::EndTurn;
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut stream_failed = false;
            let mut stream_error: Option<String> = None;
            let mut stream_cancelled = false;

            loop {
                let chunk_result = tokio::select! {
                    // Prefer the cancel branch so a fired signal
                    // pre-empts the in-flight stream read as soon as
                    // possible.
                    biased;
                    _ = cancel.notified() => {
                        stream_cancelled = true;
                        None
                    }
                    c = stream.next() => c,
                };
                let Some(chunk_result) = chunk_result else {
                    break;
                };
                match chunk_result {
                    Ok(StreamChunk::Text(delta)) => {
                        if delta.is_empty() {
                            continue;
                        }
                        accumulated.push_str(&delta);
                        // Fan out as a delta event on `broadcast` so the UI
                        // can render token-by-token without triggering
                        // downstream agents subscribed to `output_channel()`.
                        let _ = bus
                            .publish(&EventEnvelope::new(
                                "broadcast",
                                Event::new(
                                    trigger.session_id,
                                    EventKind::AgentMessageDelta {
                                        agent: self.spec.name.clone(),
                                        delta,
                                    },
                                ),
                            ))
                            .await;
                    }
                    Ok(StreamChunk::Done {
                        content,
                        tool_calls: tc,
                        prompt_tokens: pt,
                        completion_tokens: ct,
                        stop_reason: sr,
                    }) => {
                        // The provider's `Done` carries the final state.
                        // If no text deltas were emitted (e.g. tool-only
                        // response, or a provider that fell back to the
                        // non-streaming `complete()`), `accumulated` is
                        // empty — in that case use `content` as the
                        // authoritative text.
                        if accumulated.is_empty() {
                            if let Some(c) = content {
                                accumulated = c;
                            }
                        }
                        tool_calls = tc;
                        prompt_tokens = pt;
                        completion_tokens = ct;
                        stop_reason = sr;
                        break;
                    }
                    Err(e) => {
                        // Surface the error and bail out of the loop.
                        let _ = bus
                            .publish(&EventEnvelope::new(
                                "broadcast",
                                Event::new(
                                    trigger.session_id,
                                    EventKind::Error {
                                        source: self.spec.name.clone(),
                                        message: format!("llm (stream): {e}"),
                                    },
                                ),
                            ))
                            .await;
                        stream_error = Some(e.to_string());
                        stream_failed = true;
                        break;
                    }
                }
            }

            if stream_cancelled {
                return self
                    .publish_cancelled(bus, trigger.session_id, "user cancelled mid-stream")
                    .await;
            }
            if stream_failed {
                // A provider error ends the agent's turn without a report.
                // Tell the engine the stage failed instead of leaving the
                // run parked on a stage that will never be completed.
                let detail = stream_error.unwrap_or_else(|| "unknown error".to_string());
                self.report_stage_failure(
                    bus,
                    trigger,
                    stage_run.filter(|_| !stage_settled),
                    format!("llm stream failed: {detail}"),
                )
                .await;
                return Err(LlmError::Provider("llm stream failed".into()));
            }

            let elapsed = started.elapsed();

            // Publish the LLM call stats.
            let _ = bus
                .publish(&EventEnvelope::new(
                    "broadcast",
                    Event::new(
                        trigger.session_id,
                        EventKind::LlmCall {
                            agent: self.spec.name.clone(),
                            model: model.clone(),
                            prompt_tokens,
                            completion_tokens,
                            duration_ms: elapsed.as_millis() as u64,
                        },
                    ),
                ))
                .await;

            info!(
                agent = %self.spec.name,
                iteration,
                prompt = prompt_tokens,
                completion = completion_tokens,
                elapsed_ms = elapsed.as_millis() as u64,
                stop = ?stop_reason,
                "llm"
            );

            // If the LLM produced content, publish the FINAL assembled
            // AgentMessage. Deltas already went out as they arrived; this
            // canonical version lands in the persistence store and gives
            // non-streaming consumers (history, exports) a stable record.
            if !accumulated.is_empty() {
                let _ = bus
                    .publish(&EventEnvelope::new(
                        self.output_channel(),
                        Event::new(
                            trigger.session_id,
                            EventKind::AgentMessage {
                                agent: self.spec.name.clone(),
                                content: accumulated.clone(),
                            },
                        ),
                    ))
                    .await;
                messages.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: accumulated,
                    tool_call_id: None,
                    tool_calls: if tool_calls.is_empty() {
                        None
                    } else {
                        Some(tool_calls.clone())
                    },
                });
            } else if !tool_calls.is_empty() {
                // No text, but tool calls — record the assistant turn.
                messages.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: String::new(),
                    tool_call_id: None,
                    tool_calls: Some(tool_calls.clone()),
                });
            }

            match stop_reason {
                StopReason::EndTurn | StopReason::MaxTokens => {
                    let Some((run_id, stage)) = stage_run.filter(|_| !stage_settled) else {
                        return Ok(());
                    };
                    if stage_nudges < MAX_STAGE_NUDGES {
                        stage_nudges += 1;
                        warn!(
                            agent = %self.spec.name,
                            %run_id,
                            stage = stage.as_str(),
                            nudge = stage_nudges,
                            "stage turn ended without complete_stage/ask_user; re-prompting"
                        );
                        let _ = bus
                            .publish(&EventEnvelope::new(
                                "broadcast",
                                Event::new(
                                    trigger.session_id,
                                    EventKind::System {
                                        message: format!(
                                            "[{}] ended its turn without complete_stage; re-prompting ({stage_nudges}/{MAX_STAGE_NUDGES})",
                                            self.spec.name
                                        ),
                                    },
                                ),
                            ))
                            .await;
                        messages.push(stage_nudge_message(stage.as_str()));
                        continue;
                    }
                    let error = format!(
                        "agent {} ended its turn {} times without calling complete_stage",
                        self.spec.name,
                        stage_nudges + 1
                    );
                    self.report_stage_failure(bus, trigger, Some((run_id, stage)), error)
                        .await;
                    return Ok(());
                }
                StopReason::Error => {
                    self.report_stage_failure(
                        bus,
                        trigger,
                        stage_run.filter(|_| !stage_settled),
                        format!("agent {} LLM returned an error stop_reason", self.spec.name),
                    )
                    .await;
                    return Err(LlmError::Provider("llm returned error stop_reason".into()));
                }
                StopReason::ToolUse => {
                    // Run the tool calls, publish events, append to history, continue.
                    let mut tool_results: Vec<ChatMessage> = Vec::new();
                    for call in &tool_calls {
                        // In wrap-up mode the agent may only report. A tool
                        // call it already knows about is refused rather
                        // than run: the remaining budget has to buy a
                        // report, not more work.
                        let result = if wrap_up_mode
                            && !STAGE_SETTLING_TOOLS.contains(&call.name.as_str())
                        {
                            let message = "the iteration budget for this stage is spent; call \
                                 complete_stage to report what is done and what is missing";
                            let _ = bus
                                .publish(&EventEnvelope::new(
                                    "broadcast",
                                    Event::new(
                                        trigger.session_id,
                                        EventKind::ToolResult {
                                            agent: self.spec.name.clone(),
                                            tool: call.name.clone(),
                                            result: json!(null),
                                            error: Some(message.to_string()),
                                        },
                                    ),
                                ))
                                .await;
                            ChatMessage {
                                role: ChatRole::Tool,
                                content: format!("{TOOL_ERROR_PREFIX} {message}"),
                                tool_call_id: Some(call.id.clone()),
                                tool_calls: None,
                            }
                        } else {
                            self.execute_tool(call, &tool_ctx, bus).await
                        };
                        if STAGE_SETTLING_TOOLS.contains(&call.name.as_str())
                            && !result.content.starts_with(TOOL_ERROR_PREFIX)
                        {
                            stage_settled = true;
                        }
                        tool_results.push(result);
                    }
                    messages.extend(tool_results);
                }
            }
        }
        warn!(
            agent = %self.spec.name,
            "llm loop hit MAX_ITERATIONS={limit}; stopping"
        );
        // Exhausting the iteration budget is not a way out of a stage: the
        // engine is still waiting for this agent's report.
        self.report_stage_failure(
            bus,
            trigger,
            stage_run.filter(|_| !stage_settled),
            format!(
                "agent {} hit MAX_ITERATIONS={limit} without calling complete_stage",
                self.spec.name
            ),
        )
        .await;
        Ok(())
    }

    /// Tell the workflow engine that this agent's stage failed.
    ///
    /// The engine advances a stage only when the agent reports
    /// `complete_stage`. An agent that dies — provider error, iteration
    /// budget exhausted, process killed — would otherwise leave the run
    /// `running` forever, with the UI showing work that no one is doing.
    /// Publishing `FailStage` turns that silence into a visible failure
    /// the operator can retry.
    ///
    /// No-op for non-stage turns: only a `WorkflowStageAssigned` trigger
    /// has a stage to report on.
    async fn report_stage_failure<P: BusPublisher + ?Sized>(
        &self,
        bus: &P,
        trigger: &Event,
        stage_run: Option<(Uuid, WorkflowStage)>,
        error: String,
    ) {
        let Some((run_id, stage)) = stage_run else {
            return;
        };
        warn!(
            agent = %self.spec.name,
            %run_id,
            stage = stage.as_str(),
            "{error}"
        );
        let cmd = WorkflowCommandEnvelope {
            command: WorkflowCommand::FailStage {
                run_id,
                session_id: trigger.session_id,
                stage,
                agent: self.spec.name.clone(),
                error,
            },
        };
        if let Err(e) = bus.publish_workflow_command(&cmd).await {
            warn!(agent = %self.spec.name, %run_id, "failed to publish FailStage: {e}");
        }
    }

    /// Publish a `SessionCancelled` event on the events bus and return
    /// `Ok(())` (cancellation isn't a loop error — the event is the
    /// canonical signal to downstream consumers). Best-effort: a
    /// publish failure is logged at warn and swallowed so the loop
    /// still exits cleanly.
    async fn publish_cancelled<P: BusPublisher + ?Sized>(
        &self,
        bus: &P,
        session_id: Uuid,
        reason: &str,
    ) -> Result<(), LlmError> {
        let _ = bus
            .publish(&EventEnvelope::new(
                "broadcast",
                Event::new(
                    session_id,
                    EventKind::SessionCancelled {
                        reason: reason.to_string(),
                    },
                ),
            ))
            .await;
        let _ = bus
            .publish(&EventEnvelope::new(
                "broadcast",
                Event::new(
                    session_id,
                    EventKind::AgentStatus {
                        agent: self.spec.name.clone(),
                        status: council_core::AgentLifecycle::Idle,
                    },
                ),
            ))
            .await;
        info!(
            agent = %self.spec.name,
            reason,
            "session cancelled"
        );
        Ok(())
    }

    /// Publish `tool_call` + `tool_result` events and return a `ChatMessage`
    /// to append to the history.
    async fn execute_tool<P: BusPublisher + ?Sized>(
        &self,
        call: &ToolCall,
        ctx: &ToolContext,
        bus: &P,
    ) -> ChatMessage {
        let _ = bus
            .publish(&EventEnvelope::new(
                "broadcast",
                Event::new(
                    ctx.session_id,
                    EventKind::ToolCall {
                        agent: self.spec.name.clone(),
                        tool: call.name.clone(),
                        args: call.arguments.clone(),
                    },
                ),
            ))
            .await;

        let result_msg = match self.find_tool(&call.name) {
            Some(tool) => {
                let started = Instant::now();
                let outcome = tool.execute(call.arguments.clone(), ctx).await;
                let elapsed = started.elapsed();
                match outcome {
                    Ok(value) => {
                        let _ = bus
                            .publish(&EventEnvelope::new(
                                "broadcast",
                                Event::new(
                                    ctx.session_id,
                                    EventKind::ToolResult {
                                        agent: self.spec.name.clone(),
                                        tool: call.name.clone(),
                                        result: value.clone(),
                                        error: None,
                                    },
                                ),
                            ))
                            .await;
                        info!(agent = %self.spec.name, tool = %call.name, ms = elapsed.as_millis() as u64, "tool ok");
                        format_tool_result(&value)
                    }
                    Err(e) => {
                        let _ = bus
                            .publish(&EventEnvelope::new(
                                "broadcast",
                                Event::new(
                                    ctx.session_id,
                                    EventKind::ToolResult {
                                        agent: self.spec.name.clone(),
                                        tool: call.name.clone(),
                                        result: json!(null),
                                        error: Some(e.clone()),
                                    },
                                ),
                            ))
                            .await;
                        format!("error: {e}")
                    }
                }
            }
            None => {
                let _ = bus
                    .publish(&EventEnvelope::new(
                        "broadcast",
                        Event::new(
                            ctx.session_id,
                            EventKind::Error {
                                source: self.spec.name.clone(),
                                message: format!("unknown tool: {}", call.name),
                            },
                        ),
                    ))
                    .await;
                format!("error: unknown tool `{}`", call.name)
            }
        };

        ChatMessage {
            role: ChatRole::Tool,
            content: result_msg,
            tool_call_id: Some(call.id.clone()),
            tool_calls: None,
        }
    }

    fn find_tool(&self, name: &str) -> Option<Arc<dyn ToolTrait>> {
        self.tools.iter().find(|t| t.name() == name).cloned()
    }

    /// Pick the channel to publish AgentMessage on. Prefer the first
    /// non-`broadcast` entry in the TOML's `publishes` list; fall back to
    /// `broadcast`.
    fn output_channel(&self) -> String {
        self.spec
            .publishes
            .iter()
            .find(|c| c.as_str() != "broadcast")
            .cloned()
            .unwrap_or_else(|| "broadcast".to_string())
    }
}

/// Re-prompt for a stage agent that ended its turn without reporting back.
///
/// Mentions malformed calls because CLI providers silently drop a
/// `<tool_call>` block whose JSON does not parse, so the model never sees
/// that its call was not executed.
fn stage_nudge_message(stage: &str) -> ChatMessage {
    let cannot_finish = cannot_finish_hint(stage);
    ChatMessage {
        role: ChatRole::User,
        content: format!(
            "[Council] Your turn ended but stage `{stage}` is not complete: no `complete_stage` \
             call was executed. If you already attempted a tool call, it was not run (malformed \
             JSON is silently discarded). Call the pending tools again with valid JSON — keep \
             `artifact_write` content properly escaped — and finish with `complete_stage` \
             (`stage = \"{stage}\"`). {cannot_finish}"
        ),
        tool_call_id: None,
        tool_calls: None,
    }
}

/// Build the message that tells a stage agent to wrap up.
///
/// The agent is close to its iteration budget. It must stop starting new
/// work and report what it has.
fn wrap_up_message(stage: &str) -> ChatMessage {
    let cannot_finish = cannot_finish_hint(stage);
    ChatMessage {
        role: ChatRole::User,
        content: format!(
            "[Council] You are close to the end of your iteration budget for stage `{stage}`. \
             Stop starting new work. Finish what is in flight, then call `complete_stage` \
             (`stage = \"{stage}\"`) now with a summary of what you did and what is still \
             missing. {cannot_finish} An unreported stage is worse than an imperfect one — the \
             QA stage will check the work."
        ),
        tool_call_id: None,
        tool_calls: None,
    }
}

/// What a stage agent should do when it cannot finish its stage.
///
/// Most stages report the failure and the run stops for the operator. QA is
/// different: "I could not verify this" is itself a QA result, and the run
/// goes back to the planner with it rather than ending — so QA is told to
/// report that instead of failing.
fn cannot_finish_hint(stage: &str) -> String {
    if stage == WorkflowStage::QaRunner.as_str() {
        "If you cannot finish verification, do not fail the stage: call `complete_stage` with \
         `output = { \"passed\": false, \"outcome\": \"incomplete\", \"error_trace\": \"<what \
         ran and what could not>\" }` so the planner can plan around it."
            .to_string()
    } else {
        "If something is broken and you cannot finish, call `complete_stage` with \
         `status = \"failed\"` and an `error` describing it."
            .to_string()
    }
}

/// Build the human-readable "user" message we hand to the LLM at the
/// start of a turn, applying an optional TOML `prompt.template`.
fn render_trigger(e: &Event, template: Option<&str>) -> String {
    let rendered = match &e.kind {
        EventKind::UserMessage { content } => content.clone(),
        EventKind::AgentMessage { agent, content } => format!("[from {agent}]\n{content}"),
        EventKind::SessionCreated { goal } => format!("(Session started. Goal: {goal})"),
        EventKind::System { message } => format!("(System: {message})"),
        EventKind::TaskCreated { task } => format_task_trigger("task_created", task),
        EventKind::TaskClaimed { task } => format_task_trigger("task_claimed", task),
        EventKind::TaskUpdated { task, .. } => format_task_trigger("task_updated", task),
        EventKind::TaskCompleted { task } => format_task_trigger("task_completed", task),
        EventKind::TaskFailed { task } => format_task_trigger("task_failed", task),
        EventKind::TaskCancelled { task } => format_task_trigger("task_cancelled", task),
        EventKind::WorkflowStageAssigned {
            run_id,
            project_id,
            stage,
            input,
        } => {
            let pretty = serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string());
            format!(
                "[workflow_stage_assigned] stage={} run_id={} project_id={}\ninput:\n{}",
                stage.as_str(),
                run_id,
                project_id,
                pretty
            )
        }
        EventKind::InterruptResolved {
            interrupt_id,
            run_id,
            kind,
            decision,
        } => {
            let pretty =
                serde_json::to_string_pretty(decision).unwrap_or_else(|_| decision.to_string());
            format!(
                "[interrupt_resolved] kind={} interrupt_id={} run_id={}\ndecision:\n{}",
                kind.as_str(),
                interrupt_id,
                run_id,
                pretty
            )
        }
        other => format!("(Incoming event: {:?})", std::mem::discriminant(other)),
    };
    if let Some(tpl) = template.filter(|t| !t.trim().is_empty()) {
        tpl.replace("{{content}}", &rendered)
            .replace("{{session_id}}", &e.session_id.to_string())
    } else {
        rendered
    }
}

fn format_task_trigger(event_name: &str, task: &Task) -> String {
    let mut out = format!(
        "[{event_name}] id={} title={:?} status={}",
        task.id,
        task.title,
        task.status.as_str()
    );
    if let Some(owner) = &task.owner {
        out.push_str(&format!(" owner={owner}"));
    }
    if !task.description.is_empty() {
        out.push_str(&format!("\ndescription: {}", task.description));
    }
    if let Some(output) = &task.output {
        out.push_str(&format!("\noutput: {output}"));
    }
    if let Some(err) = &task.error {
        out.push_str(&format!("\nerror: {err}"));
    }
    out
}

/// Format a tool's JSON result for the LLM's next-turn input. Truncate
/// deeply to keep the context window sane.
fn format_tool_result(v: &serde_json::Value) -> String {
    let s = v.to_string();
    const MAX: usize = 8_000;
    if s.len() > MAX {
        // The cut must land on a character boundary — the result is
        // Turkish JSON as often as not, and `String::truncate` panics
        // when it lands inside a multi-byte character.
        let mut out = crate::text::truncate_at_boundary(&s, MAX).to_string();
        out.push_str("\n…[truncated]");
        out
    } else {
        s
    }
}

/// Build the chat history from a list of past events, in chronological
/// order. Exposed so future cycles can feed prior context to the LLM.
#[allow(dead_code)]
pub fn history_from_events(events: &[EventEnvelope]) -> Vec<ChatMessage> {
    let mut out = Vec::new();
    for env in events {
        let e = &env.event;
        let (role, content) = match &e.kind {
            EventKind::UserMessage { content } => (ChatRole::User, content.clone()),
            EventKind::AgentMessage { agent: _, content } => (ChatRole::Assistant, content.clone()),
            EventKind::System { message } => (ChatRole::User, format!("(System: {message})")),
            _ => continue,
        };
        out.push(ChatMessage {
            role,
            content,
            tool_call_id: None,
            tool_calls: None,
        });
    }
    out
}

#[allow(dead_code)]
pub fn new_session_marker() -> Uuid {
    Uuid::new_v4()
}

#[allow(dead_code)]
pub fn now_iso() -> chrono::DateTime<Utc> {
    Utc::now()
}

/// Non-destructive check for cancellation. We use a `select!` with a
/// `ready()` branch as a "not cancelled" sentinel; the `biased` order
/// tries the cancel branch first, so a fired signal wins immediately
/// without polling. If no signal is pending, the `ready()` branch
/// resolves first and the notify future is dropped (it does not
/// consume a permit). Idempotent — safe to call between every
/// iteration.
async fn check_cancel(cancel: &Notify) -> bool {
    tokio::select! {
        biased;
        _ = cancel.notified() => true,
        _ = futures::future::ready(()) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stage_turn_gets_extended_windows_and_a_plain_turn_does_not() {
        assert_eq!(iteration_limit(40, 9, true), 400);
        assert_eq!(
            iteration_limit(40, 0, true),
            40,
            "0 extensions is one hard budget"
        );
        assert_eq!(
            iteration_limit(40, 9, false),
            40,
            "a turn with nothing to report keeps the plain window"
        );
        assert_eq!(
            iteration_limit(usize::MAX, 9, true),
            usize::MAX,
            "an absurd setting saturates instead of overflowing"
        );
    }

    #[test]
    fn qa_is_told_to_report_what_it_could_not_verify_not_to_fail() {
        for message in [
            wrap_up_message("qa_runner").content,
            stage_nudge_message("qa_runner").content,
        ] {
            assert!(message.contains("incomplete"), "{message}");
            assert!(message.contains("do not fail the stage"), "{message}");
            assert!(!message.contains("status = \"failed\""), "{message}");
        }
    }

    #[test]
    fn other_stages_may_still_report_a_failure() {
        for message in [
            wrap_up_message("backend_dev").content,
            stage_nudge_message("backend_dev").content,
        ] {
            assert!(message.contains("status = \"failed\""), "{message}");
        }
    }

    #[test]
    fn tool_results_are_truncated_on_a_character_boundary() {
        // Regression: the tool result was cut with `String::truncate`,
        // which panics when the byte offset lands inside a multi-byte
        // character. The Turkish PRD and the API contract are full of them,
        // so the agent panicked mid-turn, the stage was never reported, and
        // the run hung forever.
        //
        // The padding sweeps the alignment: at some offsets the cut lands
        // inside a character, and the old code panicked on those.
        for pad in 0..8 {
            let content = format!("{}{}", "a".repeat(pad), "ş".repeat(4_000));
            let value = serde_json::json!({ "content_md": content });
            let formatted = format_tool_result(&value);
            assert!(
                formatted.ends_with("\n…[truncated]"),
                "pad {pad}: it was truncated"
            );
            assert!(
                formatted.len() <= 8_000 + "\n…[truncated]".len(),
                "pad {pad}: the result stayed within its budget ({} bytes)",
                formatted.len()
            );
        }
    }

    #[test]
    fn a_short_tool_result_is_untouched() {
        let value = serde_json::json!({ "summary": "kısa" });
        let formatted = format_tool_result(&value);
        assert!(formatted.contains("kısa"));
        assert!(!formatted.contains("truncated"));
    }
}

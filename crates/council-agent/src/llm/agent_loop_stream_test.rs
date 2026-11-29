//! End-to-end test for the streaming path through `AgentLoop`.
//!
//! Verifies the full wire: a real provider stream() against a wiremock
//! SSE server, driven by `AgentLoop::run_once`, with a recording
//! `Publisher` that captures everything published to the bus. Asserts
//! that:
//!   - one or more `AgentMessageDelta` events are published (text
//!     appears token-by-token from the UI's point of view)
//!   - the `LlmCall` event lands with the right token usage
//!   - the final assembled `AgentMessage` lands with the concatenated
//!     content
//!
//! This is the "smoke test" we couldn't run against a live LLM, run
//! against a mock instead.

#![cfg(test)]

use super::agent_loop::AgentLoop;
use super::providers::OpenAiChatProvider;
use super::ProviderRegistry;
use crate::session::SessionMap;
use async_trait::async_trait;
use council_core::{
    AgentSpec, Event, EventEnvelope, EventKind, ModelConfig, PromptConfig, ToolsConfig,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Process-wide async lock used to serialize tests that mutate
/// `OPENAI_API_KEY`.
fn env_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Acquire the async env lock.
async fn acquire_env_lock() -> tokio::sync::MutexGuard<'static, ()> {
    env_lock().lock().await
}

/// In-memory bus that records every published envelope so the test can
/// assert on the event sequence.
struct RecordingBus {
    events: Mutex<Vec<EventEnvelope>>,
}

impl RecordingBus {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }
}

fn event_type_name(k: &EventKind) -> &'static str {
    match k {
        EventKind::UserMessage { .. } => "user_message",
        EventKind::AgentMessage { .. } => "agent_message",
        EventKind::AgentMessageDelta { .. } => "agent_message_delta",
        EventKind::AgentThinking { .. } => "agent_thinking",
        EventKind::ToolCall { .. } => "tool_call",
        EventKind::ToolResult { .. } => "tool_result",
        EventKind::FileChange { .. } => "file_change",
        EventKind::AgentStatus { .. } => "agent_status",
        EventKind::LlmCall { .. } => "llm_call",
        EventKind::System { .. } => "system",
        EventKind::SessionCreated { .. } => "session_created",
        EventKind::SessionCompleted { .. } => "session_completed",
        EventKind::SessionCancelled { .. } => "session_cancelled",
        EventKind::Error { .. } => "error",
        EventKind::TaskCreated { .. } => "task_created",
        EventKind::TaskClaimed { .. } => "task_claimed",
        EventKind::TaskUpdated { .. } => "task_updated",
        EventKind::TaskCompleted { .. } => "task_completed",
        EventKind::TaskFailed { .. } => "task_failed",
        EventKind::TaskCancelled { .. } => "task_cancelled",
        EventKind::WorkflowStarted { .. } => "workflow_started",
        EventKind::WorkflowStageAssigned { .. } => "workflow_stage_assigned",
        EventKind::WorkflowStageChanged { .. } => "workflow_stage_changed",
        EventKind::WorkflowCompleted { .. } => "workflow_completed",
        EventKind::WorkflowFailed { .. } => "workflow_failed",
        EventKind::InterruptRequested { .. } => "interrupt_requested",
        EventKind::InterruptResolved { .. } => "interrupt_resolved",
        EventKind::ArtifactCreated { .. } => "artifact_created",
        EventKind::KnowledgeIndexed { .. } => "knowledge_indexed",
    }
}

#[async_trait]
impl crate::tools::Publisher for RecordingBus {
    async fn publish(&self, env: &EventEnvelope) -> anyhow::Result<()> {
        self.events.lock().unwrap().push(env.clone());
        Ok(())
    }
}

fn planner_spec() -> AgentSpec {
    AgentSpec {
        name: "planner".into(),
        subscribes: vec!["goal".into()],
        publishes: vec!["plan".into()],
        prompt: PromptConfig {
            system: "you are a planner".into(),
            template: None,
        },
        model: ModelConfig {
            provider: "openai".into(),
            name: "gpt-4o".into(),
            temperature: 0.0,
        },
        tools: ToolsConfig {
            allowed: BTreeSet::new(),
        },
        sandbox: None,
    }
}

fn sample_two_delta_stream() -> String {
    // The "Hello, mock." message broken into two text deltas.
    let chunks = vec![
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": "Hello" },
                "finish_reason": null
            }]
        }),
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": { "content": ", mock." },
                "finish_reason": "stop"
            }]
        }),
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [],
            "usage": { "prompt_tokens": 9, "completion_tokens": 2 }
        }),
    ];
    let mut s = String::new();
    for c in chunks {
        s.push_str(&format!("data: {}\n\n", c));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

#[tokio::test]
async fn agent_loop_emits_deltas_then_final_message_via_stream() {
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");

    // 1. Stand up the mock LLM.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_two_delta_stream()),
        )
        .mount(&server)
        .await;

    // 2. Build a registry that maps "openai" to the mock-URL provider.
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));

    // 3. Sanity: the registry can be looked up by the spec's provider name.
    assert!(registry.get("openai").is_some());

    // 4. We also need `load_config("openai")` to return a config with a
    //    non-empty API key, because the agent loop validates that. The
    //    provider's own `stream()` reads `OPENAI_API_KEY` directly.
    // (Env var is set at the top of the test, under env_lock.)

    // 5. Build the loop and run one trigger.
    let spec = planner_spec();
    let loop_ = AgentLoop::from_spec(spec, registry, vec![]).unwrap();
    let bus = RecordingBus::new();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::UserMessage {
            content: "say hello".into(),
        },
    );
    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .expect("loop ok");

    // 6. Inspect what the loop published.
    let events = bus.events.lock().unwrap().clone();
    let kinds: Vec<String> = events
        .iter()
        .map(|e| {
            let k = &e.event.kind;
            match k {
                EventKind::AgentMessageDelta { agent, .. } => {
                    format!("delta:{agent}")
                }
                EventKind::AgentMessage { agent, .. } => format!("msg:{agent}"),
                EventKind::LlmCall { agent, .. } => format!("llm:{agent}"),
                other => format!("other:{}", event_type_name(other)),
            }
        })
        .collect();

    // We expect at least 2 deltas, 1 llm call, 1 final agent_message.
    let delta_count = kinds.iter().filter(|k| k.starts_with("delta:")).count();
    let msg_count = kinds.iter().filter(|k| k.starts_with("msg:")).count();
    let llm_count = kinds.iter().filter(|k| k.starts_with("llm:")).count();
    assert!(
        delta_count >= 2,
        "expected at least 2 deltas, got {delta_count} (sequence: {kinds:?})"
    );
    assert_eq!(
        msg_count, 1,
        "expected exactly 1 final AgentMessage, got {msg_count} ({kinds:?})"
    );
    assert_eq!(llm_count, 1, "expected 1 LlmCall event ({kinds:?})");

    // 7. Deltas must go to `broadcast` (so downstream agents don't wake per token),
    //    while the final assembled AgentMessage goes to the agent's output channel (`plan`).
    let mut accumulated = String::new();
    for e in &events {
        if let EventKind::AgentMessageDelta { delta, .. } = &e.event.kind {
            assert_eq!(
                e.channel, "broadcast",
                "deltas should publish on broadcast, not output channel"
            );
            accumulated.push_str(delta);
        }
    }
    assert_eq!(accumulated, "Hello, mock.");

    // 8. The final AgentMessage must equal the concatenated deltas and land on `plan`.
    let final_env = events
        .iter()
        .find(|e| matches!(e.event.kind, EventKind::AgentMessage { .. }))
        .expect("a final AgentMessage");
    assert_eq!(final_env.channel, "plan");
    let final_msg = match &final_env.event.kind {
        EventKind::AgentMessage { content, .. } => content.clone(),
        _ => unreachable!(),
    };
    assert_eq!(final_msg, "Hello, mock.");

    // 9. The LlmCall event should carry the usage the mock returned.
    let llm = events
        .iter()
        .find_map(|e| match &e.event.kind {
            EventKind::LlmCall {
                prompt_tokens,
                completion_tokens,
                ..
            } => Some((*prompt_tokens, *completion_tokens)),
            _ => None,
        })
        .expect("an LlmCall event");
    assert_eq!(llm, (9, 2));
}

#[tokio::test]
async fn agent_loop_does_not_emit_message_event_when_response_is_tool_only() {
    // A tool-only response (no text) should emit no AgentMessage and
    // no deltas — just an LlmCall and the tool-call events. With an
    // empty tools list the loop will just record the assistant turn
    // (no tool execution) and EndTurn.
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let server = MockServer::start().await;
    let tool_call_body = {
        let chunks = vec![json!({
            "id": "chatcmpl-tool",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "no_such_tool", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })];
        let mut s = String::new();
        for c in chunks {
            s.push_str(&format!("data: {}\n\n", c));
        }
        s.push_str("data: [DONE]\n\n");
        s
    };
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(tool_call_body),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    // (OPENAI_API_KEY is set at the top of the test, under env_lock.)

    let spec = planner_spec();
    let loop_ = AgentLoop::from_spec(spec, registry, vec![]).unwrap();
    let bus = RecordingBus::new();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::UserMessage {
            content: "call a tool".into(),
        },
    );
    // We expect this to return Ok even with empty tools — the agent
    // records the turn and ends. (In a real run with tools available,
    // it would call the tool and then either continue or EndTurn.)
    let result = loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await;
    if let Err(ref e) = result {
        // Print the captured error events for debugging the failure
        // path — the second iteration's mock SSE body might not
        // serialize cleanly when wiremock re-uses the same body.
        let events = bus.events.lock().unwrap().clone();
        eprintln!("loop returned err: {e:?}");
        eprintln!("events captured:");
        for ev in &events {
            eprintln!("  - {} on {}", event_type_name(&ev.event.kind), ev.channel);
            if let EventKind::Error { message, .. } = &ev.event.kind {
                eprintln!("      error message: {message}");
            }
        }
    }
    assert!(
        result.is_ok(),
        "loop should handle tool-only response: {result:?}"
    );

    // 0 AgentMessage deltas, 0 AgentMessage, at least 1 LlmCall.
    // (The loop iterates to MAX_ITERATIONS because the unknown tool
    // keeps being requested and there's no way to satisfy it; we don't
    // pin the exact count, just verify the no-text invariants.)
    let events = bus.events.lock().unwrap().clone();
    let delta_count = events
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::AgentMessageDelta { .. }))
        .count();
    let msg_count = events
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::AgentMessage { .. }))
        .count();
    let llm_count = events
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::LlmCall { .. }))
        .count();
    assert_eq!(delta_count, 0, "no text → no deltas");
    assert_eq!(msg_count, 0, "no text → no AgentMessage");
    assert!(
        llm_count >= 1,
        "expected at least one LlmCall (got {llm_count})"
    );
}

#[tokio::test]
async fn agent_loop_aborts_mid_stream_when_cancel_is_signalled() {
    // The wiremock response is delayed via `set_delay`, so the agent
    // spends time waiting on the response body. We cancel during
    // that wait and verify the loop exits with a SessionCancelled
    // event (and no final AgentMessage).
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");

    let server = MockServer::start().await;
    let body = sample_two_delta_stream();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_delay(std::time::Duration::from_millis(500))
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let spec = planner_spec();
    let loop_ = AgentLoop::from_spec(spec, registry, vec![]).unwrap();
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<EventEnvelope>::new()));
    struct SharedBus {
        events: std::sync::Arc<std::sync::Mutex<Vec<EventEnvelope>>>,
    }
    #[async_trait]
    impl crate::tools::Publisher for SharedBus {
        async fn publish(&self, env: &EventEnvelope) -> anyhow::Result<()> {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(env.clone());
            Ok(())
        }
    }
    let bus = SharedBus {
        events: events.clone(),
    };
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::UserMessage {
            content: "long task".into(),
        },
    );
    let cancel = std::sync::Arc::new(tokio::sync::Notify::new());
    let cancel_clone = cancel.clone();
    let handle = tokio::spawn(async move {
        loop_
            .run_once(&trigger, &bus, &cancel_clone, &SessionMap::new())
            .await
    });
    // Give the agent time to enter `stream.next().await`, then cancel.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    cancel.notify_one();
    let result = handle.await.expect("task didn't panic");
    assert!(result.is_ok(), "cancel should not be an error: {result:?}");

    let events = events.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let cancel_event = events
        .iter()
        .find(|e| matches!(e.event.kind, EventKind::SessionCancelled { .. }));
    let final_msg = events
        .iter()
        .find(|e| matches!(e.event.kind, EventKind::AgentMessage { .. }));
    assert!(
        cancel_event.is_some(),
        "expected SessionCancelled; events: {:?}",
        events
            .iter()
            .map(|e| event_type_name(&e.event.kind))
            .collect::<Vec<_>>()
    );
    assert!(final_msg.is_none(), "no final AgentMessage on cancel");
}

#[tokio::test]
async fn agent_loop_aborts_between_iterations_when_cancel_precedes_run() {
    // Cancel is signalled BEFORE the loop starts; the iteration
    // boundary check should catch it and the loop should exit before
    // any LLM call.
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_two_delta_stream()),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let spec = planner_spec();
    let loop_ = AgentLoop::from_spec(spec, registry, vec![]).unwrap();

    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<EventEnvelope>::new()));
    struct SharedBus {
        events: std::sync::Arc<std::sync::Mutex<Vec<EventEnvelope>>>,
    }
    #[async_trait]
    impl crate::tools::Publisher for SharedBus {
        async fn publish(&self, env: &EventEnvelope) -> anyhow::Result<()> {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(env.clone());
            Ok(())
        }
    }
    let bus = SharedBus {
        events: events.clone(),
    };
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::UserMessage {
            content: "shouldn't even start".into(),
        },
    );
    let cancel = std::sync::Arc::new(tokio::sync::Notify::new());
    // Pre-cancel before the loop runs.
    cancel.notify_one();

    let result = loop_
        .run_once(&trigger, &bus, &cancel, &SessionMap::new())
        .await;
    assert!(result.is_ok());

    let events = events.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let llm_count = events
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::LlmCall { .. }))
        .count();
    let cancel_event = events
        .iter()
        .find(|e| matches!(e.event.kind, EventKind::SessionCancelled { .. }));
    assert_eq!(llm_count, 0, "pre-cancelled loop should never call the LLM");
    assert!(cancel_event.is_some(), "expected SessionCancelled");
}

#[tokio::test]
async fn agent_loop_renders_agent_message_handoff_and_template() {
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_two_delta_stream()),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));

    let mut spec = planner_spec();
    spec.name = "designer".into();
    spec.subscribes = vec!["plan".into()];
    spec.publishes = vec!["spec".into()];
    spec.prompt.template = Some("Session {{session_id}}\n---\n{{content}}".into());

    let loop_ = AgentLoop::from_spec(spec, registry, vec![]).unwrap();
    let bus = RecordingBus::new();
    let sid = uuid::Uuid::new_v4();
    let trigger = Event::new(
        sid,
        EventKind::AgentMessage {
            agent: "planner".into(),
            content: "step 1".into(),
        },
    );
    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .expect("handoff loop ok");

    let reqs = server.received_requests().await.expect("requests");
    assert_eq!(reqs.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).expect("json body");
    let user_msg = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .expect("user message");
    let content = user_msg["content"].as_str().unwrap();
    assert!(
        content.contains("[from planner]\nstep 1"),
        "expected agent handoff content, got: {content}"
    );
    assert!(
        content.contains(&format!("Session {sid}")),
        "expected template substitution, got: {content}"
    );
}

#[tokio::test]
async fn agent_loop_run_once_with_provider_uses_swapped_provider_and_model() {
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");

    let default_server = MockServer::start().await;
    let swapped_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_two_delta_stream()),
        )
        .mount(&swapped_server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(
        default_server.uri(),
    )));

    let spec = planner_spec();
    let loop_ = AgentLoop::from_spec(spec, registry, vec![]).unwrap();
    let swapped_provider: Arc<dyn super::LlmProvider> =
        Arc::new(OpenAiChatProvider::with_base_url(swapped_server.uri()));

    let bus = RecordingBus::new();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::UserMessage {
            content: "after swap".into(),
        },
    );
    loop_
        .run_once_with_provider(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
            swapped_provider,
            "swapped-model-v2".into(),
        )
        .await
        .expect("swapped provider ok");

    assert_eq!(
        default_server.received_requests().await.unwrap().len(),
        0,
        "default server must not be called after swap"
    );
    let swapped_reqs = swapped_server.received_requests().await.unwrap();
    assert_eq!(swapped_reqs.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&swapped_reqs[0].body).unwrap();
    assert_eq!(body["model"], "swapped-model-v2");

    let events = bus.events.lock().unwrap().clone();
    let llm_model = events
        .iter()
        .find_map(|e| match &e.event.kind {
            EventKind::LlmCall { model, .. } => Some(model.clone()),
            _ => None,
        })
        .expect("LlmCall event");
    assert_eq!(llm_model, "swapped-model-v2");
}

#[tokio::test]
async fn workflow_stage_assigned_populates_tool_context_project_and_run_id() {
    use council_core::{Tool, ToolContext, ToolOutput, WorkflowStage};
    use std::path::PathBuf;

    type CapturedIds = Option<(Option<uuid::Uuid>, Option<uuid::Uuid>, Option<PathBuf>)>;

    struct CaptureCtxTool {
        captured: Arc<Mutex<CapturedIds>>,
    }

    #[async_trait]
    impl Tool for CaptureCtxTool {
        fn name(&self) -> &str {
            "capture_ctx"
        }
        fn description(&self) -> &str {
            "Capture ToolContext project_id, run_id, and workspace_root."
        }
        fn schema(&self) -> serde_json::Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolOutput {
            *self.captured.lock().unwrap() =
                Some((ctx.project_id, ctx.run_id, ctx.workspace_root.clone()));
            Ok(json!({ "ok": true }))
        }
    }

    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");

    let server = MockServer::start().await;
    let tool_call_body = {
        let chunk = json!({
            "id": "chatcmpl-ctx",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_ctx",
                        "type": "function",
                        "function": { "name": "capture_ctx", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        });
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    };

    // First LLM request triggers `capture_ctx`; second concludes the turn.
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(tool_call_body),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_two_delta_stream()),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));

    let captured = Arc::new(Mutex::new(None));
    let mut spec = planner_spec();
    spec.name = "market_researcher".into();
    spec.subscribes = vec!["stage:market_research".into()];
    spec.publishes = vec!["workflow".into()];
    spec.tools.allowed.insert("capture_ctx".into());

    let loop_ = AgentLoop::from_spec(
        spec,
        registry,
        vec![Arc::new(CaptureCtxTool {
            captured: captured.clone(),
        })],
    )
    .unwrap();

    let project_id = uuid::Uuid::new_v4();
    let run_id = uuid::Uuid::new_v4();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::WorkflowStageAssigned {
            run_id,
            project_id,
            stage: WorkflowStage::BackendDev,
            input: json!({
                "idea": "AI audit explorer",
                "workspace_root": "/tmp/worktree-be"
            }),
        },
    );
    let bus = RecordingBus::new();
    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .expect("workflow stage loop ok");

    assert_eq!(
        *captured.lock().unwrap(),
        Some((
            Some(project_id),
            Some(run_id),
            Some(PathBuf::from("/tmp/worktree-be"))
        ))
    );
}
/// Bus that records workflow commands alongside events.
struct CommandRecordingBus {
    events: Mutex<Vec<EventEnvelope>>,
    commands: Mutex<Vec<council_core::WorkflowCommandEnvelope>>,
}

#[async_trait]
impl crate::tools::Publisher for CommandRecordingBus {
    async fn publish(&self, env: &EventEnvelope) -> anyhow::Result<()> {
        self.events.lock().unwrap().push(env.clone());
        Ok(())
    }

    async fn publish_workflow_command(
        &self,
        env: &council_core::WorkflowCommandEnvelope,
    ) -> anyhow::Result<()> {
        self.commands.lock().unwrap().push(env.clone());
        Ok(())
    }
}

#[tokio::test]
async fn stage_agent_that_never_calls_complete_stage_is_nudged_then_failed() {
    // Regression: a stage agent whose turn ends without a (valid)
    // `complete_stage` call used to return silently, leaving the run
    // `running` forever. It must be re-prompted, then fail the stage.
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_two_delta_stream()),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let loop_ = AgentLoop::from_spec(planner_spec(), registry, vec![]).unwrap();
    let bus = CommandRecordingBus {
        events: Mutex::new(Vec::new()),
        commands: Mutex::new(Vec::new()),
    };
    let run_id = uuid::Uuid::new_v4();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::WorkflowStageAssigned {
            run_id,
            project_id: uuid::Uuid::new_v4(),
            stage: council_core::WorkflowStage::MarketResearch,
            input: json!({ "idea": "CRM" }),
        },
    );

    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .expect("loop returns Ok after failing the stage");

    let events = bus.events.lock().unwrap().clone();
    let llm_calls = events
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::LlmCall { .. }))
        .count();
    assert_eq!(llm_calls, 3, "initial turn + 2 nudges");

    let commands = bus.commands.lock().unwrap().clone();
    assert_eq!(commands.len(), 1, "exactly one FailStage command");
    match &commands[0].command {
        council_core::WorkflowCommand::FailStage {
            run_id: got, stage, ..
        } => {
            assert_eq!(*got, run_id);
            assert_eq!(*stage, council_core::WorkflowStage::MarketResearch);
        }
        other => panic!("expected FailStage, got {other:?}"),
    }
}

#[tokio::test]
async fn non_stage_agent_ending_turn_is_not_nudged() {
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_two_delta_stream()),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let loop_ = AgentLoop::from_spec(planner_spec(), registry, vec![]).unwrap();
    let bus = CommandRecordingBus {
        events: Mutex::new(Vec::new()),
        commands: Mutex::new(Vec::new()),
    };
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::UserMessage {
            content: "hi".into(),
        },
    );
    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .unwrap();

    let llm_calls = bus
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::LlmCall { .. }))
        .count();
    assert_eq!(llm_calls, 1);
    assert!(bus.commands.lock().unwrap().is_empty());
}

/// Sets the iteration budget for one test and always restores the defaults,
/// even when an assertion panics. Hold the env lock while it is alive.
struct BudgetEnv;

impl BudgetEnv {
    fn set(window: usize, extensions: usize) -> Self {
        std::env::set_var("COUNCIL_MAX_ITERATIONS", window.to_string());
        std::env::set_var("COUNCIL_MAX_BUDGET_EXTENSIONS", extensions.to_string());
        Self
    }
}

impl Drop for BudgetEnv {
    fn drop(&mut self) {
        std::env::remove_var("COUNCIL_MAX_ITERATIONS");
        std::env::remove_var("COUNCIL_MAX_BUDGET_EXTENSIONS");
    }
}

/// Build a wiremock SSE body that always answers with one tool call.
fn always_tool_call_body() -> String {
    tool_call_body("no_such_tool")
}

/// Build a wiremock SSE body that answers with one call to `tool`.
fn tool_call_body(tool: &str) -> String {
    let chunks = vec![json!({
        "id": "chatcmpl-tool",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "gpt-4o",
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": tool, "arguments": "{}" }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    })];
    let mut s = String::new();
    for c in chunks {
        s.push_str(&format!("data: {}\n\n", c));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

#[tokio::test]
async fn stage_agent_that_exhausts_the_iteration_budget_fails_the_stage() {
    // Regression: an agent that keeps making tool calls burns the whole
    // iteration budget and falls out of the loop. It never calls
    // `complete_stage`, so the engine waited forever for a report that
    // could not arrive and the run stayed `running`. Extended windows only
    // move the ceiling; at the ceiling the stage must still be reported.
    let _env = acquire_env_lock().await;
    let _budget = BudgetEnv::set(4, 2);
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(always_tool_call_body()),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let loop_ = AgentLoop::from_spec(planner_spec(), registry, vec![]).unwrap();
    let bus = CommandRecordingBus {
        events: Mutex::new(Vec::new()),
        commands: Mutex::new(Vec::new()),
    };
    let run_id = uuid::Uuid::new_v4();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::WorkflowStageAssigned {
            run_id,
            project_id: uuid::Uuid::new_v4(),
            stage: council_core::WorkflowStage::BackendDev,
            input: json!({ "idea": "CRM" }),
        },
    );

    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .expect("loop returns Ok after failing the stage");

    let llm_calls = bus
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::LlmCall { .. }))
        .count();
    assert_eq!(
        llm_calls, 12,
        "a window of 4 extended twice is a ceiling of 12 rounds"
    );

    let commands = bus.commands.lock().unwrap().clone();
    assert_eq!(commands.len(), 1, "exactly one FailStage command");
    match &commands[0].command {
        council_core::WorkflowCommand::FailStage {
            run_id: got,
            stage,
            error,
            ..
        } => {
            assert_eq!(*got, run_id);
            assert_eq!(*stage, council_core::WorkflowStage::BackendDev);
            assert!(
                error.contains("MAX_ITERATIONS"),
                "error names the cause: {error}"
            );
        }
        other => panic!("expected FailStage, got {other:?}"),
    }
}

#[tokio::test]
async fn stage_agent_whose_provider_call_fails_fails_the_stage() {
    // Regression: a provider error ended the agent's turn without a
    // report. The engine was left waiting for a stage completion that
    // could not arrive.
    let _env = acquire_env_lock().await;
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let loop_ = AgentLoop::from_spec(planner_spec(), registry, vec![]).unwrap();
    let bus = CommandRecordingBus {
        events: Mutex::new(Vec::new()),
        commands: Mutex::new(Vec::new()),
    };
    let run_id = uuid::Uuid::new_v4();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::WorkflowStageAssigned {
            run_id,
            project_id: uuid::Uuid::new_v4(),
            stage: council_core::WorkflowStage::FrontendDev,
            input: json!({ "idea": "CRM" }),
        },
    );

    let outcome = loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await;
    assert!(
        outcome.is_err(),
        "the provider error surfaces to the caller"
    );

    let commands = bus.commands.lock().unwrap().clone();
    assert_eq!(commands.len(), 1, "exactly one FailStage command");
    match &commands[0].command {
        council_core::WorkflowCommand::FailStage {
            run_id: got,
            stage,
            error,
            ..
        } => {
            assert_eq!(*got, run_id);
            assert_eq!(*stage, council_core::WorkflowStage::FrontendDev);
            assert!(
                error.contains("llm stream failed"),
                "error names the cause: {error}"
            );
        }
        other => panic!("expected FailStage, got {other:?}"),
    }
}

#[tokio::test]
async fn stage_agent_is_told_to_wrap_up_before_its_budget_runs_out() {
    // An agent that keeps making tool calls — fixing one more error,
    // re-running one more check — never reaches `complete_stage`, and the
    // stage dies with the budget instead of a report. The loop warns it
    // before the budget is gone.
    let _env = acquire_env_lock().await;
    let _budget = BudgetEnv::set(6, 0);
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(always_tool_call_body()),
        )
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let loop_ = AgentLoop::from_spec(planner_spec(), registry, vec![]).unwrap();
    let bus = CommandRecordingBus {
        events: Mutex::new(Vec::new()),
        commands: Mutex::new(Vec::new()),
    };
    let run_id = uuid::Uuid::new_v4();
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::WorkflowStageAssigned {
            run_id,
            project_id: uuid::Uuid::new_v4(),
            stage: council_core::WorkflowStage::FrontendDev,
            input: json!({ "idea": "CRM" }),
        },
    );

    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .expect("loop returns Ok after failing the stage");

    let events = bus.events.lock().unwrap().clone();
    let wrap_up = events.iter().any(|e| match &e.event.kind {
        EventKind::System { message } => message.contains("wrap up"),
        _ => false,
    });
    assert!(wrap_up, "the agent was warned to wrap up");

    let llm_calls = events
        .iter()
        .filter(|e| matches!(e.event.kind, EventKind::LlmCall { .. }))
        .count();
    assert_eq!(llm_calls, 6, "the configured budget was used");

    let commands = bus.commands.lock().unwrap().clone();
    assert_eq!(commands.len(), 1, "exactly one FailStage command");
}

#[tokio::test]
async fn stage_agent_that_needs_more_than_one_budget_window_is_not_failed() {
    // The point of the soft window: an agent that is making progress but needs
    // more rounds than the base budget must be left to finish, not wrapped up
    // or failed. Here it spends 7 rounds on tool calls with a window of 3,
    // then reports.
    use council_core::{Tool, ToolContext, ToolOutput};

    struct StubCompleteStage {
        called: Arc<Mutex<bool>>,
    }

    #[async_trait]
    impl Tool for StubCompleteStage {
        fn name(&self) -> &str {
            "complete_stage"
        }
        fn description(&self) -> &str {
            "Report the stage."
        }
        fn schema(&self) -> serde_json::Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
            *self.called.lock().unwrap() = true;
            Ok(json!({ "submitted": true }))
        }
    }

    let _env = acquire_env_lock().await;
    let _budget = BudgetEnv::set(3, 4);
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let server = MockServer::start().await;
    let sse = |body: String| {
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(body)
    };
    // Mocks match in mount order: seven busy rounds, then the report, then
    // a closing message once the stage is settled.
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(always_tool_call_body()))
        .up_to_n_times(7)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(tool_call_body("complete_stage")))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(sample_two_delta_stream()))
        .mount(&server)
        .await;

    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(OpenAiChatProvider::with_base_url(server.uri())));
    let called = Arc::new(Mutex::new(false));
    let loop_ = AgentLoop::from_spec(
        planner_spec(),
        registry,
        vec![Arc::new(StubCompleteStage {
            called: called.clone(),
        })],
    )
    .unwrap();
    let bus = CommandRecordingBus {
        events: Mutex::new(Vec::new()),
        commands: Mutex::new(Vec::new()),
    };
    let trigger = Event::new(
        uuid::Uuid::new_v4(),
        EventKind::WorkflowStageAssigned {
            run_id: uuid::Uuid::new_v4(),
            project_id: uuid::Uuid::new_v4(),
            stage: council_core::WorkflowStage::BackendDev,
            input: json!({ "idea": "CRM" }),
        },
    );

    loop_
        .run_once(
            &trigger,
            &bus,
            &tokio::sync::Notify::new(),
            &SessionMap::new(),
        )
        .await
        .expect("a long stage that reports is a success");

    assert!(*called.lock().unwrap(), "the agent got to report");
    assert!(
        bus.commands.lock().unwrap().is_empty(),
        "running past the base budget must not fail the stage"
    );

    let events = bus.events.lock().unwrap().clone();
    let system = |needle: &str| {
        events.iter().any(|e| match &e.event.kind {
            EventKind::System { message } => message.contains(needle),
            _ => false,
        })
    };
    assert!(
        system("still working"),
        "the operator is told the stage is alive"
    );
    assert!(
        !system("wrap up"),
        "an agent inside the extended budget is not told to wrap up"
    );
}

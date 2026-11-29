//! Mock-server tests for the streaming LLM providers.
//!
//! We can't hit real LLM APIs in CI, so these tests stand up a tiny
//! `wiremock` server, point an `OpenAiChatProvider` at it, drive
//! `stream()`, and assert that:
//!   - the Text chunks arrive in order and concatenate to the expected body
//!   - the final Done carries the right tool_calls + token usage
//!   - HTTP errors are surfaced as `LlmError::Provider`
//!
//! The mock server is the "real" SSE wire format from OpenAI's docs, so
//! the test catches any drift in the parser.

#![cfg(test)]

use super::providers::{OpenAiChatProvider, OpenAiResponsesProvider};
use super::{
    ChatMessage, ChatRole, CompletionRequest, LlmError, LlmProvider, StopReason, StreamChunk,
    ToolSpec,
};
use futures::StreamExt;
use serde_json::json;
use std::collections::HashMap;
use std::env;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_request() -> CompletionRequest {
    CompletionRequest {
        model: "gpt-4o".into(),
        system: "You are a test.".into(),
        messages: vec![ChatMessage {
            role: ChatRole::User,
            content: "Say hello world".into(),
            tool_call_id: None,
            tool_calls: None,
        }],
        temperature: 0.0,
        tools: vec![],
    }
}

/// Set OPENAI_API_KEY for the duration of one test body. We restore
/// the previous value on drop so tests don't pollute each other or the
/// wider process env.
struct ApiKeyGuard(Option<String>);
impl ApiKeyGuard {
    fn new(v: &str) -> Self {
        let prev = env::var("OPENAI_API_KEY").ok();
        env::set_var("OPENAI_API_KEY", v);
        Self(prev)
    }
}
impl Drop for ApiKeyGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => env::set_var("OPENAI_API_KEY", v),
            None => env::remove_var("OPENAI_API_KEY"),
        }
    }
}

/// Minimal valid OpenAI Chat streaming response, two text deltas + DONE.
fn sample_text_stream() -> String {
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
                "delta": { "content": ", world" },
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
                "delta": {},
                "finish_reason": "stop"
            }]
        }),
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [],
            "usage": { "prompt_tokens": 7, "completion_tokens": 4 }
        }),
    ];
    let mut s = String::new();
    for c in chunks {
        s.push_str(&format!("data: {}\n\n", c));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

/// Sample stream with a tool call arriving alongside text.
fn sample_tool_call_stream() -> String {
    let chunks = vec![
        json!({
            "id": "chatcmpl-2",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": "Let me check" },
                "finish_reason": null
            }]
        }),
        json!({
            "id": "chatcmpl-2",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_abc",
                        "type": "function",
                        "function": { "name": "read_file", "arguments": "{\"path\":" }
                    }]
                },
                "finish_reason": null
            }]
        }),
        json!({
            "id": "chatcmpl-2",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "function": { "arguments": "\"/tmp/x.txt\"}" }
                    }]
                },
                "finish_reason": null
            }]
        }),
        json!({
            "id": "chatcmpl-2",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "tool_calls"
            }]
        }),
    ];
    let mut s = String::new();
    for c in chunks {
        s.push_str(&format!("data: {}\n\n", c));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

async fn collect_chunks(
    s: impl futures::Stream<Item = Result<StreamChunk, LlmError>>,
) -> Vec<StreamChunk> {
    let mut out = Vec::new();
    let mut s = std::pin::pin!(s);
    while let Some(c) = s.next().await {
        out.push(c.unwrap());
    }
    out
}

#[tokio::test]
async fn openai_chat_stream_emits_text_deltas_in_order() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", "Bearer sk-test"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_text_stream()),
        )
        .mount(&server)
        .await;

    let provider = OpenAiChatProvider::with_base_url(server.uri());
    let _guard = ApiKeyGuard::new("sk-test");
    let chunks = collect_chunks(provider.stream(make_request())).await;
    let texts: Vec<String> = chunks
        .iter()
        .filter_map(|c| match c {
            StreamChunk::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["Hello", ", world"]);
    let done = chunks
        .iter()
        .find(|c| matches!(c, StreamChunk::Done { .. }))
        .expect("expected a Done chunk");
    match done {
        StreamChunk::Done {
            content,
            prompt_tokens,
            completion_tokens,
            stop_reason,
            ..
        } => {
            assert_eq!(content.as_deref(), Some("Hello, world"));
            assert_eq!(*prompt_tokens, 7);
            assert_eq!(*completion_tokens, 4);
            assert_eq!(*stop_reason, StopReason::EndTurn);
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn openai_chat_stream_stitches_tool_call_arguments() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_tool_call_stream()),
        )
        .mount(&server)
        .await;

    let provider = OpenAiChatProvider::with_base_url(server.uri());
    let _guard = ApiKeyGuard::new("sk-test");
    let chunks = collect_chunks(provider.stream(make_request())).await;
    let done = chunks
        .iter()
        .find(|c| matches!(c, StreamChunk::Done { .. }))
        .expect("expected a Done chunk");
    match done {
        StreamChunk::Done {
            content,
            tool_calls,
            stop_reason,
            ..
        } => {
            assert_eq!(content.as_deref(), Some("Let me check"));
            assert_eq!(tool_calls.len(), 1);
            assert_eq!(tool_calls[0].name, "read_file");
            assert_eq!(tool_calls[0].id, "call_abc");
            assert_eq!(tool_calls[0].arguments, json!({ "path": "/tmp/x.txt" }));
            assert_eq!(*stop_reason, StopReason::ToolUse);
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn openai_chat_stream_surfaces_http_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
        .mount(&server)
        .await;

    let provider = OpenAiChatProvider::with_base_url(server.uri());
    let _guard = ApiKeyGuard::new("sk-test");
    let mut s = std::pin::pin!(provider.stream(make_request()));
    let mut got_err = false;
    while let Some(c) = s.next().await {
        if let Err(LlmError::Provider(msg)) = c {
            assert!(msg.contains("401"), "expected 401 in error, got: {msg}");
            got_err = true;
        }
    }
    assert!(got_err, "expected a Provider error containing 401");
}

#[test]
fn tool_spec_is_serializable() {
    // Smoke test: the ToolSpec used in real requests still serializes to
    // the shape OpenAI expects (we only construct it for the request
    // body; this guards against accidental field renames).
    let spec = ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    };
    let mut map: HashMap<&str, &str> = HashMap::new();
    map.insert("name", &spec.name);
    let v = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["name"], "read_file");
    assert_eq!(v["description"], "Read a file");
}

/// A Responses-API stream that calls a tool, in the exact shape the API
/// (and MiniMax) sends it: the argument deltas carry `item_id`, not
/// `call_id`.
fn sample_responses_tool_call_stream() -> String {
    let events = vec![
        json!({
            "type": "response.output_text.delta",
            "delta": "Let me write that file.",
        }),
        json!({
            "type": "response.output_item.added",
            "output_index": 1,
            "item": {
                "id": "item_fc_0",
                "type": "function_call",
                "status": "in_progress",
                "call_id": "call_abc",
                "name": "write_file",
                "arguments": ""
            }
        }),
        json!({
            "type": "response.function_call_arguments.delta",
            "output_index": 1,
            "item_id": "item_fc_0",
            "delta": "{\"path\":\"hello.txt\""
        }),
        json!({
            "type": "response.function_call_arguments.delta",
            "output_index": 1,
            "item_id": "item_fc_0",
            "delta": ",\"content\":\"hi\"}"
        }),
        json!({
            "type": "response.function_call_arguments.done",
            "output_index": 1,
            "item_id": "item_fc_0",
            "name": "write_file",
            "arguments": "{\"path\":\"hello.txt\",\"content\":\"hi\"}"
        }),
        json!({
            "type": "response.output_item.done",
            "output_index": 1,
            "item": {
                "id": "item_fc_0",
                "type": "function_call",
                "status": "completed",
                "call_id": "call_abc",
                "name": "write_file",
                "arguments": "{\"path\":\"hello.txt\",\"content\":\"hi\"}"
            }
        }),
        json!({
            "type": "response.completed",
            "response": {
                "output": [{
                    "id": "item_fc_0",
                    "type": "function_call",
                    "call_id": "call_abc",
                    "name": "write_file",
                    "arguments": "{\"path\":\"hello.txt\",\"content\":\"hi\"}"
                }],
                "usage": { "input_tokens": 11, "output_tokens": 6 }
            }
        }),
    ];
    let mut s = String::new();
    for e in events {
        s.push_str(&format!("data: {}\n\n", e));
    }
    s
}

#[tokio::test]
async fn openai_responses_stream_stitches_tool_call_arguments_by_item_id() {
    // Regression: the argument deltas were looked up by `call_id`, but the
    // Responses API labels them with `item_id`. Every tool call therefore
    // arrived with null arguments and failed at the tool.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("authorization", "Bearer sk-test"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sample_responses_tool_call_stream()),
        )
        .mount(&server)
        .await;

    let provider = OpenAiResponsesProvider::with_base_url(server.uri());
    let _guard = ApiKeyGuard::new("sk-test");
    let chunks = collect_chunks(provider.stream(make_request())).await;
    let done = chunks
        .iter()
        .find(|c| matches!(c, StreamChunk::Done { .. }))
        .expect("expected a Done chunk");
    match done {
        StreamChunk::Done {
            content,
            tool_calls,
            prompt_tokens,
            completion_tokens,
            stop_reason,
        } => {
            assert_eq!(content.as_deref(), Some("Let me write that file."));
            assert_eq!(*prompt_tokens, 11);
            assert_eq!(*completion_tokens, 6);
            assert_eq!(*stop_reason, StopReason::ToolUse);
            assert_eq!(tool_calls.len(), 1, "one tool call");
            let call = &tool_calls[0];
            assert_eq!(call.name, "write_file");
            assert_eq!(call.id, "call_abc", "the call id is echoed back");
            assert_eq!(call.arguments["path"], json!("hello.txt"));
            assert_eq!(call.arguments["content"], json!("hi"));
        }
        _ => unreachable!(),
    }
}

/// Serve one HTTP response as a chunked SSE stream, sleeping `gap` before
/// each chunk. Returns the base URL. wiremock cannot trickle a body, so this
/// is a bare TCP server.
async fn serve_slow_sse(chunks: Vec<String>, gap: std::time::Duration) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        // Read the request headers; the body is irrelevant to this server.
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                    transfer-encoding: chunked\r\n\r\n";
        if sock.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        for chunk in chunks {
            tokio::time::sleep(gap).await;
            let framed = format!("{:x}\r\n{chunk}\r\n", chunk.len());
            if sock.write_all(framed.as_bytes()).await.is_err() {
                return;
            }
        }
        let _ = sock.write_all(b"0\r\n\r\n").await;
    });
    format!("http://{addr}")
}

/// Restores `COUNCIL_LLM_READ_TIMEOUT_SECS` on drop.
struct ReadTimeoutGuard;
impl ReadTimeoutGuard {
    fn set(secs: u64) -> Self {
        env::set_var("COUNCIL_LLM_READ_TIMEOUT_SECS", secs.to_string());
        Self
    }
}
impl Drop for ReadTimeoutGuard {
    fn drop(&mut self) {
        env::remove_var("COUNCIL_LLM_READ_TIMEOUT_SECS");
    }
}

#[tokio::test]
async fn a_stream_longer_than_the_read_timeout_survives_while_it_keeps_producing() {
    // Regression: the provider client had a 120 s *total* deadline, which cut
    // off any long streamed answer mid-flight. The agent then reported a
    // failed stage and the run died for being slow. The limit is now on
    // silence, not on total time.
    let events: Vec<String> = sample_text_stream()
        .split("\n\n")
        .filter(|e| !e.trim().is_empty())
        .map(|e| format!("{e}\n\n"))
        .collect();
    assert!(
        events.len() >= 3,
        "need several events to stretch the stream"
    );

    let gap = std::time::Duration::from_millis(600);
    let read_timeout_secs = 1;
    let _timeout = ReadTimeoutGuard::set(read_timeout_secs);
    let base = serve_slow_sse(events.clone(), gap).await;
    let provider = OpenAiChatProvider::with_base_url(base);
    let _guard = ApiKeyGuard::new("sk-test");

    let started = std::time::Instant::now();
    let mut text = String::new();
    let mut done = false;
    let mut s = std::pin::pin!(provider.stream(make_request()));
    while let Some(chunk) = s.next().await {
        match chunk.expect("a live stream is not an error") {
            StreamChunk::Text(t) => text.push_str(&t),
            StreamChunk::Done { .. } => done = true,
        }
    }

    assert!(
        started.elapsed() > std::time::Duration::from_secs(read_timeout_secs),
        "the stream must outlast the timeout for this test to prove anything"
    );
    assert!(done, "the stream ran to completion");
    assert_eq!(text, "Hello, world");
}

#[tokio::test]
async fn a_stream_that_goes_silent_is_abandoned_after_the_read_timeout() {
    // The idle limit still protects against a connection that hangs.
    let _timeout = ReadTimeoutGuard::set(1);
    let base = serve_slow_sse(
        vec!["data: {}\n\n".to_string()],
        std::time::Duration::from_secs(30),
    )
    .await;
    let provider = OpenAiChatProvider::with_base_url(base);
    let _guard = ApiKeyGuard::new("sk-test");

    let started = std::time::Instant::now();
    let mut s = std::pin::pin!(provider.stream(make_request()));
    let mut errored = false;
    while let Some(chunk) = s.next().await {
        if chunk.is_err() {
            errored = true;
        }
    }
    assert!(errored, "a silent stream must surface an error");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "it must give up near the read timeout, not wait out the server"
    );
}

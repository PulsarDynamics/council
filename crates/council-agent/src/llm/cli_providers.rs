//! Subscription-backed CLI LLM providers (`claude-cli` and `codex-cli`).
//!
//! Instead of calling HTTP APIs with `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`,
//! these providers spawn the local `claude` (Claude Code) or `codex` (OpenAI
//! Codex) CLI in non-interactive mode so operators can use their existing
//! Claude Pro/Max/Team or ChatGPT Plus/Pro/Team subscription logins.
//!
//! Built-in CLI tools inside `claude`/`codex` are disabled (`--tools ""` /
//! `-s read-only`) and Council's own tools are exposed through a structured
//! `<tool_call>` protocol so all 35 Council tools (worktree-jailed file/git
//! ops, Docker `SandboxRunner`, Qdrant `kb_*`, workflow artifacts, task board)
//! work identically across API and CLI providers.

use std::process::Stdio;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use super::{
    ChatMessage, ChatRole, CompletionRequest, CompletionResponse, CompletionStream, LlmError,
    LlmProvider, ProviderKind, StopReason, StreamChunk, ToolCall, ToolSpec,
};

/// Default model used by [`ClaudeCliProvider`] (Claude Sonnet 5.5).
pub const DEFAULT_CLAUDE_CLI_MODEL: &str = "claude-sonnet-5-5";
/// Default model used by [`CodexCliProvider`] (GPT-5.5).
pub const DEFAULT_CODEX_CLI_MODEL: &str = "gpt-5.5";

const TOOL_CALL_OPEN: &str = "<tool_call>";
const TOOL_CALL_CLOSE: &str = "</tool_call>";

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// Build the combined system prompt including Council's `<tool_call>` protocol
/// when `tools` is non-empty.
pub fn build_cli_system_prompt(system: &str, tools: &[ToolSpec]) -> String {
    if tools.is_empty() {
        return system.to_string();
    }

    let specs: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();
    let specs_json = serde_json::to_string_pretty(&specs).unwrap_or_else(|_| "[]".to_string());

    format!(
        "{system}\n\n\
         ## Council Tool-Calling Protocol\n\
         You are running as a Council agent. Do NOT attempt to invoke external built-in CLI tools.\n\
         Instead, you have access to these Council tools:\n\
         {specs_json}\n\n\
         Whenever you want to call one or more tools, output each call inside a `{TOOL_CALL_OPEN}` XML block containing valid JSON with `\"name\"` and `\"arguments\"`:\n\
         {TOOL_CALL_OPEN}\n\
         {{\"name\": \"tool_name\", \"arguments\": {{\"key\": \"value\"}}}}\n\
         {TOOL_CALL_CLOSE}\n\n\
         Rules:\n\
         - You may emit brief reasoning prose before `{TOOL_CALL_OPEN}` blocks, or emit only `{TOOL_CALL_OPEN}` blocks.\n\
         - Stop immediately after emitting your `{TOOL_CALL_OPEN}` block(s) and wait for the `[Tool Result]` turn.\n\
         - When no tool calls are needed, reply normally without `{TOOL_CALL_OPEN}` blocks."
    )
}

/// Format a multi-turn [`ChatMessage`] slice into a deterministic text transcript
/// suitable for piping to `claude -p` or `codex exec -` via `stdin`.
pub fn format_cli_conversation(messages: &[ChatMessage]) -> String {
    if messages.len() == 1 && messages[0].role == ChatRole::User {
        return messages[0].content.clone();
    }

    let mut out = String::new();
    for msg in messages {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        match msg.role {
            ChatRole::System => {
                out.push_str("[System]\n");
                out.push_str(&msg.content);
            }
            ChatRole::User => {
                out.push_str("[User]\n");
                out.push_str(&msg.content);
            }
            ChatRole::Assistant => {
                out.push_str("[Assistant]\n");
                if !msg.content.is_empty() {
                    out.push_str(&msg.content);
                }
                if let Some(calls) = &msg.tool_calls {
                    for tc in calls {
                        if !out.ends_with('\n') {
                            out.push('\n');
                        }
                        let payload = json!({
                            "id": tc.id,
                            "name": tc.name,
                            "arguments": tc.arguments,
                        });
                        out.push_str(TOOL_CALL_OPEN);
                        out.push('\n');
                        out.push_str(&payload.to_string());
                        out.push('\n');
                        out.push_str(TOOL_CALL_CLOSE);
                    }
                }
            }
            ChatRole::Tool => {
                let id = msg.tool_call_id.as_deref().unwrap_or("call");
                out.push_str(&format!("[Tool Result (id={id})]\n"));
                out.push_str(&msg.content);
            }
        }
    }
    out
}

/// Extract `<tool_call>...</tool_call>` blocks (or ```tool_call fences) from the
/// assistant output, returning `(cleaned_prose, parsed_tool_calls)`.
pub fn extract_cli_tool_calls(raw: &str) -> (Option<String>, Vec<ToolCall>) {
    let mut tool_calls = Vec::new();
    let mut cleaned = String::with_capacity(raw.len());
    let mut cursor = raw;

    while let Some(start) = cursor.find(TOOL_CALL_OPEN) {
        cleaned.push_str(&cursor[..start]);
        let after_open = &cursor[start + TOOL_CALL_OPEN.len()..];
        if let Some(end) = after_open.find(TOOL_CALL_CLOSE) {
            let block = after_open[..end].trim();
            if let Some(tc) = parse_one_tool_call_json(block, tool_calls.len()) {
                tool_calls.push(tc);
            }
            cursor = &after_open[end + TOOL_CALL_CLOSE.len()..];
        } else {
            // Unclosed `<tool_call>` at end of output: attempt to parse remainder.
            let block = after_open.trim();
            if let Some(tc) = parse_one_tool_call_json(block, tool_calls.len()) {
                tool_calls.push(tc);
                cursor = "";
            } else {
                cleaned.push_str(&cursor[start..]);
                cursor = "";
            }
            break;
        }
    }
    cleaned.push_str(cursor);

    // Fallback: also check ```tool_call ... ``` markdown fences if no XML tags matched.
    if tool_calls.is_empty() && cleaned.contains("```tool_call") {
        let mut fence_cleaned = String::new();
        let mut rest = cleaned.as_str();
        while let Some(idx) = rest.find("```tool_call") {
            fence_cleaned.push_str(&rest[..idx]);
            let after_fence = &rest[idx + "```tool_call".len()..];
            if let Some(close_idx) = after_fence.find("```") {
                let block = after_fence[..close_idx].trim();
                if let Some(tc) = parse_one_tool_call_json(block, tool_calls.len()) {
                    tool_calls.push(tc);
                }
                rest = &after_fence[close_idx + 3..];
            } else {
                fence_cleaned.push_str(&rest[idx..]);
                rest = "";
                break;
            }
        }
        fence_cleaned.push_str(rest);
        cleaned = fence_cleaned;
    }

    let trimmed = cleaned.trim();
    let content = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    (content, tool_calls)
}

/// Escape control characters that appear raw inside JSON string literals.
fn escape_raw_control_chars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + raw.len() / 16);
    let mut in_string = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if in_string && !escaped && (ch as u32) < 0x20 {
            match ch {
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                other => out.push_str(&format!("\\u{:04x}", other as u32)),
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
        }
        out.push(ch);
    }
    out
}

fn parse_one_tool_call_json(raw_block: &str, index: usize) -> Option<ToolCall> {
    let trimmed = raw_block
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let val: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        // Models routinely put literal newlines in long string arguments
        // (e.g. a Markdown report); that is invalid JSON but unambiguous.
        Err(first_err) => match serde_json::from_str(&escape_raw_control_chars(trimmed)) {
            Ok(v) => v,
            Err(_) => {
                tracing::warn!(
                    block_bytes = trimmed.len(),
                    error = %first_err,
                    "dropping <tool_call> block: JSON failed to parse"
                );
                return None;
            }
        },
    };
    let name = val.get("name")?.as_str()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let id = val
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "cli_call_{}_{}",
                index + 1,
                &Uuid::new_v4().simple().to_string()[..8]
            )
        });
    let arguments = val
        .get("arguments")
        .or_else(|| val.get("args"))
        .or_else(|| val.get("parameters"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    Some(ToolCall {
        id,
        name,
        arguments,
    })
}

// =====================================================================
// Claude Code CLI Provider (`claude -p`)
// =====================================================================

/// LLM provider that invokes the local `claude` CLI using the user's Claude
/// subscription login.
#[derive(Debug, Clone)]
pub struct ClaudeCliProvider {
    name: String,
    default_model: String,
    bin_path: String,
}

impl Default for ClaudeCliProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCliProvider {
    /// Construct a `claude-cli` provider with default settings.
    pub fn new() -> Self {
        Self {
            name: "claude-cli".into(),
            default_model: DEFAULT_CLAUDE_CLI_MODEL.into(),
            bin_path: "claude".into(),
        }
    }

    /// Construct with a custom binary path (from `providers.toml` `base_url`).
    pub fn with_bin(bin_path: impl Into<String>) -> Self {
        let raw = bin_path.into();
        let bin =
            if raw.trim().is_empty() || raw.starts_with("http://") || raw.starts_with("https://") {
                "claude".to_string()
            } else {
                raw.trim().to_string()
            };
        Self {
            name: "claude-cli".into(),
            default_model: DEFAULT_CLAUDE_CLI_MODEL.into(),
            bin_path: bin,
        }
    }

    fn resolve_bin(&self) -> String {
        if self.bin_path != "claude" && !self.bin_path.is_empty() {
            return self.bin_path.clone();
        }
        std::env::var("COUNCIL_CLAUDE_BIN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "claude".to_string())
    }
}

/// Parsed event from one line of `claude -p --output-format stream-json`.
#[derive(Debug, PartialEq, Eq)]
pub enum CliStreamEvent {
    /// Incremental text delta.
    Delta(String),
    /// Full message snapshot (used if incremental deltas were not emitted).
    Snapshot(String),
    /// Token usage Update `(input_tokens, output_tokens)`.
    Usage(u32, u32),
    /// Provider-level error message.
    Error(String),
    /// Line ignored (metadata/init/keepalive).
    Ignore,
}

/// Parse a single stdout line from `claude -p --output-format stream-json --verbose`.
pub fn parse_claude_stream_line(line: &str) -> Vec<CliStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.starts_with('{') {
        return vec![CliStreamEvent::Delta(format!("{line}\n"))];
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return vec![CliStreamEvent::Delta(format!("{line}\n"))];
    };

    let mut out = Vec::new();
    let event_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");

    match event_type {
        "stream_event" => {
            if let Some(ev) = val.get("event") {
                if ev.get("type").and_then(|v| v.as_str()) == Some("content_block_delta") {
                    if let Some(text) = ev
                        .get("delta")
                        .and_then(|d| d.get("text"))
                        .and_then(|t| t.as_str())
                    {
                        if !text.is_empty() {
                            out.push(CliStreamEvent::Delta(text.to_string()));
                        }
                    }
                }
            }
        }
        "content_block_delta" => {
            if let Some(text) = val
                .get("delta")
                .and_then(|d| d.get("text"))
                .and_then(|t| t.as_str())
            {
                if !text.is_empty() {
                    out.push(CliStreamEvent::Delta(text.to_string()));
                }
            }
        }
        "assistant" => {
            if let Some(msg) = val.get("message") {
                if let Some(blocks) = msg.get("content").and_then(|c| c.as_array()) {
                    let mut text_buf = String::new();
                    for b in blocks {
                        if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                            if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                                text_buf.push_str(t);
                            }
                        }
                    }
                    if !text_buf.is_empty() {
                        out.push(CliStreamEvent::Snapshot(text_buf));
                    }
                }
                if let Some(u) = msg.get("usage") {
                    let inp = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    let outp = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    if inp > 0 || outp > 0 {
                        out.push(CliStreamEvent::Usage(inp, outp));
                    }
                }
            }
        }
        "result" => {
            let is_err = val
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || val.get("subtype").and_then(|v| v.as_str()) == Some("error");
            let res_text = val
                .get("result")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if is_err {
                let err_msg = if !res_text.is_empty() {
                    res_text
                } else {
                    val.get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("claude CLI reported an error")
                        .to_string()
                };
                out.push(CliStreamEvent::Error(err_msg));
            } else if !res_text.is_empty() {
                out.push(CliStreamEvent::Snapshot(res_text));
            }
            if let Some(u) = val.get("usage") {
                let inp = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let outp = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                if inp > 0 || outp > 0 {
                    out.push(CliStreamEvent::Usage(inp, outp));
                }
            }
        }
        "error" => {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(|v| v.as_str())
                .or_else(|| val.get("message").and_then(|v| v.as_str()))
                .unwrap_or("claude CLI error");
            out.push(CliStreamEvent::Error(msg.to_string()));
        }
        _ => {
            out.push(CliStreamEvent::Ignore);
        }
    }
    out
}

#[async_trait]
impl LlmProvider for ClaudeCliProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::ClaudeCli
    }
    fn default_model(&self) -> &str {
        &self.default_model
    }
    fn default_base_url(&self) -> &str {
        &self.bin_path
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        use futures::StreamExt;
        let mut stream = self.stream(req);
        let mut content = None;
        let mut tool_calls = Vec::new();
        let mut prompt_tokens = 0;
        let mut completion_tokens = 0;
        let mut stop_reason = StopReason::EndTurn;
        let mut acc = String::new();

        while let Some(chunk) = stream.next().await {
            match chunk? {
                StreamChunk::Text(d) => acc.push_str(&d),
                StreamChunk::Done {
                    content: c,
                    tool_calls: tc,
                    prompt_tokens: pt,
                    completion_tokens: ct,
                    stop_reason: sr,
                } => {
                    content = c.or_else(|| (!acc.is_empty()).then_some(acc.clone()));
                    tool_calls = tc;
                    prompt_tokens = pt;
                    completion_tokens = ct;
                    stop_reason = sr;
                }
            }
        }

        Ok(CompletionResponse {
            content,
            tool_calls,
            prompt_tokens,
            completion_tokens,
            stop_reason,
        })
    }

    fn stream(&self, req: CompletionRequest) -> CompletionStream {
        let bin = self.resolve_bin();
        Box::pin(async_stream::try_stream! {
            let system_prompt = build_cli_system_prompt(&req.system, &req.tools);
            let stdin_payload = format_cli_conversation(&req.messages);

            let mut cmd = Command::new(&bin);
            cmd.arg("-p")
                .arg("--output-format")
                .arg("stream-json")
                .arg("--verbose")
                .arg("--include-partial-messages")
                .arg("--tools")
                .arg("")
                .arg("--no-session-persistence")
                .arg("--disable-slash-commands");

            if !system_prompt.trim().is_empty() {
                cmd.arg("--system-prompt").arg(&system_prompt);
            }
            let model_trimmed = req.model.trim();
            if !model_trimmed.is_empty() && model_trimmed != "default" {
                cmd.arg("--model").arg(model_trimmed);
            }

            // Prevent nested Claude Code session errors and prevent stale/placeholder
            // ANTHROPIC_API_KEY in .env from hijacking the user's Claude subscription OAuth.
            cmd.env_remove("CLAUDECODE")
                .env_remove("CLAUDE_CODE_ENTRYPOINT");
            if !env_flag("COUNCIL_CLAUDE_USE_API_KEY") {
                cmd.env_remove("ANTHROPIC_API_KEY");
            }

            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let mut child = cmd.spawn().map_err(|e| {
                LlmError::Provider(format!(
                    "failed to spawn claude CLI ({bin:?}): {e} — ensure Claude Code is installed and logged in (`claude auth`)"
                ))
            })?;

            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(stdin_payload.as_bytes())
                    .await
                    .map_err(|e| LlmError::Provider(format!("claude stdin write failed: {e}")))?;
                let _ = stdin.shutdown().await;
            }

            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| LlmError::Provider("claude stdout missing".into()))?;
            let stderr = child.stderr.take();

            let stderr_task = tokio::spawn(async move {
                let Some(err_stream) = stderr else {
                    return String::new();
                };
                let mut reader = BufReader::new(err_stream).lines();
                let mut buf = String::new();
                while let Ok(Some(line)) = reader.next_line().await {
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(&line);
                }
                buf
            });

            let mut lines = BufReader::new(stdout).lines();
            let mut raw_accumulated = String::new();
            let mut snapshot_fallback = String::new();
            let mut prompt_tokens: u32 = 0;
            let mut completion_tokens: u32 = 0;
            let mut saw_tool_tag = false;

            while let Some(line) = lines
                .next_line()
                .await
                .map_err(|e| LlmError::Provider(format!("reading claude stdout: {e}")))?
            {
                for ev in parse_claude_stream_line(&line) {
                    match ev {
                        CliStreamEvent::Delta(delta) => {
                            raw_accumulated.push_str(&delta);
                            if raw_accumulated.contains(TOOL_CALL_OPEN) {
                                saw_tool_tag = true;
                            }
                            if !saw_tool_tag {
                                yield StreamChunk::Text(delta);
                            }
                        }
                        CliStreamEvent::Snapshot(snap) => {
                            snapshot_fallback = snap;
                        }
                        CliStreamEvent::Usage(inp, outp) => {
                            prompt_tokens = inp;
                            completion_tokens = outp;
                        }
                        CliStreamEvent::Error(msg) => {
                            Err(LlmError::Provider(format!("claude-cli: {msg}")))?;
                        }
                        CliStreamEvent::Ignore => {}
                    }
                }
            }

            let status = child
                .wait()
                .await
                .map_err(|e| LlmError::Provider(format!("waiting for claude CLI: {e}")))?;
            let stderr_text = stderr_task.await.unwrap_or_default();

            let final_raw = if !raw_accumulated.is_empty() {
                raw_accumulated
            } else {
                snapshot_fallback
            };

            if !status.success() && final_raw.trim().is_empty() {
                let detail = if stderr_text.trim().is_empty() {
                    format!("exit status {status}")
                } else {
                    stderr_text.trim().to_string()
                };
                Err(LlmError::Provider(format!("claude-cli failed: {detail}")))?;
            }

            // If only a final snapshot was emitted (no partial deltas), emit clean text once.
            let (content, tool_calls) = extract_cli_tool_calls(&final_raw);
            let stop_reason = if tool_calls.is_empty() {
                StopReason::EndTurn
            } else {
                StopReason::ToolUse
            };

            yield StreamChunk::Done {
                content,
                tool_calls,
                prompt_tokens,
                completion_tokens,
                stop_reason,
            };
        })
    }
}

// =====================================================================
// OpenAI Codex CLI Provider (`codex exec`)
// =====================================================================

/// LLM provider that invokes the local `codex` CLI (`codex exec`) using the
/// user's ChatGPT Plus/Pro/Team subscription login in `~/.codex/auth.json`.
#[derive(Debug, Clone)]
pub struct CodexCliProvider {
    name: String,
    default_model: String,
    bin_path: String,
}

impl Default for CodexCliProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexCliProvider {
    /// Construct a `codex-cli` provider with default settings.
    pub fn new() -> Self {
        Self {
            name: "codex-cli".into(),
            default_model: DEFAULT_CODEX_CLI_MODEL.into(),
            bin_path: "codex".into(),
        }
    }

    /// Construct with a custom binary path (from `providers.toml` `base_url`).
    pub fn with_bin(bin_path: impl Into<String>) -> Self {
        let raw = bin_path.into();
        let bin =
            if raw.trim().is_empty() || raw.starts_with("http://") || raw.starts_with("https://") {
                "codex".to_string()
            } else {
                raw.trim().to_string()
            };
        Self {
            name: "codex-cli".into(),
            default_model: DEFAULT_CODEX_CLI_MODEL.into(),
            bin_path: bin,
        }
    }

    fn resolve_bin(&self) -> String {
        if self.bin_path != "codex" && !self.bin_path.is_empty() {
            return self.bin_path.clone();
        }
        std::env::var("COUNCIL_CODEX_BIN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "codex".to_string())
    }
}

/// Parse a single stdout line from `codex exec --json`.
pub fn parse_codex_stream_line(line: &str) -> Vec<CliStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.starts_with('{') {
        return vec![CliStreamEvent::Delta(format!("{line}\n"))];
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return vec![CliStreamEvent::Delta(format!("{line}\n"))];
    };

    let mut out = Vec::new();
    let event_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");

    match event_type {
        "agent_message_delta" | "message.delta" => {
            if let Some(delta) = val.get("delta").and_then(|v| v.as_str()) {
                if !delta.is_empty() {
                    out.push(CliStreamEvent::Delta(delta.to_string()));
                }
            }
        }
        "item.completed" | "item.updated" => {
            if let Some(item) = val.get("item") {
                let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(item_type, "agent_message" | "message" | "assistant_message") {
                    if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                        if !text.is_empty() {
                            out.push(CliStreamEvent::Snapshot(text.to_string()));
                        }
                    } else if let Some(arr) = item.get("content").and_then(|v| v.as_array()) {
                        let mut buf = String::new();
                        for part in arr {
                            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                buf.push_str(t);
                            }
                        }
                        if !buf.is_empty() {
                            out.push(CliStreamEvent::Snapshot(buf));
                        }
                    }
                }
            }
        }
        "turn.completed" => {
            if let Some(u) = val.get("usage") {
                let inp = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let outp = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                if inp > 0 || outp > 0 {
                    out.push(CliStreamEvent::Usage(inp, outp));
                }
            }
        }
        "turn.failed" => {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(|v| v.as_str())
                .unwrap_or("codex turn failed");
            out.push(CliStreamEvent::Error(msg.to_string()));
        }
        "error" => {
            let msg = val
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("codex error");
            out.push(CliStreamEvent::Error(msg.to_string()));
        }
        _ => {
            out.push(CliStreamEvent::Ignore);
        }
    }

    out
}

#[async_trait]
impl LlmProvider for CodexCliProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::CodexCli
    }
    fn default_model(&self) -> &str {
        &self.default_model
    }
    fn default_base_url(&self) -> &str {
        &self.bin_path
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        use futures::StreamExt;
        let mut stream = self.stream(req);
        let mut content = None;
        let mut tool_calls = Vec::new();
        let mut prompt_tokens = 0;
        let mut completion_tokens = 0;
        let mut stop_reason = StopReason::EndTurn;
        let mut acc = String::new();

        while let Some(chunk) = stream.next().await {
            match chunk? {
                StreamChunk::Text(d) => acc.push_str(&d),
                StreamChunk::Done {
                    content: c,
                    tool_calls: tc,
                    prompt_tokens: pt,
                    completion_tokens: ct,
                    stop_reason: sr,
                } => {
                    content = c.or_else(|| (!acc.is_empty()).then_some(acc.clone()));
                    tool_calls = tc;
                    prompt_tokens = pt;
                    completion_tokens = ct;
                    stop_reason = sr;
                }
            }
        }

        Ok(CompletionResponse {
            content,
            tool_calls,
            prompt_tokens,
            completion_tokens,
            stop_reason,
        })
    }

    fn stream(&self, req: CompletionRequest) -> CompletionStream {
        let bin = self.resolve_bin();
        Box::pin(async_stream::try_stream! {
            let system_prompt = build_cli_system_prompt(&req.system, &req.tools);
            let conversation = format_cli_conversation(&req.messages);
            let full_prompt = if system_prompt.trim().is_empty() {
                conversation
            } else {
                format!("[System Instructions]\n{system_prompt}\n\n{conversation}")
            };

            let mut cmd = Command::new(&bin);
            cmd.arg("exec")
                .arg("--ephemeral")
                .arg("--skip-git-repo-check")
                .arg("-s")
                .arg("read-only")
                .arg("--color")
                .arg("never")
                .arg("--json");

            let model_trimmed = req.model.trim();
            if !model_trimmed.is_empty() && model_trimmed != "default" {
                cmd.arg("-m").arg(model_trimmed);
            }
            cmd.arg("-");

            // Strip OPENAI_API_KEY and OPENAI_BASE_URL by default so Codex uses
            // the user's ~/.codex/auth.json ChatGPT subscription rather than failing
            // on a placeholder or non-OpenAI base URL in .env.
            if !env_flag("COUNCIL_CODEX_USE_API_KEY") {
                cmd.env_remove("OPENAI_API_KEY")
                    .env_remove("OPENAI_BASE_URL");
            }

            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let mut child = cmd.spawn().map_err(|e| {
                LlmError::Provider(format!(
                    "failed to spawn codex CLI ({bin:?}): {e} — ensure Codex CLI is installed and logged in (`codex login`)"
                ))
            })?;

            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(full_prompt.as_bytes())
                    .await
                    .map_err(|e| LlmError::Provider(format!("codex stdin write failed: {e}")))?;
                let _ = stdin.shutdown().await;
            }

            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| LlmError::Provider("codex stdout missing".into()))?;
            let stderr = child.stderr.take();

            let stderr_task = tokio::spawn(async move {
                let Some(err_stream) = stderr else {
                    return String::new();
                };
                let mut reader = BufReader::new(err_stream).lines();
                let mut buf = String::new();
                while let Ok(Some(line)) = reader.next_line().await {
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(&line);
                }
                buf
            });

            let mut lines = BufReader::new(stdout).lines();
            let mut raw_accumulated = String::new();
            let mut snapshot_fallback = String::new();
            let mut prompt_tokens: u32 = 0;
            let mut completion_tokens: u32 = 0;
            let mut last_error: Option<String> = None;
            let mut saw_tool_tag = false;

            while let Some(line) = lines
                .next_line()
                .await
                .map_err(|e| LlmError::Provider(format!("reading codex stdout: {e}")))?
            {
                for ev in parse_codex_stream_line(&line) {
                    match ev {
                        CliStreamEvent::Delta(delta) => {
                            raw_accumulated.push_str(&delta);
                            if raw_accumulated.contains(TOOL_CALL_OPEN) {
                                saw_tool_tag = true;
                            }
                            if !saw_tool_tag {
                                yield StreamChunk::Text(delta);
                            }
                        }
                        CliStreamEvent::Snapshot(snap) => {
                            if raw_accumulated.is_empty() && !snap.contains(TOOL_CALL_OPEN) {
                                yield StreamChunk::Text(snap.clone());
                            }
                            snapshot_fallback = snap;
                        }
                        CliStreamEvent::Usage(inp, outp) => {
                            prompt_tokens = inp;
                            completion_tokens = outp;
                        }
                        CliStreamEvent::Error(msg) => {
                            last_error = Some(msg);
                        }
                        CliStreamEvent::Ignore => {}
                    }
                }
            }

            let status = child
                .wait()
                .await
                .map_err(|e| LlmError::Provider(format!("waiting for codex CLI: {e}")))?;
            let stderr_text = stderr_task.await.unwrap_or_default();

            let final_raw = if !raw_accumulated.is_empty() {
                raw_accumulated
            } else {
                snapshot_fallback
            };

            if final_raw.trim().is_empty() {
                if let Some(err_msg) = last_error {
                    Err(LlmError::Provider(format!("codex-cli: {err_msg}")))?;
                }
                if !status.success() {
                    let detail = if stderr_text.trim().is_empty() {
                        format!("exit status {status}")
                    } else {
                        stderr_text.trim().to_string()
                    };
                    Err(LlmError::Provider(format!("codex-cli failed: {detail}")))?;
                }
            }

            let (content, tool_calls) = extract_cli_tool_calls(&final_raw);
            let stop_reason = if tool_calls.is_empty() {
                StopReason::EndTurn
            } else {
                StopReason::ToolUse
            };

            yield StreamChunk::Done {
                content,
                tool_calls,
                prompt_tokens,
                completion_tokens,
                stop_reason,
            };
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[test]
    fn extract_cli_tool_calls_repairs_raw_newlines_inside_json_strings() {
        // Literal newline/tab inside the string value: invalid JSON that
        // previously dropped the whole call (and the agent's long report).
        let raw = "<tool_call>\n{\"name\": \"artifact_write\", \"arguments\": {\"title\": \"R\", \"content_md\": \"# Başlık\n\n- madde\t1 \\\"alıntı\\\"\"}}\n</tool_call>";
        let (_, calls) = extract_cli_tool_calls(raw);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "artifact_write");
        assert_eq!(
            calls[0].arguments["content_md"],
            "# Başlık\n\n- madde\t1 \"alıntı\""
        );
    }

    #[test]
    fn extract_cli_tool_calls_still_drops_unrecoverable_json() {
        let raw = "<tool_call>\n{\"name\": \"artifact_write\", \"arguments\": {\"content_md\": \"unterminated\n</tool_call>";
        let (_, calls) = extract_cli_tool_calls(raw);
        assert!(calls.is_empty());
    }

    #[test]
    fn extract_cli_tool_calls_parses_single_and_multiple_xml_blocks() {
        let raw = r#"Let me read the file and check git status.
<tool_call>
{"name": "read_file", "arguments": {"path": "Cargo.toml"}}
</tool_call>
<tool_call>
{"id": "call_custom_2", "name": "git_status", "arguments": {}}
</tool_call>"#;

        let (prose, calls) = extract_cli_tool_calls(raw);
        assert_eq!(
            prose.as_deref(),
            Some("Let me read the file and check git status.")
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments["path"], "Cargo.toml");
        assert_eq!(calls[1].id, "call_custom_2");
        assert_eq!(calls[1].name, "git_status");
    }

    #[test]
    fn parse_claude_and_codex_stream_json_events() {
        let claude_delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello "}}}"#;
        assert_eq!(
            parse_claude_stream_line(claude_delta),
            vec![CliStreamEvent::Delta("Hello ".into())]
        );

        let claude_result = r#"{"type":"result","subtype":"success","is_error":false,"result":"Hello world","usage":{"input_tokens":42,"output_tokens":11}}"#;
        assert_eq!(
            parse_claude_stream_line(claude_result),
            vec![
                CliStreamEvent::Snapshot("Hello world".into()),
                CliStreamEvent::Usage(42, 11),
            ]
        );

        let codex_item = r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"Done!"}}"#;
        assert_eq!(
            parse_codex_stream_line(codex_item),
            vec![CliStreamEvent::Snapshot("Done!".into())]
        );

        let codex_turn =
            r#"{"type":"turn.completed","usage":{"input_tokens":120,"output_tokens":35}}"#;
        assert_eq!(
            parse_codex_stream_line(codex_turn),
            vec![CliStreamEvent::Usage(120, 35)]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_and_codex_cli_providers_execute_mock_scripts_and_parse_tool_calls() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();

        let claude_script = dir.path().join("mock-claude");
        std::fs::write(
            &claude_script,
            r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Checking repo.\n<tool_call>\n{\"name\":\"list_dir\",\"arguments\":{\"path\":\".\"}}\n</tool_call>"}}}'
printf '%s\n' '{"type":"result","is_error":false,"result":"Checking repo.\n<tool_call>\n{\"name\":\"list_dir\",\"arguments\":{\"path\":\".\"}}\n</tool_call>","usage":{"input_tokens":50,"output_tokens":20}}'
"#,
        )
        .unwrap();
        let mut perms = std::fs::metadata(&claude_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&claude_script, perms).unwrap();

        let provider = ClaudeCliProvider::with_bin(claude_script.to_str().unwrap());
        let resp = provider
            .complete(CompletionRequest {
                model: "claude-sonnet-5-5".into(),
                system: "You are a tester.".into(),
                messages: vec![ChatMessage {
                    role: ChatRole::User,
                    content: "List current directory".into(),
                    tool_call_id: None,
                    tool_calls: None,
                }],
                temperature: 0.2,
                tools: vec![ToolSpec {
                    name: "list_dir".into(),
                    description: "List dir".into(),
                    parameters: json!({"type": "object"}),
                }],
            })
            .await
            .unwrap();

        assert_eq!(resp.content.as_deref(), Some("Checking repo."));
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "list_dir");
        assert_eq!(resp.prompt_tokens, 50);
        assert_eq!(resp.completion_tokens, 20);
        assert_eq!(resp.stop_reason, StopReason::ToolUse);

        let codex_script = dir.path().join("mock-codex");
        std::fs::write(
            &codex_script,
            r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"type":"item.completed","item":{"id":"msg_1","type":"agent_message","text":"All checks passed."}}'
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":80,"output_tokens":12}}'
"#,
        )
        .unwrap();
        let mut perms2 = std::fs::metadata(&codex_script).unwrap().permissions();
        perms2.set_mode(0o755);
        std::fs::set_permissions(&codex_script, perms2).unwrap();

        let codex_provider = CodexCliProvider::with_bin(codex_script.to_str().unwrap());
        let mut stream = codex_provider.stream(CompletionRequest {
            model: "gpt-5.5".into(),
            system: "Be concise".into(),
            messages: vec![ChatMessage {
                role: ChatRole::User,
                content: "Ping".into(),
                tool_call_id: None,
                tool_calls: None,
            }],
            temperature: 0.1,
            tools: Vec::new(),
        });

        let mut chunks = Vec::new();
        while let Some(c) = stream.next().await {
            chunks.push(c.unwrap());
        }
        assert!(chunks
            .iter()
            .any(|c| matches!(c, StreamChunk::Text(t) if t == "All checks passed.")));
        assert!(chunks.iter().any(|c| matches!(
            c,
            StreamChunk::Done {
                content: Some(text),
                prompt_tokens: 80,
                completion_tokens: 12,
                stop_reason: StopReason::EndTurn,
                ..
            } if text == "All checks passed."
        )));
    }
}

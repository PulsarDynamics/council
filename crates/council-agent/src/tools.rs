//! The seven tools the agent can hand to the LLM. Real file ops for the
//! filesystem ones, real `tokio::process::Command` for `run_command`,
//! and event-driven stubs for `delegate_to` and `ask_user` (they publish
//! on the bus and return immediately; the LLM loop keeps going).

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use council_core::{
    BoardStore, EventEnvelope, EventKind, TaskCommand, TaskCommandEnvelope, TaskPatch, TaskStatus,
    Tool, ToolContext, ToolOutput, WorkflowCommand, WorkflowCommandEnvelope,
    TASKS_COMMANDS_CHANNEL,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tracing::info;
use uuid::Uuid;

/// Trait alias for anything that can publish an envelope to the bus. Lets
/// us decouple tools from the concrete `Bus` type.
#[async_trait]
pub trait Publisher: Send + Sync {
    async fn publish(&self, env: &EventEnvelope) -> Result<()>;

    /// Publish a durable workflow command on `council:workflows:commands`.
    async fn publish_workflow_command(&self, _env: &WorkflowCommandEnvelope) -> Result<()> {
        Ok(())
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(c) => out.push(c),
        }
    }
    out
}

/// Resolve `raw` against `ctx.workspace_root` when set, failing if the canonicalized
/// target escapes the workspace root (including via `..` traversal or symlinks).
/// When `ctx.workspace_root` is `None`, returns `PathBuf::from(raw)` unchanged.
pub(crate) fn resolve_workspace_path(raw: &str, ctx: &ToolContext) -> Result<PathBuf, String> {
    let Some(root) = &ctx.workspace_root else {
        return Ok(PathBuf::from(raw));
    };

    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| format!("workspace_root {}: {e}", root.display()))?;

    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Ok(canon_root);
    }

    let candidate_raw = Path::new(trimmed);
    let joined = if candidate_raw.is_relative() {
        canon_root.join(candidate_raw)
    } else {
        candidate_raw.to_path_buf()
    };
    let normalized = normalize_lexical(&joined);

    let mut probe = normalized.clone();
    let mut tail = Vec::new();
    while !probe.exists() {
        if probe.is_symlink() {
            return Err(format!(
                "path {raw:?} traverses dangling symlink {}",
                probe.display()
            ));
        }
        let Some(name) = probe.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = probe.parent() else {
            break;
        };
        probe = parent.to_path_buf();
    }

    let mut resolved = std::fs::canonicalize(&probe)
        .map_err(|e| format!("path {raw:?} cannot be resolved inside workspace_root: {e}"))?;
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }

    if !resolved.starts_with(&canon_root) {
        return Err(format!(
            "path {raw:?} escapes workspace_root {}",
            canon_root.display()
        ));
    }

    Ok(resolved)
}

// ---------------- read_file ----------------

pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        "Read the contents of a file at the given path. Returns UTF-8 text."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Absolute or relative path to the file." }
            },
            "required": ["path"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'path'".to_string())?;
        let resolved = resolve_workspace_path(path, ctx)?;
        match tokio::fs::read_to_string(&resolved).await {
            Ok(content) => {
                Ok(json!({ "path": path, "content": content, "lines": content.lines().count() }))
            }
            Err(e) => Err(format!("read_file({path}): {e}")),
        }
    }
}

// ---------------- write_file ----------------

pub struct WriteFileTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }
    fn description(&self) -> &str {
        "Write `content` to the file at `path`, creating it (and parent directories) if needed."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" }
            },
            "required": ["path", "content"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'path'".to_string())?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'content'".to_string())?;
        let p = resolve_workspace_path(path, ctx)?;
        if let Some(parent) = p.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("mkdir: {e}"))?;
        }
        let prev = tokio::fs::read_to_string(&p).await.ok();
        tokio::fs::write(&p, content)
            .await
            .map_err(|e| format!("write_file({path}): {e}"))?;
        let change_kind = if prev.is_none() {
            council_core::FileChangeKind::Created
        } else {
            council_core::FileChangeKind::Modified
        };
        let env = EventEnvelope::new(
            "broadcast",
            council_core::Event::new(
                ctx.session_id,
                EventKind::FileChange {
                    path: path.to_string(),
                    kind: change_kind,
                    diff: None,
                },
            ),
        );
        let _ = self.publisher.publish(&env).await;
        info!(agent = %ctx.agent_name, path, "write_file");
        let kind = if prev.is_none() {
            "created"
        } else {
            "modified"
        };
        Ok(json!({ "path": path, "kind": kind, "bytes": content.len() }))
    }
}

// ---------------- edit_file ----------------

pub struct EditFileTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for EditFileTool {
    fn name(&self) -> &str {
        "edit_file"
    }
    fn description(&self) -> &str {
        "Replace the first occurrence of `old` with `new` in the file at `path`."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "old": { "type": "string", "description": "The text to find." },
                "new": { "type": "string", "description": "The replacement text." }
            },
            "required": ["path", "old", "new"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'path'".to_string())?;
        let old = args
            .get("old")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'old'".to_string())?;
        let new = args
            .get("new")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'new'".to_string())?;
        let resolved = resolve_workspace_path(path, ctx)?;
        let original = tokio::fs::read_to_string(&resolved)
            .await
            .map_err(|e| format!("read {path}: {e}"))?;
        let occurrences = original.matches(old).count();
        if occurrences == 0 {
            return Err(format!("edit_file: 'old' not found in {path}"));
        }
        if occurrences > 1 {
            return Err(format!(
                "edit_file: 'old' matched {occurrences} times in {path}; make it more specific"
            ));
        }
        let updated = original.replacen(old, new, 1);
        tokio::fs::write(&resolved, &updated)
            .await
            .map_err(|e| format!("write {path}: {e}"))?;
        let env = EventEnvelope::new(
            "broadcast",
            council_core::Event::new(
                ctx.session_id,
                EventKind::FileChange {
                    path: path.to_string(),
                    kind: council_core::FileChangeKind::Modified,
                    diff: None,
                },
            ),
        );
        let _ = self.publisher.publish(&env).await;
        Ok(json!({ "path": path, "replacements": 1 }))
    }
}

// ---------------- list_dir ----------------

pub struct ListDirTool;

#[async_trait]
impl Tool for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }
    fn description(&self) -> &str {
        "List the entries in a directory. Returns a list of {name, kind} objects."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory to list. Defaults to '.' inside workspace_root when set." }
            }
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| ctx.workspace_root.as_ref().map(|_| "."))
            .ok_or_else(|| "missing 'path'".to_string())?;
        let resolved = resolve_workspace_path(path, ctx)?;
        let mut entries = Vec::new();
        let mut rd = tokio::fs::read_dir(&resolved)
            .await
            .map_err(|e| format!("read_dir({path}): {e}"))?;
        while let Some(e) = rd.next_entry().await.map_err(|e| e.to_string())? {
            let name = e.file_name().to_string_lossy().to_string();
            let kind = match e.file_type().await {
                Ok(ft) if ft.is_dir() => "dir",
                Ok(ft) if ft.is_file() => "file",
                _ => "other",
            }
            .to_string();
            entries.push(json!({ "name": name, "kind": kind }));
        }
        entries.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        });
        Ok(json!({ "path": path, "entries": entries, "count": entries.len() }))
    }
}

// ---------------- run_command ----------------

/// Execute shell commands inside an optional Docker sandbox (`[sandbox]`) or on the host.
pub struct RunCommandTool {
    /// Per-agent container isolation policy from TOML.
    pub sandbox: Option<council_core::SandboxConfig>,
}

impl RunCommandTool {
    /// Construct a `run_command` tool with optional sandbox policy.
    pub fn new(sandbox: Option<council_core::SandboxConfig>) -> Self {
        Self { sandbox }
    }
}

#[async_trait]
impl Tool for RunCommandTool {
    fn name(&self) -> &str {
        "run_command"
    }
    fn description(&self) -> &str {
        "Run a shell command (inside an isolated Docker sandbox when [sandbox].enabled = true, or on the host). Returns stdout, stderr, exit_code, and sandboxed."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The full command line." },
                "cwd": { "type": "string", "description": "Optional working directory (jailed inside workspace_root when set)." },
                "timeout_ms": { "type": "integer", "description": "Optional timeout override in milliseconds." }
            },
            "required": ["command"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        use crate::sandbox::{
            run_host_command, SandboxRunner, DEFAULT_HOST_TIMEOUT_MS, MAX_HOST_TIMEOUT_MS,
        };

        let cmd = args
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'command'".to_string())?;
        let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64());
        let cwd_opt = args
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (mount_root, rel_opt, host_workdir) = if let Some(root) = &ctx.workspace_root {
            let workdir = resolve_workspace_path(cwd_opt.unwrap_or("."), ctx)?;
            if !workdir.is_dir() {
                return Err(format!(
                    "working directory {} does not exist or is not a directory",
                    workdir.display()
                ));
            }
            let canon_root = std::fs::canonicalize(root)
                .map_err(|e| format!("workspace_root {}: {e}", root.display()))?;
            let rel = workdir
                .strip_prefix(&canon_root)
                .map_err(|_| format!("cwd {:?} escapes workspace_root", cwd_opt.unwrap_or(".")))?;
            let rel_opt = (!rel.as_os_str().is_empty()).then_some(rel.to_path_buf());
            (Some(canon_root), rel_opt, Some(workdir))
        } else {
            let host_dir = cwd_opt.map(PathBuf::from);
            if let Some(ref dir) = host_dir {
                if !dir.is_dir() {
                    return Err(format!(
                        "working directory {} does not exist or is not a directory",
                        dir.display()
                    ));
                }
            }
            (None, None, host_dir)
        };

        let out = match &self.sandbox {
            Some(cfg) if cfg.enabled => {
                let target_root = match mount_root {
                    Some(root) => root,
                    None => match &host_workdir {
                        Some(dir) => std::fs::canonicalize(dir)
                            .map_err(|e| format!("cwd {}: {e}", dir.display()))?,
                        None => std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?,
                    },
                };
                SandboxRunner::new(cfg.clone())
                    .run(&target_root, rel_opt.as_deref(), cmd, timeout_ms)
                    .await
                    .map_err(|e| e.to_string())?
            }
            _ => {
                let effective_ms = timeout_ms
                    .unwrap_or(DEFAULT_HOST_TIMEOUT_MS)
                    .clamp(1, MAX_HOST_TIMEOUT_MS);
                run_host_command(host_workdir.as_deref(), cmd, effective_ms)
                    .await
                    .map_err(|e| e.to_string())?
            }
        };

        let mut payload = json!({
            "stdout": out.stdout,
            "stderr": out.stderr,
            "exit_code": out.exit_code,
            "sandboxed": out.sandboxed,
            "truncated": out.truncated,
        });
        if let Some(image) = out.container_image {
            payload["image"] = json!(image);
        }
        Ok(payload)
    }
}

// ---------------- delegate_to ----------------

pub struct DelegateToTool {
    pub publisher: Arc<dyn Publisher>,
    pub target_channel: String, // usually "goal"
}

#[async_trait]
impl Tool for DelegateToTool {
    fn name(&self) -> &str {
        "delegate_to"
    }
    fn description(&self) -> &str {
        "Hand a goal off to another agent. Publishes a UserMessage on the \
         target channel (default 'goal'). Use sparingly — most deliberation \
         should flow through the wire contract, not this tool."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "goal": { "type": "string", "description": "The goal to hand off." }
            },
            "required": ["goal"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let goal = args
            .get("goal")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'goal'".to_string())?;
        let env = EventEnvelope::new(
            &self.target_channel,
            council_core::Event::new(
                ctx.session_id,
                EventKind::UserMessage {
                    content: format!("[from {}] {}", ctx.agent_name, goal),
                },
            ),
        );
        self.publisher
            .publish(&env)
            .await
            .map_err(|e| format!("publish: {e}"))?;
        Ok(json!({ "delegated": true, "channel": self.target_channel }))
    }
}

// ---------------- ask_user ----------------

pub struct AskUserTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for AskUserTool {
    fn name(&self) -> &str {
        "ask_user"
    }
    fn description(&self) -> &str {
        "Ask the human operator a clarification question. Inside a workflow run this \
         creates a durable HITL interrupt and pauses the run until resumed; in standalone \
         sessions it broadcasts the question without blocking."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": { "type": "string" }
            },
            "required": ["question"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let q = args
            .get("question")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("(no question)");

        let env = EventEnvelope::new(
            "broadcast",
            council_core::Event::new(
                ctx.session_id,
                EventKind::System {
                    message: format!("[{}] asks: {}", ctx.agent_name, q),
                },
            ),
        );
        let _ = self.publisher.publish(&env).await;

        if let Some(run_id) = ctx.run_id {
            let cmd = WorkflowCommandEnvelope {
                command: WorkflowCommand::RequestAskUser {
                    run_id,
                    session_id: ctx.session_id,
                    agent: ctx.agent_name.clone(),
                    question: q.to_string(),
                },
            };
            self.publisher
                .publish_workflow_command(&cmd)
                .await
                .map_err(|e| format!("ask_user: {e}"))?;
            return Ok(json!({
                "waiting_for_human": true,
                "run_id": run_id,
                "question": q,
                "hint": "Workflow paused pending operator resume.",
            }));
        }

        Ok(json!({
            "waiting_for_human": false,
            "question": q,
            "hint": "Non-workflow session; question posted to broadcast.",
        }))
    }
}

// ---------------- search_code (Designer only) ----------------

pub struct SearchCodeTool;

#[async_trait]
impl Tool for SearchCodeTool {
    fn name(&self) -> &str {
        "search_code"
    }
    fn description(&self) -> &str {
        "Recursively grep a directory for a regex. Returns up to 50 matches \
         with file:line:content."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "pattern": { "type": "string" },
                "max_results": { "type": "integer" }
            },
            "required": ["path", "pattern"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'path'".to_string())?;
        let pattern = args
            .get("pattern")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'pattern'".to_string())?;
        let max = args
            .get("max_results")
            .and_then(|v| v.as_u64())
            .unwrap_or(50) as usize;
        let resolved = resolve_workspace_path(path, ctx)?;
        let search_root = resolved.to_string_lossy();
        // Use ripgrep if available, else fall back to grep -R.
        let cmd = format!(
            "rg --no-heading -n --max-count 1 {pat} {path} 2>/dev/null || grep -RHn -- {pat} {path} 2>/dev/null",
            pat = shell_escape(pattern),
            path = shell_escape(&search_root)
        );
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(&cmd)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn: {e}"))?;
        let mut out = String::new();
        if let Some(s) = child.stdout.take() {
            let mut lines = BufReader::new(s).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                out.push_str(&line);
                out.push('\n');
                if out.lines().count() >= max {
                    break;
                }
            }
        }
        let _ = child.wait().await;
        Ok(json!({ "path": path, "pattern": pattern, "matches": out }))
    }
}

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---------------- task board tools ----------------
//
// Six writers + two readers. Writers publish a `TaskCommandEnvelope` on
// `council:tasks:commands` and return immediately; the orchestrator
// applies the command and emits a `task_*` event on `council:events`
// asynchronously. Readers query the board directly via `BoardStore`.

/// Helper used by all six writer tools. Builds a `TaskCommandEnvelope`,
/// JSON-encodes it, and publishes on the commands channel. Returns the
/// envelope id (== command kind for debugging) so the tool can surface
/// it in its result.
async fn submit_command(publisher: &dyn Publisher, command: TaskCommand) -> Result<(), String> {
    let env = TaskCommandEnvelope { command };
    let bytes = env
        .encode()
        .map_err(|e| format!("encode TaskCommandEnvelope: {e}"))?;
    let client = redis::Client::open(redis_url_from_env()).map_err(|e| format!("redis: {e}"))?;
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|e| format!("redis: {e}"))?;
    let _: i64 = redis::AsyncCommands::publish(&mut conn, TASKS_COMMANDS_CHANNEL, bytes)
        .await
        .map_err(|e| format!("publish: {e}"))?;
    // Suppress the unused-publisher warning — kept in case we route commands
    // through the agent's normal publisher later (e.g. for replay).
    let _ = publisher;
    Ok(())
}

fn redis_url_from_env() -> String {
    std::env::var("COUNCIL_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string())
}

// ---- create_task ----

pub struct CreateTaskTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for CreateTaskTool {
    fn name(&self) -> &str {
        "create_task"
    }
    fn description(&self) -> &str {
        "Create a new task on the session's board. Returns the assigned task id; \
         the resulting TaskCreated event is published asynchronously."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "Short, human-readable title." },
                "description": { "type": "string", "description": "Longer description; may be empty." },
                "depends_on": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional task ids this task depends on."
                },
                "metadata": { "type": "object", "description": "Free-form agent-defined metadata." }
            },
            "required": ["title"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'title'".to_string())?
            .to_string();
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let depends_on: Vec<Uuid> = args
            .get("depends_on")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().and_then(|u| Uuid::parse_str(u).ok()))
                    .collect()
            })
            .unwrap_or_default();
        let metadata = args.get("metadata").cloned().unwrap_or(Value::Null);
        let command = TaskCommand::CreateTask {
            session_id: ctx.session_id,
            title,
            description,
            created_by: ctx.agent_name.clone(),
            depends_on,
            metadata,
        };
        submit_command(self.publisher.as_ref(), command)
            .await
            .map_err(|e| format!("create_task: {e}"))?;
        Ok(json!({ "submitted": true, "session_id": ctx.session_id }))
    }
}

// ---- claim_task ----

pub struct ClaimTaskTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for ClaimTaskTool {
    fn name(&self) -> &str {
        "claim_task"
    }
    fn description(&self) -> &str {
        "Claim a pending task on the board. Sets you as the owner. Fails if the \
         task is already claimed or any dependency is not yet completed."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string", "description": "UUID of the task to claim." }
            },
            "required": ["task_id"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let task_id = args
            .get("task_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'task_id'".to_string())
            .and_then(|s| Uuid::parse_str(s).map_err(|e| format!("bad task_id: {e}")))?;
        let command = TaskCommand::ClaimTask {
            session_id: ctx.session_id,
            task_id,
            agent: ctx.agent_name.clone(),
        };
        submit_command(self.publisher.as_ref(), command)
            .await
            .map_err(|e| format!("claim_task: {e}"))?;
        Ok(json!({ "submitted": true, "task_id": task_id }))
    }
}

// ---- update_task ----

pub struct UpdateTaskTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for UpdateTaskTool {
    fn name(&self) -> &str {
        "update_task"
    }
    fn description(&self) -> &str {
        "Patch a task you own: change status (claimed / in_progress), description, \
         or metadata. Cannot complete, fail, or cancel — use the dedicated tools."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string" },
                "status": {
                    "type": "string",
                    "enum": ["claimed", "in_progress"],
                    "description": "New status (only these two via update)."
                },
                "description": { "type": "string" },
                "metadata": { "type": "object" }
            },
            "required": ["task_id"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let task_id = args
            .get("task_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'task_id'".to_string())
            .and_then(|s| Uuid::parse_str(s).map_err(|e| format!("bad task_id: {e}")))?;
        let mut patch = TaskPatch::default();
        if let Some(s) = args.get("status").and_then(|v| v.as_str()) {
            patch.status = TaskStatus::parse(s);
        }
        if let Some(d) = args.get("description").and_then(|v| v.as_str()) {
            patch.description = Some(d.to_string());
        }
        if let Some(m) = args.get("metadata") {
            patch.metadata = Some(m.clone());
        }
        let command = TaskCommand::UpdateTask {
            session_id: ctx.session_id,
            task_id,
            agent: ctx.agent_name.clone(),
            patch,
        };
        submit_command(self.publisher.as_ref(), command)
            .await
            .map_err(|e| format!("update_task: {e}"))?;
        Ok(json!({ "submitted": true, "task_id": task_id }))
    }
}

// ---- complete_task ----

pub struct CompleteTaskTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for CompleteTaskTool {
    fn name(&self) -> &str {
        "complete_task"
    }
    fn description(&self) -> &str {
        "Mark a task you own as completed. Provide the deliverable in `output` — \
         shape is agent-defined and surfaces in the UI."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string" },
                "output": { "type": "object", "description": "Free-form result payload." }
            },
            "required": ["task_id", "output"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let task_id = args
            .get("task_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'task_id'".to_string())
            .and_then(|s| Uuid::parse_str(s).map_err(|e| format!("bad task_id: {e}")))?;
        let output = args.get("output").cloned().unwrap_or(Value::Null);
        let command = TaskCommand::CompleteTask {
            session_id: ctx.session_id,
            task_id,
            agent: ctx.agent_name.clone(),
            output,
        };
        submit_command(self.publisher.as_ref(), command)
            .await
            .map_err(|e| format!("complete_task: {e}"))?;
        Ok(json!({ "submitted": true, "task_id": task_id }))
    }
}

// ---- fail_task ----

pub struct FailTaskTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for FailTaskTool {
    fn name(&self) -> &str {
        "fail_task"
    }
    fn description(&self) -> &str {
        "Mark a task you own as failed. Provide a short error string."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string" },
                "error": { "type": "string", "description": "Human-readable failure reason." }
            },
            "required": ["task_id", "error"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let task_id = args
            .get("task_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'task_id'".to_string())
            .and_then(|s| Uuid::parse_str(s).map_err(|e| format!("bad task_id: {e}")))?;
        let error = args
            .get("error")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'error'".to_string())?
            .to_string();
        let command = TaskCommand::FailTask {
            session_id: ctx.session_id,
            task_id,
            agent: ctx.agent_name.clone(),
            error,
        };
        submit_command(self.publisher.as_ref(), command)
            .await
            .map_err(|e| format!("fail_task: {e}"))?;
        Ok(json!({ "submitted": true, "task_id": task_id }))
    }
}

// ---- cancel_task ----

pub struct CancelTaskTool {
    pub publisher: Arc<dyn Publisher>,
}

#[async_trait]
impl Tool for CancelTaskTool {
    fn name(&self) -> &str {
        "cancel_task"
    }
    fn description(&self) -> &str {
        "Cancel a task. Allowed from any non-terminal state. Provide a short reason."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string" },
                "reason": { "type": "string" }
            },
            "required": ["task_id", "reason"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let task_id = args
            .get("task_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'task_id'".to_string())
            .and_then(|s| Uuid::parse_str(s).map_err(|e| format!("bad task_id: {e}")))?;
        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let command = TaskCommand::CancelTask {
            session_id: ctx.session_id,
            task_id,
            agent: ctx.agent_name.clone(),
            reason,
        };
        submit_command(self.publisher.as_ref(), command)
            .await
            .map_err(|e| format!("cancel_task: {e}"))?;
        Ok(json!({ "submitted": true, "task_id": task_id }))
    }
}

// ---- list_tasks (reader) ----

pub struct ListTasksTool {
    pub store: BoardStore,
}

#[async_trait]
impl Tool for ListTasksTool {
    fn name(&self) -> &str {
        "list_tasks"
    }
    fn description(&self) -> &str {
        "List tasks on the current session's board. Optionally filter by status or by ownership."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "status": {
                    "type": "string",
                    "enum": ["pending", "claimed", "in_progress", "completed", "failed", "cancelled"]
                },
                "assigned_to_me": { "type": "boolean", "description": "Only return tasks owned by this agent." },
                "limit": { "type": "integer", "description": "Cap on results. Default 50." }
            }
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let status = args
            .get("status")
            .and_then(|v| v.as_str())
            .and_then(TaskStatus::parse);
        let mine = args
            .get("assigned_to_me")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let mut tasks = self
            .store
            .list(ctx.session_id, status)
            .await
            .map_err(|e| format!("list_tasks: {e}"))?;
        if mine {
            tasks.retain(|t| t.owner.as_deref() == Some(ctx.agent_name.as_str()));
        }
        if let Some(n) = limit {
            tasks.truncate(n);
        }
        let count = tasks.len();
        Ok(json!({ "tasks": tasks, "count": count }))
    }
}

// ---- get_task (reader) ----

pub struct GetTaskTool {
    pub store: BoardStore,
}

#[async_trait]
impl Tool for GetTaskTool {
    fn name(&self) -> &str {
        "get_task"
    }
    fn description(&self) -> &str {
        "Read a single task by id. Returns the full task snapshot, or null if not found."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string" }
            },
            "required": ["task_id"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let task_id = args
            .get("task_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'task_id'".to_string())
            .and_then(|s| Uuid::parse_str(s).map_err(|e| format!("bad task_id: {e}")))?;
        let task = self
            .store
            .get(ctx.session_id, task_id)
            .await
            .map_err(|e| format!("get_task: {e}"))?;
        Ok(json!({ "task": task }))
    }
}

// ---------------- registry of built-in tools ----------------

/// Built-in toolset. The agent passes its TOML `[tools].allowed` list
/// through this filter to produce the per-agent registry.
pub fn builtin_tools(
    publisher: Arc<dyn Publisher>,
    store: BoardStore,
    knowledge: Arc<council_knowledge::KnowledgeService>,
    pg_store: Option<council_store::PgStore>,
    sandbox: Option<council_core::SandboxConfig>,
) -> Vec<Arc<dyn Tool>> {
    use crate::tools_git::{GitCommitTool, GitDiffTool, GitLogTool, GitMergeTool, GitStatusTool};
    use crate::tools_kb::{KbGetDocumentTool, KbIngestTool, KbListSourcesTool, KbSearchTool};
    use crate::tools_web::{
        open_memory, MemoryDeleteTool, MemoryGetTool, MemoryListTool, MemorySearchTool,
        MemorySetTool, WebScrapeTool, WebSearchTool,
    };
    use crate::tools_workflow::{ArtifactReadTool, ArtifactWriteTool, CompleteStageTool};

    let memory = open_memory().expect("open memory store");

    vec![
        Arc::new(ReadFileTool),
        Arc::new(WriteFileTool {
            publisher: publisher.clone(),
        }),
        Arc::new(EditFileTool {
            publisher: publisher.clone(),
        }),
        Arc::new(ListDirTool),
        Arc::new(RunCommandTool::new(sandbox)),
        Arc::new(DelegateToTool {
            publisher: publisher.clone(),
            target_channel: "goal".into(),
        }),
        Arc::new(AskUserTool {
            publisher: publisher.clone(),
        }),
        Arc::new(SearchCodeTool),
        Arc::new(WebSearchTool::new()),
        Arc::new(WebScrapeTool::new(knowledge.clone())),
        Arc::new(MemorySetTool(memory.clone())),
        Arc::new(MemoryGetTool(memory.clone())),
        Arc::new(MemoryDeleteTool(memory.clone())),
        Arc::new(MemoryListTool(memory.clone())),
        Arc::new(MemorySearchTool(memory)),
        Arc::new(GitStatusTool),
        Arc::new(GitDiffTool),
        Arc::new(GitLogTool),
        Arc::new(GitCommitTool),
        Arc::new(GitMergeTool),
        // task board — six writers + two readers
        Arc::new(CreateTaskTool {
            publisher: publisher.clone(),
        }),
        Arc::new(ClaimTaskTool {
            publisher: publisher.clone(),
        }),
        Arc::new(UpdateTaskTool {
            publisher: publisher.clone(),
        }),
        Arc::new(CompleteTaskTool {
            publisher: publisher.clone(),
        }),
        Arc::new(FailTaskTool {
            publisher: publisher.clone(),
        }),
        Arc::new(CancelTaskTool {
            publisher: publisher.clone(),
        }),
        Arc::new(ListTasksTool {
            store: store.clone(),
        }),
        Arc::new(GetTaskTool { store }),
        // shared vector knowledge base
        Arc::new(KbIngestTool {
            service: knowledge.clone(),
        }),
        Arc::new(KbSearchTool {
            service: knowledge.clone(),
        }),
        Arc::new(KbGetDocumentTool {
            service: knowledge.clone(),
        }),
        Arc::new(KbListSourcesTool {
            service: knowledge.clone(),
        }),
        // durable workflow & artifact tools
        Arc::new(ArtifactWriteTool {
            pg_store: pg_store.clone(),
            knowledge,
            publisher: publisher.clone(),
        }),
        Arc::new(ArtifactReadTool { pg_store }),
        Arc::new(CompleteStageTool { publisher }),
    ]
}

/// Canonical list of all 35 built-in tool names registered by [`builtin_tools`].
#[allow(dead_code)]
pub const BUILTIN_TOOL_NAMES: &[&str] = &[
    "read_file",
    "write_file",
    "edit_file",
    "list_dir",
    "run_command",
    "delegate_to",
    "ask_user",
    "search_code",
    "web_search",
    "web_scrape",
    "memory_set",
    "memory_get",
    "memory_delete",
    "memory_list",
    "memory_search",
    "git_status",
    "git_diff",
    "git_log",
    "git_commit",
    "git_merge",
    "create_task",
    "claim_task",
    "update_task",
    "complete_task",
    "fail_task",
    "cancel_task",
    "list_tasks",
    "get_task",
    "kb_ingest",
    "kb_search",
    "kb_get_document",
    "kb_list_sources",
    "artifact_write",
    "artifact_read",
    "complete_stage",
];

/// Build a filtered list of tools, keeping only those in `allowed`.
pub fn filter_tools(
    tools: Vec<Arc<dyn Tool>>,
    allowed: &std::collections::BTreeSet<String>,
) -> Vec<Arc<dyn Tool>> {
    tools
        .into_iter()
        .filter(|t| allowed.contains(t.name()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[derive(Default)]
    struct NullPublisher;

    #[async_trait]
    impl Publisher for NullPublisher {
        async fn publish(&self, _env: &EventEnvelope) -> Result<()> {
            Ok(())
        }
    }

    fn jailed_ctx(root: &Path) -> ToolContext {
        ToolContext {
            session_id: Uuid::new_v4(),
            agent_name: "backend_dev".into(),
            project_id: Some(Uuid::new_v4()),
            run_id: Some(Uuid::new_v4()),
            workspace_root: Some(root.to_path_buf()),
        }
    }

    #[tokio::test]
    async fn jailed_file_dir_search_and_command_tools_operate_inside_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = jailed_ctx(dir.path());
        let publisher: Arc<dyn Publisher> = Arc::new(NullPublisher);

        let writer = WriteFileTool {
            publisher: publisher.clone(),
        };
        let write_out = writer
            .execute(
                json!({ "path": "nested/src/app.txt", "content": "hello world" }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(write_out["kind"], "created");

        let editor = EditFileTool { publisher };
        editor
            .execute(
                json!({
                    "path": "nested/src/app.txt",
                    "old": "world",
                    "new": "council"
                }),
                &ctx,
            )
            .await
            .unwrap();

        let reader = ReadFileTool;
        let read_out = reader
            .execute(json!({ "path": "nested/src/app.txt" }), &ctx)
            .await
            .unwrap();
        assert_eq!(read_out["content"], "hello council");

        let lister = ListDirTool;
        let list_out = lister.execute(json!({}), &ctx).await.unwrap();
        assert_eq!(list_out["entries"][0]["name"], "nested");

        let searcher = SearchCodeTool;
        let search_out = searcher
            .execute(json!({ "path": ".", "pattern": "council" }), &ctx)
            .await
            .unwrap();
        assert!(search_out["matches"]
            .as_str()
            .unwrap()
            .contains("hello council"));

        let runner = RunCommandTool::new(None);
        let cmd_out = runner
            .execute(json!({ "command": "pwd" }), &ctx)
            .await
            .unwrap();
        let canon_root = std::fs::canonicalize(dir.path()).unwrap();
        assert_eq!(cmd_out["sandboxed"], false);
        assert_eq!(
            cmd_out["stdout"].as_str().unwrap().trim(),
            canon_root.to_str().unwrap()
        );
    }

    #[tokio::test]
    async fn resolve_workspace_path_rejects_traversal_absolute_and_symlinks() {
        let outer = tempfile::tempdir().unwrap();
        let ws = outer.path().join("workspace");
        let outside = outer.path().join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "top secret").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ws.join("escape_link")).unwrap();

        let ctx = jailed_ctx(&ws);
        let reader = ReadFileTool;
        let writer = WriteFileTool {
            publisher: Arc::new(NullPublisher),
        };
        let runner = RunCommandTool::new(None);

        let err_rel = reader
            .execute(json!({ "path": "../outside/secret.txt" }), &ctx)
            .await
            .expect_err(".. traversal must be rejected");
        assert!(err_rel.contains("escapes workspace_root"), "got: {err_rel}");

        let err_abs = writer
            .execute(json!({ "path": "/etc/passwd", "content": "nope" }), &ctx)
            .await
            .expect_err("absolute outside path must be rejected");
        assert!(err_abs.contains("escapes workspace_root"), "got: {err_abs}");

        let err_cwd = runner
            .execute(json!({ "command": "ls", "cwd": "../outside" }), &ctx)
            .await
            .expect_err("escaping cwd must be rejected");
        assert!(err_cwd.contains("escapes workspace_root"), "got: {err_cwd}");

        #[cfg(unix)]
        {
            let err_sym = reader
                .execute(json!({ "path": "escape_link/secret.txt" }), &ctx)
                .await
                .expect_err("symlink escape must be rejected");
            assert!(err_sym.contains("escapes workspace_root"), "got: {err_sym}");
        }
    }

    #[test]
    fn all_checked_in_agent_tomls_reference_known_builtin_tools() {
        use std::collections::BTreeSet;

        let unique: BTreeSet<&str> = BUILTIN_TOOL_NAMES.iter().copied().collect();
        assert_eq!(unique.len(), 35, "expected 35 unique built-in tools");

        fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                    out.push(path);
                }
            }
        }

        let agents_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agents");
        let mut tomls = Vec::new();
        collect(&agents_dir, &mut tomls);
        assert_eq!(tomls.len(), 10, "expected 10 checked-in agent TOMLs");

        for path in tomls {
            let text = std::fs::read_to_string(&path).unwrap();
            let spec: council_core::AgentSpec = toml::from_str(&text)
                .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
            for tool in &spec.tools.allowed {
                assert!(
                    unique.contains(tool.as_str()),
                    "unknown tool {:?} in {}",
                    tool,
                    path.display()
                );
            }
        }
    }

    #[tokio::test]
    async fn run_command_host_timeout_returns_error_promptly() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = jailed_ctx(dir.path());
        let runner = RunCommandTool::new(None);
        let start = std::time::Instant::now();
        let err = runner
            .execute(json!({ "command": "sleep 30", "timeout_ms": 250 }), &ctx)
            .await
            .expect_err("hung command should fail with timeout");
        assert!(err.contains("timed out after 250ms"), "got: {err}");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "host timeout took {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn live_run_command_tool_runs_in_docker_sandbox_with_jailed_sub_cwd() {
        let Some(image) = crate::sandbox::detect_cached_posix_image().await else {
            eprintln!(
                "skipping live RunCommandTool Docker test (Docker unreachable or no cached POSIX image)"
            );
            return;
        };

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("nested")).unwrap();
        let ctx = jailed_ctx(dir.path());
        let runner = RunCommandTool::new(Some(council_core::SandboxConfig {
            enabled: true,
            image: image.clone(),
            timeout_secs: 30,
            ..Default::default()
        }));

        let out = runner
            .execute(json!({ "command": "pwd", "cwd": "nested" }), &ctx)
            .await
            .expect("sandboxed run_command must succeed");
        assert_eq!(out["sandboxed"], true);
        assert_eq!(out["image"], image);
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "/workspace/nested");

        let escape_err = runner
            .execute(json!({ "command": "pwd", "cwd": "../outside" }), &ctx)
            .await
            .expect_err("escaping cwd must still be rejected before container launch");
        assert!(
            escape_err.contains("escapes workspace_root"),
            "got: {escape_err}"
        );
    }
}

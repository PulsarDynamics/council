# Wire Contract

> **Contract version**: `3` (`council_core::WIRE_CONTRACT_VERSION`)
> **Sources of truth**:
> - [`crates/council-core/src/event.rs`](../crates/council-core/src/event.rs)
> - [`crates/council-core/src/bus.rs`](../crates/council-core/src/bus.rs)
> - [`crates/council-core/src/control.rs`](../crates/council-core/src/control.rs)
> - [`crates/council-core/src/task.rs`](../crates/council-core/src/task.rs)
> - [`crates/council-core/src/workflow.rs`](../crates/council-core/src/workflow.rs)
> - [`crates/council-desktop/src/views/mod.rs`](../crates/council-desktop/src/views/mod.rs)

All cross-process communication uses JSON-encoded UTF-8 payloads over Redis pub/sub and WebSocket (`/ws`).

---

## 1. Redis Channels

| Constant | Channel Name | Payload | Direction |
|---|---|---|---|
| `EVENTS_CHANNEL` | `council:events` | `EventEnvelope` | Agents / Orchestrator -> Orchestrator / Agents / WS |
| `CONTROL_CHANNEL` | `council:control` | `ControlEnvelope` | Orchestrator -> Agents |
| `TASKS_COMMANDS_CHANNEL` | `council:tasks:commands` | `TaskCommandEnvelope` | Agents -> Orchestrator (`board::run`) |
| `WORKFLOW_COMMANDS_CHANNEL` | `council:workflows:commands` | `WorkflowCommandEnvelope` | Agents -> Orchestrator (`workflow::run_command_listener`) |

### Routing Keys (`EventEnvelope.channel`)

Defined in `council_core::channels`:

- `goal` — User goal -> Planner
- `plan` — Planner -> Designer
- `spec` — Designer -> Implementer
- `result` — Implementer -> completion
- `broadcast` — Observability / UI / shared announcements (`AgentMessageDelta` MUST publish here so downstream agents are not woken per token)
- `tasks` — Task board state events (`task_*`)
- `workflow` — Durable AI Company workflow, HITL interrupt, artifact, and knowledge events
- `stage:market_research` — Orchestrator -> `market_researcher`
- `stage:prd_planner` — Orchestrator -> `prd_planner`
- `stage:architect_and_code` — Orchestrator -> Phase 3 engineering stage placeholder
- `stage:architect` — Orchestrator -> system architect (Phase 4 subgraph)
- `stage:backend_dev` — Orchestrator -> backend developer (Phase 4 subgraph)
- `stage:frontend_dev` — Orchestrator -> frontend developer (Phase 4 subgraph)
- `stage:integrator` — Orchestrator -> worktree integrator (Phase 4 subgraph)
- `stage:qa_runner` — Orchestrator -> `qa_runner`

---

## 2. Envelopes

### `EventEnvelope`

```json
{
  "channel": "broadcast",
  "event": {
    "id": "uuid-v4",
    "session_id": "uuid-v4",
    "timestamp": "2026-11-19T00:00:00Z",
    "kind": { "type": "...", "...": "..." }
  }
}
```

### `ControlEnvelope`

```json
{
  "event": { "kind": "...", "...": "..." }
}
```

### `TaskCommandEnvelope`

```json
{
  "command": { "kind": "...", "...": "..." }
}
```

### `WorkflowCommandEnvelope`

```json
{
  "command": { "kind": "...", "...": "..." }
}
```

---

## 3. Event Kinds (`29` total in v3)

Serialized with `#[serde(tag = "type", rename_all = "snake_case")]`.

| `type` | Fields | Notes |
|---|---|---|
| `user_message` | `content: string` | User input or `delegate_to` handoff |
| `agent_message` | `agent: string`, `content: string` | Final assembled agent output |
| `agent_message_delta` | `agent: string`, `delta: string` | Live streaming chunk on `broadcast`; not persisted to history |
| `agent_thinking` | `agent: string`, `content: string` | Intermediate reasoning |
| `tool_call` | `agent: string`, `tool: string`, `args: any` | Tool invocation |
| `tool_result` | `agent: string`, `tool: string`, `result: any`, `error?: string` | Tool outcome |
| `file_change` | `path: string`, `kind: "created" \| "modified" \| "deleted"`, `diff?: string` | Filesystem mutation |
| `agent_status` | `agent: string`, `status: "started" \| "idle" \| "working" \| "stopped" \| "error"` | Lifecycle state |
| `llm_call` | `agent: string`, `model: string`, `prompt_tokens: u32`, `completion_tokens: u32`, `duration_ms: u64` | Token usage & latency |
| `system` | `message: string` | System breadcrumbs / notices |
| `session_created` | `goal: string` | Session initialized |
| `session_completed` | `summary: string` | Session finished cleanly |
| `session_cancelled` | `reason: string` | Aborted mid-loop or between iterations |
| `error` | `source: string`, `message: string` | Subsystem / tool / LLM error |
| `task_created` | `task: Task` | Added in v2 |
| `task_claimed` | `task: Task` | Added in v2 |
| `task_updated` | `task: Task`, `changes: string[]` | Added in v2 |
| `task_completed` | `task: Task` | Added in v2 |
| `task_failed` | `task: Task` | Added in v2 |
| `task_cancelled` | `task: Task` | Added in v2 |
| `workflow_started` | `run_id: Uuid`, `project_id: Uuid`, `template: string`, `idea: string` | Added in v3 |
| `workflow_stage_assigned` | `run_id: Uuid`, `project_id: Uuid`, `stage: WorkflowStage`, `input: any` | Added in v3; populates `ToolContext.{project_id, run_id, workspace_root}` |
| `workflow_stage_changed` | `run_id: Uuid`, `from_stage: WorkflowStage`, `to_stage: WorkflowStage`, `retry_count: u32` | Added in v3 |
| `workflow_completed` | `run_id: Uuid`, `summary: string` | Added in v3 |
| `workflow_failed` | `run_id: Uuid`, `stage: WorkflowStage`, `error: string` | Added in v3 |
| `interrupt_requested` | `interrupt_id: Uuid`, `run_id: Uuid`, `kind: InterruptKind`, `payload: any` | Added in v3 |
| `interrupt_resolved` | `interrupt_id: Uuid`, `run_id: Uuid`, `kind: InterruptKind`, `decision: any` | Added in v3 |
| `artifact_created` | `artifact_id: Uuid`, `run_id: Uuid`, `kind: ArtifactKind`, `version: i32`, `title: string`, `created_by: string` | Added in v3. `ArtifactKind` is `market_research \| prd \| architecture_spec \| api_contract \| qa_report \| implementation_plan` (`implementation_plan` is the planner's fix-and-extend-tests plan; a new value of an existing enum, not a new event type) |
| `knowledge_indexed` | `doc_id: Uuid`, `collection: string`, `source_uri: string`, `chunk_count: usize` | Added in v3 |

### `Task` Schema

```json
{
  "id": "uuid-v4",
  "session_id": "uuid-v4",
  "title": "string",
  "description": "string",
  "status": "pending | claimed | in_progress | completed | failed | cancelled",
  "created_by": "string",
  "owner": "string | null",
  "depends_on": ["uuid-v4"],
  "metadata": {},
  "output": {},
  "error": "string | null",
  "created_at": "RFC3339",
  "updated_at": "RFC3339",
  "claimed_at": "RFC3339 | null",
  "completed_at": "RFC3339 | null"
}
```

---

## 4. Control Events (`council:control`)

Serialized with `#[serde(tag = "kind", rename_all = "snake_case")]`.

| `kind` | Fields | Effect |
|---|---|---|
| `swap_provider` | `agent`, `provider`, `model?`, `reason?` | Summarizes session history and swaps the agent's active provider/model |
| `reset_session` | `agent` | Clears the agent's in-memory session state |
| `providers_changed` | _(none)_ | Fast-path reload of `providers.toml` |
| `cancel_session` | `session_id`, `reason?` | Signals active loops for `session_id` to abort |

---

## 5. Task Commands (`council:tasks:commands`)

Serialized with `#[serde(tag = "kind", rename_all = "snake_case")]`.

| `kind` | Fields |
|---|---|
| `create_task` | `session_id`, `title`, `description?`, `created_by`, `depends_on?`, `metadata?` |
| `claim_task` | `session_id`, `task_id`, `agent` |
| `update_task` | `session_id`, `task_id`, `agent`, `patch: { status?, metadata?, description? }` |
| `complete_task` | `session_id`, `task_id`, `agent`, `output` |
| `fail_task` | `session_id`, `task_id`, `agent`, `error` |
| `cancel_task` | `session_id`, `task_id`, `agent`, `reason` |

---

## 6. Workflow Commands (`council:workflows:commands`)

Serialized with `#[serde(tag = "kind", rename_all = "snake_case")]`.

| `kind` | Fields | Effect |
|---|---|---|
| `complete_stage` | `run_id`, `session_id`, `stage`, `agent`, `output` | Persists stage outputs + checkpoint and advances state machine or creates HITL gate |
| `fail_stage` | `run_id`, `session_id`, `stage`, `agent`, `error` | Marks run `failed`, appends checkpoint, emits `workflow_failed` + `error` |
| `request_ask_user` | `run_id`, `session_id`, `agent`, `question` | Pauses run as `waiting_human` and creates an `ask_user` interrupt |

---

## 7. HITL Resume Payloads (`POST /api/workflows/:id/resume`)

Request body accepts optional `"interrupt_id": "uuid-v4"` alongside the flattened tagged `ResumeDecision`:

- **PRD Review**:
  ```json
  { "kind": "prd_review", "approved": true, "feedback": null }
  ```
- **QA Escalation**:
  ```json
  { "kind": "qa_escalation", "action": "retry", "guidance": "Handle empty payload" }
  ```
  (`"action"` is `"retry" | "abort"`)
- **Ask User**:
  ```json
  { "kind": "ask_user", "answer": "Target mid-market B2B SaaS" }
  ```

### Engineering Subgraph `workflow_stage_assigned.input` Fields

When executing Phase 4 engineering stages (`architect`, `backend_dev`, `frontend_dev`, `integrator`, `qa_runner`) on a Git-backed project, `input` carries isolated worktree coordinates consumed by `AgentLoop` and prompts:

- `workspace_root`: canonical worktree path injected into `ToolContext.workspace_root` (jails file, directory, search, `run_command`, and `git_*` tools)
- `integration_branch` & `integration_worktree`: run integration branch (`council/<short8>`) and checkout path
- `backend_branch` / `frontend_branch` / `branch`: worker branch (`council/<short8>-be`, `council/<short8>-fe`) when active
- `backend_summary` / `frontend_summary`: summaries passed into `integrator` after parallel fan-in
- `bugfix_target`: `"both" | "backend_only" | "frontend_only"`
- `qa_outcome`: `"failed" | "no_tests" | "incomplete"` — how the latest QA pass ended, present only after a non-pass
- `qa_error_trace`: the failure text QA reported (or a generated one when QA gave none)
- `qa_test_gaps`: `string[]` — tests QA found missing or too thin
- `implementation_plan`: the architect's plan for the current QA-driven iteration (fix tasks + tests to add/extend), handed to `backend_dev` / `frontend_dev` / `qa_runner`

### QA report (`complete_stage` output for `qa_runner`)

`qa_runner` always reports a verdict; `output` is one of:

```json
{ "passed": true,  "outcome": "passed",     "summary": "..." }
{ "passed": false, "outcome": "failed",     "error_trace": "...", "missing_tests": ["api: empty filter"] }
{ "passed": false, "outcome": "no_tests",   "error_trace": "...", "missing_tests": ["..."] }
{ "passed": false, "outcome": "incomplete", "error_trace": "what stopped QA from running the checks" }
```

Only `outcome = "passed"` completes the run. Any other outcome (and a bare `passed: false`) increments `retry_count` and re-enters `architect`, which writes an `implementation_plan` artifact and returns it in its `complete_stage` output (`implementation_plan`). A contradictory report (`passed: true` with a non-pass `outcome`) is a non-pass. Once `retry_count` reaches `max_retries` the run pauses on a `qa_escalation` interrupt whose payload also carries `qa_outcome` and `qa_test_gaps`.

A `qa_runner` stage that cannot report at all — its agent crashed, ran out of budget, or the watchdog gave up on it — is not failed: the engine converts the failure into an `incomplete` report and takes the same path.

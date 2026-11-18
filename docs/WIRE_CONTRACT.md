# Wire Contract

> **Contract version**: `2` (`council_core::WIRE_CONTRACT_VERSION`)
> **Sources of truth**:
> - [`crates/council-core/src/event.rs`](../crates/council-core/src/event.rs)
> - [`crates/council-core/src/bus.rs`](../crates/council-core/src/bus.rs)
> - [`crates/council-core/src/control.rs`](../crates/council-core/src/control.rs)
> - [`crates/council-core/src/task.rs`](../crates/council-core/src/task.rs)
> - [`ui/src/lib/types.ts`](../ui/src/lib/types.ts)

All cross-process communication uses JSON-encoded UTF-8 payloads over Redis pub/sub and WebSocket (`/ws`).

---

## 1. Redis Channels

| Constant | Channel Name | Payload | Direction |
|---|---|---|---|
| `EVENTS_CHANNEL` | `council:events` | `EventEnvelope` | Agents / Orchestrator -> Orchestrator / Agents / WS |
| `CONTROL_CHANNEL` | `council:control` | `ControlEnvelope` | Orchestrator -> Agents |
| `TASKS_COMMANDS_CHANNEL` | `council:tasks:commands` | `TaskCommandEnvelope` | Agents -> Orchestrator (`board::run`) |

### Routing Keys (`EventEnvelope.channel`)

Defined in `council_core::channels`:

- `goal` — User goal -> Planner
- `plan` — Planner -> Designer
- `spec` — Designer -> Implementer
- `result` — Implementer -> completion
- `broadcast` — Observability / UI / shared announcements (`AgentMessageDelta` MUST publish here so downstream agents are not woken per token)
- `tasks` — Task board state events (`task_*`)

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

---

## 3. Event Kinds (`20` total in v2)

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

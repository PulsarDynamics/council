# Task Board — Design

> **Status**: design proposal, awaiting sign-off.
> **Scope**: a shared, per-session task board that agents and the UI can read and write.
> **Non-goal**: this doc is not the wire contract. Once approved, the new event kinds and storage layout land in `docs/WIRE_CONTRACT.md` (which doesn't exist yet — see [§ Doc hygiene](#doc-hygiene)).

---

## 1. Why

Today, "the plan" in Council is implicit. The Planner agent publishes a `plan` event whose body is a free-form JSON blob, and downstream agents (Designer, Implementer) have to parse it, hold it in their context, and decide what to do. There is no shared state that says "this is what's outstanding, who owns it, and what's done." Concretely:

- The UI shows a stream of events but no "what is the council doing right now?" view.
- An agent restarting loses the plan (only the message stream remains, and even that is in-memory per session per agent).
- The Implementer can't see that the Designer is still working on a sub-spec — there's no dependency signal.
- There's no way to ask "did we ever try X?" after the fact.

The task board is the answer: a small, structured state object that lives in Redis per session, mutated through well-defined events, and visible to every agent and the UI.

We are **not** redesigning Council. Redis is still the bus. TOML is still how agents are defined. Channels still route messages. The task board is a *new layer* on top of the existing wire — additive, opt-in per agent, and backwards compatible.

## 2. Concepts

| Concept | What it is |
|---|---|
| **Task** | A unit of work, owned by zero or one agent at a time. Has a title, description, status, optional dependencies, and an output slot. |
| **TaskBoard** | The set of all tasks for one session, plus their transition history. Lives in Redis keyed by `session_id`. |
| **TaskEvent** | A wire-contract event representing a state change on a task (created, claimed, completed, …). |
| **TaskCommand** | A bus envelope that an agent publishes to *request* a state change. The orchestrator validates and applies it. |

**Task status machine:**

```
                   ┌──────────────┐
       (created)   │   pending    │
       ───────────▶│              │
                   └──────┬───────┘
                          │ claim
                          ▼
                   ┌──────────────┐
                   │   claimed    │──── cancel ──▶ cancelled
                   └──────┬───────┘
                          │ start  (optional; or claim implies start)
                          ▼
                   ┌──────────────┐
                   │  in_progress │──── cancel ──▶ cancelled
                   └─┬───────┬────┘
                     │       │
              complete│       │fail
                     ▼       ▼
                completed  failed
```

Cancelled and failed are terminal. From any non-terminal state, an owner or the orchestrator can cancel. `claim` and `start` are distinct in the schema but may collapse in practice — a v1 agent can treat `claim` as "I'm picking this up *and* starting now." We keep them as separate transitions so dependency-driven flows (claim a batch, start in order) are possible later without a schema change.

## 3. Wire contract additions

Six new event kinds. Each carries the full `Task` snapshot so consumers don't have to round-trip Redis to render. This is a breaking change to the wire contract; we bump `WIRE_CONTRACT_VERSION` from `1` to `2` and update the UI's TypeScript types in the same PR.

| Event kind | When emitted | Required fields |
|---|---|---|
| `task_created`   | Orchestrator accepted a `CreateTask` command. | `task: Task` |
| `task_claimed`   | Orchestrator accepted a `ClaimTask` command and atomically assigned ownership. | `task: Task` (with `owner` + `claimed_at` set) |
| `task_updated`   | Orchestrator accepted an `UpdateTask` command (status, progress, metadata). | `task: Task`, `changes: [string]` (field names that changed) |
| `task_completed` | Orchestrator accepted a `CompleteTask` command. | `task: Task` (with `output` + `completed_at` set) |
| `task_failed`    | Orchestrator accepted a `FailTask` command, or the agent's LLM loop terminated in error. | `task: Task`, `error: string` |
| `task_cancelled` | Orchestrator accepted a `CancelTask` command, or the session was cancelled. | `task: Task`, `reason: string` |

Total event kinds after this lands: **20** (currently 14; `NOTES.md` and `AGENTS.md` both say 12 — both stale, see [§ Doc hygiene](#doc-hygiene)).

**`Task` shape (Rust + TS mirror):**

```rust
pub struct Task {
    pub id: Uuid,
    pub session_id: Uuid,
    pub title: String,                      // short, human-readable
    pub description: String,                // longer, may be empty
    pub status: TaskStatus,                 // pending | claimed | in_progress | completed | failed | cancelled
    pub created_by: String,                 // agent name, or "user"
    pub owner: Option<String>,              // agent name, set on claim
    pub depends_on: Vec<Uuid>,              // task ids; must be completed before claim
    pub metadata: serde_json::Value,        // free-form, agent-defined
    pub output: Option<serde_json::Value>,  // set on completion; shape is agent-defined
    pub error: Option<String>,              // set on failure
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub claimed_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}
```

## 4. Storage layout in Redis

All keys are namespaced under the session. TTL matches the existing `SESSION_EVENTS_TTL_SECS` (24h).

| Key | Type | Purpose |
|---|---|---|
| `council:session:{sid}:task:{tid}`              | Hash     | The full task document. One field per `Task` property. |
| `council:session:{sid}:tasks:all`               | Sorted set | Score = `created_at` ms. For ordered listing. |
| `council:session:{sid}:tasks:by_status:{status}`| Set      | Task ids in each status. O(1) status queries. |
| `council:session:{sid}:board:commands`          | List     | Last-N task commands, for debugging / replay (not authoritative). |
| `council:session:{sid}:meta` (extend)           | Hash     | Add `task_count: u64` for cheap counting. |

**Why hashes, not JSON blobs:** partial updates (`HSET` of just `status` and `updated_at`) without read-modify-write races; cheaper over the wire for small changes. Matches the existing `council:session:{sid}:meta` pattern.

**Why a status index per status, not a generic secondary index:** the UI's primary view is "show me everything in `pending` / `in_progress` / `done`." Six sets is cheap and matches the access pattern.

## 5. Agent → orchestrator flow (commands)

Agents never write to the board directly. They publish a `TaskCommand` envelope on a new Redis channel `council:tasks:commands`. The orchestrator subscribes, validates, mutates the board atomically, and emits the corresponding `task_*` event on `council:events` (so the UI sees it through the existing WS path).

This mirrors how `ControlEnvelope` already works on `CONTROL_CHANNEL` — one input channel, orchestrator owns the canonical state.

```rust
pub struct TaskCommandEnvelope {
    pub command: TaskCommand,
}

pub enum TaskCommand {
    CreateTask {
        session_id: Uuid,
        title: String,
        description: String,
        created_by: String,
        depends_on: Vec<Uuid>,
        metadata: serde_json::Value,
    },
    ClaimTask { task_id: Uuid, agent: String },
    UpdateTask {
        task_id: Uuid,
        agent: String,
        patch: TaskPatch, // { status?, metadata?, description? }
    },
    CompleteTask {
        task_id: Uuid,
        agent: String,
        output: serde_json::Value,
    },
    FailTask { task_id: Uuid, agent: String, error: String },
    CancelTask { task_id: Uuid, agent: String, reason: String },
}
```

**Atomicity for `claim`:** two agents can race. The orchestrator implements claim as a `WATCH`/`MULTI`/`EXEC` Lua script:

```lua
-- KEYS[1] = task hash key
-- ARGV[1] = agent name
-- ARGV[2] = now (RFC3339)
local status = redis.call('HGET', KEYS[1], 'status')
if status ~= 'pending' then return {err = 'not_claimable:' .. status} end
redis.call('HSET', KEYS[1], 'status', 'claimed', 'owner', ARGV[1], 'claimed_at', ARGV[2], 'updated_at', ARGV[2])
redis.call('SMOVE', KEYS[1]:gsub(':task:.+$', ':tasks:by_status:pending'),
                  KEYS[1]:gsub(':task:.+$', ':tasks:by_status:claimed'),
                  ARGV[3])
return 'ok'
```

Same pattern for `complete` (requires `in_progress` + matching owner) and `cancel` (any non-terminal state, by owner or the orchestrator).

**Dependency check on `claim`:** the orchestrator reads `depends_on`, looks up each in the status index, and rejects the claim if any dependency is not `completed`. Returns `{err: 'dependency_unmet:<task_id>'}`. This is the one command that does multiple reads before the write.

## 6. New tools (in `council-agent`)

Six new tools, registered in `builtin_tools()`. Each is gated by the agent's TOML `[tools].allowed` list, same as everything else.

| Tool | Args | Returns |
|---|---|---|
| `create_task`  | `{ title, description?, depends_on?, metadata? }` | `{ task: Task }` |
| `claim_task`   | `{ task_id }` | `{ task: Task }` (or error string) |
| `update_task`  | `{ task_id, status?, metadata?, description? }` | `{ task: Task, changes: [string] }` |
| `complete_task`| `{ task_id, output }` | `{ task: Task }` |
| `fail_task`    | `{ task_id, error }` | `{ task: Task }` |
| `cancel_task`  | `{ task_id, reason }` | `{ task: Task }` |
| `list_tasks`   | `{ status?, assigned_to_me?, limit? }` | `{ tasks: [Task] }` |
| `get_task`     | `{ task_id }` | `{ task: Task }` |

`list_tasks` and `get_task` are read-only — they query Redis directly (read replica of the same `task:*` keys), no command-channel round-trip. This lets agents check the board cheaply without spamming the bus.

The first six are the writers. The tool implementations publish a `TaskCommandEnvelope` to `council:tasks:commands` and return immediately; the resulting `task_*` event arrives on the events channel asynchronously, like `delegate_to` today.

## 7. TOML impact

Zero. Existing agent TOMLs keep working — if `task_*` isn't in `allowed`, the LLM never sees it. To opt in, the agent author adds the names to `[tools].allowed`:

```toml
[tools]
allowed = [
  "read_file", "list_dir", "ask_user", "delegate_to",
  "create_task", "claim_task", "update_task", "complete_task", "list_tasks",
]
```

That's the entire migration lever. No new sections, no required fields.

## 8. UI surface

A new `TaskBoard.svelte` panel alongside the existing `EventStream.svelte`. Two views:

1. **Kanban** (default): three columns — Pending / In Progress / Done. Cards show title, owner, dependency count, age. Click to expand.
2. **List**: full table with all fields, sortable by status / owner / age. Better for sessions with 50+ tasks.

Both views are populated from the WS event stream (no new transport). On `task_*` events, the panel upserts the relevant task. On session load, the panel calls a new `GET /api/sessions/{id}/tasks` to hydrate the initial state (the board is queryable from Redis like sessions are today).

**Where it lives in the layout:** new `+page.svelte` tab or a side panel — a UX call, not a design one. Suggest side panel for the v1, since the EventStream is the main narrative.

## 9. Orchestrator changes (file-by-file)

| File | Change |
|---|---|
| `council-core/src/event.rs`              | Add 6 new `EventKind` variants. Bump `WIRE_CONTRACT_VERSION` const. |
| `council-core/src/task.rs` (new)         | `Task`, `TaskStatus`, `TaskPatch`, `TaskCommand`, `TaskCommandEnvelope`, all Serialize/Deserialize. |
| `council-core/src/bus.rs`                | Add `TASKS_COMMANDS_CHANNEL` const. |
| `council-orchestrator/src/board.rs` (new)| Subscribe to commands channel; apply via Lua; emit state events. |
| `council-orchestrator/src/api.rs`        | Add `GET /api/sessions/{id}/tasks` (read board from Redis). |
| `council-orchestrator/src/lib.rs`        | Wire `board::run(state)` into the orchestrator's startup. |
| `council-agent/src/tools.rs`             | Register the 8 new tools in `builtin_tools()`. |
| `ui/src/lib/types.ts`                    | Mirror the 6 new event kinds + `Task` type. |
| `ui/src/lib/components/TaskBoard.svelte` (new) | Kanban + list views. |
| `ui/src/routes/+page.svelte`             | Add the panel. |

No changes to: `crates/council-core/src/{session,agent,provider,control,error}.rs`. No changes to the agent's LLM loop beyond picking up the new tools.

## 10. Migration / rollout

| Phase | Goal | Acceptance |
|---|---|---|
| **0 — this doc** | Sign-off on the design. | Berk-approved, open questions resolved. |
| **1 — backend, no UI** | `Task` types, Redis storage, command handler, 8 tools, persisted to Redis. UI ignores `task_*` events. | `cargo test` green. A new `e2e_task_board.rs` integration test creates a task via the command channel, claims it, completes it, asserts Redis state and event ordering. |
| **2 — UI** | `TaskBoard.svelte` panel, hydration endpoint, real-time updates. | Manually open the UI on a running session, see tasks appear. |
| **3 — opt-in agents** | Update the three starter agents (Planner, Designer, Implementer) to use `create_task` / `claim_task` / `complete_task`. Existing event-driven flow kept as a fallback. | Run a real session end-to-end; verify the task list reflects the work. |
| **4 — examples** | Add `examples/agents/researcher.toml`-style configs that demonstrate a multi-worker team (one lead that creates tasks, two workers that claim them). | Two example TOMLs + a session recording. |

We can stop after any phase. Phases 1 and 2 are independently shippable — the design degrades gracefully to "tools exist, agents don't use them yet" and "no UI, but `GET /api/sessions/{id}/tasks` works."

## 11. Backwards compatibility

- **Old agents that don't use the board** keep working exactly as today. They see no `task_*` events (they don't subscribe to any task channel) and produce none.
- **Old event flow** (`plan` → `spec` → `result` on the bus) keeps working. The task board is parallel, not replacement. Migrating the starter agents to use the board is Phase 3 and is opt-in per TOML.
- **Old UI** keeps rendering the event stream. The task panel is additive; if the WS client doesn't know the new event kinds, it ignores them (snake_case discriminator is forward-compatible).
- **No new required fields** on any existing event kind. Wire contract bump is a *kind-enumeration* bump, not a field-schema bump — same `Event` envelope, new `kind` discriminators.

## 12. Open questions

1. **Claim semantics:** is "claim" = "I'm starting now," or do we want a separate `start_task`? Phase 1 keeps them distinct; we can collapse in Phase 3 if no agent uses the gap.
2. **Cross-session tasks:** the design is strictly per-session. Should the orchestrator ever link a task from session A as a dependency of a task in session B? Probably not for v1 — it complicates the storage key and the lifecycle. Defer.
3. **Auto-retry on failure:** the orchestrator could automatically re-pend a failed task. Strong *no* for v1; it hides bugs and makes the state machine harder to reason about. Phase 4+ can add an opt-in `retry_count` field.
4. **Sub-tasks:** `parent_task_id`? Useful for the Designer's spec → Implementer's subtask pattern, but the existing channels already handle that. Defer until a real workflow needs it.
5. **Read API authentication:** none today (single-user). Keep it that way.
6. **TTL for failed/cancelled tasks:** the global 24h TTL evens them out. If we want long-lived audit, we'd need a separate "completed" archive. Not a v1 concern.

## 13. Out of scope

- A `lead` agent primitive. The task board is the primitive; "lead" is a pattern an agent implements using the board. We don't model it.
- Team composition / dynamic rosters. Same reasoning — emergent, not structural.
- Per-agent working memory. That's a different problem; the task board is shared mutable state, not personal scratch.
- File attachments on tasks. `output: serde_json::Value` is enough; agents can stash paths in it.
- Notion / Linear / Jira-style persistence. We're in Redis with a 24h TTL; if you want durable, that's a different product.

## Doc hygiene

While reading the code to write this, I found two stale references that should be fixed in the same PR:

- `AGENTS.md` §6 says "12 event types" — actually 14 in `event.rs` (after `AgentMessageDelta` and `SessionCancelled` were added). Will be 20 after this lands.
- `NOTES.md` says "12 event types" and "7 tools" — the binary registers 18 tools today (`read_file`, `write_file`, `edit_file`, `list_dir`, `run_command`, `delegate_to`, `ask_user`, `search_code`, `web_search`, 5 × memory, 4 × git).
- `docs/WIRE_CONTRACT.md` and `docs/AGENT_SCHEMA.md` are referenced in `AGENTS.md` but don't exist. This doc is the first of the bunch. The wire-contract doc should land in Phase 1 with the actual schema; the agent-schema doc can wait.

I can fix these as part of the same PR as Phase 0, or as a separate commit before the work starts. Either works.

---

**Next step:** review the open questions and the event-kinds list. Once that's settled, the implementation phases are clear and low-risk.

# AGENTS.md — Council

> **Audience**: any agent (AI or human) working in this repo. Read this first.
> **Source of truth**: this file. When this and a chat message disagree, this wins.
> **Updates**: keep it current. If you change a convention, update this in the same commit.

---

## 0. Working agreement (the "we" rule)

- This is a **collaborative** project. The user (Berk) and the agent work **together** — shared decisions, not top-down delegation. No "as you commanded" energy. Think "pair-programming partner who happens to be an AI."
- Speak directly. If a direction looks wrong, say so once, plainly, with reasoning. If the user insists, follow their lead.
- Match technical depth: the user is fluent in Rust, Rune, Redis, WebSockets, TOML. Don't over-explain stack basics. Do explain non-obvious tradeoffs.
- Default language: English.

---

## 1. What Council is (and isn't)

**Council is**: a self-contained, multi-agent orchestration system. Rust backend (Axum + Tokio), native GPU-rendered Rust desktop app (`council-desktop` on Rune), Redis pub/sub as the message bus. Agents are TOML configs, not code. Live WebSocket/Redis observability.

**Council is NOT**:
- A general-purpose agent framework. Don't add plugins/hooks for things unrelated to the Planner → Designer → Implementer pipeline (and their variants).
- A SaaS. No auth, multi-tenant, billing. Single-process, single-user (the operator).
- A distributed system. One orchestrator + N agent processes on the same machine, talking over local Redis.

If a contribution doesn't fit one of these, ask before adding it.

---

## 2. Build & dev

```bash
# one-time
cd ~/Desktop/gitlab-repos/council
echo "OPENAI_API_KEY=sk-..." > .env
docker compose up -d                # redis

# dev (two processes + native desktop UI)
cargo run -- serve                  # orchestrator on :8080
cargo run -- agent planner          # in a separate terminal — or use the dev script
cargo run -p council-desktop        # native Rune desktop window
```

Or run `./scripts/dev.sh` to start Redis, the orchestrator, and `council-desktop`.

**Rule of thumb**: if a workflow needs more than three commands to start, add it to `scripts/dev.sh`. Don't let runbook knowledge rot in chat.

---

## 3. Project layout

```
council/
├── Cargo.toml                      # workspace root
├── crates/
│   ├── council-core/               # shared types: Event, Tool, AgentSpec, wire schema
│   ├── council-store/              # PostgreSQL persistence + migrations (`sqlx`)
│   ├── council-knowledge/          # Qdrant hybrid (dense + sparse RRF) + citations
│   ├── council-orchestrator/       # `serve` subcommand — Axum + WS + agent process manager
│   ├── council-agent/              # `agent` subcommand — LLM client + 35 tools + TOML loader
│   └── council-desktop/            # native GPU desktop UI built on `rune` + `rune-kit`
├── agents/                         # starter & AI-company agent TOML configs
│   ├── planner.toml
│   ├── designer.toml
│   ├── implementer.toml
│   └── company/                    # market_researcher, prd_planner, architect, backend_dev, frontend_dev, integrator, qa_runner
├── examples/agents/                # bonus: researcher, code-reviewer, devops
├── services/
│   ├── ingest/                     # optional Docling + ColBERT multimodal sidecar
│   └── dev-sandbox/                # Dockerfile for the agents' `run_command` sandbox image
│                                   # (pnpm + git baked in; built by scripts/dev.sh)
├── docs/                           # design notes, wire contract, agent schema
│   ├── WIRE_CONTRACT.md            # the 29 event types (v3) — full schema
│   ├── TASK_BOARD.md               # per-session Redis task board design
│   ├── AI_COMPANY_PLAN.md          # vector DB + stateful workflow roadmap
│   ├── AGENT_SCHEMA.md             # TOML schema for agent configs
│   └── DEV.md                      # dev workflow, debugging, troubleshooting
├── scripts/
│   └── dev.sh                      # one-shot dev environment bootstrap
├── docker-compose.yml              # redis + postgres + qdrant
├── .env.example
├── README.md
├── NOTES.md                        # project context dump for cold starts
└── AGENTS.md                       # this file
```

When adding a new top-level file/dir, update this tree.

---

## 4. Code conventions

### Rust
- **Edition 2021+** (current stable). Pin MSRV in `Cargo.toml`.
- **No `unsafe`** unless a comment block justifies it. Default to safe Rust.
- **Errors**: `thiserror` for library errors, `anyhow` only in binary entry points (`main.rs`).
- **Async**: `tokio` everywhere. Don't mix runtimes.
- **Tracing**: `tracing` + `tracing-subscriber`. No `println!` in library code.
- **Public API**: every public item gets a doc comment. Internal items can skip.
- **Lints**: `cargo clippy --all-targets -- -D warnings` must pass before commit.

### Desktop UI (`council-desktop` / Rune)
- **Framework**: `rune` + `rune-kit` + `rune-theme-opencode` (`edition = "2024"`, `#![forbid(unsafe_code)]`).
- **Flexbox scrolling**: every flex column between `.h_full()` and `.scroll(..)` needs `.grow(1.0).min_h(0.0)` (use `views::scrollable_pane`).
- **No direct OS chrome workarounds**: use `rune_kit::WindowTitlebar::from_insets(cx.chrome_insets())` and `Chrome { full_size_content: true, ... }`.
- **Headless verification**: keep named scenes in `crates/council-desktop/src/lib.rs` (`SCENES`) working with `--snap` and `--tree`.

### General
- **No dead code**. If you delete a feature, delete the code. Don't comment it out "for later."
- **No magic numbers**. Name them as constants.
- **Comments explain WHY, not WHAT**. If a function needs a comment to explain what it does, rename the function.

### Stage agents must always report
A workflow stage advances only when its agent calls `complete_stage`. An agent
that dies quietly — provider error, exhausted iteration budget, killed process
— would leave the run `running` forever, so **every exit path from a stage
turn publishes `FailStage`** (`WorkflowCommand::FailStage`). Two mechanisms
enforce it:

- **Agent side**: `AgentLoop` publishes `FailStage` when the iteration budget
  runs out, the provider errors, or the model returns an error stop reason.
  Near the end of the budget the agent is told to wrap up, and its tool set
  is narrowed to `complete_stage` / `ask_user` so it *can* only report.
- **Engine side**: the stage watchdog (`crates/council-orchestrator/src/watchdog.rs`)
  fails a stage whose expected agent stopped reporting. Tune with
  `COUNCIL_STAGE_IDLE_GRACE_SECS` and `COUNCIL_STAGE_TIMEOUT_SECS`.

If you add a new way for an agent turn to end, it needs a report.

### QA reports back, the architect re-plans
`qa_runner` never ends a run by failing. Whatever it finds — failing tests, no
tests at all, a toolchain that will not run — it reports a verdict
(`outcome` = `passed | failed | no_tests | incomplete`, see
`docs/WIRE_CONTRACT.md`). Only `passed` completes the run. Every other outcome
goes back to the `architect`, which acts as the planner: it writes an
`implementation_plan` artifact that fixes the findings **and** extends the
tests, and `backend_dev` / `frontend_dev` take that plan as their task list.
The loop is bounded by `max_retries`, then escalates to the operator.

A QA stage that cannot report at all (agent crash, exhausted budget, watchdog)
is converted by `WorkflowEngine::fail_stage` into an `incomplete` report, so it
takes the same path instead of killing the run. Other stages still fail the run
and are re-opened with **Retry run**.

### Slow is not failed
A stage agent that takes longer than expected must never lose its run for it:

- **LLM HTTP clients** limit *silence*, not total time
  (`COUNCIL_LLM_READ_TIMEOUT_SECS`, default 600). A long streamed answer is fine
  as long as bytes keep arriving.
- **Iteration budget** is a window, not a cutoff. `COUNCIL_MAX_ITERATIONS`
  rounds are extended automatically `COUNCIL_MAX_BUDGET_EXTENSIONS` times
  (default 9, so 400 rounds for the default window of 40) and each extension is
  announced as a `system` event. Only the final window triggers the
  wrap-up-and-report behaviour above; it is a runaway-cost guard, not a time
  limit. `0` extensions restores one hard budget.
- **The watchdog never fails an agent that is mid-turn** (`working`), however
  long it is quiet. It fails a stage only when the agent is demonstrably gone:
  it went `idle` / restarted (`started`) without reporting, or the whole
  session has been silent past `COUNCIL_STAGE_TIMEOUT_SECS`.

### Continuing a failed run
A run that failed is re-opened with `POST /api/workflows/:id/retry` (the
console has a **Retry run** button for it). The run goes back to `running` at
the stage it died on and every branch that has not reported is re-dispatched.
The agents pick up from their worktrees, so the work already done survives.

The parallel fan-out has a rule that makes this safe: a branch that reports
after its sibling failed still gets its report **recorded** — the run stays
failed, but the branch's summary and changed files are not thrown away.

---

## 5. Agent authoring

Adding an agent = drop a TOML file in `agents/` (or `examples/agents/`). **No code changes required.**

### TOML schema (sketch — see `docs/AGENT_SCHEMA.md` for full)

```toml
name = "designer"          # MUST match filename stem. Case-sensitive! (Top-level key, no [agent] header)
subscribes = ["plan"]      # channels to listen on
publishes = ["spec"]       # channels to publish to

[model]
provider = "openai"        # openai | openai-responses | anthropic | claude-cli | codex-cli | custom via providers.toml
name = "gpt-5.5"
temperature = 0.3

[prompt]
system = "..."             # the system prompt
template = "..."           # optional wrapper with {{content}} / {{session_id}}

[tools]
allowed = ["read_file", "search_code", "ask_user"]

# Optional — isolate `run_command` inside an ephemeral hardened Docker container
[sandbox]
enabled = true
image = "rust:1.82-bookworm"
network = "none"
memory_mb = 2048
cpus = 2.0
pids_limit = 256
timeout_secs = 120
read_only_root = true
```

### Gotchas (learned the hard way)

- **Agent names are case-sensitive.** A config file `designer.toml` with `name = "Designer"` will silently fail to match. Keep them in sync.
- **Channel names are case-sensitive** and treated as exact strings by Redis. Convention: lowercase_snake.
- **`delegate_to` is the topology primitive.** Any agent can call any other. Don't hardcode caller/callee pairs in prompts.
- **Tool allow-lists are per-agent.** A tool exists in the binary but the agent won't see it unless it's listed in `[tools].allowed`.
- **A sandboxed agent needs an image that has its toolchain.** The stock `node:22` image has no `pnpm`, and the sandbox root is read-only with no network, so an agent asked to run `pnpm check` cannot. Use `council-dev-sandbox:latest` (`services/dev-sandbox/`) — it bakes in pnpm and git — and set `network = "bridge"` so dependencies can be installed.

---

## 6. Wire contract (29 event types, v3)

See `docs/WIRE_CONTRACT.md` and `docs/TASK_BOARD.md` for the full schema. Short version:

`user_message` · `agent_message` · `agent_message_delta` · `agent_thinking` · `tool_call` · `tool_result` · `file_change` · `agent_status` · `llm_call` · `system` · `session_created` · `session_completed` · `session_cancelled` · `error` · `task_created` · `task_claimed` · `task_updated` · `task_completed` · `task_failed` · `task_cancelled` · `workflow_started` · `workflow_stage_assigned` · `workflow_stage_changed` · `workflow_completed` · `workflow_failed` · `interrupt_requested` · `interrupt_resolved` · `artifact_created` · `knowledge_indexed`

**Rules**:
- Every event has a stable `id` (UUID), `session_id`, `timestamp` (RFC3339), and `kind` discriminator.
- Adding a new event type is a breaking change to the wire contract. Bump `WIRE_CONTRACT_VERSION` in `crates/council-core/src/task.rs`, update `docs/WIRE_CONTRACT.md`, and update `crates/council-desktop/src/views/mod.rs` in the same PR.
- The orchestrator never fabricates events. If something happened, it gets a kind. If it didn't, it doesn't.

---

## 7. Testing

- **Unit tests** live next to the code (`#[cfg(test)] mod tests`).
- **Integration tests** in `crates/*/tests/`.
- **E2E test** in `tests/e2e/` — spins up real Redis + orchestrator + one agent, sends a goal, asserts on the event stream.
- **No mocking the LLM.** Either use a real provider (env-driven) or skip the LLM-dependent tests in CI. Mocks drift.
- **`cargo test --workspace` and `cargo clippy --all-targets -- -D warnings` must pass before commit.**

---

## 8. Git conventions

- **Trunk-based.** `main` is always deployable. Feature branches off `main`, merged back via PR.
- **Commit messages**: imperative mood, ≤ 72 char subject, blank line, body. Use `git commit -m` with the body via `git commit -m "subject" -m "body"` (this repo's `.gitmessage` lives at `~/Desktop/gitlab-repos/.gitmessage` — feel free to copy that style).
- **One concern per commit.** Don't bundle "fix Planner" + "rename UI button" + "bump dep."
- **No force-push to `main`.** Ever.
- **PRs**: small, focused, with a one-line description and a "how I tested" line.

---

## 9. Out-of-scope (for now)

- Tauri desktop wrap — parked. Easy to add later since we're already in Rust.
- Multi-tenant / auth — not in scope.
- Custom LLM providers beyond OpenAI-compatible — not in scope until requested.

---

## 10. When in doubt

1. Read this file.
2. Read `docs/WIRE_CONTRACT.md` and `docs/AGENT_SCHEMA.md`.
3. Read `NOTES.md` for the why behind the design.
4. Then ask.

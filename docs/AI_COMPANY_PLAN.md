# AI Company Architecture & Implementation Plan

This document records the agreed roadmap for upgrading Council with a shared vector knowledge base and stateful multi-agent "AI Company" orchestration.

---

## 1. Agreed Architectural Decisions

1. **Orchestration engine**: Rust-native stateful workflow engine (`CompanyState` + `EngineeringState`) inside `council-orchestrator` backed by **PostgreSQL** durable checkpoints and explicit HITL interrupts (`prd_review`, `qa_escalation`, `ask_user`). Redis remains the live event/command bus.
2. **Vector database & retrieval**:
   - **Phase 1**: Pure Rust `KnowledgeBackend` trait with **Qdrant** (`qdrant-client`), hybrid **dense + sparse BM25 Reciprocal Rank Fusion (RRF)** search, and auditable citation payloads (`doc_id`, `source_uri`, `page`, `line_start`, `line_end`, `section`, `bbox`).
   - **Phase 2**: Optional **Docling + ColBERT/ColPali** late-interaction (`MaxSim` + binary quantization) ingestion sidecar (`services/ingest/`, opt-in Docker profile).
3. **Cheapest / free defaults**:
   - Embeddings: configurable via `providers.toml` / env, defaulting to free local Ollama (`nomic-embed-text` / `bge-m3`) or low-cost OpenAI-compatible `/v1/embeddings` endpoints.
   - Live web research: DuckDuckGo HTML zero-key fallback + pluggable Firecrawl / Exa / Tavily backends when API keys are supplied.
4. **Isolation & safety**: Isolated Git worktrees (`main`, `-be`, `-fe`) for parallel `backend_dev` / `frontend_dev` coding, path-jailed file/git tools, and ephemeral Docker container sandboxing (`SandboxRunner`) for `run_command` / QA.

---

## 2. Three-Tier Storage Layer

| Layer | Store | Purpose |
|---|---|---|
| Live bus & task locks | **Redis** | `council:events`, `council:control`, `council:tasks:commands`, WS fanout, atomic task-board state |
| Durable workflow state | **PostgreSQL 17** (`crates/council-store`) | `projects`, `workflow_runs`, `workflow_checkpoints`, `human_interrupts`, `artifacts`, `knowledge_documents` |
| Shared knowledge base | **Qdrant** (`crates/council-knowledge`) | Per-project collections (`project_{id}`) + `company_kb` with hybrid RRF retrieval and auditable citations |

---

## 3. Target Workflow Topology

```
Start
  -> market_research (web_search/web_scrape -> Qdrant)
  -> prd_planner (draft PRD + stories)
  -> human_approval [Postgres interrupt: prd_review]
       |-- Rejected + feedback --> prd_planner
       '-- Approved --> architect (schema + api_contract + bugfix_target)
                          |-- backend_dev  (worktree: -be, Docker sandbox) --\
                          '-- frontend_dev (worktree: -fe, Docker sandbox) ---+--> integrator (merge + typecheck)
                                                                                     |
                                                                                     v
                                                                                 qa_runner (Docker sandbox)
                                                                                     |-- Passed --> Completed
                                                                                     |-- Failed (retries < max) --> architect
                                                                                     '-- Max retries --> human_escalation [Postgres interrupt]
                                                                                                            |-- Retry + guidance --> architect
                                                                                                            '-- Abort --> Aborted
```

---

## 4. Phased Delivery Roadmap

- **Phase 0 — Stabilize Foundation**: Land Task Board v2 WIP cleanly, fix `AgentMessage` handoff & `AgentMessageDelta` broadcast routing, fix live `SwapProvider`, emit `FileChange` events, wire `GET /api/agents` + dynamic UI rail, fix `default_agent_bin()` / `scripts/dev.sh`, clear clippy warnings, and sync docs.
- **Phase 1 — Infrastructure, Postgres Store & Qdrant Knowledge Layer**: Update `docker-compose.yml` (Postgres + Qdrant), add `crates/council-store` and `crates/council-knowledge` (hybrid dense + sparse BM25 RRF), and add `kb_ingest`, `kb_search`, `kb_get_document`, `kb_list_sources` tools.
- **Phase 2 — Live Web Research & Multimodal Sidecar**: Upgrade `web_search`, add `web_scrape` with Qdrant auto-ingest, add `POST /api/projects/:id/documents`, and layer the optional `services/ingest/` Docling + multi-vector `MaxSim` sidecar.
- **Phase 3 — Stateful Workflow Engine + HITL**: Add `CompanyState` / `EngineeringState` & Wire Contract v3 events, Postgres checkpointing, `human_approval` / `human_escalation` / `ask_user` interrupts, artifact tools, and starter `agents/company/` TOMLs (`market_researcher`, `prd_planner`, `qa_runner`).
- **Phase 4 — Engineering Subgraph + Git Worktrees**: Add `WorktreeManager`, `workspace_root` tool jailing, fan-out/fan-in coordinator with smart `bugfix_target` routing, `git_merge` tool, and `architect`, `backend_dev`, `frontend_dev`, `integrator` TOMLs.
- **Phase 5 — Ephemeral Docker Sandbox**: Add `SandboxRunner` (`--cap-drop=ALL`, memory/CPU/PID caps) + `[sandbox]` TOML config for coding, integration, and QA agents.
- **Phase 6 — SvelteKit UI**: Add `WorkflowGraph.svelte`, `InterruptGate.svelte`, artifacts browser, and Qdrant knowledge upload/search with clickable citations.

---

## 5. Implementation Status

All 7 roadmap phases (Phases 0 through 6) are implemented:

| Phase | Scope | Key Modules / Routes |
|---|---|---|
| **0** | Task Board v2 WIP, delta/handoff routing, `SwapProvider`, `/api/agents`, clippy | `council-orchestrator/src/{board,agents,api}.rs` |
| **1** | PostgreSQL store (`sqlx`), Qdrant hybrid RRF + `kb_*` tools | `crates/council-store/`, `crates/council-knowledge/` |
| **2** | Live `web_search` / `web_scrape`, multipart uploads, Docling + MaxSim sidecar | `crates/council-agent/src/tools_web.rs`, `services/ingest/` |
| **3** | Durable `WorkflowEngine`, HITL interrupts, Wire Contract v3, `artifact_*` tools | `crates/council-core/src/workflow.rs`, `council-orchestrator/src/workflow.rs` |
| **4** | `WorktreeManager`, `workspace_root` jailing, parallel `-be` / `-fe`, `git_merge` | `crates/council-orchestrator/src/worktree.rs`, `agents/company/` |
| **5** | Ephemeral Docker `SandboxRunner` & `[sandbox]` TOML policy | `crates/council-agent/src/sandbox.rs`, `docs/AGENT_SCHEMA.md` |
| **6** | `/company` DAG + HITL console, `/knowledge` hybrid search & citations UI | `ui/src/routes/{company,knowledge}/`, `ui/src/lib/components/` |

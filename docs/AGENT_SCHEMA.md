# Council Agent TOML Schema (`agents/**/*.toml`)

> **Source of truth**: `crates/council-core/src/agent.rs` (`AgentSpec`, `ModelConfig`, `PromptConfig`, `ToolsConfig`, `SandboxConfig`) and `crates/council-agent/src/sandbox.rs`.

Adding a new agent to Council requires dropping a `*.toml` file under `agents/` (including nested directories such as `agents/company/`). No code changes are required.

---

## Top-Level Fields

Notice that `name`, `subscribes`, and `publishes` are top-level keys (there is **no** `[agent]` table header).

| Field | Type | Required | Description |
|---|---|---|---|
| `name` | `string` | Yes | Unique agent identifier. **Must match the filename stem exactly** (case-sensitive). E.g. `agents/company/backend_dev.toml` -> `name = "backend_dev"`. |
| `subscribes` | `string[]` | Yes | Redis bus channels / event topics the agent listens to (e.g. `["goal"]`, `["stage:backend_dev"]`). |
| `publishes` | `string[]` | Yes | Declared outbound channels (`["plan", "broadcast"]`, `["workflow", "broadcast"]`). |

---

## `[model]`

| Field | Type | Default | Description |
|---|---|---|---|
| `provider` | `string` | Required | Built-in provider name (`openai`, `openai-chat`, `openai-responses`, `anthropic`, `claude-cli`, `codex-cli`) or custom provider key configured via `~/.config/council/providers.toml` / `COUNCIL_PROVIDER_<NAME>_*`. `claude-cli` and `codex-cli` invoke local Claude Code (`claude -p`) and OpenAI Codex (`codex exec`) CLIs using your subscription login without API keys. |
| `name` | `string` | Required | Model ID (e.g. `gpt-5.5`, `gpt-5.5-pro`, `gpt-5.4`, `gpt-5.4-mini`, `gpt-5.3-codex`, `o3`, `o4-mini`, `claude-sonnet-5-5`, `claude-opus-5-5`, `claude-haiku-5-5`, `sonnet`, `opus`, `haiku`, `fable`). If empty, uses the provider's default model. |
| `temperature` | `f32` | `0.3` | Sampling temperature. |

---

## `[prompt]`

| Field | Type | Default | Description |
|---|---|---|---|
| `system` | `string` | Required | System prompt prepended to every conversation. |
| `template` | `string` | `None` | Optional wrapper applied to rendered incoming triggers. Supports `{{content}}` and `{{session_id}}`. |

---

## `[tools]`

| Field | Type | Required | Description |
|---|---|---|---|
| `allowed` | `string[]` | Yes | Explicit per-agent allow-list of built-in tools (`BUILTIN_TOOL_NAMES` in `crates/council-agent/src/tools.rs`). Tools omitted here are invisible to the LLM. |

Built-in tool names (35 total):

- **Filesystem & Shell**: `read_file`, `write_file`, `edit_file`, `list_dir`, `search_code`, `run_command`
- **Coordination & HITL**: `delegate_to`, `ask_user`
- **Web & Memory**: `web_search`, `web_scrape`, `memory_set`, `memory_get`, `memory_delete`, `memory_list`, `memory_search`
- **Git (worktree-jailed)**: `git_status`, `git_diff`, `git_log`, `git_commit`, `git_merge`
- **Task Board**: `create_task`, `claim_task`, `update_task`, `complete_task`, `fail_task`, `cancel_task`, `list_tasks`, `get_task`
- **Knowledge Base (Qdrant)**: `kb_ingest`, `kb_search`, `kb_get_document`, `kb_list_sources`
- **Workflow & Artifacts**: `artifact_write`, `artifact_read`, `complete_stage`

---

## `[sandbox]` (Optional)

Controls ephemeral Docker container isolation for `run_command` via `SandboxRunner` (`crates/council-agent/src/sandbox.rs`). When omitted or `enabled = false`, `run_command` runs via host `/bin/sh -c` (still jailed to `workspace_root` when set).

| Field | Type | Default | Bounds / Behavior |
|---|---|---|---|
| `enabled` | `bool` | `false` | Enable ephemeral Docker isolation for `run_command`. |
| `image` | `string` | `"debian:bookworm-slim"` | OCI image passed to `docker run`. Leading `-` or whitespace is rejected. Overridden globally by `COUNCIL_SANDBOX_IMAGE`. |
| `network` | `"none" \| "bridge"` | `"none"` | Docker `--network` mode. Keep `"none"` for offline build/test isolation. |
| `memory_mb` | `u32` | `1024` | Container RAM limit (`--memory` & `--memory-swap`, swap disabled). Clamped to `64..=16384`. |
| `cpus` | `f32` | `2.0` | CPU core quota (`--cpus`). Clamped to `0.25..=16.0`. |
| `pids_limit` | `u32` | `256` | Fork/process ceiling (`--pids-limit`). Clamped to `32..=4096`. |
| `timeout_secs` | `u64` | `60` | Hard wall-clock cap per command. Tool `timeout_ms` cannot exceed this ceiling. Clamped to `1..=600`. |
| `read_only_root` | `bool` | `true` | Adds `--read-only` plus `--tmpfs /tmp:rw,nosuid,size=<tmpfs_mb>m` and defaults `HOME=/tmp`. |
| `tmpfs_mb` | `u32` | `256` | Size of writable `/tmp` tmpfs mount in MiB when `read_only_root = true`. Clamped to `16..=4096`. |
| `extra_env` | `table<string, string>` | `{}` | Extra `-e KEY=VAL` pairs injected into the container (`KEY` must match `^[A-Za-z_][A-Za-z0-9_]*$`). |
| `allow_host_fallback` | `bool` | `false` | Fail-closed by default (`false`). If `true`, falls back to host `/bin/sh` when Docker is unreachable. |

### Hardening Flags & Worktree Scoping

Every container invocation runs with:
- `--rm --init --name council-sbx-<short_uuid>`
- `--cap-drop=ALL --security-opt=no-new-privileges:true`
- `-v <canon_workspace_root>:/workspace:rw` and `-w /workspace[/<rel_cwd>]`
- `--entrypoint /bin/sh <image> -c <command>`
- Bounded stdout/stderr capture (`128 KiB` per stream) and explicit `docker rm -f <name>` cleanup on timeout.

> **Why `git_*` tools run on the host**: A Git worktree (`backend_dev`'s `-be`, `frontend_dev`'s `-fe`, `integrator`'s integration tree) stores its `.git` file as a host-absolute `gitdir:` reference to the shared `.git/worktrees/` metadata on the orchestrator machine. Mounting only `workspace_root` inside Docker ensures shell commands cannot access the main repository's `.git/worktrees/` or sibling agent worktrees, while host `git_*` tools remain path-jailed to `workspace_root`.

### Runtime Environment Overrides

- `COUNCIL_SANDBOX_IMAGE`: Override `[sandbox].image` across all sandboxed agents (e.g. a local image preloaded with project toolchains).
- `COUNCIL_SANDBOX_DISABLE=1`: Globally disable Docker containerization for `run_command` (local dev escape hatch).
- `COUNCIL_SANDBOX_ALLOW_HOST_FALLBACK=1`: Fall back to host `/bin/sh` if Docker CLI or daemon is unavailable.

---

## Complete Example (`agents/company/backend_dev.toml` pattern)

```toml
name = "backend_dev"
subscribes = ["stage:backend_dev"]
publishes  = ["workflow", "broadcast"]

[model]
provider    = "openai"
name        = "gpt-4o"
temperature = 0.2

[prompt]
system = "You are the Council AI Company's Backend Developer..."

[tools]
allowed = [
  "read_file", "write_file", "edit_file", "list_dir", "search_code", "run_command",
  "git_status", "git_diff", "git_log", "git_commit",
  "kb_search", "artifact_read", "complete_stage", "ask_user"
]

[sandbox]
enabled        = true
image          = "rust:1.82-bookworm"
network        = "none"
memory_mb      = 2048
cpus           = 2.0
pids_limit     = 256
timeout_secs   = 120
read_only_root = true
tmpfs_mb       = 512
```

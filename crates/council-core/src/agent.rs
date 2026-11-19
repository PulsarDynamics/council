//! Agent configuration loaded from TOML.
//!
//! Adding a new agent is a TOML-drop, not a code change. See `docs/AGENT_SCHEMA.md`
//! for the full schema. Case-sensitive `name` matching the filename stem is
//! required — see AGENTS.md §5 for the gotcha.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Default container image used when `[sandbox].image` is omitted.
pub const DEFAULT_SANDBOX_IMAGE: &str = "debian:bookworm-slim";
/// Default memory cap (MiB) for sandboxed commands.
pub const DEFAULT_SANDBOX_MEMORY_MB: u32 = 1024;
/// Minimum allowed memory cap (MiB) when clamping `[sandbox].memory_mb`.
pub const MIN_SANDBOX_MEMORY_MB: u32 = 64;
/// Maximum allowed memory cap (MiB) when clamping `[sandbox].memory_mb`.
pub const MAX_SANDBOX_MEMORY_MB: u32 = 16_384;
/// Default CPU quota for sandboxed commands.
pub const DEFAULT_SANDBOX_CPUS: f32 = 2.0;
/// Minimum allowed CPU quota when clamping `[sandbox].cpus`.
pub const MIN_SANDBOX_CPUS: f32 = 0.25;
/// Maximum allowed CPU quota when clamping `[sandbox].cpus`.
pub const MAX_SANDBOX_CPUS: f32 = 16.0;
/// Default process/thread cap (`--pids-limit`) for sandboxed commands.
pub const DEFAULT_SANDBOX_PIDS_LIMIT: u32 = 256;
/// Minimum allowed PID limit when clamping `[sandbox].pids_limit`.
pub const MIN_SANDBOX_PIDS_LIMIT: u32 = 32;
/// Maximum allowed PID limit when clamping `[sandbox].pids_limit`.
pub const MAX_SANDBOX_PIDS_LIMIT: u32 = 4096;
/// Default execution timeout (seconds) for sandboxed commands.
pub const DEFAULT_SANDBOX_TIMEOUT_SECS: u64 = 60;
/// Minimum allowed sandbox timeout (seconds) when clamping `[sandbox].timeout_secs`.
pub const MIN_SANDBOX_TIMEOUT_SECS: u64 = 1;
/// Maximum allowed sandbox timeout (seconds) when clamping `[sandbox].timeout_secs`.
pub const MAX_SANDBOX_TIMEOUT_SECS: u64 = 600;
/// Default `/tmp` tmpfs mount size (MiB) when `read_only_root` is enabled.
pub const DEFAULT_SANDBOX_TMPFS_MB: u32 = 256;
/// Minimum allowed `/tmp` tmpfs mount size (MiB) when clamping `[sandbox].tmpfs_mb`.
pub const MIN_SANDBOX_TMPFS_MB: u32 = 16;
/// Maximum allowed `/tmp` tmpfs mount size (MiB) when clamping `[sandbox].tmpfs_mb`.
pub const MAX_SANDBOX_TMPFS_MB: u32 = 4096;

/// Parsed agent configuration loaded from an agent TOML file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSpec {
    #[serde(rename = "name")]
    pub name: String,
    pub subscribes: Vec<String>,
    pub publishes: Vec<String>,
    pub model: ModelConfig,
    pub prompt: PromptConfig,
    pub tools: ToolsConfig,
    /// Optional ephemeral Docker sandbox configuration for `run_command`.
    #[serde(default)]
    pub sandbox: Option<SandboxConfig>,
}

impl AgentSpec {
    /// Return the active sandbox policy if `[sandbox]` is configured with `enabled = true`.
    pub fn effective_sandbox(&self) -> Option<&SandboxConfig> {
        self.sandbox.as_ref().filter(|s| s.enabled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    /// `openai` | `openrouter` | `ollama` | `azure` | any OpenAI-compatible endpoint.
    pub provider: String,
    pub name: String,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
}

fn default_temperature() -> f32 {
    0.3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptConfig {
    pub system: String,
    /// Optional template for rendering incoming messages into the LLM prompt.
    #[serde(default)]
    pub template: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsConfig {
    /// Names of tools the agent is allowed to invoke. Must be a subset of
    /// tools registered in the `council-agent` binary.
    pub allowed: BTreeSet<String>,
}

/// Network isolation mode for a sandboxed agent container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxNetwork {
    /// Completely disabled networking (`--network none`). Default.
    #[default]
    None,
    /// Standard Docker bridge networking (`--network bridge`).
    Bridge,
}

impl SandboxNetwork {
    /// Return the exact value passed to `docker run --network`.
    pub fn as_docker_arg(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Bridge => "bridge",
        }
    }
}

/// Per-agent ephemeral Docker sandbox policy for `run_command`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxConfig {
    /// Whether `run_command` executes inside an ephemeral Docker container.
    #[serde(default)]
    pub enabled: bool,
    /// Container image used to run commands (can be overridden by `COUNCIL_SANDBOX_IMAGE`).
    #[serde(default = "default_sandbox_image")]
    pub image: String,
    /// Docker `--network` mode (`none` by default).
    #[serde(default)]
    pub network: SandboxNetwork,
    /// Memory cap in MiB (`--memory` and `--memory-swap`).
    #[serde(default = "default_sandbox_memory_mb")]
    pub memory_mb: u32,
    /// CPU core quota (`--cpus`).
    #[serde(default = "default_sandbox_cpus")]
    pub cpus: f32,
    /// Process/thread ceiling (`--pids-limit`).
    #[serde(default = "default_sandbox_pids_limit")]
    pub pids_limit: u32,
    /// Hard command timeout ceiling in seconds.
    #[serde(default = "default_sandbox_timeout_secs")]
    pub timeout_secs: u64,
    /// Mount container root filesystem read-only (`--read-only`) with a writable `/tmp` tmpfs.
    #[serde(default = "default_sandbox_read_only_root")]
    pub read_only_root: bool,
    /// Size in MiB of the writable `/tmp` tmpfs mount when `read_only_root` is enabled.
    #[serde(default = "default_sandbox_tmpfs_mb")]
    pub tmpfs_mb: u32,
    /// Extra environment variables injected via `-e KEY=VAL`.
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
    /// Allow falling back to host `/bin/sh` if the Docker daemon is unreachable.
    #[serde(default)]
    pub allow_host_fallback: bool,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            image: default_sandbox_image(),
            network: SandboxNetwork::None,
            memory_mb: default_sandbox_memory_mb(),
            cpus: default_sandbox_cpus(),
            pids_limit: default_sandbox_pids_limit(),
            timeout_secs: default_sandbox_timeout_secs(),
            read_only_root: default_sandbox_read_only_root(),
            tmpfs_mb: default_sandbox_tmpfs_mb(),
            extra_env: BTreeMap::new(),
            allow_host_fallback: false,
        }
    }
}

fn default_sandbox_image() -> String {
    DEFAULT_SANDBOX_IMAGE.to_string()
}

fn default_sandbox_memory_mb() -> u32 {
    DEFAULT_SANDBOX_MEMORY_MB
}

fn default_sandbox_cpus() -> f32 {
    DEFAULT_SANDBOX_CPUS
}

fn default_sandbox_pids_limit() -> u32 {
    DEFAULT_SANDBOX_PIDS_LIMIT
}

fn default_sandbox_timeout_secs() -> u64 {
    DEFAULT_SANDBOX_TIMEOUT_SECS
}

fn default_sandbox_read_only_root() -> bool {
    true
}

fn default_sandbox_tmpfs_mb() -> u32 {
    DEFAULT_SANDBOX_TMPFS_MB
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLANNER_TOML: &str = r#"
name = "planner"
subscribes = ["goal"]
publishes = ["plan", "broadcast"]

[model]
provider = "openai"
name = "gpt-4o"
temperature = 0.3

[prompt]
system = "You are the Council's Planner."

[tools]
allowed = ["read_file", "ask_user", "delegate_to"]
"#;

    #[test]
    fn parses_minimal_planner_spec() {
        let spec: AgentSpec = toml::from_str(PLANNER_TOML).unwrap();
        assert_eq!(spec.name, "planner");
        assert_eq!(spec.subscribes, vec!["goal"]);
        assert!((spec.model.temperature - 0.3).abs() < f32::EPSILON);
        assert!(spec.sandbox.is_none());
        assert!(spec.effective_sandbox().is_none());
    }

    #[test]
    fn parses_partial_sandbox_block_with_hardened_defaults() {
        let toml_str = format!(
            "{PLANNER_TOML}\n[sandbox]\nenabled = true\nimage = \"rust:1.82-bookworm\"\n"
        );
        let spec: AgentSpec = toml::from_str(&toml_str).unwrap();
        let sbx = spec.effective_sandbox().expect("enabled sandbox");
        assert_eq!(sbx.image, "rust:1.82-bookworm");
        assert_eq!(sbx.network, SandboxNetwork::None);
        assert_eq!(sbx.memory_mb, DEFAULT_SANDBOX_MEMORY_MB);
        assert!((sbx.cpus - DEFAULT_SANDBOX_CPUS).abs() < f32::EPSILON);
        assert_eq!(sbx.pids_limit, DEFAULT_SANDBOX_PIDS_LIMIT);
        assert_eq!(sbx.timeout_secs, DEFAULT_SANDBOX_TIMEOUT_SECS);
        assert!(sbx.read_only_root);
        assert_eq!(sbx.tmpfs_mb, DEFAULT_SANDBOX_TMPFS_MB);
        assert!(sbx.extra_env.is_empty());
        assert!(!sbx.allow_host_fallback);
    }

    #[test]
    fn parses_full_sandbox_block_with_custom_overrides() {
        let toml_str = format!(
            r#"{PLANNER_TOML}
[sandbox]
enabled = true
image = "node:22-bookworm-slim"
network = "bridge"
memory_mb = 2048
cpus = 4.0
pids_limit = 512
timeout_secs = 180
read_only_root = false
tmpfs_mb = 512
allow_host_fallback = true

[sandbox.extra_env]
CI = "true"
PNPM_HOME = "/tmp/pnpm"
"#
        );
        let spec: AgentSpec = toml::from_str(&toml_str).unwrap();
        let sbx = spec.effective_sandbox().expect("enabled sandbox");
        assert_eq!(sbx.image, "node:22-bookworm-slim");
        assert_eq!(sbx.network, SandboxNetwork::Bridge);
        assert_eq!(sbx.network.as_docker_arg(), "bridge");
        assert_eq!(sbx.memory_mb, 2048);
        assert!((sbx.cpus - 4.0).abs() < f32::EPSILON);
        assert_eq!(sbx.pids_limit, 512);
        assert_eq!(sbx.timeout_secs, 180);
        assert!(!sbx.read_only_root);
        assert_eq!(sbx.tmpfs_mb, 512);
        assert!(sbx.allow_host_fallback);
        assert_eq!(sbx.extra_env.get("CI").map(String::as_str), Some("true"));
        assert_eq!(
            sbx.extra_env.get("PNPM_HOME").map(String::as_str),
            Some("/tmp/pnpm")
        );
    }
}

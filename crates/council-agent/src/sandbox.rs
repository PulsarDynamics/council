//! Ephemeral Docker execution sandbox for `run_command`.
//!
//! When an agent's TOML spec enables `[sandbox]`, [`SandboxRunner`] runs shell
//! commands inside a short-lived Docker container mounting ONLY the resolved
//! `workspace_root` at `/workspace:rw`, with capabilities dropped, privilege
//! escalation disabled, read-only rootfs (plus writable `/tmp` tmpfs), and
//! strict memory/CPU/PID/network/timeout limits.

use std::path::{Component, Path};
use std::process::Stdio;
use std::time::Duration;

use council_core::agent::{
    DEFAULT_SANDBOX_CPUS, MAX_SANDBOX_CPUS, MAX_SANDBOX_MEMORY_MB, MAX_SANDBOX_PIDS_LIMIT,
    MAX_SANDBOX_TIMEOUT_SECS, MAX_SANDBOX_TMPFS_MB, MIN_SANDBOX_CPUS, MIN_SANDBOX_MEMORY_MB,
    MIN_SANDBOX_PIDS_LIMIT, MIN_SANDBOX_TIMEOUT_SECS, MIN_SANDBOX_TMPFS_MB,
};
use council_core::SandboxConfig;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tracing::warn;
use uuid::Uuid;

/// Mount point inside the sandbox container for `workspace_root`.
pub const CONTAINER_WORKSPACE_DIR: &str = "/workspace";
/// Container name prefix so timeouts can deterministically `docker rm -f`.
pub const CONTAINER_NAME_PREFIX: &str = "council-sbx-";
/// Maximum bytes buffered per stream (`stdout` and `stderr`) to guard memory.
pub const DEFAULT_OUTPUT_CAP_BYTES: usize = 128 * 1024;
/// Default timeout for unsandboxed host `run_command` executions (milliseconds).
pub const DEFAULT_HOST_TIMEOUT_MS: u64 = 30_000;
/// Maximum allowed timeout for unsandboxed host `run_command` executions (milliseconds).
pub const MAX_HOST_TIMEOUT_MS: u64 = 600_000;

const DOCKER_INFO_TIMEOUT_SECS: u64 = 5;
const DOCKER_RM_TIMEOUT_SECS: u64 = 5;
const STREAM_READ_BUF_BYTES: usize = 4096;
const DOCKER_CLI_INTERNAL_ERROR_CODE: i32 = 125;

/// Errors raised while preparing or running a sandboxed (or host) command.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// Docker CLI or daemon is unavailable and host fallback is disabled.
    #[error("docker sandbox unavailable: {0}")]
    DockerUnavailable(String),

    /// Invalid `[sandbox]` image, env key/value, or container working directory.
    #[error("invalid sandbox configuration: {0}")]
    InvalidConfig(String),

    /// Command execution exceeded its time budget and was killed.
    #[error("command timed out after {0}ms")]
    Timeout(u64),

    /// Underlying OS/process I/O failure.
    #[error("command I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

/// Captured result of running a shell command (sandboxed or host).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Standard output (UTF-8 lossy, capped at [`DEFAULT_OUTPUT_CAP_BYTES`]).
    pub stdout: String,
    /// Standard error (UTF-8 lossy, capped at [`DEFAULT_OUTPUT_CAP_BYTES`]).
    pub stderr: String,
    /// Process exit code (`None` if terminated by signal).
    pub exit_code: Option<i32>,
    /// `true` when executed inside a Docker container.
    pub sandboxed: bool,
    /// Container image tag/name when `sandboxed == true`.
    pub container_image: Option<String>,
    /// `true` when either stdout or stderr exceeded [`DEFAULT_OUTPUT_CAP_BYTES`].
    pub truncated: bool,
}

/// Process-wide environment overrides for `[sandbox]` execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeSandboxOverrides {
    /// Disable Docker sandboxing globally (`COUNCIL_SANDBOX_DISABLE=1|true|yes`).
    pub disabled: bool,
    /// Override the `[sandbox].image` value (`COUNCIL_SANDBOX_IMAGE`).
    pub image_override: Option<String>,
    /// Permit fallback to host `/bin/sh` if Docker is unreachable (`COUNCIL_SANDBOX_ALLOW_HOST_FALLBACK=1|true|yes`).
    pub allow_host_fallback: bool,
}

impl RuntimeSandboxOverrides {
    /// Read sandbox environment overrides from the current process environment.
    pub fn from_env() -> Self {
        Self {
            disabled: env_flag("COUNCIL_SANDBOX_DISABLE"),
            image_override: std::env::var("COUNCIL_SANDBOX_IMAGE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            allow_host_fallback: env_flag("COUNCIL_SANDBOX_ALLOW_HOST_FALLBACK"),
        }
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

fn clamp_cpus(cpus: f32) -> f32 {
    if !cpus.is_finite() {
        DEFAULT_SANDBOX_CPUS
    } else {
        cpus.clamp(MIN_SANDBOX_CPUS, MAX_SANDBOX_CPUS)
    }
}

fn validate_image(image: &str) -> Result<(), SandboxError> {
    let trimmed = image.trim();
    if trimmed.is_empty() {
        return Err(SandboxError::InvalidConfig(
            "sandbox image must not be empty".to_string(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(SandboxError::InvalidConfig(format!(
            "sandbox image {trimmed:?} must not begin with '-'"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(SandboxError::InvalidConfig(format!(
            "sandbox image {trimmed:?} must not contain whitespace or control characters"
        )));
    }
    Ok(())
}

fn validate_env_pair(key: &str, value: &str) -> Result<(), SandboxError> {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return Err(SandboxError::InvalidConfig(
            "sandbox env key must not be empty".to_string(),
        ));
    };
    let valid_first = first.is_ascii_alphabetic() || first == '_';
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid_first || !valid_rest {
        return Err(SandboxError::InvalidConfig(format!(
            "invalid sandbox env key {key:?}; must match ^[A-Za-z_][A-Za-z0-9_]*$"
        )));
    }
    if value.contains('\0') {
        return Err(SandboxError::InvalidConfig(format!(
            "sandbox env value for {key:?} contains NUL byte"
        )));
    }
    Ok(())
}

/// Read an async byte stream to EOF while keeping at most `cap_bytes` in memory.
///
/// Continues draining beyond `cap_bytes` so a noisy child process does not
/// block waiting on a full pipe buffer.
pub async fn read_stream_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    cap_bytes: usize,
) -> std::io::Result<(String, bool)> {
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; STREAM_READ_BUF_BYTES];

    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if captured.len() < cap_bytes {
            let remaining = cap_bytes - captured.len();
            let take = n.min(remaining);
            captured.extend_from_slice(&buf[..take]);
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }

    Ok((String::from_utf8_lossy(&captured).into_owned(), truncated))
}

async fn read_optional_stream<R: AsyncRead + Unpin>(
    stream: Option<R>,
) -> std::io::Result<(String, bool)> {
    match stream {
        Some(reader) => read_stream_capped(reader, DEFAULT_OUTPUT_CAP_BYTES).await,
        None => Ok((String::new(), false)),
    }
}

/// Execute `command` directly via host `/bin/sh -c` with a true timeout covering
/// stdout/stderr collection and child exit.
pub async fn run_host_command(
    workdir: Option<&Path>,
    command: &str,
    timeout_ms: u64,
) -> Result<CommandOutput, SandboxError> {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    if let Some(dir) = workdir {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let wait_res = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        tokio::join!(
            read_optional_stream(stdout),
            read_optional_stream(stderr),
            child.wait()
        )
    })
    .await;

    match wait_res {
        Ok((out_res, err_res, status_res)) => {
            let (out_str, out_trunc) = out_res?;
            let (err_str, err_trunc) = err_res?;
            let status = status_res?;
            Ok(CommandOutput {
                stdout: out_str,
                stderr: err_str,
                exit_code: status.code(),
                sandboxed: false,
                container_image: None,
                truncated: out_trunc || err_trunc,
            })
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(SandboxError::Timeout(timeout_ms))
        }
    }
}

/// Runs shell commands inside hardened, ephemeral Docker containers.
#[derive(Debug, Clone)]
pub struct SandboxRunner {
    config: SandboxConfig,
    overrides: RuntimeSandboxOverrides,
}

impl SandboxRunner {
    /// Create a runner using process environment overrides (`COUNCIL_SANDBOX_*`).
    pub fn new(config: SandboxConfig) -> Self {
        Self::with_overrides(config, RuntimeSandboxOverrides::from_env())
    }

    /// Create a runner with explicit overrides (primarily for deterministic testing).
    pub fn with_overrides(config: SandboxConfig, overrides: RuntimeSandboxOverrides) -> Self {
        Self { config, overrides }
    }

    /// Returns `true` when sandboxing is enabled in TOML and not globally disabled.
    pub fn is_active(&self) -> bool {
        self.config.enabled && !self.overrides.disabled
    }

    /// Returns `true` when host fallback is allowed on Docker unavailability.
    pub fn allow_host_fallback(&self) -> bool {
        self.config.allow_host_fallback || self.overrides.allow_host_fallback
    }

    /// Return the container image after applying `COUNCIL_SANDBOX_IMAGE` if set.
    pub fn effective_image(&self) -> &str {
        self.overrides
            .image_override
            .as_deref()
            .unwrap_or(self.config.image.as_str())
    }

    /// Compute effective timeout in milliseconds, clamped by `[sandbox].timeout_secs`.
    pub fn effective_timeout_ms(&self, requested_ms: Option<u64>) -> u64 {
        let cap_ms = self
            .config
            .timeout_secs
            .clamp(MIN_SANDBOX_TIMEOUT_SECS, MAX_SANDBOX_TIMEOUT_SECS)
            .saturating_mul(1000);
        match requested_ms {
            Some(req) => req.clamp(1, cap_ms),
            None => cap_ms,
        }
    }

    /// Map an optional relative working directory inside `workspace_root` to its
    /// container path under `/workspace`.
    pub fn container_workdir(rel_cwd: Option<&Path>) -> Result<String, SandboxError> {
        let Some(rel) = rel_cwd else {
            return Ok(CONTAINER_WORKSPACE_DIR.to_string());
        };
        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => {
                    let s = seg.to_str().ok_or_else(|| {
                        SandboxError::InvalidConfig(format!(
                            "non-UTF-8 cwd segment in {:?}",
                            rel
                        ))
                    })?;
                    parts.push(s);
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(SandboxError::InvalidConfig(format!(
                        "relative cwd {rel:?} escapes {CONTAINER_WORKSPACE_DIR}"
                    )));
                }
            }
        }
        if parts.is_empty() {
            Ok(CONTAINER_WORKSPACE_DIR.to_string())
        } else {
            Ok(format!("{CONTAINER_WORKSPACE_DIR}/{}", parts.join("/")))
        }
    }

    /// Build the exact `docker` CLI argument vector for an ephemeral run.
    pub fn build_docker_args(
        &self,
        workspace_root: &Path,
        rel_cwd: Option<&Path>,
        command: &str,
        container_name: &str,
    ) -> Result<Vec<String>, SandboxError> {
        let image = self.effective_image().trim();
        validate_image(image)?;
        if container_name.trim().is_empty() || container_name.starts_with('-') {
            return Err(SandboxError::InvalidConfig(format!(
                "invalid container name {container_name:?}"
            )));
        }

        let ws_str = workspace_root.to_str().ok_or_else(|| {
            SandboxError::InvalidConfig(format!(
                "workspace_root {} is not valid UTF-8",
                workspace_root.display()
            ))
        })?;
        let container_cwd = Self::container_workdir(rel_cwd)?;

        let memory_mb = self
            .config
            .memory_mb
            .clamp(MIN_SANDBOX_MEMORY_MB, MAX_SANDBOX_MEMORY_MB);
        let cpus = clamp_cpus(self.config.cpus);
        let pids_limit = self
            .config
            .pids_limit
            .clamp(MIN_SANDBOX_PIDS_LIMIT, MAX_SANDBOX_PIDS_LIMIT);
        let tmpfs_mb = self
            .config
            .tmpfs_mb
            .clamp(MIN_SANDBOX_TMPFS_MB, MAX_SANDBOX_TMPFS_MB);

        let mut args = vec![
            "run".to_string(),
            "--rm".to_string(),
            "--init".to_string(),
            "--name".to_string(),
            container_name.to_string(),
            "--cap-drop=ALL".to_string(),
            "--security-opt=no-new-privileges:true".to_string(),
            "--pids-limit".to_string(),
            pids_limit.to_string(),
            "--memory".to_string(),
            format!("{memory_mb}m"),
            "--memory-swap".to_string(),
            format!("{memory_mb}m"),
            "--cpus".to_string(),
            format!("{cpus:.2}"),
            "--network".to_string(),
            self.config.network.as_docker_arg().to_string(),
        ];

        if self.config.read_only_root {
            args.push("--read-only".to_string());
            args.push("--tmpfs".to_string());
            args.push(format!("/tmp:rw,nosuid,size={tmpfs_mb}m"));
        }

        if !self.config.extra_env.contains_key("HOME") {
            args.push("-e".to_string());
            args.push("HOME=/tmp".to_string());
        }
        for (k, v) in &self.config.extra_env {
            validate_env_pair(k, v)?;
            args.push("-e".to_string());
            args.push(format!("{k}={v}"));
        }

        args.push("-v".to_string());
        args.push(format!("{ws_str}:{CONTAINER_WORKSPACE_DIR}:rw"));
        args.push("-w".to_string());
        args.push(container_cwd);
        args.push("--entrypoint".to_string());
        args.push("/bin/sh".to_string());
        args.push(image.to_string());
        args.push("-c".to_string());
        args.push(command.to_string());

        Ok(args)
    }

    /// Run `command` inside an ephemeral container mounting `workspace_root`.
    ///
    /// Falls back to host execution only when `COUNCIL_SANDBOX_DISABLE` disables
    /// sandboxing, or when the Docker daemon is unavailable AND `allow_host_fallback`
    /// is explicitly enabled.
    pub async fn run(
        &self,
        workspace_root: &Path,
        rel_cwd: Option<&Path>,
        command: &str,
        timeout_override_ms: Option<u64>,
    ) -> Result<CommandOutput, SandboxError> {
        let canon_root = std::fs::canonicalize(workspace_root)?;
        let timeout_ms = self.effective_timeout_ms(timeout_override_ms);

        let host_dir = match rel_cwd {
            Some(rel) => canon_root.join(rel),
            None => canon_root.clone(),
        };

        if !self.is_active() {
            warn!(
                workspace = %canon_root.display(),
                "sandbox disabled (COUNCIL_SANDBOX_DISABLE or enabled=false); running command on host"
            );
            return run_host_command(Some(&host_dir), command, timeout_ms).await;
        }

        let image = self.effective_image().trim().to_string();
        let short_id = &Uuid::new_v4().simple().to_string()[..16];
        let container_name = format!("{CONTAINER_NAME_PREFIX}{short_id}");
        let args = self.build_docker_args(&canon_root, rel_cwd, command, &container_name)?;

        let mut cmd = Command::new("docker");
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return self
                    .handle_docker_unavailable(
                        "docker CLI binary was not found in PATH",
                        &host_dir,
                        command,
                        timeout_ms,
                    )
                    .await;
            }
            Err(e) => return Err(SandboxError::Io(e)),
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let wait_res = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
            tokio::join!(
                read_optional_stream(stdout),
                read_optional_stream(stderr),
                child.wait()
            )
        })
        .await;

        let (out_str, out_trunc, err_str, err_trunc, status) = match wait_res {
            Ok((out_res, err_res, status_res)) => {
                let (out_str, out_trunc) = out_res?;
                let (err_str, err_trunc) = err_res?;
                let status = status_res?;
                (out_str, out_trunc, err_str, err_trunc, status)
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                cleanup_container(&container_name).await;
                return Err(SandboxError::Timeout(timeout_ms));
            }
        };

        if status.code() == Some(DOCKER_CLI_INTERNAL_ERROR_CODE) && !docker_daemon_reachable().await
        {
            let detail = err_str.trim();
            let reason = if detail.is_empty() {
                "docker daemon is not reachable".to_string()
            } else {
                format!("docker daemon is not reachable ({detail})")
            };
            return self
                .handle_docker_unavailable(&reason, &host_dir, command, timeout_ms)
                .await;
        }

        Ok(CommandOutput {
            stdout: out_str,
            stderr: err_str,
            exit_code: status.code(),
            sandboxed: true,
            container_image: Some(image),
            truncated: out_trunc || err_trunc,
        })
    }

    async fn handle_docker_unavailable(
        &self,
        reason: &str,
        host_dir: &Path,
        command: &str,
        timeout_ms: u64,
    ) -> Result<CommandOutput, SandboxError> {
        if self.allow_host_fallback() {
            warn!(
                reason = %reason,
                workdir = %host_dir.display(),
                "docker sandbox unavailable; falling back to host /bin/sh"
            );
            return run_host_command(Some(host_dir), command, timeout_ms).await;
        }
        Err(SandboxError::DockerUnavailable(format!(
            "{reason}; start Docker or set allow_host_fallback = true / COUNCIL_SANDBOX_DISABLE=1"
        )))
    }
}

async fn docker_daemon_reachable() -> bool {
    let res = tokio::time::timeout(
        Duration::from_secs(DOCKER_INFO_TIMEOUT_SECS),
        Command::new("docker")
            .arg("info")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await;
    matches!(res, Ok(Ok(status)) if status.success())
}

async fn cleanup_container(container_name: &str) {
    let _ = tokio::time::timeout(
        Duration::from_secs(DOCKER_RM_TIMEOUT_SECS),
        Command::new("docker")
            .args(["rm", "-f", container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await;
}

/// Detect whether the Docker daemon is reachable and one of our preferred local
/// POSIX-shell test images is cached on disk (avoids network pulls in CI/offline tests).
#[cfg(test)]
pub(crate) async fn detect_cached_posix_image() -> Option<String> {
    if !docker_daemon_reachable().await {
        return None;
    }
    const CANDIDATES: &[&str] = &[
        "alpine:latest",
        "debian:bookworm-slim",
        "ubuntu:24.04",
        "redis:8.8.4-alpine",
        "postgres:17-alpine",
    ];
    for candidate in CANDIDATES {
        let status = tokio::time::timeout(
            Duration::from_secs(DOCKER_INFO_TIMEOUT_SECS),
            Command::new("docker")
                .args(["image", "inspect", candidate])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        if matches!(status, Ok(Ok(s)) if s.success()) {
            return Some((*candidate).to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use council_core::SandboxNetwork;
    use std::collections::BTreeMap;
    use std::time::Instant;

    #[test]
    fn build_docker_args_includes_all_hardening_flags_and_relative_workdir() {
        let mut extra_env = BTreeMap::new();
        extra_env.insert("CI".to_string(), "1".to_string());
        let cfg = SandboxConfig {
            enabled: true,
            image: "rust:1.82-bookworm".to_string(),
            network: SandboxNetwork::None,
            memory_mb: 1024,
            cpus: 2.0,
            pids_limit: 256,
            timeout_secs: 60,
            read_only_root: true,
            tmpfs_mb: 256,
            extra_env,
            allow_host_fallback: false,
        };
        let runner = SandboxRunner::with_overrides(cfg, RuntimeSandboxOverrides::default());
        let args = runner
            .build_docker_args(
                Path::new("/tmp/ws"),
                Some(Path::new("nested/pkg")),
                "cargo test",
                "council-sbx-abc123",
            )
            .unwrap();

        assert_eq!(args[0], "run");
        assert!(args.contains(&"--rm".to_string()));
        assert!(args.contains(&"--init".to_string()));
        assert!(args.contains(&"--cap-drop=ALL".to_string()));
        assert!(args.contains(&"--security-opt=no-new-privileges:true".to_string()));
        assert!(args.contains(&"--read-only".to_string()));
        assert!(args.contains(&"/tmp:rw,nosuid,size=256m".to_string()));
        assert!(args
            .windows(2)
            .any(|w| w == ["--network", "none"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--memory", "1024m"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--memory-swap", "1024m"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--cpus", "2.00"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--pids-limit", "256"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-e", "HOME=/tmp"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-e", "CI=1"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-v", "/tmp/ws:/workspace:rw"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-w", "/workspace/nested/pkg"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--entrypoint", "/bin/sh"]));
        assert_eq!(
            &args[args.len() - 3..],
            &["rust:1.82-bookworm", "-c", "cargo test"]
        );
    }

    #[test]
    fn build_docker_args_rejects_flag_injection_and_escaping_cwd() {
        let bad_image = SandboxConfig {
            enabled: true,
            image: "--privileged".to_string(),
            ..Default::default()
        };
        let runner = SandboxRunner::with_overrides(bad_image, RuntimeSandboxOverrides::default());
        assert!(matches!(
            runner.build_docker_args(Path::new("/tmp/ws"), None, "id", "council-sbx-1"),
            Err(SandboxError::InvalidConfig(_))
        ));

        let mut bad_env_map = BTreeMap::new();
        bad_env_map.insert("1BAD=KEY".to_string(), "v".to_string());
        let bad_env = SandboxConfig {
            enabled: true,
            extra_env: bad_env_map,
            ..Default::default()
        };
        let runner = SandboxRunner::with_overrides(bad_env, RuntimeSandboxOverrides::default());
        assert!(matches!(
            runner.build_docker_args(Path::new("/tmp/ws"), None, "id", "council-sbx-1"),
            Err(SandboxError::InvalidConfig(_))
        ));

        let ok_runner = SandboxRunner::with_overrides(
            SandboxConfig {
                enabled: true,
                ..Default::default()
            },
            RuntimeSandboxOverrides::default(),
        );
        assert!(matches!(
            ok_runner.build_docker_args(
                Path::new("/tmp/ws"),
                Some(Path::new("../escape")),
                "pwd",
                "council-sbx-1"
            ),
            Err(SandboxError::InvalidConfig(_))
        ));
    }

    #[test]
    fn runtime_overrides_control_image_disable_and_timeout_capping() {
        let cfg = SandboxConfig {
            enabled: true,
            image: "debian:bookworm-slim".to_string(),
            timeout_secs: 30,
            ..Default::default()
        };
        let overrides = RuntimeSandboxOverrides {
            disabled: true,
            image_override: Some("ubuntu:24.04".to_string()),
            allow_host_fallback: true,
        };
        let runner = SandboxRunner::with_overrides(cfg, overrides);
        assert!(!runner.is_active());
        assert!(runner.allow_host_fallback());
        assert_eq!(runner.effective_image(), "ubuntu:24.04");
        assert_eq!(runner.effective_timeout_ms(None), 30_000);
        assert_eq!(runner.effective_timeout_ms(Some(5_000)), 5_000);
        assert_eq!(runner.effective_timeout_ms(Some(999_000)), 30_000);
    }

    #[tokio::test]
    async fn host_command_timeout_kills_hung_process_promptly() {
        let start = Instant::now();
        let err = run_host_command(None, "sleep 30", 250)
            .await
            .expect_err("hung sleep must time out");
        assert!(matches!(err, SandboxError::Timeout(250)), "got: {err}");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timeout took {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn live_docker_sandbox_isolates_rootfs_capabilities_and_network() {
        let Some(image) = detect_cached_posix_image().await else {
            eprintln!(
                "skipping live Docker sandbox test (Docker daemon unreachable or no cached POSIX image)"
            );
            return;
        };

        let ws = tempfile::tempdir().unwrap();
        let sub = ws.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("input.txt"), "from-host").unwrap();

        let runner = SandboxRunner::with_overrides(
            SandboxConfig {
                enabled: true,
                image: image.clone(),
                network: SandboxNetwork::None,
                read_only_root: true,
                timeout_secs: 30,
                ..Default::default()
            },
            RuntimeSandboxOverrides::default(),
        );

        let script = r#"set -e
pwd
cat input.txt
echo ""
printf 'from-sandbox' > output.txt
if touch /etc/council_escape 2>/dev/null; then
  echo "ESCAPE_READ_ONLY" >&2
  exit 11
fi
printf 'tmp-ok' > /tmp/council_tmp_test
grep '^CapEff:' /proc/self/status
echo "ROUTES:$(wc -l < /proc/net/route | tr -d ' ')"
ls -1 /sys/class/net
"#;

        let out = runner
            .run(ws.path(), Some(Path::new("sub")), script, None)
            .await
            .expect("live docker sandbox command should succeed");

        assert!(out.sandboxed);
        assert_eq!(out.container_image.as_deref(), Some(image.as_str()));
        assert_eq!(out.exit_code, Some(0), "stderr: {}", out.stderr);
        assert!(
            out.stdout.contains("/workspace/sub"),
            "stdout: {}",
            out.stdout
        );
        assert!(out.stdout.contains("from-host"), "stdout: {}", out.stdout);
        assert!(
            out.stdout.contains("CapEff:\t0000000000000000"),
            "expected zero effective capabilities, stdout: {}",
            out.stdout
        );
        assert!(
            out.stdout.contains("ROUTES:1"),
            "expected empty routing table (header only) under --network none, stdout: {}",
            out.stdout
        );
        let net_ifaces: Vec<&str> = out
            .stdout
            .lines()
            .skip_while(|l| !l.starts_with("ROUTES:"))
            .skip(1)
            .collect();
        assert!(
            net_ifaces.contains(&"lo")
                && !net_ifaces
                    .iter()
                    .any(|n| n.starts_with("eth") || n.starts_with("en")),
            "expected loopback-only networking (no eth*/en*), got {net_ifaces:?} (stdout: {})",
            out.stdout
        );

        let written = std::fs::read_to_string(sub.join("output.txt")).unwrap();
        assert_eq!(written, "from-sandbox");
    }

    #[tokio::test]
    async fn live_docker_sandbox_timeout_kills_and_cleans_up_container() {
        let Some(image) = detect_cached_posix_image().await else {
            eprintln!(
                "skipping live Docker timeout test (Docker daemon unreachable or no cached POSIX image)"
            );
            return;
        };

        let ws = tempfile::tempdir().unwrap();
        let runner = SandboxRunner::with_overrides(
            SandboxConfig {
                enabled: true,
                image,
                timeout_secs: 30,
                ..Default::default()
            },
            RuntimeSandboxOverrides::default(),
        );

        let start = Instant::now();
        let err = runner
            .run(ws.path(), None, "sleep 30", Some(600))
            .await
            .expect_err("hung container command must time out");
        assert!(matches!(err, SandboxError::Timeout(600)), "got: {err}");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "container timeout took {:?}",
            start.elapsed()
        );

        let ps_out = Command::new("docker")
            .args([
                "ps",
                "-q",
                "--filter",
                &format!("name={CONTAINER_NAME_PREFIX}"),
            ])
            .output()
            .await
            .unwrap();
        let remaining = String::from_utf8_lossy(&ps_out.stdout);
        assert!(
            remaining.trim().is_empty(),
            "unexpected running sandbox containers after timeout: {remaining}"
        );
    }
}

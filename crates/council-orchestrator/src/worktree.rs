//! Isolated Git worktree manager for parallel engineering execution.
//!
//! Creates per-run integration worktrees (`council/<short8>`) and ephemeral worker
//! worktrees (`council/<short8>-be`, `council/<short8>-fe`) so `backend_dev` and
//! `frontend_dev` can commit changes concurrently without colliding on the
//! operator's checkout, then merges worker branches into the integration worktree.

use std::path::{Path, PathBuf};

use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, info, warn};
use uuid::Uuid;

const ENV_WORKTREES_DIR: &str = "COUNCIL_WORKTREES_DIR";

/// Errors returned by [`WorktreeManager`].
#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error("path {0:?} is not a git repository")]
    NotAGitRepo(String),

    #[error("git `{cmd}` failed: {stderr}")]
    GitFailed { cmd: String, stderr: String },

    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
}

/// Location and branch name of a provisioned Git worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeHandle {
    pub branch: String,
    pub path: PathBuf,
}

/// Outcome of merging a worker branch into an integration worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Clean,
    Conflict(Vec<String>),
}

/// Manages per-run Git worktrees under `base_dir` (or `.council-worktrees` next
/// to each repository when `base_dir` is omitted).
#[derive(Debug, Clone, Default)]
pub struct WorktreeManager {
    base_dir: Option<PathBuf>,
}

impl WorktreeManager {
    /// Construct a [`WorktreeManager`] storing worktrees under `base_dir` when set.
    pub fn new(base_dir: Option<PathBuf>) -> Self {
        Self { base_dir }
    }

    /// Construct from `COUNCIL_WORKTREES_DIR` when set and non-empty.
    pub fn from_env() -> Self {
        let base_dir = std::env::var(ENV_WORKTREES_DIR)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self { base_dir }
    }

    /// Directory holding all worktrees (`integration`, `be`, `fe`) for `run_id`.
    pub fn run_dir(&self, repo_path: &Path, run_id: Uuid) -> PathBuf {
        let short = short_run_id(run_id);
        let root = self.base_dir.clone().unwrap_or_else(|| {
            repo_path
                .parent()
                .map(|p| p.join(".council-worktrees"))
                .unwrap_or_else(|| std::env::temp_dir().join("council-worktrees"))
        });
        root.join(short)
    }

    /// Ensure the integration worktree for `run_id` (`council/<short8>`) exists,
    /// branching from `base_branch` on first entry and reusing it on retry rounds.
    pub async fn ensure_integration_worktree(
        &self,
        repo_path: &Path,
        base_branch: &str,
        run_id: Uuid,
    ) -> Result<WorktreeHandle, WorktreeError> {
        ensure_git_repo(repo_path).await?;
        ensure_base_ref(repo_path, base_branch).await?;
        let short = short_run_id(run_id);
        let branch = format!("council/{short}");
        let rdir = self.run_dir(repo_path, run_id);
        tokio::fs::create_dir_all(&rdir).await?;
        let wt_path = rdir.join("integration");

        if wt_path.join(".git").exists() {
            let canon = std::fs::canonicalize(&wt_path)?;
            debug!(run_id = %run_id, branch = %branch, path = %canon.display(), "reusing integration worktree");
            return Ok(WorktreeHandle {
                branch,
                path: canon,
            });
        }

        let repo_str = path_str(repo_path)?;
        let _ = run_git(&["-C", repo_str, "worktree", "prune"]).await;
        let wt_str = path_str(&wt_path)?;

        let ref_name = format!("refs/heads/{branch}");
        let (code, _, _) =
            run_git(&["-C", repo_str, "show-ref", "--verify", "--quiet", &ref_name]).await?;
        if code == 0 {
            run_git_checked(&["-C", repo_str, "worktree", "add", wt_str, &branch]).await?;
        } else {
            run_git_checked(&[
                "-C",
                repo_str,
                "worktree",
                "add",
                "-b",
                &branch,
                wt_str,
                base_branch,
            ])
            .await?;
        }

        let canon = std::fs::canonicalize(&wt_path)?;
        info!(run_id = %run_id, branch = %branch, path = %canon.display(), "created integration worktree");
        Ok(WorktreeHandle {
            branch,
            path: canon,
        })
    }

    /// Provision or reset a worker worktree (`council/<short8>-<role_suffix>`)
    /// checked out cleanly from `integration_branch` via `-B`.
    pub async fn prepare_worker_worktree(
        &self,
        repo_path: &Path,
        integration_branch: &str,
        run_id: Uuid,
        role_suffix: &str,
    ) -> Result<WorktreeHandle, WorktreeError> {
        ensure_git_repo(repo_path).await?;
        ensure_base_ref(repo_path, integration_branch).await?;
        let short = short_run_id(run_id);
        let branch = format!("council/{short}-{role_suffix}");
        let rdir = self.run_dir(repo_path, run_id);
        tokio::fs::create_dir_all(&rdir).await?;
        let wt_path = rdir.join(role_suffix);

        if wt_path.exists() {
            self.remove_worktree(repo_path, &wt_path).await?;
        }

        let repo_str = path_str(repo_path)?;
        let _ = run_git(&["-C", repo_str, "worktree", "prune"]).await;
        let wt_str = path_str(&wt_path)?;

        run_git_checked(&[
            "-C",
            repo_str,
            "worktree",
            "add",
            "-B",
            &branch,
            wt_str,
            integration_branch,
        ])
        .await?;

        let canon = std::fs::canonicalize(&wt_path)?;
        info!(run_id = %run_id, branch = %branch, path = %canon.display(), "prepared worker worktree");
        Ok(WorktreeHandle {
            branch,
            path: canon,
        })
    }

    /// Force-remove a single registered worktree and prune stale git metadata.
    pub async fn remove_worktree(
        &self,
        repo_path: &Path,
        worktree_path: &Path,
    ) -> Result<(), WorktreeError> {
        let repo_str = path_str(repo_path)?;
        if worktree_path.exists() {
            let wt_str = path_str(worktree_path)?;
            let (code, _, stderr) =
                run_git(&["-C", repo_str, "worktree", "remove", "--force", wt_str]).await?;
            if code != 0 {
                warn!(path = %worktree_path.display(), stderr = %stderr, "git worktree remove failed; falling back to directory removal");
                if worktree_path.exists() {
                    tokio::fs::remove_dir_all(worktree_path).await?;
                }
            }
        }
        let _ = run_git(&["-C", repo_str, "worktree", "prune"]).await;
        Ok(())
    }

    /// Remove temporary `-be` and `-fe` worker worktrees for `run_id`, preserving
    /// the `integration` worktree for QA verification.
    pub async fn cleanup_worker_worktrees(
        &self,
        repo_path: &Path,
        run_id: Uuid,
    ) -> Result<(), WorktreeError> {
        let rdir = self.run_dir(repo_path, run_id);
        for suffix in ["be", "fe"] {
            let p = rdir.join(suffix);
            if p.exists() {
                self.remove_worktree(repo_path, &p).await?;
            }
        }
        Ok(())
    }

    /// Remove all worktrees (`be`, `fe`, `integration`) created for `run_id`.
    pub async fn cleanup_run_worktrees(
        &self,
        repo_path: &Path,
        run_id: Uuid,
    ) -> Result<(), WorktreeError> {
        self.cleanup_worker_worktrees(repo_path, run_id).await?;
        let rdir = self.run_dir(repo_path, run_id);
        let integration = rdir.join("integration");
        if integration.exists() {
            self.remove_worktree(repo_path, &integration).await?;
        }
        if rdir.exists() {
            let _ = tokio::fs::remove_dir(&rdir).await;
        }
        Ok(())
    }

    /// Merge `source_branch` into `integration_worktree` using `--no-edit --no-ff`.
    /// On merge conflict, aborts the dirty merge cleanly and returns
    /// [`MergeOutcome::Conflict`] with the unmerged paths.
    pub async fn merge_branch_into(
        &self,
        integration_worktree: &Path,
        source_branch: &str,
    ) -> Result<MergeOutcome, WorktreeError> {
        ensure_git_repo(integration_worktree).await?;
        let wt_str = path_str(integration_worktree)?;
        let msg = format!("Merge branch '{source_branch}'");
        let (code, _, stderr) = run_git(&[
            "-C",
            wt_str,
            "merge",
            "--no-edit",
            "--no-ff",
            "-m",
            &msg,
            source_branch,
        ])
        .await?;
        if code == 0 {
            return Ok(MergeOutcome::Clean);
        }

        let (_, diff_stdout, _) =
            run_git(&["-C", wt_str, "diff", "--name-only", "--diff-filter=U"]).await?;
        let conflicts: Vec<String> = diff_stdout
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        let _ = run_git(&["-C", wt_str, "merge", "--abort"]).await;
        if conflicts.is_empty() {
            return Err(WorktreeError::GitFailed {
                cmd: format!("git merge --no-edit --no-ff {source_branch}"),
                stderr,
            });
        }
        Ok(MergeOutcome::Conflict(conflicts))
    }
}

fn short_run_id(run_id: Uuid) -> String {
    let hex = run_id.simple().to_string();
    hex[..8].to_string()
}

fn path_str(path: &Path) -> Result<&str, WorktreeError> {
    path.to_str().ok_or_else(|| {
        WorktreeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("non-utf8 path: {}", path.display()),
        ))
    })
}

async fn ensure_git_repo(path: &Path) -> Result<(), WorktreeError> {
    if !path.exists() {
        return Err(WorktreeError::NotAGitRepo(path.display().to_string()));
    }
    let p = path_str(path)?;
    let (code, _, _) = run_git(&["-C", p, "rev-parse", "--git-dir"]).await?;
    if code != 0 {
        return Err(WorktreeError::NotAGitRepo(path.display().to_string()));
    }
    Ok(())
}

/// Make sure the repository has a commit to branch from, and that
/// `base_branch` resolves to one.
///
/// A project directory that was just `git init`ed has no commits at all,
/// and `git worktree add` refuses to branch from an unborn branch:
/// `fatal: invalid reference: main`. The same happens when the repository
/// has commits on `master` but the run asks for `main`.
///
/// Neither is worth failing a run over — they are what "here is an empty
/// project folder" looks like. So: create the empty initial commit the
/// repository is missing, and add the base branch if it does not exist yet.
/// An existing branch is never moved.
async fn ensure_base_ref(repo_path: &Path, base_branch: &str) -> Result<(), WorktreeError> {
    let repo = path_str(repo_path)?;

    let (code, _, _) = run_git(&["-C", repo, "rev-parse", "--verify", "HEAD"]).await?;
    if code != 0 {
        // No commits at all: make the first one, on the base branch.
        run_git_checked(&["-C", repo, "checkout", "-B", base_branch]).await?;
        run_git_checked(&[
            "-C",
            repo,
            "commit",
            "--allow-empty",
            "-m",
            "chore: initial commit",
        ])
        .await?;
        info!(path = %repo_path.display(), branch = %base_branch, "created the initial commit for an empty repository");
        return Ok(());
    }

    // The repository has commits. If the base branch does not exist, add
    // it at HEAD — creating a branch, never moving an existing one.
    let ref_name = format!("refs/heads/{base_branch}");
    let (code, _, _) = run_git(&["-C", repo, "show-ref", "--verify", "--quiet", &ref_name]).await?;
    if code != 0 {
        run_git_checked(&["-C", repo, "branch", base_branch, "HEAD"]).await?;
        info!(path = %repo_path.display(), branch = %base_branch, "base branch did not exist; created it at HEAD");
    }
    Ok(())
}

async fn run_git(args: &[&str]) -> Result<(i32, String, String), WorktreeError> {
    let out = Command::new("git").args(args).output().await?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

async fn run_git_checked(args: &[&str]) -> Result<String, WorktreeError> {
    let (code, stdout, stderr) = run_git(args).await?;
    if code != 0 {
        return Err(WorktreeError::GitFailed {
            cmd: format!("git {}", args.join(" ")),
            stderr: stderr.trim().to_string(),
        });
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    fn git_sync(args: &[&str]) {
        let out = StdCommand::new("git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_temp_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_s = repo.to_str().unwrap();
        git_sync(&["-C", repo_s, "init", "-q", "-b", "main"]);
        git_sync(&["-C", repo_s, "config", "user.email", "test@example.com"]);
        git_sync(&["-C", repo_s, "config", "user.name", "Council Test"]);
        std::fs::write(repo.join("README.md"), "# App\n").unwrap();
        git_sync(&["-C", repo_s, "add", "README.md"]);
        git_sync(&["-C", repo_s, "commit", "-q", "-m", "initial commit"]);
        (dir, repo)
    }

    /// A repository that was just `git init`ed: no commits, and the
    /// branch it points at does not exist either.
    fn init_empty_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_s = repo.to_str().unwrap();
        git_sync(&["-C", repo_s, "init", "-q", "-b", "master"]);
        git_sync(&["-C", repo_s, "config", "user.email", "test@example.com"]);
        git_sync(&["-C", repo_s, "config", "user.name", "Council Test"]);
        (dir, repo)
    }

    #[tokio::test]
    async fn parallel_worktrees_isolate_commits_merge_cleanly_and_reset_on_retry() {
        let (dir, repo) = init_temp_repo();
        let mgr = WorktreeManager::new(Some(dir.path().join("worktrees")));
        let run_id = Uuid::new_v4();

        let int_wt = mgr
            .ensure_integration_worktree(&repo, "main", run_id)
            .await
            .expect("ensure integration");
        assert!(int_wt.path.exists());

        // Reusing integration worktree is idempotent.
        let int_wt_again = mgr
            .ensure_integration_worktree(&repo, "main", run_id)
            .await
            .expect("reuse integration");
        assert_eq!(int_wt_again, int_wt);

        // Configure local git identity inside repo (shared .git/config covers worktrees).
        let be_wt = mgr
            .prepare_worker_worktree(&repo, &int_wt.branch, run_id, "be")
            .await
            .expect("prepare be");
        let fe_wt = mgr
            .prepare_worker_worktree(&repo, &int_wt.branch, run_id, "fe")
            .await
            .expect("prepare fe");
        assert_ne!(be_wt.path, fe_wt.path);

        std::fs::write(be_wt.path.join("server.rs"), "pub fn run() {}\n").unwrap();
        git_sync(&["-C", be_wt.path.to_str().unwrap(), "add", "server.rs"]);
        git_sync(&[
            "-C",
            be_wt.path.to_str().unwrap(),
            "commit",
            "-q",
            "-m",
            "backend api",
        ]);

        std::fs::write(fe_wt.path.join("App.svelte"), "<h1>Hi</h1>\n").unwrap();
        git_sync(&["-C", fe_wt.path.to_str().unwrap(), "add", "App.svelte"]);
        git_sync(&[
            "-C",
            fe_wt.path.to_str().unwrap(),
            "commit",
            "-q",
            "-m",
            "frontend ui",
        ]);

        // Operator's main checkout must remain completely clean/untouched.
        assert!(!repo.join("server.rs").exists());
        assert!(!repo.join("App.svelte").exists());

        assert_eq!(
            mgr.merge_branch_into(&int_wt.path, &be_wt.branch)
                .await
                .unwrap(),
            MergeOutcome::Clean
        );
        assert_eq!(
            mgr.merge_branch_into(&int_wt.path, &fe_wt.branch)
                .await
                .unwrap(),
            MergeOutcome::Clean
        );
        assert!(int_wt.path.join("server.rs").exists());
        assert!(int_wt.path.join("App.svelte").exists());

        // Worker retry resets branch -be onto latest merged integration HEAD.
        mgr.cleanup_worker_worktrees(&repo, run_id).await.unwrap();
        assert!(!be_wt.path.exists());
        assert!(!fe_wt.path.exists());
        assert!(int_wt.path.exists());

        let be_retry = mgr
            .prepare_worker_worktree(&repo, &int_wt.branch, run_id, "be")
            .await
            .expect("prepare be retry");
        assert!(be_retry.path.join("App.svelte").exists());

        mgr.cleanup_run_worktrees(&repo, run_id).await.unwrap();
        assert!(!int_wt.path.exists());
        assert!(!be_retry.path.exists());
    }

    #[tokio::test]
    async fn an_empty_repository_gets_an_initial_commit_and_a_base_branch() {
        // A project folder that was just `git init`ed has no commits, and
        // `git worktree add` refuses to branch from an unborn branch.
        // Council makes the commit it needs instead of failing the run.
        let (dir, repo) = init_empty_repo();
        let mgr = WorktreeManager::new(Some(dir.path().join("worktrees")));
        let run_id = Uuid::new_v4();

        let handle = mgr
            .ensure_integration_worktree(&repo, "main", run_id)
            .await
            .expect("integration worktree for an empty repository");

        assert!(handle.path.join(".git").exists());
        let (code, stdout, _) =
            run_git(&["-C", repo.to_str().unwrap(), "log", "--oneline", "main"])
                .await
                .unwrap();
        assert_eq!(code, 0, "the base branch has a commit");
        assert!(stdout.contains("initial commit"), "stdout was {stdout:?}");

        // The worker branch is created from the same base.
        let worker = mgr
            .prepare_worker_worktree(&repo, "main", run_id, "be")
            .await
            .expect("worker worktree for an empty repository");
        assert!(worker.path.join(".git").exists());
    }

    #[tokio::test]
    async fn a_missing_base_branch_is_added_at_head_without_moving_anything() {
        // The repository has commits on `master`, the run asks for `main`.
        // `main` is added at HEAD; `master` is left exactly where it was.
        let (dir, repo) = init_temp_repo();
        let repo_s = repo.to_str().unwrap();
        // The repo has commits on `master`; the run asks for `feature`.
        git_sync(&["-C", repo_s, "branch", "-m", "main", "master"]);
        let mgr = WorktreeManager::new(Some(dir.path().join("worktrees")));
        let run_id = Uuid::new_v4();

        let (code, _, _) = run_git(&["-C", repo_s, "rev-parse", "--verify", "refs/heads/feature"])
            .await
            .unwrap();
        assert_ne!(code, 0, "precondition: the branch does not exist");

        mgr.ensure_integration_worktree(&repo, "feature", run_id)
            .await
            .expect("integration worktree with a new base branch");

        let (code, stdout, _) = run_git(&["-C", repo_s, "branch", "--list"]).await.unwrap();
        assert_eq!(code, 0);
        assert!(stdout.contains("feature"), "the base branch was added");
        assert!(
            stdout.contains("master"),
            "the existing branch is untouched"
        );
    }
}

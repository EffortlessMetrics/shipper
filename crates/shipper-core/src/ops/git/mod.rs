//! Git repository operations (cleanliness, context capture).
//!
//! [`crate::git`] exposes these helpers to embedding applications as
//! `shipper_core::git`.
//!
//! Split:
//!
//! - [`cleanliness`] — `is_git_clean` + `ensure_git_clean`, routing through
//!   [`bin_override`] when `SHIPPER_GIT_BIN` is set.
//! - [`context`] — commit/branch/tag/changed-files/remote queries + the
//!   [`collect_git_context`] aggregator.
//! - [`bin_override`] — parallel helpers that honor `SHIPPER_GIT_BIN`.
//!
//! See `CLAUDE.md` in this folder for architectural rules.

use std::env;
use std::path::Path;
use std::process::Command;

pub(crate) mod bin_override;
pub(crate) mod cleanliness;
pub(crate) mod context;

// Also re-exported by crate::git.
pub use cleanliness::{ensure_git_clean, is_git_clean};

use crate::types::GitContext;

/// Run Git against the selected path, not a repository inherited from a hook
/// or embedding process. `current_dir` alone does not override these variables.
fn repository_command(repo_root: &Path, git_program: &str) -> Command {
    let mut command = Command::new(git_program);
    command.current_dir(repo_root);
    // Repository-local location, storage and view settings reported by
    // `git rev-parse --local-env-vars`, plus the reference namespace override.
    // Keep Git configuration and authentication settings: those may be needed
    // by the caller's Git installation or SHIPPER_GIT_BIN wrapper.
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_PREFIX",
        "GIT_GRAFT_FILE",
        "GIT_SHALLOW_FILE",
        "GIT_REPLACE_REF_BASE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(variable);
    }
    command
}

/// Collect a [`GitContext`] for the current working directory.
///
/// Returns `None` when the CWD is not inside a git repository.
///
/// When `SHIPPER_GIT_BIN` is set, every sub-query is routed through the
/// `bin_override` helpers — there is no silent fallback to the default
/// `git` binary. Without the override, queries go through `context`.
pub fn collect_git_context() -> Option<GitContext> {
    let repo_root = std::env::current_dir().ok()?;
    collect_git_context_at(&repo_root)
}

/// Collect a [`GitContext`] for a specific workspace or repository path.
///
/// Returns `None` when `repo_root` is not inside a git repository.
/// Inherited repository-location and storage overrides do not change the
/// selected path; Git configuration and `SHIPPER_GIT_BIN` are preserved.
pub fn collect_git_context_at(repo_root: &Path) -> Option<GitContext> {
    let git_program = bin_override::git_program();
    if !bin_override::is_repo_root(repo_root, &git_program) {
        return None;
    }

    if env::var("SHIPPER_GIT_BIN").is_ok() {
        let commit = bin_override::get_git_commit(repo_root, &git_program);
        let branch = bin_override::get_git_branch(repo_root, &git_program);
        let tag = bin_override::get_git_tag(repo_root, &git_program);
        let dirty = bin_override::get_git_dirty_status(repo_root, &git_program);
        return Some(GitContext {
            commit,
            branch,
            tag,
            dirty,
        });
    }

    if !context::is_git_repo(repo_root) {
        return None;
    }

    Some(context::get_git_context(repo_root))
}

#[cfg(test)]
mod fixture {
    use super::{Command, Path};

    // A hook can export its own index, object store and configuration.
    // Fixture setup must never commit to that repository.
    pub(super) fn fixture_git() -> Command {
        let mut command = Command::new("git");
        for (key, _) in std::env::vars_os() {
            if key
                .as_encoded_bytes()
                .get(..4)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"GIT_"))
            {
                command.env_remove(key);
            }
        }
        command.env("GIT_CONFIG_NOSYSTEM", "1").env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        );
        command
    }

    pub(super) fn run_git(args: &[&str], cwd: &Path) {
        let out = fixture_git()
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("git binary available in test environment");
        assert!(
            out.status.success(),
            "git {args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if args.first() == Some(&"init") {
            assert!(
                cwd.join(".git").is_dir(),
                "git init did not create a local repository"
            );
        }
    }

    pub(super) fn init_git_repo(dir: &Path) {
        run_git(&["init"], dir);
        run_git(&["config", "user.email", "test@example.com"], dir);
        run_git(&["config", "user.name", "Test User"], dir);
    }

    pub(super) fn make_commit(dir: &Path, msg: &str) {
        run_git(&["commit", "--allow-empty", "-m", msg], dir);
    }

    // A temporary directory can be inside a checkout. Stop discovery there
    // before even a read like git status can refresh the outer index.
    fn stop_discovery(dir: &Path) {
        std::fs::write(dir.join(".git"), "gitdir: missing.git\n").expect("Git discovery boundary");
    }

    pub(super) fn non_repo_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        stop_discovery(dir.path());
        dir
    }

    #[test]
    fn non_repo_fixture_hides_an_enclosing_checkout() {
        let outer = tempfile::tempdir().expect("parent");
        init_git_repo(outer.path());
        let nested = tempfile::tempdir_in(outer.path()).expect("nested");
        assert!(super::context::is_git_repo(nested.path()));
        stop_discovery(nested.path());
        assert!(!super::context::is_git_repo(nested.path()));
        assert!(super::context::is_git_clean(nested.path()).is_err());
    }
}

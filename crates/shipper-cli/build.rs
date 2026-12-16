//! Build-time metadata for `shipper --version`.
//!
//! Emits build metadata consumed by `src/version.rs`:
//!
//! - `SHIPPER_GIT_SHA`        — short git SHA (`git rev-parse --short HEAD`),
//!   or `unknown` outside a checkout. A Git-backed Cargo archive uses its
//!   embedded source information instead.
//! - `SHIPPER_BUILD_PROFILE`  — cargo build profile (`debug`, `release`, etc.),
//!   sourced from the `PROFILE` env var cargo sets for build scripts.
//! - `SHIPPER_RUSTC_VERSION`  — the first line of `rustc --version`, e.g.
//!   `rustc 1.92.0 (abc1234 2026-01-01)`, or `unknown` on failure.
//!
//! Kept deliberately stdlib-only — no `vergen` — so the build cost is a few
//! milliseconds and operators auditing our supply chain have one fewer
//! transitive dependency to vet.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    // A shared target can retain another worktree's absolute Git paths.
    // Give Cargo an absolute input inside this checkout, resolved at run
    // time because Cargo can reuse the build script executable too.
    let script = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("build.rs");
    println!("cargo:rerun-if-changed={}", script.display());
    println!("cargo::rustc-check-cfg=cfg(shipper_packaged)");

    // Both Cargo markers are required to skip checkout-only tests. Even one
    // marker is enough to avoid attributing a vendored crate to a parent repo.
    let original = Path::new("Cargo.toml.orig").is_file();
    let vcs = Path::new(".cargo_vcs_info.json").is_file();
    if original {
        println!("cargo:rerun-if-changed=Cargo.toml.orig");
    }
    if vcs {
        println!("cargo:rerun-if-changed=.cargo_vcs_info.json");
    }
    match (original, vcs) {
        (true, true) => println!("cargo::rustc-cfg=shipper_packaged"),
        (false, false) => {
            emit_git_rerun_hints();
            let git_sha = git_stdout(&["ls-files", "--error-unmatch", "--", "build.rs"])
                .and_then(|_| git_stdout(&["rev-parse", "--short", "HEAD"]))
                .unwrap_or_else(|| "unknown".to_string());
            println!("cargo::rustc-env=SHIPPER_GIT_SHA={git_sha}");
        }
        _ => println!("cargo::rustc-env=SHIPPER_GIT_SHA=unknown"),
    }

    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo::rustc-env=SHIPPER_BUILD_PROFILE={profile}");

    let rustc_version =
        Command::new(std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string()))
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
    println!("cargo::rustc-env=SHIPPER_RUSTC_VERSION={rustc_version}");
}

// Resolve Git paths through Git itself to support linked worktrees.
fn emit_git_rerun_hints() {
    // A missing rerun input makes Cargo rebuild on every invocation. With
    // reftable, even detached HEAD changes are recorded in the table list.
    if let Some(table) = git_path("reftable/tables.list").filter(|p| p.is_file()) {
        println!("cargo:rerun-if-changed={}", table.display());
        return;
    }
    if let Some(head) = git_path("HEAD") {
        println!("cargo:rerun-if-changed={}", head.display());
    }

    if let Some(branch) = git_stdout(&["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git_path(&branch)
    {
        // A commit on a packed branch creates a new loose ref. Watch its
        // nearest existing directory until the ref itself exists.
        if let Some(input) = path.ancestors().find(|p| p.exists()) {
            println!("cargo:rerun-if-changed={}", input.display());
        }
        if !path.is_file()
            && let Some(packed) = git_path("packed-refs").filter(|p| p.is_file())
        {
            println!("cargo:rerun-if-changed={}", packed.display());
        }
    }
}

fn git_path(spec: &str) -> Option<PathBuf> {
    git_stdout(&["rev-parse", "--git-path", spec]).map(PathBuf::from)
}

fn git_stdout(args: &[&str]) -> Option<String> {
    // Hooks can pass their repository and index to Cargo. Let Git discover
    // the checkout containing this package, including linked worktrees.
    Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|stdout| !stdout.is_empty())
}

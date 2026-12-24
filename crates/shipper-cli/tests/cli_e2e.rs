#[path = "support/cargo_proxy.rs"]
mod cargo_proxy;

use std::env;
use std::fs;
use std::path::Path;
use std::thread;

use assert_cmd::Command;
use insta::assert_snapshot;
use predicates::str::contains;
use tempfile::tempdir;
use tiny_http::{Header, Response, Server, StatusCode};

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, content).expect("write");
}

fn create_workspace(root: &Path) {
    write_file(
        &root.join("Cargo.toml"),
        r#"
[workspace]
members = ["demo"]
resolver = "2"
"#,
    );

    write_file(
        &root.join("demo/Cargo.toml"),
        r#"
[package]
name = "demo"
version = "0.1.0"
edition = "2021"
"#,
    );
    write_file(&root.join("demo/src/lib.rs"), "pub fn demo() {}\n");
}

fn normalize_output(raw: &str) -> String {
    let workspace_root = raw
        .lines()
        .find_map(|line| line.strip_prefix("workspace_root: "));
    let state_dir = raw
        .lines()
        .find_map(|line| line.strip_prefix("state_dir: "));
    raw.lines()
        .map(|line| {
            if line.starts_with("plan_id: ") {
                "plan_id: <PLAN_ID>".to_string()
            } else if line.starts_with("Plan ID: ") {
                "Plan ID: <PLAN_ID>".to_string()
            } else if line.starts_with("workspace_root: ") {
                "workspace_root: <WORKSPACE_ROOT>".to_string()
            } else if line.starts_with("state_dir: ") {
                "state_dir: <STATE_DIR>".to_string()
            } else if line.starts_with("    evidence: state_dir: ") {
                let mut evidence = line.to_string();
                if let Some(path) = state_dir {
                    evidence = evidence.replace(path, "<STATE_DIR>");
                }
                if let Some(path) = workspace_root {
                    evidence = evidence.replace(path, "<WORKSPACE_ROOT>");
                }
                evidence
            } else if line.starts_with("state:   ") {
                "state:   <STATE_FILE>".to_string()
            } else if line.starts_with("receipt: ") {
                "receipt: <RECEIPT_FILE>".to_string()
            } else if line.starts_with("cargo: ") {
                "cargo: <CARGO_VERSION>".to_string()
            } else if line.starts_with("git: ") {
                "git: <GIT_VERSION>".to_string()
            } else if line.starts_with("Timestamp: ") {
                "Timestamp: <TIMESTAMP>".to_string()
            } else if line.starts_with("Started: ") {
                "Started: <TIMESTAMP>".to_string()
            } else if line.starts_with("Finished: ") {
                "Finished: <TIMESTAMP>".to_string()
            } else if line.starts_with("Duration: ") {
                "Duration: <DURATION>ms".to_string()
            } else if line.starts_with("  Shipper: ") {
                "  Shipper: <SHIPPER_VERSION>".to_string()
            } else if line.starts_with("  Cargo: ") {
                "  Cargo: <CARGO_VERSION>".to_string()
            } else if line.starts_with("  Rust: ") {
                "  Rust: <RUST_VERSION>".to_string()
            } else if line.starts_with("  Commit: ") {
                "  Commit: <COMMIT>".to_string()
            } else if line.starts_with("  Branch: ") {
                "  Branch: <BRANCH>".to_string()
            } else if line.starts_with("  Tag: ") {
                "  Tag: <TAG>".to_string()
            } else if line.starts_with("git_commit: ") {
                "git_commit: <GIT_COMMIT>".to_string()
            } else if line.starts_with("git_branch: ") {
                "git_branch: <GIT_BRANCH>".to_string()
            } else if line.starts_with("git_dirty: ") {
                "git_dirty: <GIT_DIRTY>".to_string()
            } else {
                line.replace('\\', "/")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn path_sep() -> &'static str {
    if cfg!(windows) { ";" } else { ":" }
}

fn create_fake_cargo_proxy(bin_dir: &Path) {
    #[cfg(windows)]
    {
        fs::write(
            bin_dir.join("cargo.cmd"),
            "@echo off\r\nif \"%1\"==\"publish\" (\r\n  if \"%SHIPPER_FAKE_PUBLISH_EXIT%\"==\"\" (exit /b 0) else (exit /b %SHIPPER_FAKE_PUBLISH_EXIT%)\r\n)\r\n\"%REAL_CARGO%\" %*\r\nexit /b %ERRORLEVEL%\r\n",
        )
        .expect("write fake cargo");
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = bin_dir.join("cargo");
        fs::write(
            &path,
            "#!/usr/bin/env sh\nif [ \"$1\" = \"publish\" ]; then\n  exit \"${SHIPPER_FAKE_PUBLISH_EXIT:-0}\"\nfi\n\"$REAL_CARGO\" \"$@\"\n",
        )
        .expect("write fake cargo");
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
    }
}

struct TestRegistry {
    base_url: String,
    handle: thread::JoinHandle<()>,
}

impl TestRegistry {
    fn join(self) {
        self.handle.join().expect("join server");
    }
}

fn spawn_registry(statuses: Vec<u16>, expected_requests: usize) -> TestRegistry {
    let server = Server::http("127.0.0.1:0").expect("server");
    let base_url = format!("http://{}", server.server_addr());
    let handle = thread::spawn(move || {
        for idx in 0..expected_requests {
            let req = match server.recv_timeout(std::time::Duration::from_secs(30)) {
                Ok(Some(r)) => r,
                _ => break,
            };
            let status = statuses
                .get(idx)
                .copied()
                .or_else(|| statuses.last().copied())
                .unwrap_or(404);
            let resp = Response::from_string("{}")
                .with_status_code(StatusCode(status))
                .with_header(
                    Header::from_bytes("Content-Type", "application/json").expect("header"),
                );
            req.respond(resp).expect("respond");
        }
    });
    TestRegistry { base_url, handle }
}

fn shipper_cmd() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
}

#[path = "support/dry_run.rs"]
mod dry_run;

fn loopback_shipper_cmd() -> Command {
    let mut command = shipper_cmd();
    command.arg("--allow-loopback");
    command
}

#[test]
fn plan_command_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert_snapshot!(
        normalize_output(&stdout),
        @"
    plan_id: <PLAN_ID>
    registry: crates-io (https://crates.io)
    workspace_root: <WORKSPACE_ROOT>

    Total packages to publish: 1
    Plan summary:
      Publishable packages: 1
      Skipped packages: 0
      Internal dependency edges: 0
      Publish levels: 1
      Plan artifact: .shipper/plan.txt (`shipper plan --format json` capture)

      1. demo@0.1.0 (no workspace dependencies)

    Result: plan created; no packages were published
    Next: run preflight with the same manifest, package, configuration, and registry selection
    "
    );
}

#[test]
fn plan_command_with_package_flag() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("demo")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("demo@0.1.0"));
}

#[test]
#[serial_test::serial]
fn doctor_command_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(vec![200], 1);
    let mut cmd = loopback_shipper_cmd();
    cmd.arg("--api-base").arg(&registry.base_url);
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out)
        .expect("utf8")
        .replace(&registry.base_url, "<REGISTRY_URL>");
    registry.join();
    assert_snapshot!(
        normalize_output(&stdout),
        @"
    Shipper Doctor - Diagnostics Report
    ----------------------------------
    workspace_root: <WORKSPACE_ROOT>
    registry: crates-io (<REGISTRY_URL>)
    auth_type: NONE FOUND (set CARGO_REGISTRY_TOKEN)
    state_dir: <STATE_DIR>
    state_dir_exists: false (prospective; write access is unverified)

    cargo: <CARGO_VERSION>
    git: <GIT_VERSION>

    registry_reachable: true
    index_base: <REGISTRY_URL>

    git_context: not a git repository

    Findings:
    ---------
      [blocked] crates.io auth is missing (registry-auth-missing)
        status: blocked
        severity: blocked
        why: ownership checks and live publish require registry credentials before Shipper can prove or execute a release
        evidence: auth_type: NONE FOUND (set CARGO_REGISTRY_TOKEN); registry_token: missing; oidc_request_url: missing; oidc_request_token: missing
        try next:
          - run `cargo login <token>` for local token auth
          - configure Trusted Publishing with `permissions: id-token: write` and `rust-lang/crates-io-auth-action@v1`
          - rerun `shipper doctor` and `shipper preflight`
        docs: docs/how-to/run-in-github-actions.md
      [unknown] state directory is prospective; write access is unverified (state-dir-not-created)
        status: unknown
        severity: warning
        why: publish and resume need a usable directory for state, events, receipts, and locks; a diagnostic does not guarantee future access or durability
        evidence: state_dir: <STATE_DIR>; path is absent; existing parent: <WORKSPACE_ROOT>; no directory or access probe was created
        try next:
          - create the intended directory or select an existing directory with `--state-dir <path>`
          - rerun `shipper doctor` to check effective access
        docs: docs/reference/state-files.md

    Doctor: blocked
    Checks: 8 evaluated, 5 passed, 0 warnings, 1 blocker, 2 unknown
    Unknown: state directory, git context
    Next: shipper doctor — apply the blocking finding remediation, then rerun diagnostics

    Diagnostics complete.
    "
    );
}

#[test]
#[serial_test::serial]
fn doctor_command_detects_trusted_publishing_auth() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(vec![200], 1);
    let mut cmd = loopback_shipper_cmd();
    cmd.arg("--api-base").arg(&registry.base_url);
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .env(
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            "https://example.invalid/oidc",
        )
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "oidc-token")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out)
        .expect("utf8")
        .replace(&registry.base_url, "<REGISTRY_URL>");
    registry.join();
    assert_snapshot!(
        normalize_output(&stdout),
        @"
    Shipper Doctor - Diagnostics Report
    ----------------------------------
    workspace_root: <WORKSPACE_ROOT>
    registry: crates-io (<REGISTRY_URL>)
    auth_type: trusted (detected)
    state_dir: <STATE_DIR>
    state_dir_exists: false (prospective; write access is unverified)

    cargo: <CARGO_VERSION>
    git: <GIT_VERSION>

    registry_reachable: true
    index_base: <REGISTRY_URL>

    git_context: not a git repository

    Findings:
    ---------
      [blocked] Trusted Publishing token exchange is incomplete (trusted-publishing-token-not-minted)
        status: blocked
        severity: blocked
        why: GitHub OIDC request variables are present, but Cargo still needs a short-lived registry token before Shipper can prove ownership or publish
        evidence: auth_type: trusted (detected); registry_token: missing; oidc_request_url: set; oidc_request_token: set
        try next:
          - run `rust-lang/crates-io-auth-action@v1` before invoking Shipper
          - pass `steps.auth.outputs.token` to Shipper as `CARGO_REGISTRY_TOKEN`
          - rerun `shipper doctor` and `shipper preflight`
        docs: docs/how-to/run-in-github-actions.md
      [unknown] state directory is prospective; write access is unverified (state-dir-not-created)
        status: unknown
        severity: warning
        why: publish and resume need a usable directory for state, events, receipts, and locks; a diagnostic does not guarantee future access or durability
        evidence: state_dir: <STATE_DIR>; path is absent; existing parent: <WORKSPACE_ROOT>; no directory or access probe was created
        try next:
          - create the intended directory or select an existing directory with `--state-dir <path>`
          - rerun `shipper doctor` to check effective access
        docs: docs/reference/state-files.md

    Doctor: blocked
    Checks: 8 evaluated, 5 passed, 0 warnings, 1 blocker, 2 unknown
    Unknown: state directory, git context
    Next: shipper doctor — apply the blocking finding remediation, then rerun diagnostics

    Diagnostics complete.
    "
    );
}

#[test]
#[serial_test::serial]
fn doctor_command_reports_partial_trusted_publishing_env() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(vec![200], 1);
    let mut cmd = loopback_shipper_cmd();
    cmd.arg("--api-base").arg(&registry.base_url);
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .env(
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            "https://example.invalid/oidc",
        )
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out)
        .expect("utf8")
        .replace(&registry.base_url, "<REGISTRY_URL>");
    registry.join();
    assert_snapshot!(
        normalize_output(&stdout),
        @"
    Shipper Doctor - Diagnostics Report
    ----------------------------------
    workspace_root: <WORKSPACE_ROOT>
    registry: crates-io (<REGISTRY_URL>)
    auth_type: unknown
    state_dir: <STATE_DIR>
    state_dir_exists: false (prospective; write access is unverified)

    cargo: <CARGO_VERSION>
    git: <GIT_VERSION>

    registry_reachable: true
    index_base: <REGISTRY_URL>

    git_context: not a git repository

    Findings:
    ---------
      [blocked] Trusted Publishing OIDC environment is incomplete (trusted-publishing-oidc-incomplete)
        status: blocked
        severity: blocked
        why: Trusted Publishing requires both GitHub OIDC request variables; a partial environment cannot mint a crates.io token
        evidence: auth_type: unknown; registry_token: missing; oidc_request_url: set; oidc_request_token: missing
        try next:
          - set `permissions: id-token: write` on the release job
          - run Shipper after the GitHub OIDC request URL and token are both available
          - or configure an explicit Cargo token fallback before rerunning preflight
        docs: docs/how-to/run-in-github-actions.md
      [unknown] state directory is prospective; write access is unverified (state-dir-not-created)
        status: unknown
        severity: warning
        why: publish and resume need a usable directory for state, events, receipts, and locks; a diagnostic does not guarantee future access or durability
        evidence: state_dir: <STATE_DIR>; path is absent; existing parent: <WORKSPACE_ROOT>; no directory or access probe was created
        try next:
          - create the intended directory or select an existing directory with `--state-dir <path>`
          - rerun `shipper doctor` to check effective access
        docs: docs/reference/state-files.md

    Doctor: blocked
    Checks: 8 evaluated, 5 passed, 0 warnings, 1 blocker, 2 unknown
    Unknown: state directory, git context
    Next: shipper doctor — apply the blocking finding remediation, then rerun diagnostics

    Diagnostics complete.
    "
    );
}

#[test]
fn doctor_command_warns_on_incomplete_trusted_publishing_workflow() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    write_file(
        &td.path().join(".github/workflows/release.yml"),
        r#"
name: Release

jobs:
  publish:
    runs-on: ubuntu-latest
    steps:
      - uses: rust-lang/crates-io-auth-action@v1
      - run: shipper publish
"#,
    );

    let registry = spawn_registry(vec![200], 1);
    let mut cmd = loopback_shipper_cmd();
    cmd.arg("--api-base").arg(&registry.base_url);
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env("CARGO_REGISTRY_TOKEN", "secret-token")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    registry.join();
    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("auth_type: token (detected)"));
    assert!(stdout.contains(
        "Trusted Publishing workflow prerequisites need review (trusted-publishing-workflow-prerequisites)"
    ));
    assert!(stdout.contains("id_token_write: missing"));
    assert!(stdout.contains("release_environment: missing"));
    assert!(stdout.contains("token_fallback: missing"));
    assert!(!stdout.contains("secret-token"));
}

#[test]
fn doctor_command_warns_when_token_fallback_is_configured() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    write_file(
        &td.path().join(".github/workflows/release.yml"),
        r#"
name: Release

permissions:
  contents: read
  id-token: write

jobs:
  publish:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - uses: rust-lang/crates-io-auth-action@v1
        id: auth
      - run: shipper publish
        env:
          CARGO_REGISTRY_TOKEN: ${{ steps.auth.outputs.token || secrets.CARGO_REGISTRY_TOKEN }}
"#,
    );

    let registry = spawn_registry(vec![200], 1);
    let mut cmd = loopback_shipper_cmd();
    cmd.arg("--api-base").arg(&registry.base_url);
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env("CARGO_REGISTRY_TOKEN", "secret-token")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    registry.join();
    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("auth_type: token (detected)"));
    assert!(stdout.contains(
        "Long-lived Cargo token fallback is configured (trusted-publishing-token-fallback-configured)"
    ));
    assert!(stdout.contains("token_value: redacted"));
    assert!(!stdout.contains("secret-token"));
}

#[test]
fn status_command_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let registry = spawn_registry(vec![404], 1);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("status")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert_snapshot!(
        normalize_output(&stdout),
        @r#"
plan_id: <PLAN_ID>

demo@0.1.0: missing

Result: not published
Publication performed: no
Next: run preflight in the same workspace and registry context before publishing
"#
    );
    registry.join();
}

#[test]
fn preflight_command_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 2);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .env("SHIPPER_CARGO_BIN", dry_run::workspace_cargo(td.path()))
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    let normalized = normalize_output(&stdout);
    // Strip ANSI escape codes for snapshot comparison
    let stripped: String = normalized
        .chars()
        .fold((String::new(), false), |(mut s, in_esc), c| {
            if c == '\x1b' {
                (s, true)
            } else if in_esc {
                (s, c != 'm')
            } else {
                s.push(c);
                (s, false)
            }
        })
        .0;
    assert_snapshot!(
        stripped,
        @r#"
Preflight Report
===============

Plan ID: <PLAN_ID>
Timestamp: <TIMESTAMP>

Token Detected: ✗

Finishability: NOT PROVEN

Packages:
Package     Published New Auth    Owners  Authority  Dry-run
demo@0.1.0  No        Yes -       skipped unverified passed

Summary:
  Total packages: 1
  Already published: 0
  New crates: 1
  Ownership verified: 0
  Dry-run passed: 1
  Estimated registry pacing: at least 0s
    profile=crates-io first_publish=1 updates=0

Proof explanation:
  Proven now:
    - local package dry-run passed for 1 of 1 package.
    - registry version/new-crate checks completed for 1 package.
    - registry pacing estimate generated from the crates-io profile.
  Proof gaps:
    - publish authority was not established for 1 of 1 package; a public owners query does not prove credential scope.
    - no registry token or Trusted Publishing context was detected.
  Failed checks:
    - none.
  Live-release evidence:
    - registry acceptance and post-publish visibility are recorded during publish/resume.

Result: preflight completed with advisory proof gaps; no packages were published
Next: Shipper cannot verify ownership before a first publish. Review the gaps with the release owner. Get explicit approval before publishing or rehearsing with the same selection.
"#
    );
    registry.join();
}

#[test]
fn preflight_command_writes_preflight_events() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 2);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--state-dir")
        .arg(".shipper")
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success();

    let events_path = td.path().join(".shipper").join("events.jsonl");
    assert!(events_path.exists(), "expected {}", events_path.display());
    let events = fs::read_to_string(&events_path).expect("read events");
    assert!(events.contains(r#""type":"preflight_started""#));
    assert!(events.contains(r#""type":"preflight_workspace_verify""#));
    assert!(events.contains(r#""type":"preflight_new_crate_detected""#));
    assert!(events.contains(r#""type":"preflight_ownership_check""#));
    assert!(events.contains(r#""type":"preflight_complete""#));

    let mut inspect = loopback_shipper_cmd();
    let out = inspect
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("inspect-events")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains(r#""type":"preflight_complete""#));

    registry.join();
}

#[test]
fn preflight_command_with_json_flag() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 2);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .env("SHIPPER_CARGO_BIN", dry_run::workspace_cargo(td.path()))
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .arg("--format")
        .arg("json")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    // Verify it's valid JSON
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(json["schema_version"], "shipper.preflight.v1");
    assert!(json["plan_id"].is_string());
    assert_eq!(json["token_detected"], false);
    assert!(json["finishability"].is_string());
    assert!(json["packages"].is_array());
    assert!(json["proofs"].is_array());
    assert!(json["gaps"].is_array());
    assert!(json["failed_checks"].is_array());
    assert_eq!(json["outcome"]["status"], "not_proven");
    assert_eq!(json["outcome"]["publication_performed"], false);
    assert_eq!(json["outcome"]["next_action"]["kind"], "publish");
    assert_eq!(
        json["outcome"]["next_action"]["requires_confirmation"],
        true
    );
    assert!(json["outcome"]["next_action"].get("command").is_none());
    assert_eq!(
        json["outcome"]["next_action"]["reason"],
        "Shipper cannot verify ownership before a first publish. Review the gaps with the release owner. Get explicit approval before publishing or rehearsing with the same selection."
    );
    registry.join();
}

#[test]
fn preflight_command_with_policy_flags() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 4);

    // Test with --policy fast
    let mut cmd = loopback_shipper_cmd();
    cmd.arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--policy")
        .arg("fast")
        .arg("preflight")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success();

    // Test with --verify-mode package
    let mut cmd = loopback_shipper_cmd();
    cmd.arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--verify-mode")
        .arg("package")
        .arg("preflight")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success();

    registry.join();
}

#[test]
#[cfg(unix)]
fn preflight_intentional_skips_emit_no_dry_run_proof_or_cargo_publish() {
    use std::os::unix::fs::PermissionsExt;

    for flags in [
        vec!["--policy", "fast"],
        vec!["--no-verify"],
        vec!["--verify-mode", "none"],
    ] {
        let td = tempdir().expect("tempdir");
        create_workspace(td.path());
        let registry = spawn_registry(vec![404], 2);
        let cargo = td.path().join("cargo-fixture");
        let ledger = td.path().join("cargo-publish-ledger");
        fs::write(
            &cargo,
            r#"#!/bin/sh
if [ "$1" = publish ]; then
    printf '%s\n' "$*" >> "$CARGO_CALL_LEDGER"
    exit 97
fi
exec "$REAL_CARGO" "$@"
"#,
        )
        .expect("write cargo fixture");
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).expect("chmod");
        let output = loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .args(["--allow-dirty", "--skip-ownership-check"])
            .args(flags)
            .args(["preflight", "--preflight-only", "--format", "json"])
            .env("SHIPPER_CARGO_BIN", &cargo)
            .env("REAL_CARGO", cargo_proxy::upstream())
            .env("CARGO_CALL_LEDGER", &ledger)
            .env("CARGO_HOME", td.path().join("cargo-home"))
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
            .output()
            .expect("preflight");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("JSON report");
        assert_eq!(report["finishability"], "not_proven");
        assert_eq!(report["packages"][0]["dry_run_status"], "skipped");
        assert_eq!(report["packages"][0]["dry_run_passed"], false);
        assert_eq!(report["failed_checks"], serde_json::json!([]));
        assert!(
            report["proofs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|proof| proof["id"] != "local_dry_run")
        );
        assert!(
            report["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap["id"] == "dry_run_skipped")
        );
        assert!(
            !ledger.exists(),
            "an intentional skip launched Cargo publish"
        );
        registry.join();
    }
}

#[cfg(unix)]
fn preflight_cargo_fixture(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let cargo = root.join("preflight-cargo-fixture");
    let ledger = root.join("preflight-cargo-ledger");
    fs::write(
        &cargo,
        r#"#!/bin/sh
if [ "$1" = publish ]; then
    printf '%s\n' "$*" >> "$CARGO_CALL_LEDGER"
    for arg in "$@"; do
        if [ "$arg" = --dry-run ]; then
            exit "$FIXTURE_DRY_RUN_EXIT"
        fi
    done
    exit 98
fi
exec "$REAL_CARGO" "$@"
"#,
    )
    .expect("write cargo fixture");
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).expect("chmod");
    (cargo, ledger)
}

#[test]
#[cfg(unix)]
fn preflight_contradictory_registry_observations_remain_investigative() {
    for (version_status, expected_action) in [(404, "publish"), (200, "investigate_unknowns")] {
        let td = tempdir().expect("tempdir");
        create_workspace(td.path());
        let registry = spawn_registry(vec![version_status, 404], 2);
        let (cargo, ledger) = preflight_cargo_fixture(td.path());
        let output = loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .args([
                "--allow-dirty",
                "--skip-ownership-check",
                "--policy",
                "safe",
            ])
            .args([
                "--verify-mode",
                "workspace",
                "preflight",
                "--preflight-only",
                "--format",
                "json",
            ])
            .env("SHIPPER_CARGO_BIN", &cargo)
            .env("REAL_CARGO", cargo_proxy::upstream())
            .env("CARGO_CALL_LEDGER", &ledger)
            .env("FIXTURE_DRY_RUN_EXIT", "0")
            .env("CARGO_HOME", td.path().join("cargo-home"))
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
            .output()
            .expect("preflight");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        registry.join();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("report");
        assert_eq!(report["packages"][0]["is_new_crate"], true);
        assert_eq!(
            report["packages"][0]["already_published"],
            version_status == 200
        );
        assert_eq!(report["packages"][0]["dry_run_status"], "passed");
        assert_eq!(report["outcome"]["next_action"]["kind"], expected_action);
        assert_eq!(report["outcome"]["publication_performed"], false);
        let calls = fs::read_to_string(ledger).expect("dry-run ledger");
        assert_eq!(calls.lines().count(), 1);
        assert!(calls.contains("--dry-run"));
    }
}

#[test]
#[cfg(unix)]
fn preflight_empty_plan_reports_workspace_failure_without_registry_proof() {
    for format in ["json", "text"] {
        let td = tempdir().expect("tempdir");
        create_workspace(td.path());
        let manifest = td.path().join("demo/Cargo.toml");
        let contents = fs::read_to_string(&manifest).expect("manifest");
        fs::write(manifest, format!("{contents}\npublish = false\n"))
            .expect("nonpublishing package");
        let registry = spawn_registry(Vec::new(), 0);
        let (cargo, ledger) = preflight_cargo_fixture(td.path());
        let output = loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .args([
                "--allow-dirty",
                "--skip-ownership-check",
                "--policy",
                "safe",
            ])
            .args([
                "--verify-mode",
                "workspace",
                "preflight",
                "--preflight-only",
                "--format",
                format,
            ])
            .env("SHIPPER_CARGO_BIN", &cargo)
            .env("REAL_CARGO", cargo_proxy::upstream())
            .env("CARGO_CALL_LEDGER", &ledger)
            .env("FIXTURE_DRY_RUN_EXIT", "17")
            .env("CARGO_HOME", td.path().join("cargo-home"))
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
            .output()
            .expect("preflight");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        registry.join();
        if format == "json" {
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("report");
            assert_eq!(report["packages"], serde_json::json!([]));
            assert_eq!(report["finishability"], "failed");
            assert!(
                report["failed_checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["id"] == "workspace_dry_run" && item["status"] == "failed")
            );
            assert!(
                report["proofs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| item["id"] != "registry_version_checks"
                        && item["id"] != "local_dry_run")
            );
        } else {
            let stdout = shipper_output_sanitizer::strip_ansi(
                &String::from_utf8(output.stdout).expect("stdout"),
            );
            assert!(stdout.contains("Workspace Dry-run Failure"));
            assert!(!stdout.contains("Failed checks:\n    - none."));
        }
        let calls = fs::read_to_string(ledger).expect("dry-run ledger");
        assert_eq!(calls.lines().count(), 1);
        assert!(calls.contains("--dry-run"));
    }
}

#[test]
#[cfg(unix)]
fn preflight_mixed_owners_queries_report_the_successful_fraction() {
    for format in ["json", "text"] {
        let td = tempdir().expect("tempdir");
        create_workspace(td.path());
        write_file(
            &td.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"demo\", \"other\"]\nresolver = \"2\"\n",
        );
        write_file(
            &td.path().join("other/Cargo.toml"),
            "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_file(&td.path().join("other/src/lib.rs"), "pub fn other() {}\n");
        let server = Server::http("127.0.0.1:0").expect("server");
        let base_url = format!("http://{}", server.server_addr());
        let handle = thread::spawn(move || {
            for _ in 0..6 {
                let Some(request) = server
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("receive")
                else {
                    break;
                };
                let (status, body) = if request.url().ends_with("/demo/owners") {
                    (200, r#"{"users":[]}"#)
                } else if request.url().ends_with("/other/owners") {
                    (500, "{}")
                } else if request.url().ends_with("/0.1.0") {
                    (404, "{}")
                } else {
                    (200, "{}")
                };
                request
                    .respond(Response::from_string(body).with_status_code(StatusCode(status)))
                    .expect("respond");
            }
        });
        let registry = TestRegistry { base_url, handle };
        let (cargo, ledger) = preflight_cargo_fixture(td.path());
        let audit = td.path().join("audit");
        let output = loopback_shipper_cmd()
            .arg("--state-dir")
            .arg(&audit)
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .args([
                "--allow-dirty",
                "--policy",
                "safe",
                "--verify-mode",
                "workspace",
                "preflight",
                "--preflight-only",
                "--format",
                format,
            ])
            .env("SHIPPER_CARGO_BIN", &cargo)
            .env("REAL_CARGO", cargo_proxy::upstream())
            .env("CARGO_CALL_LEDGER", &ledger)
            .env("FIXTURE_DRY_RUN_EXIT", "0")
            .env("CARGO_HOME", td.path().join("cargo-home"))
            .env("CARGO_REGISTRY_TOKEN", "local-owners-fixture-token")
            .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
            .output()
            .expect("preflight");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        registry.join();
        let journals = fs::read_dir(&audit)
            .expect("audit directory")
            .map(|file| file.expect("audit entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .collect::<Vec<_>>();
        let [journal] = journals.as_slice() else {
            panic!("expected one assessment journal, got {journals:?}");
        };
        let events = fs::read_to_string(journal).expect("events");
        let owners = events
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("event"))
            .filter(|event| event["event_type"]["type"] == "preflight_ownership_check")
            .map(|event| event["event_type"].clone())
            .collect::<Vec<_>>();
        assert_eq!(
            owners,
            serde_json::json!([
                {"type": "preflight_ownership_check", "crate_name": "demo",
                 "owners_query_status": "passed", "verified": false},
                {"type": "preflight_ownership_check", "crate_name": "other",
                 "owners_query_status": "failed", "verified": false}
            ])
            .as_array()
            .unwrap()
            .as_slice()
        );
        if format == "json" {
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("report");
            assert_eq!(report["finishability"], "not_proven");
            assert_eq!(report["packages"][0]["owners_query_status"], "passed");
            assert_eq!(report["packages"][1]["owners_query_status"], "failed");
            let query = report["proofs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == "owners_query")
                .expect("query proof");
            assert_eq!(query["status"], "partial");
            let failed = report["failed_checks"].as_array().expect("failed checks");
            assert_eq!(failed.len(), 1);
            assert_eq!(failed[0]["id"], "owners_query");
            assert_eq!(failed[0]["status"], "failed");
            assert_eq!(failed[0]["packages"], serde_json::json!(["other@0.1.0"]));
            assert_eq!(report["outcome"]["status"], "not_proven");
            assert_eq!(
                report["outcome"]["next_action"]["kind"],
                "investigate_unknowns"
            );
            assert_eq!(query["packages"], serde_json::json!(["demo@0.1.0"]));
            assert!(
                query["summary"]
                    .as_str()
                    .unwrap()
                    .contains("1 of 2 packages")
            );
        } else {
            let stdout = shipper_output_sanitizer::strip_ansi(
                &String::from_utf8(output.stdout).expect("stdout"),
            );
            assert!(
                stdout
                    .lines()
                    .any(|line| line == "Finishability: NOT PROVEN")
            );
            assert!(stdout.contains("  Failed checks:\n    - public owners query failed for other@0.1.0.\n  Live-release evidence:"));
            assert!(stdout.contains("public owners queries succeeded for 1 of 2 packages"));
        }
        let calls = fs::read_to_string(ledger).expect("dry-run ledger");
        assert_eq!(calls.lines().count(), 1);
        assert_eq!(
            calls.trim(),
            "publish --workspace --dry-run --registry crates-io --allow-dirty"
        );
    }
}

#[test]
fn preflight_command_reports_already_published() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![200], 2);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("Already published: 1"));
    registry.join();
}

#[test]
fn publish_command_e2e_with_fake_cargo() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let bin_dir = td.path().join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    create_fake_cargo_proxy(&bin_dir);

    let old_path = env::var("PATH").unwrap_or_default();
    let mut new_path = bin_dir.display().to_string();
    if !old_path.is_empty() {
        new_path.push_str(path_sep());
        new_path.push_str(&old_path);
    }
    let real_cargo = cargo_proxy::upstream();

    let registry = spawn_registry(vec![404, 200], 2);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--verify-timeout")
        .arg("0ms")
        .arg("--verify-poll")
        .arg("0ms")
        .arg("--max-attempts")
        .arg("1")
        .arg("--state-dir")
        .arg(".shipper")
        .arg("publish")
        .env("PATH", new_path)
        .env("REAL_CARGO", real_cargo)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("demo@0.1.0: Published"));
    assert!(td.path().join(".shipper").join("state.json").exists());
    assert!(td.path().join(".shipper").join("receipt.json").exists());
    registry.join();
}

#[test]
fn publish_then_resume_e2e_with_absolute_state_dir() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let bin_dir = td.path().join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    create_fake_cargo_proxy(&bin_dir);

    let old_path = env::var("PATH").unwrap_or_default();
    let mut new_path = bin_dir.display().to_string();
    if !old_path.is_empty() {
        new_path.push_str(path_sep());
        new_path.push_str(&old_path);
    }
    let real_cargo = cargo_proxy::upstream();
    let abs_state = td.path().join("shipper-state-abs");

    let registry = spawn_registry(vec![404, 200], 2);

    let mut publish = loopback_shipper_cmd();
    publish
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--verify-timeout")
        .arg("0ms")
        .arg("--verify-poll")
        .arg("0ms")
        .arg("--max-attempts")
        .arg("1")
        .arg("--state-dir")
        .arg(&abs_state)
        .arg("publish")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success();
    let original_url = registry.base_url.clone();
    registry.join();

    let mut resume = loopback_shipper_cmd();
    let out = resume
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&original_url)
        .arg("--allow-dirty")
        .arg("--force-resume")
        .arg("--state-dir")
        .arg(&abs_state)
        .arg("resume")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("plan_id:"));
    assert!(stdout.contains("state:"));
    assert!(stdout.contains("receipt:"));
}

#[test]
fn invalid_duration_flag_fails() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--base-delay")
        .arg("not-a-duration")
        .arg("plan")
        .assert()
        .failure()
        .stderr(contains("invalid duration"));
}

#[test]
fn inspect_receipt_command_displays_new_fields() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let bin_dir = td.path().join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    create_fake_cargo_proxy(&bin_dir);

    let old_path = env::var("PATH").unwrap_or_default();
    let mut new_path = bin_dir.display().to_string();
    if !old_path.is_empty() {
        new_path.push_str(path_sep());
        new_path.push_str(&old_path);
    }
    let real_cargo = cargo_proxy::upstream();

    let registry = spawn_registry(vec![404, 200], 2);

    // First publish to create a receipt
    let mut publish = loopback_shipper_cmd();
    publish
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--verify-timeout")
        .arg("0ms")
        .arg("--verify-poll")
        .arg("0ms")
        .arg("--max-attempts")
        .arg("1")
        .arg("--state-dir")
        .arg(".shipper")
        .arg("publish")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success();
    registry.join();

    // Now inspect the receipt
    let mut inspect = loopback_shipper_cmd();
    let out = inspect
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("inspect-receipt")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    // Check that new fields are displayed
    assert!(stdout.contains("Receipt"));
    assert!(stdout.contains("Git Context") || stdout.contains("Environment"));
    assert!(stdout.contains("Shipper:") || stdout.contains("Cargo:") || stdout.contains("Rust:"));
}

#[test]
#[serial_test::serial]
fn ci_github_actions_retains_hidden_evidence_without_restoring_state() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("ci")
        .arg("github-actions")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    let steps: yaml_serde::Value = yaml_serde::from_str(&stdout).expect("step YAML");
    let steps = steps.as_sequence().expect("step sequence");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["env"]["SHIPPER_STATE_DIR"], "./.shipper");
    assert_eq!(steps[1]["uses"], "actions/upload-artifact@v7");
    assert_eq!(steps[1]["if"], "always()");
    assert_eq!(steps[1]["with"]["include-hidden-files"], true);
    assert_eq!(steps[1]["with"]["path"], "./.shipper/");
    assert!(!stdout.contains("actions/cache"));
    assert!(!stdout.contains("actions/download-artifact"));
}

#[test]
fn ci_gitlab_includes_cache() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("ci")
        .arg("gitlab")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    // Check that cache configuration is included
    assert!(stdout.contains("cache:"));
    assert!(stdout.contains("key:"));
    assert!(stdout.contains("paths:"));
}

#[test]
fn preflight_command_skipped_ownership_remains_not_proven() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 2);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .env("SHIPPER_CARGO_BIN", dry_run::workspace_cargo(td.path()))
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env("CARGO_REGISTRY_TOKEN", "fake-token")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    let unstyled = shipper_output_sanitizer::strip_ansi(&stdout);
    assert!(unstyled.contains("Finishability: NOT PROVEN"));
    assert!(!unstyled.contains("Finishability: PROVEN"));
    registry.join();
}

#[test]
fn preflight_command_finishability_failed() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 4);

    // Set up fake cargo to fail dry-run
    let bin = td.path().join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    #[cfg(windows)]
    {
        // cargo_publish_dry_run_workspace sends: cargo publish --workspace --dry-run [--allow-dirty]
        // Check %3 for --dry-run (after publish and --workspace)
        fs::write(
            bin.join("cargo.cmd"),
            "@echo off\r\nif \"%1\"==\"publish\" if \"%3\"==\"--dry-run\" exit /b 1\r\n\"%REAL_CARGO%\" %*\r\n",
        )
        .expect("write fake cargo");
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = bin.join("cargo");
        fs::write(
            &path,
            "#!/usr/bin/env sh\nif [ \"$1\" = \"publish\" ]; then\n  for arg in \"$@\"; do\n    [ \"$arg\" = \"--dry-run\" ] && exit 1\n  done\nfi\n\"$REAL_CARGO\" \"$@\"\n",
        )
        .expect("write fake cargo");
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
    }

    let old_path = env::var("PATH").unwrap_or_default();
    let mut new_path = bin.display().to_string();
    if !old_path.is_empty() {
        new_path.push_str(path_sep());
        new_path.push_str(&old_path);
    }
    let real_cargo = cargo_proxy::upstream();

    // Use SHIPPER_CARGO_BIN to point directly at the fake script, bypassing PATH resolution
    #[cfg(windows)]
    let fake_cargo_path = bin.join("cargo.cmd");
    #[cfg(not(windows))]
    let fake_cargo_path = bin.join("cargo");

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_CARGO_BIN", &fake_cargo_path)
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("FAILED"));
    assert!(stdout.contains("Result: preflight found blocking checks; no packages were published"));
    assert!(stdout.contains(
        "Next: resolve the failed checks above, then rerun preflight with the same selection"
    ));

    let out = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .arg("--format")
        .arg("json")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_CARGO_BIN", &fake_cargo_path)
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json: serde_json::Value =
        serde_json::from_slice(&out).expect("failed preflight JSON remains parseable");
    assert_eq!(json["finishability"], "failed");
    assert_eq!(json["outcome"]["status"], "failed");
    assert_eq!(json["outcome"]["publication_performed"], false);
    assert_eq!(json["outcome"]["next_action"]["kind"], "resolve_blockers");
    assert_eq!(
        json["outcome"]["next_action"]["requires_confirmation"],
        false
    );
    assert!(json["outcome"]["next_action"].get("command").is_none());
    registry.join();
}

#[test]
fn preflight_command_with_new_crates() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    // Mock registry: crate doesn't exist
    let registry = spawn_registry(
        vec![
            (404), // crate check
            (404), // version check
        ],
        2,
    );

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    assert!(stdout.contains("New crates: 1"));
    registry.join();
}

#[test]
fn inspect_receipt_command_with_git_context() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let bin_dir = td.path().join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    create_fake_cargo_proxy(&bin_dir);

    let old_path = env::var("PATH").unwrap_or_default();
    let mut new_path = bin_dir.display().to_string();
    if !old_path.is_empty() {
        new_path.push_str(path_sep());
        new_path.push_str(&old_path);
    }
    let real_cargo = cargo_proxy::upstream();

    let registry = spawn_registry(vec![404, 200], 2);

    // First publish to create a receipt
    let mut publish = loopback_shipper_cmd();
    publish
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--verify-timeout")
        .arg("0ms")
        .arg("--verify-poll")
        .arg("0ms")
        .arg("--max-attempts")
        .arg("1")
        .arg("--state-dir")
        .arg(".shipper")
        .arg("publish")
        .env("PATH", new_path.clone())
        .env("REAL_CARGO", real_cargo.clone())
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success();
    registry.join();

    // Now inspect receipt
    let mut inspect = loopback_shipper_cmd();
    let out = inspect
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("inspect-receipt")
        .arg("--format")
        .arg("json")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    // Check that new fields are in JSON output
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(json.get("git_context").is_some());
    assert!(json.get("environment").is_some());
    let env = json.get("environment").unwrap();
    assert!(env.get("shipper_version").is_some());
    assert!(env.get("cargo_version").is_some());
    assert!(env.get("rust_version").is_some());
    assert!(env.get("os").is_some());
    assert!(env.get("arch").is_some());
}

#[test]
fn inspect_receipt_command_with_environment_fingerprint() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let bin_dir = td.path().join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    create_fake_cargo_proxy(&bin_dir);

    let old_path = env::var("PATH").unwrap_or_default();
    let mut new_path = bin_dir.display().to_string();
    if !old_path.is_empty() {
        new_path.push_str(path_sep());
        new_path.push_str(&old_path);
    }
    let real_cargo = cargo_proxy::upstream();

    let registry = spawn_registry(vec![404, 200], 2);

    // First publish to create a receipt
    let mut publish = loopback_shipper_cmd();
    publish
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--verify-timeout")
        .arg("0ms")
        .arg("--verify-poll")
        .arg("0ms")
        .arg("--max-attempts")
        .arg("1")
        .arg("--state-dir")
        .arg(".shipper")
        .arg("publish")
        .env("PATH", new_path.clone())
        .env("REAL_CARGO", real_cargo.clone())
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success();
    registry.join();

    // Now inspect receipt
    let mut inspect = loopback_shipper_cmd();
    let out = inspect
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("inspect-receipt")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    // Check that environment fingerprint fields are displayed
    assert!(stdout.contains("Environment"));
    assert!(stdout.contains("Shipper:") || stdout.contains("Shipper Version"));
    assert!(stdout.contains("Cargo:") || stdout.contains("Cargo Version"));
    assert!(stdout.contains("Rust:") || stdout.contains("Rust Version"));
    assert!(stdout.contains("OS:") || stdout.contains("OS"));
    assert!(stdout.contains("Arch:") || stdout.contains("Architecture"));
}

#[test]
fn preflight_command_json_output_structure() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 2);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .args(["--output-lines", "1"])
        .env("SHIPPER_CARGO_BIN", dry_run::workspace_cargo(td.path()))
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .arg("--format")
        .arg("json")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let transcript = fs::read_to_string(td.path().join(".shipper/preflight_workspace_verify.txt"))
        .expect("workspace transcript");
    for marker in ["first", "last"] {
        assert_eq!(transcript.matches(marker).count(), 2, "{transcript}");
    }
    let report: serde_json::Value = serde_json::from_slice(&out).expect("report");
    let summary = report["dry_run_output"]
        .as_str()
        .expect("workspace summary");
    assert!(summary.contains(&format!("sidecar_bytes={};", transcript.len())));
    let (_, tail) = summary.split_once("stderr_tail_summary=").expect("summary");
    assert!(!tail.contains("first") && tail.contains("last"));
    let stdout = String::from_utf8(out).expect("utf8");
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");

    // Verify JSON structure
    assert!(json.get("plan_id").is_some());
    assert!(json.get("token_detected").is_some());
    assert!(json.get("finishability").is_some());
    assert!(json.get("packages").is_some());
    assert!(json.get("timestamp").is_some());
    assert_eq!(
        json.pointer("/schema_version")
            .and_then(serde_json::Value::as_str),
        Some("shipper.preflight.v1")
    );
    assert_eq!(
        json.pointer("/estimated_publish_duration/registry_profile"),
        Some(&serde_json::Value::String("crates-io".to_string()))
    );
    assert_eq!(
        json.pointer("/estimated_publish_duration/first_publish_count")
            .and_then(serde_json::Value::as_u64),
        Some(1)
    );
    assert!(
        json.pointer("/estimated_publish_duration/minimum_registry_pacing")
            .is_some()
    );
    assert_eq!(
        json.pointer("/registry_profile/name")
            .and_then(serde_json::Value::as_str),
        Some("crates-io")
    );
    assert_eq!(
        json.pointer("/registry_profile/first_publish_count")
            .and_then(serde_json::Value::as_u64),
        Some(1)
    );

    let proofs = json["proofs"].as_array().expect("proofs array");
    assert!(proofs.iter().any(|item| {
        item["id"].as_str() == Some("local_dry_run") && item["status"].as_str() == Some("passed")
    }));
    assert!(proofs.iter().any(|item| {
        item["id"].as_str() == Some("registry_version_checks")
            && item["status"].as_str() == Some("completed")
    }));

    let gaps = json["gaps"].as_array().expect("gaps array");
    assert!(gaps.iter().any(|item| {
        item["id"].as_str() == Some("ownership_unverified")
            && item["status"].as_str() == Some("not_proven")
    }));
    assert!(gaps.iter().any(|item| {
        item["id"].as_str() == Some("registry_auth_missing")
            && item["status"].as_str() == Some("not_proven")
    }));

    assert_eq!(
        json.pointer("/artifacts/0/kind")
            .and_then(serde_json::Value::as_str),
        Some("preflight_json_stdout")
    );

    // Verify packages array structure
    let packages = json.get("packages").unwrap().as_array().unwrap();
    assert_eq!(packages.len(), 1);
    let pkg = &packages[0];
    assert!(pkg.get("name").is_some());
    assert!(pkg.get("version").is_some());
    assert!(pkg.get("already_published").is_some());
    assert!(pkg.get("is_new_crate").is_some());
    assert!(pkg.get("auth_type").is_some());
    assert!(pkg.get("ownership_verified").is_some());
    assert!(pkg.get("dry_run_passed").is_some());

    registry.join();
}

#[test]
fn preflight_json_reports_trusted_publishing_without_minted_token() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");
    let registry = spawn_registry(vec![404], 2);

    let mut cmd = loopback_shipper_cmd();
    let out = cmd
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .arg("--format")
        .arg("json")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .env(
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            "https://example.invalid/oidc",
        )
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "oidc-token")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(out).expect("utf8");
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(json["token_detected"], false);
    assert_eq!(
        json.pointer("/packages/0/auth_type")
            .and_then(serde_json::Value::as_str),
        Some("trusted_publishing")
    );

    let gaps = json["gaps"].as_array().expect("gaps array");
    assert!(gaps.iter().any(|item| {
        item["id"].as_str() == Some("trusted_publishing_token_not_minted")
            && item["status"].as_str() == Some("not_proven")
    }));

    registry.join();
}

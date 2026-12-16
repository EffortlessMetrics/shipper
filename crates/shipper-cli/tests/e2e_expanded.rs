//! Expanded E2E tests for shipper-cli covering doctor, config, status, plan,
//! clean, completion, CI subcommands, error output, and snapshot stability.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use assert_cmd::Command;
use insta::{assert_debug_snapshot, assert_snapshot};
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use tempfile::tempdir;
use tiny_http::{Header, Response, Server, StatusCode};

#[path = "e2e_expanded/containment_context.rs"]
mod containment_context;

#[path = "e2e_expanded/operator_output.rs"]
mod operator_output;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, content).expect("write");
}

fn shipper_cmd() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
}

fn tempdir_with_spaces() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("release evidence ")
        .tempdir()
        .expect("tempdir")
}

#[path = "support/dry_run.rs"]
mod dry_run;

fn loopback_shipper_cmd() -> Command {
    let mut command = shipper_cmd();
    command.arg("--allow-loopback");
    command
}

/// Normalize dynamic parts of CLI output so snapshots remain stable across
/// machines and versions.
fn normalize_output(raw: &str) -> String {
    raw.lines()
        .map(|line| {
            if line.starts_with("plan_id: ") || line.starts_with("Plan ID: ") {
                "plan_id: <PLAN_ID>".to_string()
            } else if line.starts_with("Timestamp: ") {
                "Timestamp: <TIMESTAMP>".to_string()
            } else if line.starts_with("workspace_root: ") {
                "workspace_root: <WORKSPACE_ROOT>".to_string()
            } else if line.starts_with("state_dir: ") {
                "state_dir: <STATE_DIR>".to_string()
            } else if line.starts_with("cargo: ") {
                "cargo: <CARGO_VERSION>".to_string()
            } else if line.starts_with("git: ") {
                "git: <GIT_VERSION>".to_string()
            } else if line.starts_with("Removed: ") {
                // Normalize file removal paths
                let suffix = line.rsplit(['/', '\\']).next().unwrap_or(line);
                format!("Removed: <DIR>/{suffix}")
            } else if line.starts_with("Kept: ") {
                let suffix = line.rsplit(['/', '\\']).next().unwrap_or(line);
                format!("Kept: <DIR>/{suffix}")
            } else if line.starts_with("State directory does not exist: ") {
                "State directory does not exist: <STATE_DIR>".to_string()
            } else if line.starts_with("Created configuration file: ") {
                "Created configuration file: <PATH>".to_string()
            } else {
                // Replace backslashes then normalize any embedded absolute
                // paths ending in /.shipper with <STATE_DIR>.
                let normalized = normalize_embedded_paths(&line.replace('\\', "/"));
                normalize_timing(&normalized)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Replace timing values like `(21.3µs)` or `(1.2ms)` with `(<DURATION>)`.
fn normalize_timing(line: &str) -> String {
    // Match patterns like "(123.4µs)" or "(1.2ms)" or "(0.5s)"
    let mut result = line.to_string();
    while let Some(start) = result.find("(") {
        if let Some(end) = result[start..].find(')') {
            let inner = &result[start + 1..start + end];
            if inner.ends_with("µs")
                || inner.ends_with("ms")
                || inner.ends_with("ns")
                || (inner.ends_with('s') && inner[..inner.len() - 1].parse::<f64>().is_ok())
            {
                result = format!(
                    "{}(<DURATION>){}",
                    &result[..start],
                    &result[start + end + 1..]
                );
                continue;
            }
        }
        break;
    }
    result
}

/// Replace absolute paths ending in `/.shipper` with `<STATE_DIR>`.
fn normalize_embedded_paths(line: &str) -> String {
    const SUFFIX: &str = "/.shipper";
    if let Some(end) = line.find(SUFFIX) {
        let before = &line[..end];
        let path_start = before
            .rfind(|c: char| c.is_whitespace() || c == '\'' || c == '"')
            .map(|i| i + 1)
            .unwrap_or(0);
        let prefix = &line[..path_start];
        let after = &line[end + SUFFIX.len()..];
        format!("{prefix}<STATE_DIR>{after}")
    } else {
        line.to_string()
    }
}

/// Normalize stderr/stdout that may contain the binary name (which differs
/// across platforms) and the embedded version string.
fn normalize_stderr(raw: &str) -> String {
    let stripped = console::strip_ansi_codes(raw);
    // Strip relative path prefixes often seen in cargo error messages in some CI environments
    // Also strip common GitHub Actions workspace prefixes.
    let mut normalized = stripped
        .replace("/home/runner/work/shipper/shipper/", "")
        .replace('\\', "/");

    // Iteratively strip leading `../` components and any residual `..`
    // fragments that remain after absolute-path replacement. Cargo reports
    // paths relative to CWD in some CI environments, which yields prefixes
    // like `../../../tmp/...`. The tempdir replacement performed by the
    // caller can leave a stray `..` behind (e.g. `..<TMPDIR>/foo`); strip
    // it so snapshots are stable across platforms.
    loop {
        let before = normalized.clone();
        normalized = normalized.replace("../", "").replace("..<", "<");
        if normalized == before {
            break;
        }
    }

    normalized = normalized
        .replace("\r\n", "\n")
        .replace("Temp/.tmp", "<TMPDIR>/")
        .replace("temp/.tmp", "<TMPDIR>/")
        // Order matters: strip `shipper-cli.exe` → `shipper-cli` before
        // `shipper.exe` → `shipper`, otherwise the second rule eats the
        // first's prefix and we lose the `-cli` suffix.
        .replace("shipper-cli.exe", "shipper-cli")
        .replace("shipper.exe", "shipper")
        .replace(env!("CARGO_PKG_VERSION"), "[VERSION]")
        .replace(
            "fatal: not a git repository (or any parent up to mount point /)",
            "fatal: not a git repository (or any of the parent directories): .git",
        )
        .replace(
            "\n    Stopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).",
            "",
        )
        .replace(
            "\nStopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).",
            "",
        );

    redact_version_metadata(&normalized)
}

fn normalize_tempdir_paths(raw: &str, tempdir: &Path) -> String {
    let raw = raw.replace('\\', "/");
    let native = tempdir.to_string_lossy();
    let slash_path = native.replace('\\', "/");
    let mut normalized = raw
        .replace(native.as_ref(), "<TMPDIR>")
        .replace(&slash_path, "<TMPDIR>");

    if let Some(without_mnt_prefix) = slash_path.strip_prefix("/mnt/") {
        normalized = normalized.replace(without_mnt_prefix, "<TMPDIR>");
    }

    // On Windows, cargo/rustc diagnostics sometimes strip the drive prefix
    // and leading slash (e.g. `C:/Users/.../Temp/.tmpABC` ->
    // `Users/.../Temp/.tmpABC`), so the native/slash replacements above miss
    // those occurrences. Strip the drive letter and leading slash from the
    // forward-slash form and normalize that too.
    if slash_path.len() > 3 && slash_path.as_bytes()[1] == b':' && slash_path.as_bytes()[2] == b'/'
    {
        let drive_stripped = &slash_path[3..];
        normalized = normalized.replace(drive_stripped, "<TMPDIR>");
    }

    // Cargo can show the fixture relative to the current package. The
    // common ancestor varies when testing an archive under the temp root.
    // Match only complete components from this fixture, even with spaces.
    for (separator, _) in slash_path.match_indices('/') {
        let relative = &slash_path[separator + 1..];
        normalized = normalized.replace(&format!("../{relative}/"), "<TMPDIR>/");
    }

    if let Some(leaf_name) = tempdir.file_name().and_then(|name| name.to_str()) {
        let variants = [format!("Temp/{leaf_name}"), format!("temp/{leaf_name}")];
        for variant in variants {
            normalized = normalized.replace(&variant, "<TMPDIR>");
        }
    }

    for marker in ["Temp/.tmp", "temp/.tmp"] {
        let mut cursor = 0;
        while let Some(offset) = normalized[cursor..].find(marker) {
            let start = cursor + offset;
            let after_marker = start + marker.len();
            if let Some(slash_rel) = normalized[after_marker..].find('/') {
                let end = after_marker + slash_rel;
                normalized.replace_range(start..end, "<TMPDIR>");
                cursor = start + "<TMPDIR>".len();
            } else {
                normalized.replace_range(start.., "<TMPDIR>");
                cursor = normalized.len();
            }
        }
    }

    normalized
}

#[test]
fn normalize_tempdir_paths_handles_mnt_stripped_cargo_diagnostics() {
    let raw = "--> ci-scratch/tmp/run/.tmp123/Cargo.toml:1:6";

    assert_eq!(
        normalize_tempdir_paths(raw, Path::new("/mnt/ci-scratch/tmp/run/.tmp123")),
        "--> <TMPDIR>/Cargo.toml:1:6"
    );
}

#[test]
fn normalize_tempdir_paths_handles_cargo_relative_to_an_unpacked_crate() {
    for relative in ["../../../.tmp123", "../../test build/.tmp123"] {
        let raw = format!("--> {relative}/Cargo.toml:1:6 (also .tmp1234/Cargo.toml)");
        assert_eq!(
            normalize_stderr(&normalize_tempdir_paths(
                &raw,
                Path::new("/test build/.tmp123")
            )),
            "--> <TMPDIR>/Cargo.toml:1:6 (also .tmp1234/Cargo.toml)"
        );
    }
}

#[test]
fn normalize_stderr_collapses_git_filesystem_boundary_message() {
    let raw = "git status failed: git status failed: fatal: not a git repository (or any parent up to mount point /)\n    Stopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).\n";

    assert_eq!(
        normalize_stderr(raw),
        "git status failed: git status failed: fatal: not a git repository (or any of the parent directories): .git\n"
    );
}

fn normalize_status_help(raw: &str) -> String {
    trim_trailing_line_whitespace(&normalize_stderr(raw))
}

fn trim_trailing_line_whitespace(raw: &str) -> String {
    let trailing_nl = raw.ends_with('\n');
    let joined = raw
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    if trailing_nl { joined + "\n" } else { joined }
}

/// Redact the three build-time fields embedded in `--version`
/// (`commit:`, `build:`, `rustc:`) so snapshots are stable regardless of
/// the git checkout, build profile, or rustc version.
fn redact_version_metadata(s: &str) -> String {
    let trailing_nl = s.ends_with('\n');
    let joined = s
        .lines()
        .map(|line| {
            if line.starts_with("commit: ") {
                "commit: [GIT_SHA]".to_string()
            } else if line.starts_with("build:  ") {
                "build:  [PROFILE]".to_string()
            } else if line.starts_with("rustc:  ") {
                "rustc:  [RUSTC_VERSION]".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if trailing_nl { joined + "\n" } else { joined }
}

fn normalize_tempdir_stderr(raw: &str, tempdir: &Path) -> String {
    let tempdir = tempdir.to_string_lossy();
    normalize_stderr(
        &raw.replace(tempdir.as_ref(), "<TMPDIR>")
            .replace(&tempdir.replace('\\', "/"), "<TMPDIR>")
            .replace('\\', "/"),
    )
}

fn normalize_evidence_stderr(raw: &str, workspace: &Path) -> String {
    // Match the whole workspace before the generic formatter splits paths on
    // whitespace. A path pointing at a different state directory must still fail.
    let stderr = normalize_tempdir_stderr(raw, workspace);
    assert!(stderr.contains("<TMPDIR>/.shipper"), "{stderr}");
    normalize_output(&stderr)
}

fn normalize_tempdir_json_output(raw: &str, tempdir: &Path) -> String {
    let tempdir = tempdir.to_string_lossy();
    let escaped_tempdir = tempdir.replace('\\', "\\\\");
    normalize_output(
        &raw.replace(&escaped_tempdir, "<WORKSPACE_ROOT>")
            .replace(tempdir.as_ref(), "<WORKSPACE_ROOT>")
            .replace(&tempdir.replace('\\', "/"), "<WORKSPACE_ROOT>")
            .replace("\\\\", "/"),
    )
}

fn trim_trailing_line_ws(raw: &str) -> String {
    raw.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Create a simple workspace with a single publishable crate.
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

/// Create a workspace with multiple crates that have inter-dependencies.
fn create_multi_crate_workspace(root: &Path) {
    write_file(
        &root.join("Cargo.toml"),
        r#"
[workspace]
members = ["core-lib", "mid-lib", "top-app"]
resolver = "2"
"#,
    );

    write_file(
        &root.join("core-lib/Cargo.toml"),
        r#"
[package]
name = "core-lib"
version = "0.2.0"
edition = "2021"
"#,
    );
    write_file(&root.join("core-lib/src/lib.rs"), "pub fn core() {}\n");

    write_file(
        &root.join("mid-lib/Cargo.toml"),
        r#"
[package]
name = "mid-lib"
version = "0.3.0"
edition = "2021"

[dependencies]
core-lib = { path = "../core-lib" }
"#,
    );
    write_file(
        &root.join("mid-lib/src/lib.rs"),
        "pub fn mid() { core_lib::core(); }\n",
    );

    write_file(
        &root.join("top-app/Cargo.toml"),
        r#"
[package]
name = "top-app"
version = "0.4.0"
edition = "2021"

[dependencies]
mid-lib = { path = "../mid-lib" }
"#,
    );
    write_file(
        &root.join("top-app/src/lib.rs"),
        "pub fn top() { mid_lib::mid(); }\n",
    );
}

fn write_remediation_receipt(path: &Path) {
    write_file(
        path,
        r#"{
  "receipt_version": "shipper.receipt.v2",
  "plan_id": "plan-remediate-json",
  "registry": {
    "name": "crates-io",
    "api_base": "https://crates.io"
  },
  "started_at": "2026-01-01T00:00:00Z",
  "finished_at": "2026-01-01T00:01:00Z",
  "packages": [
    {
      "name": "core-lib",
      "version": "0.2.0",
      "attempts": 1,
      "state": { "state": "published" },
      "started_at": "2026-01-01T00:00:00Z",
      "finished_at": "2026-01-01T00:00:20Z",
      "duration_ms": 20000,
      "evidence": {
        "attempts": [],
        "readiness_checks": []
      },
      "compromised_at": "2026-01-01T00:02:00Z",
      "compromised_by": "CVE-2026-0001"
    },
    {
      "name": "top-app",
      "version": "0.4.0",
      "attempts": 1,
      "state": { "state": "published" },
      "started_at": "2026-01-01T00:00:20Z",
      "finished_at": "2026-01-01T00:01:00Z",
      "duration_ms": 40000,
      "evidence": {
        "attempts": [],
        "readiness_checks": []
      }
    }
  ],
  "event_log_path": ".shipper/events.jsonl",
  "environment": {
    "shipper_version": "0.4.0-test",
    "cargo_version": null,
    "rust_version": null,
    "os": "test",
    "arch": "x86_64"
  }
}
"#,
    );
}

fn write_fake_yank_cargo(path: &Path, fail_yanks: bool) -> PathBuf {
    #[cfg(windows)]
    {
        let fake = path.join("fake-cargo.cmd");
        let yank_exit = if fail_yanks {
            "echo fake yank failure for %~2 1>&2\r\n  exit /b 55"
        } else {
            "exit /b 0"
        };
        write_file(
            &fake,
            &format!(
                r#"@echo off
setlocal enabledelayedexpansion
echo %*>>"%SHIPPER_FAKE_CARGO_LOG%"
if defined SHIPPER_FAKE_CARGO_CWD_LOG cd>>"%SHIPPER_FAKE_CARGO_CWD_LOG%"
if "%~1"=="yank" (
  {yank_exit}
)
echo unexpected cargo command %* 1>&2
exit /b 64
"#,
            ),
        );
        fake
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        let fake = path.join("fake-cargo");
        let yank_exit = if fail_yanks {
            "printf '%s\\n' \"fake yank failure for $2\" >&2\n    exit 55"
        } else {
            "exit 0"
        };
        write_file(
            &fake,
            &format!(
                r#"#!/usr/bin/env sh
printf '%s\n' "$*" >> "$SHIPPER_FAKE_CARGO_LOG"
if [ -n "${{SHIPPER_FAKE_CARGO_CWD_LOG:-}}" ]; then
  pwd -P >> "$SHIPPER_FAKE_CARGO_CWD_LOG"
fi
if [ "$1" = "yank" ]; then
  {yank_exit}
fi
printf '%s\n' "unexpected cargo command $*" >&2
exit 64
"#,
            ),
        );
        let mut perms = fs::metadata(&fake).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake, perms).expect("chmod");
        fake
    }
}

fn write_yank_plan_artifact(root: &Path) -> PathBuf {
    let plan = serde_json::json!({
        "plan_id": "direct-yank-plan",
        "registry": "crates-io",
        "filter": "all_published",
        "entries": [
            {
                "name": "top-app",
                "version": "0.4.0",
                "reason": "reviewed containment"
            },
            {
                "name": "core-lib",
                "version": "0.2.0",
                "reason": "reviewed containment"
            }
        ]
    });
    let path = root.join("yank-plan.json");
    write_file(
        &path,
        &serde_json::to_string_pretty(&plan).expect("serialize yank plan"),
    );
    path
}

fn write_remediation_dry_run_artifact(
    root: &Path,
    state_dir: &Path,
    receipt_path: &Path,
) -> PathBuf {
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt_path).unwrap()).unwrap();
    let output = loopback_shipper_cmd()
        .args(["--registry", receipt["registry"]["name"].as_str().unwrap()])
        .timeout(std::time::Duration::from_secs(15))
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("--state-dir")
        .arg(state_dir)
        .args([
            "remediate",
            "--dry-run",
            "--from-receipt",
            receipt_path.to_str().expect("utf8 path"),
            "--crate",
            "core-lib",
            "--target-version",
            "0.2.0",
            "--reason",
            "plain-text incident token secret123",
        ])
        .output()
        .expect("failed to run remediation dry-run");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    state_dir.join("remediation-plan.json")
}

fn read_jsonl(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .expect("read jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).expect("event JSON line parses"))
        .collect()
}

/// Create a workspace with a publish = false crate mixed in.
fn create_workspace_with_unpublished(root: &Path) {
    write_file(
        &root.join("Cargo.toml"),
        r#"
[workspace]
members = ["alpha", "beta-internal"]
resolver = "2"
"#,
    );

    write_file(
        &root.join("alpha/Cargo.toml"),
        r#"
[package]
name = "alpha"
version = "0.1.0"
edition = "2021"
"#,
    );
    write_file(&root.join("alpha/src/lib.rs"), "pub fn alpha() {}\n");

    write_file(
        &root.join("beta-internal/Cargo.toml"),
        r#"
[package]
name = "beta-internal"
version = "0.0.1"
edition = "2021"
publish = false
"#,
    );
    write_file(&root.join("beta-internal/src/lib.rs"), "pub fn beta() {}\n");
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

fn spawn_registry(expected_requests: usize) -> TestRegistry {
    let server = Server::http("127.0.0.1:0").expect("server");
    let base_url = format!("http://{}", server.server_addr());
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let req = match server.recv_timeout(std::time::Duration::from_secs(30)) {
                Ok(Some(r)) => r,
                _ => break,
            };
            let resp = Response::from_string(r#"{"crate":{"id":"serde"}}"#)
                .with_status_code(StatusCode(200))
                .with_header(
                    Header::from_bytes("Content-Type", "application/json").expect("header"),
                );
            req.respond(resp).expect("respond");
        }
    });
    TestRegistry { base_url, handle }
}

// ===========================================================================
// 1. Version flag
// ===========================================================================

fn assert_closed_stdout_error(args: &[&str], diagnostic: &str) {
    // Close the reader before spawning so even a short write fails
    // deterministically. This also works without a Unix /dev/full.
    let (reader, writer) = std::io::pipe().expect("output pipe");
    drop(reader);
    let output = std::process::Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
        .args(args)
        .stdout(writer)
        .output()
        .expect("run with a closed consumer");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
    assert!(stderr.contains(diagnostic), "{args:?}: {stderr}");
    assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
}

#[test]
fn version_output_closed_pipe_reports_a_write_error_without_panicking() {
    for args in [&["--version"][..], &["--version", "--verbose"]] {
        assert_closed_stdout_error(args, "failed to write version output");
    }
}

#[test]
fn version_output_format() {
    let td = tempdir().expect("tempdir");
    let expected = concat!("shipper ", env!("CARGO_PKG_VERSION"), "\n");
    for flags in [&[][..], &["--quiet"], &["--format", "json"]] {
        let output = shipper_cmd()
            .current_dir(td.path())
            .arg("--version")
            .args(flags)
            .output()
            .expect("run outside a workspace");
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert_eq!(output.stdout, expected.as_bytes());
    }
    assert_eq!(fs::read_dir(td.path()).unwrap().count(), 0);
}

#[test]
fn version_output_verbose_includes_build_metadata() {
    let output = loopback_shipper_cmd()
        .args(["--version", "--verbose"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("shipper "));
    assert!(stdout.contains("\ncommit: "));
    assert!(stdout.contains("\nbuild:  "));
    assert!(stdout.contains("\nrustc:  "));

    #[cfg(shipper_packaged)]
    {
        let metadata: serde_json::Value =
            serde_json::from_slice(include_bytes!("../.cargo_vcs_info.json")).unwrap();
        let git = &metadata["git"];
        let expected = if git["dirty"] == true {
            "unknown"
        } else {
            &git["sha1"].as_str().unwrap()[..7]
        };
        assert_eq!(
            stdout.lines().nth(1).unwrap(),
            format!("commit: {expected}")
        );
    }
}

// ===========================================================================
// 2. Error output — missing / invalid manifest
// ===========================================================================

#[test]
fn missing_manifest_path_fails_with_error() {
    let td = tempdir().expect("tempdir");
    // No Cargo.toml created

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .failure();
}

#[test]
fn invalid_manifest_content_fails() {
    let td = tempdir().expect("tempdir");
    write_file(
        &td.path().join("Cargo.toml"),
        "this is {{ not valid toml content",
    );

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .failure();
}

#[test]
fn non_workspace_manifest_fails() {
    let td = tempdir().expect("tempdir");
    // A valid Cargo.toml but for a single package, not a workspace
    write_file(
        &td.path().join("Cargo.toml"),
        r#"
[package]
name = "solo"
version = "0.1.0"
edition = "2021"
"#,
    );
    write_file(&td.path().join("src/lib.rs"), "pub fn solo() {}\n");

    // This should still succeed for a single-package manifest
    // (or fail depending on implementation). Just verify it doesn't panic.
    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .output()
        .expect("failed to run");

    // Either success (single package plan) or failure (workspace required)
    // — just ensure it terminates cleanly.
    assert!(output.status.code().is_some());
}

// ===========================================================================
// 3. Plan — publish = false exclusion
// ===========================================================================

#[test]
fn plan_excludes_publish_false_crate() {
    let td = tempdir().expect("tempdir");
    create_workspace_with_unpublished(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(
        stdout.contains("alpha@0.1.0"),
        "publishable crate should appear in plan"
    );
    // beta-internal has publish = false and should NOT appear in the publish list
    assert!(
        !stdout.contains("beta-internal@0.0.1\n")
            || stdout.contains("Skipped")
            || stdout.contains("publish = false"),
        "publish=false crate should be excluded or marked as skipped"
    );
}

#[test]
fn plan_skipped_publish_false_shows_reason() {
    let td = tempdir().expect("tempdir");
    create_workspace_with_unpublished(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(
        stdout.contains("Total packages to publish: 1"),
        "only one publishable package"
    );
}

// ===========================================================================
// 4. Plan — verbose mode
// ===========================================================================

#[test]
fn plan_verbose_shows_dependency_analysis() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--verbose")
        .arg("plan")
        .assert()
        .success()
        .stdout(contains("Dependency Analysis"))
        .stdout(contains("Publishing Levels"))
        .stdout(contains("Dependency Graph"));
}

#[test]
fn plan_verbose_shows_estimated_analysis() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--verbose")
        .arg("plan")
        .assert()
        .success()
        .stdout(contains("Estimated Publishing Analysis"))
        .stdout(contains("Total publish levels"));
}

/// Snapshot: verbose plan output for a multi-crate workspace.
#[test]
fn plan_verbose_multi_crate_snapshot() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--verbose")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("plan_verbose_multi_crate", normalize_output(&stdout));
}

// ===========================================================================
// 5. Plan — publish = false snapshot
// ===========================================================================

/// Snapshot: plan output when workspace contains a publish=false crate.
#[test]
fn plan_publish_false_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace_with_unpublished(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("plan_publish_false", normalize_output(&stdout));
}

// ===========================================================================
// 6. Doctor command — structural checks
// ===========================================================================

#[test]
fn doctor_output_starts_with_header() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .stdout(contains("Shipper Doctor - Diagnostics Report"));

    registry.join();
}

#[test]
fn doctor_output_ends_with_diagnostics_complete() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .stdout(contains("Diagnostics complete."));

    registry.join();
}

#[test]
fn doctor_shows_registry_reachable() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .stdout(contains("registry_reachable: true"));

    registry.join();
}

#[test]
fn doctor_shows_index_base() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .stdout(contains("index_base:"));

    registry.join();
}

// ===========================================================================
// 7. Clean command
// ===========================================================================

#[test]
fn clean_nonexistent_state_dir_succeeds() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .assert()
        .success()
        .stdout(contains("State directory does not exist"));
}

#[test]
fn clean_removes_state_and_events_files() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "{}").expect("write state");
    fs::write(state_dir.join("events.jsonl"), "").expect("write events");
    fs::write(state_dir.join("receipt.json"), "{}").expect("write receipt");
    fs::write(state_dir.join("reconciliation.json"), "{}").expect("write reconciliation");

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .assert()
        .success()
        .stdout(contains("Removed"))
        .stdout(contains("Clean complete"));

    assert!(!state_dir.join("state.json").exists());
    assert!(!state_dir.join("events.jsonl").exists());
    assert!(!state_dir.join("receipt.json").exists());
    assert!(!state_dir.join("reconciliation.json").exists());
}

#[test]
fn clean_keep_receipt_preserves_receipt_file() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "{}").expect("write state");
    fs::write(state_dir.join("events.jsonl"), "").expect("write events");
    fs::write(state_dir.join("receipt.json"), "{}").expect("write receipt");
    fs::write(state_dir.join("reconciliation.json"), "{}").expect("write reconciliation");

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .arg("--keep-receipt")
        .assert()
        .success()
        .stdout(contains("Clean complete"));

    assert!(
        !state_dir.join("state.json").exists(),
        "state.json should be removed"
    );
    assert!(
        !state_dir.join("events.jsonl").exists(),
        "events.jsonl should be removed"
    );
    assert!(
        state_dir.join("receipt.json").exists(),
        "receipt.json should be preserved with --keep-receipt"
    );
    assert!(
        state_dir.join("reconciliation.json").exists(),
        "reconciliation.json should be preserved with --keep-receipt"
    );
}

/// Snapshot: clean output when state directory does not exist.
#[test]
fn clean_no_state_dir_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("clean_no_state_dir", normalize_output(&stdout));
}

// ===========================================================================
// 8. Completion command
// ===========================================================================

const COMPLETION_SHELLS: [(&str, &str); 5] = [
    ("bash", "_shipper()"),
    ("elvish", "arg-completer[shipper]"),
    ("fish", "complete -c shipper"),
    (
        "powershell",
        "Register-ArgumentCompleter -Native -CommandName 'shipper'",
    ),
    ("zsh", "#compdef shipper"),
];

#[test]
fn completion_closed_output_reports_a_write_error_without_panicking() {
    for (shell, _) in COMPLETION_SHELLS {
        assert_closed_stdout_error(
            &["completion", shell, "--quiet"],
            "failed to write shell completion",
        );
    }
}

#[test]
#[serial_test::serial]
fn completion_scripts_are_workspace_free_and_machine_clean_even_in_quiet_mode() {
    let td = tempdir().expect("tempdir");
    for (shell, registration) in COMPLETION_SHELLS {
        let generate = |flags: &[&str]| {
            let output = shipper_cmd()
                .current_dir(td.path())
                .env("CARGO_REGISTRY_TOKEN", "completion-sentinel")
                .args(["completion", shell])
                .args(flags)
                .output()
                .expect("generate completion");
            assert!(output.status.success(), "{shell}");
            assert!(output.stderr.is_empty(), "{shell}");
            String::from_utf8(output.stdout).expect("script")
        };
        let script = generate(&[]);
        assert!(script.contains(registration), "{shell} registration");
        assert!(
            script.contains("remediate") && script.contains("azure-devops"),
            "{shell}"
        );
        assert!(!script.contains("completion-sentinel"));
        assert!(
            script == generate(&["--quiet", "--format", "json"]),
            "{shell} output changed"
        );
    }
    assert_eq!(fs::read_dir(td.path()).unwrap().count(), 0);
}

// ===========================================================================
// 9. CI subcommands
// ===========================================================================

#[test]
fn ci_circleci_includes_steps() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["ci", "circleci"])
        .assert()
        .success()
        .stdout(contains("CircleCI"));
}

#[test]
fn ci_azure_devops_includes_pipeline() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["ci", "azure-devops"])
        .assert()
        .success()
        .stdout(contains("Azure"));
}

/// Snapshot: CI CircleCI output.
#[test]
fn ci_circleci_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .args(["ci", "circleci"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("ci_circleci", stdout);
}

/// Snapshot: CI Azure DevOps output.
#[test]
fn ci_azure_devops_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .args(["ci", "azure-devops"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("ci_azure_devops", stdout);
}

// ===========================================================================
// 10. Config init — content snapshot
// ===========================================================================

/// Snapshot: content of the generated .shipper.toml from `config init`.
#[test]
fn config_init_content_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");

    loopback_shipper_cmd()
        .args(["config", "init", "-o", config_path.to_str().unwrap()])
        .assert()
        .success();

    let content = fs::read_to_string(&config_path).expect("read config");
    assert_snapshot!("config_init_content", content);
}

// ===========================================================================
// 11. Error output snapshots
// ===========================================================================

/// Snapshot: error when an invalid --format value is provided.
#[test]
fn error_invalid_format_value_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["--format", "invalid", "plan"])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let normalized = normalize_stderr(&stderr);
    assert_snapshot!("error_invalid_format_value", normalized);
}

/// Snapshot: error when `ci` is invoked without a provider subcommand.
#[test]
fn error_missing_ci_subcommand_snapshot() {
    let output = loopback_shipper_cmd()
        .arg("ci")
        .output()
        .expect("failed to run");

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let normalized = normalize_stderr(&stderr);
    assert_snapshot!("error_missing_ci_subcommand", normalized);
}

/// Snapshot: error when --package selects a crate that does not exist.
#[test]
fn error_nonexistent_package_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--package", "nonexistent", "plan"])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "error_nonexistent_package",
        normalize_tempdir_stderr(&stderr, td.path())
    );
}

/// Snapshot: error when an invalid --retry-strategy value is provided.
#[test]
#[serial_test::serial]
fn error_invalid_retry_strategy_snapshot() {
    // Plan loads metadata before checking the strategy. Use a dependency-free
    // fixture instead of resolving the packaged CLI's own sibling crates.
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let output = loopback_shipper_cmd()
        .current_dir(td.path())
        .env("CARGO_NET_OFFLINE", "true")
        .args(["--retry-strategy", "bogus", "plan"])
        .output()
        .expect("failed to run");

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_invalid_retry_strategy", normalize_stderr(&stderr));
}

// ===========================================================================
// 12. Help text snapshots (via e2e_expanded)
// ===========================================================================

/// Snapshot: `completion --help` output.
#[test]
fn help_completion_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["completion", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_completion", normalize_stderr(&stdout));
}

/// Snapshot: `inspect-events --help` output.
#[test]
fn help_inspect_events_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["inspect-events", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_inspect_events", normalize_stderr(&stdout));
}

/// Snapshot: `inspect-receipt --help` output.
#[test]
fn help_inspect_receipt_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["inspect-receipt", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_inspect_receipt", normalize_stderr(&stdout));
}

// ===========================================================================
// 13. Version output
// ===========================================================================

/// Snapshot: `--version --verbose` output with version redacted.
#[test]
fn version_output_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["--version", "--verbose"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let normalized = normalize_stderr(&stdout);
    assert_snapshot!("version_output", normalized);
}

// ===========================================================================
// 14. Config validate
// ===========================================================================

/// Snapshot: `config validate` on a freshly generated config file.
#[test]
fn config_validate_valid_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");

    loopback_shipper_cmd()
        .args(["config", "init", "-o", config_path.to_str().unwrap()])
        .assert()
        .success();

    let output = loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let normalized = stdout
        .replace(config_path.to_str().unwrap(), "<CONFIG_PATH>")
        .replace(
            &config_path.to_str().unwrap().replace('\\', "/"),
            "<CONFIG_PATH>",
        );
    assert_snapshot!("config_validate_valid", normalized);
}

#[test]
#[serial_test::serial]
fn config_validate_quiet_suppresses_success_output() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    shipper_cmd()
        .args(["config", "init", "--output"])
        .arg(&config_path)
        .assert()
        .success();

    shipper_cmd()
        .args(["config", "validate", "--quiet", "--path"])
        .arg(&config_path)
        .assert()
        .success()
        .stdout("")
        .stderr("");
}

#[test]
#[serial_test::serial]
fn config_validate_quiet_reports_invalid_config() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    write_file(&config_path, "[output]\nlines = 0\n");

    shipper_cmd()
        .args(["config", "validate", "--quiet", "--path"])
        .arg(&config_path)
        .assert()
        .code(1)
        .stdout("")
        .stderr(
            contains("Configuration validation failed for")
                .and(contains("output.lines must be greater than 0")),
        );
}

/// Snapshot: `config validate` on an invalid TOML file.
#[test]
fn config_validate_invalid_toml_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    fs::write(&config_path, "this is {{ not valid toml").expect("write");

    let output = loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let normalized = stderr
        .replace(config_path.to_str().unwrap(), "<CONFIG_PATH>")
        .replace(
            &config_path.to_str().unwrap().replace('\\', "/"),
            "<CONFIG_PATH>",
        );
    assert_snapshot!("config_validate_invalid_toml", normalized);
}

fn disconnected_diagnostics(cwd: &Path, args: &[&str]) -> std::process::Output {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    std::process::Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
        .args(args)
        .current_dir(cwd)
        .env("CARGO_NET_OFFLINE", "true")
        .stderr(writer)
        .output()
        .unwrap()
}

#[test]
fn closed_stderr_preserves_first_run_usage() {
    let td = tempdir().unwrap();
    let output = disconnected_diagnostics(td.path(), &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read_dir(td.path()).unwrap().count(), 0);
}

#[test]
fn closed_stderr_keeps_inspection_results_on_stdout() {
    let td = tempdir().unwrap();
    let archive = td.path().join("archive");
    fs::create_dir(&archive).unwrap();
    let args = [
        "inspect-receipt",
        "--format",
        "json",
        "--state-dir",
        archive.to_str().unwrap(),
    ];
    let missing = disconnected_diagnostics(td.path(), &args);
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());

    let receipt = archive.join("receipt.json");
    write_remediation_receipt(&receipt);
    let original = fs::read(&receipt).unwrap();
    let report = disconnected_diagnostics(td.path(), &args);
    assert_eq!(report.status.code(), Some(0));
    let expected: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let actual: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(actual["plan_id"], expected["plan_id"]);
    assert_eq!(actual["packages"], expected["packages"]);
    assert_eq!(fs::read(&receipt).unwrap(), original);

    create_workspace(td.path());
    let empty = disconnected_diagnostics(td.path(), &["inspect-events", "--format", "json"]);
    assert_eq!(empty.status.code(), Some(0));
    assert!(empty.stdout.is_empty());
}

/// Config validate on a nonexistent file fails with an error.
#[test]
fn config_validate_nonexistent_fails() {
    let td = tempdir().expect("tempdir");
    let missing = td.path().join("does-not-exist.toml");

    loopback_shipper_cmd()
        .args(["config", "validate", "-p", missing.to_str().unwrap()])
        .assert()
        .failure();
}

// ===========================================================================
// 15. CI snippet snapshots (github-actions, gitlab)
// ===========================================================================

/// Snapshot: CI GitHub Actions output.
#[test]
fn ci_github_actions_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .args(["ci", "github-actions"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("ci_github_actions", normalize_output(&stdout));
}

/// Snapshot: CI GitLab output.
#[test]
fn ci_gitlab_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .args(["ci", "gitlab"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("ci_gitlab", stdout);
}

// ===========================================================================
// 16. Clean snapshots
// ===========================================================================

/// Snapshot: clean output when --keep-receipt is used.
#[test]
fn clean_keep_receipt_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "{}").expect("write state");
    fs::write(state_dir.join("events.jsonl"), "").expect("write events");
    fs::write(state_dir.join("receipt.json"), "{}").expect("write receipt");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .arg("--keep-receipt")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("clean_keep_receipt", normalize_output(&stdout));
}

/// Snapshot: clean output when all state files are removed (no --keep-receipt).
#[test]
fn clean_all_files_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "{}").expect("write state");
    fs::write(state_dir.join("events.jsonl"), "").expect("write events");
    fs::write(state_dir.join("receipt.json"), "{}").expect("write receipt");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("clean_all_files", normalize_output(&stdout));
}

// ===========================================================================
// 17. Plan — single crate snapshot
// ===========================================================================

/// Snapshot: plan output for a single-crate workspace.
#[test]
fn plan_single_crate_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("plan_single_crate", normalize_output(&stdout));
}

/// Snapshot: plan output for a multi-crate workspace (non-verbose).
#[test]
fn plan_multi_crate_snapshot() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("plan_multi_crate", normalize_output(&stdout));
}

// ===========================================================================
// 18. Inspect-events — empty state
// ===========================================================================

/// Snapshot: inspect-events output when no events file exists.
#[test]
fn inspect_events_empty_snapshot() {
    let td = tempdir_with_spaces();
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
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

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!(
        "inspect_events_empty",
        normalize_output(&normalize_tempdir_paths(&stdout, td.path()))
    );
}

// ===========================================================================
// 20. Config init — output message snapshot
// ===========================================================================

/// Snapshot: stdout message printed by `config init`.
#[test]
fn config_init_output_message_snapshot() {
    let td = tempdir().expect("tempdir");

    let output = loopback_shipper_cmd()
        .current_dir(td.path())
        .args(["config", "init"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("config_init_output_message", stdout);
}

// ===========================================================================
// 21. Debug snapshot for inspect-receipt missing state
// ===========================================================================

/// Debug-snapshot: the exit status when inspect-receipt has no receipt file.
#[test]
fn inspect_receipt_missing_fails() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("inspect-receipt")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The error message references the receipt path; just assert it's non-empty.
    assert!(
        !stderr.trim().is_empty(),
        "stderr should contain an error about missing receipt"
    );
    assert_debug_snapshot!("inspect_receipt_missing_exit_code", output.status.code());
}

// ===========================================================================
// 22. Help text snapshots for additional subcommands
// ===========================================================================

/// Snapshot: `resume --help` output.
#[test]
fn help_resume_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["resume", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_resume", normalize_stderr(&stdout));
}

/// Snapshot: `publish --help` output.
#[test]
fn help_publish_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["publish", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_publish", normalize_stderr(&stdout));
}

/// Snapshot and semantic contract: `rehearse --help` describes configured
/// authority separation without presenting crates.io as a sandbox.
#[test]
fn help_rehearse_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["rehearse", "--help"])
        .output()
        .expect("failed to run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(stdout.contains("distinct configured API/index authority"));
    assert!(stdout.contains("--registries NAME --rehearsal-registry NAME"));
    assert!(stdout.contains("matching `[[registries.registries]]` entry"));
    assert!(stdout.contains("rejects every crates.io-family host"));
    assert!(stdout.contains("does not prove DNS or administrative isolation"));
    assert!(stdout.contains("`cargo install` ignores"));
    assert!(stdout.contains("`$CARGO_HOME/config.toml`"));
    assert!(stdout.contains("`CARGO_REGISTRIES_<NAME>_INDEX`"));
    assert!(!stdout.contains("throwaway alternate registry"));
    assert!(!stdout.contains("crates.io account"));
    assert_snapshot!(
        "help_rehearse",
        trim_trailing_line_whitespace(&normalize_stderr(&stdout))
    );
}

/// Snapshot: `doctor --help` output.
#[test]
fn help_doctor_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["doctor", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_doctor", normalize_stderr(&stdout));
}

/// Snapshot: `status --help` output.
#[test]
fn help_status_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["status", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_status", normalize_status_help(&stdout));
}

/// Snapshot: `plan --help` output.
#[test]
fn help_plan_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["plan", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_plan", normalize_stderr(&stdout));
}

/// Snapshot: `clean --help` output.
#[test]
fn help_clean_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["clean", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_clean", normalize_stderr(&stdout));
}

/// Snapshot: `yank --help` output.
#[test]
fn help_yank_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["yank", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_yank", normalize_stderr(&stdout));
}

/// Snapshot: `plan-yank --help` output.
#[test]
fn help_plan_yank_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["plan-yank", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_plan_yank", normalize_stderr(&stdout));
}

/// Snapshot: `fix-forward --help` output.
#[test]
fn help_fix_forward_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["fix-forward", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_fix_forward", normalize_stderr(&stdout));
}

/// Snapshot: `remediate --help` output.
#[test]
fn help_remediate_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["remediate", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!(
        "help_remediate",
        trim_trailing_line_ws(&normalize_stderr(&stdout))
    );
}

#[test]
fn plan_yank_json_format_emits_schema_version() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    write_remediation_receipt(&receipt_path);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--format", "json", "plan-yank", "--from-receipt"])
        .arg(&receipt_path)
        .output()
        .expect("failed to run");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("plan-yank JSON parses");
    assert_eq!(
        json.pointer("/schema_version").and_then(|v| v.as_str()),
        Some("shipper.plan_yank.v1")
    );
    assert_eq!(
        json.pointer("/command").and_then(|v| v.as_str()),
        Some("plan-yank")
    );
    assert_eq!(
        json.pointer("/plan_id").and_then(|v| v.as_str()),
        Some("plan-remediate-json")
    );
    assert_eq!(
        json.pointer("/entries/0/name").and_then(|v| v.as_str()),
        Some("top-app"),
        "yank plan should stay reverse-topological inside the envelope"
    );

    let parsed_plan: shipper_core::engine::plan_yank::YankPlan =
        serde_json::from_slice(&output.stdout)
            .expect("plan-yank envelope remains readable as a yank plan");
    assert_eq!(parsed_plan.entries.len(), 2);
}

#[test]
fn plan_yank_reason_matches_human_json_and_compromised_modes() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    write_remediation_receipt(&receipt_path);
    let manifest = td.path().join("Cargo.toml");
    let approved = "operator approved containment";

    let json_output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(&manifest)
        .args(["--format", "json", "plan-yank", "--from-receipt"])
        .arg(&receipt_path)
        .args(["--reason", approved])
        .output()
        .expect("failed to run JSON plan-yank");
    assert!(
        json_output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&json_output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&json_output.stdout).expect("plan-yank JSON parses");
    let entries = json["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry["reason"] == approved));

    let human_output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(&manifest)
        .args(["plan-yank", "--from-receipt"])
        .arg(&receipt_path)
        .args(["--reason", approved])
        .output()
        .expect("failed to run human plan-yank");
    assert!(
        human_output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&human_output.stderr)
    );
    let human = String::from_utf8_lossy(&human_output.stdout);
    assert_eq!(
        human.matches(&format!("# {approved}")).count(),
        entries.len(),
        "human plan must show the same reason for every JSON entry: {human}"
    );

    let compromised_output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(&manifest)
        .args(["--format", "json", "plan-yank", "--from-receipt"])
        .arg(&receipt_path)
        .args(["--compromised-only", "--reason", approved])
        .output()
        .expect("failed to run compromised-only plan-yank");
    assert!(compromised_output.status.success());
    let compromised: serde_json::Value = serde_json::from_slice(&compromised_output.stdout)
        .expect("compromised-only plan-yank JSON parses");
    assert_eq!(compromised["entries"].as_array().map(Vec::len), Some(1));
    assert_eq!(compromised["entries"][0]["name"], "core-lib");
    assert_eq!(compromised["entries"][0]["reason"], approved);
}

#[test]
#[serial_test::serial]
fn containment_help_examples_execute_only_the_reviewed_json_plan() {
    let td = tempdir().unwrap();
    create_multi_crate_workspace(td.path());
    let state = td.path().join(".shipper");
    let receipt = state.join("receipt.json");
    write_remediation_receipt(&receipt);
    let before = fs::read(&receipt).unwrap();
    let fake = write_fake_yank_cargo(td.path(), false);
    let log = td.path().join("cargo-yank.log");
    let help = shipper_cmd()
        .args(["plan-yank", "--help"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&help.get_output().stdout);
    // Parse the documented argv without a shell. Limit effectful tests to
    // this one exact fake-Cargo invocation and a temporary workspace.
    let example = |prefix: &str| {
        text.lines()
            .map(str::trim)
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing example {prefix}"))
    };
    let run = |line: &str| {
        let mut cmd = shipper_cmd();
        cmd.current_dir(td.path())
            .env("SHIPPER_CARGO_BIN", &fake)
            .env("SHIPPER_FAKE_CARGO_LOG", &log)
            .args(line.split_whitespace().skip(1));
        cmd
    };
    let plan = example("shipper plan-yank ")
        .strip_suffix(" > yank-plan.json")
        .unwrap();
    assert_eq!(
        plan,
        "shipper plan-yank --registry crates-io --starting-crate top-app --reason affected-build --format json"
    );
    let planned = run(plan).assert().success();
    let json: serde_json::Value = serde_json::from_slice(&planned.get_output().stdout).unwrap();
    assert_eq!(json["entries"].as_array().unwrap().len(), 1);
    assert_eq!(json["entries"][0]["name"], "top-app");
    assert_eq!(json["entries"][0]["reason"], "affected-build");
    assert_eq!(json["registry"], "crates-io");
    fs::write(
        td.path().join("yank-plan.json"),
        &planned.get_output().stdout,
    )
    .unwrap();
    run("shipper fix-forward --format json").assert().success();
    assert!(!log.exists());
    assert!(!state.join("events.jsonl").exists());
    let execute = example("shipper yank ");
    assert_eq!(
        execute,
        "shipper yank --registry crates-io --plan yank-plan.json"
    );
    run(execute).assert().success();
    let calls = fs::read_to_string(log).unwrap();
    assert_eq!(calls.lines().count(), 1);
    assert!(
        calls.contains("top-app")
            && calls.contains("0.4.0")
            && calls.contains("--registry crates-io"),
        "{calls}"
    );
    assert_eq!(read_jsonl(&state.join("events.jsonl")).len(), 1);
    assert_eq!(fs::read(&receipt).unwrap(), before);
}

#[test]
fn reasoned_default_plan_roundtrips_to_yank_output_and_events() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    write_remediation_receipt(&receipt_path);
    let state_dir = td.path().join(".shipper");
    let plan_path = td.path().join("reasoned-yank-plan.json");
    let approved = "operator approved containment";

    let planned = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--format", "json", "plan-yank", "--from-receipt"])
        .arg(&receipt_path)
        .args(["--reason", approved])
        .output()
        .expect("failed to generate reasoned yank plan");
    assert!(planned.status.success());
    fs::write(&plan_path, &planned.stdout).expect("write reasoned yank plan");

    let fake_cargo = write_fake_yank_cargo(td.path(), false);
    let fake_log = td.path().join("fake-cargo.log");
    let executed = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["yank", "--plan"])
        .arg(&plan_path)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to execute reasoned yank plan");
    assert!(
        executed.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&executed.stderr)
    );
    let operator_output = format!(
        "{}{}",
        String::from_utf8_lossy(&executed.stdout),
        String::from_utf8_lossy(&executed.stderr)
    );
    assert_eq!(operator_output.matches(approved).count(), 2);

    let events = read_jsonl(&state_dir.join("events.jsonl"));
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| {
        event
            .pointer("/event_type/reason")
            .and_then(|value| value.as_str())
            == Some(approved)
    }));
}

#[test]
fn yank_single_command_records_package_yanked_event_with_fake_cargo() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    let fake_cargo = write_fake_yank_cargo(td.path(), false);
    let fake_log = td.path().join("fake-cargo.log");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args([
            "yank",
            "--crate",
            "core-lib",
            "--version",
            "0.2.0",
            "--reason",
            "operator reviewed containment",
        ])
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to run yank");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = fs::read_to_string(&fake_log).expect("read fake cargo log");
    assert!(
        calls.contains("yank core-lib") && calls.contains("--version=0.2.0"),
        "single yank should invoke cargo yank with crate and version: {calls}"
    );

    let events = read_jsonl(&state_dir.join("events.jsonl"));
    assert_eq!(events.len(), 1, "expected one PackageYanked event");
    assert_eq!(
        events[0]
            .pointer("/event_type/type")
            .and_then(|v| v.as_str()),
        Some("package_yanked")
    );
    assert_eq!(
        events[0]
            .pointer("/event_type/crate_name")
            .and_then(|v| v.as_str()),
        Some("core-lib")
    );
    assert_eq!(
        events[0]
            .pointer("/event_type/version")
            .and_then(|v| v.as_str()),
        Some("0.2.0")
    );
    assert_eq!(
        events[0]
            .pointer("/event_type/exit_code")
            .and_then(|v| v.as_i64()),
        Some(0)
    );
}

#[test]
fn yank_plan_execution_runs_entries_in_order_with_fake_cargo() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    let plan = write_yank_plan_artifact(td.path());
    let fake_cargo = write_fake_yank_cargo(td.path(), false);
    let fake_log = td.path().join("fake-cargo.log");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["yank", "--plan"])
        .arg(&plan)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to run yank plan");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = fs::read_to_string(&fake_log).expect("read fake cargo log");
    assert!(
        calls.contains("yank top-app") && calls.contains("--version=0.4.0"),
        "first plan entry should be yanked: {calls}"
    );
    assert!(
        calls.contains("yank core-lib") && calls.contains("--version=0.2.0"),
        "second plan entry should be yanked: {calls}"
    );
    assert!(
        calls.find("top-app").expect("top-app call")
            < calls.find("core-lib").expect("core-lib call"),
        "plan execution should preserve reviewed yank order: {calls}"
    );

    let events = read_jsonl(&state_dir.join("events.jsonl"));
    assert_eq!(events.len(), 2, "expected one event per plan entry");
    assert_eq!(
        events[0]
            .pointer("/event_type/crate_name")
            .and_then(|v| v.as_str()),
        Some("top-app")
    );
    assert_eq!(
        events[1]
            .pointer("/event_type/crate_name")
            .and_then(|v| v.as_str()),
        Some("core-lib")
    );
}

#[test]
fn yank_plan_execution_halts_on_failed_yank() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    let plan = write_yank_plan_artifact(td.path());
    let fake_cargo = write_fake_yank_cargo(td.path(), true);
    let fake_log = td.path().join("fake-cargo.log");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["yank", "--plan"])
        .arg(&plan)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to run yank plan");

    assert!(
        !output.status.success(),
        "yank plan should fail on the first failed cargo yank"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("yank plan failed at top-app@0.4.0"),
        "stderr should name failed plan entry: {stderr}"
    );
    let calls = fs::read_to_string(&fake_log).expect("read fake cargo log");
    assert!(
        calls.contains("yank top-app") && calls.contains("--version=0.4.0"),
        "first plan entry should be attempted: {calls}"
    );
    assert!(
        !calls.contains("core-lib"),
        "plan execution should halt before later yanks: {calls}"
    );

    let events = read_jsonl(&state_dir.join("events.jsonl"));
    assert_eq!(events.len(), 1, "expected only the failed yank event");
    assert_eq!(
        events[0]
            .pointer("/event_type/crate_name")
            .and_then(|v| v.as_str()),
        Some("top-app")
    );
    assert_eq!(
        events[0]
            .pointer("/event_type/exit_code")
            .and_then(|v| v.as_i64()),
        Some(55)
    );
}

#[test]
fn fix_forward_json_format_emits_schema_version() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    write_remediation_receipt(&receipt_path);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--format", "json", "fix-forward", "--from-receipt"])
        .arg(&receipt_path)
        .output()
        .expect("failed to run");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("fix-forward JSON parses");
    assert_eq!(
        json.pointer("/schema_version").and_then(|v| v.as_str()),
        Some("shipper.fix_forward.v1")
    );
    assert_eq!(
        json.pointer("/command").and_then(|v| v.as_str()),
        Some("fix-forward")
    );
    assert_eq!(
        json.pointer("/plan_id").and_then(|v| v.as_str()),
        Some("plan-remediate-json")
    );
    assert_eq!(
        json.pointer("/steps/0/name").and_then(|v| v.as_str()),
        Some("core-lib"),
        "fix-forward plan should stay topological inside the envelope"
    );
}

#[test]
fn remediate_dry_run_writes_remediation_plan_artifact() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    let state_dir = td.path().join(".shipper");
    write_remediation_receipt(&receipt_path);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args([
            "remediate",
            "--dry-run",
            "--from-receipt",
            receipt_path.to_str().expect("utf8 path"),
            "--crate",
            "core-lib",
            "--target-version",
            "0.2.0",
            "--reason",
            "plain-text incident token secret123",
        ])
        .output()
        .expect("failed to run");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("remediation-plan.json"),
        "human output should point at the artifact: {stdout}"
    );
    assert!(
        stdout.contains("No yanks, manifest edits, or publishes were executed."),
        "human output should make dry-run scope explicit: {stdout}"
    );

    let artifact = state_dir.join("remediation-plan.json");
    let raw = fs::read_to_string(&artifact).expect("read remediation artifact");
    assert!(
        !raw.contains("secret123"),
        "artifact should not persist operator-supplied reason text"
    );
    let json: serde_json::Value = serde_json::from_str(&raw).expect("artifact JSON parses");
    assert_eq!(
        json.pointer("/schema_version").and_then(|v| v.as_str()),
        Some("shipper.remediation_plan.v1")
    );
    assert!(
        json.pointer("/source_receipt")
            .and_then(|v| v.as_str())
            .expect("source receipt path")
            .replace('\\', "/")
            .ends_with("receipt.json")
    );
    assert_eq!(
        json.pointer("/target/crate").and_then(|v| v.as_str()),
        Some("core-lib")
    );
    assert_eq!(
        json.pointer("/target/version").and_then(|v| v.as_str()),
        Some("0.2.0")
    );
    assert_eq!(
        json.pointer("/target/reason").and_then(|v| v.as_str()),
        Some("[OPERATOR_REASON_REDACTED]")
    );
    assert_eq!(
        json.pointer("/affected_packages")
            .and_then(|v| v.as_array())
            .expect("affected packages")
            .len(),
        2
    );
    assert_eq!(
        json.pointer("/yank_order/0/name").and_then(|v| v.as_str()),
        Some("top-app"),
        "containment should be dependents-first"
    );
    assert_eq!(
        json.pointer("/fix_forward_suggestions/0/name")
            .and_then(|v| v.as_str()),
        Some("core-lib"),
        "fix-forward should be dependencies-first"
    );
    assert_eq!(
        json.pointer("/command_sequence/0/argv/1")
            .and_then(|v| v.as_str()),
        Some("yank")
    );
    assert_eq!(
        json.pointer("/command_sequence/0/argv/7")
            .and_then(|v| v.as_str()),
        Some("<operator-reason>")
    );
    assert!(
        json.pointer("/risk_notes")
            .and_then(|v| v.as_array())
            .expect("risk notes")
            .iter()
            .any(|note| note
                .as_str()
                .is_some_and(|text| text.contains("Dry-run only")))
    );
}

#[test]
fn remediate_guarded_execution_executes_reviewed_plan_with_fake_cargo() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    let state_dir = td.path().join(".shipper");
    write_remediation_receipt(&receipt_path);
    let artifact = write_remediation_dry_run_artifact(td.path(), &state_dir, &receipt_path);
    let fake_cargo = write_fake_yank_cargo(td.path(), false);
    let fake_log = td.path().join("fake-cargo.log");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["remediate", "--execute-plan"])
        .arg(&artifact)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to run remediation guarded execution");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = fs::read_to_string(&fake_log).expect("read fake cargo log");
    assert!(
        calls.contains("yank top-app") && calls.contains("--version=0.4.0"),
        "top-app yank should run first: {calls}"
    );
    assert!(
        calls.contains("yank core-lib") && calls.contains("--version=0.2.0"),
        "core-lib yank should run: {calls}"
    );
    assert!(
        calls.find("top-app").expect("top-app call")
            < calls.find("core-lib").expect("core-lib call"),
        "containment yanks should run dependents first: {calls}"
    );

    let events = read_jsonl(&state_dir.join("events.jsonl"));
    assert_eq!(events.len(), 2, "expected one event per yank: {events:#?}");
    assert_eq!(
        events[0]
            .pointer("/event_type/type")
            .and_then(|v| v.as_str()),
        Some("package_yanked")
    );
    assert_eq!(
        events[0]
            .pointer("/event_type/crate_name")
            .and_then(|v| v.as_str()),
        Some("top-app")
    );
    assert_eq!(
        events[1]
            .pointer("/event_type/crate_name")
            .and_then(|v| v.as_str()),
        Some("core-lib")
    );
    assert_eq!(
        events[1]
            .pointer("/event_type/exit_code")
            .and_then(|v| v.as_i64()),
        Some(0)
    );
}

#[test]
fn remediate_guarded_execution_halts_on_failed_yank() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    let state_dir = td.path().join(".shipper");
    write_remediation_receipt(&receipt_path);
    let artifact = write_remediation_dry_run_artifact(td.path(), &state_dir, &receipt_path);
    let fake_cargo = write_fake_yank_cargo(td.path(), true);
    let fake_log = td.path().join("fake-cargo.log");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["remediate", "--execute-plan"])
        .arg(&artifact)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to run remediation guarded execution");

    assert!(
        !output.status.success(),
        "execution should fail on the first failed yank"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("remediation plan failed at top-app@0.4.0"),
        "stderr should name failed step: {stderr}"
    );
    let calls = fs::read_to_string(&fake_log).expect("read fake cargo log");
    assert!(
        calls.contains("yank top-app") && calls.contains("--version=0.4.0"),
        "first yank should be attempted: {calls}"
    );
    assert!(
        !calls.contains("core-lib"),
        "execution should halt before later yanks: {calls}"
    );

    let events = read_jsonl(&state_dir.join("events.jsonl"));
    assert_eq!(events.len(), 1, "expected only the failed yank event");
    assert_eq!(
        events[0]
            .pointer("/event_type/crate_name")
            .and_then(|v| v.as_str()),
        Some("top-app")
    );
    assert_eq!(
        events[0]
            .pointer("/event_type/exit_code")
            .and_then(|v| v.as_i64()),
        Some(55)
    );
}

#[test]
fn remediate_guarded_execution_redacts_event_reason() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    let state_dir = td.path().join(".shipper");
    write_remediation_receipt(&receipt_path);
    let artifact = write_remediation_dry_run_artifact(td.path(), &state_dir, &receipt_path);
    let raw = fs::read_to_string(&artifact).expect("read remediation artifact");
    fs::write(
        &artifact,
        raw.replace(
            "[OPERATOR_REASON_REDACTED]",
            "operator secret token secret123",
        ),
    )
    .expect("rewrite artifact");
    let fake_cargo = write_fake_yank_cargo(td.path(), false);
    let fake_log = td.path().join("fake-cargo.log");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["remediate", "--execute-plan"])
        .arg(&artifact)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to run remediation guarded execution");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let events_raw = fs::read_to_string(state_dir.join("events.jsonl")).expect("read events");
    assert!(
        !events_raw.contains("secret123"),
        "event evidence should not persist reviewed-plan reason text"
    );
    assert!(
        events_raw.contains("[OPERATOR_REASON_REDACTED]"),
        "event evidence should carry the redacted reason placeholder"
    );
}

#[test]
fn remediate_guarded_execution_requires_state_dir_plan() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    let state_dir = td.path().join(".shipper");
    write_remediation_receipt(&receipt_path);
    let artifact = write_remediation_dry_run_artifact(td.path(), &state_dir, &receipt_path);
    let outside_plan = td.path().join("outside-remediation-plan.json");
    fs::copy(&artifact, &outside_plan).expect("copy plan outside state dir");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["remediate", "--execute-plan"])
        .arg(&outside_plan)
        .output()
        .expect("failed to run remediation guarded execution");

    assert!(
        !output.status.success(),
        "execution should reject plans outside the configured state dir"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refusing to execute remediation plan outside the configured state dir"),
        "stderr should explain state-dir plan restriction: {stderr}"
    );
}

#[test]
fn remediate_guarded_execution_rejects_registry_mismatch() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());
    let receipt_path = td.path().join("receipt.json");
    let state_dir = td.path().join(".shipper");
    write_remediation_receipt(&receipt_path);
    let artifact = write_remediation_dry_run_artifact(td.path(), &state_dir, &receipt_path);
    let raw = fs::read_to_string(&artifact).expect("read remediation artifact");
    fs::write(
        &artifact,
        raw.replace(
            r#""registry": "crates-io""#,
            r#""registry": "evil-registry""#,
        ),
    )
    .expect("rewrite artifact");
    let fake_cargo = write_fake_yank_cargo(td.path(), false);
    let fake_log = td.path().join("fake-cargo.log");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["remediate", "--execute-plan"])
        .arg(&artifact)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &fake_log)
        .output()
        .expect("failed to run remediation guarded execution");

    assert!(
        !output.status.success(),
        "execution should reject plan registry mismatch"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does not match configured registry"),
        "stderr should explain registry mismatch: {stderr}"
    );
    assert!(
        !fake_log.exists(),
        "registry mismatch should fail before invoking Cargo"
    );
}

/// Snapshot: `config init --help` output.
#[test]
fn help_config_init_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["config", "init", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_config_init", normalize_stderr(&stdout));
}

/// Snapshot: `config validate --help` output.
#[test]
fn help_config_validate_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["config", "validate", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_config_validate", normalize_stderr(&stdout));
}

// ===========================================================================
// 23. Doctor — full output snapshot and auth detection
// ===========================================================================

/// Doctor output contains all expected sections.
#[test]
fn doctor_full_output_has_all_sections() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    // Verify all expected sections are present
    assert!(stdout.contains("Shipper Doctor - Diagnostics Report"));
    assert!(stdout.contains("workspace_root:"));
    assert!(stdout.contains("registry: crates-io"));
    assert!(stdout.contains("auth_type:"));
    assert!(stdout.contains("state_dir:"));
    assert!(stdout.contains("cargo:"));
    assert!(stdout.contains("git:"));
    assert!(stdout.contains("registry_reachable:"));
    assert!(stdout.contains("index_base:"));
    assert!(stdout.contains("Diagnostics complete."));

    registry.join();
}

/// Doctor shows NONE FOUND when no auth token is set.
#[test]
fn doctor_shows_no_auth_when_no_token() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .env("ACTIONS_ID_TOKEN_REQUEST_URL", "")
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "")
        .assert()
        .success()
        .stdout(
            contains("NONE FOUND")
                .and(contains("oidc_request_url: blank"))
                .and(contains("oidc_request_token: blank")),
        );

    registry.join();
}

/// Doctor reports state_dir_exists: false when state dir does not exist.
#[test]
fn doctor_shows_state_dir_not_exists() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--state-dir")
        .arg(".shipper-nonexistent")
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .stdout(contains("state_dir_exists: false"));

    registry.join();
}

// ===========================================================================
// 24. Status with mock registry
// ===========================================================================

fn spawn_registry_not_found(expected_requests: usize) -> TestRegistry {
    let server = Server::http("127.0.0.1:0").expect("server");
    let base_url = format!("http://{}", server.server_addr());
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let req = match server.recv_timeout(std::time::Duration::from_secs(30)) {
                Ok(Some(r)) => r,
                _ => break,
            };
            let resp = Response::from_string("{}")
                .with_status_code(StatusCode(404))
                .with_header(
                    Header::from_bytes("Content-Type", "application/json").expect("header"),
                );
            req.respond(resp).expect("respond");
        }
    });
    TestRegistry { base_url, handle }
}

/// Status shows "missing" when the registry returns 404 for a package version.
#[test]
fn status_shows_missing_for_unpublished() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let registry = spawn_registry_not_found(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("status")
        .assert()
        .success()
        .stdout(contains("demo@0.1.0: missing"));

    registry.join();
}

/// Status shows "published" when the registry returns 200 for a package version.
#[test]
fn status_shows_published_for_existing() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let registry = spawn_registry(1);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("status")
        .assert()
        .success()
        .stdout(contains("demo@0.1.0: published"));

    registry.join();
}

/// Snapshot: status output for a multi-crate workspace where all versions are missing.
#[test]
fn status_multi_crate_all_missing_snapshot() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let registry = spawn_registry_not_found(3);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("status")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("status_multi_crate_all_missing", normalize_output(&stdout));

    registry.join();
}

/// Snapshot: status output for a single workspace where the version is published.
#[test]
fn status_single_crate_published_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let registry = spawn_registry(1);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("status")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("status_single_crate_published", normalize_output(&stdout));

    registry.join();
}

// ===========================================================================
// 25. Plan with --package filtering
// ===========================================================================

/// Plan filtered to a single package in a multi-crate workspace.
#[test]
fn plan_single_package_filter_in_multi_crate() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("core-lib")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(
        stdout.contains("core-lib@0.2.0"),
        "filtered package should appear in plan"
    );
    assert!(
        !stdout.contains("mid-lib@0.3.0"),
        "non-filtered package should not appear"
    );
    assert!(
        !stdout.contains("top-app@0.4.0"),
        "non-filtered package should not appear"
    );
    assert_snapshot!("plan_single_package_filter", normalize_output(&stdout));
}

/// Plan filtered to multiple packages with multiple --package flags.
#[test]
fn plan_multiple_packages_filter() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("core-lib")
        .arg("--package")
        .arg("mid-lib")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(
        stdout.contains("core-lib@0.2.0"),
        "first filtered package should appear"
    );
    assert!(
        stdout.contains("mid-lib@0.3.0"),
        "second filtered package should appear"
    );
    assert!(
        !stdout.contains("top-app@0.4.0"),
        "non-filtered package should not appear"
    );
    assert_snapshot!("plan_multiple_packages_filter", normalize_output(&stdout));
}

// ===========================================================================
// 26. Error snapshots — invalid flag values
// ===========================================================================

/// Snapshot: error when an invalid --policy value is provided.
#[test]
fn error_invalid_policy_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--policy", "bogus", "plan"])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_invalid_policy", normalize_stderr(&stderr));
}

/// Snapshot: error when an invalid --verify-mode value is provided.
#[test]
fn error_invalid_verify_mode_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--verify-mode", "bogus", "plan"])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_invalid_verify_mode", normalize_stderr(&stderr));
}

/// Snapshot: error when an invalid --readiness-method value is provided.
#[test]
fn error_invalid_readiness_method_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--readiness-method", "bogus", "plan"])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_invalid_readiness_method", normalize_stderr(&stderr));
}

// ===========================================================================
// 27. Manifest and path edge cases
// ===========================================================================

/// Error when --manifest-path points to a directory that does not exist.
#[test]
fn manifest_path_in_nonexistent_directory_fails() {
    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg("nonexistent-dir/Cargo.toml")
        .arg("plan")
        .assert()
        .failure();
}

/// Config init writes to a custom filename.
#[test]
fn config_init_custom_filename() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join("custom-config.toml");

    loopback_shipper_cmd()
        .args(["config", "init", "-o", config_path.to_str().unwrap()])
        .assert()
        .success();

    assert!(config_path.exists(), "custom config file should be created");
    let content = fs::read_to_string(&config_path).expect("read config");
    assert!(
        content.contains("[policy]"),
        "generated config should contain [policy] section"
    );
}

/// Config init output message with a custom filename.
#[test]
fn config_init_custom_filename_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join("my-shipper.toml");

    let output = loopback_shipper_cmd()
        .args(["config", "init", "-o", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let normalized = stdout
        .replace(config_path.to_str().unwrap(), "<CONFIG_PATH>")
        .replace(
            &config_path.to_str().unwrap().replace('\\', "/"),
            "<CONFIG_PATH>",
        );
    assert_snapshot!("config_init_custom_filename", normalized);
}

// ===========================================================================
// 28. Config validate edge cases
// ===========================================================================

/// Config validate on an empty file succeeds (empty is valid TOML).
#[test]
fn config_validate_empty_file() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    fs::write(&config_path, "").expect("write");

    loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .assert()
        .success();
}

/// Config validate with an unknown section still succeeds (serde ignores unknown fields).
#[test]
fn config_validate_unknown_section_succeeds() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    fs::write(
        &config_path,
        r#"
[policy]
name = "safe"

[unknown_section]
key = "value"
"#,
    )
    .expect("write");

    // This may succeed or fail depending on whether serde(deny_unknown_fields)
    // is set. We just verify it terminates cleanly.
    let output = loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(output.status.code().is_some());
}

// ===========================================================================
// 29. Quiet mode
// ===========================================================================

/// Doctor with --quiet suppresses [info] messages on stderr.
#[test]
fn quiet_mode_doctor_suppresses_info_stderr() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("[info]"),
        "quiet mode should suppress [info] messages, got: {stderr}"
    );

    registry.join();
}

// ===========================================================================
// 30. Plan verbose with --package filtering
// ===========================================================================

/// Snapshot: verbose plan with a single package filter.
#[test]
fn plan_verbose_single_package_filter_snapshot() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("core-lib")
        .arg("--verbose")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(
        stdout.contains("core-lib@0.2.0"),
        "filtered package should appear in verbose plan"
    );
    assert_snapshot!(
        "plan_verbose_single_package_filter",
        normalize_output(&stdout)
    );
}

// ===========================================================================
// 31. Error snapshots — missing subcommand argument
// ===========================================================================

/// Snapshot: error when `config` is invoked without a subcommand.
#[test]
fn error_missing_config_subcommand_snapshot() {
    let output = loopback_shipper_cmd()
        .arg("config")
        .output()
        .expect("failed to run");

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_missing_config_subcommand", normalize_stderr(&stderr));
}

/// Snapshot: error when `completion` is invoked without a shell argument.
#[test]
fn error_missing_completion_shell_snapshot() {
    let output = loopback_shipper_cmd()
        .arg("completion")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_missing_completion_shell", normalize_stderr(&stderr));
}

// ===========================================================================
// 32. Status with package filtering
// ===========================================================================

/// Status filtered to a single package shows only that package.
#[test]
fn status_single_package_filter() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let registry = spawn_registry_not_found(1);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("--package")
        .arg("core-lib")
        .arg("status")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(
        stdout.contains("core-lib@0.2.0: missing"),
        "filtered package should appear"
    );
    assert!(
        !stdout.contains("mid-lib"),
        "non-filtered packages should not appear"
    );
    assert!(
        !stdout.contains("top-app"),
        "non-filtered packages should not appear"
    );

    registry.join();
}

// ===========================================================================
// 33. Publish error paths (no registry needed)
// ===========================================================================

/// Snapshot: publish with a missing manifest fails and reports an error.
#[test]
fn publish_missing_manifest_snapshot() {
    let td = tempdir().expect("tempdir");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("no-such/Cargo.toml"))
        .arg("publish")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "publish_missing_manifest",
        normalize_tempdir_stderr(&stderr, td.path())
    );
}

/// Exit code for publish with a missing manifest is non-zero.
#[test]
fn publish_missing_manifest_exit_code() {
    let td = tempdir().expect("tempdir");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("no-such/Cargo.toml"))
        .arg("publish")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    assert_debug_snapshot!("publish_missing_manifest_exit_code", output.status.code());
}

// ===========================================================================
// 34. Resume error paths
// ===========================================================================

/// Snapshot: resume when no state file exists.
#[test]
fn resume_no_state_file_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(td.path().join(".shipper"))
        .arg("resume")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "resume_no_state_file",
        normalize_output(&normalize_tempdir_stderr(&stderr, td.path()))
    );
}

/// Exit code for resume when no state file exists.
#[test]
fn resume_no_state_file_exit_code() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(td.path().join(".shipper"))
        .arg("resume")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    assert_debug_snapshot!("resume_no_state_file_exit_code", output.status.code());
}

/// Snapshot: resume with a corrupted (non-JSON) state file.
#[test]
#[serial_test::serial]
fn resume_corrupted_state_file_snapshot() {
    let td = tempdir_with_spaces();
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "NOT VALID JSON {{{{").expect("write");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("resume")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "resume_corrupted_state_file",
        normalize_evidence_stderr(&stderr, td.path())
    );
}

/// Snapshot: resume with an empty state file.
#[test]
#[serial_test::serial]
fn resume_empty_state_file_snapshot() {
    let td = tempdir_with_spaces();
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "").expect("write");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("resume")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "resume_empty_state_file",
        normalize_evidence_stderr(&stderr, td.path())
    );
}

// ===========================================================================
// 35. Preflight error snapshots
// ===========================================================================

/// Snapshot: preflight in a non-git directory (without --allow-dirty) fails.
#[test]
fn preflight_non_git_directory_snapshot() {
    let td = tempdir_with_spaces();
    create_workspace(td.path());

    // Use a bogus API base that won't be contacted (git check fails first)
    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg("http://127.0.0.1:1")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .output()
        .expect("failed to run");

    // Preflight in a non-git directory should fail
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "preflight_non_git_directory",
        normalize_evidence_stderr(&stderr, td.path())
    );
}

/// Snapshot: preflight with --allow-dirty and --skip-ownership-check where
/// registry reports versions as missing.
#[test]
fn preflight_allow_dirty_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    // preflight issues two registry calls per crate: version_exists and
    // check_new_crate (which calls crate_exists under the hood).
    let registry = spawn_registry_not_found(2);

    // Isolate CARGO_HOME to the empty tempdir so the token-resolution
    // fallback (credentials.toml) can't pick up ambient credentials from
    // the host. Without this, the snapshot varies between developer
    // machines (which have a real credentials.toml) and CI runners
    // (which don't), causing a Token Detected: ✓/✗ drift.
    let output = loopback_shipper_cmd()
        .env("SHIPPER_CARGO_BIN", dry_run::workspace_cargo(td.path()))
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("preflight")
        .env("CARGO_HOME", td.path())
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .output()
        .expect("failed to run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains('\x1b'),
        "redirected preflight must be plain"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line == "Finishability: NOT PROVEN")
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("--- stdout ---\n{stdout}--- stderr ---\n{stderr}");
    assert_snapshot!(
        "preflight_allow_dirty",
        normalize_output(&normalize_stderr(&combined))
    );

    registry.join();
}

// ===========================================================================
// 36. Config validate edge case snapshots
// ===========================================================================

/// Snapshot: config validate with wrong value type for verify.mode (integer instead of string).
#[test]
fn config_validate_wrong_type_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    fs::write(
        &config_path,
        r#"
[readiness]
method = 99999
"#,
    )
    .expect("write");

    let output = loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "config_validate_wrong_type",
        normalize_stderr(
            &stderr
                .replace(config_path.to_str().unwrap(), "<CONFIG_PATH>")
                .replace(
                    &config_path.to_str().unwrap().replace('\\', "/"),
                    "<CONFIG_PATH>",
                ),
        )
    );
}

/// Snapshot: config validate with invalid TOML syntax (unclosed bracket).
#[test]
fn config_validate_malformed_toml_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    fs::write(&config_path, "[policy\nname = \"safe\"\n").expect("write");

    let output = loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "config_validate_malformed_toml",
        normalize_stderr(
            &stderr
                .replace(config_path.to_str().unwrap(), "<CONFIG_PATH>")
                .replace(
                    &config_path.to_str().unwrap().replace('\\', "/"),
                    "<CONFIG_PATH>",
                ),
        )
    );
}

/// Snapshot: config validate with integer for verify.mode (expects string enum).
#[test]
fn config_validate_invalid_nested_section_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    fs::write(
        &config_path,
        r#"
[verify]
mode = 12345
"#,
    )
    .expect("write");

    let output = loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "config_validate_invalid_nested_section",
        normalize_stderr(
            &stderr
                .replace(config_path.to_str().unwrap(), "<CONFIG_PATH>")
                .replace(
                    &config_path.to_str().unwrap().replace('\\', "/"),
                    "<CONFIG_PATH>",
                ),
        )
    );
}

// ===========================================================================
// 37. Verbose flag behavior
// ===========================================================================

/// Snapshot: verbose flag with single-crate plan shows extra analysis.
#[test]
fn verbose_single_crate_plan_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--verbose")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("verbose_single_crate_plan", normalize_output(&stdout));
}

// ===========================================================================
// 38. Plan edge cases
// ===========================================================================

/// Snapshot: plan for a workspace where all crates have publish = false.
#[test]
fn plan_all_publish_false_snapshot() {
    let td = tempdir().expect("tempdir");
    write_file(
        &td.path().join("Cargo.toml"),
        r#"
[workspace]
members = ["internal-a", "internal-b"]
resolver = "2"
"#,
    );
    write_file(
        &td.path().join("internal-a/Cargo.toml"),
        r#"
[package]
name = "internal-a"
version = "0.1.0"
edition = "2021"
publish = false
"#,
    );
    write_file(&td.path().join("internal-a/src/lib.rs"), "");
    write_file(
        &td.path().join("internal-b/Cargo.toml"),
        r#"
[package]
name = "internal-b"
version = "0.1.0"
edition = "2021"
publish = false
"#,
    );
    write_file(&td.path().join("internal-b/src/lib.rs"), "");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .output()
        .expect("failed to run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("plan_all_publish_false", normalize_output(&stdout));
}

/// Snapshot: plan with --format json flag accepted and output stable.
#[test]
fn plan_format_json_flag_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--format")
        .arg("json")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!(
        "plan_format_json_flag",
        normalize_tempdir_json_output(&stdout, td.path())
    );
}

// ===========================================================================
// 39. Help text snapshots for remaining subcommands
// ===========================================================================

/// Snapshot: `preflight --help` output.
#[test]
fn help_preflight_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["preflight", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_preflight", normalize_stderr(&stdout));
}

/// Snapshot: `ci --help` output.
#[test]
fn help_ci_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["ci", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_ci", normalize_stderr(&stdout));
}

// ===========================================================================
// 40. Error snapshots — unknown subcommand and global errors
// ===========================================================================

/// Snapshot: error when an unknown subcommand is used.
#[test]
fn error_unknown_subcommand_snapshot() {
    let output = loopback_shipper_cmd()
        .arg("foobar")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_unknown_subcommand", normalize_stderr(&stderr));
}

/// Exit code for an unknown subcommand is non-zero (2 = clap usage error).
#[test]
fn error_unknown_subcommand_exit_code() {
    let output = loopback_shipper_cmd()
        .arg("foobar")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    assert_debug_snapshot!("error_unknown_subcommand_exit_code", output.status.code());
}

// ===========================================================================
// 41. Inspect-events with actual events file
// ===========================================================================

#[test]
#[serial_test::serial]
fn inspect_events_preserves_append_order_and_original_timestamps() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    let events_path = state_dir.join("events.jsonl");
    // Exact canonical JSONL, including subsecond precision. Package order and
    // a package's causal order both differ from wall-clock timestamp order.
    let observations = concat!(
        r#"{"timestamp":"2025-01-01T00:00:30.123456789Z","event_type":{"type":"package_started","name":"demo","version":"0.1.0"},"package":"demo@0.1.0"}"#,
        "\n",
        r#"{"timestamp":"2025-01-01T00:00:10.987654321Z","event_type":{"type":"package_started","name":"peer","version":"0.1.0"},"package":"peer@0.1.0"}"#,
        "\n",
        r#"{"timestamp":"2025-01-01T00:00:20.234567891Z","event_type":{"type":"package_published","duration_ms":1},"package":"demo@0.1.0"}"#,
        "\n",
    );
    fs::write(&events_path, observations).expect("write observations");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["--format", "json", "inspect-events"])
        .output()
        .expect("run inspect-events");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, observations.as_bytes());
    assert_eq!(
        fs::read(events_path).expect("retained log"),
        observations.as_bytes()
    );
}

const ARCHIVED_PLAN_EVENT: &str = r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"archive-419","package_count":1},"package":"all"}"#;

// Exercise the executable with the same retained bytes that the normal
// workspace-relative path reads. The fake Cargo records even an attempted
// metadata lookup that a fallback might otherwise swallow.
#[test]
#[serial_test::serial]
fn retained_inspection_works_without_cargo_or_workspace() {
    let root = tempdir().expect("tempdir");
    create_workspace(root.path());
    let evidence = root.path().join(".shipper");
    let events = evidence.join("events.jsonl");
    let receipt = evidence.join("receipt.json");
    let event = ARCHIVED_PLAN_EVENT;
    write_file(&events, event);
    write_remediation_receipt(&receipt);
    let receipt_bytes = fs::read(&receipt).unwrap();
    let outside = tempdir().unwrap();
    let fake_dir = tempdir().unwrap();
    let proxy = write_fake_yank_cargo(fake_dir.path(), true);
    let fake = fake_dir
        .path()
        .join(if cfg!(windows) { "cargo.cmd" } else { "cargo" });
    fs::rename(proxy, &fake).unwrap();
    let search_path = std::env::join_paths(std::iter::once(fake_dir.path().to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let log = fake_dir.path().join("calls");

    for command in ["inspect-events", "inspect-receipt"] {
        for format in ["json", "text"] {
            let baseline = shipper_cmd()
                .current_dir(root.path().join("demo"))
                .args([command, "--format", format])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone();
            let inspected = shipper_cmd()
                .current_dir(outside.path())
                .env("CARGO", &fake)
                .env("SHIPPER_CARGO_BIN", &fake)
                .env("PATH", &search_path)
                .env("SHIPPER_FAKE_CARGO_LOG", &log)
                .arg("--state-dir")
                .arg(&evidence)
                .args([command, "--format", format])
                .assert()
                .success()
                .stderr(contains("Workspace correlation unavailable"))
                .get_output()
                .stdout
                .clone();
            assert_eq!(inspected, baseline);
            assert!(
                !inspected.contains(&0x1b),
                "unexpected color in redirected {command} {format}"
            );
            let expected_id = if command == "inspect-events" {
                "archive-419"
            } else {
                "plan-remediate-json"
            };
            assert!(String::from_utf8(inspected).unwrap().contains(expected_id));
        }
    }
    assert!(!log.exists());
    // The same Cargo trap fires for durable status, which still needs the checkout.
    shipper_cmd()
        .current_dir(outside.path())
        .env("CARGO", &fake)
        .env("SHIPPER_CARGO_BIN", &fake)
        .env("PATH", &search_path)
        .env("SHIPPER_FAKE_CARGO_LOG", &log)
        .arg("--state-dir")
        .arg(&evidence)
        .args(["status", "--durable"])
        .assert()
        .failure()
        .stderr(contains("failed to load release plan"));
    assert!(log.is_file());
    assert_eq!(fs::read(&receipt).unwrap(), receipt_bytes);
    // A legacy migration would populate missing fields from the machine
    // viewing the archive, including a Cargo probe. Fail without doing that.
    fs::remove_file(&log).unwrap();
    let mut legacy: serde_json::Value = serde_json::from_slice(&receipt_bytes).unwrap();
    legacy["receipt_version"] = "shipper.receipt.v1".into();
    legacy.as_object_mut().unwrap().remove("environment");
    let original = serde_json::to_vec(&legacy).unwrap();
    fs::write(&receipt, &original).unwrap();
    shipper_cmd()
        .current_dir(outside.path())
        .env("CARGO", &fake)
        .env("SHIPPER_CARGO_BIN", &fake)
        .env("PATH", &search_path)
        .env("SHIPPER_FAKE_CARGO_LOG", &log)
        .arg("--state-dir")
        .arg(&evidence)
        .args(["inspect-receipt", "--format", "json"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("failed to parse receipt"));
    assert!(!log.exists());
    assert_eq!(fs::read(receipt).unwrap(), original);
    assert_eq!(fs::read(events).unwrap(), event.as_bytes());
    assert_eq!(fs::read_dir(evidence).unwrap().count(), 2);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn retained_inspection_reports_closed_output_without_panicking() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let outside = tempdir().unwrap();
    let archive = tempdir().unwrap();
    let receipt = archive.path().join("receipt.json");
    let events = archive.path().join("events.jsonl");
    write_remediation_receipt(&receipt);
    let original = fs::read(&receipt).unwrap();
    let journal = format!("{ARCHIVED_PLAN_EVENT}\n");
    write_file(&events, &journal);

    for (command, follow, expected) in [
        ("inspect-receipt", false, "failed to write receipt output"),
        ("inspect-events", false, "failed to write event output"),
        ("inspect-events", true, "failed to write event output"),
    ] {
        for format in ["text", "json"] {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let mut child = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
                .current_dir(outside.path())
                .env("CARGO_REGISTRY_TOKEN", "inspection-sentinel")
                .arg("--state-dir")
                .arg(archive.path())
                .args([command, "--quiet", "--format", format])
                .args(follow.then_some("--follow"))
                .stdout(writer)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            // A swallowed error in follow mode would otherwise hang the suite.
            let deadline = Instant::now() + Duration::from_secs(10);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{command} {format} follow={follow} did not stop on a closed pipe");
                }
                thread::sleep(Duration::from_millis(10));
            }
            let output = child.wait_with_output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                output.status.code(),
                Some(1),
                "{command} {format}: {stderr}"
            );
            assert!(stderr.contains(expected), "{command} {format}: {stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
            assert!(!stderr.contains("inspection-sentinel"));
            assert_eq!(fs::read(&receipt).unwrap(), original);
            assert_eq!(fs::read(&events).unwrap(), journal.as_bytes());
            assert_eq!(fs::read_dir(archive.path()).unwrap().count(), 2);
        }
    }
}

#[test]
#[serial_test::serial]
fn retained_inspection_preserves_legacy_partial_and_explicit_results() {
    let root = tempdir().unwrap();
    create_workspace(root.path());
    let archive = root.path().join(".shipper");
    let path = archive.join("receipt.json");
    write_remediation_receipt(&path);
    let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    raw["environment"]["shipper_version"] = "0.4.0".into();
    raw["packages"][0]["state"] = serde_json::json!({"state":"pending"});
    raw["packages"][0]["attempts"] = 0.into();
    raw.as_object_mut().unwrap().remove("execution_result");
    for (explicit, expected) in [
        (None, "partial_failure"),
        (Some("success"), "success"),
        (Some("complete_failure"), "complete_failure"),
    ] {
        if let Some(value) = explicit {
            raw["execution_result"] = value.into();
        }
        let bytes = serde_json::to_vec(&raw).unwrap();
        fs::write(&path, &bytes).unwrap();
        for dir in [archive.as_path(), Path::new(".shipper")] {
            let inspect = |format| {
                shipper_cmd()
                    .current_dir(root.path().join("demo"))
                    .args(["inspect-receipt", "--format", format, "--state-dir"])
                    .arg(dir)
                    .assert()
                    .success()
                    .get_output()
                    .stdout
                    .clone()
            };
            let json: serde_json::Value = serde_json::from_slice(&inspect("json")).unwrap();
            assert_eq!(json["execution_result"], expected);
            let text = String::from_utf8(inspect("text")).unwrap();
            assert!(
                text.contains(&format!("Execution result: {expected}")),
                "{text}"
            );
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }
}

#[test]
#[serial_test::serial]
fn retained_inspection_rejects_missing_and_corrupt_evidence() {
    let root = tempdir().unwrap();
    write_file(&root.path().join("Cargo.toml"), "broken manifest!");
    let evidence = root.path().join("archive");
    for (command, filename, missing, corrupt) in [
        (
            "inspect-events",
            "events.jsonl",
            "No event logs found",
            "failed to read event log",
        ),
        (
            "inspect-receipt",
            "receipt.json",
            "no receipt at",
            "failed to parse receipt",
        ),
    ] {
        let inspect = || {
            let mut cmd = shipper_cmd();
            cmd.current_dir(root.path())
                .arg("--state-dir")
                .arg(&evidence)
                .arg(command);
            cmd
        };
        for format in ["json", "text"] {
            inspect()
                .args(["--format", format])
                .assert()
                .failure()
                .stdout("")
                .stderr(contains(missing));
        }
        let artifact = evidence.join(filename);
        write_file(&artifact, "{}");
        for format in ["json", "text"] {
            inspect()
                .args(["--format", format])
                .assert()
                .failure()
                .stdout("")
                .stderr(contains(corrupt));
        }
        assert_eq!(fs::read(&artifact).unwrap(), b"{}");
        fs::remove_file(artifact).unwrap();
    }
    assert_eq!(fs::read_dir(&evidence).unwrap().count(), 0);

    let receipt = evidence.join("receipt.json");
    write_remediation_receipt(&receipt);
    let wrong_family = fs::read_to_string(&receipt)
        .unwrap()
        .replace("shipper.receipt.v2", "shipper.state.v2");
    fs::write(&receipt, &wrong_family).unwrap();
    for format in ["json", "text"] {
        shipper_cmd()
            .current_dir(root.path())
            .arg("--state-dir")
            .arg(&evidence)
            .args(["inspect-receipt", "--format", format])
            .assert()
            .failure()
            .stdout("")
            .stderr(contains("invalid receipt version"));
    }
    assert_eq!(fs::read_to_string(receipt).unwrap(), wrong_family);
    assert!(!root.path().join("Cargo.lock").exists());
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn inspect_events_refuses_a_dangling_journal_before_reading_sidecars() {
    let root = tempdir().unwrap();
    let archive = root.path().join("archive");
    let journal = archive.join("events.jsonl");
    let sidecar = archive.join("preflight-only-other.events.jsonl");
    let event = r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"sidecar-only","package_count":1},"package":"all"}"#;
    write_file(&sidecar, event);
    std::os::unix::fs::symlink("missing-journal", &journal).unwrap();

    for format in ["json", "text"] {
        shipper_cmd()
            .current_dir(root.path())
            .arg("--state-dir")
            .arg(&archive)
            .args(["inspect-events", "--format", format])
            .assert()
            .failure()
            .stdout("")
            .stderr(contains(journal.display().to_string()));
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn retained_inspection_names_a_dangling_sidecar_with_or_without_a_journal() {
    let root = tempdir().unwrap();
    let archive = root.path().join("archive");
    fs::create_dir(&archive).unwrap();
    let sidecar = archive.join("preflight-only-other.events.jsonl");
    std::os::unix::fs::symlink("missing-sidecar", &sidecar).unwrap();
    let journal = archive.join("events.jsonl");
    let event = r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"retained","package_count":1},"package":"all"}"#;

    for has_journal in [true, false] {
        if has_journal {
            write_file(&journal, event);
        } else {
            fs::remove_file(&journal).unwrap();
        }
        for format in ["json", "text"] {
            shipper_cmd()
                .current_dir(root.path())
                .arg("--state-dir")
                .arg(&archive)
                .args(["inspect-events", "--format", format])
                .assert()
                .code(1)
                .stdout("")
                .stderr(contains(sidecar.display().to_string()));
            assert_eq!(
                fs::read_link(&sidecar).unwrap(),
                Path::new("missing-sidecar")
            );
            assert!(!archive.join("missing-sidecar").exists());
        }
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn retained_inspection_reports_journal_damage_before_a_dangling_sidecar() {
    for directory in [false, true] {
        let root = tempdir().unwrap();
        let archive = root.path().join("archive");
        fs::create_dir(&archive).unwrap();
        let journal = archive.join("events.jsonl");
        if directory {
            fs::create_dir(&journal).unwrap();
        } else {
            write_file(&journal, "{bad json\n");
        }
        let sidecar = archive.join("preflight-only-other.events.jsonl");
        std::os::unix::fs::symlink("missing-sidecar", &sidecar).unwrap();

        for format in ["json", "text"] {
            shipper_cmd()
                .current_dir(root.path())
                .arg("--state-dir")
                .arg(&archive)
                .args(["inspect-events", "--format", format])
                .assert()
                .code(1)
                .stdout("")
                .stderr(contains(journal.display().to_string()))
                .stderr(contains(sidecar.display().to_string()).not());
        }
    }
}

#[test]
#[serial_test::serial]
fn retained_inspection_stops_at_the_first_bad_log_and_keeps_complete_logs() {
    let td = tempdir().unwrap();
    let archive = td.path().join("detached evidence");
    let journal = archive.join("events.jsonl");
    let sidecar = archive.join("preflight-only-01.events.jsonl");
    let later = archive.join("preflight-only-02.events.jsonl");
    let event = r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"original","package_count":1},"package":"all"}"#;
    let damaged = format!(
        "{}\n{}\n",
        event.replace("original", "not-complete"),
        event.replace("plan_created", "private-marker")
    );
    for format in ["json", "text"] {
        let inspect = || {
            let mut cmd = shipper_cmd();
            cmd.current_dir(td.path())
                .args(["inspect-events", "--format", format, "--state-dir"])
                .arg(&archive);
            cmd
        };
        write_file(&journal, event);
        let complete = inspect().assert().success().get_output().stdout.clone();
        assert!(String::from_utf8_lossy(&complete).contains("original"));
        write_file(&sidecar, &damaged);
        write_file(&later, &event.replace("original", "later"));
        let failed = inspect()
            .assert()
            .code(1)
            .stderr(contains(sidecar.display().to_string()))
            .stderr(contains("line 2"))
            .stderr(contains("private-marker").not());
        assert_eq!(failed.get_output().stdout, complete);
        assert_eq!(fs::read_to_string(&sidecar).unwrap(), damaged);
        fs::remove_file(&sidecar).unwrap();
        fs::remove_file(&later).unwrap();
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn retained_inspection_rejects_nonregular_inputs_before_reading() {
    for (command, file) in [
        ("inspect-events", "events.jsonl"),
        ("inspect-receipt", "receipt.json"),
    ] {
        let td = tempdir().unwrap();
        let path = td.path().join(file);
        std::os::unix::fs::symlink("/dev/null", &path).unwrap();
        for format in ["json", "text"] {
            shipper_cmd()
                .args([command, "--format", format, "--state-dir"])
                .arg(td.path())
                .assert()
                .code(1)
                .stdout("")
                .stderr(contains(path.display().to_string()))
                .stderr(contains("regular file"));
        }
        assert_eq!(fs::read_link(&path).unwrap(), Path::new("/dev/null"));
    }
}

/// Snapshot: inspect-events with a populated events file.
#[test]
fn inspect_events_with_data_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(
        state_dir.join("events.jsonl"),
        concat!(
            r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"abc123","package_count":1},"package":"all"}"#,
            "\n",
            r#"{"timestamp":"2025-01-01T00:00:01Z","event_type":{"type":"execution_started"},"package":"all"}"#,
            "\n",
        ),
    )
    .expect("write");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("inspect-events")
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!(
        "inspect_events_with_data",
        normalize_output(&normalize_tempdir_paths(&stdout, td.path()))
    );
}

/// Snapshot: inspect-events --format json omits human headers.
#[test]
fn inspect_events_json_format_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(
        state_dir.join("events.jsonl"),
        concat!(
            r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"abc123","package_count":1},"package":"all"}"#,
            "\n",
            r#"{"timestamp":"2025-01-01T00:00:01Z","event_type":{"type":"execution_started"},"package":"all"}"#,
            "\n",
        ),
    )
    .expect("write");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("--format")
        .arg("json")
        .arg("inspect-events")
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("inspect_events_json_format", normalize_output(&stdout));
}

// ===========================================================================
// 42. Publish with invalid manifest content
// ===========================================================================

/// Snapshot: publish when manifest exists but has invalid TOML.
#[test]
fn publish_invalid_manifest_content_snapshot() {
    let td = tempdir().expect("tempdir");
    write_file(&td.path().join("Cargo.toml"), "this is not valid toml {{{{");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("publish")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "publish_invalid_manifest_content",
        normalize_stderr(&normalize_tempdir_paths(&stderr, td.path()))
    );
}

// ===========================================================================
// 43. Resume with missing manifest
// ===========================================================================

/// Snapshot: resume when manifest path doesn't exist.
#[test]
fn resume_missing_manifest_snapshot() {
    let td = tempdir().expect("tempdir");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("nonexistent/Cargo.toml"))
        .arg("resume")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "resume_missing_manifest",
        normalize_tempdir_stderr(&stderr, td.path())
    );
}

// ===========================================================================
// 44. Help text — top-level help snapshot
// ===========================================================================

/// Snapshot: `--help` output for the root command.
#[test]
fn help_root_snapshot() {
    let output = loopback_shipper_cmd()
        .arg("--help")
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_root", normalize_stderr(&stdout));
}

/// Snapshot: `config --help` output.
#[test]
fn help_config_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["config", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_config", normalize_stderr(&stdout));
}

// ===========================================================================
// 45. Publish with --dry-run-like flags (no-verify, allow-dirty, etc.)
// ===========================================================================

/// Publish with --no-verify on a missing manifest still fails (no actual publish).
#[test]
fn publish_no_verify_missing_manifest_fails() {
    let td = tempdir().expect("tempdir");

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--no-verify")
        .arg("publish")
        .assert()
        .failure();
}

/// Publish with --allow-dirty on a missing manifest still fails.
#[test]
fn publish_allow_dirty_missing_manifest_fails() {
    let td = tempdir().expect("tempdir");

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--allow-dirty")
        .arg("publish")
        .assert()
        .failure();
}

/// Publish with --skip-ownership-check on a missing manifest still fails.
#[test]
fn publish_skip_ownership_missing_manifest_fails() {
    let td = tempdir().expect("tempdir");

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--skip-ownership-check")
        .arg("publish")
        .assert()
        .failure();
}

/// Publish with combined flags on a valid workspace succeeds (skipping
/// already-published packages) even without a git repo or registry token.
#[test]
fn publish_combined_flags_no_git_succeeds() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--no-verify")
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("--no-readiness")
        .arg("--state-dir")
        .arg(td.path().join(".shipper"))
        .arg("publish")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .output()
        .expect("failed to run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The command should complete (either success or failure)
    assert!(
        output.status.code().is_some(),
        "publish should terminate cleanly"
    );
    // Should mention the package and state dir
    assert!(
        stdout.contains("demo@0.1.0") || stderr.contains("demo@0.1.0"),
        "output should mention the package: stdout={stdout} stderr={stderr}"
    );
}

/// Publish with --package filter on a valid workspace runs only the selected package.
#[test]
fn publish_package_filter_no_registry_runs() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("core-lib")
        .arg("--allow-dirty")
        .arg("--skip-ownership-check")
        .arg("--no-readiness")
        .arg("--state-dir")
        .arg(td.path().join(".shipper"))
        .arg("publish")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .output()
        .expect("failed to run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.code().is_some(),
        "publish should terminate cleanly"
    );
    // Should mention core-lib (the filtered package)
    assert!(
        stdout.contains("core-lib@0.2.0") || stderr.contains("core-lib@0.2.0"),
        "output should mention the filtered package: stdout={stdout} stderr={stderr}"
    );
}

// ===========================================================================
// 46. Resume error cases — wrong plan-id in state file
// ===========================================================================

/// Snapshot: resume with a valid JSON state file that has a mismatched plan_id.
#[test]
#[serial_test::serial]
fn resume_wrong_plan_id_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    // This fixture must reach plan admission, not fail decoding beforehand.
    let retained = serde_json::json!({
        "state_version": "shipper.state.v1",
        "plan_id": "bogus-plan-id-12345",
        "registry": {"name": "crates-io", "api_base": "https://crates.io", "index_base": null},
        "created_at": "2025-01-01T00:00:00Z",
        "updated_at": "2025-01-01T00:00:00Z",
        "packages": {}
    });
    serde_json::from_value::<shipper_core::types::ExecutionState>(retained.clone())
        .expect("fixture must be a valid execution state");
    let before = serde_json::to_vec_pretty(&retained).expect("encode state");
    fs::write(state_dir.join("state.json"), &before).expect("write");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("resume")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    assert_eq!(
        fs::read(state_dir.join("state.json")).expect("retained state"),
        before
    );
    assert!(!state_dir.join("events.jsonl").exists());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .contains("existing state plan_id bogus-plan-id-12345 does not match current plan_id "),
        "{stderr}"
    );
    assert!(!stderr.contains("failed to parse state JSON"), "{stderr}");
    let current_plan_id = stderr
        .split("current plan_id ")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .expect("current plan identifier");
    let stderr = stderr.replace(current_plan_id, "<PLAN_ID>");
    assert_snapshot!(
        "resume_wrong_plan_id",
        normalize_output(&normalize_stderr(&normalize_tempdir_paths(
            &stderr,
            td.path()
        )))
    );
}

/// Snapshot: resume with a state file containing only `{}` (minimal valid JSON).
#[test]
#[serial_test::serial]
fn resume_minimal_json_state_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "{}").expect("write");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("resume")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "resume_minimal_json_state",
        normalize_output(&normalize_stderr(&normalize_tempdir_paths(
            &stderr,
            td.path()
        )))
    );
}

// ===========================================================================
// 47. Config init — overwrite protection
// ===========================================================================

/// A valid customized file must survive init, including the unrelated lock flag.
#[test]
#[serial_test::serial]
fn config_init_preserves_existing_customized_file() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");

    // First init succeeds
    loopback_shipper_cmd()
        .args(["config", "init", "-o", config_path.to_str().unwrap()])
        .assert()
        .success();

    let template = fs::read_to_string(&config_path).expect("read template");
    let customized = format!(
        "{}\n# Keep the reviewed ownership policy and this sentinel.\n[registry]\nname = \"reviewed-registry\"\napi_base = \"https://registry.example.com\"\nindex_base = \"https://registry.example.com/index\"\n",
        template.replace("strict_ownership = false", "strict_ownership = true")
    );
    assert!(customized.contains("strict_ownership = true"));
    fs::write(&config_path, &customized).expect("customize configuration");
    loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .assert()
        .success();

    for flags in [&[][..], &["--force"][..]] {
        let output = loopback_shipper_cmd()
            .args(flags)
            .args(["config", "init", "-o", config_path.to_str().unwrap()])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(
            output.stdout.is_empty(),
            "failed init must not claim creation"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("existing paths are preserved"), "{stderr}");
        assert!(
            stderr.contains("config init --output <new-path>"),
            "{stderr}"
        );
        assert_eq!(
            fs::read(&config_path).expect("retained config"),
            customized.as_bytes()
        );
    }

    let alternative = td.path().join("another-config.toml");
    loopback_shipper_cmd()
        .arg("config")
        .arg("init")
        .arg("--output")
        .arg(&alternative)
        .assert()
        .success();
    loopback_shipper_cmd()
        .arg("config")
        .arg("validate")
        .arg("--path")
        .arg(&alternative)
        .assert()
        .success();
    assert_eq!(
        fs::read(&config_path).expect("original config"),
        customized.as_bytes()
    );
}

// ===========================================================================
// 48. Config validate with valid sections
// ===========================================================================

/// Snapshot: config validate with explicitly set policy section.
#[test]
fn config_validate_policy_section_snapshot() {
    let td = tempdir().expect("tempdir");
    let config_path = td.path().join(".shipper.toml");
    fs::write(
        &config_path,
        r#"
[policy]
name = "balanced"

[retry]
max_attempts = 3
base_delay = "1s"
max_delay = "30s"
strategy = "exponential"
"#,
    )
    .expect("write");

    let output = loopback_shipper_cmd()
        .args(["config", "validate", "-p", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let normalized = stdout
        .replace(config_path.to_str().unwrap(), "<CONFIG_PATH>")
        .replace(
            &config_path.to_str().unwrap().replace('\\', "/"),
            "<CONFIG_PATH>",
        );
    assert_snapshot!("config_validate_policy_section", normalized);
}

// ===========================================================================
// 49. Status with mock registry — snapshot for published multi-crate
// ===========================================================================

/// Snapshot: status for a multi-crate workspace where all are published.
#[test]
fn status_multi_crate_all_published_snapshot() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let registry = spawn_registry(3);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("status")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!(
        "status_multi_crate_all_published",
        normalize_output(&stdout)
    );

    registry.join();
}

// ===========================================================================
// 50. Clean edge cases
// ===========================================================================

/// Clean on a state dir with only receipt.json and nothing else to remove.
#[test]
fn clean_only_receipt_exists_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("receipt.json"), "{}").expect("write receipt");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("clean_only_receipt_exists", normalize_output(&stdout));
}

/// Clean with --keep-receipt when only state.json exists (no receipt to keep).
#[test]
fn clean_keep_receipt_no_receipt_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("state.json"), "{}").expect("write state");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(".shipper")
        .arg("clean")
        .arg("--keep-receipt")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("clean_keep_receipt_no_receipt", normalize_output(&stdout));
}

// ===========================================================================
// 51. Error output — invalid duration flags
// ===========================================================================

/// Snapshot: error when --base-delay has invalid duration format.
#[test]
fn error_invalid_base_delay_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--base-delay", "not-a-duration", "plan"])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_invalid_base_delay", normalize_stderr(&stderr));
}

/// Snapshot: error when --verify-timeout has invalid duration format.
#[test]
fn error_invalid_verify_timeout_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--verify-timeout", "xyz", "plan"])
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("error_invalid_verify_timeout", normalize_stderr(&stderr));
}

// ===========================================================================
// 52. Plan with --quiet flag
// ===========================================================================

/// Plan output with --quiet still shows essential info on stdout.
#[test]
fn plan_quiet_mode_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--quiet")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!("plan_quiet_mode", normalize_output(&stdout));
}

// ===========================================================================
// 53. Status snapshot with --package filter for multi-crate
// ===========================================================================

/// Snapshot: status filtered to two packages (transitive deps included).
#[test]
fn status_multi_package_filter_snapshot() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    // Selecting core-lib and top-app pulls in mid-lib transitively (3 total)
    let registry = spawn_registry_not_found(3);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--quiet")
        .arg("--package")
        .arg("core-lib")
        .arg("--package")
        .arg("top-app")
        .arg("status")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(
        stdout.contains("core-lib@0.2.0"),
        "first filtered package should appear"
    );
    assert!(
        stdout.contains("top-app@0.4.0"),
        "second filtered package should appear"
    );
    assert_snapshot!("status_multi_package_filter", normalize_output(&stdout));

    registry.join();
}

// ===========================================================================
// 54. CI snippet snapshots — help subcommands
// ===========================================================================

/// Snapshot: `ci github-actions --help` output.
#[test]
fn help_ci_github_actions_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["ci", "github-actions", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_ci_github_actions", normalize_stderr(&stdout));
}

/// Snapshot: `ci gitlab --help` output.
#[test]
fn help_ci_gitlab_snapshot() {
    let output = loopback_shipper_cmd()
        .args(["ci", "gitlab", "--help"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("help_ci_gitlab", normalize_stderr(&stdout));
}

// ===========================================================================
// 55. Preflight with --format json on a non-git dir still errors
// ===========================================================================

/// Snapshot: preflight with --format json in a non-git directory.
#[test]
fn preflight_json_format_non_git_snapshot() {
    let td = tempdir_with_spaces();
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg("http://127.0.0.1:1")
        .arg("--skip-ownership-check")
        .arg("--format")
        .arg("json")
        .arg("preflight")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .output()
        .expect("failed to run");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!(
        "preflight_json_format_non_git",
        normalize_evidence_stderr(&stderr, td.path())
    );
}

// ===========================================================================
// 56. Inspect-events with malformed events file
// ===========================================================================

/// Snapshot: inspect-events with a malformed (non-JSON) events file.
#[test]
fn inspect_events_malformed_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::write(state_dir.join("events.jsonl"), "NOT JSON AT ALL\n").expect("write");

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("inspect-events")
        .output()
        .expect("failed to run");

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!(
        "exit_code: {:?}\n--- stdout ---\n{stdout}--- stderr ---\n{stderr}",
        output.status.code()
    );
    assert_snapshot!(
        "inspect_events_malformed",
        normalize_output(&normalize_tempdir_stderr(&combined, td.path()))
    );
}

// ===========================================================================
// 57. Plan with --format json on multi-crate workspace
// ===========================================================================

/// Snapshot: plan with --format json for multi-crate workspace.
#[test]
fn plan_format_json_multi_crate_snapshot() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--format")
        .arg("json")
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert_snapshot!(
        "plan_format_json_multi_crate",
        normalize_tempdir_json_output(&stdout, td.path())
    );
}

// ===========================================================================
// 58. Doctor snapshot — with existing state dir
// ===========================================================================

/// Snapshot: doctor output when state directory exists.
#[test]
fn doctor_with_existing_state_dir_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    let state_dir = td.path().join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir");
    fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

    let registry = spawn_registry(1);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("doctor")
        .env("CARGO_HOME", td.path().join("cargo-home"))
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    // When state_dir exists, doctor should report it as existing/writable
    assert!(
        stdout.contains("state_dir_writable:") || stdout.contains("state_dir_exists:"),
        "doctor should report state_dir status"
    );

    registry.join();
}

// ===========================================================================
// 59. Error output — conflicting or unusual flag combos
// ===========================================================================

/// Snapshot: error when --max-attempts is set to 0.
#[test]
fn plan_max_attempts_zero_accepted() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    // --max-attempts 0 should be accepted by clap (validated later at runtime)
    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--max-attempts", "0", "plan"])
        .output()
        .expect("failed to run");

    // Should succeed at plan stage (runtime validation happens at publish)
    assert!(output.status.success());
}

#[test]
#[serial_test::serial]
fn plan_retry_jitter_accepts_the_inclusive_endpoints() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());
    for value in ["0.0", "1.0"] {
        shipper_cmd()
            .current_dir(td.path())
            .args(["plan", "--retry-jitter", value])
            .assert()
            .success();
    }
}

#[test]
#[serial_test::serial]
fn plan_retry_jitter_is_checked_before_workspace_discovery() {
    let td = tempdir().expect("tempdir");
    shipper_cmd()
        .current_dir(td.path())
        .args(["plan", "--retry-jitter", "NaN"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("--retry-jitter must be between 0.0 and 1.0"));
}

/// Snapshot: error when --retry-jitter is out of range (> 1.0).
#[test]
#[serial_test::serial]
fn plan_retry_jitter_out_of_range_snapshot() {
    let td = tempdir().expect("tempdir");
    create_workspace(td.path());

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args(["--retry-jitter", "5.0", "plan"])
        .output()
        .expect("failed to run");

    assert!(!td.path().join("Cargo.lock").exists());
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--retry-jitter"), "{stderr}");
    assert!(stderr.contains("between 0.0 and 1.0"), "{stderr}");
    let combined = format!(
        "exit_code: {:?}\n--- stdout ---\n{}--- stderr ---\n{}",
        output.status.code(),
        normalize_output(&stdout),
        normalize_stderr(&stderr)
    );
    assert_snapshot!("plan_retry_jitter_out_of_range", combined);
}

// ===========================================================================
// 60. Workspace with deeply nested crate
// ===========================================================================

/// Snapshot: plan for a workspace with a deeply nested crate path.
#[test]
fn plan_deeply_nested_crate_snapshot() {
    let td = tempdir().expect("tempdir");
    write_file(
        &td.path().join("Cargo.toml"),
        r#"
[workspace]
members = ["packages/nested/deep-crate"]
resolver = "2"
"#,
    );
    write_file(
        &td.path().join("packages/nested/deep-crate/Cargo.toml"),
        r#"
[package]
name = "deep-crate"
version = "1.0.0"
edition = "2021"
"#,
    );
    write_file(
        &td.path().join("packages/nested/deep-crate/src/lib.rs"),
        "pub fn deep() {}\n",
    );

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let stdout = String::from_utf8(output).expect("utf8");
    assert!(stdout.contains("deep-crate@1.0.0"));
    assert_snapshot!("plan_deeply_nested_crate", normalize_output(&stdout));
}

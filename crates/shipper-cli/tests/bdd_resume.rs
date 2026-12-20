//! BDD (Behavior-Driven Development) tests for the shipper resume workflow.
//!
//! These tests correspond to the scenarios in `features/resume_workflow.feature`
//! and verify that `shipper resume` behaves correctly when:
//!
//! 1. Resuming from an interrupted publish continues where it left off
//! 2. Resuming with no state file fails with a clear error
//! 3. Resuming with a fully completed state reports success
//! 4. Resuming with a plan_id mismatch rejects and shows an error
//! 5. Resuming from a specific package via `--resume-from`
//! 6. The state file is updated atomically after each package

#[path = "support/cargo_proxy.rs"]
mod cargo_proxy;

use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use assert_cmd::Command;
use predicates::str::contains;
use serial_test::serial;
use tempfile::tempdir;
use tiny_http::{Header, Response, Server, StatusCode};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, content).expect("write");
}

fn create_single_crate_workspace(root: &Path) {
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

fn create_two_crate_workspace(root: &Path) {
    write_file(
        &root.join("Cargo.toml"),
        r#"
[workspace]
members = ["core", "app"]
resolver = "2"
"#,
    );

    write_file(
        &root.join("core/Cargo.toml"),
        r#"
[package]
name = "core"
version = "0.1.0"
edition = "2021"
"#,
    );
    write_file(&root.join("core/src/lib.rs"), "pub fn core() {}\n");

    write_file(
        &root.join("app/Cargo.toml"),
        r#"
[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
core = { path = "../core" }
"#,
    );
    write_file(&root.join("app/src/lib.rs"), "pub fn app() {}\n");
}

fn shipper_cmd() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
}

fn loopback_shipper_cmd() -> Command {
    let mut command = shipper_cmd();
    command.arg("--allow-loopback");
    command
}

fn create_fake_cargo_proxy(bin_dir: &Path) {
    #[cfg(windows)]
    {
        fs::write(
            bin_dir.join("cargo.cmd"),
            "@echo off\r\nif \"%1\"==\"publish\" (\r\n  if not \"%SHIPPER_FAKE_PUBLISH_STDOUT%\"==\"\" echo \"%SHIPPER_FAKE_PUBLISH_STDOUT%\"\r\n  if not \"%SHIPPER_FAKE_PUBLISH_STDERR%\"==\"\" echo \"%SHIPPER_FAKE_PUBLISH_STDERR%\" 1>&2\r\n  if \"%SHIPPER_FAKE_PUBLISH_EXIT%\"==\"\" (exit /b 0) else (exit /b %SHIPPER_FAKE_PUBLISH_EXIT%)\r\n)\r\n\"%REAL_CARGO%\" %*\r\nexit /b %ERRORLEVEL%\r\n",
        )
        .expect("write fake cargo");
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = bin_dir.join("cargo");
        fs::write(
            &path,
            "#!/usr/bin/env sh\nif [ \"$1\" = \"publish\" ]; then\n  if [ -n \"$SHIPPER_FAKE_PUBLISH_STDOUT\" ]; then echo \"$SHIPPER_FAKE_PUBLISH_STDOUT\"; fi\n  if [ -n \"$SHIPPER_FAKE_PUBLISH_STDERR\" ]; then echo \"$SHIPPER_FAKE_PUBLISH_STDERR\" >&2; fi\n  exit \"${SHIPPER_FAKE_PUBLISH_EXIT:-0}\"\nfi\n\"$REAL_CARGO\" \"$@\"\n",
        )
        .expect("write fake cargo");
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
    }
}

#[cfg(windows)]
#[test]
fn fake_cargo_proxy_treats_shell_metacharacters_as_output() {
    let td = tempdir().expect("tempdir");
    create_fake_cargo_proxy(td.path());
    let proxy = td.path().join("cargo.cmd");
    let output = std::process::Command::new("cmd")
        .args(["/D", "/C", "call"])
        .arg(&proxy)
        .arg("publish")
        .env(
            "SHIPPER_FAKE_PUBLISH_STDOUT",
            "permission denied & echo injected",
        )
        .output()
        .expect("run fake cargo proxy");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "shell metacharacters must not split output"
    );
    assert!(stdout.contains("permission denied & echo injected"));
}

fn path_sep() -> &'static str {
    if cfg!(windows) { ";" } else { ":" }
}

fn fake_cargo_bin_path(bin_dir: &Path) -> String {
    #[cfg(windows)]
    {
        bin_dir.join("cargo.cmd").display().to_string()
    }
    #[cfg(not(windows))]
    {
        bin_dir.join("cargo").display().to_string()
    }
}

fn setup_fake_cargo(td: &Path) -> (String, String, String) {
    let bin_dir = td.join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir");
    create_fake_cargo_proxy(&bin_dir);
    let old_path = std::env::var("PATH").unwrap_or_default();
    let mut new_path = bin_dir.display().to_string();
    if !old_path.is_empty() {
        new_path.push_str(path_sep());
        new_path.push_str(&old_path);
    }
    let real_cargo = cargo_proxy::upstream();
    let fake_cargo = fake_cargo_bin_path(&bin_dir);
    (new_path, real_cargo, fake_cargo)
}

struct TestRegistry {
    base_url: String,
    stop: Arc<AtomicBool>,
    request_count: Arc<AtomicUsize>,
    expected_requests: usize,
    handle: thread::JoinHandle<()>,
}

impl TestRegistry {
    fn join(self) {
        self.finish().expect("join server");
    }

    fn finish(self) -> Result<()> {
        self.stop.store(true, Ordering::Release);
        self.handle
            .join()
            .map_err(|_| anyhow::anyhow!("registry thread panicked"))?;
        let observed = self.request_count.load(Ordering::Acquire);
        ensure!(
            observed == self.expected_requests,
            "registry request count mismatch: expected {}, got {observed}",
            self.expected_requests
        );
        Ok(())
    }
}

fn spawn_registry(statuses: Vec<u16>, expected_requests: usize) -> TestRegistry {
    let server = Server::http("127.0.0.1:0").expect("server");
    let base_url = format!("http://{}", server.server_addr());
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let request_count = Arc::new(AtomicUsize::new(0));
    let thread_request_count = Arc::clone(&request_count);
    let handle = thread::spawn(move || {
        let mut idx = 0usize;
        loop {
            let req = match server.recv_timeout(Duration::from_secs(1)) {
                Ok(Some(r)) => r,
                Ok(None) => {
                    if thread_stop.load(Ordering::Acquire) {
                        break;
                    }
                    continue;
                }
                Err(_) => {
                    if thread_stop.load(Ordering::Acquire) {
                        break;
                    }
                    continue;
                }
            };
            thread_request_count.fetch_add(1, Ordering::AcqRel);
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
            idx += 1;
            if idx > 1000 && thread_stop.load(Ordering::Acquire) {
                break;
            }
        }
    });
    let _ = expected_requests;
    TestRegistry {
        base_url,
        stop,
        request_count,
        expected_requests,
        handle,
    }
}

fn write_state_json(state_dir: &Path, json: &str) {
    fs::create_dir_all(state_dir).expect("mkdir state dir");
    fs::write(state_dir.join("state.json"), json).expect("write state.json");
}

/// Common shipper arguments that disable delays and set fast timeouts.
fn fast_resume_args(cmd: &mut Command, manifest: &Path, api_base: &str, state_dir: &Path) {
    cmd.arg("--manifest-path")
        .arg(manifest)
        .arg("--api-base")
        .arg(api_base)
        .arg("--allow-dirty")
        .arg("--verify-timeout")
        .arg("0ms")
        .arg("--verify-poll")
        .arg("0ms")
        .arg("--no-readiness")
        .arg("--max-attempts")
        .arg("2")
        .arg("--base-delay")
        .arg("0ms")
        .arg("--state-dir")
        .arg(state_dir);
}

fn assert_sentinel_absent_from_output_and_artifacts(
    output: &std::process::Output,
    state_dir: &Path,
    sentinel: &str,
) {
    for (surface, bytes) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
        let rendered = String::from_utf8_lossy(bytes);
        assert!(
            !rendered.contains(sentinel),
            "secret leaked in {surface}: {rendered}"
        );
    }

    let mut pending = vec![state_dir.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path).expect("read resume artifact directory") {
            let entry = entry.expect("read resume artifact entry");
            let entry_path = entry.path();
            if entry_path.is_dir() {
                pending.push(entry_path);
            } else {
                let contents = fs::read(&entry_path).expect("read retained resume artifact");
                assert!(
                    !String::from_utf8_lossy(&contents).contains(sentinel),
                    "secret leaked in {}",
                    entry_path.display()
                );
            }
        }
    }
}

// ============================================================================
// Feature: Resume workflow
// ============================================================================

// ----------------------------------------------------------------------------
// Scenario 1: Resume continues from where publish was interrupted
// (feature line 8)
// ----------------------------------------------------------------------------
mod resume_continues_interrupted {
    use super::*;

    /// Given an existing state that marks "core@0.1.0" as Published and
    ///   "app@0.1.0" as Pending,
    /// And the registry returns published for core and not-found for app,
    /// And cargo publish succeeds for app,
    /// When I run "shipper resume",
    /// Then the exit code is 0 and the receipt shows app as Published.
    #[test]
    #[serial]
    fn given_interrupted_state_when_resume_then_continues_where_left_off() {
        let td = tempdir().expect("tempdir");
        create_two_crate_workspace(td.path());
        let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
        let state_dir = td.path().join(".shipper");

        // First run: publish so state.json is generated with the real plan_id.
        // Make cargo publish fail so we get a state with a failed package.
        // core version-check 200 (already published → skip), app version-check 404,
        // app cargo fails with 404/404 response pattern.
        // Resume confirms visibility with 3 registry requests before success.
        let registry = spawn_registry(vec![200, 404, 404, 404, 200, 200], 5);

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--base-delay")
            .arg("0ms")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("publish")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
            .env("SHIPPER_FAKE_PUBLISH_STDERR", "permission denied")
            .assert()
            .failure();

        // Verify state: core skipped/published, app failed
        let state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
        )
        .expect("parse state");
        let pkgs = state["packages"].as_object().expect("packages");
        let app_state = pkgs["app@0.1.0"]["state"]["state"]
            .as_str()
            .expect("app state");
        assert!(
            app_state == "failed",
            "app should be failed before resume, got: {app_state}"
        );

        // When: resume with cargo publish succeeding
        let mut cmd = loopback_shipper_cmd();
        fast_resume_args(
            &mut cmd,
            &td.path().join("Cargo.toml"),
            &registry.base_url,
            &state_dir,
        );
        cmd.arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .assert()
            .success();

        // Then: receipt shows app as published
        let receipt: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("receipt.json")).expect("read receipt"),
        )
        .expect("parse receipt");
        let packages = receipt["packages"].as_array().expect("packages array");
        let app_pkg = packages.iter().find(|p| p["name"].as_str() == Some("app"));
        assert!(app_pkg.is_some(), "receipt should contain app");
        assert_eq!(
            app_pkg.unwrap()["state"]["state"].as_str(),
            Some("published")
        );

        registry.join();
    }
}

// ----------------------------------------------------------------------------
// Scenario 2: Resume with no state file fails with clear error
// (feature line 50)
// ----------------------------------------------------------------------------
mod resume_no_state {
    use super::*;

    /// Given no state file exists,
    /// When I run "shipper resume",
    /// Then the exit code is non-zero and the error mentions missing state.
    #[test]
    fn given_no_state_file_when_resume_then_fails_with_clear_error() {
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let state_dir = td.path().join("custom-state");
        fs::create_dir_all(&state_dir).expect("mkdir state dir");

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("resume")
            .assert()
            .failure()
            .stderr(contains("nothing to resume"))
            .stderr(contains("shipper publish"));
    }

    /// Given an empty state directory,
    /// When I run "shipper resume",
    /// Then it reports no state found.
    #[test]
    fn given_empty_state_dir_when_resume_then_reports_no_state_found() {
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let state_dir = td.path().join("empty-state");
        fs::create_dir_all(&state_dir).expect("mkdir state dir");

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("resume")
            .assert()
            .failure()
            .stderr(contains("nothing to resume"))
            .stderr(contains("shipper publish"));
    }

    /// Given a corrupted state file,
    /// When I run "shipper resume",
    /// Then it reports a parse error.
    #[test]
    fn given_corrupted_state_file_when_resume_then_reports_parse_error() {
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let state_dir = td.path().join("corrupt-state");
        fs::create_dir_all(&state_dir).expect("mkdir state dir");
        fs::write(state_dir.join("state.json"), "NOT VALID JSON {{{").expect("write corrupt state");

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("resume")
            .assert()
            .failure()
            .stderr(contains("failed to parse state JSON"));
    }

    /// Given --state-dir points to a path that does not exist,
    /// When I run "shipper resume",
    /// Then it fails because no state can be found.
    #[test]
    fn given_nonexistent_state_dir_when_resume_then_fails_appropriately() {
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let state_dir = td.path().join("does-not-exist");

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("resume")
            .assert()
            .failure()
            .stderr(contains("nothing to resume"))
            .stderr(contains("shipper publish"));
    }
}

// ----------------------------------------------------------------------------
// Scenario 3: Resume with completed state reports success
// (feature line 56)
// ----------------------------------------------------------------------------
mod resume_completed_state {
    use super::*;

    /// Given an existing state file marks all packages as Published,
    /// When I run "shipper resume",
    /// Then the exit code is 0, cargo publish was not invoked,
    /// and the output reports packages as already complete.
    #[test]
    #[serial]
    fn given_all_published_state_when_resume_then_succeeds_without_publish() {
        const SECRET_SENTINEL: &str = "RESUME_OUTCOME_SECRET_SENTINEL";
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
        let state_dir = td.path().join(".shipper");

        // First publish successfully to create state with correct plan_id.
        // version-check 404, readiness 200 → 2 requests.
        // Resume: all Published → 0 requests but keep server alive.
        let registry = spawn_registry(vec![404, 200], 2);

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("publish")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .env("CARGO_REGISTRY_TOKEN", SECRET_SENTINEL)
            .assert()
            .success();

        // Verify state shows published
        let state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
        )
        .expect("parse state");
        assert_eq!(
            state["packages"]["demo@0.1.0"]["state"]["state"].as_str(),
            Some("published")
        );

        // When: resume with completed state
        let output = loopback_shipper_cmd()
            .timeout(Duration::from_secs(20))
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .env("CARGO_REGISTRY_TOKEN", SECRET_SENTINEL)
            .assert()
            .success()
            .get_output()
            .clone();

        // Then: engine reports "already complete" for published packages
        let stderr = String::from_utf8(output.stderr.clone()).expect("utf8");
        assert!(
            stderr.contains("already complete"),
            "should report already complete, got stderr: {stderr}"
        );
        let stdout = String::from_utf8(output.stdout.clone()).expect("utf8");
        assert!(stdout.contains("Result: success"), "stdout: {stdout}");
        assert!(stdout.contains("Safe to resume: yes"), "stdout: {stdout}");
        assert!(
            stdout.contains("Next: resume completed the publish run"),
            "stdout: {stdout}"
        );
        assert!(stdout.contains("Evidence:"), "stdout: {stdout}");

        let mut json_command = loopback_shipper_cmd();
        fast_resume_args(
            &mut json_command,
            &td.path().join("Cargo.toml"),
            &registry.base_url,
            &state_dir,
        );
        let json_output = json_command
            .timeout(Duration::from_secs(20))
            .arg("--format")
            .arg("json")
            .arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .env("CARGO_REGISTRY_TOKEN", SECRET_SENTINEL)
            .assert()
            .success()
            .get_output()
            .clone();
        let envelope: serde_json::Value = serde_json::from_slice(&json_output.stdout)
            .expect("completed resume stdout should be JSON");
        assert_eq!(envelope["schema_version"], "shipper.resume.v1");
        assert_eq!(envelope["execution_result"], "success");
        assert_eq!(envelope["outcome"]["status"], "success");
        assert_eq!(envelope["safe_to_resume"], true);
        assert_eq!(
            envelope["safe_to_resume"],
            envelope["outcome"]["safe_to_resume"]["value"]
        );
        assert_eq!(envelope["outcome"]["next_action"]["kind"], "none_complete");
        assert!(envelope["outcome"]["next_action"]["command"].is_null());

        let final_state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("state.json")).expect("read final state"),
        )
        .expect("parse final state");
        let receipt: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("receipt.json")).expect("read final receipt"),
        )
        .expect("parse final receipt");
        assert_eq!(final_state["plan_id"], receipt["plan_id"]);
        assert_eq!(receipt["execution_result"], "success");
        assert_eq!(
            final_state["packages"]["demo@0.1.0"]["state"]["state"],
            receipt["packages"][0]["state"]["state"]
        );
        let finished_results: Vec<String> = fs::read_to_string(state_dir.join("events.jsonl"))
            .expect("read final events")
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("parse event"))
            .filter(|event| event["event_type"]["type"] == "execution_finished")
            .filter_map(|event| {
                event["event_type"]["result"]
                    .as_str()
                    .map(ToOwned::to_owned)
            })
            .collect();
        assert_eq!(finished_results.last().map(String::as_str), Some("success"));

        assert_sentinel_absent_from_output_and_artifacts(&output, &state_dir, SECRET_SENTINEL);
        assert_sentinel_absent_from_output_and_artifacts(&json_output, &state_dir, SECRET_SENTINEL);

        registry.join();
    }
}

// ----------------------------------------------------------------------------
// Scenario 4: Resume with plan_id mismatch rejects and shows error
// (feature line 26)
// ----------------------------------------------------------------------------
mod resume_plan_id_mismatch {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use super::*;

    const SECRET_SENTINEL: &str = "RESUME_MISMATCH_SECRET_SENTINEL";

    fn create_recording_publish_cargo(root: &Path) -> Result<(PathBuf, PathBuf)> {
        let log = root.join("unexpected-publish-cargo-invocation.log");

        #[cfg(windows)]
        let executable = {
            let path = root.join("recording-cargo.cmd");
            fs::write(
                &path,
                "@echo off\r\n>>\"%SHIPPER_FAKE_INVOCATION_LOG%\" echo invoked\r\nexit /b 99\r\n",
            )
            .context("write Windows recording Cargo")?;
            path
        };

        #[cfg(not(windows))]
        let executable = {
            use std::os::unix::fs::PermissionsExt;

            let path = root.join("recording-cargo");
            fs::write(
                &path,
                "#!/usr/bin/env sh\nprintf 'invoked\\n' >> \"$SHIPPER_FAKE_INVOCATION_LOG\"\nexit 99\n",
            )
            .context("write recording Cargo")?;
            let mut permissions = fs::metadata(&path)
                .context("read recording Cargo metadata")?
                .permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&path, permissions).context("make recording Cargo executable")?;
            path
        };

        Ok((executable, log))
    }

    fn collect_files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
        let mut files = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory)
                .with_context(|| format!("read artifact directory {}", directory.display()))?
            {
                let entry = entry.context("read artifact entry")?;
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let relative = path
                        .strip_prefix(root)
                        .with_context(|| format!("relativize artifact {}", path.display()))?
                        .to_path_buf();
                    files.insert(
                        relative,
                        fs::read(&path)
                            .with_context(|| format!("read artifact {}", path.display()))?,
                    );
                }
            }
        }
        Ok(files)
    }

    fn run_mismatch(
        root: &Path,
        state_dir: &Path,
        api_base: &str,
        publish_cargo_bin: &Path,
        publish_cargo_log: &Path,
        format: Option<&str>,
    ) -> Result<std::process::Output> {
        let mut command = loopback_shipper_cmd();
        command
            .timeout(Duration::from_secs(20))
            .arg("--manifest-path")
            .arg(root.join("Cargo.toml"))
            .arg("--api-base")
            .arg(api_base)
            .arg("--allow-dirty")
            .arg("--state-dir")
            .arg(state_dir)
            .env("CARGO_REGISTRY_TOKEN", SECRET_SENTINEL)
            .env("SHIPPER_CARGO_BIN", publish_cargo_bin)
            .env("SHIPPER_FAKE_INVOCATION_LOG", publish_cargo_log);
        if let Some(format) = format {
            command.arg("--format").arg(format);
        }
        command
            .arg("resume")
            .output()
            .context("run bounded resume mismatch process")
    }

    fn assert_mismatch_output(output: &std::process::Output, surface: &str) -> Result<()> {
        ensure!(
            output.status.code() == Some(1),
            "{surface} mismatch exit was {:?}",
            output.status.code()
        );
        ensure!(output.stdout.is_empty(), "{surface} stdout must be empty");
        let stderr = String::from_utf8(output.stderr.clone())
            .with_context(|| format!("decode {surface} stderr"))?;
        ensure!(
            stderr.contains("does not match current plan_id"),
            "{surface} mismatch diagnostic"
        );
        ensure!(
            stderr.contains("preserve the evidence")
                && stderr.contains("restore the original")
                && stderr.contains("--force-resume risks duplicate uploads"),
            "{surface} must explain how to recover and why an override is risky: {stderr}"
        );
        for forbidden in [
            "delete state",
            "shipper clean",
            "use --force-resume",
            "shipper.resume.v1",
            "Result: success",
            "Safe to resume: yes",
            "\"outcome\"",
        ] {
            ensure!(
                !stderr.contains(forbidden),
                "{surface} fabricated completed/safe claim: {forbidden}"
            );
        }
        if surface == "human" {
            ensure!(stderr.contains("Result: failed") && stderr.contains("Safe to resume: no"));
            ensure!(stderr.contains("Next: preserve") && stderr.contains("Evidence: "));
        } else {
            let report: serde_json::Value = serde_json::from_str(&stderr)?;
            ensure!(report["schema_version"] == "shipper.resume.error.v1");
            ensure!(report["category"] == "state_conflict" && report["status"] == "failed");
            ensure!(report["safe_to_resume"]["value"] == false);
            ensure!(report["next_action"]["kind"] == "inspect_events");
            ensure!(report["next_action"].get("command").is_none());
            ensure!(report.get("receipt").is_none() && report.get("outcome").is_none());
        }
        ensure!(
            !stderr.contains(SECRET_SENTINEL),
            "{surface} leaked secret sentinel"
        );
        Ok(())
    }

    /// Given an existing state file with plan_id "abc123",
    /// And the current workspace generates a different plan_id,
    /// When I run "shipper resume",
    /// Then the exit code is non-zero and the error mentions plan_id.
    #[test]
    #[serial]
    fn given_mismatched_plan_id_when_resume_then_rejects_with_error() -> Result<()> {
        let td = tempdir().context("create mismatch workspace")?;
        create_single_crate_workspace(td.path());
        let state_dir = td.path().join(".shipper");
        let registry = spawn_registry(Vec::new(), 0);

        let mock_state = r#"{
            "state_version": "shipper.state.v1",
            "plan_id": "intentionally-wrong-plan-id-12345",
            "registry": {
                "name": "crates-io",
                "api_base": "https://crates.io",
                "index_base": "https://index.crates.io"
            },
            "created_at": "2024-01-01T00:00:00Z",
            "updated_at": "2024-01-01T00:00:00Z",
            "packages": {
                "demo@0.1.0": {
                    "name": "demo",
                    "version": "0.1.0",
                    "attempts": 1,
                    "state": { "state": "pending" },
                    "last_updated_at": "2024-01-01T00:00:00Z"
                }
            }
        }"#
        .replace("https://crates.io", &registry.base_url)
        .replace("https://index.crates.io", &registry.base_url);
        write_state_json(&state_dir, &mock_state);
        // Isolate plan-identity refusal with valid retained event evidence.
        // An unreadable event log is an independent admission refusal, and a
        // recognized cleanup hold must take precedence over plan identity.
        let retained_event = shipper_core::types::PublishEvent {
            timestamp: shipper_types::Timestamp::now(),
            event_type: shipper_core::types::EventType::PlanCreated {
                plan_id: "intentionally-wrong-plan-id-12345".into(),
                package_count: 1,
            },
            package: "all".into(),
        };
        fs::write(
            state_dir.join("events.jsonl"),
            format!("{}\n", serde_json::to_string(&retained_event)?),
        )
        .context("write pre-existing event evidence")?;
        let state_before = collect_files(&state_dir)?;
        let (publish_cargo_bin, publish_cargo_log) = create_recording_publish_cargo(td.path())?;

        let human = run_mismatch(
            td.path(),
            &state_dir,
            &registry.base_url,
            &publish_cargo_bin,
            &publish_cargo_log,
            None,
        )?;
        let json = run_mismatch(
            td.path(),
            &state_dir,
            &registry.base_url,
            &publish_cargo_bin,
            &publish_cargo_log,
            Some("json"),
        )?;

        assert_mismatch_output(&human, "human")?;
        assert_mismatch_output(&json, "JSON-requested")?;
        registry.finish()?;
        ensure!(
            !publish_cargo_log.exists(),
            "resume mismatch invoked publish Cargo"
        );
        ensure!(
            collect_files(&state_dir)? == state_before,
            "resume mismatch mutated state/events or created evidence"
        );
        for (path, contents) in collect_files(td.path())? {
            ensure!(
                !String::from_utf8_lossy(&contents).contains(SECRET_SENTINEL),
                "secret sentinel leaked in {}",
                path.display()
            );
        }
        Ok(())
    }

    /// Given an existing state file with a wrong plan_id,
    /// When I run "shipper resume" with "--force-resume",
    /// Then the plan_id mismatch is bypassed.
    #[test]
    #[serial]
    fn given_mismatched_plan_id_when_force_resume_then_bypasses_mismatch() {
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
        let state_dir = td.path().join(".shipper");

        // Initial publish fails during the pending package attempt.
        // force-resume: resume path touches registry twice while confirming publish completion.
        let registry = spawn_registry(vec![404, 404, 200, 200], 3);

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--base-delay")
            .arg("0ms")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("publish")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
            .env("SHIPPER_FAKE_PUBLISH_STDERR", "permission denied")
            .assert()
            .failure();

        // Tamper with plan_id in the state file
        let state_path = state_dir.join("state.json");
        let raw = fs::read_to_string(&state_path).expect("read state");
        let mut state: serde_json::Value = serde_json::from_str(&raw).expect("parse");
        state["plan_id"] = serde_json::Value::String("tampered-plan-id".to_string());
        fs::write(&state_path, serde_json::to_string_pretty(&state).unwrap()).expect("write");

        // When: force-resume bypasses mismatch
        let mut cmd = loopback_shipper_cmd();
        fast_resume_args(
            &mut cmd,
            &td.path().join("Cargo.toml"),
            &registry.base_url,
            &state_dir,
        );
        cmd.arg("--force-resume")
            .arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .assert()
            .success();

        registry.join();
    }
}

// ----------------------------------------------------------------------------
// Scenario 5: Resume from a specific package via --resume-from
// (feature line 41)
// ----------------------------------------------------------------------------
mod resume_from_specific_package {
    use super::*;

    /// Given an existing state that marks "core@0.1.0" as Failed and
    ///   "app@0.1.0" as Pending,
    /// When I run "shipper resume" with "--resume-from core",
    /// Then cargo publish is invoked for core and the exit code is 0.
    #[test]
    #[serial]
    fn given_failed_core_when_resume_from_core_then_publishes_core() {
        let td = tempdir().expect("tempdir");
        create_two_crate_workspace(td.path());
        let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
        let state_dir = td.path().join(".shipper");

        // Initial publish: engine stops at first failure (core).
        // core version-check 404, cargo fails.
        // (app never reached — stays Pending)
        // Resume with --resume-from core:
        //   core replay includes 3 registry checks before publish success is finalized.
        let registry = spawn_registry(vec![404, 404, 200, 200, 200, 200, 200], 4);

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--base-delay")
            .arg("0ms")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("publish")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
            .env("SHIPPER_FAKE_PUBLISH_STDERR", "permission denied")
            .assert()
            .failure();

        // Verify core is failed in state
        let state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
        )
        .expect("parse state");
        let core_state = state["packages"]["core@0.1.0"]["state"]["state"]
            .as_str()
            .expect("core state");
        assert!(
            core_state == "failed",
            "core should be failed before resume, got: {core_state}"
        );

        // When: resume from core specifically
        let mut cmd = loopback_shipper_cmd();
        fast_resume_args(
            &mut cmd,
            &td.path().join("Cargo.toml"),
            &registry.base_url,
            &state_dir,
        );
        cmd.arg("--resume-from")
            .arg("core")
            .arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .assert()
            .success();

        // Then: final state shows core published
        let final_state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
        )
        .expect("parse state");
        let final_core = final_state["packages"]["core@0.1.0"]["state"]["state"]
            .as_str()
            .expect("core state");
        assert_eq!(
            final_core, "published",
            "core should be published after resume-from, got: {final_core}"
        );

        registry.join();
    }
}

// ----------------------------------------------------------------------------
// Scenario 6: State file is updated atomically after each package
// (feature line 73)
// ----------------------------------------------------------------------------
mod state_updated_atomically {
    use super::*;

    /// Given an existing state that marks "core@0.1.0" as Pending,
    /// And cargo publish succeeds for core,
    /// When I run "shipper resume",
    /// Then the state file is valid JSON after completion and reflects the
    ///   updated package states.
    #[test]
    #[serial]
    fn given_pending_state_when_resume_then_state_file_is_valid_json() {
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
        let state_dir = td.path().join(".shipper");

        // Publish fails first: initial version-check 404 and cargo fail.
        // Resume confirms publish with 2 additional registry checks (plus one from initial pre-check).
        let registry = spawn_registry(vec![404, 404, 200, 200], 3);

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--base-delay")
            .arg("0ms")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("publish")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_STDERR", "permission denied")
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
            .assert()
            .failure();

        // When: resume succeeds
        let mut cmd = loopback_shipper_cmd();
        fast_resume_args(
            &mut cmd,
            &td.path().join("Cargo.toml"),
            &registry.base_url,
            &state_dir,
        );
        cmd.arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .assert()
            .success();

        // Then: state file is valid JSON
        let state_raw = fs::read_to_string(state_dir.join("state.json")).expect("read state.json");
        let state: serde_json::Value =
            serde_json::from_str(&state_raw).expect("state.json should be valid JSON");

        // Verify structural integrity
        assert!(state["state_version"].is_string(), "state_version present");
        assert!(state["plan_id"].is_string(), "plan_id present");
        assert!(state["packages"].is_object(), "packages is an object");

        // All packages should reflect a terminal state
        let pkgs = state["packages"].as_object().expect("packages");
        for (key, pkg) in pkgs {
            let pkg_state = pkg["state"]["state"].as_str().unwrap_or("unknown");
            assert!(
                matches!(pkg_state, "published" | "skipped"),
                "package {key} should be in terminal state, got: {pkg_state}"
            );
        }

        registry.join();
    }

    #[test]
    #[serial]
    fn given_pending_state_when_resume_json_then_stdout_is_command_envelope() {
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
        let configured_state_dir = Path::new(".shipper");

        let registry = spawn_registry(vec![404, 404, 200, 200], 3);

        loopback_shipper_cmd()
            .current_dir(td.path())
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--base-delay")
            .arg("0ms")
            .arg("--state-dir")
            .arg(configured_state_dir)
            .arg("publish")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_STDERR", "permission denied")
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
            .assert()
            .failure();

        let mut cmd = loopback_shipper_cmd();
        fast_resume_args(
            &mut cmd,
            &td.path().join("Cargo.toml"),
            &registry.base_url,
            configured_state_dir,
        );
        let output = cmd
            .current_dir(td.path())
            .timeout(Duration::from_secs(20))
            .arg("--format")
            .arg("json")
            .arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();

        let stdout = String::from_utf8(output).expect("utf8");
        let envelope: serde_json::Value =
            serde_json::from_str(&stdout).expect("resume stdout should be command envelope JSON");
        assert_eq!(
            envelope["schema_version"].as_str(),
            Some("shipper.resume.v1")
        );
        assert_eq!(envelope["command"].as_str(), Some("resume"));
        assert_eq!(envelope["safe_to_resume"].as_bool(), Some(true));
        assert_eq!(
            envelope["safe_to_resume"], envelope["outcome"]["safe_to_resume"]["value"],
            "legacy and typed resume posture agree for terminal success"
        );
        assert_eq!(envelope["outcome"]["status"].as_str(), Some("success"));
        assert_eq!(
            envelope["outcome"]["next_action"]["kind"].as_str(),
            Some("none_complete")
        );
        assert!(
            envelope["outcome"]["next_action"]["command"].is_null(),
            "completed resume must not fabricate a command"
        );
        assert_eq!(
            envelope["state_dir"].as_str(),
            Some(".shipper"),
            "configured relative state path is a stable legacy field"
        );
        assert!(envelope["plan_id"].is_string(), "plan_id should be present");
        assert_eq!(envelope["published"].as_u64(), Some(1));
        assert_eq!(envelope["pending"].as_u64(), Some(0));
        assert_eq!(envelope["failed"].as_u64(), Some(0));
        assert_eq!(envelope["ambiguous"].as_u64(), Some(0));
        assert!(
            envelope["next_package"].is_null(),
            "completed resume should not name another package"
        );
        assert_eq!(
            envelope["packages"][0]["name"].as_str(),
            Some("demo"),
            "envelope should contain the resumed package"
        );
        assert_eq!(envelope["packages"][0]["state"].as_str(), Some("published"));
        assert_eq!(
            envelope["packages"][0]["attempts"].as_u64(),
            Some(2),
            "resume envelope should expose cumulative package attempts"
        );
        assert!(
            envelope["artifacts"]["state"]["path"]
                .as_str()
                .expect("state artifact path")
                .ends_with(".shipper\\state.json")
                || envelope["artifacts"]["state"]["path"]
                    .as_str()
                    .expect("state artifact path")
                    .ends_with(".shipper/state.json")
        );
        assert_eq!(
            envelope["artifacts"]["state"]["exists"].as_bool(),
            Some(true),
            "state artifact should exist after resume"
        );
        assert_eq!(
            envelope["artifacts"]["receipt"]["exists"].as_bool(),
            Some(true),
            "receipt artifact should exist after resume"
        );
        assert_eq!(
            envelope["receipt"]["receipt_version"].as_str(),
            Some("shipper.receipt.v2"),
            "nested receipt should remain available"
        );
        assert_eq!(
            envelope["receipt"]["packages"][0]["state"]["state"].as_str(),
            Some("published")
        );

        registry.join();
    }

    /// State file reflects updated package states after resume completes for
    /// a two-crate workspace.
    #[test]
    #[serial]
    fn given_two_crate_workspace_when_resume_then_state_reflects_all_updates() {
        let td = tempdir().expect("tempdir");
        create_two_crate_workspace(td.path());
        let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
        let state_dir = td.path().join(".shipper");

        // Publish: core 200 (skip), app 404 cargo-fail.
        // Resume: app confirms publish with 3 registry checks.
        let registry = spawn_registry(vec![200, 404, 404, 404, 200, 200], 5);

        loopback_shipper_cmd()
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--api-base")
            .arg(&registry.base_url)
            .arg("--allow-dirty")
            .arg("--verify-timeout")
            .arg("0ms")
            .arg("--verify-poll")
            .arg("0ms")
            .arg("--no-readiness")
            .arg("--max-attempts")
            .arg("1")
            .arg("--base-delay")
            .arg("0ms")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("publish")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_STDERR", "permission denied")
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
            .assert()
            .failure();

        // When: resume
        let mut cmd = loopback_shipper_cmd();
        fast_resume_args(
            &mut cmd,
            &td.path().join("Cargo.toml"),
            &registry.base_url,
            &state_dir,
        );
        cmd.arg("resume")
            .env("PATH", &new_path)
            .env("REAL_CARGO", &real_cargo)
            .env("SHIPPER_CARGO_BIN", &fake_cargo)
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .assert()
            .success();

        // Then: both packages are in a terminal state
        let state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
        )
        .expect("parse state");

        let pkgs = state["packages"].as_object().expect("packages");
        let core_s = pkgs["core@0.1.0"]["state"]["state"]
            .as_str()
            .expect("core state");
        let app_s = pkgs["app@0.1.0"]["state"]["state"]
            .as_str()
            .expect("app state");
        assert!(
            core_s == "skipped" || core_s == "published",
            "core in terminal state, got: {core_s}"
        );
        assert_eq!(app_s, "published", "app should be published, got: {app_s}");

        registry.join();
    }
}
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

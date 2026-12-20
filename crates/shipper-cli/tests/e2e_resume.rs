//! End-to-end tests for the `shipper resume` command.
//!
//! Tests cover: missing state, valid resume, completed state, plan mismatch,
//! custom --state-dir, and partial publish resume.

#[path = "support/registry.rs"]
mod registry;

#[path = "support/cargo_proxy.rs"]
mod cargo_proxy;

use registry::TestRegistry;
use std::fs;
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use predicates::str::contains;
use serial_test::serial;
use tempfile::tempdir;
use tiny_http::Server;

#[cfg(target_os = "linux")]
#[path = "e2e_resume/interruption.rs"]
mod interruption;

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
            "@echo off\r\nif \"%1\"==\"publish\" (\r\n  if not \"%SHIPPER_FAKE_PUBLISH_STDOUT%\"==\"\" echo %SHIPPER_FAKE_PUBLISH_STDOUT%\r\n  if not \"%SHIPPER_FAKE_PUBLISH_STDERR%\"==\"\" echo %SHIPPER_FAKE_PUBLISH_STDERR% 1>&2\r\n  if \"%SHIPPER_FAKE_PUBLISH_EXIT%\"==\"\" (exit /b 0) else (exit /b %SHIPPER_FAKE_PUBLISH_EXIT%)\r\n)\r\n\"%REAL_CARGO%\" %*\r\nexit /b %ERRORLEVEL%\r\n",
        )
        .expect("write fake cargo");
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = bin_dir.join("cargo");
        fs::write(
            &path,
            "#!/usr/bin/env sh\nif [ \"$1\" = \"publish\" ]; then\n  if [ -n \"$SHIPPER_FAKE_PUBLISH_STDOUT\" ]; then\n    echo \"$SHIPPER_FAKE_PUBLISH_STDOUT\"\n  fi\n  if [ -n \"$SHIPPER_FAKE_PUBLISH_STDERR\" ]; then\n    echo \"$SHIPPER_FAKE_PUBLISH_STDERR\" >&2\n  fi\n  exit \"${SHIPPER_FAKE_PUBLISH_EXIT:-0}\"\nfi\n\"$REAL_CARGO\" \"$@\"\n",
        )
        .expect("write fake cargo");
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
    }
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

fn spawn_registry(statuses: Vec<u16>, expected_requests: usize) -> TestRegistry {
    TestRegistry::new(statuses, expected_requests, "{}")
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

/// Write a mock state.json into the given directory.
fn write_state_json(state_dir: &Path, json: &str) {
    fs::create_dir_all(state_dir).expect("mkdir state dir");
    fs::write(state_dir.join("state.json"), json).expect("write state.json");
}

// ============================================================================
// Test 1: Resume with no existing state file shows appropriate error
// ============================================================================

#[test]
fn resume_no_state_file_shows_error() {
    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let state_dir = td.path().join("empty-state");
    fs::create_dir_all(&state_dir).expect("mkdir");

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

#[test]
fn resume_without_any_state_never_infers_a_safe_publish() {
    let td = tempdir().unwrap();
    create_single_crate_workspace(td.path());
    let state = td.path().join("empty");
    let config = td.path().join("registries.toml");
    write_file(
        &config,
        r#"
[[registries.registries]]
name = "alpha"
api_base = "http://127.0.0.1:9"
index_base = "http://127.0.0.1:9"
[[registries.registries]]
name = "beta"
api_base = "http://127.0.0.1:10"
index_base = "http://127.0.0.1:10"
"#,
    );
    for multiple in [false, true] {
        let mut cmd = loopback_shipper_cmd();
        cmd.current_dir(td.path())
            .timeout(Duration::from_secs(15))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_REGISTRY_TOKEN", "unused-resume-marker")
            .arg("--state-dir")
            .arg(&state);
        if multiple {
            cmd.arg("--config")
                .arg(&config)
                .args(["--registries", "alpha,beta"]);
        }
        let output = cmd
            .args(["resume", "--format", "json"])
            .assert()
            .code(1)
            .get_output()
            .clone();
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("unused-resume-marker"));
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["schema_version"], "shipper.resume.error.v1");
        assert_eq!(error["category"], "no_state", "{error}");
        assert_eq!(error["safe_to_resume"]["value"], false);
        assert_eq!(error["evidence"], serde_json::json!([]));
        let next = &error["next_action"];
        assert!(next.get("command").is_none());
        let reason = next["reason"].as_str().unwrap();
        if multiple {
            assert!(
                error["detail"]
                    .as_str()
                    .unwrap()
                    .contains("Other targets may have published")
            );
            assert_eq!(next["kind"], "stop_and_investigate");
            assert!(reason.contains("status --durable") && reason.contains("--config"));
            assert!(!reason.contains("shipper publish"));
        } else {
            assert_eq!(next["kind"], "plan");
            assert!(reason.contains("explicit release approval"));
        }
        assert!(!state.join("state.json").exists());
        assert!(!state.join("alpha/state.json").exists());
        assert!(!state.join("beta").exists());
    }
}

#[test]
#[serial]
fn missing_projection_does_not_make_retained_evidence_a_fresh_release() {
    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let started = br#"{"timestamp":"2026-01-01T00:00:00Z","package":"all","event_type":{"type":"execution_started"}}"#;
    for (file, bytes) in [
        ("events.jsonl", started.as_slice()),
        ("receipt.json", b"{}".as_slice()),
        ("reconciliation.json", b"{}".as_slice()),
    ] {
        let state_dir = td.path().join(format!("retained-{file}"));
        fs::create_dir(&state_dir).unwrap();
        let path = state_dir.join(file);
        fs::write(&path, bytes).unwrap();
        for command in ["resume", "inspect-receipt"] {
            if file == "receipt.json" && command == "inspect-receipt" {
                continue;
            }
            let refused = loopback_shipper_cmd()
                .arg("--manifest-path")
                .arg(td.path().join("Cargo.toml"))
                .arg("--state-dir")
                .arg(&state_dir)
                .arg(command)
                .assert()
                .failure()
                .get_output()
                .clone();
            let message = String::from_utf8(refused.stderr).unwrap();
            assert!(!message.contains("nothing to resume"), "{message}");
            assert!(!message.contains("run `shipper publish`"), "{message}");
            assert!(message.contains("preserve"), "{message}");
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(fs::read_dir(&state_dir).unwrap().count(), 1);
        }
    }
}

#[test]
#[serial]
fn resume_missing_state_cleanup_incomplete_never_suggests_publish() {
    use shipper_core::state::events::{EventLog, events_path};
    use shipper_core::types::{EventType, PublishEvent};

    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let state_dir = td.path().join("retained-events-only");
    let mut log = EventLog::new();
    // A retained package outside the current plan still holds this directory.
    log.record(PublishEvent {
        timestamp: shipper_types::Timestamp::now(),
        package: "retired@0.1.0".into(),
        event_type: EventType::PackageCleanupIncomplete {
            message: "owned process cleanup could not be confirmed".into(),
        },
    });
    log.write_to_file(&events_path(&state_dir))
        .expect("write hold");
    let retained = fs::read(events_path(&state_dir)).expect("read hold");
    let registry = Server::http("127.0.0.1:0").expect("mock registry");
    let base_url = format!("http://{}", registry.server_addr());

    for extra in [
        &[][..],
        &[
            "--force",
            "--force-resume",
            "--resume-from",
            "demo",
            "--max-attempts",
            "100",
        ][..],
    ] {
        for format in ["text", "json"] {
            let output = loopback_shipper_cmd()
                .timeout(Duration::from_secs(20))
                .arg("--manifest-path")
                .arg(td.path().join("Cargo.toml"))
                .args(["--api-base", &base_url])
                .arg("--state-dir")
                .arg(&state_dir)
                .args(["--format", format, "--quiet"])
                .args(extra)
                .arg("resume")
                .output()
                .expect("resume CLI");
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
            assert!(!stderr.contains("nothing to resume"), "{stderr}");
            assert!(!stderr.contains("shipper publish"), "{stderr}");
            assert!(!stderr.contains("--max-attempts"), "{stderr}");
            if format == "json" {
                let report: serde_json::Value =
                    serde_json::from_str(&stderr).expect("resume hold JSON");
                assert_eq!(report["schema_version"], "shipper.resume.error.v1");
                assert_eq!(report["category"], "cleanup_incomplete");
                assert_eq!(report["safe_to_resume"]["value"], false);
                assert_eq!(report["next_action"]["kind"], "stop_and_investigate");
                assert!(report["next_action"].get("command").is_none());
            } else {
                assert!(stderr.contains("Safe to resume: no"), "{stderr}");
                assert!(stderr.contains("cleanup"), "{stderr}");
            }
            assert!(output.stdout.is_empty());
            assert!(!state_dir.join("state.json").exists());
            assert_eq!(
                fs::read(events_path(&state_dir)).expect("read retained events"),
                retained
            );
        }
    }
    assert!(
        registry
            .recv_timeout(Duration::from_millis(20))
            .expect("mock registry observation")
            .is_none()
    );
}

#[test]
#[serial]
fn cleanup_incomplete_receipt_and_events_remain_inspectable() {
    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let state_dir = td.path().join("forensic-evidence");
    fs::create_dir_all(&state_dir).expect("create evidence directory");
    let timestamp = "2026-10-29T00:00:00Z";
    // Exercise the inspection consumer; an active cleanup stop does not
    // finalize a normal publish receipt.
    let receipt = serde_json::json!({
        "receipt_version": "shipper.receipt.v2",
        "plan_id": "forensic-cleanup",
        "registry": {"name": "fixture", "api_base": "https://registry.invalid"},
        "started_at": timestamp,
        "finished_at": timestamp,
        "packages": [{
            "name": "demo", "version": "0.1.0", "attempts": 1,
            "state": {"state": "cleanup_incomplete", "message": "cleanup could not be confirmed"},
            "started_at": timestamp, "finished_at": timestamp, "duration_ms": 1,
            "evidence": {"attempts": [], "readiness_checks": []}
        }],
        "event_log_path": state_dir.join("events.jsonl"),
        "environment": {"shipper_version": "test", "os": "test", "arch": "test"},
        "execution_result": "complete_failure"
    });
    fs::write(
        state_dir.join("receipt.json"),
        serde_json::to_vec(&receipt).expect("receipt JSON"),
    )
    .expect("write receipt");
    let event = serde_json::json!({
        "timestamp": timestamp,
        "package": "demo@0.1.0",
        "event_type": {"type": "package_cleanup_incomplete", "message": "cleanup could not be confirmed"}
    });
    fs::write(state_dir.join("events.jsonl"), format!("{event}\n")).expect("write event");

    loopback_shipper_cmd()
        .timeout(Duration::from_secs(20))
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("inspect-receipt")
        .assert()
        .success()
        .stdout(contains(
            "Cleanup incomplete: cleanup could not be confirmed",
        ));
    for (command, expected) in [
        ("inspect-receipt", "cleanup_incomplete"),
        ("inspect-events", "package_cleanup_incomplete"),
    ] {
        loopback_shipper_cmd()
            .timeout(Duration::from_secs(20))
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("--state-dir")
            .arg(&state_dir)
            .args(["--format", "json", command])
            .assert()
            .success()
            .stdout(contains(expected));
    }
}

#[test]
#[serial]
fn clean_cleanup_incomplete_preserves_event_only_and_projection_only_holds() {
    for evidence in [
        "projection",
        "event",
        "event-before-corrupt",
        "event-after-corrupt",
    ] {
        let event_only = evidence != "projection";
        let td = tempdir().expect("tempdir");
        create_single_crate_workspace(td.path());
        let state_dir = td.path().join("held-evidence");
        fs::create_dir_all(&state_dir).unwrap();
        let held = serde_json::json!({ "state": "cleanup_incomplete", "message": "cleanup not confirmed" });
        let path = if event_only {
            let path = state_dir.join("events.jsonl");
            let event = serde_json::json!({
                "timestamp": "2026-10-29T00:00:00Z", "package": "retired@0.1.0",
                "event_type": { "type": "package_cleanup_incomplete", "message": "cleanup not confirmed" }
            });
            let contents = match evidence {
                "event-before-corrupt" => format!("{event}\nmalformed-secret-sentinel\n"),
                "event-after-corrupt" => format!("malformed-secret-sentinel\n{event}\n"),
                _ => format!("{event}\n"),
            };
            fs::write(&path, contents).unwrap();
            path
        } else {
            let path = state_dir.join("state.json");
            let state = serde_json::json!({
                "state_version": "shipper.state.v1", "plan_id": "retained-plan",
                "registry": { "name": "fixture", "api_base": "https://registry.invalid" },
                "created_at": "2026-10-29T00:00:00Z", "updated_at": "2026-10-29T00:00:00Z",
                "packages": { "retired@0.1.0": {
                    "name": "retired", "version": "0.1.0", "attempts": 1, "state": held,
                    "last_updated_at": "2026-10-29T00:00:00Z"
                }}
            });
            fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
            path
        };
        let before = fs::read(&path).unwrap();
        let receipt = state_dir.join("receipt.json");
        fs::write(&receipt, "retained receipt sentinel").unwrap();
        for keep_receipt in [false, true] {
            let mut command = loopback_shipper_cmd();
            command
                .timeout(Duration::from_secs(20))
                .arg("--manifest-path")
                .arg(td.path().join("Cargo.toml"))
                .arg("--state-dir")
                .arg(&state_dir)
                .args(["--force", "clean"]);
            if keep_receipt {
                command.arg("--keep-receipt");
            }
            let output = command.output().expect("clean CLI");
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains("cleanup"), "{stderr}");
            assert!(!stderr.contains("malformed-secret-sentinel"), "{stderr}");
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(
                fs::read_to_string(&receipt).unwrap(),
                "retained receipt sentinel"
            );
            if event_only {
                assert!(!state_dir.join("state.json").exists());
            }
        }
    }
}

// ============================================================================
// Test 2: Resume with valid state file continues from where it left off
// ============================================================================

#[test]
#[serial]
fn resume_continues_from_failed_state() {
    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
    let state_dir = td.path().join(".shipper");

    // Single registry for both publish and resume so plan_id stays consistent.
    // Publish (permanent failure): version-check 404, post-failure check 404 -> 2 requests
    // Resume (success): version-check 404, readiness 200 -> 2 requests
    // Total: 4 requests
    let registry = spawn_registry(vec![404, 404, 404, 200], 4);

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

    // Verify state.json exists with non-published state
    let state_path = state_dir.join("state.json");
    assert!(state_path.exists(), "state.json should exist after failure");

    // Resume: cargo publish now succeeds (exit 0).
    // Use --max-attempts 2 because the state already has attempts=1;
    // the retry loop needs max_attempts > saved attempts to enter.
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
        .arg("--max-attempts")
        .arg("2")
        .arg("--base-delay")
        .arg("0ms")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("resume")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success();

    // Receipt should show published
    let receipt: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(state_dir.join("receipt.json")).expect("read receipt"),
    )
    .expect("parse");
    let packages = receipt["packages"].as_array().expect("packages array");
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0]["name"].as_str(), Some("demo"));
    assert_eq!(
        packages[0]["state"]["state"].as_str(),
        Some("published"),
        "resumed package should be published"
    );

    registry.join();
}

// ============================================================================
// Test 3: Resume with completed state file reports already done
// ============================================================================

#[test]
#[serial]
fn resume_with_all_published_state_succeeds() {
    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
    let state_dir = td.path().join(".shipper");

    // Single registry for both publish and resume.
    // Publish: version-check 404, readiness 200 → 2 requests
    // Resume: all packages already published in state → 0 requests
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
        .arg("--max-attempts")
        .arg("1")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("publish")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success();

    // State should show everything published
    let state: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
    )
    .expect("parse");
    let pkgs = state["packages"].as_object().expect("packages");
    let demo = &pkgs["demo@0.1.0"];
    assert_eq!(demo["state"]["state"].as_str(), Some("published"));

    // Resume: everything is already complete, so it should succeed and skip.
    // No registry requests needed since all packages are Published in state.
    let output = loopback_shipper_cmd()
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
        .arg(&state_dir)
        .arg("resume")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();

    let stderr = String::from_utf8(output).expect("utf8");
    // Engine logs "already complete" for published packages
    assert!(
        stderr.contains("already complete"),
        "should report already complete, got stderr: {stderr}"
    );

    registry.join();
}

// ============================================================================
// Test 4: Resume detects plan mismatch (different plan_id)
// ============================================================================

#[test]
fn resume_plan_id_mismatch_fails() {
    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let state_dir = td.path().join(".shipper");

    // Write a state.json with a plan_id that won't match the computed plan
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
    }"#;
    write_state_json(&state_dir, mock_state);

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--allow-dirty")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("resume")
        .assert()
        .failure()
        .stderr(contains("does not match current plan_id"))
        .stderr(contains("--force-resume"));
}

// ============================================================================
// Test 5: Resume with --state-dir reads from correct location
// ============================================================================

#[test]
fn resume_with_custom_state_dir() {
    let td = tempdir().expect("tempdir");
    create_single_crate_workspace(td.path());
    let custom_dir = td.path().join("my-custom-state");

    // No state.json in custom dir → resume should fail citing that directory
    fs::create_dir_all(&custom_dir).expect("mkdir");

    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&custom_dir)
        .arg("resume")
        .assert()
        .failure()
        .stderr(contains("nothing to resume"))
        .stderr(contains("shipper publish"));

    // Default .shipper dir should not have been created
    assert!(
        !td.path().join(".shipper").exists(),
        "default .shipper should not be created when --state-dir is used"
    );
}

// ============================================================================
// Test 6: Resume after partial publish (one crate published, one pending)
// ============================================================================

#[test]
#[serial]
fn resume_after_partial_publish() {
    let td = tempdir().expect("tempdir");
    create_two_crate_workspace(td.path());
    let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(td.path());
    let state_dir = td.path().join(".shipper");

    // Single registry for both publish and resume.
    // Publish (cargo emits a permanent failure):
    //   core version-check 200 (already on registry -> skip): 1 request
    //   app version-check 404 (not published), cargo fails: 1 request
    //   app post-failure check 404: 1 request
    // Resume (cargo exit=0):
    //   core already skipped in state -> 0 requests
    //   app version-check 404, cargo succeeds, readiness 200: 2 requests
    // Total: 5 requests
    let registry = spawn_registry(vec![200, 404, 404, 404, 200], 5);

    // First: publish all crates with cargo failing.
    // core gets skipped (registry says 200 → already published), app fails.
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

    // Verify state: core should be skipped, app should be failed
    let state: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
    )
    .expect("parse state");

    let pkgs = state["packages"].as_object().expect("packages");
    let core_state = pkgs["core@0.1.0"]["state"]["state"]
        .as_str()
        .expect("core state");
    assert!(
        core_state == "skipped" || core_state == "published",
        "core should be skipped/published, got: {core_state}"
    );
    let app_state = pkgs["app@0.1.0"]["state"]["state"]
        .as_str()
        .expect("app state");
    assert_eq!(app_state, "failed", "app should be failed");

    // Resume: core already complete → skip, app retried and succeeds.
    // Use --max-attempts 2 because state already has attempts=1 for app.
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
        .arg("--max-attempts")
        .arg("2")
        .arg("--base-delay")
        .arg("0ms")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("resume")
        .env("PATH", &new_path)
        .env("REAL_CARGO", &real_cargo)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .assert()
        .success();

    // Verify final state: both packages should be complete
    let final_state: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(state_dir.join("state.json")).expect("read state"),
    )
    .expect("parse state");
    let final_pkgs = final_state["packages"].as_object().expect("packages");
    let final_core = final_pkgs["core@0.1.0"]["state"]["state"]
        .as_str()
        .expect("core state");
    assert!(
        final_core == "skipped" || final_core == "published",
        "core should still be skipped/published, got: {final_core}"
    );
    let final_app = final_pkgs["app@0.1.0"]["state"]["state"]
        .as_str()
        .expect("app state");
    assert!(
        final_app == "published",
        "app should now be published, got: {final_app}"
    );

    registry.join();
}

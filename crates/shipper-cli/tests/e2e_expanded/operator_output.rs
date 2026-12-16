//! An output error can follow a successful local mutation. Close the pipe
//! before launch so even a single line reliably exercises the error path.

use super::{create_multi_crate_workspace, create_workspace, write_remediation_receipt};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::tempdir;

const MARKER: &str = "output-test-private-marker";

fn closed_stdout(root: &Path, args: &[&str], expected: &[&str]) {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut child = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
        .current_dir(root)
        .env("CARGO_REGISTRY_TOKEN", MARKER)
        .args(args)
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{args:?} did not exit on closed stdout");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
    assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
    assert!(!stderr.contains(MARKER), "{args:?}: {stderr}");
    for message in expected {
        assert!(
            stderr.contains(message),
            "missing {message} in {args:?}: {stderr}"
        );
    }
}

#[test]
fn config_confirms_what_already_happened_when_stdout_fails() {
    let td = tempdir().unwrap();
    let path = "selected config.toml";
    closed_stdout(
        td.path(),
        &["config", "init", "--output", path],
        &["created", path, "stdout"],
    );
    let data = fs::read_to_string(td.path().join(path)).unwrap();
    assert!(!data.contains(MARKER));
    closed_stdout(
        td.path(),
        &["config", "validate", "--path", path],
        &["valid", path, "stdout"],
    );
    assert_eq!(fs::read_to_string(td.path().join(path)).unwrap(), data);
    for args in [
        ["config", "init", "--output", "quiet.toml"],
        ["config", "validate", "--path", "quiet.toml"],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
            .current_dir(td.path())
            .args(args)
            .arg("-q")
            .stdout(writer)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn clean_reports_missing_and_completed_work_separately_on_closed_stdout() {
    let td = tempdir().unwrap();
    create_workspace(td.path());
    for format in ["text", "json"] {
        let dir = td.path().join(format);
        let args = [
            "clean",
            "--state-dir",
            format,
            "--quiet",
            "--format",
            format,
        ];
        closed_stdout(td.path(), &args, &["stdout", "nothing removed", format]);
        assert!(!dir.exists());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("state.json"), "{}").unwrap();
        fs::write(dir.join("receipt.json"), "keep").unwrap();
        let mut args = args.to_vec();
        args.push("--keep-receipt");
        closed_stdout(td.path(), &args, &["stdout", "cleanup completed", format]);
        assert!(!dir.join("state.json").exists());
        assert_eq!(fs::read(dir.join("receipt.json")).unwrap(), b"keep");
    }
}

#[cfg(unix)]
#[test]
fn clean_does_not_report_an_inaccessible_state_path_as_absent() {
    let td = tempdir().unwrap();
    create_workspace(td.path());
    std::os::unix::fs::symlink("cycle", td.path().join("cycle")).unwrap();
    std::os::unix::fs::symlink("missing", td.path().join("evidence")).unwrap();
    for path in ["cycle", "evidence", "evidence/", "evidence/registry"] {
        super::shipper_cmd()
            .current_dir(td.path())
            .args(["clean", "--quiet", "--format=json", "--state-dir", path])
            .assert()
            .code(1)
            .stdout("")
            .stderr(super::contains("cannot access state directory"));
    }
    assert_eq!(
        fs::read_link(td.path().join("evidence")).unwrap(),
        Path::new("missing")
    );
    assert!(!td.path().join("missing").exists());

    fs::create_dir(td.path().join("real")).unwrap();
    std::os::unix::fs::symlink("real", td.path().join("alias")).unwrap();
    for path in ["real/missing/child/", "alias/missing/child/"] {
        let output = super::shipper_cmd()
            .current_dir(td.path())
            .args(["clean", "--quiet", "--format=json", "--state-dir", path])
            .assert()
            .success();
        let report: serde_json::Value =
            serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(report["state_dir_existed"], false);
        assert!(!td.path().join("real/missing").exists());
    }
}

#[test]
fn a_shared_closed_pipe_does_not_turn_completed_config_creation_into_a_panic() {
    let td = tempdir().unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
        .current_dir(td.path())
        .args(["config", "init", "--output", "selected.toml"])
        .stderr(writer.try_clone().unwrap())
        .stdout(writer)
        .status()
        .unwrap();
    assert!(td.path().join("selected.toml").is_file());
    assert_eq!(status.code(), Some(1));
}

#[test]
fn generators_and_review_plans_report_closed_stdout_without_disclosing_inputs() {
    let td = tempdir().unwrap();
    create_multi_crate_workspace(td.path());
    let receipt = td.path().join("receipt.json");
    write_remediation_receipt(&receipt);
    let before = fs::read(&receipt).unwrap();
    closed_stdout(
        td.path(),
        &["ci", "github-actions", "--quiet"],
        &["CI", "stdout"],
    );
    for format in ["text", "json"] {
        for command in ["plan-yank", "fix-forward"] {
            closed_stdout(
                td.path(),
                &[
                    command,
                    "--from-receipt",
                    "receipt.json",
                    "--format",
                    format,
                    "--quiet",
                ],
                &[command, "stdout"],
            );
        }
        let state = td.path().join(format);
        closed_stdout(
            td.path(),
            &[
                "remediate",
                "--dry-run",
                "--from-receipt",
                "receipt.json",
                "--crate",
                "core-lib",
                "--target-version",
                "0.2.0",
                "--reason",
                MARKER,
                "--format",
                format,
                "--quiet",
                "--state-dir",
                format,
            ],
            &["stdout", "remediation-plan.json", "saved"],
        );
        let plan = fs::read_to_string(state.join("remediation-plan.json")).unwrap();
        assert!(!plan.contains(MARKER));
        let parsed: serde_json::Value = serde_json::from_str(&plan).unwrap();
        assert_eq!(parsed["schema_version"], "shipper.remediation_plan.v1");
        assert_eq!(fs::read(&receipt).unwrap(), before);
        assert!(!state.join("events.jsonl").exists());
    }
}

#[test]
fn clean_force_warning_failure_precedes_any_removal() {
    let td = tempdir().unwrap();
    create_workspace(td.path());
    let dir = td.path().join(".shipper");
    fs::create_dir(&dir).unwrap();
    let prior = shipper_core::lock::lock_path(&dir, Some(td.path()));
    fs::write(&prior, b"uncertain predecessor").unwrap();
    let state = dir.join("state.json");
    fs::write(&state, "{}").unwrap();

    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let args = ["clean", "--force", "--format=json"];
    let failed = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
        .current_dir(td.path())
        .args(args)
        .stderr(writer)
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(failed.stdout.is_empty());
    assert_eq!(fs::read(&prior).unwrap(), b"uncertain predecessor");
    assert_eq!(fs::read(&state).unwrap(), b"{}");

    super::shipper_cmd()
        .current_dir(td.path())
        .args(args)
        .assert()
        .success()
        .stderr(super::contains("--force assumes"));
    assert!(!state.exists());
    assert!(!prior.exists());
}

#[test]
fn plan_report_writes_are_checked() {
    let td = tempdir().unwrap();
    create_multi_crate_workspace(td.path());
    for args in [
        ["plan", "--verbose"],
        ["plan", "--format=json"],
        ["plan", "--quiet"],
    ] {
        closed_stdout(td.path(), &args, &["write plan", "stdout"]);
    }
}

// Keep the peer reachable until the command exits. A successful join
// alone cannot distinguish no probes from a missing or timed-out request.
fn count_registry_requests(status: u16, expected: usize, run: impl FnOnce(&str)) {
    use std::sync::mpsc;
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (stop, done) = mpsc::channel::<()>();
    let peer = std::thread::spawn(move || {
        let mut requests = Vec::new();
        while matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            if let Some(req) = server.recv_timeout(Duration::from_millis(20)).unwrap() {
                assert_eq!(req.method(), &tiny_http::Method::Get);
                requests.push(req.url().to_owned());
                req.respond(
                    tiny_http::Response::from_string(r#"{"crate":{"id":"demo"}}"#)
                        .with_status_code(status),
                )
                .unwrap();
            }
        }
        requests
    });
    run(&url);
    drop(stop);
    let requests = peer.join().unwrap();
    assert_eq!(requests.len(), expected, "observed {requests:?}");
}

#[test]
fn doctor_report_writes_are_checked() {
    let td = tempdir().unwrap();
    create_workspace(td.path());
    for (format, requests) in [("text", 0), ("json", 1)] {
        count_registry_requests(200, requests, |url| {
            closed_stdout(
                td.path(),
                &[
                    "--allow-loopback",
                    "--api-base",
                    url,
                    "doctor",
                    "--format",
                    format,
                ],
                &["write doctor", "stdout"],
            );
        });
    }
}

#[test]
fn status_report_writes_are_checked() {
    let td = tempdir().unwrap();
    create_workspace(td.path());
    for format in ["text", "json"] {
        count_registry_requests(200, 1, |url| {
            closed_stdout(
                td.path(),
                &[
                    "--allow-loopback",
                    "--api-base",
                    url,
                    "status",
                    "--format",
                    format,
                ],
                &["write status", "stdout"],
            );
        });
        count_registry_requests(200, 0, |url| {
            closed_stdout(
                td.path(),
                &[
                    "--allow-loopback",
                    "--api-base",
                    url,
                    "status",
                    "--durable",
                    "--format",
                    format,
                ],
                &["write durable status", "stdout"],
            );
        });
    }
}

#[test]
fn preflight_report_writes_are_checked() {
    let td = tempdir().unwrap();
    create_workspace(td.path());
    for format in ["text", "json"] {
        count_registry_requests(404, 2, |url| {
            closed_stdout(
                td.path(),
                &[
                    "--allow-loopback",
                    "--api-base",
                    url,
                    "--allow-dirty",
                    "--skip-ownership-check",
                    "--verify-mode",
                    "none",
                    "preflight",
                    "--format",
                    format,
                ],
                &["write preflight", "stdout"],
            );
        });
    }
}

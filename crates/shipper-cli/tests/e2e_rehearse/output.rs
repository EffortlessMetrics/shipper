//! Compare failed report delivery with what the release actually recorded.

use super::*;
use serde_json::Value;
use std::process::Stdio;
use std::time::Instant;

pub(super) fn closed_output(cmd: &Command, merge_stderr: bool) -> String {
    let mut process = std::process::Command::new(cmd.get_program());
    process.args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        process.current_dir(dir);
    }
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            process.env(key, value);
        } else {
            process.env_remove(key);
        }
    }
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    if merge_stderr {
        process.stderr(writer.try_clone().unwrap());
    } else {
        process.stderr(Stdio::piped());
    }
    let mut child = process.stdout(writer).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("command did not exit on closed stdout");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let detail = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{detail}");
    assert!(!detail.contains("panicked"), "{detail}");
    detail
}

#[test]
#[serial]
fn closed_rehearsal_output_preserves_the_actual_result() {
    for pass in [false, true] {
        let f = RehearsalFixture::new();
        let mut cmd = f.rehearse();
        cmd.arg("--quiet");
        if !pass {
            cmd.env("SHIPPER_FAKE_EXIT_FOR_B", "1");
        }
        let error = closed_output(&cmd, false);
        assert!(error.contains("stdout"), "{error}");
        assert!(
            error.contains("rehearsal.json") && error.contains("events.jsonl"),
            "{error}"
        );
        // The phrase "stdout report failed" occurs in both messages.
        // Check the rehearsal verdict independently from the I/O failure.
        assert_eq!(
            error.contains("rehearsal passed against 'rehearsal'"),
            pass,
            "{error}"
        );
        assert_eq!(
            error.contains("rehearsal failed against 'rehearsal'"),
            !pass,
            "{error}"
        );
        let receipt: Value =
            serde_json::from_slice(&fs::read(f.state.join("rehearsal.json")).unwrap()).unwrap();
        assert_eq!(receipt["passed"], pass);
        assert_eq!(count_fake_cargo_publishes(&f.calls, "crate-a"), 1);
        assert_eq!(count_fake_cargo_publishes(&f.calls, "crate-b"), 1);
        assert_eq!(
            count_fake_cargo_publishes(&f.calls, "crate-c"),
            usize::from(pass)
        );
        f.assert_no_live_effects();
    }
}

#[test]
#[serial]
fn closed_publish_and_resume_output_cannot_disguise_a_completed_upload() {
    for (format, both) in [
        ("text", false),
        ("json", false),
        ("json", true),
        ("text", true),
    ] {
        let td = tempdir().unwrap();
        let root = td.path();
        create_three_crate_workspace(root);
        fs::create_dir(root.join("bin")).unwrap();
        let cargo = write_fake_cargo(&root.join("bin"));
        let (url, stop, _) = spawn_registry();
        let dir = root.join("retained");
        let calls = root.join("fake-cargo.log");
        let receiver = (both && format == "text").then(|| spawn_counting_registry(503));
        let mut reports = std::collections::BTreeSet::new();
        for action in ["publish", "resume"] {
            let mut cmd = loopback_shipper_cmd();
            common_args(&mut cmd, &root.join("Cargo.toml"), &url, &dir, &cargo);
            cmd.args([action, "--format", format])
                .env("SHIPPER_FAKE_CARGO_LOG", &calls);
            if !both {
                cmd.arg("--quiet");
            }
            let before = receiver.as_ref().map(|(url, _, hits)| {
                cmd.args(["--webhook-url", url]);
                hits.load(Ordering::SeqCst)
            });
            let error = closed_output(&cmd, both);
            if let (Some((_, _, hits)), Some(before)) = (&receiver, before) {
                assert!(hits.load(Ordering::SeqCst) > before, "{action}");
                let mut new_reports = 0;
                for entry in fs::read_dir(&dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.to_string_lossy().ends_with(".delivery.json")
                        && reports.insert(path.clone())
                    {
                        let delivery: Value =
                            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                        assert_eq!(
                            delivery["by_event"]["publish_completed"]["failed"], 1,
                            "{action}: {delivery}"
                        );
                        new_reports += 1;
                    }
                }
                assert_eq!(new_reports, 1, "{action}");
            }
            for name in ["crate-a", "crate-b", "crate-c"] {
                assert_eq!(
                    count_fake_cargo_publishes(&calls, name),
                    1,
                    "{action}: {error}"
                );
            }
            let receipt: Value =
                serde_json::from_slice(&fs::read(dir.join("receipt.json")).unwrap()).unwrap();
            assert_eq!(receipt["execution_result"], "success", "{receipt}");
            if both {
                continue;
            }
            for fragment in [
                "stdout",
                "receipt.json",
                "events.jsonl",
                "retained",
                "success",
            ] {
                assert!(
                    error.contains(fragment),
                    "{action} missing {fragment}: {error}"
                );
            }
            if format == "json" {
                let report: Value = serde_json::from_str(&error).unwrap();
                assert_eq!(
                    report["schema_version"],
                    format!("shipper.{action}.error.v1")
                );
                assert_eq!(report["category"], "report_failed");
                assert_eq!(report["command"], action);
                assert_eq!(report["next_action"]["kind"], "stop_and_investigate");
                let safe = if action == "publish" {
                    "safe_to_rerun"
                } else {
                    "safe_to_resume"
                };
                assert_eq!(report[safe]["value"], false);
            } else {
                assert!(
                    error.contains("Safe to") && error.contains(": no"),
                    "{error}"
                );
            }
        }
        if let Some((_, stop, _)) = receiver {
            let _ = stop.send(());
        }
        let _ = stop.send(());
    }
}

#[test]
#[serial]
fn closed_output_does_not_promote_a_partial_result_to_success() {
    let td = tempdir().unwrap();
    let root = td.path();
    create_three_crate_workspace(root);
    fs::create_dir(root.join("bin")).unwrap();
    let cargo = write_fake_cargo(&root.join("bin"));
    let (url, stop, _) = spawn_registry();
    let dir = root.join("incomplete");
    let calls = root.join("calls");
    let mut cmd = loopback_shipper_cmd();
    common_args_with_max_attempts(&mut cmd, &root.join("Cargo.toml"), &url, &dir, &cargo, "0");
    cmd.args([
        "publish",
        "--format=json",
        "--quiet",
        "--skip-ownership-check",
    ])
    .env("SHIPPER_FAKE_CARGO_LOG", &calls)
    .env("CARGO_REGISTRY_TOKEN", "REDACT_TEST_MARKER");
    let error = closed_output(&cmd, false);
    let _ = stop.send(());
    assert!(!error.contains("REDACT_TEST_MARKER"));
    assert!(!calls.exists());
    let report: Value = serde_json::from_str(&error).unwrap();
    assert_eq!(report["category"], "report_failed", "{report}");
    let receipt: Value =
        serde_json::from_slice(&fs::read(dir.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(receipt["execution_result"], "partial_failure");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("partial_failure"),
        "{report}"
    );
    assert_eq!(report["safe_to_rerun"]["value"], false);
}

#[test]
#[serial]
fn closed_output_after_a_skipped_rehearsal_cannot_claim_fresh_evidence() {
    let f = RehearsalFixture::new();
    f.rehearse().assert().success();
    let snapshot = || {
        (
            fs::read(f.state.join("rehearsal.json")).unwrap(),
            fs::read(f.state.join("events.jsonl")).unwrap(),
            fs::read(&f.calls).unwrap(),
            f.staging_requests.load(Ordering::SeqCst),
        )
    };
    let before = snapshot();
    let mut cmd = f.rehearse();
    cmd.args(["--quiet", "--skip-rehearsal"]);
    let error = closed_output(&cmd, false);
    assert!(
        error.contains("skipped") && error.contains("No new rehearsal receipt"),
        "{error}"
    );
    assert_eq!(snapshot(), before);
    f.assert_no_live_effects();
}

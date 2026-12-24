//! Disconnected evidence must not be confused with a fresh directory.
use super::*;

const FILES: [&str; 4] = [
    "state.json",
    "events.jsonl",
    "receipt.json",
    "reconciliation.json",
];

fn disable_rehearsal(batch: &Batch) {
    let file = batch.fixture.workspace.path().join(".shipper.toml");
    let config = fs::read_to_string(&file).unwrap();
    fs::write(&file, config.replace("enabled = true", "enabled = false")).unwrap();
}

#[test]
#[serial]
fn unreadable_later_target_blocks_the_batch_without_a_rehearsal_requirement() {
    let batch = Batch::new();
    disable_rehearsal(&batch);
    let later = batch.fixture.state.join("other");
    fs::create_dir_all(&later).unwrap();
    for name in FILES {
        let path = later.join(name);
        fs::create_dir(&path).unwrap();
        for action in ["publish", "resume"] {
            let stopped = batch.refusal(action, "live,other");
            assert_eq!(stopped["category"], "state_conflict", "{stopped}");
            assert!(stopped.to_string().contains(name), "{stopped}");
            assert!(path.is_dir());
            assert!(!batch.fixture.state.join("live").exists());
        }
        fs::remove_dir(path).unwrap();
    }
    // Same available endpoints and CLI after restoring the directory.
    batch.command("publish", "live,other").assert().success();
    assert!(batch.requests.load(Ordering::SeqCst) > 0);
    assert!(batch.fixture.live_requests.load(Ordering::SeqCst) > 0);
}

#[test]
#[serial]
fn preflight_leads_with_the_unusable_state_directory() {
    let f = RehearsalFixture::new();
    fs::write(&f.state, b"preserve this file").unwrap();
    for flag in [None, Some("--preflight-only")] {
        let result = f
            .live_command("preflight")
            .args(flag)
            .timeout(Duration::from_secs(12))
            .assert()
            .code(1);
        let out = result.get_output();
        assert!(out.stdout.is_empty());
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err.lines().next().unwrap_or_default();
        assert!(first.contains("cannot resolve state directory"), "{err}");
        assert!(first.contains(f.state.to_str().unwrap()), "{err}");
        assert!(!err.contains("--preflight-only"), "{err}");
        assert_eq!(fs::read(&f.state).unwrap(), b"preserve this file");
    }
    assert_eq!(f.live_requests.load(Ordering::SeqCst), 0);
    assert!(!f.calls.exists());
}

#[cfg(unix)]
#[test]
#[serial]
fn broken_evidence_is_never_fresh_and_the_link_is_preserved() {
    use std::os::unix::fs::symlink;
    for name in FILES {
        let f = RehearsalFixture::new();
        fs::create_dir_all(&f.state).unwrap();
        let path = f.state.join(name);
        let missing = f.workspace.path().join("lost");
        symlink(&missing, &path).unwrap();
        for action in ["status", "resume", "publish", "preflight", "rehearse"] {
            let mut command = if action == "rehearse" {
                f.rehearse()
            } else {
                let mut command = f.live_command(action);
                if action == "status" {
                    command.arg("--durable");
                }
                command.args(["--format", "json"]);
                command
            };
            let out = command.timeout(Duration::from_secs(15)).assert().failure();
            let out = out.get_output();
            assert_eq!(out.status.code(), Some(1), "{action}: {out:?}");
            assert!(out.stdout.is_empty(), "{action}: {out:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(name),
                "{action}: {out:?}"
            );
            if action == "preflight" {
                let err = String::from_utf8_lossy(&out.stderr);
                assert!(err.contains("use --preflight-only"), "{err}");
                assert!(!err.contains("Common blockers to check"), "{err}");
            }
            if matches!(action, "resume" | "publish") {
                let report: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
                assert_eq!(report["category"], "state_conflict");
                assert_eq!(report["next_action"]["kind"], "stop_and_investigate");
                let safe = if action == "resume" {
                    "safe_to_resume"
                } else {
                    "safe_to_rerun"
                };
                assert_eq!(report[safe]["value"], false);
            }
            assert_eq!(fs::read_link(&path).unwrap(), missing);
            assert!(!missing.exists());
            for other in FILES.into_iter().filter(|f| *f != name) {
                assert!(!f.state.join(other).exists(), "{action} created {other}");
            }
            assert_eq!(f.live_requests.load(Ordering::SeqCst), 0);
            assert_eq!(f.staging_requests.load(Ordering::SeqCst), 0);
            assert!(!f.calls.exists());
        }

        if matches!(name, "state.json" | "events.jsonl") {
            let watch = f
                .live_command("status")
                .args(["--watch", "--format", "json"])
                .timeout(Duration::from_secs(10))
                .assert()
                .failure();
            assert_eq!(watch.get_output().status.code(), Some(1));
            assert!(String::from_utf8_lossy(&watch.get_output().stderr).contains(name));
        }

        // A standalone assessment has a separate journal and cannot grant
        // permission to write through the disconnected entry.
        f.live_command("preflight")
            .args(["--preflight-only", "--policy", "fast"])
            .timeout(Duration::from_secs(15))
            .assert()
            .success();
        assert!(f.live_requests.load(Ordering::SeqCst) > 0);
        assert_eq!(fs::read_link(path).unwrap(), missing);
        assert!(!missing.exists());
    }
}

#[cfg(unix)]
#[test]
#[serial]
fn lost_later_directory_blocks_the_batch_until_the_original_target_is_available() {
    let batch = Batch::new();
    disable_rehearsal(&batch);
    let state = &batch.fixture.state;
    fs::create_dir_all(state).unwrap();
    let later = state.join("other");
    let target = batch.fixture.workspace.path().join("relocated");
    std::os::unix::fs::symlink(&target, &later).unwrap();

    for action in ["publish", "resume"] {
        let stopped = batch.refusal(action, "live,other");
        assert_eq!(stopped["category"], "state_conflict");
        assert!(stopped.to_string().contains("other"), "{stopped}");
        assert!(!state.join("live").exists() && !target.exists());
        assert_eq!(fs::read_link(&later).unwrap(), target);
    }

    // This is the same link, now resolvable, alongside a genuinely new target.
    fs::create_dir(&target).unwrap();
    batch.command("publish", "live,other").assert().success();
    assert!(batch.fixture.live_requests.load(Ordering::SeqCst) > 0);
    assert!(batch.requests.load(Ordering::SeqCst) > 0);
    assert_eq!(fs::read_link(later).unwrap(), target);
    assert!(target.join("receipt.json").is_file());
    assert!(state.join("live/receipt.json").is_file());
}

#[cfg(unix)]
#[test]
#[serial]
fn missing_ancestor_never_recommends_starting_a_fresh_run() {
    let mut f = RehearsalFixture::new();
    let missing = f.workspace.path().join("lost");
    let link = f.state.clone();
    std::os::unix::fs::symlink(&missing, &link).unwrap();
    for path in [link.join(""), link.join("nested/target")] {
        f.state = path;
        for (action, flag) in [
            ("resume", None),
            ("status", Some("--durable")),
            ("preflight", None),
            ("preflight", Some("--preflight-only")),
        ] {
            let result = f
                .live_command(action)
                .args(flag)
                .timeout(Duration::from_secs(12))
                .args(["--format", "json"])
                .assert()
                .failure();
            let out = result.get_output();
            assert_eq!(out.status.code(), Some(1));
            assert!(out.stdout.is_empty());
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains("cannot resolve state directory")
                    && err.contains(link.to_str().unwrap())
                    && err.contains("Preserve the original run"),
                "{err}"
            );
            assert!(
                !err.contains("nothing to resume")
                    && !err.contains("no_state")
                    && !err.contains("--preflight-only"),
                "{err}"
            );
            assert_eq!(fs::read_link(&link).unwrap(), missing);
            assert!(!missing.exists());
        }
    }
    assert_eq!(f.live_requests.load(Ordering::SeqCst), 0);
    assert!(!f.calls.exists());

    // Restore the directory behind the same link. A new child is a valid
    // destination for both a shared journal and a standalone audit.
    fs::create_dir(&missing).unwrap();
    f.state = link.join("new");
    for flag in [None, Some("--preflight-only")] {
        f.live_command("preflight")
            .args(flag)
            .args(["--policy", "fast"])
            .timeout(Duration::from_secs(15))
            .assert()
            .success();
    }
    let target = missing.join("new");
    assert!(target.join("events.jsonl").is_file());
    let audits = shipper_core::state::events::preflight_only_events_paths(&target).unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(fs::read_link(link).unwrap(), missing);
}

//! A batch can fail before the first live target or stop between targets.
//! Observe the independent Cargo ledger, registry traffic and retained files.

use super::*;
use serde_json::Value;

#[path = "retained_files.rs"]
mod retained_files;

struct Batch {
    fixture: RehearsalFixture,
    second: String,
    requests: Arc<AtomicUsize>,
    webhook: String,
    deliveries: Arc<AtomicUsize>,
    stops: [std::sync::mpsc::Sender<()>; 2],
}

impl Drop for Batch {
    fn drop(&mut self) {
        for stop in &self.stops {
            let _ = stop.send(());
        }
    }
}

impl Batch {
    fn new() -> Self {
        let fixture = RehearsalFixture::new();
        let (second, stop, requests) = spawn_counting_registry(200);
        let (webhook, stop_webhook, deliveries) = spawn_counting_registry(200);
        let file = fixture.workspace.path().join(".shipper.toml");
        let mut data = fs::read_to_string(&file).unwrap();
        for (name, url) in [("live", &fixture.live), ("other", &second)] {
            data.push_str(&format!(
                "\n[[registries.registries]]\nname = \"{name}\"\napi_base = \"{url}\"\nindex_base = \"{url}\"\n"
            ));
        }
        fs::write(file, data).unwrap();
        Self {
            fixture,
            second,
            requests,
            webhook,
            deliveries,
            stops: [stop, stop_webhook],
        }
    }

    fn prepare(&self, name: &str) -> PathBuf {
        let f = &self.fixture;
        let dir = f.state.join(name);
        fs::create_dir_all(&dir).unwrap();
        let path = f.workspace.path().join(".shipper.toml");
        let original = fs::read_to_string(&path).unwrap();
        let catalog = &original[original.find("[[registries.registries]]").unwrap()..];
        let url = if name == "live" {
            &f.live
        } else {
            &self.second
        };
        fs::write(&path, format!(
            "[registry]\nname = \"{name}\"\napi_base = \"{url}\"\nindex_base = \"{url}\"\n\n{catalog}"
        )).unwrap();
        f.rehearse().assert().success();
        fs::write(&path, original).unwrap();
        for file in ["events.jsonl", "rehearsal.json"] {
            fs::rename(f.state.join(file), dir.join(file)).unwrap();
        }
        dir
    }

    fn command(&self, action: &str, selection: &str) -> Command {
        let mut cmd = loopback_shipper_cmd();
        cmd.current_dir(self.fixture.workspace.path())
            .timeout(Duration::from_secs(20))
            .args([
                action,
                "--allow-dirty",
                "--skip-ownership-check",
                "--verify-mode",
                "none",
                "--no-readiness",
                "--format",
                "json",
                "--registries",
                selection,
            ])
            .arg("--webhook-url")
            .arg(&self.webhook)
            .arg("--state-dir")
            .arg(&self.fixture.state)
            .env("SHIPPER_CARGO_BIN", &self.fixture.cargo)
            .env("SHIPPER_FAKE_CARGO_LOG", &self.fixture.calls);
        cmd
    }

    // Partial failures must preserve even the preceding run's delivery records.
    fn delivery_files(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
        for name in ["", "live", "other", "rehearsal"] {
            let dir = self.fixture.state.join(name);
            if dir.try_exists().unwrap() {
                for entry in fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.to_string_lossy().ends_with(".delivery.json") {
                        files.insert(path.clone(), fs::read(path).unwrap());
                    }
                }
            }
        }
        files
    }

    fn refusal(&self, action: &str, targets: &str) -> Value {
        let ledger = fs::read(&self.fixture.calls).unwrap_or_default();
        let hits = || {
            (
                self.fixture.live_requests.load(Ordering::SeqCst),
                self.requests.load(Ordering::SeqCst),
                self.deliveries.load(Ordering::SeqCst),
                self.fixture.staging_requests.load(Ordering::SeqCst),
            )
        };
        let before = hits();
        let deliveries = self.delivery_files();
        let stopped = self.command(action, targets).assert().failure();
        let output = stopped.get_output();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["command"], action);
        assert_eq!(hits(), before);
        assert_eq!(self.delivery_files(), deliveries);
        assert_eq!(fs::read(&self.fixture.calls).unwrap_or_default(), ledger);
        error
    }
}

#[test]
#[serial]
fn rehearsal_batch_refuses_staging_and_missing_later_proof_before_first_target() {
    let batch = Batch::new();
    let first = batch.prepare("live");
    let journal = fs::read(first.join("events.jsonl")).unwrap();
    let receipt = fs::read(first.join("rehearsal.json")).unwrap();
    for (selection, expected) in [
        ("live,rehearsal", "every live Cargo target"),
        ("live,other", "no rehearsal receipt"),
    ] {
        for action in ["publish", "resume"] {
            let error = batch.refusal(action, selection);
            assert_eq!(error["category"], "state_conflict", "{error}");
            assert!(
                error["detail"].as_str().unwrap().contains(expected),
                "{error}"
            );
            assert!(!first.join("state.json").exists());
            assert_eq!(fs::read(first.join("events.jsonl")).unwrap(), journal);
            assert_eq!(fs::read(first.join("rehearsal.json")).unwrap(), receipt);
        }
    }
}

#[test]
#[serial]
fn rehearsal_batch_cleanup_hold_wins_in_either_order() {
    let batch = Batch::new();
    for later in ["rehearsal", "other"] {
        let held = batch.fixture.state.join(later);
        fs::create_dir_all(&held).unwrap();
        let history = held.join("events.jsonl");
        let event = serde_json::json!({
            "timestamp": "2026-10-29T00:00:00Z", "package": "held@0.1.0",
            "event_type": {"type": "package_cleanup_incomplete", "message": "cleanup not confirmed"}
        });
        fs::write(&history, format!("{event}\n")).unwrap();
        for selection in [format!("live,{later}"), format!("{later},live")] {
            for action in ["publish", "resume"] {
                let error = batch.refusal(action, &selection);
                assert_eq!(error["category"], "cleanup_incomplete", "{error}");
                assert_eq!(error["next_action"]["kind"], "stop_and_investigate");
                assert_eq!(error["evidence"][0], history.display().to_string());
                assert_eq!(fs::read_to_string(&history).unwrap(), format!("{event}\n"));
            }
        }
    }
}

#[test]
#[serial]
fn rehearsal_batch_reports_unreadable_projection_without_echoing_it() {
    let batch = Batch::new();
    batch.prepare("live");
    let other = batch.fixture.state.join("other");
    fs::create_dir_all(&other).unwrap();
    let state = other.join("state.json");
    fs::write(&state, "PRIVATE_MARKER").unwrap();
    for action in ["publish", "resume"] {
        let error = batch.refusal(action, "live,other");
        assert_eq!(error["category"], "state_conflict");
        assert!(
            error["summary"].as_str().unwrap().contains("retained"),
            "{error}"
        );
        assert!(!error.to_string().contains("PRIVATE_MARKER"));
        assert_eq!(error["evidence"][0], state.display().to_string());
    }
}

#[test]
#[serial]
fn rehearsal_batch_resume_rechecks_each_target_without_repeating_uploads() {
    let batch = Batch::new();
    let first = batch.prepare("live");
    let other = batch.prepare("other");
    let success = batch.command("publish", "live,other").assert().success();
    assert!(success.get_output().stderr.is_empty());
    assert!(first.join("receipt.json").exists());
    assert!(other.join("receipt.json").exists());
    assert_eq!(batch.fixture.live_requests.load(Ordering::SeqCst), 3);
    assert_eq!(batch.requests.load(Ordering::SeqCst), 3);
    assert!(batch.deliveries.load(Ordering::SeqCst) >= 2);
    assert_eq!(batch.delivery_files().len(), 2);
    let before = fs::read(&batch.fixture.calls).unwrap();
    let state = fs::read(first.join("state.json")).unwrap();
    let events = fs::read(first.join("events.jsonl")).unwrap();
    let proof = other.join("rehearsal.json");
    fs::rename(&proof, other.join("saved-proof")).unwrap();
    let stopped = batch.refusal("resume", "live,other");
    assert_eq!(stopped["safe_to_resume"]["value"], false);
    assert_eq!(stopped["category"], "state_conflict");
    assert!(
        stopped["detail"]
            .as_str()
            .unwrap()
            .contains("no rehearsal receipt"),
        "{stopped}"
    );
    assert_eq!(fs::read(first.join("state.json")).unwrap(), state);
    assert_eq!(fs::read(first.join("events.jsonl")).unwrap(), events);
    fs::rename(other.join("saved-proof"), proof).unwrap();
    let delivered = batch.deliveries.load(Ordering::SeqCst);
    let resumed = batch.command("resume", "live,other").assert().success();
    assert!(resumed.get_output().stderr.is_empty());
    let documents = serde_json::Deserializer::from_slice(&resumed.get_output().stdout)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(documents.len(), 2);
    assert!(batch.deliveries.load(Ordering::SeqCst) > delivered);
    assert_eq!(batch.delivery_files().len(), 4);
    assert_eq!(fs::read(&batch.fixture.calls).unwrap(), before);
}

#[test]
#[serial]
fn rehearsal_refusal_never_opens_a_delivery_run() {
    let batch = Batch::new();
    let f = &batch.fixture;
    let command = |action: &str| {
        let mut command = f.live_command(action);
        command
            .args(["--quiet", "--format=json", "--webhook-url", &batch.webhook])
            .timeout(Duration::from_secs(20));
        command
    };
    for (i, action) in ["publish", "resume"].into_iter().enumerate() {
        let calls = fs::read(&f.calls).unwrap_or_default();
        let live_hits = f.live_requests.load(Ordering::SeqCst);
        let files = batch.delivery_files();
        let delivered = batch.deliveries.load(Ordering::SeqCst);
        let refused = command(action).assert().code(1);
        let output = refused.get_output();
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|e| {
            panic!("{action}: {e}\n{}", String::from_utf8_lossy(&output.stderr))
        });
        assert_eq!(error["category"], "state_conflict", "{error}");
        assert!(
            error["detail"]
                .as_str()
                .unwrap()
                .contains("no rehearsal receipt"),
            "{error}"
        );
        assert_eq!(batch.deliveries.load(Ordering::SeqCst), delivered);
        assert_eq!(batch.delivery_files(), files);
        assert_eq!(fs::read(&f.calls).unwrap_or_default(), calls);
        assert_eq!(f.live_requests.load(Ordering::SeqCst), live_hits);

        // Exercise the same command with valid proof. The first successful
        // publish establishes state so resume can reach the gate as well.
        let proof = f.state.join("rehearsal.json");
        let saved = f.state.join("saved-proof");
        if action == "publish" {
            f.assert_no_live_effects();
            f.rehearse().assert().success();
        } else {
            fs::rename(&saved, &proof).unwrap();
        }
        command(action).assert().success().stderr("");
        assert!(batch.deliveries.load(Ordering::SeqCst) > delivered);
        assert_eq!(batch.delivery_files().len(), i + 1);
        if action == "publish" {
            fs::rename(proof, saved).unwrap();
        }
    }
}

#[test]
#[serial]
fn closed_report_stops_the_batch_at_the_first_incomplete_document() {
    for action in ["publish", "resume"] {
        let batch = Batch::new();
        let first = batch.prepare("live");
        let second = batch.prepare("other");
        if action == "resume" {
            batch.command("publish", "live,other").assert().success();
        }
        let finishes = || {
            count_events_matching(&read_events(&first.join("events.jsonl")), |event| {
                event_type_matches(event, "ExecutionFinished")
            })
        };
        let before_first = finishes();
        let ledger = fs::read(&batch.fixture.calls).unwrap();
        let before = fs::read(second.join("events.jsonl")).unwrap();
        let other_hits = batch.requests.load(Ordering::SeqCst);
        let error = super::output::closed_output(&batch.command(action, "live,other"), false);
        let report: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(report["category"], "report_failed", "{report}");
        assert_eq!(report["command"], action);
        assert!(
            report["detail"].as_str().unwrap().contains("live"),
            "{report}"
        );
        assert!(first.join("receipt.json").is_file());
        assert_eq!(finishes(), before_first + 1);
        assert_eq!(fs::read(&batch.fixture.calls).unwrap(), ledger);
        assert_eq!(before, fs::read(second.join("events.jsonl")).unwrap());
        assert_eq!(other_hits, batch.requests.load(Ordering::SeqCst));
    }
}

#[test]
#[serial]
fn closed_report_heading_stops_before_the_first_human_target() {
    let batch = Batch::new();
    let first = batch.prepare("live");
    let second = batch.prepare("other");
    let mut cmd = loopback_shipper_cmd();
    cmd.current_dir(batch.fixture.workspace.path())
        .args([
            "publish",
            "--allow-dirty",
            "--skip-ownership-check",
            "--no-readiness",
            "--verify-mode",
            "none",
            "--registries",
            "live,other",
        ])
        .arg("--state-dir")
        .arg(&batch.fixture.state)
        .env("SHIPPER_CARGO_BIN", &batch.fixture.cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &batch.fixture.calls);
    let calls = fs::read(&batch.fixture.calls).unwrap();
    let error = super::output::closed_output(&cmd, false);
    assert!(error.contains("before starting 'live'"), "{error}");
    assert!(!first.join("receipt.json").exists());
    assert!(!second.join("receipt.json").exists());
    assert_eq!(batch.fixture.live_requests.load(Ordering::SeqCst), 0);
    assert_eq!(batch.requests.load(Ordering::SeqCst), 0);
    assert_eq!(calls, fs::read(&batch.fixture.calls).unwrap());
}

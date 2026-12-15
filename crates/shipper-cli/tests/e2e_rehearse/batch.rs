//! A batch can fail before the first live target or stop between targets.
//! Observe the independent Cargo ledger, registry traffic and retained files.

use super::*;
use serde_json::Value;

struct Batch {
    fixture: RehearsalFixture,
    second: String,
    requests: Arc<AtomicUsize>,
    stop: std::sync::mpsc::Sender<()>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

impl Batch {
    fn new() -> Self {
        let fixture = RehearsalFixture::new();
        let (second, stop, requests) = spawn_counting_registry(200);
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
            stop,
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
            .arg("--state-dir")
            .arg(&self.fixture.state)
            .env("SHIPPER_CARGO_BIN", &self.fixture.cargo)
            .env("SHIPPER_FAKE_CARGO_LOG", &self.fixture.calls);
        cmd
    }

    fn refusal(&self, action: &str, targets: &str) -> Value {
        let ledger = fs::read(&self.fixture.calls).unwrap_or_default();
        let hits = || {
            (
                self.fixture.live_requests.load(Ordering::SeqCst),
                self.requests.load(Ordering::SeqCst),
                self.fixture.staging_requests.load(Ordering::SeqCst),
            )
        };
        let before = hits();
        let stopped = self.command(action, targets).assert().failure();
        let output = stopped.get_output();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["command"], action);
        assert_eq!(hits(), before);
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
    let before = fs::read(&batch.fixture.calls).unwrap();
    let state = fs::read(first.join("state.json")).unwrap();
    let events = fs::read(first.join("events.jsonl")).unwrap();
    let proof = other.join("rehearsal.json");
    fs::rename(&proof, other.join("saved-proof")).unwrap();
    let stopped = batch.refusal("resume", "live,other");
    assert_eq!(stopped["safe_to_resume"]["value"], false);
    assert_eq!(fs::read(first.join("state.json")).unwrap(), state);
    assert_eq!(fs::read(first.join("events.jsonl")).unwrap(), events);
    fs::rename(other.join("saved-proof"), proof).unwrap();
    let resumed = batch.command("resume", "live,other").assert().success();
    assert!(resumed.get_output().stderr.is_empty());
    let documents = serde_json::Deserializer::from_slice(&resumed.get_output().stdout)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(documents.len(), 2);
    assert_eq!(fs::read(&batch.fixture.calls).unwrap(), before);
}

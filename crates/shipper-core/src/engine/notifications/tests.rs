use super::*;
use serde_json::Value;
use std::sync::mpsc;

const LIMIT: Duration = Duration::from_secs(10);

fn config() -> WebhookConfig {
    WebhookConfig {
        url: "https://user:password@hooks.invalid/secret?token=value".into(),
        secret: Some("signing-key".into()),
        ..Default::default()
    }
}

fn event(num: usize) -> WebhookEvent {
    WebhookEvent::PublishSucceeded {
        plan_id: "release".into(),
        package_name: format!("crate-{num}"),
        package_version: "0.1.0".into(),
        duration_ms: 1,
    }
}

fn report(dir: &Path) -> Value {
    let mut files = std::fs::read_dir(dir).unwrap();
    let entry = files.next().expect("run report").unwrap();
    assert!(files.next().is_none());
    let text = std::fs::read_to_string(entry.path()).unwrap();
    for forbidden in [
        "password",
        "hooks.invalid",
        "secret",
        "token",
        "signing-key",
        "private-error",
    ] {
        assert!(!text.contains(forbidden));
    }
    serde_json::from_str(&text).unwrap()
}

#[test]
#[serial_test::serial]
fn burst_is_bounded_and_late_acknowledgments_cannot_rewrite_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let hold = gate.clone();
    let (started, observed) = mpsc::channel();
    let run = Run::with_notifier(
        &config(),
        "release",
        dir.path(),
        Arc::new(move |_, payload| {
            started.send(payload.package.clone()).unwrap();
            let (_guard, result) = hold
                .1
                .wait_timeout_while(hold.0.lock().unwrap(), LIMIT, |open| !*open)
                .unwrap();
            assert!(!result.timed_out());
            Ok(())
        }),
    );
    let sender = run.sender.clone();
    let shared = sender.0.as_ref().unwrap();
    for i in 0..WORKERS {
        sender.send(event(i));
        assert_eq!(
            observed.recv_timeout(LIMIT).unwrap(),
            Some(format!("crate-{i}"))
        );
    }
    for i in WORKERS..10_000 {
        sender.send(event(i));
    }
    assert_eq!(shared.lock().queue.len(), CAPACITY);
    let before = Instant::now();
    drop(run);
    let elapsed = before.elapsed();
    assert!(elapsed >= DRAIN && elapsed < DRAIN * 5, "{elapsed:?}");
    let at_exit = report(dir.path());
    assert_eq!(at_exit["deadline_expired"], true);
    assert_eq!(at_exit["workers"], WORKERS);
    let totals = &at_exit["total"];
    assert_eq!(totals["offered"], 10_000);
    assert_eq!(totals["accepted"], CAPACITY + WORKERS);
    assert_eq!(totals["attempted"], WORKERS);
    assert_eq!(totals["unknown"], WORKERS);
    assert_eq!(totals["dropped"], 10_000 - WORKERS);
    assert_eq!(totals["failed"], 0);
    assert_eq!(totals["acknowledged"], 0);
    assert_eq!(at_exit["by_event"]["publish_succeeded"], *totals);
    for i in 0..WORKERS {
        let entry = &at_exit["recent_attempts"][i];
        assert_eq!(entry["outcome"], "unknown");
        assert_eq!(entry["offer"], i + 1);
        assert_eq!(entry["package"], format!("crate-{i}"));
    }
    sender.send(event(10_000));
    assert!(shared.lock().queue.is_empty());
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    let (state, outcome) = shared
        .changed
        .wait_timeout_while(shared.lock(), LIMIT, |s| s.finished_workers != WORKERS)
        .unwrap();
    assert!(!outcome.timed_out());
    assert_eq!(state.summary.total.offered, 10_000);
    assert_eq!(state.summary.total.acknowledged, 0);
    assert!(observed.try_recv().is_err());
    assert_eq!(webhook::active_test_deliveries(), 0);
    assert_eq!(at_exit, report(dir.path()));
}

#[test]
#[serial_test::serial]
fn recent_attempts_are_bounded_and_correlated_even_after_rollover() {
    let dir = tempfile::tempdir().unwrap();
    let (sent, observed) = mpsc::channel();
    let run = Run::with_notifier(
        &config(),
        "release",
        dir.path(),
        Arc::new(move |_, payload| {
            sent.send(()).unwrap();
            if payload.package.as_deref() == Some("crate-100") {
                anyhow::bail!("private-error")
            }
            Ok(())
        }),
    );
    for i in 1..=100 {
        run.sender.send(event(i));
        observed.recv_timeout(LIMIT).unwrap();
    }
    drop(run);
    assert_eq!(webhook::active_test_deliveries(), 0);
    let saved = report(dir.path());
    assert_eq!(saved["deadline_expired"], false);
    assert_eq!(saved["total"]["acknowledged"], 99);
    assert_eq!(saved["total"]["failed"], 1);
    let trace = saved["recent_attempts"].as_array().unwrap();
    assert_eq!(trace.len(), RECENT);
    assert_eq!(trace[0]["offer"], 101 - RECENT);
    assert_eq!(trace[0]["outcome"], "acknowledged");
    assert_eq!(trace[RECENT - 1]["package"], "crate-100");
    assert_eq!(trace[RECENT - 1]["outcome"], "failed");
}

#[test]
#[serial_test::serial]
fn process_cap_includes_late_workers_and_one_shot_calls() {
    let dir = tempfile::tempdir().unwrap();
    let mut permits = Vec::new();
    let (sent, observed) = mpsc::channel();
    while webhook::spawn_bounded({
        let send = sent.clone();
        move |permit| {
            send.send(permit).unwrap();
        }
    }) {
        permits.push(observed.recv_timeout(LIMIT).unwrap());
        assert!(permits.len() <= 16);
    }
    assert_eq!(permits.len(), 16);
    let run = Run::with_notifier(
        &config(),
        "release",
        dir.path(),
        Arc::new(|_, _| panic!("should not dispatch")),
    );
    run.sender.send(event(0));
    drop(run);
    drop(permits);
    assert_eq!(webhook::active_test_deliveries(), 0);
    let saved = report(dir.path());
    assert_eq!(saved["workers"], 0);
    assert_eq!(saved["total"]["accepted"], 0);
    assert_eq!(saved["total"]["attempted"], 0);
    assert_eq!(saved["total"]["dropped"], 1);
    assert_eq!(saved["deadline_expired"], false);
}

#[test]
#[serial_test::serial]
fn warning_returns_to_reporter_after_lock_release_and_preserves_controlled_error() {
    use crate::lock::LockFile;

    struct Warnings<'a> {
        dir: &'a Path,
        suppress: bool,
        messages: Vec<String>,
    }
    impl crate::engine::Reporter for Warnings<'_> {
        fn info(&mut self, _: &str) {}
        fn error(&mut self, _: &str) {}
        fn suppress_webhook_warnings(&self) -> bool {
            self.suppress
        }
        fn warn(&mut self, msg: &str) {
            let _owner =
                LockFile::acquire(self.dir, None).expect("reporter may re-enter after the drain");
            self.messages.push(msg.into());
        }
    }
    for suppress in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let owner = LockFile::acquire(dir.path(), None).unwrap();
        let mut reporter = Warnings {
            dir: dir.path(),
            suppress,
            messages: vec![],
        };
        let run = Run::with_notifier(
            &config(),
            "release",
            dir.path(),
            Arc::new(|_, _| anyhow::bail!("private-error")),
        );
        let outcome: Result<()> = run.execute(owner, &mut reporter, |_, sender| {
            assert!(LockFile::acquire(dir.path(), None).is_err());
            sender.send(event(1));
            anyhow::bail!("controlled stop")
        });
        assert_eq!(outcome.unwrap_err().to_string(), "controlled stop");
        assert_eq!(reporter.messages.len(), usize::from(!suppress));
        if !suppress {
            assert!(reporter.messages[0].contains("1 failed"));
            assert!(!reporter.messages[0].contains("private-error"));
        }
        assert_eq!(webhook::active_test_deliveries(), 0);
        let paths = std::fs::read_dir(dir.path()).unwrap();
        assert_eq!(
            paths
                .flatten()
                .filter(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".delivery.json"))
                .count(),
            1
        );
    }
}

#[test]
#[serial_test::serial]
fn unwind_drains_while_the_invocation_still_owns_the_directory() {
    use crate::lock::LockFile;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct Silent;
    impl crate::engine::Reporter for Silent {
        fn info(&mut self, _: &str) {}
        fn error(&mut self, _: &str) {}
        fn warn(&mut self, _: &str) {}
    }

    let dir = tempfile::tempdir().unwrap();
    let owner = LockFile::acquire(dir.path(), None).unwrap();
    let path = dir.path().to_owned();
    let (checked, result) = mpsc::channel();
    let (handle, waiter) = mpsc::channel::<Arc<Shared>>();
    let waiter = Mutex::new(waiter);
    let run = Run::with_notifier(
        &config(),
        "release",
        dir.path(),
        Arc::new(move |_, _| {
            let shared = waiter.lock().unwrap().recv_timeout(LIMIT).unwrap();
            // Probe only after the publisher has unwound into the fallback drain.
            let (state, wait) = shared
                .changed
                .wait_timeout_while(shared.lock(), LIMIT, |s| s.stop_by.is_none())
                .unwrap();
            assert!(!wait.timed_out());
            drop(state);
            checked
                .send(LockFile::acquire(&path, None).is_err())
                .unwrap();
            Ok(())
        }),
    );
    handle.send(run.sender.0.as_ref().unwrap().clone()).unwrap();
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        let _: Result<()> = run.execute(owner, &mut Silent, |_, sender| {
            sender.send(event(0));
            panic!("embedding caller panicked")
        });
    }));
    assert!(unwound.is_err());
    assert!(
        result.recv_timeout(LIMIT).unwrap(),
        "directory became available during drain"
    );
    let _next = LockFile::acquire(dir.path(), None).expect("available after unwind");
}

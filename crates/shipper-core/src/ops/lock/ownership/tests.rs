use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier};
use std::time::Instant;

use tempfile::tempdir;

use super::*;

fn bytes(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read retained bytes")
}

#[test]
fn cleanup_reservation_preserves_a_replaced_record_and_holds_until_drop() {
    let dir = tempdir().unwrap();
    let other = tempdir().unwrap();
    let path = lock_path(dir.path(), Some(other.path()));
    fs::write(&path, b"unknown predecessor").unwrap();
    let mut reservation = CleanupReservation::acquire(dir.path(), dir.path(), true).unwrap();
    assert!(reservation.has_predecessor());
    assert_eq!(bytes(&path), b"unknown predecessor");
    fs::write(&path, b"replacement").unwrap();
    assert!(reservation.finish().is_err());
    assert_eq!(bytes(&path), b"replacement");
    drop(reservation);
    let mut fresh = CleanupReservation::acquire(dir.path(), dir.path(), true).unwrap();
    fresh.finish().unwrap();
    assert!(!fresh.has_predecessor());
    assert!(!path.exists());
    assert!(LockFile::acquire(dir.path(), Some(dir.path())).is_err());
    drop(fresh);
    drop(LockFile::acquire(dir.path(), Some(dir.path())).unwrap());
}

fn duplicate_ownership(record: &serde_json::Value) -> Vec<u8> {
    let mut base = record.clone();
    base.as_object_mut().unwrap().remove("ownership");
    let mut json = serde_json::to_string(&base).unwrap();
    assert_eq!(json.pop(), Some('}'));
    json.push_str(r#", "ownership": {"protocol": 99}, "ownership": {"owner": false}}"#);
    json.into_bytes()
}

#[test]
#[serial_test::serial]
fn released_handle_cannot_mutate_or_release_its_successor() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let first = LockFile::acquire(directory.path(), None).unwrap();
    first.set_plan_id("first").unwrap();
    first.release().unwrap();
    let second = LockFile::acquire(directory.path(), None).unwrap();
    second.set_plan_id("second").unwrap();
    let retained = bytes(&path);

    assert!(first.set_plan_id("stale-first").is_err());
    assert!(first.read_owned_record().is_err());
    first.release().unwrap();
    drop(first);
    assert_eq!(bytes(&path), retained);
    assert_eq!(
        second.read_owned_record().unwrap().info.plan_id.as_deref(),
        Some("second")
    );
    for force in [false, true] {
        assert!(
            LockFile::acquire_with_timeout_and_force(directory.path(), None, Duration::ZERO, force)
                .is_err()
        );
        assert_eq!(bytes(&path), retained);
    }
    second.release().unwrap();
    let third = LockFile::acquire(directory.path(), None).unwrap();
    assert!(guard_path(&path).exists(), "sidecar is never unlinked");
    drop(third);
    assert!(guard_path(&path).exists());
}

#[cfg(unix)]
fn duplicate_guards(guards: &DirectoryGuards) -> Vec<File> {
    guards
        .legacy
        .iter()
        .chain(std::iter::once(&guards.directory))
        .map(|guard| guard.file.as_ref().unwrap().try_clone().unwrap())
        .collect()
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn inherited_descriptor_does_not_extend_released_or_dropped_owner() {
    for explicit_release in [false, true] {
        let directory = tempdir().unwrap();
        let root = directory.path().join("workspace");
        let first = LockFile::acquire(directory.path(), Some(&root)).unwrap();
        // Test-only duplication models a forked child's brief pre-exec
        // inheritance. Production never clones its OsGuard or exposes File.
        let inherited = duplicate_guards(&first.owned.lock().unwrap().as_ref().unwrap().guards);
        if explicit_release {
            first.release().unwrap();
        }
        drop(first);
        let second = LockFile::acquire(directory.path(), Some(&root)).unwrap();
        second.set_plan_id("successor").unwrap();
        let path = lock_path(directory.path(), Some(&root));
        let retained = bytes(&path);
        drop(inherited);
        assert_eq!(bytes(&path), retained);
        assert!(
            LockFile::acquire_with_timeout_and_force(directory.path(), None, Duration::ZERO, true)
                .is_err()
        );
        second.release().unwrap();
        drop(LockFile::acquire(directory.path(), Some(&root)).unwrap());
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn inherited_descriptor_does_not_extend_dropped_unclaimed_reservation() {
    let directory = tempdir().unwrap();
    let root = directory.path().join("workspace");
    let reservation =
        LockReservation::acquire(directory.path(), Some(&root), Duration::ZERO, false).unwrap();
    let inherited = duplicate_guards(&reservation.guards);
    drop(reservation);
    let successor = LockFile::acquire(directory.path(), Some(&root)).unwrap();
    let path = lock_path(directory.path(), Some(&root));
    let retained = bytes(&path);
    drop(inherited);
    assert_eq!(bytes(&path), retained);
    assert!(LockFile::acquire(directory.path(), None).is_err());
    successor.release().unwrap();
    drop(LockFile::acquire(directory.path(), Some(&root)).unwrap());
}

#[test]
#[serial_test::serial]
fn owner_refuses_replaced_metadata_and_preserves_it_on_release() {
    let directory = tempdir().unwrap();
    let first = LockFile::acquire(directory.path(), None).unwrap();
    let path = lock_path(directory.path(), None);
    let mut foreign: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    foreign["ownership"]["owner"] = serde_json::Value::String("f".repeat(32));
    foreign["plan_id"] = serde_json::Value::String("foreign-record".into());
    let retained = serde_json::to_vec_pretty(&foreign).unwrap();
    fs::write(&path, &retained).unwrap();
    assert!(first.set_plan_id("stale").is_err());
    assert!(first.read_owned_record().is_err());
    first.release().unwrap();
    drop(first);
    assert_eq!(bytes(&path), retained);
}

#[test]
#[serial_test::serial]
fn unclaimed_reservation_preserves_predecessor_bytes_and_excludes_other_owners() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let retained = b" {\n  retained-but-corrupt predecessor\n } \n";
    fs::write(&path, retained).unwrap();
    let reservation =
        LockReservation::acquire(directory.path(), None, Duration::ZERO, true).unwrap();
    assert!(matches!(
        reservation.prior_contents(),
        LockContents::Corrupt
    ));
    assert_eq!(bytes(&path), retained);
    assert!(
        LockFile::acquire_with_timeout_and_force(directory.path(), None, Duration::ZERO, true)
            .is_err()
    );
    drop(reservation);
    assert_eq!(bytes(&path), retained);
    assert!(LockFile::acquire_with_timeout(directory.path(), None, Duration::ZERO).is_err());

    let reservation =
        LockReservation::acquire(directory.path(), None, Duration::ZERO, true).unwrap();
    let claimed = reservation.claim(Some("admitted-plan")).unwrap();
    assert_eq!(
        claimed.read_owned_record().unwrap().info.plan_id.as_deref(),
        Some("admitted-plan")
    );
    drop(claimed);
    assert!(!path.exists());
    assert!(guard_path(&path).exists());
}

#[test]
#[serial_test::serial]
fn missing_metadata_reservation_still_excludes_claimers_and_force() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let reservation =
        LockReservation::acquire(directory.path(), None, Duration::ZERO, false).unwrap();
    assert!(matches!(
        reservation.prior_contents(),
        LockContents::Missing
    ));
    assert!(!path.exists());
    assert!(LockFile::acquire(directory.path(), None).is_err());
    assert!(LockFile::acquire(directory.path(), Some(Path::new("another-workspace"))).is_err());
    assert!(
        LockFile::acquire_with_timeout_and_force(directory.path(), None, Duration::ZERO, true)
            .is_err()
    );
    drop(reservation);
    assert!(!path.exists());
    drop(LockFile::acquire(directory.path(), None).unwrap());
}

#[test]
#[serial_test::serial]
fn active_lock_reports_the_retained_utc_time_without_rewriting_metadata() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    for fraction in ["", ".100", ".001200", ".000001200"] {
        record["acquired_at"] = format!("2026-04-01T10:30:00{fraction}+02:00").into();
        let retained = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &retained).unwrap();
        let error = LockFile::acquire(directory.path(), None).unwrap_err();
        let expected = format!("since 2026-04-01 08:30:00{fraction} UTC");
        assert!(error.to_string().contains(&expected), "{error}");
        assert_eq!(bytes(&path), retained);
    }
    owner.release().unwrap();
}

#[test]
#[serial_test::serial]
fn live_os_ownership_ignores_old_and_future_metadata_even_with_force() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    for offset in [-365, 365] {
        let mut record: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
        record["acquired_at"] =
            serde_json::to_value(Timestamp::now() + jiff::SignedDuration::from_hours(24 * offset))
                .unwrap();
        let retained = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &retained).unwrap();
        for force in [false, true] {
            assert!(
                LockFile::acquire_with_timeout_and_force(
                    directory.path(),
                    None,
                    Duration::ZERO,
                    force
                )
                .is_err()
            );
            assert_eq!(bytes(&path), retained);
        }
    }
    owner.release().unwrap();
    assert!(guard_path(&path).exists());
}

#[test]
#[serial_test::serial]
fn known_protocol_orphan_is_recoverable_without_relying_on_age_or_pid() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    for offset in [-365, 365] {
        let owner = LockFile::acquire(directory.path(), None).unwrap();
        let mut record: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
        owner.release().unwrap();
        record["acquired_at"] =
            serde_json::to_value(Timestamp::now() + jiff::SignedDuration::from_hours(24 * offset))
                .unwrap();
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(
            LockFile::acquire(directory.path(), None).is_err(),
            "strict adapter preserves retained metadata"
        );
        let reservation =
            LockReservation::acquire(directory.path(), None, Duration::MAX, false).unwrap();
        assert!(matches!(
            reservation.prior_contents(),
            LockContents::Present(_)
        ));
        let successor = reservation.claim(None).unwrap();
        assert_ne!(
            serde_json::from_slice::<serde_json::Value>(&bytes(&path)).unwrap()["ownership"],
            record["ownership"]
        );
        drop(owner);
        assert!(LockFile::acquire(directory.path(), None).is_err());
        drop(successor);
    }
}

#[test]
#[serial_test::serial]
fn unknown_metadata_requires_explicit_force_and_is_preserved_on_refusal() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    let original: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    owner.release().unwrap();
    let mut foreign = original.clone();
    foreign["hostname"] = serde_json::Value::String(format!("{}-foreign", local_hostname()));
    let mut unknown_protocol = original.clone();
    unknown_protocol["ownership"]["protocol"] = serde_json::Value::String("future-protocol".into());
    unknown_protocol
        .as_object_mut()
        .unwrap()
        .remove("process_identity");
    let mut legacy = original;
    legacy.as_object_mut().unwrap().remove("ownership");
    legacy.as_object_mut().unwrap().remove("process_identity");
    for retained in [
        Vec::new(),
        b"{truncated".to_vec(),
        vec![0xff, 0xfe],
        serde_json::to_vec(&foreign).unwrap(),
        serde_json::to_vec(&unknown_protocol).unwrap(),
        serde_json::to_vec(&legacy).unwrap(),
    ] {
        fs::write(&path, &retained).unwrap();
        assert!(LockFile::acquire_with_timeout(directory.path(), None, Duration::ZERO).is_err());
        assert_eq!(bytes(&path), retained);
        let reservation =
            LockReservation::acquire(directory.path(), None, Duration::ZERO, true).unwrap();
        assert_eq!(bytes(&path), retained);
        drop(reservation);
        assert_eq!(bytes(&path), retained);
        drop(
            LockFile::acquire_with_timeout_and_force(directory.path(), None, Duration::ZERO, true)
                .unwrap(),
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn positively_live_legacy_holder_is_not_overridden_even_by_force() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    owner.release().unwrap();
    record.as_object_mut().unwrap().remove("ownership");
    for offset in [-365, 365] {
        record["acquired_at"] =
            serde_json::to_value(Timestamp::now() + jiff::SignedDuration::from_hours(24 * offset))
                .unwrap();
        let retained = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &retained).unwrap();
        for force in [false, true] {
            assert!(
                LockFile::acquire_with_timeout_and_force(
                    directory.path(),
                    None,
                    Duration::ZERO,
                    force
                )
                .is_err()
            );
            assert_eq!(bytes(&path), retained);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn malformed_ownership_extension_cannot_hide_a_positively_live_legacy_holder() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    owner.release().unwrap();
    record["acquired_at"] =
        serde_json::to_value(Timestamp::now() - jiff::SignedDuration::from_hours(24 * 365))
            .unwrap();
    let mut encodings = vec![duplicate_ownership(&record)];
    for extension in [
        serde_json::json!({"protocol": 99}),
        serde_json::json!({"protocol": OWNERSHIP_PROTOCOL, "owner": 99}),
        serde_json::json!("future ownership encoding"),
        serde_json::Value::Null,
    ] {
        record["ownership"] = extension;
        encodings.push(serde_json::to_vec(&record).unwrap());
    }
    for retained in encodings {
        fs::write(&path, &retained).unwrap();
        // The unsafe historical behavior must fail on permission to claim,
        // before a diagnostic-string assertion can stop the negative control.
        for force in [true, false] {
            let error = LockReservation::acquire(directory.path(), None, Duration::ZERO, force)
                .unwrap_err();
            assert!(error.to_string().contains("LiveLegacy"), "{error:#}");
            assert_eq!(bytes(&path), retained);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn malformed_ownership_extension_with_absent_or_unknown_holder_requires_force() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    let original: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    owner.release().unwrap();
    for known_absent in [false, true] {
        let mut record = original.clone();
        record["pid"] = serde_json::Value::from(u32::MAX);
        record["acquired_at"] =
            serde_json::to_value(Timestamp::now() - jiff::SignedDuration::from_hours(24 * 365))
                .unwrap();
        record["ownership"] = serde_json::json!({"protocol": 99});
        if !known_absent {
            record.as_object_mut().unwrap().remove("process_identity");
        }
        for retained in [
            serde_json::to_vec(&record).unwrap(),
            duplicate_ownership(&record),
        ] {
            fs::write(&path, &retained).unwrap();
            assert!(
                LockReservation::acquire(directory.path(), None, Duration::ZERO, false).is_err()
            );
            assert_eq!(bytes(&path), retained);
            let reservation =
                LockReservation::acquire(directory.path(), None, Duration::ZERO, true).unwrap();
            assert!(
                matches!(reservation.prior_contents(), LockContents::Present(_)),
                "additive fields must not erase a readable base identity"
            );
            assert_eq!(bytes(&path), retained);
            drop(reservation);
            assert_eq!(bytes(&path), retained);
            drop(
                LockFile::acquire_with_timeout_and_force(
                    directory.path(),
                    None,
                    Duration::ZERO,
                    true,
                )
                .unwrap(),
            );
        }
    }
}

#[test]
#[serial_test::serial]
fn duplicate_ownership_keeps_unknown_base_evidence_readable_on_every_platform() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    owner.release().unwrap();
    record.as_object_mut().unwrap().remove("process_identity");
    let retained = duplicate_ownership(&record);
    fs::write(&path, &retained).unwrap();
    let reservation =
        LockReservation::acquire(directory.path(), None, Duration::ZERO, true).unwrap();
    let LockContents::Present(base) = reservation.prior_contents() else {
        panic!("duplicate additive extension discarded the base evidence")
    };
    assert_eq!(base.info.pid, std::process::id());
    assert!(base.process_identity.is_none());
    drop(reservation);
    assert_eq!(bytes(&path), retained);
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn legacy_recovery_requires_local_scope_and_positive_absence() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let owner = LockFile::acquire(directory.path(), None).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&bytes(&path)).unwrap();
    owner.release().unwrap();
    record.as_object_mut().unwrap().remove("ownership");
    record["pid"] = serde_json::Value::from(u32::MAX);
    record["acquired_at"] =
        serde_json::to_value(Timestamp::now() - jiff::SignedDuration::from_hours(2)).unwrap();
    let mut foreign_scope = record.clone();
    foreign_scope["process_identity"]["pid_namespace"] =
        serde_json::Value::String("different-scope".into());
    let retained = serde_json::to_vec(&foreign_scope).unwrap();
    fs::write(&path, &retained).unwrap();
    assert!(LockFile::acquire_with_timeout(directory.path(), None, Duration::ZERO).is_err());
    assert_eq!(bytes(&path), retained);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    drop(LockFile::acquire_with_timeout(directory.path(), None, Duration::from_hours(1)).unwrap());
}

#[test]
#[serial_test::serial]
fn legacy_timeout_boundary_uses_nonnegative_age_strictly_greater_than_timeout() {
    let now = "2026-10-28T12:00:00Z".parse::<Timestamp>().unwrap();
    let timeout = Duration::from_mins(1);
    for (offset, expected) in [
        (-61, true),
        (-60, false),
        (-59, false),
        (0, false),
        (61, false),
    ] {
        let acquired = now + jiff::SignedDuration::from_secs(offset);
        assert_eq!(
            recovery_allowed(Predecessor::AbsentLegacy, acquired, now, timeout, false),
            expected
        );
        assert!(!recovery_allowed(
            Predecessor::LiveLegacy,
            acquired,
            now,
            Duration::ZERO,
            true
        ));
        assert!(!recovery_allowed(
            Predecessor::Unknown,
            acquired,
            now,
            Duration::ZERO,
            false
        ));
        assert!(recovery_allowed(
            Predecessor::Unknown,
            acquired,
            now,
            timeout,
            true
        ));
    }
    assert!(!recovery_allowed(
        Predecessor::AbsentLegacy,
        now - jiff::SignedDuration::from_hours(24 * 365),
        now,
        Duration::MAX,
        false
    ));
}

#[test]
#[serial_test::serial]
fn guard_io_failure_never_authorizes_metadata_replacement() {
    let directory = tempdir().unwrap();
    let path = lock_path(directory.path(), None);
    let retained = b"unknown predecessor";
    fs::write(&path, retained).unwrap();
    fs::create_dir(guard_path(&path)).unwrap();
    for force in [false, true] {
        assert!(
            LockFile::acquire_with_timeout_and_force(directory.path(), None, Duration::ZERO, force)
                .is_err()
        );
        assert_eq!(bytes(&path), retained);
    }
}

#[test]
#[serial_test::serial]
fn simultaneous_plan_updates_and_release_leave_no_stale_capability() {
    let directory = tempdir().unwrap();
    let first = Arc::new(LockFile::acquire(directory.path(), None).unwrap());
    let barrier = Arc::new(Barrier::new(3));
    let writer = {
        let first = Arc::clone(&first);
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            first.set_plan_id("before-release")
        })
    };
    let releaser = {
        let first = Arc::clone(&first);
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            first.release()
        })
    };
    barrier.wait();
    let _ = writer.join().unwrap(); // Either serialized ordering is valid.
    releaser.join().unwrap().unwrap();
    let second = LockFile::acquire(directory.path(), None).unwrap();
    let retained = bytes(&lock_path(directory.path(), None));
    assert!(first.set_plan_id("after-release").is_err());
    first.release().unwrap();
    drop(first);
    assert_eq!(bytes(&lock_path(directory.path(), None)), retained);
    drop(second);
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "child rendezvous timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct Children(Vec<Child>);

impl Drop for Children {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_contender(directory: &Path, id: usize) -> Child {
    spawn_scoped_contender(directory, id, &directory.join("state"), None, false)
}

fn spawn_scoped_contender(
    directory: &Path,
    id: usize,
    state_dir: &Path,
    workspace_root: Option<&Path>,
    legacy_guard_only: bool,
) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "ops::lock::ownership::tests::lock_process_child",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIPPER_LOCK_CHILD_DIRECTORY", directory)
        .env("SHIPPER_LOCK_CHILD_ID", id.to_string())
        .env("SHIPPER_LOCK_CHILD_STATE_DIR", state_dir)
        .env("SHIPPER_LOCK_CHILD_LEGACY", legacy_guard_only.to_string())
        .env_remove("SHIPPER_LOCK_CHILD_WORKSPACE")
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if let Some(workspace) = workspace_root {
        command.env("SHIPPER_LOCK_CHILD_WORKSPACE", workspace);
    }
    command.spawn().unwrap()
}

#[test]
#[serial_test::serial]
#[ignore = "helper process for deterministic cross-process ownership tests"]
fn lock_process_child() {
    let Some(directory) = std::env::var_os("SHIPPER_LOCK_CHILD_DIRECTORY") else {
        return;
    };
    let directory = PathBuf::from(directory);
    let id = std::env::var("SHIPPER_LOCK_CHILD_ID").unwrap();
    let state_dir = PathBuf::from(std::env::var_os("SHIPPER_LOCK_CHILD_STATE_DIR").unwrap());
    let workspace = std::env::var_os("SHIPPER_LOCK_CHILD_WORKSPACE").map(PathBuf::from);
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(directory.join(format!("ready-{id}")), b"ready").unwrap();
    wait_until(|| directory.join("go").exists());
    let result = if std::env::var("SHIPPER_LOCK_CHILD_LEGACY").unwrap() == "true" {
        // Model the old protocol: it takes only the workspace sidecar and never
        // consults the directory guard. Do not use LockFile in this branch.
        let path = lock_path(&state_dir, workspace.as_deref());
        OsGuard::acquire(&guard_path(&path), &path).map(|guard| (None, Some(guard)))
    } else {
        LockFile::acquire(&state_dir, workspace.as_deref()).map(|owner| (Some(owner), None))
    };
    if result.is_ok() {
        // The effect ledger is outside the evidence directory, so refusal cannot
        // hide an admitted writer by preserving or deleting its state files.
        fs::write(directory.join(format!("effect-{id}")), b"admitted writer").unwrap();
    }
    let temporary = directory.join(format!("result-{id}.tmp"));
    fs::write(&temporary, if result.is_ok() { "owned" } else { "refused" }).unwrap();
    fs::rename(&temporary, directory.join(format!("result-{id}"))).unwrap();
    wait_until(|| directory.join("release").exists());
    drop(result);
}

fn retained_evidence(state_dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fs::create_dir_all(state_dir).unwrap();
    [
        "state.json",
        "events.jsonl",
        "receipt.json",
        "reconciliation.json",
        "state.json.tmp",
    ]
    .into_iter()
    .map(|name| {
        let path = state_dir.join(name);
        let content = format!("retained {name}\n").into_bytes();
        fs::write(&path, &content).unwrap();
        (path, content)
    })
    .collect()
}

fn assert_evidence_unchanged(evidence: &[(PathBuf, Vec<u8>)]) {
    for (path, retained) in evidence {
        assert_eq!(bytes(path), *retained, "changed {}", path.display());
    }
}

#[test]
#[serial_test::serial]
fn different_workspace_processes_have_one_writer_per_evidence_directory() {
    for separate_directories in [false, true] {
        let directory = tempdir().unwrap();
        let shared = directory.path().join("state");
        let other = if separate_directories {
            directory.path().join("other-state")
        } else {
            shared.clone()
        };
        let mut evidence = retained_evidence(&shared);
        if separate_directories {
            evidence.extend(retained_evidence(&other));
        }
        let workspaces = [
            directory.path().join("workspace-a"),
            directory.path().join("workspace-b"),
        ];
        let mut children = Children(vec![
            spawn_scoped_contender(directory.path(), 0, &shared, Some(&workspaces[0]), false),
            spawn_scoped_contender(directory.path(), 1, &other, Some(&workspaces[1]), false),
        ]);
        wait_until(|| (0..2).all(|id| directory.path().join(format!("ready-{id}")).exists()));
        fs::write(directory.path().join("go"), b"go").unwrap();
        wait_until(|| (0..2).all(|id| directory.path().join(format!("result-{id}")).exists()));
        let winners = (0..2)
            .filter(|id| bytes(&directory.path().join(format!("result-{id}"))) == b"owned")
            .count();
        let expected = if separate_directories { 2 } else { 1 };
        assert_eq!(winners, expected);
        assert_eq!(
            (0..2)
                .filter(|id| directory.path().join(format!("effect-{id}")).exists())
                .count(),
            expected
        );
        assert_evidence_unchanged(&evidence);
        fs::write(directory.path().join("release"), b"release").unwrap();
        for child in &mut children.0 {
            assert!(child.wait().unwrap().success());
        }
        assert_evidence_unchanged(&evidence);
        drop(LockFile::acquire(&shared, Some(&workspaces[1])).unwrap());
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn relative_absolute_and_symlink_aliases_share_process_ownership() {
    let directory = tempdir().unwrap();
    let state_dir = directory.path().join("state");
    let evidence = retained_evidence(&state_dir);
    std::os::unix::fs::symlink(&state_dir, directory.path().join("state-alias")).unwrap();
    let paths = [
        state_dir.as_path(),
        Path::new("state"),
        Path::new("state-alias"),
    ];
    let mut children = Children(
        paths
            .iter()
            .enumerate()
            .map(|(id, path)| {
                let workspace = directory.path().join(format!("workspace-{id}"));
                spawn_scoped_contender(directory.path(), id, path, Some(&workspace), false)
            })
            .collect(),
    );
    wait_until(|| (0..3).all(|id| directory.path().join(format!("ready-{id}")).exists()));
    fs::write(directory.path().join("go"), b"go").unwrap();
    wait_until(|| (0..3).all(|id| directory.path().join(format!("result-{id}")).exists()));
    assert_eq!(
        (0..3)
            .filter(|id| bytes(&directory.path().join(format!("result-{id}"))) == b"owned")
            .count(),
        1
    );
    assert_eq!(
        (0..3)
            .filter(|id| directory.path().join(format!("effect-{id}")).exists())
            .count(),
        1
    );
    assert_evidence_unchanged(&evidence);
    fs::write(directory.path().join("release"), b"release").unwrap();
    for child in &mut children.0 {
        assert!(child.wait().unwrap().success());
    }
}

#[test]
#[serial_test::serial]
fn held_legacy_workspace_guard_refuses_other_workspace_even_with_force() {
    let directory = tempdir().unwrap();
    let state_dir = directory.path().join("state");
    let evidence = retained_evidence(&state_dir);
    let legacy_workspace = directory.path().join("old-workspace");
    let current_workspace = directory.path().join("new-workspace");
    let legacy_metadata = lock_path(&state_dir, Some(&legacy_workspace));
    let legacy_guard = guard_path(&legacy_metadata);
    fs::write(&legacy_metadata, b"retained legacy metadata").unwrap();
    fs::write(&legacy_guard, b"persistent legacy inode").unwrap();
    let mut children = Children(vec![spawn_scoped_contender(
        directory.path(),
        0,
        &state_dir,
        Some(&legacy_workspace),
        true,
    )]);
    wait_until(|| directory.path().join("ready-0").exists());
    fs::write(directory.path().join("go"), b"go").unwrap();
    wait_until(|| directory.path().join("result-0").exists());
    assert_eq!(bytes(&directory.path().join("result-0")), b"owned");
    for force in [false, true] {
        assert!(
            LockFile::acquire_with_timeout_and_force(
                &state_dir,
                Some(&current_workspace),
                Duration::ZERO,
                force
            )
            .is_err()
        );
        assert_evidence_unchanged(&evidence);
        assert_eq!(bytes(&legacy_metadata), b"retained legacy metadata");
        // Leave the byte check below until the child releases its Windows range lock.
        assert_eq!(
            fs::metadata(&legacy_guard).unwrap().len(),
            b"persistent legacy inode".len() as u64
        );
        assert!(!lock_path(&state_dir, Some(&current_workspace)).exists());
    }
    fs::write(directory.path().join("release"), b"release").unwrap();
    assert!(children.0[0].wait().unwrap().success());
    assert!(LockFile::acquire(&state_dir, Some(&current_workspace)).is_err());
    let reservation =
        LockReservation::acquire(&state_dir, Some(&current_workspace), Duration::ZERO, true)
            .unwrap();
    assert!(matches!(
        reservation.prior_contents(),
        LockContents::Corrupt
    ));
    drop(reservation);
    assert_evidence_unchanged(&evidence);
    assert_eq!(bytes(&legacy_metadata), b"retained legacy metadata");
    assert_eq!(bytes(&legacy_guard), b"persistent legacy inode");
}

#[test]
#[serial_test::serial]
fn keyed_parent_acquisition_ignores_canonical_registry_directories() {
    let directory = tempdir().unwrap();
    let root = directory.path().join("workspace");
    let selected = lock_path(directory.path(), Some(&root));
    let mut evidence = Vec::new();
    for name in ["lock", "lock_0123456789abcdef", "peer"] {
        let child = directory.path().join(name);
        assert_ne!(child, selected);
        evidence.extend(retained_evidence(&child));
    }

    assert!(matches!(
        read_directory_lock_contents(&selected).unwrap(),
        LockContents::Missing
    ));
    let owner = LockFile::acquire(directory.path(), Some(&root)).unwrap();
    owner.set_plan_id("parent-plan").unwrap();
    assert!(matches!(
        read_directory_lock_contents(&selected).unwrap(),
        LockContents::Present(record) if record.info.plan_id.as_deref() == Some("parent-plan")
    ));
    assert_evidence_unchanged(&evidence);
    owner.release().unwrap();
    assert_evidence_unchanged(&evidence);
    assert!(!selected.exists());
}

#[test]
#[serial_test::serial]
fn canonical_registry_directory_does_not_hide_a_held_legacy_guard() {
    let directory = tempdir().unwrap();
    let state_dir = directory.path().join("state");
    let old_root = directory.path().join("old-workspace");
    let current_root = directory.path().join("current-workspace");
    let legacy_path = lock_path(&state_dir, Some(&old_root));
    let evidence = retained_evidence(&legacy_path);
    let mut children = Children(vec![spawn_scoped_contender(
        directory.path(),
        0,
        &state_dir,
        Some(&old_root),
        true,
    )]);
    wait_until(|| directory.path().join("ready-0").exists());
    fs::write(directory.path().join("go"), b"go").unwrap();
    wait_until(|| directory.path().join("result-0").exists());
    assert_eq!(bytes(&directory.path().join("result-0")), b"owned");
    for force in [false, true] {
        let error = LockFile::acquire_with_timeout_and_force(
            &state_dir,
            Some(&current_root),
            Duration::ZERO,
            force,
        )
        .unwrap_err();
        assert!(error.to_string().contains("OS ownership is active"));
        assert!(!lock_path(&state_dir, Some(&current_root)).exists());
        assert_evidence_unchanged(&evidence);
    }
    fs::write(directory.path().join("release"), b"release").unwrap();
    assert!(children.0[0].wait().unwrap().success());
    drop(LockFile::acquire(&state_dir, Some(&current_root)).unwrap());
    assert_evidence_unchanged(&evidence);
}

#[test]
#[serial_test::serial]
fn occupied_selected_metadata_directory_refuses_even_with_force() {
    for workspace in [None, Some(Path::new("selected-workspace"))] {
        let directory = tempdir().unwrap();
        let selected = lock_path(directory.path(), workspace);
        let evidence = retained_evidence(&selected);
        assert!(read_directory_lock_contents(&selected).is_err());
        for force in [false, true] {
            assert!(
                LockFile::acquire_with_timeout_and_force(
                    directory.path(),
                    workspace,
                    Duration::ZERO,
                    force,
                )
                .is_err()
            );
            assert!(selected.is_dir());
            assert_evidence_unchanged(&evidence);
        }
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn canonical_registry_directory_aliases_remain_non_metadata() {
    let directory = tempdir().unwrap();
    let target = directory.path().join("registry-evidence");
    let evidence = retained_evidence(&target);
    for name in ["lock", "lock_0123456789abcdef"] {
        std::os::unix::fs::symlink(&target, directory.path().join(name)).unwrap();
    }
    let root = Path::new("selected-workspace");
    let selected = lock_path(directory.path(), Some(root));
    assert!(matches!(
        read_directory_lock_contents(&selected).unwrap(),
        LockContents::Missing
    ));
    drop(LockFile::acquire(directory.path(), Some(root)).unwrap());
    assert_evidence_unchanged(&evidence);
    for name in ["lock", "lock_0123456789abcdef"] {
        assert!(directory.path().join(name).is_symlink());
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn alternate_metadata_inspection_error_refuses_before_claim() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("lock_0123456789abcdef");
    std::os::unix::fs::symlink(&path, &path).unwrap();
    let root = Path::new("selected-workspace");
    let selected = lock_path(directory.path(), Some(root));
    assert!(read_directory_lock_contents(&selected).is_err());
    for force in [false, true] {
        assert!(
            LockFile::acquire_with_timeout_and_force(
                directory.path(),
                Some(root),
                Duration::ZERO,
                force,
            )
            .is_err()
        );
        assert!(!selected.exists());
        assert_eq!(fs::read_link(&path).unwrap(), path);
    }
}

#[test]
#[serial_test::serial]
fn different_workspace_predecessor_is_preserved_until_admitted_claim_transfers_it() {
    let directory = tempdir().unwrap();
    let old_root = directory.path().join("old-checkout");
    let new_root = directory.path().join("new-checkout");
    let old_path = lock_path(directory.path(), Some(&old_root));
    let new_path = lock_path(directory.path(), Some(&new_root));
    let old_owner = LockFile::acquire(directory.path(), Some(&old_root)).unwrap();
    old_owner.set_plan_id("portable-plan").unwrap();
    let retained = bytes(&old_path);
    old_owner.release().unwrap();
    fs::write(&old_path, &retained).unwrap();
    let temporary = old_path.with_extension("tmp");
    fs::write(&temporary, b"uncommitted temporary metadata").unwrap();

    let reservation =
        LockReservation::acquire(directory.path(), Some(&new_root), Duration::MAX, false).unwrap();
    assert!(
        matches!(reservation.prior_contents(), LockContents::Present(record) if record.info.plan_id.as_deref() == Some("portable-plan"))
    );
    assert!(
        matches!(read_directory_lock_contents(&new_path).unwrap(), LockContents::Present(record) if record.info.plan_id.as_deref() == Some("portable-plan"))
    );
    assert!(!new_path.exists());
    assert_eq!(bytes(&old_path), retained);
    drop(reservation);
    assert_eq!(bytes(&old_path), retained);

    let reservation =
        LockReservation::acquire(directory.path(), Some(&new_root), Duration::MAX, false).unwrap();
    let current = reservation.claim(Some("portable-plan")).unwrap();
    assert!(!old_path.exists());
    assert_eq!(
        current.read_owned_record().unwrap().info.plan_id.as_deref(),
        Some("portable-plan")
    );
    assert_eq!(bytes(&temporary), b"uncommitted temporary metadata");
    assert!(guard_path(&old_path).exists());
    assert!(guard_path(&new_path).exists());
    current.release().unwrap();
    assert!(!new_path.exists());
    drop(LockFile::acquire(directory.path(), Some(&old_root)).unwrap());
}

#[test]
#[serial_test::serial]
fn multiple_workspace_records_refuse_before_claim_even_with_force() {
    let directory = tempdir().unwrap();
    let selected = lock_path(directory.path(), Some(Path::new("selected")));
    let other = lock_path(directory.path(), Some(Path::new("other")));
    fs::write(&selected, b"retained selected predecessor").unwrap();
    fs::write(&other, b"retained conflicting predecessor").unwrap();
    for force in [false, true] {
        let error = LockReservation::acquire(
            directory.path(),
            Some(Path::new("selected")),
            Duration::ZERO,
            force,
        )
        .unwrap_err();
        assert!(error.to_string().contains("multiple retained lock records"));
        assert_eq!(bytes(&selected), b"retained selected predecessor");
        assert_eq!(bytes(&other), b"retained conflicting predecessor");
        assert!(read_directory_lock_contents(&selected).is_err());
    }
}

#[test]
#[serial_test::serial]
fn claim_transfer_refuses_a_changed_predecessor_before_writing_successor() {
    let directory = tempdir().unwrap();
    let old_root = Path::new("previous-checkout");
    let new_root = Path::new("current-checkout");
    let old_path = lock_path(directory.path(), Some(old_root));
    let new_path = lock_path(directory.path(), Some(new_root));
    fs::write(&old_path, b"prior metadata").unwrap();
    let reservation =
        LockReservation::acquire(directory.path(), Some(new_root), Duration::ZERO, true).unwrap();
    fs::write(&old_path, b"changed during admission").unwrap();
    assert!(reservation.claim(Some("p")).is_err());
    assert_eq!(bytes(&old_path), b"changed during admission");
    assert!(!new_path.exists());
}

#[test]
#[serial_test::serial]
fn directory_owner_retains_existing_legacy_workspace_guards_until_release() {
    let directory = tempdir().unwrap();
    let state_dir = directory.path().join("state");
    let evidence = retained_evidence(&state_dir);
    let legacy_workspace = directory.path().join("old-workspace");
    let current_workspace = directory.path().join("new-workspace");
    let legacy_guard = guard_path(&lock_path(&state_dir, Some(&legacy_workspace)));
    fs::write(&legacy_guard, b"persistent legacy inode").unwrap();
    let owner = LockFile::acquire(&state_dir, Some(&current_workspace)).unwrap();
    let mut children = Children(vec![spawn_scoped_contender(
        directory.path(),
        0,
        &state_dir,
        Some(&legacy_workspace),
        true,
    )]);
    wait_until(|| directory.path().join("ready-0").exists());
    fs::write(directory.path().join("go"), b"go").unwrap();
    wait_until(|| directory.path().join("result-0").exists());
    assert_eq!(bytes(&directory.path().join("result-0")), b"refused");
    assert!(!directory.path().join("effect-0").exists());
    assert_evidence_unchanged(&evidence);
    fs::write(directory.path().join("release"), b"release").unwrap();
    assert!(children.0[0].wait().unwrap().success());
    drop(owner);
    drop(
        OsGuard::acquire(
            &legacy_guard,
            &lock_path(&state_dir, Some(&legacy_workspace)),
        )
        .unwrap(),
    );
    assert_eq!(bytes(&legacy_guard), b"persistent legacy inode");
}

#[test]
#[serial_test::serial]
fn process_rendezvous_has_exactly_one_owner_held_until_all_contenders_finish() {
    let directory = tempdir().unwrap();
    let count = 6;
    let mut children = Children(
        (0..count)
            .map(|id| spawn_contender(directory.path(), id))
            .collect(),
    );
    wait_until(|| (0..count).all(|id| directory.path().join(format!("ready-{id}")).exists()));
    fs::write(directory.path().join("go"), b"go").unwrap();
    wait_until(|| (0..count).all(|id| directory.path().join(format!("result-{id}")).exists()));
    let winners = (0..count)
        .filter(|id| bytes(&directory.path().join(format!("result-{id}"))) == b"owned")
        .count();
    assert_eq!(
        winners, 1,
        "all children retain their result until the release rendezvous"
    );
    let state_dir = directory.path().join("state");
    let retained = bytes(&lock_path(&state_dir, None));
    assert!(
        LockFile::acquire_with_timeout_and_force(&state_dir, None, Duration::ZERO, true).is_err()
    );
    assert_eq!(bytes(&lock_path(&state_dir, None)), retained);
    fs::write(directory.path().join("release"), b"release").unwrap();
    for child in &mut children.0 {
        assert!(child.wait().unwrap().success());
    }
    drop(LockFile::acquire(&state_dir, None).unwrap());
}

#[test]
#[serial_test::serial]
fn process_abandonment_releases_os_ownership_but_preserves_recoverable_metadata() {
    let directory = tempdir().unwrap();
    let mut children = Children(vec![spawn_contender(directory.path(), 0)]);
    wait_until(|| directory.path().join("ready-0").exists());
    fs::write(directory.path().join("go"), b"go").unwrap();
    wait_until(|| directory.path().join("result-0").exists());
    assert_eq!(bytes(&directory.path().join("result-0")), b"owned");
    let state_dir = directory.path().join("state");
    let path = lock_path(&state_dir, None);
    let retained = bytes(&path);
    children.0[0].kill().unwrap();
    let _ = children.0[0].wait().unwrap();
    assert_eq!(
        bytes(&path),
        retained,
        "process termination does not run Rust Drop"
    );
    assert!(LockFile::acquire(&state_dir, None).is_err());
    let reservation = LockReservation::acquire(&state_dir, None, Duration::MAX, false).unwrap();
    assert_eq!(bytes(&path), retained);
    drop(reservation);
    assert_eq!(bytes(&path), retained);
    drop(LockFile::acquire_with_timeout(&state_dir, None, Duration::MAX).unwrap());
    assert!(guard_path(&path).exists());
}

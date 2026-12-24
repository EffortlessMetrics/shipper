//! A parent clean must respect all child registries, even with reserved-looking names.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::str::contains;
use tempfile::tempdir;

fn workspace(root: &Path) {
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"registry-directory-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
}

fn evidence(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fs::create_dir_all(dir).unwrap();
    [
        ("state.json", "{}"),
        ("events.jsonl", ""),
        ("receipt.json", "retained receipt"),
        ("reconciliation.json", "retained reconciliation"),
        ("state.json.tmp", "retained pending projection"),
    ]
    .into_iter()
    .map(|(name, contents)| {
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        (path, contents.as_bytes().to_vec())
    })
    .collect()
}

fn assert_preserved(artifacts: &[(PathBuf, Vec<u8>)]) {
    for (path, bytes) in artifacts {
        assert_eq!(
            fs::read(path).unwrap(),
            *bytes,
            "changed {}",
            path.display()
        );
    }
}

fn clean(root: &Path, state_dir: &Path, force: bool) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"));
    command
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("--state-dir")
        .arg(state_dir);
    if force {
        command.arg("--force");
    }
    command.arg("clean").arg("--keep-receipt");
    command
}

#[test]
#[serial_test::serial]
fn clean_keeps_receipts_in_canonical_registry_directories() {
    let td = tempdir().unwrap();
    let root = fs::canonicalize(td.path()).unwrap();
    workspace(&root);
    let state_dir = root.join(".shipper");
    let directories = [
        state_dir.clone(),
        state_dir.join("lock"),
        state_dir.join("lock_0123456789abcdef"),
        state_dir.join("peer"),
    ];
    for dir in &directories {
        evidence(dir);
    }

    clean(&root, &state_dir, false)
        .assert()
        .success()
        .stdout(contains("Clean complete"));

    for dir in &directories {
        assert!(dir.is_dir());
        assert!(!dir.join("state.json").exists());
        assert!(!dir.join("events.jsonl").exists());
        assert_eq!(
            fs::read(dir.join("receipt.json")).unwrap(),
            b"retained receipt"
        );
        assert_eq!(
            fs::read(dir.join("reconciliation.json")).unwrap(),
            b"retained reconciliation"
        );
        assert!(dir.join("lock.guard").is_file());
        assert!(!shipper_core::lock::lock_path(dir, Some(&root)).exists());
    }
}

#[test]
#[serial_test::serial]
fn clean_refuses_an_occupied_selected_metadata_directory_before_deletion() {
    let td = tempdir().unwrap();
    let root = fs::canonicalize(td.path()).unwrap();
    workspace(&root);
    let state_dir = root.join(".shipper");
    let selected = shipper_core::lock::lock_path(&state_dir, Some(&root));
    let mut artifacts = evidence(&state_dir);
    artifacts.extend(evidence(&selected));
    artifacts.extend(evidence(&state_dir.join("peer")));

    for force in [false, true] {
        clean(&root, &state_dir, force)
            .assert()
            .failure()
            .stderr(contains("cannot clean"));
        assert!(selected.is_dir());
        assert_preserved(&artifacts);
    }
}

#[test]
#[serial_test::serial]
fn clean_refuses_a_held_legacy_guard_beside_a_canonical_registry_directory() {
    let td = tempdir().unwrap();
    let root = fs::canonicalize(td.path()).unwrap();
    workspace(&root);
    let state_dir = root.join(".shipper");
    let mut artifacts = evidence(&state_dir);
    artifacts.extend(evidence(&state_dir.join("lock_0123456789abcdef")));
    artifacts.extend(evidence(&state_dir.join("peer")));
    let guard_path = state_dir.join("lock_0123456789abcdef.guard");
    fs::write(&guard_path, b"persistent legacy guard").unwrap();
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&guard_path)
        .unwrap();
    guard.try_lock().unwrap();

    for force in [false, true] {
        clean(&root, &state_dir, force)
            .assert()
            .failure()
            .stderr(contains("OS ownership is active"));
        assert!(!shipper_core::lock::lock_path(&state_dir, Some(&root)).exists());
        assert_preserved(&artifacts);
        // Windows denies reads through another handle while the guard is locked.
        assert_eq!(
            fs::metadata(&guard_path).unwrap().len(),
            b"persistent legacy guard".len() as u64
        );
    }
    guard.unlock().unwrap();
    assert_eq!(fs::read(&guard_path).unwrap(), b"persistent legacy guard");
}

#[test]
#[serial_test::serial]
fn clean_preserves_a_child_guard_across_refusal_and_success() {
    for name in ["cache", "smoke-install"] {
        let td = tempdir().unwrap();
        let root = fs::canonicalize(td.path()).unwrap();
        workspace(&root);
        let base = root.join(".shipper");
        let child = base.join(name);
        let mut retained = evidence(&base);
        retained.extend(evidence(&child));
        let unrelated = child.join("index");
        fs::write(&unrelated, b"opaque data").unwrap();
        let guard = child.join("lock.guard");
        let open_guard = || {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&guard)
                .unwrap()
        };
        fs::write(&guard, b"persistent").unwrap();
        let original = open_guard();
        original.try_lock().unwrap();
        for force in [false, true] {
            clean(&root, &base, force)
                .assert()
                .failure()
                .stderr(contains("OS ownership is active"));
            assert_preserved(&retained);
        }
        original.unlock().unwrap();
        clean(&root, &base, false).assert().success();
        assert!(!child.join("state.json").exists());
        assert_eq!(fs::read(&unrelated).unwrap(), b"opaque data");
        assert_eq!(fs::read(&guard).unwrap(), b"persistent");

        // Byte equality alone would miss an unlink followed by a replacement.
        original.try_lock().unwrap();
        assert!(matches!(
            open_guard().try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }
}

#[test]
#[serial_test::serial]
fn clean_refuses_misleading_filters_and_preserves_peer_evidence() {
    let td = tempdir().unwrap();
    let root = fs::canonicalize(td.path()).unwrap();
    workspace(&root);
    let state = root.join(".shipper");
    let mut retained = evidence(&state);
    retained.extend(evidence(&state.join("peer")));
    for flag in [
        "--package=registry-directory-fixture",
        "--registry=private",
        "--api-base=https://private.invalid",
        "--registries=private",
        "--all-registries",
    ] {
        clean(&root, &state, true)
            .args([flag, "--quiet", "--format=json"])
            .assert()
            .code(2)
            .stdout("")
            .stderr(contains("--state-dir"));
        assert_preserved(&retained);
        assert!(!state.join("lock.guard").exists());
    }
}

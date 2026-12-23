//! Exercise the actual std-only build script, including when the crate is
//! vendored as tracked source inside an unrelated project.

use std::fs;
use std::path::Path;
use std::process::Command;

#[path = "support/git_fixture.rs"]
mod git_fixture;
use git_fixture::{REPOSITORY_ENV, git};

fn commit(root: &Path) {
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "Record fixture revision",
        ],
    );
}

fn fixture_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    for var in REPOSITORY_ENV {
        command.env_remove(var);
    }
    command
}

#[test]
#[serial_test::serial]
fn archive_markers_never_borrow_a_vendor_revision() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let package = root.join("vendor/shipper-cli");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("build.rs"), include_bytes!("../build.rs")).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "-f", "vendor/shipper-cli/build.rs"]);
    commit(root);
    let parent = git(root, &["rev-parse", "--short", "HEAD"]);
    let script = root.join(format!("metadata{}", std::env::consts::EXE_SUFFIX));
    let built = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg("--edition=2024")
        .arg(package.join("build.rs"))
        .arg("-o")
        .arg(&script)
        .output()
        .unwrap();
    assert!(built.status.success(), "{built:?}");

    let manifest = package.join("Cargo.toml.orig");
    let vcs = package.join(".cargo_vcs_info.json");
    for (orig, info) in [(false, false), (true, false), (true, true), (false, true)] {
        for (file, present) in [(&manifest, orig), (&vcs, info)] {
            if present {
                fs::write(file, "{}").unwrap();
            } else if file.exists() {
                fs::remove_file(file).unwrap();
            }
        }
        let output = fixture_command(&script)
            .current_dir(&package)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let lines = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            lines
                .lines()
                .any(|line| line == "cargo::rustc-cfg=shipper_packaged"),
            orig && info,
            "{lines}"
        );
        if orig || info {
            assert!(
                !lines.contains(&format!("SHIPPER_GIT_SHA={parent}")),
                "{lines}"
            );
            assert!(!lines.replace('\\', "/").contains(".git/HEAD"), "{lines}");
        }
        if !orig || !info {
            let expected = if orig || info { "unknown" } else { &parent };
            assert!(
                lines.contains(&format!("SHIPPER_GIT_SHA={expected}")),
                "{lines}"
            );
        }
    }
}

fn init_checkout(root: &Path) {
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("build.rs"), include_bytes!("../build.rs")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='version-fixture'\nversion='0.1.0'\nedition='2024'\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.rs"),
        r#"fn main() { println!("{}", env!("SHIPPER_GIT_SHA")); }"#,
    )
    .unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "-f", "build.rs", "Cargo.toml", "src"]);
    commit(root);
}

fn check_build(root: &Path, target: &Path) {
    let expected = git(root, &["rev-parse", "--short", "HEAD"]);
    for repeat in [false, true] {
        let output = fixture_command(env!("CARGO"))
            .current_dir(root)
            .args(["run", "--offline", "--message-format=json"])
            // Nested Cargo must keep both final and intermediate artifacts in
            // this fixture, even when the outer build sets a separate build dir.
            .env("CARGO_TARGET_DIR", target)
            .env("CARGO_BUILD_BUILD_DIR", target)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.lines().last(), Some(expected.as_str()), "{stdout}");
        if repeat {
            let binary = stdout
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|item| item["executable"].is_string())
                .expect("Cargo must report the binary");
            assert_eq!(binary["fresh"], true, "{stdout}");
        }
    }
}

#[test]
#[serial_test::serial]
fn checkout_build_reuses_unchanged_sources_and_follows_packed_branches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let target = root.join("target");
    init_checkout(root);
    check_build(root, &target);
    git(root, &["pack-refs", "--all", "--prune"]);
    check_build(root, &target);
    commit(root);
    check_build(root, &target);
}

#[test]
#[serial_test::serial]
fn shared_target_follows_the_worktree_being_built() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let target = root.join("target");
    init_checkout(root);
    // Use distinct commits with identical files. Create all three linked
    // worktrees first so no source is newer than the shared cache. A third
    // checkout catches a path baked into the first build script executable.
    for name in ["first", "second", "third"] {
        commit(root);
        git(root, &["worktree", "add", "-q", "--detach", name, "HEAD"]);
    }
    for name in ["first", "second", "third", "first"] {
        check_build(&root.join(name), &target);
    }
}

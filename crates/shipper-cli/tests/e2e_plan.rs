use std::fs;
use std::path::Path;

use assert_cmd::Command;
use predicates::str::contains;
use tempfile::tempdir;

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, content).expect("write");
}

fn shipper_cmd(root: &Path) -> Command {
    // Even local-only metadata takes Cargo's package cache lock.
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"));
    command
        .env("CARGO_HOME", root.join("cargo-home"))
        .env("CARGO_NET_OFFLINE", "true");
    command
}

/// Create a simple workspace with a single crate.
fn create_simple_workspace(root: &Path) {
    write_file(
        &root.join("Cargo.toml"),
        r#"
[workspace]
members = ["alpha"]
resolver = "2"
"#,
    );

    write_file(
        &root.join("alpha/Cargo.toml"),
        r#"
[package]
name = "alpha"
version = "0.1.0"
edition = "2021"
"#,
    );
    write_file(&root.join("alpha/src/lib.rs"), "pub fn alpha() {}\n");
}

/// Create a workspace with multiple crates that have inter-dependencies.
fn create_multi_crate_workspace(root: &Path) {
    write_file(
        &root.join("Cargo.toml"),
        r#"
[workspace]
members = ["core-lib", "mid-lib", "top-app"]
resolver = "2"
"#,
    );

    write_file(
        &root.join("core-lib/Cargo.toml"),
        r#"
[package]
name = "core-lib"
version = "0.2.0"
edition = "2021"
"#,
    );
    write_file(&root.join("core-lib/src/lib.rs"), "pub fn core() {}\n");

    write_file(
        &root.join("mid-lib/Cargo.toml"),
        r#"
[package]
name = "mid-lib"
version = "0.3.0"
edition = "2021"

[dependencies]
core-lib = { path = "../core-lib" }
"#,
    );
    write_file(
        &root.join("mid-lib/src/lib.rs"),
        "pub fn mid() { core_lib::core(); }\n",
    );

    write_file(
        &root.join("top-app/Cargo.toml"),
        r#"
[package]
name = "top-app"
version = "0.4.0"
edition = "2021"

[dependencies]
mid-lib = { path = "../mid-lib" }
"#,
    );
    write_file(
        &root.join("top-app/src/lib.rs"),
        "pub fn top() { mid_lib::mid(); }\n",
    );
}

#[test]
fn plan_simple_workspace() {
    let td = tempdir().expect("tempdir");
    create_simple_workspace(td.path());

    shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .stdout(contains("alpha@0.1.0"))
        .stdout(contains("Total packages to publish: 1"));
}

#[test]
fn plan_package_filter() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("core-lib")
        .arg("plan")
        .assert()
        .success()
        .stdout(contains("core-lib@0.2.0"))
        .stdout(contains("Total packages to publish: 1"));
}

#[test]
fn plan_non_workspace_directory_fails() {
    let td = tempdir().expect("tempdir");
    // Write a plain file, not a Cargo.toml
    write_file(&td.path().join("README.md"), "not a workspace");

    shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("verify `--manifest-path`"))
        .stderr(contains("does not exist"));
}

#[test]
fn plan_explicit_manifest_path() {
    let td = tempdir().expect("tempdir");
    let nested = td.path().join("nested").join("project");
    create_simple_workspace(&nested);

    shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(nested.join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .stdout(contains("alpha@0.1.0"));
}

#[test]
fn plan_output_is_deterministic() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let run = || -> String {
        let output = shipper_cmd(td.path())
            .arg("--manifest-path")
            .arg(td.path().join("Cargo.toml"))
            .arg("plan")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output).expect("utf8")
    };

    let first = run();
    let second = run();

    assert_eq!(first, second);
    let expected = format!("plan_id: {THREE_CRATE_PLAN}");
    assert_eq!(first.lines().next(), Some(expected.as_str()));
}

// SHA-256 of the following UTF-8 lines, each terminated by LF:
// https://crates.io
// core-lib@0.2.0
// mid-lib@0.3.0
// top-app@0.4.0
const THREE_CRATE_PLAN: &str = "f50f53d98fbd6f2bb7b4a3bbb9e0abf353d277d4c3e6766ec6cd331a78b9c268";

#[test]
fn plan_id_tracks_the_api_and_ordered_versions_but_cannot_prove_source_identity() {
    let plan = |root: &Path, api: &str| -> serde_json::Value {
        let output = shipper_cmd(root)
            .current_dir(root)
            .args(["--api-base", api, "plan", "--format", "json"])
            .assert()
            .success()
            .stderr("")
            .get_output()
            .stdout
            .clone();
        assert!(!root.join(".shipper").exists());
        let report: serde_json::Value = serde_json::from_slice(&output).expect("one plan report");
        assert_eq!(report["registry"]["api_base"], api);
        let packages = report["packages"].as_array().expect("planned packages");
        let versions: Vec<_> = packages
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().expect("package name"),
                    row["version"].as_str().expect("package version"),
                )
            })
            .collect();
        assert_eq!(
            versions,
            [
                ("core-lib", "0.2.0"),
                ("mid-lib", "0.3.0"),
                ("top-app", "0.4.0")
            ]
        );
        report
    };
    let first = tempdir().expect("first checkout");
    let other = tempdir().expect("second checkout");
    for root in [first.path(), other.path()] {
        create_multi_crate_workspace(root);
    }

    let before = plan(first.path(), "https://crates.io");
    let moved = plan(other.path(), "https://crates.io");
    assert_ne!(before["workspace_root"], moved["workspace_root"]);
    assert_eq!(before["plan_id"], THREE_CRATE_PLAN);
    assert_eq!(moved["plan_id"], THREE_CRATE_PLAN);

    write_file(
        &other.path().join("top-app/src/lib.rs"),
        "pub fn revised() {}\n",
    );
    let edited = plan(other.path(), "https://crates.io");
    assert_eq!(edited, moved);
    assert_eq!(
        edited["packages"][2]["dependencies"],
        serde_json::json!(["mid-lib@0.3.0"])
    );

    // A new direct dependency preserves the order in this particular graph.
    let manifest = other.path().join("top-app/Cargo.toml");
    let mut contents = fs::read_to_string(&manifest).expect("read manifest");
    contents.push_str("core-lib = { path = \"../core-lib\" }\n");
    write_file(&manifest, &contents);
    let after = plan(other.path(), "https://crates.io");
    assert_eq!(
        after["packages"][2]["dependencies"],
        serde_json::json!(["core-lib@0.2.0", "mid-lib@0.3.0"])
    );
    assert_eq!(after["plan_id"], THREE_CRATE_PLAN);

    let redirected = plan(other.path(), "https://registry.example.invalid");
    assert_eq!(after["packages"], redirected["packages"]);
    assert_eq!(
        redirected["plan_id"],
        "3dfb8aa8487cfecdaa898058da6f224d2ffb11211cefefc60670a472acc5f2a2"
    );
}

#[test]
fn plan_respects_dependency_ordering() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    let output = shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8(output).expect("utf8");

    // Extract package positions from numbered output lines like "  1. core-lib@0.2.0"
    let position_of = |name: &str| -> usize {
        stdout
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                if trimmed.contains(name) && trimmed.contains('.') {
                    // Parse the leading number: "1. core-lib@0.2.0"
                    trimmed
                        .split('.')
                        .next()
                        .and_then(|n| n.trim().parse::<usize>().ok())
                } else {
                    None
                }
            })
            .next()
            .unwrap_or_else(|| panic!("package {name} not found in plan output:\n{stdout}"))
    };

    let core_pos = position_of("core-lib");
    let mid_pos = position_of("mid-lib");
    let top_pos = position_of("top-app");

    // core-lib has no deps, so it must come first.
    // mid-lib depends on core-lib, so it comes after.
    // top-app depends on mid-lib, so it comes last.
    assert!(
        core_pos < mid_pos,
        "core-lib (pos {core_pos}) should be before mid-lib (pos {mid_pos})"
    );
    assert!(
        mid_pos < top_pos,
        "mid-lib (pos {mid_pos}) should be before top-app (pos {top_pos})"
    );
}

#[test]
fn plan_package_filter_unknown_package() {
    let td = tempdir().expect("tempdir");
    create_simple_workspace(td.path());

    shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("nonexistent-pkg")
        .arg("plan")
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains(
            "selected package not found or not publishable: nonexistent-pkg",
        ))
        .stderr(contains("run `shipper plan` without `--package`"));
}

#[test]
fn plan_multi_package_filter() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--package")
        .arg("core-lib")
        .arg("--package")
        .arg("mid-lib")
        .arg("plan")
        .assert()
        .success()
        .stdout(contains("core-lib@0.2.0"))
        .stdout(contains("mid-lib@0.3.0"));
}

#[test]
fn plan_shows_all_workspace_members() {
    let td = tempdir().expect("tempdir");
    create_multi_crate_workspace(td.path());

    shipper_cmd(td.path())
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("plan")
        .assert()
        .success()
        .stdout(contains("core-lib@0.2.0"))
        .stdout(contains("mid-lib@0.3.0"))
        .stdout(contains("top-app@0.4.0"))
        .stdout(contains("Total packages to publish: 3"));
}

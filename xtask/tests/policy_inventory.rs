//! Compare proposal and policy commands against the same temporary Git index.

use std::fs;
use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};
use tempfile::TempDir;

mod support;
use support::command;

fn workspace(tracked: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for path in ["policy", "xtask", ".github/workflows"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    for path in tracked {
        fs::write(root.join(path), "").unwrap();
    }
    let init = command("git", root).args(["init", "-q"]).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let add = command("git", root).args(["add", "."]).output().unwrap();
    assert!(add.status.success(), "{add:?}");
    dir
}

fn run(root: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_xtask"), root)
        .env("CARGO_MANIFEST_DIR", root.join("xtask"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn proposal_matches_file_findings_without_replacing_the_strict_report() {
    let dir = workspace(&[
        "lib.rs",
        "docs.md",
        "a.snap",
        "Cargo.toml",
        "tool.sh",
        ".github/workflows/ci.yml",
        "new file.txt",
    ]);
    let root = dir.path();
    for (ledger, record) in [
        ("non-rust", "[[file]]\npath = 'docs.md'"),
        ("generated", "[[glob]]\npattern = '**/*.snap'"),
        ("dependency-surface", "[[file]]\npath = 'Cargo.toml'"),
        ("executable", "[[file]]\npath = 'tool.sh'"),
        (
            "workflow",
            "[[workflow]]\npath = '.github/workflows/ci.yml'",
        ),
    ] {
        fs::write(root.join(format!("policy/{ledger}-allowlist.toml")), record).unwrap();
    }
    let out = run(root, &["check-file-policy", "--mode", "blocking-strict"]);
    assert!(!out.status.success(), "{out:?}");
    let path = root.join("target/policy/file-policy-report.json");
    let before = fs::read(&path).unwrap();
    let report: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(report["findings"]["unreceipted"], json!(["new file.txt"]));

    let out = run(root, &["non-rust", "propose"]);
    assert!(out.status.success(), "{out:?}");
    let draft =
        fs::read_to_string(root.join("target/policy/non-rust-proposed-allowlist.toml")).unwrap();
    let parsed: toml::Value = toml::from_str(&draft).unwrap();
    let rows = parsed["file"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"].as_str(), Some("new file.txt"));
    assert_eq!(fs::read(path).unwrap(), before);

    fs::write(
        root.join("policy/generated-allowlist.toml"),
        "[[glob]]\npattern = '['",
    )
    .unwrap();
    let invalid = run(root, &["non-rust", "propose"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("generated-allowlist.toml"));
}

#[test]
fn both_workflow_extensions_must_be_readable_in_every_scan() {
    let dir = workspace(&[
        ".github/workflows/first.yml",
        ".github/workflows/second.yaml",
    ]);
    let root = dir.path();
    for ledger in ["process", "network"] {
        fs::write(
            root.join(format!("policy/{ledger}-allowlist.toml")),
            "[[profile]]\nname = 'ci'",
        )
        .unwrap();
    }
    fs::write(
        root.join("policy/workflow-allowlist.toml"),
        r#"[[workflow]]
path = ".github/workflows/second.yaml"
kind = "ci"
process_policy = "ci"
network_policy = "ci"
"#,
    )
    .unwrap();
    let checks = [
        "check-workflow-surfaces",
        "check-network-policy",
        "check-process-policy",
    ];
    for check in checks {
        let out = run(root, &[check, "--mode", "advisory"]);
        assert!(out.status.success(), "{out:?}");
    }
    let report: Value = serde_json::from_slice(
        &fs::read(root.join("target/policy/workflow-policy-report.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["summary"]["tracked_workflow_files"], 2);
    assert_eq!(
        report["findings"]["unreceipted"],
        json!([".github/workflows/first.yml"])
    );

    fs::write(root.join(".github/workflows/second.yaml"), [0xff]).unwrap();
    for check in checks {
        let out = run(root, &[check, "--mode", "advisory"]);
        assert!(!out.status.success(), "{check}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("second.yaml"),
            "{out:?}"
        );
    }
}

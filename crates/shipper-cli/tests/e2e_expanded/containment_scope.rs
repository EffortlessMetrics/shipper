//! Selections must never make a plan look narrower or more complete than it is.

use super::*;

fn graph_command(fixture: &Fixture, name: &str) -> Command {
    let mut command = receipt_planning_command(fixture, name);
    match name {
        "plan-yank" => command.args(["--starting-crate", "core-lib"]),
        "remediate" => command.args([
            "--dry-run",
            "--crate",
            "core-lib",
            "--target-version",
            "0.2.0",
            "--reason",
            "incident-only-sentinel",
        ]),
        _ => unreachable!(),
    };
    command
}

fn private_fixture() -> Fixture {
    let fixture = Fixture::new(Mode::Single, "private", "default");
    for name in ["core-lib", "mid-lib", "top-app"] {
        let manifest = fixture.workspace.join(name).join("Cargo.toml");
        let content = fs::read_to_string(&manifest).unwrap();
        fs::write(
            &manifest,
            content.replace("[package]", "[package]\npublish = [\"private\"]"),
        )
        .unwrap();
    }
    fixture
}

#[test]
#[serial_test::serial]
fn remediation_save_failure_never_reports_a_previous_plan_as_new() {
    let fixture = Fixture::new(Mode::Single, "crates-io", "relative");
    let before = fixture.evidence();
    let artifact = fixture.state.join("remediation-plan.json");
    // Leave a valid plan on disk for a different target in the same receipt.
    receipt_planning_command(&fixture, "remediate")
        .args([
            "--dry-run",
            "--crate",
            "top-app",
            "--target-version",
            "0.4.0",
            "--reason",
            "prior",
        ])
        .assert()
        .success();
    let previous = fs::read(&artifact).unwrap();
    let plan: serde_json::Value = serde_json::from_slice(&previous).unwrap();
    assert_eq!(plan["target"]["crate"], "top-app");
    fs::create_dir(artifact.with_extension("tmp")).expect("block the atomic write");

    let output = graph_command(&fixture, "remediate")
        .arg("--quiet")
        .output()
        .unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(output.stdout.is_empty());
    assert!(error.contains("remediation-plan.tmp"), "{error}");
    assert!(
        !error.to_ascii_lowercase().contains("plan saved"),
        "{error}"
    );
    assert!(!error.contains("incident-only-sentinel"));
    assert_eq!(fs::read(artifact).unwrap(), previous);
    assert_eq!(fixture.evidence(), before);
    assert!(!fixture.args_log.exists());
}

#[test]
#[serial_test::serial]
fn graph_requires_matching_registry_and_preserves_prior_artifact() {
    let fixture = private_fixture();
    let artifact = fixture.state.join("remediation-plan.json");
    fs::write(&artifact, b"retained review").unwrap();
    for name in ["plan-yank", "remediate"] {
        fixture.assert_refused(
            &mut graph_command(&fixture, name),
            "does not match configured registry",
        );
        assert_eq!(fs::read(&artifact).unwrap(), b"retained review");
        let out = graph_command(&fixture, name)
            .args(["--registry", "private"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("incident-only-sentinel"));
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["registry"], "private");
        let key = if name == "plan-yank" {
            "entries"
        } else {
            "yank_order"
        };
        if name == "remediate" {
            let commands = value["command_sequence"].as_array().unwrap();
            assert_eq!(commands.len(), 2);
            for command in commands {
                let args = command["argv"].as_array().unwrap();
                assert!(args.ends_with(&["--registry".into(), "private".into()]));
            }
        }
        let entries = value[key].as_array().unwrap();
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert_eq!(entries[0]["name"], "top-app");
        assert_eq!(entries[1]["name"], "core-lib");
    }
    assert!(!fixture.args_log.exists());
}

#[test]
#[serial_test::serial]
fn graph_refuses_missing_or_changed_receipt_member_before_writing() {
    for replacement in ["publish = false", "version = \"0.5.0\""] {
        let fixture = Fixture::new(Mode::Single, "crates-io", "default");
        let artifact = fixture.state.join("remediation-plan.json");
        let manifest = fixture.workspace.join("top-app/Cargo.toml");
        let content = fs::read_to_string(&manifest).unwrap();
        let changed = if replacement.starts_with("publish") {
            content.replace("[package]", &format!("[package]\n{replacement}"))
        } else {
            content.replace("version = \"0.4.0\"", replacement)
        };
        fs::write(&manifest, changed).unwrap();
        for name in ["plan-yank", "remediate"] {
            fixture.assert_refused(
                &mut graph_command(&fixture, name),
                "complete release checkout",
            );
            assert!(!artifact.exists());
        }
        // Receipt-only selection needs no matching dependency graph.
        for name in ["plan-yank", "fix-forward"] {
            receipt_planning_command(&fixture, name).assert().success();
        }
    }
}

#[test]
#[serial_test::serial]
fn containment_refuses_partial_or_unsupported_selection_without_effects() {
    for mode in MODES {
        let fixture = Fixture::new(mode, "crates-io", "default");
        for (flag, value) in [
            ("--package", "core-lib"),
            ("--api-base", "https://private.invalid"),
        ] {
            fixture.assert_refused(fixture.command().args([flag, value]), flag);
        }
        if matches!(mode, Mode::YankPlan) {
            fixture.assert_refused(
                fixture.command().arg("--mark-compromised"),
                "--mark-compromised",
            );
        }
    }
    let fixture = private_fixture();
    for name in ["plan-yank", "remediate"] {
        fixture.assert_refused(
            graph_command(&fixture, name).args(["--registry", "private", "--package=core-lib"]),
            "--package",
        );
        assert!(!fixture.state.join("remediation-plan.json").exists());
    }
    for name in ["plan-yank", "fix-forward"] {
        fixture.assert_refused(
            receipt_planning_command(&fixture, name).args(["--registry", "crates-io"]),
            "does not match configured registry",
        );
        fixture.assert_refused(
            receipt_planning_command(&fixture, name).arg("--all-registries"),
            "support one registry",
        );
        receipt_planning_command(&fixture, name).assert().success();
    }
}

#[test]
fn scope_errors_precede_workspace_discovery_on_either_side_of_command() {
    let td = tempdir().unwrap();
    for args in [
        vec!["--package", "core-lib", "clean"],
        vec!["plan-yank", "--package=core-lib"],
        vec!["--package", "core-lib", "fix-forward"],
        vec!["--package=core-lib", "yank", "--plan", "reviewed.json"],
        vec![
            "remediate",
            "--execute-plan",
            "reviewed.json",
            "--package",
            "core-lib",
        ],
    ] {
        shipper_cmd()
            .current_dir(td.path())
            .args(args)
            .assert()
            .code(2)
            .stdout("")
            .stderr(predicates::str::contains("--package"));
    }
    let out = shipper_cmd()
        .current_dir(td.path())
        .args([
            "remediate",
            "--crate",
            "core-lib",
            "--target-version",
            "0.2.0",
            "--reason",
            "incident-only-sentinel",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--dry-run") && stderr.contains("--execute-plan"));
    assert!(!stderr.contains("incident-only-sentinel"));
    assert!(fs::read_dir(td.path()).unwrap().next().is_none());
}

fn unrelated_unpublishable_dependency(fixture: &Fixture) {
    let root = &fixture.workspace;
    let manifest = root.join("Cargo.toml");
    let content = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        content.replace("\"top-app\"]", "\"top-app\", \"blocked\", \"internal\"]"),
    )
    .unwrap();
    for (name, extra) in [
        ("internal", "publish = false"),
        (
            "blocked",
            "[dependencies]\ninternal = { path = \"../internal\" }",
        ),
    ] {
        write_file(
            &root.join(name).join("Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n{extra}\n"
            ),
        );
        write_file(&root.join(name).join("src/lib.rs"), "");
    }
}

#[test]
#[serial_test::serial]
fn unrelated_publish_blocker_allows_receipt_graph_and_exact_reviewed_effects() {
    for mode in MODES {
        let fixture = Fixture::new(mode, "crates-io", "default");
        unrelated_unpublishable_dependency(&fixture);
        // The complete release is blocked but a prior selection is legitimate.
        receipt_planning_command(&fixture, "plan")
            .assert()
            .failure();
        receipt_planning_command(&fixture, "plan")
            .args(["--package", "core-lib"])
            .assert()
            .success();
        for command in ["plan-yank", "fix-forward"] {
            receipt_planning_command(&fixture, command)
                .assert()
                .success();
        }
        for command in ["plan-yank", "remediate"] {
            let result = graph_command(&fixture, command).assert().success();
            let plan: serde_json::Value =
                serde_json::from_slice(&result.get_output().stdout).unwrap();
            let key = if command == "plan-yank" {
                "entries"
            } else {
                "yank_order"
            };
            assert_eq!(plan[key][0]["name"], "top-app");
            assert_eq!(plan[key][1]["name"], "core-lib");
        }
        fixture.assert_refused(
            fixture.command().args(["--package", "core-lib"]),
            "--package",
        );
        fixture.assert_success("crates-io", &mut fixture.command());
        receipt_planning_command(&fixture, "clean")
            .assert()
            .success();
        assert!(!fixture.state.join("receipt.json").exists());
    }
}

#[path = "../support/git_fixture.rs"]
mod git_fixture;

#[test]
#[serial_test::serial]
fn graph_rejects_changed_commit_even_when_versions_still_match() {
    use git_fixture::git;

    let fixture = Fixture::new(Mode::Single, "crates-io", "default");
    let root = &fixture.workspace;
    git(root, &["init", "-q"]);
    let commit = || {
        git(
            root,
            &["add", "Cargo.toml", "core-lib", "mid-lib", "top-app"],
        );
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
                "-qm",
                "release graph",
            ],
        );
        git(root, &["rev-parse", "HEAD"])
    };
    let receipt_path = fixture.state.join("receipt.json");
    let mut receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
    receipt["git_context"] = serde_json::json!({"commit": commit()});
    fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    for name in ["plan-yank", "remediate"] {
        graph_command(&fixture, name).assert().success();
    }
    let artifact = fixture.state.join("remediation-plan.json");
    let before = fs::read(&artifact).unwrap();
    // Remove an edge without changing a package version.
    let path = root.join("mid-lib/Cargo.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    fs::write(&path, manifest.split_once("[dependencies]").unwrap().0).unwrap();
    commit();
    for name in ["plan-yank", "remediate"] {
        fixture.assert_refused(
            &mut graph_command(&fixture, name),
            "recorded release commit",
        );
        assert_eq!(fs::read(&artifact).unwrap(), before);
    }
}

use std::process::Command;

use insta::assert_snapshot;

/// Normalize line endings, platform-specific binary names, and versions so
/// snapshots stay stable across environments.
fn normalize_output(raw: &str) -> String {
    let normalized = raw
        .replace("\r\n", "\n")
        // Order matters: strip the more specific `.exe` suffix first so the
        // second replacement doesn't turn `shipper-cli.exe` into `shipper-cli`
        // via the `shipper.exe` → `shipper` rule when that rule is applied.
        .replace("shipper-cli.exe", "shipper-cli")
        .replace("shipper.exe", "shipper")
        .replace(env!("CARGO_PKG_VERSION"), "[VERSION]");
    redact_version_metadata(&normalized)
}

/// Redact the three build-time fields embedded in `--version`
/// (`commit:`, `build:`, `rustc:`) so snapshots are stable regardless of
/// the git checkout, build profile, or rustc version.
fn redact_version_metadata(s: &str) -> String {
    let trailing_nl = s.ends_with('\n');
    let joined = s
        .lines()
        .map(|line| {
            if line.starts_with("commit: ") {
                "commit: [GIT_SHA]".to_string()
            } else if line.starts_with("build:  ") {
                "build:  [PROFILE]".to_string()
            } else if line.starts_with("rustc:  ") {
                "rustc:  [RUSTC_VERSION]".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if trailing_nl { joined + "\n" } else { joined }
}

fn normalize_help_output(raw: &str) -> String {
    normalize_output(raw)
}

fn normalize_status_help_output(raw: &str) -> String {
    trim_trailing_line_whitespace(&normalize_help_output(raw))
}

fn trim_trailing_line_whitespace(raw: &str) -> String {
    let trailing_nl = raw.ends_with('\n');
    let joined = raw
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    if trailing_nl { joined + "\n" } else { joined }
}

fn shipper_cmd() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
}

fn successful_stdout(output: &std::process::Output) -> std::borrow::Cow<'_, str> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
}

// ── Help texts ───────────────────────────────────────────────────────

#[test]
fn help_text() {
    let output = shipper_cmd().arg("--help").output().expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("help_text", normalize_help_output(&stdout));
}

#[test]
fn plan_help() {
    let output = shipper_cmd()
        .args(["plan", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("plan_help", normalize_help_output(&stdout));
}

#[test]
fn publish_help() {
    let output = shipper_cmd()
        .args(["publish", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("publish_help", normalize_help_output(&stdout));
}

#[test]
fn resume_help() {
    let output = shipper_cmd()
        .args(["resume", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("resume_help", normalize_help_output(&stdout));
}

#[test]
fn resume_help_explains_mode_specific_resume_selection() {
    let output = shipper_cmd()
        .args(["resume", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    let normalized = stdout.split_whitespace().collect::<Vec<_>>().join(" ");

    for required in [
        "sequential uses the named package and later plan entries",
        "parallel uses its whole dependency level and later levels",
        "In sequential mode, `--resume-from` selects the named package and later plan entries",
        "In parallel mode, it selects the target's whole dependency level and later levels",
        "an earlier same-level sibling can therefore block retry-budget admission",
    ] {
        assert!(
            normalized.contains(required),
            "resume help must explain mode-specific selection `{required}`:\n{stdout}"
        );
    }
}

#[test]
fn preflight_help() {
    let output = shipper_cmd()
        .args(["preflight", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("preflight_help", normalize_help_output(&stdout));
}

#[test]
fn status_help() {
    let output = shipper_cmd()
        .args(["status", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("status_help", normalize_status_help_output(&stdout));
}

#[test]
fn doctor_help() {
    let output = shipper_cmd()
        .args(["doctor", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("doctor_help", normalize_help_output(&stdout));
}

#[test]
fn first_run_help_omits_release_execution_controls() {
    let help_cases: &[&[&str]] = &[
        &["--help"],
        &["plan", "--help"],
        &["doctor", "--help"],
        &["plan-yank", "--help"],
        &["fix-forward", "--help"],
    ];

    for args in help_cases {
        let output = shipper_cmd().args(*args).output().expect("failed to run");
        let stdout = successful_stdout(&output);

        for hidden in [
            "--allow-dirty",
            "--max-attempts",
            "--force",
            "--force-resume",
            "--webhook-secret",
            "--smoke-install",
        ] {
            assert!(
                !stdout.contains(hidden),
                "{hidden} should not appear in {:?} help:\n{stdout}",
                args
            );
        }
    }
}

#[test]
fn publish_help_keeps_release_execution_controls() {
    let output = shipper_cmd()
        .args(["publish", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);

    for visible in [
        "--allow-dirty",
        "--max-attempts",
        "--force-resume",
        "--webhook-secret",
        "--smoke-install",
    ] {
        assert!(
            stdout.contains(visible),
            "{visible} should remain visible in publish help:\n{stdout}"
        );
    }
}

#[test]
fn publish_help_requires_evidence_before_resume_after_ambiguity() {
    let output = shipper_cmd()
        .args(["publish", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    let normalized = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
    let recovery = normalized
        .split_once("If a run stops")
        .map(|(_, recovery)| recovery)
        .and_then(|recovery| {
            recovery
                .split_once(" EXAMPLES:")
                .map(|(recovery, _)| recovery)
        })
        .expect("publish help must retain a distinct interruption-recovery paragraph");

    for required in [
        "shipper status --durable",
        "same manifest, singular `--registry`, and state directory",
        "`--registries` or `--all-registries`",
        "matching singular `--registry` and registry-specific state directory",
        "`--durable` rejects multi-registry selectors",
        "same state directory selected",
        "shipper inspect-events",
        "shipper inspect-receipt",
        "finalized receipt exists",
        "typed retained-evidence posture explicitly authorizes it",
        "reconciliation outcome `StillUnknown`",
        "durable status `unknown`",
        "reconciliation.json",
    ] {
        assert!(
            recovery.contains(required),
            "publish help missing evidence-first boundary {required:?}; got:\n{stdout}"
        );
    }

    let ambiguity = recovery
        .find("ambiguous registry response")
        .expect("recovery paragraph must name ambiguous registry responses");
    let inspect = recovery
        .find("inspect retained evidence")
        .expect("recovery paragraph must direct evidence inspection");
    let conditional_resume = recovery
        .find("Resume only when")
        .expect("recovery paragraph must make resume conditional");
    assert!(
        ambiguity < inspect && inspect < conditional_resume,
        "publish help must order ambiguity before inspection before conditional resume:\n{recovery}"
    );

    let lower_recovery = recovery.to_ascii_lowercase();
    assert!(
        !lower_recovery.contains("rerun")
            && !recovery.contains("`shipper publish`")
            && !recovery.contains("`shipper resume`")
            && lower_recovery.matches("publish").count() == 1
            && lower_recovery.matches("resume").count() == 1,
        "publish help must not add an unconditional rerun, publish, or resume imperative:\n{recovery}"
    );
}

#[test]
fn hidden_release_controls_remain_parseable_for_compatibility() {
    for args in [
        &["--allow-dirty", "plan", "--help"][..],
        &["plan", "--allow-dirty", "--help"][..],
        &["plan-yank", "--allow-dirty", "--help"][..],
        &["fix-forward", "--allow-dirty", "--help"][..],
    ] {
        let output = shipper_cmd().args(args).output().expect("failed to run");
        assert!(
            output.status.success(),
            "{args:?} should remain accepted for compatibility"
        );
    }
}

#[test]
fn config_help() {
    let output = shipper_cmd()
        .args(["config", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("config_help", normalize_help_output(&stdout));
}

#[test]
fn ci_help() {
    let output = shipper_cmd()
        .args(["ci", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("ci_help", normalize_help_output(&stdout));
}

#[test]
fn clean_help() {
    let output = shipper_cmd()
        .args(["clean", "--help"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("clean_help", normalize_help_output(&stdout));
}

// ── Version ──────────────────────────────────────────────────────────

#[test]
fn version_flag() {
    let output = shipper_cmd()
        .arg("--version")
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("version_flag", normalize_output(&stdout));
}

#[test]
fn version_flag_verbose() {
    let output = shipper_cmd()
        .args(["--version", "--verbose"])
        .output()
        .expect("failed to run");
    let stdout = successful_stdout(&output);
    assert_snapshot!("version_flag_verbose", normalize_output(&stdout));
}

// ── Error cases ──────────────────────────────────────────────────────

#[test]
fn no_subcommand_shows_error() {
    let output = shipper_cmd().output().expect("failed to run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("no_subcommand_error", normalize_output(&stderr));
}

/// A bare `shipper` must name the happy path and keep clap's usage exit
/// code — it is the first thing a new operator sees.
#[test]
fn no_subcommand_guides_to_first_commands_and_exits_two() {
    let output = shipper_cmd().output().expect("failed to run");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr was: {stderr}");
    assert!(output.stdout.is_empty(), "guidance must not pollute stdout");
    for expected in [
        "shipper doctor",
        "shipper plan",
        "shipper preflight --preflight-only",
        "FAILED or NOT PROVEN",
        "even with exit 0",
        "shipper publish",
        "only after review and approval",
        "inspect retained evidence and follow its typed next action",
        "Usage: shipper [OPTIONS] <COMMAND>",
    ] {
        assert!(
            stderr.contains(expected),
            "first-run guidance missing {expected:?}; got:\n{stderr}"
        );
    }
    assert!(
        !stderr.contains("shipper status --durable")
            && !stderr.contains("rerun")
            && !stderr.contains("shipper resume"),
        "first-run guidance must remain selector-agnostic and avoid unconditional retry commands:\n{stderr}"
    );
}

#[test]
fn unknown_subcommand_shows_error() {
    let output = shipper_cmd()
        .arg("nonexistent")
        .output()
        .expect("failed to run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("unknown_subcommand_error", normalize_output(&stderr));
}

#[test]
fn completion_missing_shell_arg() {
    let output = shipper_cmd()
        .arg("completion")
        .output()
        .expect("failed to run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_snapshot!("completion_missing_shell", normalize_output(&stderr));
}

#[test]
fn secondary_help_scopes_options_even_below_nested_commands() {
    for command in [
        "ci github-actions",
        "ci gitlab",
        "ci azure-devops",
        "ci circleci",
        "completion",
        "config init",
        "config validate",
        "yank",
        "remediate",
        "fix-forward",
        "plan-yank",
        "clean",
    ] {
        let out = shipper_cmd()
            .args(command.split_whitespace())
            .arg("--help")
            .output()
            .expect("render help");
        assert!(out.status.success(), "{command}");
        let help = String::from_utf8(out.stdout).unwrap();
        for unrelated in [
            "--package",
            "--api-base",
            "--webhook-secret",
            "--max-attempts",
            "--no-verify",
            "--resume-from",
        ] {
            assert!(
                !help.contains(unrelated),
                "{command} advertises {unrelated}"
            );
        }
        if command.starts_with("ci ") || command.starts_with("config ") || command == "completion" {
            assert!(!help.contains("--format"), "{command} advertises JSON");
        }
        if command.starts_with("config ") {
            assert!(!help.contains("--manifest-path"));
            assert!(help.contains("--quiet"));
        }
        if command == "clean" {
            assert!(!help.contains("--registry"));
            for required in [
                "--force",
                "reconciliation.json",
                "active",
                "--keep-receipt",
                "every immediate",
            ] {
                assert!(help.contains(required), "{required} missing from {command}");
            }
        }
    }
}

#[test]
fn help_keeps_planning_and_remote_changes_distinct() {
    for (command, expected) in [
        (
            "plan-yank",
            &[
                "Planning only",
                "review",
                "yank --plan",
                "--format json",
                "even if its state is Skipped",
                "every expected dependent",
                "shipper plan-yank --registry",
            ][..],
        ),
        (
            "fix-forward",
            &["Planning only", "shipper fix-forward --format json"][..],
        ),
        (
            "yank",
            &[
                "no confirmation prompt",
                "shipper yank --registry",
                "visits every entry",
                "cannot redirect Cargo",
                "--plan",
            ][..],
        ),
        (
            "remediate",
            &[
                "--dry-run",
                "--execute-plan",
                "no confirmation prompt",
                "Package filters are refused",
                "Redacted in the artifact and events",
                "--dry-run --registry",
            ][..],
        ),
        (
            "rehearse",
            &["shipper rehearse --registries", "real uploads"][..],
        ),
        ("preflight", &["cannot guarantee", "--preflight-only"][..]),
        ("resume", &["status --durable", "same registry"][..]),
    ] {
        let out = shipper_cmd().args([command, "--help"]).output().unwrap();
        assert!(out.status.success());
        let help = String::from_utf8(out.stdout).unwrap();
        let text = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for phrase in expected {
            assert!(text.contains(phrase), "{command} missing {phrase}");
        }
        for unsafe_advice in [
            "Pipe the output",
            "will wrap execution",
            "Validates everything",
            "shipper resume --force-resume",
            "local rehearsal):",
        ] {
            assert!(
                !text.contains(unsafe_advice),
                "{command} suggests {unsafe_advice}"
            );
        }
    }
}

#[test]
fn execution_help_distinguishes_checks_from_live_controls() {
    for cmd in ["preflight", "rehearse", "publish", "resume"] {
        let output = shipper_cmd().args([cmd, "--help"]).output().unwrap();
        let stdout = successful_stdout(&output);
        let options = stdout.split_once("Options:").expect("help options").1;
        let live = matches!(cmd, "publish" | "resume");
        if live {
            assert!(options.contains("latest rehearsal journal"));
            assert!(options.contains("No live install runs"));
        }
        for (flag, shown) in [
            ("--verify-mode", cmd == "preflight"),
            ("--smoke-install", live || cmd == "rehearse"),
            ("--registries", true),
            ("--readiness-timeout", live),
            ("--webhook-url", live),
            ("--resume-from", live),
            ("--force-resume", live),
            ("--parallel", live),
            ("--skip-rehearsal", live),
            ("--verify-timeout", false),
            ("--verify-poll", false),
            ("--encrypt", false),
            ("--verbose", false),
        ] {
            assert_eq!(
                options.contains(flag),
                shown,
                "{cmd} option {flag}: {options}"
            );
        }
    }
}

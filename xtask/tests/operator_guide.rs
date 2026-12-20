//! Execute the canonical operator guide's actual Bash and jq gate.
//! CLI reports are protocol fixtures; an external marker proves whether the
//! next publication command was admitted. No registry or Cargo upload runs.

#[cfg(unix)]
#[test]
fn operator_guide_refuses_unproved_or_mismatched_preflight() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the repository root");
    let output = std::process::Command::new("python3")
        .args(["-B", "scripts/ci/test-operator-guide.py"])
        .current_dir(root)
        .output()
        .expect("execute the operator guide protocol fixtures with python3");
    assert!(
        output.status.success(),
        "operator guide protocol fixtures failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read_guide(path: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(path),
    )
    .unwrap_or_else(|err| panic!("{path}: {err}"))
    .replace("\r\n", "\n")
}

/// A completed assessment can return zero for a negative verdict. Neither
/// shell errexit nor the safe publish policy is an approval boundary.
#[test]
fn local_examples_stop_at_standalone_preflight() {
    for (path, heading) in [
        (
            "docs/specs/SHIPPER-SPEC-0007-idempotent-workspace-publish.md",
            "### Minimal operational chain",
        ),
        (
            "docs/how-to/publish-missing-workspace-crates.md",
            "## Quick local sequence",
        ),
    ] {
        let guide = read_guide(path);
        let (_, section) = guide.split_once(heading).expect("local guide heading");
        let section = section.split("\n##").next().expect("local guide");
        let mut blocks = section.split("```");
        blocks.next();
        let script = blocks.next().expect("local Bash example");
        assert!(
            blocks.next().is_some() && blocks.next().is_none(),
            "{path}: keep exactly one preparation block"
        );
        // Compare the complete example before anyone copies it, including
        // commands before and after the standalone assessment.
        assert_eq!(
            script
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
            [
                "bash",
                "shipper --version",
                "shipper doctor",
                "shipper status",
                "shipper plan",
                "shipper preflight --policy safe --preflight-only"
            ],
            "{path}: stop for review before any live command"
        );
    }
}

/// These pages describe options for real operations in prose. Keep
/// copyable shell blocks limited to inspection, even after an exit of 0.
#[test]
fn troubleshooting_shell_examples_only_run_diagnostics() {
    for path in ["docs/failure-modes.md", "docs/readiness.md"] {
        let guide = read_guide(path);
        let mut guide_lines = guide.lines().map(str::trim);
        let mut checked = 0;
        while let Some(line) = guide_lines.next() {
            let Some(fence) = ["```", "~~~"].into_iter().find(|f| line.starts_with(f)) else {
                continue;
            };
            let lines: Vec<_> = guide_lines.by_ref().take_while(|s| *s != fence).collect();
            // Only the known data examples are exempt. A missing or edited
            // language label must not hide a new command from this check.
            if matches!(line[fence.len()..].trim(), "toml" | "json" | "jsonl") {
                continue;
            }
            // Accept the readiness guide's complete read-only pipeline.
            // A command appended to either side must fail this check.
            if lines
                == [
                    "set -o pipefail",
                    "shipper inspect-events --format json |",
                    r#"jq -c 'select(.package == "my-core@0.3.0") | {timestamp, event_type}'"#,
                ]
            {
                checked += 1;
                continue;
            }
            for line in lines {
                let command = line.split(" #").next().unwrap_or_default().trim();
                if command.is_empty() || command.starts_with('#') {
                    continue;
                }
                assert!(
                    matches!(
                        command,
                        "shipper status"
                            | "shipper status --durable"
                            | "shipper status --durable --format json"
                            | "shipper doctor"
                            | "shipper inspect-events"
                            | "shipper inspect-events --format json"
                            | "shipper inspect-receipt"
                            | "shipper inspect-receipt --format json"
                    ),
                    "{path}: expected an inspection command, got {command:?}"
                );
                checked += 1;
            }
        }
        assert!(checked > 0, "{path}: expected an inspection block");
    }
}

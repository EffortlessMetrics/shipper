//! Queue-only integration proof for the GitHub-hosted Rust workflow.
//! This test uses the repo-owned YAML text and exact supported expression
//! shape; it is not a general GitHub Actions interpreter.

const WORKFLOW: &str = include_str!("../../.github/workflows/em-ci-routed-rust.yml");

#[cfg(unix)]
#[test]
fn queue_review_and_receipt_controls() {
    let output = std::process::Command::new("python3")
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
        .args([
            "-IB",
            "-m",
            "unittest",
            "discover",
            "-s",
            "scripts/ci",
            "-p",
            "test_queue_*.py",
        ])
        .output()
        .expect("run the offline queue controls with Python 3.11+");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn job_section<'a>(source: &'a str, job: &str) -> Option<&'a str> {
    let marker = format!("\n  {job}:\n");
    let (_, rest) = source.split_once(marker.as_str())?;
    // Find only a next top-level job (exactly two-space indentation).
    // A split on "\\n  " would also match four-space job properties.
    let end = rest
        .match_indices("\n  ")
        .find_map(|(offset, _)| {
            let header = rest[offset + 3..].lines().next().unwrap_or("");
            let name = header.strip_suffix(':')?;
            (!name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
            .then_some(offset)
        })
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

const PRODUCER: &str = r#"    name: Shipper Rust Small (GitHub-hosted)
    needs: queue
    if: >-
      !cancelled() && (
        github.event_name == 'workflow_dispatch' ||
        (github.event_name == 'merge_group' && needs.queue.result == 'success' && needs.queue.outputs.identity != '')
      )
    runs-on: ubuntu-24.04
    timeout-minutes: 75
    steps:
      - uses: actions/checkout@v7.0.1
        with:
          persist-credentials: false

      - name: Check the synthetic checkout
        if: github.event_name == 'merge_group'
        env:
          GROUP_SHA: ${{ github.event.merge_group.head_sha }}
          GROUP_TREE: ${{ github.event.merge_group.head_commit.tree_id }}
        run: |
          set -euo pipefail
          [[ "$(git rev-parse HEAD)" == "$GROUP_SHA" && "$GROUP_SHA" == "$GITHUB_SHA" ]]
          [[ "$(git rev-parse 'HEAD^{tree}')" == "$GROUP_TREE" ]]
"#;

const RESULT: &str = r#"    name: Shipper Rust Small Result
    needs: [queue, rust_small_github, baseline, architecture, workflows, fuzz, interrupt, recheck]
    if: always()
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    permissions: {}
    steps:
      - name: Require successful selected checks
        env:
          JOBS: ${{ toJSON(needs) }}
        run: |
"#;

fn admission_correct(source: &str) -> bool {
    let Some((header, _)) = source.split_once("\njobs:\n") else {
        return false;
    };
    let (Some(queue), Some(recheck), Some(producer), Some(result)) = (
        job_section(source, "queue"),
        job_section(source, "recheck"),
        job_section(source, "rust_small_github"),
        job_section(source, "result"),
    ) else {
        return false;
    };
    header.contains("\non:\n  merge_group:\n  workflow_dispatch:\n")
        && header.ends_with("\npermissions:\n  contents: read\n")
        && !source.contains("pull_request")
        && !source.contains("continue-on-error:")
        && !source.contains("secrets:")
        && !source.contains("secrets.")
        && !source.contains(": write")
        && queue.starts_with(concat!(
            "    name: Validate merge group\n",
            "    if: github.event_name == 'merge_group'\n",
            "    runs-on: ubuntu-24.04\n",
            "    timeout-minutes: 5\n",
            "    permissions:\n",
        ))
        && queue.contains("ref: ${{ github.event.merge_group.base_sha }}\n          persist-credentials: false")
        && queue.contains("\n      - &validator\n")
        && queue.trim_end().ends_with("run: python3 -IB scripts/ci/queue_admission.py --group --plan")
        && recheck.starts_with(concat!(
            "    name: Recheck review and merge group\n",
            "    needs: [queue, rust_small_github, baseline, architecture, workflows, fuzz, interrupt]\n",
        ))
        && recheck.contains("    permissions:\n      actions: read\n      checks: read\n      contents: read\n      pull-requests: read\n      statuses: read\n")
        && recheck.contains("    steps:\n      - *validator\n")
        && recheck.contains("run: python3 -IB scripts/ci/queue_admission.py --group\n")
        && producer.starts_with(PRODUCER)
        && producer.contains("uses: actions/cache/restore@v6")
        && producer.contains("if: github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main' && steps.cargo.outputs.cache-hit != 'true'\n        uses: actions/cache/save@v6")
        && result.starts_with(RESULT)
        && result.matches("      - name:").count() == 1
        && !result.contains("uses:")
}

#[test]
fn queue_admission_checks_the_reviewed_group_and_always_reports() {
    assert!(admission_correct(WORKFLOW));
    for (original, replacement) in [
        ("  merge_group:\n", "  pull_request:\n"),
        (" --group --plan", " --check 123"),
        ("github.event.merge_group.base_sha", "github.sha"),
        ("needs.queue.result == 'success'", "true"),
        ("github.event.merge_group.head_commit.tree_id", "github.sha"),
        ("[[ \"$(git rev-parse HEAD)\"", "[[ \"$GROUP_SHA\""),
        ("if: always()", "if: success()"),
        ("Shipper Rust Small Result", "Rust Result"),
        ("interrupt, recheck]", "interrupt]"),
        ("toJSON(needs)", "'{}'"),
        ("runs-on: ubuntu-24.04", "runs-on: self-hosted"),
        ("permissions: {}", "permissions: write-all"),
        ("      - *validator", "      - run: true"),
        ("    steps:\n", "    continue-on-error: true\n    steps:\n"),
        ("github.ref == 'refs/heads/main'", "true"),
    ] {
        assert!(WORKFLOW.contains(original));
        assert!(
            !admission_correct(&WORKFLOW.replacen(original, replacement, 1)),
            "accepted change to {original}"
        );
    }
}

// The whole step must be an unconditional Bash script. Read it through
// the next step boundary so a blank line cannot hide a second property.
fn verification_script(source: &str) -> &str {
    let step = source
        .split_once("      - name: Verify active Rust and Cargo\n")
        .unwrap()
        .1
        .split_once("\n      - ")
        .unwrap()
        .0;
    let script = step
        .strip_prefix(concat!("        shell: bash\n", "        run: |\n",))
        .unwrap();
    assert!(
        script
            .lines()
            .all(|line| line.is_empty() || line.starts_with("          "))
    );
    script
}

// A condition on a build step can remove required checks from a group
// without changing a single command. Permit unrelated cleanup conditions.
fn checked_commands(job: &str) -> Option<Vec<&str>> {
    let mut commands = Vec::new();
    for step in job.split("\n      - ").skip(1) {
        let Some((properties, run)) = step.split_once("\n        run: ") else {
            continue;
        };
        let body = run.strip_prefix("|\n").unwrap_or(run);
        let body = body
            .trim()
            .strip_prefix("set -euo pipefail\n")
            .unwrap_or(body);
        if !body.lines().any(|line| {
            let command = line.trim();
            command.starts_with("cargo ") && command != "cargo --version"
        }) {
            continue;
        }
        if properties.lines().any(|line| {
            let key = line.trim_start();
            key.starts_with("if:")
                || key.starts_with("shell:")
                || key.starts_with("RUSTC")
                || key.starts_with("CARGO_BUILD_RUSTC")
        }) {
            return None;
        }
        // Check the whole run body, including branches and early exits.
        // Comments after a step may explain the next check.
        for line in body.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if !line.starts_with("cargo ") {
                return None;
            }
            commands.push(line);
        }
    }
    Some(commands)
}

#[test]
fn conditional_routed_builds_do_not_count_as_group_checks() {
    let job = job_section(WORKFLOW, "rust_small_github").unwrap();
    let changed = job.replace(
        "name: Test workspace\n",
        "name: Test workspace\n        if: github.event_name == 'push'\n",
    );
    assert!(checked_commands(job).is_some());
    assert!(checked_commands(&changed).is_none());
    let early_exit = job.replace(
        "run: cargo fmt",
        "run: |\n          exit 0\n          cargo fmt",
    );
    assert!(checked_commands(&early_exit).is_none());
}

#[test]
fn hosted_producer_uses_the_repository_toolchain() {
    let settings: toml::Value = toml::from_str(include_str!("../../rust-toolchain.toml")).unwrap();
    let channel = settings["toolchain"]["channel"].as_str().unwrap();
    assert_eq!(
        WORKFLOW.matches("RUSTUP_TOOLCHAIN:").count(),
        1,
        "the producer must inherit the workflow pin"
    );
    assert!(
        WORKFLOW
            .split_once("\njobs:")
            .unwrap()
            .0
            .contains(&format!("\n  RUSTUP_TOOLCHAIN: \"{channel}\"\n"))
    );
    assert_eq!(WORKFLOW.matches("uses: dtolnay/rust-toolchain@").count(), 1);
    verification_script(WORKFLOW);
    let job = job_section(WORKFLOW, "rust_small_github").unwrap();
    assert!(!job.contains("continue-on-error:"));
    assert!(!job.contains("RUSTUP_TOOLCHAIN="));
    // All nine invocations must use the checked tools. For example,
    // cargo +stable would silently select another compiler at this point.
    let commands = checked_commands(job).expect("all build steps must run after selection");
    assert_eq!(
        commands,
        [
            "cargo fmt --all -- --check",
            "cargo check --workspace --locked --all-targets",
            "cargo clippy --workspace --locked --all-targets --all-features -- -D warnings",
            "cargo nextest run --workspace --locked --all-targets --all-features --profile ci",
            "cargo test --workspace --locked --doc",
            "cargo package --workspace --locked --exclude xtask",
            "cargo run -p shipper -- --help",
            "cargo run -p shipper -- plan --help",
            "cargo run -p shipper -- preflight --help",
        ],
    );
    let steps = job
        .split("\n      - ")
        .skip(1)
        .map(str::trim)
        .collect::<Vec<_>>();
    let install = steps
        .iter()
        .position(|step| {
            *step
                == concat!(
                    "name: Install pinned Rust\n",
                    "        uses: dtolnay/rust-toolchain@v1\n",
                    "        with:\n",
                    "          toolchain: ${{ env.RUSTUP_TOOLCHAIN }}\n",
                    "          components: rustfmt, clippy"
                )
        })
        .unwrap();
    let verify = steps
        .iter()
        .position(|step| step.starts_with("name: Verify active Rust and Cargo\n"))
        .unwrap();
    let first_build = steps
        .iter()
        .position(|step| step.contains("cargo fmt "))
        .unwrap();
    assert!(install < verify && verify < first_build);
    assert!(job.contains("CARGO_TARGET_DIR: ${{ runner.temp }}/shipper-package-check-${{ github.run_id }}-${{ github.run_attempt }}"));
}

#[cfg(unix)]
#[test]
fn active_toolchain_check_rejects_either_version_drifting() {
    let script = verification_script(WORKFLOW);
    // Run the actual gate, including its shell error handling, without
    // installing a second compiler or relying on the host default.
    let dir = tempfile::tempdir().unwrap();
    let compiler_path = dir.path().join("test rustc");
    let env_file = dir.path().join("GITHUB_ENV");
    let fixture = r#"
        rustup() {
            test "$*" = "which --toolchain 1.2.3 rustc" || return 2
            echo "$TEST_BIN"
        }
        printf '%s\n' '#!/bin/sh' 'test "$*" = -vV || exit 2' 'echo "release: $TEST_RUSTC"' > "$TEST_BIN"
        chmod +x "$TEST_BIN"
        cargo() { test "$*" = -vV || return 2; echo "release: $TEST_CARGO"; }
    "#;
    for (compiler, cargo, pass) in [
        ("1.2.3", "1.2.3", true),
        ("1.2.4", "1.2.3", false),
        ("1.2.3", "1.2.30", false),
    ] {
        std::fs::write(&env_file, "").unwrap();
        let result = std::process::Command::new("bash")
            .args([
                "--noprofile",
                "--norc",
                "-c",
                &format!("{fixture}\n{script}"),
            ])
            .env("RUSTUP_TOOLCHAIN", "1.2.3")
            .env("TEST_BIN", &compiler_path)
            .env("GITHUB_ENV", &env_file)
            .env("RUSTC", "ambient-rustc")
            .env("RUSTC_WRAPPER", "ambient-wrapper")
            .env("TEST_RUSTC", compiler)
            .env("TEST_CARGO", cargo)
            .output()
            .unwrap();
        assert_eq!(
            result.status.success(),
            pass,
            "{compiler} / {cargo}: {result:?}"
        );
        let bindings = std::fs::read_to_string(&env_file).unwrap();
        if pass {
            let path = compiler_path.display();
            assert_eq!(
                bindings,
                format!(
                    "RUSTC={path}\nCARGO_BUILD_RUSTC={path}\nRUSTC_WRAPPER=\nRUSTC_WORKSPACE_WRAPPER=\nCARGO_BUILD_RUSTC_WRAPPER=\nCARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=\n"
                )
            );
        } else {
            assert!(bindings.is_empty());
        }
    }
}

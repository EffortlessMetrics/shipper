//! Review-forward admission proof for the actual routed Rust workflow.
//! This test uses the repo-owned YAML text and exact supported expression
//! shape; it is not a general GitHub Actions interpreter.

const WORKFLOW: &str = include_str!("../../.github/workflows/em-ci-routed-rust.yml");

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

fn job_if(section: &str) -> Option<String> {
    let mut lines = section.lines();
    while let Some(line) = lines.next() {
        if let Some(expression) = line.strip_prefix("    if: ") {
            if expression != "|" {
                return Some(expression.trim().to_owned());
            }
            let mut continued = Vec::new();
            for next in lines {
                if !next.starts_with("      ") {
                    break;
                }
                continued.push(next.trim());
            }
            return Some(continued.join(" "));
        }
    }
    None
}

fn admission_correct(source: &str) -> bool {
    let triggers = match source.split_once("\nconcurrency:") {
        Some((head, _)) => head,
        None => return false,
    };
    if !triggers
        .contains("  pull_request:\n    types: [opened, synchronize, reopened, ready_for_review]")
    {
        return false;
    }
    let route = match job_section(source, "route").and_then(job_if) {
        Some(value) => value,
        None => return false,
    };
    let result = match job_section(source, "result").and_then(job_if) {
        Some(value) => value,
        None => return false,
    };
    let allowed = "github.event_name != 'pull_request' || (github.event.pull_request.draft == false && github.event.pull_request.head.repo.full_name == github.repository)";
    // The normalized required job must run even when the router was
    // skipped; a skipped required job is treated as a success by GitHub.
    if route != allowed || result != "always()" {
        return false;
    }
    let result_section = match job_section(source, "result") {
        Some(value) => value,
        None => return false,
    };
    let ready = "github.event_name != 'pull_request' || (github.event.pull_request.draft == false && github.event.pull_request.head.repo.full_name == github.repository)";
    for (step, condition) in [
        (
            "Refuse draft PR without current Rust proof",
            "github.event_name == 'pull_request' && github.event.pull_request.draft",
        ),
        (
            "Refuse untrusted fork PR without current Rust proof",
            "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository",
        ),
    ] {
        let marker = format!("      - name: {step}\n");
        let Some((_, rest)) = result_section.split_once(marker.as_str()) else {
            return false;
        };
        let section = rest.split("\n      - ").next().unwrap_or(rest);
        if !section.contains(format!("        if: {condition}").as_str())
            || !section.contains("          exit 1")
        {
            return false;
        }
    }
    if !result_section
        .contains(format!("      - uses: actions/checkout@v7.0.1\n        if: {ready}").as_str())
        || !result_section.contains(
            format!("      - name: Normalize routed result\n        if: {ready}").as_str(),
        )
    {
        return false;
    }
    // All expensive producers depend on route, which is deliberately skipped
    // for drafts; no independent or always() producer can bypass admission.
    for producer in [
        "rust_small_cx43",
        "rust_small_cpx42",
        "rust_small_cx53",
        "rust_small_github",
    ] {
        let Some(section) = job_section(source, producer) else {
            return false;
        };
        let depends_on_route =
            section.contains("    needs: [route]\n") || section.contains("    needs: [route,");
        if !depends_on_route
            || !section.contains("needs.route.outputs.target")
            || section.lines().any(|line| line == "    if: always()")
        {
            return false;
        }
    }
    true
}

#[test]
fn draft_admission_matches_review_forward_contract() {
    assert!(
        admission_correct(WORKFLOW),
        "ready event, both guards and route dependencies must agree"
    );
}

#[test]
fn draft_admission_tests_reject_realistic_regressions() {
    let missing_ready = WORKFLOW.replace(", ready_for_review", "");
    assert!(
        !admission_correct(&missing_ready),
        "missing ready event must not pass"
    );

    let missing_draft = WORKFLOW.replace("github.event.pull_request.draft == false && ", "");
    assert!(
        !admission_correct(&missing_draft),
        "missing draft guard must not pass"
    );

    let missing_draft_refusal = WORKFLOW.replacen("          exit 1", "          exit 0", 1);
    assert!(
        !admission_correct(&missing_draft_refusal),
        "required result must actively refuse draft"
    );

    let missing_fork_refusal = WORKFLOW.replace(
        "      - name: Refuse untrusted fork PR without current Rust proof",
        "      - name: Dropped untrusted fork guard",
    );
    assert!(
        !admission_correct(&missing_fork_refusal),
        "untrusted fork must remain refused"
    );

    // Step-local cleanup (e.g. cpx42) may use always() safely: only a
    // producer's JOB-level unconditional if: always() bypasses the router.
    let job_marker = "  rust_small_cpx42:\n";
    let job_guard = "    if: needs.route.outputs.target == 'cpx42' && (github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository)";
    assert!(
        WORKFLOW.contains("        if: always()"),
        "real cleanup control exists"
    );
    let unconditional_job = WORKFLOW.replacen(job_guard, "    if: always()", 1);
    assert!(unconditional_job.contains(job_marker));
    assert!(
        !admission_correct(&unconditional_job),
        "unconditional producer job must be refused"
    );

    let missing_fork_guard = WORKFLOW.replace(
        "github.event.pull_request.head.repo.full_name == github.repository",
        "true",
    );
    assert!(
        !admission_correct(&missing_fork_guard),
        "fork isolation must remain"
    );
}

// The whole step must be an unconditional Bash script. Read it through
// the next step boundary so a blank line cannot hide a second property.
fn verification_script(source: &str) -> &str {
    let step = source
        .split_once("      - &verify_routed_rust\n")
        .unwrap()
        .1
        .split_once("\n      - ")
        .unwrap()
        .0;
    let script = step
        .strip_prefix(concat!(
            "        name: Verify active Rust and Cargo\n",
            "        shell: bash\n",
            "        run: |\n",
        ))
        .unwrap();
    assert!(
        script
            .lines()
            .all(|line| line.is_empty() || line.starts_with("          "))
    );
    script
}

// An if on the CPX42 combined step can remove every check from a PR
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
fn conditional_routed_builds_do_not_count_as_pr_checks() {
    let job = job_section(WORKFLOW, "rust_small_cpx42").unwrap();
    let changed = job.replace(
        "name: Run Rust small gate\n",
        "name: Run Rust small gate\n        if: github.event_name == 'push'\n",
    );
    assert!(checked_commands(job).is_some());
    assert!(checked_commands(&changed).is_none());
    let early_exit = job.replace("cargo fmt", "exit 0\n          cargo fmt");
    assert!(checked_commands(&early_exit).is_none());
}

#[test]
fn all_producers_install_and_check_the_repository_toolchain() {
    let settings: toml::Value = toml::from_str(include_str!("../../rust-toolchain.toml")).unwrap();
    let channel = settings["toolchain"]["channel"].as_str().unwrap();
    assert_eq!(
        WORKFLOW.matches("RUSTUP_TOOLCHAIN:").count(),
        1,
        "all producers must inherit the workflow pin"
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
    for producer in [
        "rust_small_cx43",
        "rust_small_cpx42",
        "rust_small_cx53",
        "rust_small_github",
    ] {
        let job = job_section(WORKFLOW, producer).unwrap();
        assert!(!job.contains("continue-on-error:"), "{producer}");
        assert!(!job.contains("RUSTUP_TOOLCHAIN="), "{producer}");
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
            "{producer}"
        );
        let steps = job
            .split("\n      - ")
            .skip(1)
            .map(str::trim)
            .collect::<Vec<_>>();
        let (install, verify) = if producer == "rust_small_cx43" {
            ("&install_routed_rust", "&verify_routed_rust")
        } else {
            ("*install_routed_rust", "*verify_routed_rust")
        };
        let index = |name: &str| {
            steps
                .iter()
                .position(|step| step.lines().next() == Some(name))
                .unwrap_or_else(|| panic!("missing {name} in {producer}"))
        };
        let first_build = steps
            .iter()
            .position(|step| step.contains("cargo fmt "))
            .unwrap();
        assert!(
            index(install) < index(verify) && index(verify) < first_build,
            "{producer}"
        );
        if producer == "rust_small_cx43" {
            assert_eq!(
                steps[index(install)],
                concat!(
                    "&install_routed_rust\n",
                    "        name: Install pinned Rust\n",
                    "        uses: dtolnay/rust-toolchain@v1\n",
                    "        with:\n",
                    "          toolchain: ${{ env.RUSTUP_TOOLCHAIN }}\n",
                    "          components: rustfmt, clippy"
                )
            );
        } else {
            assert_eq!(steps[index(install)], install);
            assert_eq!(steps[index(verify)], verify);
        }
    }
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

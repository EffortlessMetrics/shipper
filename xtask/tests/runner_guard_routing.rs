//! The development guards run on GitHub-hosted runners with read-only access.
//! Recognize the deliberately bounded workflow shape, not arbitrary Actions YAML.

const WORKFLOW: &str = include_str!("../../.github/workflows/runner-routing-guard.yml");
const RUNNER_CONFIG: &str = include_str!("../../.github/actionlint.yaml");
const CALL: &str = "  workflow_call:";

fn has_line(text: &str, expected: &str) -> bool {
    text.lines().any(|line| line == expected)
}

fn approved_runner_labels_contract(config: &str) -> bool {
    use std::collections::BTreeSet;

    let expected: BTreeSet<_> = ["ubuntu-24.04", "macos-15-intel", "macos-15", "windows-2025"]
        .into_iter()
        .collect();
    let actual: BTreeSet<_> = config
        .lines()
        .filter_map(|line| line.strip_prefix("    - "))
        .collect();
    config
        .lines()
        .filter(|line| line.trim_start().starts_with("strict-labels:"))
        .count()
        == 1
        && has_line(config, "  strict-labels: true")
        && actual == expected
}

#[test]
fn approved_runner_labels_are_limited_to_the_hosted_images() {
    assert!(approved_runner_labels_contract(RUNNER_CONFIG));
    for (from, to) in [
        ("strict-labels: true", "strict-labels: false"),
        ("  strict-labels: true\n", ""),
        ("    - ubuntu-24.04\n", ""),
        ("    - macos-15-intel", "    - self-hosted"),
        ("    - windows-2025", "    - windows-2025\n    - em-ci"),
        ("    - windows-2025", "    - windows-2025\n    - '*'"),
    ] {
        assert!(
            RUNNER_CONFIG.contains(from),
            "mutation must change actual input"
        );
        let changed = RUNNER_CONFIG.replacen(from, to, 1);
        assert!(
            !approved_runner_labels_contract(&changed),
            "missed mutation: {from}"
        );
    }
}

fn guard_contract(source: &str) -> bool {
    let Some((global, jobs)) = source.split_once("\njobs:\n") else {
        return false;
    };
    let Some((_, permission)) = global.split_once("\npermissions:\n") else {
        return false;
    };
    if !global.contains("\non:\n  workflow_call:\n  workflow_dispatch:\n\npermissions:\n")
        || permission.trim() != "contents: read"
        || !jobs.starts_with("  hosted-runners:\n")
        || jobs.contains("\n    permissions:")
        || jobs.contains("continue-on-error:")
        || !has_line(jobs, "    runs-on: ubuntu-24.04")
        || jobs.contains("\n    if:")
        || !has_line(jobs, "    timeout-minutes: 5")
        || !has_line(jobs, "    steps:")
        || jobs.matches("    steps:").count() != 1
        || jobs.lines().any(|line| line.starts_with("        if:"))
    {
        return false;
    }
    let checks = [
        "      - uses: actions/checkout@v7.0.1",
        "          JACTIONLINT_VERSION: 2.5.0",
        "          JACTIONLINT_SHA256: 5ac307b0499bb0eab45ae99c23e8e0790874fbc667c75224410954e0e3c6e0f5",
        "          echo \"$JACTIONLINT_SHA256  $install_dir/$archive\" | sha256sum --check --status",
        "        run: jactionlint --profile correctness --no-online --shellcheck=\"\"",
        "        run: scripts/ci/no-bare-self-hosted.sh",
    ];
    checks.iter().all(|line| has_line(jobs, line))
}

#[test]
fn hosted_guard_runs_all_governed_checks() {
    assert!(guard_contract(WORKFLOW));
}

#[test]
fn guard_contract_rejects_lost_checks_or_weakened_routes() {
    let mutations = [
        ("    runs-on: ubuntu-24.04", "    runs-on: self-hosted"),
        (CALL, "  pull_request:"),
        ("contents: read", "contents: write"),
        ("    steps:\n", "    steps: []\n"),
        ("    timeout-minutes: 5", "    timeout-minutes: 360"),
        ("JACTIONLINT_VERSION: 2.5.0", "JACTIONLINT_VERSION: latest"),
        ("sha256sum --check --status", "true"),
        (
            "run: jactionlint --profile correctness --no-online --shellcheck=\"\"",
            "run: true",
        ),
        ("--profile correctness", "--profile default"),
        ("--no-online", "--online"),
        ("run: scripts/ci/no-bare-self-hosted.sh", "run: true"),
        ("    steps:\n", "    continue-on-error: true\n    steps:\n"),
    ];
    for (from, to) in mutations {
        assert!(WORKFLOW.contains(from), "mutation must change actual input");
        let changed = WORKFLOW.replacen(from, to, 1);
        assert!(!guard_contract(&changed), "missed mutation: {from}");
    }
}

#[test]
fn guard_contract_rejects_disabled_proof_steps() {
    for run in [
        "        run: jactionlint --profile correctness --no-online --shellcheck=\"\"",
        "        run: scripts/ci/no-bare-self-hosted.sh",
    ] {
        let from = format!("{run}\n");
        assert!(WORKFLOW.contains(from.as_str()));
        let to = format!("{run}\n        if: false\n");
        let changed = WORKFLOW.replacen(from.as_str(), to.as_str(), 1);
        assert!(has_line(&changed, run), "keep the original proof command");
        assert!(!guard_contract(&changed), "disabled proof step: {run}");
    }
}

#[test]
fn no_direct_guard_triggers_or_skipped_jobs() {
    for event in ["pull_request", "pull_request_target", "push", "merge_group"] {
        let changed = WORKFLOW.replacen(CALL, &format!("  {event}:\n{CALL}"), 1);
        assert!(!guard_contract(&changed), "unexpected event {event}");
    }
    assert!(!guard_contract(&WORKFLOW.replacen(
        "    steps:\n",
        "    if: false\n    steps:\n",
        1,
    )));
}

// Only the advisory pilot can tolerate an analysis failure.
fn review_steps(workflow: &str, job: &str, budget: u32) -> bool {
    let Some((header, jobs)) = workflow.split_once("\njobs:\n") else {
        return false;
    };
    let pilot = job == "ripr-pilot";
    header.ends_with("\npermissions:\n  contents: read\n")
        && has_line(header, CALL)
        && !jobs.contains("\n    permissions:")
        && jobs.starts_with(&format!("  {job}:\n"))
        && has_line(jobs, "    steps:")
        && jobs.matches("    steps:").count() == 1
        && has_line(jobs, "    runs-on: ubuntu-24.04")
        && !jobs.contains("\n    if:")
        && has_line(jobs, &format!("    timeout-minutes: {budget}"))
        && has_line(jobs, "    continue-on-error: true") == pilot
        && !jobs
            .lines()
            .any(|line| line.starts_with("        if:") && line != "        if: always()")
}

#[test]
fn queue_routes_preserve_analysis_and_runner_scope() {
    let layers = include_str!("../../.github/workflows/architecture-guard.yml");
    let pilot = include_str!("../../.github/workflows/ripr.yml");
    for (workflow, job, budget) in [(layers, "layer-imports", 5), (pilot, "ripr-pilot", 30)] {
        let valid = |source: &str| review_steps(source, job, budget);
        assert!(valid(workflow));
        for (from, to) in [
            (CALL, "  pull_request:"),
            ("contents: read", "contents: write"),
            ("runs-on: ubuntu-24.04", "runs-on: self-hosted"),
            ("    steps:\n", "    steps: []\n"),
            ("timeout-minutes:", "budget:"),
            (
                "actions/checkout@v7.0.1",
                "actions/checkout@v7.0.1\n        if: false",
            ),
        ] {
            assert!(!valid(&workflow.replacen(from, to, 1)), "missed {from}");
        }
    }
    assert!(has_line(
        layers,
        "        run: scripts/ci/no-bare-self-hosted.sh"
    ));
    for layer in ["ops", "runtime", "state", "plan"] {
        assert!(has_line(
            layers,
            &format!("        run: python3 scripts/ci/check-source-guards.py {layer}")
        ));
    }
    for step in [
        "        run: cargo xtask ripr-pr --base origin/main --timeout-ms 450000",
        "      - name: Verify complete repository analysis",
        "      - name: Upload ripr artifacts",
        "          if-no-files-found: error",
    ] {
        assert!(has_line(pilot, step), "missing {step}");
    }
}

"""Check ci.yml's hosted workloads; actionlint owns YAML syntax.

This dependency-free checker deliberately accepts the repository's explicit job
and anchor layout. It checks event selection, dependencies and executable checks,
not arbitrary YAML. Changes to that layout require updating these predicates.
"""

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory


SWARM = "github.repository == 'EffortlessMetrics/shipper-swarm'"
FULL = f"github.event_name == 'workflow_dispatch' || (github.event_name == 'schedule' && {SWARM})"
SECURITY = "github.event_name == 'push' || " + FULL
POLICY = (
    f"{SECURITY} || (github.event_name == 'pull_request' && "
    "(github.repository == 'EffortlessMetrics/shipper' || github.repository == 'EffortlessMetrics/shipper-swarm') && "
    "github.event.pull_request.draft == false && "
    "github.event.pull_request.head.repo.full_name == github.repository)"
)
JOBS = {
    "lint": 30,
    "policy": 20,
    "test": 75,
    "install-smoke": 30,
    "crypto-proptests-heavy": 90,
    "msrv": 30,
    "security": 10,
    "docs": 30,
    "bdd": 45,
    "fuzz-smoke": 30,
    "cross-platform": 30,
    "release-build": 60,
}
DEPENDENCIES = {
    "bdd": ["lint"],
    "fuzz-smoke": ["lint"],
    "release-build": ["lint", "test"],
}
CACHE_PREFIX = "hosted-ci-"
POLICY_CHECKS = (
    "python3 scripts/ci/check-full-ci-hosted.py --test",
    "cargo xtask check-file-policy --mode blocking-allowlist",
    "cargo xtask check-generated --mode blocking-allowlist",
    "cargo xtask check-executable-files --mode blocking-allowlist",
    "cargo xtask check-dependency-surfaces --mode blocking-allowlist",
    "cargo xtask check-workflow-surfaces --mode blocking-allowlist",
    "cargo xtask check-process-policy --mode blocking-allowlist",
    "cargo xtask check-network-policy --mode blocking-allowlist",
    "cargo xtask check-doc-contracts --mode advisory",
)


def sections(text, indentation):
    """Read explicit mapping fields at one indentation, retaining nested text."""
    starts = list(re.finditer(r"^" + " " * indentation + r"([\w-]+):([^\n]*)", text, re.M))
    result = {}
    for index, match in enumerate(starts):
        end = starts[index + 1].start() if index + 1 < len(starts) else len(text)
        if match[1] in result:
            raise ValueError(f"duplicate field: {match[1]}")
        value = text[match.start():end].split(":", 1)[1]
        value = "\n".join(
            line for line in value.splitlines() if not line.lstrip().startswith("#")
        ).rstrip()
        result[match[1]] = value[1:] if value.startswith("\n") else value.lstrip()
    return result


def scalar(value, aliases):
    if value.startswith("*"):
        return aliases.get(value[1:], "unknown alias")
    value = re.sub(r"^&[\w-]+\s+", "", value)
    return " ".join(value.removeprefix(">-").split())


def job_steps(jobs, job):
    steps = sections(jobs.get(job, ""), 4).get("steps", "")
    return [
        sections("        " + body, 8)
        for body in re.split(r"^      - ", steps, flags=re.M)[1:]
    ]


def check(text):
    failures = []

    def require(condition, message):
        if not condition:
            failures.append(message)

    document = sections(text, 0)
    jobs = sections(document.get("jobs", ""), 2)
    require(set(jobs) == set(JOBS), "full CI must retain exactly twelve hosted jobs")
    events = sections(document.get("on", ""), 2)
    require(set(events) == {"push", "pull_request", "workflow_dispatch", "schedule"},
            "only main, review, manual and weekly events are allowed")
    require(sections(events.get("push", ""), 4) == {"branches": "[main]"}, "main checks must run on every push")
    require(events.get("schedule", "").strip() == "- cron: '17 1 * * 0'", "full suite must run weekly")
    pull_request = sections(events.get("pull_request", ""), 4)
    require(pull_request == {
        "branches": "[main]",
        "types": "[opened, synchronize, reopened, ready_for_review]",
    }, "review-ready policy filters must belong to pull_request without narrowing paths")
    inputs = sections(sections(events.get("workflow_dispatch", ""), 4).get("inputs", ""), 6)
    route = sections(inputs.get("runner_route", ""), 8)
    require(set(inputs) == {"runner_route"} and route.get("type") == "choice"
            and route.get("default") == "github-hosted" and route.get("options") == "[github-hosted]",
            "dispatch must default to the only supported hosted route")
    require(document.get("permissions", "").strip() == "contents: read", "CI must retain read-only permissions")
    expected_group = ("ci-${{ github.ref }}${{ github.event_name == 'workflow_dispatch' && "
                      "'-manual-hosted' || github.event_name == 'schedule' && '-weekly' || '' }}")
    concurrency = sections(document.get("concurrency", ""), 2)
    require(concurrency.get("group") == expected_group, "keep manual and weekly runs isolated from pushes")
    require(concurrency.get("cancel-in-progress") == "true", "repeated runs must remain cancellable")
    require("continue-on-error:" not in text, "full CI must not waive failed checks")
    for job, timeout in JOBS.items():
        fields = sections(jobs.get(job, ""), 4)
        gate = {"policy": POLICY, "security": SECURITY}.get(job, FULL)
        condition = fields.get("if", "")
        require(scalar(condition, {"full_suite": FULL}) == gate, f"{job}: event or trust boundary changed")
        if job == "lint":
            require(condition.startswith("&full_suite "), "the shared full-suite condition must exist")
        require(fields.get("runs-on") == "ubuntu-24.04", f"{job}: expected GitHub-hosted Ubuntu")
        require(fields.get("timeout-minutes") == str(timeout), f"{job}: runtime budget changed")
        steps = job_steps(jobs, job)
        require(steps and steps[0].get("uses") == "actions/checkout@v7.0.1"
                and steps[0].get("with", "").strip() == "persist-credentials: false"
                and set(steps[0]) == ({"uses", "with", "id"} if job == "msrv" else {"uses", "with"}),
                f"{job}: check out the event source without persisting credentials")
        deps = DEPENDENCIES.get(job)
        require(fields.get("needs") == ("[" + ", ".join(deps) + "]" if deps else None),
                f"{job}: dependencies changed")
        allowed = {"name", "if", "runs-on", "timeout-minutes", "steps"}
        if deps:
            allowed.add("needs")
        if job == "cross-platform":
            allowed.add("strategy")
            require(" ".join(fields.get("strategy", "").split()) ==
                    "fail-fast: false matrix: include: - target: x86_64-unknown-linux-gnu",
                    "target matrix changed")
        require(set(fields) == allowed, f"{job}: unexpected environment or permission override")
        for cache in re.findall(r"^\s+(?:key|restore-keys): (.+)$", fields.get("steps", ""), re.M):
            require(cache.startswith(CACHE_PREFIX), f"{job}: hosted cache must have its own namespace")

    # Inspect actual step fields, not strings that may occur in a disabled
    # step, an echo, or a command whose failure is swallowed. This remains a
    # bounded source-layout oracle; actionlint owns general YAML validation.
    steps = job_steps(jobs, "policy")
    for command in POLICY_CHECKS:
        matching = [step for step in steps if step.get("run") == command]
        require(len(matching) == 1 and set(matching[0]) == {"name", "run"},
                f"policy check must be one unconditional exact command: {command}")

    reports = [step for step in steps if step.get("run") == "cargo xtask policy-report"]
    require(len(reports) == 1 and set(reports[0]) == {"name", "if", "run"}
            and reports[0].get("if") == "always()",
            "unified policy report must retain its exact command and always condition")
    uploads = [step for step in steps if step.get("uses", "").startswith("actions/upload-artifact@")]
    require(len(uploads) == 1 and set(uploads[0]) == {"name", "if", "uses", "with"}
            and uploads[0].get("uses") == "actions/upload-artifact@v7"
            and uploads[0].get("if") == "always()"
            and sections(uploads[0].get("with", ""), 10) == {
                "name": "policy-reports",
                "path": "target/policy/",
                "if-no-files-found": "error",
                "retention-days": "30",
            }, "policy artifact must always retain the canonical report directory without missing-file waivers")
    # policy-report writes the same files in advisory mode. Running it
    # after enforcement would replace the very receipts we want to keep.
    if len(reports) == len(uploads) == 1:
        report = steps.index(reports[0])
        upload = steps.index(uploads[0])
        checks = [i for i, step in enumerate(steps) if step.get("run") in POLICY_CHECKS
                  and step["run"].startswith("cargo xtask ")]
        require(all(report < index < upload for index in checks),
                "policy checks must run after the summary and before upload")

    # Check the ordered MSRV checkout, compiler install and locked build.
    steps = job_steps(jobs, "msrv")
    checkout = {"uses": "actions/checkout@v7.0.1", "id": "msrv-checkout",
                "with": "          persist-credentials: false"}
    install = {
        "name": "Install Rust (MSRV)",
        "uses": "dtolnay/rust-toolchain@v1",
        "with": "          toolchain: 1.95.0",
    }
    proof = [step for step in steps if step.get("name") == "Check locked workspace with Rust 1.95.0"]
    require(len(steps) == 4 and steps[:2] == [checkout, install]
            and set(steps[2]) == {"name", "uses", "with"}
            and steps[2]["uses"] == "actions/cache@v6",
            "MSRV must check out the event source and install the exact compiler before its cache and proof")
    require(len(proof) == 1 and steps[-1] == proof[0]
            and set(proof[0]) == {"name", "env", "run"}
            and sections(proof[0]["env"], 10) == {
                "CHECKOUT_SHA": "${{ steps.msrv-checkout.outputs.commit }}",
            }
            and [line.strip() for line in proof[0]["run"].splitlines()] == r"""|
set -euo pipefail
printf 'checkout_sha=%s\n' "$CHECKOUT_SHA"
[[ -n "$CHECKOUT_SHA" && "$CHECKOUT_SHA" == "$GITHUB_SHA" ]]
sha256sum Cargo.lock
RUSTC=$(rustup which --toolchain 1.95.0 rustc)
export RUSTC CARGO_BUILD_RUSTC="$RUSTC"
export RUSTC_WRAPPER="" RUSTC_WORKSPACE_WRAPPER=""
export CARGO_BUILD_RUSTC_WRAPPER="" CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=""
rustc_version=$("$RUSTC" -vV)
printf '%s\n' "$rustc_version"
[[ $'\n'"$rustc_version"$'\n' == *$'\nrelease: 1.95.0\n'* ]]
cargo +1.95.0 -vV
cargo +1.95.0 check --workspace --locked""".splitlines(),
            "MSRV proof must run unconditionally and bind checkout, compiler and locked check")

    # An echoed command or a disabled step supplies no proof.
    for job, command in [
        ("lint", "cargo fmt --all -- --check"),
        ("lint", "cargo clippy --workspace --all-targets --all-features -- -D warnings"),
        ("test", "cargo nextest run --workspace --all-features --profile ci"),
        ("test", "cargo test --workspace --doc"),
        ("crypto-proptests-heavy", "cargo nextest run -p shipper-encrypt --all-features --profile ci"),
        ("security", "cargo audit"),
        ("docs", "cargo doc --workspace --no-deps --document-private-items"),
        ("bdd", "cargo test -p shipper-cli --test bdd_publish -- --nocapture"),
        ("bdd", "cargo test -p shipper-cli --test bdd_resume -- --nocapture"),
        ("bdd", "cargo test -p shipper-cli --test e2e_rehearse -- --nocapture"),
        ("release-build", "cargo build --release"),
        ("cross-platform", "cargo check --workspace --target ${{ matrix.target }}"),
    ]:
        matching = [step for step in job_steps(jobs, job) if step.get("run") == command]
        require(len(matching) == 1 and set(matching[0]) <= {"name", "run", "env"},
                f"{job}: missing unconditional proof: {command}")
        if job == "crypto-proptests-heavy" and matching:
            require(sections(matching[0].get("env", ""), 10).get("PROPTEST_CASES") == '"256"',
                    "deep crypto proof must exercise 256 cases")
    for job, expected in [
        ("install-smoke", [
            ['cargo install --path crates/shipper --locked --root "$RUNNER_TEMP/shipper-install"',
             'echo "$RUNNER_TEMP/shipper-install/bin" >> "$GITHUB_PATH"'],
            ["shipper --version", "shipper --help", "shipper doctor --help",
             "shipper plan --help", "shipper preflight --help"],
        ]),
        ("fuzz-smoke", [[
            f"cargo fuzz run {target} --target x86_64-unknown-linux-gnu -- -max_total_time=60"
            for target in ("load_state", "resolve_token", "schema_version", "release_levels", "redact_output")
        ]]),
    ]:
        scripts = [step for step in job_steps(jobs, job) if "run" in step]
        commands = [[line.strip() for line in step["run"].removeprefix("|").strip().splitlines()]
                    for step in scripts]
        require(all(set(step) <= {"name", "run", "env"} for step in scripts) and commands == expected,
                f"{job}: unconditional smoke commands changed")
    return failures


def check_schedules(workflows):
    # The fuzz summary uses always(), so skipping just its dependencies would
    # still allocate a runner and report a failed campaign on public schedules.
    failures = []
    for name, expected in {
        "fuzz": {
            "check-targets": f"github.event_name != 'schedule' || {SWARM}",
            "fuzz": FULL,
            "fuzz-summary": f"always() && ({FULL})",
        },
        "mutation": {
            "mutants-weekly": FULL,
            "mutants-pr": (
                "github.event_name == 'pull_request' && "
                "(github.event.action != 'labeled' || github.event.label.name == 'mutation' || "
                "github.event.label.name == 'full-ci') && "
                "github.event.pull_request.head.repo.full_name == github.repository && ( "
                "contains(github.event.pull_request.labels.*.name, 'mutation') || "
                "contains(github.event.pull_request.labels.*.name, 'full-ci') )"
            ),
        },
    }.items():
        jobs = sections(sections(workflows[name], 0)["jobs"], 2)
        if jobs.keys() != expected.keys():
            failures.append(f"{name}: account for every job on a scheduled run")
        for job, gate in expected.items():
            condition = sections(jobs.get(job, ""), 4).get("if", "").removeprefix(">\n")
            if scalar(condition, {}) != gate:
                failures.append(f"{name}/{job}: unexpected schedule or event filter")
    return failures


def test_schedules(workflows):
    # The caller already checked the original workflows. Feed every changed
    # copy back through the same validator and check the exact failing job.
    for name, job, predicate in [
        ("fuzz", "check-targets", SWARM),
        ("fuzz", "fuzz", SWARM),
        ("fuzz", "fuzz-summary", SWARM),
        ("mutation", "mutants-weekly", SWARM),
        ("mutation", "mutants-pr", "github.event_name == 'pull_request'"),
    ]:
        original = workflows[name]
        start = original.index(f"\n  {job}:\n")
        changed = original[:start] + original[start:].replace(predicate, "true", 1)
        failures = check_schedules({**workflows, name: changed})
        if failures != [f"{name}/{job}: unexpected schedule or event filter"]:
            raise ValueError(f"{name}/{job}: failed to reject a public schedule")
    print("Passed five rejecting schedule fixtures.")


def test_mutations(text):
    # These mutations change the actual workflow, not a mock expression.
    mutants = [
        ("readiness event removed", "ready_for_review", "converted_to_draft"),
        ("full suite on push", FULL, FULL.replace("'schedule'", "'push'")),
        ("full suite on PRs", "if: *full_suite", "if: always()"),
        ("no weekly checks", "'17 1 * * 0'", "'17 1 * * *'"),
        ("shipper policy disabled", "github.repository == 'EffortlessMetrics/shipper' || ", ""),
        ("swarm policy disabled", " || github.repository == 'EffortlessMetrics/shipper-swarm'", ""),
        ("draft policy allowed", "github.event.pull_request.draft == false", "true"),
        ("fork policy allowed", "github.event.pull_request.head.repo.full_name == github.repository", "true"),
        ("policy check removed", "run: cargo xtask check-process-policy --mode blocking-allowlist", "run: true"),
        ("public schedule enabled", FULL, FULL.replace(SWARM, "true")),
        ("review policy disabled", "||\n      (github.event_name == 'pull_request'", "||\n      (false"),
        ("security not run on push", "if: " + SECURITY, "if: *full_suite"),
        ("skipped audit", "run: cargo audit", "if: false\n        run: cargo audit"),
        ("retired default", "default: github-hosted", "default: self-hosted"),
        ("retired option", "options: [github-hosted]", "options: [github-hosted, self-hosted]"),
        ("unscoped hosted", "runs-on: ubuntu-24.04", "runs-on: self-hosted"),
        ("persisted credentials", "persist-credentials: false", "persist-credentials: true"),
        ("partial commands", "run: cargo test --workspace --doc", "run: true"),
        ("disabled fuzz smoke", "name: Run fuzz targets briefly", "name: Run fuzz targets briefly\n        if: false"),
        ("removed fuzz target", "cargo fuzz run schema_version", "true"),
        ("disabled install", "name: Install shipper facade crate", "name: Install shipper facade crate\n        if: false"),
        ("unverified install", "shipper doctor --help", "true"),
        ("disabled resume BDD", "--test bdd_resume", "--test bdd_publish"),
        ("skipped dependency", "needs: [lint, test]", "needs: [lint]"),
        ("matrix drift", "target: x86_64-unknown-linux-gnu", "target: aarch64-unknown-linux-gnu"),
        ("environment override", "    steps:", '    env:\n      PROPTEST_CASES: "1"\n    steps:'),
        ("permission expansion", "contents: read", "contents: write"),
        ("weakened deep proof", 'PROPTEST_CASES: "256"', 'PROPTEST_CASES: "16"'),
        ("cache mixing", "key: " + CACHE_PREFIX, "key: "),
        ("missing job", "  release-build:", "  omitted-release-proof:"),
        ("unbounded runtime", "timeout-minutes: 75", "timeout-minutes: 360"),
        ("concurrency collision", "'-manual-hosted'", "''"),
        ("unpinned MSRV installation", "toolchain: 1.95.0", "toolchain: stable"),
        ("unpinned MSRV check", "cargo +1.95.0 check --workspace --locked", "cargo check --workspace --locked"),
        ("unlocked MSRV check", "cargo +1.95.0 check --workspace --locked", "cargo +1.95.0 check --workspace"),
        ("disabled MSRV check", "name: Check locked workspace with Rust 1.95.0",
         "name: Check locked workspace with Rust 1.95.0\n        if: false"),
        ("misbound MSRV checkout", "steps.msrv-checkout.outputs.commit", "github.sha"),
        ("MSRV compiler assertion removed", "release: 1.95.0", "release:"),
        ("missing MSRV lock digest", "sha256sum Cargo.lock", "true"),
        ("MSRV compiler not bound", 'export RUSTC CARGO_BUILD_RUSTC="$RUSTC"', "export CARGO_BUILD_RUSTC"),
        ("MSRV compiler probe drift", 'rustc_version=$("$RUSTC" -vV)', "rustc_version=$(rustc -vV)"),
        ("MSRV wrappers retained", 'export RUSTC_WRAPPER="" RUSTC_WORKSPACE_WRAPPER=""',
         "export RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER"),
        ("waived failure", "    steps:", "    continue-on-error: true\n    steps:"),
    ]
    mutants.extend([
        ("wrong PR target", "  pull_request:\n    branches: [main]", "  pull_request:\n    branches: [never-policy-target]"),
        ("missing PR target", "  pull_request:\n    branches: [main]", "  pull_request:"),
        ("narrowed PR paths", "  pull_request:\n    branches: [main]", "  pull_request:\n    paths: [only-this-path]\n    branches: [main]"),
        ("disabled report", "name: Unified policy report\n        if: always()", "name: Unified policy report\n        if: false"),
        ("success-only report", "name: Unified policy report\n        if: always()", "name: Unified policy report\n        if: success()"),
        ("masked report failure", "run: cargo xtask policy-report", "run: cargo xtask policy-report || true"),
        ("disabled upload", "name: Upload policy reports\n        if: always()", "name: Upload policy reports\n        if: false"),
        ("success-only upload", "name: Upload policy reports\n        if: always()", "name: Upload policy reports\n        if: success()"),
        ("wrong report name", "name: policy-reports", "name: unrelated-reports"),
        ("wrong report path", "path: target/policy/", "path: target/other/"),
        ("waived missing reports", "if-no-files-found: error", "if-no-files-found: warn"),
        ("changed report retention", "retention-days: 30", "retention-days: 1"),
    ])
    for command in POLICY_CHECKS:
        run = "run: " + command
        mutants.extend([
            ("disabled " + command, run, "if: false\n        " + run),
            ("masked " + command, run, run + " || true"),
            ("echoed " + command, run, 'run: |\n          echo "' + run + '"'),
        ])
    # Preserve the contents of every step while breaking evidence ordering.
    def policy_step(name):
        start = text.index("      - name: " + name + "\n")
        return text[start:text.index("\n\n", start)]

    for name, earlier, later in [
        ("late report", "Unified policy report", "check-file-policy (blocking-allowlist)"),
        ("early upload", "check-doc-contracts (advisory)", "Upload policy reports"),
    ]:
        left, right = policy_step(earlier), policy_step(later)
        mutants.append((name, left + "\n\n" + right, right + "\n\n" + left))

    for name, old, new in mutants:
        if old not in text:
            raise ValueError(f"mutation fixture no longer reaches {name}")
        if not check(text.replace(old, new, 1)):
            raise ValueError(f"checker accepted invalid fixture: {name}")
    print(f"Passed {len(mutants)} rejecting workflow fixtures.")


def test_msrv_invocation(text):
    jobs = sections(sections(text, 0)["jobs"], 2)
    script = job_steps(jobs, "msrv")[-1]["run"].split("\n", 1)[1]
    with TemporaryDirectory() as directory:
        root = Path(directory)
        # A space in the compiler pathname also checks that the probe quotes it.
        compiler = root / "toolchain rustc"
        stubs = {
            "rustup": """[[ "$*" == "which --toolchain 1.95.0 rustc" ]] || exit 10
printf '%s\\n' "$TEST_COMPILER" """,
            "toolchain rustc": """[[ "$*" == "-vV" ]] || exit 11
printf '%s\\n' 'release: 1.95.0'""",
            "rustc": "printf '%s\\n' 'release: 1.95.0'",
            "cargo": """[[ "$RUSTC" == "$TEST_COMPILER" && "$CARGO_BUILD_RUSTC" == "$TEST_COMPILER" ]] || exit 12
[[ -z "$RUSTC_WRAPPER" && -z "$RUSTC_WORKSPACE_WRAPPER" ]] || exit 13
[[ -z "$CARGO_BUILD_RUSTC_WRAPPER" && -z "$CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER" ]] || exit 14
printf '%s\\n' "$*" >> cargo-invocations""",
        }
        for name, body in stubs.items():
            path = root / name
            path.write_text("#!/bin/bash\n" + body + "\n", encoding="utf-8")
            path.chmod(0o755)
        (root / "Cargo.lock").write_text("fixture lockfile\n", encoding="utf-8")
        env = dict(os.environ, PATH=f"{root}{os.pathsep}{os.environ['PATH']}",
                   CHECKOUT_SHA="a" * 40, GITHUB_SHA="a" * 40, TEST_COMPILER=str(compiler))
        for key in ("RUSTC", "CARGO_BUILD_RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER",
                    "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"):
            env[key] = "/fixture/ambient-override"
        result = subprocess.run(["bash", "-c", script], cwd=root, env=env, capture_output=True, text=True)
        calls = root / "cargo-invocations"
        if result.returncode or not calls.exists() or calls.read_text(encoding="utf-8").splitlines() != [
            "+1.95.0 -vV", "+1.95.0 check --workspace --locked",
        ]:
            raise ValueError(f"MSRV proof did not bind pinned rustc and reset inherited wrappers: {result.stderr}")
    print("Passed MSRV invocation fixture with conflicting ambient compiler and wrappers.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--test", action="store_true", help="also exercise rejecting workflow fixtures")
    parser.add_argument("--workflow", type=Path, help="check one standalone ci.yml fixture")
    args = parser.parse_args()
    workflow = args.workflow or Path(".github/workflows/ci.yml")
    text = workflow.read_text(encoding="utf-8")
    failures = check(text)
    if args.workflow is None:
        schedules = {
            name: workflow.with_name(f"{name}.yml").read_text(encoding="utf-8")
            for name in ("fuzz", "mutation")
        }
        failures.extend(check_schedules(schedules))
    if failures:
        for failure in failures:
            print(f"ERROR: {failure}", file=sys.stderr)
        return 1
    print("Hosted triggers, twelve jobs, executable policy proof, MSRV receipt and report retention verified.")
    if args.test:
        if args.workflow is None:
            test_schedules(schedules)
        test_mutations(text)
        test_msrv_invocation(text)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        sys.exit(1)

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
import tomllib


SWARM = "github.repository == 'EffortlessMetrics/shipper-swarm'"
FULL = f"github.event_name == 'workflow_dispatch' || (github.event_name == 'schedule' && {SWARM})"
BASELINE = "github.event_name == 'merge_group' || " + FULL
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
CHANNELS = {"cross-platform": "stable", "fuzz-smoke": "nightly"}
ARTIFACTS = {
    "policy": ("policy-reports", "target/policy/", "30"),
    "test": ("junit-tests", "target/nextest/ci/junit.xml", "14"),
    "crypto-proptests-heavy": ("junit-crypto-heavy", "target/nextest/ci/junit.xml", "14"),
    "release-build": ("shipper-linux-x86_64", "target/release/shipper", "7"),
}
LINT_CACHE = "hosted-ci-${{ runner.os }}-cargo-lint-${{ env.RUSTUP_TOOLCHAIN }}-"
TEST_CACHE = "hosted-ci-${{ runner.os }}-cargo-tests-${{ env.RUSTUP_TOOLCHAIN }}-"
STABLE_CACHE = "hosted-ci-${{ runner.os }}-stable-${{ matrix.target }}-${{ steps.stable.outputs.cachekey }}-"
CACHE_SCOPES = {"lint": LINT_CACHE, "test": TEST_CACHE, "bdd": TEST_CACHE, "cross-platform": STABLE_CACHE}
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

# Each tuple is the complete list of run steps between setup and upload.
# An extra command can change GITHUB_ENV or replace a report before upload.
WORKSPACE_TEST = "cargo nextest run --workspace --locked --all-features --profile ci"
REPORT = "cargo xtask policy-report"
MSRV_CHECK = r"""|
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
cargo +1.95.0 check --workspace --locked"""
COMMANDS = {
    "lint": ("cargo fmt --all -- --check",
             "cargo clippy --workspace --locked --all-targets --all-features -- -D warnings"),
    # The advisory report would overwrite enforced results if run last.
    "policy": (POLICY_CHECKS[0], REPORT, *POLICY_CHECKS[1:]),
    "test": (WORKSPACE_TEST, "cargo test --workspace --locked --doc"),
    "install-smoke": (
        '|\ncargo install --path crates/shipper --locked --root "$RUNNER_TEMP/shipper-install"\n'
        'echo "$RUNNER_TEMP/shipper-install/bin" >> "$GITHUB_PATH"',
        "|\nshipper --version\nshipper --help\nshipper doctor --help\n"
        "shipper plan --help\nshipper preflight --help",
    ),
    "crypto-proptests-heavy": ("cargo nextest run -p shipper-encrypt --locked --all-features --profile ci",),
    "msrv": (MSRV_CHECK,),
    "security": ("cargo audit",),
    "docs": ("cargo doc --workspace --locked --no-deps --document-private-items",),
    "bdd": tuple(f"cargo test -p shipper-cli --locked --test {test} -- --nocapture"
                 for test in ("bdd_publish", "bdd_resume", "e2e_rehearse")),
    "fuzz-smoke": ("|\n" + "\n".join(
        f"cargo fuzz run {target} --target x86_64-unknown-linux-gnu -- -max_total_time=60"
        for target in ("load_state", "resolve_token", "schema_version", "release_levels", "redact_output")
    ),),
    "cross-platform": ("cargo +stable check --workspace --locked --target ${{ matrix.target }}",),
    "release-build": ("cargo build --release --locked",),
}
INSTALLERS = {
    "test": "cargo-nextest", "crypto-proptests-heavy": "cargo-nextest",
    "fuzz-smoke": "cargo-fuzz", "security": "cargo-audit",
}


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


def check_setup(job, checkout, rust, require):
    expected = {"uses": "actions/checkout@v7.0.1", "with": "          persist-credentials: false"}
    inputs = {"toolchain": "${{ env.RUSTUP_TOOLCHAIN }}"}
    fields = {"name", "uses", "with"}
    if job == "msrv":
        expected["id"] = "msrv-checkout"
        inputs["toolchain"] = "1.95.0"
        require(rust.get("name") == "Install Rust (MSRV)", "MSRV install step changed")
    elif job == "lint":
        inputs["components"] = "rustfmt, clippy"
    elif job == "test":
        inputs["components"] = "clippy"
    elif job == "fuzz-smoke":
        inputs["components"] = "rust-src"
    elif job == "cross-platform":
        inputs["targets"] = "${{ matrix.target }}"
        fields.add("id")
        require(rust.get("id") == "stable", "bind the target cache to the stable compiler")
    require(checkout == expected, f"{job}: check out the event source without persisting credentials")
    require(set(rust) == fields and rust["uses"] == "dtolnay/rust-toolchain@v1"
            and sections(rust["with"], 10) == inputs,
            f"{job}: install the selected toolchain and components unconditionally")


def check_build_cache(job, step, require):
    action = "actions/cache/restore@v6" if job == "bdd" else "actions/cache@v6"
    require(set(step) == {"name", "uses", "with"} and step["uses"] == action,
            f"{job}: expected one unconditional {action} step")
    inputs = sections(step.get("with", ""), 10)
    prefix = inputs.get("restore-keys", "")
    digest = ("${{ hashFiles('**/Cargo.lock', 'fuzz/Cargo.toml') }}" if job == "fuzz-smoke"
              else "${{ hashFiles('**/Cargo.lock') }}")
    require(set(inputs) == {"key", "restore-keys", "path"} and prefix.startswith(CACHE_PREFIX)
            and inputs.get("key") == prefix + digest, f"{job}: keep cache writes and restores scoped together")
    if job in CACHE_SCOPES:
        require(prefix == CACHE_SCOPES[job], f"{job}: build cache scope changed")
    # Never restore a previous run's JUnit, policy results or uploaded binary.
    if job in ("lint", "policy", "test", "crypto-proptests-heavy", "bdd"):
        targets = ["target/debug"]
    elif job == "release-build":
        targets = ["target/release/.fingerprint", "target/release/build", "target/release/deps"]
    elif job == "fuzz-smoke":
        targets = ["target", "fuzz/target"]
    else:
        targets = ["target"]
    require(inputs.get("path", "").split() == ["|", "~/.cargo/registry", "~/.cargo/git", *targets],
            f"{job}: cache build outputs without reports or uploaded binaries")
    return prefix


def check_command(job, step, command, require):
    expected = {"name": step.get("name"), "run": command}
    if command == REPORT:
        expected["if"] = "always()"
    elif command == "cargo xtask check-network-policy --mode blocking-allowlist":
        expected["id"] = "enforce"
    elif command == WORKSPACE_TEST:
        expected["env"] = {"INSTA_UPDATE": '"no"', "PROPTEST_CASES": '"16"', "PROPTEST_MAX_SHRINK_ITERS": '"1000"'}
    elif job == "crypto-proptests-heavy":
        expected["env"] = {"INSTA_UPDATE": '"no"', "PROPTEST_CASES": '"256"'}
    elif job == "msrv":
        expected["name"] = "Check locked workspace with Rust 1.95.0"
        expected["env"] = {"CHECKOUT_SHA": "${{ steps.msrv-checkout.outputs.commit }}"}
    elif job == "security":
        expected["id"] = "audit"
    elif job == "docs":
        expected["env"] = {"RUSTDOCFLAGS": "-Dwarnings"}
    actual = step.copy()
    if "env" in actual:
        actual["env"] = sections(actual["env"], 10)
    if "run" in actual:
        actual["run"] = "\n".join(line.strip() for line in actual["run"].splitlines())
    require(actual == expected, f"{job}: expected ordered command and environment for {command.splitlines()[-1]}")


def check_upload(job, step, require):
    name, path, days = ARTIFACTS[job]
    condition = {} if job == "release-build" else {"if": "always()"}
    require(set(step) == {"name", "uses", "with", *condition}
            and step["uses"] == "actions/upload-artifact@v7"
            and step.get("if") == condition.get("if")
            and sections(step["with"], 10) == {
                "name": name, "path": path, "retention-days": days, "if-no-files-found": "error",
            }, f"{job}: upload the expected artifact last and fail if missing")


def check_steps(job, steps, require):
    """Consume each step once, including the tools that precede the checks."""
    commands = COMMANDS[job]
    cached = job != "security"
    count = 2 + (job in INSTALLERS) + cached + len(commands) + (job in ARTIFACTS)
    if len(steps) != count:
        require(False, f"{job}: expected {count} ordered steps, found {len(steps)}")
        return
    sequence = iter(steps)
    check_setup(job, next(sequence), next(sequence), require)
    if job in INSTALLERS:
        step = next(sequence)
        tool = INSTALLERS[job]
        if tool == "cargo-audit":
            valid = set(step) == {"name", "uses"} and step["uses"] == "taiki-e/install-action@cargo-audit"
        else:
            valid = (set(step) == {"name", "uses", "with"} and step["uses"] == "taiki-e/install-action@v2"
                     and sections(step["with"], 10) == {"tool": tool})
        require(valid, f"{job}: install {tool} unconditionally")
    prefix = check_build_cache(job, next(sequence), require) if cached else None
    for command in commands:
        check_command(job, next(sequence), command, require)
    if job in ARTIFACTS:
        check_upload(job, next(sequence), require)
    return prefix


def check(text):
    failures = []

    def require(condition, message):
        if not condition:
            failures.append(message)

    document = sections(text, 0)
    require("defaults" not in document, "workflow defaults can override the compiler or hide failed commands")
    jobs = sections(document.get("jobs", ""), 2)
    require(set(jobs) == set(JOBS), "full CI must retain exactly twelve hosted jobs")
    events = sections(document.get("on", ""), 2)
    require(set(events) == {"workflow_call", "workflow_dispatch", "schedule"},
            "expect reusable queue checks, explicit dispatch and weekly runs")
    require(events.get("schedule", "").strip() == "- cron: '17 1 * * 0'", "full suite must run weekly")
    call = sections(events.get("workflow_call", ""), 4)
    results = sections(call.get("outputs", ""), 6)
    require(set(call) == {"outputs"} and set(results) == {"policy", "audit"},
            "the queue must receive two results without workflow inputs or secrets")
    for key, job in [("policy", "policy"), ("audit", "security")]:
        require(sections(results.get(key, ""), 8) == {"value": "${{ jobs." + job + ".outputs.verified }}"},
                f"missing {key} job result")
    inputs = sections(sections(events.get("workflow_dispatch", ""), 4).get("inputs", ""), 6)
    route = sections(inputs.get("runner_route", ""), 8)
    require(set(inputs) == {"runner_route"} and route.get("type") == "choice"
            and route.get("default") == "github-hosted" and route.get("options") == "[github-hosted]",
            "dispatch must default to the only supported hosted route")
    require(document.get("permissions", "").strip() == "contents: read", "CI must retain read-only permissions")
    require(sections(document.get("env", ""), 2) == {
        "RUSTUP_TOOLCHAIN": '"1.95.0"', "RUSTFLAGS": "-Dwarnings", "CARGO_TERM_COLOR": "always",
        "CARGO_INCREMENTAL": '"0"', "CARGO_PROFILE_DEV_DEBUG": '"0"', "CARGO_PROFILE_TEST_DEBUG": '"0"',
    }, "full CI must retain the Rust pin, warnings and build profile")
    expected_group = ("ci-${{ github.ref }}${{ github.event_name == 'workflow_dispatch' && "
                      "'-manual-hosted' || github.event_name == 'schedule' && '-weekly' || '' }}")
    concurrency = sections(document.get("concurrency", ""), 2)
    require(concurrency.get("group") == expected_group, "keep manual and weekly runs isolated from queue groups")
    require(concurrency.get("cancel-in-progress") == "true", "repeated runs must remain cancellable")
    require("continue-on-error:" not in text, "full CI must not waive failed checks")
    writers = set()
    for job, timeout in JOBS.items():
        fields = sections(jobs.get(job, ""), 4)
        gate = BASELINE if job in ("policy", "security") else FULL
        condition = fields.get("if", "")
        require(scalar(condition, {"full_suite": FULL}) == gate, f"{job}: event or trust boundary changed")
        if job == "lint":
            require(condition.startswith("&full_suite "), "the shared full-suite condition must exist")
        require(fields.get("runs-on") == "ubuntu-24.04", f"{job}: expected GitHub-hosted Ubuntu")
        require(fields.get("timeout-minutes") == str(timeout), f"{job}: runtime budget changed")
        steps = job_steps(jobs, job)
        deps = DEPENDENCIES.get(job)
        require(fields.get("needs") == ("[" + ", ".join(deps) + "]" if deps else None),
                f"{job}: dependencies changed")
        allowed = {"name", "if", "runs-on", "timeout-minutes", "steps"}
        if job in CHANNELS:
            allowed.add("env")
            require(sections(fields.get("env", ""), 6) == {"RUSTUP_TOOLCHAIN": CHANNELS[job]},
                    f"{job}: expected {CHANNELS[job]} for setup and execution")
        prefix = check_steps(job, steps, require)
        if prefix and job != "bdd":
            require(not any(prefix.startswith(p) or p.startswith(prefix) for p in writers),
                    f"{job}: overlapping build cache writers")
            writers.add(prefix)
        if job in ("policy", "security"):
            allowed.add("outputs")
            step = "enforce" if job == "policy" else "audit"
            require(sections(fields.get("outputs", ""), 6) ==
                    {"verified": "${{ steps." + step + ".outcome }}"}, f"{job}: proof output changed")
        if deps:
            allowed.add("needs")
        if job == "cross-platform":
            allowed.add("strategy")
            require(" ".join(fields.get("strategy", "").split()) ==
                    "fail-fast: false matrix: include: - target: x86_64-unknown-linux-gnu",
                    "target matrix changed")
        require(set(fields) == allowed, f"{job}: unexpected environment or permission override")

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
            "mutants-pr": "github.event_name == 'merge_group'",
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
        ("mutation", "mutants-pr", "github.event_name == 'merge_group'"),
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
        ("direct PR trigger", "  workflow_call:", "  pull_request:\n  workflow_call:"),
        ("redundant main build", "  workflow_call:", "  push:\n  workflow_call:"),
        ("no queue invocation", "  workflow_call:", "  merge_group:"),
        ("queue secrets", "  workflow_call:", "  workflow_call:\n    secrets: inherit"),
        ("full suite on group", FULL, FULL.replace("'schedule'", "'merge_group'")),
        ("full suite on PRs", "if: *full_suite", "if: always()"),
        ("no weekly checks", "'17 1 * * 0'", "'17 1 * * *'"),
        ("wrong policy output", "jobs.policy.outputs.verified", "jobs.security.outputs.verified"),
        ("skipped policy", "steps.enforce.outcome", "'success'"),
        ("unbound audit", "id: audit", "id: other"),
        ("unbound policy", "id: enforce", "id: other"),
        ("policy check removed", "run: cargo xtask check-process-policy --mode blocking-allowlist", "run: true"),
        ("public schedule enabled", FULL, FULL.replace(SWARM, "true")),
        ("no group policy", "if: " + BASELINE, "if: *full_suite"),
        ("no group audit", "verified: ${{ steps.audit.outcome }}\n    if: " + BASELINE,
         "verified: ${{ steps.audit.outcome }}\n    if: *full_suite"),
        ("skipped audit", "run: cargo audit", "if: false\n        run: cargo audit"),
        ("retired default", "default: github-hosted", "default: self-hosted"),
        ("retired option", "options: [github-hosted]", "options: [github-hosted, self-hosted]"),
        ("unscoped hosted", "runs-on: ubuntu-24.04", "runs-on: self-hosted"),
        ("persisted credentials", "persist-credentials: false", "persist-credentials: true"),
        ("partial commands", "run: cargo test --workspace --locked --doc", "run: true"),
        ("disabled fuzz smoke", "name: Run fuzz targets briefly", "name: Run fuzz targets briefly\n        if: false"),
        ("removed fuzz target", "cargo fuzz run schema_version", "true"),
        ("disabled install", "name: Install shipper facade crate", "name: Install shipper facade crate\n        if: false"),
        ("unverified install", "shipper doctor --help", "true"),
        ("disabled resume BDD", "--test bdd_resume", "--test bdd_publish"),
        ("skipped dependency", "needs: [lint, test]", "needs: [lint]"),
        ("matrix drift", "target: x86_64-unknown-linux-gnu", "target: aarch64-unknown-linux-gnu"),
        ("environment override", "    steps:", '    env:\n      PROPTEST_CASES: "1"\n    steps:'),
        ("permission expansion", "contents: read", "contents: write"),
        ("masked shell failure", "\non:\n", "\ndefaults:\n  run:\n    shell: bash {0}\n\non:\n"),
        ("weakened deep proof", 'PROPTEST_CASES: "256"', 'PROPTEST_CASES: "16"'),
        ("cache mixing", "key: " + CACHE_PREFIX, "key: "),
        ("floating workspace", 'RUSTUP_TOOLCHAIN: "1.95.0"', "RUSTUP_TOOLCHAIN: stable"),
        ("unbound setup", "toolchain: ${{ env.RUSTUP_TOOLCHAIN }}", "toolchain: stable"),
        ("missing test clippy", "components: clippy", "components: rustfmt"),
        ("step override", 'INSTA_UPDATE: "no"', "RUSTUP_TOOLCHAIN: stable"),
        ("inline override", "run: cargo fmt", "env: {RUSTUP_TOOLCHAIN: stable}\n        run: cargo fmt"),
        ("snapshot edits", 'INSTA_UPDATE: "no"', 'INSTA_UPDATE: "always"'),
        ("weakened tests", 'PROPTEST_CASES: "16"', 'PROPTEST_CASES: "1"'),
        ("waived doc warnings", "RUSTDOCFLAGS: -Dwarnings", "RUSTDOCFLAGS: -Awarnings"),
        ("wrong fuzz channel", "RUSTUP_TOOLCHAIN: nightly", "RUSTUP_TOOLCHAIN: stable"),
        ("wrong target setup", "RUSTUP_TOOLCHAIN: stable", "RUSTUP_TOOLCHAIN: nightly"),
        ("unselected stable check", "cargo +stable check", "cargo check"),
        ("repeated target setup", "run: cargo +stable check",
         "run: rustup target add ${{ matrix.target }}\n      - name: Check\n        run: cargo +stable check"),
        ("unlocked nextest", "nextest run --workspace --locked", "nextest run --workspace"),
        ("unlocked release build", "build --release --locked", "build --release"),
        ("broad lint restore", "restore-keys: " + LINT_CACHE, "restore-keys: hosted-ci-${{ runner.os }}-cargo-"),
        ("stale reports", "target/debug\n          key: hosted-ci-${{ runner.os }}-cargo-policy-",
         "target\n          key: hosted-ci-${{ runner.os }}-cargo-policy-"),
        ("stale JUnit", "target/debug\n          key: " + TEST_CACHE, "target\n          key: " + TEST_CACHE),
        ("duplicate test cache writer", "actions/cache/restore@v6", "actions/cache@v6"),
        ("disabled test restore", "uses: actions/cache/restore@v6", "uses: actions/cache/restore@v6\n        if: false"),
        ("wrong crypto cache", "key: hosted-ci-${{ runner.os }}-cargo-crypto-heavy-", "key: " + TEST_CACHE),
        ("colliding writers", "hosted-ci-${{ runner.os }}-cargo-crypto-heavy-${{ hashFiles('**/Cargo.lock') }}\n"
         "          restore-keys: hosted-ci-${{ runner.os }}-cargo-crypto-heavy-",
         TEST_CACHE + "${{ hashFiles('**/Cargo.lock') }}\n          restore-keys: " + TEST_CACHE),
        ("unstamped stable cache", STABLE_CACHE, CACHE_PREFIX),
        ("wrong JUnit source", "path: target/nextest/ci/junit.xml", "path: target/other.xml"),
        ("missing binary", "shipper\n          if-no-files-found: error",
         "shipper\n          if-no-files-found: warn"),
        ("extra environment write", "      - name: Build release\n",
         "      - name: Select other Rust\n        run: echo RUSTUP_TOOLCHAIN=stable >> \"$GITHUB_ENV\"\n\n"
         "      - name: Build release\n"),
        ("overwritten JUnit", "      - name: Run doc tests\n",
         "      - name: Partial suite\n"
         "        run: cargo nextest run --locked --profile ci -p shipper-cli --test bdd_publish\n\n"
         "      - name: Run doc tests\n"),
        ("extra checkout", "      - name: Run doc tests\n",
         "      - uses: actions/checkout@v7.0.1\n\n      - name: Run doc tests\n"),
        ("installer drift", "tool: cargo-nextest", "tool: cargo-audit"),
        ("disabled installer", "name: Install cargo-nextest", "name: Install cargo-nextest\n        if: false"),
        ("missing lock digest", "cargo-policy-${{ hashFiles('**/Cargo.lock') }}",
         "cargo-policy-${{ hashFiles('**/Cargo.toml') }}"),
        ("stale binary", "target/release/.fingerprint", "target/release"),
        ("stale binary sibling", "target/release/deps", "target/release/shipper"),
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
        toolchain = tomllib.loads(Path("rust-toolchain.toml").read_text(encoding="utf-8"))
        if toolchain.get("toolchain", {}).get("channel") != "1.95.0":
            failures.append("full CI must agree with the checkout's Rust pin")
        schedules = {
            name: workflow.with_name(f"{name}.yml").read_text(encoding="utf-8")
            for name in ("fuzz", "mutation")
        }
        failures.extend(check_schedules(schedules))
    if failures:
        for failure in failures:
            print(f"ERROR: {failure}", file=sys.stderr)
        return 1
    print("Hosted triggers, twelve jobs, toolchains, locked builds, policy and artifact settings verified.")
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

# Testing Guide

This document covers the testing infrastructure, conventions, and commands for the
shipper workspace.

---

## Test Types Overview

| Type | Location | Runner | Purpose |
|------|----------|--------|---------|
| **Unit tests** | `#[cfg(test)] mod tests` in source files | `cargo test --workspace` / `cargo nextest run --workspace` | Verify individual functions and modules |
| **Integration tests** | `crates/shipper-cli/tests/e2e_*.rs`, `cli_e2e.rs` | `cargo test -p shipper-cli` | CLI end-to-end against mock registries |
| **BDD tests** | `crates/shipper-cli/tests/bdd_*.rs` + `features/*.feature` | `cargo test -p shipper-cli --test bdd_publish` | Scenario-driven publish/resume/preflight |
| **Snapshot tests** | `crates/shipper-cli/tests/cli_snapshots.rs` and crate-local snapshot tests | `cargo test --workspace` + `cargo insta review` | Pin CLI help text, plans, and structured output |
| **Property tests** | `crates/shipper-core/src/property_tests.rs` and inline modules throughout the workspace | `cargo test --workspace` | Verify invariants hold for arbitrary inputs |
| **Stress tests** | `crates/shipper-core/src/stress_tests.rs` | `cargo test -p shipper-core --lib stress_tests` | Concurrent state access and lock contention |
| **Fuzz tests** | `fuzz/fuzz_targets/*.rs` | `cargo +nightly fuzz run <target>` | Find panics/crashes from malformed input |
| **Mutation tests** | Selected crates or changed files | `cargo mutants` | Detect undertested code via code mutations |
| **Doc tests** | Inline in source | `cargo test --workspace --doc` | Validate documentation examples |

---

## Running Tests

[Cargo.toml](../Cargo.toml) sets the root `default-members` to `shipper` and
`shipper-cli`. Plain `cargo test` selects those packages' tests. Dependencies
such as `shipper-core` are compiled, but their own test targets are not selected.
Use `--workspace` to include the engine, support crates, and xtask. The `fuzz/`
package is excluded from the product workspace and has its own commands below.

### Standalone Rust consumer

When changing the facade, engine features, planning, preflight or event
types, run the [embedding example](../fixtures/embedding/README.md).
It has its own lockfile and workspace, so root workspace tests do not
compile it. The check uses a POSIX shell, `jq`, and a loopback registry.

```sh
cargo fetch --locked --manifest-path fixtures/embedding/Cargo.toml
sh fixtures/embedding/check.sh
```

The offline check builds the facade with its default CLI feature disabled,
checks the normal dependency graph and compares a typed preflight result
with the saved event. See the example for the expected `NotProven` verdict.

### Workspace tests

Run these commands from the checkout so rustup can read
[`rust-toolchain.toml`](../rust-toolchain.toml). If you normally use another
compiler, install the pinned toolchain once with
`rustup toolchain install 1.95.0 --profile minimal --component rustfmt --component clippy`.
The synthetic release archive test uses this pin even when the outer test
runner uses `+stable`. It disables automatic toolchain downloads. The release
verifier still checks the actual Rust and Cargo versions.

```bash
# Standard runner: workspace tests and doc tests, with all features
cargo test --workspace --all-features --locked

# With nextest (used in CI); run doc tests separately
cargo nextest run --workspace --all-features --locked

# CI profile (retries, JUnit output)
cargo nextest run --workspace --all-features --locked --profile ci
```

Nextest runs test binaries; it does not replace the doc-test command below.
These commands retain the runners' normal ignored-test filters.

### Running inside a Linux container

Use a container init that reaps orphaned children, such as Docker's
`--init`. Without one, even a stopped subprocess can leave a zombie in
its process group. The [cleanup checks](failure-modes.md#unix-subprocess-cleanup)
then correctly refuse to report an empty group.

If the container is already running and Tini is installed, run the tests
under Tini in subreaper mode. The first command checks the affected cases.

```bash
tini -s -- cargo test --locked -p shipper-core --lib -- \
  ops::process::timeout::cleanup_tests cargo_publish_with_timeout_captures_timed_out_flag
tini -s -- cargo test --workspace --all-features --locked
```

Keep the original cleanup assertions. If a failure persists, inspect the
reported child status, process group and captured output.

### Quick default-member check

```bash
cargo test --locked # shipper + shipper-cli only
```

Use this shortcut when those two packages are the intended scope. It does not
establish workspace-wide test coverage.

### Specific crate

```bash
cargo test -p shipper           # install facade + curated re-export tests
cargo test -p shipper-cli       # CLI adapter + integration tests
cargo test -p shipper-core      # engine/library tests
cargo test -p shipper-cargo-failure  # failure classifier
```

### Test the packaged CLI

Cargo verifies the build of each package. To compile the integration tests
as a downstream maintainer would, use the unpacked archives in a fresh
directory. In a checkout, the tests also read the CI templates, release
workflow and examples from the configuration, recovery, readiness, state files
and GitHub Actions guides. A missing file fails its test.
In a Git-backed Cargo archive those files live outside the crate, so the
test runner marks the corresponding cases as ignored and prints the reason.

The example also runs the core metadata tests. Check that
`workspace_metadata_loads_current_workspace` passes in the unpacked
`shipper-core` directory. Its workspace contains only that package.

When comparing package checksums, use the same commit and Cargo version.
Check `git rev-parse HEAD` and `cargo -V` first. A checksum covers the
compressed `.crate` file. Two Cargo versions can compress identical contents
differently, which also changes the sibling checksums in the packaged
`Cargo.lock` files. Investigate any remaining differences before using
the archives.

Before publication, the matching sibling versions may be unavailable on
crates.io. Run this Bash example from a clean checkout after the workspace
tests have cached the development dependencies. Keep the checkout's Rust
toolchain when changing directories. The core tests start `cargo metadata`,
which needs the same offline sibling packages as the test build.

After the core tests, rename the temporary configuration and pass it to
the CLI build with `--config`. This keeps the CLI's fixture workspaces
from inheriting the patches. Otherwise Cargo can add unused patches to
their lockfiles and make a clean Git fixture look dirty.

The unpacked crates also lose the workspace's test profiles. Copy the
two optimization settings below so the encrypted status checks can
finish within their process timeouts. They exercise all 600,000 PBKDF2
iterations. A timed-out child can have no exit code and empty output.

```bash
(
  set -eu
  export RUSTUP_TOOLCHAIN=1.95.0
  stage=$(mktemp -d)
  stage=$(cd "$stage" && pwd -P)
  echo "Package and test builds are in $stage"
  CARGO_TARGET_DIR="$stage" CARGO_BUILD_BUILD_DIR="$stage" \
    cargo package --workspace --locked --exclude xtask
  cd "$stage/package"
  mkdir .cargo
  {
    echo '[patch.crates-io]'
    for manifest in shipper-*/Cargo.toml; do
      dir=${manifest%/Cargo.toml}
      name=${dir%%-[0-9]*}
      [[ $name == shipper || $name == shipper-cli ]] && continue
      printf '%s = { path = "%s" }\n' "$name" "$dir"
    done
    echo '[profile.test.package.shipper-encrypt]'
    echo 'opt-level = 3'
    echo '[profile.test.package.sha2]'
    echo 'opt-level = 3'
  } > .cargo/config.toml
  export CARGO_NET_OFFLINE=true
  export CARGO_TARGET_DIR="$stage/tests"
  export CARGO_BUILD_BUILD_DIR="$CARGO_TARGET_DIR"
  cargo test --manifest-path shipper-core-*/Cargo.toml --lib workspace_metadata_
  mv .cargo/config.toml .cargo/siblings.toml
  cargo --config .cargo/siblings.toml test \
    --manifest-path shipper-cli-*/Cargo.toml \
    --test e2e_doctor_summary --test e2e_status_durable
  cargo --config .cargo/siblings.toml test \
    --manifest-path shipper-cli-*/Cargo.toml --no-run
)
```

Drop `--no-run` to run the packaged suite. Start with a new directory for
each candidate, even at the same version. Cargo normalizes archive timestamps
and a reused build directory can supply stale build scripts. Cargo also
caches sibling sources by temporary registry path in your Cargo home.
Recreating an old path can select those sources again.

Keep both variables set to the same absolute path. If Cargo 1.95 sees a
relative path and an absolute path for the same directory, it can wait
on its own artifact lock. Remove the printed temporary directory once
you finish inspecting the results.

To check just the recovery examples from a checkout, run
`cargo test --locked -p shipper-cli --test e2e_publish recovery_guide`.
These tests replay the sample journal, read the sample receipt and compare
the documented waits with the registry client's polling events using a
temporary local index. They require no registry or publish credentials.

### Specific test binary or name

```bash
# A specific integration test binary
cargo test --test cli_e2e -p shipper-cli

# Substring match on test name
cargo test -p shipper-core --lib package_state_roundtrip

# Exact fully qualified test name
cargo test -p shipper-core --lib property_tests::tests::package_state_roundtrip -- --exact
```

### Doc tests

```bash
cargo test --workspace --doc --locked
```

### Snapshot tests

Snapshots are managed by [insta](https://insta.rs). In CI, `INSTA_UPDATE=no`
prevents auto-updating; new/changed snapshots fail the build.

```bash
# Run snapshot tests
cargo test --test cli_snapshots -p shipper-cli

# Review pending snapshot changes interactively
cargo insta review

# Accept all pending snapshots
cargo insta accept
```

CLI integration snapshots live under `crates/shipper-cli/tests/snapshots/`;
other crates also keep snapshots beside their tests.

### BDD tests

BDD tests implement scenarios from the `features/*.feature` files. They use
`assert_cmd` + `tiny_http` mock registries and run as regular Rust integration
tests.

```bash
cargo test -p shipper-cli --test bdd_publish

# Other BDD suites
cargo test -p shipper-cli --test bdd_preflight
cargo test -p shipper-cli --test bdd_resume
cargo test -p shipper-cli --test bdd_parallel
cargo test -p shipper-cli --test bdd_micro_backends
```

Feature files in `features/`:

- `publish_resume.feature` — publish + resume lifecycle
- `preflight_checks.feature` — preflight verification scenarios
- `parallel_levels.feature` — parallel level grouping

The required workspace nextest command includes the BDD integration binaries.
The broader [CI workflow](../.github/workflows/ci.yml) also has a dedicated `bdd`
job for `bdd_publish`, `bdd_resume`, and `e2e_rehearse`. It runs weekly and on manual
dispatch. Earlier RCs ran a feature-flag matrix toggling
`micro-*` backends; both the flags and that matrix were removed during decrating.

On Linux, `e2e_rehearse` includes a [process interruption and recovery
test](how-to/run-recover-rehearsal.md#stop-a-real-publisher-after-one-upload-on-linux).
Run it when changing the CLI, admission, event replay, status or recovery.
It uses a local Git checkout and loopback HTTP. All uploads are intercepted.

### Property tests

Property tests use [proptest](https://proptest-rs.github.io/proptest/) and live
in `crates/shipper-core/src/property_tests.rs` and inline test modules across
the workspace. They verify invariants like serialization roundtrips,
normalization idempotency, and delay bounds.

```bash
# Focus on the core property_tests module
cargo test -p shipper-core --lib property_tests

# Increase case count for that selected module
PROPTEST_CASES=1000 cargo test -p shipper-core --lib property_tests
```

This filter does not select property tests in other modules or crates; the
workspace commands above include them. The
[required merge-group workflow](../.github/workflows/em-ci-routed-rust.yml) and the ordinary
nextest step in [broad CI](../.github/workflows/ci.yml) set `PROPTEST_CASES=16`
and `PROPTEST_MAX_SHRINK_ITERS=1000`. Broad CI's separate
`crypto-proptests-heavy` job sets `PROPTEST_CASES=256` only for
`cargo nextest run -p shipper-encrypt --locked --all-features --profile ci`. That job
does not establish a 256-case workspace run. Individual tests can also set
their own proptest configuration.

### Fuzz tests

Use **nightly Rust** for the hosted compile check and for running fuzz targets.
Select it explicitly from the pinned checkout.

```bash
# Install prerequisites
rustup toolchain install nightly --profile minimal
cargo +nightly install cargo-fuzz --locked

# Compile every declared binary, as in the queue
cargo +nightly check --manifest-path fuzz/Cargo.toml --bins

# List available targets
cargo +nightly fuzz list

# Run a target (60-second smoke test)
cargo +nightly fuzz run load_state -- -max_total_time=60

# Run with a corpus directory
cargo +nightly fuzz run load_state fuzz/corpus/load_state
```

[fuzz/Cargo.toml](../fuzz/Cargo.toml) uses Cargo resolver 3 and declares the
workspace MSRV so fresh dependency resolution prefers versions that also build
on Rust 1.95. You can check all binaries locally with
`cargo +1.95.0 check --manifest-path fuzz/Cargo.toml --bins` without installing
`cargo-fuzz`. The [runtime campaigns](#ci-integration) run subsets on nightly.

The fuzz package has its own ignored `fuzz/Cargo.lock`. If a previous run
locked `cargo-platform 0.3.5` and Cargo reports that it requires Rust 1.97,
update just that dependency and recheck the result.

```bash
cargo +1.95.0 update --manifest-path fuzz/Cargo.toml -p cargo-platform@0.3.5 --precise 0.3.3
cargo +1.95.0 check --manifest-path fuzz/Cargo.toml --bins --locked
```

Local runs use `fuzz/artifacts/` and `fuzz/corpus/`. For hosted runs, see the
[rotation, selection commands and evidence checks](ci/test-evidence-lanes.md#fuzz-campaigns).

### Mutation tests

Mutation testing uses [cargo-mutants](https://mutants.rs/). The
[mutation workflow](../.github/workflows/mutation.yml) has weekly/manual runs
over selected crates. Apply `mutation` or `full-ci` before queue entry to
test changed production files in the merge group.

```bash
cargo install cargo-mutants

# Run against the same crates as CI
# Note: shipper-plan, shipper-policy, shipper-levels were removed during
# decrating (PRs #54, #56) and are now modules inside shipper-core/.
cargo mutants --no-shuffle \
  -p shipper-duration \
  -p shipper-types \
  -p shipper-config \
  -- --all-features
```

Results are written to `mutants.out/`.

---

## Test Infrastructure

### Libraries

| Crate | Version | Purpose |
|-------|---------|---------|
| `assert_cmd` | 2.x | Run CLI binary and assert exit code / output |
| `predicates` | 3.x | Fluent assertions for `assert_cmd` output |
| `tempfile` | 3.x | Temporary directories for filesystem isolation |
| `tiny_http` | 0.12 | In-process HTTP server for mock registries |
| `insta` | 1.x (yaml feature) | Snapshot testing for CLI output |
| `proptest` | 1.11 | Property-based / generative testing |
| `serial_test` | 4.x | `#[serial]` attribute for test isolation |
| `temp-env` | 0.3 | Safe scoped environment variable manipulation |
| `yaml_serde` | 0.10.7 | Parse generated CI snippets and round-trip GitHub Actions steps |

### Nextest profiles

Configured in [`.config/nextest.toml`](../.config/nextest.toml):

| Profile | Retries after failure | Threads | Notes |
|---------|---------|---------|-------|
| `ci` | 2 (exponential, 1s delay) | `num-cpus` | JUnit XML at `target/nextest/ci/junit.xml` |
| `stress` | 10 (fixed, 100ms delay) | 1 | For flaky-test investigation |
| `nightly` | 3 (exponential, 2s delay) | `num-cpus` | Optional profile; select it explicitly |

The `ci` profile sets `fail-fast=false`, so remaining tests continue after a
failure. Retries apply to failed tests; successful tests are not repeated.
`test-threads` controls concurrency, not a timeout. Profile names do not
schedule runs; the current CI commands explicitly select `ci`.

```bash
cargo nextest run --profile ci --workspace --all-features
```

---

## Writing New Tests

### Environment variables

The workspace uses **Rust edition 2024** and `#[forbid(unsafe_code)]`.
`std::env::set_var` is `unsafe` in edition 2024, so **always** use `temp_env`:

```rust
use temp_env::with_vars;

#[test]
fn token_from_env() {
    with_vars(
        [("CARGO_REGISTRY_TOKEN", Some("secret"))],
        || {
            // test logic that reads the env var
        },
    );
}
```

**Never** call `std::env::set_var` or `std::env::remove_var` directly.

### Serial test isolation

Tests that touch shared global state (environment, filesystem singletons) must
use the `#[serial]` attribute from `serial_test`:

```rust
use serial_test::serial;

#[test]
#[serial]
fn test_that_modifies_global_state() {
    // ...
}
```

### Filesystem tests

Always create temporary directories with `tempfile::tempdir()` so cleanup
happens automatically:

```rust
use tempfile::tempdir;

#[test]
fn state_roundtrip() {
    let dir = tempdir().unwrap();
    let state_path = dir.path().join("state.json");
    // write and read state_path...
}
```

### Mock registry pattern

For a CLI integration test, reuse the [loopback registry fixture](../crates/shipper-cli/tests/support/registry.rs).
It binds an ephemeral port before returning. Pass the URL with
`--api-base` and opt in with `--allow-loopback`. Use a temporary workspace
and fake Cargo for any command that could publish.

The [single-crate status scenario](../crates/shipper-cli/tests/bdd_workflow.rs)
creates a package named `solo` and expects one version lookup. In that
test binary, the setup and assertion look like this.

```rust
let td = tempdir().expect("tempdir");
create_solo_workspace(td.path());
let registry = spawn_registry(vec![404], 1);

loopback_shipper_cmd()
    .arg("--manifest-path")
    .arg(td.path().join("Cargo.toml"))
    .arg("--api-base")
    .arg(&registry.base_url)
    .arg("status")
    .assert()
    .success()
    .stdout(contains("solo@0.3.0"));

registry.join();
```

The responses follow the supplied status list, repeating the last status
if needed. An empty list defaults to 404. Set the expected request count to
zero for a local refusal.
Call `join()` after the last command to stop the server and check the
count. An extra request slot can hide an unexpected registry call.

### CLI integration tests

Use `assert_cmd::cargo::cargo_bin!` with the binary built for the selected
package. Tests in `shipper-cli` use `shipper-cli`. The installable façade
in `shipper` provides `shipper`.

```rust
use assert_cmd::Command;
use predicates::str::contains;

#[test]
fn plan_help_shows_order() {
    Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
        .args(["plan", "--help"])
        .assert()
        .success()
        .stdout(contains("dependency-first"));
}
```

### Snapshot tests

When adding new CLI output that should be pinned, use `insta::assert_snapshot!`:

```rust
use insta::assert_snapshot;

#[test]
fn new_command_help() {
    let output = std::process::Command::new(assert_cmd::cargo::cargo_bin!("shipper"))
        .args(["new-cmd", "--help"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("new_cmd_help", redact_version(&stdout));
}
```

Run `cargo insta review` after the test to accept the initial snapshot.

### Adding a fuzz target

1. Create `fuzz/fuzz_targets/my_target.rs`:

```rust
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Call function under test with arbitrary data
    // Assert invariants (no panics, roundtrip consistency, etc.)
});
```

2. Register the binary in `fuzz/Cargo.toml`:

```toml
[[bin]]
name = "my_target"
path = "fuzz_targets/my_target.rs"
test = false
doc = false
bench = false
```

3. Add the name and a small synthetic input to a weekday in
   [`fuzz_campaign.py`](../scripts/ci/fuzz_campaign.py). Check that a seed
   reaches the intended operation. Keep the daily budget tests green.
4. Run `python3 -IB scripts/ci/fuzz_campaign.py plan --targets inventory` and
   `python3 -IB -m unittest discover -s scripts/ci -p test_fuzz_campaign.py`.
   A manifest target missing from the rotation fails the planning step.

---

## Coverage

Coverage uses [cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov)
with the `llvm-tools-preview` component.

```bash
# Install
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov

# Generate LCOV report
cargo llvm-cov --workspace --all-features --lcov --output-path lcov.info

# Generate HTML report (open in browser)
cargo llvm-cov --workspace --all-features --html
open target/llvm-cov/html/index.html

# Quick summary to terminal
cargo llvm-cov --workspace --all-features
```

The [coverage workflow](../.github/workflows/coverage.yml) runs for matching
queue paths, groups with the `coverage` or `full-ci` label, and manual
dispatch. It generates workspace coverage with `PROPTEST_CASES=16` and
handles Codecov upload separately. Inspect that run and its artifacts before
claiming coverage for a candidate.

---

## CI Integration

The sources below define configured proof scopes. A configured job, queued run,
or historical passing run is not evidence that the current candidate passed.
Retain the source SHA, run ID, selected jobs, terminal results, and relevant
artifacts when making a proof claim. The
[Test Evidence Lanes](ci/test-evidence-lanes.md) document owns the detailed lane
map and manual dispatch procedure.

### Queue and full CI

Ordinary PR events, including marking a PR ready, launch no CI. Follow the
[local proof and review procedure](ci/test-evidence-lanes.md#prepare-a-local-review-for-the-merge-queue)
on the current test merge. The admission check verifies the review record.
Inspect the separate group result before attributing integration proof.

| Lane and source | Trigger and runner | Configured proof |
|---|---|---|
| [Routed Rust Small](../.github/workflows/em-ci-routed-rust.yml) | Merge groups and manual dispatch | GitHub-hosted Ubuntu 24.04 with Rust 1.95.0. Runs fmt, workspace check, Clippy, locked workspace nextest with all targets and features, doc tests, package verification and CLI help. `Shipper Rust Small Result` requires a successful producer. |
| [CI](../.github/workflows/ci.yml) on the queue | Verified merge group | Seven blocking policy checks, advisory doc contracts and `cargo audit`. |
| [Full CI](ci/test-evidence-lanes.md#manual-full-ci-proof-for-a-pr) | Sunday 01:17 UTC or manual dispatch | Twelve hosted jobs cover lint, nextest and doc tests, MSRV, policy, audit, documentation, install smoke, BDD, the Linux target, fuzz smoke, a release-profile build and 256-case crypto tests for `shipper-encrypt`. |

Check the run's source SHA, individual jobs and artifacts before attributing
full CI to a candidate. The queue selects a smaller set of jobs.

### Fuzz and mutation scope

| Source | Trigger | Configured proof |
|---|---|---|
| `fuzz-smoke` in [broad CI](../.github/workflows/ci.yml) | Weekly in swarm or manual dispatch in either repository | Five targets (`load_state`, `resolve_token`, `schema_version`, `release_levels`, `redact_output`) with a 60-second budget each. |
| `check-targets` in [fuzz.yml](../.github/workflows/fuzz.yml) | Matching queue groups, nightly schedule, and manual dispatch | Nightly Rust `cargo check --manifest-path fuzz/Cargo.toml --bins` compiles every declared fuzz binary. Compilation does not execute fuzz campaigns. |
| `fuzz` in [fuzz.yml](../.github/workflows/fuzz.yml) | Nightly in swarm at 03:00 UTC and manual dispatch in either repository | Three hosted workers run six daily targets and a [weekday rotation](ci/test-evidence-lanes.md#fuzz-campaigns). Use `targets=inventory` for every binary, `targets=all` for the six core targets or an explicit list. |
| [mutation.yml](../.github/workflows/mutation.yml) | Sunday 04:00 UTC in swarm or manual dispatch in either repository; a separate merge group job selected by `mutation`/`full-ci` labels | Weekly/manual runs target `shipper-duration`, `shipper-types`, and `shipper-config`. The group job targets changed files. Label edits do not launch workflows. |

### Platform and release-build limits

Both CI workflows run workspace tests and doc tests on Linux with Rust 1.95.0.
To check the workspace on current stable as the `cross-platform` job does,
run `cargo +stable check --workspace --locked --target x86_64-unknown-linux-gnu`.
This compiles for one Linux target. Use the pinned toolchain for the full
test suite, which also checks the release compiler identity.

Broad CI's `release-build` runs `cargo build --release --locked` for the default members
on weekly and manual runs, then uploads the Linux CLI artifact. The release authority's separate
[`release.yml`](../.github/workflows/release.yml) configures native Linux,
macOS (x86_64 and aarch64), and Windows binary builds plus packaged-executable
smoke proof. Those jobs do not run a workspace test matrix on all those systems.
Use the [support tiers](status/SUPPORT_TIERS.md) and exact-candidate release
evidence for platform claims; these workflow definitions do not promote them.

---

## Debugging Failed Tests

```bash
# Immediate failure output with nextest
cargo nextest run --workspace --failure-output immediate

# Verbose output for a single test
cargo test -p shipper-core --lib property_tests::tests::package_state_roundtrip -- --exact --nocapture

# Review snapshot diffs
cargo insta review
```

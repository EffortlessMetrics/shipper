# Policy Allowlists

When a policy check fails, start with its report in `target/policy/`.
Find the file or workflow in the table below, review the change against its
owner's rules, then rerun the affected check. Run commands from the workspace
root. The file checks use Git's tracked paths, so stage a new file before
checking its coverage.

## Allowlist Files

| File | What to review | Local check or reference |
|---|---|---|
| `policy/non-rust-allowlist.toml` | Documentation, configuration and other non-Rust files | `cargo xtask check-file-policy` |
| `policy/non-rust-debt.toml` | Temporary work tracked separately from the allowlist | [File policy](FILE_POLICY.md#commands) |
| `policy/generated-allowlist.toml` | Generated files and how to reproduce them | `cargo xtask check-generated` |
| `policy/executable-allowlist.toml` | Files tracked as executable | `cargo xtask check-executable-files` |
| `policy/dependency-surface-allowlist.toml` | Cargo manifests and lockfiles | `cargo xtask check-dependency-surfaces` |
| `policy/workflow-allowlist.toml` | Workflow files, process and network profiles | `cargo xtask check-workflow-surfaces` |
| `policy/workflow-authority-exceptions.toml` | Scoped exceptions to workflow permissions | [Authority checks](policy/workflow-authority-exceptions.md) |
| `policy/process-allowlist.toml` | Commands detected in workflow steps | `cargo xtask check-process-policy` |
| `policy/network-allowlist.toml` | Endpoints detected in workflows | `cargo xtask check-network-policy` |
| `policy/ci-trigger-labels.toml` | Opt-in labels and their workflow bindings | `cargo xtask ci-labels check` |
| `policy/clippy-lints.toml` | Active Rust and Clippy levels, planned rules and MSRV | `cargo xtask check-lint-policy` |
| `policy/clippy-debt.toml` | Temporary lint suppressions with owners and expiry dates | [Suppression policy](CLIPPY_POLICY.md#suppression-policy) |
| `policy/clippy-exceptions.toml` | Justified exceptions due for periodic review | `cargo xtask check-clippy-exceptions` |
| `policy/no-panic-baseline.json` | Production panic sites tracked by the [no-panic checker](NO_PANIC_POLICY.md) | `cargo xtask no-panic check --mode blocking` |
| `policy/ripr-suppressions.toml` | Suppressions for the external [ripr tool](ci/ripr.md) | `cargo xtask ripr-pr` |

## Full Policy Report

To reproduce the [CI policy steps](../.github/workflows/ci.yml), run the
advisory report first. The individual checks write to the same directory.
Running them last keeps the requested mode and any blocking findings in
their reports.

```sh
cargo xtask policy-report
cargo xtask check-file-policy --mode blocking-allowlist
cargo xtask check-generated --mode blocking-allowlist
cargo xtask check-executable-files --mode blocking-allowlist
cargo xtask check-dependency-surfaces --mode blocking-allowlist
cargo xtask check-workflow-surfaces --mode blocking-allowlist
cargo xtask check-process-policy --mode blocking-allowlist
cargo xtask check-network-policy --mode blocking-allowlist
cargo xtask check-doc-contracts --mode advisory
```

Open `target/policy/policy-report.md` for a summary. Each entry in the
`areas` array in `target/policy/policy-report.json` names a detailed artifact.
The ten areas cover the seven allowlist checks above, workspace package metadata,
document contracts and the no-panic baseline. Check [lint levels](CLIPPY_POLICY.md),
exceptions and CI labels separately. The label check reads the local
workflow definitions and leaves GitHub labels unchanged.

### Read the result

- **Advisory** records findings. A successful report can still contain issues.
- **Blocking allowlist** rejects violations such as unlisted tracked files,
  missing required fields and expired entries. An ordinary `review_after`
  reminder can be stale even when this check passes. [Workflow authority
  exceptions](policy/workflow-authority-exceptions.md) have a stricter rule.
  An expired authorization blocks the workflow check.
- **Blocking strict** also fails on overdue reviews, unused entries or
  orphan profiles where applicable. Use `--mode blocking-strict` on an
  individual allowlist check to investigate these locally.

## Review due entries

Start with `cargo xtask policy-report`. Inspect the individual JSON or
Markdown reports for `stale` entries. A review becomes overdue on the UTC
day **after** `review_after`. An expiry has separate enforcement rules.

Check each selector against `git ls-files --stage` and the current
implementation. Verify the owner, reason and reproduction command.
For workflows, compare triggers, job permissions, runner routes, scripts
and destinations with the declared profiles. Narrow or retire obsolete
entries. Set the next date only after that review and record the decision.
The [December 2026 review](policy/2026-12-20-allowlist-review.md) includes
the evidence and scheduling choices for that pass.

Run these checks from the workspace root. The block stops at the first
failure. Use the advisory report to see all areas at once.

```sh
(
  set -e
  cargo xtask check-file-policy --mode blocking-strict
  cargo xtask check-generated --mode blocking-strict
  cargo xtask check-executable-files --mode blocking-strict
  cargo xtask check-dependency-surfaces --mode blocking-strict
  cargo xtask check-workflow-surfaces --mode blocking-strict
  cargo xtask check-process-policy --mode blocking-strict
  cargo xtask check-network-policy --mode blocking-strict
)
```

For dependency reviews, also check the standalone consumer and the fuzz
project. Cargo metadata resolves the ignored fuzz lockfile if it is missing.
The audit commands require [cargo-audit](https://crates.io/crates/cargo-audit).

```sh
cargo metadata --manifest-path fuzz/Cargo.toml --format-version 1 > /dev/null
cargo audit --deny warnings
cargo audit --file fixtures/embedding/Cargo.lock --deny warnings
cargo audit --file fuzz/Cargo.lock --deny warnings
```

## Allowlist Schema Conventions

Use the corresponding file in [policy/](../policy/) as the schema example.
For a general file receipt, specify `path` in `[[file]]` or `pattern` in
`[[glob]]`. Include `kind`, `surface`, `classification`, `owner`, `reason`,
`covered_by`, `created` and `review_after`. Describe what the file is for,
who maintains it and how to check it. If it is temporary, record the
expiry in `expires`.

For a new workflow, name the exact workflow file and reference the process
and network profiles it needs. Each profile needs a unique name, an owner,
a reason and calendar dates in `YYYY-MM-DD` form. Set `review_after` on or
after `created`. Check the actual commands and destinations before extending
a profile.

## Suppressions and Exceptions

Follow the [Clippy suppression policy](CLIPPY_POLICY.md#suppression-policy).
An exception needs a justification and a review deadline. A debt entry
records an outstanding lint to fix. The exception checker reads the
exception file only and reports bare Clippy allowances as information.

## Rollout Status

The [0.4.0 rollout](policy/NON_RUST_ROLLOUT.md) records when each check
landed. Use a fresh report and the individual exit codes to assess the
checkout you are working on.

### Completed non-Rust file-policy ladder

| Allowlist / change | Rollout PR | Issue | Status |
|---|---|---|---|
| Docs: rollout-status clarification | 1/12 | [#201](https://github.com/EffortlessMetrics/shipper/issues/201) | landed |
| All policy TOML ledgers (scaffold + receipts) | 2/12 | [#202](https://github.com/EffortlessMetrics/shipper/issues/202) | landed |
| High-risk receipts (workflow/process/network/dep/exec/generated) | 3/12 | [#203](https://github.com/EffortlessMetrics/shipper/issues/203) | landed |
| `xtask` skeleton + `cargo xtask non-rust inventory` | 4/12 | [#212](https://github.com/EffortlessMetrics/shipper/issues/212) | landed |
| `cargo xtask check-file-policy` | 5/12 | [#204](https://github.com/EffortlessMetrics/shipper/issues/204) | landed |
| `cargo xtask non-rust propose` | 6/12 | [#205](https://github.com/EffortlessMetrics/shipper/issues/205) | landed |
| `check-generated` / `check-executable-files` / `check-dependency-surfaces` | 7/12 | [#206](https://github.com/EffortlessMetrics/shipper/issues/206) | landed |
| `check-workflow-surfaces` / `check-process-policy` / `check-network-policy` | 8/12 | [#207](https://github.com/EffortlessMetrics/shipper/issues/207) | landed |
| `cargo xtask policy-report` (unified) | 9/12 | [#208](https://github.com/EffortlessMetrics/shipper/issues/208) | landed |
| CI: run all checks in advisory mode + upload artifact | 10/12 | [#209](https://github.com/EffortlessMetrics/shipper/issues/209) | landed |
| CI: promote file/generated/executable/dependency/workflow to blocking | 11/12 | [#210](https://github.com/EffortlessMetrics/shipper/issues/210) | landed |
| CI: promote process and network to blocking | 12/12 | [#211](https://github.com/EffortlessMetrics/shipper/issues/211) | landed |

Umbrella tracking issue for the file-policy work: [#180](https://github.com/EffortlessMetrics/shipper/issues/180).

### Related quality surfaces

The broader 0.4.0 quality rollout includes Rust lints, no-panic tracking, ripr,
mutation, CI lanes, and release proof. Their current claim tiers live in
[docs/status/SUPPORT_TIERS.md](status/SUPPORT_TIERS.md). Do not infer their
status from the historical file-policy ladder.

# ripr — Static Mutation-Exposure Analysis

This document describes the `ripr` advisory lane for `shipper`: what it does, when it runs, what it means, and how to act on its findings.

`ripr` is the external [EffortlessMetrics/ripr](https://github.com/EffortlessMetrics/ripr) CLI (`crates.io/crates/ripr`). Selected merge groups and manual runs use it for advisory analysis. The configuration lives in `ripr.toml` at the workspace root, and the wrapper subcommand is `cargo xtask ripr-pr`.

## What ripr Does

`ripr` is **static mutation-exposure analysis**. The pinned 0.5.0 pilot reads the checked-out repository and checks whether tests could detect changes to the behavior it finds. Its report can include code untouched by the PR. It does **not** find or run actual mutants — mutation testing remains the runtime backstop, scoped to targeted/nightly/release lanes.

During drafting, run `cargo xtask ripr-pr` locally to check the following.

```text
For this behavior, do the current tests include
an assertion or check that would catch the changed behavior?
```

Under the hood ripr uses the RIPR model — **Reachability**, **Infection**, **Propagation**, **Revealability** — to classify each probe's exposure evidence.

The three tiers, side by side:

| Tier | Question |
|---|---|
| **Coverage** | Did this code execute under the test suite? |
| **ripr** | Does the changed behavior appear exposed to a meaningful test oracle? |
| **Mutation testing** | Did the tests fail when a concrete mutant was run? |

## Advisory Status

`ripr` is advisory. A failing `ripr` report does not block merge. It is a signal, not a gate.

Suppressions for findings that are intentionally untested are receipted in `policy/ripr-suppressions.toml`. Each suppression requires a reason and an owner.

## When ripr Runs

The queue selects `ripr` when the reviewed PR changes any of these paths.

```
crates/**
xtask/**
Cargo.toml
Cargo.lock
ripr.toml
policy/ripr-suppressions.toml
.github/workflows/ripr.yml
```

It also runs on `workflow_dispatch`. Only verified same-repository PRs reach the queue.
The pilot runs on GitHub-hosted Ubuntu 24.04.
The job has 30 minutes for installation, analysis and artifact upload.

The runner caches only the pinned `ripr` executable in a separate tool
cache keyed by Ubuntu image, architecture and version. A miss or version
mismatch builds from the tool's own lockfile. Every run checks the version,
analyzes the current checkout and compares both projections with the native
summary. After a version bump, a manual run on `main` can populate the
cache for subsequent groups. A cache miss needs no intervention.

The pilot analyzes the full checkout. `--base origin/main` is accepted for
compatibility and has no effect on the analysis. Compare a finding with the
actual patch before attributing it to the PR.

## Concurrency

A new run on the same ref cancels the previous analysis. A push to a PR does not start a job. Match the report to the group SHA under review.

## How to Read a ripr Report

Open the selected job and check **Verify complete repository analysis**.
A green advisory workflow alone cannot establish that the analysis finished.
Inspect the `ripr-pr` artifact. Its `ripr/pilot/pilot-summary.json` should
report `scope: repo` and `status: complete`. A missing or partial report is
incomplete evidence. The workflow retains partial output for diagnosis.

The pilot writes its output under `target/ripr/pilot/`. The wrapper copies
its JSON and Markdown summaries to `target/policy/ripr-report.*`. CI checks
both copies against the originals. Cargo downloads and the pinned ripr
executable have separate caches.

Findings classify each probe's evidence via `[severity.findings]` in `ripr.toml`. The canonical severity assignments (out of the box):

| Finding shape | Default severity |
|---|---|
| `exposed` | `info` |
| `weakly_exposed` | `warning` |
| `reachable_unrevealed` | `warning` |
| `no_static_path` | `warning` |
| `infection_unknown` | `warning` |
| `propagation_unknown` | `note` |
| `static_unknown` | `note` |

ripr also classifies seam-level grip via `[severity.seams]` (off/info/warning/note across `weakly_gripped`, `ungripped`, `reachable_unrevealed`, etc.). The pilot's "Top recommendation" surfaces the highest-leverage seam first.

## When to Act on ripr Findings

**Act on `warning` findings in trust-critical crates first:** if the changed behavior is `weakly_exposed` or `reachable_unrevealed` and lives in `shipper-core`, `shipper-encrypt`, `shipper-output-sanitizer`, `shipper-cargo-failure`, `shipper-sparse-index`, or `shipper-registry`, write or strengthen the test, or add a suppression with justification.

**Consider acting on warnings elsewhere:** if a gap is small and a test is cheap to write, write it. If the path is covered by BDD or integration tests not visible to ripr, note this in the suppression receipt.

**`info` and `note` findings are advisory context.** They are not failures; review them when convenient.

## Triggering Full Mutation

If `ripr` raises a `warning`-level finding in a trust-critical crate that you want execution-backed confirmation for, add the `mutation` label before the next queue entry or run `cargo xtask mutants-pr --changed` locally. Trust-critical crates are:

- `shipper-core` (publish, reconcile, readiness, state)
- `shipper-encrypt`
- `shipper-output-sanitizer`
- `shipper-cargo-failure`
- `shipper-sparse-index`
- `shipper-registry`

## ripr Configuration

`ripr.toml` at the workspace root carries the schema ripr 0.5.0 expects:

```toml
[analysis]
mode = "draft"
include_unchanged_tests = true

[oracles]
snapshot_strength = "medium"
mock_expectation_strength = "medium"
broad_error_strength = "weak"

[severity.findings]
# … per-finding severity per `ripr init --root . --dry-run` ...

[severity.seams]
# … per-seam-shape severity per `ripr init --root . --dry-run` ...

[suppressions]
path = "policy/ripr-suppressions.toml"
```

Regenerate the canonical defaults at any time with `ripr init --root . --dry-run` and reconcile against the live file. The only deliberate divergence Shipper carries is the `[suppressions].path` override (Shipper keeps suppressions in `policy/` for ledger consistency rather than ripr's default `.ripr/suppressions.toml`).

## Suppression Format

```toml
[[suppression]]
finding_id = "ripr-2026-001"
path = "crates/shipper-core/src/engine/execute_package.rs"
owner = "engine-team"
reason = "Covered by BDD publish_resume.feature scenarios not visible to ripr."
created = "2026-05-12"
review_after = "2026-08-12"
```

`finding_id`, `path`, `owner`, and `reason` are required by ripr. `created` and `review_after` are Shipper conventions added so suppressions age out in line with the rest of `policy/`.

## Nightly Mutation Scope

Full mutation runs nightly against the trust-critical surface:

```
shipper-core
shipper-types
shipper-encrypt
shipper-output-sanitizer
shipper-cargo-failure
shipper-sparse-index
shipper-registry
shipper-cli
shipper
```

The mutation workflow uses `.cargo/mutants.toml` to set per-mutant and minimum test timeouts.

## xtask Integration

```bash
# Run ripr's zero-config pilot against the current workspace.
cargo xtask ripr-pr

# Reproduce CI's 450-second analysis budget. The local default is 30 seconds.
cargo xtask ripr-pr --base origin/main --timeout-ms 450000

# Regenerate the public README badge endpoints.
cargo xtask repo-ripr-badge-artifacts
```

`cargo xtask ripr-pr` is a thin wrapper that invokes `ripr pilot --root .` after confirming the external `ripr` binary is on PATH. If `ripr` is not installed locally, the wrapper prints install instructions and exits success — local sessions are never blocked by a missing tool. CI installs a pinned version via `cargo install ripr --locked --version <pinned>` before the wrapper runs.

Use `ripr pilot --help` to see the supported modes and output options.

## Repo Badges

The public README badges (`ripr` and `ripr+`) are **repo-scoped**, not diff-scoped. Per upstream ripr policy, README badges should count unresolved seam-native exposure gaps under the configured `[severity.seams]` policy — a diff-scoped badge would read `0` on `main` simply because no diff exists, not because the repo is clean. The PR-time pilot artifact remains diff-scoped and is never republished as a README badge.

Both endpoint JSON files are committed to `badges/` and served via `raw.githubusercontent.com`:

| Path | Shields URL |
|---|---|
| `badges/ripr.json` | `https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/EffortlessMetrics/shipper/main/badges/ripr.json` |
| `badges/ripr-plus.json` | `https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/EffortlessMetrics/shipper/main/badges/ripr-plus.json` |

The schema is the standard Shields endpoint shape:

```json
{
  "schemaVersion": 1,
  "label": "ripr",
  "message": "<count>",
  "color": "<brightgreen|yellowgreen|orange|red>"
}
```

Regenerate with:

```bash
cargo xtask repo-ripr-badge-artifacts
```

The command requires `ripr` on PATH (unlike `cargo xtask ripr-pr` which is advisory-only locally). It runs `ripr check --root . --mode ready --format repo-exposure-json`, extracts `metrics.headline_eligible`, maps the count to a Shields color via thresholds `0 -> brightgreen`, `1..=99 -> yellowgreen`, `100..=999 -> orange`, `1000+ -> red`, and writes both endpoint files.

`ripr+` is upstream-aligned naming kept here for pairing. In the current implementation both badges project the same `headline_eligible` count; differentiating `ripr+` to add unsuppressed test-efficiency findings is upstream territory and deferred.

Refresh cadence is intentionally manual: run the command locally and commit the regenerated badges in their own PR. The badge is a repo health endpoint, not a PR tax.

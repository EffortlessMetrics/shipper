# Coverage

The coverage report shows which Rust lines the workspace tests exercised.
GitHub Actions retains the report even when the Codecov upload is skipped.

## What coverage does not answer

- Whether publish execution is correct
- Whether registry visibility reconciliation is correct
- Whether ambiguous `cargo publish` recovery is correct
- Whether token redaction is safe
- Whether encrypted state handling is safe
- Whether full-strength crypto property tests are adequate
- Whether fuzzing is sufficient
- Whether release readiness is proven

Those are separate proof lanes, tracked independently.

## Workflow triggers

The [Coverage workflow](../../.github/workflows/coverage.yml) checks changes to
`Cargo.toml`, `Cargo.lock`, `crates/**`, `.github/workflows/coverage.yml`
and `codecov.yml` on GitHub-hosted Ubuntu. Cargo excludes the separate
`fuzz/` workspace. Fuzz-only edits trigger [fuzz compilation](test-evidence-lanes.md#fuzz-campaigns)
without a product coverage rebuild.

| Event | When the coverage job runs |
|---|---|
| Push to `main` | At least one of those paths changed. |
| Same-repository PR targeting `main` | The PR touches a listed path and carries `coverage` or `full-ci` when opened, synchronized or reopened. |
| Manual dispatch (`workflow_dispatch`) | Runs on the selected ref regardless of changed paths or labels. |

Applying a label alone neither starts nor cancels a run. For an immediate
report, choose **Actions → Coverage → Run workflow** and select the branch.

Canonical label metadata lives in `policy/ci-trigger-labels.toml`. Maintainers
can run `cargo xtask ci-labels check` for offline source agreement and
`cargo xtask ci-labels check-live --repo EffortlessMetrics/shipper-swarm` for a
read-only live drift check. Live creation/update requires the explicit
`cargo xtask ci-labels sync --repo EffortlessMetrics/shipper-swarm --apply`
path.

## Durable receipts

Open the run for the commit under review. Download **coverage-report** from
GitHub Actions within 14 days. Check the **Validate coverage output** step
and the files in the archive. A failed job can still upload partial results.

- `coverage.json` contains machine-readable coverage totals and file data.
- `coverage.txt` contains the annotated source.
- `lcov.info` supplies LCOV data for external tools.
- `target/coverage/coverage-receipt.json` records which reports were present.

The upload step checks for `lcov.info` and a configured `CODECOV_TOKEN`.
Check **Upload coverage to Codecov** before relying on the dashboard.
An upload error fails the push job on `main`. On PRs and manual runs the
upload is advisory.

## Configuration

Coverage is configured via:

- `.github/workflows/coverage.yml` — workflow definition
- `codecov.yml` — Codecov status and reporting settings (advisory, not blocking)

## Safety boundary

Coverage statements apply only to:

- Code paths exercised by the test suite
- Under the current instrumentation configuration (PROPTEST_CASES=16 for cost control)

Claims do not extend to:

- Untested code paths
- Theoretical correctness of the shipper publishing pipeline
- Safety guarantees about registry state reconciliation
- Correctness of token handling or encrypted state
- Readiness for production release

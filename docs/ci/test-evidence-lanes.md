# Test Evidence Lanes

Development runs on GitHub-hosted runners. Use the [Testing Guide](../testing.md)
for local commands. Record the source SHA, run ID, selected jobs and
artifacts for each result. A green summary alone can hide skipped jobs.

## Schedule ownership

Only `EffortlessMetrics/shipper-swarm` runs scheduled full CI, fuzzing and
mutation tests. GitHub can display a skipped scheduled run on public
`shipper`. It allocates no runners and provides no test evidence.
Both repositories keep their push and PR checks. To test a specific
revision in either repository, dispatch the workflow there and verify
the run's commit and jobs before using the result.

## Doctrine

| Event | Baseline checks |
|---|---|
| Trusted, review-ready PR to `main` | Pinned Rust checks and the `Policy` job. Changed paths or opt-in labels may add focused checks. |
| Push to `main` | Pinned Rust checks, policy and Cargo Audit. Path filters select additional coverage, fuzz compilation and guards. |
| Weekly or explicit full run | All twelve `CI` jobs. Collect full evidence once on the reviewed source. |
| Release | Only `EffortlessMetrics/shipper` has release authority. Development builds cannot publish. |

The `ripr` pilot analyzes test coverage across the checkout. Its static
findings may predate the PR. Mutation tests execute separately on demand,
on eligible PRs and weekly.

## Workflow Inventory

Every workflow under `.github/workflows/` and the lane each one occupies. Keep
this inventory aligned when workflows are added, removed, or retargeted.

| Workflow | Trigger | Lane | Required for merge? |
|---|---|---|---|
| `architecture-guard.yml` | Path-scoped main pushes and same-repository PRs to main | Layer imports and runner labels | Advisory in swarm branch protection |
| `runner-routing-guard.yml` | `push` + path-scoped `pull_request` + `workflow_dispatch` | Workflow routing policy guard | Advisory |
| `queue-admission.yml` | Submitted review carrying the queue receipt for a ready same-repository PR in swarm | Validate local proof and current rules from the protected base | Admission pilot under #458 |
| `em-ci-routed-rust.yml` | Main pushes, PRs including `ready_for_review`, merge groups and manual dispatch | Hosted Rust checks for trusted ready PRs. The required result refuses drafts and forks. | Required via `Shipper Rust Small Result` after PR readiness |
| `ci.yml` | `push` + `workflow_dispatch` + weekly `schedule` + trusted review-ready `pull_request` | PR policy, main policy and audit, weekly or manual full suite | Separate from the required Rust result |
| `coverage.yml` | `push` (main) + `pull_request` + `workflow_dispatch` | Advisory / labeled | Advisory |
| `fuzz.yml` | path-scoped `push` + `pull_request`; nightly `schedule` + `workflow_dispatch` | Compile all fuzz binaries; execute selected campaigns only nightly/manually | Advisory |
| `live-runner-interruption-rehearsal.yml` | `workflow_dispatch` + path-scoped same-repository `pull_request` | Hosted two-job interruption and resume proof | Both selected jobs required when triggered |
| `cross-run-recovery-rehearsal.yml` | Explicit swarm-only `workflow_dispatch` | Three separate seed/retry/finish runs with immediate-predecessor artifact provenance | Manual candidate evidence; not automatic PR proof |
| `native-candidate.yml` | Manual dispatch on swarm `main`, or opt-in Windows diagnostics on a branch | Locked archive execution, Cargo pipe tests and shared evidence guards on four hosts | Development evidence for #417 and #460 |
| `mutation.yml` | `schedule` + `workflow_dispatch` + `pull_request` (label-gated) | Weekly + label-gated PR | Advisory |
| `release.yml` | `push` (tags `v*.*.*`) + `workflow_dispatch` | Release repository only | Inactive in swarm |
| `ripr.yml` | Path-scoped same-repository PRs and manual runs | Checkout-wide pilot with a 450-second analysis budget | Advisory |

## Required PR Gate

**Queue pilot for #458.** A branch under `queue/` opts in to local
review admission. The old PR job skips under a separate name. Ordinary
branches keep the existing checks below until a regenerated queue group
has passed. Other path and label workflows still run during this pilot.
If the pilot cannot admit a change, stop and inspect the failed check.
To recover, use a normal branch with a new PR and fresh review and proof.
Leave protection and the required Actions check in place.

The [Rust workflow](../../.github/workflows/em-ci-routed-rust.yml) has one
producer, `rust_small_github`, and one result check,
**Shipper Rust Small Result**. Both repositories run these jobs on
GitHub-hosted Ubuntu 24.04. Branch protection in `shipper-swarm` requires
the result check. No runner inventory, organization token or routing label
is needed.

- On `opened`, `synchronize`, `reopened` or `ready_for_review`, only a
  non-draft, same-repository PR runs the producer. Dependabot uses the
  same check. Label changes cannot restart it.
- On a draft or fork the producer skips checkout. The required check always
  runs and fails closed. GitHub can treat a skipped required job as passing.
  Marking a trusted PR ready starts fresh checks even at the same SHA.
  Converting to draft does not cancel an existing run.
- On pushes to `main`, `merge_group` and manual dispatch the same producer
  runs. The result job has no repository permissions and accepts only
  `needs.rust_small_github.result == 'success'`. A failed, skipped, cancelled
  or absent producer cannot qualify the candidate.

Check the latest run against the actual source before merging. For a fork,
review the changes before moving them to a trusted same-repository branch.
Repair a dependency bump on a maintainer branch only if needed. Never add
release or runner credentials to get a PR through CI.

The producer verifies the active compiler and Cargo against the repository
pin (1.95.0), clears wrapper overrides and runs all nine commands.

```bash
cargo fmt --all -- --check
cargo check --workspace --locked --all-targets
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
cargo nextest run --workspace --locked --all-targets --all-features --profile ci
cargo test --workspace --locked --doc
cargo package --workspace --locked --exclude xtask
cargo run -p shipper -- --help
cargo run -p shipper -- plan --help
cargo run -p shipper -- preflight --help
```

The package check uses a fresh directory under `runner.temp` for each
attempt. It verifies the archives with versioned dependencies. The full
suite's `cargo install --path` check exercises the local source installation.
Debug symbols and incremental state are disabled in the hosted Rust and
broad CI build caches. Debug assertions stay enabled for tests. The required
Rust cache key includes the toolchain, workflow and lockfiles so changes to
the build profile can save a new cache even when dependencies stay fixed.

Run `cargo test -p xtask --locked --test routed_draft_admission` to check
the event filters, toolchain, commands and failure cases for the required job.

### Prepare a local review for the merge queue

The [#458](https://github.com/EffortlessMetrics/shipper-swarm/issues/458)
pilot uses one reviewed PR per integration. The current PR checks stay
required while admission is being tested. A receipt alone confers no
GitHub status, queue entry or release authority.

Start in a trusted, current checkout of `shipper-swarm/main`. Inspect the
diff first. Only run trusted same-repository changes in a clean environment
without credentials. Testing runs code from the PR. Use Python 3.11 or
later, Rust 1.95.0 with Clippy and rustfmt, and cargo-nextest. Pick a
private directory outside the repository. Replace the example PR number.

```bash
set -euo pipefail
pr=123
base=$PWD
proof=$(mktemp -d)
tool="$PWD/scripts/ci/queue_proof.py"
git fetch --no-tags origin "refs/pull/$pr/merge"
git worktree add --detach "$proof/source" FETCH_HEAD
cd "$proof/source"
python3 -IB "$tool" prove "$pr" "$proof/results"
```

The command checks a clean two-parent merge, runs the nine Rust commands
above and the seven blocking policy checks, then compares the nextest run ID
and case count with the checkout's `target/nextest/ci/junit.xml`.
The proof uses a fresh private build directory under `$proof/results`
so a different checkout's binaries cannot satisfy these tests. It
reuses downloaded dependencies and shares the build within the run.
Package verification has its own temporary directory. Both build
directories are cleaned up before the receipt is written. Choose a
location with space for both builds. Shared Cargo targets stay untouched.

The receipt records both parents, merge base, merge SHA, tree, tools,
command outcomes, byte counts and SHA-256 digests. A failed or
interrupted command leaves logs for diagnosis. Fix the cause and repeat
with a fresh directory. Fetch again if the PR head, base or test merge moves.

Have an independent reviewer inspect the combined diff, logs and JUnit
using the repository review procedure. Only after a current review, set
`reviewer` to that reviewer's working-session ID and run the following
from the same test worktree.

```bash
python3 -IB "$tool" attach "$proof/results" --reviewer "${reviewer:?}" > "$proof/attachment.md"
python3 -IB -m unittest discover -s scripts/ci -p 'test_queue_*.py'
```

Append the attachment to one substantive GitHub review on the PR head,
after a line reading `Candidate result: REVIEW_CURRENT`. Describe who
authored and reviewed the change and what they checked. The maintainer
submitting the review vouches for the independent session and retained
bytes. A coordinator's comment is never a GitHub approval. Keep the private
logs and JUnit until integration is reconciled. Only the compact receipt
belongs in the review. Neither command contacts the GitHub API.

### Verify admission before queueing

The initial installation in #630 provided the validator only. Automatic
group checks begin with the pilot in
[`em-ci-routed-rust.yml`](../../.github/workflows/em-ci-routed-rust.yml).
Use the attachment only on a `queue/` branch. Ordinary PRs still use the
established Rust gate.
Submit a **new** review. Editing a comment, changing labels or pasting
the attachment into the PR body does not request admission.

The [admission workflow](../../.github/workflows/queue-admission.yml)
runs on `pull_request_review: submitted`. Only a ready, same-repository
PR to swarm `main` with the receipt marker requests verification.
During the pilot the validator accepts only reviewed `queue/` branches.
It checks that the original PR producer is inactive.
Only successful verification with a retained artifact ID selects
`Shipper Rust Small Result`. The result job has no token permissions.
GitHub creates this native check under Actions app 15368. The verification
job uses a read-only token and the validator at the PR's base SHA. It never
checks out the candidate or posts a status through the Checks API.
GitHub [excludes manual workflow jobs from PR requirements](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-required-status-checks#checks-from-some-workflow-jobs-are-not-evaluated).

The submitter must have the GitHub maintain or admin role. Record the
independent reviewer separately. Check the original logs before submitting.
The job verifies the retained receipt and the authenticated submission.
It cannot independently observe a private working session. GitHub approval
requirements still apply. Resolve review threads with evidence first.
Another review or edit by the submitting maintainer, even a plain comment,
supersedes the submission if it occurs at or after submission time.
The same applies to other writers' explicit candidate decisions, including
edits to older reviews. An incomplete inventory blocks admission. The
validator inspects up to 100 reviews, threads and checks each. Submit a
fresh review after resolving changes.
Use the decision token only once, on the last line before the attachment.

Wait for the admission check. From the trusted base checkout, run the
following read-only command with an authenticated GitHub CLI.

```bash
cd "$base"
python3 -IB scripts/ci/queue_admission.py --check "$pr"
```

The JSON identifies the PR, review, receipt digest, head, base, test
merge and tree, queue, ruleset, provider, workflow blob, check, run and
attempt, artifact ID and archive digest. The Actions run retains the
compact proof for 30 days. The pre-queue check requires a single live
artifact belonging to that exact run, commit and attempt.

Every check reads the effective merge queue rule from GitHub's
`rules/branches/main` endpoint. The read-only Actions token can read
the GraphQL queue ID, entry and branch protection, but GitHub restricts
`mergeQueue.configuration`. The maintainer's `--check` also reads that
field and requires agreement with the effective rule. If a requested
field is inaccessible or either source disagrees, stop before enqueueing.
Keep the workflow token read-only.

Match the receipt to the reviewed source. The live queue must be a single-PR,
single-build squash queue requiring every result to pass. The active
rule allows 100 minutes for the 75-minute build, two five-minute
admission checks and five-minute result. A missing, ambiguous, edited or stale result leaves
admission `NOT_PROVEN`. Inspect the error and restore the missing proof.
Changing the source requires a fresh review. If the check binding or
workflow changes, inspect the protection and validator before proceeding.

Successful admission permits queue entry only. The Rust workflow invokes
`queue_admission.py --group --pilot` before and after the hosted build.
On the review route, the validator checks the current review,
conversations and active queue entry again.
It compares the retained archive digest and receipt bytes with the
current review and requires the synthetic commit to have the reviewed
tree and base. Pilot mode permits the original hosted PR result only
outside the `queue/` namespace.

After verifying the receipt and current review, use the returned
`pull_request_id` and `head` for GitHub's `enqueuePullRequest` mutation
with `expectedHeadOid`. Do not directly merge or override protection.
The queue creates a separate commit. Its GitHub-hosted producer checks
the actual SHA and tree before installing Rust. The final result
requires a successful producer and matching admission identities before
and after the build. If a group is removed, verify admission again and
wait for a successful result on its replacement.

The next stage can request a focused test plan from the protected
validator using `--group --plan`. The plan includes both filenames for
renames and only recognized labels. It does not change pilot triggers.

## `ci.yml` — Full-CI Lane Map

The [CI workflow](../../.github/workflows/ci.yml) defines each job once.
The full suite runs every Sunday at 01:17 UTC (`17 1 * * 0`) and on manual
dispatch. The schedule avoids the daily fuzz campaign at 03:00 UTC.
A push to `main` runs just `policy` and `security` in this workflow.
For trusted review-ready PRs to `main`, only `policy` runs. The required
Rust workflow supplies the ordinary build, lint and workspace test results.

| Job | Predicate | Configured check |
|---|---|---|
| `lint` | Weekly or manual | `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --all-features -- -D warnings`. |
| `policy` | Trusted ready PR, main, weekly or manual | Run `policy-report` before the seven `--mode blocking-allowlist` checks so the uploaded reports retain the enforced results. Doc contracts stay advisory. See [non-Rust rollout](../policy/NON_RUST_ROLLOUT.md). |
| `test` (nextest) | Weekly or manual | `cargo nextest run --workspace --all-features --profile ci` with `INSTA_UPDATE=no`, `PROPTEST_CASES=16`, and `PROPTEST_MAX_SHRINK_ITERS=1000`; then `cargo test --workspace --doc`. Execution is on Linux. |
| `install-smoke` | Weekly or manual | Install the `shipper` facade from its local path, then run version/help commands. This is separate from the PR lane's `.crate` package verification. |
| `crypto-proptests-heavy` | Weekly or manual | `cargo nextest run -p shipper-encrypt --all-features --profile ci` with `PROPTEST_CASES=256`; only this crate receives the heavier job. |
| `msrv` | Weekly or manual | Verify the checkout SHA and compiler, log the lockfile digest, then run `cargo +1.95.0 check --workspace --locked`. |
| `security` | Main, weekly or manual | `cargo audit` against the advisory database fetched by the run. |
| `docs` | Weekly or manual | `cargo doc --workspace --no-deps --document-private-items` with `RUSTDOCFLAGS=-Dwarnings`. |
| `bdd` | Weekly or manual | Run the `bdd_publish`, `bdd_resume`, and `e2e_rehearse` CLI integration binaries. |
| `fuzz-smoke` | Weekly or manual | Five targets with a 60-second budget each: `load_state`, `resolve_token`, `schema_version`, `release_levels`, and `redact_output`. |
| `cross-platform` | Weekly or manual | `cargo check --workspace --target x86_64-unknown-linux-gnu`. The current matrix contains only that Linux target and does not execute tests. |
| `release-build` | Weekly or manual | `cargo build --release` for the default members, followed by a Linux CLI artifact upload. This is release-profile compilation, not publication. |

## Manual Full-CI Proof for a PR

Use a full run for a reviewed change to CI itself, release-critical
behavior, or broad state, event or receipt contracts. First confirm the
reviewed branch tip in the repository that owns the PR. Choose **Actions →
CI → Run workflow** for that branch or run the equivalent command. For a
PR in `EffortlessMetrics/shipper`, use that repository in `--repo`.

```bash
gh workflow run ci.yml --repo EffortlessMetrics/shipper-swarm --ref "$reviewed_branch"
```

The compatibility input `-f runner_route=github-hosted` is optional.
A push cannot cancel a manual or weekly run. The release-profile build
only compiles and uploads the Linux binary. This workflow never publishes.

Confirm the run's SHA matches the reviewed commit. Check all twelve jobs
and retain the policy reports, both JUnit artifacts and the Linux binary.
Record failures, skips or cancellations as incomplete evidence. Fix the
cause before repeating the run. A later change of source requires a fresh
decision about which evidence still applies. For the source contract and
negative tests, run `python3 scripts/ci/check-full-ci-hosted.py --test`.

### Opt-in PR checks

The canonical names, descriptions, colors, and lane memberships live in
`policy/ci-trigger-labels.toml`. Validate source/workflow agreement offline with
`cargo xtask ci-labels check`, compare live GitHub metadata read-only with
`cargo xtask ci-labels check-live --repo EffortlessMetrics/shipper-swarm`, and
use `cargo xtask ci-labels sync --repo EffortlessMetrics/shipper-swarm --apply`
only as an explicitly reviewed maintainer action. Sync prints its deterministic
plan before applying it, creates or updates only the configured labels, and
never deletes unrelated labels. GitHub label updates are not transactional: a
failed apply may leave an already-applied bounded update, and an idempotent
rerun converges the remaining drift.

| Label | Effect |
|---|---|
| `coverage` | Selects `coverage.yml` for the next code-changing PR event. Label-only events deliberately do not launch/cancel coverage; `workflow_dispatch` is a separate unconditional path for an immediate run and does not consume the label. |
| `mutation` | Runs the label-gated `mutants-pr` job on changed production Rust files. |
| `full-ci` | Selects both advisory lanes asymmetrically: mutation can start immediately when the label is applied, while coverage waits for the next code-changing PR event. For an immediate combined run, apply the label for mutation and separately dispatch coverage; that dispatch is unconditional. `full-ci` never triggers broad `ci.yml`. |

Applying an unrelated label cannot start a mutation run or cancel testing
of a code change. A newer commit supersedes an older code-change run on
the same PR. Label events use a separate concurrency group.

When manual full-CI proof is used as merge evidence, record the workflow run ID
in the PR so future queue stewards can audit what was proven.

## Native archive and cleanup checks

To test the verifier locally on Linux x64 or either supported macOS host,
run the workflow fixtures with the release toolchain from the repository
root. A newer toolchain override can trigger
`Rust and Cargo toolchain evidence must match 1.95.0` before the verifier
reaches the archive checks.

```bash
cargo +1.95.0 test --locked -p xtask --test release_binary_workflow
```

These tests use synthetic archives. The native jobs below check the built
Shipper executables.

After the candidate merges, fetch the current swarm main commit and tree.
Run this once for the selected source. Use the intended version from the
release plan.

```bash
git fetch origin main
gh workflow run native-candidate.yml --repo EffortlessMetrics/shipper-swarm \
  --ref main -f source_sha="$(git rev-parse FETCH_HEAD)" \
  -f source_tree="$(git rev-parse 'FETCH_HEAD^{tree}')" -f version=0.5.0
```

Require four passing native jobs and a successful aggregate on that SHA.
Each job builds with the locked toolchain, runs the extracted executable's
version, help and offline plan, then exercises both schedulers with fixture
Cargo. Require the native process supervision tests on each host. The
Linux job sends termination signals to the optimized facade. Windows checks
inherited pipes and exercises Ctrl+Break after a nonzero exit, during timeout,
backoff and final visibility checks. Each Windows fixture must record exactly
one fake upload across interruption and resume for each scheduler. A skipped
required job or an empty test filter cannot qualify the source. Require the
three Windows probe timings for capture, resource accounting and cleanup.
Each stage runs in a fresh outer job with its own 25-second watchdog. The
per-command and cleanup deadlines still apply inside the probes.

For each host, open **Verify shared evidence guards and cleanup** in the
[candidate workflow](../../.github/workflows/native-candidate.yml) at the
tested commit. For every name in `core_cases` and `cli_cases`, check for
the exact line `test <name> ... ok` in that host's `target/native-tests.txt`.
A successful Cargo summary can include a target with zero matching tests.

The core cases cover shared directory ownership and the installed executable.
The CLI cases cover cleanup and preserving the checkpoint after a refusal.
For `--smoke-install`, they also check that a library or an empty install
cannot pass and that the receipt matches the journal. A v1 success cannot
prove an executable was installed.
A locked Windows guard permits metadata inspection. Compare its bytes after
releasing the lock.

For a Windows failure, review the proposed fix and dispatch a diagnostic
on its pushed development branch before merging. Use the exact reviewed
head, tree and planned version. This option skips the main matrix and
aggregate. The diagnostic runs the same Windows ownership and interruption checks,
saves timings in the job log and uploads no candidate artifacts.
Run the full matrix on merged main for candidate evidence.

```bash
gh workflow run native-candidate.yml --repo EffortlessMetrics/shipper-swarm \
  --ref "$(git branch --show-current)" -f windows_diagnostic=true \
  -f source_sha="$(git rev-parse HEAD)" \
  -f source_tree="$(git rev-parse 'HEAD^{tree}')" -f version=0.5.0
```

For the merged proof, record the run and attempt. Download the four `candidate-shipper-*` bundles
within seven days. The `native-candidate-receipts` bundle retains the per-host
smoke reports, test output and aggregate for 90 days. These qualify development
builds only. Release authority independently builds and verifies its own
approved source and archives before publication.

## Policy Gates (xtask-Enforced, Inside `ci.yml`'s `policy` Job)

The `policy` job runs the seven file and workflow checks in blocking-allowlist mode and uploads `target/policy/` regardless of outcome. Workspace tests exercise the lint policy. Release gates also invoke the lint and no-panic commands directly.

| Check | What it proves | Introduced |
|---|---|---|
| `cargo xtask check-file-policy --mode blocking-allowlist` | All tracked non-Rust files are receipted in `policy/non-rust-allowlist.toml`. | #210 |
| `cargo xtask check-generated` | Receipts for `policy/no-panic-baseline.json` and `badges/*.json` are present and valid. | #209 / #182 PR 2 |
| `cargo xtask check-executable-files` | Tracked executable files match `policy/executable-allowlist.toml`. | #209 |
| `cargo xtask check-dependency-surfaces` | Cargo manifests match `policy/dependency-surface-allowlist.toml`. | #209 |
| `cargo xtask check-workflow-surfaces` | `.github/workflows/*.yml` files match `policy/workflow-allowlist.toml`. | #210 |
| `cargo xtask check-process-policy` | Workflow `run:` commands stay inside their declared process profile. | #211 |
| `cargo xtask check-network-policy` | Workflow endpoints stay inside their declared network profile. | #211 |
| `cargo xtask check-lint-policy` | Checks MSRV alignment, Rust and Clippy names and levels in both directions, and lint inheritance for every workspace member. The `xtask` compiler test verifies diagnostics and clean controls. | #179 / #191 |
| `cargo xtask no-panic check --mode blocking` | No new panic-family debt since `policy/no-panic-baseline.json`. Runs in `release.yml` policy-gate today (see Release Proof). | #187 |

## Focused and advisory checks

| Job | Workflow | Trigger | What it proves |
|---|---|---|---|
| [`coverage`](coverage.md) | `coverage.yml` | Path-filtered pushes and same-repository PRs to main. PRs also require `coverage` or `full-ci`. Manual dispatch bypasses both filters. | GitHub retains the coverage reports for 14 days. Check the Codecov upload separately. |
| `ripr-pilot` | `ripr.yml` | PRs touching `crates/**`, `xtask/**`, `Cargo.{toml,lock}`, `ripr.toml`, `policy/ripr-suppressions.toml`, `.github/workflows/ripr.yml`. `continue-on-error: true`. | Static mutation-exposure analysis across the repository. Relate recommendations to the actual patch during review. |
| `mutants-pr` | `mutation.yml` | PRs labeled `mutation` or `full-ci` | Runtime mutation backstop scoped to the PR's changed files via `cargo xtask mutants-pr --changed`. Blocking when it runs. |

## Scheduled

| Job | Schedule | What it proves |
|---|---|---|
| [`fuzz` matrix](#fuzz-campaigns) | `fuzz.yml` — daily in swarm, manual in both repositories | Three workers cover six daily targets and a weekly rotation. The summary requires reports, logs and corpus evidence from this attempt. |
| `crypto-proptests-heavy` | `ci.yml` — weekly or manual | Full-strength `proptest` for `shipper-encrypt` round-trips (90-minute budget). |
| `mutants-weekly` | `mutation.yml` — Sunday 04:00 UTC | Mutation score across `shipper-duration` / `shipper-types` / `shipper-config`. Expanding to full trust-critical surface is a future rollout step (60-minute budget today). |

## Fuzz campaigns

PRs and pushes that change only `crates/shipper-cli/src/` or
`crates/shipper-cli/tests/` among the watched paths skip the fuzz build.
The fuzz workspace disables the façade's CLI feature. Manifest changes
still trigger the check, which rejects a resolved `shipper-cli` dependency
until both path filters are updated. Scheduled and manual runs always check
the full inventory in the repositories where they run.

The fuzz/test maintainers own the [cadence and seed inputs](../../scripts/ci/fuzz_campaign.py).
At 03:00 UTC in development, the planner selects the core and one rotation
using the UTC weekday at planning time. Three Ubuntu workers share their
own builds across targets. The combined nightly request is 22½ to 24 minutes
of fuzzing, down from 30. The longest worker requests nine minutes plus build
and upload time. The scheduled job limit is 30 minutes per worker. These
budgets exclude runner setup and do not guarantee a successful run.

| Latest intended interval | Targets and input domain |
|---|---|
| Daily, 180 s each | `load_state` reads persisted JSON, `resolve_token` reads credentials, `encrypt_decrypt` round-trips bytes, `retry_strategy` bounds backoff, `types_serialization` round-trips state, preflight and receipts, and `redact_output` checks diagnostic redaction. These six cover common recovery and secret-handling paths. |
| Monday, 90 s each | `auth_token_resolve` varies the registry and credentials, `cargo_failure_classifier` varies Cargo output, `output_sanitizer` checks trimmed and redacted lines, and `git_context` exercises Git metadata. |
| Tuesday, 90 s each | `config_parse` reads TOML, `config_deserialize` validates TOML and JSON, `config_parser` loads files, and `config_runtime_adapter` converts configuration and overrides. |
| Wednesday, 90 s each | `plan_builder` reads plan JSON and workspace manifests, `plan_levels` accepts cycles, `release_levels` checks dependency order on acyclic graphs, and `engine_parallel_chunks` checks batch boundaries. |
| Thursday, 90 s each | `state_load` parses state bytes, `execution_state_deserialize` checks round trips, `execution_core` updates package state, and `event_log_roundtrip` reads and writes JSONL. |
| Friday, 90 s each | `receipt_load` parses bytes, `receipt_deserialize` reserializes receipts, and `schema_version` checks version strings. |
| Saturday, 90 s each | `duration_parse` checks text round trips, `duration_codec` handles milliseconds and strings, and `sparse_index` checks crate paths and JSONL records. |
| Sunday, 90 s each | `plan_ordering` rebuilds generated workspaces, `webhook_payload` decodes payloads, and `webhook_payload_construct` builds success and failure messages without sending them. |

Use a local plan to check selection before spending runner minutes. The
compile job compares the inventory against the binaries in Cargo metadata.
Additions must have a cadence and a synthetic, non-secret seed. Keep the
six daily targets stable unless the risks change. Weekly targets cover
additional formats, adapters and more expensive filesystem operations.

```bash
python3 -IB scripts/ci/fuzz_campaign.py plan --targets nightly
python3 -IB scripts/ci/fuzz_campaign.py plan --targets inventory --duration 15
gh workflow run fuzz.yml -R EffortlessMetrics/shipper-swarm --ref main -f targets=inventory -f duration=15
```

Manual `targets=all` retains the original six. Use `targets=nightly` to run the
current rotation, `targets=inventory` for every target or a list such as
`targets=load_state,plan_builder`. A positive `duration` overrides each target's
seconds. Omit it for the nightly budgets or 300 seconds per manually selected
target. A batch over five hours is refused to leave room for build and upload.

Check the run's SHA, attempt, worker results and **Fuzz Summary**. Each
`fuzz-<attempt>-<slot>` artifact retains `report.json`, the fuzz workspace's
`Cargo.lock` and each target's log, corpus and any crash inputs for 30 days.
The summary checks downloaded evidence against the plan, toolchain, final
execution and coverage counters, seed bytes and corpus digests. The wall time
includes compilation. A seed replay demonstrates a specific path only if
you inspect its effects or coverage. Counts alone cannot establish that a
particular branch ran.

For a finding, keep the reproducer and run `cargo +nightly fuzz run TARGET INPUT`
locally with the recorded toolchain. Empty crash sets are expected on success.
Missing or expired evidence, skipped, failed or cancelled jobs and partial
reruns cannot qualify a campaign. Re-run **all** jobs on the intended source
when proof is incomplete. If a day is missed, dispatch the affected names
explicitly. The following day's rotation does not backfill missed work.

## Targeted Mutation on a PR (Label-Gated)

For a PR targeting `main`, a maintainer can apply `mutation` or `full-ci` to run this command in the `mutants-pr` job.

```bash
cargo xtask mutants-pr --changed --base origin/main
```

The wrapper computes `git diff <base>...HEAD --name-only -- '*.rs'`, filters out `tests/` and `benches/` paths (cargo-mutants only mutates production source), and runs `cargo mutants --no-shuffle --workspace --file <each>`. Workspace selection makes non-default members discoverable; the retained `--file` arguments still limit mutation to the PR's changed production files. A `--dry-run` mode (`cargo mutants --list`) is available locally for shape inspection without running tests. When no production Rust files changed, the wrapper exits before probing or invoking cargo-mutants.

Local invocation:

```bash
# Inspect which mutants the PR would generate, no tests run.
cargo xtask mutants-pr --changed --dry-run

# Real run.
cargo xtask mutants-pr --changed
```

If `cargo-mutants` is missing locally, the wrapper prints install instructions and exits advisory-success rather than erroring; CI installs the tool before invoking.

A maintainer should apply the label when:

- Changes touch `shipper-core` publish/reconcile/readiness, `shipper-encrypt`, `shipper-output-sanitizer`, `shipper-cargo-failure`, `shipper-sparse-index`, `shipper-webhook`, or state/event/receipt types.
- `ripr` raises a `warning`-level finding in a trust-critical crate that benefits from execution-backed confirmation.

## Release Proof

Only the release authority (`EffortlessMetrics/shipper`) runs the release
jobs. A manual rehearsal, a binary dispatch and an approved recovery serve
different purposes. See the [release runbook](../release-runbook.md).

| Job (release.yml) | What it proves |
|---|---|
| `release-identity-gate` | Binds protected approval, workflow, event and actual checkout. A tag push also requires live main and tag refs, the reviewed binary dispatch and its manifest digest. |
| `build-binaries` | Builds locked archives and exercises their packaged executables on Linux, Windows and both macOS architectures. |
| `verify-binaries` | Checks all native receipts. On a tag it also retrieves the separately approved dispatch and stages its exact archives and sidecars by immutable artifact ID. |
| `release-proof-gate` | Reversible source, package and policy checks on binary dispatch and tag push. |
| `msrv-gate`, `policy-gate` | Check the declared MSRV and enforce no-panic and lint policy. |
| `publish-crates-io` | Starts the fresh tag train only after all gates pass. Checks the approved plan, authentication posture and preflight evidence before publishing. Job reruns are refused. |
| `create-release` | Rechecks the approved files and live refs, then attaches the reviewed assets and final state after successful tag publication. |
| `release-rehearse` | Runs plan and preflight with a dry run. |
| `release-resume` | A fresh recovery dispatch needs the immediate predecessor, protected artifact approval, the original tag object, current approved main and remaining cumulative attempt budget. Verify and finalize the release separately. |

The development recovery workflows use fake Cargo and loopback registries.
The full-CI proof is the synthetic side: `ci.yml` runs
`cargo test -p shipper-cli --test e2e_rehearse -- --nocapture`, which exercises
a real `shipper publish` interruption/resume sequence against fake Cargo and a
mock registry, then checks `state.json`, append-only `events.jsonl`, skipped
published crates, and duplicate-publish invariants.

### Runner artifact interruption/resume proof

On relevant same-repository PRs and manual dispatches, `interrupt` and
`resume` run on two fresh GitHub-hosted Ubuntu runners with separate
30-minute limits. The first uploads interrupted `.shipper` state, including
hidden files. The second downloads that run's artifact before executing the
resume test. Fork PRs cannot run these jobs.

Verify both jobs succeeded on the candidate or its verified synthetic merge
commit. Check the download, resume test and nonempty seed and resumed
artifacts. Local tests alone cannot establish a GitHub artifact transfer.
Run `python3 scripts/ci/check-live-interruption-routing.py --test` to check
the trigger, job dependency, hidden files and loopback registry constraints.

This uses fake Cargo and a mock registry with read-only workflow permissions.
It establishes runner-artifact recovery evidence, not crates.io publication or
release-authority authorization. See [#380](https://github.com/EffortlessMetrics/shipper-swarm/issues/380).

## Evidence Composition

A complete evidence picture for a release requires all of the following:

| Evidence | Source |
|---|---|
| Required PR gate | `em-ci-routed-rust.yml` `Shipper Rust Small Result` |
| Workspace tests pass | Required Rust workflow, plus `ci.yml` `test` on weekly or manual runs |
| Native Linux target check compiles | `ci.yml` `cross-platform` lane for x86_64 Linux on weekly or manual runs |
| No known vulnerabilities | `ci.yml` `security` (`cargo audit`) on main, weekly or manual runs |
| No architectural drift | `architecture-guard.yml` |
| Format clean | Required Rust workflow, plus `ci.yml` `lint` on weekly or manual runs |
| Clippy clean | Required Rust workflow, plus `ci.yml` `lint` on weekly or manual runs |
| MSRV verified | `ci.yml` `msrv` + `release.yml` `msrv-gate` |
| BDD scenarios pass | `ci.yml` `bdd` on weekly or manual runs |
| No panic-family debt added | `release.yml` `policy-gate` (`no-panic check --mode blocking`) |
| Policy gates green | `ci.yml` `policy` (every xtask check in blocking-allowlist) |
| Static exposure signal | [`ripr` repository pilot](ripr.md) (advisory) |
| Mutation signal (opt-in) | `mutation.yml` `mutants-pr` (label-gated) or `mutants-weekly` |
| Coverage signal (opt-in) | `coverage.yml` (selected by `coverage`/`full-ci` on the next code-changing PR event; dispatch independent) |
| Publish path verified | `release.yml` `publish-crates-io` (dogfoods Shipper) |
| Trusted Publishing configured | OIDC token exchange in `release.yml` |

## Trust-Critical Crates

These crates receive the most rigorous mutation coverage because they handle real registry, state, and security operations:

| Crate | Risk |
|---|---|
| `shipper-core` | Publish engine, reconcile, resume, plan |
| `shipper-types` | Shared state/event types |
| `shipper-encrypt` | Token encryption |
| `shipper-output-sanitizer` | Token redaction in logs |
| `shipper-cargo-failure` | Cargo exit-code / stderr classification |
| `shipper-sparse-index` | Registry sparse-index parsing |
| `shipper-registry` | Registry API interactions |
| `shipper-cli` | CLI dispatch, output |
| `shipper` | Install façade |

<!-- Retain the link from the 0.4.0-rc.1 changelog. -->
<a name="routing-changes-deferred-to-follow-up-prs"></a>

## Routing Follow-Ups

After changing the hosted workflows, inspect the actual producer and
`Shipper Rust Small Result` on the reviewed source. Confirm branch
protection still selects that GitHub Actions check. A `merge_group` trigger
alone cannot establish that the repository has an active merge queue.

### Advisory evidence on review branches

The architecture guard and the `ripr` pilot run their checks once on
GitHub-hosted Ubuntu 24.04 and exclude fork PRs. The architecture guard
remains advisory in swarm branch protection.

Run `scripts/ci/no-bare-self-hosted.sh` to check literal runner labels and the
regression fixtures. Run `python3 scripts/ci/check-source-guards.py plan`
for direct upward imports in the planning layer. Repeat with `ops`,
`runtime` and `state`. These checks require Python 3 and report the number
of files read. See [the pilot guide](ripr.md) for report verification.

### Review-ready policy proof

The trusted `policy` job runs the seven blocking allowlist checks,
advisory document contracts and report upload. A skipped draft or fork
job supplies no policy evidence. Run `cargo precommit` separately against
the author's staged index.

### Three independent recovery runs

`cross-run-recovery-rehearsal.yml` is an opt-in companion, not a replacement for
the automatic two-job rehearsal. Dispatch `seed` with no predecessor, then
`retry` with that successful harness run ID, then `finish` with the successful
retry run ID. Keep the selected source SHA identical across all three runs.
A controlled incomplete publish is a successful fixture phase, not whole-plan
completion; the middle stage must have no final receipt.

The helper in `scripts/ci/test-release-resume-artifacts.py` defaults to offline
regressions. Its explicit `prepare` mode validates the checkout using the existing
release source verifier and executes the unchanged production release selector.
Read-only Actions metadata, artifact ID/digest, exact source/tree, run attempt,
phase, fixture registry/version/root, and every checkpoint-file digest must agree
before restoration. `record` checks actual upload counts, cumulative attempts,
execution segments and the exact predecessor event prefix. Harness provenance is
retained separately as `cross-run-harness.json`; it is not a public product schema
or release authorization. The canonical `shipper-state-final` upload includes
hidden files and runs even after failure; a failed harness run cannot authorize
continuation. No recursive dispatch, release environment, OIDC or publishing
credentials are used. The existing release and CI process profiles are unchanged.

After reviewed implementation lands, one purposeful three-run chain must retain
three distinct run IDs, the selected artifact IDs/digests, and the second run as
the final run's predecessor. Add an actual stale-seed final-stage refusal and
retain unchanged-input evidence. Local synthetic transport tests, green source
checks and configured workflow YAML do not establish that hosted proof. The
release-authority consumption and public-finalization obligations remain under
#418 and the separate release process. This rehearsal uses fake Cargo and the
fixed loopback registry, never a real registry publication.

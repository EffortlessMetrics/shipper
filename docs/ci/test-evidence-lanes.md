# Test Evidence Lanes

Development runs on GitHub-hosted runners. Use the [Testing Guide](../testing.md)
for local commands. Record the source SHA, run ID, selected jobs and
artifacts for each result. A green summary alone can hide skipped jobs.

## Schedule ownership

Only `EffortlessMetrics/shipper-swarm` runs scheduled full CI, fuzzing and
mutation tests. GitHub can display a skipped scheduled run on public
`shipper`. It allocates no runners and provides no test evidence.
Use explicit dispatch to test a particular revision in either repository.
Check the run's SHA and jobs before relying on it. The development queue
and its review admission apply only to `EffortlessMetrics/shipper-swarm`.

## When checks run

| Event | Work performed |
|---|---|
| Open a draft, edit, push a revision, reopen, mark ready or change a label | No CI jobs. Run local proof and obtain independent review on GitHub's current test merge. |
| Submit the verified review on a ready PR | A read-only job verifies and retains the proof. A short result job confirms the artifact ID. |
| GitHub creates a merge group | Check admission again, run pinned Rust, policy, audit and selected checks on the group, then verify the current review and result. |
| Squash lands on `main` | Compare the landed tree with the verified group. No second build on a branch push. |
| Weekly or explicit full run | All twelve `CI` jobs. Collect full evidence on the reviewed source. |
| Release | Only `EffortlessMetrics/shipper` has release authority. Development builds cannot publish. |

The integration unit is one reviewed PR with one or more commits. A
new head or base needs new local evidence. A regenerated group needs new
hosted checks even if its tree is unchanged. Count producer jobs per
integrated PR, including retries, and report manual qualification and
maintenance separately. A larger queue merge count does not pool builds.

## Workflow Inventory

Every workflow under `.github/workflows/` and the lane each one occupies. Keep
this inventory aligned when workflows are added, removed, or retargeted.

| Workflow | Trigger | Lane | Required for merge? |
|---|---|---|---|
| `architecture-guard.yml` | Queue call for layer or guard changes | Layer imports and runner labels | When selected |
| `runner-routing-guard.yml` | Queue call for workflow surfaces or explicit dispatch | Syntax and hosted runners | When selected |
| `queue-admission.yml` | Submitted review with a receipt on a ready same-repository PR | Verify proof and rules from protected main | Before queue entry |
| `em-ci-routed-rust.yml` | Merge group or explicit dispatch | One pinned Rust producer and the required result. Dispatch runs Rust alone. | On the group |
| `ci.yml` | Queue call, weekly or manual | Policy and audit on groups. All twelve jobs on weekly and manual runs. | Policy and audit on groups |
| `coverage.yml` | Queue call for coverage paths or labels, or manual | Rust coverage reports | Advisory |
| `fuzz.yml` | Queue call for relevant paths, nightly or manual | Compile all binaries. Execute campaigns only nightly or on request. | Compilation when selected |
| `live-runner-interruption-rehearsal.yml` | Queue call for recovery paths or manual | Interrupt and resume on separate hosted workers | Both jobs when selected |
| `cross-run-recovery-rehearsal.yml` | Explicit swarm-only `workflow_dispatch` | Three separate seed/retry/finish runs with immediate-predecessor artifact provenance | Manual candidate evidence; not automatic PR proof |
| `native-candidate.yml` | Manual dispatch on swarm `main`, or opt-in Windows diagnostics on a branch | Locked archive execution, Cargo pipe tests and shared evidence guards on four hosts | Development evidence for #417 and #460 |
| `mutation.yml` | Queue call for labels, weekly or manual | Changed production files in the queue, default crates otherwise | Advisory |
| `release.yml` | `push` (tags `v*.*.*`) + `workflow_dispatch` | Release repository only | Inactive in swarm |
| `ripr.yml` | Queue call for relevant paths or manual | Checkout-wide static analysis | Advisory |

## Required PR gate

Branch protection requires **Shipper Rust Small Result** from GitHub
Actions app 15368. The PR and group are two different commits with
different proof. A maintainer records local results in a submitted review.
The [admission workflow](../../.github/workflows/queue-admission.yml)
checks the record using protected code. The [Rust workflow](../../.github/workflows/em-ci-routed-rust.yml)
owns the group result. It always reports a result, without checkout or
permissions. Missing, skipped, cancelled and failed required jobs all
fail the result. A manual Rust run cannot admit a PR.

A ready same-repository change to swarm `main` is eligible, including a
reviewed dependency update. Inspect changes from a fork before moving them
to a trusted branch. Never supply credentials to fork code. No organization
runner token, runner inventory or self-hosted labels are required.

The group runs on GitHub-hosted Ubuntu 24.04. Before building, the
producer compares its actual checkout with the group's SHA and tree.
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
broad CI build caches. Debug assertions stay enabled for tests. The Rust
producer restores a cache keyed by OS, toolchain, workflow and lockfiles.
Only a successful manual Rust run on `main` saves a shared entry. The
short-lived queue refs do not upload another copy of the Rust build.

Run `cargo test -p xtask --locked --test routed_draft_admission` to check
the event filters, toolchain, commands and failure cases for the required job.

### Prepare a local review for the merge queue

Use a separate clean worktree for each review. A receipt alone confers no
GitHub status, queue entry or release authority. A submitted maintainer
review attests to the local session and the independent reviewer.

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
with a fresh output directory. Fetch again if the PR head, base or test
merge moves.

In a container whose PID 1 does not reap child processes, run the proof
under an init such as `tini -s -- python3 -IB "$tool" prove "$pr" "$proof/results"`.
Do not filter tests to manufacture a passing receipt.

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

Use one **new** substantive review, targeting the exact head. An edit,
a label or a PR-body attachment cannot request admission. After the
independent reviewer agrees, save the narrative in `$proof/review.md`
with the final decision line above. Submit the combined record as a
comment when coordinating a review on your own PR.

```bash
repo=EffortlessMetrics/shipper-swarm
head=$(git rev-parse HEAD^2)
cd "$base"
{
  cat "$proof/review.md"
  printf '\n\n'
  cat "$proof/attachment.md"
} > "$proof/submission.md"
gh api "repos/$repo/pulls/$pr/reviews" -f event=COMMENT -f commit_id="$head" \
  -F body=@"$proof/submission.md" --jq '{id,state,commit_id,html_url}'
```

The [admission workflow](../../.github/workflows/queue-admission.yml)
runs on `pull_request_review: submitted`. Only a ready, same-repository
PR to swarm `main` with the receipt marker requests verification.
The validator rejects a competing legacy PR producer.
The required name is reserved for a verified review.
Only successful verification with a retained artifact ID selects
`Shipper Rust Small Result`. The result job has no token permissions.
Unrelated submitted reviews may show two skipped jobs, including an
unevaluated job name. They allocate no runners and do not grant admission.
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
admission checks and five-minute result. A missing, ambiguous, edited
or stale result leaves admission `NOT_PROVEN`. Inspect the error and
restore the missing proof.
Changing the source requires a fresh review. If the check binding or
workflow changes, inspect the protection and validator before proceeding.

### Enter and verify the queue

Run the read-only check immediately before requesting queue entry. Inspect
the returned IDs, required check, actual Actions run and current threads.
Stop if the checked head differs from the reviewed one. Submit the
verified node ID and head together so a racing push cannot change the PR.

```bash
set -euo pipefail
python3 -IB scripts/ci/queue_admission.py --check "$pr" > "$proof/admission.json"
test "$(jq -er .head "$proof/admission.json")" = "$head"
pr_id=$(jq -er .pull_request_id "$proof/admission.json")
gh api graphql -f id="$pr_id" \
  -f sha="$head" -f query='
    mutation($id:ID!, $sha:GitObjectID!) {
      enqueuePullRequest(input:{pullRequestId:$id,expectedHeadOid:$sha}) {
        mergeQueueEntry { id state position }
      }
    }'
```

Follow the [main queue](https://github.com/EffortlessMetrics/shipper-swarm/queue/main).
[`em-ci-routed-rust.yml`](../../.github/workflows/em-ci-routed-rust.yml)
invokes the protected validator with `--group --plan` before building
and `--group` after the selected checks. It rechecks current conversations,
the review and the active entry. It verifies the retained archive digest and compares
the receipt bytes to the authenticated review. The synthetic commit must
have the reviewed tree and base. Both checks around the build must agree on
the exact admission and group. A change during the build blocks the result.

Require the hosted Rust producer and `Shipper Rust Small Result` from
GitHub Actions app 15368 to both finish with `success` in the same run
attempt on the exact group SHA. Never combine jobs from different attempts.
For a replaced group, discard the old checks. Inspect the new group,
current base and admission. If GitHub removed the entry, fix the cause
and recheck before enqueueing again. After squash, compare the resulting
tree and parent with the verified group. Record the entry, group SHA,
provider, job, run attempt and landed commit on the PR or issue. No
direct merge, admin override or release operation is part of this path.

### Bounded recovery

If admission is unavailable, stop queue requests and inspect the failing
workflow and [#458](https://github.com/EffortlessMetrics/shipper-swarm/issues/458).
For a trigger regression, prepare one ordinary same-repository recovery
PR from current `main` on a branch outside `queue/`. Take the two squash
SHAs from #458. Inspect both changes and any later work first. In a
clean recovery branch, stage both reversals together.

```bash
git revert --no-commit "${CUTOVER_SHA:?}"
git revert --no-commit "${PILOT_SHA:?}"
git diff --cached --stat
```

Reverting just the cutover would call a retired pilot option on protected
main. Compare the restored workflows, tests and guide with #632. Keep the
admission writer installed. A change to that writer itself needs a separate
review on the restored route. Retain private build isolation or point the
old local helper at a fresh target. Record a maintenance fragment and
review the staged diff, including any change to the label descriptions.
For this combined rollback only, use a substantive review without an
admission attachment. Protected main's `--check` expects a review receipt.
The restored PR workflow supplies the required check directly. Verify
the rules, approvals, resolved threads and policy. Inspect the actual
`pull_request` run of `em-ci-routed-rust.yml` on the reviewed head.
Verify that the checkout is the exact reviewed test merge. Require
`success` for both the hosted Rust producer and the required result from
app 15368 in **that same run attempt**. Block on any missing or
unsuccessful result.

In the clean, reviewed test-merge worktree, read the live node ID only
if the head, base and merge still match. Keep the same `repo` and `pr`.

```bash
set -euo pipefail
head=$(git rev-parse HEAD^2)
pr_id=$(gh api "repos/$repo/pulls/$pr" | jq -er \
  --arg head "$head" --arg base "$(git rev-parse HEAD^1)" \
  --arg merge "$(git rev-parse HEAD)" --arg repo "$repo" '
    select(.state == "open" and .draft == false and .mergeable == true and
           .head.repo.full_name == $repo and .base.ref == "main" and
           .head.sha == $head and .base.sha == $base and .merge_commit_sha == $merge)
    | .node_id')
```

Run just the `gh api graphql` enqueue command [above](#enter-and-verify-the-queue)
with these verified values for `pr_id` and `head`. Require the same two
successful jobs together in one attempt on the new group SHA. Compare the
landed tree and parent. Keep protection intact. A manual job or a renamed
check cannot substitute for required proof. After recovery, compare live
labels with the restored manifest and reconcile any drift using the
reviewed [label procedure](#opt-in-group-checks).

## `ci.yml` — Full-CI Lane Map

The [CI workflow](../../.github/workflows/ci.yml) defines each job once.
The full suite runs every Sunday at 01:17 UTC (`17 1 * * 0`) and on manual
dispatch. The schedule avoids the daily fuzz campaign at 03:00 UTC.
For an admitted merge group the Rust controller calls only `policy`
and `security`. It checks their individual step outcomes as well as
the reusable workflow conclusion.

The workspace jobs install and select Rust 1.95.0 from the start. Only the
Linux target check follows stable. Fuzz smoke uses nightly. To reproduce the
stable check locally, run the command in the table from the workspace root.
The `+stable` selector overrides `rust-toolchain.toml` for that command.
Use the pinned toolchain for the test suite and release verification.

| Job | Predicate | Configured check |
|---|---|---|
| `lint` | Weekly or manual | `cargo fmt --all -- --check` and `cargo clippy --workspace --locked --all-targets --all-features -- -D warnings`. |
| `policy` | Group, weekly or manual | Run `policy-report` before the seven `--mode blocking-allowlist` checks so the uploaded reports retain the enforced results. Doc contracts stay advisory. See [non-Rust rollout](../policy/NON_RUST_ROLLOUT.md). |
| `test` (nextest) | Weekly or manual | `cargo nextest run --workspace --locked --all-features --profile ci` with `INSTA_UPDATE=no`, `PROPTEST_CASES=16`, and `PROPTEST_MAX_SHRINK_ITERS=1000`; then `cargo test --workspace --locked --doc`. Execution is on Linux. |
| `install-smoke` | Weekly or manual | Install the `shipper` facade from its local path, then run version/help commands. The required Rust producer verifies `.crate` packages separately. |
| `crypto-proptests-heavy` | Weekly or manual | `cargo nextest run -p shipper-encrypt --locked --all-features --profile ci` with `PROPTEST_CASES=256`; only this crate receives the heavier job. |
| `msrv` | Weekly or manual | Verify the checkout SHA and compiler, log the lockfile digest, then run `cargo +1.95.0 check --workspace --locked`. |
| `security` | Group, weekly or manual | `cargo audit` against the advisory database fetched by the run. |
| `docs` | Weekly or manual | `cargo doc --workspace --locked --no-deps --document-private-items` with `RUSTDOCFLAGS=-Dwarnings`. |
| `bdd` | Weekly or manual | Run the `bdd_publish`, `bdd_resume`, and `e2e_rehearse` CLI integration binaries. |
| `fuzz-smoke` | Weekly or manual | Five targets with a 60-second budget each: `load_state`, `resolve_token`, `schema_version`, `release_levels`, and `redact_output`. |
| `cross-platform` | Weekly or manual | `cargo +stable check --workspace --locked --target x86_64-unknown-linux-gnu`. This checks compilation on the current stable toolchain for one Linux target. |
| `release-build` | Weekly or manual | `cargo build --release --locked` for the default members, followed by a Linux CLI artifact upload. This is release-profile compilation, not publication. |

Policy and both nextest jobs cache `target/debug` so that their report
directories start empty. The full nextest job saves a build cache that BDD
can restore. Lint has a separate cache. The stable check keys its cache
by target and compiler build. The release build can reuse intermediate
files, but its cache excludes the `target/release/shipper` upload path.
Missing JUnit, policy or binary files fail their upload steps.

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
Queue events cannot cancel a manual or weekly run. The release-profile build
only compiles and uploads the Linux binary. This workflow never publishes.

Confirm the run's SHA matches the reviewed commit. Check all twelve jobs
and retain the policy reports, both JUnit artifacts and the Linux binary.
Record failures, skips or cancellations as incomplete evidence. Fix the
cause before repeating the run. A later change of source requires a fresh
decision about which evidence still applies. For the source contract and
negative tests, run `python3 scripts/ci/check-full-ci-hosted.py --test`.

### Opt-in group checks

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
| `coverage` | Request coverage even when the usual paths did not change. |
| `mutation` | Check changed production Rust files against the verified group base. |
| `full-ci` | Request both advisory jobs. To run all twelve CI jobs, dispatch `ci.yml`. |

Apply labels before queue entry. The plan reads them once for the group.
Later label edits neither launch jobs nor cancel an existing group.
The [selector](../../scripts/ci/queue_lanes.py) includes both sides of a
rename and checks the complete file inventory. Above GitHub's 3,000-file
limit it runs every path-based check. Missing pages within the limit
stop the group before building.

When manual full-CI proof is used as merge evidence, record the workflow run ID
in the PR so future queue stewards can audit what was proven.

## Native archive and cleanup checks

On Linux x64 or either supported macOS host, run the verifier fixtures
from the repository root. If the pinned compiler is missing, install it
with `rustup toolchain install 1.95.0`.

```bash
cargo +1.95.0 test --locked -p xtask --test release_binary_workflow
```

Even under `cargo +stable test`, the fixture selects Rust 1.95.0 for its
synthetic archives without downloading a toolchain. The verifier checks
the actual Rust and Cargo versions. The native jobs below run the built
Shipper executables on each matching platform.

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
| [Coverage](coverage.md) | `coverage.yml` | Cargo, crate, coverage workflow or Codecov configuration changes, a coverage label or explicit dispatch | Retain the reports for 14 days. Only an explicit main run can upload to Codecov. |
| `ripr-pilot` | `ripr.yml` | Changes to crate, xtask, Cargo, ripr or suppression files | Static analysis across the repository. Compare the findings with the patch. |
| `mutants-pr` | `mutation.yml` | Groups labeled `mutation` or `full-ci` | Report actual execution failures in the advisory job. |

## Scheduled

| Job | Schedule | What it proves |
|---|---|---|
| [`fuzz` matrix](#fuzz-campaigns) | `fuzz.yml` — daily in swarm, manual in both repositories | Three workers cover six daily targets and a weekly rotation. The summary requires reports, logs and corpus evidence from this attempt. |
| `crypto-proptests-heavy` | `ci.yml` — weekly or manual | Full-strength `proptest` for `shipper-encrypt` round-trips (90-minute budget). |
| `mutants-weekly` | `mutation.yml` — Sunday 04:00 UTC | Mutation score across `shipper-duration` / `shipper-types` / `shipper-config`. Expanding to full trust-critical surface is a future rollout step (60-minute budget today). |

## Fuzz campaigns

Merge groups that change only `crates/shipper-cli/src/` or
`crates/shipper-cli/tests/` among the watched paths skip the fuzz build.
The fuzz workspace disables the façade's CLI feature. Manifest changes
still trigger the check, which rejects a resolved `shipper-cli` dependency
until the queue path selector is updated. Scheduled and manual runs always check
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

## Targeted mutation on a merge group

If the plan includes `mutation` or `full-ci`, the queue calls
`mutation.yml` with the verified group base.

```bash
cargo xtask mutants-pr --changed --base "$BASE_SHA"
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
The BDD job in `ci.yml` runs
`cargo test -p shipper-cli --locked --test e2e_rehearse -- --nocapture`, which exercises
a real `shipper publish` interruption/resume sequence against fake Cargo and a
mock registry, then checks `state.json`, append-only `events.jsonl`, skipped
published crates, and duplicate-publish invariants.

### Runner artifact interruption/resume proof

On selected merge groups and manual dispatches, `interrupt` and
`resume` run on two fresh GitHub-hosted Ubuntu runners with separate
30-minute limits. The first uploads interrupted `.shipper` state, including
hidden files. The second downloads that run's artifact before executing the
resume test. Each phase requires Cargo to succeed with exactly one passing
test. An empty test selection or missing artifact fails the job. Fork PRs
cannot run these jobs.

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
| Admission on the reviewed PR | `queue-admission.yml` verifies the submitted review and local proof |
| Required integration result | Require the hosted producer and `Shipper Rust Small Result` to succeed in the same `em-ci-routed-rust.yml` run attempt on the current group SHA |
| Merged candidate Rust proof | Dispatch `em-ci-routed-rust.yml` and require both jobs to succeed in one run attempt on the exact merged candidate SHA |
| Workspace tests pass | Required Rust workflow, plus `ci.yml` `test` on weekly or manual runs |
| Native Linux target check compiles | `ci.yml` `cross-platform` lane for x86_64 Linux on weekly or manual runs |
| Security advisory check | `ci.yml` `security` (`cargo audit`) on the group, weekly or manual runs |
| No architectural drift | `architecture-guard.yml` |
| Format clean | Required Rust workflow, plus `ci.yml` `lint` on weekly or manual runs |
| Clippy clean | Required Rust workflow, plus `ci.yml` `lint` on weekly or manual runs |
| MSRV verified | `ci.yml` `msrv` + `release.yml` `msrv-gate` |
| BDD scenarios pass | `ci.yml` `bdd` on weekly or manual runs |
| No panic-family debt added | `release.yml` `policy-gate` (`no-panic check --mode blocking`) |
| Policy gates green | `ci.yml` `policy` (every xtask check in blocking-allowlist) |
| Static exposure signal | [`ripr` repository pilot](ripr.md) (advisory) |
| Mutation signal (opt-in) | `mutation.yml` `mutants-pr` (label-gated) or `mutants-weekly` |
| Coverage report | `coverage.yml` on selected paths, `coverage` or `full-ci` labels at queue entry, or explicit dispatch |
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

After changing the hosted workflows, require the producer and
`Shipper Rust Small Result` to succeed in one run attempt on the
reviewed commit. Confirm that branch protection still selects that
GitHub Actions check. A `merge_group` trigger alone cannot establish
that the repository has an active merge queue.

### Focused evidence on groups

The architecture guard and `ripr` run once on matching merge groups.
The required result includes the selected architecture guard. The
`ripr` report remains advisory.

Run `scripts/ci/no-bare-self-hosted.sh` to check literal runner labels and the
regression fixtures. Run `python3 scripts/ci/check-source-guards.py plan`
for direct upward imports in the planning layer. Repeat with `ops`,
`runtime` and `state`. These checks require Python 3 and report the number
of files read. See [the pilot guide](ripr.md) for report verification.

### Queue policy proof

The trusted `policy` job runs the seven blocking allowlist checks,
advisory document contracts and report upload. The admission receipt alone
cannot prove the group passed. Run `cargo precommit` separately against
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

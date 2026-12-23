# Migrate `shipper` to `shipper-swarm` (runbook)

Status: active-development cutover complete.

`EffortlessMetrics/shipper-swarm` is now the active development repository.
`EffortlessMetrics/shipper` remains the release authority for crates.io
publishing, release evidence, and signing credentials until that authority is
explicitly moved.

The repository setup and seed steps below document the completed cutover.
For routine work, follow [swarm operation](../status/SWARM_OPERATION.md)
and the [CI guide](../ci/test-evidence-lanes.md).

## Scope and operating constraints

- **Source of truth during migration:** `EffortlessMetrics/shipper` remains the release authority until explicitly moved.
- **Swarm repo shape:** create **public** `EffortlessMetrics/shipper-swarm` with default branch `main`.
- Run hosted integration on merge groups. Keep explicit Rust dispatch for diagnostics. Only a reviewed, ready same-repository PR with verified local evidence can enter the queue.
- **Gate style:** branch protection should require only a **normalized result check** after proof sequence passes.
- **Credential boundary:** do not place publish/signing credentials in `shipper-swarm` during initial migration.

## Target state

| Area | Decision |
|---|---|
| Source repo | `EffortlessMetrics/shipper` |
| Swarm repo | `EffortlessMetrics/shipper-swarm` |
| Visibility | Public |
| Default branch | `main` |
| Merge model | Squash merge only in swarm; sync back to `shipper` uses merge commits |
| Required check | `Shipper Rust Small Result` only |
| Release authority | Keep release/publish/signing in `shipper` initially |
| Development CI | GitHub-hosted runners. The required Rust producer uses Ubuntu 24.04. |
| Fork PR policy | Review the changes before moving them to a trusted branch. A fork cannot request admission. |

## Phase 1 — Create and seed `shipper-swarm`

### 1) Create and configure repository

Configure `EffortlessMetrics/shipper-swarm` with:

- Visibility: public
- Default branch: `main`
- Allow squash merge: yes
- Allow merge commit: no
- Allow rebase merge: no
- Auto-merge: enabled
- Delete branches on merge: enabled
- Branch protection: **off initially**

### 2) Add minimum shared infrastructure

Enable GitHub Actions with read-only defaults. Development uses hosted
runners and needs no runner group or inventory secret. Keep these credentials
out of `shipper-swarm` throughout the cutover.

- `CARGO_REGISTRY_TOKEN`
- crates.io tokens
- release signing secrets
- release/publish tokens

### 3) Seed from `shipper/main`

`shipper-swarm/main` must preserve `shipper/main` ancestry. Do not use an
orphan snapshot seed. The swarm repo should become a branching continuation of
the release-authority repo:

```text
shipper/main:
A---B---C---D

shipper-swarm/main:
A---B---C---D---S1---S2
```

```bash
git clone git@github.com:EffortlessMetrics/shipper-swarm.git
cd shipper-swarm

git remote add public git@github.com:EffortlessMetrics/shipper.git
git fetch public --prune --tags
git fetch origin --prune

git switch -C main public/main
git push --force-with-lease origin main

git fetch origin main
git switch main
git reset --hard origin/main
```

After seeding, verify that `shipper/main` is an ancestor of
`shipper-swarm/main`:

```bash
git merge-base --is-ancestor public/main origin/main
git rev-list --left-right --count public/main...origin/main
```

Expected result:

```text
0 N
```

where `N` is the number of swarm-only commits after the seed point.

After a later non-squash sync from `shipper-swarm` to `shipper`, the source
repo will contain a merge commit that is not yet on `shipper-swarm/main`. Pause
normal swarm PR merges and fast-forward `shipper-swarm/main` to `shipper/main`
before continuing development. That restores the `0 N` ancestry shape without
using orphan snapshots or squashing the sync commit.

## Phase 2 — Verify the required Rust check

The [Rust workflow](../../.github/workflows/em-ci-routed-rust.yml) runs
a single hosted producer. Confirm it verifies the active Rust and Cargo
versions, then runs the [complete command list](../ci/test-evidence-lanes.md#required-pr-gate),
including package verification in a fresh directory. The only required
check is `Shipper Rust Small Result` from GitHub Actions. Leave the
producer and other checks out of branch protection.

## Phase 3 — Check runner selection and evidence

Run the source checks from the repository root.

```bash
scripts/ci/no-bare-self-hosted.sh
python3 scripts/ci/check-full-ci-hosted.py --test
python3 scripts/ci/check-live-interruption-routing.py --test
cargo test --locked -p xtask --test routed_draft_admission --test runner_guard_routing
```

Record the source commit, workflow run ID, selected jobs, conclusions and
artifact names. The group result runs without a checkout and refuses
any producer status other than success. The separate release workflow
remains restricted to `EffortlessMetrics/shipper`.

## Phase 4 — Verify branch protection

1. Confirm that draft, ready and edit events launch no jobs. Verify the
   [review receipt](../ci/test-evidence-lanes.md#verify-admission-before-queueing)
   before enqueueing a ready, same-repository PR.
2. Verify the exact source and selected commands, including the nonzero
   outcome on a skipped, failed or cancelled producer in the regression tests.
3. Check the protected context and its GitHub Actions provider on `main`.
   A manual workflow run alone cannot establish a PR result.
4. Verify the group Rust, policy and audit jobs, then compare the landed
   tree with the group. For a reviewed runner change, use the [manual full suite](../ci/test-evidence-lanes.md#manual-full-ci-proof-for-a-pr).

Check the live rules before changing when PR checks run. These commands
read the required context and provider, applicable rulesets and the queue
configuration for development `main`.

```bash
repo=EffortlessMetrics/shipper-swarm
gh api "repos/$repo/branches/main" --jq '.protection.required_status_checks.checks'
gh api "repos/$repo/rules/branches/main" --jq 'map(.type)'
gh api graphql -f query='
  query {
    repository(owner: "EffortlessMetrics", name: "shipper-swarm") {
      mergeQueue(branch: "main") { id }
    }
  }' --jq '.data.repository'
```

Look for `Shipper Rust Small Result` from GitHub Actions (app ID `15368`).
A null `mergeQueue` means that declaring a `merge_group` event in YAML
alone cannot admit a PR. A failed query leaves the rule state unknown.
If the expected queue or protection is missing, stop. Verify the rules with
the repository owner. Never substitute a manual run, skipped check or
administrator merge for a successful queue entry and actual group.
See [the queue transition](https://github.com/EffortlessMetrics/shipper-swarm/issues/458).

## Phase 5 — Cut over active development

Operator instruction to contributors:

- New `shipper` development targets `EffortlessMetrics/shipper-swarm`.
- Clone side-by-side; do not retarget existing clones in place.
- Do not push to `main` directly.
- Open PRs against `shipper-swarm/main`.
- Verify local evidence, submit the independent review record and confirm
  `Shipper Rust Small Result` at admission and on the merge group.
- Do not add publish/signing credentials.
- Do not run real publish flows in swarm PR CI.

[Dependabot](../../.github/dependabot.yml) checks Cargo and GitHub Actions
versions weekly on Mondays at 06:00 New York time. The 14-day cooldown
applies to new versions, so an eligible update can wait until the next
weekly check. Security updates are exempt. This setting governs Dependabot
PRs only. It leaves Cargo resolution and the Rust 1.95 baseline unchanged.

Dependabot needs the same independent review and admission as human changes.
It needs no additional access to secrets.

Use a maintainer refresh only when the normalized gate actually fails or the
candidate requires a repair:

1. Confirm the bump is narrow and does not overlap an active human or agent PR.
2. Run focused local validation, at minimum `cargo check --workspace --locked`
   for Cargo dependency bumps.
3. Apply the required repair in a maintainer-authored commit or recreate the
   bump on a trusted same-repo branch.
4. Merge only after the normal `Shipper Rust Small Result` is successful and a
   current substantive review through Codex, Claude, or a human reviewer is
   clean. Advisory bot signals are supplemental when available and are not a
   substitute for substantive review.

If the same bump also opens in `EffortlessMetrics/shipper`, close the source
repo PR as duplicate maintenance work. Accepted dependency updates flow back to
the release-authority repo through the normal non-squash swarm sync.

## Additional checks after cutover

Use the [workflow inventory](../ci/test-evidence-lanes.md#workflow-inventory)
for path filters, label selection and full CI schedules. Only the release
repository performs real publication.

## Historical cutover evidence

PRs #2 and #3 established the required result and the same-repository PR
flow. PRs #17, #22, #24 and #31 exercised an older system that chose from
private runner groups and a fallback. Those runs document the migration.
Current development uses GitHub-hosted runners directly.

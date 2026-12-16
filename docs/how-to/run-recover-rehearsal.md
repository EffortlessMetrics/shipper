# How to rehearse recovery after an interruption

Use the development rehearsals to check how Shipper resumes a partially
published workspace. They use a loopback registry and intercept Cargo uploads.
They create no public versions. Repeat these checks after a change to release recovery,
persistence, reconciliation or the Actions handoff.

## Stop a real publisher after one upload on Linux

Run the [three-crate journey](../../crates/shipper-cli/tests/recovery/journey.rs)
from a checkout with the pinned Rust toolchain, Git and permission to bind
loopback. Verify that both tests run. Other platforms exclude these tests
because the positive process-identity check is Linux-specific.

```bash
cargo test --locked -p shipper-cli --test e2e_rehearse \
  journey::
```

Each format gets fresh local Git checkouts, real package archives, a
loopback registry and a separate upload log. The tests run doctor,
planning and isolated preflight. A fast assessment records skipped checks.
The safe policy then runs a simulated workspace dry run. The fixture
checks both outcomes in human and JSON reports against the matching
journal and dry-run log.

- Stop on `failed` even when the assessment exits zero. Standalone
  preflight cannot prevent a separate invocation of `publish`.
- After a successful dry run, first-time ownership remains unverified.
  The verdict is `not_proven`. The suggested action requires confirmation.
  Only the simulated publisher proceeds. Both assessments must leave
  registry acceptance and visibility pending.

The test verifies the recovery checkout's commit separately. A matching
plan ID alone cannot establish source identity. The fake Cargo process
records invocations. It never uploads the real package archives, so this
test cannot prove the bytes a live registry would receive.

1. A local registry holds the first visibility request open. The test
   confirms that the journal and state record an accepted upload and that
   a second publisher cannot start. It then kills the original CLI process.
2. `status --durable` changes from `live` to `interrupted`. The test
   copies the full state directory to a new checkout of the same commit.
   Inspecting the absent receipt must point to events and durable status.
   Separate copies exercise a changed plan, a corrupt attempt counter and
   an unavailable registry. The tests check the entire JSON error against
   human guidance. None may trigger another upload. A visibility outage
   leaves the acknowledged upload pending verification.
3. `resume` checks visibility for the first crate, then uploads the other
   two in order. The test checks the original journal prefix, rebuilt state,
   receipt and exact registry versions against three calls in an external
   fake Cargo log. Both human and JSON runs must report completion and
   point to the retained evidence.

This covers process loss on one Linux host. It cannot establish power-loss
durability, artifact delivery after runner loss or permission to publish.
For a real interruption, follow [the recovery steps below](#recover-an-actual-release).

## Check the local fixture

From a clean checkout with the pinned Rust toolchain, run the three-crate test
and the release artifact controls. Check that each command actually ran tests.

```bash
cargo test -p shipper-cli --test e2e_rehearse --locked \
  rehearsal_interrupted_publish_then_resume_preserves_invariants \
  -- --exact --nocapture
cargo test -p xtask --test release_resume_workflow --locked
```

The [selector tests](../../scripts/ci/test-release-resume-artifacts.py)
execute the release workflow's Bash and jq with fixture responses. They also
cover the protected checkpoint approval, invalid archive metadata, refusal
of stale evidence and the cumulative retry ceiling.

## Check the handoff between two runners

With Actions write access in the development repository, dispatch the
[live runner rehearsal](../../.github/workflows/live-runner-interruption-rehearsal.yml)
on the merged commit you are testing.

```bash
repo=EffortlessMetrics/shipper-swarm
gh workflow run live-runner-interruption-rehearsal.yml --repo "$repo" --ref main
```

The first job publishes two fixture crates, stops on the third and uploads
its evidence. A fresh runner restores that directory, recreates the same
workspace, calls `shipper resume` and uploads the result. Use the ID of your
specific dispatch. Check its source SHA and both job results.

```bash
: "${RUN_ID:?Set RUN_ID to this rehearsal run}"
gh run view "$RUN_ID" --repo "$repo" --json headSha,conclusion,jobs
gh run download "$RUN_ID" --repo "$repo" \
  --name "shipper-live-interruption-seed-$RUN_ID" --dir "seed-$RUN_ID"
gh run download "$RUN_ID" --repo "$repo" \
  --name "shipper-live-interruption-resume-$RUN_ID" --dir "resumed-$RUN_ID"
```

Check for the original event prefix, the original package attempts and a
terminal `receipt.json` in the resumed evidence. The fake Cargo log must
show no second upload for either completed crate.

## Check two successive resumptions

The [cross-run rehearsal](../../.github/workflows/cross-run-recovery-rehearsal.yml)
uses three separate dispatches. Keep `main` on the same SHA throughout.
Capture each run ID, confirm the source and wait for that phase to pass
before starting the next. If the source moves, start a new rehearsal.

```bash
repo=EffortlessMetrics/shipper-swarm
workflow=cross-run-recovery-rehearsal.yml
gh workflow run "$workflow" --repo "$repo" --ref main -f phase=seed
```

After the seed passes, set `SEED_ID` to its run ID. The first resume deliberately
stops again on the third crate.

```bash
gh workflow run "$workflow" --repo "$repo" --ref main -f phase=retry \
  -f predecessor_run_id="${SEED_ID:?Set SEED_ID to the seed run ID}"
```

After the retry passes, set `RETRY_ID` to that new run ID. Reusing the seed
would discard an attempt.

```bash
gh workflow run "$workflow" --repo "$repo" --ref main -f phase=finish \
  -f predecessor_run_id="${RETRY_ID:?Set RETRY_ID to the retry run ID}"
```

Every phase retains `shipper-state-final` and `shipper-toolchain`. Record
the run, attempt, artifact ID and archive digest for each phase. Compare
`cross-run-harness.json`, `state.json`, `events.jsonl` and `fake-cargo.log`
across downloads in separate empty directories. Only the final phase should
have a receipt.

| Phase | Predecessor | Cumulative fake uploads for A, B, C |
| --- | --- | --- |
| Seed | None | 1, 1, 1 |
| Retry | Seed run | 1, 1, 2 |
| Finish | Retry run | 1, 1, 3 |

The plan ID must stay fixed, each journal must contain its predecessor's
bytes as a prefix, and all three crates must finish published. A green
workflow means the controlled stops and the final recovery matched the
fixture. This exercise does not test abrupt runner loss, public registry
propagation or production authorization.

## Recover an actual release

A production interruption is a separate release-authority operation in
`EffortlessMetrics/shipper`. A tag can create permanent registry history.
Never push a throwaway tag or cancel a live train to run this exercise.
A manual `mode=rehearse` dispatch runs preflight only.

1. Stop and reconcile the interrupted operation with the registry. A lost
   runner may never upload evidence. Without a complete, verified checkpoint,
   preserve the available records and escalate to the release owner.
2. Identify the immediate producer of `shipper-state-final`. Use the original
   publication on the first recovery and the most recent interrupted resume
   on the next one. Check the archive's identity, auth receipt, journal and
   cumulative attempts. A preflight or development fixture is ineligible.
3. Follow [checkpoint approval](../release/release-preparation-checklist.md#approve-the-immediate-recovery-checkpoint)
   to bind the reviewed retry ceiling and the exact archive. Use the
   [release runbook](../release-runbook.md#9-resume-an-interrupted-train)
   for a new `mode=resume` dispatch. Do not rerun the tag job.
4. Verify that the new `shipper-state-final` retains the journal prefix
   and cumulative attempts. Resolve each ambiguous outcome before any further
   upload. For durable status, restore the evidence as `.shipper/` in the
   matching workspace and use the approved binary.
5. After successful recovery, [verify the entire release](../release-runbook.md#10-verify-and-close-the-release),
   including all 13 exact public versions and the installed facade. Confirm
   GitHub Release finalization separately. A successful resume does not
   trigger the original tag job's release step.

If any check fails, retain the run IDs and archive digests and stop.
See [Inspect a stalled run](inspect-a-stalled-run.md) for investigation
steps and [the recovery issue](https://github.com/EffortlessMetrics/shipper/issues/90)
for the original acceptance criteria.

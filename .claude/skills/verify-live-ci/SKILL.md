---
name: verify-live-ci
description: Classify live GitHub checks and merge integration for a substantively reviewed PR. Use only after review-pr returns REVIEW_CURRENT and whenever checks, base, mergeability, or conversations change.
---

# Verify live CI and integration

This skill evaluates **integration posture**, not candidate quality. It may run only after the current substantive result is `REVIEW_CURRENT`.

## Reload live state

Resolve and record repository, PR, reviewed head SHA, current base SHA, current merge-base SHA, synthetic merge/check commit where applicable, draft state, mergeability, required checks, workflow runs, review threads, and branch protection/conversation requirements.

If head, base, merge-base, review rules, or relevant configuration moved in a way that affects reviewed semantics, return `NOT_PROVEN` and route back to `review-pr` for affected dimensions.

## Establish the applicable rules

Ask which live rule or checked-in contract requires each signal, which
producer owns it and which revision it evaluated. Check the target branch,
applicable rulesets and the actual PR requirements. Compare the expected
check, app, event, revision and attempt with the observed jobs. An empty or
partial result from one API cannot establish absence of requirements.
Use another authoritative view when available.

Return `NOT_PROVEN` if the governing rules themselves are unknown, an
applicable required proof was never run, a required result is unavailable or its
meaning cannot be established. Name the missing fact and how to verify it.
A known failure is `MERGE_BLOCKED` when the failed check is required. A required run still legitimately in
progress is `PR_IN_FLIGHT` unless a separate blocker already prevents merge.
If substantive review is unavailable, return to `review-pr` before evaluating
integration. In directed review take changed facts back to the same thread.

## Swarm merge queue

Draft, ready, edit and synchronize events launch no CI. A submitted review
with independently verified local evidence must produce the native
`Shipper Rust Small Result` from Actions app 15368. From protected main
run `python3 -IB scripts/ci/queue_admission.py --check "$pr"`. Compare
the result with the reviewed subject and inspect the live rules, review,
conversations, check and retained artifact. Follow the
[queue procedure](../../../docs/ci/test-evidence-lanes.md#verify-admission-before-queueing).
A successful admission makes the PR eligible for queue entry only.
The same required name on a merge group has a distinct producer. Check
the actual group SHA, base, tree, selected jobs and native result. Never
reuse proof for an earlier or regenerated group.
Only the [combined rollback](../../../docs/ci/test-evidence-lanes.md#bounded-recovery)
uses the restored hosted PR check in place of review admission.

## Check classification

Follow [the changelog fragment guide](../../../docs/how-to/manage-changelog-fragments.md#why-this-is-not-ci) for staged `cargo precommit`. Classify a missing
receipt as `NOT_EXECUTED` when the hook did not run. If execution is unknown,
record that uncertainty. Neither creates a hosted gate. Inspect the actual
fragment requirements and any reported failure. Evaluate required Rust, applicable
policy, substantive review, and conversation requirements on the current
effective subject. Unexecuted applicable policy remains `not_proven`.

Classify every required signal explicitly:

```text
success
failed
pending
cancelled
skipped
not_applicable
stale
malformed
unavailable
not_proven
action_required
```

A rate-limited or unavailable reviewer is not a clean review. A skipped route implementation job can be correct only when the repository’s normalized required result proves the selected route. An earlier-head run cannot satisfy the current effective subject.

Green CI alone is not merge readiness. Require terminal required checks on the reviewed subject, a current substantive review, zero unresolved substantive conversations, non-draft posture where required, and actual mergeability.
For each blocker, name the active rule or actor, its source of authority, and the affected claim. A PR-body checklist cannot supersede checked-in policy.

## Result

Return exactly one integration posture:

```text
INTEGRATION_READY
PR_IN_FLIGHT
MERGE_BLOCKED
NOT_PROVEN
```

- `INTEGRATION_READY`: current review remains valid, required checks are terminal-success or explicitly not applicable, substantive threads are resolved with evidence, and the PR is mergeable.
- `PR_IN_FLIGHT`: valid candidate review exists, but one or more required current-head signals are still legitimately pending.
- `MERGE_BLOCKED`: a named current failure, conversation, draft state, branch rule, conflict, or actor blocks merge.
- `NOT_PROVEN` applies when the governing rules, subject, review, required evidence or its interpretation cannot be established.

Never report `INTEGRATION_READY` as publication authorization.

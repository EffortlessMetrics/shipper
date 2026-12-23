---
name: review-pr
description: Perform directed review of a pull request in one continuing thread and post precise inline findings. Use when asked to review/check a PR, assess merge readiness, review open PRs, or when finish-pr needs a current candidate judgment.
---

# Substantive pull-request review

## Purpose

Review the effective pull-request candidate, not merely the visible patch or a green check list. Produce precise inline findings when defects exist and a useful inspection record when they do not. This skill returns a **candidate judgment**; live CI and mergeability are evaluated later by `verify-live-ci`.

## Immutable review subject

Reload and record the exact effective subject before reviewing:

```text
repository
PR number
head SHA
base ref and base SHA
merge-base SHA
synthetic merge/check commit, when CI evaluates one
review skill/rules identity
relevant tool, schema, fixture, configuration, and receipt identities
```

The head SHA alone is insufficient. Base or merge-base movement can change the effective candidate without moving the head. A synthetic merge/check commit is evidence only for the exact parent identities from which it was created.

If any identity cannot be resolved, return `NOT_PROVEN`; do not infer it from a branch name, PR title, stale local checkout, or earlier review.

## Review posture

Reviewer identity alone does not create independence. State whether this reviewer authored or repaired the current head, which live evidence was reloaded, which external repository controls were used, what correlated-failure risks remain, and whether the review is author-side or independent. An agent that pushes a repair becomes an author of that head; its earlier review cannot count as independent verification.

Keep the candidate read-only during review. One writer owns later repairs.
Explicitly distinguish independent evidence from a continued author-side review.

## Directed review in one thread

Keep the same reviewer and conversation from the first question through
the decision. Ask one question at a time. Request an observable answer
such as a code location, failing fixture, output or artifact identity.
Follow up on what the previous answer left uncertain. Reuse the challenge
packet if available. A direct review can start here.

If the thread is lost, disclose the break, reload the exact subject and
open findings, and recheck affected answers against the source. An inherited
summary alone cannot establish a current review.

For example, a claim that resume prevents duplicate uploads might lead to
the following exchange. Adapt the next question to the evidence.

1. Where can a successful upload lose its acknowledgement? Trace the actual
   Cargo call through reconciliation to the event and the CLI result.
2. If the answer cites a status field, what independently counts uploads?
   Check the fake Cargo ledger outside the state directory. Interrupt at
   that boundary and resume with the same registry and plan.
3. If the ledger shows one upload, what happens when the registry cannot
   answer? Check the refusal, preserved evidence, exit status, JSON and
   human next action. Show which assertion fails under a blind retry.
4. If a repair changes that path, which scheduler, legacy journal, embedding
   caller or release consumer could still disagree? Revisit those consumers
   on the repaired source and identify any remaining uncertainty.

Keep a short record of the decisive questions, evidence, findings and gaps.
Inspect every applicable dimension below. The exchange can span multiple
skills. A list of parallel opinions, repeated prompts without checking the
answers, or a vote cannot establish the result. A separate independent
review, when required, has its own continuing thread and stated authorship.

## Procedure

### 1. Reconstruct the claim

Read the PR body, controlling issue/specification/plan, explicit non-goals, cumulative candidate, commit history, prior review findings, current checks, and relevant repository instructions. Convert the claim into concrete acceptance predicates and identify what the PR says it does **not** prove.

Do not treat PR-body assertions, commit messages, or earlier agent notes as observed fact. Mark evidence as:

```text
Observed
Reported
Not verified
```

### 2. Inspect the complete semantic surface

Inspect every changed file. Then follow relevant semantic owners beyond the diff:

- callers, consumers, adapters, and public entry points;
- schemas, serializers, validators, migrations, fixtures, snapshots, and goldens;
- package, installer, editor, protocol, workflow, release, and support surfaces;
- documentation and claims that can drift from implementation;
- historical defects and nearby code that establish the intended invariant.

Trace the actual production/runtime/protocol/editor/installer/package/release route. Do not stop at a helper merely because the changed function looks locally correct.

### 3. Apply proportionate challenge passes

Try to falsify the candidate across the dimensions it touches:

1. correctness and invariant preservation;
2. architectural ownership and duplicate authority;
3. integration, consumers, compatibility, and platform behavior;
4. test-oracle grip and realistic wrong implementations;
5. security, privacy, credentials, release authority, and claim boundaries;
6. failure, refusal, stale, malformed, unavailable, opposite-direction, rollback, and recovery paths;
7. unnecessary complexity and a materially simpler design.

Use historical defect controls, schema/validator agreement, derived rather than self-attested evidence, artifact/topology/digest verification, and removal experiments when proportionate. A test that passes for the broken implementation is not proof.

### 4. Reconcile existing findings

List current human and bot review threads before posting. Evaluate each against the exact current subject and assign one disposition:

```text
Blocking
NonBlocking
RefutedWithEvidence
DuplicateOrSuperseded
StaleAfterHeadChange
StaleAfterBaseChange
AcceptedFollowUp
RootDecisionRequired
```

A rate-limited, skipped, failed, cancelled, malformed, placeholder, or unavailable automated review is unavailable evidence, not a clean review. Zero unresolved threads does not prove that a substantive review occurred.

### 5. Publish one bounded review

Prefer one review submission containing exact-line inline comments. Before posting each finding, search existing threads and suppress duplicates. Anchor the review to the reviewed head commit.

Use one failure mode per inline thread:

```text
[P0|P1|P2] Short title

Failure mode:
Why here:
Fix direction:
Validation:
Confidence:
Evidence: Observed | Reported | Not verified
```

- `P0`: concrete correctness, safety, release, security, or data-integrity defect.
- `P1`: material contract, integration, or maintainability risk worth fixing before merge.
- `P2`: durable cleanup or bounded follow-up that can be deferred explicitly.

Use a top-level review comment only for a cross-cutting or unanchorable finding. If the authenticated reviewer cannot request changes on its own PR, submit `COMMENT` with explicit blocking language; do not manufacture an approval.

When no actionable findings remain, do not post `LGTM`. Post:

```text
No actionable findings emitted.

Reviewed subject:
Inspected surfaces:
Challenge passes:
Decisive questions and evidence:
Existing-finding disposition:
Residual risk:
Validation signal:
  Observed:
  Reported:
  Not verified:
Independence posture:
Candidate result: REVIEW_CURRENT
```

For a swarm queue candidate, use the [local proof and admission procedure](../../../docs/ci/test-evidence-lanes.md#prepare-a-local-review-for-the-merge-queue).
Complete the independent review first. The maintainer appends the exact
receipt after the final candidate decision in one submission on the
reviewed head. Include a single verdict token in the narrative. A later
coordinator review supersedes the record. A comment by the author does
not grant approval.
Only the [combined rollback](../../../docs/ci/test-evidence-lanes.md#bounded-recovery)
uses the restored hosted PR check in place of review admission.

### 6. Return the substantive result

Return exactly one candidate judgment:

```text
REVIEW_CURRENT
CHANGES_REQUIRED
NOT_PROVEN
BLOCKED_BY_PREREQUISITE
SUPERSEDED_OR_CLOSE
```

`REVIEW_CURRENT` means the reviewed effective subject has no unresolved blocking substantive finding. It does **not** mean checks are terminal, the PR is mergeable, or publication is authorized.

## Repair and re-review

When the result is `CHANGES_REQUIRED`, consolidate valid findings into one repair packet for one writer. The writer must reply to each valid inline thread with the fixing commit and focused proof, or with evidence-backed rejection, before resolution. Blanket automated thread resolution is forbidden.

After repair, return to the same reviewer with the new head, the changed
facts and the original failing example. Ask which evidence still applies
and what new counterexample could survive. Refresh the effective subject.


```text
rerun affected proof
→ challenge changed semantic subjects
→ re-review affected findings and dimensions
→ inspect repair-created edge cases
→ update the substantive result
```

Do not restart every review pass solely because the SHA changed, but never reuse review evidence for a semantic subject the repair, base movement, merge-base movement, rules change, or relevant configuration change affected.

## Related and stacked PRs

Review every candidate PR individually. Only after each child has its own current candidate judgment may a parent or campaign synthesize cross-PR schema, identity, authority, artifact-set, limitation-propagation, fan-in, and merge-order contracts. The synthesis is not batch approval and cannot substitute for a child review.

## Codex execution mechanics

Use the GitHub connector for PR metadata, diffs, threads, and review submission; use local `git`/`gh` only for gaps such as exact merge-base computation or Actions logs. Use the same active Codex conversation for each follow-up. When an independent reviewer is needed and available, continue its existing thread. Reviewers must not edit, commit, push, resolve threads or change the PR. The coordinator consolidates findings, submits the review and records the candidate result.

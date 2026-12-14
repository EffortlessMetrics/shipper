# How to inspect Shipper state, events, and receipts

After a Shipper run, the core execution files in `.shipper/` tell the
release story, and optional evidence artifacts answer narrower questions such
as auth posture, ambiguity reconciliation, or remediation planning. Different
questions → different file.

## Which file for which question?

| Question | File | Command |
|---|---|---|
| Is the retained run terminal, live, interrupted, or still unknown? | correlated local evidence | `shipper status --durable` |
| Exactly what happened, and when? | `events.jsonl` | `shipper inspect-events` |
| What's the current state (for resume)? | `state.json` | `cat .shipper/state.json` |
| What was the final outcome + evidence? | `receipt.json` | `shipper inspect-receipt` |
| Which auth path was observed? | `auth-evidence.json` | `jq '.' .shipper/auth-evidence.json` |
| How was an ambiguous publish reconciled? | `events.jsonl` / `reconciliation.json` | `jq -c 'select(.event_type.type == "publish_reconciled")' .shipper/events.jsonl` |
| What would remediation do? | `remediation-plan.json` | `jq '.' .shipper/remediation-plan.json` |

**Authority order:** events are truth, state is a projection, receipt is a summary. When they disagree, events win. See [INVARIANTS.md](../INVARIANTS.md).

## Start with durable status after an interruption

```bash
shipper status --durable
```

This local, registry-bypassing mode correlates the authoritative event segment
with state, receipt, reconciliation, plan, workspace, and lock evidence. For
parseable evidence, disagreement gets its own fail-closed status; missing
identity, cross-host liveness, or an unavailable process probe can remain
`unknown`. A `NotLive` observation by itself is not permission to resume; use
the reported rerun posture and reason.

A malformed lock record leaves liveness uncertain. For an otherwise
consistent unfinished run, expect `unknown` with `inspect_events` and no
resume command.

Run it from the matching Cargo workspace with the same manifest, package,
configuration, registry and state-directory selection as the retained run.
Durable status still invokes Cargo metadata to construct that plan. It does
not probe the registry for publication visibility, but it is not a standalone
artifact validator when the workspace or metadata is unavailable. The narrower
`inspect-events` and `inspect-receipt` views do not establish this correlated
result.

Corrupt JSON or JSONL is a command error, not an `unknown` status. Evidence
loading stops before the durable envelope is rendered: the command exits `1`,
keeps stdout empty, and reports the parse failure on stderr. Preserve the
original file for diagnosis instead of expecting a rerun posture.

## Reading events

```bash
shipper inspect-events
```

Or raw:

```bash
jq -c '.' .shipper/events.jsonl
```

Each line is one JSON event with:

- `timestamp` — original RFC3339 UTC wall-clock observation time
- `event_type.type` — variant name (`package_started`, `package_published`, `preflight_complete`, etc.)
- `package` — "all" or "<name>@<version>"
- Event-specific payload under `event_type.*`

Events appear in append order, which is also replay order. Delayed workers and
clock rollback can make a later line's timestamp earlier than a preceding
line's timestamp, including within one package. Keep line order when tracing
attempts, outcomes, and retries; sorting by `timestamp` changes the history.
`shipper inspect-events --follow` prints newly appended events in the same
order. Use `--format json` to retain the recorded timestamp precision. See the
[ordering contract](../INVARIANTS.md#event-order-and-wall-clock-time) for the
distinct live and rebuilt state timestamp semantics.

### Count events by type

```bash
jq -r '.event_type.type' .shipper/events.jsonl | sort | uniq -c | sort -rn
```

### Extract just the publish outcomes

```bash
jq -c 'select(.event_type.type == "package_published")' .shipper/events.jsonl
```

### See every attempt (including retries)

```bash
jq -c 'select(.event_type.type == "package_attempted")' .shipper/events.jsonl | head -20
```

## Reading state

```bash
jq '.' .shipper/state.json
```

Key field: `packages[].state.state` (yes, nested) — values include `"pending"`, `"published"`, `"failed"`, `"ambiguous"`. **Not** `.packages[].status` — that field doesn't exist (common misread).

```bash
# Packages that are published
jq '.packages[] | select(.state.state == "published") | .name' .shipper/state.json

# Packages still pending
jq '.packages[] | select(.state.state == "pending") | .name' .shipper/state.json

# Per-attempt history reconstructed from state.json events projection
jq '.attempt_history[] | "\(.package)@\(.version)#\(.attempt)/\(.max_attempts): \(.error_class // "ok")"' .shipper/state.json
```

## Reading receipts

```bash
shipper inspect-receipt
```

Or JSON for CI consumption:

```bash
shipper inspect-receipt --format json | jq '.'
```

The receipt is the audit artifact. Keep it. It includes `plan_id`, per-package outcomes, captured evidence (stdout/stderr tails + exit codes), git context, and an environment fingerprint.

## Reading auxiliary evidence

Some workflows produce additional files next to the core event/state/receipt
set:

- `auth-evidence.json` records observed Trusted Publishing and fallback-token
  posture without storing token values.
- `reconciliation.json`, when present, records registry-truth evidence for an
  ambiguous Cargo outcome. `events.jsonl` still carries the authoritative
  `publish_reconciling` and `publish_reconciled` events.
- `remediation-plan.json` records the dry-run containment and fix-forward plan
  from `shipper remediate --dry-run`; it is a plan, not evidence that yanks or
  fix-forward publishes already ran.
- `plan.txt` and `preflight_workspace_verify.txt` are workflow-captured output
  files used for release evidence and triage.

## Verifying consistency

Use the supported correlated status for a consistency decision:

```bash
shipper status --durable --format json
```

Read `.outcome.status`, `.outcome.execution_result`,
`.outcome.safe_to_resume` and `.outcome.next_action` together. `terminal`
describes a completed invocation; it does not by itself say every package
published successfully. A partial or failed terminal run still needs the
reported next action. Command exit zero means a report was produced, not
permission to publish or resume. Malformed evidence is a command error.

The raw `package_published` filter above is a **partial view**, not an
independent consistency checker. A trusted `package_skipped` event with reason
`resume: state already published` can legitimately support a Published state
without a `package_published` event in that segment. Repeated execution
segments and packages outside a scoped invocation also need the engine's
correlation rules. Consequently, counting or diffing those two raw lists can
report a disagreement for valid recovery evidence, or miss a real discrepancy.

For an `evidence_disagreement`, `identity_mismatch`, `ambiguous` or `unknown`
report, preserve the original evidence and investigate the reported reason.
Do not delete, sort, rewrite or manufacture events to make a raw projection
match. Inspect the original receipt and reconciliation record alongside the
journal; use the same selected plan for a later supported recovery decision.

## See also

- [INVARIANTS.md](../INVARIANTS.md) — the truth/projection/summary contract
- [Tutorial: Recover from an interrupted release](../tutorials/recover-from-interruption.md)

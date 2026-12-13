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
resume command. If Shipper cannot parse the run evidence, such as a complete
invalid line in `events.jsonl`, it exits with code `1`, keeps stdout empty
and reports the failure on stderr. Preserve the original file for diagnosis.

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

If you want to sanity-check that events and state agree:

```bash
# package_published events
jq -r 'select(.event_type.type == "package_published") | .package' .shipper/events.jsonl | sort > /tmp/events_published.txt

# packages with state.state == "published"
jq -r '.packages[] | select(.state.state == "published") | "\(.name)@\(.version)"' .shipper/state.json | sort > /tmp/state_published.txt

diff /tmp/events_published.txt /tmp/state_published.txt
```

They should match exactly. If they do not, events are authoritative and the
disagreement must be investigated rather than papered over by resume.

## See also

- [INVARIANTS.md](../INVARIANTS.md) — the truth/projection/summary contract
- [Tutorial: Recover from an interrupted release](../tutorials/recover-from-interruption.md)

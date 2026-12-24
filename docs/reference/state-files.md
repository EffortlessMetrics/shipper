# State files reference — `.shipper/`

One-page cheat sheet. For the full contract see [INVARIANTS.md](../INVARIANTS.md); for triage recipes see [inspect-a-stalled-run.md](../how-to/inspect-a-stalled-run.md).

## Before the first run

Keep release evidence out of Git. At the workspace root, add `/.shipper/` to
`.gitignore` and commit the rule before preflight. If you use a custom
directory inside the checkout, ignore that directory instead. In CI the
rule must travel with the checkout. For the default path, check it with
`git check-ignore -v .shipper/plan.txt` and confirm that
`git status --porcelain` is empty. Review and commit the intended configuration
in `.shipper.toml` without credentials.

Preflight writes an event before it checks Git cleanliness. Even an
untracked event file can make that check fail. Keep the checks enabled.
Preserve ignored evidence outside the checkout before replacing a runner
or cleaning a workspace.

## Check a restored directory

Restore `events.jsonl`, `state.json`, `receipt.json` and
`reconciliation.json` as regular files whenever they were present in the
original run. Keep each file with the others from that run. A link in place
of a file can point at a different copy, disappear, or be replaced by the next
write. Preserve the original directory and compare it with your backup before
continuing. Never delete an unreadable entry to make a run look new.

`status --durable`, ordinary preflight, rehearsal and live execution reject
a link or directory at any of those four paths. The state directory itself
may use a working directory link. If a directory link no longer resolves,
restore access to the original target before retrying. A batch checks the paths
for every selected registry before starting the first target. Each target
checks again under its own lock. If that first check found publication state
and a later target loses it, the batch stops. Earlier targets may already
have published. Restore the original directory and inspect each target before
continuing. Keep directory links stable throughout a run.

Both preflight modes need a writable state directory. Use
`preflight --preflight-only` for a separate assessment when the directory
is available but a retained file is unreadable. It writes its own audit
without reading the publication files. A new audit cannot resolve an
earlier upload.

## Authority order

**`events.jsonl` > `state.json` > `receipt.json`**

When they disagree, events win. `state.json` and `receipt.json` are projections/summaries derived from events. An end-of-run consistency check emits `StateEventDriftDetected` if drift is found.

That authority order applies to execution state. Other `.shipper/` artifacts
answer narrower questions: auth posture, reconciliation evidence, remediation
planning, or captured plan/preflight output.

Ordinary publish/resume requires event-file sync before projecting progress and
temporary JSON file sync before atomic replacement. A returned sync error can
leave appended event bytes or an uncommitted `.tmp` file; it does not prove that
an upload was absent. Preserve that evidence for diagnosis. After an attempted
append fails, the same in-memory `EventLog` owner refuses further writes and
retains its pending batch even after `clear()`; this hold does not survive a new
owner or invocation and does not cancel an already-running peer. Parent-directory
sync remains best effort, and neither host/power-loss durability nor the separate
encrypted helper path is covered by this replacement claim. See the precise
[persistence boundary](../INVARIANTS.md#persistence-boundary-and-failure-model).

## Encryption scope

Ordinary execution writes plaintext evidence. When `--encrypt` or
configuration enables encryption, `publish`, `resume`, `preflight`,
`rehearse`, `yank`, and `remediate` refuse before changing execution
evidence. `status --durable` can inspect encrypted state and receipts using
the SDK loaders; this does not establish encrypted journal or resume support.
An older run's encryption setting alone does not identify its artifact format.
If a read fails with encryption enabled, check file access, confirm that the
original passphrase is available through `SHIPPER_ENCRYPT_KEY` and compare
the files with a known copy. The error alone cannot distinguish damaged data
from a different passphrase. Keep passphrases out of commands and reports.

## Per-file summary

| File | Authority | Purpose | When written | Format |
|---|---|---|---|---|
| `events.jsonl` | **Truth** (append-only) | Every state transition with timestamp | Per event | JSONL (one event per line) |
| `state.json` | Projection | Serialized `ExecutionState` for fast resume | Per package state change | JSON |
| `receipt.json` | Summary | End-of-run audit artifact with evidence | Once, at run completion | JSON |
| `receipt.prior.<sha256>.json` | History | Exact bytes of a superseded receipt for audit | Before starting unfinished work or changing plans | JSON |
| `lock` or `lock_<workspace hash>` | Owner metadata | Identify the current writer | On claim, removed only by the matching owner | JSON with an ownership identifier and optional Linux process identity. Legacy text cannot prove liveness. |
| `lock.guard` | Directory OS lock | Serialize writers to the shared evidence directory, including different workspaces | Created on first use, retained after release | The handle holds the lock. The file can exist with no active publisher. |
| `lock_<workspace hash>.guard` | Compatibility OS lock | Exclude older writers using an existing workspace key | Created for the selected workspace; existing guards are acquired together | Persistent sidecars are never removed, replaced or truncated. |

Writers acquire `lock.guard` before claiming shared execution evidence.
The workspace key only selects advisory JSON; it cannot create a
second owner of the shared evidence. Relative, absolute and alias paths that
reach the same guard inode share ownership. No absolute workspace path is
persisted as a binding, so checkpoint transfer can use another checkout path.
Use separate state directories for unrelated release evidence: serialization
does not make another plan's retained evidence valid for the current plan.

When predecessor liveness matters, recovery and durable observation inspect
canonical owner records across all workspace keys in the directory. A single
retained predecessor remains evidence after a checkpoint moves to another
checkout; a missing current-key record does
not erase it. Multiple retained records refuse as ambiguous. Guard files,
temporary files and alternate registry directories named `lock` or
`lock_<16 hex>` are not owner records. Directory aliases follow the same rule.
A directory occupying the selected metadata target still refuses acquisition;
metadata inspection and read errors also refuse. Existing legacy guards remain
reserved even when their corresponding name is a child directory.
Only after retained-state admission does
the new owner write its selected-key record and retire the unchanged predecessor
at the old key. A transfer failure stops before external effects; preserve any
remaining records for inspection. Existing unknown-liveness and retry-history
requirements still apply.

Before upgrading a shared state directory, stop all older writers. Acquisition
also reserves the selected workspace guard and every existing workspace guard,
so an already held legacy guard refuses even `--force`. Those guards stay held
until release. An older binary can still create a previously unused workspace
key after discovery; concurrent mixed-version writing is unsupported. Leave all
guard files in place. A timeout alone cannot authorize replacing an old lock.
See [recovery and liveness](../release/0.5.0-migration.md#recovery-and-liveness).

Additional evidence artifacts may appear when the related command or workflow
runs:

| File | Authority | Purpose | When written | Format |
|---|---|---|---|---|
| `auth-evidence.json` | Auth evidence | Observed Trusted Publishing/fallback context without token values | Release workflow auth setup | JSON |
| `rehearsal.json` | Latest staging result | A basic rehearsal can use v1 or v2. [Install proof](../how-to/rehearse-against-an-alt-registry.md#check-the-result) requires v2 and a matching journal. | At rehearsal completion | `shipper.rehearsal.v2` |
| `reconciliation.json` | Ambiguity evidence | Registry-truth evidence for ambiguous publish outcomes | When ambiguous cargo output is reconciled | JSON |
| `remediation-plan.json` | Remediation plan | Dry-run containment and fix-forward plan derived from a receipt | `shipper remediate --dry-run` | JSON |
| `plan.txt` | Captured output | Plan JSON captured for workflow artifacts | Release workflow plan stage | Text containing JSON |
| `preflight_workspace_verify.txt` | Captured output | ANSI-stripped Cargo workspace dry-run output | Preflight workspace verification | Text |

## Doctor state-path diagnostics

`shipper doctor` checks the resolved state path before calling it usable. A
regular file, another non-directory type, or a non-directory parent produces a
blocking finding. An absent path is prospective: doctor leaves it absent and
reports an unknown check with a reason. A metadata inspection error also remains unknown;
it is not converted into a missing path or a passed check.

For an existing directory, doctor exclusively creates a uniquely named
`.shipper-doctor-probe-*` file, writes a small disposable payload, and removes
that exact file. A name collision is never opened, overwritten, or removed.
Existing state, events, receipts, locks, and configuration files are not modified.
The probe does change directory metadata. A returned probe failure is blocking;
if removal fails, the finding names the probe that may remain for inspection.
Permission mode bits alone are not proof of effective access for the current user.

Text and `shipper.doctor.v1` JSON use the same finding status when counting this
check. JSON adds a typed `state_dir.observation`, including the failed operation
and I/O error kind when available. Known `exists` values remain booleans; the
field is omitted when inspection cannot establish existence. `writable: true`
requires a successful create/write/remove probe. A returned create or write
failure reports `writable: false`; untested access or unsuccessful probe removal
omits the field. Unknown findings have `status: unknown`, an explanatory reason,
and warning severity; they count as unknown checks rather than passed checks or
warnings. Definite blockers retain `status: blocked`.

This is a current access observation, not a promise of future access, evidence
consistency, invocation ownership, or host/power-loss durability. A passing
doctor check does not authorize publication.

## Compatibility note

0.5 artifacts are rebuildable for every field promised by the event vocabulary.
Shipper 0.5 can read 0.4 events, state and receipts. Resuming a plaintext
run also requires [ownership and sufficient evidence](../failure-modes.md#lock-file-safety)
for each prior upload. Preserve the original directory before upgrading.
Use [durable status](../release/0.5.0-migration.md#encryption-migration) for
encrypted state and receipt inspection. Encrypted execution is unsupported.

Fields introduced after 0.4 are unknown when the old artifact cannot provide
evidence unless their schema defines an explicit compatibility default. See
the [migration guide](../release/0.5.0-migration.md#reading-04-evidence-and-upgrading-an-active-run)
for the limits of plaintext recovery and encrypted inspection. Check
`shipper status --durable` in the matching checkout before resuming.

**Reading a 0.4.0 receipt in Rust.** Use
`shipper::state::execution_state::load_receipt` with the state directory.
Deserializing directly into `Receipt` defaults a missing `execution_result`
to `success`, even if work remains. For `shipper.receipt.v2` from 0.4.0,
the loader recovers `partial_failure` in memory when the field is absent
and any package is neither published nor skipped. It preserves an explicit
result and leaves the file unchanged. Check the result against the journal.

**Rebuilding 0.4.0 attempts.** The old `package_attempted` event omitted
`max_attempts`. Without a recorded retry limit, replay uses the attempt
number as a fallback. For example, a rebuilt first attempt can show `1`
even when the saved state recorded a limit of `12`. Keep the original
state for historical limits and Cargo completion times. A rebuilt value
alone cannot authorize a retry. See the
[replay rules](../INVARIANTS.md#event-order-and-wall-clock-time).

Use Shipper 0.5 to resume a run once `package_upload_unconfirmed`
or `package_not_launched` appears in its journal. The 0.4 reader predates both
event types.

`PackageState::CleanupIncomplete` (`cleanup_incomplete`) and
`EventType::PackageCleanupIncomplete` (`package_cleanup_incomplete`) add a local
process-safety hold to the 0.5 vocabulary. Exhaustive Rust consumers and JSON
consumers must handle these variants. Existing states and events keep their
wire shape, and the new CLI count/outcome fields are omitted when absent.
An older binary may reject the new state, but older publish paths can ignore
an event-only hold or supplied-state mismatch. Downgrade recovery of held runs
is therefore unsupported; there is no universal old-consumer fail-closed claim.

## Which file for which question?

| Question | File |
|---|---|
| What happened, in order? | `events.jsonl` |
| What's the current state (fast lookup)? | `state.json` |
| Did the whole release succeed, and what's the audit trail? | `receipt.json` |
| What would `shipper resume` skip? | `state.json` (packages with `state.state == "published"`) |
| What's the truth when they disagree? | `events.jsonl` |
| Which auth path was observed? | `auth-evidence.json` |
| How did Shipper resolve ambiguity? | `events.jsonl`; `reconciliation.json` if present |
| What would remediation do? | `remediation-plan.json` |
| Is a retained run terminal, live, interrupted, or unsafe to classify? | `shipper status --durable` over the correlated local evidence set; no single file proves this |

## Key field paths

### `events.jsonl` (one JSON object per line)

Line order is the authoritative append/replay order, including when timestamps
decrease. Events retain the original wall-clock observation time; delayed
workers and clock rollback can make timestamp order differ from the package's
causal sequence. `shipper inspect-events` and `--follow` preserve append order
within each log. See the [ordering contract](../INVARIANTS.md#event-order-and-wall-clock-time).

See the [sample event log](../failure-modes.md#event-log-shippereventsjsonl)
for an upload followed by confirmed visibility. Use
`shipper inspect-events --format json` to read one event per line.
The package label for a run-wide event such as `execution_started` is `all`.

Common event types:
- `plan_created` — beginning
- `preflight_started`, `preflight_workspace_verify`, `preflight_complete`
- `package_started`, `package_attempted`, `package_uploaded`, `package_published`, `package_failed`, `package_skipped`
- `package_upload_unconfirmed` — Cargo ran, and upload acceptance is still
  unknown. The event records the attempt's failure class and message.
- `package_not_launched` — the supervisor proved Cargo did not start for this
  attempt. The attempt still counts toward the retry limit.
- `package_cleanup_incomplete` — local process cleanup was not confirmed; blocks new publication regardless of registry truth
- `retry_backoff_started` — added in [#91](https://github.com/EffortlessMetrics/shipper/issues/91); carries attempt N/M, delay, reason, next-attempt time
- `publish_reconciling`, `publish_reconciled` — added in [#99](https://github.com/EffortlessMetrics/shipper/issues/99); registry-truth resolution of ambiguous outcomes
- `state_event_drift_detected` — added in [#93](https://github.com/EffortlessMetrics/shipper/issues/93); end-of-run consistency check
- `execution_started`, `execution_finished`, `execution_stopped`

`execution_stopped` is a nonterminal, no-receipt marker written while the
publish lock is still held. Its current reason,
`not_published_retry_budget_exhausted`, records that registry truth proved the
selected package absent after Cargo's ambiguous exit and the retry budget was
exhausted. The marker authorizes nothing by itself: status and resume also
require matching plan, registry, state, ordered events, and reconciliation
evidence. An unfinished run without this exact coherent marker keeps missing,
legacy, cross-host, and otherwise inconclusive lock evidence fail-closed.
For a coherent controlled stop, an absent lock or an affirmatively `NotLive`
holder permits recovery. A matching `Live` holder still blocks recovery, and
an `Unknown` observation (including corrupt, legacy, or cross-host lock
evidence) remains fail-closed. The public raw-event API therefore includes the
`ExecutionStopped` event variant and its `ControlledStopReason`; exhaustive
consumers must handle that compatibility surface.

The stop marker must remain the last authoritative event. Ordinary
preflight takes the writer guard and puts its diagnostics in a separate
`preflight-only-<session>.events.jsonl` file when publication evidence
exists, including a rehearsal cleanup hold recorded only in the journal.
This applies to the CLI and the default library entry points.
Explicit `preflight --preflight-only` always uses a separate audit.
Rehearsal refuses to replace the lock record of a stopped or unfinished
execution. It also refuses if state, reconciliation or a receipt remains
without execution history. Use a separate state directory for rehearsal
and inspect the retained run before continuing. Never trim events
to turn a refusal into a resumable stop.

`package_cleanup_incomplete` carries a `message` and a package key. It is an
absorbing local hold for this state directory, independent of plan membership,
registry reconciliation, attempt ceiling, or lock-holder liveness. It can also
originate from rehearsal, which has no normal publish projection. Publish,
resume, direct parallel dispatch, rehearsal and clean share the same retained
hold check; durable status and watch expose false resume safety and investigation
guidance. No automatic hold-clear operation is defined.

A complete typed hold event still blocks cleanup when a different event line
is malformed. This positive hold scan cannot authorize publication or rewrite
history; corrupt evidence without a recognized hold still blocks publish and
resume. If the hold record itself is unreadable or unrecognizable, explicit
clean retains its ordinary corrupt-artifact recovery behavior.

For a multi-registry `clean`, Shipper acquires ownership and checks the base
state directory and every selected registry directory before deleting state,
events, receipts or reconciliation reports anywhere in that selection.
This includes a registry named `cache`. Clean preserves sparse-index data,
unrelated files and guard files. It reserves each directory without replacing
the prior publisher record. A successful forced cleanup retires the original
record only if its bytes still match after the deletion pass.
A recognized cleanup hold or an unavailable ownership key in any selected
directory refuses the whole deletion pass, including with `--force` or
`--keep-receipt`. All acquired owners remain held through the deletion pass.
This does not make deletion transactional: a filesystem error during the later
deletion pass can still leave a partial clean.

Events remain authoritative, but a held projection without its matching event
is evidence of a failed persistence boundary, not authorization to retry.
`rebuild_state_file_from_events` requires an offline directory or exclusive
caller ownership of the publication key for its whole call. It has no workspace
or ownership input and does not synchronize against concurrent publishers or
arbitrary embedding writes. With that precondition, it refuses to overwrite an
already-retained held projection from an older event prefix; it neither
fabricates the missing event nor clears the hold. Within a replay, a hold event
always survives later
ordinary retry, success or reconciliation events. The persistence limits and
platform scope are described in [failure modes](../failure-modes.md#retained-process-cleanup-hold).

### `state.json`

Use the [worked state example](../failure-modes.md#state-file-format-statejson)
to compare the package and attempt records with the event log.

| JSON path | What to check |
|---|---|
| `.state_version` | The current format is `shipper.state.v1`. |
| `.registry` | Match the Cargo registry, API base and effective index to the original run. |
| `.packages["my-core@0.3.0"].state.state` | Read the nested state for this exact version. An acknowledged upload can still be awaiting visibility. |
| `.packages["my-core@0.3.0"].attempts` | Count attempts across invocations, including before a resume. |
| `.attempt_history[]` | Match the package name, version and attempt number to trace a particular Cargo attempt. |

For a nonempty rebuild, top-level `created_at` and `updated_at` use the first
and last appended event timestamps respectively, not the minimum and maximum.
An empty rebuild with a fallback plan ID uses rebuild time for both. Package
`last_updated_at` uses the last appended event that updates that projection.
Ordinary live transitions sample projection update time separately; cleanup-hold
persistence fallback can retain the observed attempt end instead. These
wall-clock fields need not increase, and rebuilt `updated_at` can precede
`created_at`.

`plan_id` binds the registry API base and ordered package names/versions.
Publish and resume also compare the retained Cargo registry name, API base
and effective index before reusing state. Even `--force-resume` cannot
redirect a retry. Restore the original registry settings and preserve the
evidence if this check fails. Neither check establishes source bytes,
workspace path or execution identity for a restored checkout.

Affirmative lock-holder liveness currently depends on Linux `/proc` process
identity. Unsupported platforms, legacy locks, missing/corrupt locks, and
cross-host evidence remain `Unknown`; PID or lock age alone is not equivalent
proof.

`attempt_history` is the per-attempt projection replayed from `events.jsonl` and is used by diagnostics and recovery workflows after interruption.
It is not guaranteed to be timestamp-sorted. `started_at` retains the original
start observation. `ended_at` follows the live or replay completion path without
clamping a backward clock: a retry decision preserves an earlier failure end,
but replaying `StillUnknown` can replace it with the reconciliation event time.
The live executor retains the earlier failure end on that path, so live and
rebuilt values are not universally identical. An unfinished attempt without an
end observation retains its start time in `ended_at`.

Per-attempt recovery fields are under `.attempt_history[]`, keyed by:

- `package`, `version`
- `attempt`, `max_attempts`
- `started_at`, `ended_at`
- `error_class`, `next_attempt_at`, `redacted_message`

### Receipt history

When the previous run ended in partial failure, a new publish or resume
preserves the previous `receipt.json` as `receipt.prior.<sha256>.json`.
The lowercase digest covers the original bytes. Shipper also preserves a
success receipt this way when an admitted plan changes, even if all
packages in the new plan are complete. Replaying the same fully completed
plan leaves its success receipt in place until a new receipt is ready.

Use these files for audit only. A controlled stop has no active receipt.
History never authorizes another upload. Keep it with the protected state
directory when collecting evidence. `shipper clean` leaves history in place,
including when it removes the active receipt.

This transition requires a local filesystem with hard links in the state
directory. An occupied history path or a failed link stops the invocation
before an upload. If both names remain after an interruption, preserve them
and inspect the journal before recovery. Never promote a historical receipt
to `receipt.json` to manufacture completion.

### `receipt.json`

A successful run can have **zero new uploads**. In this separate
single-package example, Shipper found the version on the registry and
skipped `cargo publish`. Check `execution_result` for the aggregate outcome
and `packages[].state.state` for what happened to each listed package.

```json
{
  "receipt_version": "shipper.receipt.v2",
  "plan_id": "4a369a8964520bbe6885be8d008ac022c49ee9227fed54af091e536c0fa2e8b8",
  "registry": {"name": "crates-io", "api_base": "https://crates.io"},
  "started_at": "2025-06-01T13:00:00Z",
  "finished_at": "2025-06-01T13:00:02Z",
  "packages": [
    {
      "name": "my-core",
      "version": "0.3.0",
      "attempts": 0,
      "state": {"state": "skipped", "reason": "already published"},
      "started_at": "2025-06-01T13:00:01Z",
      "finished_at": "2025-06-01T13:00:02Z",
      "duration_ms": 1000,
      "evidence": {"attempts": [], "readiness_checks": []}
    }
  ],
  "event_log_path": ".shipper/events.jsonl",
  "git_context": null,
  "environment": {
    "shipper_version": "0.5.0",
    "cargo_version": null,
    "rust_version": null,
    "os": "linux",
    "arch": "x86_64"
  },
  "auth_evidence": {
    "schema_version": "shipper.auth_evidence.v1",
    "registry": "crates-io",
    "auth_mode": "cargo_token",
    "token_detected": true,
    "oidc_request_url_present": false,
    "oidc_request_token_present": false
  },
  "execution_result": "success"
}
```

Use `shipper inspect-receipt --format json` to read a finalized receipt.
A scoped resume can omit packages from the list even though they contribute
to the aggregate outcome. A detected authentication method cannot establish
permission to publish.

`git_context` describes the selected workspace's repository at the start of
the publish or resume invocation. Its commit, branch, tag, and dirty flag do
not come from the caller's working directory when `--manifest-path` selects
another workspace. Unavailable target Git evidence stays absent or unknown;
Shipper does not substitute the caller's repository.
Both evidence collection and the cleanliness gate ignore inherited Git
repository-location, object-store, reference-view, and index overrides such as
`GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, and `GIT_INDEX_FILE`. Git
configuration, authentication settings, and `SHIPPER_GIT_BIN` remain available.

`execution_result` is the aggregate receipt outcome: `"success"`,
`"partial_failure"`, or the compatibility-retained `"complete_failure"` value.
Current `publish` and `resume` runs finalize receipts with `success` or
`partial_failure`. For a single target, these return `0` and `2` respectively
when reporting succeeds.

**Exit `1` can occur before or after finalization.** A full destination or a
closed pipe can leave a valid receipt and incomplete output. A later
registry can fail after an earlier one finished. Keep the entire state
directory. Match each receipt to its plan and registry, then check the
journal and registry before deciding whether to resume. See
[reporting failures](cli.md#if-the-final-report-cannot-be-written).

## jq one-liners

```bash
# All packages that published successfully
jq -r 'select(.event_type.type == "package_published") | .package' .shipper/events.jsonl | sort -u

# Last durable event (this does not prove that the process is live)
jq -c '.' .shipper/events.jsonl | tail -1

# Package states from state.json
jq -r '.packages[] | "\(.name): \(.state.state)"' .shipper/state.json

# Plan ID for comparison across runs
jq -r '.plan_id' .shipper/state.json

# Reconciliation outcomes
jq -c 'select(.event_type.type == "publish_reconciled") | .event_type' .shipper/events.jsonl

# Drift (should be empty on a healthy run)
jq -c 'select(.event_type.type == "state_event_drift_detected")' .shipper/events.jsonl
```

## See also

- [INVARIANTS.md](../INVARIANTS.md) — truth/projection/summary contract (normative)
- [how-to/inspect-a-stalled-run.md](../how-to/inspect-a-stalled-run.md) — triage recipes
- [how-to/inspect-state-and-receipts.md](../how-to/inspect-state-and-receipts.md) — post-run inspection
- [explanation/why-shipper.md](../explanation/why-shipper.md) — why the three-file split exists

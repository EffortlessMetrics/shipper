# Publish missing workspace crates

Use this when you already decided versions and want CI to publish only missing
workspace package versions.

## What this does

- Skips `name@version` pairs that already exist on the registry.
- Publishes missing versions in dependency order.
- Fails non-zero on real/unsafe outcomes.
- Leaves `.shipper/` evidence for audit and resume.

## Quick local sequence

Start with a clean checkout and commit `/.shipper/` in its root
`.gitignore`. [Check your evidence path](../reference/state-files.md#before-the-first-run).
If the directory already contains a release, preserve it and use the
version-specific inspection steps below. A standalone preflight cannot
clear a prior run or authorize a fresh publish.

Choose the approved binary first. `cargo install shipper --locked` selects the
live public version. Running a candidate from a checkout leaves that installed
binary unchanged. Verify the version and stop on any unexpected result.

```bash
shipper --version
shipper doctor
shipper status
shipper plan
shipper preflight --policy safe --preflight-only
```

Check the plan against the approved versions and destination. Read the
preflight verdict for that plan. In 0.5, a completed assessment can exit
`0` even for `failed` or `not_proven`. Stop on either result and review the
failures or missing evidence with the release owner. A suggested publish
or rehearsal still requires separate approval, even for a `proven` result.
The standalone flag keeps this assessment's events separate from the
publication journal.

## Publish the approved release

`shipper publish` can permanently create registry versions. Only run the
next command with explicit release authorization for this commit, registry
and plan. Documentation and pull request checks stop after preflight.
The [local recovery exercise](run-recover-rehearsal.md#stop-a-real-publisher-after-one-upload-on-linux)
uses a fake publisher. `shipper rehearse` uploads to a real staging registry.

```bash
shipper publish --policy safe
```

If the run is interrupted, preserve `.shipper/` and inspect its evidence
with the release binary.

- **0.4.0** supports `shipper inspect-events` and, when available,
  `shipper inspect-receipt`. Review registry state and the evidence with
  the release owner. The `--durable` flag is unavailable.
- **0.5.0** adds `shipper status --durable`. Run
  `shipper resume --policy safe` only when the evidence agrees and the
  result recommends resume. `StillUnknown` and uncertain liveness do not
  authorize retry.

## Minimal GitHub Actions recipe

Use the [complete workflow](run-in-github-actions.md#minimal-workflow).
It checks the structured preflight verdict, matches the package list and
plan ID, and retains evidence even if a step fails. Keep its approval
environment and its check for previous release evidence.

The example deliberately requires existing crates with new versions.
If a previous attempt already uploaded some versions, preserve its state
directory and [inspect the interruption](../tutorials/recover-from-interruption.md)
before choosing a recovery step. A fresh workflow run cannot decide which
uploads to repeat from an exit code alone.

## Exit behavior contract

This table covers Shipper 0.5 with a single target registry. The `0` and
partial-result `2` rows assume Shipper delivered the report.

| Scenario | Exit |
|---|---:|
| All versions already exist | `0` |
| Mixed existing and missing, publish succeeds | `0` |
| Error before a receipt is finalized | `1` |
| Writing the final report fails after saving a receipt | `1` |
| Finalized partial result, including all packages failed | `2` |
| Ambiguous cargo result reconciled to published | `0` |
| Ambiguous cargo result still unknown | `1` and no retry command |

If writing the report fails, discard incomplete output and keep the full state directory.
Check the saved result and the registry before retrying. With multiple
registries, check each target separately. See
[what to do when reporting fails](../reference/cli.md#if-the-final-report-cannot-be-written).

A command-line usage error can also exit `2`. For a completed run that
finalized a receipt, use the
`outcome.next_action.kind` field in `shipper publish --format json` rather than
inferring recovery from the exit code alone. A completed receipt with retryable
unfinished work points to `resume`; a permanent failure points to
`resolve_blockers`; an uploaded package still awaiting visibility points to
`wait_for_registry`; unresolved ambiguous registry truth points to `reconcile`
and deliberately supplies no retry command. The human renderer reports the
same Result, rerun posture, next action, and retained evidence paths.

Plan-build failures and errors returned by the publish engine before a receipt
is finalized still exit 1. For `publish --format json`, those wrapped failures write a
`shipper.publish.error.v1` envelope to stderr. For a single target, stdout
stays empty. With multiple registries an earlier target can already have
emitted its own result and saved a receipt. A null
safe-rerun value means no completed receipt proves whether a rerun is safe; fix
or investigate the reported category instead of blindly retrying.
If the engine persisted a `StillUnknown` reconciliation outcome before
stopping, the same error schema instead reports category `ambiguous`, an
explicitly unsafe rerun posture, a commandless `reconcile` action, and the
resolved state, event, and reconciliation evidence paths. It does not claim a
receipt or change the exit code from `1`.
Argument-parsing and other usage errors also exit 2, but use Clap's usage
output and create no `.shipper/` execution evidence. That is distinct from a
finalized partial-result exit 2. Configuration and option-validation failures outside the wrapped
plan/engine boundary retain their existing output. Early-error JSON is separate
from `shipper.publish.v1`'s completed-receipt outcome.

## Important boundary

Shipper publishes missing **versions**, not changed sources.

If `foo@1.2.3` already exists, Shipper skips it even if local code changed.
For a new release, resolve any interrupted work first. Commit the new
versions and review a fresh plan in a clean checkout with its own state
directory. Keep the previous run's evidence intact.

## See also

- [How to run a Shipper release in GitHub Actions](run-in-github-actions.md)
- [Tutorial: Recover from an interrupted release](../tutorials/recover-from-interruption.md)
- [CLI reference](../reference/cli.md)
- [Support tiers](../status/SUPPORT_TIERS.md)
- [SHIPPER-SPEC-0007](../specs/SHIPPER-SPEC-0007-idempotent-workspace-publish.md)

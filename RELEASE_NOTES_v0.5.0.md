# Shipper 0.5.0 release notes

Status: **reviewed release body; this source file grants no publication authority**

Shipper 0.5.0 makes Rust workspace publication easier to recover and easier to
operate. Durable events now capture the upload-to-visibility window and
attempt history, publish and resume return consistent typed outcomes, and
registry and credential checks stop unsafe work earlier.

## Why this release matters

- Interrupted publishes can resume from durable uploaded and reconciliation
  checkpoints instead of relying on process memory or repeating an upload.
- Sequential and parallel modes share one package-execution authority and the
  same readiness, timeout, retry, resume-skip, and evidence behavior.
- Human and JSON output use the same next-action and rerun/resume semantics.
  `shipper status --durable` checks retained evidence without probing live
  publication status. Cargo can still access registries for workspace
  metadata and dependency resolution.
- Shipper passes the selected registry to Cargo explicitly. A different
  Cargo default cannot redirect a publish. If a retry reports a registry
  mismatch, preserve the run evidence and restore the original registry
  settings. Even `--force-resume` keeps this check.
- With index checks enabled, Shipper checks both the API and sparse
  index before pending uploads and retries. Either can confirm a version.
  Both must confirm absence before Cargo runs. A record for another
  crate at the same version cannot make Shipper skip your package.
- Strict ownership reports a missing token before Shipper starts its
  registry probes. Credential file parse errors and `AuthInfo` debug output omit the token value.
- Qualification replayed the published 0.4 plaintext terminal journal
  without uploading. In a separate loopback test, 0.5 resumed a fresh
  interrupted plaintext journal from the tagged 0.4 writer. Mixed 0.4/0.5
  journals preserve verifiable 0.4 Cargo completion timestamps without
  inventing missing evidence.
- Durable status uses SDK loaders to read tagged-writer encrypted v1 state
  and receipts and rejects wrong passphrases and tampered artifacts.
  Execution commands refuse requested encryption rather than writing
  plaintext. This does not add encrypted publish or resume.

## Before upgrading

Read the [0.5.0 migration guide](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/docs/release/0.5.0-migration.md) if you:

- construct `RuntimeOptions`, `Receipt`, `RegistryConfig`, `CliOverrides` or
  `RehearsalConfig` with a Rust struct literal;
- construct or match `EventType::PackageAttempted`, or exhaustively match
  public event or state enums;
- parse `events.jsonl`, `state.json`, `receipt.json`, or command JSON;
- depend on exit status `2` or generate resume commands;
- use custom, private, loopback, or multiple registries;
- use `--encrypt` or `[encryption]` in configuration, or read or write
  encrypted state through the SDK.

### Installation posture

This reviewed source file does not prove that 0.5.0 is publicly available. If
you are reading it on the published `v0.5.0` GitHub Release produced after the
release workflow completed, install the CLI with:

```console
cargo install shipper --version 0.5.0 --locked
```

Before that workflow-created Release exists, treat the command as prospective
upgrade guidance and evaluate only a reviewed source candidate in a disposable
environment. Preserve active `.shipper` evidence before changing the binary
used to inspect or resume a run.

The short compatibility summary is:

- old durable artifacts remain readable within the tested contract;
- new Rust fields and variants require source updates in some consumers; do
  not resume journals containing new 0.5 records with a 0.4 binary;
- new encrypted SDK writes use KDF v2; v1 reads remain supported for
  inspection, not as proof of encrypted execution;
- `parallel.per_package_timeout` remains the shared timeout key for one
  migration cycle;
- automation must check the preflight verdict because `failed` and
  `not_proven` assessments can still exit `0`;
- when reporting succeeds, `publish` and `resume` exit `2` for a partial
  result, even when every package failed.
  An unknown flag or a missing subcommand also returns `2` without starting
  publication. Later option validation can fail with exit `1`. A lost report
  can also cause exit `1` after uploads. Preserve the state directory and
  check each registry before retrying.
- Remove `--package`, `--api-base`, `--registries` and `--all-registries` from
  `clean`, `yank`, `plan-yank`, `fix-forward` and `remediate` wrappers.
  `clean` also rejects `--registry`. Archive the inactive state directory
  before cleanup.
- CLI wrappers must propagate the `ExitCode` returned by `shipper_cli::run()`.
  Remove previously ignored `retry.per_error` class settings before running.
- Keep the whole state directory on a local filesystem that supports hard
  links. Shipper keeps prior receipts for audit when work remains and
  refuses scopes that would leave a controlled retry behind.

## Operating boundaries

- Linux can report an exact live local publisher only when boot identity, PID
  namespace, PID, and process-start identity all match. Other platforms and
  incomplete, legacy, cross-host, or contradictory evidence fail closed to an
  unknown posture.
- A lock's age alone cannot establish that a publisher stopped. Shipper must
  acquire the operating system lock. Even `--force` cannot override an active
  lock or a confirmed live legacy owner.
- If cleanup reports `CleanupIncomplete`, preserve the state directory and
  investigate the process tree. Shipper blocks publish, resume, rehearsal
  and cleanup in that directory, even if the version is visible.
- Raw inspect-event JSONL and direct receipt serialization remain governed
  evidence drilldowns, not a new aggregate inspect schema.
- Fixture, replay, and hosted CI evidence do not prove a real-registry publish,
  public availability, every platform, or a successful cold walkthrough.

## Security and maintenance

This release includes the `h2` 0.4.16 remediation for RUSTSEC-2026-0258,
updates `quinn-proto` for its upstream security fix, updates `serde_with` as
defense in depth, strengthens KDF parameters for encrypted SDK writes, and
preserves secret redaction across operator diagnostics. Following the earlier
[lockfile repair](https://github.com/EffortlessMetrics/shipper-swarm/pull/486),
the [dependency update](https://github.com/EffortlessMetrics/shipper-swarm/pull/496)
raises the required versions of `serde_json`, `url`, Tokio and rustix and replaces
yanked pins. The [development audit](https://github.com/EffortlessMetrics/shipper-swarm/actions/runs/48927650348/job/150481951214)
reported three maintenance warnings for `chrono`, `humantime` and `unsafe-libyaml`.

The release workflow checks the approved checkout, installed version and
public registry before requesting a token. It requires a proven preflight
before publishing. Each recovery requires a review of the immediately
preceding checkpoint and the cumulative retry limit. The GitHub Release
uses the four archives reviewed in the binary rehearsal. Shipper verifies
their exact hashes before publication and again before attachment.

## Evidence and next steps

- [Full changelog](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/CHANGELOG.md)
- [Migration guide](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/docs/release/0.5.0-migration.md)
- [Evidence-backed change ledger](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/docs/release/0.5.0-change-ledger.md)
- [Readiness evidence](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/docs/release/0.5.0-readiness.md)
- [Release preparation status](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/docs/release/0.5.0-preparation.md)
- [Stalled-run inspection and recovery](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/docs/how-to/inspect-a-stalled-run.md)

These release-authority, tag-qualified links become live only after the
separate `v0.5.0` tag action succeeds. They are intentionally not evidence
that the tag or public release exists today.

Before [release-authority rehearsal and GO/NO-GO (#476)](https://github.com/EffortlessMetrics/shipper/issues/476),
the [release-authority handoff (#478)](https://github.com/EffortlessMetrics/shipper/issues/478)
records the intended tag date and exact approved source commit and tree. That
handoff does not authorize publication. The actual tag is created only after a
separate GO; crates.io results, downloadable release binaries, the GitHub
Release, signatures, provenance, and public-install proof are recorded only
as the release workflow and public verification complete.

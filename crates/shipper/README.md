# shipper

Installable Shipper facade for Rust workspaces.

Shipper publishes missing workspace crate versions in dependency order,
verifies registry visibility before advancing, and retains the evidence needed
to explain or resume a partial run. It assumes versions, changelogs, and tags
are already chosen.

## Install

The supported install package is the `shipper` facade. This command resolves
the latest version exposed by the public registry when it runs:

```bash
cargo install shipper --locked
```

The retained public-install evidence available when this source snapshot was
prepared covers 0.4.0. Pin that verified baseline for reproducibility:

```bash
cargo install shipper --version 0.4.0 --locked
```

This snapshot was prepared for 0.5.0 before its public result existed. A source
version or README cannot prove registry publication; check the live registry
and release evidence for the version available now.

From a checkout, exercise the same facade with:

```bash
cargo run -p shipper -- --help
```

## Preview a release

Start in the workspace root. Use the installed version's `--help` to check
which options it supports. These commands show the destination, package
versions and dependency order without uploading anything.

```bash
shipper --version
shipper plan
```

When reporting a problem with 0.5, include the output of
`shipper --version --verbose`. It adds the CLI source commit when known,
the build profile and the Rust compiler version.

Check the registry and the publishable and skipped packages against your
release decision. For automation, `shipper plan --format json` prints the
plan to stdout. Save it explicitly if you need it for review.

### Check readiness in 0.5

Start from a clean commit with `/.shipper/` ignored by Git. Keep any existing
release evidence. Run `shipper doctor` to check your setup, then
`shipper preflight --preflight-only` for a standalone assessment. This
keeps the assessment's events separate from the publication journal.

**Read the verdict even on exit code 0.** Stop on `FAILED` or `NOT PROVEN`.
If the result is `PROVEN`, rehearse and get explicit release approval before
following the [publishing guide](https://github.com/EffortlessMetrics/shipper/blob/main/docs/how-to/publish-missing-workspace-crates.md).
Running `shipper publish` can permanently add versions to the registry.

### Inspect an interrupted run

Preserve the state directory and use the release binary. Check
`shipper inspect-events` and, if a receipt exists, `shipper inspect-receipt`.
In 0.5, `shipper status --durable` checks retained evidence without querying
live publication status. Cargo may still fetch dependencies during workspace
discovery. Use `shipper resume` only when the evidence agrees and the
reported next action recommends it. Stop if the result is inconclusive.

## Facade ownership

The `shipper` binary calls `shipper_cli::run_process()` and propagates the
exit code. [`shipper-cli`](https://crates.io/crates/shipper-cli) handles
argument parsing, command dispatch, terminal output and process signals.

[`shipper-core`](https://crates.io/crates/shipper-core) provides the engine
without CLI dependencies.

Most library consumers should use `shipper-core` or the curated `shipper`
re-exports. Direct `shipper-cli` use is for specialized command embedding.

For a library-only dependency, set `default-features = false` on `shipper`.
To verify this setting in a source checkout, fetch dependencies for the
[standalone example](https://github.com/EffortlessMetrics/shipper-swarm/tree/main/fixtures/embedding)
once, then run its offline check.

```sh
cargo fetch --locked --manifest-path fixtures/embedding/Cargo.toml
sh fixtures/embedding/check.sh
```

## Evidence contract

```text
events.jsonl         = authoritative truth
state.json          = resumable projection
receipt.json        = derived summary
reconciliation.json = registry-truth evidence for ambiguous publish outcomes
```

When these disagree, stop and investigate rather than retrying blindly. A
`StillUnknown` report is the evidence to inspect before recovery.

## Scope and support

Shipper publishes, reconciles, and resumes. It does not choose versions,
generate changelogs, tag releases, or create GitHub Releases.

- [Project README](https://github.com/EffortlessMetrics/shipper#readme)
- [Documentation](https://github.com/EffortlessMetrics/shipper/tree/main/docs)
- [Support tiers](https://github.com/EffortlessMetrics/shipper/blob/main/docs/status/SUPPORT_TIERS.md)
- [0.5.0 migration guide](https://github.com/EffortlessMetrics/shipper/blob/v0.5.0/docs/release/0.5.0-migration.md) (resolves only after release authority creates that tag)

## Stability

Pre-1.0. Breaking changes are called out in the
[`CHANGELOG.md`](https://github.com/EffortlessMetrics/shipper/blob/main/CHANGELOG.md).

## License

MIT OR Apache-2.0.

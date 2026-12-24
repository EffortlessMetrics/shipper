# Embed Shipper without the CLI

Run a local preflight against a temporary two-crate workspace. The
[example](src/main.rs) uses the public `shipper` library, supplies its own
reporter and checks the verdict against the saved audit log. It needs no
registry account.

## Run it

Use Rust 1.95, a POSIX shell and `jq`. From the repository root, fetch the
locked dependencies once, then run the offline check.

```sh
cargo fetch --locked --manifest-path fixtures/embedding/Cargo.toml
sh fixtures/embedding/check.sh
```

A successful run ends with **NotProven** in the preflight report and
`"finishability":"not_proven"` in the final event. The check succeeds
when those results agree and each package reports that Cargo dry runs
and owner queries were intentionally skipped. **Do not use this verdict
to authorize a release.** The example never establishes publish authority.

The command requires permission to bind a temporary HTTP server on
`127.0.0.1`. The server accepts exactly four GET requests, one crate lookup
and one version lookup per package. The script gives the example an empty
Cargo home and counts Cargo calls outside the temporary workspace. It
requires three `cargo metadata` calls and rejects other commands, including
`cargo publish --dry-run`. The temporary workspace and its audit log are
removed when the example exits.

## Adapt the example

1. Use the [manifest](Cargo.toml) as a starting point. Set
   `default-features = false` on the `shipper` dependency to keep the
   CLI out of your library. Replace the checkout-relative path with your
   chosen compatible release when consuming a published version.
2. Build a `ReleaseSpec` for your manifest and registry. `build_plan`
   orders the dependency before its consumer, even when the names sort
   the other way. The ID repeats for the same inputs. A new server port
   changes the registry URL and can change the ID between runs. The
   deliberate `missing-package` error shows where to correct the selected
   packages before doing more work.
3. Implement `Reporter` to route progress to your application. Read the
   typed `PreflightReport` for decisions. Check each package's
   `dry_run_status` and `owners_query_status`. A successful owner listing
   alone cannot establish the caller's authority.
4. Use `PreflightRunOptions { fresh_audit: true }` for a separate assessment.
   This example uses a new directory and requires exactly one
   `preflight-only-*.events.jsonl` file. It reads that file with `EventLog`,
   checks the terminal `PreflightComplete` against the report, and decodes
   its JSON back into a `PublishEvent`. Preserve the audit directory if your
   application needs the evidence after exit.

## Dependency and compatibility checks

The fixture has its own Cargo workspace and [lockfile](Cargo.lock). It
compiles without development dependencies from the product workspace.
Inspect the same normal dependencies across all targets with

```sh
cargo tree --offline --locked --manifest-path fixtures/embedding/Cargo.toml --edges normal --target all
```

The check requires `shipper` and `shipper-core` and rejects `shipper-cli`,
`clap` and `indicatif`. If Cargo reports an out-of-date lockfile after a
manifest change, review the dependency changes and regenerate **only the
fixture lock** with `cargo generate-lockfile --manifest-path fixtures/embedding/Cargo.toml`.
Then fetch and check again.

When comparing checkouts or testing a modified copy, give each copy its
own build directory. By default Cargo uses `fixtures/embedding/target`.
Sharing `CARGO_TARGET_DIR` across copies with older file timestamps can
reuse an executable built from a different copy.

This verifies the current checkout. The public API is pre-1.0 and may
change with [migration guidance](../../docs/release/0.5.0-migration.md).
Use the facade's re-exports for planning, configuration, engine, state and
types. The hidden `shipper_core::cli_bridge` and engine internals are
outside the supported embedding API.

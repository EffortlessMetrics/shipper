# Rehearse a release against an alternate registry

**Rehearsal uploads real packages.** Use an isolated staging registry whose
contents you can discard. For a local check without uploads, start with
[`shipper preflight --preflight-only`](../reference/cli.md#preflight).
For an interruption drill with fake Cargo, use the
[recovery rehearsal](run-recover-rehearsal.md).

Rehearsal is useful before a first release or after changing dependencies,
features or workspace membership. It checks that Cargo can publish packages
in plan order and that the staging API can see each version. A passing result
cannot prove that another registry will accept those packages.

## Configure the two targets

Set up a separate non-production registry such as [Kellnr](https://kellnr.io/documentation).
Verify its name, Cargo index, upload destination and account. A different
namespace on a live service still changes that service. Never use crates.io
or a test account on crates.io for this exercise.

Configure Cargo's named registry with the actual index URL provided by the
service. For a sparse staging index, add an entry like this to
`$CARGO_HOME/config.toml` (normally `~/.cargo/config.toml`).

```toml
[registries.rehearsal]
index = "sparse+https://staging.example.com/api/v1/crates/"
```

**Check the index before uploading.** A workspace `.cargo/config.toml` can
be enough for `cargo publish`, but the registry form of `cargo install`
[ignores workspace configuration](https://doc.rust-lang.org/cargo/commands/cargo-install.html#configuration-discovery).
With `--smoke-install`, the upload can succeed and the install can then fail
with `registry index was not found` or use a different index. Make sure both
commands resolve the same staging registry. Check for a conflicting
workspace entry even if you configured Cargo home.

In CI you can set the index for both steps in the environment that runs
Shipper. For the registry named `rehearsal`, use the same URL as above.

```sh
export CARGO_REGISTRIES_REHEARSAL_INDEX='sparse+https://staging.example.com/api/v1/crates/'
```

Use your staging registry's supported credential provider. Keep credentials
out of the repository and logs. Check that the manifests permit publication
to both the intended target and staging. Shipper omits packages restricted
to staging when it builds the live plan. Use an empty instance if these
versions have already been tested.

In `.shipper.toml`, retain your real target under `[registry]`. Declare the
alternate endpoint in the registry catalog and enable the rehearsal check.

```toml
[registry]
name = "crates-io"
api_base = "https://crates.io"
index_base = "https://index.crates.io"

[[registries.registries]]
name = "rehearsal"
api_base = "https://staging.example.com"
index_base = "https://staging.example.com/api/v1/crates"

[rehearsal]
enabled = true
registry = "rehearsal"
```

Check that Cargo and Shipper agree on what `rehearsal` means. Cargo chooses
the upload destination. Shipper rejects the built-in `crates-io` name,
crates.io hosts, repeated live names and overlapping configured API or
index authorities. It cannot verify DNS aliases, resolved addresses or
administrative isolation. Keep the live and staging services separate.

## Run one rehearsal

Review the live release plan first. Use the same checkout, package selection
and live registry identity for the subsequent release. After confirming
isolation, run the following from the workspace root.

```sh
shipper plan
shipper rehearse --registries rehearsal --rehearsal-registry rehearsal
```

The plural flag selects the staging entry from the catalog for this command.
The second names the rehearsal target. The live plan stays intact. Do not
pass the staging catalog selection to a live publish.

If you also want an install check, add `--smoke-install my-cli` to that
**same** rehearsal invocation. Use the package name even if its executable
has a different name. Before uploading, the CLI checks that the package
is in the plan and Cargo reports a binary target. An example or build
script alone does not qualify. A refusal leaves prior evidence untouched.

Cargo still checks installability after the uploads. Required features,
missing files or a compiler error can prevent installation. Shipper reserves
a fresh temporary installation root before uploading. On Unix, ensure
`TMPDIR` is writable and has a valid UTF-8 name.

1. Shipper checks the target, plan and state directory ownership.
2. Before a new start, it moves any current `rehearsal.json` to a unique
   `rehearsal-*.previous.json` file in the same directory. These files are
   history. Only `rehearsal.json` can qualify a run.
3. Cargo publishes each package to the selected staging registry in dependency
   order. Shipper checks visibility immediately after each upload. A delayed
   index or API can leave a successful upload unconfirmed.
4. If requested, Cargo installs the planned version from staging with
   `--locked` into the temporary root. Cargo can return zero when features
   exclude every binary. The CLI checks for at least one declared executable
   in `bin` and fails the rehearsal if none was installed. A failed install
   leaves the package counts unchanged.
5. Shipper appends events to `events.jsonl` and saves the final
   `rehearsal.json`. The command fails if the receipt cannot be saved,
   even if the last event records successful uploads.

## Check the result

Use the same state directory throughout. With the default directory, inspect
the journal and the receipt from the workspace root.

```sh
shipper inspect-events
jq '{schema_version, registry, plan_id, passed, packages_attempted, packages_published, summary}' .shipper/rehearsal.json
```

Check the process exit status and the latest `RehearsalStarted` through
`RehearsalComplete` events in append order. Account for every package. Look
for `RehearsalSmokeCheckSucceeded` if an install was required. The final
receipt should match the plan and registry and report a complete pass.
Archive the full state directory, including the journal, alongside the
source revision and plan. Rehearsal leaves the live `state.json` alone.

The install check looks for a nonempty regular file with an executable
mode on Unix or a native `.exe` name on Windows. A package can ship
several binaries. One matching executable is sufficient. Shipper removes
the temporary installation without launching it. Verify cross-target
builds and runtime behavior separately. The Rust `run_rehearsal` API
accepts a plan without Cargo metadata, so it can check the installed
file but cannot match declared names or reject libraries up front.

`shipper clean` removes the journal. To prevent an earlier pass from qualifying
again, it first moves any current rehearsal receipt to a unique
`rehearsal-*.previous.json` file. The cleanup report lists that file as kept.
This also applies with `--keep-receipt`, which preserves the live receipt and
reconciliation report. Keep a separate complete copy before cleaning.

**After a failure or interruption**, preserve the files and check which
versions exist in staging. A missing receipt can follow real uploads.
Resolve the failure and arrange a fresh isolated target if needed. Avoid
publishing the same versions again into a partially populated registry.

## What live publication checks

Live publishing requires separate approval. With rehearsal configured,
`publish` and `resume` check the supported receipt version, plan ID, staging
registry, successful result and package counts while holding the state
directory reservation. The public parallel API enforces the same check.
Use regular files for the receipt and journal. A missing journal is distinct
from an unreadable file or a dangling link, which block publication.
If the journal contains rehearsal events, the last
run must agree with the receipt, including completion time and package
order. Replacing the receipt alone cannot erase a later interrupted run.

For a multi-registry command, prepare evidence for each live plan in
`<state-dir>/<live-registry-name>/`. The CLI checks every required rehearsal
before the first target runs. The engine checks each target again under
ownership. A registry or its files can still change between checks. If a
later target stops, inspect all target directories before doing anything
else. Earlier uploads remain in place.

A transferred v1 or v2 receipt without rehearsal events can establish the
basic check. For an install check, pass the same `--smoke-install my-cli`
on the live command with rehearsal enabled. Keep the
`shipper.rehearsal.v2` receipt and the latest journal proving success for
that package and version. A v1 success can mean Cargo exited zero without
installing anything. Never relabel a v1 receipt. Preserve any unfinished
publication and inspect staging before approving a fresh rehearsal.

The live command never installs a package. Independently verify the
source revision and registry configuration. The gate refuses the staging
name as a live target. A plan ID covers the API and ordered package versions.
It cannot identify every source byte or distinguish Cargo registry aliases.

**Upgrading a 0.4 rehearsal.** Run `shipper plan --format json` with the
intended live configuration and package selection. Compare `plan_id` with
the one in `rehearsal.json`. Shipper 0.4 could apply a custom live API from
`.shipper.toml` after computing the ID, so the displayed registry and
package list can match even when the IDs differ. If they differ, preserve
the original evidence and review the target with the release owner.
Never edit the receipt or change the target to force a match.

When `enabled = true`, name the registry in the same section. A command
can supply a missing name with `--rehearsal-registry`. An enabled
requirement without a name fails validation. With rehearsal disabled and
no registry selected on the command line, the check is dormant. An explicit
`--skip-rehearsal` bypasses the requirement for that invocation. It creates
no passing evidence and cannot be combined with a required install check.

## Retain the evidence in GitHub Actions

The following steps assume a clean checkout with the two registry
configurations above, a configured Cargo credential provider and the same
reviewed Shipper version on each runner. Use a dedicated, provisioned
staging service. The example uses the default state directory. It runs
only the staging job's rehearsal and artifact upload.

```yaml
- name: Rehearse against the isolated registry
  env:
    CARGO_REGISTRIES_REHEARSAL_TOKEN: ${{ secrets.KELLNR_TOKEN }}
  run: shipper rehearse --registries rehearsal --rehearsal-registry rehearsal
- name: Preserve rehearsal evidence
  if: always()
  uses: actions/upload-artifact@v7
  with:
    name: shipper-rehearsal-${{ github.run_id }}-${{ github.run_attempt }}
    path: .shipper/
    include-hidden-files: true
    if-no-files-found: error
```

In a separately approved job, restore the artifact from the **successful
attempt** into an empty `.shipper/` on the same source revision. Check the
receipt and journal before proceeding. The
[generated GitHub Actions steps](run-in-github-actions.md) require a fresh
directory and will refuse a retained journal. Use a workflow designed for
the reviewed handoff. Keep live registry access out of the staging job.

## Troubleshooting

| Symptom | Action |
|---|---|
| Unknown staging registry | Check both registry catalogs and the exact name passed to `--registries` and `--rehearsal-registry`. |
| Staging overlaps the live target | Verify the normalized API and index authorities and provision a distinct service. |
| Receipt missing or stale | Check the checkout, package selection, live target, artifact and latest journal. Confirm the staging result before acting. |
| Install check failed or missing | Inspect the install events. Check that the target has a binary and the intended version is available through the staging index. |
| A library consumer cannot resolve dependencies | Build a separate consumer against the staged registry. A binary install checks only the selected binary's graph. |

See [retained evidence](inspect-state-and-receipts.md) and the
[release runbook](../release-runbook.md) for later release decisions.

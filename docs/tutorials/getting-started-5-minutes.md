# Tutorial: Getting to release confidence in five minutes

This path gets a maintainer from a fresh install to a decision-grade local
release check. It does not publish. Use it when you want to know what Shipper
will do and which proof gaps remain before the first irreversible command.

## What you'll need

- Rust 1.95 or newer.
- A Rust workspace with publishable crates.
- A clean git working tree, unless you intend to pass `--allow-dirty`.
- A crates.io token if you want ownership and authenticated registry checks.

## 1. Install Shipper

The supported install package is the `shipper` facade. The unversioned command
resolves whatever version the public registry exposes when you run it:

```bash
cargo install shipper --locked
shipper --version
```

The retained public-install evidence for this source line covers 0.4.0. Source
or README text does not prove that a later candidate has been published; check
the live registry and release evidence. From a checkout, exercise the current
source without installing it:

```bash
cargo run -p shipper -- --help
```

## 2. Ask Doctor for local blockers

```bash
cd /path/to/your/workspace
shipper doctor
```

Treat blocked findings as setup work before planning a publish. Common first
fixes are logging in to crates.io, cleaning the git tree, or adding missing
package metadata.

Configuration is optional. To create a documented starting point, run
`shipper config init`. It preserves an existing `.shipper.toml` and refuses to
overwrite it. Use `shipper config init --output shipper-example.toml` with an
unused path to generate a separate template, then review any settings you want
to copy into your existing configuration. Commit intended configuration
without credentials and keep scratch files outside the checkout. Commit
`/.shipper/` in the root `.gitignore` so the preflight log does not make
the worktree dirty. [Check your state directory](../reference/state-files.md#before-the-first-run)
and confirm `git status --porcelain` is empty before continuing.

## 3. Generate the publish plan

```bash
shipper plan
```

Confirm the publishable crates, skipped crates, and dependency-ordered publish
sequence match your intent. The `plan_id` covers the registry API base
and ordered package names and versions. Source edits can leave it unchanged,
so verify the intended Git commit separately.

## 4. Run preflight

Before preflight, you can compare local package versions to the registry:

```bash
shipper status
```

Use this read-only check when you want an early signal that a version already
exists on the target registry.

```bash
shipper preflight --preflight-only
```

This records the assessment in a separate event log. In 0.5, even a
`FAILED` assessment can exit `0`. Read the verdict for the matching plan.

| Result | Meaning | Next action |
|---|---|---|
| `PROVEN` | Every required prerequisite has supporting proof. A public owners query alone cannot establish publishing authority. | Follow the typed `next_action`; complete required non-live rehearsal and release authorization before any publish. |
| `NOT PROVEN` | Nothing definitive failed, but at least one proof cannot be completed locally. | Follow the typed `next_action`. Only the all-new, dry-run-passed first-publish case offers publish-with-confirmation, and it still requires rehearsal plus release authorization. Investigate every other gap and rerun preflight. |
| `FAILED` | A blocker was found before publish. | Fix the finding and rerun `shipper preflight --preflight-only`. |

Skipped verification is not an executed pass. A detected token and a readable
owners list still leave credential scope unproved; inspect the factual check
statuses and named gaps in the [preflight report](../preflight.md).

## 5. Stop before the irreversible step

Do not run `shipper publish` until the versioning, changelog, tag, release
approval, and proof gaps are intentionally settled. If you do proceed, Shipper
writes the release evidence under `.shipper/`, including state, events, and the
final receipt.

After a run, preserve the entire state directory. Check `shipper --version`
before choosing the inspection steps.

- **0.4.0** supports `shipper inspect-events` and, for a finalized receipt,
  `shipper inspect-receipt`. It lacks `status --durable`. Review the saved
  evidence and registry state with the release owner before any retry.
- **0.5.0** adds `shipper status --durable`. Use the approved binary for
  the run and check the recovery decision before considering `shipper resume`.
  Keep 0.4 away from journals containing new 0.5 events.

## Evidence to keep

After this five-minute path, keep the terminal output from:

- `shipper doctor`
- `shipper plan`
- `shipper status`
- `shipper preflight --preflight-only`

When JSON output is required for CI or an internal developer portal, prefer the
command's `--format json` option where available. The first-run decision path
now supports JSON for `doctor`, `plan`, `status`, `preflight`, `publish`, and
`resume`.

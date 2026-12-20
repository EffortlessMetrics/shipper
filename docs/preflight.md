# Preflight Verification

Preflight verification is a safety check that runs before any publishing begins. It assesses whether your workspace is ready to publish and identifies potential issues early, before any crates are uploaded to the registry.

## Running Preflight

```bash
# Run preflight checks
shipper preflight

# Run with strict ownership checks
shipper preflight --strict-ownership

# Run with ownership checks skipped
shipper preflight --skip-ownership-check

# Allow dirty working tree
shipper preflight --allow-dirty

# Skip dry-run verification
shipper preflight --no-verify

# Use per-package verification instead of workspace-level
shipper preflight --verify-mode package

# Get JSON output for CI integration
shipper preflight --format json

# Combine flags
shipper preflight --strict-ownership --format json --quiet
```

## Complete List of Checks

Preflight runs the following checks in order. Each check can pass, warn, or fail depending on the result and your configuration.

### 1. Git Cleanliness

Runs `git status --porcelain` against the workspace root. If the working tree has uncommitted changes, preflight fails immediately.

**Controlled by:** `--allow-dirty` flag or `[flags] allow_dirty` in config.

**Error on failure:**

```
Error: git working tree is not clean; commit/stash changes or use --allow-dirty
```

**Skipped when:** `--allow-dirty` is set, or `[flags] allow_dirty = true` in `.shipper.toml`.

### 2. Token Detection & Authentication

Resolves a registry token using Cargo's standard resolution order:

1. `CARGO_REGISTRY_TOKEN` environment variable (for crates.io)
2. `CARGO_REGISTRIES_<NAME>_TOKEN` environment variable (for alternative registries)
3. `$CARGO_HOME/credentials.toml` (created by `cargo login`)
4. `$CARGO_HOME/credentials` (legacy format)

Also detects authentication type:

| Auth Type | Meaning |
|-----------|---------|
| `Token` | A Cargo registry token was found |
| `Trusted` | GitHub Actions OIDC trusted publishing environment detected; the workflow still must run `rust-lang/crates-io-auth-action@v1` and pass its output as `CARGO_REGISTRY_TOKEN` before ownership checks or live publish can use it |
| `Unknown` | Partial OIDC environment (only one of `ACTIONS_ID_TOKEN_REQUEST_URL` / `ACTIONS_ID_TOKEN_REQUEST_TOKEN` contains a non-blank value) |
| `-` | No authentication found |

Blank or whitespace-only OIDC values are treated as missing and are reported
as `blank` by the doctor evidence without including their contents. If both
non-blank GitHub OIDC request variables are present but Cargo token auth wins,
preflight emits an advisory warning. That state is allowed while long-lived
token fallback is still configured, but release runs should prefer the
short-lived token minted by `rust-lang/crates-io-auth-action@v1`.

When the effective policy requires strict ownership, a missing token stops
preflight before registry client initialization, DNS resolution for registry
checks, or a Cargo dry run. A malformed Cargo credentials file also stops
preflight. The error identifies the file and the line when available, without
printing the source. The event log records a failed preflight.

**Error on failure (strict mode only):**

```
Error: strict ownership requested but no token found (set CARGO_REGISTRY_TOKEN or run cargo login)
```

### 3. Registry Reachability

Initializes an HTTP client for the target registry (default: `https://crates.io`) and verifies it can connect. This is tested implicitly by the version existence checks that follow.

**Error on failure:**

```
Error: registry request failed
```

### 4. Dry-Run Verification

Shipper asks Cargo to package and verify crates without uploading them.
The verification mode controls which crates Cargo checks together.

| Verify Mode | Behavior |
|-------------|----------|
| `workspace` (default) | Runs `cargo publish --workspace --dry-run` once for the entire workspace |
| `package` | Runs `cargo publish -p <name> --dry-run` individually for each package |
| `none` | Skips dry-run entirely |

Workspace mode passes `--workspace` to Cargo even when a Shipper package
filter narrows the plan. Cargo can check sibling crates together before
their new versions reach the registry. In package mode, Cargo checks each
planned crate separately. A dependent crate can then fail to resolve a
sibling version that exists only in the checkout.

For each workspace check, Shipper gives Cargo a new temporary directory
for both build and target files. Otherwise Cargo can verify a dependent
crate against a cached copy of a sibling you edited without changing its
version. Deleting files and reusing the same path can still hit that cache.
Shipper keeps your Cargo home and registry settings. Allow space for a
clean build and choose a temporary location where build scripts can run.
On Unix, set `TMPDIR` before starting Shipper to select that location.

**Controlled by:** `--no-verify` flag, `--verify-mode` flag, `--policy` flag, or `[verify] mode` / `[policy] mode` in config.

**Skipped when:**
- `--no-verify` is set
- `--verify-mode none` is set
- `--policy fast` is set (version and crate lookups still run)

**Error output on failure:**

```
Dry-run Failures:
-----------------
Package: my-crate@0.2.0
exit_code=101; stdout_tail=["..."]; stderr_tail=["error[E0433]: failed to resolve..."]
```

### 5. Version Existence Check

For each package, queries the registry API (`GET /api/v1/crates/<name>/<version>`) to determine if the version is already published. Already-published packages are flagged in the report.

**Error on failure:**

```
Error: unexpected status while checking version existence: 500 Internal Server Error
```

### 6. New Crate Detection

For each package, queries the registry API (`GET /api/v1/crates/<name>`) to check whether the crate exists. Crates that don't exist yet are flagged as `New Crate: Yes` in the report and recorded in the event log.

**Error on failure:**

```
Error: unexpected status while checking crate existence: 500 Internal Server Error
```

### 7. Ownership Verification

For each existing (non-new) crate, queries the registry owners endpoint
(`GET /api/v1/crates/<name>/owners`). A successful response establishes that
owner metadata was readable. This public endpoint does **not** establish the
credential's actor, package scope or publishing authority. An empty or unrelated
owners list cannot prove authority either.

The report records the factual `owners_query_status` separately from
`ownership_verified`. A successful public query can have status `passed` while
publishing authority remains unverified and finishability remains `not_proven`.
Strict mode requires credentials and rejects query errors; it does not turn
public owner metadata into a token-permission check. Query behavior depends on
the ownership mode:

| Mode | Behavior on failure |
|------|---------------------|
| Default (non-strict) | Logs a warning, sets ownership to unverified, continues |
| `--strict-ownership` | Fails preflight immediately with an error |
| `--skip-ownership-check` | Skips the check entirely |

New crates have no existing owners record. Their first-publication authority remains unproved; the missing record is not a successful ownership check.

**Warning (non-strict mode):**

```
owners query failed for my-crate; publish authority remains unverified (non-strict mode)
```

**Error (strict mode, API failure):**

```
Error: forbidden when querying owners; token may be invalid or missing required scope
```

```
Error: crate not found when querying owners: my-crate
```

## CLI Flags Reference

All flags are global (work with any subcommand, including `preflight` and `publish`).

| Flag | Description | Default |
|------|-------------|---------|
| `--allow-dirty` | Allow publishing from a dirty git working tree | `false` |
| `--skip-ownership-check` | Skip the public owners query. Under `safe`, `--strict-ownership` still requires a token. | `false` |
| `--strict-ownership` | Under `safe`, require a registry token and fail on errors from applicable owners queries. | `false` |
| `--no-verify` | Pass `--no-verify` to `cargo publish` (skips dry-run) | `false` |
| `--verify-mode <MODE>` | Dry-run scope: `workspace` (default), `package`, or `none` | `workspace` |
| `--policy <POLICY>` | Publish policy preset (see below) | `safe` |
| `--format <FORMAT>` | Output format: `text` or `json` | `text` |
| `--quiet` / `-q` | Suppress informational output | `false` |
| `--api-base <URL>` | Registry API base URL | `https://crates.io` |
| `--package <NAME>` | Restrict to specific packages (repeatable) | all packages |
| `--state-dir <PATH>` | Directory for state and receipts | `.shipper` |

### Policy Presets

The `--policy` flag provides presets that control multiple checks at once:

| Policy | Dry-run | Ownership Check | Strict Ownership | Readiness |
|--------|---------|-----------------|------------------|-----------|
| `safe` (default) | ✓ (unless `--no-verify`) | ✓ (unless `--skip-ownership-check`) | Respects `--strict-ownership` | ✓ |
| `balanced` | ✓ (unless `--no-verify`) | ✗ | ✗ | ✓ |
| `fast` | ✗ | ✗ | ✗ | ✗ |

## Configuration Options

Preflight behavior can be configured via `.shipper.toml` or CLI flags. CLI flags always take precedence over config file values.

### `[flags]` Section

Controls git-cleanliness and ownership behavior:

```toml
[flags]
# Allow publishing from a dirty git working tree (default: false)
allow_dirty = false

# Skip the public owners query (default: false)
skip_ownership_check = false

# Under safe, require a token and fail on owners query errors (default: false)
strict_ownership = false
```

Merge rule: CLI flags are OR-merged with config values. Setting `allow_dirty = true` in config or passing `--allow-dirty` on the command line both enable the flag.

### `[policy]` Section

Sets the publish policy preset:

```toml
[policy]
# Options: safe (default), balanced, fast
mode = "safe"
```

### `[verify]` Section

Controls dry-run verification:

```toml
[verify]
# Options: workspace (default), package, none
mode = "workspace"
```

### Complete Example

```toml
[policy]
mode = "safe"

[verify]
mode = "workspace"

[flags]
allow_dirty = false
skip_ownership_check = false
strict_ownership = true
```

## Finishability Assessment

Preflight produces one of three finishability states:

### Proven

Every required prerequisite has supporting evidence and no check failed.
The current public owners endpoint alone cannot establish this state: readable
owner metadata still leaves publishing authority unproved. A `proven` assessment
is evidence about selected inputs, not release authorization or a guarantee that
a later registry operation will succeed.

Get explicit approval before publishing or rehearsing with the same manifest,
package, configuration and registry selection. Shipper leaves the command
empty so copying a suggestion cannot silently drop that context.

### NotProven

No failed dry run was recorded, but at least one required proof is
missing. Examples include unverified publishing authority after a successful
public owners query, a first publication, and skipped or unavailable dry-run
evidence. A detected token is not proof of its actor or scopes.

When no packages qualify for this registry, the report names the
`no_publishable_packages` gap. Review `shipper plan` with the same manifest,
package and registry selection. Check the workspace members and their Cargo
`publish` settings. A failed workspace dry run still yields `failed`, even
when the selection is empty.

If every selected package is new, no selected version is already published
and every selected dry run passed, review the gaps with the release owner.
The first-publish suggestion requires explicit approval before any publish or
rehearsal with that selection. The verdict remains `not_proven`. Otherwise,
investigate the named gaps before rerunning preflight. Skipped or missing verification,
contradictory registry observations, and uncertainty about an existing crate
do not justify a first-publication recommendation.

### Failed

A completed check failed, such as a Cargo dry run. Some prerequisite failures,
including missing strict-mode credentials or a strict owners-query error, stop
the command before a complete JSON report exists. Require both successful
command completion and the selected typed verdict policy.

**Action:** Fix the issues identified in the report before publishing.

## Interpreting Preflight Output

### Text Output

Human output shows the selected plan, token detection, factual check results,
finishability and the next action. For example, a completed dry run and a
successful public owners query can still yield `NOT PROVEN` because publishing
authority is unknown. A skipped dry run is not counted as an executed pass.

Read the named gaps and failures rather than searching for the substring
`PROVEN`, which also occurs in `NOT PROVEN`. Preserve the manifest, package,
configuration, registry and state-directory selection when acting on the report.
No preflight command uploads a crate.

### JSON Output

Use `--format json` to get machine-readable output for CI integration:

```bash
shipper preflight --format json
```

The JSON output is a versioned preflight evidence object. It preserves the
legacy `PreflightReport` fields (`plan_id`, `token_detected`, `finishability`,
`timestamp`, `estimated_publish_duration`, and `packages`) and adds fields that
agents and CI can route on:

| Field | Meaning |
|-------|---------|
| `schema_version` | JSON contract version, currently `shipper.preflight.v1` |
| `outcome` | Typed finishability, no-publication posture, and context-preserving next action used by both human and JSON rendering |
| `proofs[]` | Checks Shipper completed and can treat as evidence |
| `gaps[]` | Checks that did not prove a release prerequisite |
| `failed_checks[]` | Executed checks that failed, including non-strict owner lookups. Read `outcome.status` for the overall verdict. |
| `live_release_evidence[]` | Evidence Shipper records during `publish`/`resume`, not local preflight |
| `registry_profile` | Registry pacing profile summary derived during preflight |
| `artifacts[]` | Artifact descriptors for captured preflight evidence |

Per-package `dry_run_status` and `owners_query_status` distinguish `passed`,
`failed`, `skipped`, `not_applicable` and `unknown`. Missing historical fields
mean `unknown`; do not infer execution from a legacy boolean. The retained
`dry_run_passed` compatibility field is true only for an executed pass.
`ownership_verified` does not become true merely because
`owners_query_status` is `passed`.

### Package Status Columns

| Column | Meaning |
|--------|---------|
| `Package` | The full Cargo name and version, including any prerelease and build identifiers |
| `Published` | Whether the registry reports this version as published |
| `New` | Whether the registry has no entry for this crate |
| `Auth` | Authentication method detected (`Token`, `Trusted`, `Unknown`, or `-`) |
| `Owners` | Result of the public owners query. Disabled checks show `skipped`. With checks enabled, new crates show `n/a`. |
| `Authority` | Whether publishing authority was established. A public owners query alone leaves it unverified. |
| `Dry-run` | Factual verification result. Only executed passes count toward the summary. |

## CI Integration

### Recommended CI Pattern

Use the [complete GitHub Actions workflow](how-to/run-in-github-actions.md#minimal-workflow)
as the canonical executable recipe. It retains the exact plan and report,
checks their typed identity and verdict together, preserves evidence on failure,
and guards the separate publish step. Keeping a shorter copy here would omit
those dependencies.

Before a fresh run, commit the ignore rule for the selected evidence directory
and use `--preflight-only` to write an independent audit sidecar. Keep existing
publish/resume evidence for recovery; a diagnostic is not a reason to erase it.
Use the same manifest, packages, configuration and registry selection for the
plan, preflight and any separately authorized operation.

### Using JSON Output in CI

A successful `shipper preflight` command means it produced an assessment. It can
exit zero with `failed` or `not_proven`. A command error, malformed report,
unknown schema or mismatched plan must also stop the gate. Retain the report
before reviewing the named problem.

The serialized values are `proven`, `not_proven` and `failed`, under both
`.finishability` and `.outcome.status`; they must agree. The canonical gate also
checks package identities, actual check statuses and no-publication posture.
Comparing only the enum is insufficient.

By default, the canonical release example requires `proven`. Its separately
reviewed `public_owners_unverified` policy accepts only the narrow named gap for
existing crates with successful owners queries and executed workspace dry runs.
It is selected through the protected release environment, not the report under
review. A new crate, skipped verification, unrelated gap or failure is not
covered. Changing the approved policy requires the release owner's review; do
not blanket-admit every `not_proven` assessment or relabel it `proven`.

Shipper's own release uses its source-bound approval record and
`cargo xtask verify-release-preflight`, as described in the
[release runbook](release-runbook.md#6-prove-the-release-authority). The generic
workflow example does not grant authority to publish Shipper itself.

### Recommended CI Flags

| Scenario | Flags |
|----------|-------|
| Production release | `--strict-ownership` |
| Pre-release validation (no publish) | `shipper preflight --format json` |
| Fast CI (skip verification) | `--policy fast` |
| Trusted publishing (GitHub OIDC) | No Shipper flags needed after the workflow mints a short-lived token and exports it as `CARGO_REGISTRY_TOKEN`; run `shipper doctor` to validate the visible workflow prerequisites |
| Dirty working tree in CI | `--allow-dirty` (e.g., when CI modifies files) |

### Event Log

By default, preflight reserves the same local writer guard as publish
and resume. It leaves the publisher's lock metadata intact. If another
invocation owns the journal, ordinary preflight stops before appending
anything, even with `--force`. With no retained execution it writes to
`.shipper/events.jsonl`. With retained publication evidence it writes
a session sidecar instead, even when a later diagnostic check fails.

Use `shipper preflight --preflight-only` for a standalone assessment. It
writes `preflight-only-<session>.events.jsonl` in the state directory and
does not acquire the publication guard or read retained execution evidence.
An isolated workspace check preserves an existing
`preflight_workspace_verify.txt` and reports its new sidecar in
`dry_run_output`.
An assessment cannot certify that a previous publish is safe to resume.
Check `shipper status --durable` separately.

Preflight can record the following events.

- `PreflightStarted` — preflight began
- `PreflightWorkspaceVerify` — workspace dry-run result (passed/failed with output)
- `PreflightNewCrateDetected` — a crate was identified as new (not yet on the registry)
- `PreflightOwnershipCheck` — factual owners-query status and the separate authority result
- `PreflightComplete` — preflight finished with finishability assessment

These events can be used for auditing and debugging CI failures.

## Example Preflight Scenarios

| Observation | Result and next step |
|---|---|
| Workspace dry run and public owners queries pass for existing crates | `not_proven`: readable owner metadata does not prove credential scope. Review authority independently; only an explicitly approved narrow release policy may accept that remaining gap. |
| Dry run passes but no token is detected in non-strict mode | `not_proven`. Supply the intended credential through the approved mechanism, then reassess; adding a token alone does not establish every permission. |
| Strict mode has no usable token | Command error before registry checks or dry run. Retain the diagnostic; no complete passing report exists. |
| Strict owners query returns an error | Command error. Investigate credentials, registration and the actual response. A failed query alone does not identify every cause. |
| Cargo dry run fails | `failed`. Inspect the retained output, fix packaging or compilation, and rerun the selected checks. An unrelated ownership gap cannot override this failure. |
| A package is new to the registry | First-publication authority is unproved. Review the intended exact registry/name and registration; the existing-crate authority-gap policy does not cover it. |
| Verification is skipped or historical execution evidence is missing | `not_proven`, not an executed pass. Run the required verification before a release gate can accept it. |

For local diagnosis, keep the same manifest/package/registry arguments when
replaying a Cargo dry run. Do not use a successful `cargo search` or an owners
listing as publication authorization.

## Troubleshooting

### Preflight shows "NOT PROVEN" with no token

**Cause:** No registry token was found for ownership verification.

**Solutions:**
1. Set `CARGO_REGISTRY_TOKEN` environment variable
2. Run `cargo login` to create credentials
3. Reassess the named authority gap; skipping the query does not prove permission

### Owners query failed

The owners query was refused or could not complete. In strict mode this stops
the command with an error. In non-strict mode the package has
`owners_query_status: "failed"` and appears under `failed_checks` with
`id: "owners_query"`. A successful dry run can still yield `not_proven`.
A dry-run failure remains `failed` and both failures are listed.

The `owners_query` proof names only successful lookups. Its status is
`completed` for the full selection and `partial` for a nonempty subset.
If none succeeded, the proof is absent. A skipped, unknown or inapplicable
query does not count as a failure. Check the package rows and the named
failures before retrying. Public owner information alone cannot establish
the credential's scopes.

For an existing crate, use
`cargo owner --list --registry <registry> <crate-name>` to inspect the
owner list on the selected registry. Confirm the publishing account and
the token's package and operation scopes separately. If the account
lacks access, contact a crate owner.

### Preflight shows "FAILED" for dry run

In the JSON report, read `dry_run_output` for workspace mode or
`packages[].dry_run_output` for the failing package in package mode.
The workspace summary can name a file containing both Cargo streams.
Use the path after `sidecar=` in this assessment. An earlier assessment
may already own `preflight_workspace_verify.txt`. If the summary says
`sidecar=unavailable`, check the write warning and the captured error
summary. An older file cannot explain the current run.

Reproduce the [same verification mode](#4-dry-run-verification) from the
selected workspace root. For example, for a clean checkout targeting
crates.io in workspace mode, run

```bash
(
  check_dir=$(mktemp -d) || exit 1
  trap 'rm -rf -- "$check_dir"' EXIT
  CARGO_TARGET_DIR="$check_dir" CARGO_BUILD_BUILD_DIR="$check_dir" \
    cargo publish --workspace --dry-run --registry crates-io
)
```

For package mode, use your usual build directories and run
`cargo publish -p "$package" --dry-run --registry crates-io` with `package`
set to the failing crate. Use the same Cargo registry name as the plan.
Check index access, version requirements and the packaged manifest.
If a sibling version is missing,
compare it with the planned versions. A pass in another mode does not clear
the failed assessment. Resolve the cause and run preflight again.

### `git status failed` error

**Cause:** Git is not installed or the workspace is not a git repository.

**Solutions:**
1. Install git and ensure it's in your `PATH`
2. Initialize a git repository: `git init`
3. Use `--allow-dirty` to skip the git check

## Related Documentation

- [Configuration](configuration.md) — Full `.shipper.toml` reference
- [Failure Modes](failure-modes.md) — Common failure scenarios and recovery
- [Readiness](readiness.md) — Post-publish registry visibility verification
- [README](../README.md) — Quick start and installation

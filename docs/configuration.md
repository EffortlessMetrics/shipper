# Configuration File

Use `.shipper.toml` to share release settings across a Cargo workspace.
Start with the defaults and override only the settings you need.

## Schema Versioning

Put top-level keys **before the first TOML table**. For example, placing
`state_dir` after `[retry]` would make it a retry setting that Shipper ignores.

```toml
schema_version = "shipper.config.v1"
state_dir = ".shipper"
```

Both keys are optional. The file loader requires `shipper.config.v1` when a
version is present. Relative evidence paths resolve from the workspace root.
Ignore the evidence directory in Git and preserve it across recovery attempts.

## Creating a Configuration File

Generate a default configuration file by running:

```bash
shipper config init
```

This creates a new `.shipper.toml` file in your current directory with defaults
and inline documentation. An existing destination, including a symlink, causes
a nonzero refusal and is preserved. To keep an existing configuration and
generate a separate template, choose an unused output path:

```bash
shipper config init -o my-config.toml
```

The parent directory must already exist. The global `--force` option controls
release locks; it does not permit configuration overwrite.

## Validating a Configuration File

```bash
shipper config validate
shipper config validate --path my-config.toml
```

Both `config init` and `config validate` use the current directory by default.
Neither needs a Cargo workspace. Use `--quiet` to suppress success messages
while retaining failures on stderr. Validation checks TOML, the schema version
and supported value constraints. Some unrecognized keys are ignored. A valid
file alone cannot establish registry access, credentials or release readiness.

If parsing fails, open the file at the reported line and column. For an
inline table, check each key and value on that line. Shipper leaves the
source line and rejected value out of TOML errors because a single line
can include a private URL or signing secret. Keep the original file private.

## Using a Configuration File

Workspace commands discover `.shipper.toml` next to the workspace's root
`Cargo.toml`. Shipper uses defaults when the entry is absent. It follows a
link to a readable file and stops if the link is broken or the file cannot
be read. Repair the link or select the intended file with `--config`.
Check the target registry and package order without uploading anything.

```bash
shipper plan --config my-config.toml --format json
```

Use `--path` for `config validate` and `--config` for workspace commands.

The effective registry is resolved before Shipper selects publishable packages
or computes the plan ID. Values in `[registry]` apply unless the corresponding
`--registry` or `--api-base` option overrides them. Configuration loaded from the
workspace root also applies when `--manifest-path` points to a member crate.
Repeating the same API for the same registry keeps its configured sparse
index. The built-in `crates-io` target uses `https://index.crates.io` even
when you spell out `--api-base https://crates.io`. A different explicit API
also becomes the index endpoint for a custom target. For separate endpoints,
set both in the configuration and check the resulting `shipper plan --format json`.
Use the original API spelling for recovery. The plan ID still includes that
exact text, even when equivalent host or trailing-slash spellings resolve to
the same sparse index.

For a registry catalog, select entries with `--registries NAME` or
`--all-registries`. Declaring entries alone does not select them. Use
distinct, nonempty names in a comma-separated list. Every custom name must
appear in `[[registries.registries]]`. An explicit `crates-io` name uses the
built-in entry if the catalog omits it. `--all-registries` requires a nonempty
catalog and cannot be combined with a list. For plan, preflight, status,
doctor, publish and resume, omit both `--registry` and `--api-base` when
using a catalog selector. Rehearsal keeps the live plan and uses a catalog
entry as the alternate target. `plan` and
`preflight` accept one effective target per invocation. Run them with
`--registries NAME` for each target before publishing to several registries.
Each publish/resume target uses its own registry-eligible package graph and
plan ID; multiple-target execution continues to keep state under each registry's
subdirectory.

## Configuration Options

### Policy

```toml
[policy]
# Choose safe, balanced or fast. Configure strict ownership separately.
mode = "safe"
```

| Policy | Preflight dry run | Owners query | Readiness polling |
|---|---|---|---|
| `safe` (default) | As configured | When applicable, unless skipped | As configured |
| `balanced` | As configured | Off | As configured |
| `fast` | Off | Off | Off |

Strict ownership is a separate setting under [Flags](#flags). Reserve
`fast` for disposable test registries.

### Verify Mode

```toml
[verify]
mode = "workspace"
```

Preflight can run one workspace dry run (`workspace`, the default), check
each selected crate separately (`package`), or skip dry runs (`none`).
A skipped check leaves readiness unproven. See [preflight](preflight.md)
for the verdict and the effects of `--no-verify`.

### Readiness

```toml
[readiness]
# Enable readiness checks (wait for registry visibility after publish)
enabled = true
# Check the registry API, sparse index or both.
method = "api"
# Initial delay before first poll
initial_delay = "1s"
# Cap on the poll interval before jitter
max_delay = "60s"
# Polling budget, checked after each unsuccessful poll
max_total_wait = "5m"
# Base poll interval
poll_interval = "2s"
# Vary each poll interval by up to 50% either way
jitter_factor = 0.5
# Use index as primary method when Both is selected (config-only, no CLI flag)
prefer_index = false
```

Readiness checks ensure your published packages are visible on the registry before continuing. This is important for workspaces where later packages depend on earlier ones.

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `enabled` | bool | `true` | Enable readiness checks |
| `method` | enum | `api` | Method to use: `api`, `index`, or `both` |
| `initial_delay` | duration | `1s` | Time to wait before first visibility check |
| `max_delay` | duration | `60s` | Cap on the poll interval before jitter |
| `max_total_wait` | duration | `5m` | Polling budget. A [scheduled wait or request](readiness.md#polling-behavior) can finish after this time. |
| `poll_interval` | duration | `2s` | Base interval between polls |
| `jitter_factor` | float | `0.5` | Fractional variation from `0.0` to `1.0`. A capped 60-second interval can last 30 to 90 seconds at the default setting. |
| `prefer_index` | bool | `false` | When using `both`, prefer index over API (config-only) |
| `index_path` | path | `None` | A local sparse-index file for one crate (config-only, optional) |

**Readiness Methods:**

- **api** (default) checks the registry HTTP API.
- **index** checks the sparse index after an upload.
- **both** accepts visibility from either source and requires both to confirm absence in the same poll. Use `prefer_index` to query the index first.

With readiness enabled, `index` and `both` also check the index alongside the API
before pending or retryable uploads, including after backoff. An inconclusive
result stops the attempt. See [readiness checking](readiness.md).

> **Note:** `prefer_index` and `index_path` are config-file-only settings with no corresponding CLI flags.

### Output

```toml
[output]
# Number of output lines to capture for evidence
lines = 50
```

Controls how many lines of stdout/stderr are captured for each publish attempt. This is included in the receipt for debugging.

### Lock

```toml
[lock]
# Minimum age for confirmed abandoned legacy lock recovery
timeout = "1h"
```

Shipper holds the directory-wide `lock.guard` for cooperating publishers
and cleanup commands, including when their workspace roots differ. It also
holds the selected and existing `lock_<workspace-hash>.guard` sidecars for
legacy compatibility. Every guard is persistent; do not delete one to force
acquisition. The JSON lock record remains readable holder metadata, and its
age does not establish ownership.

After acquiring the guard, Shipper can recover an abandoned same-host record
from the current ownership protocol. Legacy records additionally need positive
same-host, same-process-scope evidence that the holder is absent and an age
strictly greater than `timeout`; a future timestamp never proves abandonment.
Corrupt, foreign, and otherwise unknown records are preserved by default.

`--force` may override unknown metadata only after winning the guard. It assumes
any noncooperating legacy or foreign publisher is quiescent. It cannot steal an
active OS guard or a positively observed live legacy holder, and does not
bypass retained-state admission or authorize another upload. `shipper clean`
holds the same guard throughout deletion and leaves the guard sidecar in place.
These guarantees require cooperating current processes reaching the same
directory guard on a filesystem with supported OS locking. Stop all older
writers before upgrading a shared directory: an unaware older binary could
create a new workspace key after discovery, so concurrent mixed-version
writing is unsupported. These guards do not establish distributed or
network-filesystem exclusion.

### Retry

**Set `policy = "custom"` to apply individual settings from the file.**
The other policies use preset values even when the file specifies a
different attempt limit, strategy, delay or jitter. Explicit CLI values
take precedence over both presets and custom values.

| Policy | Strategy | Total attempts | Base delay | Max delay | Jitter |
|---|---|---:|---:|---:|---:|
| `default` | exponential | 6 | 2s | 2m | 0.5 |
| `aggressive` | exponential | 10 | 500ms | 30s | 0.3 |
| `conservative` | linear | 3 | 5s | 60s | 0.1 |

This example limits each crate to four attempts **including the first**,
counted across publish and resume. Before jitter, the three possible
retry delays are 2, 4 and 8 seconds.

```toml
[retry]
policy = "custom"
strategy = "exponential"
max_attempts = 4
base_delay = "2s"
max_delay = "30s"
jitter = 0.5
```

Supported strategies are `immediate`, `exponential`, `linear` and `constant`.
The total attempt limit and base delay must be positive. The maximum delay
must be at least the base delay.
A remaining attempt never authorizes a blind retry after an ambiguous upload.

Use a finite number from `0.0` through `1.0` for `retry.jitter`,
`readiness.jitter_factor` and `--retry-jitter`. Both endpoints are valid.
Shipper rejects `nan` and infinity. Fix invalid file values even if you plan
to override them with a preset or a CLI flag. Run `shipper config validate`
to check the file before running a plan.

Shipper applies jitter **after** limiting the calculated delay to
`max_delay`. For example, a factor of `0.5` turns a two-second delay into
a wait of one to three seconds. A factor of `0.0` disables this variation.
A rate limit or `Retry-After` response can still extend the wait.

`retry.per_error` class policies are unsupported. Earlier versions accepted
them without changing execution; remove every `retryable`, `ambiguous`, or
`permanent` class entry and use the global `[retry]` settings instead. `config
validate`, validated configuration loading, and public engine execution entry
points refuse configured classes before execution effects, even when CLI retry
flags or force flags are supplied. An omitted value or empty `[retry.per_error]`
table is allowed; an empty class subtable still configures that class and is
refused. Unknown keys within `per_error` fail decoding. Diagnostic-only loaders
can still inspect known class records, but those records cannot be executed.
See [failure modes](failure-modes.md#global-retry-configuration) for migration and
the unchanged retry safety rules.

### Flags

```toml
[flags]
allow_dirty = false
skip_ownership_check = false
strict_ownership = false
```

- `allow_dirty` permits a working tree with uncommitted changes.
- `skip_ownership_check` skips the owners query. It does not cancel the
  strict token requirement under `safe`.
- Under `safe`, `strict_ownership` requires a token at preflight and before
  publish execution. Preflight fails on an owners query error. Publish
  checks tokens for the selected registries without repeating the query.
  The `balanced` and `fast` policies disable strict ownership.

A successful owners query proves only that Shipper could read the owners list.
Verify authority to publish each package separately.

### Parallel

```toml
[parallel]
# Enable parallel publishing (default: false for sequential)
enabled = false
# Maximum number of concurrent publish operations (default: 4)
max_concurrent = 4
# Timeout per package publish operation (default: 30 minutes)
per_package_timeout = "30m"
```

Controls parallel publishing behavior. When enabled, packages at the same dependency level can be published concurrently.

- **enabled**: Enable parallel publishing (default: `false`, sequential publishing)
- **max_concurrent**: Maximum number of concurrent publish operations (default: `4`)
- **per_package_timeout**: Timeout for each individual package publish (default: `30m`)

The per-package Cargo timeout applies in both sequential and parallel mode;
the setting remains in `[parallel]` for configuration compatibility. Shipper
drains stdout and stderr while Cargo runs, so verbose output does not block
the child on a full pipe. The configured line tails are sanitized before
being retained in events and receipts.

After direct-child exit, timeout, or controlled interruption, Linux, macOS,
and Windows allow up to one additional second to confirm owned-process cleanup
and drain both output streams. Windows uses one Job Object per invocation.
Shipper retains a cleanup hold when it cannot confirm cleanup. A timed-out
publish requires registry reconciliation before Shipper can consider another
upload. See [#412](https://github.com/EffortlessMetrics/shipper-swarm/issues/412)
for platform qualification.

### Registry

```toml
[registry]
name = "crates-io"
api_base = "https://crates.io"
index_base = "https://index.crates.io"
# Custom registries must declare their sparse index explicitly.
# allow_private = false
# Loopback HTTP is disabled by default. Enable it only for a named local test
# registry through the explicit [rehearsal] posture below.
```

The default registry is crates.io. Use [Cargo credentials](preflight.md#2-token-detection--authentication)
for the selected registry. The CLI does not read a token from `.shipper.toml`.
Registry API and index URLs must use HTTPS. URLs with userinfo, queries, or
fragments are rejected. Literal private-network destinations require the
explicit `allow_private = true` opt-in; metadata and link-local destinations
remain rejected. Plain HTTP is reserved for a configured local test registry
whose `[rehearsal]` section identifies that registry and sets
`allow_loopback = true`; `rehearsal.enabled = true` also grants that named
registry the explicit rehearsal posture.
For command-line-only local fixtures, `--allow-loopback` provides the same
explicit loopback posture for the selected registry; it never enables private
network destinations or the live-publish rehearsal gate.

The validated registry boundary captures credential authority separately from
display URLs. Authenticated requests are sent only to the validated authority;
authority-changing redirects are rejected or revalidated without forwarding
authorization. DNS-resolved IPv4/IPv6 destinations are classified as well as
their textual hostnames. A private registry remains supported, but only when
its operator explicitly opts into the private-network policy.

### Rehearsal

Configure the live target and an isolated alternate registry separately.
The catalog entry must also match Cargo's registry configuration. Never use
a live registry as a rehearsal destination.

```toml
[registry]
name = "crates-io"
api_base = "https://crates.io"

[[registries.registries]]
name = "staging"
api_base = "https://staging.example.org"
index_base = "https://staging.example.org/index"

[rehearsal]
enabled = true
registry = "staging"
```

With these settings, publish normally requires a passing rehearsal receipt
for the same plan ID and rehearsal registry. Run the
[rehearsal procedure](how-to/rehearse-against-an-alt-registry.md) separately.
It performs real uploads to the alternate registry. The example hosts are
placeholders. Setting `allow_loopback = true` alone only allows a named local
test endpoint.

### Webhook

```toml
[webhook]
url = ""
webhook_type = "Generic"
timeout_secs = 10
```

Set a nonblank URL to enable delivery. To disable it, remove the entire
`[webhook]` section or set `url = ""`. Check for a `--webhook-url` override.
The timeout is an integer in seconds, defaulting to 30. Replace the old
`timeout = "30s"` spelling with `timeout_secs = 30`. Payload types are
case-sensitive and support `Generic`, `Slack` and `Discord`.

**Upgrading an older template.** Shipper 0.5 honors `enabled = false` in
`[webhook]` by clearing the configured URL in memory. Older readers could
ignore that switch and deliver to the saved URL. Use an empty URL to keep
delivery off across versions. To turn it on, remove the switch and set the
URL. If you keep `enabled`, use a Boolean without quotes. Even `true`
requires a nonblank URL for delivery.

An explicit `--webhook-url` takes precedence over the file's opt-out.
It keeps the configured payload type, timeout and signing secret.
`--webhook-secret` overrides the signing secret separately.

A nonblank `secret` signs the payload. Keep signing secrets and private
webhook URLs out of source control and logs. Treat notifications as best
effort. See [webhook delivery](reference/webhook-delivery.md) for the bounded
queue, one-second shutdown budget per target and delivery reports. Check
the registry and publication evidence before acting on a missing notification.

### Encryption and storage

For supported inspection of retained encrypted state and receipts, see
[the 0.5 migration guide](release/0.5.0-migration.md). Enabling encryption
blocks commands that would write execution evidence. Keep the original
evidence and follow your protection requirements. The CLI uses local files.
The library's storage settings do not move a CLI run to cloud storage.

## CLI Override

An explicit option such as `--state-dir` overrides its file value. Positive
flags such as `--allow-dirty` enable a setting if either the file or CLI enables
it. Omitting the flag leaves the file value in effect. Policy can still skip
a check as shown in the [policy table](#policy).

## Example Configuration

This workspace uses the safe defaults, checks visibility through both
sources, and captures the last 80 lines of each Cargo output stream.

```toml
schema_version = "shipper.config.v1"

[readiness]
method = "both"

[output]
lines = 80
```

## Migration from CLI Flags

To move `--max-attempts 3` into the file while keeping the default timing,
use the following settings. See [Retry](#retry) to customize the timing.

```toml
[retry]
policy = "custom"
max_attempts = 3
```

## Backward Compatibility

Without a configuration file, Shipper uses CLI values and built-in defaults.
Before upgrading an existing file, review the [migration guide](release/0.5.0-migration.md)
and run `shipper config validate` from the workspace root.

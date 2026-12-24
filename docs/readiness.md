# Readiness Checking

After Cargo accepts an upload, a registry can take time to show the new
version. Shipper checks visibility before it continues with dependent
packages. If a release stops here, **keep the state directory**. A timeout
does not mean that another upload is safe.

## What Readiness Checking Does

Shipper can check for a version before starting an upload, wait for it after
Cargo succeeds, and check it again during recovery. A poll reads registry
information without spending a Cargo attempt from the
[retry budget](failure-modes.md#global-retry-configuration).

## Readiness Methods

| Method | After upload or during reconciliation | Before starting pending or retryable work |
|--------|--------------------------------------|--------------------------------------------|
| `api` (default) | Query the registry API. | Stop before the first upload if the API gives no HTTP response. Other errors follow the policy below. |
| `index` | Read the version entry in the sparse index. | Check the index first and keep the API safeguard. |
| `both` | Check the API and the sparse index, in the configured order. | Check both sources in that order. |

### Interpreting registry evidence

When checking two sources, a positive result from **either** source is enough.
For example, if the API returns a 404 while the index already lists the version,
Shipper skips that upload. A positive result can end the poll immediately.
To establish absence, **both** sources must confirm absence in the same poll.

With readiness enabled and `index` or `both` selected, Shipper also makes this
two-source check before retrying after backoff or on an explicit retry after
repairing a permanent failure. If index-only reconciliation reports an
ambiguous upload absent, Shipper checks both sources before starting a new
attempt. A permanent failure never schedules an automatic retry. The
API-only mode retains its previous behavior for an explicit retry of a
permanent failure, which can start Cargo directly.

The indexed precheck makes one immediate
poll without waiting for the post-upload polling budget. If neither source
confirms the version and one is unavailable or malformed, Shipper stops before
starting another Cargo attempt. Check the registry and the freshness of any
configured mirror. Inspect the retained run with `shipper status --durable`.
An ordinary refusal can release the lock without completing a receipt. In
that case durable status may report unknown liveness. Inspect the events
and confirm that no publisher is active before proceeding. A returned
precheck error does not by itself prove that a retry is safe.

Keep the same registry, state directory and readiness settings on resume.
For example, if you selected `--readiness-method both` on the command line,
repeat that option. A bare resume can fall back to the API-only default.
The same rules apply to sequential and parallel execution.

Ambiguous uploads and retained successful Cargo uploads have their own
[reconciliation rules](INVARIANTS.md#unknown-observations-cannot-authorize-another-upload).
Disabling readiness or using a policy that disables polling preserves the
single API precheck for pending and retryable work.

For this API-only check, a pending package with an available first attempt
stays pending if the request gets no HTTP response. Restore registry access
and inspect the journal before resuming. No attempt is spent. A 404 permits
the upload and a 200 skips it. Other HTTP statuses still produce a warning
and leave the retry policy in effect. Retained retryable failures also keep
that policy on transport errors. A zero attempt limit still produces a
partial receipt for pending work.

## Configuring Readiness Checking

### Configuration File

These are the defaults in `.shipper.toml`. To query both sources with the
index first, change `method` to `"both"` and `prefer_index` to `true`.
Validate your edits with `shipper config validate` in the workspace root.

```toml
[readiness]
enabled = true
method = "api"
initial_delay = "1s"
max_delay = "60s"
max_total_wait = "5m"
poll_interval = "2s"
jitter_factor = 0.5
prefer_index = false
```

### CLI Flags

Use these options on an approved `publish` or `resume` invocation. Both
commands can upload packages. To check the installed options without
starting a release, run `shipper publish --help` or `shipper resume --help`.

| Option | Effect |
|---|---|
| `--readiness-method both` | Select the sources for this run. Also accepts `api` or `index`. |
| `--readiness-timeout 10m` | Set the polling budget for each visibility check. |
| `--readiness-poll 5s` | Set the base interval after the first poll. |
| `--no-readiness` | Disable repeated polling. Shipper still checks the API. |

The legacy `--verify-timeout` and `--verify-poll` flags do not set these
intervals. `--retry-jitter` changes retry delays for Cargo. To change the
variation between visibility polls, set `readiness.jitter_factor` in the file.

### Configuration Options

| Setting | Meaning |
|---|---|
| `enabled` | Allow repeated polling when the selected policy permits it. |
| `method` | Choose `api`, `index` or `both` as described [above](#readiness-methods). |
| `initial_delay` | Wait this long before the first poll. Zero starts immediately. |
| `poll_interval` | Start the interval between polls at this positive duration. |
| `max_delay` | Cap the exponential interval **before** applying jitter. |
| `max_total_wait` | Check this budget after each unsuccessful poll, including time spent waiting and making requests. |
| `jitter_factor` | Vary subsequent intervals by this fraction. Use a finite value from `0.0` to `1.0` inclusive. |
| `prefer_index` | In `both` mode, query the index first. This changes only the query order. |
| `index_path` | Optionally read a single local sparse-index file for the crate. The default is the registry index. |

## How Readiness Checking Works

### Polling Behavior

The wait before poll 1 is exactly `initial_delay`. For poll 2, Shipper
starts with `poll_interval`. It doubles that interval for each later poll
(up to 16 doublings), caps it at `max_delay`, then applies jitter. A random
draw affects only that wait. It never becomes the base for the next one.

These are **waits before individual polls**, excluding request time. Both
columns use the default timing settings. The middle column turns off jitter
with `jitter_factor = 0.0`.

| Poll | No jitter | Default jitter of 0.5 |
|---|---|---|
| 1 | 1 s | 1 s |
| 2 | 2 s | 1 to 3 s |
| 3 | 4 s | 2 to 6 s |
| 4 | 8 s | 4 to 12 s |
| 5 | 16 s | 8 to 24 s |
| 6 | 32 s | 16 to 48 s |
| 7 | 60 s | 30 to 90 s |
| 8 | 60 s | 30 to 90 s |

The polling budget starts before the initial delay. Shipper checks the
budget after a poll that has not found the version. A scheduled wait or
request can run past `max_total_wait`. A positive result still succeeds.
Allow time for that last request when setting a CI job timeout.

### Reading the journal

Use `shipper inspect-events` for a human-readable timeline. For a specific
package, the following Bash example uses `jq` to show the recorded events
in order. Replace the package name and version with yours.

```bash
set -o pipefail
shipper inspect-events --format json |
  jq -c 'select(.package == "my-core@0.3.0") | {timestamp, event_type}'
```

Check the command status before relying on the output. Match the journal to
the intended plan and registry. See the [worked journal](failure-modes.md#event-log-shippereventsjsonl)
and the [archive inspection guide](how-to/inspect-state-and-receipts.md#inspect-a-downloaded-archive).

| Event | How to interpret it |
|---|---|
| `package_uploaded` | Cargo reported success. Preserve this checkpoint while checking visibility. |
| `readiness_started` | A visibility check began. Count polls within this check. |
| `readiness_poll_scheduled` | `delay_ms` is the wait scheduled before poll `attempt`. This event alone cannot prove the poll ran. |
| `readiness_poll` | `visible` records a conclusive result. Failed probes can leave gaps in poll numbers. |
| `readiness_complete` | Visibility was confirmed. Check for `package_published` to see the durable transition. |
| `readiness_timeout` | The final observation was negative. `max_wait_ms` is the configured budget. |
| `readiness_error` | The check was inconclusive or aborted. `duration_ms` records elapsed time. |

A poll number is separate from the Cargo attempt number. When a poll has a
scheduled wait, the corresponding readiness evidence records the same wait
in `delay_before`. See the [evidence contract](INVARIANTS.md#readiness-evidence-matches-readiness-events).

## Troubleshooting Readiness Issues

- **Cargo succeeded but the version is missing.** Preserve the original
  evidence, inspect the [package state](reference/state-files.md), and check
  the exact registry, crate and version. An uploaded package needs visibility
  verification. A timed-out request or stale mirror cannot rule out an upload.
- **A check failed or the journal ends mid-poll.** Confirm that the prior
  process has stopped. Inspect the original registry and any selected mirror.
  An earlier negative result cannot settle a later unknown observation.
  Follow [recovery guidance](tutorials/recover-from-interruption.md) before
  running a command that can publish.
- **The index is stale or unreadable.** Check mirror freshness, access and
  record names. HTTP, cached and local sparse-index records must name the
  requested crate and a valid Cargo `vers`. A local `index_path` selects one
  file. A record for one workspace member cannot prove that another member
  is present or absent, even if they share a version. Keep your reviewed
  registry selection and lockfile intact.

## Performance Considerations

For a future release, use the journal to choose an interval and budget that
fit the registry's propagation time. A larger `poll_interval` reduces request
frequency and can delay detection. With `both`, a poll may make two probes.
Jitter spreads requests from concurrent clients over time. Avoid changing
sources during recovery to work around an inconclusive result.

## Disabling Readiness Checks

`--no-readiness`, `enabled = false` and the `fast` policy disable repeated
polling. The visibility check then uses one immediate API observation,
regardless of the selected method. A new version may still be propagating
when that observation runs. The pre-upload checks described
[above](#interpreting-registry-evidence) still apply.

## Related Documentation

- [Configuration](configuration.md#readiness)
- [Failure modes and retry policy](failure-modes.md)
- [Preflight checks](preflight.md)
- [State files and receipts](reference/state-files.md)

# Webhook delivery

Use a webhook for notifications. Check the registry, the publication receipt
and the journal before deciding whether to resume publishing. A missing
notification gives no evidence that an upload failed.

## Enable notifications

In a private [configuration file](../configuration.md#webhook), set a nonblank
URL for an endpoint you trust. Remove any `enabled = false` left by an older
template when enabling delivery. To disable it across versions, set `url = ""`
and remove any `--webhook-url` override. Avoid putting private URLs and
signing secrets in shell history, process arguments or source control.

```toml
[webhook]
url = "https://hooks.example.org/shipper"
webhook_type = "Generic"
timeout_secs = 10
```

Replace the example URL before use. The default request timeout is 30 seconds.
`Generic`, `Slack` and `Discord` select the payload format. A nonblank
`secret` enables an HMAC-SHA256 signature in `X-Hub-Signature-256`.
The endpoint sees package and release details and can receive error text.

## Delivery limits

Each admitted publish or resume run for one registry owns a queue of **32
waiting events** and up to **two workers**. Both schedulers use it. The
queue refuses the incoming event when full or when no worker is available.
The engine never retries a Cargo operation because of a webhook.

Normal completion and controlled errors close the queue while the invocation
still owns its state directory. Workers have **one second in total** to drain
pending requests. This is the budget for waiting on notifications. It excludes
publishing, filesystem work, reporter callbacks and other registries in the
command. A configured HTTP timeout can be longer. The CLI can exit with a
request still in flight. In an embedding process the request can finish
after the caller returns. Up to 16 dispatch workers can hold a slot across
the process, including any still sending after the drain deadline. Workers
release their slots before final bookkeeping. An abrupt stop may lose pending
notifications and the summary itself. There is no durable retry queue.

## Inspect a run

When enabled, Shipper tries to save one `webhook-*.delivery.json` file per run
in that registry's state directory. The suffix is unique. Select by plan and
timestamp, since filenames have no time ordering. For example, from a
single-registry workspace using the default state directory, run

```bash
jq '{plan_id, started_at, observed_at, deadline_expired, total, recent_attempts}' \
  .shipper/webhook-*.delivery.json
```

The `shipper.webhook-delivery.v1` summary contains totals and the same counts
under `by_event` for each event kind.

| Field | Meaning |
|---|---|
| `offered` | Events the run tried to enqueue. |
| `accepted` | Events admitted to the queue. Subtract from offered to see immediate drops. |
| `attempted` | Events picked up for a logical send, including any HTTP redirects. Subtract from accepted to see queued events left unsent at shutdown. |
| `acknowledged` | HTTP success observed within the budget. The receiver may still have work to do. |
| `failed` | A known send error, such as a refused connection or a non-success HTTP status. Check the endpoint before replaying any side effect. |
| `dropped` | Events with no send attempt, including both overflow and queued work abandoned at shutdown. |
| `unknown` | A request timed out, had an ambiguous transport failure or was still in flight at the deadline. It may have taken effect. |

The last four counts sum to `offered`. A timeout can yield `unknown` even
when the shutdown deadline did not expire. `recent_attempts` retains up to
64 attempts in dispatch order with a run-local offer number, kind, outcome
and package/version where applicable. The totals cover the whole run.
Late acknowledgments never rewrite this snapshot. `origin_sha256` hashes the
serialized URL origin when available. Endpoints on the same origin can share
this value. URLs, signing material, raw transport errors and response bodies
are excluded.

Ordinary text mode warns about incomplete delivery or a failed summary write.
Quiet mode suppresses these warnings. If the diagnostic stream closes,
publication can still succeed. Check the delivery file for notification
outcomes.
JSON mode keeps stdout and stderr reserved for the command result.
If there is no report, check configuration, the selected registry's state
directory and the receiver. A report is optional and never authorizes
publication or changes its outcome.

## Receiving and embedding

Generic payloads expose `legacy.plan_id` and `legacy.event`. Combine them
with the target context, `package` and `version` where present to correlate a
request. Resuming or repeating a run can produce similar events. An event can
be lost or duplicated and concurrent requests can arrive out of order, even
with `publish_completed` arriving before a package event. Make receiver
actions idempotent. The local offer number is not a stable event identifier.
Slack and Discord render messages for people.

Full engine runs own completion. The lower-level `run_publish_parallel`
entry point drains its own start and package notifications and returns
package receipts. Standalone `WebhookClient::send_event` and
`maybe_send_event` calls share the worker limit and return without a drain
or report. For direct transport calls, `shipper_webhook::send_webhook` and
`send_webhook_async` return the request result to the caller.

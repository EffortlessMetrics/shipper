# shipper-webhook

Send Generic, Slack or Discord notifications from Rust. The crate handles HTTP
transport, payload rendering and optional HMAC-SHA256 signing. It re-exports
`WebhookConfig` and `WebhookType` from `shipper-types`.

```rust,no_run
use shipper_webhook::{WebhookConfig, publish_success_payload, send_webhook};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = WebhookConfig {
        url: std::env::var("MY_WEBHOOK_URL")?,
        ..Default::default()
    };
    let message = publish_success_payload("my-cli", "1.0.0", "staging");
    send_webhook(&config, &message)?;
    Ok(())
}
```

Use `send_webhook_async` in async code. Each function waits for one request
and reports HTTP success or a sanitized error. `delivery_is_uncertain` flags
errors such as timeouts where the receiver may have acted already.
Keep private URLs, signing secrets and sensitive message content out of logs.

Shipper's publishing engine owns [queueing, shutdown and delivery
reports](https://github.com/EffortlessMetrics/shipper-swarm/blob/main/docs/reference/webhook-delivery.md).
A failed notification never authorizes another package upload.

Run `cargo test -p shipper-webhook --all-features --locked` from the workspace.

Licensed under MIT OR Apache-2.0.

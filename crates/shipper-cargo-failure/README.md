# shipper-cargo-failure

Classify a failed `cargo publish` process from its captured output. Use the
result to explain a failure or choose the next check. A nonzero Cargo exit
can occur after an upload, so the result alone cannot authorize a retry.

## Classify both output streams

Pass stderr first, then stdout. A rate limit is a retry hint. An unfamiliar
message needs registry reconciliation.

```rust
use shipper_cargo_failure::{classify_publish_failure, CargoFailureClass};

let limited = classify_publish_failure("", "HTTP 429 Too Many Requests");
assert_eq!(limited.class, CargoFailureClass::Retryable);

let unknown = classify_publish_failure("unexpected tool output", "");
assert_eq!(unknown.class, CargoFailureClass::Ambiguous);
```

`CargoFailureOutcome` includes a short, static summary. The classifier
checks retryable patterns before permanent ones. It does not contact a
registry, sleep or run Cargo. For the engine's handling of failed or
uncertain uploads, see [failure modes](https://github.com/EffortlessMetrics/shipper/blob/main/docs/failure-modes.md).

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-cargo-failure` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

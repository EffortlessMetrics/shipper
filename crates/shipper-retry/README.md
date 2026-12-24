# shipper-retry

Calculate backoff delays or run a retry loop for an operation that is
safe to repeat. Shipper's engine makes the separate decision about
whether another upload is allowed.

## Check a delay sequence

Attempts are numbered from one. Disable jitter for predictable values
in tests. This example uses the default exponential policy with a
five-second cap.

```rust
use shipper_retry::{calculate_delay, RetryPolicy};
use std::time::Duration;

let mut policy = RetryPolicy::Default.to_config();
policy.jitter = 0.0;
policy.max_delay = Duration::from_secs(5);

assert_eq!(calculate_delay(&policy, 1), Duration::from_secs(2));
assert_eq!(calculate_delay(&policy, 2), Duration::from_secs(4));
assert_eq!(calculate_delay(&policy, 3), Duration::from_secs(5));
```

`calculate_delay` applies jitter after capping the base delay. With
jitter enabled, the final duration can exceed that cap.

`RetryStrategyType`, `RetryStrategyConfig` and `PerErrorConfig` come from
`shipper_types::retry` and remain available through this crate. The
standalone library can select a strategy by error class. Shipper
execution accepts only a [global retry policy](https://github.com/EffortlessMetrics/shipper/blob/main/docs/failure-modes.md#global-retry-configuration)
and counts attempts across publish and resume.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-retry` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

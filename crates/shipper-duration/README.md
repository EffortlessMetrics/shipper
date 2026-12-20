# shipper-duration

Parse human time spans for a CLI and share the same duration codec across
Shipper configuration and retained evidence.

## Parse a time span

```rust
use shipper_duration::{DurationError, parse_duration};
use std::time::Duration;

let delay = parse_duration("1m 250ms").expect("duration with units");
assert_eq!(delay, Duration::from_millis(60_250));
assert_eq!(parse_duration("later"), Err(DurationError::NumberExpected(0)));
```

When deriving Serde types, use `shipper_duration::deserialize_duration`
with `deserialize_with` and `shipper_duration::serialize_duration` with
`serialize_with`. The decoder accepts a string with units or an unsigned
integer **in milliseconds**. The encoder writes whole milliseconds,
so sub-millisecond precision is lost. Use values representable as a
`u64` count of milliseconds when round-tripping.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-duration` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

# shipper-output-sanitizer

Prepare captured Cargo output for a bounded diagnostic excerpt. Strip
terminal escape sequences before selecting the lines to keep.

## Keep a readable tail

```rust
use shipper_output_sanitizer::{strip_ansi, tail_lines};

let log = "building\r\n\x1b[32mready\x1b[0m\r\nCARGO_REGISTRY_TOKEN=example";
let plain = strip_ansi(log);
assert_eq!(
    tail_lines(&plain, 2),
    "ready\nCARGO_REGISTRY_TOKEN=[REDACTED]"
);
```

`tail_lines` normalizes line endings and calls `redact_sensitive` on the
selected text. Use `redact_sensitive` directly when you need the whole
excerpt. These helpers recognize specific patterns. Keep sensitive
values out of logs at the source, and review output before sharing it.
The line limit does not bound the length of any one line.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-output-sanitizer` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

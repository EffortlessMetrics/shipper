# shipper-output-sanitizer

Prepare a diagnostic excerpt from captured Cargo output. Pass the original
text to the redactor so it can check both raw and colorized field names.

## Keep a readable tail

```rust
use shipper_output_sanitizer::{strip_ansi, tail_lines};

let log = "building\r\n\x1b[32mready\x1b[0m\r\nCARGO_REGISTRY_\x1b[1mTOKEN\x1b[0m=example";
let tail = tail_lines(log, 2);
assert_eq!(
    strip_ansi(&tail),
    "ready\nCARGO_REGISTRY_TOKEN=[REDACTED]"
);
```

`tail_lines` normalizes line endings and calls `redact_sensitive` on the
selected text. Use `redact_sensitive` directly for the whole log. The
redactor recognizes authorization headers, quoted JSON authorization
fields, token assignments and Cargo registry token variables. A line can
be masked in full when terminal escapes make the value boundaries ambiguous.

`strip_ansi` removes common terminal formatting. It does no redaction.
The line limit does not bound the length of any one line, and the redactor
cannot identify every secret or a value split across lines. Keep sensitive
values out of logs at the source and review output before sharing it.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-output-sanitizer` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

# shipper-sparse-index

Derive a Cargo sparse-index path and interpret newline-delimited JSON
that you already have. These helpers perform no network requests.

## Distinguish absence from an inconclusive response

Use `observe_crate_version` when the response must match the requested
crate as well as the version.

```rust
use shipper_sparse_index::{observe_crate_version, sparse_index_path};

assert_eq!(sparse_index_path("Demo"), "de/mo/demo");
let row = r#"{"name":"demo","vers":"1.2.3"}"#;
assert_eq!(observe_crate_version(row, "demo", "1.2.3"), Ok(true));
assert_eq!(observe_crate_version(row, "demo", "1.2.4"), Ok(false));
assert!(observe_crate_version(row, "peer", "1.2.3").is_err());
assert!(observe_crate_version("", "demo", "1.2.3").is_err());
```

A valid matching row can establish presence even if another row is
unreadable. Without a match, malformed or mismatched records prevent
a conclusive negative answer. Keep the error distinct from `Ok(false)`.

`observe_version` assumes the data has already been scoped to one crate.
For HTTP requests and readiness polling, use
[`shipper-registry`](https://docs.rs/shipper-registry).

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-sparse-index` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

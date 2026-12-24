# shipper-config

Load a workspace's `.shipper.toml`, check its values and combine them
with explicit overrides. Use this crate when a Rust driver needs the same
configuration model as the Shipper CLI.

## Apply a per-run override

```rust
use shipper_config::{CliOverrides, ShipperConfig};

let config = ShipperConfig::default();
config.validate().expect("valid defaults");
let options = config.build_runtime_options(CliOverrides {
    max_attempts: Some(3),
    ..Default::default()
});

assert_eq!(options.max_attempts, 3);
assert!(options.webhook.url.is_empty());
```

To read an existing file, use `ShipperConfig::load_from_file`. If the
file is optional, `load_from_workspace` returns `Ok(None)` when the workspace
root has no `.shipper.toml`. Validate programmatically constructed settings
before building runtime options. Diagnostic loaders omit value checks.

In TOML, set `policy = "custom"` under `[retry]` to use individual timing
and attempt settings. Presets supply their own values. Review the
[configuration guide](https://github.com/EffortlessMetrics/shipper/blob/main/docs/configuration.md) before enabling a webhook
or choosing a rehearsal target.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-config` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

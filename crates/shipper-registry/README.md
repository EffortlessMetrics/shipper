# shipper-registry

Check crate versions, read public owners and poll for visibility after
an upload. Use `RegistryClient` with a registry definition when a driver
needs the same API and sparse-index checks as Shipper.

## Validate a target offline

This example uses `shipper-registry` and `shipper-types`. It checks the
configured URLs without contacting a server.

```rust
use shipper_registry::{RegistryPolicy, ValidatedRegistry};
use shipper_types::Registry;

let target = ValidatedRegistry::new(Registry::crates_io(), RegistryPolicy::secure())
    .expect("valid public target");
assert_eq!(target.api_base().host_str(), Some("crates.io"));
assert_eq!(target.index_base().host_str(), Some("index.crates.io"));
```

When you make a request, keep the error from `version_exists` distinct
from `Ok(false)`. An unavailable registry cannot establish that a version
is absent. A public owners query cannot establish your publish authority.

`RegistryClient::is_version_visible_with_backoff_and_events` exposes polling
evidence to callers. The engine handles event-log persistence. See the
[readiness guide](https://github.com/EffortlessMetrics/shipper/blob/main/docs/readiness.md) for how Shipper combines API and
index observations.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-registry` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

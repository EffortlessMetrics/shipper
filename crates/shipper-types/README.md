# shipper-types

Use `shipper-types` to inspect a Shipper release plan, interpret preflight
results or read the progress of individual packages. The crate defines
the data shared by the planner, engine and CLI. For a driver that needs
to build a plan or load retained evidence, start with
[`shipper-core`](https://docs.rs/shipper-core).

## Try the examples

These examples use the 0.5 API, including Jiff's `Timestamp`. To try an
unreleased revision, put a Rust binary crate next to a checkout of
[`shipper-swarm`](https://github.com/EffortlessMetrics/shipper-swarm).
The binary's `Cargo.toml` needs this line under `[dependencies]`.

```toml
shipper-types = { path = "../shipper-swarm/crates/shipper-types" }
```

Copy either Rust block into `src/main.rs` and run `cargo run` with Rust 1.95
or newer. Each example checks its result with assertions.

## Read a preflight result

Match the typed verdict before deciding what to show the operator. A
successful dry run can still leave publish authority unknown.

```rust
use shipper_types::Finishability;

fn next_step(verdict: Finishability) -> &'static str {
    match verdict {
        Finishability::Proven => "Review the plan and release approval",
        Finishability::NotProven => "Inspect skipped checks and missing evidence",
        Finishability::Failed => "Fix the failed check and repeat preflight",
    }
}

fn main() {
    assert_eq!(
        next_step(Finishability::NotProven),
        "Inspect skipped checks and missing evidence"
    );
}
```

## Read a timestamp

`Timestamp` re-exports Jiff's UTC instant. Deserialize Shipper records to
preserve the original fractional precision and offset checks. The event
log follows append order even when the clock moves backward.

```rust
use shipper_types::Timestamp;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let start = "2026-01-01T01:00:00+01:00".parse::<Timestamp>()?;
    let end = "2026-01-01T00:00:00.250Z".parse::<Timestamp>()?;
    assert_eq!(Duration::try_from(end - start)?, Duration::from_millis(250));
    assert!(Duration::try_from(start - end).is_err());
    Ok(())
}
```

## Work with evidence

- `ReleasePlan::packages` gives dependency order. Use `group_by_levels()`
  to display packages that can run alongside each other.
- `PublishEvent` records what happened. `ExecutionState` projects current
  progress. Preserve the event log when resuming an interrupted run.
- `Receipt::execution_result` reports the aggregate outcome. The package
  list can cover a narrower scope after a resume. Check both before
  reporting success.

The retry and webhook settings are available in `shipper_types::retry`
and `shipper_types::webhook`. Scheduling, HTTP delivery, storage and CLI
behavior belong to the crates that consume these values. See the
[architecture guide](https://github.com/EffortlessMetrics/shipper/blob/main/docs/architecture.md)
for the dependency boundaries.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-types` to check the data contracts and
examples. Use `cargo xtask package-surface` to verify dependency direction.

Licensed under MIT OR Apache-2.0.

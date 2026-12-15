# shipper-types

Use `shipper-types` to inspect a Shipper release plan, interpret preflight
results or read the progress of individual packages. The crate defines
the data shared by the planner, engine and CLI. For a driver that needs
to build a plan or load retained evidence, start with
[`shipper-core`](https://docs.rs/shipper-core).

## Read a preflight result

The Rust examples use only `shipper-types` and the standard library.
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

assert_eq!(
    next_step(Finishability::NotProven),
    "Inspect skipped checks and missing evidence"
);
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

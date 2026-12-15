# AGENTS.md

Use this file with [CLAUDE.md](./CLAUDE.md) before making changes in this directory.

# Module: `crate::engine::parallel`

**Layer:** engine (layer 5, top)

**Single responsibility:** Wave-based parallel publish engine. Schedules
independent crates into concurrent publish waves based on the dependency
graph produced by `shipper_plan::ReleasePlan::group_by_levels`.

**Was:** standalone crate `shipper-engine-parallel` (absorbed — chosen as
canonical because it had +1589 LOC of additional functionality vs the
in-tree duplicate, including the webhook submodule and BDD tests).

## Public API

- `pub fn run_publish_parallel(ws, opts, st, state_dir, reg, reporter)` —
  main entry point. Takes the host crate's `crate::registry::RegistryClient`
  and `crate::engine::Reporter`. Owns the invocation lock, reloads durable state
  and applies shared retained admission before notifications or workers. A caller
  already holding the key is refused; use the full engine APIs or call without
  a separate lock. Full orchestration uses the private already-admitted adapter.
  Each direct call records a new execution segment and coherent controlled-stop
  evidence on recoverable failure. Success returns package receipts; the full
  engine owns `ExecutionFinished`, the final receipt and completion notification.
- `pub struct ParallelConfig` — re-exported through `shipper_types`.
- `pub trait Reporter` — local reporter trait used internally; the outer
  entry point adapts from `crate::engine::Reporter`.
- `pub use shipper_chunking::chunk_by_max_concurrent;` — re-export of the
  chunking helper used for wave planning.

## File layout

- `mod.rs` — public entry, `Reporter` trait, adapter, `run_publish_parallel`
  and its internal counterpart `run_publish_parallel_inner`, plus inline
  `#[cfg(test)] mod tests;` and `mod property_tests`.
- `scheduler.rs` — dependency-level batching and worker/thread scheduling;
  it invokes the canonical executor and does not own package transitions.
- `../execute_package.rs` — single-package execution primitives
  (`publish_package`, `PackagePublishResult`).
- Shared readiness visibility and ambiguous-outcome reconciliation live in
  the parent `crate::engine` module so sequential and parallel execution use
  the same helpers. See `crate::engine::readiness`,
  `crate::engine::reconcile`, and issue #153.
- `policy.rs` — `policy_effects` adapter (translates `PublishPolicy` into
  resolved effects).
- `webhook.rs` contains compatibility tests for the shared event conversion.
  Use the run sender for production callbacks. Full orchestration passes its
  sender through the admitted adapter. Direct calls own a separate drain.
  Never start another queue per wave or emit a second completion.
- `tests.rs` — full test suite (unit, snapshot, policy, snapshot_tests
  submodule).
- `snapshots/` — insta snapshots for chunking, execution plans, policy
  effects.

## Invariants

- Topological wave ordering — crates within a wave have no inter-crate deps.
- All-or-nothing per wave: if any crate in a wave fails fatally, halt.
- State persisted after each crate completion (resumability).

## Internal microcrate dependencies (transitional)

This module currently imports from `crate::runtime::execution`, `crate::ops::cargo`
(absorbed from `shipper-cargo`), `crate::state::events`,
`crate::state::execution_state`, `crate::plan`, `shipper_registry`,
`shipper_types`, `shipper_webhook`, `shipper_sparse_index`. As each of the
remaining microcrates is absorbed in subsequent PRs, these imports will be
rewritten to `crate::*` paths.

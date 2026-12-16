//! # shipper-core
//!
//! A reliability layer around `cargo publish` for Rust workspaces — library only.
//!
//! `shipper-core` plans a publish in dependency order, checks readiness and
//! records evidence as it works. After an interruption, keep the state
//! directory intact. An upload can succeed before Cargo reports an error.
//! Resolve uncertain registry results before retrying.
//!
//! This crate contains **no CLI code**. The `shipper` CLI lives in the
//! [`shipper-cli`](https://crates.io/crates/shipper-cli) crate, and the
//! installable binary is published as
//! [`shipper`](https://crates.io/crates/shipper) — which is what users
//! should `cargo install`.
//!
//! ## Features
//!
//! - **Deterministic ordering** — Crates publish in a reproducible order based on the
//!   dependency graph, ensuring dependencies are always published before dependents.
//! - **Preflight verification** — Catch issues before publishing: git cleanliness,
//!   registry reachability, dry-run compilation, version existence and public
//!   owners queries. A successful owners query cannot prove publish authority.
//! - **Readiness verification** — Confirm crates are visible on the registry after
//!   publishing, with configurable polling and backoff strategies.
//! - **Resumable execution** — Interrupted publishes can be resumed from where they
//!   left off, with state persisted to disk.
//! - **Evidence capture** — Receipts and event logs provide audit trails for every
//!   publish operation, including attempt counts, durations, and error classifications.
//! - **Parallel publishing** — Independent crates can be published concurrently for
//!   faster workspace releases (opt-in via [`types::ParallelConfig`]).
//! - **Authentication evidence** — Distinguish detected credentials from
//!   evidence of a successful upload.
//!
//! ## Pipeline
//!
//! The core flow is **plan → preflight → publish → (resume if interrupted)**:
//!
//! 1. [`plan::build_plan`] reads the workspace via `cargo_metadata`, filters
//!    publishable crates, and topologically sorts them.
//! 2. [`engine::run_preflight`] validates git cleanliness, registry
//!    reachability, dry-run, version existence and optional owners queries.
//! 3. [`engine::run_publish`] executes the plan with retry/backoff,
//!    verifying registry visibility after each crate.
//! 4. [`engine::run_resume`] checks retained state against the plan and target
//!    and continues eligible work. Uploaded packages still need verification.
//!
//! ## Inspect a plan without publishing
//!
//! This example chooses crates.io explicitly and uses built-in defaults.
//! Planning invokes Cargo metadata, which may resolve dependencies and write
//! a lockfile. It does not upload packages.
//!
//! ```no_run
//! use shipper_core::config::ShipperConfig;
//! use shipper_core::plan::build_plan;
//! use shipper_core::types::{Registry, ReleaseSpec};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let workspace = build_plan(&ReleaseSpec {
//!         manifest_path: "Cargo.toml".into(),
//!         registry: Registry::crates_io(),
//!         selected_packages: None,
//!     })?;
//!     let config = ShipperConfig::default();
//!     config.validate()?;
//!     let options = config.build_runtime_options(Default::default());
//!     println!("Plan ID: {}", workspace.plan.plan_id);
//!     println!("Attempt limit per package: {}", options.max_attempts);
//!     for package in &workspace.plan.packages {
//!         println!("{}@{}", package.name, package.version);
//!     }
//!     Ok(())
//! }
//! ```
//!
//! If your driver uses a project file, load it with
//! [`config::ShipperConfig::load_from_workspace`] and choose the intended registry
//! before building the plan. Keep that target consistent across preflight,
//! publish and resume.
//!
//! ## Key Types
//!
//! - `ReleaseSpec` — Input specification (manifest path, registry, package filter)
//! - `ReleasePlan` — Deterministic, SHA256-identified publish plan
//! - `RuntimeOptions` — All runtime knobs (retry, readiness, policy, etc.)
//! - `Receipt` — Evidence for packages covered by this invocation
//! - `PreflightReport` — Preflight assessment with finishability verdict
//! - `PublishPolicy` — Policy presets for safety vs. speed tradeoffs
//!
//! ## Modules
//!
//! - [`plan`] — Workspace analysis and topological plan generation
//! - [`engine`] — Core publish, preflight, and resume logic
//! - [`engine::parallel`] — Wave-based parallel publishing engine
//! - [`types`] — Domain types: specs, plans, options, receipts, errors
//! - [`config`] — Configuration file (`.shipper.toml`) loading and merging
//! - [`auth`] — Token resolution and authentication detection
//! - [`registry`] — Registry API and sparse-index client
//! - [`state`] — Layer 3 persistence: state, events, receipts
//! - [`git`] — Git operations (cleanliness check, context capture)
//! - [`lock`] — Local filesystem guard for cooperating Shipper processes
//! - [`store`] — `StateStore` trait for pluggable persistence backends
//! - [`cargo`] — Workspace metadata via `cargo_metadata`
//! - [`cargo_failure`] — Cargo publish failure classification heuristics
//! - [`webhook`] — Webhook notifications for publish events
//!
//! ## Stability
//!
//! The library API is subject to change before v1.0.0. Breaking changes will be
//! documented in the [changelog](https://github.com/effortlessmetrics/shipper/blob/main/CHANGELOG.md).
//!
//! ## CLI Usage
//!
//! For command-line usage, `cargo install shipper --locked` or see the
//! [`shipper-cli`](https://crates.io/crates/shipper-cli) crate if you
//! need to embed the CLI frontend programmatically.

/// Layer-1 absorbed building blocks (previously standalone microcrates).
pub(crate) mod ops;

/// Token resolution: `CARGO_REGISTRY_TOKEN` → `CARGO_REGISTRIES_<NAME>_TOKEN`
/// → `$CARGO_HOME/credentials.toml`.
///
/// Use `shipper_core::auth` to access these helpers from a driver.
pub mod auth {
    pub use crate::ops::auth::{
        AuthInfo, CARGO_HOME_ENV, CARGO_REGISTRIES_TOKEN_PREFIX, CARGO_REGISTRY_TOKEN_ENV,
        CRATES_IO_REGISTRY, CREDENTIALS_FILE, TokenSource, cargo_home_path, detect_auth_type,
        has_token, is_trusted_publishing_available, list_configured_registries, mask_token,
        resolve_auth_info, resolve_token,
    };
}

/// Unsupported bridge for CLI observations, planning and rehearsal execution.
///
/// This module is public because Rust crate privacy cannot span the
/// `shipper-core` and `shipper-cli` package boundary. It is deliberately not
/// re-exported by the `shipper` facade and is not a supported embedding API.
#[doc(hidden)]
pub mod cli_bridge;

/// Workspace metadata and publish execution via Cargo.
pub use crate::ops::cargo;

/// Configuration file (`.shipper.toml`) loading and merging.
pub mod config;

/// Core publish, preflight, and resume logic.
pub mod engine;

/// Git operations (cleanliness check, context capture).
pub mod git;

/// Local filesystem guard for cooperating processes sharing a state directory.
pub use crate::ops::lock;

/// Workspace analysis and topological plan generation.
pub mod plan;

/// Cargo registry API and sparse-index client.
/// Re-exported from the [`shipper_registry`] crate (see [`crate::registry`]).
pub use shipper_registry as registry;

/// Layer 2: runtime context (pure data). Houses `runtime::policy`, `runtime::execution`, etc.
pub mod runtime;

/// Layer 3: persistence. State, events, receipts.
pub mod state;

/// `StateStore` trait for pluggable persistence backends.
///
/// Absorbed from the former `shipper-store` microcrate. The implementation
/// now lives under `state/store/` to reflect the layered architecture;
/// the public path `shipper::store` is preserved for backward compatibility.
#[path = "state/store/mod.rs"]
pub mod store;

/// Domain types: specs, plans, options, receipts, errors.
pub mod types;

/// Configurable retry strategies with backoff and jitter.
/// Re-exported from shipper-retry microcrate.
pub use shipper_retry as retry;

/// Cargo publish failure classification heuristics.
/// Re-exported from shipper-cargo-failure microcrate.
pub use shipper_cargo_failure as cargo_failure;

/// Webhook notifications for publish events.
pub mod webhook;

/// State file encryption module.
pub mod encryption;

/// Property-based tests for shipper invariants.
#[cfg(test)]
mod property_tests;

/// Stress tests for concurrent operations.
#[cfg(test)]
mod stress_tests;

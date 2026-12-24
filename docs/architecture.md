# Architecture

Shipper is a **publishing reliability layer** for Rust workspaces. It wraps
`cargo publish` with deterministic ordering, preflight checks, retry/backoff,
ambiguity reconciliation, state persistence, and audit evidence. The goal is to
make multi-crate publishes safe to start, safe to interrupt, and safe to re-run.

See [MISSION.md](../MISSION.md) for the why. This document is the crate and
module contract that keeps the implementation aligned with that product shape.

## The Architectural Rule

**Crates are semver promises. Folders are ownership boundaries.**

Every published crate on crates.io is a public API surface that downstream users
can pin and depend on. Every published crate is a versioning commitment we have
to honor. We do not split a crate every time we want a new ownership boundary;
we use modules for that. We split a crate only when:

- it has genuinely independent value as a library to other consumers, or
- it carries a stable contract that should be versioned separately.

This rule has three consequences:

1. **The public crate count stays small.** Today: 13 publishable crates. We do
   not grow that lightly.
2. **`pub(crate)` is the default.** Crate roots are curated facades; subsystems
   stay crate-private unless externally consumed.
3. **No deep lateral imports.** Subsystems talk through owner-facing module
   roots, not through each other's internal helpers.

## Product Crate Contract

The three product crates have separate jobs:

```text
shipper (install face and curated product-name library re-export)
  -> shipper-cli (CLI adapter: clap, subcommands, output, pub fn run())
       -> shipper-core (engine/library: plan, preflight, publish, resume)
```

This direction is load-bearing:

- `shipper` is the supported install package. Its binary calls
  `shipper_cli::run_process()` and forwards the exit code. Its library
  re-exports a curated subset of `shipper-core`. Install the public package
  with `cargo install shipper --locked` or test a checkout with
  `cargo install --path crates/shipper --locked`.
- `shipper-cli` owns command parsing, help text, progress rendering, snapshots,
  and human/JSON output. It maps user intent to `shipper-core`.
- `shipper-core` owns release behavior: plan, preflight, publish, resume,
  reconciliation, registry profiles, state, events, receipts, and remediation
  primitives. It must not depend on `clap`, `indicatif`, `shipper-cli`, or the
  `shipper` facade.

If the crate graph violates this direction, the graph is wrong. Do not paper
over it in docs.

## Workspace Layout

The workspace has **14 packages** in `cargo metadata`: 13 publishable crates and
one private `xtask` package. There is no separate publishable
"workspace-internal" tier. When a concern needs an owner that does not deserve a
public crate, it lives as a module inside the relevant owner crate.

### Product Surface

| Crate | Purpose |
|---|---|
| `shipper` | Install facade and product-name library re-export. Carries the `shipper` binary. |
| `shipper-cli` | Real CLI adapter: `clap`, subcommands, output, progress, and `pub fn run()`. |
| `shipper-core` | Engine/library surface: plan, preflight, publish, resume, reconcile, state/events/receipts. |

### Published Support Crates

These crates have standalone value or a stable contract worth versioning:

| Crate | Purpose |
|---|---|
| `shipper-config` | `.shipper.toml` parsing, validation, and CLI overlay. |
| `shipper-types` | Shared domain types: plans, execution state, receipts, events, and schemas. |
| `shipper-registry` | Registry HTTP client for version-existence and owner checks. |
| `shipper-duration` | Human-friendly duration parsing and serde codecs. |
| `shipper-retry` | Retry/backoff execution: delay calculation, jitter, and the retry loop. Configuration values are re-exported from `shipper-types`. |
| `shipper-encrypt` | AES-256-GCM encryption for state files. |
| `shipper-webhook` | Webhook delivery, signing, and payload rendering for publish lifecycle events. Configuration values are re-exported from `shipper-types`. |
| `shipper-sparse-index` | Cargo sparse-index path derivation and version lookup. |
| `shipper-cargo-failure` | Cargo publish stderr classification. |
| `shipper-output-sanitizer` | Token and secret redaction from captured cargo output. |

### Private Tooling Package

| Package | Purpose |
|---|---|
| `xtask` | Repository policy, release-evidence, and maintenance tooling. It is private and must stay unpublished. |

### Module Ownership

Many subsystems that started as crates have been consolidated into modules under
`shipper-core`, `shipper-config`, or `shipper-cli`. Each has a clear owner
module root and a `pub(crate)` boundary; they are not separately published.

Examples:

- `shipper_core::ops::auth` - token resolution and OIDC detection
- `shipper_core::ops::lock` - owned local OS file guard and advisory holder metadata
- `shipper_core::ops::process` - subprocess invocation and capture
- `shipper_core::plan` - workspace analysis, topo-sort, plan ID, levels, chunking
- `shipper_core::engine` - preflight, publish, resume, reconcile, readiness verification
- `shipper_core::runtime::execution` - error classification and retry coordination
- `shipper_core::runtime::policy` - publish/verify/readiness policy resolution
- `shipper_core::runtime::environment` - environment fingerprinting
- `shipper_core::state::execution_state` - atomic `state.json` writer
- `shipper_core::state::events` - append-only `events.jsonl` writer
- `shipper_core::state::store` - `StateStore` trait
- `shipper-config::runtime` - config plus CLI overlay to `RuntimeOptions`
- `shipper-cli::output::progress` - progress bars and TTY rendering

## Package-Surface Contract

`cargo xtask package-surface` is the cheap architecture drift check. It writes
`target/policy/package-surface-report.{json,md}` and fails if the
facade/adapter/core dependency direction or private-tooling boundary drifts.
On the current graph it should report:

```text
workspace packages: 14
publishable packages: 13
private packages: 1
private package: xtask
```

The JSON report lists every declared dependency, including optional, build,
development and target-specific dependencies. Each package's `surface_hash`
covers those declarations and the feature definitions that enable them.
Changing a requirement, alias, source, target or feature changes the fingerprint
even when the dependency count stays the same. A workspace dependency must
match both the member name and its directory. Remote source locations are
represented by fingerprints to keep URLs out of the report.

Compare the separate `lockfile_hash` for changes to `Cargo.lock`, including
transitive updates. These FNV-1a fingerprints help spot drift. Use
`cargo tree --locked -e features` to inspect actual feature selection and the
release checklist's SHA-256 digests to verify artifacts.

The `architecture_contract` section checks the workspace against these rules.

- `shipper` depends on `shipper-cli` and `shipper-core`;
- `shipper-cli` depends on `shipper-core`;
- `shipper-core` has no normal, dev, or build dependency on `shipper`,
  `shipper-cli`, `clap`, or `indicatif`;
- `shipper-types` has no normal, dev, or build dependency on `shipper-webhook`
  or `shipper-retry` (the contract hub does not depend on behavior crates — see
  #261; the remaining behavior crates join this rule as each inversion lands);
- `xtask` is the only private workspace package.

Any change that makes `shipper-core` depend on `shipper-cli` or `shipper`, turns
`xtask` publishable, removes the `shipper` install facade, or adds a new
publishable crate must update this document and `docs/status/SUPPORT_TIERS.md`
in the same PR.

## 0.5.0 execution and trust boundaries

`shipper-core::engine::execute_package` is the single per-package execution
authority. It owns Cargo invocation, retry and ambiguity classification,
readiness, durable transitions, evidence, and package outcomes. Sequential and
parallel modules own scheduling order, dependency levels, concurrency, and
reporter adaptation; they do not assemble independent package transitions.

Both schedulers run the canonical package executor in workers and deliver one
ordered progress queue on the host thread. Sequential mode joins its single
package worker before admitting the next package. Worker retry waits use the same
monotonic deadline as the remaining delay passed to the host reporter; slow
callbacks do not hold the queue lock or control retry admission.

Readiness polling is owned by the registry-client kernel. The engine chooses
local-index fast paths and adapts poll evidence into durable events, but does
not maintain a second HTTP polling loop. Registry configuration is validated
before authenticated requests, and authority-changing redirects cannot move a
credential to an unvalidated destination. Private destinations and loopback
rehearsal are explicit policy choices, not hostname guesses.

## Release Pipeline

The core flow is:

```text
shipper plan
  -> shipper preflight
    -> shipper publish
      -> shipper resume, if interrupted
```

### Plan

Shipper reads Cargo metadata, selects the publishable crates for the
target registry and orders them dependency first. The
[plan ID calculation](../crates/shipper-core/src/plan/assembly.rs)
hashes these UTF-8 lines with SHA-256, using an LF after **every** line.

1. The effective registry API base.
2. One `name@version` line for each selected package, in plan order.

For a single package, the bytes could be
`https://crates.io\nalpha@0.1.0\n`. The digest is lowercase hexadecimal.
Changing a dependency can affect selection or order. An extra dependency
that preserves both can leave the ID unchanged, as can editing source,
moving the workspace or changing the registry name alone.

Verify the checkout, commit, archive bytes and release approval separately.
[Retained state](reference/state-files.md) also records the registry
settings that publish and resume check before reusing evidence.

### Preflight

Validates git cleanliness, registry reachability, local packageability,
version-not-taken checks, ownership checks where possible, and registry pacing
estimates. It produces a `Finishability` assessment:

- `Proven`
- `NotProven`
- `Failed`

A completed assessment can exit zero for any of these verdicts.
Check the [preflight report](preflight.md) for the matching plan. A skipped
dry run supplies no verification result. A public owners response cannot
establish that the credential can publish. A first release can still
have a `NotProven` verdict after a successful dry run.

### Publish

Executes the plan with registry-aware retry/backoff. It uses registry profiles,
honors retry floors when available, verifies readiness before advancing to
dependents, and persists state/events continuously.

Ambiguous cargo outcomes are reconciled against registry truth before retry.
The state machine is:

- `Published` - mark complete and continue without retry
- `NotPublished` - retry according to policy
- `StillUnknown` - stop and require operator action

### Resume

Reloads `.shipper/state.json`, validates the `plan_id` against the current
workspace plan, skips already-published packages, and reconciles ambiguous
states before continuing.

## Key Abstractions

| Trait / Type | Lives in | Purpose |
|---|---|---|
| `StateStore` | `shipper_core::state::store` | Persistence abstraction. Filesystem-backed today; designed for future backends. |
| `Reporter` | `shipper_core::engine` | Pluggable output handler for publish/preflight progress. |
| `RegistryClient` | `shipper-registry` | Concrete client for API and visibility checks under the registry policy. |
| `ErrorClass` | `shipper-types` | `Retryable`, `Permanent`, and `Ambiguous` cargo failure classification. |
| `ReconciliationOutcome` | `shipper-types` | Registry-truth reconciliation evidence for ambiguous publish outcomes. |
| `PublishPolicy` / `VerifyMode` / `ReadinessMethod` | `shipper-types` | Configuration enums controlling safety/speed tradeoffs. |
| `Finishability` | `shipper-types` | Preflight proof outcome. |

## State Files

See [INVARIANTS.md](INVARIANTS.md) for the truth/projection/summary contract.

| File | Authority | Purpose |
|---|---|---|
| `events.jsonl` | Truth, append-only | Every state transition. |
| `state.json` | Projection | Serialized `ExecutionState` for resume. |
| `receipt.json` | Summary | End-of-run audit summary. |
| `lock` | Guard | Concurrent-publish protection. |

## Dependency Graph

Arrows show direct dependencies between Shipper crates in normal builds.

```text
shipper -> shipper-cli (optional, default feature)
shipper -> shipper-core

shipper-cli -> shipper-core
shipper-cli -> shipper-types
shipper-cli -> shipper-config
shipper-cli -> shipper-duration
shipper-cli -> shipper-output-sanitizer

shipper-core -> shipper-types
shipper-core -> shipper-config
shipper-core -> shipper-registry
shipper-core -> shipper-retry
shipper-core -> shipper-encrypt
shipper-core -> shipper-webhook
shipper-core -> shipper-cargo-failure
shipper-core -> shipper-output-sanitizer

shipper-config -> shipper-types
shipper-config -> shipper-encrypt
shipper-config -> shipper-webhook
shipper-config -> shipper-retry
shipper-config -> shipper-registry

shipper-registry -> shipper-sparse-index
shipper-registry -> shipper-types

shipper-types -> shipper-encrypt
shipper-types -> shipper-duration

shipper-retry -> shipper-types
shipper-webhook -> shipper-types

Leaf support crates:
  shipper-cargo-failure, shipper-duration, shipper-encrypt,
  shipper-output-sanitizer, shipper-sparse-index
```

`shipper-types` is the domain-contract hub. The long-term direction (#261) is
behavior depending on contracts, never the reverse: a contract crate that
depends on a delivery crate makes every types-only consumer inherit machinery
it does not use.

Two edges are inverted so far, both the same way: the configuration values
move to `shipper-types` and the behavior crate consumes and re-exports them, so
the previous public paths keep resolving.

- `shipper-webhook` — `WebhookConfig` and `WebhookType` now live in
  `shipper_types::webhook`, so `shipper-types` no longer pulls an HTTP/TLS
  stack (`reqwest`, `rustls`, `hyper`, `tokio`) into every consumer's graph.
- `shipper-retry` — `RetryStrategyType`, `RetryStrategyConfig`, and
  `PerErrorConfig` now live in `shipper_types::retry`, so the contract crate no
  longer pulls a CSPRNG (`rand`, `rand_core`, `chacha20`, `getrandom`) in for
  jitter it never applies. Delay calculation, jitter, `ErrorClass`,
  `RetryPolicy`, and `RetryExecutor` stay in `shipper-retry`.

`shipper-encrypt` and `shipper-duration` remain. `EncryptionConfig` cannot move
as-is: `get_passphrase` reads the environment, which the ownership rules above
place outside the contract crate, so that edge needs a behavior/value split
rather than a move.

## Conventions

- `unsafe_code = "forbid"` workspace-wide.
- Edition 2024, MSRV 1.95, resolver v3.
- Tests touching env vars or filesystem use `#[serial]` from `serial_test`.
- Registry interactions in tests use `tiny_http` mock servers, never real
  registries.
- Snapshot tests use `insta`. Property-based tests use `proptest`.
- Tokens are opaque strings and must never be logged.
- Atomic file writes use write-temp, fsync, rename, and parent fsync.
- Prefer `BTreeSet`/`BTreeMap` where iteration order is observable.

## See Also

- [MISSION.md](../MISSION.md) - north star
- [ROADMAP.md](../ROADMAP.md) - five pillars and nine competencies
- [INVARIANTS.md](INVARIANTS.md) - events-as-truth contract
- [structure.md](structure.md) - module map
- [tech.md](tech.md) - tech stack
- [configuration.md](configuration.md) - `.shipper.toml` reference
- [preflight.md](preflight.md) - preflight checks
- [readiness.md](readiness.md) - readiness verification
- [failure-modes.md](failure-modes.md) - common failure scenarios

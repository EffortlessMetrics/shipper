# Tech Stack

> Snapshot of dependencies and conventions. Versions drift — check `Cargo.toml` files for current pins.

## Language & toolchain

- **Rust edition 2024**
- **MSRV: 1.95**
- **Resolver v3**
- `unsafe_code = "forbid"` workspace-wide — no `unsafe` blocks anywhere

## Key runtime dependencies

| Crate | Version (rough) | Purpose |
|---|---|---|
| `clap` (derive) | 4.x | CLI parsing in `shipper-cli` |
| `clap_complete` | 4.x | Shell completion generation |
| `anyhow` | 1.x | Error handling across library and CLI |
| `thiserror` | 2.x | Typed error definitions |
| `serde` / `serde_json` | 1.x / 1.x | Structured I/O for config, state, receipts and events |
| `serde_with` | 3.x | Integer milliseconds in evidence and the shared timestamp adapter |
| `cargo_metadata` | 0.23.x | Reading workspace manifests |
| `reqwest` | 0.13.x (blocking + json + rustls) | Registry HTTP API + webhook delivery |
| `jiff` | 1.1.x | UTC timestamps in plans and evidence, HTTP retry dates and policy calendars |
| `awhile` | 0.9.x | Parse and format durations, including retry delay strings |
| `tokio` | 1.x | Async primitives (limited use; most logic is sync) |
| `toml` | 1.x | `.shipper.toml` parsing |
| `console` / `indicatif` | 0.16.x / 0.18.x | TTY output + progress bars |
| `sha2` | 0.11.x | Plan and receipt digests, key derivation and signatures |
| `aes-gcm` / `pbkdf2` | 0.11 / 0.13 | State encryption and key derivation |
| `hmac` | 0.13 | Webhook signatures |
| `which` | 8.x | Tool discovery (`cargo`, `git`) |
| `dirs` / `gethostname` / `hex` / `rand` | misc | Standard utilities |

## Test & dev dependencies

| Crate | Purpose |
|---|---|
| `insta` (with `yaml` feature) | Snapshot tests |
| `yaml_serde` | Validation of generated CI snippets |
| `proptest` | Property-based tests |
| `serial_test` | Serializing tests that mutate env or global state |
| `tiny_http` | Mock registry servers for tests (real registries are never hit) |
| `tempfile` | Filesystem isolation in tests |
| `temp-env` | Scoped environment-variable mutation |
| `cargo-fuzz` | Fuzzing harness for state loading + token resolution |

## Build & install

See the [Testing Guide](testing.md) for test selection and CI proof scope, and
[../CLAUDE.md](../CLAUDE.md) for contributor commands. Quick reference:

```bash
cargo build --release            # production binary (LTO + strip)
cargo install --path crates/shipper --locked
cargo test --workspace --all-features --locked # workspace tests + doc tests
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
```

## Tool substrate

Shipper treats `cargo xtask` as the repo-facing control plane and keeps upstream
tools as implementation substrate. The standard substrate and wrapper doctrine
live in [Tool Substrate Standard](ci/tool-substrate.md).

## CI

Development uses GitHub-hosted runners. Choose the workflow by what you need to verify.

| Workflow | When it runs and what it checks |
|---|---|
| [Routed Rust Small](../.github/workflows/em-ci-routed-rust.yml) | Trusted, review-ready PRs, pushes to `main`, merge groups and manual runs use Rust 1.95.0 on Linux. The required result covers lint, workspace tests, doctests, package verification and CLI help. |
| [CI](../.github/workflows/ci.yml) | Trusted, review-ready PRs to `main` run policy checks. Pushes to `main` run policy and Cargo Audit. The full twelve-job suite runs weekly and on demand. |
| [Native candidate proof](../.github/workflows/native-candidate.yml) | A separate manual run checks packaged executables and recovery on Linux, Windows and both macOS architectures. |
| [Release](../.github/workflows/release.yml) | Only `EffortlessMetrics/shipper` can run release jobs, including publication and resume. |

The [CI section of the Testing Guide](testing.md#ci-integration) describes
property-test intensity, fuzz conditions, and platform limits. Configured jobs
become evidence for a candidate only when the corresponding run actually passes.

## Conventions

- **Token handling.** Opaque strings, resolved per Cargo convention: `CARGO_REGISTRY_TOKEN` → `CARGO_REGISTRIES_<NAME>_TOKEN` → `$CARGO_HOME/credentials.toml`. Never logged. Sanitized in receipts via `shipper-output-sanitizer`.
- **Atomic file writes.** All state files use write-temp + fsync + rename + fsync-parent.
- **Schema versioning.** `state.json`, `receipt.json`, and `.shipper.toml` carry schema versions for future migration.
- **Determinism.** `BTreeSet` / `BTreeMap` over `HashSet` / `HashMap` where iteration order is observable.
- **Error classification.** `ErrorClass::{Retryable, Permanent, Ambiguous}`. Only retryable triggers backoff. Ambiguous should reconcile against registry truth ([#99](https://github.com/EffortlessMetrics/shipper/issues/99) tracks closing this).
- **Event emission.** Every state transition emits one event in `events.jsonl`. Adding a new code path means adding the corresponding event variant in `shipper-types`.
- **No real registry calls in tests.** Mock with `tiny_http`.

# Rust and Clippy policy

Shipper targets Rust 1.95. The [workspace manifest](../Cargo.toml) sets the
lint levels. The [ledger](../policy/clippy-lints.toml) records the reason,
class and activation version for each explicit Rust and Clippy rule. Both
lists must agree. Rust and Clippy also run their normal default checks.

## Verify the policy

```sh
cargo xtask check-lint-policy
cargo test --locked -p xtask --test lint_contract
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
```

The first command checks the MSRV in Cargo, Clippy and the ledger. It
compares active names and levels in both directions, rejects duplicate
entries and verifies that every package reported by Cargo inherits the
workspace lints. This includes `xtask`. The separate fuzz workspace is out
of scope.

The compiler test creates a temporary, dependency-free package with the
workspace lint tables, edition and MSRV. It runs Clippy offline on a bad
example and a clean control for every active rule. It checks the diagnostic
code, line and severity. Rust reports `unsafe_op_in_unsafe_fn` as `E0133`.
The snippets never run. These tests run in the workspace test suite, including
the required Rust PR check. The final command verifies all targets and
features with warnings promoted to errors, including tests.

## What the rules cover

- Rust forbids unsafe code. It also catches ignored results, ineffective
  constant writes, function-to-integer casts and ineffective visibility.
  Checks for unexpected configuration, unknown or retired lint names and
  stale expectations keep the policy effective as code changes.
- Clippy rejects debug macros, executable placeholders, fallible `From`
  conversions and mutations hidden in debug assertions. Tests must explain
  why they are ignored.
- I/O and arithmetic checks cover empty read buffers, accidental path
  replacement, discarded errors, unchecked time subtraction, misleading
  bit operations and overflow-prone midpoints. Prefer standard library
  helpers for checked division, elapsed time and ownership transfer.
- `clippy.toml` configures the argument and type complexity thresholds.
  The cognitive complexity threshold only applies when that lint is
  enabled. A threshold by itself does not turn the lint on.

## Add a rule

1. Check the pinned toolchain with `rustc -W help` or
   `cargo clippy --explain <name>`. Measure the individual rule with
   `cargo clippy --workspace --locked --all-targets --all-features -- -W clippy::<name>`.
   Review each diagnostic and fix the underlying cause.
2. Add the rule to the appropriate workspace table and to `[[active]]`
   in the ledger. Use a qualified name such as `rust::unused_must_use` or
   `clippy::dbg_macro`. Active levels are `warn`, `deny` or `forbid`.
   Keep `rust::unsafe_code` at `forbid`.
3. Add a rejecting example and a clean control to
   [the compiler tests](../xtask/tests/lint_contract.rs). Run the three
   commands above. Do not add group-wide allowances or test exemptions.

A future rule belongs only in `[[planned]]` with `name`, `min_msrv`,
`owner`, `expected_fallout` and `activation`. Move it to active after
measurement. For example, `clippy::manual_pop_if` is unavailable on 1.95.
Both `rust::function_casts_as_integer` and `rust::unused_visibilities`
are available and have compiler tests.

## `disallowed_fields` Protected Seams

`clippy::disallowed_fields` is active at `deny`. `clippy.toml` does not currently configure any `disallowed-fields` entries, so the lint has no protected field list to enforce yet.

Candidate seams remain:

- `state.json` / `events.jsonl` projection fields
- receipt summary internals
- plan ID / workspace fingerprint fields
- registry token / auth policy surfaces
- readiness verification outcomes
- ambiguous publish reconciliation state
- encrypted state internals
- output sanitizer internals

Adding a protected field is a separate reviewed policy change. It must identify the owning abstraction, migrate legitimate callers first, add a negative fixture proving direct access is rejected, and update both `clippy.toml` and the ledger. The compiler fixture uses `std::ops::Range::start` only in its temporary package.

## Suppression Policy

Prefer fixing the lint. When a suppression is necessary, use
`#[expect(clippy::lint_name, reason = "...")]` and explain the invariant.
Bare Clippy allowances are against project policy.

Record temporary debt in [clippy-debt.toml](../policy/clippy-debt.toml).
Use [clippy-exceptions.toml](../policy/clippy-exceptions.toml) for a
justified exception. Both records need an owner and an `expires` date.

Run `cargo xtask check-clippy-exceptions` to check the exception ledger.
It requires `lint`, `path`, `owner`, `reason` and `expires`, and fails on
missing fields or expired exceptions. Its scan for bare Clippy allowances
is informational. Review temporary debt separately.

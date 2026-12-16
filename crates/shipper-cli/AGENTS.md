# AGENTS.md

Use this file with [CLAUDE.md](./CLAUDE.md) before making changes in this directory.

This file provides agent-specific guidance for working in crate shipper-cli.

## Scope

- Crate: shipper-cli
- Path: crates/shipper-cli
- Use the current checkout root for workspace commands.
- `src/lib.rs` owns `run()` and `run_process()`. The binary in `src/main.rs` calls `run_process()` and forwards the exit code.

## Useful commands

```bash
cargo check -p shipper-cli
cargo test -p shipper-cli
cargo test -p shipper-cli --all-features
cargo fmt -p shipper-cli
cargo clippy -p shipper-cli --all-targets --all-features -- -D warnings
```

## Context

- Keep changes small and targeted to the crate’s existing abstractions.
- Preserve public API compatibility unless the request explicitly asks for breaking changes.
- When touching serialization or state formats, update tests and related snapshots in the same crate.
- Prefer using existing fixtures and helpers rather than introducing inline test data.

## Verify help and usage errors together

Exercise the built `cli_command()` that the binary parses. After global
propagation, edit options in place with `mut_args`. Removing and reinserting
an argument can leave Clap's flag index stale and send a help request into a
handler. Keep the recursive parser test for both help flags. Check that a
missing provider or config action returns exit 2 with empty stdout. These
errors reuse the same descriptions but have separate snapshots.

```bash
cargo test --locked -p shipper-cli --lib -- every_help_flag_exits
cargo test --locked -p shipper-cli --test cli_snapshots --test e2e_expanded -- help error_missing_
```

Inspect the affected snapshots and run the full CLI suite. For examples that
would change a registry, execute the documented arguments in a disposable
workspace with fake Cargo. Check the target, exact calls, evidence and a
refusal that makes zero calls.

## GitHub Actions recipe

`src/ci.rs` owns the GitHub Actions YAML step sequence printed by `ci
github-actions`. Keep it suitable for `jobs.publish.steps`, with one literal
checkout-relative state path shared by the quoted publish invocation and hidden
evidence upload. The fresh recipe refuses retained authoritative evidence; it
does not choose an earlier artifact or restore mutable execution state. The
documented wrapper uses `preflight --preflight-only` so its audit sidecar does
not trigger that refusal. Its workspace is at the checkout root.

The contract tests in `tests/e2e_publish/ci_github_actions.rs` consume the actual
generated shell step and the documented wrapper. Keep structural/actionlint
proof separate from local fake-Cargo execution and from hosted artifact transfer.
Other CI providers retain their existing generator contracts.

For full workspace guidance, see [../../CLAUDE.md](../../CLAUDE.md).

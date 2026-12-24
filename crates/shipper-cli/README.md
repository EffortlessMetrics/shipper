# shipper-cli

Command adapter for [Shipper](https://crates.io/crates/shipper).

For the command-line tool, install the `shipper` package. The following
command resolves the latest version available from the public registry.

```bash
cargo install shipper --locked
```

The retained public-install evidence available when this source snapshot was
prepared covers facade version 0.4.0. Pin that baseline when reproducibility
matters:

```bash
cargo install shipper --version 0.4.0 --locked
```

This snapshot was prepared for the 0.5.0 candidate before its public result
existed. Package source or README text does not by itself prove registry
publication; check the live registry and release evidence.

## Use this crate when

Use `shipper-cli` when a Rust wrapper needs Shipper's command line. In 0.5,
`run()` reads the process arguments and leaves signal handling to the host.
Clap can exit directly for help and usage errors. Forward the returned exit
code, including `2` for a partial result. Call `report_error` on failure to
preserve Shipper's human diagnostics and structured JSON errors.

```rust,no_run
use std::process::ExitCode;

fn main() -> ExitCode {
    match shipper_cli::run() {
        Ok(code) => code,
        Err(error) => {
            shipper_cli::report_error(&error);
            ExitCode::FAILURE
        }
    }
}
```

The shipped binaries use `run_process()`, which installs process-lifetime
termination handling on Linux, macOS and Windows before calling `run()`.

For engine integration without Clap or terminal rendering, depend on
[`shipper-core`](https://crates.io/crates/shipper-core). Operators should run
the `shipper` facade.

## Ownership

`shipper-cli` owns:

- Clap arguments, subcommands, conflicts, and help text;
- command dispatch and process exit behavior;
- human rendering and versioned JSON command envelopes;
- the public `shipper_cli::run()` adapter entry point.

Engine behavior, durable event folding, state, receipts, registry policy, and
publish/resume orchestration remain in `shipper-core`.

In 0.5, `status --durable` reads retained evidence and skips live publication
checks. Cargo metadata may still fetch dependencies during workspace
discovery. In JSON mode, durable status emits `shipper.status.durable.v1`.
`inspect-events` streams JSONL and `inspect-receipt` returns the receipt JSON.

## Architecture

```text
shipper (install facade)
  -> shipper-cli (this crate: Clap adapter, rendering, exit behavior)
       -> shipper-core (engine, no CLI dependencies)
```

## Related

- [Install facade](https://crates.io/crates/shipper)
- [Engine library](https://crates.io/crates/shipper-core)
- [Project README](https://github.com/EffortlessMetrics/shipper#readme)
- [CLI reference](https://github.com/EffortlessMetrics/shipper/blob/main/docs/reference/cli.md)
- [Support tiers](https://github.com/EffortlessMetrics/shipper/blob/main/docs/status/SUPPORT_TIERS.md)

## License

MIT OR Apache-2.0.

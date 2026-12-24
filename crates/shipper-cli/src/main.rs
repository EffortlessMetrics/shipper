//! The `shipper-cli` binary — thin wrapper over [`shipper_cli::run_process`].
//!
//! `shipper-cli` is a real CLI adapter (not a shim). Operators should
//! prefer the `shipper` facade package. It installs a binary named
//! `shipper` that calls the same [`shipper_cli::run_process`]. This binary exists for
//! two reasons:
//!
//! 1. Backward compatibility for anyone with `cargo install shipper-cli`
//!    wired into their pipelines on the old name.
//! 2. Local workspace development: `cargo run -p shipper-cli -- <args>`
//!    is still a reasonable way to exercise the CLI without installing.
fn main() -> std::process::ExitCode {
    match shipper_cli::run_process() {
        Ok(code) => code,
        Err(e) => {
            shipper_cli::report_error(&e);
            std::process::ExitCode::FAILURE
        }
    }
}

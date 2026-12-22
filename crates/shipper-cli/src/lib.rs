//! # shipper-cli
//!
//! Real CLI adapter for Shipper (#95 three-crate split).
//!
//! This crate owns the command-line surface: argument parsing
//! (`clap`), subcommand dispatch, help text, progress rendering. It
//! depends on [`shipper_core`] for the actual engine.
//!
//! ## Architecture
//!
//! ```text
//! shipper (install façade) -> shipper-cli (this crate) -> shipper-core (engine)
//! ```
//!
//! The `shipper` and `shipper-cli` binaries call [`run_process`] to install
//! process-level termination handling, then report errors with [`report_error`].
//! Install `shipper` for normal use.
//!
//! ## Embedding
//!
//! Call [`run`] when your wrapper owns signal handling. It reads the process
//! arguments. Propagate its exit code and render failures with [`report_error`].
//! Clap may exit the process for help or usage errors. Use [`shipper_core`]
//! to drive the engine directly without parsing process arguments.

// Compile the wrapper shipped on the crate page without running its CLI.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Command, CommandFactory, FromArgMatches, Parser, Subcommand};
use clap_complete::Shell;
use serde::Serialize;

use shipper_core::config::{CliOverrides, ShipperConfig};
use shipper_core::engine::{self, Reporter};
use shipper_core::plan;
use shipper_core::registry::{RegistryPolicy, ValidatedRegistry};
use shipper_core::runtime::execution::pkg_key;
use shipper_core::types::{
    ErrorClass, EventType, ExecutionResult, ExecutionState, Finishability, PackageProgress,
    PackageState, PlannedPackage, PreflightCheckStatus, PreflightPackage, PreflightReport,
    PublishEvent, Registry, ReleasePlan, ReleaseSpec, RuntimeOptions,
};

mod ci;
mod containment;
mod doctor;
mod output;
mod status_durable;
mod version;

use crate::output::outcome::{ActionKind, OperatorAction};
use crate::output::progress::ProgressReporter;

#[derive(Parser, Debug)]
#[command(name = "shipper", version, disable_version_flag = true)]
#[command(about = "Resumable, backoff-aware crates.io publishing for workspaces")]
#[command(override_usage = "shipper [OPTIONS] <COMMAND>")]
struct Cli {
    /// Print version information. Combine with `--verbose` for commit,
    /// build-profile, and rustc metadata.
    #[arg(short = 'V', long = "version")]
    version: bool,

    /// Path to a custom configuration file (.shipper.toml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Path to the workspace Cargo.toml
    #[arg(long, default_value = "Cargo.toml", global = true)]
    manifest_path: PathBuf,

    /// Cargo registry name (default: crates-io)
    #[arg(long, global = true, conflicts_with = "all_registries")]
    registry: Option<String>,

    /// Registry API base URL (default: <https://crates.io>)
    #[arg(long, global = true)]
    api_base: Option<String>,

    /// Permit loopback HTTP for an explicitly configured local test or
    /// rehearsal registry. Does not permit private-network destinations.
    #[arg(long, global = true)]
    allow_loopback: bool,

    /// Select workspace packages by name (repeatable). Defaults to all publishable members.
    #[arg(long = "package", global = true)]
    packages: Vec<String>,

    /// Directory for shipper state and receipts (default: .shipper)
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,

    /// Number of output lines to capture for evidence (default: 50)
    #[arg(long, global = true)]
    output_lines: Option<usize>,

    /// Allow publishing from a dirty git working tree.
    #[arg(long, global = true)]
    allow_dirty: bool,

    /// Skip the public owners query during preflight.
    #[arg(long, global = true)]
    skip_ownership_check: bool,

    /// Require a registry token during strict-ownership preflight and before publish execution.
    /// Preflight also fails on public owners query errors.
    ///
    /// A successful public owners query does not prove publish authority.
    #[arg(long, global = true)]
    strict_ownership: bool,

    /// Pass --no-verify to cargo publish.
    #[arg(long, global = true)]
    no_verify: bool,

    /// Cumulative max attempts per crate across publish and resume (default: 6)
    #[arg(long, global = true)]
    max_attempts: Option<u32>,

    /// Base backoff delay (e.g. 2s, 500ms; default: 2s)
    #[arg(long, global = true)]
    base_delay: Option<String>,

    /// Cap the retry delay before jitter and registry guidance (default 2m)
    #[arg(long, global = true)]
    max_delay: Option<String>,

    /// Retry strategy: immediate, exponential (default), linear, constant
    #[arg(long, global = true)]
    retry_strategy: Option<String>,

    /// Vary retry delays by a fraction from 0.0 to 1.0 (default 0.5, up to 50% either way)
    #[arg(long, global = true)]
    retry_jitter: Option<f64>,

    /// Legacy setting. Use --readiness-timeout for visibility checks.
    #[arg(long, global = true)]
    verify_timeout: Option<String>,

    /// Legacy setting. Use --readiness-poll for visibility checks.
    #[arg(long, global = true)]
    verify_poll: Option<String>,

    /// Check visibility with api (default), index, or both. With both, either can confirm a version and both must confirm absence
    #[arg(long, global = true)]
    readiness_method: Option<String>,

    /// How long to wait for registry visibility during readiness checks (default: 5m)
    #[arg(long, global = true)]
    readiness_timeout: Option<String>,

    /// Poll interval for readiness checks (default: 2s)
    #[arg(long, global = true)]
    readiness_poll: Option<String>,

    /// Disable readiness checks (for advanced users).
    #[arg(long, global = true)]
    no_readiness: bool,

    /// Allow a changed plan ID on the same registry. Can repeat uploads. Check durable status first.
    #[arg(long, global = true)]
    force_resume: bool,

    /// Override unknown lock metadata; never an active OS guard
    #[arg(long, global = true)]
    force: bool,

    /// Minimum age for confirmed abandoned legacy locks (e.g. 1h, 30m; default: 1h).
    #[arg(long, global = true)]
    lock_timeout: Option<String>,

    /// Select safe (default), balanced or fast. Balanced skips ownership checks.
    /// Fast also skips preflight dry runs and readiness checks.
    #[arg(long, global = true)]
    policy: Option<String>,

    /// Verify mode: workspace (default), package (per-crate), none (no verify)
    #[arg(long, global = true)]
    verify_mode: Option<String>,

    /// Enable parallel publishing (packages at the same dependency level are published concurrently)
    #[arg(long, global = true)]
    parallel: bool,

    /// Maximum number of concurrent publish operations (implies --parallel)
    #[arg(long, global = true)]
    max_concurrent: Option<usize>,

    /// Timeout per package publish operation when using parallel mode (e.g. 30m, 1h)
    #[arg(long, global = true)]
    per_package_timeout: Option<String>,

    /// Webhook URL to send publish event notifications to
    #[arg(long, global = true)]
    webhook_url: Option<String>,

    /// Optional secret for signing webhook payloads
    #[arg(long, global = true)]
    webhook_secret: Option<String>,

    /// Read encrypted state and receipt with status --durable; execution does not support encryption
    #[arg(long, global = true)]
    encrypt: bool,

    /// Passphrase for encrypted durable status (prefer the SHIPPER_ENCRYPT_KEY environment variable)
    #[arg(long, global = true)]
    encrypt_passphrase: Option<String>,

    /// Select registry names from the configured catalog (comma-separated)
    #[arg(long, global = true, conflicts_with = "all_registries")]
    registries: Option<String>,

    /// Select all configured registries
    #[arg(long, global = true)]
    all_registries: bool,

    /// Select where resume begins: sequential uses the named package and later plan entries;
    /// parallel uses its whole dependency level and later levels
    #[arg(long, global = true)]
    resume_from: Option<String>,

    /// Name the alternate registry for `rehearse`. On a live run, require a
    /// passing receipt for this registry and plan. Run the rehearsal separately.
    #[arg(long, global = true)]
    rehearsal_registry: Option<String>,

    /// Bypass the configured rehearsal requirement for a live run.
    /// This allows uploads without a passing rehearsal.
    #[arg(long, global = true)]
    skip_rehearsal: bool,

    /// After rehearsal uploads, run Cargo install for a binary crate in the plan
    /// using the alternate registry and a temporary installation directory.
    #[arg(long = "smoke-install", global = true, value_name = "CRATE")]
    rehearsal_smoke_install: Option<String>,

    /// Choose text or JSON on commands that support both.
    #[arg(long, default_value = "text", value_parser = ["text", "json"], global = true)]
    format: String,

    /// Show detailed dependency analysis for plan command
    #[arg(long, global = true)]
    verbose: bool,

    /// Hide routine messages and progress. Keep requested output and blocking errors.
    #[arg(short, long, global = true)]
    quiet: bool,

    #[command(subcommand)]
    cmd: Option<Commands>,
}

// Keep this list in sync with advanced release-execution fields on `Cli`.
// These flags remain parseable everywhere for compatibility, but first-run
// help surfaces should not make `shipper`, `shipper plan`, or `shipper doctor`
// look like publish/resume control panels.
const ADVANCED_RELEASE_ARG_IDS: &[&str] = &[
    "output_lines",
    "allow_dirty",
    "skip_ownership_check",
    "strict_ownership",
    "no_verify",
    "max_attempts",
    "base_delay",
    "max_delay",
    "retry_strategy",
    "retry_jitter",
    "verify_timeout",
    "verify_poll",
    "readiness_method",
    "readiness_timeout",
    "readiness_poll",
    "no_readiness",
    "force_resume",
    "force",
    "lock_timeout",
    "policy",
    "verify_mode",
    "parallel",
    "max_concurrent",
    "per_package_timeout",
    "webhook_url",
    "webhook_secret",
    "registries",
    "all_registries",
    "resume_from",
    "rehearsal_registry",
    "skip_rehearsal",
    "rehearsal_smoke_install",
];

const ENCRYPTION_ARG_IDS: &[&str] = &["encrypt", "encrypt_passphrase"];

fn cli_command() -> Command {
    let mut command = Cli::command();
    // Scope display after Clap propagates globals, including nested commands.
    // Keep accepting global arguments on either side for existing scripts.
    // Use mut_args in place. mut_arg removes and re-inserts a flag, which
    // can invalidate Clap's built indices and let --help reach dispatch.
    command.build();
    let command = hide_args_from_help(command, ADVANCED_RELEASE_ARG_IDS);
    hide_args_from_help(command, ENCRYPTION_ARG_IDS).mut_subcommands(|cmd| match cmd.get_name() {
        "completion" => show_only_globals(cmd, &[]),
        "config" => show_only_globals(cmd, &["quiet", "allow_loopback"])
            .mut_subcommand("init", |init| show_only_globals(init, &["quiet"])),
        "ci" => show_only_globals(
            cmd,
            &["manifest_path", "config", "state_dir", "allow_loopback"],
        ),
        "yank" | "remediate" | "plan-yank" | "fix-forward" | "clean" | "plan" | "doctor"
        | "status" | "inspect-events" | "inspect-receipt" => {
            let name = cmd.get_name().to_owned();
            cmd.mut_args(|arg| {
                let id = arg.get_id().as_str();
                let visible = match id {
                    "verbose" => name == "plan",
                    "force" => name == "clean",
                    "packages" | "api_base" => {
                        matches!(name.as_str(), "plan" | "doctor" | "status")
                    }
                    "registry" => !matches!(
                        name.as_str(),
                        "clean" | "inspect-events" | "inspect-receipt"
                    ),
                    "registries" => matches!(name.as_str(), "plan" | "status" | "doctor"),
                    "all_registries" => matches!(name.as_str(), "status" | "doctor"),
                    "format" => name != "yank",
                    _ if ENCRYPTION_ARG_IDS.contains(&id) => name == "status",
                    _ => !ADVANCED_RELEASE_ARG_IDS.contains(&id),
                };
                if arg.is_global_set() && !visible {
                    arg.hide(true)
                } else if name == "plan" && id == "registries" {
                    arg.help("Select one target from the configured registry catalog")
                } else {
                    arg
                }
            })
        }
        "preflight" => show_only_globals(
            cmd,
            &[
                "manifest_path",
                "config",
                "registry",
                "api_base",
                "allow_loopback",
                "packages",
                "state_dir",
                "output_lines",
                "allow_dirty",
                "skip_ownership_check",
                "strict_ownership",
                "no_verify",
                "lock_timeout",
                "policy",
                "verify_mode",
                "registries",
                "format",
                "quiet",
            ],
        )
        .mut_args(|arg| match arg.get_id().as_str() {
            "registries" => arg.help("Select one target from the configured registry catalog"),
            "no_verify" => arg.help("Skip Cargo dry runs. The missing check can prevent proof."),
            _ => arg,
        }),
        "rehearse" => show_only_globals(
            cmd,
            &[
                "manifest_path",
                "config",
                "registry",
                "api_base",
                "allow_loopback",
                "packages",
                "state_dir",
                "output_lines",
                "allow_dirty",
                "no_verify",
                "force",
                "lock_timeout",
                "registries",
                "rehearsal_registry",
                "rehearsal_smoke_install",
                "quiet",
            ],
        )
        .mut_args(|arg| match arg.get_id().as_str() {
            "registries" => arg.help("Select the rehearsal registry from the configured catalog"),
            "registry" => arg.help("Name of the live target to keep isolated from rehearsal"),
            _ => arg,
        }),
        "publish" | "resume" => hide_args_from_help(
            cmd,
            &[
                "verbose",
                "encrypt",
                "encrypt_passphrase",
                "verify_mode",
                "verify_timeout",
                "verify_poll",
                "skip_ownership_check",
            ],
        )
        .mut_args(|arg| match arg.get_id().as_str() {
            "rehearsal_smoke_install" => arg.help(
                "Require a successful install of this package and version in the latest rehearsal journal. Requires a rehearsal registry. No live install runs.",
            ),
            "skip_rehearsal" => arg.help(
                "Bypass rehearsal for this invocation. Allows real uploads without a passing receipt. Conflicts with --smoke-install.",
            ),
            _ => arg,
        }),
        _ => cmd,
    })
}

fn show_only_globals(command: Command, visible: &[&str]) -> Command {
    command
        .mut_args(|arg| {
            if arg.is_global_set() && !visible.contains(&arg.get_id().as_str()) {
                arg.hide(true)
            } else {
                arg
            }
        })
        .mut_subcommands(|subcommand| show_only_globals(subcommand, visible))
}

fn hide_args_from_help(command: Command, hidden_ids: &[&str]) -> Command {
    command.mut_args(|arg| {
        if hidden_ids.contains(&arg.get_id().as_str()) {
            arg.hide(true)
        } else {
            arg
        }
    })
}

// Rehearsal deliberately keeps the live plan. Its catalog selection is the
// alternate destination whose isolation the engine checks.
fn uses_catalog_targets(cli: &Cli) -> bool {
    matches!(
        cli.cmd.as_ref(),
        Some(
            Commands::Plan
                | Commands::Preflight { .. }
                | Commands::Publish
                | Commands::Resume
                | Commands::Status { .. }
                | Commands::Doctor
        )
    )
}

// Clap validates each level separately, then replaces the parent's global
// values with the child's, even for Append. Check the original occurrences
// before planning so a wrapper and its caller cannot silently change targets.
fn global_package_selection(
    command: &Command,
    args: impl Iterator<Item = std::ffi::OsString>,
) -> std::result::Result<Vec<String>, clap::Error> {
    let single: BTreeSet<_> = command
        .get_arguments()
        .filter(|arg| arg.is_global_set() && matches!(arg.get_action(), clap::ArgAction::Set))
        .filter_map(|arg| arg.get_long())
        .collect();
    let mut seen = BTreeSet::new();
    let mut packages = Vec::new();
    let mut args = args.take_while(|arg| arg != "--");
    while let Some(arg) = args.next() {
        // Keep non-UTF-8 path values opaque. Only the ASCII flag name is
        // compared, and errors never include the supplied value.
        let arg = arg.to_string_lossy();
        let Some(option) = arg.strip_prefix("--") else {
            continue;
        };
        let (name, attached) = option
            .split_once('=')
            .map_or((option, None), |(name, value)| (name, Some(value)));
        if name == "package" {
            // Both forms have already passed Clap's required String parser.
            let package = attached
                .map(String::from)
                .or_else(|| args.next()?.into_string().ok())
                .ok_or_else(|| {
                    cli_command().error(
                        clap::error::ErrorKind::InvalidValue,
                        "expected --package <name>",
                    )
                })?;
            packages.push(package);
        } else if single.contains(name) && !seen.insert(name.to_owned()) {
            return Err(cli_command().error(
                clap::error::ErrorKind::ArgumentConflict,
                format!("--{name} cannot be used multiple times"),
            ));
        }
    }
    Ok(packages)
}

fn is_containment(cli: &Cli) -> bool {
    matches!(
        &cli.cmd,
        Some(
            Commands::Yank { .. }
                | Commands::Remediate { .. }
                | Commands::PlanYank { .. }
                | Commands::FixForward { .. }
        )
    )
}

fn validate_cli_combinations(cli: &Cli) -> std::result::Result<(), clap::Error> {
    // Global flags can appear on opposite sides of a subcommand. Check the
    // combined values as well as clap's per-command conflict rules.
    if cli.all_registries && (cli.registries.is_some() || cli.registry.is_some()) {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "--all-registries cannot be used with --registry or --registries",
        ));
    }
    if uses_catalog_targets(cli)
        && (cli.registries.is_some() || cli.all_registries)
        && (cli.registry.is_some() || cli.api_base.is_some())
    {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "--registries and --all-registries select catalog targets and cannot be used with --registry or --api-base",
        ));
    }
    if let Some(list) = &cli.registries {
        let mut seen = BTreeSet::new();
        if list
            .split(',')
            .map(str::trim)
            .any(|name| name.is_empty() || !seen.insert(name))
        {
            return Err(cli_command().error(
                clap::error::ErrorKind::InvalidValue,
                "--registries requires distinct, nonempty registry names separated by commas",
            ));
        }
    }
    // A discovery filter cannot safely narrow cleanup or the recorded
    // entries of an incident plan. Refuse it before opening a workspace.
    if matches!(cli.cmd, Some(Commands::Clean { .. }))
        && (!cli.packages.is_empty()
            || cli.registry.is_some()
            || cli.registries.is_some()
            || cli.all_registries
            || cli.api_base.is_some())
    {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "clean cannot use --package or registry selectors. Choose an inactive --state-dir and archive it first. Cleanup includes every immediate subdirectory",
        ));
    }
    let containment = is_containment(cli);
    if containment && !cli.packages.is_empty() {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "--package cannot limit containment or successor planning. Review the complete receipt and every target before executing a plan",
        ));
    }
    if containment && cli.api_base.is_some() {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "--api-base cannot select a containment target. Verify Cargo's registry mapping and use --registry with the receipt's registry name",
        ));
    }
    if containment && (cli.registries.is_some() || cli.all_registries) {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "yank, remediate, plan-yank and fix-forward support one registry. Use --registry with the receipt's registry name",
        ));
    }
    if matches!(
        cli.cmd,
        Some(Commands::Remediate {
            execute_plan: None,
            dry_run: false,
            ..
        })
    ) {
        return Err(cli_command().error(
            clap::error::ErrorKind::MissingRequiredArgument,
            "select --dry-run to prepare a plan or --execute-plan to run an approved plan",
        ));
    }
    let containment_execution = matches!(
        &cli.cmd,
        Some(
            Commands::Yank { .. }
                | Commands::Remediate {
                    execute_plan: Some(_),
                    ..
                }
        )
    );
    if containment_execution && cli.format == "json" {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "--format json is not supported for containment execution; use --format text. JSON remains available for remediate --dry-run",
        ));
    }
    if matches!(cli.cmd, Some(Commands::Rehearse)) && cli.format == "json" {
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "rehearse supports text only. After an approved rehearsal, inspect rehearsal.json and events.jsonl in the selected state directory",
        ));
    }
    let durable_status = matches!(&cli.cmd, Some(Commands::Status { durable: true, .. }));
    if durable_status && (cli.registries.is_some() || cli.all_registries) {
        let selector = if cli.registries.is_some() {
            "--registries"
        } else {
            "--all-registries"
        };
        return Err(cli_command().error(
            clap::error::ErrorKind::ArgumentConflict,
            format!("the argument '--durable' cannot be used with '{selector}'"),
        ));
    }
    Ok(())
}

// Preserve the configured index when the caller repeats the same API. A
// different explicit API must not carry the previous target's sparse URL.
fn apply_single_registry_config(
    target: &mut Registry,
    cli: &Cli,
    config: &ShipperConfig,
    opts: &RuntimeOptions,
) {
    if let Some(registry) = &config.registry {
        if cli.registry.is_none() {
            target.name.clone_from(&registry.name);
        }
        if cli.api_base.is_none() {
            target.api_base.clone_from(&registry.api_base);
            target.index_base.clone_from(&registry.index_base);
            return;
        }
        if registry.name == target.name && same_configured_api(registry, target, opts) {
            target.index_base.clone_from(&registry.index_base);
            return;
        }
    }

    // The registry policy owns the implicit crates.io index. Other explicit
    // API overrides retain the CLI's single-endpoint behavior.
    if cli.api_base.is_some()
        && ValidatedRegistry::new(target.clone(), RegistryPolicy::secure()).is_err()
    {
        target.index_base = Some(target.api_base.clone());
    }
}

fn same_configured_api(
    configured: &shipper_config::RegistryConfig,
    target: &Registry,
    opts: &RuntimeOptions,
) -> bool {
    if configured.api_base.trim_end_matches('/') == target.api_base.trim_end_matches('/') {
        return true;
    }
    // Compare parsed endpoints without DNS or requests. Preserve path case
    // and never normalize the API spelling used in the historical plan hash.
    let policy = registry_policy(opts, &target.name);
    let parsed = |api_base: &str| {
        ValidatedRegistry::new(
            Registry {
                name: configured.name.clone(),
                api_base: api_base.to_owned(),
                index_base: configured.index_base.clone(),
            },
            policy,
        )
    };
    matches!((parsed(&configured.api_base), parsed(&target.api_base)), (Ok(a), Ok(b))
        if a.api_base().as_str().trim_end_matches('/') == b.api_base().as_str().trim_end_matches('/'))
}

// Explicit catalog selection cannot use the library's missing-name and
// empty-catalog defaults. Reject the whole list before planning any target.
fn selected_catalog_names(cli: &Cli, config: &ShipperConfig) -> Result<Option<Vec<String>>> {
    let catalog = &config.registries.registries;
    if cli.all_registries && catalog.is_empty() {
        bail!("--all-registries requires a nonempty [[registries.registries]] catalog");
    }
    let Some(list) = &cli.registries else {
        return Ok(None);
    };
    let mut names = Vec::new();
    for name in list.split(',').map(str::trim) {
        if name != "crates-io" && !catalog.iter().any(|entry| entry.name == name) {
            bail!("--registries target '{name}' is missing from [[registries.registries]]");
        }
        names.push(name.to_owned());
    }
    Ok(Some(names))
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Print the deterministic publish plan (dependency-first ordering).
    #[command(long_about = "\
Print the deterministic publish plan (dependency-first ordering).

Uses `cargo metadata` to order publishable workspace members with dependencies
first. Review the target, package selection, exclusions and plan ID before a
release. For multiple registries, check each target separately. A plan alone
cannot establish that an interrupted run is safe to resume.

EXAMPLES:
    # Preview the publish order for every publishable workspace member:
    shipper plan

    # Plan with dependency-level breakdown (who can publish in parallel):
    shipper plan --verbose
")]
    Plan,
    /// Run preflight checks without publishing.
    #[command(long_about = "\
Run preflight checks without publishing.

Checks the configured release policy, workspace and registry evidence.
PROVEN means the requested checks passed. NOT PROVEN means some evidence
is missing. FAILED means a check failed. Preflight can run Cargo dry runs
and write audit evidence. It uploads no crates and cannot guarantee that a
later publish will succeed.

Preflight reserves the journal and isolates its audit when publication
evidence exists. Use --preflight-only to avoid reading the retained run.

EXAMPLES:
    # Run preflight across the whole workspace:
    shipper preflight

    # Machine-readable output for CI gates:
    shipper preflight --format json
")]
    Preflight {
        /// Run preflight as a standalone audit.
        ///
        /// Writes events to a session-scoped
        /// `preflight-only-<session>.events.jsonl` sidecar under `state_dir`,
        /// does not append to the authoritative `events.jsonl`, and never
        /// writes publish state (`state.json`). Use this when you want a fresh
        /// Proven/NotProven/Failed signal without mutating resumable publish
        /// state.
        #[arg(long = "preflight-only")]
        preflight_only: bool,
    },
    /// Publish workspace packages to the selected registry and retain evidence.
    #[command(long_about = "\
Run a live publish. This can upload crates to the selected registry.
Use `shipper plan` and `shipper preflight --preflight-only` to review the
release first. Allowing a dirty working tree still performs real uploads.
Run a separate rehearsal for an install check. With rehearsal enabled,
`--smoke-install <CRATE>` here requires matching proof in the latest
rehearsal journal. Publish does not run an install.

If a run stops (Ctrl-C, network drop, or ambiguous registry response),
inspect retained evidence before another publish. For one registry, run
`shipper status --durable` with the same manifest, singular `--registry`,
and state directory. For a run started with `--registries` or
`--all-registries`, inspect each registry separately with its matching
singular `--registry` and registry-specific state directory; `--durable`
rejects multi-registry selectors. With that same state directory selected,
run `shipper inspect-events`; use `shipper inspect-receipt` only when a
finalized receipt exists. Resume only when the typed retained-evidence
posture explicitly authorizes it. The
reconciliation outcome `StillUnknown`, durable status `unknown`, evidence
disagreement, identity mismatch, malformed evidence, or inconclusive
liveness must stop; preserve `reconciliation.json` when present.

EXAMPLES:
    # After approval, publish the workspace to the selected registry:
    shipper publish

    # Publish a reviewed package selection to the live target:
    shipper publish --package shipper-core
")]
    Publish,
    /// Resume a previous publish run.
    #[command(long_about = "\
Resume a previous publish run.

This can upload crates. Run `shipper status --durable` first from the matching
checkout with the same registry, state directory and readiness settings. Resume
only when the retained evidence permits it. Stop on an unknown disposition,
a live owner, mismatched evidence or an unresolved registry response.
Retain the rehearsal receipt and journal. Pass the same `--smoke-install`
requirement if the original approval depended on that check.

EXAMPLES:
    # Continue the current workspace release from persisted state:
    shipper resume

    # Select a resume point after reviewing the saved state:
    shipper resume --resume-from shipper-core

In sequential mode, `--resume-from` selects the named package and later plan
entries. In parallel mode, it selects the target's whole dependency level and
later levels; an earlier same-level sibling can therefore block retry-budget
admission.

A changed plan can repeat uploads. Restore the original inputs and inspect
the journal before considering an override.
")]
    Resume,
    /// Rehearse a release against an alternate registry.
    #[command(long_about = "\
Rehearse a release against an alternate registry.

This makes real uploads, in plan order. Use a registry with a distinct configured API/index authority.
Select a matching `[[registries.registries]]` entry with
`--registries NAME --rehearsal-registry NAME`. Check Cargo's mapping first.
Shipper rejects every crates.io-family host and overlap with the configured live
target. This does not prove DNS or administrative isolation.

Use `--smoke-install` for a binary package in the plan. Before uploading,
check the staging index. This form of `cargo install` ignores the workspace
`.cargo/config.toml`. Set the same index for both steps in
`$CARGO_HOME/config.toml` or via `CARGO_REGISTRIES_<NAME>_INDEX`.

Shipper refuses missing packages and packages without a binary target
before uploading. After all packages are visible, Shipper installs from
staging into a temporary directory and checks for an executable without
running it. To require that proof on publish or resume, pass the same
option and keep the v2 rehearsal receipt and matching journal.

The result is text only. Check the exit status, `rehearsal.json` and the
latest run in `events.jsonl`. Earlier receipts are history. A failure or
interruption can follow real uploads. Check staging before acting again.

EXAMPLES:
    # After verifying isolation, make real uploads to the staging registry:
    shipper rehearse --registries rehearsal --rehearsal-registry rehearsal
")]
    Rehearse,
    /// Compare local workspace versions to the registry.
    #[command(long_about = "\
Compare local workspace versions to the registry.

Use status before publish or after an interruption to see which local crate
versions already exist on the target registry. This is a read-only registry
comparison and does not mutate `.shipper/` state.

EXAMPLES:
    # Check every publishable workspace member:
    shipper status

    # Check one package against the configured registry:
    shipper status --package shipper-core

    # Check the retained evidence and next action for one interrupted run:
    shipper status --durable --format json

    # Watch persisted release progress while publish or resume is running:
    shipper status --watch
")]
    Status {
        /// Watch local `.shipper/` state and events until interrupted.
        ///
        /// Watch mode is read-only and does not poll the registry. It summarizes
        /// `state.json` and `events.jsonl` so operators can see current progress,
        /// the last durable event, and the next scheduled wait/retry/poll.
        #[arg(long)]
        watch: bool,
        /// Interpret authoritative local run evidence without querying a registry.
        #[arg(long, conflicts_with = "watch")]
        durable: bool,
    },
    /// Print environment and auth diagnostics.
    #[command(long_about = "\
Print environment and auth diagnostics.

Checks local tools, registry reachability, authentication signals, workspace
health, and state-directory basics. Run this first when preflight or publish
reports an environment blocker.

EXAMPLES:
    # Inspect local release prerequisites:
    shipper doctor

    # Check a named Cargo registry:
    shipper doctor --registry crates-io
")]
    Doctor,
    /// View detailed event log.
    #[command(long_about = "\
Inspect publish history and standalone preflight audits.

Reads `<state-dir>/events.jsonl` first, then preflight-only logs in filename
order. JSON Lines omit filenames. A standalone audit alone can succeed.
Check the exit status even after output. A damaged log stops inspection
after any earlier complete logs. With `--follow`, wait for the publish
journal and stream only that file.

With an absolute `--state-dir`, read retained evidence without loading Cargo
or workspace configuration. Workspace correlation and rerun permission remain
unverified.

Events are printed in append order within each log, preserving their original
wall-clock timestamps. Timestamps can move backward; they do not define replay
order.

EXAMPLES:
    # Print the current event log:
    shipper inspect-events

    # Read archived events as JSON Lines without a checkout:
    shipper inspect-events --state-dir /archive/run --format json

    # Follow appended events during a release:
    shipper inspect-events --follow
")]
    InspectEvents {
        /// Follow the authoritative events.jsonl and print appended events as they arrive.
        #[arg(long)]
        follow: bool,
    },
    /// View detailed receipt with evidence.
    #[command(long_about = "\
View the end-of-run receipt with evidence.

Reads `<state-dir>/receipt.json` and prints the completed release summary,
package outcomes, git context, environment fingerprint, and captured evidence.

With an absolute `--state-dir`, read retained evidence without loading Cargo
or workspace configuration. Workspace correlation and rerun permission remain
unverified.

EXAMPLES:
    # Print the human-readable release receipt:
    shipper inspect-receipt

    # Read an archived receipt as one JSON document without a checkout:
    shipper inspect-receipt --state-dir /archive/run --format json
")]
    InspectReceipt,
    /// Print CI configuration snippets for various platforms.
    #[command(
        subcommand,
        long_about = "\
Print a ready-to-paste CI configuration snippet for a supported platform.

GitHub Actions output is a YAML step sequence for a fresh, approved publish
and an unconditional upload of hidden Shipper evidence. Insert it under
`jobs.publish.steps` in a complete workflow. Retained execution evidence
requires a separately selected recovery operation; the generated steps
refuse to treat existing state as permission to publish again.

Use a dedicated checkout-relative `--state-dir` such as `.shipper`. Keep
credentials out of it. Paths containing `.git` or `.cargo` directories are
refused. Spaces are supported. The workspace must be at the checkout root.
The snippet uses the checkout's manifest, registry and runtime settings.
See docs/how-to/run-in-ci.md for GitLab, CircleCI and Azure Pipelines.

The output is printed to stdout. Install Shipper and run plan and
`preflight --preflight-only` before the GitHub publish steps. For a complete
workflow and the separately owned Trusted Publishing example, including
`rust-lang/crates-io-auth-action@v1`, see
docs/how-to/run-in-github-actions.md.

EXAMPLES:
    # Save steps outside .github/workflows, then insert under jobs.publish.steps:
    shipper ci github-actions > shipper-release-steps.yml

    # Preview the GitLab CI equivalent:
    shipper ci gitlab
"
    )]
    Ci(CiCommands),
    /// Delete local run evidence after checking directory ownership.
    #[command(long_about = "\
Delete retained run evidence from the state directory and every immediate
subdirectory. Archive the files first. Package and registry filters are
refused. Select the intended directory with `--state-dir`.
For a stopped publish, preserve the evidence and check
`shipper status --durable` before acting.

Removes `state.json`, `events.jsonl`, regular preflight audit logs,
`receipt.json` and `reconciliation.json`. Use `--keep-receipt` to retain
the last two. Any `rehearsal.json` becomes history even with that option.
Archive the journal first. Sparse-index data and guard files stay in place.
An active owner or incomplete process cleanup blocks deletion even with
`--force`. Check for older or foreign writers before overriding a lock record.

EXAMPLES:
    # After archiving an inactive run, retain the receipt and reconciliation:
    shipper clean --keep-receipt

    # Remove the run evidence in a disposable state directory:
    shipper clean --state-dir .shipper-test --format json
")]
    Clean {
        /// Keep receipt.json and reconciliation.json while removing the state and logs.
        #[arg(long)]
        keep_receipt: bool,
    },
    /// Yank a published version or execute a reviewed yank plan.
    #[command(
        long_about = r#"Change registry visibility for new dependency resolutions. Existing lockfiles
and downloaded copies remain usable. There is no confirmation prompt.

Check Cargo's registry mapping in this workspace. Select the matching
`--registry` by name. An API URL cannot redirect Cargo. Plan execution
visits every entry in order. Package filters are refused.

Inspect the registry, versions and reasons and obtain approval before
running either form. Execution supports text only. If it stops, check
the registry and `events.jsonl` before any further action.

EXAMPLES:
    # After approval, contain one version:
    shipper yank --registry crates-io --crate core-lib --version 0.2.0 --reason affected-build

    # After reviewing every entry in a plan-yank JSON file:
    shipper yank --registry crates-io --plan yank-plan.json
"#
    )]
    Yank {
        /// Name of the crate to yank (e.g., `shipper-types`). Required
        /// unless `--plan` is supplied.
        #[arg(long = "crate", value_name = "NAME", conflicts_with = "plan")]
        crate_name: Option<String>,
        /// Version to yank (e.g., `1.2.3`). Required unless `--plan`
        /// is supplied.
        #[arg(
            long,
            id = "yank-version",
            value_name = "VERSION",
            conflicts_with = "plan"
        )]
        version: Option<String>,
        /// Non-sensitive incident reference. Recorded in the event log
        /// and any requested receipt annotation. Required without `--plan`.
        #[arg(long, conflicts_with = "plan")]
        reason: Option<String>,
        /// Also mark the crate's existing receipt entry as compromised.
        /// Only available for a single yank. Conflicts with `--plan`.
        #[arg(long, conflicts_with = "plan")]
        mark_compromised: bool,
        /// **Plan execution mode.** Path to a yank plan JSON
        /// file (the `--format json` output of `shipper plan-yank`).
        /// Walks the plan's entries in order, invoking `cargo yank` for
        /// each. Mutually exclusive with `--crate` / `--version` /
        /// `--reason`.
        #[arg(long, value_name = "PATH")]
        plan: Option<PathBuf>,
    },
    /// Plan containment in reverse dependency order from a receipt.
    #[command(
        long_about = r#"Planning only. Read the receipt and list dependents before dependencies.
By default, include every published version. The numbered text is for human
review. Never execute it as a shell script. Use JSON to save a plan for
`yank --plan`.

Choose a new path. Shell redirection can overwrite a reviewed plan.
Check the exit status and stop on failure, even if a file exists.

Graph mode needs the complete release checkout and matching `--registry`.
Package filters are refused. Check every expected dependent against release
records.
Confirm each version still needs containment. A marker can record an earlier
yank. Reasons appear in the plan and event log. Use a non-sensitive reference.
Execution changes the registry immediately without a confirmation prompt.

EXAMPLES:
    # Use the matching checkout. Save affected versions to a new file:
    shipper plan-yank --registry crates-io --starting-crate top-app --reason affected-build --format json > yank-plan.json

    # Only after review and approval for this registry:
    shipper yank --registry crates-io --plan yank-plan.json
"#
    )]
    PlanYank {
        /// Path to the receipt to derive the plan from. Defaults to
        /// `<state_dir>/receipt.json` when omitted.
        #[arg(long, value_name = "PATH")]
        from_receipt: Option<PathBuf>,
        /// Select every receipt entry with a `compromised_at` marker,
        /// even if its state is Skipped. Conflicts with `--starting-crate`.
        #[arg(long, conflicts_with = "starting_crate")]
        compromised_only: bool,
        /// **Graph mode.** Given a specific broken crate
        /// name, walk the workspace's dependency graph to find every
        /// crate that transitively depends on it, and emit a yank
        /// plan covering only that affected chain.
        /// Resolves the graph from the current workspace's
        /// `Cargo.toml` metadata — the receipt supplies the versions
        /// and Published-state filter.
        #[arg(long, value_name = "CRATE")]
        starting_crate: Option<String>,
        /// Per-entry reason to embed in the yank plan (applied to
        /// every entry). If omitted, each entry's reason falls back
        /// to its receipt-level `compromised_by` field (if set).
        #[arg(long, value_name = "REASON")]
        reason: Option<String>,
    },
    /// Plan successor releases for packages marked compromised.
    #[command(
        long_about = r#"Planning only. Suggest successors in dependency order for all published
versions marked compromised in a receipt. This command makes no manifest
edits, yanks or uploads. Review and implement the changes separately.

EXAMPLES:
    shipper fix-forward --format json
    shipper fix-forward --from-receipt archive/receipt.json
"#
    )]
    FixForward {
        /// Path to the compromised receipt. Defaults to
        /// `<state_dir>/receipt.json` when omitted.
        #[arg(long, value_name = "PATH")]
        from_receipt: Option<PathBuf>,
    },
    /// Generate or execute a receipt-driven remediation plan.
    ///
    /// In `--dry-run` mode, reads a prior `receipt.json`, targets a
    /// specific bad crate version, computes the affected reverse-topological
    /// yank order and publish-directional fix-forward suggestions, then
    /// writes `<state_dir>/remediation-plan.json` for operator review.
    ///
    /// In `--execute-plan` mode, reads a reviewed remediation plan and invokes
    /// only the containment yanks in the recorded order. It does not edit
    /// manifests or publish fix-forward successors.
    #[command(
        name = "remediate",
        long_about = "\
Prepare or execute containment for a compromised version.

`--dry-run` writes `<state-dir>/remediation-plan.json` for review, including
suggested successors. It makes no registry changes. Use the complete release
checkout and the receipt's `--registry`. Check the version and every affected
dependent against the incident record. The reason is redacted in the plan.

Copy any plan you need before another dry run. Shipper saves the new file
before printing it. If the command fails, stop and check which receipt,
crate and version the file describes.

`--execute-plan` runs the recorded yanks only, with no confirmation prompt.
Verify Cargo's registry mapping. Use the same workspace, state directory,
plan path and single `--registry`. Package filters are refused.
Execution is text only. A stopped attempt can already have changed the
registry. Reconcile the journal and remote state before acting again.
Neither mode edits manifests or publishes a successor.

EXAMPLES:
    shipper remediate --dry-run --registry crates-io --crate core-lib --target-version 0.2.0 --reason affected-build --format json

    # After approval of this exact file and target:
    shipper remediate --execute-plan .shipper/remediation-plan.json --registry crates-io
"
    )]
    Remediate {
        /// Path to the receipt to derive the remediation plan from. Defaults
        /// to `<state_dir>/receipt.json` when omitted.
        #[arg(long, value_name = "PATH", conflicts_with = "execute_plan")]
        from_receipt: Option<PathBuf>,
        /// Bad crate name to contain and fix-forward.
        #[arg(
            long = "crate",
            value_name = "NAME",
            required_unless_present = "execute_plan",
            conflicts_with = "execute_plan"
        )]
        crate_name: Option<String>,
        /// Bad crate version in the source receipt.
        #[arg(
            long = "target-version",
            value_name = "VERSION",
            required_unless_present = "execute_plan",
            conflicts_with = "execute_plan"
        )]
        target_version: Option<String>,
        /// Incident reference. Redacted in the artifact and events.
        #[arg(
            long,
            value_name = "REASON",
            required_unless_present = "execute_plan",
            conflicts_with = "execute_plan"
        )]
        reason: Option<String>,
        /// Generate a review artifact without executing yanks, editing
        /// manifests or publishing successors. Conflicts with `--execute-plan`.
        #[arg(long, conflicts_with = "execute_plan")]
        dry_run: bool,
        /// Execute a reviewed remediation plan artifact. Runs only the
        /// recorded containment yanks and halts on the first failed yank.
        #[arg(long = "execute-plan", value_name = "PATH")]
        execute_plan: Option<PathBuf>,
    },
    /// Configuration file management.
    #[command(
        subcommand,
        long_about = "\
Create and check the `.shipper.toml` configuration file.

Config values set defaults for policy, verification, readiness, retry,
locking, and registry selection; CLI flags always override them. Both
subcommands work on a file path and do not need a loadable workspace.

EXAMPLES:
    # Create and validate the default file in an empty directory.
    shipper config init
    shipper config validate

    # Or choose an unused path in an existing directory.
    shipper config init --output release.toml
    shipper config validate --path release.toml
"
    )]
    Config(ConfigCommands),
    /// Generate shell completion scripts for the specified shell.
    #[command(long_about = "\
Generate a shell completion script on stdout.

Choose bash, elvish, fish, powershell or zsh. No workspace is needed.
Shipper writes the script to stdout. Use a new file and check the exit
status before installing it. A failed write can leave a partial script.

EXAMPLES:
    # Run in an empty directory with the matching shell installed.
    shipper completion bash > shipper.bash && bash -n shipper.bash
    shipper completion zsh > _shipper && zsh -n _shipper
")]
    Completion {
        /// Shell to generate completions for.
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Subcommand, Debug)]
enum CiCommands {
    /// Print fresh-publish GitHub Actions steps for jobs.publish.steps.
    #[command(name = "github-actions")]
    GitHubActions,
    /// Print GitLab CI workflow snippet.
    #[command(name = "gitlab")]
    GitLab,
    /// Print CircleCI workflow snippet.
    #[command(name = "circleci")]
    CircleCI,
    /// Print Azure DevOps pipeline snippet.
    #[command(name = "azure-devops")]
    AzureDevOps,
}

#[derive(Subcommand, Debug, Clone)]
enum ConfigCommands {
    /// Create a configuration file at a new path. Existing files are preserved.
    #[command(after_help = "Example: shipper config init -o release.toml")]
    Init {
        /// New file path in an existing directory. Existing files are preserved
        #[arg(short, long, default_value = ".shipper.toml")]
        output: PathBuf,
    },
    /// Validate a configuration file without publishing.
    #[command(after_help = "Example: shipper config validate -p release.toml")]
    Validate {
        /// Path to the configuration file to validate (default: .shipper.toml)
        #[arg(short, long, default_value = ".shipper.toml")]
        path: PathBuf,
    },
}

struct CliReporter {
    quiet: bool,
    suppress_errors: bool,
    /// Optional progress handle installed during `publish`/`resume` so
    /// [`CliReporter::retry_wait`] can render a live countdown via the
    /// existing `ProgressReporter::retry_countdown`. When `None`, retries
    /// fall through to the default `Reporter::retry_wait` behavior (warn +
    /// sleep), matching subcommands that don't own a progress bar.
    progress: Option<ProgressReporter>,
    package_positions: BTreeMap<String, usize>,
}

impl CliReporter {
    fn new(quiet: bool, suppress_errors: bool) -> Self {
        Self {
            quiet,
            suppress_errors,
            progress: None,
            package_positions: BTreeMap::new(),
        }
    }

    fn install_progress(
        &mut self,
        progress: ProgressReporter,
        package_positions: BTreeMap<String, usize>,
    ) {
        self.progress = Some(progress);
        self.package_positions = package_positions;
    }

    fn take_progress(&mut self) -> Option<ProgressReporter> {
        self.package_positions.clear();
        self.progress.take()
    }
}

impl Reporter for CliReporter {
    fn suppress_webhook_warnings(&self) -> bool {
        self.suppress_errors
    }

    fn info(&mut self, msg: &str) {
        if !self.quiet {
            let _ = writeln!(std::io::stderr().lock(), "[info] {msg}");
        }
    }

    fn warn(&mut self, msg: &str) {
        if !self.quiet {
            let _ = writeln!(std::io::stderr().lock(), "[warn] {msg}");
        }
    }

    fn error(&mut self, msg: &str) {
        if !self.suppress_errors {
            let _ = writeln!(std::io::stderr().lock(), "[error] {msg}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn retry_wait(
        &mut self,
        pkg_name: &str,
        pkg_version: &str,
        attempt: u32,
        max_attempts: u32,
        delay: std::time::Duration,
        reason: shipper_core::types::ErrorClass,
        message: &str,
    ) {
        // If a progress handle is installed (publish/resume flow), route the
        // retry narration through it so TTY mode gets a live countdown and
        // non-TTY mode gets a single line. Otherwise fall back to the
        // default trait impl so callers without a progress bar still see the
        // original warn-line behavior.
        if let Some(progress) = &mut self.progress {
            if let Some(index) = self
                .package_positions
                .get(&format!("{pkg_name}@{pkg_version}"))
            {
                progress.set_package(*index, pkg_name, pkg_version);
            }
            progress.retry_countdown(
                pkg_name,
                pkg_version,
                attempt,
                max_attempts,
                delay,
                &format!("{reason:?}"),
                message,
            );
        } else if !self.quiet {
            let _ = writeln!(
                std::io::stderr().lock(),
                "[warn] {pkg_name}@{pkg_version}: {message} ({reason:?}); next attempt in {} (attempt {}/{})",
                awhile::format_duration(delay),
                attempt.saturating_add(1),
                max_attempts,
            );
            std::thread::sleep(delay);
        } else {
            std::thread::sleep(delay);
        }
    }
}

/// Format a top-level error for the operator-facing format.
///
/// Centralized here so the `shipper` and `shipper-cli` binaries cannot
/// diverge. Returns the anyhow error in the readable multi-line form —
/// `Error: <outer>` followed by a blank line and a `Caused by:` section
/// enumerating each cause. Do **not** use `{e:#}` (alternate `Display`): that
/// flattens the chain into a single line joined by `: `, hiding the cause
/// structure. See `report_error_format` test for the contract this preserves.
pub fn format_error(error: &anyhow::Error) -> String {
    format!("Error: {error:?}")
}

#[derive(Debug)]
struct PublishEarlyError {
    format: String,
    category: &'static str,
    summary: &'static str,
    rendered_error: String,
    safe_to_rerun: PublishEarlySafeRerun,
    next_action: OperatorAction,
    evidence: Vec<String>,
}

const CLEANUP_INCOMPLETE_REASON: &str = "cleanup of a prior Cargo publish process could not be confirmed; another upload is not authorized";

fn cleanup_incomplete_action() -> OperatorAction {
    OperatorAction::posture(
        ActionKind::StopAndInvestigate,
        "preserve retained evidence and investigate the prior Cargo process; no new upload is authorized from this state directory",
    )
}

#[derive(Debug, Clone, Copy)]
enum ExecutionCommand {
    Publish,
    Resume,
}

#[derive(Debug)]
struct StoppedExecutionError {
    // Only a verified controlled stop can authorize another resume.
    verified_resume: bool,
    category: &'static str,
    summary: &'static str,
    next_action: OperatorAction,
    format: String,
    command: ExecutionCommand,
    rendered_error: String,
    evidence: Vec<String>,
}

impl std::fmt::Display for StoppedExecutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.summary)
    }
}

impl std::error::Error for StoppedExecutionError {}

#[derive(Serialize)]
struct StoppedExecutionReport<'a> {
    schema_version: &'static str,
    command: &'static str,
    status: &'static str,
    category: &'static str,
    summary: &'static str,
    detail: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    safe_to_rerun: Option<PublishEarlySafeRerun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    safe_to_resume: Option<ResumeSafeToResume>,
    next_action: &'a OperatorAction,
    evidence: &'a [String],
}

impl StoppedExecutionError {
    fn report(&self) -> StoppedExecutionReport<'_> {
        let (schema_version, command, safe_to_rerun, safe_to_resume) = match self.command {
            ExecutionCommand::Publish => (
                "shipper.publish.error.v1",
                "publish",
                Some(PublishEarlySafeRerun {
                    value: Some(false),
                    reason: self.summary,
                }),
                None,
            ),
            ExecutionCommand::Resume => (
                "shipper.resume.error.v1",
                "resume",
                None,
                Some(ResumeSafeToResume {
                    value: self.verified_resume,
                    reason: self.summary.to_string(),
                }),
            ),
        };
        StoppedExecutionReport {
            schema_version,
            command,
            status: "failed",
            category: self.category,
            summary: self.summary,
            detail: &self.rendered_error,
            safe_to_rerun,
            safe_to_resume,
            next_action: &self.next_action,
            evidence: &self.evidence,
        }
    }
}

fn mark_cleanup_incomplete_error(
    error: anyhow::Error,
    format: &str,
    command: ExecutionCommand,
    evidence_state_dir: &Path,
) -> anyhow::Error {
    StoppedExecutionError {
        verified_resume: false,
        category: "cleanup_incomplete",
        summary: CLEANUP_INCOMPLETE_REASON,
        next_action: cleanup_incomplete_action(),
        format: format.to_string(),
        command,
        rendered_error: shipper_output_sanitizer::redact_sensitive(&format_error(&error))
            .trim_end()
            .to_string(),
        evidence: still_unknown_evidence(evidence_state_dir, true),
    }
    .into()
}

fn check_batch_evidence(
    targets: &[plan::PlannedWorkspace],
    opts: &RuntimeOptions,
    format: &str,
    command: ExecutionCommand,
) -> Result<BTreeSet<String>> {
    let mut retained = BTreeSet::new();
    let mut silent = CliReporter::new(true, true);
    let mut first_error = None;
    for target in targets {
        let name = &target.plan.registry.name;
        let state_dir = shipper_core::runtime::execution::resolve_state_dir(
            &target.workspace_root,
            &opts.state_dir.join(name),
        );
        let error = match shipper_core::cli_bridge::precheck_batch_target(
            target,
            opts,
            &state_dir,
            &mut silent,
        ) {
            Ok(has_state) => {
                if has_state {
                    retained.insert(name.clone());
                }
                continue;
            }
            Err(error) => error,
        };
        let error = error.context(format!("checking evidence for registry '{name}'"));
        // A cleanup hold in any directory outranks ordinary proof failures
        // regardless of the order in which the operator listed the targets.
        if matches!(
            engine::classify_publish_stop(&error),
            Some(engine::PublishStopClassification::CleanupIncomplete)
        ) {
            return Err(mark_cleanup_incomplete_error(
                error, format, command, &state_dir,
            ));
        }
        first_error.get_or_insert((error, state_dir));
    }
    let Some((error, state_dir)) = first_error else {
        return Ok(retained);
    };
    if shipper_core::cli_bridge::is_rehearsal_gate_error(&error) {
        return Err(mark_rehearsal_gate_error(
            error, format, command, &state_dir,
        ));
    }
    Err(StoppedExecutionError {
        verified_resume: false,
        category: "state_conflict",
        summary: "cannot inspect retained publication evidence for this target",
        next_action: OperatorAction::posture(
            ActionKind::StopAndInvestigate,
            "preserve the target directory and check its state, journal and reconciliation evidence before continuing",
        ),
        format: format.to_owned(),
        command,
        rendered_error: shipper_output_sanitizer::redact_sensitive(&format_error(&error))
            .trim_end().to_string(),
        evidence: still_unknown_evidence(&state_dir, true),
    }.into())
}

fn mark_rehearsal_gate_error(
    error: anyhow::Error,
    format: &str,
    command: ExecutionCommand,
    evidence_state_dir: &Path,
) -> anyhow::Error {
    let evidence = [
        shipper_core::state::rehearsal::rehearsal_path(evidence_state_dir),
        shipper_core::state::events::events_path(evidence_state_dir),
    ]
    .into_iter()
    .filter(|path| path.is_file())
    .map(|path| path.display().to_string())
    .collect();
    StoppedExecutionError {
        verified_resume: false,
        category: "state_conflict",
        summary: "the required rehearsal could not be verified for this target",
        next_action: OperatorAction::posture(
            ActionKind::InspectEvents,
            "preserve rehearsal.json and events.jsonl. Check the plan, staging registry and recorded results before any further uploads",
        ),
        format: format.to_owned(),
        command,
        rendered_error: shipper_output_sanitizer::redact_sensitive(&format_error(&error))
            .trim_end()
            .to_string(),
        evidence,
    }
    .into()
}

#[derive(Debug)]
struct ResumeRetryBudgetError {
    format: String,
    rendered_error: String,
    package: String,
    current_attempts: u32,
    requested_max_attempts: u32,
    minimum_max_attempts: Option<u32>,
    safe_to_resume: ResumeSafeToResume,
    next_action: OperatorAction,
    evidence: Vec<String>,
}

impl std::fmt::Display for ResumeRetryBudgetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the requested cumulative retry ceiling cannot permit another attempt")
    }
}

impl std::error::Error for ResumeRetryBudgetError {}

#[derive(Serialize)]
struct ResumeRetryBudgetReport<'a> {
    schema_version: &'static str,
    command: &'static str,
    status: &'static str,
    category: &'static str,
    summary: &'static str,
    package: &'a str,
    current_attempts: u32,
    requested_max_attempts: u32,
    minimum_max_attempts: Option<u32>,
    safe_to_resume: ResumeSafeToResume,
    next_action: &'a OperatorAction,
    evidence: Vec<String>,
}

impl std::fmt::Display for PublishEarlyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.summary)
    }
}

impl std::error::Error for PublishEarlyError {}

#[derive(Serialize)]
struct PublishEarlyErrorReport<'a> {
    schema_version: &'static str,
    command: &'static str,
    status: &'static str,
    category: &'a str,
    summary: &'a str,
    safe_to_rerun: PublishEarlySafeRerun,
    next_action: &'a OperatorAction,
    evidence: Vec<String>,
}

#[derive(Debug, Serialize)]
struct PublishEarlySafeRerun {
    value: Option<bool>,
    reason: &'static str,
}

fn classify_publish_early_error(error: &anyhow::Error) -> (&'static str, &'static str, ActionKind) {
    let normalized = error
        .chain()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    if normalized.contains("manifest")
        || normalized.contains("cargo metadata")
        || normalized.contains("release plan")
    {
        (
            "invalid_manifest",
            "the publish plan could not be built",
            ActionKind::ResolveBlockers,
        )
    } else if normalized.contains("dirty") || normalized.contains("git repository") {
        (
            "workspace_not_ready",
            "the workspace is not ready for publication",
            ActionKind::ResolveBlockers,
        )
    } else if normalized.contains("ownership")
        || normalized.contains("token")
        || normalized.contains("authoriz")
    {
        (
            "authentication_required",
            "publish authorization could not be proven",
            ActionKind::ResolveBlockers,
        )
    } else if normalized.contains("lock") || normalized.contains("plan_id") {
        (
            "state_conflict",
            "durable publish state conflicts with this invocation",
            ActionKind::ResolveBlockers,
        )
    } else if normalized.contains("registry")
        || normalized.contains("connect")
        || normalized.contains("request failed")
    {
        (
            "registry_unreachable",
            "registry availability could not be proven",
            ActionKind::StopAndInvestigate,
        )
    } else {
        (
            "publish_failed",
            "publish stopped before a receipt was finalized",
            ActionKind::StopAndInvestigate,
        )
    }
}

fn mark_publish_early_error(
    error: anyhow::Error,
    format: &str,
    classification: (&'static str, &'static str, ActionKind),
) -> anyhow::Error {
    mark_publish_early_error_with_next_action(
        error,
        format,
        classification,
        "resolve the reported failure before deciding whether to run publish again",
    )
}

fn still_unknown_evidence(state_dir: &Path, reconciliation_written: bool) -> Vec<String> {
    let events_path = shipper_core::state::events::events_path(state_dir);
    let mut paths = vec![
        state_dir.join(shipper_core::state::execution_state::STATE_FILE),
        events_path,
    ];
    if reconciliation_written {
        paths.push(shipper_core::state::execution_state::reconciliation_path(
            state_dir,
        ));
    }
    paths
        .into_iter()
        .filter(|path| path.is_file())
        .map(|path| path.display().to_string())
        .collect()
}

fn mark_recoverable_publish_stop(
    error: anyhow::Error,
    format: &str,
    evidence_state_dir: &Path,
    evidence_consistent: bool,
) -> anyhow::Error {
    let reconciliation_written =
        shipper_core::state::execution_state::reconciliation_path(evidence_state_dir).is_file();
    let evidence = still_unknown_evidence(evidence_state_dir, reconciliation_written);
    let error = error.context(if evidence_consistent {
        "publish stopped after registry truth proved the package absent and the retry budget was exhausted; retained evidence authorizes a controlled resume"
    } else {
        "publish stopped after registry truth proved the package absent, but retained recovery evidence is missing or inconsistent; recovery is not authorized"
    });
    let rendered_error = shipper_output_sanitizer::redact_sensitive(&format_error(&error))
        .trim_end()
        .to_string();
    PublishEarlyError {
        format: format.to_string(),
        category: "recoverable_stop",
        summary: "registry truth confirmed NotPublished after the retry budget was exhausted",
        rendered_error,
        safe_to_rerun: PublishEarlySafeRerun {
            value: Some(false),
            reason: if evidence_consistent {
                "do not rerun publish; retained evidence authorizes controlled resume"
            } else {
                "retained recovery evidence is missing or inconsistent, so recovery safety is not proven"
            },
        },
        next_action: OperatorAction::posture(
            if evidence_consistent {
                ActionKind::Resume
            } else {
                ActionKind::InspectEvents
            },
            if evidence_consistent {
                "resume only with the same plan, registry, workspace, state directory and readiness settings"
            } else {
                "inspect retained events, state, and reconciliation evidence; do not resume while evidence is missing or inconsistent"
            },
        ),
        evidence,
    }
    .into()
}

fn precheck_method(error: &anyhow::Error) -> Option<&'static str> {
    use shipper_core::config::ReadinessMethod;
    let method = match engine::inconclusive_precheck_method(error)? {
        ReadinessMethod::Index => "index",
        ReadinessMethod::Both => "both",
        ReadinessMethod::Api => "api",
    };
    Some(method)
}

fn recovery_hint(error: &anyhow::Error, guidance: &str) -> String {
    let mut hint = guidance.to_owned();
    if let Some(method) = precheck_method(error) {
        hint.push_str(&format!(
            " Registry visibility was inconclusive before upload with --readiness-method {method}."
        ));
    }
    hint
}

const FAILED_STOP_RECOVERY: &str = "Stop and inspect the retained state, events and reconciliation. The stop evidence could not be verified or saved. Do not retry until the evidence is consistent.";

fn inconclusive_precheck_hint(error: &anyhow::Error) -> Option<String> {
    let method = precheck_method(error)?;
    let sources = if method == "api" {
        "registry access"
    } else {
        "registry access and any enabled index checks"
    };
    Some(format!(
        "inspect retained events and restore {sources} before retrying. \
         Keep the same registry, state directory and readiness settings including --readiness-method {method} on resume"
    ))
}

const INTERRUPTED_RECOVERY: &str = "Preserve and inspect retained evidence. If resumable, use a fresh invocation with the same plan, registry, workspace, state directory and readiness settings. Each ambiguous package is reconciled before retrying its upload.";

fn invalid_evidence_error(
    error: anyhow::Error,
    format: &str,
    command: ExecutionCommand,
    evidence_state_dir: &Path,
) -> anyhow::Error {
    StoppedExecutionError {
        verified_resume: false,
        category: "state_conflict",
        summary: "the publication directory or a retained file cannot be used",
        next_action: OperatorAction::posture(
            ActionKind::StopAndInvestigate,
            "preserve the directory and restore the original path and regular files from the matching run before continuing",
        ),
        format: format.to_owned(),
        command,
        rendered_error: shipper_output_sanitizer::redact_sensitive(&format_error(&error))
            .trim_end()
            .to_string(),
        evidence: still_unknown_evidence(evidence_state_dir, false),
    }
    .into()
}

fn mark_publish_engine_error(
    error: anyhow::Error,
    format: &str,
    evidence_state_dir: &Path,
) -> anyhow::Error {
    // A cleanup hold can be wrapped in the admission marker. Its more precise
    // stop posture must survive that context and every generic error hint.
    if matches!(
        engine::classify_publish_stop(&error),
        Some(engine::PublishStopClassification::CleanupIncomplete)
    ) {
        return mark_cleanup_incomplete_error(
            error,
            format,
            ExecutionCommand::Publish,
            evidence_state_dir,
        );
    }
    if shipper_core::cli_bridge::is_invalid_evidence_entry(&error) {
        return invalid_evidence_error(
            error,
            format,
            ExecutionCommand::Publish,
            evidence_state_dir,
        );
    }
    if shipper_core::cli_bridge::is_rehearsal_gate_error(&error) {
        return mark_rehearsal_gate_error(
            error,
            format,
            ExecutionCommand::Publish,
            evidence_state_dir,
        );
    }
    if engine::is_publish_admission_error(&error) {
        let rendered_error = shipper_output_sanitizer::redact_sensitive(&format_error(&error))
            .trim_end()
            .to_string();
        return PublishEarlyError {
            format: format.to_string(),
            category: "state_conflict",
            summary: "publish admission conflicts with retained state or invocation ownership",
            rendered_error,
            safe_to_rerun: PublishEarlySafeRerun {
                value: Some(false),
                reason: "the admission conflict must be resolved before publication can proceed",
            },
            next_action: OperatorAction::posture(
                ActionKind::InspectEvents,
                "inspect the lock and retained state, events, and reconciliation evidence before retrying; preserve that evidence until the conflict is resolved",
            ),
            evidence: still_unknown_evidence(evidence_state_dir, true),
        }
        .into();
    }
    if engine::is_stop_evidence_failure(&error) {
        let interrupted = matches!(
            engine::classify_publish_stop(&error),
            Some(engine::PublishStopClassification::Interrupted)
        );
        return PublishEarlyError {
            format: format.to_string(),
            category: if interrupted {
                "interrupted"
            } else {
                "state_conflict"
            },
            summary: "publication stopped and recovery evidence could not be preserved",
            rendered_error: shipper_output_sanitizer::redact_sensitive(&format_error(&error)),
            safe_to_rerun: PublishEarlySafeRerun {
                value: Some(false),
                reason: "recovery evidence is unproven",
            },
            next_action: OperatorAction::posture(
                ActionKind::InspectEvents,
                recovery_hint(&error, FAILED_STOP_RECOVERY),
            ),
            evidence: still_unknown_evidence(evidence_state_dir, true),
        }
        .into();
    }
    let Some(stop) = engine::classify_publish_stop(&error) else {
        if let Some(hint) = inconclusive_precheck_hint(&error) {
            return mark_publish_early_error_with_next_action(
                error,
                format,
                (
                    "registry_unreachable",
                    "registry visibility is inconclusive before upload",
                    ActionKind::StopAndInvestigate,
                ),
                &hint,
            );
        }
        let classification = classify_publish_early_error(&error);
        return mark_publish_early_error(
            error.context(publish_failure_hint(evidence_state_dir)),
            format,
            classification,
        );
    };
    match stop {
        engine::PublishStopClassification::Interrupted => {
            PublishEarlyError {
                format: format.to_string(),
                category: "interrupted",
                summary: "publication stopped after a termination request",
                rendered_error: shipper_output_sanitizer::redact_sensitive(&format_error(&error)),
                safe_to_rerun: PublishEarlySafeRerun {
                    value: Some(false),
                    reason: "the current process is stopping; retained evidence must be preserved for a fresh invocation",
                },
                next_action: OperatorAction::posture(ActionKind::InspectEvents, recovery_hint(&error, INTERRUPTED_RECOVERY)),
                evidence: still_unknown_evidence(evidence_state_dir, false),
            }.into()
        }
        engine::PublishStopClassification::StillUnknown {
            reconciliation_written,
        } => {
            let evidence = still_unknown_evidence(evidence_state_dir, reconciliation_written);
            let error = error.context(
                "publish stopped because registry truth remains unknown; inspect the retained reconciliation evidence before any retry",
            );
            let rendered_error = shipper_output_sanitizer::redact_sensitive(&format_error(&error))
                .trim_end()
                .to_string();
            PublishEarlyError {
                format: format.to_string(),
                category: "ambiguous",
                summary: "registry truth remains unknown after an ambiguous publish attempt",
                rendered_error,
                safe_to_rerun: PublishEarlySafeRerun {
                    value: Some(false),
                    reason: "persisted reconciliation evidence does not prove that another upload is safe",
                },
                next_action: OperatorAction::posture(
                    ActionKind::Reconcile,
                    "inspect the retained reconciliation and event evidence before any retry",
                ),
                evidence,
            }
            .into()
        }
        engine::PublishStopClassification::RecoverableNotPublished {
            evidence_consistent,
        } => mark_recoverable_publish_stop(error, format, evidence_state_dir, evidence_consistent),
        engine::PublishStopClassification::CleanupIncomplete => mark_cleanup_incomplete_error(
            error,
            format,
            ExecutionCommand::Publish,
            evidence_state_dir,
        ),
    }
}

fn mark_resume_engine_error(
    error: anyhow::Error,
    format: &str,
    evidence_state_dir: &Path,
    multi_target: Option<&str>,
) -> anyhow::Error {
    if shipper_core::cli_bridge::is_invalid_evidence_entry(&error) {
        return invalid_evidence_error(error, format, ExecutionCommand::Resume, evidence_state_dir);
    }
    if shipper_core::cli_bridge::is_rehearsal_gate_error(&error) {
        return mark_rehearsal_gate_error(
            error,
            format,
            ExecutionCommand::Resume,
            evidence_state_dir,
        );
    }
    // A resume failure may follow an acknowledged upload. Limit the claim
    // to this invocation and direct operators to the retained evidence.
    let stop = engine::classify_publish_stop(&error);
    let verified_resume = matches!(
        stop,
        Some(engine::PublishStopClassification::RecoverableNotPublished {
            evidence_consistent: true
        })
    ) && !engine::is_stop_evidence_failure(&error);
    // An older report or even a directory can survive a failed write.
    // Only the engine can attribute reconciliation to the current stop.
    let reconciliation_written = verified_resume
        || matches!(
            stop,
            Some(engine::PublishStopClassification::StillUnknown {
                reconciliation_written: true
            })
        );
    let stopped = |error: anyhow::Error, category, summary, next_action| {
        StoppedExecutionError {
            verified_resume,
            category,
            summary,
            next_action,
            format: format.to_owned(),
            command: ExecutionCommand::Resume,
            rendered_error: shipper_output_sanitizer::redact_sensitive(&format_error(&error))
                .trim_end()
                .to_string(),
            evidence: still_unknown_evidence(evidence_state_dir, reconciliation_written),
        }
        .into()
    };
    if shipper_core::cli_bridge::is_empty_resume(&error) {
        let (detail, next_action) = if let Some(registry) = multi_target {
            (
                anyhow::anyhow!(
                    "no publish state for registry '{registry}' in {}. Other targets may have published.",
                    evidence_state_dir.display()
                ),
                OperatorAction::posture(
                    ActionKind::StopAndInvestigate,
                    "Preserve each directory and run `shipper status --durable` separately with \
                     each registry's `--state-dir` and a single-registry `--config` matching its \
                     name, API, index and policy before continuing.",
                ),
            )
        } else {
            (
                anyhow::anyhow!(
                    "nothing to resume: no publish state at {}",
                    shipper_core::state::execution_state::state_path(evidence_state_dir).display()
                ),
                OperatorAction::posture(
                    ActionKind::Plan,
                    "Check the workspace, registry and state directory. Restore any prior evidence. \
                     For a new release, run `shipper plan` and review preflight. \
                     Only run `shipper publish` with explicit release approval.",
                ),
            )
        };
        return stopped(
            detail,
            "no_state",
            "no retained run was found for this target",
            next_action,
        );
    }
    if matches!(
        stop,
        Some(engine::PublishStopClassification::CleanupIncomplete)
    ) {
        return mark_cleanup_incomplete_error(
            error,
            format,
            ExecutionCommand::Resume,
            evidence_state_dir,
        );
    }
    if engine::is_stop_evidence_failure(&error) {
        let hint = recovery_hint(&error, FAILED_STOP_RECOVERY);
        return stopped(
            error,
            "state_conflict",
            "resume stopped without reliable recovery evidence",
            OperatorAction::posture(ActionKind::InspectEvents, hint),
        );
    }
    if matches!(stop, Some(engine::PublishStopClassification::Interrupted)) {
        let hint = recovery_hint(&error, INTERRUPTED_RECOVERY);
        return stopped(
            error,
            "interrupted",
            "resume was interrupted",
            OperatorAction::posture(ActionKind::InspectEvents, hint),
        );
    }
    if let Some(engine::PublishStopClassification::RecoverableNotPublished {
        evidence_consistent,
    }) = stop
    {
        let (summary, action) = if evidence_consistent {
            (
                "registry confirmed the package absent and retained evidence permits a controlled resume",
                OperatorAction::posture(
                    ActionKind::Resume,
                    "review a higher cumulative --max-attempts ceiling before resuming with the same plan, registry, workspace, state directory and readiness settings",
                ),
            )
        } else {
            (
                "registry confirmed the package absent but recovery evidence is missing or inconsistent",
                OperatorAction::posture(
                    ActionKind::InspectEvents,
                    "inspect the retained state, events and reconciliation before considering another resume",
                ),
            )
        };
        return stopped(error, "recoverable_stop", summary, action);
    }
    let Some(budget) = engine::classify_resume_retry_budget(&error) else {
        if engine::is_publish_admission_error(&error) {
            return stopped(
                error.context("resume was refused before changing retained evidence or dispatching a publish attempt"),
                "state_conflict",
                "resume conflicts with retained evidence or invocation ownership",
                OperatorAction::posture(
                    ActionKind::InspectEvents,
                    "preserve the directory and inspect the lock, state, events and reconciliation evidence before retrying",
                ),
            );
        }
        if let Some(hint) = inconclusive_precheck_hint(&error) {
            return stopped(
                error,
                "registry_unreachable",
                "registry visibility is inconclusive before upload",
                OperatorAction::posture(ActionKind::StopAndInvestigate, hint),
            );
        }
        if matches!(
            stop,
            Some(engine::PublishStopClassification::StillUnknown { .. })
        ) {
            return stopped(
                error,
                "ambiguous",
                "the registry outcome is still unknown",
                OperatorAction::posture(
                    ActionKind::Reconcile,
                    "restore registry access and inspect retained events and reconciliation evidence before any retry",
                ),
            );
        }
        return stopped(
            error.context(resume_failure_hint(evidence_state_dir)),
            "resume_failed",
            "the failed invocation cannot establish that another resume is safe",
            OperatorAction::posture(
                ActionKind::StopAndInvestigate,
                "preserve the run, check `shipper status --durable` and verify registry visibility before continuing",
            ),
        );
    };
    let evidence = still_unknown_evidence(evidence_state_dir, true);
    let (safe_to_resume, next_action, next_action_reason) = match budget.minimum_max_attempts {
        Some(minimum) => (
            true,
            ActionKind::Resume,
            format!(
                "retry ceilings are cumulative; rerun resume with --max-attempts {minimum} or greater while preserving the same plan, registry, workspace, state directory and readiness settings"
            ),
        ),
        None => (
            false,
            ActionKind::StopAndInvestigate,
            "the cumulative attempt count cannot be increased within the supported range; inspect retained evidence before acting".to_string(),
        ),
    };
    let error = error.context(
        "resume was rejected before changing retained evidence or dispatching a publish attempt",
    );
    let rendered_error = shipper_output_sanitizer::redact_sensitive(&format_error(&error))
        .trim_end()
        .to_string();
    ResumeRetryBudgetError {
        format: format.to_string(),
        rendered_error,
        package: budget.package,
        current_attempts: budget.current_attempts,
        requested_max_attempts: budget.requested_max_attempts,
        minimum_max_attempts: budget.minimum_max_attempts,
        safe_to_resume: ResumeSafeToResume {
            value: safe_to_resume,
            reason: if safe_to_resume {
                "the rejected command did not consume or change the retained controlled-stop authorization".to_string()
            } else {
                "retained evidence is coherent, but no larger supported retry ceiling can authorize another attempt".to_string()
            },
        },
        next_action: OperatorAction::posture(next_action, next_action_reason),
        evidence,
    }
    .into()
}

fn mark_publish_early_error_with_next_action(
    error: anyhow::Error,
    format: &str,
    classification: (&'static str, &'static str, ActionKind),
    next_action_reason: &str,
) -> anyhow::Error {
    let rendered_error = shipper_output_sanitizer::redact_sensitive(&format_error(&error))
        .trim_end()
        .to_string();
    let (category, summary, action) = classification;

    PublishEarlyError {
        format: format.to_string(),
        category,
        summary,
        rendered_error,
        safe_to_rerun: PublishEarlySafeRerun {
            value: None,
            reason: "no completed receipt exists to prove a safe rerun",
        },
        next_action: OperatorAction::posture(action, next_action_reason),
        evidence: Vec::new(),
    }
    .into()
}

/// Render a top-level error to stderr via [`format_error`].
pub fn report_error(error: &anyhow::Error) {
    // A pipe can carry both streams. Preserve the original exit status
    // even when the consumer has also closed stderr.
    let _ = write_error(&mut std::io::stderr().lock(), error);
}

fn write_error(out: &mut impl Write, error: &anyhow::Error) -> std::io::Result<()> {
    if let Some(stopped) = error.downcast_ref::<StoppedExecutionError>() {
        let report = stopped.report();
        if stopped.format == "json" {
            match serde_json::to_string_pretty(&report) {
                Ok(json) => writeln!(out, "{json}")?,
                Err(_) => writeln!(out, "{}", stopped.rendered_error)?,
            }
            return Ok(());
        }
        writeln!(out, "{}", stopped.rendered_error)?;
        writeln!(out)?;
        writeln!(out, "Result: failed — {}", report.summary)?;
        let action = match stopped.command {
            ExecutionCommand::Publish => "rerun",
            ExecutionCommand::Resume => "resume",
        };
        let answer = if report
            .safe_to_resume
            .as_ref()
            .is_some_and(|safe| safe.value)
        {
            "yes"
        } else {
            "no"
        };
        writeln!(out, "Safe to {action}: {answer} — {}", report.summary)?;
        writeln!(out, "Next: {}", report.next_action.reason)?;
        if !report.evidence.is_empty() {
            writeln!(out, "Evidence: {}", report.evidence.join(", "))?;
        }
        return Ok(());
    }
    if let Some(resume_error) = error.downcast_ref::<ResumeRetryBudgetError>() {
        if resume_error.format == "json" {
            let report = ResumeRetryBudgetReport {
                schema_version: "shipper.resume.error.v1",
                command: "resume",
                status: "failed",
                category: "retry_budget_exhausted",
                summary: "the requested cumulative retry ceiling cannot permit another attempt",
                package: &resume_error.package,
                current_attempts: resume_error.current_attempts,
                requested_max_attempts: resume_error.requested_max_attempts,
                minimum_max_attempts: resume_error.minimum_max_attempts,
                safe_to_resume: ResumeSafeToResume {
                    value: resume_error.safe_to_resume.value,
                    reason: resume_error.safe_to_resume.reason.clone(),
                },
                next_action: &resume_error.next_action,
                evidence: resume_error.evidence.clone(),
            };
            match serde_json::to_string_pretty(&report) {
                Ok(json) => writeln!(out, "{json}")?,
                Err(_) => writeln!(out, "{}", resume_error.rendered_error)?,
            }
            return Ok(());
        }

        writeln!(out, "{}", resume_error.rendered_error)?;
        writeln!(out)?;
        writeln!(
            out,
            "Result: failed — the requested cumulative retry ceiling cannot permit another attempt"
        )?;
        let safe_to_resume = if resume_error.safe_to_resume.value {
            "yes"
        } else {
            "no"
        };
        writeln!(
            out,
            "Safe to resume: {safe_to_resume} — {}",
            resume_error.safe_to_resume.reason
        )?;
        writeln!(out, "Next: {}", resume_error.next_action.reason)?;
        writeln!(out, "Evidence: {}", resume_error.evidence.join(", "))?;
        return Ok(());
    }
    if let Some(publish_error) = error.downcast_ref::<PublishEarlyError>() {
        if publish_error.format == "json" {
            let report = PublishEarlyErrorReport {
                schema_version: "shipper.publish.error.v1",
                command: "publish",
                status: "failed",
                category: publish_error.category,
                summary: publish_error.summary,
                safe_to_rerun: PublishEarlySafeRerun {
                    value: publish_error.safe_to_rerun.value,
                    reason: publish_error.safe_to_rerun.reason,
                },
                next_action: &publish_error.next_action,
                evidence: publish_error.evidence.clone(),
            };
            match serde_json::to_string_pretty(&report) {
                Ok(json) => writeln!(out, "{json}")?,
                Err(_) => writeln!(out, "{}", publish_error.rendered_error)?,
            }
            return Ok(());
        }

        writeln!(out, "{}", publish_error.rendered_error)?;
        writeln!(out)?;
        writeln!(out, "Result: failed — {}", publish_error.summary)?;
        let safe_to_rerun = match publish_error.safe_to_rerun.value {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        };
        writeln!(
            out,
            "Safe to rerun: {safe_to_rerun} — {}",
            publish_error.safe_to_rerun.reason
        )?;
        writeln!(out, "Next: {}", publish_error.next_action.reason)?;
        if publish_error.evidence.is_empty() {
            writeln!(out, "Evidence: none from a completed receipt")?;
        } else {
            writeln!(out, "Evidence: {}", publish_error.evidence.join(", "))?;
        }
        return Ok(());
    }
    writeln!(out, "{}", format_error(error))?;
    Ok(())
}

/// Doctor may defer only a registry-destination policy error to its
/// connectivity report. Other configuration errors remain fail-closed.
fn is_registry_destination_validation_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string();
        message.starts_with("invalid registry '") && message.contains("' destination")
    })
}

/// Executable-only entry point with process-lifetime termination handling.
/// Embedders should call [`run`] and retain ownership of their signal policy.
pub fn run_process() -> Result<std::process::ExitCode> {
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    process_signals::install()?;
    run()
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod process_signals;

fn writes_execution_evidence(cli: &Cli) -> bool {
    matches!(
        cli.cmd.as_ref(),
        Some(
            Commands::Publish
                | Commands::Resume
                | Commands::Preflight { .. }
                | Commands::Rehearse
                | Commands::Yank { .. }
                | Commands::Remediate { .. }
        )
    )
}

fn check_execution_encryption(cli: &Cli, enabled: bool) -> Result<()> {
    if !writes_execution_evidence(cli) {
        return Ok(());
    }
    engine::require_supported_execution_encryption(enabled).map_err(|error| {
        if matches!(cli.cmd.as_ref(), Some(Commands::Publish)) {
            mark_publish_early_error_with_next_action(
                error,
                &cli.format,
                (
                    "unsupported_state_encryption",
                    "publish was refused because execution evidence cannot be encrypted",
                    ActionKind::ResolveBlockers,
                ),
                "preserve existing evidence and use a release workflow that meets your encryption requirements",
            )
        } else {
            error
        }
    })
}

/// Parse and execute CLI arguments without installing process signal handlers.
pub fn run() -> Result<std::process::ExitCode> {
    // Build via cli_command() then from_arg_matches (swarm#108: scope first-run
    // help flags) so the manual Command can carry long_help-only arg scoping
    // that derive-only Cli::parse() cannot express. Return ExitCode (PR #417:
    // exit-code vocabulary) so the process can exit 2 on PartialFailure.
    let mut command = cli_command();
    let matches = command.get_matches_mut();
    let mut cli = Cli::from_arg_matches(&matches)?;

    if cli.version {
        version::print_version(cli.verbose).context("failed to write version output")?;
        return Ok(std::process::ExitCode::SUCCESS);
    }

    cli.packages = global_package_selection(&command, std::env::args_os().skip(1))
        .unwrap_or_else(|error| error.exit());
    if let Err(error) = validate_cli_combinations(&cli) {
        error.exit();
    }

    // An explicit absolute path identifies retained evidence by itself.
    // Keep relative/default paths on the workspace/config resolution path.
    if let Some(state_dir) = cli.state_dir.as_deref().filter(|dir| dir.is_absolute()) {
        let notice = "Workspace correlation unavailable. Inspecting retained evidence only.";
        match &cli.cmd {
            Some(Commands::InspectEvents { follow }) => {
                let _ = writeln!(std::io::stderr().lock(), "{notice}");
                run_inspect_events(state_dir, &cli.format, *follow, true)?;
                return Ok(std::process::ExitCode::SUCCESS);
            }
            Some(Commands::InspectReceipt) => {
                let _ = writeln!(std::io::stderr().lock(), "{notice}");
                run_inspect_receipt(state_dir, &cli.format)?;
                return Ok(std::process::ExitCode::SUCCESS);
            }
            _ => {}
        }
    }

    // Handle Config commands early (they don't need workspace plan)
    if let Some(Commands::Config(config_cmd)) = &cli.cmd {
        run_config_with_loopback(config_cmd.clone(), cli.allow_loopback, cli.quiet)?;
        return Ok(std::process::ExitCode::SUCCESS);
    }

    // Handle Completion commands early (they don't need workspace plan)
    if let Some(Commands::Completion { shell }) = &cli.cmd {
        run_completion(shell)?;
        return Ok(std::process::ExitCode::SUCCESS);
    }

    if cli.cmd.is_none() {
        let _ = print_first_run_guidance();
        // Exit 2 keeps the clap usage-error convention: no work was done.
        return Ok(std::process::ExitCode::from(2));
    }

    // Reject invalid explicit jitter before Cargo metadata can write a lockfile.
    if let Some(jitter) = cli.retry_jitter {
        shipper_config::validate_jitter("--retry-jitter", jitter)?;
    }

    // Reject explicit encryption requests without launching Cargo. An implicit
    // workspace configuration still needs Cargo's authoritative root discovery.
    check_execution_encryption(&cli, cli.encrypt)?;
    let api_base = cli
        .api_base
        .clone()
        .unwrap_or_else(|| "https://crates.io".to_string());
    let mut spec = ReleaseSpec {
        manifest_path: cli.manifest_path.clone(),
        registry: Registry {
            name: cli
                .registry
                .clone()
                .unwrap_or_else(|| "crates-io".to_string()),
            api_base,
            index_base: None,
        },
        selected_packages: if cli.packages.is_empty() {
            None
        } else {
            Some(cli.packages.clone())
        },
    };

    let command_name = cli
        .cmd
        .as_ref()
        .map(command_name_for_hint)
        .unwrap_or("command");

    let plan_error = |err: anyhow::Error, target: Option<&str>| {
        // Classify the underlying planning failure before adding diagnostic
        // target text: the word "registry" must not turn an invalid package
        // selection into a registry-connectivity error in JSON output.
        let classification = classify_publish_early_error(&err);
        let err = if let Some(target) = target {
            err.context(format!("failed to build plan for registry '{target}'"))
        } else {
            err
        };
        let error = err.context(plan_failure_hint(
            &cli.manifest_path,
            &cli.packages,
            command_name,
        ));
        if matches!(cli.cmd.as_ref(), Some(Commands::Publish)) {
            mark_publish_early_error(error, &cli.format, classification)
        } else {
            error
        }
    };

    // An explicit encryption policy must be checked before any Cargo
    // process. For an implicit policy, reuse the discovered workspace root.
    let mut discovered_root = None;
    let prechecked_config = if writes_execution_evidence(&cli) {
        let config = if let Some(path) = &cli.config {
            Some(
                ShipperConfig::load_from_file_without_value_validation(path)
                    .with_context(|| format!("Failed to load config from: {}", path.display()))?,
            )
        } else {
            // Default config belongs to Cargo's actual workspace root, not
            // necessarily the working directory or the manifest's parent.
            // Full metadata may fetch dependencies or write a lockfile.
            let root = shipper_core::cli_bridge::discover_workspace_root(&spec.manifest_path)
                .map_err(|err| plan_error(err, None))?;
            let config = ShipperConfig::load_from_workspace_without_value_validation(&root)
                .context("Failed to load config from workspace")?;
            discovered_root = Some(root);
            config
        };
        check_execution_encryption(&cli, config.as_ref().is_some_and(|c| c.encryption.enabled))?;
        Some(config)
    } else {
        None
    };

    // Discover the workspace without choosing a registry. Its configuration
    // must be loaded before publish eligibility and plan identity are computed.
    // `doctor` and `ci` still diagnose environments whose metadata or plan is
    // unavailable; neither should require a successful plan to explain why.
    let retained = is_containment(&cli) || matches!(cli.cmd, Some(Commands::Clean { .. }));
    let (planning_workspace, workspace_root, mut workspace_status) = if retained {
        // Resolve paths without requiring a publish plan. Only the
        // graph commands will load metadata, after reading the receipt.
        let root = match discovered_root {
            Some(root) => root,
            None => shipper_core::cli_bridge::discover_workspace_root(&spec.manifest_path)
                .context("cannot locate the selected workspace. Check --manifest-path and Cargo")?,
        };
        (None, root, doctor::WorkspaceStatus::Planned)
    } else {
        match shipper_core::cli_bridge::PlanningWorkspace::load(&spec.manifest_path) {
            Ok(workspace) => {
                let root = workspace.workspace_root().to_path_buf();
                (Some(workspace), root, doctor::WorkspaceStatus::Planned)
            }
            Err(err) if cli.cmd.as_ref().is_some_and(runs_without_workspace) => {
                let reason = short_error_reason(&err);
                (
                    None,
                    workspace_less_plan(&spec).workspace_root,
                    doctor::WorkspaceStatus::Unavailable(reason),
                )
            }
            Err(err) => return Err(plan_error(err, None)),
        }
    };

    // Load configuration file
    let config = if let Some(prechecked) = prechecked_config {
        prechecked
    } else if let Some(ref config_path) = cli.config {
        // Parse first so the single validation boundary below can apply CLI
        // trust flags such as --allow-loopback. The parser still rejects file,
        // TOML, and schema errors before returning a configuration.
        let load = ShipperConfig::load_from_file_without_value_validation(config_path);
        Some(
            load.with_context(|| format!("Failed to load config from: {}", config_path.display()))?,
        )
    } else {
        // Try to parse .shipper.toml from the workspace root. Value and
        // destination validation belongs to the flag-aware boundary below.
        let load = ShipperConfig::load_from_workspace_without_value_validation(&workspace_root);
        load.with_context(|| "Failed to load config from workspace")?
    };

    // Validate loaded configuration before using it for runtime options.
    // `doctor` intentionally keeps destination validation in its connectivity
    // report so an unsafe configured URL is diagnosed and redacted rather than
    // aborting the diagnostic command before the registry is applied.
    if let Some(ref cfg) = config {
        let config_path = cli
            .config
            .clone()
            .unwrap_or_else(|| workspace_root.join(".shipper.toml"));
        let validation = cfg.validate_with_rehearsal_override(
            cli.allow_loopback,
            cli.rehearsal_registry.as_deref(),
        );
        let validation = validation.or_else(|error| {
            if matches!(cli.cmd.as_ref(), Some(Commands::Doctor))
                && is_registry_destination_validation_error(&error)
            {
                Ok(())
            } else {
                Err(error)
            }
        });
        validation.with_context(|| {
            format!(
                "Configuration validation failed for {}",
                config_path.display()
            )
        })?;
    }

    let config_for_merge = config.unwrap_or_default();
    let registries = selected_catalog_names(&cli, &config_for_merge)?;

    // Build CLI overrides
    let cli_overrides = CliOverrides {
        policy: cli.policy.as_deref().map(parse_policy).transpose()?,
        verify_mode: cli
            .verify_mode
            .as_deref()
            .map(parse_verify_mode)
            .transpose()?,
        max_attempts: cli.max_attempts,
        base_delay: cli.base_delay.as_deref().map(parse_duration).transpose()?,
        max_delay: cli.max_delay.as_deref().map(parse_duration).transpose()?,
        retry_strategy: cli
            .retry_strategy
            .as_deref()
            .map(parse_retry_strategy)
            .transpose()?,
        retry_jitter: cli.retry_jitter,
        verify_timeout: cli
            .verify_timeout
            .as_deref()
            .map(parse_duration)
            .transpose()?,
        verify_poll_interval: cli.verify_poll.as_deref().map(parse_duration).transpose()?,
        output_lines: cli.output_lines,
        lock_timeout: cli
            .lock_timeout
            .as_deref()
            .map(parse_duration)
            .transpose()?,
        state_dir: cli.state_dir.clone(),
        readiness_method: cli
            .readiness_method
            .as_deref()
            .map(parse_readiness_method)
            .transpose()?,
        readiness_timeout: cli
            .readiness_timeout
            .as_deref()
            .map(parse_duration)
            .transpose()?,
        readiness_poll: cli
            .readiness_poll
            .as_deref()
            .map(parse_duration)
            .transpose()?,
        allow_dirty: cli.allow_dirty,
        allow_loopback: cli.allow_loopback,
        registry_name: cli.registry.clone(),
        skip_ownership_check: cli.skip_ownership_check,
        strict_ownership: cli.strict_ownership,
        no_verify: cli.no_verify,
        no_readiness: cli.no_readiness,
        force: cli.force,
        force_resume: cli.force_resume,
        parallel_enabled: cli.parallel || cli.max_concurrent.is_some(),
        max_concurrent: cli.max_concurrent,
        per_package_timeout: cli
            .per_package_timeout
            .as_deref()
            .map(parse_duration)
            .transpose()?,
        webhook_url: cli.webhook_url.clone(),
        webhook_secret: cli.webhook_secret.clone(),
        encrypt: cli.encrypt,
        encrypt_passphrase: cli.encrypt_passphrase.clone(),
        registries,
        all_registries: cli.all_registries,
        resume_from: cli.resume_from.clone(),
        rehearsal_registry: cli.rehearsal_registry.clone(),
        skip_rehearsal: cli.skip_rehearsal,
        rehearsal_smoke_install: cli.rehearsal_smoke_install.clone(),
    };

    // Merge CLI overrides with config (or defaults if no config)
    let opts: RuntimeOptions = config_for_merge.build_runtime_options(cli_overrides);
    apply_single_registry_config(&mut spec.registry, &cli, &config_for_merge, &opts);

    check_execution_encryption(&cli, opts.encryption.enabled)?;

    let target_registries = if retained {
        Vec::new()
    } else if uses_catalog_targets(&cli) && !opts.registries.is_empty() {
        opts.registries.clone()
    } else {
        vec![spec.registry.clone()]
    };
    if target_registries.len() > 1
        && matches!(
            cli.cmd.as_ref(),
            Some(Commands::Plan | Commands::Preflight { .. })
        )
    {
        bail!(
            "{command_name} supports one registry at a time; keep the other options and replace the multi-registry selector with `--registries {}`, then repeat for each registry",
            target_registries[0].name
        );
    }

    // Build every execution target before any command runs. A later target
    // with an invalid package selection must not fail after an earlier target
    // has already published. Each graph and ID use the same metadata snapshot.
    let multiple_targets = target_registries.len() > 1;
    let mut planned_workspaces = Vec::with_capacity(target_registries.len());
    let mut doctor_plan_statuses = Vec::with_capacity(target_registries.len());
    for registry in target_registries {
        let current_spec = ReleaseSpec {
            registry,
            ..spec.clone()
        };
        let (planned, target_status) = match planning_workspace.as_ref() {
            Some(workspace) => match workspace.build_plan(&current_spec) {
                Ok(planned) => (planned, Some(doctor::WorkspaceStatus::Planned)),
                Err(err) if cli.cmd.as_ref().is_some_and(runs_without_workspace) => {
                    let status = doctor::WorkspaceStatus::Unavailable(short_error_reason(&err));
                    // A graph failure belongs to this target. Keep the existing
                    // single-target diagnostic, but do not make another valid
                    // registry's workspace unavailable in a mixed report.
                    if !multiple_targets {
                        workspace_status = status.clone();
                    }
                    let mut unavailable = workspace_less_plan(&current_spec);
                    unavailable.workspace_root = workspace_root.clone();
                    (unavailable, Some(status))
                }
                Err(err) => {
                    let target =
                        (opts.registries.len() > 1).then_some(current_spec.registry.name.as_str());
                    return Err(plan_error(err, target));
                }
            },
            None => (workspace_less_plan(&current_spec), None),
        };
        planned_workspaces.push(planned);
        // Metadata failures remain one run-scoped condition; no target graph
        // was evaluated in that case. Single-target reports retain their shape.
        doctor_plan_statuses.push(target_status.filter(|_| multiple_targets));
    }

    let mut batch_retained = BTreeSet::new();
    if matches!(cli.cmd.as_ref(), Some(Commands::Publish | Commands::Resume)) {
        // Building a graph does not validate --resume-from. Check the engine's
        // selection contract for every target before the first can mutate state
        // or publish, including when an earlier target's graph is valid.
        for current_planned in &planned_workspaces {
            if let Err(error) =
                shipper_core::cli_bridge::validate_resume_target(current_planned, &opts)
            {
                let classification = classify_publish_early_error(&error);
                let error = error.context(format!(
                    "invalid resume selection for registry '{}'",
                    current_planned.plan.registry.name
                ));
                return Err(if matches!(cli.cmd.as_ref(), Some(Commands::Publish)) {
                    mark_publish_early_error(error, &cli.format, classification)
                } else {
                    error
                });
            }
        }
        // Check every target's retained files and cleanup holds, even when
        // rehearsal is disabled. Each target rechecks under ownership.
        if multiple_targets {
            let command = if matches!(cli.cmd.as_ref(), Some(Commands::Publish)) {
                ExecutionCommand::Publish
            } else {
                ExecutionCommand::Resume
            };
            batch_retained =
                check_batch_evidence(&planned_workspaces, &opts, &cli.format, command)?;
        }
    }
    let primary_plan = || {
        planned_workspaces
            .first()
            .context("missing release plan for this command")
    };

    let structured_execution =
        matches!(cli.cmd.as_ref(), Some(Commands::Publish | Commands::Resume))
            && cli.format == "json";
    let mut reporter = CliReporter::new(cli.quiet || structured_execution, structured_execution);

    match cli.cmd.context("a Shipper subcommand is required")? {
        Commands::Plan => {
            let ws = primary_plan()?;
            stdout_report("plan", |out| write_plan(out, ws, cli.verbose, &cli.format))?;
        }
        Commands::Preflight { preflight_only } => {
            let planned = planned_workspaces
                .first_mut()
                .context("preflight requires a release plan")?;
            let rep = engine::run_preflight_in_place_with_options(
                planned,
                &opts,
                &mut reporter,
                engine::PreflightRunOptions {
                    fresh_audit: preflight_only,
                },
            )
            .map_err(|error| {
                // Invalid evidence already names the path and the recovery action.
                if shipper_core::cli_bridge::is_invalid_evidence_entry(&error) {
                    return error;
                }
                let state_dir = shipper_core::runtime::execution::resolve_state_dir(
                    &planned.workspace_root,
                    &opts.state_dir,
                );
                error.context(preflight_failure_hint(&state_dir, preflight_only))
            })?;
            stdout_report("preflight", |out| write_preflight(out, &rep, &cli.format))?;
        }
        Commands::Publish => {
            if let Err(error) = engine::prevalidate_publish_registry_tokens(primary_plan()?, &opts)
            {
                let classification = classify_publish_early_error(&error);
                let error = error.context(
                    "publish token prevalidation failed before execution; configure a token for every selected registry, then rerun publish",
                );
                return Err(mark_publish_early_error_with_next_action(
                    error,
                    &cli.format,
                    classification,
                    "configure a token for every selected registry, then rerun publish",
                ));
            }

            let mut worst_outcome: Option<ExecutionResult> = None;
            for current_planned in planned_workspaces {
                let reg = &current_planned.plan.registry;
                if opts.registries.len() > 1 && !structured_execution {
                    let mut out = std::io::stdout().lock();
                    writeln!(out,
                        "\n🚀 Publishing to registry: {} ({})",
                        reg.name, reg.api_base
                    ).and_then(|()| out.flush()).with_context(|| format!(
        "failed to write the registry heading to stdout before starting '{}'. Earlier targets may have completed. Inspect each target's evidence before continuing",
        reg.name
    ))?;
                }

                let mut current_opts = opts.clone();
                // Segregate state dir by registry name if multiple registries
                if opts.registries.len() > 1 {
                    current_opts.state_dir = opts.state_dir.join(&reg.name);
                }

                let total_packages = current_planned.plan.packages.len();
                let mut progress =
                    ProgressReporter::new(total_packages, cli.quiet || structured_execution);
                let package_positions: BTreeMap<String, usize> = current_planned
                    .plan
                    .packages
                    .iter()
                    .enumerate()
                    .map(|(idx, pkg)| (format!("{}@{}", pkg.name, pkg.version), idx + 1))
                    .collect();

                let requires_state = batch_retained.contains(&reg.name);
                if !requires_state
                    && current_opts.resume_from.is_none()
                    && let Some(first_pkg) = current_planned.plan.packages.first()
                {
                    progress.set_package(1, &first_pkg.name, &first_pkg.version);
                }

                // Install the progress handle on the reporter so the engine's
                // retry-backoff narration (#103) can drive a live TTY
                // countdown via ProgressReporter::retry_countdown.
                reporter.install_progress(progress, package_positions);

                let evidence_state_dir = publish_evidence_state_dir(
                    &current_planned.workspace_root,
                    &current_opts.state_dir,
                );

                // The batch may have inspected this target before a lengthy
                // earlier publish. Carry that observation through locked
                // admission even if its directory now looks empty.
                let run = if requires_state {
                    engine::run_resume_with_state
                } else {
                    engine::run_publish_with_state
                };
                let engine::PublishRunOutcome { receipt, state } =
                    run(&current_planned, &current_opts, &mut reporter).map_err(|error| {
                        mark_publish_engine_error(error, &cli.format, &evidence_state_dir)
                    })?;

                let command = ExecutionCommand::Publish;
                let report_error = |error| {
                    mark_report_error(error, command, &cli.format, &receipt, &evidence_state_dir)
                };
                let packages = full_plan_package_progress(&current_planned.plan, &state)
                    .map_err(report_error)?;
                if let Some(progress) = reporter.take_progress() {
                    let counts = command_package_counts(&packages, &receipt);
                    progress.finish_with_completed(counts.published + counts.skipped);
                }

                write_execution_report(
                    &mut std::io::stdout().lock(),
                    command,
                    &receipt,
                    &packages,
                    &current_opts.state_dir,
                    &evidence_state_dir,
                    &cli.format,
                )
                .map_err(report_error)?;

                worst_outcome = Some(worst_result(worst_outcome, &receipt.execution_result));
            }

            return Ok(worst_outcome
                .as_ref()
                .map_or(std::process::ExitCode::SUCCESS, exit_code_for_result));
        }
        Commands::Resume => {
            let mut worst_outcome: Option<ExecutionResult> = None;
            for current_planned in planned_workspaces {
                let reg = &current_planned.plan.registry;
                if opts.registries.len() > 1 && !structured_execution {
                    let mut out = std::io::stdout().lock();
                    writeln!(out,
                        "\n🔄 Resuming for registry: {} ({})",
                        reg.name, reg.api_base
                    ).and_then(|()| out.flush()).with_context(|| format!(
        "failed to write the registry heading to stdout before starting '{}'. Earlier targets may have completed. Inspect each target's evidence before continuing",
        reg.name
    ))?;
                }

                let mut current_opts = opts.clone();
                if opts.registries.len() > 1 {
                    current_opts.state_dir = opts.state_dir.join(&reg.name);
                }

                let evidence_state_dir = shipper_core::runtime::execution::resolve_state_dir(
                    &current_planned.workspace_root,
                    &current_opts.state_dir,
                );

                let total_packages = current_planned.plan.packages.len();
                let progress =
                    ProgressReporter::new(total_packages, cli.quiet || structured_execution);
                let package_positions: BTreeMap<String, usize> = current_planned
                    .plan
                    .packages
                    .iter()
                    .enumerate()
                    .map(|(idx, pkg)| (format!("{}@{}", pkg.name, pkg.version), idx + 1))
                    .collect();

                // Deliberately no "[1/n] Publishing <first package>" line here.
                // Resume exists precisely because earlier packages may already
                // be published; announcing a publish of package 1 before the
                // engine has read state claims work that usually does not
                // happen. The engine narrates each package as it acts on it.

                // Install the progress handle on the reporter so the engine's
                // retry-backoff narration (#103) can drive a live TTY
                // countdown via ProgressReporter::retry_countdown.
                reporter.install_progress(progress, package_positions);

                let engine::PublishRunOutcome { receipt, state } =
                    engine::run_resume_with_state(&current_planned, &current_opts, &mut reporter)
                        .map_err(|error| {
                        mark_resume_engine_error(
                            error,
                            &cli.format,
                            &evidence_state_dir,
                            (opts.registries.len() > 1).then_some(reg.name.as_str()),
                        )
                    })?;

                let command = ExecutionCommand::Resume;
                let report_error = |error| {
                    mark_report_error(error, command, &cli.format, &receipt, &evidence_state_dir)
                };
                let packages = full_plan_package_progress(&current_planned.plan, &state)
                    .map_err(report_error)?;
                if let Some(progress) = reporter.take_progress() {
                    let counts = command_package_counts(&packages, &receipt);
                    progress.finish_with_completed(counts.published + counts.skipped);
                }

                write_execution_report(
                    &mut std::io::stdout().lock(),
                    command,
                    &receipt,
                    &packages,
                    &current_opts.state_dir,
                    &evidence_state_dir,
                    &cli.format,
                )
                .map_err(report_error)?;

                worst_outcome = Some(worst_result(worst_outcome, &receipt.execution_result));
            }

            return Ok(worst_outcome
                .as_ref()
                .map_or(std::process::ExitCode::SUCCESS, exit_code_for_result));
        }
        Commands::Rehearse => {
            let outcome = planning_workspace
                .as_ref()
                .context("rehearsal requires workspace metadata")?
                .run_rehearsal(primary_plan()?, &opts, &mut reporter)?;

            let mut out = std::io::stdout().lock();
            let result = if outcome.passed {
                writeln!(
                    out,
                    "rehearsal OK: {} packages against '{}'",
                    outcome.packages_published, outcome.registry_name
                )
            } else if opts.rehearsal_skip {
                writeln!(
                    out,
                    "rehearsal skipped against '{}'. No new receipt was written.",
                    outcome.registry_name
                )
            } else {
                writeln!(
                    out,
                    "rehearsal FAILED against '{}'\n{}",
                    outcome.registry_name, outcome.summary
                )
            };
            result.and_then(|()| out.flush()).with_context(|| {
                if opts.rehearsal_skip {
                    return "rehearsal skipped. Failed to write status to stdout. No new rehearsal receipt was written".to_string();
                }
                let dir = shipper_core::runtime::execution::resolve_state_dir(&workspace_root, &opts.state_dir);
                let verdict = if outcome.passed { "passed" } else { "failed" };
                format!(
                    "rehearsal {verdict} against '{}', but its stdout report failed. Check rehearsal.json and events.jsonl in {} and verify staging before any further upload",
                    outcome.registry_name, dir.display()
                )
            })?;
            if !outcome.passed {
                anyhow::bail!("rehearsal did not pass");
            }
        }
        Commands::Status { watch, durable } => {
            let planned = primary_plan()?;
            if durable {
                let state_dir = absolute_state_dir(planned, &opts);
                status_durable::run(
                    &planned.plan,
                    &planned.workspace_root,
                    &opts.state_dir,
                    &state_dir,
                    &opts.encryption,
                    &cli.format,
                )?;
                return Ok(std::process::ExitCode::SUCCESS);
            }
            if watch {
                if planned_workspaces.len() > 1 {
                    bail!(
                        "status --watch supports one registry at a time; pass --registry once or inspect the registry-specific state directory directly"
                    );
                }
                run_status_watch(planned, &opts, &cli.format)?;
                return Ok(std::process::ExitCode::SUCCESS);
            }

            let mut registry_reports = Vec::new();
            let mut report_plan_id = None;
            for current_planned in &planned_workspaces {
                report_plan_id.get_or_insert_with(|| current_planned.plan.plan_id.clone());
                registry_reports.push(build_status_registry_report(
                    current_planned,
                    &mut reporter,
                    &opts,
                )?);
            }
            let outcome = build_status_operator_outcome(&registry_reports);
            let report = StatusReport {
                schema_version: "shipper.status.v1",
                plan_id: report_plan_id.context("status requires at least one target registry")?,
                workspace_root: planned.workspace_root.display().to_string(),
                registries: registry_reports,
                outcome,
            };
            stdout_report("status", |out| {
                write_status_report(out, &report, &cli.format)
            })?;
        }
        Commands::Doctor => {
            // Do not silently truncate a multi-registry report if a planning
            // change forgets to record a status for one of the targets.
            anyhow::ensure!(
                planned_workspaces.len() == doctor_plan_statuses.len(),
                "doctor requires a planning status for every registry"
            );
            let targets = planned_workspaces.iter().zip(&doctor_plan_statuses);
            if cli.format == "json" {
                let mut reports = Vec::new();
                for (current_planned, target_status) in targets {
                    reports.push(doctor::collect_report(
                        current_planned,
                        &opts,
                        target_status.as_ref(),
                    )?);
                }
                doctor::print_json(reports, &workspace_status)?;
            } else {
                for (idx, (current_planned, target_status)) in targets.enumerate() {
                    if opts.registries.len() > 1 {
                        let reg = &current_planned.plan.registry;
                        writeln!(
                            std::io::stdout().lock(),
                            "\n🩺 Diagnostics for registry: {} ({})",
                            reg.name,
                            doctor::redact_diagnostic_value(&reg.api_base)
                        )
                        .context("failed to write doctor heading to stdout")?;
                    }
                    doctor::run(
                        current_planned,
                        &opts,
                        &mut reporter,
                        &workspace_status,
                        target_status.as_ref(),
                        idx == 0,
                    )?;
                }
            }
        }
        Commands::InspectEvents { follow } => {
            run_inspect_events(
                &absolute_state_dir(primary_plan()?, &opts),
                &cli.format,
                follow,
                false,
            )?;
        }
        Commands::InspectReceipt => {
            run_inspect_receipt(&absolute_state_dir(primary_plan()?, &opts), &cli.format)?;
        }
        Commands::Ci(ci_cmd) => {
            let yaml = ci::render(ci_cmd, &opts.state_dir)?;
            write_stdout(&yaml).context("failed to write CI configuration to stdout")?;
        }
        Commands::Yank {
            crate_name,
            version,
            reason,
            mark_compromised,
            plan,
        } => {
            use crate::containment::ContainmentContext;
            use shipper_core::cargo;
            use shipper_core::engine::plan_yank;

            let context = ContainmentContext::resolve(&workspace_root, &spec.registry.name, &opts)?;

            // #98 PR 5 — plan execution mode. Dispatched entirely
            // separately from the single-yank path below; the two share
            // the same cargo_yank primitive but different orchestration.
            if let Some(plan_path) = plan {
                let yank_plan = plan_yank::load_plan_from_path(&plan_path)?;
                context.validate_plan_registry("yank plan", &yank_plan.registry)?;
                reporter.info(&format!(
                    "executing yank plan: {} entries against '{}' (plan_id {})",
                    yank_plan.entries.len(),
                    yank_plan.registry,
                    yank_plan.plan_id
                ));

                let _owner = context.acquire_owner()?;
                context.prepare_events()?;

                let mut succeeded = 0usize;
                let mut failed: Option<(String, i32)> = None;

                for (i, entry) in yank_plan.entries.iter().enumerate() {
                    let entry_reason = entry
                        .reason
                        .clone()
                        .unwrap_or_else(|| "plan execution".to_string());
                    reporter.warn(&format!(
                        "[{}/{}] yanking {}@{} — reason: {}",
                        i + 1,
                        yank_plan.entries.len(),
                        entry.name,
                        entry.version,
                        entry_reason
                    ));

                    let out = cargo::cargo_yank(
                        context.workspace_root,
                        entry.name.as_str(),
                        entry.version.as_str(),
                        context.registry_name,
                        opts.output_lines,
                        None,
                    )?;

                    context.record_yank(
                        &entry.name,
                        &entry.version,
                        &entry_reason,
                        out.exit_code,
                    )?;

                    if out.exit_code == 0 {
                        succeeded += 1;
                        reporter.info(&format!(
                            "[{}/{}] yanked {}@{}",
                            i + 1,
                            yank_plan.entries.len(),
                            entry.name,
                            entry.version
                        ));
                    } else {
                        reporter.error(&format!(
                            "[{}/{}] cargo yank exited {} for {}@{}. stderr tail:\n{}",
                            i + 1,
                            yank_plan.entries.len(),
                            out.exit_code,
                            entry.name,
                            entry.version,
                            out.stderr_tail
                        ));
                        failed = Some((format!("{}@{}", entry.name, entry.version), out.exit_code));
                        // Halt on first failure. Plan is reverse-topo so
                        // every entry below this one is a dependent of
                        // something we just failed to yank — continuing
                        // would only produce more damage.
                        break;
                    }
                }

                if let Some((pkg, code)) = failed {
                    reporter.error(&format!(
                        "yank plan halted: {succeeded}/{} succeeded; failed at {pkg} (cargo exit {code})",
                        yank_plan.entries.len()
                    ));
                    anyhow::bail!(
                        "yank plan failed at {pkg}; {succeeded}/{} entries succeeded before halt",
                        yank_plan.entries.len()
                    );
                } else {
                    reporter.info(&format!(
                        "yank plan complete: {succeeded}/{} entries yanked successfully",
                        yank_plan.entries.len()
                    ));
                    return Ok(std::process::ExitCode::SUCCESS);
                }
            }

            // Single-yank mode (the original shape). All three fields
            // are required when `--plan` is absent; clap's
            // `conflicts_with` already rejected the mixed combinations.
            let crate_name = crate_name.ok_or_else(|| {
                anyhow::anyhow!("--crate is required when --plan is not supplied")
            })?;
            let version = version.ok_or_else(|| {
                anyhow::anyhow!("--version is required when --plan is not supplied")
            })?;
            let reason = reason.ok_or_else(|| {
                anyhow::anyhow!("--reason is required when --plan is not supplied")
            })?;

            let _owner = context.acquire_owner()?;
            if mark_compromised {
                context.prepare_receipt_amendment(&crate_name, &version)?;
            }
            context.prepare_events()?;

            reporter.warn(&format!(
                "yanking {crate_name}@{version} from registry \
                 (containment, not undo) — reason: {reason}"
            ));

            let out = cargo::cargo_yank(
                context.workspace_root,
                crate_name.as_str(),
                version.as_str(),
                context.registry_name,
                opts.output_lines,
                None,
            )?;

            context.record_yank(&crate_name, &version, &reason, out.exit_code)?;

            if out.exit_code == 0 {
                if mark_compromised {
                    // #98 PR 3: mirror the yank into the receipt so
                    // downstream commands (plan-yank --compromised-only,
                    // fix-forward) can find the marker without scanning
                    // events.jsonl. The receipt is a *projection*, so
                    // mutating one field on one matching package is a
                    // legitimate amendment.
                    let rpath = context.mark_compromised(&crate_name, &version, &reason)?;
                    reporter.info(&format!(
                        "marked {crate_name}@{version} compromised in {}",
                        rpath.display()
                    ));
                }

                reporter.info(&format!(
                    "yanked {crate_name}@{version} successfully. \
                     existing lockfile pins are NOT invalidated; \
                     downstream consumers should `cargo update -p {crate_name}` \
                     to pick up the next available version."
                ));
            } else {
                reporter.error(&format!(
                    "cargo yank exited {} for {crate_name}@{version}. \
                     stderr tail:\n{}",
                    out.exit_code, out.stderr_tail
                ));
                anyhow::bail!(
                    "yank failed for {crate_name}@{version} (cargo exit {})",
                    out.exit_code
                );
            }
        }
        Commands::PlanYank {
            from_receipt,
            compromised_only,
            starting_crate,
            reason,
        } => {
            use shipper_core::engine::plan_yank::{self, PlanYankFilter};

            let receipt_path = from_receipt.unwrap_or_else(|| {
                shipper_core::runtime::execution::resolve_state_dir(
                    &workspace_root,
                    &opts.state_dir,
                )
                .join(shipper_core::state::execution_state::RECEIPT_FILE)
            });

            let receipt = plan_yank::load_receipt_from_path(&receipt_path).with_context(|| {
                "plan-yank needs a readable receipt; default path is \
                 <state_dir>/receipt.json. Pass --from-receipt <path> to \
                 override."
                    .to_string()
            })?;

            if starting_crate.is_some() || cli.registry.is_some() {
                let context = containment::ContainmentContext::resolve(
                    &workspace_root,
                    &spec.registry.name,
                    &opts,
                )?;
                context.validate_plan_registry("receipt", &receipt.registry.name)?;
            }

            // Three mutually-informative modes:
            //   --starting-crate <N>   → graph mode (walk dependents)
            //   --compromised-only     → receipt-filter mode (marker)
            //   (default)              → receipt-filter mode (all Published)
            // clap's `conflicts_with` already rejects combinations at parse time.
            let plan = if let Some(ref starting) = starting_crate {
                let graph = containment::receipt_graph(&workspace_root, &spec, &receipt)?;
                plan_yank::build_plan_from_starting_crate(
                    &receipt,
                    &graph,
                    starting,
                    reason.clone(),
                )?
            } else {
                let filter = if compromised_only {
                    PlanYankFilter::CompromisedOnly
                } else {
                    PlanYankFilter::AllPublished
                };
                plan_yank::build_plan_with_reason(&receipt, filter, reason.as_deref())
            };

            let output = match cli.format.as_str() {
                "json" => {
                    let report = PlanYankJsonReport {
                        schema_version: plan_yank::PLAN_YANK_SCHEMA_VERSION,
                        command: "plan-yank",
                        plan: &plan,
                    };
                    serde_json::to_string_pretty(&report)
                        .context("failed to serialize yank plan as JSON")?
                }
                _ => plan_yank::render_text(&plan),
            };
            write_stdout(format_args!("{output}\n"))
                .context("failed to write plan-yank report to stdout")?;
        }
        Commands::FixForward { from_receipt } => {
            use shipper_core::engine::fix_forward::{self, SuccessorStrategy};

            let receipt_path = from_receipt.unwrap_or_else(|| {
                shipper_core::runtime::execution::resolve_state_dir(
                    &workspace_root,
                    &opts.state_dir,
                )
                .join(shipper_core::state::execution_state::RECEIPT_FILE)
            });

            let plan =
                fix_forward::plan_from_path(&receipt_path, SuccessorStrategy::PlaceholderNext)
                    .with_context(|| {
                        "fix-forward needs a readable receipt; default path is \
                         <state_dir>/receipt.json. Pass --from-receipt <path> to \
                         override."
                            .to_string()
                    })?;

            if cli.registry.is_some() {
                let context = containment::ContainmentContext::resolve(
                    &workspace_root,
                    &spec.registry.name,
                    &opts,
                )?;
                context.validate_plan_registry("receipt", &plan.registry)?;
            }
            let output = match cli.format.as_str() {
                "json" => {
                    let report = FixForwardJsonReport {
                        schema_version: "shipper.fix_forward.v1",
                        command: "fix-forward",
                        plan: &plan,
                    };
                    serde_json::to_string_pretty(&report)
                        .context("failed to serialize fix-forward plan as JSON")?
                }
                _ => fix_forward::render_text(&plan),
            };
            write_stdout(format_args!("{output}\n"))
                .context("failed to write fix-forward report to stdout")?;
        }
        Commands::Remediate {
            from_receipt,
            crate_name,
            target_version,
            reason,
            dry_run: _,
            execute_plan,
        } => {
            use crate::containment::ContainmentContext;
            use shipper_core::cargo;
            use shipper_core::engine::{plan_yank, remediation};

            let context = ContainmentContext::resolve(&workspace_root, &spec.registry.name, &opts)?;
            let state_dir = &context.state_dir;
            if let Some(plan_path) = execute_plan {
                let expected_plan_path =
                    shipper_core::state::execution_state::remediation_plan_path(state_dir);
                let requested_plan_path = plan_path.canonicalize().with_context(|| {
                    format!(
                        "failed to resolve remediation plan path {}; execute reviewed plans from <state-dir>/remediation-plan.json",
                        plan_path.display()
                    )
                })?;
                let expected_plan_path = expected_plan_path.canonicalize().with_context(|| {
                    format!(
                        "failed to resolve expected remediation plan {}; run `shipper remediate --dry-run` first or pass --state-dir",
                        expected_plan_path.display()
                    )
                })?;
                if requested_plan_path != expected_plan_path {
                    anyhow::bail!(
                        "refusing to execute remediation plan outside the configured state dir; expected {}",
                        expected_plan_path.display()
                    );
                }

                let plan = remediation::load_plan_from_path(&expected_plan_path)?;
                context.validate_plan_registry("remediation plan", &plan.registry)?;
                let _owner = context.acquire_owner()?;
                context.prepare_events()?;

                reporter.warn(&format!(
                    "executing reviewed remediation plan: {} containment yanks for {}@{} (plan_id {})",
                    plan.yank_order.len(),
                    plan.target.crate_name,
                    plan.target.version,
                    plan.plan_id
                ));
                reporter.warn(
                    "remediate --execute-plan runs yanks only; fix-forward suggestions remain planning output",
                );

                let mut succeeded = 0usize;
                for (idx, step) in plan.yank_order.iter().enumerate() {
                    let event_reason = remediation::REDACTED_OPERATOR_REASON.to_string();
                    reporter.warn(&format!(
                        "[{}/{}] yanking {}@{} from {}",
                        idx + 1,
                        plan.yank_order.len(),
                        step.name,
                        step.version,
                        context.registry_name
                    ));

                    let out = cargo::cargo_yank(
                        context.workspace_root,
                        step.name.as_str(),
                        step.version.as_str(),
                        context.registry_name,
                        opts.output_lines,
                        None,
                    )?;

                    context.record_yank(&step.name, &step.version, &event_reason, out.exit_code)?;

                    if out.exit_code == 0 {
                        succeeded += 1;
                        reporter.info(&format!(
                            "[{}/{}] yanked {}@{}",
                            idx + 1,
                            plan.yank_order.len(),
                            step.name,
                            step.version
                        ));
                    } else {
                        reporter.error(&format!(
                            "[{}/{}] cargo yank exited {} for {}@{}. stderr tail:\n{}",
                            idx + 1,
                            plan.yank_order.len(),
                            out.exit_code,
                            step.name,
                            step.version,
                            out.stderr_tail
                        ));
                        anyhow::bail!(
                            "remediation plan failed at {}@{}; {succeeded}/{} containment yanks succeeded before halt",
                            step.name,
                            step.version,
                            plan.yank_order.len()
                        );
                    }
                }

                reporter.info(&format!(
                    "remediation containment complete: {succeeded}/{} yanks executed successfully",
                    plan.yank_order.len()
                ));
                return Ok(std::process::ExitCode::SUCCESS);
            }

            let crate_name = crate_name.ok_or_else(|| {
                anyhow::anyhow!("--crate is required when --execute-plan is not supplied")
            })?;
            let target_version = target_version.ok_or_else(|| {
                anyhow::anyhow!("--target-version is required when --execute-plan is not supplied")
            })?;
            let reason = reason.ok_or_else(|| {
                anyhow::anyhow!("--reason is required when --execute-plan is not supplied")
            })?;

            let receipt_path = from_receipt
                .unwrap_or_else(|| shipper_core::state::execution_state::receipt_path(state_dir));
            let receipt = plan_yank::load_receipt_from_path(&receipt_path).with_context(|| {
                "remediate needs a readable receipt; default path is \
                 <state_dir>/receipt.json. Pass --from-receipt <path> to \
                 override."
                    .to_string()
            })?;

            context.validate_plan_registry("receipt", &receipt.registry.name)?;
            let graph = containment::receipt_graph(&workspace_root, &spec, &receipt)?;
            let plan = remediation::build_dry_run_plan(
                &receipt,
                &graph,
                &receipt_path,
                &crate_name,
                &target_version,
                &reason,
            )?;
            let artifact_path = remediation::write_dry_run_artifact(state_dir, &plan)?;

            let output = match cli.format.as_str() {
                "json" => serde_json::to_string_pretty(&plan)
                    .context("failed to serialize remediation dry-run plan as JSON")?,
                _ => remediation::render_text(&plan, &artifact_path),
            };
            write_stdout(format_args!("{output}\n")).with_context(|| format!(
                    "failed to write report to stdout. Remediation plan saved to {}. Review the saved plan before taking action",
                    artifact_path.display()
                ))?;
        }
        Commands::Clean { keep_receipt } => {
            run_clean(
                &opts.state_dir,
                &workspace_root,
                keep_receipt,
                opts.force,
                &cli.format,
            )?;
        }
        Commands::Config(_) | Commands::Completion { .. } => {
            bail!("internal error dispatching a workspace-independent command after planning")
        }
    }

    Ok(std::process::ExitCode::SUCCESS)
}

/// Map an [`ExecutionResult`] to a process exit code.
///
/// Finalization returns success (0) only when every planned package is
/// published or skipped. All other finalized results are partial (2),
/// including plans with no successful packages. The reserved complete
/// failure (1) is currently unreachable from finalization. An operational
/// error can still reach the executable through the error path and exit 1.
///
/// Clap also uses 2 for usage errors. Before any retry, inspect the current
/// invocation's outcome, safety fields, next action and retained evidence.
fn exit_code_for_result(result: &ExecutionResult) -> std::process::ExitCode {
    use std::process::ExitCode;
    match result {
        ExecutionResult::Success => ExitCode::SUCCESS,
        ExecutionResult::PartialFailure => ExitCode::from(2),
        ExecutionResult::CompleteFailure => ExitCode::FAILURE,
    }
}

/// Rank an [`ExecutionResult`] by severity, worst-highest.
///
/// Exit *codes* are not ordered by severity (`PartialFailure` is 2,
/// `CompleteFailure` is 1), so multi-registry runs cannot just keep the
/// numerically larger code. They rank, then map once at the end.
fn result_severity(result: &ExecutionResult) -> u8 {
    match result {
        ExecutionResult::Success => 0,
        ExecutionResult::PartialFailure => 1,
        ExecutionResult::CompleteFailure => 2,
    }
}

/// Keep the worse of two outcomes.
///
/// `--registries` / `--all-registries` publish to each registry in turn.
/// Reporting only the last registry's outcome lets a partial failure on
/// an earlier registry be masked by a success on the last one, and a CI
/// job reading exit 0 would advance on an incomplete release.
fn worst_result(current: Option<ExecutionResult>, next: &ExecutionResult) -> ExecutionResult {
    match current {
        Some(current) if result_severity(&current) >= result_severity(next) => current,
        _ => next.clone(),
    }
}

/// An assessment can fail before recording anything. An isolated assessment
/// never appends to the publisher's journal, even on an early failure.
fn preflight_failure_hint(state_dir: &Path, preflight_only: bool) -> String {
    let audit = if preflight_only {
        "--preflight-only uses a separate `preflight-only-*.events.jsonl` file"
    } else {
        "check `events.jsonl` for a new run, or `preflight-only-*.events.jsonl` alongside retained execution evidence"
    };
    let hint = format!(
        "preflight failed — check the cause below\n  \
         * look in {} for this assessment's audit, if written\n  \
         * {audit}\n  \
         * use the same manifest, packages, config, registry and state directory",
        state_dir.display()
    );
    with_common_blockers(
        hint,
        &[
            "missing token/auth — run `shipper doctor` for the selected registry",
            "dirty git — commit intended changes or stash local edits before a release",
            "version already exists — compare `shipper status` with the selected plan",
            "ownership failure — check the account and token scope. Listing owners cannot prove publish permission",
            "registry unreachable — check `--registry`, `--api-base` and network access",
        ],
    )
}

/// Share the evidence location and read-only first steps across generic
/// failures. A failed visibility check can follow an accepted upload.
fn execution_failure_hint(command: &str, state_dir: &Path, blockers: &[&str]) -> String {
    let hint = format!(
        "{command} failed — preserve the run evidence in {dir}\n  \
         * inspect events.jsonl and state.json for accepted uploads and pending work\n  \
         * run `shipper status --durable` for one registry at a time. Match the original checkout, manifest, package selection, config, `--registry` and `--state-dir`\n  \
         * use `shipper status` with the same selection to check registry visibility. An unavailable registry cannot rule out an upload",
        dir = state_dir.display()
    );
    with_common_blockers(hint, blockers)
}

fn publish_failure_hint(state_dir: &Path) -> String {
    execution_failure_hint(
        "publish",
        state_dir,
        &[
            "ambiguous publish — inspect reconciliation evidence before considering resume",
            "rate limit or Retry-After — wait for the scheduled retry instead of restarting",
            "version already exists — check the exact version against the saved plan",
            "stale lock — confirm the original publisher has stopped. Age alone cannot establish that",
            "auth/network failure — run `shipper doctor` for the same registry",
        ],
    )
}

fn resume_failure_hint(state_dir: &Path) -> String {
    execution_failure_hint(
        "resume",
        state_dir,
        &[
            "state mismatch — restore the original checkout and package selection, then compare the plan IDs",
            "corrupt state — retain the complete directory and check the event history before repair",
            "stale lock — confirm the original publisher has stopped. Age alone cannot establish that",
            "ambiguous state — inspect reconciliation.json and restore registry access before continuing",
        ],
    )
}

/// Whether a command can still do its job when no plan can be built.
///
/// `doctor` reports on the environment (auth, tools, connectivity, git),
/// and `ci` prints a static CI snippet — neither reads the plan, so
/// neither should inherit `cargo metadata`'s failure. Every other
/// command operates on the plan and must keep failing loudly.
fn runs_without_workspace(command: &Commands) -> bool {
    matches!(command, Commands::Doctor | Commands::Ci(_))
}

/// Flatten an error chain into one line for a diagnostics header.
///
/// `cargo metadata` failures arrive as multi-line output with trailing
/// blank lines; the doctor header needs a single short clause.
fn short_error_reason(error: &anyhow::Error) -> String {
    let deepest = error.chain().last().unwrap_or_else(|| error.as_ref());
    let text = deepest.to_string();
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown error")
        .to_string();

    const MAX: usize = 160;
    if line.chars().count() > MAX {
        let truncated: String = line.chars().take(MAX).collect();
        format!("{truncated}…")
    } else {
        line
    }
}

/// An empty stand-in plan for commands that do not read the plan.
///
/// Used only when [`runs_without_workspace`] allows the command through a
/// `build_plan` failure. The `plan_id` is deliberately empty: there is no
/// plan, and nothing may treat this as one.
fn workspace_less_plan(spec: &ReleaseSpec) -> plan::PlannedWorkspace {
    let workspace_root = spec
        .manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    plan::PlannedWorkspace {
        workspace_root,
        plan: ReleasePlan {
            plan_version: shipper_core::state::execution_state::CURRENT_PLAN_VERSION.to_string(),
            plan_id: String::new(),
            created_at: shipper_types::Timestamp::now(),
            registry: spec.registry.clone(),
            packages: Vec::new(),
            dependencies: BTreeMap::new(),
        },
        skipped: Vec::new(),
    }
}

fn plan_failure_hint(manifest_path: &Path, packages: &[String], command_name: &str) -> String {
    let mut hint = format!(
        "failed to load release plan for `{command_name}` - next steps:\n  \
         * verify `--manifest-path` points at the workspace Cargo.toml: {}\n  \
         * run `cargo metadata --manifest-path \"{}\"` to inspect the underlying Cargo error",
        manifest_path.display(),
        manifest_path.display()
    );

    if packages.is_empty() {
        hint.push_str("\n  * run `shipper plan` first to inspect publishable and skipped crates");
    } else {
        hint.push_str(
            "\n  * run `shipper plan` without `--package` to list publishable crates\n  \
             * verify each selected `--package` is publishable and not marked `publish = false`",
        );
    }

    with_common_blockers(
        hint,
        &[
            "missing manifest: pass `--manifest-path <workspace>/Cargo.toml`",
            "selected package not publishable: check `publish = false` and package spelling",
            "Cargo metadata failure: run the printed `cargo metadata` command directly",
        ],
    )
}

fn with_common_blockers(mut hint: String, blockers: &[&str]) -> String {
    if blockers.is_empty() {
        return hint;
    }

    hint.push_str("\n  Common blockers to check:");
    for blocker in blockers {
        hint.push_str("\n  * ");
        hint.push_str(blocker);
    }
    hint
}

fn command_name_for_hint(command: &Commands) -> &'static str {
    match command {
        Commands::Plan => "plan",
        Commands::Preflight { .. } => "preflight",
        Commands::Publish => "publish",
        Commands::Resume => "resume",
        Commands::Rehearse => "rehearse",
        Commands::Status { .. } => "status",
        Commands::Doctor => "doctor",
        Commands::InspectEvents { .. } => "inspect-events",
        Commands::InspectReceipt => "inspect-receipt",
        Commands::Ci(_) => "ci",
        Commands::Clean { .. } => "clean",
        Commands::Yank { .. } => "yank",
        Commands::PlanYank { .. } => "plan-yank",
        Commands::FixForward { .. } => "fix-forward",
        Commands::Remediate { .. } => "remediate",
        Commands::Config(_) => "config",
        Commands::Completion { .. } => "completion",
    }
}

fn parse_duration(s: &str) -> Result<Duration> {
    shipper_duration::parse_duration(s).with_context(|| format!("invalid duration: {s}"))
}

fn parse_policy(s: &str) -> Result<shipper_core::config::PublishPolicy> {
    match s.to_lowercase().as_str() {
        "safe" => Ok(shipper_core::config::PublishPolicy::Safe),
        "balanced" => Ok(shipper_core::config::PublishPolicy::Balanced),
        "fast" => Ok(shipper_core::config::PublishPolicy::Fast),
        _ => bail!("invalid policy: {s} (expected: safe, balanced, fast)"),
    }
}

fn parse_verify_mode(s: &str) -> Result<shipper_core::config::VerifyMode> {
    match s.to_lowercase().as_str() {
        "workspace" => Ok(shipper_core::config::VerifyMode::Workspace),
        "package" => Ok(shipper_core::config::VerifyMode::Package),
        "none" => Ok(shipper_core::config::VerifyMode::None),
        _ => bail!("invalid verify-mode: {s} (expected: workspace, package, none)"),
    }
}

fn parse_readiness_method(s: &str) -> Result<shipper_core::config::ReadinessMethod> {
    match s.to_lowercase().as_str() {
        "api" => Ok(shipper_core::config::ReadinessMethod::Api),
        "index" => Ok(shipper_core::config::ReadinessMethod::Index),
        "both" => Ok(shipper_core::config::ReadinessMethod::Both),
        _ => bail!("invalid readiness-method: {s} (expected: api, index, both)"),
    }
}

fn parse_retry_strategy(s: &str) -> Result<shipper_core::retry::RetryStrategyType> {
    match s.to_lowercase().as_str() {
        "immediate" => Ok(shipper_core::retry::RetryStrategyType::Immediate),
        "exponential" => Ok(shipper_core::retry::RetryStrategyType::Exponential),
        "linear" => Ok(shipper_core::retry::RetryStrategyType::Linear),
        "constant" => Ok(shipper_core::retry::RetryStrategyType::Constant),
        _ => bail!(
            "invalid retry-strategy: {s} (expected: immediate, exponential, linear, constant)"
        ),
    }
}

/// Keep the standalone assessment separate from an approved live upload.
/// The caller retains the usage exit code even if this stream is closed.
fn print_first_run_guidance() -> std::io::Result<()> {
    const GUIDANCE: &str = concat!(
        "shipper ",
        env!("CARGO_PKG_VERSION"),
        " — resumable, evidence-backed publishing for Rust workspaces\n\n",
        "Start in a clean workspace\n\n",
        "  shipper doctor                      Check tools and registry setup\n",
        "  shipper plan                        Review packages and publish order\n",
        "  shipper preflight --preflight-only  Run a separate assessment\n\n",
        "Read the verdict. Stop on FAILED or NOT PROVEN, even with exit 0.\n",
        "Rehearse before publishing. Uploads can be permanent.\n\n",
        "Run shipper publish only after review and approval.\n",
        "If it stops, inspect retained evidence and follow its typed next action.\n\n",
        "Usage: shipper [OPTIONS] <COMMAND>\n\n",
        "Run `shipper --help` for every command, or `shipper <command> --help` for one.\n",
    );
    std::io::stderr().lock().write_all(GUIDANCE.as_bytes())
}

#[derive(Debug, Serialize)]
struct PlanReport {
    schema_version: &'static str,
    outcome: PlanOutcomeReport,
    plan_id: String,
    registry: PlanRegistryReport,
    workspace_root: String,
    publishable_count: usize,
    skipped_count: usize,
    internal_dependency_edges: usize,
    publish_levels: usize,
    artifacts: Vec<PlanArtifactReport>,
    packages: Vec<PlanPackageReport>,
    skipped: Vec<PlanSkippedPackageReport>,
}

#[derive(Debug, Serialize)]
struct PlanOutcomeReport {
    status: PlanOutcomeStatus,
    publication_performed: bool,
    next_action: OperatorAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PlanOutcomeStatus {
    Planned,
}

#[derive(Debug, Serialize)]
struct PlanRegistryReport {
    name: String,
    api_base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_base: Option<String>,
}

#[derive(Debug, Serialize)]
struct PlanPackageReport {
    order: usize,
    name: String,
    version: String,
    manifest_path: String,
    level: Option<usize>,
    dependencies: Vec<String>,
    order_reason: String,
}

#[derive(Debug, Serialize)]
struct PlanSkippedPackageReport {
    name: String,
    version: String,
    reason: String,
}

#[derive(Debug, Serialize)]
struct PlanArtifactReport {
    kind: &'static str,
    path: String,
    description: &'static str,
}

#[derive(Debug, Serialize)]
struct PreflightJsonReport<'a> {
    schema_version: &'static str,
    outcome: PreflightOutcomeReport,
    #[serde(flatten)]
    report: &'a PreflightReport,
    proofs: Vec<PreflightEvidenceItem>,
    gaps: Vec<PreflightEvidenceItem>,
    failed_checks: Vec<PreflightEvidenceItem>,
    live_release_evidence: Vec<PreflightEvidenceItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registry_profile: Option<PreflightRegistryProfileReport>,
    artifacts: Vec<PreflightArtifactReport>,
}

#[derive(Debug, Serialize)]
struct PreflightOutcomeReport {
    status: Finishability,
    publication_performed: bool,
    next_action: OperatorAction,
}

#[derive(Debug, Serialize)]
struct PreflightEvidenceItem {
    id: &'static str,
    status: &'static str,
    summary: String,
    packages: Vec<String>,
}

#[derive(Debug, Serialize)]
struct PreflightRegistryProfileReport {
    name: String,
    first_publish_count: usize,
    update_count: usize,
    minimum_registry_pacing: String,
    notes: Vec<String>,
}

#[derive(Debug, Serialize)]
struct PreflightArtifactReport {
    kind: &'static str,
    path: Option<String>,
    description: &'static str,
}

fn write_plan(
    out: &mut impl std::io::Write,
    ws: &plan::PlannedWorkspace,
    verbose: bool,
    format: &str,
) -> Result<()> {
    let report = build_plan_report(ws);
    if format == "json" {
        let json = serde_json::to_string_pretty(&report).context("serialize plan report")?;
        writeln!(out, "{}", json)?;
        return Ok(());
    }

    writeln!(out, "plan_id: {}", ws.plan.plan_id)?;
    writeln!(
        out,
        "registry: {} ({})",
        ws.plan.registry.name, ws.plan.registry.api_base
    )?;
    writeln!(out, "workspace_root: {}", ws.workspace_root.display())?;
    writeln!(out)?;

    let total_packages = ws.plan.packages.len();
    writeln!(out, "Total packages to publish: {}", total_packages)?;
    writeln!(out, "Plan summary:")?;
    writeln!(out, "  Publishable packages: {}", total_packages)?;
    writeln!(out, "  Skipped packages: {}", ws.skipped.len())?;
    writeln!(
        out,
        "  Internal dependency edges: {}",
        internal_dependency_edges(&ws.plan)
    )?;
    writeln!(out, "  Publish levels: {}", ws.plan.group_by_levels().len())?;
    writeln!(
        out,
        "  Plan artifact: .shipper/plan.txt (`shipper plan --format json` capture)"
    )?;
    writeln!(out)?;

    if !ws.skipped.is_empty() {
        writeln!(out, "Skipped packages:")?;
        for p in &ws.skipped {
            writeln!(out, "  - {}@{} ({})", p.name, p.version, p.reason)?;
        }
        writeln!(out)?;
    }

    if verbose {
        // Enhanced verbose output with dependency analysis
        write_detailed_plan(out, ws)?;
    } else {
        // Simple output
        for (idx, p) in ws.plan.packages.iter().enumerate() {
            writeln!(
                out,
                "{:>3}. {}@{} ({})",
                idx + 1,
                p.name,
                p.version,
                dependency_summary(&ws.plan, p)
            )?;
        }
    }

    writeln!(out)?;
    writeln!(out, "Result: {}", plan_outcome_summary(&report.outcome))?;
    match report.outcome.next_action.command_line() {
        Some(command) => writeln!(
            out,
            "Next: {command} — {}",
            report.outcome.next_action.reason
        )?,
        None => writeln!(out, "Next: {}", report.outcome.next_action.reason)?,
    }
    Ok(())
}

fn build_plan_report(ws: &plan::PlannedWorkspace) -> PlanReport {
    let levels = ws.plan.group_by_levels();
    let packages = ws
        .plan
        .packages
        .iter()
        .enumerate()
        .map(|(idx, package)| {
            let dependencies = dependency_names(&ws.plan, package);
            let level = levels
                .iter()
                .find(|level| {
                    level
                        .packages
                        .iter()
                        .any(|level_pkg| level_pkg.name == package.name)
                })
                .map(|level| level.level);

            PlanPackageReport {
                order: idx + 1,
                name: package.name.clone(),
                version: package.version.clone(),
                manifest_path: package.manifest_path.display().to_string(),
                level,
                dependencies,
                order_reason: dependency_summary(&ws.plan, package),
            }
        })
        .collect();

    let skipped = ws
        .skipped
        .iter()
        .map(|package| PlanSkippedPackageReport {
            name: package.name.clone(),
            version: package.version.clone(),
            reason: package.reason.clone(),
        })
        .collect();

    PlanReport {
        schema_version: "shipper.plan.v1",
        outcome: build_plan_outcome(),
        plan_id: ws.plan.plan_id.clone(),
        registry: PlanRegistryReport {
            name: ws.plan.registry.name.clone(),
            api_base: ws.plan.registry.api_base.clone(),
            index_base: ws.plan.registry.index_base.clone(),
        },
        workspace_root: ws.workspace_root.display().to_string(),
        publishable_count: ws.plan.packages.len(),
        skipped_count: ws.skipped.len(),
        internal_dependency_edges: internal_dependency_edges(&ws.plan),
        publish_levels: levels.len(),
        artifacts: vec![plan_artifact_report()],
        packages,
        skipped,
    }
}

fn build_plan_outcome() -> PlanOutcomeReport {
    PlanOutcomeReport {
        status: PlanOutcomeStatus::Planned,
        publication_performed: false,
        next_action: OperatorAction::posture(
            ActionKind::Preflight,
            "run preflight with the same manifest, package, configuration, and registry selection",
        ),
    }
}

fn plan_outcome_summary(outcome: &PlanOutcomeReport) -> &'static str {
    match outcome.status {
        PlanOutcomeStatus::Planned => "plan created; no packages were published",
    }
}

#[cfg(test)]
mod operator_outcome_tests {
    use super::*;

    fn status_registry(exists: &[bool]) -> StatusRegistryReport {
        StatusRegistryReport {
            name: "test-registry".to_string(),
            api_base: "https://registry.example.test".to_string(),
            index_base: None,
            packages: exists
                .iter()
                .enumerate()
                .map(|(index, exists)| StatusPackageReport {
                    name: format!("package-{index}"),
                    version: "1.0.0".to_string(),
                    status: if *exists { "published" } else { "missing" },
                    exists: *exists,
                })
                .collect(),
            plan_id: "test-plan".to_string(),
        }
    }

    #[test]
    fn status_outcome_maps_all_registry_observations_without_vacuous_success() -> Result<()> {
        struct Case {
            name: &'static str,
            registries: Vec<StatusRegistryReport>,
            status: StatusOutcomeStatus,
            action: ActionKind,
        }

        let cases = [
            Case {
                name: "all published across registries",
                registries: vec![status_registry(&[true]), status_registry(&[true, true])],
                status: StatusOutcomeStatus::AllPublished,
                action: ActionKind::NoneComplete,
            },
            Case {
                name: "mixed across registries",
                registries: vec![status_registry(&[true]), status_registry(&[false])],
                status: StatusOutcomeStatus::PartiallyPublished,
                action: ActionKind::Preflight,
            },
            Case {
                name: "all missing across registries",
                registries: vec![status_registry(&[false, false]), status_registry(&[false])],
                status: StatusOutcomeStatus::NotPublished,
                action: ActionKind::Preflight,
            },
            Case {
                name: "zero observations",
                registries: vec![status_registry(&[])],
                status: StatusOutcomeStatus::NoPublishablePackages,
                action: ActionKind::Plan,
            },
        ];

        for case in cases {
            let outcome = build_status_operator_outcome(&case.registries);
            anyhow::ensure!(outcome.status == case.status, "{}: status", case.name);
            anyhow::ensure!(
                outcome.next_action.kind == case.action,
                "{}: action",
                case.name
            );
            anyhow::ensure!(
                outcome.next_action.command.is_empty(),
                "{}: action must not fabricate a command",
                case.name
            );
            anyhow::ensure!(
                !outcome.publication_performed,
                "{}: read-only status cannot claim publication",
                case.name
            );
        }

        Ok(())
    }

    #[test]
    fn publishable_plan_points_to_context_preserving_preflight() {
        let outcome = build_plan_outcome();
        assert_eq!(outcome.status, PlanOutcomeStatus::Planned);
        assert!(!outcome.publication_performed);
        assert_eq!(outcome.next_action.kind, ActionKind::Preflight);
        assert_eq!(outcome.next_action.command_line(), None);
        assert!(!outcome.next_action.requires_confirmation);
    }
}

fn plan_artifact_report() -> PlanArtifactReport {
    PlanArtifactReport {
        kind: "plan_json_stdout",
        path: ".shipper/plan.txt".to_string(),
        description: "Recommended CI capture path for `shipper plan --format json`.",
    }
}

fn internal_dependency_edges(plan: &ReleasePlan) -> usize {
    plan.dependencies.values().map(Vec::len).sum()
}

fn dependency_summary(plan: &ReleasePlan, package: &PlannedPackage) -> String {
    let dependencies = dependency_names(plan, package);
    if dependencies.is_empty() {
        "no workspace dependencies".to_string()
    } else {
        format!("depends on: {}", dependencies.join(", "))
    }
}

fn dependency_names(plan: &ReleasePlan, package: &PlannedPackage) -> Vec<String> {
    plan.dependencies
        .get(&package.name)
        .map(|dependencies| {
            dependencies
                .iter()
                .filter_map(|dependency| {
                    plan.packages
                        .iter()
                        .find(|candidate| candidate.name == *dependency)
                        .map(|candidate| format!("{}@{}", candidate.name, candidate.version))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn write_detailed_plan(out: &mut impl std::io::Write, ws: &plan::PlannedWorkspace) -> Result<()> {
    // Get dependency levels for parallel publishing analysis
    let levels = ws.plan.group_by_levels();
    let total_levels = levels.len();

    writeln!(out, "=== Dependency Analysis ===")?;
    writeln!(out)?;

    // Show dependency levels for parallel publishing
    writeln!(
        out,
        "Publishing Levels (packages at same level can be published in parallel):"
    )?;
    writeln!(out)?;
    for level in &levels {
        let level_pkgs: Vec<String> = level
            .packages
            .iter()
            .map(|p| format!("{}@{}", p.name, p.version))
            .collect();
        writeln!(out, "  Level {}: {}", level.level, level_pkgs.join(", "))?;
    }
    writeln!(out)?;

    // Show full dependency graph
    writeln!(out, "Dependency Graph:")?;
    writeln!(out)?;
    for (idx, p) in ws.plan.packages.iter().enumerate() {
        writeln!(
            out,
            "  {:>3}. {}@{} ({})",
            idx + 1,
            p.name,
            p.version,
            dependency_summary(&ws.plan, p)
        )?;
    }
    writeln!(out)?;

    // Show potential issues / preflight considerations
    writeln!(out, "=== Preflight Considerations ===")?;
    writeln!(out)?;

    // Analyze potential issues
    let mut issues: Vec<String> = Vec::new();

    // Check for packages with many dependencies (may take longer)
    for p in &ws.plan.packages {
        #[allow(clippy::collapsible_if)]
        if let Some(deps) = ws.plan.dependencies.get(&p.name) {
            if deps.len() > 3 {
                issues.push(format!(
                    "  - {}@{} has {} dependencies (may require longer publish time)",
                    p.name,
                    p.version,
                    deps.len()
                ));
            }
        }
    }

    // Check for packages that are depended upon by many others
    let mut dependents_count: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for deps in ws.plan.dependencies.values() {
        for dep in deps {
            *dependents_count.entry(dep.as_str()).or_insert(0) += 1;
        }
    }
    for (name, count) in &dependents_count {
        #[allow(clippy::collapsible_if)]
        if *count > 3 {
            if let Some(pkg) = ws.plan.packages.iter().find(|p| p.name == *name) {
                issues.push(format!(
                    "  - {}@{} is a core dependency for {} packages (critical path)",
                    pkg.name, pkg.version, count
                ));
            }
        }
    }

    if issues.is_empty() {
        writeln!(out, "  No obvious issues detected.")?;
        writeln!(out, "  All packages have reasonable dependency structures.")?;
    } else {
        for issue in &issues {
            writeln!(out, "{}", issue)?;
        }
    }
    writeln!(out)?;

    // Estimate time analysis (rough estimates)
    writeln!(out, "=== Estimated Publishing Analysis ===")?;
    writeln!(out)?;

    // Calculate max parallel packages per level
    let max_parallel = levels.iter().map(|l| l.packages.len()).max().unwrap_or(0);
    writeln!(
        out,
        "  Parallel publishing: {}",
        if max_parallel > 1 {
            "enabled"
        } else {
            "sequential"
        }
    )?;
    writeln!(out, "  Max concurrent packages: {}", max_parallel)?;
    writeln!(out, "  Total publish levels: {}", total_levels)?;

    // Rough time estimate (assuming ~30s per package + network overhead)
    let total_packages = ws.plan.packages.len();
    let estimated_sequential_secs = total_packages * 30;
    let estimated_parallel_secs = levels.iter().map(|_l| 30).sum::<usize>();
    writeln!(
        out,
        "  Estimated time (sequential): ~{}s ({:.1}min)",
        estimated_sequential_secs,
        estimated_sequential_secs as f64 / 60.0
    )?;
    writeln!(
        out,
        "  Estimated time (parallel): ~{}s ({:.1}min)",
        estimated_parallel_secs,
        estimated_parallel_secs as f64 / 60.0
    )?;
    writeln!(out)?;

    // Show final publish order
    writeln!(out, "=== Full Publish Order ===")?;
    writeln!(out)?;
    for (idx, p) in ws.plan.packages.iter().enumerate() {
        let level = levels
            .iter()
            .find(|l| l.packages.iter().any(|lp| lp.name == p.name));
        let level_str = level
            .map(|l| format!("[Level {}]", l.level))
            .unwrap_or_else(|| "[?]".to_string());
        writeln!(
            out,
            "  {:>3}. {} {} @{}",
            idx + 1,
            level_str,
            p.name,
            p.version
        )?;
    }
    Ok(())
}

fn write_preflight(
    out: &mut impl std::io::Write,
    rep: &PreflightReport,
    format: &str,
) -> Result<()> {
    let report = build_preflight_json_report(rep);
    match format {
        "json" => {
            let json =
                serde_json::to_string_pretty(&report).context("serialize preflight report")?;
            writeln!(out, "{}", json)?;
        }
        _ => {
            writeln!(out, "Preflight Report")?;
            writeln!(out, "===============")?;
            writeln!(out)?;
            writeln!(out, "Plan ID: {}", rep.plan_id)?;
            writeln!(
                out,
                "Timestamp: {}",
                rep.timestamp.strftime("%Y-%m-%dT%H:%M:%SZ")
            )?;
            writeln!(out)?;
            writeln!(
                out,
                "Token Detected: {}",
                if rep.token_detected { "✓" } else { "✗" }
            )?;
            writeln!(out)?;

            // Keep redirected reports plain. Reset color on this line so
            // the package table and the calling shell retain their colors.
            let (finishability_color, finishability_text) = match rep.finishability {
                Finishability::Proven => ("\x1b[32m", "PROVEN"),
                Finishability::NotProven => ("\x1b[33m", "NOT PROVEN"),
                Finishability::Failed => ("\x1b[31m", "FAILED"),
            };
            if output::progress::is_tty()
                && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            {
                writeln!(
                    out,
                    "Finishability: {finishability_color}{finishability_text}\x1b[0m"
                )?;
            } else {
                writeln!(out, "Finishability: {finishability_text}")?;
            }
            writeln!(out)?;

            writeln!(out, "Packages:")?;
            output::preflight::write_packages(out, &rep.packages)?;
            writeln!(out)?;

            // Display dry-run failures if any
            let failed_packages: Vec<_> = rep
                .packages
                .iter()
                .filter(|p| {
                    p.dry_run_status == PreflightCheckStatus::Failed && p.dry_run_output.is_some()
                })
                .collect();

            if !failed_packages.is_empty() {
                writeln!(out, "Dry-run Failures:")?;
                writeln!(out, "-----------------")?;
                for p in failed_packages {
                    writeln!(out, "Package: {}@{}", p.name, p.version)?;
                    writeln!(out, "{}", p.dry_run_output.as_ref().unwrap())?;
                    writeln!(out)?;
                }
            } else if rep.finishability == Finishability::Failed && rep.dry_run_output.is_some() {
                // Check if workspace dry-run failed
                writeln!(out, "Workspace Dry-run Failure:")?;
                writeln!(out, "--------------------------")?;
                writeln!(out, "{}", rep.dry_run_output.as_ref().unwrap())?;
                writeln!(out)?;
            }

            // Summary
            let total = rep.packages.len();
            let already_published = rep.packages.iter().filter(|p| p.already_published).count();
            let new_crates = rep.packages.iter().filter(|p| p.is_new_crate).count();
            let ownership_verified = rep.packages.iter().filter(|p| p.ownership_verified).count();
            let dry_run_passed = rep
                .packages
                .iter()
                .filter(|p| p.dry_run_status.is_passed())
                .count();

            writeln!(out, "Summary:")?;
            writeln!(out, "  Total packages: {}", total)?;
            writeln!(out, "  Already published: {}", already_published)?;
            writeln!(out, "  New crates: {}", new_crates)?;
            writeln!(out, "  Ownership verified: {}", ownership_verified)?;
            writeln!(out, "  Dry-run passed: {}", dry_run_passed)?;
            if let Some(estimate) = &rep.estimated_publish_duration {
                writeln!(
                    out,
                    "  Estimated registry pacing: at least {}",
                    awhile::format_duration(estimate.minimum_registry_pacing)
                )?;
                writeln!(
                    out,
                    "    profile={} first_publish={} updates={}",
                    estimate.registry_profile, estimate.first_publish_count, estimate.update_count
                )?;
            }
            writeln!(out)?;

            write_preflight_proof_explanation(out, &report)?;

            writeln!(
                out,
                "Result: {}",
                preflight_outcome_summary(&report.outcome)
            )?;
            match report.outcome.next_action.command_line() {
                Some(command) => writeln!(
                    out,
                    "Next: {command} — {}",
                    report.outcome.next_action.reason
                )?,
                None => writeln!(out, "Next: {}", report.outcome.next_action.reason)?,
            }
        }
    }
    Ok(())
}

fn build_preflight_outcome(rep: &PreflightReport) -> PreflightOutcomeReport {
    let next_action = match rep.finishability {
        Finishability::Proven => OperatorAction::posture(
            ActionKind::Publish,
            "Get explicit approval before publishing or rehearsing with the same manifest, package, configuration and registry selection.",
        )
        .with_confirmation(),
        Finishability::NotProven if rep.packages.is_empty() => OperatorAction::posture(
            ActionKind::Plan,
            "review the manifest, package selection and registry in the plan before repeating preflight",
        ),
        Finishability::NotProven if all_packages_are_first_publish_candidates(rep) => {
            OperatorAction::posture(
                ActionKind::Publish,
                "Shipper cannot verify ownership before a first publish. Review the gaps with the release owner. Get explicit approval before publishing or rehearsing with the same selection.",
            )
            .with_confirmation()
        }
        Finishability::NotProven => OperatorAction::posture(
            ActionKind::InvestigateUnknowns,
            "inspect the verification, ownership and authentication gaps, correct configuration if needed, then rerun preflight with the same selection",
        ),
        Finishability::Failed => OperatorAction::posture(
            ActionKind::ResolveBlockers,
            "resolve the failed checks above, then rerun preflight with the same selection",
        ),
    };

    PreflightOutcomeReport {
        status: rep.finishability.clone(),
        publication_performed: false,
        next_action,
    }
}

fn all_packages_are_first_publish_candidates(rep: &PreflightReport) -> bool {
    !rep.packages.is_empty()
        && rep.packages.iter().all(|package| {
            package.is_new_crate && !package.already_published && package.dry_run_status.is_passed()
        })
}

fn preflight_outcome_summary(outcome: &PreflightOutcomeReport) -> &'static str {
    match outcome.status {
        Finishability::Proven => {
            "preflight proved the selected release inputs; no packages were published"
        }
        Finishability::NotProven => {
            "preflight completed with advisory proof gaps; no packages were published"
        }
        Finishability::Failed => "preflight found blocking checks; no packages were published",
    }
}

#[cfg(test)]
mod preflight_outcome_tests {
    use super::*;
    use anyhow::ensure;
    use shipper_types::Timestamp;

    fn report(
        finishability: Finishability,
        token_detected: bool,
        packages: Vec<PreflightPackage>,
    ) -> PreflightReport {
        PreflightReport {
            plan_id: "plan-test".to_string(),
            token_detected,
            finishability,
            packages,
            timestamp: Timestamp::now(),
            estimated_publish_duration: None,
            dry_run_output: None,
        }
    }

    fn package(
        name: &str,
        is_new_crate: bool,
        ownership_verified: bool,
        dry_run_passed: bool,
    ) -> PreflightPackage {
        PreflightPackage {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            already_published: false,
            is_new_crate,
            auth_type: None,
            ownership_verified,
            owners_query_status: if is_new_crate {
                PreflightCheckStatus::NotApplicable
            } else {
                PreflightCheckStatus::Unknown
            },
            dry_run_passed,
            dry_run_status: if dry_run_passed {
                PreflightCheckStatus::Passed
            } else {
                PreflightCheckStatus::Failed
            },
            dry_run_output: None,
        }
    }

    #[test]
    fn proven_preflight_requires_deliberate_context_preserving_publish() -> Result<()> {
        let outcome = build_preflight_outcome(&report(
            Finishability::Proven,
            true,
            vec![package("existing", false, true, true)],
        ));

        ensure!(outcome.status == Finishability::Proven);
        ensure!(!outcome.publication_performed);
        ensure!(outcome.next_action.kind == ActionKind::Publish);
        ensure!(outcome.next_action.command_line().is_none());
        ensure!(outcome.next_action.requires_confirmation);
        ensure!(outcome.next_action.reason.contains("explicit approval"));
        Ok(())
    }

    #[test]
    fn first_publish_ownership_gap_remains_an_advisory_publish_posture() -> Result<()> {
        let outcome = build_preflight_outcome(&report(
            Finishability::NotProven,
            false,
            vec![package("new-crate", true, false, true)],
        ));

        ensure!(outcome.next_action.kind == ActionKind::Publish);
        ensure!(outcome.next_action.command_line().is_none());
        ensure!(outcome.next_action.requires_confirmation);
        ensure!(outcome.next_action.reason.contains("explicit approval"));
        ensure!(outcome.next_action.reason.contains("first publish"));
        ensure!(outcome.status == Finishability::NotProven);
        ensure!(!outcome.publication_performed);
        Ok(())
    }

    #[test]
    fn mixed_ownership_gap_does_not_recommend_blind_publish() -> Result<()> {
        let outcome = build_preflight_outcome(&report(
            Finishability::NotProven,
            true,
            vec![
                package("new-crate", true, false, true),
                package("existing", false, true, true),
            ],
        ));

        ensure!(outcome.next_action.kind == ActionKind::InvestigateUnknowns);
        ensure!(outcome.next_action.command_line().is_none());
        ensure!(!outcome.next_action.requires_confirmation);
        Ok(())
    }

    #[test]
    fn existing_crate_ownership_gap_stays_investigative() -> Result<()> {
        let outcome = build_preflight_outcome(&report(
            Finishability::NotProven,
            true,
            vec![package("existing", false, false, true)],
        ));

        ensure!(outcome.next_action.kind == ActionKind::InvestigateUnknowns);
        ensure!(!outcome.next_action.requires_confirmation);
        Ok(())
    }

    #[test]
    fn failed_preflight_resolves_blockers_without_suggesting_publish() -> Result<()> {
        let outcome = build_preflight_outcome(&report(
            Finishability::Failed,
            false,
            vec![package("broken", true, false, false)],
        ));

        ensure!(outcome.next_action.kind == ActionKind::ResolveBlockers);
        ensure!(outcome.next_action.command_line().is_none());
        ensure!(!outcome.next_action.requires_confirmation);
        Ok(())
    }

    #[test]
    fn skipped_and_legacy_checks_create_gaps_without_fabricating_passes_or_failures() {
        for (status, gap) in [
            (PreflightCheckStatus::Skipped, "dry_run_skipped"),
            (
                PreflightCheckStatus::NotApplicable,
                "dry_run_not_applicable",
            ),
            (PreflightCheckStatus::Unknown, "dry_run_unverified"),
        ] {
            let mut checked = package("new", true, false, true);
            // Legacy booleans cannot override factual execution status.
            checked.dry_run_status = status;
            let assessment = report(Finishability::NotProven, true, vec![checked]);
            let output = build_preflight_json_report(&assessment);
            assert!(
                output
                    .proofs
                    .iter()
                    .all(|item| !item.id.starts_with("local_dry_run"))
            );
            assert!(output.failed_checks.is_empty());
            assert!(
                output
                    .gaps
                    .iter()
                    .any(|item| item.id == gap && item.packages == ["new@1.0.0"])
            );
            assert_eq!(
                output.outcome.next_action.kind,
                ActionKind::InvestigateUnknowns
            );
        }
    }

    #[test]
    fn successful_public_query_is_separate_from_publish_authority() {
        let mut checked = package("existing", false, false, true);
        checked.owners_query_status = PreflightCheckStatus::Passed;
        let assessment = report(Finishability::NotProven, true, vec![checked]);
        let output = build_preflight_json_report(&assessment);
        assert!(
            output
                .proofs
                .iter()
                .any(|item| item.id == "owners_query" && item.status == "completed")
        );
        assert!(
            output
                .proofs
                .iter()
                .any(|item| item.id == "local_dry_run" && item.status == "passed")
        );
        assert_eq!(output.gaps.len(), 1);
        assert_eq!(output.gaps[0].id, "ownership_unverified");
        assert_eq!(output.outcome.status, Finishability::NotProven);
        assert_eq!(
            output.outcome.next_action.kind,
            ActionKind::InvestigateUnknowns
        );
    }

    #[test]
    fn empty_preflight_names_the_selection_gap_and_preserves_workspace_failure() {
        for (status, action) in [
            (Finishability::NotProven, ActionKind::Plan),
            (Finishability::Failed, ActionKind::ResolveBlockers),
        ] {
            let assessment = report(status, true, vec![]);
            let output = build_preflight_json_report(&assessment);
            assert_eq!(output.outcome.next_action.kind, action);
            assert!(!output.outcome.next_action.requires_confirmation);
            assert!(output.proofs.is_empty());
            assert!(
                output
                    .gaps
                    .iter()
                    .any(|item| item.id == "no_publishable_packages")
            );
            assert_eq!(
                output.failed_checks.is_empty(),
                assessment.finishability != Finishability::Failed
            );
        }
    }

    #[test]
    fn owner_lookup_failures_coexist_with_failed_checks_but_absences_do_not() {
        let mut failed = package("failed", false, false, false);
        failed.owners_query_status = PreflightCheckStatus::Failed;
        let mut skipped = package("skipped", false, false, true);
        skipped.owners_query_status = PreflightCheckStatus::Skipped;
        let assessment = report(
            Finishability::Failed,
            true,
            vec![
                failed,
                skipped,
                package("new", true, false, true),
                package("legacy", false, false, true),
            ],
        );
        let output = build_preflight_json_report(&assessment);
        assert!(output.proofs.iter().all(|item| item.id != "owners_query"));
        assert_eq!(output.failed_checks.len(), 2);
        assert_eq!(output.failed_checks[0].id, "local_dry_run");
        assert_eq!(output.failed_checks[1].id, "owners_query");
        assert!(
            output
                .failed_checks
                .iter()
                .all(|item| item.packages == ["failed@1.0.0"])
        );
        assert_eq!(output.outcome.next_action.kind, ActionKind::ResolveBlockers);
    }

    #[test]
    fn preflight_columns_keep_full_package_identity_and_check_labels() -> Result<()> {
        let mut long = package("shipper-registry-support", false, false, true);
        long.version = "2.0.0-rc.1+build.123".into();
        long.owners_query_status = PreflightCheckStatus::Failed;
        let mut wide = package("工具", true, false, true);
        wide.dry_run_status = PreflightCheckStatus::Unknown;
        let mut bytes = Vec::new();
        output::preflight::write_packages(&mut bytes, &[long, wide])?;
        let text = String::from_utf8(bytes)?;
        let mut lines = text.lines();
        let header = lines.next().context("table header")?;
        let owners = header.find("Owners").context("owners column")?;
        let dry_run = header.find("Dry-run").context("verification column")?;
        for (id, lookup, status) in [
            (
                "shipper-registry-support@2.0.0-rc.1+build.123",
                "failed",
                "passed",
            ),
            ("工具@1.0.0", "n/a", "unknown"),
        ] {
            let line = lines.next().context("package row")?;
            assert!(line.starts_with(id));
            let (prefix, _) = line.split_once(lookup).context("lookup")?;
            assert_eq!(console::measure_text_width(prefix), owners);
            assert_eq!(
                console::measure_text_width(line.strip_suffix(status).context("dry run")?),
                dry_run
            );
        }
        assert!(lines.next().is_none());
        Ok(())
    }

    #[test]
    fn only_executed_failures_enter_failed_checks() {
        let failed = package("failed", false, false, false);
        let mut skipped = package("skipped", false, false, false);
        skipped.dry_run_status = PreflightCheckStatus::Skipped;
        let assessment = report(Finishability::Failed, true, vec![failed, skipped]);
        let output = build_preflight_json_report(&assessment);
        assert_eq!(output.failed_checks.len(), 1);
        assert_eq!(output.failed_checks[0].packages, ["failed@1.0.0"]);
        assert!(output.gaps.iter().any(|item| item.id == "dry_run_skipped"));
    }
}

fn build_preflight_json_report(rep: &PreflightReport) -> PreflightJsonReport<'_> {
    let total = rep.packages.len();
    let dry_run_passed = rep
        .packages
        .iter()
        .filter(|p| p.dry_run_status.is_passed())
        .count();
    let dry_run_failed = rep
        .packages
        .iter()
        .filter(|p| p.dry_run_status == PreflightCheckStatus::Failed)
        .collect::<Vec<_>>();
    let ownership_unverified = rep
        .packages
        .iter()
        .filter(|p| !p.ownership_verified)
        .collect::<Vec<_>>();

    let mut proofs = Vec::new();
    if total > 0 && dry_run_passed == total {
        proofs.push(PreflightEvidenceItem {
            id: "local_dry_run",
            status: "passed",
            summary: format!(
                "Local package dry-run passed for {} of {} {}.",
                dry_run_passed,
                total,
                package_noun(total)
            ),
            packages: rep.packages.iter().map(package_ref).collect(),
        });
    } else if dry_run_passed > 0 {
        proofs.push(PreflightEvidenceItem {
            id: "local_dry_run_partial",
            status: "partial",
            summary: format!(
                "Local package dry-run passed for {} of {} {}.",
                dry_run_passed,
                total,
                package_noun(total)
            ),
            packages: rep
                .packages
                .iter()
                .filter(|p| p.dry_run_status.is_passed())
                .map(package_ref)
                .collect(),
        });
    }

    if total > 0 {
        proofs.push(PreflightEvidenceItem {
            id: "registry_version_checks",
            status: "completed",
            summary: format!(
                "Registry version/new-crate checks completed for {} {}.",
                total,
                package_noun(total)
            ),
            packages: rep.packages.iter().map(package_ref).collect(),
        });
    }

    if let Some(estimate) = &rep.estimated_publish_duration {
        proofs.push(PreflightEvidenceItem {
            id: "registry_pacing_estimate",
            status: "completed",
            summary: format!(
                "Registry pacing estimate generated from the {} profile.",
                estimate.registry_profile
            ),
            packages: Vec::new(),
        });
    }

    let queried = rep
        .packages
        .iter()
        .filter(|p| p.owners_query_status.is_passed())
        .map(package_ref)
        .collect::<Vec<_>>();
    if !queried.is_empty() {
        proofs.push(PreflightEvidenceItem {
            id: "owners_query",
            status: if queried.len() == total { "completed" } else { "partial" },
            summary: format!(
                "Public owners queries succeeded for {} of {} {}; this does not establish credential scope or publish authority.",
                queried.len(), total, package_noun(total)
            ),
            packages: queried,
        });
    }

    let mut gaps = Vec::new();
    if total == 0 {
        gaps.push(PreflightEvidenceItem {
            id: "no_publishable_packages",
            status: "not_proven",
            summary: "No publishable packages were selected for this registry.".to_string(),
            packages: Vec::new(),
        });
    }
    for (status, id, summary) in [
        (
            PreflightCheckStatus::Skipped,
            "dry_run_skipped",
            "Dry-run verification was skipped by policy or configuration.",
        ),
        (
            PreflightCheckStatus::NotApplicable,
            "dry_run_not_applicable",
            "No applicable dry-run verification was executed.",
        ),
        (
            PreflightCheckStatus::Unknown,
            "dry_run_unverified",
            "Dry-run execution evidence is missing or from an older unqualified report.",
        ),
    ] {
        let packages = rep
            .packages
            .iter()
            .filter(|p| p.dry_run_status == status)
            .map(package_ref)
            .collect::<Vec<_>>();
        if !packages.is_empty() {
            gaps.push(PreflightEvidenceItem {
                id,
                status: "not_proven",
                summary: summary.to_string(),
                packages,
            });
        }
    }
    if !ownership_unverified.is_empty() {
        gaps.push(PreflightEvidenceItem {
            id: "ownership_unverified",
            status: "not_proven",
            summary: format!(
                "Publish authority was not established for {} of {} {}; a public owners query does not prove credential scope.",
                ownership_unverified.len(),
                total,
                package_noun(total)
            ),
            packages: ownership_unverified
                .iter()
                .copied()
                .map(package_ref)
                .collect(),
        });
    }
    if let Some(gap) = preflight_auth_gap(rep) {
        gaps.push(gap);
    }

    let mut failed_checks: Vec<_> = dry_run_failed
        .iter()
        .copied()
        .map(|package| PreflightEvidenceItem {
            id: "local_dry_run",
            status: "failed",
            summary: format!("Dry-run failed for {}.", package_ref(package)),
            packages: vec![package_ref(package)],
        })
        .collect();
    // Non-strict preflight can finish after a lookup error. Preserve that
    // observation without changing the engine verdict or hiding a dry-run failure.
    for package in &rep.packages {
        if package.owners_query_status == PreflightCheckStatus::Failed {
            failed_checks.push(PreflightEvidenceItem {
                id: "owners_query",
                status: "failed",
                summary: format!("Public owners query failed for {}.", package_ref(package)),
                packages: vec![package_ref(package)],
            });
        }
    }
    // The engine can report an executed workspace failure with no selected
    // packages. There is no package row on which to preserve that failure.
    if total == 0 && rep.finishability == Finishability::Failed {
        failed_checks.push(PreflightEvidenceItem {
            id: "workspace_dry_run",
            status: "failed",
            summary: "Workspace dry-run verification failed.".to_string(),
            packages: Vec::new(),
        });
    }

    let live_release_evidence = vec![PreflightEvidenceItem {
        id: "registry_acceptance_visibility",
        status: "pending_publish",
        summary:
            "Registry acceptance and post-publish visibility are recorded during publish/resume."
                .to_string(),
        packages: rep.packages.iter().map(package_ref).collect(),
    }];

    PreflightJsonReport {
        schema_version: "shipper.preflight.v1",
        outcome: build_preflight_outcome(rep),
        report: rep,
        proofs,
        gaps,
        failed_checks,
        live_release_evidence,
        registry_profile: rep.estimated_publish_duration.as_ref().map(|estimate| {
            PreflightRegistryProfileReport {
                name: estimate.registry_profile.clone(),
                first_publish_count: estimate.first_publish_count,
                update_count: estimate.update_count,
                minimum_registry_pacing: awhile::format_duration(estimate.minimum_registry_pacing)
                    .to_string(),
                notes: estimate.notes.clone(),
            }
        }),
        artifacts: vec![PreflightArtifactReport {
            kind: "preflight_json_stdout",
            path: None,
            description: "This JSON document is the preflight evidence artifact when captured by CI.",
        }],
    }
}

fn write_preflight_proof_explanation(
    out: &mut impl std::io::Write,
    report: &PreflightJsonReport,
) -> Result<()> {
    writeln!(out, "Proof explanation:")?;
    for (heading, items) in [
        ("Proven now", &report.proofs),
        ("Proof gaps", &report.gaps),
        ("Failed checks", &report.failed_checks),
        ("Live-release evidence", &report.live_release_evidence),
    ] {
        writeln!(out, "  {heading}:")?;
        if items.is_empty() {
            writeln!(out, "    - none.")?;
        }
        for item in items {
            writeln!(out, "    - {}", evidence_bullet(&item.summary))?;
        }
    }
    writeln!(out)?;
    Ok(())
}

fn package_ref(package: &PreflightPackage) -> String {
    format!("{}@{}", package.name, package.version)
}

fn evidence_bullet(summary: &str) -> String {
    let mut chars = summary.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut bullet = String::new();
    bullet.push(first.to_ascii_lowercase());
    bullet.extend(chars);
    bullet
}

fn preflight_auth_gap(rep: &PreflightReport) -> Option<PreflightEvidenceItem> {
    if rep.token_detected {
        return None;
    }

    let has_trusted_context = rep.packages.iter().any(|package| {
        matches!(
            package.auth_type,
            Some(shipper_core::types::AuthType::TrustedPublishing)
        )
    });
    let has_partial_trusted_context = rep.packages.iter().any(|package| {
        matches!(
            package.auth_type,
            Some(shipper_core::types::AuthType::Unknown)
        )
    });

    if has_trusted_context {
        Some(PreflightEvidenceItem {
            id: "trusted_publishing_token_not_minted",
            status: "not_proven",
            summary: "Trusted Publishing OIDC context was detected, but no short-lived registry token was minted into Cargo auth before preflight.".to_string(),
            packages: Vec::new(),
        })
    } else if has_partial_trusted_context {
        Some(PreflightEvidenceItem {
            id: "trusted_publishing_oidc_incomplete",
            status: "not_proven",
            summary: "Trusted Publishing OIDC environment is incomplete; both GitHub OIDC request variables are required before a registry token can be minted.".to_string(),
            packages: Vec::new(),
        })
    } else {
        Some(PreflightEvidenceItem {
            id: "registry_auth_missing",
            status: "not_proven",
            summary: "No registry token or Trusted Publishing context was detected.".to_string(),
            packages: Vec::new(),
        })
    }
}

fn package_noun(count: usize) -> &'static str {
    if count == 1 { "package" } else { "packages" }
}

#[derive(Serialize)]
struct PublishJsonReport<'a> {
    schema_version: &'static str,
    command: &'static str,
    execution_result: &'a ExecutionResult,
    safe_to_rerun: bool,
    outcome: PublishOperatorOutcome,
    registry: String,
    plan_id: &'a str,
    state_dir: String,
    published: usize,
    pending: usize,
    failed: usize,
    ambiguous: usize,
    #[serde(skip_serializing_if = "count_is_zero")]
    cleanup_incomplete: usize,
    uploaded: usize,
    skipped: usize,
    packages: Vec<CommandJsonPackageReport>,
    artifacts: CommandJsonArtifacts,
    receipt: &'a shipper_core::types::Receipt,
}

#[derive(Serialize)]
struct ResumeJsonReport<'a> {
    schema_version: &'static str,
    command: &'static str,
    execution_result: &'a ExecutionResult,
    safe_to_resume: bool,
    outcome: ResumeOperatorOutcome,
    registry: String,
    plan_id: &'a str,
    state_dir: String,
    published: usize,
    pending: usize,
    failed: usize,
    ambiguous: usize,
    #[serde(skip_serializing_if = "count_is_zero")]
    cleanup_incomplete: usize,
    uploaded: usize,
    skipped: usize,
    next_package: Option<String>,
    packages: Vec<CommandJsonPackageReport>,
    artifacts: CommandJsonArtifacts,
    receipt: &'a shipper_core::types::Receipt,
}

#[derive(Default)]
struct CommandJsonPackageCounts {
    published: usize,
    pending: usize,
    failed: usize,
    ambiguous: usize,
    cleanup_incomplete: usize,
    uploaded: usize,
    skipped: usize,
    next_package: Option<String>,
    retryable_failures: usize,
    permanent_failures: usize,
    ambiguous_failures: usize,
    // Derived from this invocation's validated receipt membership, not an
    // inferred historical resume scope.
    first_omitted_resumable: Option<String>,
}

#[derive(Debug, Serialize)]
struct PublishOperatorOutcome {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_class: Option<&'static str>,
    safe_to_rerun: PublishSafeRerun,
    next_action: OperatorAction,
    evidence: Vec<String>,
}

#[derive(Debug, Serialize)]
struct PublishSafeRerun {
    value: bool,
    reason: String,
}

#[derive(Debug, Serialize)]
struct ResumeOperatorOutcome {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_class: Option<&'static str>,
    safe_to_resume: ResumeSafeToResume,
    next_action: OperatorAction,
    evidence: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ResumeSafeToResume {
    value: bool,
    reason: String,
}

#[derive(Serialize)]
struct PlanYankJsonReport<'a> {
    schema_version: &'static str,
    command: &'static str,
    #[serde(flatten)]
    plan: &'a shipper_core::engine::plan_yank::YankPlan,
}

#[derive(Serialize)]
struct FixForwardJsonReport<'a> {
    schema_version: &'static str,
    command: &'static str,
    #[serde(flatten)]
    plan: &'a shipper_core::engine::fix_forward::FixForwardPlan,
}

#[derive(Serialize)]
struct CommandJsonPackageReport {
    name: String,
    version: String,
    state: &'static str,
    attempts: u32,
    reconciled: bool,
}

#[derive(Serialize)]
struct CommandJsonArtifacts {
    state: CommandJsonArtifact,
    events: CommandJsonArtifact,
    receipt: CommandJsonArtifact,
    reconciliation: CommandJsonArtifact,
}

#[derive(Serialize)]
struct CommandJsonArtifact {
    path: String,
    exists: bool,
}

fn publish_evidence_state_dir(workspace_root: &Path, state_dir: &Path) -> PathBuf {
    if state_dir.is_absolute() {
        state_dir.to_path_buf()
    } else {
        workspace_root.join(state_dir)
    }
}

fn mark_report_error(
    error: anyhow::Error,
    command: ExecutionCommand,
    format: &str,
    receipt: &shipper_core::types::Receipt,
    evidence_dir: &Path,
) -> anyhow::Error {
    let detail = format!(
        "Error: could not complete the stdout report for registry '{}'. Recorded result: {}. {}",
        receipt.registry.name,
        execution_result_name(&receipt.execution_result),
        error
    );
    StoppedExecutionError {
        verified_resume: false,
        category: "report_failed",
        summary: "reporting failed after execution returned a receipt",
        next_action: OperatorAction::posture(
            ActionKind::StopAndInvestigate,
            "discard incomplete output. Check the receipt, journal and registry for each target before any further upload",
        ),
        format: format.to_owned(),
        command,
        rendered_error: shipper_output_sanitizer::redact_sensitive(&detail),
        evidence: publish_outcome_evidence(evidence_dir),
    }.into()
}

fn write_execution_report(
    out: &mut impl Write,
    command: ExecutionCommand,
    receipt: &shipper_core::types::Receipt,
    packages: &[&PackageProgress],
    state_dir: &Path,
    evidence_dir: &Path,
    format: &str,
) -> Result<()> {
    let counts = command_package_counts(packages, receipt);
    let json = format == "json";
    if !json {
        write_receipt(out, receipt, evidence_dir)?;
        write_omitted_package_states(out, receipt, packages)?;
    }
    match command {
        ExecutionCommand::Publish => {
            let outcome =
                build_publish_operator_outcome(&receipt.execution_result, &counts, evidence_dir);
            if json {
                let report =
                    build_publish_json_report(receipt, packages, state_dir, evidence_dir, outcome)?;
                serde_json::to_writer_pretty(&mut *out, &report)
                    .context("failed to write publish JSON")?;
                writeln!(out)?;
            } else {
                write_publish_operator_outcome(out, &outcome)?;
            }
        }
        ExecutionCommand::Resume => {
            let outcome =
                build_resume_operator_outcome(&receipt.execution_result, &counts, evidence_dir);
            if json {
                let report =
                    build_resume_json_report(receipt, packages, state_dir, evidence_dir, outcome)?;
                serde_json::to_writer_pretty(&mut *out, &report)
                    .context("failed to write resume JSON")?;
                writeln!(out)?;
            } else {
                write_resume_operator_outcome(out, &outcome)?;
            }
        }
    }
    out.flush()?;
    Ok(())
}

fn build_publish_json_report<'a>(
    receipt: &'a shipper_core::types::Receipt,
    progress: &[&PackageProgress],
    state_dir: &Path,
    evidence_state_dir: &Path,
    outcome: PublishOperatorOutcome,
) -> Result<PublishJsonReport<'a>> {
    let reconciled = reconciled_packages(evidence_state_dir)?;
    let packages = command_package_reports(progress, &reconciled);
    let counts = command_package_counts(progress, receipt);
    let safe_to_rerun = outcome.safe_to_rerun.value;

    Ok(PublishJsonReport {
        schema_version: "shipper.publish.v1",
        command: "publish",
        execution_result: &receipt.execution_result,
        safe_to_rerun,
        outcome,
        registry: receipt.registry.name.clone(),
        plan_id: &receipt.plan_id,
        state_dir: state_dir.display().to_string(),
        published: counts.published,
        pending: counts.pending,
        failed: counts.failed,
        ambiguous: counts.ambiguous,
        cleanup_incomplete: counts.cleanup_incomplete,
        uploaded: counts.uploaded,
        skipped: counts.skipped,
        packages,
        artifacts: command_json_artifacts_with_lookup(state_dir, evidence_state_dir),
        receipt,
    })
}

fn build_resume_json_report<'a>(
    receipt: &'a shipper_core::types::Receipt,
    progress: &[&PackageProgress],
    state_dir: &Path,
    evidence_state_dir: &Path,
    outcome: ResumeOperatorOutcome,
) -> Result<ResumeJsonReport<'a>> {
    let reconciled = reconciled_packages(evidence_state_dir)?;
    let packages = command_package_reports(progress, &reconciled);
    let counts = command_package_counts(progress, receipt);
    let safe_to_resume = legacy_safe_to_resume(&counts);

    Ok(ResumeJsonReport {
        schema_version: "shipper.resume.v1",
        command: "resume",
        execution_result: &receipt.execution_result,
        safe_to_resume,
        outcome,
        registry: receipt.registry.name.clone(),
        plan_id: &receipt.plan_id,
        state_dir: state_dir.display().to_string(),
        published: counts.published,
        pending: counts.pending,
        failed: counts.failed,
        ambiguous: counts.ambiguous,
        cleanup_incomplete: counts.cleanup_incomplete,
        uploaded: counts.uploaded,
        skipped: counts.skipped,
        next_package: counts.next_package,
        packages,
        artifacts: command_json_artifacts_with_lookup(state_dir, evidence_state_dir),
        receipt,
    })
}

fn legacy_safe_to_resume(counts: &CommandJsonPackageCounts) -> bool {
    counts.failed == 0 && counts.ambiguous == 0 && counts.cleanup_incomplete == 0
}

fn count_is_zero(count: &usize) -> bool {
    *count == 0
}

fn full_plan_package_progress<'a>(
    plan: &ReleasePlan,
    state: &'a ExecutionState,
) -> Result<Vec<&'a PackageProgress>> {
    plan.packages
        .iter()
        .map(|package| {
            let key = pkg_key(&package.name, &package.version);
            state
                .packages
                .get(&key)
                .with_context(|| format!("{key}: finalized plan has no package state"))
        })
        .collect()
}

fn write_omitted_package_states(
    out: &mut impl Write,
    receipt: &shipper_core::types::Receipt,
    packages: &[&PackageProgress],
) -> std::io::Result<()> {
    let receipted: BTreeSet<_> = receipt
        .packages
        .iter()
        .map(|package| (&package.name, &package.version))
        .collect();
    for package in packages
        .iter()
        .filter(|package| !receipted.contains(&(&package.name, &package.version)))
    {
        writeln!(
            out,
            "{}@{}: {} (outside this invocation's receipt; durable attempts={})",
            package.name,
            package.version,
            package_state_name(&package.state),
            package.attempts
        )?;
    }
    Ok(())
}

fn command_package_counts(
    packages: &[&PackageProgress],
    receipt: &shipper_core::types::Receipt,
) -> CommandJsonPackageCounts {
    let receipted: BTreeSet<_> = receipt
        .packages
        .iter()
        .map(|package| (&package.name, &package.version))
        .collect();
    let mut counts = CommandJsonPackageCounts {
        published: 0,
        pending: 0,
        failed: 0,
        ambiguous: 0,
        cleanup_incomplete: 0,
        uploaded: 0,
        skipped: 0,
        next_package: None,
        retryable_failures: 0,
        permanent_failures: 0,
        ambiguous_failures: 0,
        first_omitted_resumable: None,
    };

    for package in packages {
        if matches!(
            package.state,
            PackageState::Pending
                | PackageState::Failed {
                    class: ErrorClass::Retryable,
                    ..
                }
        ) && !receipted.contains(&(&package.name, &package.version))
        {
            counts
                .first_omitted_resumable
                .get_or_insert_with(|| package.name.clone());
        }
        match &package.state {
            PackageState::Pending => {
                counts.pending += 1;
                counts
                    .next_package
                    .get_or_insert_with(|| package.name.clone());
            }
            PackageState::Uploaded => {
                counts.uploaded += 1;
                counts
                    .next_package
                    .get_or_insert_with(|| package.name.clone());
            }
            PackageState::Published => {
                counts.published += 1;
            }
            PackageState::Skipped { .. } => {
                counts.skipped += 1;
            }
            PackageState::Failed { class, .. } => {
                counts.failed += 1;
                match class {
                    ErrorClass::Retryable => counts.retryable_failures += 1,
                    ErrorClass::Permanent => counts.permanent_failures += 1,
                    ErrorClass::Ambiguous => counts.ambiguous_failures += 1,
                }
                counts
                    .next_package
                    .get_or_insert_with(|| package.name.clone());
            }
            PackageState::Ambiguous { .. } => {
                counts.ambiguous += 1;
                counts
                    .next_package
                    .get_or_insert_with(|| package.name.clone());
            }
            PackageState::CleanupIncomplete { .. } => {
                counts.cleanup_incomplete += 1;
            }
        }
    }

    if counts.cleanup_incomplete > 0 {
        counts.next_package = None;
        counts.first_omitted_resumable = None;
    }
    counts
}

fn resume_action(counts: &CommandJsonPackageCounts, state_dir: &Path) -> OperatorAction {
    let mut reason = format!(
        "resume from the durable state at {} using the same workspace, manifest, configuration, registry selection and readiness settings",
        state_dir.display()
    );
    if let Some(package) = &counts.first_omitted_resumable {
        reason.push_str(&format!(
            "; remove --resume-from so the next resume includes {package}, the first unfinished package omitted by this invocation"
        ));
    }
    OperatorAction::posture(ActionKind::Resume, reason)
}

fn build_publish_operator_outcome(
    result: &ExecutionResult,
    counts: &CommandJsonPackageCounts,
    state_dir: &Path,
) -> PublishOperatorOutcome {
    let safe_to_rerun = counts.pending == 0
        && counts.failed == 0
        && counts.ambiguous == 0
        && counts.uploaded == 0
        && counts.cleanup_incomplete == 0;
    let evidence = publish_outcome_evidence(state_dir);

    let (failure_class, next_action, reason) = if counts.cleanup_incomplete > 0 {
        (
            Some("cleanup_incomplete"),
            cleanup_incomplete_action(),
            CLEANUP_INCOMPLETE_REASON,
        )
    } else if counts.ambiguous > 0 || counts.ambiguous_failures > 0 {
        (
            Some("ambiguous"),
            OperatorAction::posture(
                ActionKind::Reconcile,
                "registry truth remains unknown; inspect reconciliation and event evidence before any retry",
            ),
            "registry truth remains unknown for at least one package",
        )
    } else if counts.uploaded > 0 {
        (
            Some("ambiguous"),
            OperatorAction::posture(
                ActionKind::WaitForRegistry,
                "an uploaded package has not reached verified registry visibility; inspect events and wait for registry truth",
            ),
            "at least one upload has not reached a verified terminal state",
        )
    } else if counts.permanent_failures > 0 {
        (
            Some("permanent"),
            OperatorAction::posture(
                ActionKind::ResolveBlockers,
                "resolve the permanent failure recorded in retained state and event evidence before resuming",
            ),
            "a permanent failure must be resolved before more publication work",
        )
    } else if counts.retryable_failures > 0 || counts.pending > 0 {
        (
            counts.retryable_failures.gt(&0).then_some("retryable"),
            resume_action(counts, state_dir),
            "unfinished work must continue through the durable resume path",
        )
    } else if matches!(result, ExecutionResult::Success) {
        (
            None,
            OperatorAction::posture(
                ActionKind::NoneComplete,
                "publication is complete; retain the receipt and event evidence",
            ),
            "all packages reached a successful terminal state",
        )
    } else {
        (
            None,
            OperatorAction::posture(
                ActionKind::StopAndInvestigate,
                "the aggregate result and package states disagree; inspect the retained evidence",
            ),
            "the completed receipt does not prove a safe rerun",
        )
    };

    PublishOperatorOutcome {
        status: execution_result_name(result),
        failure_class,
        safe_to_rerun: PublishSafeRerun {
            value: safe_to_rerun,
            reason: reason.to_string(),
        },
        next_action,
        evidence,
    }
}

fn build_resume_operator_outcome(
    result: &ExecutionResult,
    counts: &CommandJsonPackageCounts,
    state_dir: &Path,
) -> ResumeOperatorOutcome {
    let evidence = publish_outcome_evidence(state_dir);

    let (failure_class, safe_to_resume, next_action, reason) = if counts.cleanup_incomplete > 0 {
        (
            Some("cleanup_incomplete"),
            false,
            cleanup_incomplete_action(),
            CLEANUP_INCOMPLETE_REASON,
        )
    } else if counts.ambiguous > 0 || counts.ambiguous_failures > 0 {
        (
            Some("ambiguous"),
            false,
            OperatorAction::posture(
                ActionKind::Reconcile,
                "registry truth remains unknown; inspect reconciliation and event evidence before resuming",
            ),
            "registry truth remains unknown for at least one package",
        )
    } else if counts.uploaded > 0 {
        (
            Some("ambiguous"),
            false,
            OperatorAction::posture(
                ActionKind::WaitForRegistry,
                "an uploaded package has not reached verified registry visibility; inspect events and wait for registry truth",
            ),
            "at least one upload has not reached a verified terminal state",
        )
    } else if counts.permanent_failures > 0 {
        (
            Some("permanent"),
            false,
            OperatorAction::posture(
                ActionKind::ResolveBlockers,
                "resolve the permanent failure recorded in retained state and event evidence before resuming",
            ),
            "a permanent failure must be resolved before resume is safe",
        )
    } else if counts.retryable_failures > 0 || counts.pending > 0 {
        (
            counts.retryable_failures.gt(&0).then_some("retryable"),
            true,
            resume_action(counts, state_dir),
            "durable state identifies unfinished work that can continue through resume",
        )
    } else if matches!(result, ExecutionResult::Success) {
        (
            None,
            true,
            OperatorAction::posture(
                ActionKind::NoneComplete,
                "resume completed the publish run; retain the receipt and event evidence",
            ),
            "all packages reached a successful terminal state",
        )
    } else {
        (
            None,
            false,
            OperatorAction::posture(
                ActionKind::StopAndInvestigate,
                "the aggregate result and package states disagree; inspect the retained evidence",
            ),
            "the completed receipt does not prove that resume is safe",
        )
    };

    ResumeOperatorOutcome {
        status: execution_result_name(result),
        failure_class,
        safe_to_resume: ResumeSafeToResume {
            value: safe_to_resume,
            reason: reason.to_string(),
        },
        next_action,
        evidence,
    }
}

fn execution_result_name(result: &ExecutionResult) -> &'static str {
    match result {
        ExecutionResult::Success => "success",
        ExecutionResult::PartialFailure => "partial_failure",
        ExecutionResult::CompleteFailure => "complete_failure",
    }
}

fn publish_outcome_evidence(state_dir: &Path) -> Vec<String> {
    let mut evidence = vec![
        state_dir
            .join(shipper_core::state::execution_state::STATE_FILE)
            .display()
            .to_string(),
        state_dir
            .join(shipper_core::state::events::EVENTS_FILE)
            .display()
            .to_string(),
        state_dir
            .join(shipper_core::state::execution_state::RECEIPT_FILE)
            .display()
            .to_string(),
    ];
    let reconciliation = state_dir.join(shipper_core::state::execution_state::RECONCILIATION_FILE);
    if reconciliation.exists() {
        evidence.push(reconciliation.display().to_string());
    }
    evidence
}

fn write_publish_operator_outcome(
    out: &mut impl Write,
    outcome: &PublishOperatorOutcome,
) -> std::io::Result<()> {
    writeln!(out)?;
    writeln!(out, "Result: {}", outcome.status.replace('_', " "))?;
    writeln!(
        out,
        "Safe to rerun: {} — {}",
        if outcome.safe_to_rerun.value {
            "yes"
        } else {
            "no"
        },
        outcome.safe_to_rerun.reason
    )?;
    match outcome.next_action.command_line() {
        Some(command) => writeln!(out, "Next: {command} — {}", outcome.next_action.reason)?,
        None => writeln!(out, "Next: {}", outcome.next_action.reason)?,
    }
    writeln!(out, "Evidence: {}", outcome.evidence.join(", "))?;
    Ok(())
}

fn write_resume_operator_outcome(
    out: &mut impl Write,
    outcome: &ResumeOperatorOutcome,
) -> std::io::Result<()> {
    writeln!(out)?;
    writeln!(out, "Result: {}", outcome.status.replace('_', " "))?;
    writeln!(
        out,
        "Safe to resume: {} — {}",
        if outcome.safe_to_resume.value {
            "yes"
        } else {
            "no"
        },
        outcome.safe_to_resume.reason
    )?;
    match outcome.next_action.command_line() {
        Some(command) => writeln!(out, "Next: {command} — {}", outcome.next_action.reason)?,
        None => writeln!(out, "Next: {}", outcome.next_action.reason)?,
    }
    writeln!(out, "Evidence: {}", outcome.evidence.join(", "))?;
    Ok(())
}

fn command_package_reports(
    progress: &[&PackageProgress],
    reconciled: &BTreeSet<(String, String)>,
) -> Vec<CommandJsonPackageReport> {
    progress
        .iter()
        .map(|package| CommandJsonPackageReport {
            name: package.name.clone(),
            version: package.version.clone(),
            state: package_state_name(&package.state),
            attempts: package.attempts,
            reconciled: reconciled.contains(&(package.name.clone(), package.version.clone())),
        })
        .collect()
}

fn command_json_artifacts_with_lookup(
    display_state_dir: &Path,
    lookup_state_dir: &Path,
) -> CommandJsonArtifacts {
    CommandJsonArtifacts {
        state: json_artifact_with_lookup(
            display_state_dir.join(shipper_core::state::execution_state::STATE_FILE),
            lookup_state_dir.join(shipper_core::state::execution_state::STATE_FILE),
        ),
        events: json_artifact_with_lookup(
            display_state_dir.join(shipper_core::state::events::EVENTS_FILE),
            lookup_state_dir.join(shipper_core::state::events::EVENTS_FILE),
        ),
        receipt: json_artifact_with_lookup(
            display_state_dir.join(shipper_core::state::execution_state::RECEIPT_FILE),
            lookup_state_dir.join(shipper_core::state::execution_state::RECEIPT_FILE),
        ),
        reconciliation: json_artifact_with_lookup(
            display_state_dir.join(shipper_core::state::execution_state::RECONCILIATION_FILE),
            lookup_state_dir.join(shipper_core::state::execution_state::RECONCILIATION_FILE),
        ),
    }
}

fn json_artifact_with_lookup(path: PathBuf, lookup_path: PathBuf) -> CommandJsonArtifact {
    CommandJsonArtifact {
        exists: lookup_path.exists(),
        path: path.display().to_string(),
    }
}

fn reconciled_packages(state_dir: &Path) -> Result<BTreeSet<(String, String)>> {
    let path = shipper_core::state::execution_state::reconciliation_path(state_dir);
    if !path.exists() {
        return Ok(BTreeSet::new());
    }

    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read reconciliation report {}", path.display()))?;
    let report: shipper_core::types::ReconciliationReport = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse reconciliation report {}", path.display()))?;

    Ok(report
        .records
        .into_iter()
        .map(|record| (record.name, record.version))
        .collect())
}

fn package_state_name(state: &PackageState) -> &'static str {
    match state {
        PackageState::Pending => "pending",
        PackageState::Uploaded => "uploaded",
        PackageState::Published => "published",
        PackageState::Skipped { .. } => "skipped",
        PackageState::Failed { .. } => "failed",
        PackageState::Ambiguous { .. } => "ambiguous",
        PackageState::CleanupIncomplete { .. } => "cleanup_incomplete",
    }
}

fn write_receipt(
    out: &mut impl Write,
    receipt: &shipper_core::types::Receipt,
    abs_state: &Path,
) -> std::io::Result<()> {
    writeln!(out, "plan_id: {}", receipt.plan_id)?;
    writeln!(
        out,
        "registry: {} ({})",
        receipt.registry.name, receipt.registry.api_base
    )?;

    writeln!(
        out,
        "state:   {}/{}",
        abs_state.display(),
        shipper_core::state::execution_state::STATE_FILE
    )?;
    writeln!(
        out,
        "receipt: {}/{}",
        abs_state.display(),
        shipper_core::state::execution_state::RECEIPT_FILE
    )?;
    writeln!(
        out,
        "events:   {}/{}",
        abs_state.display(),
        shipper_core::state::events::EVENTS_FILE
    )?;
    writeln!(out)?;

    for p in &receipt.packages {
        writeln!(
            out,
            "{}@{}: {:?} (attempts={}, {}ms)",
            p.name, p.version, p.state, p.attempts, p.duration_ms
        )?;
        // Show evidence summary
        if !p.evidence.attempts.is_empty() {
            writeln!(out, "  Evidence:")?;
            for attempt in &p.evidence.attempts {
                writeln!(
                    out,
                    "    Attempt {}: exit={}, duration={}ms",
                    attempt.attempt_number,
                    attempt.exit_code,
                    attempt.duration.as_millis()
                )?;
                if !attempt.stdout_tail.is_empty() {
                    writeln!(
                        out,
                        "      stdout (last {} lines):",
                        attempt.stdout_tail.lines().count()
                    )?;
                    for line in attempt.stdout_tail.lines().take(5) {
                        writeln!(out, "        {}", line)?;
                    }
                }
                if !attempt.stderr_tail.is_empty() {
                    writeln!(
                        out,
                        "      stderr (last {} lines):",
                        attempt.stderr_tail.lines().count()
                    )?;
                    for line in attempt.stderr_tail.lines().take(5) {
                        writeln!(out, "        {}", line)?;
                    }
                }
            }
        }
        if !p.evidence.readiness_checks.is_empty() {
            writeln!(
                out,
                "  Readiness checks: {} attempts",
                p.evidence.readiness_checks.len()
            )?;
            for check in &p.evidence.readiness_checks {
                writeln!(
                    out,
                    "    Poll {}: visible={}, delay_before={}ms",
                    check.attempt,
                    check.visible,
                    check.delay_before.as_millis()
                )?;
            }
        }
    }
    Ok(())
}

fn run_inspect_events(state_dir: &Path, format: &str, follow: bool, retained: bool) -> Result<()> {
    if follow {
        return follow_authoritative_event_log(state_dir, format);
    }

    let event_logs = discover_event_logs(state_dir, retained)?;
    let mut out = std::io::stdout().lock();
    if event_logs.is_empty() {
        if retained {
            bail!("No event logs found under {}", state_dir.display());
        }
        // In `--format json` this command emits JSON Lines — one event per
        // line — so "no events" must be zero lines on stdout, not an English
        // sentence a consumer would try to parse. The notice still reaches a
        // human, on stderr.
        if format == "json" {
            let _ = writeln!(
                std::io::stderr().lock(),
                "No event logs found under {}",
                state_dir.display()
            );
        } else {
            writeln!(out, "No event logs found under {}", state_dir.display())
                .context("failed to write event output")?;
        }
        return out.flush().context("failed to flush event output");
    }

    for (idx, events_path) in event_logs.iter().enumerate() {
        let event_log = read_inspection_log(events_path)?;

        if format != "json" {
            if idx > 0 {
                writeln!(out).context("failed to write event output")?;
            }
            writeln!(out, "Event log: {}\n", events_path.display())
                .context("failed to write event output")?;
        }

        for event in event_log.all_events() {
            write_event_json_line(&mut out, event)?;
        }
    }

    out.flush().context("failed to flush event output")
}

fn write_event_json_line(out: &mut impl Write, event: &PublishEvent) -> Result<()> {
    serde_json::to_writer(&mut *out, event).context("failed to write event output")?;
    out.write_all(b"\n").context("failed to write event output")
}

fn follow_authoritative_event_log(state_dir: &Path, format: &str) -> Result<()> {
    let events_path = shipper_core::state::events::events_path(state_dir);
    let mut out = std::io::stdout().lock();
    if format != "json" {
        writeln!(out, "Event log: {}", events_path.display())
            .context("failed to write event output")?;
        if !events_path.exists() {
            writeln!(out, "Waiting for events...").context("failed to write event output")?;
        }
        writeln!(out, "Press Ctrl+C to stop.\n").context("failed to write event output")?;
    }

    let mut offset = 0;
    loop {
        offset = write_event_lines_since(&events_path, offset, format, &mut out)?;
        out.flush().context("failed to flush event output")?;
        std::thread::sleep(Duration::from_millis(500));
    }
}

// A live write may end inside a UTF-8 character. Retry that whole record
// on the next poll. A definite encoding error, even at EOF, is still fatal.
fn live_event_text(bytes: &[u8]) -> Result<&str, std::str::Utf8Error> {
    match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => {
            let end = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            std::str::from_utf8(bytes.get(..end).ok_or(error)?)
        }
        result => result,
    }
}

fn write_event_lines_since<W: Write>(
    events_path: &Path,
    offset: u64,
    format: &str,
    out: &mut W,
) -> Result<u64> {
    let Some(metadata) = inspection_file(events_path)? else {
        return Ok(offset);
    };
    let mut next_offset = offset.min(metadata.len());
    let mut file = std::fs::File::open(events_path)
        .with_context(|| format!("failed to open event log {}", events_path.display()))?;
    file.seek(SeekFrom::Start(next_offset))
        .with_context(|| format!("failed to seek event log {}", events_path.display()))?;

    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let line_start = next_offset;
        let read = reader
            .read_until(b'\n', &mut bytes)
            .with_context(|| format!("failed to read event log {}", events_path.display()))?;
        if read == 0 {
            break;
        }
        let line = live_event_text(&bytes).with_context(|| {
            format!(
                "failed to decode event log {} at byte offset {line_start}",
                events_path.display()
            )
        })?;
        if !line.ends_with('\n') {
            break;
        }
        next_offset += read as u64;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let event: shipper_core::types::PublishEvent =
            serde_json::from_str(trimmed).map_err(|err| {
                anyhow::anyhow!(
                    "failed to parse event JSON in {} at byte offset {line_start}, column {}",
                    events_path.display(),
                    err.column()
                )
            })?;
        write_follow_event_line(&event, format, out)?;
    }

    Ok(next_offset)
}

fn write_follow_event_line<W: Write>(
    event: &shipper_core::types::PublishEvent,
    format: &str,
    out: &mut W,
) -> Result<()> {
    if format == "json" {
        return write_event_json_line(out, event);
    }

    let report = status_watch_event_report(event);
    writeln!(
        out,
        "{} {} {} - {}",
        report.timestamp, report.package, report.kind, report.summary
    )
    .context("failed to write event output")?;
    Ok(())
}

// Distinguish a missing file (allowed while following a live journal) from
// a broken link. Never wait on pipes or read devices in an evidence archive.
fn inspection_file(path: &Path) -> Result<Option<std::fs::Metadata>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("failed to stat {}", path.display()))?,
    };
    let target = if metadata.is_symlink() {
        std::fs::metadata(path).with_context(|| format!("failed to resolve {}", path.display()))?
    } else {
        metadata
    };
    if !target.is_file() {
        bail!("expected a regular file at {}", path.display());
    }
    Ok(Some(target))
}

fn read_inspection_log(path: &Path) -> Result<shipper_core::state::events::EventLog> {
    inspection_file(path)?.with_context(|| format!("missing event log {}", path.display()))?;
    shipper_core::state::events::EventLog::read_existing_from_file(path)
        .with_context(|| format!("failed to read event log from {}", path.display()))
}

fn discover_event_logs(state_dir: &Path, retained: bool) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let authoritative = shipper_core::state::events::events_path(state_dir);
    // Include even a broken journal link so inspection can name it. Cleanup
    // has separate ownership checks and must never follow a link to delete it.
    match std::fs::symlink_metadata(&authoritative) {
        Ok(_) => paths.push(authoritative),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to stat event log {}", authoritative.display()));
        }
    }

    let sidecars = if retained {
        match shipper_core::state::events::retained_preflight_only_events_paths(state_dir) {
            Ok(sidecars) => sidecars,
            Err(sidecar_error) => {
                // Discovery precedes output. Preserve the journal's own read error
                // when both sources are damaged, without opening a pipe or device.
                if let Some(journal) = paths.first() {
                    read_inspection_log(journal)?;
                }
                return Err(sidecar_error);
            }
        }
    } else {
        shipper_core::state::events::preflight_only_events_paths(state_dir)?
    };
    paths.extend(sidecars);

    Ok(paths)
}

fn run_inspect_receipt(state_dir: &Path, format: &str) -> Result<()> {
    let receipt_path = shipper_core::state::execution_state::receipt_path(state_dir);
    if inspection_file(&receipt_path)?.is_none() {
        bail!(
            "no receipt at {} — receipts are written at the end of a `shipper publish` or `shipper resume` run. \
             Until you can verify the outcome, preserve the run and use `shipper inspect-events` with the same `--state-dir <path>`. \
             Check `shipper status --durable` from the matching checkout before any retry.",
            receipt_path.display()
        );
    }
    let content = std::fs::read(&receipt_path)
        .with_context(|| format!("failed to read receipt from {}", receipt_path.display()))?;
    let receipt = shipper_core::cli_bridge::decode_retained_receipt(&content).map_err(|err| {
        anyhow::anyhow!(
            "failed to parse receipt from {} at line {}, column {}",
            receipt_path.display(),
            err.line(),
            err.column()
        )
    })?;

    // The shared version check enforces the numeric floor. Inspection also
    // needs the document family before it can present these bytes as a receipt.
    if !receipt.receipt_version.starts_with("shipper.receipt.")
        || shipper_core::state::execution_state::validate_receipt_version(&receipt.receipt_version)
            .is_err()
    {
        bail!("invalid receipt version in {}", receipt_path.display());
    }

    let mut out = std::io::stdout().lock();
    if format == "json" {
        serde_json::to_writer_pretty(&mut out, &receipt)
            .context("failed to write receipt output")?;
        writeln!(out).context("failed to write receipt output")?;
    } else {
        let color = output::progress::is_tty()
            && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
        write_inspected_receipt(&mut out, &receipt, color)
            .context("failed to write receipt output")?;
    }
    out.flush().context("failed to flush receipt output")
}

fn write_inspected_receipt(
    out: &mut impl Write,
    receipt: &shipper_core::types::Receipt,
    color: bool,
) -> std::io::Result<()> {
    writeln!(out, "Receipt")?;
    writeln!(out, "=======")?;
    writeln!(out)?;
    writeln!(out, "Plan ID: {}", receipt.plan_id)?;
    writeln!(
        out,
        "Execution result: {}",
        execution_result_name(&receipt.execution_result)
    )?;
    writeln!(
        out,
        "Registry: {} ({})",
        receipt.registry.name, receipt.registry.api_base
    )?;
    writeln!(
        out,
        "Started: {}",
        receipt.started_at.strftime("%Y-%m-%dT%H:%M:%SZ")
    )?;
    writeln!(
        out,
        "Finished: {}",
        receipt.finished_at.strftime("%Y-%m-%dT%H:%M:%SZ")
    )?;
    writeln!(
        out,
        "Duration: {}ms",
        (receipt.finished_at - receipt.started_at).as_millis()
    )?;
    writeln!(out)?;

    // Display Git context if available
    if let Some(git) = &receipt.git_context {
        writeln!(out, "Git Context:")?;
        writeln!(out, "------------")?;
        if let Some(commit) = &git.commit {
            writeln!(out, "  Commit: {}", commit)?;
        }
        if let Some(branch) = &git.branch {
            writeln!(out, "  Branch: {}", branch)?;
        }
        if let Some(tag) = &git.tag {
            writeln!(out, "  Tag: {}", tag)?;
        }
        if let Some(dirty) = git.dirty {
            writeln!(out, "  Dirty: {}", if dirty { "Yes" } else { "No" })?;
        }
        writeln!(out)?;
    }

    // Display environment fingerprint
    writeln!(out, "Environment:")?;
    writeln!(out, "------------")?;
    writeln!(out, "  Shipper: {}", receipt.environment.shipper_version)?;
    if let Some(cargo) = &receipt.environment.cargo_version {
        writeln!(out, "  Cargo: {}", cargo)?;
    }
    if let Some(rust) = &receipt.environment.rust_version {
        writeln!(out, "  Rust: {}", rust)?;
    }
    writeln!(out, "  OS: {}", receipt.environment.os)?;
    writeln!(out, "  Arch: {}", receipt.environment.arch)?;
    writeln!(out)?;

    // Display packages
    writeln!(out, "Packages:")?;
    writeln!(out, "---------")?;
    let (green, yellow, red, reset) = if color {
        ("\x1b[32m", "\x1b[33m", "\x1b[31m", "\x1b[0m")
    } else {
        ("", "", "", "")
    };
    for p in &receipt.packages {
        let state = match &p.state {
            PackageState::Published => format!("{green}Published{reset}"),
            PackageState::Pending => "Pending".to_owned(),
            PackageState::Uploaded => format!("{yellow}Uploaded{reset}"),
            PackageState::Skipped { reason } => format!("Skipped: {reason}"),
            PackageState::Failed { class, message } => {
                format!("{red}Failed ({class:?}): {message}{reset}")
            }
            PackageState::Ambiguous { message } => {
                format!("{yellow}Ambiguous: {message}{reset}")
            }
            PackageState::CleanupIncomplete { message } => format!(
                "{red}Cleanup incomplete: {}{reset}",
                shipper_output_sanitizer::redact_sensitive(message)
            ),
        };
        writeln!(
            out,
            "  {}@{}: {} (attempts={}, {}ms)",
            p.name, p.version, state, p.attempts, p.duration_ms
        )?;
    }

    Ok(())
}

#[derive(Debug, Serialize)]
struct StatusReport {
    schema_version: &'static str,
    plan_id: String,
    workspace_root: String,
    registries: Vec<StatusRegistryReport>,
    outcome: StatusOperatorOutcome,
}

#[derive(Debug, Serialize)]
struct StatusOperatorOutcome {
    status: StatusOutcomeStatus,
    publication_performed: bool,
    next_action: OperatorAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum StatusOutcomeStatus {
    AllPublished,
    PartiallyPublished,
    NotPublished,
    NoPublishablePackages,
}

impl StatusOutcomeStatus {
    fn human_label(self) -> &'static str {
        match self {
            Self::AllPublished => "all published",
            Self::PartiallyPublished => "partially published",
            Self::NotPublished => "not published",
            Self::NoPublishablePackages => "no publishable packages",
        }
    }
}

#[derive(Debug, Serialize)]
struct StatusRegistryReport {
    name: String,
    api_base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_base: Option<String>,
    packages: Vec<StatusPackageReport>,
    plan_id: String,
}

#[derive(Debug, Serialize)]
struct StatusPackageReport {
    name: String,
    version: String,
    status: &'static str,
    exists: bool,
}

fn registry_policy(opts: &RuntimeOptions, name: &str) -> RegistryPolicy {
    let trust = opts.registry_policies.get(name);
    RegistryPolicy::secure()
        .with_private(trust.is_some_and(|policy| policy.allow_private))
        .with_loopback(trust.is_some_and(|policy| policy.allow_loopback))
}

fn build_status_registry_report(
    ws: &plan::PlannedWorkspace,
    reporter: &mut dyn Reporter,
    opts: &RuntimeOptions,
) -> Result<StatusRegistryReport> {
    reporter.info("initializing registry client...");
    let policy = registry_policy(opts, &ws.plan.registry.name);
    let reg =
        shipper_core::registry::RegistryClient::with_policy(ws.plan.registry.clone(), policy)?;

    let mut packages = Vec::new();
    for p in &ws.plan.packages {
        let exists = reg.version_exists(&p.name, &p.version)?;
        packages.push(StatusPackageReport {
            name: p.name.clone(),
            version: p.version.clone(),
            status: if exists { "published" } else { "missing" },
            exists,
        });
    }

    Ok(StatusRegistryReport {
        name: ws.plan.registry.name.clone(),
        api_base: ws.plan.registry.api_base.clone(),
        index_base: ws.plan.registry.index_base.clone(),
        packages,
        plan_id: ws.plan.plan_id.clone(),
    })
}

fn build_status_operator_outcome(registries: &[StatusRegistryReport]) -> StatusOperatorOutcome {
    let observed = registries
        .iter()
        .map(|registry| registry.packages.len())
        .sum::<usize>();
    let published = registries
        .iter()
        .flat_map(|registry| &registry.packages)
        .filter(|package| package.exists)
        .count();

    let (status, next_action) = if observed == 0 {
        (
            StatusOutcomeStatus::NoPublishablePackages,
            OperatorAction::posture(
                ActionKind::Plan,
                "review the plan and package selection; status observed no publishable packages",
            ),
        )
    } else if published == observed {
        (
            StatusOutcomeStatus::AllPublished,
            OperatorAction::posture(
                ActionKind::NoneComplete,
                "every registry-eligible selected package version is visible in its effective target registry or registries",
            ),
        )
    } else if published == 0 {
        (
            StatusOutcomeStatus::NotPublished,
            OperatorAction::posture(
                ActionKind::Preflight,
                "run preflight in the same workspace and registry context before publishing",
            ),
        )
    } else {
        (
            StatusOutcomeStatus::PartiallyPublished,
            OperatorAction::posture(
                ActionKind::Preflight,
                "some selected package versions are missing; run preflight in the same workspace and registry context before publishing",
            ),
        )
    };

    StatusOperatorOutcome {
        status,
        publication_performed: false,
        next_action,
    }
}

fn write_status_report(
    out: &mut impl std::io::Write,
    report: &StatusReport,
    format: &str,
) -> Result<()> {
    if format == "json" {
        let json = serde_json::to_string_pretty(report).context("serialize status report")?;
        writeln!(out, "{json}")?;
        return Ok(());
    }

    writeln!(out, "plan_id: {}", report.plan_id)?;
    writeln!(out)?;

    let multiple_registries = report.registries.len() > 1;
    for (idx, registry) in report.registries.iter().enumerate() {
        if multiple_registries {
            if idx > 0 {
                writeln!(out)?;
            }
            writeln!(
                out,
                "📊 Status for registry: {} ({})",
                registry.name, registry.api_base
            )?;
        }
        for package in &registry.packages {
            writeln!(
                out,
                "{}@{}: {}",
                package.name, package.version, package.status
            )?;
        }
    }

    writeln!(out)?;
    writeln!(out, "Result: {}", report.outcome.status.human_label())?;
    writeln!(out, "Publication performed: no")?;
    match report.outcome.next_action.command_line() {
        Some(command) => writeln!(
            out,
            "Next: {command} — {}",
            report.outcome.next_action.reason
        )?,
        None => writeln!(out, "Next: {}", report.outcome.next_action.reason)?,
    }

    Ok(())
}

fn run_status_watch(
    ws: &plan::PlannedWorkspace,
    opts: &RuntimeOptions,
    format: &str,
) -> Result<()> {
    let state_dir = absolute_state_dir(ws, opts);
    let stdout = std::io::stdout();
    let mut first = true;

    loop {
        let report = build_status_watch_report(ws, &state_dir)?;
        {
            let mut out = stdout.lock();
            if !first && format != "json" {
                writeln!(out).context("failed to write status watch separator to stdout")?;
            }
            first = false;
            write_status_watch_report(&report, format, &mut out)?;
            out.flush().context("failed to flush status watch output")?;
        }

        std::thread::sleep(Duration::from_millis(500));
    }
}

fn absolute_state_dir(ws: &plan::PlannedWorkspace, opts: &RuntimeOptions) -> PathBuf {
    if opts.state_dir.is_absolute() {
        opts.state_dir.clone()
    } else {
        ws.workspace_root.join(&opts.state_dir)
    }
}

#[derive(Debug, Serialize)]
struct StatusWatchReport {
    schema_version: &'static str,
    plan_id: String,
    state_dir: String,
    events_path: String,
    receipt_path: String,
    state_present: bool,
    event_count: usize,
    counts: StatusWatchCounts,
    current_package: Option<String>,
    last_event: Option<StatusWatchEventReport>,
    next_action: Option<StatusWatchNextAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<ResumeOperatorOutcome>,
    packages: Vec<StatusWatchPackageReport>,
}

#[derive(Debug, Default, Serialize)]
struct StatusWatchCounts {
    total: usize,
    pending: usize,
    uploaded: usize,
    published: usize,
    skipped: usize,
    failed: usize,
    ambiguous: usize,
    #[serde(skip_serializing_if = "count_is_zero")]
    cleanup_incomplete: usize,
}

#[derive(Debug, Serialize)]
struct StatusWatchPackageReport {
    name: String,
    version: String,
    state: String,
    attempts: u32,
    last_updated_at: Option<String>,
}

#[derive(Debug, Serialize)]
struct StatusWatchEventReport {
    timestamp: String,
    package: String,
    kind: &'static str,
    summary: String,
}

#[derive(Debug, Serialize)]
struct StatusWatchNextAction {
    kind: &'static str,
    package: String,
    at: String,
    delay_ms: u64,
    summary: String,
}

fn build_status_watch_report(
    ws: &plan::PlannedWorkspace,
    state_dir: &Path,
) -> Result<StatusWatchReport> {
    shipper_core::cli_bridge::state_directory_exists(state_dir)?;
    inspection_file(&shipper_core::state::execution_state::state_path(state_dir))?;
    let state = shipper_core::state::execution_state::load_state(state_dir)?;
    let events_path = shipper_core::state::events::events_path(state_dir);
    inspection_file(&events_path)?;
    let receipt_path = shipper_core::state::execution_state::receipt_path(state_dir);
    let events = read_status_watch_events(&events_path)
        .with_context(|| format!("failed to read event log from {}", events_path.display()))?;

    let mut packages = build_status_watch_packages(ws, state.as_ref());
    for event in &events {
        if matches!(event.event_type, EventType::PackageCleanupIncomplete { .. })
            && let Some(package) = packages
                .iter_mut()
                .find(|package| pkg_key(&package.name, &package.version) == event.package)
        {
            package.state = "cleanup_incomplete".to_string();
            package.last_updated_at = Some(format_utc(event.timestamp));
        }
    }
    let counts = status_watch_counts(&packages);
    let current_package = current_status_package(&events, state.as_ref(), &packages);
    let last_event = events.last().map(status_watch_event_report);
    let cleanup_incomplete = has_cleanup_hold(&events, state.as_ref());
    let next_action = if cleanup_incomplete {
        None
    } else {
        latest_status_watch_next_action(&events)
    };
    let outcome = cleanup_incomplete.then(|| ResumeOperatorOutcome {
        status: "cleanup_incomplete",
        failure_class: Some("cleanup_incomplete"),
        safe_to_resume: ResumeSafeToResume {
            value: false,
            reason: CLEANUP_INCOMPLETE_REASON.to_string(),
        },
        next_action: cleanup_incomplete_action(),
        evidence: still_unknown_evidence(state_dir, true),
    });

    Ok(StatusWatchReport {
        schema_version: "shipper.status.watch.v1",
        plan_id: ws.plan.plan_id.clone(),
        state_dir: state_dir.display().to_string(),
        events_path: events_path.display().to_string(),
        receipt_path: receipt_path.display().to_string(),
        state_present: state.is_some(),
        event_count: events.len(),
        counts,
        current_package,
        last_event,
        next_action,
        outcome,
        packages,
    })
}

fn read_status_watch_events(events_path: &Path) -> Result<Vec<PublishEvent>> {
    if !events_path.exists() {
        return Ok(Vec::new());
    }

    let bytes = std::fs::read(events_path)
        .with_context(|| format!("failed to read event log {}", events_path.display()))?;
    let content = live_event_text(&bytes)
        .with_context(|| format!("failed to decode event log {}", events_path.display()))?;
    let lines: Vec<&str> = content.lines().collect();
    let has_complete_tail = content.ends_with('\n');
    let mut events = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }

        match serde_json::from_str::<PublishEvent>(trimmed) {
            Ok(event) => events.push(event),
            Err(err) => {
                // A live writer can leave a final JSONL line incomplete while
                // status is reading. Keep the last complete snapshot and retry
                // on the next watch tick instead of failing the operator view.
                if idx + 1 == lines.len() && !has_complete_tail {
                    break;
                }
                bail!(
                    "failed to parse event JSON in {} at line {}, column {}",
                    events_path.display(),
                    idx + 1,
                    err.column()
                );
            }
        }
    }

    Ok(events)
}

fn build_status_watch_packages(
    ws: &plan::PlannedWorkspace,
    state: Option<&ExecutionState>,
) -> Vec<StatusWatchPackageReport> {
    ws.plan
        .packages
        .iter()
        .map(|planned| {
            let key = pkg_key(&planned.name, &planned.version);
            let progress = state
                .and_then(|state| state.packages.get(&key))
                .or_else(|| state.and_then(|state| state.packages.get(&planned.name)));
            StatusWatchPackageReport {
                name: planned.name.clone(),
                version: planned.version.clone(),
                state: progress
                    .map(|progress| package_state_label(&progress.state).to_string())
                    .unwrap_or_else(|| "pending".to_string()),
                attempts: progress.map(|progress| progress.attempts).unwrap_or(0),
                last_updated_at: progress.map(|progress| format_utc(progress.last_updated_at)),
            }
        })
        .collect()
}

fn status_watch_counts(packages: &[StatusWatchPackageReport]) -> StatusWatchCounts {
    let mut counts = StatusWatchCounts {
        total: packages.len(),
        ..StatusWatchCounts::default()
    };
    for package in packages {
        match package.state.as_str() {
            "pending" => counts.pending += 1,
            "uploaded" => counts.uploaded += 1,
            "published" => counts.published += 1,
            "skipped" => counts.skipped += 1,
            "failed" => counts.failed += 1,
            "ambiguous" => counts.ambiguous += 1,
            "cleanup_incomplete" => counts.cleanup_incomplete += 1,
            _ => {}
        }
    }
    counts
}

fn current_status_package(
    events: &[PublishEvent],
    state: Option<&ExecutionState>,
    packages: &[StatusWatchPackageReport],
) -> Option<String> {
    if has_cleanup_hold(events, state) {
        return None;
    }
    if let Some(state) = state {
        for package in &state.packages {
            let progress = package.1;
            if !matches!(
                progress.state,
                PackageState::Published
                    | PackageState::Skipped { .. }
                    | PackageState::Failed { .. }
                    | PackageState::CleanupIncomplete { .. }
            ) {
                return Some(format!("{}@{}", progress.name, progress.version));
            }
        }
        return None;
    }

    if let Some(event) = latest_active_progress_event(events) {
        return Some(event.package.clone());
    }

    packages
        .iter()
        .find(|package| {
            package.state != "published"
                && package.state != "skipped"
                && package.state != "failed"
                && package.state != "cleanup_incomplete"
        })
        .map(|package| format!("{}@{}", package.name, package.version))
}

fn latest_active_progress_event(events: &[PublishEvent]) -> Option<&PublishEvent> {
    if has_cleanup_hold(events, None) {
        return None;
    }
    for event in events.iter().rev() {
        if !event.package.is_empty()
            && event.package != "workspace"
            && event_type_is_active_progress(&event.event_type)
        {
            return Some(event);
        }
        if event_type_clears_next_action(&event.event_type) {
            return None;
        }
    }
    None
}

fn status_watch_event_report(event: &PublishEvent) -> StatusWatchEventReport {
    StatusWatchEventReport {
        timestamp: format_utc(event.timestamp),
        package: event.package.clone(),
        kind: event_type_name(&event.event_type),
        summary: summarize_event(event),
    }
}

fn latest_status_watch_next_action(events: &[PublishEvent]) -> Option<StatusWatchNextAction> {
    if has_cleanup_hold(events, None) {
        return None;
    }
    for event in events.iter().rev() {
        if let Some(action) = status_watch_next_action(event) {
            return Some(action);
        }
        if event_type_clears_next_action(&event.event_type) {
            return None;
        }
    }
    None
}

fn has_cleanup_hold(events: &[PublishEvent], state: Option<&ExecutionState>) -> bool {
    events
        .iter()
        .any(|event| matches!(event.event_type, EventType::PackageCleanupIncomplete { .. }))
        || state.is_some_and(|state| {
            state
                .packages
                .values()
                .any(|package| matches!(package.state, PackageState::CleanupIncomplete { .. }))
        })
}

fn status_watch_next_action(event: &PublishEvent) -> Option<StatusWatchNextAction> {
    match &event.event_type {
        EventType::RetryScheduled {
            attempt,
            max_attempts,
            delay_ms,
            next_attempt_at,
            reason,
            ..
        }
        | EventType::RetryBackoffStarted {
            attempt,
            max_attempts,
            delay_ms,
            next_attempt_at,
            reason,
            ..
        } => Some(StatusWatchNextAction {
            kind: "retry",
            package: event.package.clone(),
            at: format_utc(*next_attempt_at),
            delay_ms: *delay_ms,
            summary: format!(
                "attempt {}/{} scheduled after {} ({:?})",
                attempt + 1,
                max_attempts,
                format_millis(*delay_ms),
                reason
            ),
        }),
        EventType::PublishWaiting {
            reason,
            delay_ms,
            until,
        } => Some(StatusWatchNextAction {
            kind: "wait",
            package: event.package.clone(),
            at: format_utc(*until),
            delay_ms: *delay_ms,
            summary: format!("{} for {}", reason, format_millis(*delay_ms)),
        }),
        EventType::ReadinessPollScheduled {
            attempt,
            delay_ms,
            next_poll_at,
        } => Some(StatusWatchNextAction {
            kind: "readiness_poll",
            package: event.package.clone(),
            at: format_utc(*next_poll_at),
            delay_ms: *delay_ms,
            summary: format!(
                "readiness poll {} scheduled after {}",
                attempt + 1,
                format_millis(*delay_ms)
            ),
        }),
        _ => None,
    }
}

fn event_type_is_active_progress(event_type: &EventType) -> bool {
    matches!(
        event_type,
        EventType::PackageStarted { .. }
            | EventType::PackageAttempted { .. }
            | EventType::PackageOutput { .. }
            | EventType::PackageUploadUnconfirmed { .. }
            | EventType::PublishWaiting { .. }
            | EventType::RateLimitObserved { .. }
            | EventType::PublishReconciling { .. }
            | EventType::RetryBackoffStarted { .. }
            | EventType::RetryScheduled { .. }
            | EventType::ReadinessStarted { .. }
            | EventType::ReadinessPoll { .. }
            | EventType::ReadinessPollScheduled { .. }
    )
}

fn event_type_clears_next_action(event_type: &EventType) -> bool {
    matches!(
        event_type,
        EventType::ExecutionFinished { .. }
            | EventType::PackageStarted { .. }
            | EventType::PackagePublished { .. }
            | EventType::PackageFailed { .. }
            | EventType::PackageCleanupIncomplete { .. }
            | EventType::PackageSkipped { .. }
            | EventType::PublishReconciled { .. }
            | EventType::ReadinessComplete { .. }
            | EventType::ReadinessTimeout { .. }
            | EventType::ReadinessError { .. }
    )
}

fn write_status_watch_report<W: Write>(
    report: &StatusWatchReport,
    format: &str,
    out: &mut W,
) -> Result<()> {
    if format == "json" {
        serde_json::to_writer(&mut *out, report).context("failed to serialize status")?;
        out.write_all(b"\n")
            .context("failed to write status output")?;
        return Ok(());
    }

    writeln!(out, "Status watch")?;
    writeln!(out, "============")?;
    writeln!(out, "plan_id: {}", report.plan_id)?;
    writeln!(out, "state_dir: {}", report.state_dir)?;
    writeln!(
        out,
        "state: {}",
        if report.state_present {
            "present"
        } else {
            "missing"
        }
    )?;
    writeln!(
        out,
        "events: {} ({} events)",
        report.events_path, report.event_count
    )?;
    writeln!(out, "receipt: {}", report.receipt_path)?;
    writeln!(
        out,
        "progress: published={} pending={} uploaded={} skipped={} failed={} ambiguous={} total={}",
        report.counts.published,
        report.counts.pending,
        report.counts.uploaded,
        report.counts.skipped,
        report.counts.failed,
        report.counts.ambiguous,
        report.counts.total
    )?;
    if report.counts.cleanup_incomplete > 0 {
        writeln!(
            out,
            "cleanup_incomplete: {}",
            report.counts.cleanup_incomplete
        )?;
    }

    if let Some(current) = &report.current_package {
        writeln!(out, "current: {}", current)?;
    } else {
        writeln!(out, "current: none")?;
    }

    if let Some(last_event) = &report.last_event {
        writeln!(
            out,
            "last_event: {} {} {} - {}",
            last_event.timestamp, last_event.package, last_event.kind, last_event.summary
        )?;
    } else {
        writeln!(out, "last_event: none")?;
    }

    if let Some(outcome) = &report.outcome {
        writeln!(
            out,
            "Safe to resume: no — {}",
            outcome.safe_to_resume.reason
        )?;
        writeln!(out, "Next: {}", outcome.next_action.reason)?;
    } else if let Some(next_action) = &report.next_action {
        writeln!(
            out,
            "next: {} {} at {} - {}",
            next_action.kind, next_action.package, next_action.at, next_action.summary
        )?;
    } else {
        writeln!(out, "next: none scheduled")?;
    }

    writeln!(out, "packages:")?;
    for package in &report.packages {
        writeln!(
            out,
            "  {}@{}: {} (attempts={})",
            package.name, package.version, package.state, package.attempts
        )?;
    }

    Ok(())
}

fn package_state_label(state: &PackageState) -> &'static str {
    match state {
        PackageState::Pending => "pending",
        PackageState::Uploaded => "uploaded",
        PackageState::Published => "published",
        PackageState::Skipped { .. } => "skipped",
        PackageState::Failed { .. } => "failed",
        PackageState::Ambiguous { .. } => "ambiguous",
        PackageState::CleanupIncomplete { .. } => "cleanup_incomplete",
    }
}

fn event_type_name(event_type: &EventType) -> &'static str {
    match event_type {
        EventType::PlanCreated { .. } => "plan_created",
        EventType::ExecutionStarted => "execution_started",
        EventType::ExecutionFinished { .. } => "execution_finished",
        EventType::ExecutionStopped { .. } => "execution_stopped",
        EventType::AuthEvidenceRecorded { .. } => "auth_evidence_recorded",
        EventType::RegistryPolicyApplied { .. } => "registry_policy_applied",
        EventType::PackageStarted { .. } => "package_started",
        EventType::PackageAttempted { .. } => "package_attempted",
        EventType::PackageOutput { .. } => "package_output",
        EventType::PackageNotLaunched { .. } => "package_not_launched",
        EventType::PackageUploadUnconfirmed { .. } => "package_upload_unconfirmed",
        EventType::PackageUploaded => "package_uploaded",
        EventType::PackagePublished { .. } => "package_published",
        EventType::PackageFailed { .. } => "package_failed",
        EventType::PackageCleanupIncomplete { .. } => "package_cleanup_incomplete",
        EventType::PackageSkipped { .. } => "package_skipped",
        EventType::PublishWaiting { .. } => "publish_waiting",
        EventType::RateLimitObserved { .. } => "rate_limit_observed",
        EventType::PublishReconciling { .. } => "publish_reconciling",
        EventType::PublishReconciled { .. } => "publish_reconciled",
        EventType::StateEventDriftDetected { .. } => "state_event_drift_detected",
        EventType::PackageYanked { .. } => "package_yanked",
        EventType::RehearsalStarted { .. } => "rehearsal_started",
        EventType::RehearsalPackagePublished { .. } => "rehearsal_package_published",
        EventType::RehearsalPackageFailed { .. } => "rehearsal_package_failed",
        EventType::RehearsalComplete { .. } => "rehearsal_complete",
        EventType::RehearsalSmokeCheckStarted { .. } => "rehearsal_smoke_check_started",
        EventType::RehearsalSmokeCheckSucceeded { .. } => "rehearsal_smoke_check_succeeded",
        EventType::RehearsalSmokeCheckFailed { .. } => "rehearsal_smoke_check_failed",
        EventType::RetryBackoffStarted { .. } => "retry_backoff_started",
        EventType::RetryScheduled { .. } => "retry_scheduled",
        EventType::ReadinessStarted { .. } => "readiness_started",
        EventType::ReadinessPoll { .. } => "readiness_poll",
        EventType::ReadinessPollScheduled { .. } => "readiness_poll_scheduled",
        EventType::ReadinessComplete { .. } => "readiness_complete",
        EventType::ReadinessTimeout { .. } => "readiness_timeout",
        EventType::ReadinessError { .. } => "readiness_error",
        EventType::IndexReadinessStarted { .. } => "index_readiness_started",
        EventType::IndexReadinessCheck { .. } => "index_readiness_check",
        EventType::IndexReadinessComplete { .. } => "index_readiness_complete",
        EventType::PreflightStarted => "preflight_started",
        EventType::PreflightWorkspaceVerify { .. } => "preflight_workspace_verify",
        EventType::PreflightNewCrateDetected { .. } => "preflight_new_crate_detected",
        EventType::PreflightOwnershipCheck { .. } => "preflight_ownership_check",
        EventType::PreflightComplete { .. } => "preflight_complete",
    }
}

fn summarize_event(event: &PublishEvent) -> String {
    match &event.event_type {
        EventType::ExecutionStarted => "execution started".to_string(),
        EventType::ExecutionFinished { result } => format!("execution finished: {:?}", result),
        EventType::ExecutionStopped { reason } => {
            format!("execution stopped: {:?}", reason)
        }
        EventType::PackageStarted { name, version } => {
            format!("started {}@{}", name, version)
        }
        EventType::PackagePublished { duration_ms } => {
            format!("published in {}", format_millis(*duration_ms))
        }
        EventType::PackageUploaded => "upload accepted by cargo".to_string(),
        EventType::PackageNotLaunched { message, .. } => {
            shipper_output_sanitizer::redact_sensitive(message)
        }
        EventType::PackageFailed { class, message } => format!("failed ({:?}): {}", class, message),
        EventType::PackageCleanupIncomplete { message } => format!(
            "cleanup incomplete: {}",
            shipper_output_sanitizer::redact_sensitive(message)
        ),
        EventType::PackageSkipped { reason } => format!("skipped: {}", reason),
        EventType::PublishWaiting {
            reason, delay_ms, ..
        } => {
            format!("waiting for {} ({})", reason, format_millis(*delay_ms))
        }
        EventType::RateLimitObserved {
            retry_after_ms,
            message,
            ..
        } => match retry_after_ms {
            Some(delay) => format!(
                "rate limit observed: {}; retry-after {}",
                message,
                format_millis(*delay)
            ),
            None => format!("rate limit observed: {}", message),
        },
        EventType::RetryScheduled {
            attempt,
            max_attempts,
            delay_ms,
            reason,
            ..
        } => format!(
            "retry attempt {}/{} scheduled after {} ({:?})",
            attempt + 1,
            max_attempts,
            format_millis(*delay_ms),
            reason
        ),
        EventType::RetryBackoffStarted {
            attempt,
            max_attempts,
            delay_ms,
            reason,
            ..
        } => format!(
            "retry backoff before attempt {}/{} for {} ({:?})",
            attempt + 1,
            max_attempts,
            format_millis(*delay_ms),
            reason
        ),
        EventType::ReadinessStarted { method } => format!("readiness started: {:?}", method),
        EventType::ReadinessPoll { attempt, visible } => {
            format!("readiness poll {} visible={}", attempt, visible)
        }
        EventType::ReadinessPollScheduled {
            attempt, delay_ms, ..
        } => format!(
            "readiness poll {} scheduled after {}",
            attempt + 1,
            format_millis(*delay_ms)
        ),
        EventType::ReadinessComplete {
            duration_ms,
            attempts,
        } => format!(
            "readiness complete after {} checks in {}",
            attempts,
            format_millis(*duration_ms)
        ),
        EventType::ReadinessTimeout { max_wait_ms } => {
            format!("readiness timed out after {}", format_millis(*max_wait_ms))
        }
        EventType::ReadinessError { duration_ms } => {
            format!(
                "readiness check failed after {}",
                format_millis(*duration_ms)
            )
        }
        EventType::PublishReconciling { method } => {
            format!("reconciling publish outcome via {:?}", method)
        }
        EventType::PublishReconciled { outcome } => {
            format!("reconciled publish outcome: {:?}", outcome)
        }
        other => event_type_name(other).replace('_', " "),
    }
}

fn format_utc(value: shipper_types::Timestamp) -> String {
    value.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn format_millis(ms: u64) -> String {
    awhile::format_duration(Duration::from_millis(ms)).to_string()
}

/// What `clean` did to one path, in the order it happened.
///
/// Collected rather than printed inline so the same walk can render as
/// text or as the `shipper.clean.v1` JSON envelope. `clean` accepts the
/// global `--format json` like every other command; before this it
/// answered with English prose on stdout either way, which broke any
/// pipeline that piped it to a JSON parser.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case", tag = "action", content = "path")]
enum CleanAction {
    Removed(String),
    Kept(String),
}

#[derive(Debug, Serialize)]
struct CleanReport {
    schema_version: &'static str,
    command: &'static str,
    state_dir: String,
    /// False when there was nothing to clean; `actions` is then empty.
    state_dir_existed: bool,
    actions: Vec<CleanAction>,
}

// Apply the same error contract to the report body and its final flush.
// Collect evidence before calling this helper so a failed probe isn't
// misreported as a disconnected reader.
fn stdout_report(
    name: &str,
    render: impl FnOnce(&mut std::io::StdoutLock<'_>) -> Result<()>,
) -> Result<()> {
    write_report_to(&mut std::io::stdout().lock(), name, render)
}

fn write_report_to<W: Write>(
    out: &mut W,
    name: &str,
    render: impl FnOnce(&mut W) -> Result<()>,
) -> Result<()> {
    render(out).with_context(|| format!("failed to write {name} report to stdout"))?;
    out.flush()
        .with_context(|| format!("failed to flush {name} report to stdout"))
}

// Check the final flush too. A successful buffered write can still leave
// the reader without the last part of a report.
fn write_stdout(value: impl std::fmt::Display) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    write!(out, "{value}")?;
    out.flush()
}

fn clean_entries(path: &Path) -> Result<Option<std::fs::ReadDir>> {
    if !shipper_core::cli_bridge::state_directory_exists(path)? {
        return Ok(None);
    }
    Ok(Some(std::fs::read_dir(path)?))
}

fn run_clean(
    state_dir: &PathBuf,
    workspace_root: &Path,
    keep_receipt: bool,
    force: bool,
    format: &str,
) -> Result<()> {
    let abs_state = if state_dir.is_absolute() {
        state_dir.clone()
    } else {
        workspace_root.join(state_dir)
    };

    let json = format == "json";

    let Some(entries) = clean_entries(&abs_state)
        .with_context(|| format!("cannot access state directory {}", abs_state.display()))?
    else {
        return print_clean_report(&abs_state, false, Vec::new(), json);
    };

    // Every immediate subdirectory can be a registry, including "cache".
    // Never descend through symlinks or recursively erase an evidence tree.
    let mut dirs_to_clean = vec![abs_state.clone()];
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            dirs_to_clean.push(entry.path());
        }
    }

    // Refuse the whole selection before deleting any evidence. Keep every
    // acquired owner alive through the entire deletion pass, so a cooperating
    // publisher cannot add a hold after validation or enter an earlier directory
    // while a later directory is still being cleaned.
    let mut prepared = dirs_to_clean
        .into_iter()
        .map(|dir| PreparedCleanDirectory::acquire(dir, workspace_root, force))
        .collect::<Result<Vec<_>>>()?;
    let mut actions = Vec::new();
    for directory in &prepared {
        actions.extend(directory.clean(keep_receipt)?);
    }
    for directory in &mut prepared {
        directory.owner.finish()?;
    }

    print_clean_report(&abs_state, true, actions, json)
}

fn print_clean_report(
    state_dir: &Path,
    existed: bool,
    actions: Vec<CleanAction>,
    json: bool,
) -> Result<()> {
    let report = CleanReport {
        schema_version: "shipper.clean.v1",
        command: "clean",
        state_dir: state_dir.display().to_string(),
        state_dir_existed: existed,
        actions,
    };
    let mut out = std::io::stdout().lock();
    write_clean_report(&mut out, &report, json).with_context(|| {
        let result = if existed {
            "cleanup completed"
        } else {
            "state directory absent, nothing removed"
        };
        format!(
            "failed to write clean report to stdout. {result} at {}. Inspect the directory before another cleanup",
            state_dir.display()
        )
    })
}

fn write_clean_report(out: &mut impl Write, report: &CleanReport, json: bool) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, report)?;
        writeln!(out)?;
    } else if !report.state_dir_existed {
        writeln!(out, "State directory does not exist: {}", report.state_dir)?;
    } else {
        for action in &report.actions {
            match action {
                CleanAction::Removed(path) => writeln!(out, "Removed: {path}")?,
                CleanAction::Kept(path) if path.ends_with(".previous.json") => {
                    writeln!(out, "Kept: {path} (rehearsal history)")?
                }
                CleanAction::Kept(path) => {
                    writeln!(out, "Kept: {path} (--keep-receipt specified)")?
                }
            }
        }
        writeln!(out, "Clean complete")?;
    }
    out.flush()?;
    Ok(())
}

struct PreparedCleanDirectory {
    path: PathBuf,
    owner: shipper_core::lock::CleanupReservation,
}

impl PreparedCleanDirectory {
    fn acquire(dir: PathBuf, workspace_root: &Path, force: bool) -> Result<Self> {
        // Ownership spans every deletion, even if the advisory JSON is missing.
        // Never unlink the persistent OS guard or steal it with --force.
        let owner = shipper_core::lock::CleanupReservation::acquire(&dir, workspace_root, force)
            .with_context(|| {
                format!(
                    "cannot clean: active lock exists or ownership is unavailable in {}",
                    dir.display()
                )
            })?;

        if force && owner.has_predecessor() {
            writeln!(
                std::io::stderr().lock(),
                "[warn] --force assumes any legacy or foreign publisher is quiescent before cleaning {}",
                dir.display()
            )
            .context("cannot write the --force warning to stderr before cleanup")?;
        }

        // A link may hide the sole process-cleanup record. Check every
        // selected directory before deleting anything, even with --force.
        // Regular files with corrupt contents still follow the policy below.
        for path in [
            shipper_core::state::execution_state::state_path(&dir),
            shipper_core::state::events::events_path(&dir),
            shipper_core::state::execution_state::receipt_path(&dir),
            shipper_core::state::execution_state::reconciliation_path(&dir),
            shipper_core::state::rehearsal::rehearsal_path(&dir),
        ] {
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => bail!(
                    "cannot clean: expected a regular file at {}. Preserve the evidence and inspect the path",
                    path.display()
                ),
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot clean: failed to inspect {}", path.display())
                    });
                }
            }
        }

        // The absence of a live publisher owner does not prove that a prior
        // process's descendants were contained. Clean is not a hold-clearing
        // command, even with --force. Preserve ordinary corrupt-artifact cleanup
        // when the validator reports a read error rather than a typed hold.
        if let Err(error) = engine::validate_publish_cleanup_safety(&dir)
            && matches!(
                engine::classify_publish_stop(&error),
                Some(engine::PublishStopClassification::CleanupIncomplete)
            )
        {
            return Err(error.context(
                "cannot clean: retained process cleanup is incomplete; preserve the evidence and investigate the prior Cargo process",
            ));
        }

        Ok(Self { path: dir, owner })
    }

    fn clean(&self, keep_receipt: bool) -> Result<Vec<CleanAction>> {
        let dir = &self.path;
        #[cfg(test)]
        CLEAN_DELETE_OBSERVER.with(|observer| {
            if let Some(observer) = observer.borrow().as_ref() {
                observer(dir);
            }
        });
        let mut actions = Vec::new();
        let state_path = dir.join(shipper_core::state::execution_state::STATE_FILE);
        let receipt_path = dir.join(shipper_core::state::execution_state::RECEIPT_FILE);
        let reconciliation_path =
            dir.join(shipper_core::state::execution_state::RECONCILIATION_FILE);

        // Deleting a later rehearsal start must never make an earlier
        // receipt eligible as a standalone transfer. Retain it as history.
        if let Some(archive) = shipper_core::state::rehearsal::archive_previous(dir)? {
            let current = shipper_core::state::rehearsal::rehearsal_path(dir);
            actions.push(CleanAction::Removed(current.display().to_string()));
            actions.push(CleanAction::Kept(archive.display().to_string()));
        }

        // Remove state file
        if state_path.exists() {
            std::fs::remove_file(&state_path)
                .with_context(|| format!("failed to remove state file {}", state_path.display()))?;
            actions.push(CleanAction::Removed(state_path.display().to_string()));
        }

        // Remove event logs (authoritative + preflight-only sidecars)
        for events_path in discover_event_logs(dir, false)? {
            if events_path.exists() {
                std::fs::remove_file(&events_path).with_context(|| {
                    format!("failed to remove events file {}", events_path.display())
                })?;
                actions.push(CleanAction::Removed(events_path.display().to_string()));
            }
        }

        // Optionally remove receipt file
        if !keep_receipt && receipt_path.exists() {
            std::fs::remove_file(&receipt_path).with_context(|| {
                format!("failed to remove receipt file {}", receipt_path.display())
            })?;
            actions.push(CleanAction::Removed(receipt_path.display().to_string()));
        } else if keep_receipt && receipt_path.exists() {
            actions.push(CleanAction::Kept(receipt_path.display().to_string()));
        }

        if !keep_receipt && reconciliation_path.exists() {
            std::fs::remove_file(&reconciliation_path).with_context(|| {
                format!(
                    "failed to remove reconciliation file {}",
                    reconciliation_path.display()
                )
            })?;
            actions.push(CleanAction::Removed(
                reconciliation_path.display().to_string(),
            ));
        } else if keep_receipt && reconciliation_path.exists() {
            actions.push(CleanAction::Kept(reconciliation_path.display().to_string()));
        }

        Ok(actions)
    }
}

#[cfg(test)]
type CleanDeleteObserver = Box<dyn Fn(&Path)>;

#[cfg(test)]
thread_local! {
    static CLEAN_DELETE_OBSERVER: std::cell::RefCell<Option<CleanDeleteObserver>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn clean_single_dir(
    dir: &Path,
    workspace_root: &Path,
    keep_receipt: bool,
    force: bool,
) -> Result<Vec<CleanAction>> {
    let mut prepared = PreparedCleanDirectory::acquire(dir.to_path_buf(), workspace_root, force)?;
    let actions = prepared.clean(keep_receipt)?;
    prepared.owner.finish()?;
    Ok(actions)
}

fn run_config_with_loopback(cmd: ConfigCommands, allow_loopback: bool, quiet: bool) -> Result<()> {
    match cmd {
        ConfigCommands::Init { output } => {
            let template = ShipperConfig::default_toml_template();
            // Atomic create-new protects existing files, symlinks, and a path
            // another process creates between invocation and this open.
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&output)
                .map_err(|error| {
                    let hint = match error.kind() {
                        std::io::ErrorKind::AlreadyExists => "Your existing paths are preserved. Choose an unused path with `shipper config init --output <new-path>`",
                        std::io::ErrorKind::NotFound => "Create the parent directory first or choose a file in an existing directory with `--output`",
                        _ => "Check the parent directory and write permissions, or choose another path with `--output`",
                    };
                    anyhow::Error::new(error).context(format!(
                        "Failed to create new config file at {}. {hint}",
                        output.display()
                    ))
                })?;
            file.write_all(template.as_bytes())
                .and_then(|()| file.sync_all())
                .with_context(|| {
                    format!(
                        "Failed to finish new config file at {}; the new file may be incomplete. Inspect it before retrying or choose another --output path",
                        output.display()
                    )
                })?;
            if !quiet {
                let next = if output == Path::new(".shipper.toml") {
                    "Run `shipper config validate` to check the configuration."
                } else {
                    "Run `shipper config validate --path <file>` with the path shown above."
                };
                write_stdout(format_args!(
                    "Created configuration file: {}\n\nEdit the file to customize shipper settings for your workspace.\n{next}\n",
                    output.display()
                )).with_context(|| format!(
                    "failed to write confirmation to stdout. Configuration file created at {}. {next}",
                    output.display()
                ))?;
            }
        }
        ConfigCommands::Validate { path } => {
            if !path
                .try_exists()
                .with_context(|| format!("Failed to access config file: {}", path.display()))?
            {
                bail!(
                    "Config file not found: {}\n  \
                     * run `shipper config init --output <file>` with that path to create a default\n  \
                     * or point at an existing file with `shipper config validate --path <file>`\n  \
                     Shipper runs fine without a config file — every setting has a default \
                     and CLI flags override both.",
                    path.display()
                );
            }
            let config = ShipperConfig::load_from_file_without_value_validation(&path)
                .with_context(|| format!("Failed to load config file: {}", path.display()))?;
            config
                .validate_with_loopback(allow_loopback)
                .with_context(|| {
                    format!("Configuration validation failed for {}", path.display())
                })?;
            if !quiet {
                write_stdout(format_args!(
                    "Configuration file is valid: {}\n",
                    path.display()
                ))
                .with_context(|| {
                    format!(
                        "failed to write confirmation to stdout. Configuration file {} is valid",
                        path.display()
                    )
                })?;
            }
        }
    }
    Ok(())
}

fn run_completion(shell: &Shell) -> Result<()> {
    // The script is bounded by the CLI definition. Even try_generate in
    // clap_complete 4.6.12 can panic on a failed Fish helper write, so only
    // give the generator an in-memory writer and own the fallible I/O here.
    let mut script = Vec::new();
    clap_complete::generate(*shell, &mut Cli::command(), "shipper", &mut script);
    let mut output = std::io::stdout().lock();
    output
        .write_all(&script)
        .and_then(|()| output.flush())
        .context("failed to write shell completion script")
}

#[cfg(test)]
mod tests {
    mod clean_lock_ownership;
    mod cleanup_incomplete;
    mod live_event_text;

    use std::fs;

    use serial_test::serial;
    use shipper_types::Timestamp;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn report_fails_when_only_the_final_flush_is_lost() {
        struct Buffered(Vec<u8>);
        impl Write for Buffered {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }

        let mut out = Buffered(Vec::new());
        let result = write_report_to(&mut out, "plan", |writer| {
            writeln!(writer, "complete body")?;
            Ok(())
        });
        assert_eq!(out.0, b"complete body\n");
        let err = result.expect_err("a buffered write does not prove delivery");
        assert_eq!(err.to_string(), "failed to flush plan report to stdout");
        assert_eq!(
            err.downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::BrokenPipe)
        );
    }

    // ── Multi-registry exit-code aggregation ────────────────────────

    #[test]
    fn worst_result_keeps_the_worse_outcome_regardless_of_order() {
        use ExecutionResult::{CompleteFailure, PartialFailure, Success};

        // A later success must not mask an earlier failure: with
        // `--registries a,b`, a partial failure on `a` followed by a clean
        // `b` used to exit 0 because only the last outcome was kept.
        assert!(matches!(
            worst_result(Some(PartialFailure), &Success),
            PartialFailure
        ));
        assert!(matches!(
            worst_result(Some(Success), &PartialFailure),
            PartialFailure
        ));
        assert!(matches!(
            worst_result(Some(PartialFailure), &CompleteFailure),
            CompleteFailure
        ));
        // Severity, not exit-code magnitude: CompleteFailure exits 1 and
        // PartialFailure exits 2, so a numeric max would pick the wrong one.
        assert!(matches!(
            worst_result(Some(CompleteFailure), &PartialFailure),
            CompleteFailure
        ));
        // First registry seeds the accumulator.
        assert!(matches!(
            worst_result(None, &PartialFailure),
            PartialFailure
        ));
        assert!(matches!(worst_result(Some(Success), &Success), Success));
    }

    #[test]
    fn generic_engine_error_does_not_borrow_stale_reconciliation_evidence() -> Result<()> {
        let td = tempdir().context("create stale-evidence fixture")?;
        for artifact in ["state.json", "events.jsonl", "reconciliation.json"] {
            fs::write(td.path().join(artifact), "{}").context("write stale evidence marker")?;
        }

        let marked = mark_publish_engine_error(
            anyhow::anyhow!("unrelated engine failure"),
            "json",
            td.path(),
        );
        let publish_error = marked
            .downcast_ref::<PublishEarlyError>()
            .context("generic publish error marker")?;
        anyhow::ensure!(publish_error.category == "publish_failed");
        anyhow::ensure!(publish_error.safe_to_rerun.value.is_none());
        anyhow::ensure!(publish_error.evidence.is_empty());
        Ok(())
    }

    #[derive(Default)]
    struct TestReporter {
        infos: Vec<String>,
        warns: Vec<String>,
        errors: Vec<String>,
    }

    impl Reporter for TestReporter {
        fn info(&mut self, msg: &str) {
            self.infos.push(msg.to_string());
        }

        fn warn(&mut self, msg: &str) {
            self.warns.push(msg.to_string());
        }

        fn error(&mut self, msg: &str) {
            self.errors.push(msg.to_string());
        }
    }

    #[test]
    fn parse_duration_handles_valid_and_invalid_inputs() {
        assert!(parse_duration("1s").is_ok());
        assert!(parse_duration("nope").is_err());
    }

    #[test]
    fn exit_code_for_result_maps_correctly() {
        use std::process::ExitCode;

        // Success → 0
        assert_eq!(
            ExitCode::SUCCESS,
            exit_code_for_result(&ExecutionResult::Success)
        );
        // PartialFailure → 2 (CI gate: resume recommended)
        assert_eq!(
            ExitCode::from(2),
            exit_code_for_result(&ExecutionResult::PartialFailure)
        );
        // CompleteFailure → 1 (hard failure)
        assert_eq!(
            ExitCode::FAILURE,
            exit_code_for_result(&ExecutionResult::CompleteFailure)
        );
    }

    #[test]
    fn publish_outcome_mapping_fails_closed_and_preserves_rerun_contract() {
        use ExecutionResult::{CompleteFailure, PartialFailure, Success};

        struct Case {
            name: &'static str,
            result: ExecutionResult,
            counts: CommandJsonPackageCounts,
            action: ActionKind,
            safe_to_rerun: bool,
            failure_class: Option<&'static str>,
            has_command: bool,
        }

        let counts = |published,
                      pending,
                      failed,
                      ambiguous,
                      uploaded,
                      retryable_failures,
                      permanent_failures,
                      ambiguous_failures| CommandJsonPackageCounts {
            published,
            pending,
            failed,
            ambiguous,
            cleanup_incomplete: 0,
            uploaded,
            skipped: 0,
            next_package: None,
            retryable_failures,
            permanent_failures,
            ambiguous_failures,
            first_omitted_resumable: None,
        };

        let cases = [
            Case {
                name: "success is terminal",
                result: Success,
                counts: counts(1, 0, 0, 0, 0, 0, 0, 0),
                action: ActionKind::NoneComplete,
                safe_to_rerun: true,
                failure_class: None,
                has_command: false,
            },
            Case {
                name: "pending partial resumes durable state",
                result: PartialFailure,
                counts: counts(1, 1, 0, 0, 0, 0, 0, 0),
                action: ActionKind::Resume,
                safe_to_rerun: false,
                failure_class: None,
                has_command: false,
            },
            Case {
                name: "retryable failure resumes durable state",
                result: PartialFailure,
                counts: counts(0, 0, 1, 0, 0, 1, 0, 0),
                action: ActionKind::Resume,
                safe_to_rerun: false,
                failure_class: Some("retryable"),
                has_command: false,
            },
            Case {
                name: "permanent failure requires repair",
                result: CompleteFailure,
                counts: counts(0, 0, 1, 0, 0, 0, 1, 0),
                action: ActionKind::ResolveBlockers,
                safe_to_rerun: false,
                failure_class: Some("permanent"),
                has_command: false,
            },
            Case {
                name: "ambiguous state requires reconciliation",
                result: PartialFailure,
                counts: counts(0, 0, 0, 1, 0, 0, 0, 0),
                action: ActionKind::Reconcile,
                safe_to_rerun: false,
                failure_class: Some("ambiguous"),
                has_command: false,
            },
            Case {
                name: "ambiguous failure also requires reconciliation",
                result: PartialFailure,
                counts: counts(0, 0, 1, 0, 0, 0, 0, 1),
                action: ActionKind::Reconcile,
                safe_to_rerun: false,
                failure_class: Some("ambiguous"),
                has_command: false,
            },
            Case {
                name: "uploaded state waits for registry truth",
                result: PartialFailure,
                counts: counts(0, 0, 0, 0, 1, 0, 0, 0),
                action: ActionKind::WaitForRegistry,
                safe_to_rerun: false,
                failure_class: Some("ambiguous"),
                has_command: false,
            },
            Case {
                name: "inconsistent complete result stops",
                result: CompleteFailure,
                counts: counts(1, 0, 0, 0, 0, 0, 0, 0),
                action: ActionKind::StopAndInvestigate,
                safe_to_rerun: true,
                failure_class: None,
                has_command: false,
            },
        ];

        for case in cases {
            let outcome =
                build_publish_operator_outcome(&case.result, &case.counts, Path::new("run-state"));
            assert_eq!(outcome.next_action.kind, case.action, "{}", case.name);
            assert_eq!(
                outcome.safe_to_rerun.value, case.safe_to_rerun,
                "{}",
                case.name
            );
            assert_eq!(outcome.failure_class, case.failure_class, "{}", case.name);
            assert_eq!(
                outcome.next_action.command_line().is_some(),
                case.has_command,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn omitted_resume_scope_guidance_preserves_blocker_precedence() {
        for (ambiguous, ambiguous_failures, uploaded, permanent_failures, expected) in [
            (0, 0, 0, 0, ActionKind::Resume),
            (1, 0, 0, 0, ActionKind::Reconcile),
            (0, 1, 0, 0, ActionKind::Reconcile),
            (0, 0, 1, 0, ActionKind::WaitForRegistry),
            (0, 0, 0, 1, ActionKind::ResolveBlockers),
        ] {
            let counts = CommandJsonPackageCounts {
                pending: 1,
                first_omitted_resumable: Some("alpha".to_string()),
                failed: ambiguous_failures + permanent_failures,
                ambiguous,
                ambiguous_failures,
                uploaded,
                permanent_failures,
                ..CommandJsonPackageCounts::default()
            };
            let publish = build_publish_operator_outcome(
                &ExecutionResult::PartialFailure,
                &counts,
                Path::new("run-state"),
            );
            let resume = build_resume_operator_outcome(
                &ExecutionResult::PartialFailure,
                &counts,
                Path::new("run-state"),
            );
            assert_eq!(resume.safe_to_resume.value, expected == ActionKind::Resume);
            for action in [publish.next_action, resume.next_action] {
                assert_eq!(action.kind, expected);
                assert_eq!(
                    action.reason.contains("remove --resume-from"),
                    expected == ActionKind::Resume
                );
                assert!(
                    action.command.is_empty(),
                    "scope guidance must not invent invocation context"
                );
            }
        }
    }

    #[test]
    fn publish_resume_action_preserves_state_identity_without_fabricating_context() {
        let counts = CommandJsonPackageCounts {
            pending: 1,
            ..CommandJsonPackageCounts::default()
        };
        let outcome = build_publish_operator_outcome(
            &ExecutionResult::PartialFailure,
            &counts,
            Path::new("custom-state"),
        );

        assert!(outcome.next_action.command.is_empty());
        assert!(outcome.next_action.reason.contains("custom-state"));
        assert!(outcome.next_action.reason.contains("readiness settings"));
    }

    #[test]
    fn resume_outcome_mapping_fails_closed_and_preserves_resume_contract() -> Result<()> {
        use ExecutionResult::{CompleteFailure, PartialFailure, Success};

        struct Case {
            name: &'static str,
            result: ExecutionResult,
            counts: CommandJsonPackageCounts,
            action: ActionKind,
            safe_to_resume: bool,
            failure_class: Option<&'static str>,
        }

        let counts = |pending,
                      failed,
                      ambiguous,
                      uploaded,
                      retryable_failures,
                      permanent_failures,
                      ambiguous_failures| CommandJsonPackageCounts {
            pending,
            failed,
            ambiguous,
            uploaded,
            retryable_failures,
            permanent_failures,
            ambiguous_failures,
            ..CommandJsonPackageCounts::default()
        };

        let cases = [
            Case {
                name: "success is terminal",
                result: Success,
                counts: counts(0, 0, 0, 0, 0, 0, 0),
                action: ActionKind::NoneComplete,
                safe_to_resume: true,
                failure_class: None,
            },
            Case {
                name: "pending state resumes",
                result: PartialFailure,
                counts: counts(1, 0, 0, 0, 0, 0, 0),
                action: ActionKind::Resume,
                safe_to_resume: true,
                failure_class: None,
            },
            Case {
                name: "retryable failure resumes",
                result: PartialFailure,
                counts: counts(0, 1, 0, 0, 1, 0, 0),
                action: ActionKind::Resume,
                safe_to_resume: true,
                failure_class: Some("retryable"),
            },
            Case {
                name: "permanent failure requires repair",
                result: CompleteFailure,
                counts: counts(0, 1, 0, 0, 0, 1, 0),
                action: ActionKind::ResolveBlockers,
                safe_to_resume: false,
                failure_class: Some("permanent"),
            },
            Case {
                name: "ambiguous package requires reconciliation",
                result: PartialFailure,
                counts: counts(0, 0, 1, 0, 0, 0, 0),
                action: ActionKind::Reconcile,
                safe_to_resume: false,
                failure_class: Some("ambiguous"),
            },
            Case {
                name: "ambiguous failure requires reconciliation",
                result: PartialFailure,
                counts: counts(0, 1, 0, 0, 0, 0, 1),
                action: ActionKind::Reconcile,
                safe_to_resume: false,
                failure_class: Some("ambiguous"),
            },
            Case {
                name: "uploaded package waits for registry truth",
                result: PartialFailure,
                counts: counts(0, 0, 0, 1, 0, 0, 0),
                action: ActionKind::WaitForRegistry,
                safe_to_resume: false,
                failure_class: Some("ambiguous"),
            },
            Case {
                name: "result and terminal states disagree",
                result: CompleteFailure,
                counts: counts(0, 0, 0, 0, 0, 0, 0),
                action: ActionKind::StopAndInvestigate,
                safe_to_resume: false,
                failure_class: None,
            },
        ];

        for case in cases {
            let outcome = build_resume_operator_outcome(
                &case.result,
                &case.counts,
                Path::new("custom-state"),
            );
            anyhow::ensure!(
                outcome.next_action.kind == case.action,
                "{}: unexpected action",
                case.name
            );
            anyhow::ensure!(
                outcome.safe_to_resume.value == case.safe_to_resume,
                "{}: unexpected resume posture",
                case.name
            );
            anyhow::ensure!(
                outcome.failure_class == case.failure_class,
                "{}: unexpected failure class",
                case.name
            );
            anyhow::ensure!(
                outcome.next_action.command.is_empty(),
                "{}: resume outcome fabricated a command",
                case.name
            );
        }

        Ok(())
    }

    #[test]
    fn resume_legacy_and_typed_safety_preserve_intentional_compatibility_divergence() -> Result<()>
    {
        let retryable = CommandJsonPackageCounts {
            failed: 1,
            retryable_failures: 1,
            ..CommandJsonPackageCounts::default()
        };
        let retryable_outcome = build_resume_operator_outcome(
            &ExecutionResult::PartialFailure,
            &retryable,
            Path::new("state"),
        );
        anyhow::ensure!(!legacy_safe_to_resume(&retryable));
        anyhow::ensure!(retryable_outcome.safe_to_resume.value);

        let uploaded = CommandJsonPackageCounts {
            uploaded: 1,
            ..CommandJsonPackageCounts::default()
        };
        let uploaded_outcome = build_resume_operator_outcome(
            &ExecutionResult::PartialFailure,
            &uploaded,
            Path::new("state"),
        );
        anyhow::ensure!(legacy_safe_to_resume(&uploaded));
        anyhow::ensure!(!uploaded_outcome.safe_to_resume.value);

        Ok(())
    }

    #[test]
    fn relative_publish_evidence_is_resolved_against_the_workspace() {
        let resolved =
            publish_evidence_state_dir(Path::new("workspace"), Path::new("custom-state"));
        assert_eq!(resolved, Path::new("workspace").join("custom-state"));

        let absolute = std::env::temp_dir().join("shipper-publish-outcome-evidence");
        assert_eq!(
            publish_evidence_state_dir(Path::new("ignored"), &absolute),
            absolute
        );
    }

    /// Regression guard for the top-level error format (PR #417 regression:
    /// `{e:#}` flattened cause chains into one line; `format_error` must
    /// preserve the readable `Error:` / `Caused by:` structure). If this
    /// test fails, do NOT change the assertions — the renderer regressed.
    #[test]
    fn report_error_format_preserves_multi_line_cause_chain() {
        // Build a three-level chain: outer -> mid -> leaf.
        let leaf = std::io::Error::other("leaf cause");
        let mid = anyhow::Error::new(leaf).context("mid context");
        let error = mid.context("outer context");

        let rendered = format_error(&error);

        // Must start with the top-level "Error:" prefix.
        assert!(
            rendered.starts_with("Error: outer context"),
            "missing `Error:` prefix; got:\n{rendered}"
        );
        // Must have a blank line then a `Caused by:` section header.
        assert!(
            rendered.contains("\n\nCaused by:"),
            "missing blank-line + `Caused by:` section; got:\n{rendered}"
        );
        // Every cause level must be present.
        assert!(
            rendered.contains("mid context"),
            "mid cause missing; got:\n{rendered}"
        );
        assert!(
            rendered.contains("leaf cause"),
            "leaf cause missing; got:\n{rendered}"
        );
        // Must NOT collapse to a single line with `: ` separators (the
        // `{e:#}` regression signature).
        let first_line = rendered.lines().next().unwrap();
        assert!(
            !first_line.contains("outer context: mid context"),
            "cause chain collapsed to single line (`{{e:#}}` regression); got:\n{rendered}"
        );
    }

    #[test]
    fn publish_early_error_redacts_secret_bearing_cause() {
        let error = anyhow::anyhow!("CARGO_REGISTRY_TOKEN=EARLY_ERROR_SECRET")
            .context("publish authorization failed");
        let classification = classify_publish_early_error(&error);
        let marked = mark_publish_early_error(error, "json", classification);
        let publish_error = marked
            .downcast_ref::<PublishEarlyError>()
            .expect("publish marker");
        assert_eq!(publish_error.category, "authentication_required");
        assert!(publish_error.rendered_error.contains("[REDACTED]"));
        assert!(!publish_error.rendered_error.contains("EARLY_ERROR_SECRET"));
    }

    #[test]
    fn publish_early_error_category_uses_raw_cause_not_generic_hint() {
        let lock = anyhow::anyhow!("failed to acquire publish lock: stale lock");
        let unknown = anyhow::anyhow!("unexpected internal adapter failure");
        let registry = anyhow::anyhow!("registry request failed: connection refused");

        assert_eq!(classify_publish_early_error(&lock).0, "state_conflict");
        assert_eq!(classify_publish_early_error(&unknown).0, "publish_failed");
        assert_eq!(
            classify_publish_early_error(&registry).0,
            "registry_unreachable"
        );
    }

    #[test]
    fn global_flags_parse_after_subcommand() {
        let cli = Cli::try_parse_from([
            "shipper",
            "preflight",
            "--allow-dirty",
            "--strict-ownership",
            "--verify-mode",
            "package",
            "--policy",
            "safe",
            "--format",
            "json",
        ])
        .expect("parse CLI");

        assert!(matches!(
            cli.cmd,
            Some(Commands::Preflight {
                preflight_only: false
            })
        ));
        assert!(cli.allow_dirty);
        assert!(cli.strict_ownership);
        assert_eq!(cli.verify_mode.as_deref(), Some("package"));
        assert_eq!(cli.policy.as_deref(), Some("safe"));
        assert_eq!(cli.format, "json");
    }

    #[test]
    fn destination_occurrences_ignore_attached_values_and_positional_text() {
        let args = [
            "--package=--registry",
            "--registry",
            "private",
            "--",
            "--registry=other",
        ];
        assert_eq!(
            global_package_selection(&cli_command(), args.into_iter().map(Into::into)).unwrap(),
            ["--registry"]
        );
    }

    #[test]
    fn durable_status_validation_rejects_both_multi_registry_selectors() -> Result<()> {
        for args in [
            ["shipper", "--registries", "a,b", "status", "--durable"].as_slice(),
            ["shipper", "--all-registries", "status", "--durable"].as_slice(),
        ] {
            let matches = cli_command().try_get_matches_from(args)?;
            let cli = Cli::from_arg_matches(&matches)?;
            let error = validate_cli_combinations(&cli).err().ok_or_else(|| {
                anyhow::anyhow!("multi-registry durable status validated: {args:?}")
            })?;
            anyhow::ensure!(
                error.kind() == clap::error::ErrorKind::ArgumentConflict,
                "expected argument conflict for {args:?}, got {:?}: {error}",
                error.kind()
            );
        }

        let singular_matches = cli_command().try_get_matches_from([
            "shipper",
            "--registry",
            "private",
            "status",
            "--durable",
        ])?;
        let singular = Cli::from_arg_matches(&singular_matches)?;
        anyhow::ensure!(
            validate_cli_combinations(&singular).is_ok(),
            "single-registry durable status must remain accepted"
        );
        Ok(())
    }

    // #100 — `--preflight-only` on `shipper preflight` must parse into a
    // `fresh_audit=true` signal. This test pins the clap surface: the
    // flag is exposed on the preflight subcommand (and defaults to
    // `false` on all invocations), and the flag name is scoped to that
    // subcommand only — clap must reject it on unrelated subcommands.
    #[test]
    fn preflight_only_flag_parses_and_defaults_to_false() {
        // Explicit: flag present.
        let cli = Cli::try_parse_from(["shipper", "preflight", "--preflight-only"])
            .expect("parse with flag");
        match cli.cmd {
            Some(Commands::Preflight { preflight_only }) => assert!(preflight_only),
            other => panic!("expected Preflight, got {other:?}"),
        }

        // Default: flag absent → false.
        let cli = Cli::try_parse_from(["shipper", "preflight"]).expect("parse without flag");
        match cli.cmd {
            Some(Commands::Preflight { preflight_only }) => {
                assert!(
                    !preflight_only,
                    "preflight_only must default to false for back-compat"
                );
            }
            other => panic!("expected Preflight, got {other:?}"),
        }

        // Flag is scoped to `preflight`: unknown on other subcommands.
        Cli::try_parse_from(["shipper", "publish", "--preflight-only"])
            .expect_err("must reject --preflight-only on publish");
    }

    #[test]
    fn status_watch_flag_parses() {
        let cli = Cli::try_parse_from(["shipper", "status", "--watch"]).expect("parse status");
        match cli.cmd {
            Some(Commands::Status { watch, durable }) => {
                assert!(watch);
                assert!(!durable);
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    #[test]
    fn every_help_flag_exits_in_clap_before_dispatch() {
        // Test the same fully built command as run(). Checking rendered
        // help text alone misses a broken flag lookup after customization.
        fn check(root: &Command, cmd: &Command, path: &mut Vec<String>) {
            for flag in ["--help", "-h"] {
                let args = path.iter().map(String::as_str).chain([flag]);
                let err = root
                    .clone()
                    .try_get_matches_from(args)
                    .expect_err("help must never enter the command handler");
                assert_eq!(
                    err.kind(),
                    clap::error::ErrorKind::DisplayHelp,
                    "unexpected parse for {path:?} {flag}: {err}"
                );
            }
            if path.len() > 1 && cmd.has_subcommands() {
                let err = root
                    .clone()
                    .try_get_matches_from(path.iter())
                    .expect_err("a missing subcommand must not enter the command handler");
                assert_eq!(
                    err.kind(),
                    clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand,
                    "unexpected parse for {path:?}: {err}"
                );
            }
            for sub in cmd.get_subcommands().filter(|sub| sub.get_name() != "help") {
                path.push(sub.get_name().to_owned());
                check(root, sub, path);
                path.pop();
            }
        }

        let root = cli_command();
        check(&root, &root, &mut vec!["shipper".to_owned()]);
    }

    #[test]
    fn status_help_exposes_durable_inspection_without_advertising_publish_controls() {
        let mut status_command = cli_command()
            .find_subcommand("status")
            .expect("status command")
            .clone();
        let help = status_command.render_help().to_string();

        for flag in ["--watch", "--durable", "--encrypt", "--encrypt-passphrase"] {
            assert!(
                help.split_whitespace().any(|word| word == flag),
                "status help lost its inspection option {flag}"
            );
        }
        for flag in [
            "--allow-dirty",
            "--no-verify",
            "--max-attempts",
            "--parallel",
            "--webhook-secret",
        ] {
            assert!(
                !help.contains(flag),
                "status help leaked publish control {flag}"
            );
        }

        // Global flags remain parseable after a subcommand for compatibility
        // with existing scripts, even when the command help omits controls
        // that do not affect read-only status inspection.
        let cli = Cli::try_parse_from([
            "shipper",
            "status",
            "--no-verify",
            "--max-attempts",
            "2",
            "--parallel",
            "--webhook-secret",
            "compatibility-value",
        ])
        .expect("compatibility flags should remain parseable");
        assert!(cli.no_verify);
        assert_eq!(cli.max_attempts, Some(2));
        assert!(cli.parallel);
        assert_eq!(cli.webhook_secret.as_deref(), Some("compatibility-value"));
        assert!(matches!(
            cli.cmd,
            Some(Commands::Status {
                watch: false,
                durable: false
            })
        ));
    }

    #[test]
    fn cli_reporter_methods_are_callable() {
        let mut rep = CliReporter::new(false, false);
        rep.info("info");
        rep.warn("warn");
        rep.error("error");
    }

    #[test]
    fn cli_reporter_retry_wait_without_progress_blocks_for_delay() {
        // With no progress handle installed, retry_wait falls back to the
        // legacy warn-line + sleep path. Assert it still blocks for the
        // full remaining delay for compatibility with countdown callers.
        use std::time::Instant;
        let mut rep = CliReporter::new(true, false); // quiet to suppress stderr
        let delay = Duration::from_millis(60);
        let start = Instant::now();
        rep.retry_wait(
            "pkg",
            "0.1.0",
            1,
            3,
            delay,
            shipper_core::types::ErrorClass::Retryable,
            "rate limited",
        );
        assert!(
            start.elapsed() >= delay,
            "retry_wait returned early: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn cli_reporter_retry_wait_without_progress_warns_and_blocks_for_delay() {
        use std::time::Instant;
        let mut rep = CliReporter::new(false, false);
        let delay = Duration::from_millis(40);
        let start = Instant::now();
        rep.retry_wait(
            "pkg",
            "0.1.0",
            1,
            3,
            delay,
            shipper_core::types::ErrorClass::Retryable,
            "rate limited",
        );
        assert!(start.elapsed() >= delay);
    }

    #[test]
    fn cli_reporter_retry_wait_with_progress_routes_through_countdown() {
        // Installing a (silent) progress handle should route retry_wait
        // through ProgressReporter::retry_countdown — still blocks for the
        // delay, with no panic from the set_status path.
        use std::time::Instant;
        let mut rep = CliReporter::new(false, false);
        rep.install_progress(
            crate::output::progress::ProgressReporter::silent(2),
            BTreeMap::from([(String::from("pkg@1.0.0"), 2usize)]),
        );
        let delay = Duration::from_millis(40);
        let start = Instant::now();
        rep.retry_wait(
            "pkg",
            "1.0.0",
            2,
            5,
            delay,
            shipper_core::types::ErrorClass::Retryable,
            "server busy",
        );
        assert!(start.elapsed() >= delay);
        assert!(rep.take_progress().is_some());
    }

    #[test]
    fn cli_reporter_retry_wait_updates_progress_to_retrying_package() {
        let mut rep = CliReporter::new(true, false);
        rep.install_progress(
            crate::output::progress::ProgressReporter::silent(3),
            BTreeMap::from([(String::from("beta@0.2.0"), 2usize)]),
        );

        rep.retry_wait(
            "beta",
            "0.2.0",
            1,
            3,
            Duration::from_millis(1),
            shipper_core::types::ErrorClass::Retryable,
            "server busy",
        );

        let progress = rep.take_progress().expect("progress handle");
        assert_eq!(progress.current_package(), 2);
        assert_eq!(progress.current_name(), "beta@0.2.0");
    }

    #[test]
    fn cli_reporter_default_impl_preserves_warn_line() {
        // Sanity check: TestReporter uses the default retry_wait, which
        // should call warn() exactly once with the canonical format.
        let mut tr = TestReporter::default();
        tr.retry_wait(
            "foo",
            "1.2.3",
            1,
            5,
            Duration::from_millis(1),
            shipper_core::types::ErrorClass::Retryable,
            "transient failure",
        );
        assert_eq!(tr.warns.len(), 1);
        let w = &tr.warns[0];
        assert!(w.contains("foo@1.2.3"));
        assert!(w.contains("transient failure"));
        assert!(w.contains("Retryable"));
        assert!(w.contains("attempt 2/5"));
    }

    #[test]
    fn preflight_failure_hint_names_common_release_blockers() {
        let hint = preflight_failure_hint(Path::new(".shipper"), false);

        for expected in [
            "missing token/auth",
            "dirty git",
            "version already exists",
            "ownership failure",
            "registry unreachable",
        ] {
            assert!(hint.contains(expected), "missing `{expected}` in:\n{hint}");
        }
    }

    #[test]
    fn publish_failure_hint_names_ambiguity_rate_limit_and_lock_blockers() {
        let hint = publish_failure_hint(Path::new(".shipper"));
        assert!(
            hint.contains("shipper status --durable")
                && hint.contains("one registry at a time")
                && hint.contains("--state-dir"),
            "{hint}"
        );
        assert!(
            !hint.contains("shipper clean") && !hint.contains("--force"),
            "{hint}"
        );

        for expected in [
            "ambiguous publish",
            "rate limit or Retry-After",
            "version already exists",
            "stale lock",
            "auth/network failure",
        ] {
            assert!(hint.contains(expected), "missing `{expected}` in:\n{hint}");
        }
    }

    #[test]
    fn resume_failure_hint_names_state_and_reconciliation_blockers() {
        let hint = resume_failure_hint(Path::new(".shipper"));
        assert!(
            hint.contains("shipper status --durable")
                && hint.contains("one registry at a time")
                && hint.contains("--state-dir"),
            "{hint}"
        );
        assert!(
            !hint.contains("shipper clean") && !hint.contains("--force"),
            "{hint}"
        );

        for expected in [
            "state mismatch",
            "corrupt state",
            "stale lock",
            "ambiguous state",
        ] {
            assert!(hint.contains(expected), "missing `{expected}` in:\n{hint}");
        }
    }

    #[test]
    fn plan_failure_hint_names_manifest_and_package_blockers() {
        let hint = plan_failure_hint(
            Path::new("missing/Cargo.toml"),
            &[String::from("demo")],
            "preflight",
        );

        for expected in [
            "missing manifest",
            "selected package not publishable",
            "Cargo metadata failure",
        ] {
            assert!(hint.contains(expected), "missing `{expected}` in:\n{hint}");
        }
    }

    #[test]
    fn print_cmd_version_reports_missing_command() {
        let mut reporter = TestReporter::default();
        doctor::print_cmd_version("definitely-not-a-real-command-shipper", &mut reporter);
        assert!(reporter.warns.iter().any(|w| w.contains("unable to run")));
    }

    #[test]
    #[serial]
    fn print_cmd_version_reports_non_zero_exit() {
        let td = tempdir().expect("tempdir");
        let bin_dir = td.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir");

        #[cfg(windows)]
        let cmd_path = {
            let p = bin_dir.join("badver.cmd");
            fs::write(
                &p,
                "@echo off\r\necho bad version error 1>&2\r\nexit /b 1\r\n",
            )
            .expect("write");
            p
        };

        #[cfg(not(windows))]
        let cmd_path = {
            use std::os::unix::fs::PermissionsExt;

            let p = bin_dir.join("badver");
            fs::write(
                &p,
                "#!/usr/bin/env sh\necho bad version error >&2\nexit 1\n",
            )
            .expect("write");
            let mut perms = fs::metadata(&p).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&p, perms).expect("chmod");
            p
        };

        let mut reporter = TestReporter::default();
        doctor::print_cmd_version(cmd_path.to_str().expect("utf8"), &mut reporter);
        assert!(
            reporter
                .warns
                .iter()
                .any(|w| w.contains("--version failed"))
        );
    }

    #[test]
    fn test_reporter_collects_all_levels() {
        let mut reporter = TestReporter::default();
        reporter.info("i");
        reporter.warn("w");
        reporter.error("e");
        assert_eq!(reporter.infos, vec!["i".to_string()]);
        assert_eq!(reporter.warns, vec!["w".to_string()]);
        assert_eq!(reporter.errors, vec!["e".to_string()]);
    }

    #[test]
    fn status_watch_report_summarizes_state_and_scheduled_events() {
        let td = tempdir().expect("tempdir");
        let state_dir = td.path().join(".shipper");
        let now = Timestamp::now();
        let ws = plan::PlannedWorkspace {
            workspace_root: td.path().to_path_buf(),
            plan: ReleasePlan {
                plan_version: "shipper.plan.v1".to_string(),
                plan_id: "plan-watch".to_string(),
                created_at: now,
                registry: Registry::crates_io(),
                packages: vec![
                    PlannedPackage {
                        name: "alpha".to_string(),
                        version: "0.1.0".to_string(),
                        manifest_path: td.path().join("alpha/Cargo.toml"),
                        regime: None,
                    },
                    PlannedPackage {
                        name: "beta".to_string(),
                        version: "0.2.0".to_string(),
                        manifest_path: td.path().join("beta/Cargo.toml"),
                        regime: None,
                    },
                ],
                dependencies: BTreeMap::new(),
            },
            skipped: vec![],
        };

        let state = ExecutionState {
            state_version: "shipper.state.v1".to_string(),
            plan_id: "plan-watch".to_string(),
            registry: Registry::crates_io(),
            created_at: now,
            updated_at: now,
            attempt_history: Vec::new(),
            packages: BTreeMap::from([
                (
                    "alpha@0.1.0".to_string(),
                    shipper_core::types::PackageProgress {
                        name: "alpha".to_string(),
                        version: "0.1.0".to_string(),
                        attempts: 1,
                        state: PackageState::Published,
                        last_updated_at: now,
                    },
                ),
                (
                    "beta@0.2.0".to_string(),
                    shipper_core::types::PackageProgress {
                        name: "beta".to_string(),
                        version: "0.2.0".to_string(),
                        attempts: 1,
                        state: PackageState::Uploaded,
                        last_updated_at: now,
                    },
                ),
            ]),
        };
        shipper_core::state::execution_state::save_state(&state_dir, &state).expect("save state");

        let next_poll_at = now + std::time::Duration::from_secs(5);
        let mut event_log = shipper_core::state::events::EventLog::new();
        event_log.record(PublishEvent {
            timestamp: now,
            package: "beta@0.2.0".to_string(),
            event_type: EventType::ReadinessPollScheduled {
                attempt: 1,
                delay_ms: 5_000,
                next_poll_at,
            },
        });
        event_log
            .write_to_file(&shipper_core::state::events::events_path(&state_dir))
            .expect("write events");

        let report = build_status_watch_report(&ws, &state_dir).expect("report");
        assert_eq!(report.schema_version, "shipper.status.watch.v1");
        assert_eq!(report.counts.published, 1);
        assert_eq!(report.counts.uploaded, 1);
        assert_eq!(report.current_package.as_deref(), Some("beta@0.2.0"));
        assert_eq!(
            report.next_action.as_ref().map(|action| action.kind),
            Some("readiness_poll")
        );

        let mut rendered = Vec::new();
        write_status_watch_report(&report, "text", &mut rendered).expect("render");
        let rendered = String::from_utf8(rendered).expect("utf8");
        assert!(rendered.contains("Status watch"));
        assert!(rendered.contains("progress: published=1 pending=0 uploaded=1"));
        assert!(rendered.contains("next: readiness_poll beta@0.2.0"));

        let mut rendered_json = Vec::new();
        write_status_watch_report(&report, "json", &mut rendered_json).expect("render JSON");
        let rendered_json = String::from_utf8(rendered_json).expect("utf8");
        let json: serde_json::Value =
            serde_json::from_str(&rendered_json).expect("status watch JSON");
        assert_eq!(
            json.pointer("/schema_version")
                .and_then(serde_json::Value::as_str),
            Some("shipper.status.watch.v1")
        );
    }

    #[test]
    fn status_watch_next_action_ignores_stale_schedules_after_terminal_event() {
        let now = Timestamp::now();
        let scheduled = PublishEvent {
            timestamp: now,
            package: "beta@0.2.0".to_string(),
            event_type: EventType::RetryScheduled {
                attempt: 1,
                max_attempts: 3,
                delay_ms: 5_000,
                next_attempt_at: now + std::time::Duration::from_secs(5),
                reason: shipper_core::types::ErrorClass::Retryable,
                message: "rate limited".to_string(),
            },
        };
        assert!(latest_status_watch_next_action(std::slice::from_ref(&scheduled)).is_some());

        let published = PublishEvent {
            timestamp: now,
            package: "beta@0.2.0".to_string(),
            event_type: EventType::PackagePublished { duration_ms: 10 },
        };
        let events = vec![scheduled, published];
        assert!(latest_status_watch_next_action(&events).is_none());
    }

    #[test]
    fn status_watch_current_package_ignores_stale_active_events_after_terminal_event() {
        let now = Timestamp::now();
        let events = vec![
            PublishEvent {
                timestamp: now,
                package: "beta@0.2.0".to_string(),
                event_type: EventType::PackageStarted {
                    name: "beta".to_string(),
                    version: "0.2.0".to_string(),
                },
            },
            PublishEvent {
                timestamp: now,
                package: "beta@0.2.0".to_string(),
                event_type: EventType::PackagePublished { duration_ms: 10 },
            },
        ];
        let packages = vec![StatusWatchPackageReport {
            name: "beta".to_string(),
            version: "0.2.0".to_string(),
            state: "published".to_string(),
            attempts: 1,
            last_updated_at: Some(format_utc(now)),
        }];
        assert_eq!(current_status_package(&events, None, &packages), None);
    }

    #[test]
    fn status_watch_event_reader_ignores_incomplete_tail_line() {
        let td = tempdir().expect("tempdir");
        let events_path = td.path().join("events.jsonl");
        let event = PublishEvent {
            timestamp: Timestamp::now(),
            package: "beta@0.2.0".to_string(),
            event_type: EventType::PackageStarted {
                name: "beta".to_string(),
                version: "0.2.0".to_string(),
            },
        };
        let mut content = serde_json::to_string(&event).expect("serialize event");
        content.push('\n');
        content.push_str("{\"type\":\"package_started\"");
        fs::write(&events_path, content).expect("write events");

        let events = read_status_watch_events(&events_path).expect("read events");
        assert_eq!(events.len(), 1);
    }

    #[test]
    #[serial]
    fn run_doctor_supports_absolute_state_dir() {
        let td = tempdir().expect("tempdir");
        let ws = plan::PlannedWorkspace {
            workspace_root: td.path().to_path_buf(),
            plan: shipper_core::types::ReleasePlan {
                plan_version: "1".to_string(),
                plan_id: "plan-x".to_string(),
                created_at: shipper_types::Timestamp::now(),
                registry: Registry::crates_io(),
                packages: vec![],
                dependencies: std::collections::BTreeMap::new(),
            },
            skipped: vec![],
        };

        let state_dir = td.path().join("abs-state");
        let opts = RuntimeOptions {
            allow_dirty: true,
            skip_ownership_check: true,
            strict_ownership: false,
            no_verify: false,
            max_attempts: 1,
            base_delay: Duration::from_millis(0),
            max_delay: Duration::from_millis(0),
            retry_strategy: shipper_core::retry::RetryStrategyType::Exponential,
            retry_jitter: 0.5,
            retry_per_error: shipper_core::retry::PerErrorConfig::default(),
            verify_timeout: Duration::from_millis(0),
            verify_poll_interval: Duration::from_millis(0),
            state_dir: state_dir.clone(),
            force_resume: false,
            force: false,
            lock_timeout: Duration::from_hours(1),
            policy: shipper_core::types::PublishPolicy::Safe,
            verify_mode: shipper_core::types::VerifyMode::Workspace,
            readiness: shipper_core::types::ReadinessConfig::default(),
            output_lines: 50,
            parallel: shipper_core::types::ParallelConfig::default(),
            webhook: shipper_core::webhook::WebhookConfig::default(),
            encryption: shipper_core::encryption::EncryptionConfig::default(),
            registries: vec![],
            registry_policies: Default::default(),
            resume_from: None,
            rehearsal_registry: None,
            rehearsal_skip: false,
            rehearsal_smoke_install: None,
        };

        fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

        temp_env::with_vars(
            [
                ("CARGO_REGISTRY_TOKEN", None::<String>),
                ("CARGO_REGISTRIES_CRATES_IO_TOKEN", None::<String>),
                (
                    "CARGO_HOME",
                    Some(
                        td.path()
                            .join("cargo-home")
                            .to_str()
                            .expect("utf8")
                            .to_string(),
                    ),
                ),
            ],
            || {
                let mut reporter = TestReporter::default();
                doctor::run(
                    &ws,
                    &opts,
                    &mut reporter,
                    &doctor::WorkspaceStatus::Planned,
                    None,
                    true,
                )
                .expect("doctor");
            },
        );
    }

    #[test]
    #[serial]
    fn run_doctor_restores_env_when_old_values_are_missing_or_present() {
        let td = tempdir().expect("tempdir");
        let ws = plan::PlannedWorkspace {
            workspace_root: td.path().to_path_buf(),
            plan: shipper_core::types::ReleasePlan {
                plan_version: "1".to_string(),
                plan_id: "plan-y".to_string(),
                created_at: shipper_types::Timestamp::now(),
                registry: Registry::crates_io(),
                packages: vec![],
                dependencies: std::collections::BTreeMap::new(),
            },
            skipped: vec![],
        };

        let opts = RuntimeOptions {
            allow_dirty: true,
            skip_ownership_check: true,
            strict_ownership: false,
            no_verify: false,
            max_attempts: 1,
            base_delay: Duration::from_millis(0),
            max_delay: Duration::from_millis(0),
            retry_strategy: shipper_core::retry::RetryStrategyType::Exponential,
            retry_jitter: 0.5,
            retry_per_error: shipper_core::retry::PerErrorConfig::default(),
            verify_timeout: Duration::from_millis(0),
            verify_poll_interval: Duration::from_millis(0),
            state_dir: td.path().join("abs-state-2"),
            force_resume: false,
            force: false,
            lock_timeout: Duration::from_hours(1),
            policy: shipper_core::types::PublishPolicy::Safe,
            verify_mode: shipper_core::types::VerifyMode::Workspace,
            readiness: shipper_core::types::ReadinessConfig::default(),
            output_lines: 50,
            parallel: shipper_core::types::ParallelConfig::default(),
            webhook: shipper_core::webhook::WebhookConfig::default(),
            encryption: shipper_core::encryption::EncryptionConfig::default(),
            registries: vec![],
            registry_policies: Default::default(),
            resume_from: None,
            rehearsal_registry: None,
            rehearsal_skip: false,
            rehearsal_smoke_install: None,
        };

        fs::create_dir_all(td.path().join("cargo-home")).expect("mkdir");

        temp_env::with_vars(
            [
                ("CARGO_REGISTRY_TOKEN", None::<String>),
                ("CARGO_REGISTRIES_CRATES_IO_TOKEN", None::<String>),
                (
                    "CARGO_HOME",
                    Some(
                        td.path()
                            .join("cargo-home")
                            .to_str()
                            .expect("utf8")
                            .to_string(),
                    ),
                ),
            ],
            || {
                let mut reporter = TestReporter::default();
                doctor::run(
                    &ws,
                    &opts,
                    &mut reporter,
                    &doctor::WorkspaceStatus::Planned,
                    None,
                    true,
                )
                .expect("doctor");
            },
        );
    }

    #[test]
    fn config_init_creates_file() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join("test-config.toml");

        run_config_with_loopback(
            ConfigCommands::Init {
                output: config_path.clone(),
            },
            false,
            false,
        )
        .expect("config init should succeed");

        assert!(config_path.exists(), "config file should be created");

        let content = fs::read_to_string(&config_path).expect("read config file");
        assert!(
            content.contains("[policy]"),
            "config should contain [policy] section"
        );
        assert!(
            content.contains("[readiness]"),
            "config should contain [readiness] section"
        );
    }

    #[test]
    fn config_validate_valid_file() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join("test-config.toml");

        // Create a valid config
        let valid_config = r#"
[policy]
mode = "safe"

[verify]
mode = "workspace"

[readiness]
enabled = true
method = "api"
initial_delay = "1s"
max_delay = "60s"
max_total_wait = "5m"
poll_interval = "2s"
jitter_factor = 0.5

[output]
lines = 50

[retry]
max_attempts = 6
base_delay = "2s"
max_delay = "2m"

[lock]
timeout = "1h"
"#;

        fs::write(&config_path, valid_config).expect("write config file");

        run_config_with_loopback(
            ConfigCommands::Validate {
                path: config_path.clone(),
            },
            false,
            false,
        )
        .expect("config validate should succeed for valid file");
    }

    #[test]
    fn config_validate_invalid_file() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join("test-config.toml");

        // Create an invalid config (output_lines = 0)
        let invalid_config = r#"
[output]
lines = 0
"#;

        fs::write(&config_path, invalid_config).expect("write config file");

        let result = run_config_with_loopback(
            ConfigCommands::Validate {
                path: config_path.clone(),
            },
            false,
            false,
        );

        assert!(
            result.is_err(),
            "config validate should fail for invalid file"
        );
        let err = format!("{:#}", result.unwrap_err());
        // The error is wrapped in context, so check the full message
        assert!(
            err.contains("output.lines must be greater than 0")
                || err.contains("Configuration validation failed"),
            "error should mention output.lines or validation failed"
        );
    }

    #[test]
    fn config_validate_missing_file() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join("nonexistent-config.toml");

        let result = run_config_with_loopback(
            ConfigCommands::Validate {
                path: config_path.clone(),
            },
            false,
            false,
        );

        assert!(
            result.is_err(),
            "config validate should fail for missing file"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("not found") || err.contains("Config file not found"),
            "error should mention file not found"
        );
    }

    #[test]
    fn config_load_from_workspace() {
        let td = tempdir().expect("tempdir");
        let workspace_root = td.path();

        // No config file exists
        let result = ShipperConfig::load_from_workspace(workspace_root);
        assert!(
            result.is_ok(),
            "load should succeed even without config file"
        );
        assert!(
            result.unwrap().is_none(),
            "should return None when no config exists"
        );

        // Create a config file
        let config_path = workspace_root.join(".shipper.toml");
        let valid_config = r#"
[policy]
mode = "fast"
"#;

        fs::write(&config_path, valid_config).expect("write config file");

        let result = ShipperConfig::load_from_workspace(workspace_root);
        assert!(result.is_ok(), "load should succeed");
        let config = result.unwrap();
        assert!(config.is_some(), "should return Some when config exists");
        assert_eq!(
            config.unwrap().policy.mode,
            shipper_core::config::PublishPolicy::Fast
        );
    }

    #[test]
    fn config_merge_with_cli_overrides() {
        let config = ShipperConfig {
            schema_version: "shipper.config.v1".to_string(),
            policy: shipper_core::config::PolicyConfig {
                mode: shipper_core::config::PublishPolicy::Safe,
            },
            verify: shipper_core::config::VerifyConfig {
                mode: shipper_core::config::VerifyMode::Workspace,
            },
            readiness: shipper_core::config::ReadinessConfig::default(),
            output: shipper_core::config::OutputConfig { lines: 100 },
            lock: shipper_core::config::LockConfig {
                timeout: Duration::from_mins(30),
            },
            flags: shipper_core::config::FlagsConfig {
                allow_dirty: false,
                skip_ownership_check: false,
                strict_ownership: false,
            },
            retry: shipper_core::config::RetryConfig {
                policy: shipper_core::retry::RetryPolicy::Custom,
                max_attempts: 10,
                base_delay: Duration::from_secs(5),
                max_delay: Duration::from_mins(5),
                strategy: shipper_core::retry::RetryStrategyType::Exponential,
                jitter: 0.5,
                per_error: shipper_core::retry::PerErrorConfig::default(),
            },
            state_dir: None,
            registry: None,
            registries: shipper_core::config::MultiRegistryConfig::default(),
            parallel: shipper_core::config::ParallelConfig::default(),
            webhook: shipper_core::config::WebhookConfig::default(),
            encryption: shipper_core::config::EncryptionConfigInner::default(),
            storage: shipper_core::config::StorageConfigInner::default(),
            rehearsal: shipper_core::config::RehearsalConfig::default(),
        };

        // CLI overrides some values, leaves others as None
        let cli = CliOverrides {
            allow_dirty: true,
            max_attempts: Some(3),
            output_lines: Some(50),
            policy: Some(shipper_core::config::PublishPolicy::Fast),
            verify_mode: Some(shipper_core::config::VerifyMode::None),
            ..Default::default()
        };

        let merged: RuntimeOptions = config.build_runtime_options(cli);

        // CLI values should win where set
        assert!(merged.allow_dirty, "CLI allow_dirty should win");
        assert_eq!(merged.max_attempts, 3, "CLI max_attempts should win");
        assert_eq!(merged.output_lines, 50, "CLI output_lines should win");
        assert_eq!(
            merged.policy,
            shipper_core::types::PublishPolicy::Fast,
            "CLI policy should win"
        );
        assert_eq!(
            merged.verify_mode,
            shipper_core::types::VerifyMode::None,
            "CLI verify_mode should win"
        );

        // Config values should apply where CLI is None
        assert_eq!(
            merged.base_delay,
            Duration::from_secs(5),
            "config base_delay should apply"
        );
        assert_eq!(
            merged.max_delay,
            Duration::from_mins(5),
            "config max_delay should apply"
        );
        assert_eq!(
            merged.lock_timeout,
            Duration::from_mins(30),
            "config lock_timeout should apply"
        );
    }

    #[test]
    fn run_clean_errors_when_lock_exists_without_force() {
        let td = tempdir().expect("tempdir");
        let state_dir = PathBuf::from(".shipper");
        let abs_state = td.path().join(&state_dir);
        fs::create_dir_all(&abs_state).expect("mkdir");

        let lock_info = shipper_core::lock::LockInfo {
            pid: 12345,
            hostname: "test-host".to_string(),
            acquired_at: Timestamp::now(),
            plan_id: Some("plan-123".to_string()),
        };
        let lock_path = shipper_core::lock::lock_path(&abs_state, Some(td.path()));
        fs::write(
            &lock_path,
            serde_json::to_string(&lock_info).expect("serialize"),
        )
        .expect("write lock");

        let err = run_clean(&state_dir, td.path(), false, false, "text").expect_err("must fail");
        assert!(err.to_string().contains("cannot clean: active lock exists"));
        assert!(lock_path.exists());
    }

    #[test]
    fn run_clean_force_removes_lock_and_state_files() {
        let td = tempdir().expect("tempdir");
        let state_dir = PathBuf::from(".shipper");
        let abs_state = td.path().join(&state_dir);
        fs::create_dir_all(&abs_state).expect("mkdir");

        let state_path = abs_state.join(shipper_core::state::execution_state::STATE_FILE);
        let receipt_path = abs_state.join(shipper_core::state::execution_state::RECEIPT_FILE);
        let reconciliation_path =
            abs_state.join(shipper_core::state::execution_state::RECONCILIATION_FILE);
        let events_path = abs_state.join(shipper_core::state::events::EVENTS_FILE);
        let preflight_only_events_path =
            abs_state.join("preflight-only-20260421T010101000000000Z-pid123.events.jsonl");
        let lock_path = shipper_core::lock::lock_path(&abs_state, Some(td.path()));

        fs::write(&state_path, "{}").expect("write state");
        fs::write(&receipt_path, "{}").expect("write receipt");
        fs::write(&reconciliation_path, "{}").expect("write reconciliation");
        fs::write(&events_path, "{}").expect("write events");
        fs::write(&preflight_only_events_path, "{}").expect("write preflight-only events");

        let lock_info = shipper_core::lock::LockInfo {
            pid: 12345,
            hostname: "test-host".to_string(),
            acquired_at: Timestamp::now(),
            plan_id: Some("plan-123".to_string()),
        };
        fs::write(
            &lock_path,
            serde_json::to_string(&lock_info).expect("serialize"),
        )
        .expect("write lock");

        run_clean(&state_dir, td.path(), false, true, "text").expect("clean with force");

        assert!(!state_path.exists(), "state file should be removed");
        assert!(!receipt_path.exists(), "receipt file should be removed");
        assert!(
            !reconciliation_path.exists(),
            "reconciliation file should be removed"
        );
        assert!(!events_path.exists(), "events file should be removed");
        assert!(
            !preflight_only_events_path.exists(),
            "preflight-only sidecar should be removed"
        );
        assert!(!lock_path.exists(), "lock file should be removed");
    }

    #[test]
    fn write_event_lines_since_streams_only_new_events() {
        let td = tempdir().expect("tempdir");
        let events_path = td.path().join("events.jsonl");
        fs::write(
            &events_path,
            concat!(
                r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"abc123","package_count":1},"package":"all"}"#,
                "\n",
            ),
        )
        .expect("write first event");

        let mut out = Vec::new();
        let offset =
            write_event_lines_since(&events_path, 0, "json", &mut out).expect("read first");
        let first = String::from_utf8(out).expect("utf8");
        assert!(first.contains(r#""type":"plan_created""#));
        assert_eq!(first.lines().count(), 1);

        fs::OpenOptions::new()
            .append(true)
            .open(&events_path)
            .expect("open append")
            .write_all(
                concat!(
                    r#"{"timestamp":"2025-01-01T00:00:01Z","event_type":{"type":"execution_started"},"package":"all"}"#,
                    "\n",
                )
                .as_bytes(),
            )
            .expect("append event");

        let mut out = Vec::new();
        let next_offset =
            write_event_lines_since(&events_path, offset, "json", &mut out).expect("read second");
        let second = String::from_utf8(out).expect("utf8");
        assert!(second.contains(r#""type":"execution_started""#));
        assert!(!second.contains(r#""type":"plan_created""#));
        assert_eq!(second.lines().count(), 1);
        assert!(next_offset > offset);
    }

    #[test]
    #[serial_test::serial]
    fn inspect_events_follow_preserves_append_order_and_original_timestamps() {
        let td = tempdir().expect("tempdir");
        let events_path = td.path().join("events.jsonl");
        let original = [
            PublishEvent {
                timestamp: "2025-01-01T00:00:30Z".parse().expect("timestamp"),
                event_type: EventType::PackageStarted {
                    name: "a".to_string(),
                    version: "1.0.0".to_string(),
                },
                package: "a@1.0.0".to_string(),
            },
            PublishEvent {
                timestamp: "2025-01-01T00:00:10Z".parse().expect("timestamp"),
                event_type: EventType::PackageStarted {
                    name: "b".to_string(),
                    version: "1.0.0".to_string(),
                },
                package: "b@1.0.0".to_string(),
            },
            PublishEvent {
                timestamp: "2025-01-01T00:00:20Z".parse().expect("timestamp"),
                event_type: EventType::PackagePublished { duration_ms: 1 },
                package: "a@1.0.0".to_string(),
            },
        ];
        let mut log = shipper_core::state::events::EventLog::new();
        log.record(original[0].clone());
        log.write_to_file(&events_path).expect("first append");
        let mut json = Vec::new();
        let offset =
            write_event_lines_since(&events_path, 0, "json", &mut json).expect("first poll");

        log.clear();
        // An older observation arrives after the first follow poll. The
        // package a outcome also reflects clock rollback from its start.
        for event in &original[1..] {
            log.record(event.clone());
        }
        log.write_to_file(&events_path).expect("delayed append");
        let next_offset =
            write_event_lines_since(&events_path, offset, "json", &mut json).expect("second poll");
        let mut expected_json = Vec::new();
        for event in &original {
            serde_json::to_writer(&mut expected_json, event).expect("serialize witness");
            expected_json.push(b'\n');
        }
        assert_eq!(json, expected_json);
        assert_eq!(next_offset, expected_json.len() as u64);
        assert_eq!(
            write_event_lines_since(&events_path, next_offset, "json", &mut json)
                .expect("unchanged poll"),
            next_offset
        );
        assert_eq!(
            json, expected_json,
            "follow must not replay the prior prefix"
        );

        let mut text = Vec::new();
        write_event_lines_since(&events_path, 0, "text", &mut text).expect("text poll");
        let text = String::from_utf8(text).expect("text UTF-8");
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        for (line, prefix) in lines.iter().zip([
            "2025-01-01T00:00:30Z a@1.0.0 package_started - ",
            "2025-01-01T00:00:10Z b@1.0.0 package_started - ",
            "2025-01-01T00:00:20Z a@1.0.0 package_published - ",
        ]) {
            assert!(line.starts_with(prefix), "{line}");
        }
    }

    #[test]
    fn inspect_events_follow_defers_incomplete_tail_line() {
        let td = tempdir().expect("tempdir");
        let events_path = td.path().join("events.jsonl");
        let first_event = concat!(
            r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"abc123","package_count":1},"package":"all"}"#,
            "\n",
        );
        let partial_event =
            r#"{"timestamp":"2025-01-01T00:00:01Z","event_type":{"type":"execution_started"}"#;
        fs::write(&events_path, format!("{first_event}{partial_event}")).expect("write events");

        let mut out = Vec::new();
        let offset =
            write_event_lines_since(&events_path, 0, "json", &mut out).expect("read complete");
        let text = String::from_utf8(out).expect("utf8");

        assert_eq!(offset, first_event.len() as u64);
        assert!(text.contains(r#""type":"plan_created""#));
        assert!(!text.contains(r#""type":"execution_started""#));
        assert_eq!(text.lines().count(), 1);

        fs::OpenOptions::new()
            .append(true)
            .open(&events_path)
            .expect("open append")
            .write_all(br#","package":"all"}"#)
            .expect("append event body");
        fs::OpenOptions::new()
            .append(true)
            .open(&events_path)
            .expect("open append")
            .write_all(b"\n")
            .expect("append newline");

        let mut out = Vec::new();
        let next_offset =
            write_event_lines_since(&events_path, offset, "json", &mut out).expect("read tail");
        let text = String::from_utf8(out).expect("utf8");

        assert!(next_offset > offset);
        assert!(text.contains(r#""type":"execution_started""#));
        assert!(!text.contains(r#""type":"plan_created""#));
        assert_eq!(text.lines().count(), 1);
    }

    #[test]
    fn inspect_events_follow_reports_completed_malformed_line() {
        let td = tempdir().expect("tempdir");
        let events_path = td.path().join("events.jsonl");
        fs::write(&events_path, "{\"not\":\"a publish event\"}\n").expect("write events");

        let mut out = Vec::new();
        let err = write_event_lines_since(&events_path, 0, "json", &mut out)
            .expect_err("malformed completed line should fail");

        assert!(
            err.to_string().contains("failed to parse event JSON"),
            "{err:#}"
        );
        assert!(out.is_empty());
    }

    #[test]
    fn write_event_lines_since_missing_file_keeps_offset() {
        let td = tempdir().expect("tempdir");
        let events_path = td.path().join("missing-events.jsonl");
        let mut out = Vec::new();

        let offset =
            write_event_lines_since(&events_path, 42, "text", &mut out).expect("missing file");

        assert_eq!(offset, 42);
        assert!(out.is_empty());
    }

    #[test]
    fn write_event_lines_since_renders_text_follow_events() {
        let td = tempdir().expect("tempdir");
        let events_path = td.path().join("events.jsonl");
        fs::write(
            &events_path,
            concat!(
                r#"{"timestamp":"2025-01-01T00:00:00Z","event_type":{"type":"plan_created","plan_id":"abc123","package_count":1},"package":"all"}"#,
                "\n",
                r#"{"timestamp":"2025-01-01T00:00:01Z","event_type":{"type":"execution_started"},"package":"all"}"#,
                "\n",
            ),
        )
        .expect("write events");

        let mut out = Vec::new();
        let offset = write_event_lines_since(&events_path, 0, "text", &mut out).expect("read");
        let text = String::from_utf8(out).expect("utf8");

        assert!(offset > 0);
        assert!(text.contains("2025-01-01T00:00:00Z all plan_created - plan created"));
        assert!(text.contains("2025-01-01T00:00:01Z all execution_started - execution started"));
        assert!(!text.contains(r#""type":"plan_created""#));
    }

    #[test]
    fn discover_event_logs_includes_preflight_only_sidecars() {
        let td = tempdir().expect("tempdir");
        let state_dir = td.path().join(".shipper");
        fs::create_dir_all(&state_dir).expect("mkdir");

        let sidecar = state_dir.join("preflight-only-20260421T010101000000000Z-pid1.events.jsonl");
        fs::write(&sidecar, "{}").expect("write sidecar");

        let discovered = discover_event_logs(&state_dir, false).expect("discover event logs");
        assert_eq!(discovered, vec![sidecar]);
    }
}

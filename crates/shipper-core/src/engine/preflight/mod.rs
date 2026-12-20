//! Preflight pipeline: dry-run, registry probes, ownership, finishability.
//!
//! The public entry points (`engine::run_preflight*`) are thin wrappers that
//! delegate into [`run`]. Phase-specific logic lives in the sibling submodules
//! (`dry_run`, `package_check`, `duration`).

use std::path::Path;

use anyhow::{Context, Result};
use jiff::Timestamp;

use crate::engine::{
    Reporter, init_registry_client, policy_effects, require_strict_ownership_token,
};
use crate::git;
use crate::lock::LockReservation;
use crate::ops::auth;
use crate::plan::PlannedWorkspace;
use crate::runtime::execution::resolve_state_dir;
use crate::state::{events, execution_state};
use crate::types::{
    AuthType, EventType, Finishability, PreflightCheckStatus, PreflightReport, PublishEvent,
    RuntimeOptions,
};

pub(in crate::engine) mod dry_run;
pub(in crate::engine) mod duration;
pub(in crate::engine) mod package_check;

/// Run-time options that only affect preflight behavior (#100).
///
/// Kept separate from [`RuntimeOptions`] so that CLI-level "just this
/// invocation" toggles (e.g. `--preflight-only`) don't need to thread
/// through every other engine entry point. The default appends to
/// `events.jsonl` only in the absence of retained execution evidence.
#[derive(Debug, Clone, Copy, Default)]
pub struct PreflightRunOptions {
    /// If `true`, the preflight run is session-isolated (#100 /
    /// `shipper preflight --preflight-only`):
    ///
    /// - Does not touch the authoritative `events.jsonl` log; writes
    ///   its events to a sidecar at
    ///   `<state_dir>/preflight-only-<session>.events.jsonl`.
    /// - Does not load or inspect any prior `events.jsonl`; the
    ///   resulting `Finishability` is a fresh read of the current
    ///   workspace + registry, independent of any accumulated publish
    ///   or resume state.
    /// - Never writes `state.json`.
    ///
    /// `false` (the default) reserves the shared writer and routes
    /// the audit to a sidecar when execution evidence is present.
    pub fresh_audit: bool,
}

pub(in crate::engine) fn run(
    ws: &mut PlannedWorkspace,
    opts: &RuntimeOptions,
    reporter: &mut dyn Reporter,
    run_opts: PreflightRunOptions,
) -> Result<PreflightReport> {
    let workspace_root = &ws.workspace_root;
    let effects = policy_effects(opts);
    let state_dir = resolve_state_dir(workspace_root, &opts.state_dir);

    // Both audits need a usable directory. Diagnose a lost link before
    // attempting to create the directory or recommending a standalone audit.
    execution_state::state_directory_exists(&state_dir)?;

    // The default sink is shared with publication. Reserve the writer for
    // the whole assessment without replacing any publisher's lock metadata.
    // A standalone audit never consults or locks the retained run.
    let _reservation = if run_opts.fresh_audit {
        None
    } else {
        Some(
            LockReservation::acquire(&state_dir, Some(workspace_root), opts.lock_timeout, false)
                .context("cannot reserve the event journal for preflight; use --preflight-only for an isolated assessment")?,
        )
    };
    let events_path = resolve_events_path(&state_dir, run_opts)?;

    let mut event_log = events::EventLog::new();

    event_log.record(PublishEvent {
        timestamp: Timestamp::now(),
        event_type: EventType::PreflightStarted,
        package: "all".to_string(),
    });
    flush_events(&event_log, &events_path)?;
    event_log.clear();

    if !opts.allow_dirty {
        reporter.info("checking git cleanliness...");
        git::ensure_git_clean(workspace_root)?;
    }

    // Strict ownership has a local prerequisite. A resolver or registry
    // failure must not mask missing credentials or imply policy was applied.
    let token = match auth::resolve_token(&ws.plan.registry.name).and_then(|token| {
        require_strict_ownership_token(&effects, token.as_deref())?;
        Ok(token)
    }) {
        Ok(token) => token,
        Err(error) => {
            event_log.record(PublishEvent {
                timestamp: Timestamp::now(),
                event_type: EventType::PreflightComplete {
                    finishability: Finishability::Failed,
                },
                package: "all".to_string(),
            });
            flush_events(&event_log, &events_path)?;
            return Err(error);
        }
    };

    reporter.info("initializing registry client...");
    let reg = init_registry_client(ws.plan.registry.clone(), &state_dir, opts)?;
    event_log.record(PublishEvent {
        timestamp: Timestamp::now(),
        event_type: EventType::RegistryPolicyApplied {
            evidence: reg.policy_evidence(),
        },
        package: "all".to_string(),
    });
    flush_events(&event_log, &events_path)?;
    event_log.clear();

    let token_detected = token.as_ref().map(|s| !s.is_empty()).unwrap_or(false);
    let auth_type = auth::detect_auth_type_from_token(token.as_deref());
    warn_if_token_auth_overrides_oidc(&ws.plan.registry.name, &auth_type, reporter);

    let dry_run_outcome = dry_run::execute(ws, opts, &effects, &state_dir, &events_path, reporter);

    event_log.record(PublishEvent {
        timestamp: Timestamp::now(),
        event_type: EventType::PreflightWorkspaceVerify {
            status: dry_run_outcome.workspace_status,
            passed: dry_run_outcome.workspace_status.is_passed(),
            output: dry_run_outcome.workspace_output.clone(),
        },
        package: "all".to_string(),
    });

    let check_outcome = package_check::check_packages(
        ws,
        opts,
        &effects,
        &reg,
        token.as_deref(),
        token_detected,
        &auth_type,
        &dry_run_outcome,
        &mut event_log,
        reporter,
    )?;

    let all_dry_run_passed = !check_outcome.packages.is_empty()
        && check_outcome
            .packages
            .iter()
            .all(|p| p.dry_run_status.is_passed());
    let any_dry_run_failed = dry_run_outcome.workspace_status == PreflightCheckStatus::Failed
        || check_outcome
            .packages
            .iter()
            .any(|p| p.dry_run_status == PreflightCheckStatus::Failed);
    let finishability = if any_dry_run_failed {
        Finishability::Failed
    } else if !all_dry_run_passed || check_outcome.any_ownership_unverified {
        Finishability::NotProven
    } else {
        Finishability::Proven
    };

    event_log.record(PublishEvent {
        timestamp: Timestamp::now(),
        event_type: EventType::PreflightComplete {
            finishability: finishability.clone(),
        },
        package: "all".to_string(),
    });
    flush_events(&event_log, &events_path)?;

    let estimated_publish_duration =
        duration::estimate_preflight_duration(&ws.plan.registry.name, &check_outcome.packages);

    Ok(PreflightReport {
        plan_id: ws.plan.plan_id.clone(),
        token_detected,
        finishability,
        packages: check_outcome.packages,
        timestamp: Timestamp::now(),
        estimated_publish_duration,
        dry_run_output: if opts.verify_mode == crate::types::VerifyMode::Workspace {
            Some(dry_run_outcome.workspace_output)
        } else {
            None
        },
    })
}

fn warn_if_token_auth_overrides_oidc(
    registry_name: &str,
    auth_type: &Option<AuthType>,
    reporter: &mut dyn Reporter,
) {
    let default_registry = matches!(
        registry_name,
        "" | auth::CRATES_IO_REGISTRY | "crates.io" | "crates_io"
    );
    if !default_registry || auth_type != &Some(AuthType::Token) {
        return;
    }

    let oidc_url_present = auth::oidc::has_nonblank_value("ACTIONS_ID_TOKEN_REQUEST_URL");
    let oidc_token_present = auth::oidc::has_nonblank_value("ACTIONS_ID_TOKEN_REQUEST_TOKEN");
    if oidc_url_present || oidc_token_present {
        reporter.warn(
            "Trusted Publishing OIDC environment is present, but Shipper is using Cargo token auth. \
             This is allowed as fallback; prefer the short-lived token minted by rust-lang/crates-io-auth-action@v1 for release runs.",
        );
    }
}

/// The explicit standalone mode never reads prior evidence. Otherwise
/// inspect the destination while holding its reservation. A journal can
/// outlive an interrupted state write, so also check for execution events.
fn resolve_events_path(
    state_dir: &Path,
    run_opts: PreflightRunOptions,
) -> Result<std::path::PathBuf> {
    if !run_opts.fresh_audit {
        execution_state::check_publication_files(state_dir)
            .context("cannot select the publication journal. Preserve the files and use --preflight-only for an isolated assessment")?;
    }
    if !run_opts.fresh_audit
        && !execution_state::state_path(state_dir).try_exists()?
        && !execution_state::receipt_path(state_dir).try_exists()?
        && !execution_state::reconciliation_path(state_dir).try_exists()?
    {
        let path = events::events_path(state_dir);
        let log = events::EventLog::read_from_file(&path).map_err(|_| {
            anyhow::anyhow!(
                "cannot inspect the event journal; preserve it and use --preflight-only"
            )
        })?;
        if !super::publish::admission::has_execution_evidence(&log) {
            return Ok(path);
        }
    }
    let path = session_events_path(state_dir);
    std::fs::create_dir_all(state_dir)?;
    std::fs::File::create_new(&path).context("cannot reserve a new preflight audit")?;
    Ok(path)
}

fn session_events_path(state_dir: &Path) -> std::path::PathBuf {
    let session_id = format!(
        "{}-pid{}",
        Timestamp::now().strftime("%Y%m%dT%H%M%S%9fZ"),
        std::process::id()
    );
    events::preflight_only_events_path(state_dir, &session_id)
}

fn flush_events(log: &events::EventLog, path: &Path) -> Result<()> {
    log.write_to_file(path)
}

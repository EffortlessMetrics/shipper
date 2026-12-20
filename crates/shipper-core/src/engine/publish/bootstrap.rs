use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use jiff::Timestamp;

use crate::engine::{Reporter, init_state, prevalidate_publish_registry_tokens};
use crate::git;
use crate::lock;
use crate::plan::PlannedWorkspace;
use crate::registry::RegistryClient;
use crate::runtime::environment;
use crate::runtime::execution::{pkg_key, resolve_state_dir};
use crate::state::events;
use crate::state::execution_state as state;
use crate::types::{
    AuthEvidence, EnvironmentFingerprint, EventType, ExecutionState, GitContext, PackageProgress,
    PackageState, PublishEvent, Registry, RuntimeOptions,
};

pub(in crate::engine) struct PublishBootstrap {
    pub(in crate::engine) state_dir: PathBuf,
    pub(in crate::engine) _lock: lock::LockFile,
    pub(in crate::engine) git_context: Option<GitContext>,
    pub(in crate::engine) environment: EnvironmentFingerprint,
    pub(in crate::engine) auth_evidence: AuthEvidence,
    pub(in crate::engine) registry: Option<RegistryClient>,
    pub(in crate::engine) events_path: PathBuf,
    pub(in crate::engine) event_log: events::EventLog,
    pub(in crate::engine) state: ExecutionState,
    pub(in crate::engine) run_started: Timestamp,
}

pub(crate) fn validate_resume_target(ws: &PlannedWorkspace, opts: &RuntimeOptions) -> Result<()> {
    if let Some(ref target) = opts.resume_from
        && !ws.plan.packages.iter().any(|p| &p.name == target)
    {
        bail!("resume-from package '{}' not found in publish plan", target);
    }

    Ok(())
}

pub(in crate::engine) fn prepare_publish_run(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    reporter: &mut dyn Reporter,
    require_existing_state: bool,
    build_client: impl FnOnce(Registry, &Path, &RuntimeOptions) -> Result<RegistryClient>,
) -> Result<PublishBootstrap> {
    let workspace_root = &ws.workspace_root;
    let state_dir = resolve_state_dir(workspace_root, &opts.state_dir);
    prevalidate_publish_registry_tokens(ws, opts)?;

    let (reservation, retained, prior_evidence) = super::admission::reserve_and_admit(
        ws,
        opts,
        &state_dir,
        require_existing_state,
        reporter,
    )?;
    let lock = reservation
        .claim(Some(&ws.plan.plan_id))
        .context(crate::engine::PublishAdmissionError)?;

    // Attribute evidence to the same workspace used by the cleanliness gate,
    // even when an embedding caller or --manifest-path selects it from elsewhere.
    let git_context = git::collect_git_context_at(workspace_root);
    let environment = environment::collect_environment_fingerprint();
    let auth_evidence = crate::ops::auth::collect_auth_evidence(&ws.plan.registry.name);

    if !opts.allow_dirty {
        git::ensure_git_clean(workspace_root)?;
    }

    let events_path = events::events_path(&state_dir);
    let mut event_log = events::EventLog::new();
    let mut state = load_or_initialize_state(ws, opts, &state_dir, retained, reporter)?;
    // Admission, ownership and the Git gate still apply to a completed run.
    // Only a matching, fully terminal plan has no registry work. Keep policy
    // validation and its evidence even when there is no HTTP client.
    let (registry, policy) = if state.plan_id == ws.plan.plan_id
        && !ws.plan.packages.is_empty()
        && super::finalize::whole_plan_is_complete(&ws.plan, &state)
    {
        let identity = crate::engine::validated_registry_identity(ws.plan.registry.clone(), opts)?;
        (None, identity.sanitized_evidence())
    } else {
        let client = build_client(ws.plan.registry.clone(), &state_dir, opts)?;
        let policy = client.policy_evidence();
        (Some(client), policy)
    };

    reporter.info(&format!("state dir: {}", state_dir.as_path().display()));

    let run_started = Timestamp::now();
    record_execution_start(
        ws,
        prior_evidence,
        &events_path,
        &mut event_log,
        run_started,
        &auth_evidence,
        &policy,
    )?;
    ensure_plan_package_entries(ws, &state_dir, &mut state)?;

    Ok(PublishBootstrap {
        state_dir,
        _lock: lock,
        git_context,
        environment,
        auth_evidence,
        registry,
        events_path,
        event_log,
        state,
        run_started,
    })
}

fn load_or_initialize_state(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    retained: Option<ExecutionState>,
    reporter: &mut dyn Reporter,
) -> Result<ExecutionState> {
    match retained {
        Some(existing) => {
            if validate_retained_plan(&existing, ws, opts)? {
                reporter.warn("forcing resume with mismatched plan_id (unsafe)");
            }
            Ok(existing)
        }
        None => Ok(init_state(ws, state_dir)?),
    }
}

pub(in crate::engine) fn validate_retained_plan(
    existing: &ExecutionState,
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
) -> Result<bool> {
    validate_same_registry(&existing.registry, &ws.plan.registry, opts)?;
    let mismatched = existing.plan_id != ws.plan.plan_id;
    if mismatched && !opts.force_resume {
        bail!(
            "existing state plan_id {} does not match current plan_id {}; preserve the evidence and restore the original checkout, configuration and package selection. --force-resume risks duplicate uploads",
            existing.plan_id,
            ws.plan.plan_id
        );
    }
    Ok(mismatched)
}

pub(super) fn validate_same_registry(
    previous_registry: &crate::types::Registry,
    current_registry: &crate::types::Registry,
    opts: &RuntimeOptions,
) -> Result<()> {
    // The historical plan hash omits the Cargo name and index. A plan
    // override must never redirect an existing attempt to another registry.
    // CLI and library callers may represent the same default crates.io
    // index implicitly or explicitly. Compare the policy-validated URLs
    // when their spellings differ, without resolving either host.
    let same_index = || -> Result<bool> {
        let previous = crate::engine::validated_registry_identity(previous_registry.clone(), opts)?;
        let current = crate::engine::validated_registry_identity(current_registry.clone(), opts)?;
        Ok(previous.index_base() == current.index_base())
    };
    if previous_registry.name != current_registry.name
        || previous_registry.api_base != current_registry.api_base
        || (previous_registry.index_base != current_registry.index_base
            && !same_index().unwrap_or(false))
    {
        bail!(
            "retained registry does not match the current target. Preserve the evidence and restore the original registry name, API and index before retrying"
        );
    }
    Ok(())
}

pub(in crate::engine) fn record_execution_start(
    ws: &PlannedWorkspace,
    prior_evidence: super::admission::PriorEvidence,
    events_path: &Path,
    event_log: &mut events::EventLog,
    run_started: Timestamp,
    auth_evidence: &AuthEvidence,
    registry_policy_evidence: &crate::types::RegistryPolicyEvidence,
) -> Result<()> {
    let omitted = prior_evidence
        .prepare()
        .context(crate::engine::PublishAdmissionError)?;
    event_log.record(PublishEvent {
        timestamp: run_started,
        event_type: EventType::ExecutionStarted,
        package: "all".to_string(),
    });
    event_log.record(PublishEvent {
        timestamp: run_started,
        event_type: EventType::RegistryPolicyApplied {
            evidence: registry_policy_evidence.clone(),
        },
        package: "all".to_string(),
    });

    event_log.record(PublishEvent {
        timestamp: run_started,
        event_type: EventType::PlanCreated {
            plan_id: ws.plan.plan_id.clone(),
            package_count: ws.plan.packages.len(),
        },
        package: "all".to_string(),
    });
    event_log.record(PublishEvent {
        timestamp: run_started,
        event_type: EventType::AuthEvidenceRecorded {
            evidence: auth_evidence.clone(),
        },
        package: "all".to_string(),
    });
    for (key, progress) in omitted {
        event_log.record(super::resume::terminal_resume_skip_event(&progress, &key));
    }
    event_log.write_to_file(events_path)?;
    event_log.clear();
    Ok(())
}

pub(in crate::engine) fn changes_projection_identity(
    ws: &PlannedWorkspace,
    state: &ExecutionState,
) -> bool {
    state.plan_id != ws.plan.plan_id || state.registry.index_base != ws.plan.registry.index_base
}

pub(in crate::engine) fn ensure_plan_package_entries(
    ws: &PlannedWorkspace,
    state_dir: &Path,
    state: &mut ExecutionState,
) -> Result<()> {
    for p in &ws.plan.packages {
        let key = pkg_key(&p.name, &p.version);
        state
            .packages
            .entry(key)
            .or_insert_with(|| PackageProgress {
                name: p.name.clone(),
                version: p.version.clone(),
                attempts: 0,
                state: PackageState::Pending,
                last_updated_at: Timestamp::now(),
            });
    }
    // The journal now records the admitted plan. Use the same plan ID and
    // registry spelling as the report writer before any worker starts.
    // Historical attempts are cumulative across this transition.
    let changed = changes_projection_identity(ws, state);
    if changed {
        state.plan_id.clone_from(&ws.plan.plan_id);
        state.registry.clone_from(&ws.plan.registry);
    }
    state.updated_at = Timestamp::now();
    state::save_state(state_dir, state)?;
    if changed && state::reconciliation_path(state_dir).try_exists()? {
        crate::state::reconciliation::write_report_from_events(
            state_dir,
            &ws.plan.plan_id,
            &ws.plan.registry,
            &events::events_path(state_dir),
        )?;
    }
    Ok(())
}

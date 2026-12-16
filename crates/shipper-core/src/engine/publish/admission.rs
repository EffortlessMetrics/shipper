//! Read retained publication authority before any new execution effects.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::receipt_history::PriorReceipt;
use crate::cli_bridge::{RunLiveness, RunObservation};
use crate::engine::{
    PublishAdmissionError, PublishCleanupIncompleteError, reject_exhausted_resume_retry_ceiling,
};
use crate::lock::{LockContents, LockReservation};
use crate::plan::PlannedWorkspace;
use crate::state::upload_evidence::UploadWitness;
use crate::state::{consistency, events, execution_state as state, run_observation};
use crate::types::{
    EventType, ExecutionState, PackageProgress, PackageState, PublishEvent, ReconciliationReport,
    ReleasePlan, RuntimeOptions,
};

/// This is an early diagnostic only. Its result makes the state requirement
/// sticky: a caller that saw retained state may not initialize a new run if
/// that state disappears before it obtains ownership.
pub(in crate::engine) fn precheck(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    require_existing: bool,
) -> Result<bool> {
    crate::engine::require_supported_execution_encryption(opts.encryption.enabled)
        .context(PublishAdmissionError)?;
    super::bootstrap::validate_resume_target(ws, opts)?;
    load_retained_state(ws, opts, state_dir, require_existing, None)
        .map(|(state, _)| state.is_some())
        .context(PublishAdmissionError)
}

/// Early refusal only. A batch must not start with a known gap at a later
/// target. If state exists, require it again when this target runs. Each
/// actual execution re-reads the evidence under its own lock.
pub(crate) fn precheck_rehearsal_target(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    reporter: &mut dyn crate::engine::Reporter,
) -> Result<bool> {
    let (state, log) = load_cleanup_checked_evidence(state_dir).context(PublishAdmissionError)?;
    crate::engine::rehearsal::enforce_gate(ws, opts, state_dir, &log, reporter)
        .context(crate::engine::RehearsalGateError)?;
    Ok(state.is_some())
}

struct Retained {
    state: ExecutionState,
    projection: Option<ReportSnapshot>,
}

struct ReportSnapshot {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl ReportSnapshot {
    fn read(path: PathBuf) -> Result<Self> {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("failed to read reconciliation evidence {}", path.display())
                });
            }
        };
        Ok(Self { path, bytes })
    }
}

pub(in crate::engine) struct PriorEvidence {
    receipt: PriorReceipt,
    omitted: Vec<(String, PackageProgress)>,
    projection: Option<ReportSnapshot>,
}

impl PriorEvidence {
    /// Preparation can invoke an embedding caller's reporter. Check the
    /// bytes it could have changed before replacing either artifact.
    pub(super) fn prepare(self) -> Result<Vec<(String, PackageProgress)>> {
        if let Some(report) = self.projection {
            ensure!(
                ReportSnapshot::read(report.path)?.bytes == report.bytes,
                "the reconciliation report changed during preparation"
            );
        }
        self.receipt.retain()?;
        Ok(self.omitted)
    }
}

/// Own the invocation key, then reread and admit current durable evidence.
/// The returned reservation has not replaced any predecessor JSON. A refusal
/// drops only the OS guard, preserving all retained evidence bytes.
pub(in crate::engine) fn reserve_and_admit(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    require_existing: bool,
    reporter: &mut dyn crate::engine::Reporter,
) -> Result<(LockReservation, Option<ExecutionState>, PriorEvidence)> {
    (|| -> Result<_> {
        let reservation = LockReservation::acquire(
            state_dir,
            Some(&ws.workspace_root),
            opts.lock_timeout,
            opts.force,
        )
        .context("failed to reserve publish ownership")?;
        let (retained, log) = load_retained_state(
            ws,
            opts,
            state_dir,
            require_existing,
            Some(reservation.prior_contents()),
        )?;
        let (state, projection) = match retained {
            Some(r) => (Some(r.state), r.projection),
            None => (None, None),
        };
        let omitted = match &state {
            Some(existing) => completed_omissions(&ws.plan, existing)?,
            None => Vec::new(),
        };
        let receipt = PriorReceipt::inspect(state_dir, state.as_ref(), &ws.plan, opts)?;
        // All entry points, including direct parallel calls, use this
        // reservation. Check the same journal snapshot before claiming it.
        crate::engine::rehearsal::enforce_gate(ws, opts, state_dir, &log, reporter)
            .context(crate::engine::RehearsalGateError)?;
        Ok((
            reservation,
            state,
            PriorEvidence {
                receipt,
                omitted,
                projection,
            },
        ))
    })()
    .context(PublishAdmissionError)
}

// A plan override can acknowledge removed terminal versions with a resume
// skip. Neither the writer nor status may overlook unfinished versions.
fn completed_omissions(
    plan: &ReleasePlan,
    state: &ExecutionState,
) -> Result<Vec<(String, PackageProgress)>> {
    let planned = super::resume::selected_package_keys(plan, None, false)?;
    let mut omitted = Vec::new();
    for (key, progress) in &state.packages {
        ensure!(
            *key == crate::runtime::execution::pkg_key(&progress.name, &progress.version),
            "{key}: retained package identity disagrees with its key"
        );
        if !planned.contains(key) {
            ensure!(
                matches!(
                    progress.state,
                    PackageState::Published | PackageState::Skipped { .. }
                ),
                "{key}: restore the original plan to resolve retained work before removing a package"
            );
            omitted.push((key.clone(), progress.clone()));
        }
    }
    Ok(omitted)
}

fn load_retained_state(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    require_existing: bool,
    prior: Option<&LockContents>,
) -> Result<(Option<Retained>, events::EventLog)> {
    let (existing, log) = load_cleanup_checked_evidence(state_dir)?;
    let Some(existing) = existing else {
        if require_existing && prior.is_some() {
            // A projection observed at precheck has since disappeared.
            bail!(
                "no existing state found in {}; retained state is required, so preserve and inspect the evidence before retrying",
                state_dir.display()
            );
        }
        ensure_no_retained_execution(state_dir, &log)?;
        if require_existing {
            return Err(crate::engine::NoResumeEvidence(state_dir.to_owned()).into());
        }
        return Ok((None, log));
    };
    super::bootstrap::validate_retained_plan(&existing, ws, opts)?;
    let observation = match prior {
        Some(prior) => {
            // During precheck another publisher can still be between writes.
            // Judge its retained attempt only once we own the reservation.
            ensure_upload_checkpoint_is_safe(&ws.plan, &existing, &log)?;
            consistency::verify_retained_attempt_counts(
                &events::events_path(state_dir),
                &existing,
                &log,
            )?;
            run_observation::observe_run_with_prior_lock(state_dir, prior)?
        }
        None => run_observation::observe_run(state_dir, Some(&ws.workspace_root))?,
    };
    let snapshot = ReportSnapshot::read(state::reconciliation_path(state_dir))?;
    let reconciliation = snapshot
        .bytes
        .as_deref()
        .map(serde_json::from_slice::<ReconciliationReport>)
        .transpose()
        .with_context(|| {
            format!(
                "failed to parse reconciliation evidence {}",
                snapshot.path.display()
            )
        })?;
    let events_path = events::events_path(state_dir);
    let unresolved = consistency::retryable_absence_keys(&log);
    let candidate =
        consistency::has_not_published_retryable_posture(&existing, reconciliation.as_ref());
    let superseded = candidate && consistency::has_superseding_retry(&log, &existing, &unresolved);
    let changed = prior.is_some() && super::bootstrap::changes_projection_identity(ws, &existing);
    // A changed projection and a newer attempt both depend on the
    // identity and ordered outcomes of the previous reconciliation.
    if superseded
        || (changed
            && (reconciliation.is_some()
                || log
                    .all_events()
                    .iter()
                    .any(|event| matches!(event.event_type, EventType::PublishReconciled { .. }))))
    {
        if let Some(report) = reconciliation.as_ref() {
            super::bootstrap::validate_same_registry(&existing.registry, &report.registry, opts)?;
            consistency::verify_reconciliation_record_identities(report)?;
        }
        if let Some(report) = reconciliation.as_ref()
            && changed
            && opts.force_resume
            && existing.plan_id != ws.plan.plan_id
        {
            super::receipt_history::verify_previous_override(
                state_dir,
                &existing,
                report,
                opts,
                &ws.plan.plan_id,
                &log,
            )?;
        } else {
            consistency::verify_unfinished_consistency(
                &events_path,
                &existing,
                reconciliation.as_ref(),
            )
            .context("cannot verify retained reconciliation before continuing")?;
        }
    }
    let controlled = verify_controlled_stop_if_required(
        state_dir,
        &existing,
        &log,
        reconciliation.as_ref(),
        &observation,
    )?;
    // Finishing a suffix can strand an earlier retryable absence, even
    // when another worker owns the primary error and there is no marker.
    // Include every such key, including keys omitted by a forced plan.
    if controlled || !unresolved.is_empty() {
        let selected = super::resume::selected_package_keys(
            &ws.plan,
            opts.resume_from.as_deref(),
            opts.parallel.enabled,
        )?;
        ensure!(
            unresolved.iter().all(|key| selected.contains(*key))
                && (!controlled
                    || existing.packages.iter().all(|(key, progress)| {
                        !matches!(progress.state, PackageState::Failed { .. })
                            || selected.contains(key)
                    })),
            "the selected scope omits a controlled retry. Restore the original plan and remove --resume-from before resuming"
        );
    }
    if controlled && let Err(budget) = reject_exhausted_resume_retry_ceiling(ws, opts, &existing) {
        // This error can recommend resuming with a higher ceiling before
        // reservation. Apply the same checks as read-only status first.
        verify_resume_checkpoint(&ws.plan, &existing, &log)?;
        return Err(budget);
    }
    Ok((
        Some(Retained {
            state: existing,
            projection: (changed || superseded).then_some(snapshot),
        }),
        log,
    ))
}

fn verify_resume_checkpoint(
    plan: &ReleasePlan,
    state: &ExecutionState,
    log: &events::EventLog,
) -> Result<()> {
    completed_omissions(plan, state)?;
    ensure_upload_checkpoint_is_safe(plan, state, log)
}

/// Necessary retained-evidence checks for read-only resume advice. The caller
/// must separately verify plan identity, complete ordered history, and liveness.
/// This neither reserves ownership nor authorizes publication effects.
pub(crate) fn verify_resume_advice_evidence(
    plan: &ReleasePlan,
    state_dir: &Path,
    state: &ExecutionState,
    log: &events::EventLog,
    reconciliation: Option<&ReconciliationReport>,
    observation: &RunObservation,
) -> Result<()> {
    verify_resume_checkpoint(plan, state, log)?;
    verify_controlled_stop_if_required(state_dir, state, log, reconciliation, observation)?;
    Ok(())
}

/// Keep the marker requirement shared by admission and read-only advice. A
/// resolved historical ambiguity cannot excuse a newer incomplete retry.
fn verify_controlled_stop_if_required(
    state_dir: &Path,
    state: &ExecutionState,
    log: &events::EventLog,
    reconciliation: Option<&ReconciliationReport>,
    observation: &RunObservation,
) -> Result<bool> {
    let events_path = events::events_path(state_dir);
    let unresolved = consistency::retryable_absence_keys(log);
    let candidate = consistency::has_not_published_retryable_posture(state, reconciliation);
    let derived_recoverable =
        candidate && !consistency::has_superseding_retry(log, state, &unresolved);
    let marker_present = matches!(observation, RunObservation::Stopped { .. });
    let event_candidate = consistency::has_current_not_published_retryable_failure(&events_path)?;
    let controlled = derived_recoverable || marker_present || event_candidate;
    if controlled {
        match observation {
            RunObservation::Stopped {
                liveness: None | Some(RunLiveness::NotLive),
                ..
            } => {}
            RunObservation::Stopped {
                liveness: Some(RunLiveness::Live),
                ..
            } => bail!("controlled-stop publisher is still live; publication admission is blocked"),
            RunObservation::Stopped {
                liveness: Some(RunLiveness::Unknown(reason)),
                ..
            } => bail!(
                "controlled-stop lock liveness is inconclusive ({reason:?}); publication admission is blocked"
            ),
            _ => bail!(
                "retryable NotPublished posture lacks the current controlled-stop marker; publication admission is blocked"
            ),
        }
        if state::receipt_path(state_dir).exists() {
            bail!("controlled-stop evidence unexpectedly includes a receipt");
        }
        consistency::verify_controlled_stop_consistency(&events_path, state, reconciliation)
            .context("controlled-stop evidence does not authorize publication")?;
    }
    Ok(controlled)
}

/// A split write can leave a readable snapshot behind its latest Cargo
/// evidence. Accept compatible snapshots and keep positive witnesses through
/// later diagnostic and retry records, without reconstructing the projection.
fn ensure_upload_checkpoint_is_safe(
    plan: &ReleasePlan,
    state: &ExecutionState,
    log: &events::EventLog,
) -> Result<()> {
    let witnesses = UploadWitness::by_package(log, state);
    // A conflicting call can also belong to a retained terminal package
    // no longer selected by the current plan.
    for (key, witness) in &witnesses {
        ensure!(
            !matches!(witness, UploadWitness::ConflictingAttempt),
            "{key}: retained events show an unresolved Cargo upload inconsistent with completion or acceptance"
        );
    }

    for package in &plan.packages {
        let key = crate::runtime::execution::pkg_key(&package.name, &package.version);
        let witness = witnesses.get(key.as_str()).copied().unwrap_or_default();
        ensure!(
            witness.permits(state.packages.get(&key), &state.attempt_history),
            "{key}: {}",
            match witness {
                UploadWitness::NotLaunched(_) =>
                    "retained events prove Cargo did not launch, but state.json lacks the matching attempt; preserve both files and reconcile the state projection before retrying",
                _ =>
                    "retained events show an unresolved Cargo upload or durable upload outcome that state.json cannot safely resume; preserve both files and reconcile the prior upload before retrying",
            }
        );
    }
    Ok(())
}

/// Isolate diagnostics even without a run boundary. In particular, a
/// rehearsal can leave a process-cleanup hold as journal-only evidence.
pub(in crate::engine) fn has_execution_evidence(log: &events::EventLog) -> bool {
    log.all_events().iter().any(|event| {
        !matches!(
            event.event_type,
            EventType::PlanCreated { .. }
                | EventType::AuthEvidenceRecorded { .. }
                | EventType::RegistryPolicyApplied { .. }
                | EventType::PackageYanked { .. }
                | EventType::PreflightStarted
                | EventType::PreflightWorkspaceVerify { .. }
                | EventType::PreflightNewCrateDetected { .. }
                | EventType::PreflightOwnershipCheck { .. }
                | EventType::PreflightComplete { .. }
                | EventType::RehearsalStarted { .. }
                | EventType::RehearsalPackagePublished { .. }
                | EventType::RehearsalPackageFailed { .. }
                | EventType::RehearsalComplete { .. }
                | EventType::RehearsalSmokeCheckStarted { .. }
                | EventType::RehearsalSmokeCheckSucceeded { .. }
                | EventType::RehearsalSmokeCheckFailed { .. }
        )
    })
}

fn ensure_no_retained_execution(state_dir: &Path, log: &events::EventLog) -> Result<()> {
    ensure!(
        !has_execution_evidence(log)
            && !state::receipt_path(state_dir).try_exists()?
            && !state::reconciliation_path(state_dir).try_exists()?,
        "publish state is missing while retained execution evidence exists in {}; preserve that evidence and restore the required state before retrying",
        state_dir.display()
    );
    Ok(())
}

/// A direct parallel caller may supply an initial projection, but memory alone
/// cannot authorize resuming prior work when its durable state is missing.
pub(in crate::engine) fn validate_fresh_parallel_state(
    ws: &PlannedWorkspace,
    supplied: &ExecutionState,
) -> Result<()> {
    ensure!(
        supplied.plan_id == ws.plan.plan_id
            && supplied.registry.name == ws.plan.registry.name
            && supplied.registry.api_base == ws.plan.registry.api_base
            && supplied.registry.index_base == ws.plan.registry.index_base
            && supplied.attempt_history.is_empty()
            && supplied.packages.len() == ws.plan.packages.len()
            && ws.plan.packages.iter().all(|package| {
                supplied
                    .packages
                    .get(&crate::runtime::execution::pkg_key(
                        &package.name,
                        &package.version,
                    ))
                    .is_some_and(|progress| {
                        progress.name == package.name
                            && progress.version == package.version
                            && progress.attempts == 0
                            && matches!(progress.state, PackageState::Pending)
                    })
            }),
        "direct parallel publication without durable state requires an unattempted initial projection for the current plan and registry"
    );
    Ok(())
}

/// Process cleanup is a run-wide local safety condition, not registry truth.
/// Keep this inside the retained-admission owner so all public entry points
/// inspect the same state and authoritative event evidence before mutation.
pub(in crate::engine) fn validate_cleanup_safety(state_dir: &Path) -> Result<()> {
    load_cleanup_checked_evidence(state_dir).map(|_| ())
}

/// Rehearsal uses the same ownership key, but has no normal publish projection
/// to admit. Recheck the local cleanup condition after reservation and before
/// replacing predecessor metadata or emitting any rehearsal event.
pub(in crate::engine) fn reserve_rehearsal(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
) -> Result<LockReservation> {
    (|| -> Result<_> {
        let reservation = LockReservation::acquire(
            state_dir,
            Some(&ws.workspace_root),
            opts.lock_timeout,
            opts.force,
        )
        .context("failed to reserve rehearsal ownership")?;
        let (retained, log) = load_cleanup_checked_evidence(state_dir)?;
        // A rehearsal would claim and then remove the predecessor's lock
        // record and extend the authoritative journal. Preserve an open
        // execution even when the local OS guard is available.
        ensure!(
            !run_observation::has_open_execution(&log),
            "cannot rehearse over a stopped or unfinished publication; inspect the retained run or use a separate state directory"
        );
        if !run_observation::has_execution_history(&log) {
            ensure!(
                retained.is_none()
                    && !has_execution_evidence(&log)
                    && !state::reconciliation_path(state_dir).try_exists()?
                    && !state::receipt_path(state_dir).try_exists()?,
                "cannot rehearse over publication records without execution history; preserve the records and use a separate state directory"
            );
        }
        Ok(reservation)
    })()
    .context(PublishAdmissionError)
}

pub(in crate::engine) fn ensure_no_cleanup_hold(state: &ExecutionState) -> Result<()> {
    if let Some((package, _)) = state
        .packages
        .iter()
        .find(|(_, progress)| matches!(progress.state, PackageState::CleanupIncomplete { .. }))
    {
        return Err(PublishCleanupIncompleteError {
            message: format!("{package}: retained process cleanup is incomplete; publication is blocked; preserve the evidence and inspect the owned processes before any new publication"),
        }.into());
    }
    Ok(())
}

fn load_cleanup_checked_evidence(
    state_dir: &Path,
) -> Result<(Option<ExecutionState>, events::EventLog)> {
    state::state_directory_exists(state_dir)?;
    // The underlying event reader includes malformed line content in its
    // context. Do not echo arbitrary retained payloads through this admission
    // boundary, including when the projection is missing or unreadable.
    let retained = state::retained_file(&state::state_path(state_dir))
        .context("cannot inspect retained publication state")
        .and_then(|present| {
        if !present {
            return Ok(None);
        }
        state::load_state(state_dir).map_err(|error| {
            // Keep the actionable error category without forwarding serde's
            // arbitrary retained values (for example an unknown enum variant).
            if error.is::<serde_json::Error>() {
                anyhow::anyhow!(
                    "failed to parse state JSON; cannot inspect retained publication state; preserve the evidence before retrying"
                )
            } else {
                anyhow::anyhow!(
                    "cannot inspect retained publication state; preserve the evidence before retrying"
                )
            }
        })
    });
    if let Ok(Some(state)) = &retained {
        ensure_no_cleanup_hold(state)?;
    }
    let events_path = events::events_path(state_dir);
    // Only a missing directory entry means there is no history. In
    // particular a dangling link must never turn a retained receipt into
    // standalone evidence or redirect the next append.
    let log = if state::retained_file(&events_path)? {
        events::EventLog::read_existing_from_file(&events_path)
    } else {
        Ok(events::EventLog::new())
    };
    let held_package = match &log {
        Ok(log) => log
            .all_events()
            .iter()
            .find(|event| matches!(event.event_type, EventType::PackageCleanupIncomplete { .. }))
            .map(|event| event.package.clone()),
        Err(_) => recognizable_cleanup_hold(&events_path),
    };
    if let Some(package) = held_package {
        return Err(PublishCleanupIncompleteError {
            message: format!("{package}: retained process-cleanup event blocks publication, including with missing or stale state; preserve the evidence and inspect the owned processes before any new publication"),
        }.into());
    }
    let log = log.map_err(|_| {
        anyhow::anyhow!(
            "cannot inspect retained publication events; preserve the evidence before retrying"
        )
    })?;
    // A readable hold event takes precedence over a malformed projection;
    // otherwise any unreadable artifact still refuses admission.
    let retained = retained?;
    state::retained_file(&state::receipt_path(state_dir))?;
    state::retained_file(&state::reconciliation_path(state_dir))?;
    Ok((retained, log))
}

/// A positive, fully typed hold record still refuses cleanup when a different
/// line is corrupt. This scan never authorizes publication or repairs history:
/// without a recognized hold the original whole-log read error still wins.
fn recognizable_cleanup_hold(events_path: &Path) -> Option<String> {
    let mut reader = BufReader::new(std::fs::File::open(events_path).ok()?);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        if let Ok(event) = serde_json::from_slice::<PublishEvent>(&line)
            && matches!(event.event_type, EventType::PackageCleanupIncomplete { .. })
        {
            return Some(event.package);
        }
    }
}

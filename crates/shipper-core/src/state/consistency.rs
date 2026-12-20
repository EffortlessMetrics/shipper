//! End-of-run consistency check between `events.jsonl` and `state.json`.
//!
//! **Layer:** state (layer 3).
//!
//! Per [docs/INVARIANTS.md](https://github.com/EffortlessMetrics/shipper/blob/main/docs/INVARIANTS.md),
//! `events.jsonl` is the authoritative truth and `state.json` is a projection.
//! They must agree on which packages were published. This module surfaces
//! any drift loudly at the end of a run so an operator (or auditor) doesn't
//! silently trust a stale or corrupted projection.
//!
//! See [issue #93](https://github.com/EffortlessMetrics/shipper/issues/93).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;

use shipper_types::{
    ErrorClass, EventType, ExecutionResult, ExecutionState, PackageState, Receipt,
    ReconciliationOutcome, ReconciliationReport, ReleasePlan, StateEventDrift,
};

mod receipt_counts;
pub(crate) use receipt_counts::verify_retained_receipt_counts;

use super::events::EventLog;
use super::rebuild::{StateRebuildOptions, rebuild_state_from_log};
use super::upload_evidence::{
    UploadWitness,
    legacy::{Continuation, continuations},
    marks_modern_writer,
};

/// Verify that `events.jsonl` and the in-memory `ExecutionState` agree on which
/// packages are Published.
///
/// Reads the event log from disk and compares the set of packages with a
/// `PackagePublished` event against the set of packages whose current state
/// is `PackageState::Published`. Returns a [`StateEventDrift`] describing any
/// mismatch; use [`StateEventDrift::is_consistent`] to branch.
///
/// Only an I/O failure reading the event log surfaces as `Err`; a disagreement
/// is a legitimate result of the check and returned as `Ok(drift)`.
pub fn verify_events_state_consistency(
    events_path: &Path,
    state: &ExecutionState,
) -> Result<StateEventDrift> {
    let log = EventLog::read_from_file(events_path).with_context(|| {
        format!(
            "failed to read event log for consistency check: {}",
            events_path.display()
        )
    })?;

    // Package labels that have a `PackagePublished` event in events.jsonl, or a
    // trusted resume skip event documenting a previously published package.
    // Labels are the `package` field of the event (format: `name@version`).
    let events_published: BTreeSet<String> = log
        .all_events()
        .iter()
        .filter(|e| match &e.event_type {
            EventType::PackagePublished { .. } => true,
            EventType::PackageSkipped { reason } => reason == "resume: state already published",
            _ => false,
        })
        .map(|e| e.package.clone())
        .collect();

    // Package labels that are currently marked `Published` in state.json.
    // The `packages` map is keyed by `name@version`.
    let state_published: BTreeSet<String> = state
        .packages
        .iter()
        .filter(|(_, pr)| matches!(pr.state, PackageState::Published))
        .map(|(k, _)| k.clone())
        .collect();

    let in_events_only: Vec<String> = events_published
        .difference(&state_published)
        .cloned()
        .collect();
    let in_state_only: Vec<String> = state_published
        .difference(&events_published)
        .cloned()
        .collect();

    Ok(StateEventDrift {
        in_events_only,
        in_state_only,
    })
}

/// Verify a nonterminal state and optional reconciliation report against the
/// full authoritative event projection without requiring a completed receipt.
pub(crate) fn verify_unfinished_consistency(
    events_path: &Path,
    state: &ExecutionState,
    reconciliation_report: Option<&ReconciliationReport>,
) -> Result<()> {
    let event_log = EventLog::read_from_file(events_path).with_context(|| {
        format!(
            "failed to read event log for unfinished consistency check: {}",
            events_path.display()
        )
    })?;
    let rebuilt_state = rebuild_state_from_log(
        events_path,
        &event_log,
        StateRebuildOptions::new(state.registry.clone()).with_fallback_plan_id(&state.plan_id),
    )?;
    let mut findings = Vec::new();
    if rebuilt_state.plan_id != state.plan_id {
        findings.push(format!(
            "events plan_id {} does not match state plan_id {}",
            rebuilt_state.plan_id, state.plan_id
        ));
    }
    verify_state_matches_events(
        state,
        &rebuilt_state,
        &trusted_resume_terminal_skips(state, &rebuilt_state),
        &event_log,
        &mut findings,
    );
    verify_reconciliation_evidence(
        &event_log,
        &state.plan_id,
        reconciliation_report,
        &mut findings,
    );
    if findings.is_empty() {
        Ok(())
    } else {
        bail!(
            "unfinished release evidence drift detected\n{}",
            findings
                .into_iter()
                .map(|finding| format!("  - {finding}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }
}

/// Verify the exact evidence tuple that authorizes a controlled retry after a
/// conclusive NotPublished reconciliation. A reconciliation label alone is
/// deliberately insufficient.
pub(crate) fn verify_controlled_stop_consistency(
    events_path: &Path,
    state: &ExecutionState,
    reconciliation_report: Option<&ReconciliationReport>,
) -> Result<()> {
    if let Some(report) = reconciliation_report {
        verify_reconciliation_record_identities(report)?;
    }
    verify_unfinished_consistency(events_path, state, reconciliation_report)?;
    let event_log = EventLog::read_from_file(events_path)?;
    let Some(last) = event_log.all_events().last() else {
        bail!("controlled stop requires an authoritative terminal marker");
    };
    let EventType::ExecutionStopped {
        reason: shipper_types::ControlledStopReason::NotPublishedRetryBudgetExhausted,
    } = &last.event_type
    else {
        bail!("authoritative event tail is not a controlled NotPublished stop");
    };
    verify_controlled_stop_packages(state, reconciliation_report, &last.package)
}

/// An admitted run may stop at a precheck before spending any additional
/// attempts. Identify a real exhausted attempt that still owns the stop,
/// including a peer that exhausted its budget in this parallel wave.
/// A failed probe alone cannot establish NotPublished or justify a marker.
pub(crate) fn unresolved_exhausted_stop(
    events_path: &Path,
    state: &ExecutionState,
    report: Option<&ReconciliationReport>,
) -> Result<Option<String>> {
    // Select the candidate independently of its report. A pending worker
    // in ordinary backoff can mask the run-wide event predicate, but cannot
    // excuse lost evidence for a different, exhausted package.
    let log = EventLog::read_from_file(events_path)?;
    let postures = recovery_postures(&log);
    let Some((package, _)) = state.packages.iter().find(|(package, progress)| {
        matches!(
            postures.get(package.as_str()),
            Some(Posture::RetryableAbsent)
        ) && matches!(
            progress.state,
            PackageState::Failed {
                class: ErrorClass::Retryable,
                ..
            }
        ) && state.attempt_history.iter().any(|detail| {
            detail.package == progress.name
                && detail.version == progress.version
                && detail.attempt == progress.attempts
                && detail.max_attempts > 0
                && detail.attempt == detail.max_attempts
                && detail.next_attempt_at.is_none()
        })
    }) else {
        return Ok(None);
    };
    let report = report.context("an exhausted stop requires retained reconciliation")?;
    verify_reconciliation_record_identities(report)?;
    verify_unfinished_consistency(events_path, state, Some(report))?;
    verify_controlled_stop_packages(state, Some(report), package)?;
    Ok(Some(package.clone()))
}

fn verify_controlled_stop_packages(
    state: &ExecutionState,
    reconciliation_report: Option<&ReconciliationReport>,
    package: &str,
) -> Result<()> {
    let Some(progress) = state.packages.get(package) else {
        bail!("controlled-stop package is absent from state");
    };
    if !matches!(
        progress.state,
        PackageState::Failed {
            class: ErrorClass::Retryable,
            ..
        }
    ) {
        bail!("controlled-stop package is not retryable in state");
    }
    let Some(report) = reconciliation_report else {
        bail!("controlled NotPublished stop requires reconciliation evidence");
    };
    if report.plan_id != state.plan_id
        || report.registry.name != state.registry.name
        || report.registry.api_base != state.registry.api_base
        || report.registry.index_base != state.registry.index_base
    {
        bail!("controlled-stop reconciliation identity disagrees with state");
    }
    if has_latest_still_unknown(report) {
        bail!("controlled stop retains a latest StillUnknown reconciliation outcome");
    }
    let latest_retry_allowed = |package: &str| latest_retry_allowed(report, package);
    if !latest_retry_allowed(package) {
        bail!("controlled-stop package lacks latest NotPublished retry evidence");
    }
    for (package, package_progress) in &state.packages {
        match &package_progress.state {
            PackageState::Published | PackageState::Skipped { .. } | PackageState::Pending => {}
            PackageState::Failed {
                class: ErrorClass::Retryable,
                ..
            } if latest_retry_allowed(package) => {}
            PackageState::Failed {
                class: ErrorClass::Retryable,
                ..
            } => bail!("retryable package {package} lacks latest NotPublished retry evidence"),
            _ => bail!(
                "controlled stop contains a package posture that is not safely resumable: {package}"
            ),
        }
    }
    Ok(())
}

fn latest_retry_allowed(report: &ReconciliationReport, package: &str) -> bool {
    report
        .records
        .iter()
        .rev()
        .find(|record| record.package == package)
        .is_some_and(|record| {
            matches!(record.outcome, ReconciliationOutcome::NotPublished { .. })
                && matches!(
                    record.operator_action,
                    shipper_types::ReconciliationOperatorAction::RetryAllowed
                )
        })
}

pub(crate) fn verify_reconciliation_record_identities(report: &ReconciliationReport) -> Result<()> {
    for record in &report.records {
        let expected_package = format!("{}@{}", record.name, record.version);
        if record.package != expected_package {
            bail!(
                "reconciliation package identity disagrees: package {} does not match {}",
                record.package,
                expected_package
            );
        }
    }
    Ok(())
}

pub(crate) fn has_latest_still_unknown(report: &ReconciliationReport) -> bool {
    let mut seen = BTreeSet::new();
    report.records.iter().rev().any(|record| {
        seen.insert(&record.package)
            && matches!(record.outcome, ReconciliationOutcome::StillUnknown { .. })
    })
}

pub(crate) fn has_not_published_retryable_posture(
    state: &ExecutionState,
    reconciliation_report: Option<&ReconciliationReport>,
) -> bool {
    let Some(report) = reconciliation_report else {
        return false;
    };
    if verify_reconciliation_record_identities(report).is_err() {
        return false;
    }
    let mut saw_retryable = false;
    for (package, progress) in &state.packages {
        match &progress.state {
            PackageState::Published | PackageState::Skipped { .. } | PackageState::Pending => {}
            PackageState::Failed {
                class: ErrorClass::Retryable,
                ..
            } if latest_retry_allowed(report, package) => saw_retryable = true,
            _ => return false,
        }
    }
    saw_retryable
}

#[derive(Clone, Copy)]
enum Posture {
    ReconciledAbsent,
    RetryableAbsent,
    OtherRecovery,
}

// Track each package separately. A peer with an ordinary retry in backoff
// can be Pending in the verified projection while its last failure still
// counts as OtherRecovery for event-only admission.
fn recovery_postures(log: &EventLog) -> BTreeMap<&str, Posture> {
    let mut packages = BTreeMap::new();
    for event in log.all_events() {
        let key = event.package.as_str();
        match &event.event_type {
            EventType::ExecutionFinished { .. } => packages.clear(),
            EventType::PublishReconciled {
                outcome: ReconciliationOutcome::NotPublished { .. },
            } => {
                packages.insert(key, Posture::ReconciledAbsent);
            }
            EventType::PackageFailed {
                class: ErrorClass::Retryable,
                ..
            } => {
                let posture = match packages.get(key) {
                    Some(Posture::ReconciledAbsent | Posture::RetryableAbsent) => {
                        Posture::RetryableAbsent
                    }
                    _ => Posture::OtherRecovery,
                };
                packages.insert(key, posture);
            }
            EventType::PackageAttempted { .. }
            | EventType::PackageUploaded
            | EventType::PackageFailed { .. }
            | EventType::PublishReconciling { .. }
            | EventType::PublishReconciled {
                outcome: ReconciliationOutcome::StillUnknown { .. },
            } => {
                packages.insert(key, Posture::OtherRecovery);
            }
            EventType::PackagePublished { .. }
            | EventType::PackageSkipped { .. }
            | EventType::PublishReconciled {
                outcome: ReconciliationOutcome::Published { .. },
            } => {
                packages.remove(key);
            }
            _ => {}
        }
    }
    packages
}

/// A mixed wave can have a retryable absence alongside an unresolved
/// upload or an ordinary error. Neither worker can retire its peer.
pub(crate) fn retryable_absence_keys(log: &EventLog) -> BTreeSet<&str> {
    recovery_postures(log)
        .into_iter()
        .filter_map(|(key, posture)| matches!(posture, Posture::RetryableAbsent).then_some(key))
        .collect()
}

/// A report has no attempt numbers. A later ordinary failure can
/// supersede one package's absence while a different package still owns
/// its confirmed absence. Never waive the marker for that peer alone.
pub(crate) fn has_superseding_retry(
    log: &EventLog,
    state: &ExecutionState,
    unresolved: &BTreeSet<&str>,
) -> bool {
    let mut ordinary = false;
    for (key, progress) in &state.packages {
        if matches!(
            progress.state,
            PackageState::Failed {
                class: ErrorClass::Retryable,
                ..
            }
        ) && !unresolved.contains(key.as_str())
        {
            if !newer_retry_failed(log, key, progress.attempts) {
                return false;
            }
            ordinary = true;
        }
    }
    ordinary
}

/// Require confirmed absence, a later numbered attempt and its retryable
/// failure. A state-only ambiguity can be reconciled before this journal's
/// first number. In that case require the same package's probe and result.
/// Use the same no-launch witness as replay and upload admission.
fn newer_retry_failed(log: &EventLog, key: &str, attempts: u32) -> bool {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Position {
        BeforeFirstAttempt,
        Attempt(u32),
    }
    let mut attempted = Some(Position::BeforeFirstAttempt);
    let mut previous_probe = false;
    let mut absent_at = None;
    let mut retried = false;
    let mut witness = UploadWitness::default();
    for event in log.all_events().iter().filter(|event| event.package == key) {
        let previous = witness;
        witness = witness.observe(&event.event_type);
        let current = Position::Attempt(attempts);
        let newer = attempted == Some(current) && absent_at.is_some_and(|p| p < current);
        match &event.event_type {
            EventType::PackageAttempted { attempt, .. } => {
                attempted = Some(Position::Attempt(*attempt));
                retried = false;
            }
            EventType::PublishReconciled {
                outcome: ReconciliationOutcome::NotPublished { .. },
            } => {
                absent_at =
                    attempted.filter(|p| *p != Position::BeforeFirstAttempt || previous_probe);
                retried = false;
            }
            EventType::PackageFailed {
                class: ErrorClass::Retryable,
                ..
            } => retried = newer,
            // A permanent failure ends its attempt. It does not erase the
            // earlier reconciliation, which the report still carries. Only
            // a subsequent numbered attempt can establish a newer retry.
            EventType::PackageFailed {
                class: ErrorClass::Permanent,
                ..
            } => {
                attempted = None;
                retried = false;
            }
            EventType::PackageNotLaunched { attempt, .. } => {
                retried = newer
                    && *attempt == attempts
                    && matches!(
                        (previous, witness),
                        (UploadWitness::Attempted { .. }, UploadWitness::NotLaunched(number)) if number == attempts
                    );
            }
            EventType::PublishReconciling { .. }
            | EventType::PublishReconciled { .. }
            | EventType::PackageUploaded
            | EventType::PackageFailed { .. }
            | EventType::PackageSkipped { .. }
            | EventType::PackagePublished { .. } => {
                absent_at = None;
                retried = false;
            }
            _ => {}
        }
        previous_probe = matches!(event.event_type, EventType::PublishReconciling { .. });
    }
    retried
}

/// Recognize a possible controlled stop independently of derived state/report
/// identities. This only selects the full consistency validator; it never
/// authorizes a retry or manufactures reconciliation evidence.
///
/// The pair must belong to the same package's latest unresolved attempt.
/// Informational run/package starts preserve it; actual attempts and outcomes
/// supersede it, and a finished execution retires history. Other unresolved
/// failure or upload postures retain their existing recovery owner, matching
/// parallel aggregation where ordinary blockers and StillUnknown outrank this
/// stop.
pub(crate) fn has_current_not_published_retryable_failure(events_path: &Path) -> Result<bool> {
    let log = EventLog::read_from_file(events_path)?;
    let packages = recovery_postures(&log);
    Ok(packages
        .values()
        .any(|posture| matches!(posture, Posture::RetryableAbsent))
        && !packages
            .values()
            .any(|posture| matches!(posture, Posture::OtherRecovery)))
}

#[cfg(test)]
mod controlled_candidate_tests;

/// Render a human-readable summary of a drift report. Used by the Reporter
/// to surface the finding loudly at end of run.
pub fn format_drift_summary(drift: &StateEventDrift) -> String {
    drift_summary::format(drift)
}

mod drift_summary {
    use shipper_types::StateEventDrift;

    const CONSISTENT_MESSAGE: &str = "events.jsonl and state.json are consistent";
    const DRIFT_HEADER: &str = "state/event drift detected (events.jsonl is authoritative):";

    pub(super) fn format(drift: &StateEventDrift) -> String {
        if drift.is_consistent() {
            return CONSISTENT_MESSAGE.to_string();
        }

        let mut lines = vec![DRIFT_HEADER.to_string()];
        push_events_only_line(&mut lines, drift);
        push_state_only_line(&mut lines, drift);
        lines.join("\n")
    }

    fn push_events_only_line(lines: &mut Vec<String>, drift: &StateEventDrift) {
        if drift.in_events_only.is_empty() {
            return;
        }

        lines.push(format_package_line(
            "published in events.jsonl but NOT in state.json",
            &drift.in_events_only,
        ));
    }

    fn push_state_only_line(lines: &mut Vec<String>, drift: &StateEventDrift) {
        if drift.in_state_only.is_empty() {
            return;
        }

        lines.push(format_package_line(
            "marked published in state.json but NO event",
            &drift.in_state_only,
        ));
    }

    fn format_package_line(prefix: &str, packages: &[String]) -> String {
        format!("  {prefix} ({}): {}", packages.len(), packages.join(", "))
    }
}

/// Check completion against the entire current plan, including packages omitted
/// from a scoped invocation's receipt. Missing state is missing evidence, and
/// nonterminal state can never support a whole-plan success claim.
pub fn verify_plan_completion(
    plan: &ReleasePlan,
    state: &ExecutionState,
    receipt: &Receipt,
) -> Result<()> {
    if !plan.packages.is_empty() && receipt.packages.is_empty() {
        bail!("nonempty release plan has an empty execution receipt");
    }
    let planned: BTreeSet<String> = plan
        .packages
        .iter()
        .map(|package| format!("{}@{}", package.name, package.version))
        .collect();
    for key in &planned {
        let progress = state
            .packages
            .get(key)
            .with_context(|| format!("{key}: planned package has no durable state"))?;
        if format!("{}@{}", progress.name, progress.version) != *key {
            bail!("{key}: durable package identity does not match its planned key");
        }
        if receipt.execution_result == ExecutionResult::Success
            && !matches!(
                progress.state,
                PackageState::Published | PackageState::Skipped { .. }
            )
        {
            bail!(
                "{key}: whole-plan success conflicts with {} durable state",
                state_name(&progress.state)
            );
        }
    }
    let mut receipted = BTreeSet::new();
    for package in &receipt.packages {
        let key = format!("{}@{}", package.name, package.version);
        if !planned.contains(&key) || !receipted.insert(key.clone()) {
            bail!("{key}: receipt package is duplicated or outside the current plan");
        }
    }
    Ok(())
}

/// Verify the end-of-run evidence packet before `receipt.json` becomes the
/// durable summary.
///
/// This check is stricter than [`verify_events_state_consistency`]: it compares
/// the current state projection, the receipt that is about to be written, the
/// event-derived state projection, and reconciliation evidence when
/// reconciliation events exist. Drift is returned as an error so finalization
/// cannot produce a misleading receipt.
pub fn verify_finalization_consistency(
    events_path: &Path,
    state: &ExecutionState,
    receipt: &Receipt,
    reconciliation_report: Option<&ReconciliationReport>,
) -> Result<()> {
    let event_log = EventLog::read_from_file(events_path).with_context(|| {
        format!(
            "failed to read event log for finalization consistency check: {}",
            events_path.display()
        )
    })?;
    let rebuilt_state = rebuild_state_from_log(
        events_path,
        &event_log,
        StateRebuildOptions::new(receipt.registry.clone()).with_fallback_plan_id(&receipt.plan_id),
    )
    .with_context(|| {
        format!(
            "failed to rebuild state projection from events for finalization check: {}",
            events_path.display()
        )
    })?;

    let mut findings = Vec::new();
    let trusted_resume_terminal_skips = trusted_resume_terminal_skips(state, &rebuilt_state);
    verify_plan_ids(receipt, &rebuilt_state, &mut findings);
    verify_state_matches_events(
        state,
        &rebuilt_state,
        &trusted_resume_terminal_skips,
        &event_log,
        &mut findings,
    );
    // Matching counts and a replayed resume skip can agree even when
    // the journal never established the attempted upload's outcome.
    for (key, witness) in UploadWitness::by_package(&event_log, state) {
        if matches!(witness, UploadWitness::ConflictingAttempt) {
            findings.push(format!("{key}: conflicting upload evidence"));
        }
    }
    verify_receipt_matches_state(state, receipt, &mut findings);
    if let Err(error) = verify_retained_receipt_counts(events_path, &event_log, state, receipt) {
        findings.push(error.to_string());
    }
    verify_receipt_coverage(&event_log, state, receipt, &mut findings);
    verify_reconciliation_evidence(
        &event_log,
        &receipt.plan_id,
        reconciliation_report,
        &mut findings,
    );

    if findings.is_empty() {
        return Ok(());
    }

    bail!(
        "release evidence drift detected; refusing to write receipt.json\n{}",
        findings
            .into_iter()
            .map(|finding| format!("  - {finding}"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

fn verify_plan_ids(receipt: &Receipt, rebuilt_state: &ExecutionState, findings: &mut Vec<String>) {
    if rebuilt_state.plan_id != receipt.plan_id {
        findings.push(format!(
            "events plan_id {} does not match receipt plan_id {}",
            rebuilt_state.plan_id, receipt.plan_id
        ));
    }
}

fn verify_state_matches_events(
    state: &ExecutionState,
    rebuilt_state: &ExecutionState,
    trusted_resume_terminal_skips: &BTreeSet<String>,
    event_log: &EventLog,
    findings: &mut Vec<String>,
) {
    if let Err(error) = verify_attempt_counts(state, rebuilt_state, event_log) {
        findings.push(error.to_string());
    }
    for (key, progress) in &state.packages {
        match rebuilt_state.packages.get(key) {
            Some(event_progress) if event_progress.state == progress.state => {}
            Some(event_progress)
                if matches!(
                    (&progress.state, &event_progress.state),
                    (PackageState::Published, PackageState::Skipped { .. })
                ) && trusted_resume_terminal_skips.contains(key) => {}
            Some(event_progress)
                if matches!(
                    (&progress.state, &event_progress.state),
                    (PackageState::Skipped { .. }, PackageState::Skipped { .. })
                ) && trusted_resume_terminal_skips.contains(key) => {}
            Some(event_progress) => findings.push(format!(
                "{key} state drift: state.json says {}; events project {}",
                state_name(&progress.state),
                state_name(&event_progress.state)
            )),
            None if matches!(progress.state, PackageState::Pending) => {}
            None => findings.push(format!(
                "{key} state drift: state.json says {} but events contain no package projection",
                state_name(&progress.state)
            )),
        }
    }

    for (key, progress) in &rebuilt_state.packages {
        if !state.packages.contains_key(key) {
            findings.push(format!(
                "{key} state drift: events project {} but state.json has no package entry",
                state_name(&progress.state)
            ));
        }
    }

    if !attempt_histories_match(
        state,
        rebuilt_state,
        trusted_resume_terminal_skips,
        event_log,
    ) {
        let mut detail = format!(
            "attempt_history drift: state has {} entries but events project {} entries",
            state.attempt_history.len(),
            rebuilt_state.attempt_history.len()
        );
        let pairs = state
            .attempt_history
            .iter()
            .zip(rebuilt_state.attempt_history.iter())
            .enumerate();
        for (idx, (live, rebuilt)) in pairs {
            if live == rebuilt {
                continue;
            }
            detail.push_str(&format!(
                "; entry[{idx}] differs (live {}@{} attempt={}/{} class={:?} next={:?} started={} ended={} msg={:?}; events {}@{} attempt={}/{} class={:?} next={:?} started={} ended={} msg={:?})",
                live.package,
                live.version,
                live.attempt,
                live.max_attempts,
                live.error_class,
                live.next_attempt_at.is_some(),
                live.started_at.display_with_offset(jiff::tz::Offset::UTC),
                live.ended_at.display_with_offset(jiff::tz::Offset::UTC),
                live.redacted_message,
                rebuilt.package,
                rebuilt.version,
                rebuilt.attempt,
                rebuilt.max_attempts,
                rebuilt.error_class,
                rebuilt.next_attempt_at.is_some(),
                rebuilt.started_at.display_with_offset(jiff::tz::Offset::UTC),
                rebuilt.ended_at.display_with_offset(jiff::tz::Offset::UTC),
                rebuilt.redacted_message,
            ));
        }
        if state.attempt_history.len() != rebuilt_state.attempt_history.len() {
            detail.push_str(&format!(
                "; live_keys={:?}; event_keys={:?}",
                state
                    .attempt_history
                    .iter()
                    .map(|a| format!("{}@{}#{}", a.package, a.version, a.attempt))
                    .collect::<Vec<_>>(),
                rebuilt_state
                    .attempt_history
                    .iter()
                    .map(|a| format!("{}@{}#{}", a.package, a.version, a.attempt))
                    .collect::<Vec<_>>(),
            ));
        }
        findings.push(detail);
    }
}

#[derive(Debug)]
struct LegacyAttemptTiming {
    started_at: Timestamp,
    output_at: Option<Timestamp>,
    saw_outcome: bool,
}

// Only an unambiguous attempt in the historical prefix can explain a
// timestamp boundary the old writer did not record. Keep tracking duplicate
// identities after the boundary, but never qualify another legacy attempt.
fn legacy_attempt_timings(
    event_log: &EventLog,
) -> BTreeMap<(&str, u32), Option<LegacyAttemptTiming>> {
    let mut timings = BTreeMap::<(&str, u32), Option<LegacyAttemptTiming>>::new();
    // An execution boundary ends eligibility to attribute new outcomes, not
    // responsibility for rejecting output without a new attempt to own it.
    let mut last_legacy = BTreeMap::<&str, u32>::new();
    let mut active = BTreeSet::<&str>::new();
    let mut modern = false;
    for event in event_log.all_events() {
        let package = event.package.as_str();
        if !modern && marks_modern_writer(&event.event_type) {
            modern = true;
            active.clear();
        }

        match &event.event_type {
            EventType::PackageAttempted { attempt, .. } => {
                active.remove(package);
                last_legacy.remove(package);
                let key = (package, *attempt);
                if let Some(prior) = timings.get_mut(&key) {
                    *prior = None;
                } else if !modern && *attempt > 0 {
                    timings.insert(
                        key,
                        Some(LegacyAttemptTiming {
                            started_at: event.timestamp,
                            output_at: None,
                            saw_outcome: false,
                        }),
                    );
                    last_legacy.insert(package, *attempt);
                    active.insert(package);
                }
            }
            EventType::ExecutionStarted | EventType::ExecutionFinished { .. } => active.clear(),
            EventType::PackageStarted { .. } | EventType::PackageSkipped { .. } => {
                active.remove(package);
            }
            EventType::PackageOutput { .. } => {
                let Some(attempt) = last_legacy.get(package) else {
                    continue;
                };
                let Some(entry) = timings.get_mut(&(package, *attempt)) else {
                    continue;
                };
                let Some(timing) = entry.as_mut() else {
                    continue;
                };
                if !active.contains(package) || timing.saw_outcome || timing.output_at.is_some() {
                    *entry = None;
                } else {
                    timing.output_at = Some(event.timestamp);
                }
            }
            // v0.4.0 logged PackageFailed before reconciling an ambiguous
            // Cargo exit. StillUnknown can set replay's end, but on its own
            // it is not evidence of the Cargo outcome for this attempt.
            EventType::ReadinessStarted { .. }
            | EventType::PackageFailed { .. }
            | EventType::PackagePublished { .. }
                if active.contains(package) =>
            {
                if let Some(attempt) = last_legacy.get(package)
                    && let Some(Some(timing)) = timings.get_mut(&(package, *attempt))
                {
                    timing.saw_outcome = true;
                }
            }
            _ => {}
        }
    }
    // A complete old retry proves its scheduled failure. An upload
    // saved immediately before a crash can instead be verified by the
    // first modern visibility-only operation on that same package.
    for (key, proof) in continuations(event_log) {
        if matches!(proof, Continuation::Retry | Continuation::Visibility)
            && let Some(Some(timing)) = timings.get_mut(&key)
        {
            timing.saw_outcome = true;
        }
    }
    timings
}

fn attempt_histories_match(
    state: &ExecutionState,
    rebuilt_state: &ExecutionState,
    trusted_resume_terminal_skips: &BTreeSet<String>,
    event_log: &EventLog,
) -> bool {
    if state.attempt_history == rebuilt_state.attempt_history {
        return true;
    }

    if state.attempt_history.len() != rebuilt_state.attempt_history.len() {
        return false;
    }

    // v0.4 state sampled the Cargo end before recording its output; replay
    // derives an end from the subsequent outcome. Neither observation should
    // replace the other. Only the same historical row can use that distinction.
    let legacy_attempts = legacy_attempt_timings(event_log);
    state
        .attempt_history
        .iter()
        .zip(rebuilt_state.attempt_history.iter())
        .all(|(live, rebuilt)| {
            if live == rebuilt {
                return true;
            }
            let key = format!("{}@{}", live.package, live.version);
            let Some(Some(legacy)) = legacy_attempts.get(&(key.as_str(), live.attempt)) else {
                return false;
            };
            let Some(output_at) = legacy.output_at.filter(|_| legacy.saw_outcome) else {
                return false;
            };
            let same_terminal_state = state
                .packages
                .get(&key)
                .and_then(|progress| {
                    rebuilt_state
                        .packages
                        .get(&key)
                        .map(|event| (progress, event))
                })
                .is_some_and(|(progress, event)| {
                    progress.state == event.state
                        || (matches!(
                            (&progress.state, &event.state),
                            (PackageState::Published, PackageState::Skipped { .. })
                        ) && trusted_resume_terminal_skips.contains(&key))
                });

            same_terminal_state
                && live.package == rebuilt.package
                && live.version == rebuilt.version
                && live.attempt == rebuilt.attempt
                && live.error_class == rebuilt.error_class
                && live.next_attempt_at == rebuilt.next_attempt_at
                && live.redacted_message == rebuilt.redacted_message
                && live.started_at == rebuilt.started_at
                && legacy.started_at == live.started_at
                && (live.ended_at == rebuilt.ended_at
                    || (live.started_at <= live.ended_at
                        && live.ended_at <= output_at
                        && output_at <= rebuilt.ended_at))
                && (live.max_attempts == rebuilt.max_attempts
                    || (rebuilt.next_attempt_at.is_none()
                        && rebuilt.max_attempts == rebuilt.attempt
                        && live.max_attempts >= rebuilt.max_attempts))
        })
}

pub(super) fn trusted_resume_skip(state: &PackageState, reason: &str) -> bool {
    matches!(
        (state, reason),
        (PackageState::Published, "resume: state already published")
            | (
                PackageState::Skipped { .. },
                "resume: state already skipped"
            )
    )
}

fn trusted_resume_terminal_skips(
    state: &ExecutionState,
    rebuilt: &ExecutionState,
) -> BTreeSet<String> {
    // Only the currently projected skip can explain a different live state.
    // An older correct skip must not vouch for a later conflicting one.
    rebuilt
        .packages
        .iter()
        .filter_map(|(key, event)| match &event.state {
            PackageState::Skipped { reason }
                if trusted_resume_skip(&state.packages.get(key)?.state, reason) =>
            {
                Some(key.clone())
            }
            _ => None,
        })
        .collect()
}

/// Check the retry budget against the exact journal admitted under the
/// reservation, before creating another execution segment or spending it.
pub(crate) fn verify_retained_attempt_counts(
    events_path: &Path,
    state: &ExecutionState,
    log: &EventLog,
) -> Result<()> {
    let rebuilt = rebuild_state_from_log(
        events_path,
        log,
        StateRebuildOptions::new(state.registry.clone()).with_fallback_plan_id(&state.plan_id),
    )?;
    verify_attempt_counts(state, &rebuilt, log)
}

fn verify_attempt_counts(
    state: &ExecutionState,
    rebuilt: &ExecutionState,
    log: &EventLog,
) -> Result<()> {
    // Replay retains the maximum. That alone cannot detect a writer
    // restarting its counter in a later execution of the same package.
    // Earlier attempts may predate the journal, so the first can exceed 1.
    let mut last_attempt = BTreeMap::new();
    for event in log.all_events() {
        if let EventType::PackageAttempted { attempt, .. } = event.event_type {
            let key = event.package.as_str();
            let prior = last_attempt.entry(key).or_insert(0);
            if attempt <= *prior {
                bail!("{key} attempt count drift: attempt {attempt} must be greater than {prior}");
            }
            *prior = attempt;
        }
    }

    for (key, live) in &state.packages {
        if live.attempts > 0
            && matches!(
                live.state,
                PackageState::Failed {
                    class: ErrorClass::Retryable | ErrorClass::Permanent,
                    ..
                }
            )
            && rebuilt.packages.get(key).is_none_or(|p| p.attempts == 0)
        {
            bail!(
                "{key} attempt count drift: failed state records {} attempts without numbered evidence",
                live.attempts
            );
        }
        if live.state == PackageState::Pending
            && live.attempts > 0
            && !rebuilt.packages.contains_key(key)
        {
            bail!(
                "{key} attempt count drift: pending state records {} attempts without package events",
                live.attempts
            );
        }
    }
    for (key, projected) in &rebuilt.packages {
        let Some(live) = state.packages.get(key) else {
            if projected.attempts > 0 {
                bail!(
                    "{key} attempt count drift: events record {} attempts but state.json has no package entry",
                    projected.attempts
                );
            }
            continue;
        };
        if let PackageState::Skipped { reason } = &projected.state {
            let ordinary_skip =
                projected.state == live.state && !reason.starts_with("resume: state already ");
            if !ordinary_skip && !trusted_resume_skip(&live.state, reason) {
                bail!("{key} state drift: skip disagrees with the retained terminal state");
            }
        } else if projected.state == PackageState::Published
            && matches!(live.state, PackageState::Skipped { .. })
        {
            bail!("{key} state drift: publication disagrees with the retained skip");
        }
        if projected.attempts != live.attempts
            && !(projected.attempts == 0
                && retained_count_predates_journal(log.all_events(), key, &live.state))
        {
            bail!(
                "{key} attempt count drift: state.json says {} but events project {}",
                live.attempts,
                projected.attempts
            );
        }
    }
    Ok(())
}

// Historical state can predate the available journal. A terminal resume
// skip, reconciliation or visibility-only recovery cannot reconstruct the
// earlier count. A direct outcome or a numbered attempt always takes priority.
fn retained_count_predates_journal(
    events: &[shipper_types::PublishEvent],
    key: &str,
    state: &PackageState,
) -> bool {
    // Legacy reconciliation can be interrupted before its first observation.
    // A package start alone says nothing about earlier attempts. Never
    // infer a positive counter for Pending from this prefix.
    if matches!(
        state,
        PackageState::Ambiguous { .. }
            | PackageState::Failed {
                class: ErrorClass::Ambiguous,
                ..
            }
    ) && events
        .iter()
        .filter(|event| event.package == key)
        .all(|event| matches!(event.event_type, EventType::PackageStarted { .. }))
    {
        return true;
    }
    // A state-only accepted upload can be interrupted immediately after
    // PackageStarted, during polling or after timeout. None spends a retry.
    // This only preserves the counter. It grants no upload witness.
    if *state == PackageState::Uploaded {
        return events
            .iter()
            .filter(|event| event.package == key)
            .all(|event| {
                matches!(
                    event.event_type,
                    EventType::PackageStarted { .. }
                        | EventType::ReadinessStarted { .. }
                        | EventType::ReadinessPoll { .. }
                        | EventType::ReadinessPollScheduled { .. }
                        | EventType::ReadinessTimeout { .. }
                        | EventType::ReadinessError { .. }
                        | EventType::ReadinessComplete { .. }
                )
            });
    }
    let mut recovery = false;
    let mut reconciled_absence = false;
    for event in events.iter().filter(|event| event.package == key) {
        match &event.event_type {
            EventType::PackageAttempted { .. } => return false,
            // A later visibility precheck can supersede a prior conclusive
            // absence without invoking Cargo. A bare skip still proves zero.
            EventType::PackageSkipped { reason }
                if reconciled_absence
                    && reason == "already published"
                    && matches!(state, PackageState::Skipped { reason: original } if original == reason) =>
                {}
            EventType::PackageSkipped { reason } => {
                if !trusted_resume_skip(state, reason) {
                    return false;
                }
                recovery = true;
            }
            EventType::PublishReconciled { outcome } => {
                reconciled_absence = matches!(outcome, ReconciliationOutcome::NotPublished { .. });
                recovery = true;
            }
            EventType::ReadinessComplete { .. } => {
                recovery = true;
                reconciled_absence = false;
            }
            EventType::PackagePublished { .. } if !recovery => return false,
            EventType::PackagePublished { .. } => reconciled_absence = false,
            _ => {}
        }
    }
    // A successful visibility check cannot authorize a pending upload.
    // Only a conclusive absence can return earlier unnumbered work to Pending.
    if *state == PackageState::Pending {
        reconciled_absence
    } else {
        recovery
    }
}

fn verify_receipt_matches_state(
    state: &ExecutionState,
    receipt: &Receipt,
    findings: &mut Vec<String>,
) {
    for package in &receipt.packages {
        let key = format!("{}@{}", package.name, package.version);
        let Some(progress) = state.packages.get(&key) else {
            findings.push(format!(
                "{key} receipt drift: receipt has package but state.json has no package entry"
            ));
            continue;
        };
        if progress.state != package.state {
            findings.push(format!(
                "{key} receipt drift: receipt says {}; state.json says {}",
                state_name(&package.state),
                state_name(&progress.state)
            ));
        }
    }
    if let Err(error) = verify_receipt_attempt_counts(state, receipt) {
        findings.push(error.to_string());
    }
}

fn verify_receipt_attempt_counts(state: &ExecutionState, receipt: &Receipt) -> Result<()> {
    for package in &receipt.packages {
        let key = format!("{}@{}", package.name, package.version);
        let Some(progress) = state.packages.get(&key) else {
            bail!("{key} receipt attempt count drift: package missing from retained state");
        };
        if progress.attempts != package.attempts {
            bail!(
                "{key} receipt attempt count drift: receipt says {} but state.json says {}",
                package.attempts,
                progress.attempts
            );
        }
    }
    Ok(())
}

/// Check the coverage that historical events can establish. A current trusted
/// terminal-skip event is compatible with an omitted predecessor, but the same
/// event is also emitted for selected terminal packages. It cannot establish
/// the original resume scope. Runtime finalization checks exact selected
/// membership separately with the invocation inputs.
fn verify_receipt_coverage(
    event_log: &EventLog,
    state: &ExecutionState,
    receipt: &Receipt,
    findings: &mut Vec<String>,
) {
    let all_events = event_log.all_events();
    let start = all_events
        .iter()
        .rposition(|event| matches!(event.event_type, EventType::ExecutionStarted))
        .unwrap_or(0);
    let Some(current_events) = all_events.get(start..) else {
        findings.push("receipt coverage drift: current event segment is unavailable".to_string());
        return;
    };
    // A rehearsal can append package events to the same file after
    // publication. It cannot change which rows the writer had to include.
    let current_events = current_events
        .split(|event| matches!(event.event_type, EventType::ExecutionFinished { .. }))
        .next()
        .unwrap_or_default();
    let receipted: BTreeSet<String> = receipt
        .packages
        .iter()
        .map(|package| format!("{}@{}", package.name, package.version))
        .collect();
    if receipted.len() != receipt.packages.len() {
        findings.push("receipt contains duplicate package entries".to_string());
    }
    for (key, progress) in &state.packages {
        let terminal = matches!(
            progress.state,
            PackageState::Published | PackageState::Skipped { .. }
        );
        if receipt.execution_result == ExecutionResult::Success && !terminal {
            findings.push(format!(
                "{key}: success receipt conflicts with {} durable state",
                state_name(&progress.state)
            ));
        }
        if receipted.contains(key) {
            continue;
        }
        let trusted_terminal_omission = terminal && current_events.iter().rev()
            .find(|event| event.package == *key)
            .is_some_and(|event| matches!(&event.event_type,
                EventType::PackageSkipped { reason } if trusted_resume_skip(&progress.state, reason)));
        let untouched_nonterminal_prefix = !terminal
            && receipt.execution_result != ExecutionResult::Success
            && !current_events.iter().any(|event| event.package == *key);
        if !trusted_terminal_omission && !untouched_nonterminal_prefix {
            findings.push(format!("{key} receipt coverage drift: package is omitted without compatible current resume-skip evidence"));
        }
    }
}

fn verify_reconciliation_evidence(
    event_log: &EventLog,
    expected_plan_id: &str,
    reconciliation_report: Option<&ReconciliationReport>,
    findings: &mut Vec<String>,
) {
    let mut reconciled_outcomes: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for event in event_log.all_events() {
        if let EventType::PublishReconciled { outcome } = &event.event_type {
            reconciled_outcomes
                .entry(event.package.clone())
                .or_default()
                .push(outcome.clone());
        }
    }
    let reconciled_packages: BTreeSet<String> = reconciled_outcomes.keys().cloned().collect();

    if reconciled_packages.is_empty() {
        if reconciliation_report.is_some() {
            findings.push(
                "reconciliation.json is present but events contain no reconciliation outcomes"
                    .to_string(),
            );
        }
        return;
    }

    let Some(report) = reconciliation_report else {
        findings.push(format!(
            "events contain reconciliation outcomes for {} but reconciliation.json was not produced",
            reconciled_packages.into_iter().collect::<Vec<_>>().join(", ")
        ));
        return;
    };

    if let Err(error) = verify_reconciliation_record_identities(report) {
        findings.push(error.to_string());
    }

    if report.plan_id != expected_plan_id {
        findings.push(format!(
            "reconciliation plan_id {} does not match expected plan_id {}",
            report.plan_id, expected_plan_id
        ));
    }

    let report_packages: BTreeSet<String> = report
        .records
        .iter()
        .map(|record| record.package.clone())
        .collect();
    let mut report_outcomes: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for record in &report.records {
        if record.operator_action != super::reconciliation::operator_action_for(&record.outcome) {
            findings.push(format!(
                "{} reconciliation drift: operator action disagrees with the recorded outcome",
                record.package
            ));
        }
        report_outcomes
            .entry(record.package.clone())
            .or_default()
            .push(record.outcome.clone());
    }

    for package in reconciled_packages.difference(&report_packages) {
        findings.push(format!(
            "{package} reconciliation drift: event outcome is missing from reconciliation.json"
        ));
    }
    for package in report_packages.difference(&reconciled_packages) {
        findings.push(format!(
            "{package} reconciliation drift: reconciliation.json has no matching event outcome"
        ));
    }
    for (package, event_history) in reconciled_outcomes {
        if let Some(report_history) = report_outcomes.get(package.as_str())
            && report_history.as_slice() != event_history.as_slice()
        {
            findings.push(format!(
                "{package} reconciliation drift: ordered event and reconciliation.json outcome histories differ"
            ));
        }
    }
}

fn state_name(state: &PackageState) -> &'static str {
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

#[cfg(test)]
mod tests {
    mod legacy_continuations;

    use std::collections::BTreeMap;

    use jiff::{SignedDuration, Timestamp};
    use shipper_types::{
        AttemptDetail, EnvironmentFingerprint, ErrorClass, PackageEvidence, PackageProgress,
        PackageReceipt, PublishEvent, ReconciliationEvidenceKind, ReconciliationEvidenceSource,
        ReconciliationOperatorAction, ReconciliationOutcome, ReconciliationRecord,
        ReconciliationReport, ReconciliationTrigger, Registry,
    };
    use tempfile::tempdir;

    use super::*;
    use crate::state::events::{EVENTS_FILE, EventLog, events_path};
    use crate::state::rebuild::rebuild_state_from_events;

    fn pkg_progress(name: &str, version: &str, state: PackageState) -> (String, PackageProgress) {
        let key = format!("{name}@{version}");
        (
            key,
            PackageProgress {
                name: name.to_string(),
                version: version.to_string(),
                attempts: 1,
                state,
                last_updated_at: Timestamp::now(),
            },
        )
    }

    fn make_state(packages: Vec<(String, PackageProgress)>) -> ExecutionState {
        ExecutionState {
            state_version: "test".to_string(),
            plan_id: "test-plan".to_string(),
            registry: Registry {
                name: "crates-io".to_string(),
                api_base: "https://crates.io".to_string(),
                index_base: None,
            },
            attempt_history: Vec::new(),
            packages: packages.into_iter().collect::<BTreeMap<_, _>>(),
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    #[test]
    fn terminal_snapshot_after_modern_attempt_needs_independent_completion() {
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        let event = |event_type| PublishEvent {
            timestamp: Timestamp::now(),
            package: "a@1.0.0".into(),
            event_type,
        };
        let attempt = |max_attempts| {
            event(EventType::PackageAttempted {
                attempt: 1,
                max_attempts,
                command: "cargo publish -p a".into(),
            })
        };
        let marker = || {
            event(EventType::PackageSkipped {
                reason: "resume: state already published".into(),
            })
        };
        let witness = |log: &EventLog| UploadWitness::by_package(log, &state)["a@1.0.0"];
        let mut legacy = EventLog::new();
        legacy.record(attempt(0));
        legacy.record(marker());
        assert!(matches!(witness(&legacy), UploadWitness::Terminal));

        for completion in [
            EventType::PackagePublished { duration_ms: 20 },
            EventType::PackageSkipped {
                reason: "already published".into(),
            },
            EventType::PublishReconciled {
                outcome: ReconciliationOutcome::Published {
                    attempts: 1,
                    elapsed_ms: 20,
                },
            },
        ] {
            let mut log = EventLog::new();
            log.record(attempt(2));
            assert!(matches!(witness(&log), UploadWitness::ConflictingAttempt));
            log.record(event(completion));
            log.record(marker());
            log.record(marker());
            assert!(matches!(witness(&log), UploadWitness::Terminal));
        }
    }

    #[test]
    fn completing_a_later_attempt_cannot_repair_an_earlier_upload_conflict() -> Result<()> {
        let key = "a@1.0.0";
        let event = |event_type| PublishEvent {
            timestamp: Timestamp::now(),
            package: key.into(),
            event_type,
        };
        let attempt = |attempt| {
            event(EventType::PackageAttempted {
                attempt,
                max_attempts: 2,
                command: "cargo publish -p a".into(),
            })
        };
        for disposed in [true, false] {
            let td = tempdir()?;
            let path = td.path().join(EVENTS_FILE);
            let mut events = vec![plan_created_event(), attempt(1)];
            if disposed {
                events.push(event(EventType::PackageFailed {
                    class: ErrorClass::Retryable,
                    message: "connection refused".into(),
                }));
            }
            events.extend([
                attempt(2),
                event(EventType::PackageUploaded),
                published_event("a", "1.0.0"),
            ]);
            write_events(td.path(), events);
            let mut package = package_receipt("a", "1.0.0", PackageState::Published);
            package.attempts = 2;
            let receipt = receipt(vec![package]);
            let mut log = EventLog::read_from_file(&path)?;
            let state = rebuild_state_from_log(
                &path,
                &log,
                StateRebuildOptions::new(receipt.registry.clone()),
            )?;
            assert_eq!(state.packages[key].attempts, 2);
            assert_eq!(state.packages[key].state, PackageState::Published);
            let result = verify_finalization_consistency(&path, &state, &receipt, None);
            if disposed {
                result?;
            } else {
                let error = result.expect_err("the first attempt has no disposition");
                assert!(
                    error
                        .to_string()
                        .contains("a@1.0.0: conflicting upload evidence"),
                    "{error:#}"
                );
                log.record(event(EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::Published {
                        attempts: 1,
                        elapsed_ms: 1,
                    },
                }));
                assert!(matches!(
                    UploadWitness::by_package(&log, &state)[key],
                    UploadWitness::ConflictingAttempt
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn receipt_cannot_finish_an_unconfirmed_attempt_with_a_resume_marker() -> Result<()> {
        let td = tempdir()?;
        let path = td.path().join(EVENTS_FILE);
        let event = |event_type| PublishEvent {
            timestamp: Timestamp::now(),
            package: "a@1.0.0".into(),
            event_type,
        };
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                event(EventType::PackageAttempted {
                    attempt: 1,
                    max_attempts: 2,
                    command: "cargo publish -p a".into(),
                }),
                event(EventType::PackageSkipped {
                    reason: "resume: state already published".into(),
                }),
            ],
        );
        let receipt = receipt(vec![package_receipt("a", "1.0.0", PackageState::Published)]);
        let state = rebuild_state_from_log(
            &path,
            &EventLog::read_from_file(&path)?,
            StateRebuildOptions::new(receipt.registry.clone()),
        )?;
        assert!(state.packages["a@1.0.0"].state == PackageState::Published);
        let error = verify_finalization_consistency(&path, &state, &receipt, None)
            .expect_err("repeating a snapshot cannot establish success");
        assert!(
            error
                .to_string()
                .contains("a@1.0.0: conflicting upload evidence"),
            "{error:#}"
        );
        Ok(())
    }

    fn write_events(dir: &Path, events: Vec<PublishEvent>) {
        let mut log = EventLog::new();
        for e in events {
            log.record(e);
        }
        log.write_to_file(&dir.join(EVENTS_FILE))
            .expect("write events");
    }

    fn published_event(name: &str, version: &str) -> PublishEvent {
        PublishEvent {
            timestamp: Timestamp::now(),
            event_type: EventType::PackagePublished { duration_ms: 10 },
            package: format!("{name}@{version}"),
        }
    }

    fn plan_created_event() -> PublishEvent {
        PublishEvent {
            timestamp: Timestamp::now(),
            event_type: EventType::PlanCreated {
                plan_id: "test-plan".to_string(),
                package_count: 1,
            },
            package: "all".to_string(),
        }
    }

    fn receipt(packages: Vec<PackageReceipt>) -> Receipt {
        Receipt {
            receipt_version: "shipper.receipt.v2".to_string(),
            plan_id: "test-plan".to_string(),
            registry: Registry::crates_io(),
            started_at: Timestamp::now(),
            finished_at: Timestamp::now(),
            packages,
            event_log_path: Path::new(".shipper/events.jsonl").to_path_buf(),
            git_context: None,
            environment: EnvironmentFingerprint {
                shipper_version: "test".to_string(),
                cargo_version: None,
                rust_version: None,
                os: "test".to_string(),
                arch: "test".to_string(),
            },
            auth_evidence: None,
            execution_result: crate::types::ExecutionResult::Success,
        }
    }

    fn package_receipt(name: &str, version: &str, state: PackageState) -> PackageReceipt {
        PackageReceipt {
            name: name.to_string(),
            version: version.to_string(),
            attempts: 1,
            state,
            started_at: Timestamp::now(),
            finished_at: Timestamp::now(),
            duration_ms: 10,
            evidence: PackageEvidence {
                attempts: vec![],
                readiness_checks: vec![],
            },
            compromised_at: None,
            compromised_by: None,
            superseded_by: None,
        }
    }

    fn attempt_detail(
        package: &str,
        version: &str,
        attempt: u32,
        started_at: jiff::Timestamp,
    ) -> AttemptDetail {
        AttemptDetail {
            package: package.to_string(),
            version: version.to_string(),
            attempt,
            max_attempts: attempt,
            started_at,
            ended_at: started_at,
            error_class: Some(ErrorClass::Retryable),
            next_attempt_at: None,
            redacted_message: Some("retryable failure".to_string()),
        }
    }

    fn reconciliation_report(package: &str) -> ReconciliationReport {
        let (name, version) = package.rsplit_once('@').expect("package label");
        ReconciliationReport {
            schema_version: "shipper.reconciliation.v1".to_string(),
            plan_id: "test-plan".to_string(),
            registry: Registry::crates_io(),
            generated_at: Timestamp::now(),
            evidence_sources: vec![ReconciliationEvidenceSource {
                kind: ReconciliationEvidenceKind::EventLog,
                path: ".shipper/events.jsonl".to_string(),
            }],
            records: vec![ReconciliationRecord {
                package: package.to_string(),
                name: name.to_string(),
                version: version.to_string(),
                trigger: ReconciliationTrigger::CargoAmbiguousExit,
                method: None,
                cargo_exit_class: Some(shipper_types::ErrorClass::Ambiguous),
                outcome: shipper_types::ReconciliationOutcome::Published {
                    attempts: 1,
                    elapsed_ms: 10,
                },
                operator_action: ReconciliationOperatorAction::MarkPublishedContinue,
            }],
        }
    }

    #[test]
    fn unfinished_consistency_requires_matching_state_and_reconciliation_outcomes() -> Result<()> {
        let td = tempdir()?;
        let unknown = ReconciliationOutcome::StillUnknown {
            attempts: 1,
            elapsed_ms: 10,
            reason: "unknown".to_string(),
        };
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStarted,
                    package: "all".to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PackageUploaded,
                    package: "a@1.0.0".to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: unknown.clone(),
                    },
                    package: "a@1.0.0".to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: ReconciliationOutcome::Published {
                            attempts: 2,
                            elapsed_ms: 20,
                        },
                    },
                    package: "a@1.0.0".to_string(),
                },
            ],
        );
        let state = rebuild_state_from_events(
            &events_path(td.path()),
            StateRebuildOptions::new(Registry::crates_io()),
        )?;
        let mut report = reconciliation_report("a@1.0.0");
        let published_record = report
            .records
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing reconciliation record"))?;
        let mut unknown_record = published_record.clone();
        unknown_record.outcome = unknown;
        unknown_record.operator_action = ReconciliationOperatorAction::OperatorActionRequired;
        let mut final_record = published_record;
        final_record.outcome = ReconciliationOutcome::Published {
            attempts: 2,
            elapsed_ms: 20,
        };
        report.records = vec![unknown_record, final_record];
        verify_unfinished_consistency(&events_path(td.path()), &state, Some(&report))?;

        let record = report
            .records
            .get_mut(0)
            .ok_or_else(|| anyhow::anyhow!("missing reconciliation record"))?;
        record.operator_action = ReconciliationOperatorAction::MarkPublishedContinue;
        record.outcome = ReconciliationOutcome::Published {
            attempts: 2,
            elapsed_ms: 20,
        };
        anyhow::ensure!(
            verify_unfinished_consistency(&events_path(td.path()), &state, Some(&report)).is_err(),
            "an earlier reconciliation mismatch must not be hidden by a matching final outcome"
        );
        Ok(())
    }

    #[test]
    fn controlled_stop_rejects_stale_not_published_before_latest_still_unknown() -> Result<()> {
        let td = tempdir()?;
        let package = "a@1.0.0";
        let not_published = ReconciliationOutcome::NotPublished {
            attempts: 1,
            elapsed_ms: 10,
        };
        let still_unknown = ReconciliationOutcome::StillUnknown {
            attempts: 1,
            elapsed_ms: 20,
            reason: "registry unavailable".to_string(),
        };
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStarted,
                    package: "all".to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: not_published.clone(),
                    },
                    package: package.to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: still_unknown.clone(),
                    },
                    package: package.to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PackageFailed {
                        class: ErrorClass::Retryable,
                        message: "forged retryable tail".to_string(),
                    },
                    package: package.to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStopped {
                        reason:
                            shipper_types::ControlledStopReason::NotPublishedRetryBudgetExhausted,
                    },
                    package: package.to_string(),
                },
            ],
        );
        let state = rebuild_state_from_events(
            &events_path(td.path()),
            StateRebuildOptions::new(Registry::crates_io()),
        )?;
        let mut report = reconciliation_report(package);
        let template = report
            .records
            .first()
            .cloned()
            .context("reconciliation fixture record")?;
        report.records = vec![
            ReconciliationRecord {
                outcome: not_published,
                operator_action: ReconciliationOperatorAction::RetryAllowed,
                ..template.clone()
            },
            ReconciliationRecord {
                outcome: still_unknown,
                operator_action: ReconciliationOperatorAction::OperatorActionRequired,
                ..template
            },
        ];
        let error =
            verify_controlled_stop_consistency(&events_path(td.path()), &state, Some(&report))
                .expect_err("latest StillUnknown must block controlled resume");
        assert!(format!("{error:#}").contains("latest StillUnknown"));
        Ok(())
    }

    #[test]
    fn controlled_stop_rejects_latest_still_unknown_for_another_package() -> Result<()> {
        let td = tempdir()?;
        let marker_package = "a@1.0.0";
        let other_package = "b@1.0.0";
        let not_published = ReconciliationOutcome::NotPublished {
            attempts: 1,
            elapsed_ms: 10,
        };
        let still_unknown = ReconciliationOutcome::StillUnknown {
            attempts: 1,
            elapsed_ms: 20,
            reason: "other package remains ambiguous".to_string(),
        };
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStarted,
                    package: "all".to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: still_unknown.clone(),
                    },
                    package: other_package.to_string(),
                },
                published_event("b", "1.0.0"),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: not_published.clone(),
                    },
                    package: marker_package.to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PackageFailed {
                        class: ErrorClass::Retryable,
                        message: "retry budget exhausted".to_string(),
                    },
                    package: marker_package.to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStopped {
                        reason:
                            shipper_types::ControlledStopReason::NotPublishedRetryBudgetExhausted,
                    },
                    package: marker_package.to_string(),
                },
            ],
        );
        let state = rebuild_state_from_events(
            &events_path(td.path()),
            StateRebuildOptions::new(Registry::crates_io()),
        )?;
        let mut report = reconciliation_report(marker_package);
        let template = report
            .records
            .first()
            .cloned()
            .context("reconciliation template")?;
        report.records = vec![
            ReconciliationRecord {
                package: other_package.to_string(),
                name: "b".to_string(),
                version: "1.0.0".to_string(),
                outcome: still_unknown,
                operator_action: ReconciliationOperatorAction::OperatorActionRequired,
                ..template.clone()
            },
            ReconciliationRecord {
                outcome: not_published,
                operator_action: ReconciliationOperatorAction::RetryAllowed,
                ..template
            },
        ];
        let error =
            verify_controlled_stop_consistency(&events_path(td.path()), &state, Some(&report))
                .expect_err("another package's latest StillUnknown must block controlled resume");
        assert!(format!("{error:#}").contains("latest StillUnknown"));
        assert!(has_not_published_retryable_posture(&state, Some(&report)));
        assert!(!has_not_published_retryable_posture(&state, None));
        Ok(())
    }

    #[test]
    fn controlled_stop_rejects_mismatched_duplicate_reconciliation_identity() -> Result<()> {
        let td = tempdir()?;
        let package = "a@1.0.0";
        let not_published = ReconciliationOutcome::NotPublished {
            attempts: 1,
            elapsed_ms: 10,
        };
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStarted,
                    package: "all".to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: not_published.clone(),
                    },
                    package: package.to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PackageFailed {
                        class: ErrorClass::Retryable,
                        message: "retry budget exhausted".to_string(),
                    },
                    package: package.to_string(),
                },
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStopped {
                        reason:
                            shipper_types::ControlledStopReason::NotPublishedRetryBudgetExhausted,
                    },
                    package: package.to_string(),
                },
            ],
        );
        let state = rebuild_state_from_events(
            &events_path(td.path()),
            StateRebuildOptions::new(Registry::crates_io()),
        )?;
        let mut report = reconciliation_report(package);
        let mut valid = report
            .records
            .first()
            .cloned()
            .context("reconciliation fixture record")?;
        valid.outcome = not_published;
        valid.operator_action = ReconciliationOperatorAction::RetryAllowed;
        let corrupt_duplicate = ReconciliationRecord {
            name: "forged".to_string(),
            ..valid.clone()
        };
        report.records = vec![valid, corrupt_duplicate];

        assert!(!has_not_published_retryable_posture(&state, Some(&report)));
        let error =
            verify_controlled_stop_consistency(&events_path(td.path()), &state, Some(&report))
                .expect_err("duplicated package identity must not authorize recovery");
        assert!(
            format!("{error:#}").contains("reconciliation package identity disagrees"),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    fn unfinished_consistency_rejects_uploaded_state_and_report_without_events() -> Result<()> {
        let td = tempdir()?;
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::ExecutionStarted,
                    package: "all".to_string(),
                },
            ],
        );
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Uploaded)]);
        let mut report = reconciliation_report("a@1.0.0");
        let record = report
            .records
            .get_mut(0)
            .ok_or_else(|| anyhow::anyhow!("missing reconciliation record"))?;
        record.outcome = ReconciliationOutcome::StillUnknown {
            attempts: 1,
            elapsed_ms: 10,
            reason: "unknown".to_string(),
        };
        anyhow::ensure!(
            verify_unfinished_consistency(&events_path(td.path()), &state, Some(&report)).is_err(),
            "state and reconciliation evidence absent from events should fail consistency"
        );
        Ok(())
    }

    #[test]
    fn consistent_when_state_and_events_agree() {
        let td = tempdir().expect("tempdir");
        write_events(
            td.path(),
            vec![published_event("a", "1.0.0"), published_event("b", "2.0.0")],
        );

        let state = make_state(vec![
            pkg_progress("a", "1.0.0", PackageState::Published),
            pkg_progress("b", "2.0.0", PackageState::Published),
        ]);

        let drift = verify_events_state_consistency(&td.path().join(EVENTS_FILE), &state)
            .expect("check runs");
        assert!(drift.is_consistent(), "expected no drift; got {:?}", drift);
    }

    #[test]
    fn consistent_when_resume_skip_documents_published_state() {
        let td = tempdir().expect("tempdir");
        write_events(
            td.path(),
            vec![PublishEvent {
                timestamp: Timestamp::now(),
                event_type: EventType::PackageSkipped {
                    reason: "resume: state already published".to_string(),
                },
                package: "a@1.0.0".to_string(),
            }],
        );

        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);

        let drift = verify_events_state_consistency(&td.path().join(EVENTS_FILE), &state)
            .expect("check runs");
        assert!(drift.is_consistent(), "expected no drift; got {:?}", drift);
    }

    #[test]
    fn detects_in_events_only() {
        // events says published, state says pending â†’ resume would duplicate
        let td = tempdir().expect("tempdir");
        write_events(td.path(), vec![published_event("a", "1.0.0")]);

        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Pending)]);

        let drift = verify_events_state_consistency(&td.path().join(EVENTS_FILE), &state)
            .expect("check runs");
        assert!(!drift.is_consistent());
        assert_eq!(drift.in_events_only, vec!["a@1.0.0".to_string()]);
        assert!(drift.in_state_only.is_empty());
    }

    #[test]
    fn detects_in_state_only() {
        // state says published but no event recorded it â†’ event log bypassed
        let td = tempdir().expect("tempdir");
        write_events(td.path(), vec![]);

        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);

        let drift = verify_events_state_consistency(&td.path().join(EVENTS_FILE), &state)
            .expect("check runs");
        assert!(!drift.is_consistent());
        assert_eq!(drift.in_state_only, vec!["a@1.0.0".to_string()]);
        assert!(drift.in_events_only.is_empty());
    }

    #[test]
    fn drift_finalization_rejects_state_published_without_event_projection() {
        let td = tempdir().expect("tempdir");
        write_events(td.path(), vec![plan_created_event()]);
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        let receipt = receipt(vec![package_receipt("a", "1.0.0", PackageState::Published)]);

        let err =
            verify_finalization_consistency(&td.path().join(EVENTS_FILE), &state, &receipt, None)
                .expect_err("state/event drift should fail finalization");

        assert!(
            err.to_string().contains("release evidence drift detected"),
            "{err:#}"
        );
        assert!(
            err.to_string()
                .contains("state.json says published but events contain no package projection"),
            "{err:#}"
        );
    }

    #[test]
    fn whole_plan_completion_oracle_rejects_missing_or_nonterminal_prefixes() {
        let plan = ReleasePlan {
            plan_version: "1".into(),
            plan_id: "test-plan".into(),
            created_at: Timestamp::now(),
            registry: Registry::crates_io(),
            packages: ["a", "b"]
                .into_iter()
                .map(|name| shipper_types::PlannedPackage {
                    name: name.into(),
                    version: "1.0.0".into(),
                    manifest_path: format!("{name}/Cargo.toml").into(),
                    regime: None,
                })
                .collect(),
            dependencies: BTreeMap::new(),
        };
        let mut state = make_state(vec![
            pkg_progress("a", "1.0.0", PackageState::Published),
            pkg_progress("b", "1.0.0", PackageState::Published),
        ]);
        let receipt = receipt(vec![package_receipt("b", "1.0.0", PackageState::Published)]);
        verify_plan_completion(&plan, &state, &receipt).expect("terminal prefix may be omitted");
        state.packages.get_mut("a@1.0.0").expect("prefix").name = "wrong-package".into();
        let error =
            verify_plan_completion(&plan, &state, &receipt).expect_err("malformed prefix identity");
        assert!(error.to_string().contains("identity does not match"));
        state.packages.get_mut("a@1.0.0").expect("prefix").name = "a".into();
        for prefix in [
            PackageState::Pending,
            PackageState::Uploaded,
            PackageState::Failed {
                class: ErrorClass::Retryable,
                message: "retry".into(),
            },
            PackageState::Failed {
                class: ErrorClass::Permanent,
                message: "blocked".into(),
            },
            PackageState::Failed {
                class: ErrorClass::Ambiguous,
                message: "unknown".into(),
            },
            PackageState::Ambiguous {
                message: "unknown".into(),
            },
        ] {
            state.packages.get_mut("a@1.0.0").expect("prefix").state = prefix;
            assert!(verify_plan_completion(&plan, &state, &receipt).is_err());
        }
        state.packages.remove("a@1.0.0");
        assert!(
            verify_plan_completion(&plan, &state, &receipt).is_err(),
            "missing is not completion evidence"
        );
    }

    #[test]
    fn whole_plan_completion_distinguishes_empty_plan_from_empty_receipt() {
        let mut state = make_state(vec![]);
        let mut plan = ReleasePlan {
            plan_version: "1".into(),
            plan_id: state.plan_id.clone(),
            created_at: Timestamp::now(),
            registry: state.registry.clone(),
            packages: vec![],
            dependencies: BTreeMap::new(),
        };
        let receipt = receipt(vec![]);
        verify_plan_completion(&plan, &state, &receipt)
            .expect("a genuinely empty plan permits an empty receipt");

        plan.packages.push(shipper_types::PlannedPackage {
            name: "a".into(),
            version: "1.0.0".into(),
            manifest_path: "a/Cargo.toml".into(),
            regime: None,
        });
        let (key, progress) = pkg_progress("a", "1.0.0", PackageState::Published);
        state.packages.insert(key, progress);
        let error = verify_plan_completion(&plan, &state, &receipt)
            .expect_err("a nonempty plan must retain at least one selected receipt entry");
        assert!(error.to_string().contains("empty execution receipt"));
    }

    #[test]
    fn receipt_coverage_rejects_unexplained_omission_and_stale_resume_skip() {
        let td = tempdir().expect("tempdir");
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        for previous in [
            published_event("a", "1.0.0"),
            PublishEvent {
                timestamp: Timestamp::now(),
                package: "a@1.0.0".into(),
                event_type: EventType::PackageSkipped {
                    reason: "resume: state already published".into(),
                },
            },
        ] {
            write_events(
                td.path(),
                vec![
                    plan_created_event(),
                    previous,
                    PublishEvent {
                        timestamp: Timestamp::now(),
                        package: "all".into(),
                        event_type: EventType::ExecutionStarted,
                    },
                    published_event("a", "1.0.0"),
                ],
            );
            let receipt = receipt(vec![]);
            let error = verify_finalization_consistency(
                &td.path().join(EVENTS_FILE),
                &state,
                &receipt,
                None,
            )
            .expect_err("omission has no compatible current skip evidence");
            assert!(
                error.to_string().contains("receipt coverage drift"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn receipt_coverage_preserves_empty_and_latest_segment_boundaries() {
        let started = || PublishEvent {
            timestamp: Timestamp::now(),
            package: "all".into(),
            event_type: EventType::ExecutionStarted,
        };
        let skipped = || PublishEvent {
            timestamp: Timestamp::now(),
            package: "a@1.0.0".into(),
            event_type: EventType::PackageSkipped {
                reason: "resume: state already published".into(),
            },
        };
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        for (label, events, accepted) in [
            ("empty history", vec![], false),
            ("no marker with skip", vec![skipped()], true),
            (
                "no marker without skip",
                vec![published_event("a", "1.0.0")],
                false,
            ),
            ("latest marker only", vec![skipped(), started()], false),
            ("current skip", vec![started(), skipped()], true),
            (
                "a separate later rehearsal does not supersede a completed skip",
                vec![
                    started(),
                    skipped(),
                    PublishEvent {
                        timestamp: Timestamp::now(),
                        package: "all".into(),
                        event_type: EventType::ExecutionFinished {
                            result: ExecutionResult::Success,
                        },
                    },
                    PublishEvent {
                        timestamp: Timestamp::now(),
                        package: "a@1.0.0".into(),
                        event_type: EventType::RehearsalPackagePublished {
                            name: "a".into(),
                            version: "1.0.0".into(),
                            duration_ms: 7,
                        },
                    },
                ],
                true,
            ),
            (
                "old segment skip",
                vec![started(), skipped(), started()],
                false,
            ),
            (
                "latest of multiple segments",
                vec![started(), skipped(), started(), skipped()],
                true,
            ),
        ] {
            let mut log = EventLog::new();
            for event in events {
                log.record(event);
            }
            let mut findings = Vec::new();
            verify_receipt_coverage(&log, &state, &receipt(vec![]), &mut findings);
            assert_eq!(findings.is_empty(), accepted, "{label}: {findings:?}");
            if !accepted {
                assert!(
                    findings
                        .iter()
                        .any(|finding| finding.contains("receipt coverage drift")),
                    "{label}: {findings:?}"
                );
            }
        }

        let mut findings = Vec::new();
        verify_receipt_coverage(
            &EventLog::new(),
            &make_state(vec![]),
            &receipt(vec![]),
            &mut findings,
        );
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn partial_receipt_preserves_untouched_pending_prefix_without_fabrication() {
        let td = tempdir().expect("tempdir");
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    package: "all".into(),
                    event_type: EventType::ExecutionStarted,
                },
                published_event("b", "1.0.0"),
            ],
        );
        let mut state = make_state(vec![
            pkg_progress("a", "1.0.0", PackageState::Pending),
            pkg_progress("b", "1.0.0", PackageState::Published),
        ]);
        let mut receipt = receipt(vec![package_receipt("b", "1.0.0", PackageState::Published)]);
        for progress in state.packages.values_mut() {
            progress.attempts = 0;
        }
        receipt.packages[0].attempts = 0;
        receipt.execution_result = ExecutionResult::PartialFailure;
        verify_finalization_consistency(&td.path().join(EVENTS_FILE), &state, &receipt, None)
            .expect("partial invocation retains pending prefix in state, not fabricated receipts");
        receipt.execution_result = ExecutionResult::Success;
        let error =
            verify_finalization_consistency(&td.path().join(EVENTS_FILE), &state, &receipt, None)
                .expect_err("changing only completion to success must fail");
        assert!(
            error
                .to_string()
                .contains("success receipt conflicts with pending"),
            "{error:#}"
        );
    }

    #[test]
    fn drift_finalization_accepts_reconciled_published_projection() {
        let td = tempdir().expect("tempdir");
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: shipper_types::ReconciliationOutcome::Published {
                            attempts: 1,
                            elapsed_ms: 10,
                        },
                    },
                    package: "a@1.0.0".to_string(),
                },
            ],
        );
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        let receipt = receipt(vec![package_receipt("a", "1.0.0", PackageState::Published)]);
        let report = reconciliation_report("a@1.0.0");

        verify_finalization_consistency(
            &td.path().join(EVENTS_FILE),
            &state,
            &receipt,
            Some(&report),
        )
        .expect("reconciled published event should project to published state");
    }

    #[test]
    fn legacy_attempt_metadata_does_not_block_resume_finalization() {
        let td = tempdir().expect("tempdir");
        let attempt_started = Timestamp::now();
        let upload_finished = attempt_started + SignedDuration::from_secs(2);
        let published = upload_finished + SignedDuration::from_secs(1);
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: attempt_started,
                    event_type: EventType::PackageStarted {
                        name: "legacy".to_string(),
                        version: "0.4.0".to_string(),
                    },
                    package: "legacy@0.4.0".to_string(),
                },
                PublishEvent {
                    timestamp: attempt_started,
                    event_type: EventType::PackageAttempted {
                        attempt: 1,
                        command: "cargo publish".to_string(),
                        max_attempts: 0,
                    },
                    package: "legacy@0.4.0".to_string(),
                },
                PublishEvent {
                    timestamp: upload_finished,
                    event_type: EventType::PackageOutput {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                    },
                    package: "legacy@0.4.0".to_string(),
                },
                PublishEvent {
                    timestamp: published,
                    event_type: EventType::PackagePublished { duration_ms: 3_000 },
                    package: "legacy@0.4.0".to_string(),
                },
            ],
        );

        let mut state = make_state(vec![pkg_progress(
            "legacy",
            "0.4.0",
            PackageState::Published,
        )]);
        state.state_version = "shipper.state.v1".to_string();
        state.attempt_history = vec![AttemptDetail {
            package: "legacy".to_string(),
            version: "0.4.0".to_string(),
            attempt: 1,
            max_attempts: 12,
            started_at: attempt_started,
            ended_at: upload_finished,
            error_class: None,
            next_attempt_at: None,
            redacted_message: None,
        }];

        let receipt = receipt(vec![package_receipt(
            "legacy",
            "0.4.0",
            PackageState::Published,
        )]);

        verify_finalization_consistency(&td.path().join(EVENTS_FILE), &state, &receipt, None)
            .expect("legacy unknown attempt metadata should remain resumable");
    }

    #[test]
    #[serial_test::serial]
    fn legacy_attempt_metadata_mixed_resume_keeps_old_ends_and_matches_modern_exactly() -> Result<()>
    {
        let td = tempdir()?;
        let t0 = Timestamp::now();
        let at = |ms| t0 + SignedDuration::from_millis(ms);
        let event = |ms, package: &str, event_type| PublishEvent {
            timestamp: at(ms),
            package: package.to_owned(),
            event_type,
        };
        let attempted = |attempt, max_attempts| EventType::PackageAttempted {
            attempt,
            max_attempts,
            command: "cargo publish".into(),
        };
        let output = || EventType::PackageOutput {
            stdout_tail: String::new(),
            stderr_tail: String::new(),
        };
        let published = || EventType::PackagePublished { duration_ms: 10 };
        let a = "a@1.0.0";
        let c = "c@1.0.0";
        let ambiguous = "publish outcome ambiguous; registry did not show version";
        let failed = || EventType::PackageFailed {
            class: ErrorClass::Ambiguous,
            message: ambiguous.into(),
        };
        let absent = ReconciliationOutcome::NotPublished {
            attempts: 1,
            elapsed_ms: 0,
        };

        // v0.4.0 wrote an attempt with no ceiling, followed by Cargo output
        // and a later outcome. The state already held Cargo's earlier end.
        // Resume skips A, reconciles C, then writes a modern C attempt.
        let old_only = vec![
            plan_created_event(),
            event(10, a, attempted(1, 0)),
            event(13, a, output()),
            event(
                15,
                a,
                EventType::ReadinessStarted {
                    method: shipper_types::ReadinessMethod::Api,
                },
            ),
            event(18, a, published()),
            event(20, c, attempted(1, 0)),
            event(23, c, output()),
            event(24, c, failed()),
            event(
                25,
                c,
                EventType::PublishReconciled {
                    outcome: absent.clone(),
                },
            ),
            event(26, c, failed()),
        ];
        let suffix = vec![
            event(30, "all", EventType::ExecutionStarted),
            event(
                31,
                a,
                EventType::PackageSkipped {
                    reason: "resume: state already published".into(),
                },
            ),
            event(
                32,
                c,
                EventType::PackageStarted {
                    name: "c".into(),
                    version: "1.0.0".into(),
                },
            ),
            event(
                33,
                c,
                EventType::PublishReconciled {
                    outcome: absent.clone(),
                },
            ),
            event(34, c, attempted(2, 2)),
            event(37, c, output()),
            event(36, c, EventType::PackageUploaded),
            event(40, c, published()),
        ];
        write_events(td.path(), old_only);
        let events_path = td.path().join(EVENTS_FILE);
        let before = std::fs::read(&events_path)?;
        write_events(td.path(), suffix);
        assert!(std::fs::read(&events_path)?.starts_with(&before));

        let rebuilt = rebuild_state_from_events(
            &events_path,
            StateRebuildOptions::new(Registry::crates_io()),
        )?;
        assert_eq!(rebuilt.attempt_history.len(), 3);
        assert_eq!(rebuilt.attempt_history[0].ended_at, at(15));
        assert_eq!(rebuilt.attempt_history[1].ended_at, at(24));
        assert_eq!(rebuilt.attempt_history[2].ended_at, at(36));

        let mut state = rebuilt.clone();
        state.packages.get_mut(a).expect("old published A").state = PackageState::Published;
        state.attempt_history[0].ended_at = at(12);
        state.attempt_history[0].max_attempts = 3;
        state.attempt_history[1].ended_at = at(22);
        let mut receipt = receipt(vec![package_receipt("c", "1.0.0", PackageState::Published)]);
        receipt.packages[0].attempts = 2;
        let mut report = reconciliation_report(c);
        report.records[0].operator_action = ReconciliationOperatorAction::RetryAllowed;
        report.records[0].outcome = absent;
        report.records.push(report.records[0].clone());

        verify_finalization_consistency(&events_path, &state, &receipt, Some(&report))?;
        verify_unfinished_consistency(&events_path, &state, Some(&report))?;
        assert_eq!(state.attempt_history[0].ended_at, at(12));
        assert_eq!(state.attempt_history[1].ended_at, at(22));
        assert!(std::fs::read(&events_path)?.starts_with(&before));

        for (row, ended_at) in [(0, at(9)), (0, at(14)), (1, at(25)), (2, at(35))] {
            let mut tampered = state.clone();
            tampered.attempt_history[row].ended_at = ended_at;
            let error =
                verify_finalization_consistency(&events_path, &tampered, &receipt, Some(&report))
                    .expect_err("contradictory historical bounds or modern time must refuse");
            assert!(
                error.to_string().contains("attempt_history drift"),
                "{error:#}"
            );
        }
        let mut wrong_identity = state.clone();
        wrong_identity.attempt_history[0].started_at = at(11);
        let error = verify_unfinished_consistency(&events_path, &wrong_identity, Some(&report))
            .expect_err("legacy tolerance must match the exact starting event");
        assert!(
            error.to_string().contains("attempt_history drift"),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    #[serial_test::serial]
    fn legacy_timing_refuses_unproven_attempt_origin_or_output() -> Result<()> {
        let t0 = Timestamp::now();
        let at = |s| t0 + SignedDuration::from_secs(s);
        let old = "demo@1.0.0";
        let event = |s, package: &str, event_type| PublishEvent {
            timestamp: at(s),
            package: package.into(),
            event_type,
        };
        let attempt = |max_attempts| EventType::PackageAttempted {
            attempt: 1,
            max_attempts,
            command: "cargo publish".into(),
        };
        let output = || EventType::PackageOutput {
            stdout_tail: String::new(),
            stderr_tail: String::new(),
        };
        let published = || EventType::PackagePublished { duration_ms: 10 };

        for (name, prefix, middle, tail) in [
            (
                "omitted ceiling after modern attempt",
                Some(event(1, "modern@1.0.0", attempt(1))),
                None,
                vec![],
            ),
            (
                "omitted ceiling after modern checkpoint",
                Some(event(1, "modern@1.0.0", EventType::PackageUploaded)),
                None,
                vec![],
            ),
            (
                "duplicate attempt identity",
                None,
                None,
                vec![event(6, old, attempt(1))],
            ),
            (
                "duplicate Cargo output",
                None,
                Some(event(4, old, output())),
                vec![],
            ),
            (
                "output after outcome",
                None,
                None,
                vec![event(6, old, output())],
            ),
            (
                "orphan output after an execution boundary",
                None,
                None,
                vec![
                    event(
                        6,
                        "all",
                        EventType::ExecutionFinished {
                            result: ExecutionResult::Success,
                        },
                    ),
                    event(7, "all", EventType::ExecutionStarted),
                    event(8, old, output()),
                ],
            ),
            (
                "outcome belonging to another execution",
                None,
                Some(event(4, "all", EventType::ExecutionStarted)),
                vec![],
            ),
            ("missing Cargo output", None, None, vec![]),
        ] {
            let td = tempdir()?;
            let mut events = vec![plan_created_event()];
            events.extend(prefix);
            events.push(event(2, old, attempt(0)));
            if name != "missing Cargo output" {
                events.push(event(3, old, output()));
            }
            events.extend(middle);
            events.push(event(5, old, published()));
            events.extend(tail);
            write_events(td.path(), events);
            let path = td.path().join(EVENTS_FILE);
            let mut state =
                rebuild_state_from_events(&path, StateRebuildOptions::new(Registry::crates_io()))?;
            let baseline = verify_unfinished_consistency(&path, &state, None);
            if name == "duplicate attempt identity" {
                // Replay can reproduce a reset counter exactly. The duplicate
                // itself is invalid even before the timing mutation below.
                let error = baseline.expect_err(name);
                assert!(
                    error.to_string().contains("attempt count drift"),
                    "{error:#}"
                );
            } else {
                baseline?;
            }
            let original = state
                .attempt_history
                .iter_mut()
                .find(|detail| detail.package == "demo" && detail.started_at == at(2))
                .expect("original demo attempt");
            assert_eq!(original.ended_at, at(5));
            original.ended_at = at(3);
            let error = verify_unfinished_consistency(&path, &state, None).expect_err(name);
            assert!(
                error.to_string().contains("attempt_history drift"),
                "{name}: {error:#}"
            );
        }
        Ok(())
    }

    #[test]
    #[serial_test::serial]
    fn legacy_still_unknown_requires_the_old_cargo_failure_event() -> Result<()> {
        let t0 = Timestamp::now();
        let package = "demo@1.0.0";
        let event = |offset, event_type| PublishEvent {
            timestamp: t0 + SignedDuration::from_secs(offset),
            package: package.into(),
            event_type,
        };
        let cargo_message = "ambiguous Cargo exit";
        let registry_message = "registry could not confirm visibility";
        let outcome = ReconciliationOutcome::StillUnknown {
            attempts: 1,
            elapsed_ms: 10,
            reason: registry_message.into(),
        };
        let mut report = reconciliation_report(package);
        report.records[0].outcome = outcome.clone();
        report.records[0].operator_action = ReconciliationOperatorAction::OperatorActionRequired;

        for has_failure in [true, false] {
            let td = tempdir()?;
            let mut events = vec![
                plan_created_event(),
                event(
                    1,
                    EventType::PackageAttempted {
                        attempt: 1,
                        max_attempts: 0,
                        command: "cargo publish".into(),
                    },
                ),
                event(
                    3,
                    EventType::PackageOutput {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                    },
                ),
            ];
            if has_failure {
                events.push(event(
                    4,
                    EventType::PackageFailed {
                        class: ErrorClass::Ambiguous,
                        message: cargo_message.into(),
                    },
                ));
            }
            events.extend([
                event(
                    5,
                    EventType::PublishReconciling {
                        method: shipper_types::ReadinessMethod::Api,
                    },
                ),
                event(
                    6,
                    EventType::PublishReconciled {
                        outcome: outcome.clone(),
                    },
                ),
            ]);
            write_events(td.path(), events);
            let path = td.path().join(EVENTS_FILE);
            let mut state =
                rebuild_state_from_events(&path, StateRebuildOptions::new(Registry::crates_io()))?;
            let actual = &mut state.attempt_history[0];
            assert_eq!(actual.ended_at, t0 + SignedDuration::from_secs(6));
            assert_eq!(actual.error_class, Some(ErrorClass::Ambiguous));
            assert_eq!(
                actual.redacted_message.as_deref(),
                Some(if has_failure {
                    cargo_message
                } else {
                    registry_message
                })
            );
            actual.ended_at = t0 + SignedDuration::from_secs(2);
            let result = verify_unfinished_consistency(&path, &state, Some(&report));
            if has_failure {
                result?;
            } else {
                let error = result.expect_err("no evidence of the original Cargo failure");
                assert!(
                    error.to_string().contains("attempt_history drift"),
                    "{error:#}"
                );
            }
        }
        Ok(())
    }

    #[test]
    #[serial_test::serial]
    fn terminal_resume_skip_cannot_hide_a_recorded_attempt_count() -> Result<()> {
        let td = tempdir()?;
        let path = events_path(td.path());
        let key = "a@1.0.0";
        let event = |event_type| PublishEvent {
            timestamp: Timestamp::now(),
            event_type,
            package: key.to_owned(),
        };
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                event(EventType::PackageAttempted {
                    attempt: 1,
                    max_attempts: 3,
                    command: "cargo publish".into(),
                }),
                published_event("a", "1.0.0"),
                event(EventType::ExecutionStarted),
                event(EventType::PackageSkipped {
                    reason: "resume: state already published".into(),
                }),
            ],
        );
        let mut state =
            rebuild_state_from_events(&path, StateRebuildOptions::new(Registry::crates_io()))?;
        state
            .packages
            .get_mut(key)
            .context("published package")?
            .state = PackageState::Published;
        let mut receipt = receipt(vec![package_receipt("a", "1.0.0", PackageState::Published)]);
        verify_finalization_consistency(&path, &state, &receipt, None)?;
        for count in [0, 8] {
            state
                .packages
                .get_mut(key)
                .context("published package")?
                .attempts = count;
            receipt.packages[0].attempts = count;
            for result in [
                verify_unfinished_consistency(&path, &state, None),
                verify_finalization_consistency(&path, &state, &receipt, None),
            ] {
                let error = result.expect_err("the numbered attempt survives a trusted skip");
                assert!(
                    error.to_string().contains("a@1.0.0 attempt count drift"),
                    "{error:#}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn terminal_resume_skip_requires_exact_matching_reason_at_equal_counts() {
        for reason in [
            "resume: state already published",
            "resume: state already skipped",
            "resume: state already bogus",
            "already published",
            "other",
        ] {
            let td = tempdir().expect("tempdir");
            let path = td.path().join(EVENTS_FILE);
            let mut state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
            state.packages.get_mut("a@1.0.0").unwrap().attempts = 0;
            write_events(
                td.path(),
                vec![
                    plan_created_event(),
                    PublishEvent {
                        timestamp: Timestamp::now(),
                        event_type: EventType::PackageSkipped {
                            reason: reason.to_owned(),
                        },
                        package: "a@1.0.0".to_owned(),
                    },
                ],
            );
            let mut package = package_receipt("a", "1.0.0", PackageState::Published);
            package.attempts = 0;
            let log = EventLog::read_from_file(&path).expect("journal");
            assert_eq!(
                verify_retained_attempt_counts(&path, &state, &log).is_ok(),
                reason == "resume: state already published",
                "{reason}"
            );
            for receipt in [receipt(vec![package]), receipt(vec![])] {
                let accepted = verify_finalization_consistency(&path, &state, &receipt, None);
                assert_eq!(
                    accepted.is_ok(),
                    reason == "resume: state already published",
                    "{reason}: {accepted:?}"
                );
            }
        }
    }

    #[test]
    fn drift_finalization_accepts_trusted_resume_published_skip_projection() {
        let td = tempdir().expect("tempdir");
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PackageSkipped {
                        reason: "resume: state already published".to_string(),
                    },
                    package: "a@1.0.0".to_string(),
                },
            ],
        );
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        let receipt = receipt(vec![]);

        verify_finalization_consistency(&td.path().join(EVENTS_FILE), &state, &receipt, None)
            .expect("trusted resume skip should not force receipt drift");
    }

    #[test]
    fn drift_finalization_requires_reconciliation_report_for_reconciled_events() {
        let td = tempdir().expect("tempdir");
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: Timestamp::now(),
                    event_type: EventType::PublishReconciled {
                        outcome: shipper_types::ReconciliationOutcome::Published {
                            attempts: 1,
                            elapsed_ms: 10,
                        },
                    },
                    package: "a@1.0.0".to_string(),
                },
            ],
        );
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        let receipt = receipt(vec![package_receipt("a", "1.0.0", PackageState::Published)]);

        let err =
            verify_finalization_consistency(&td.path().join(EVENTS_FILE), &state, &receipt, None)
                .expect_err("missing reconciliation report should fail finalization");

        assert!(
            err.to_string()
                .contains("reconciliation.json was not produced"),
            "{err:#}"
        );
    }

    #[test]
    fn drift_finalization_rejects_attempt_history_mismatch() {
        let td = tempdir().expect("tempdir");
        let now = Timestamp::now();
        write_events(
            td.path(),
            vec![
                plan_created_event(),
                PublishEvent {
                    timestamp: now,
                    event_type: EventType::PackageAttempted {
                        attempt: 1,
                        command: "cargo publish".to_string(),
                        max_attempts: 2,
                    },
                    package: "demo@1.0.0".to_string(),
                },
                PublishEvent {
                    timestamp: now,
                    event_type: EventType::PackageFailed {
                        class: ErrorClass::Retryable,
                        message: "retryable failure".to_string(),
                    },
                    package: "demo@1.0.0".to_string(),
                },
                PublishEvent {
                    timestamp: now,
                    event_type: EventType::RetryScheduled {
                        attempt: 1,
                        max_attempts: 2,
                        delay_ms: 500,
                        next_attempt_at: now,
                        reason: ErrorClass::Retryable,
                        message: "retry again".to_string(),
                    },
                    package: "demo@1.0.0".to_string(),
                },
                PublishEvent {
                    timestamp: now,
                    event_type: EventType::PackageAttempted {
                        attempt: 2,
                        command: "cargo publish".to_string(),
                        max_attempts: 2,
                    },
                    package: "demo@1.0.0".to_string(),
                },
                PublishEvent {
                    timestamp: now,
                    event_type: EventType::PackageUploaded,
                    package: "demo@1.0.0".to_string(),
                },
                PublishEvent {
                    timestamp: now,
                    event_type: EventType::PackagePublished { duration_ms: 10 },
                    package: "demo@1.0.0".to_string(),
                },
            ],
        );

        let events_path = td.path().join(EVENTS_FILE);
        let rebuilt = rebuild_state_from_events(
            &events_path,
            StateRebuildOptions::new(Registry::crates_io()),
        )
        .expect("rebuild");
        let mut state = rebuilt.clone();
        state
            .attempt_history
            .push(attempt_detail("demo", "1.0.0", 2, now));

        let receipt = receipt(vec![package_receipt(
            "demo",
            "1.0.0",
            PackageState::Published,
        )]);
        let err = verify_finalization_consistency(&events_path, &state, &receipt, None)
            .expect_err("attempt history mismatch should fail");

        assert!(err.to_string().contains("attempt_history drift"), "{err:#}");
    }

    #[test]
    fn drift_finalization_rejects_receipt_state_mismatch() {
        let td = tempdir().expect("tempdir");
        write_events(
            td.path(),
            vec![plan_created_event(), published_event("a", "1.0.0")],
        );
        let state = make_state(vec![pkg_progress("a", "1.0.0", PackageState::Published)]);
        let receipt = receipt(vec![package_receipt(
            "a",
            "1.0.0",
            PackageState::Skipped {
                reason: "manual mismatch".to_string(),
            },
        )]);

        let err =
            verify_finalization_consistency(&td.path().join(EVENTS_FILE), &state, &receipt, None)
                .expect_err("receipt/state drift should fail finalization");

        assert!(
            err.to_string()
                .contains("receipt drift: receipt says skipped; state.json says published"),
            "{err:#}"
        );
    }

    #[test]
    fn empty_state_and_empty_events_are_consistent() {
        let td = tempdir().expect("tempdir");
        // No events file written at all â€” read_from_file treats missing as empty.
        let state = make_state(vec![]);

        let drift = verify_events_state_consistency(&td.path().join(EVENTS_FILE), &state)
            .expect("check runs");
        assert!(drift.is_consistent());
    }

    #[test]
    fn ignores_non_published_packages() {
        // Packages in Failed/Skipped/Pending state shouldn't be checked.
        let td = tempdir().expect("tempdir");
        write_events(td.path(), vec![published_event("a", "1.0.0")]);

        let state = make_state(vec![
            pkg_progress("a", "1.0.0", PackageState::Published),
            pkg_progress(
                "b",
                "2.0.0",
                PackageState::Failed {
                    class: shipper_types::ErrorClass::Permanent,
                    message: "nope".to_string(),
                },
            ),
            pkg_progress(
                "c",
                "3.0.0",
                PackageState::Skipped {
                    reason: "already published".to_string(),
                },
            ),
            pkg_progress("d", "4.0.0", PackageState::Pending),
        ]);

        let drift = verify_events_state_consistency(&td.path().join(EVENTS_FILE), &state)
            .expect("check runs");
        assert!(
            drift.is_consistent(),
            "non-published states should not count"
        );
    }

    #[test]
    fn format_summary_consistent() {
        let drift = StateEventDrift::default();
        let s = format_drift_summary(&drift);
        assert!(s.contains("consistent"));
    }

    #[test]
    fn format_summary_mentions_both_sides() {
        let drift = StateEventDrift {
            in_events_only: vec!["a@1.0.0".to_string()],
            in_state_only: vec!["b@2.0.0".to_string()],
        };
        let s = format_drift_summary(&drift);
        assert!(s.contains("drift detected"));
        assert!(s.contains("a@1.0.0"));
        assert!(s.contains("b@2.0.0"));
    }

    // --- additional format_drift_summary edge cases ---

    #[test]
    fn format_summary_in_events_only_omits_state_section() {
        // When only events_only has entries, only that line should appear.
        let drift = StateEventDrift {
            in_events_only: vec!["a@1.0.0".to_string(), "b@2.0.0".to_string()],
            in_state_only: vec![],
        };
        let s = format_drift_summary(&drift);
        assert!(s.contains("drift detected"));
        assert!(s.contains("published in events.jsonl but NOT in state.json (2)"));
        assert!(s.contains("a@1.0.0, b@2.0.0"));
        // The state-only section MUST be suppressed when empty.
        assert!(
            !s.contains("marked published in state.json"),
            "state-only section must be omitted; got: {s}"
        );
    }

    #[test]
    fn format_summary_in_state_only_omits_events_section() {
        let drift = StateEventDrift {
            in_events_only: vec![],
            in_state_only: vec!["c@3.0.0".to_string()],
        };
        let s = format_drift_summary(&drift);
        assert!(s.contains("drift detected"));
        assert!(s.contains("marked published in state.json but NO event (1)"));
        assert!(s.contains("c@3.0.0"));
        // The events-only section MUST be suppressed when empty.
        assert!(
            !s.contains("published in events.jsonl but NOT in state.json"),
            "events-only section must be omitted; got: {s}"
        );
    }

    #[test]
    fn format_summary_lists_counts_and_joined_names() {
        // Three names on each side; count and join formatting should match.
        let drift = StateEventDrift {
            in_events_only: vec!["a@1".to_string(), "b@2".to_string(), "c@3".to_string()],
            in_state_only: vec!["x@1".to_string(), "y@2".to_string()],
        };
        let s = format_drift_summary(&drift);
        // Counts.
        assert!(s.contains("events.jsonl but NOT in state.json (3)"));
        assert!(s.contains("marked published in state.json but NO event (2)"));
        // Comma-space joining.
        assert!(s.contains("a@1, b@2, c@3"));
        assert!(s.contains("x@1, y@2"));
        // Authoritative-source breadcrumb is always present in the header.
        assert!(s.contains("events.jsonl is authoritative"));
    }

    #[test]
    fn format_summary_consistent_is_single_line() {
        // The "all good" branch should stay compact: no header, no bullets.
        let s = format_drift_summary(&StateEventDrift::default());
        assert!(s.contains("consistent"));
        assert!(s.contains("events.jsonl"));
        assert!(s.contains("state.json"));
        assert!(!s.contains('\n'));
    }
}

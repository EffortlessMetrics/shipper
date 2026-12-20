//! Durable, read-only status adapter over authoritative local evidence.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::output::outcome::{ActionKind, OperatorAction};
use shipper_core::cli_bridge::{
    RunLiveness, RunObservation, acknowledged_upload_keys, controlled_stop_evidence_consistent,
    has_latest_still_unknown, observe_run, resume_evidence_permits_advice,
    unfinished_evidence_consistent,
};
use shipper_core::state::consistency::{verify_finalization_consistency, verify_plan_completion};
use shipper_core::state::events::{EVENTS_FILE, EventLog, events_path};
use shipper_core::state::execution_state::{
    RECEIPT_FILE, RECONCILIATION_FILE, STATE_FILE, load_receipt, load_receipt_encrypted,
    load_state, load_state_encrypted, reconciliation_path,
};
use shipper_core::types::{
    ErrorClass, ExecutionResult, ExecutionState, PackageState, Receipt, ReconciliationReport,
    Registry, ReleasePlan,
};

const SCHEMA_VERSION: &str = "shipper.status.durable.v1";

#[derive(Debug, Serialize)]
pub(crate) struct DurableStatusReport {
    schema_version: &'static str,
    workspace_root: String,
    state_dir: String,
    outcome: DurableOperatorOutcome,
}

#[derive(Debug, Clone, Serialize)]
struct DurableOperatorOutcome {
    status: DurableStatus,
    publication_performed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_result: Option<ExecutionResult>,
    safe_to_resume: SafeResumePosture,
    next_action: OperatorAction,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    evidence: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum DurableStatus {
    NoEvidence,
    Terminal,
    Interrupted,
    Ambiguous,
    IdentityMismatch,
    Live,
    Unknown,
    EvidenceDisagreement,
}

impl DurableStatus {
    fn human_label(self) -> &'static str {
        match self {
            Self::NoEvidence => "no durable evidence",
            Self::Terminal => "terminal",
            Self::Interrupted => "interrupted",
            Self::Ambiguous => "ambiguous",
            Self::IdentityMismatch => "identity mismatch",
            Self::Live => "live",
            Self::Unknown => "unknown or possibly interrupted",
            Self::EvidenceDisagreement => "evidence disagreement",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct SafeResumePosture {
    value: Option<bool>,
    reason: String,
}

struct EvidencePacket {
    observation: RunObservation,
    state: Option<ExecutionState>,
    receipt: Option<Receipt>,
    reconciliation: Option<ReconciliationReport>,
    finalization_consistent: Option<bool>,
    unfinished_consistent: Option<bool>,
    resume_evidence_permits_advice: Option<bool>,
    acknowledged: BTreeSet<String>,
    encrypted: bool,
    controlled_stop_consistent: Option<bool>,
    cleanup_incomplete: bool,
    evidence: Vec<String>,
}

pub(crate) fn run(
    plan: &ReleasePlan,
    workspace_root: &Path,
    configured_state_dir: &Path,
    resolved_state_dir: &Path,
    encryption: &shipper_core::encryption::EncryptionConfig,
    format: &str,
) -> Result<()> {
    let packet = load_evidence(
        plan,
        resolved_state_dir,
        workspace_root,
        configured_state_dir,
        encryption,
    )?;
    let outcome = classify(plan, configured_state_dir, packet);
    let report = DurableStatusReport {
        schema_version: SCHEMA_VERSION,
        workspace_root: workspace_root.display().to_string(),
        state_dir: configured_state_dir.display().to_string(),
        outcome,
    };
    crate::stdout_report("durable status", |out| write_report(out, &report, format))
}

fn load_evidence(
    plan: &ReleasePlan,
    resolved_state_dir: &Path,
    workspace_root: &Path,
    configured_state_dir: &Path,
    encryption: &shipper_core::encryption::EncryptionConfig,
) -> Result<EvidencePacket> {
    let observation = observe_run(resolved_state_dir, Some(workspace_root)).with_context(|| {
        format!(
            "failed to observe durable run at {}",
            resolved_state_dir.display()
        )
    })?;
    let (state, receipt) = if encryption.enabled {
        // The legacy loader accepts plaintext too. A parse failure alone
        // cannot distinguish a different key from damaged or invalid JSON.
        let unreadable = |file: &str| {
            anyhow::anyhow!(
                "cannot read {} with encryption enabled. Check file access and the original passphrase, preserve the files and compare them with the retained copy",
                resolved_state_dir.join(file).display()
            )
        };
        (
            load_state_encrypted(resolved_state_dir, encryption)
                .map_err(|_| unreadable(STATE_FILE))?,
            load_receipt_encrypted(resolved_state_dir, encryption)
                .map_err(|_| unreadable(RECEIPT_FILE))?,
        )
    } else {
        (
            load_state(resolved_state_dir)?,
            load_receipt(resolved_state_dir)?,
        )
    };
    let reconciliation = load_reconciliation(resolved_state_dir)?;
    // The hold can precede a failed projection save, and rehearsal holds have
    // no normal publish projection. Read the entire retained event authority.
    let retained_events = EventLog::read_from_file(&events_path(resolved_state_dir))?;
    let cleanup_incomplete = crate::has_cleanup_hold(retained_events.all_events(), state.as_ref());
    let finalization_consistent = match (&state, &receipt) {
        (Some(state), Some(receipt)) => Some(
            verify_finalization_consistency(
                &events_path(resolved_state_dir),
                state,
                receipt,
                reconciliation.as_ref(),
            )
            .is_ok(),
        ),
        _ => None,
    };
    let unfinished_consistent = match (&state, &receipt) {
        _ if cleanup_incomplete => None,
        (Some(state), None) => Some(unfinished_evidence_consistent(
            &events_path(resolved_state_dir),
            state,
            reconciliation.as_ref(),
        )?),
        _ => None,
    };
    let controlled_stop_consistent = match (&state, &receipt) {
        _ if cleanup_incomplete => None,
        (Some(state), None) => Some(controlled_stop_evidence_consistent(
            &events_path(resolved_state_dir),
            state,
            reconciliation.as_ref(),
        )?),
        _ => None,
    };
    let acknowledged = state
        .as_ref()
        .map(|s| acknowledged_upload_keys(s, &retained_events))
        .unwrap_or_default();
    let resume_evidence_permits_advice = match state.as_ref() {
        Some(state) if !cleanup_incomplete => Some(resume_evidence_permits_advice(
            plan,
            resolved_state_dir,
            state,
            &retained_events,
            reconciliation.as_ref(),
            &observation,
        )),
        _ => None,
    };
    let evidence = [
        (events_path(resolved_state_dir), EVENTS_FILE),
        (resolved_state_dir.join(STATE_FILE), STATE_FILE),
        (resolved_state_dir.join(RECEIPT_FILE), RECEIPT_FILE),
        (reconciliation_path(resolved_state_dir), RECONCILIATION_FILE),
    ]
    .into_iter()
    .filter(|(resolved, _)| resolved.exists())
    .map(|(_, file)| configured_state_dir.join(file).display().to_string())
    .collect();

    Ok(EvidencePacket {
        observation,
        state,
        receipt,
        reconciliation,
        finalization_consistent,
        unfinished_consistent,
        resume_evidence_permits_advice,
        acknowledged,
        encrypted: encryption.enabled,
        controlled_stop_consistent,
        cleanup_incomplete,
        evidence,
    })
}

fn load_reconciliation(state_dir: &Path) -> Result<Option<ReconciliationReport>> {
    let path = reconciliation_path(state_dir);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read reconciliation report {}", path.display()))?;
    serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse reconciliation report {}", path.display()))
        .map(Some)
}

fn classify(
    plan: &ReleasePlan,
    configured_state_dir: &Path,
    packet: EvidencePacket,
) -> DurableOperatorOutcome {
    let plan_id = observation_plan_id(&packet.observation).map(str::to_owned);
    if contains_cleanup_hold(&packet) {
        return outcome(
            DurableStatus::Interrupted,
            plan_id,
            observation_result(&packet.observation).cloned(),
            unsafe_safety(crate::CLEANUP_INCOMPLETE_REASON),
            crate::cleanup_incomplete_action(),
            packet.evidence,
        );
    }
    if is_no_evidence(&packet) {
        return outcome(
            DurableStatus::NoEvidence,
            None,
            None,
            unknown_safety("no durable run evidence exists"),
            OperatorAction::posture(
                ActionKind::Status,
                "no durable run exists to interpret; run plan or inspect the configured state directory",
            ),
            packet.evidence,
        );
    }

    if identities_disagree(plan, &packet) {
        return outcome(
            DurableStatus::IdentityMismatch,
            plan_id,
            observation_result(&packet.observation).cloned(),
            unsafe_safety("source, plan, registry, or durable evidence identity does not match"),
            OperatorAction::posture(
                ActionKind::StopAndInvestigate,
                "durable evidence identity differs from the current workspace plan or registry; do not resume",
            ),
            packet.evidence,
        );
    }

    let observation = packet.observation.clone();
    match observation {
        RunObservation::NoEvidence => outcome(
            DurableStatus::EvidenceDisagreement,
            None,
            None,
            unsafe_safety(
                "state, receipt, or reconciliation exists without authoritative run events",
            ),
            investigate_action(),
            packet.evidence,
        ),
        RunObservation::Finished { plan_id, result } => {
            if let (Some(state), Some(receipt)) = (&packet.state, &packet.receipt)
                && verify_plan_completion(plan, state, receipt).is_err()
            {
                return disagreement(plan_id, Some(result), packet.evidence);
            }
            classify_finished(plan_id, &result, configured_state_dir, packet)
        }
        RunObservation::Stopped {
            plan_id, liveness, ..
        } => classify_controlled_stop(plan_id, liveness, configured_state_dir, packet),
        RunObservation::Unfinished { plan_id, liveness } => {
            classify_unfinished(plan_id, liveness, configured_state_dir, packet)
        }
    }
}

fn classify_controlled_stop(
    plan_id: Option<String>,
    liveness: Option<RunLiveness>,
    configured_state_dir: &Path,
    packet: EvidencePacket,
) -> DurableOperatorOutcome {
    if packet.receipt.is_some()
        || packet.state.is_none()
        || packet.controlled_stop_consistent != Some(true)
    {
        return disagreement(plan_id, None, packet.evidence);
    }
    match liveness {
        Some(RunLiveness::Live) => {
            return outcome(
                DurableStatus::Live,
                plan_id,
                None,
                unsafe_safety("the exact local publisher process identity is still live"),
                OperatorAction::posture(
                    ActionKind::Status,
                    "the exact publisher identity is live; continue read-only observation and do not resume",
                ),
                packet.evidence,
            );
        }
        Some(RunLiveness::Unknown(_)) => {
            return outcome(
                DurableStatus::Unknown,
                plan_id,
                None,
                unknown_safety(
                    "controlled-stop marker exists but lock liveness remains inconclusive",
                ),
                OperatorAction::posture(
                    ActionKind::InspectEvents,
                    "inspect the marker and lock evidence; do not resume while liveness is inconclusive",
                ),
                packet.evidence,
            );
        }
        None | Some(RunLiveness::NotLive) => {}
    }
    let Some(state) = packet.state.as_ref() else {
        return disagreement(plan_id, None, packet.evidence);
    };
    if contains_ambiguity(&packet) {
        return ambiguous(plan_id, None, packet.evidence);
    }
    let Some(posture) = checked_posture(state, &packet) else {
        return disagreement(plan_id, None, packet.evidence);
    };
    let (safe_to_resume, next_action) = action_for_posture(posture, configured_state_dir, false);
    outcome(
        DurableStatus::Interrupted,
        plan_id,
        None,
        safe_to_resume,
        next_action,
        packet.evidence,
    )
}

fn classify_finished(
    plan_id: Option<String>,
    result: &ExecutionResult,
    configured_state_dir: &Path,
    packet: EvidencePacket,
) -> DurableOperatorOutcome {
    let (Some(state), Some(receipt)) = (packet.state.as_ref(), packet.receipt.as_ref()) else {
        return disagreement(plan_id, Some(result.clone()), packet.evidence);
    };
    if receipt.execution_result != *result || packet.finalization_consistent != Some(true) {
        return disagreement(plan_id, Some(result.clone()), packet.evidence);
    }
    if contains_ambiguity(&packet) {
        return ambiguous(plan_id, Some(result.clone()), packet.evidence);
    }

    let Some(posture) = checked_posture(state, &packet) else {
        return disagreement(plan_id, Some(result.clone()), packet.evidence);
    };
    let (safe_to_resume, next_action) = action_for_posture(posture, configured_state_dir, true);
    outcome(
        DurableStatus::Terminal,
        plan_id,
        Some(result.clone()),
        safe_to_resume,
        next_action,
        packet.evidence,
    )
}

fn classify_unfinished(
    plan_id: Option<String>,
    liveness: RunLiveness,
    configured_state_dir: &Path,
    packet: EvidencePacket,
) -> DurableOperatorOutcome {
    if packet.receipt.is_some()
        || packet.state.is_none()
        || packet.unfinished_consistent != Some(true)
    {
        return disagreement(plan_id, None, packet.evidence);
    }
    if contains_ambiguity(&packet) {
        return ambiguous(plan_id, None, packet.evidence);
    }
    match liveness {
        RunLiveness::Live => outcome(
            DurableStatus::Live,
            plan_id,
            None,
            unsafe_safety("the exact local publisher process identity is still live"),
            OperatorAction::posture(
                ActionKind::Status,
                "the exact publisher identity is live; continue read-only observation and do not resume",
            ),
            packet.evidence,
        ),
        RunLiveness::Unknown(_) => outcome(
            DurableStatus::Unknown,
            plan_id,
            None,
            unknown_safety(
                "liveness cannot be established from the available authoritative evidence",
            ),
            OperatorAction::posture(
                ActionKind::InspectEvents,
                "the run may still be active or interrupted; inspect events and do not manufacture a resume command",
            ),
            packet.evidence,
        ),
        RunLiveness::NotLive => {
            let Some(state) = packet.state.as_ref() else {
                return disagreement(plan_id, None, packet.evidence);
            };
            let Some(posture) = checked_posture(state, &packet) else {
                return disagreement(plan_id, None, packet.evidence);
            };
            let (safe_to_resume, next_action) =
                action_for_posture(posture, configured_state_dir, false);
            outcome(
                DurableStatus::Interrupted,
                plan_id,
                None,
                safe_to_resume,
                next_action,
                packet.evidence,
            )
        }
    }
}

#[derive(Clone, Copy)]
enum PackagePosture {
    CleanupIncomplete,
    InspectionOnly,
    Ambiguous,
    PermanentBlocker,
    Resumable,
    Complete,
    Disagreement,
}

// A single acknowledged upload must never vouch for the rest of the packet.
// All paths to Resume require the same full admission evidence.
fn checked_posture(state: &ExecutionState, packet: &EvidencePacket) -> Option<PackagePosture> {
    let posture = package_posture(
        state
            .packages
            .iter()
            .map(|(key, progress)| (&progress.state, packet.acknowledged.contains(key))),
    );
    if matches!(posture, PackagePosture::Resumable)
        && packet.resume_evidence_permits_advice != Some(true)
    {
        return None;
    }
    if matches!(posture, PackagePosture::Resumable) && packet.encrypted {
        return Some(PackagePosture::InspectionOnly);
    }
    Some(posture)
}

fn package_posture<'a>(states: impl Iterator<Item = (&'a PackageState, bool)>) -> PackagePosture {
    let mut saw_state = false;
    let mut resumable = false;
    let mut permanent = false;
    let mut ambiguous = false;
    for (state, acknowledged) in states {
        saw_state = true;
        match state {
            PackageState::CleanupIncomplete { .. } => return PackagePosture::CleanupIncomplete,
            PackageState::Uploaded
            | PackageState::Failed {
                class: ErrorClass::Ambiguous,
                ..
            } if acknowledged => resumable = true,
            PackageState::Ambiguous { .. }
            | PackageState::Uploaded
            | PackageState::Failed {
                class: ErrorClass::Ambiguous,
                ..
            } => ambiguous = true,
            PackageState::Failed {
                class: ErrorClass::Permanent,
                ..
            } => permanent = true,
            PackageState::Pending
            | PackageState::Failed {
                class: ErrorClass::Retryable,
                ..
            } => resumable = true,
            PackageState::Published | PackageState::Skipped { .. } => {}
        }
    }
    if ambiguous {
        PackagePosture::Ambiguous
    } else if permanent {
        PackagePosture::PermanentBlocker
    } else if resumable {
        PackagePosture::Resumable
    } else if saw_state {
        PackagePosture::Complete
    } else {
        PackagePosture::Disagreement
    }
}

fn action_for_posture(
    posture: PackagePosture,
    _configured_state_dir: &Path,
    terminal: bool,
) -> (SafeResumePosture, OperatorAction) {
    match posture {
        PackagePosture::CleanupIncomplete => (
            unsafe_safety(crate::CLEANUP_INCOMPLETE_REASON),
            crate::cleanup_incomplete_action(),
        ),
        PackagePosture::Ambiguous => (
            unsafe_safety("registry truth remains unknown for at least one package"),
            OperatorAction::posture(
                ActionKind::Reconcile,
                "inspect reconciliation and event evidence before resuming",
            ),
        ),
        PackagePosture::PermanentBlocker => (
            unsafe_safety("a permanent package failure must be resolved before resume"),
            OperatorAction::posture(
                ActionKind::ResolveBlockers,
                "resolve the permanent failure recorded in durable state before resuming",
            ),
        ),
        PackagePosture::InspectionOnly => (
            unsafe_safety("encrypted execution evidence supports inspection only"),
            OperatorAction::posture(
                ActionKind::StopAndInvestigate,
                "preserve the encrypted evidence and use a release workflow that meets your encryption requirements",
            ),
        ),
        PackagePosture::Resumable => (
            SafeResumePosture {
                value: Some(true),
                reason:
                    "durable evidence supports resuming pending work, retries or verification of accepted uploads"
                        .to_string(),
            },
            OperatorAction::posture(
                ActionKind::Resume,
                "resume is safe, but durable status omits a command because the complete manifest, config, registry, and state-directory invocation context is not encoded",
            ),
        ),
        PackagePosture::Complete if terminal => (
            unsafe_safety("the run is complete; there is no unfinished work to resume"),
            OperatorAction::posture(
                ActionKind::NoneComplete,
                "the authoritative terminal evidence is coherent; retain its receipt and events",
            ),
        ),
        PackagePosture::Complete | PackagePosture::Disagreement => (
            unsafe_safety("package state does not prove unfinished resumable work"),
            investigate_action(),
        ),
    }
}

fn contains_cleanup_hold(packet: &EvidencePacket) -> bool {
    packet.cleanup_incomplete
        || crate::has_cleanup_hold(&[], packet.state.as_ref())
        || packet.receipt.as_ref().is_some_and(|receipt| {
            receipt
                .packages
                .iter()
                .any(|package| matches!(package.state, PackageState::CleanupIncomplete { .. }))
        })
}

fn contains_ambiguity(packet: &EvidencePacket) -> bool {
    let state_ambiguous = packet.state.as_ref().is_some_and(|state| {
        state.packages.iter().any(|(key, package)| {
            unresolved_upload(&package.state, packet.acknowledged.contains(key))
        })
    });
    let receipt_ambiguous = packet.receipt.as_ref().is_some_and(|receipt| {
        receipt.packages.iter().any(|package| {
            unresolved_upload(
                &package.state,
                packet
                    .acknowledged
                    .contains(&format!("{}@{}", package.name, package.version)),
            )
        })
    });
    state_ambiguous
        || receipt_ambiguous
        || packet
            .reconciliation
            .as_ref()
            .is_some_and(has_latest_still_unknown)
}

fn unresolved_upload(state: &PackageState, acknowledged: bool) -> bool {
    match state {
        PackageState::Ambiguous { .. } => true,
        PackageState::Uploaded
        | PackageState::Failed {
            class: ErrorClass::Ambiguous,
            ..
        } => !acknowledged,
        _ => false,
    }
}

fn identities_disagree(plan: &ReleasePlan, packet: &EvidencePacket) -> bool {
    let event_plan = observation_plan_id(&packet.observation);
    let plan_ids = [
        event_plan,
        packet.state.as_ref().map(|state| state.plan_id.as_str()),
        packet
            .receipt
            .as_ref()
            .map(|receipt| receipt.plan_id.as_str()),
        packet
            .reconciliation
            .as_ref()
            .map(|report| report.plan_id.as_str()),
    ];
    if plan_ids
        .into_iter()
        .flatten()
        .any(|identity| identity != plan.plan_id)
    {
        return true;
    }
    [
        packet.state.as_ref().map(|state| &state.registry),
        packet.receipt.as_ref().map(|receipt| &receipt.registry),
        packet
            .reconciliation
            .as_ref()
            .map(|report| &report.registry),
    ]
    .into_iter()
    .flatten()
    .any(|registry| !same_registry(registry, &plan.registry))
}

fn same_registry(left: &Registry, right: &Registry) -> bool {
    use shipper_core::registry::{RegistryPolicy, ValidatedRegistry};

    if left.name != right.name || left.api_base != right.api_base {
        return false;
    }
    if left.index_base == right.index_base {
        return true;
    }
    // Catalog and single-target plans can encode the same crates.io
    // index explicitly or implicitly. Compare validated URLs offline.
    let validated =
        |target: &Registry| ValidatedRegistry::new(target.clone(), RegistryPolicy::secure());
    matches!((validated(left), validated(right)), (Ok(a), Ok(b)) if a.index_base() == b.index_base())
}

fn is_no_evidence(packet: &EvidencePacket) -> bool {
    matches!(packet.observation, RunObservation::NoEvidence)
        && packet.state.is_none()
        && packet.receipt.is_none()
        && packet.reconciliation.is_none()
}

fn observation_plan_id(observation: &RunObservation) -> Option<&str> {
    match observation {
        RunObservation::NoEvidence => None,
        RunObservation::Unfinished { plan_id, .. }
        | RunObservation::Finished { plan_id, .. }
        | RunObservation::Stopped { plan_id, .. } => plan_id.as_deref(),
    }
}

fn observation_result(observation: &RunObservation) -> Option<&ExecutionResult> {
    match observation {
        RunObservation::Finished { result, .. } => Some(result),
        RunObservation::NoEvidence
        | RunObservation::Unfinished { .. }
        | RunObservation::Stopped { .. } => None,
    }
}

fn outcome(
    status: DurableStatus,
    plan_id: Option<String>,
    execution_result: Option<ExecutionResult>,
    safe_to_resume: SafeResumePosture,
    next_action: OperatorAction,
    evidence: Vec<String>,
) -> DurableOperatorOutcome {
    DurableOperatorOutcome {
        status,
        publication_performed: false,
        plan_id,
        execution_result,
        safe_to_resume,
        next_action,
        evidence,
    }
}

fn disagreement(
    plan_id: Option<String>,
    result: Option<ExecutionResult>,
    evidence: Vec<String>,
) -> DurableOperatorOutcome {
    outcome(
        DurableStatus::EvidenceDisagreement,
        plan_id,
        result,
        unsafe_safety("authoritative events disagree with state or receipt evidence"),
        investigate_action(),
        evidence,
    )
}

fn ambiguous(
    plan_id: Option<String>,
    result: Option<ExecutionResult>,
    evidence: Vec<String>,
) -> DurableOperatorOutcome {
    outcome(
        DurableStatus::Ambiguous,
        plan_id,
        result,
        unsafe_safety("registry truth remains unknown for at least one package"),
        OperatorAction::posture(
            ActionKind::Reconcile,
            "inspect reconciliation and event evidence before any publish or resume attempt",
        ),
        evidence,
    )
}

fn investigate_action() -> OperatorAction {
    OperatorAction::posture(
        ActionKind::StopAndInvestigate,
        "events are authoritative; inspect retained events, state, and receipt evidence before acting",
    )
}

fn unsafe_safety(reason: impl Into<String>) -> SafeResumePosture {
    SafeResumePosture {
        value: Some(false),
        reason: reason.into(),
    }
}

fn unknown_safety(reason: impl Into<String>) -> SafeResumePosture {
    SafeResumePosture {
        value: None,
        reason: reason.into(),
    }
}

fn write_report(
    out: &mut impl std::io::Write,
    report: &DurableStatusReport,
    format: &str,
) -> Result<()> {
    if format == "json" {
        let json =
            serde_json::to_string_pretty(report).context("serialize durable status report")?;
        writeln!(out, "{json}")?;
        return Ok(());
    }

    writeln!(
        out,
        "Durable result: {}",
        report.outcome.status.human_label()
    )?;
    writeln!(out, "Publication performed: no")?;
    if let Some(plan_id) = &report.outcome.plan_id {
        writeln!(out, "Plan ID: {plan_id}")?;
    }
    if let Some(result) = &report.outcome.execution_result {
        writeln!(out, "Execution result: {}", execution_result_label(result))?;
    }
    let safety = match report.outcome.safe_to_resume.value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    };
    writeln!(
        out,
        "Safe to resume: {safety} — {}",
        report.outcome.safe_to_resume.reason
    )?;
    match report.outcome.next_action.command_line() {
        Some(command) => writeln!(
            out,
            "Next: {command} — {}",
            report.outcome.next_action.reason
        )?,
        None => writeln!(out, "Next: {}", report.outcome.next_action.reason)?,
    }
    if report.outcome.evidence.is_empty() {
        writeln!(out, "Evidence: none")?;
    } else {
        writeln!(out, "Evidence: {}", report.outcome.evidence.join(", "))?;
    }
    Ok(())
}

fn execution_result_label(result: &ExecutionResult) -> &'static str {
    match result {
        ExecutionResult::Success => "success",
        ExecutionResult::PartialFailure => "partial_failure",
        ExecutionResult::CompleteFailure => "complete_failure",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use anyhow::{Result, ensure};
    use shipper_core::cli_bridge::UnknownLivenessReason;
    use shipper_core::types::{
        EnvironmentFingerprint, EventType, PackageEvidence, PackageProgress, PackageReceipt,
        PlannedPackage, PublishEvent, ReconciliationOperatorAction, ReconciliationOutcome,
        ReconciliationRecord, ReconciliationTrigger,
    };
    use shipper_types::Timestamp;

    use super::*;

    fn registry() -> Registry {
        Registry {
            name: "fixture".into(),
            api_base: "https://registry.invalid".into(),
            index_base: None,
        }
    }

    #[test]
    fn durable_status_matches_the_effective_public_index_only() {
        let explicit = Registry::crates_io();
        let implicit = Registry {
            index_base: None,
            ..explicit.clone()
        };
        assert!(same_registry(&implicit, &explicit));
        assert!(same_registry(&explicit, &implicit));
        for different in [
            Registry {
                name: "other".into(),
                ..explicit.clone()
            },
            Registry {
                api_base: "https://crates.io/other".into(),
                ..explicit.clone()
            },
            Registry {
                index_base: Some("https://index.crates.io/other".into()),
                ..explicit.clone()
            },
            Registry {
                index_base: Some("https://other.invalid".into()),
                ..explicit
            },
        ] {
            assert!(!same_registry(&implicit, &different));
        }
    }

    fn plan() -> ReleasePlan {
        ReleasePlan {
            plan_version: "shipper.plan.v1".into(),
            plan_id: "plan-a".into(),
            created_at: Timestamp::now(),
            registry: registry(),
            packages: vec![PlannedPackage {
                name: "demo".into(),
                version: "0.1.0".into(),
                manifest_path: "demo/Cargo.toml".into(),
                regime: None,
            }],
            dependencies: BTreeMap::new(),
        }
    }

    fn state(package_state: PackageState) -> ExecutionState {
        let now = Timestamp::now();
        ExecutionState {
            state_version: "shipper.state.v1".into(),
            plan_id: "plan-a".into(),
            registry: registry(),
            created_at: now,
            updated_at: now,
            attempt_history: Vec::new(),
            packages: BTreeMap::from([(
                "demo@0.1.0".into(),
                PackageProgress {
                    name: "demo".into(),
                    version: "0.1.0".into(),
                    attempts: 1,
                    state: package_state,
                    last_updated_at: now,
                },
            )]),
        }
    }

    fn receipt(result: ExecutionResult, package_state: PackageState) -> Receipt {
        let now = Timestamp::now();
        Receipt {
            receipt_version: "shipper.receipt.v2".into(),
            plan_id: "plan-a".into(),
            registry: registry(),
            started_at: now,
            finished_at: now,
            packages: vec![PackageReceipt {
                name: "demo".into(),
                version: "0.1.0".into(),
                attempts: 1,
                state: package_state,
                started_at: now,
                finished_at: now,
                duration_ms: 0,
                evidence: PackageEvidence {
                    attempts: Vec::new(),
                    readiness_checks: Vec::new(),
                },
                compromised_at: None,
                compromised_by: None,
                superseded_by: None,
            }],
            event_log_path: PathBuf::from(".operator-state/events.jsonl"),
            git_context: None,
            environment: EnvironmentFingerprint {
                shipper_version: "test".into(),
                cargo_version: None,
                rust_version: None,
                os: "test".into(),
                arch: "test".into(),
            },
            auth_evidence: None,
            execution_result: result,
        }
    }

    fn packet(observation: RunObservation, package_state: Option<PackageState>) -> EvidencePacket {
        EvidencePacket {
            observation,
            state: package_state.map(state),
            receipt: None,
            reconciliation: None,
            finalization_consistent: None,
            unfinished_consistent: Some(true),
            resume_evidence_permits_advice: Some(true),
            acknowledged: BTreeSet::new(),
            encrypted: false,
            controlled_stop_consistent: None,
            cleanup_incomplete: false,
            evidence: vec![".operator-state/events.jsonl".into()],
        }
    }

    fn assert_posture(
        outcome: &DurableOperatorOutcome,
        status: DurableStatus,
        safety: Option<bool>,
        action: ActionKind,
        command_expected: bool,
    ) -> Result<()> {
        ensure!(outcome.status == status, "unexpected status");
        ensure!(outcome.safe_to_resume.value == safety, "unexpected safety");
        ensure!(outcome.next_action.kind == action, "unexpected action");
        ensure!(
            outcome.next_action.command.is_empty() != command_expected,
            "unexpected command presence"
        );
        ensure!(!outcome.publication_performed, "status must be read-only");
        Ok(())
    }

    #[test]
    fn durable_upload_advice_requires_positive_package_specific_evidence() -> Result<()> {
        let key = "demo@0.1.0";
        let upload = state(PackageState::Uploaded);
        let attempted = |attempt, max_attempts| EventType::PackageAttempted {
            attempt,
            max_attempts,
            command: "cargo publish".into(),
        };
        let output = EventType::PackageOutput {
            stdout_tail: "uploaded".into(),
            stderr_tail: String::new(),
        };
        let started = EventType::ReadinessStarted {
            method: shipper_core::types::ReadinessMethod::Api,
        };
        let failure = EventType::PackageFailed {
            class: ErrorClass::Ambiguous,
            message: "visibility".into(),
        };
        let failed = state(PackageState::Failed {
            class: ErrorClass::Ambiguous,
            message: "visibility".into(),
        });
        let log = |package: &str, events: Vec<EventType>| {
            let mut log = EventLog::new();
            for event_type in events {
                log.record(PublishEvent {
                    timestamp: Timestamp::now(),
                    package: package.into(),
                    event_type,
                });
            }
            log
        };
        for events in [
            vec![],
            vec![attempted(1, 0)],
            vec![attempted(2, 0), output.clone()],
            vec![attempted(2, 0), output.clone(), started.clone()],
            vec![attempted(1, 3), output.clone(), started.clone()],
            vec![
                attempted(1, 3),
                EventType::PackageNotLaunched {
                    attempt: 1,
                    message: "no process".into(),
                },
            ],
            vec![
                attempted(1, 3),
                EventType::PackageUploadUnconfirmed {
                    class: ErrorClass::Ambiguous,
                    message: "unknown".into(),
                },
            ],
        ] {
            ensure!(acknowledged_upload_keys(&upload, &log(key, events)).is_empty());
        }
        for wrong in ["other@0.1.0", "demo@0.2.0"] {
            ensure!(
                acknowledged_upload_keys(&upload, &log(wrong, vec![EventType::PackageUploaded]))
                    .is_empty()
            );
        }
        for number in [1, 2] {
            let mut events = vec![attempted(number, 0), output.clone(), started.clone()];
            ensure!(
                acknowledged_upload_keys(&upload, &log(key, events.clone())).contains(key)
                    == (number == 1)
            );
            events.push(failure.clone());
            ensure!(
                acknowledged_upload_keys(&failed, &log(key, events)).contains(key) == (number == 1)
            );
        }
        let legacy = log(key, vec![attempted(1, 0), output]);
        ensure!(acknowledged_upload_keys(&upload, &legacy).contains(key));
        let dir = tempfile::tempdir()?;
        let path = events_path(dir.path());
        legacy.write_to_file(&path)?;
        // An executor-compatible v0.4 save before ReadinessStarted still
        // cannot pass the stricter status reader without matching replay.
        ensure!(!unfinished_evidence_consistent(&path, &upload, None)?);
        Ok(())
    }

    #[test]
    fn durable_advice_checks_the_entire_packet_before_resume() -> Result<()> {
        let plan = plan();
        let configured = Path::new(".operator-state");
        for finished in [false, true] {
            for admission in [None, Some(false), Some(true)] {
                let mut evidence = packet(
                    if finished {
                        RunObservation::Finished {
                            plan_id: Some(plan.plan_id.clone()),
                            result: ExecutionResult::PartialFailure,
                        }
                    } else {
                        RunObservation::Unfinished {
                            plan_id: Some(plan.plan_id.clone()),
                            liveness: RunLiveness::NotLive,
                        }
                    },
                    Some(PackageState::Uploaded),
                );
                evidence.acknowledged.insert("demo@0.1.0".into());
                evidence.resume_evidence_permits_advice = admission;
                if finished {
                    evidence.receipt = Some(receipt(
                        ExecutionResult::PartialFailure,
                        PackageState::Uploaded,
                    ));
                    evidence.finalization_consistent = Some(true);
                }
                let can_resume = admission == Some(true);
                assert_posture(
                    &classify(&plan, configured, evidence),
                    if !can_resume {
                        DurableStatus::EvidenceDisagreement
                    } else if finished {
                        DurableStatus::Terminal
                    } else {
                        DurableStatus::Interrupted
                    },
                    Some(can_resume),
                    if can_resume {
                        ActionKind::Resume
                    } else {
                        ActionKind::StopAndInvestigate
                    },
                    false,
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn durable_advice_checks_retained_membership_and_identity() -> Result<()> {
        let plan = plan();
        let directory = tempfile::tempdir()?;
        let observation = RunObservation::Unfinished {
            plan_id: Some(plan.plan_id.clone()),
            liveness: RunLiveness::NotLive,
        };
        let permits = |state: &ExecutionState| {
            resume_evidence_permits_advice(
                &plan,
                directory.path(),
                state,
                &EventLog::new(),
                None,
                &observation,
            )
        };
        let key = "demo@0.1.0";
        let mut retained = state(PackageState::Pending);
        let mut prior = retained.packages[key].clone();
        prior.name = "old".into();
        let old = "old@0.1.0";
        for terminal in [
            PackageState::Published,
            PackageState::Skipped {
                reason: "already published".into(),
            },
        ] {
            prior.state = terminal;
            retained.packages.insert(old.into(), prior.clone());
            ensure!(permits(&retained), "a matching terminal omission is valid");
        }
        retained.packages.get_mut(old).context("old row")?.version = "0.2.0".into();
        ensure!(!permits(&retained));
        retained.packages.remove(old);
        retained.packages.get_mut(key).context("plan row")?.name = "other".into();
        ensure!(!permits(&retained));
        Ok(())
    }

    #[test]
    fn durable_outcome_precedence_matrix_is_fail_closed() -> Result<()> {
        let plan = plan();
        let configured = Path::new(".operator-state");
        assert_posture(
            &classify(&plan, configured, packet(RunObservation::NoEvidence, None)),
            DurableStatus::NoEvidence,
            None,
            ActionKind::Status,
            false,
        )?;
        assert_posture(
            &classify(
                &plan,
                configured,
                packet(
                    RunObservation::Unfinished {
                        plan_id: Some("plan-a".into()),
                        liveness: RunLiveness::Unknown(UnknownLivenessReason::MissingLock),
                    },
                    Some(PackageState::Pending),
                ),
            ),
            DurableStatus::Unknown,
            None,
            ActionKind::InspectEvents,
            false,
        )?;
        let mut controlled = packet(
            RunObservation::Stopped {
                plan_id: Some("plan-a".into()),
                reason: shipper_types::ControlledStopReason::NotPublishedRetryBudgetExhausted,
                package: "demo@0.1.0".into(),
                liveness: None,
            },
            Some(PackageState::Failed {
                class: ErrorClass::Retryable,
                message: "registry confirmed absence".into(),
            }),
        );
        controlled.controlled_stop_consistent = Some(true);
        assert_posture(
            &classify(&plan, configured, controlled),
            DurableStatus::Interrupted,
            Some(true),
            ActionKind::Resume,
            false,
        )?;
        for (liveness, expected_status, expected_safety, expected_action) in [
            (
                RunLiveness::Live,
                DurableStatus::Live,
                Some(false),
                ActionKind::Status,
            ),
            (
                RunLiveness::Unknown(UnknownLivenessReason::CorruptLock),
                DurableStatus::Unknown,
                None,
                ActionKind::InspectEvents,
            ),
        ] {
            let mut blocked = packet(
                RunObservation::Stopped {
                    plan_id: Some("plan-a".into()),
                    reason: shipper_types::ControlledStopReason::NotPublishedRetryBudgetExhausted,
                    package: "demo@0.1.0".into(),
                    liveness: Some(liveness),
                },
                Some(PackageState::Failed {
                    class: ErrorClass::Retryable,
                    message: "registry confirmed absence".into(),
                }),
            );
            blocked.controlled_stop_consistent = Some(true);
            assert_posture(
                &classify(&plan, configured, blocked),
                expected_status,
                expected_safety,
                expected_action,
                false,
            )?;
        }
        let mut stale_ambiguous = packet(
            RunObservation::Unfinished {
                plan_id: Some("plan-a".into()),
                liveness: RunLiveness::NotLive,
            },
            Some(PackageState::Uploaded),
        );
        stale_ambiguous.unfinished_consistent = Some(false);
        assert_posture(
            &classify(&plan, configured, stale_ambiguous),
            DurableStatus::EvidenceDisagreement,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;
        assert_posture(
            &classify(
                &plan,
                configured,
                packet(
                    RunObservation::Unfinished {
                        plan_id: Some("plan-a".into()),
                        liveness: RunLiveness::Live,
                    },
                    Some(PackageState::Pending),
                ),
            ),
            DurableStatus::Live,
            Some(false),
            ActionKind::Status,
            false,
        )?;
        let interrupted = classify(
            &plan,
            configured,
            packet(
                RunObservation::Unfinished {
                    plan_id: Some("plan-a".into()),
                    liveness: RunLiveness::NotLive,
                },
                Some(PackageState::Pending),
            ),
        );
        assert_posture(
            &interrupted,
            DurableStatus::Interrupted,
            Some(true),
            ActionKind::Resume,
            false,
        )?;
        ensure!(interrupted.next_action.command.is_empty());
        assert_posture(
            &classify(
                &plan,
                configured,
                packet(
                    RunObservation::Unfinished {
                        plan_id: Some("plan-a".into()),
                        liveness: RunLiveness::NotLive,
                    },
                    Some(PackageState::Uploaded),
                ),
            ),
            DurableStatus::Ambiguous,
            Some(false),
            ActionKind::Reconcile,
            false,
        )?;
        assert_posture(
            &classify(
                &plan,
                configured,
                packet(
                    RunObservation::Unfinished {
                        plan_id: Some("plan-a".into()),
                        liveness: RunLiveness::NotLive,
                    },
                    Some(PackageState::Failed {
                        class: ErrorClass::Permanent,
                        message: "blocked".into(),
                    }),
                ),
            ),
            DurableStatus::Interrupted,
            Some(false),
            ActionKind::ResolveBlockers,
            false,
        )?;
        assert_posture(
            &classify(
                &ReleasePlan {
                    plan_id: "other".into(),
                    ..plan.clone()
                },
                configured,
                packet(
                    RunObservation::Unfinished {
                        plan_id: Some("plan-a".into()),
                        liveness: RunLiveness::NotLive,
                    },
                    Some(PackageState::Pending),
                ),
            ),
            DurableStatus::IdentityMismatch,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;
        assert_posture(
            &classify(
                &plan,
                configured,
                EvidencePacket {
                    observation: RunObservation::NoEvidence,
                    state: Some(state(PackageState::Pending)),
                    receipt: None,
                    reconciliation: None,
                    finalization_consistent: None,
                    unfinished_consistent: None,
                    resume_evidence_permits_advice: None,
                    acknowledged: BTreeSet::new(),
                    encrypted: false,
                    controlled_stop_consistent: None,
                    cleanup_incomplete: false,
                    evidence: vec![".operator-state/state.json".into()],
                },
            ),
            DurableStatus::EvidenceDisagreement,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;
        assert_posture(
            &classify(
                &plan,
                configured,
                EvidencePacket {
                    observation: RunObservation::NoEvidence,
                    state: Some(state(PackageState::Uploaded)),
                    receipt: None,
                    reconciliation: None,
                    finalization_consistent: None,
                    unfinished_consistent: None,
                    resume_evidence_permits_advice: None,
                    acknowledged: BTreeSet::new(),
                    encrypted: false,
                    controlled_stop_consistent: None,
                    cleanup_incomplete: false,
                    evidence: vec![".operator-state/state.json".into()],
                },
            ),
            DurableStatus::EvidenceDisagreement,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;
        Ok(())
    }

    #[test]
    fn terminal_requires_matching_completed_receipt_and_consistency() -> Result<()> {
        let plan = plan();
        let configured = Path::new(".operator-state");
        let mut coherent = packet(
            RunObservation::Finished {
                plan_id: Some("plan-a".into()),
                result: ExecutionResult::Success,
            },
            Some(PackageState::Published),
        );
        coherent.receipt = Some(receipt(ExecutionResult::Success, PackageState::Published));
        coherent.finalization_consistent = Some(true);
        assert_posture(
            &classify(&plan, configured, coherent),
            DurableStatus::Terminal,
            Some(false),
            ActionKind::NoneComplete,
            false,
        )?;

        let mut inconsistent = packet(
            RunObservation::Finished {
                plan_id: Some("plan-a".into()),
                result: ExecutionResult::Success,
            },
            Some(PackageState::Published),
        );
        inconsistent.receipt = Some(receipt(
            ExecutionResult::CompleteFailure,
            PackageState::Published,
        ));
        inconsistent.finalization_consistent = Some(false);
        assert_posture(
            &classify(&plan, configured, inconsistent),
            DurableStatus::EvidenceDisagreement,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;

        let terminal_without_receipt = packet(
            RunObservation::Finished {
                plan_id: Some("plan-a".into()),
                result: ExecutionResult::PartialFailure,
            },
            Some(PackageState::Uploaded),
        );
        assert_posture(
            &classify(&plan, configured, terminal_without_receipt),
            DurableStatus::EvidenceDisagreement,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;
        Ok(())
    }

    #[test]
    fn terminal_rejects_completed_demo_evidence_outside_current_plan() -> Result<()> {
        let coherent_plan = plan();
        let empty_plan = ReleasePlan {
            packages: Vec::new(),
            ..coherent_plan.clone()
        };
        let different_package_plan = ReleasePlan {
            packages: vec![PlannedPackage {
                name: "other".into(),
                version: "0.1.0".into(),
                manifest_path: "other/Cargo.toml".into(),
                regime: None,
            }],
            ..coherent_plan
        };

        for (case, mismatched_plan) in [
            ("empty plan", empty_plan),
            ("different-package plan", different_package_plan),
        ] {
            let mut completed = packet(
                RunObservation::Finished {
                    plan_id: Some("plan-a".into()),
                    result: ExecutionResult::Success,
                },
                Some(PackageState::Published),
            );
            completed.receipt = Some(receipt(ExecutionResult::Success, PackageState::Published));
            completed.finalization_consistent = Some(true);
            assert_posture(
                &classify(&mismatched_plan, Path::new(".operator-state"), completed),
                DurableStatus::EvidenceDisagreement,
                Some(false),
                ActionKind::StopAndInvestigate,
                false,
            )
            .with_context(|| format!("completed demo evidence must reject {case}"))?;
        }
        Ok(())
    }

    #[test]
    #[serial_test::serial]
    fn durable_ambiguity_tracks_the_last_appended_outcome_per_crate_version() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = events_path(directory.path());
        let mut evidence = packet(
            RunObservation::Unfinished {
                plan_id: Some("plan-a".into()),
                liveness: RunLiveness::NotLive,
            },
            Some(PackageState::Pending),
        );
        let unknown = ReconciliationOutcome::StillUnknown {
            attempts: 1,
            elapsed_ms: 1,
            reason: "registry unavailable".into(),
        };
        let absent = ReconciliationOutcome::NotPublished {
            attempts: 1,
            elapsed_ms: 1,
        };
        // A clock adjustment can make later appends look older. Journal
        // order still decides the current outcome of each version.
        for (key, outcome, unresolved, seconds) in [
            ("demo@0.1.0", unknown.clone(), true, 5),
            ("demo@0.2.0", absent.clone(), true, 4),
            ("other@0.1.0", absent.clone(), true, 3),
            ("demo@0.1.0", absent, false, 2),
            ("demo@0.1.0", unknown, true, 1),
        ] {
            let mut batch = EventLog::new();
            batch.record(PublishEvent {
                timestamp: shipper_types::Timestamp::from_second(seconds)
                    .context("fixture time")?,
                package: key.into(),
                event_type: EventType::PublishReconciled { outcome },
            });
            batch.write_to_file(&path)?;
            evidence.reconciliation =
                shipper_core::state::reconciliation::write_report_from_events(
                    directory.path(),
                    "plan-a",
                    &registry(),
                    &path,
                )?;
            for posture in [PackageState::Pending, PackageState::Uploaded] {
                evidence.acknowledged.clear();
                if posture == PackageState::Uploaded {
                    evidence.acknowledged.insert("demo@0.1.0".into());
                }
                evidence.state = Some(state(posture));
                ensure!(
                    contains_ambiguity(&evidence) == unresolved,
                    "{key}: expected unresolved={unresolved}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn cleanup_incomplete_durable_posture_overrides_historical_registry_advice() -> Result<()> {
        let hold = PackageState::CleanupIncomplete {
            message: "owned process cleanup could not be confirmed".into(),
        };
        for states in [
            vec![PackageState::Uploaded, hold.clone()],
            vec![hold.clone(), PackageState::Uploaded],
        ] {
            ensure!(matches!(
                package_posture(states.iter().map(|s| (s, false))),
                PackagePosture::CleanupIncomplete
            ));
        }
        for observed in [None, Some(PackageState::Pending), Some(hold.clone())] {
            for outcome in [
                ReconciliationOutcome::NotPublished {
                    attempts: 1,
                    elapsed_ms: 1,
                },
                ReconciliationOutcome::StillUnknown {
                    attempts: 1,
                    elapsed_ms: 1,
                    reason: "historical unknown".into(),
                },
            ] {
                let mut packet = packet(
                    RunObservation::Unfinished {
                        plan_id: Some("plan-a".into()),
                        liveness: RunLiveness::Unknown(UnknownLivenessReason::MissingLock),
                    },
                    observed.clone(),
                );
                // Also covers the event-first, stale or missing projection.
                packet.cleanup_incomplete =
                    !matches!(observed, Some(PackageState::CleanupIncomplete { .. }));
                packet.unfinished_consistent = Some(false);
                packet.reconciliation = Some(ReconciliationReport {
                    schema_version: "shipper.reconciliation.v1".into(),
                    plan_id: "plan-a".into(),
                    registry: registry(),
                    generated_at: Timestamp::now(),
                    evidence_sources: Vec::new(),
                    records: vec![ReconciliationRecord {
                        package: "demo@0.1.0".into(),
                        name: "demo".into(),
                        version: "0.1.0".into(),
                        trigger: ReconciliationTrigger::CargoAmbiguousExit,
                        method: None,
                        cargo_exit_class: Some(ErrorClass::Ambiguous),
                        operator_action: if matches!(
                            outcome,
                            ReconciliationOutcome::NotPublished { .. }
                        ) {
                            ReconciliationOperatorAction::RetryAllowed
                        } else {
                            ReconciliationOperatorAction::OperatorActionRequired
                        },
                        outcome,
                    }],
                });
                let classified = classify(&plan(), Path::new(".operator-state"), packet);
                assert_posture(
                    &classified,
                    DurableStatus::Interrupted,
                    Some(false),
                    ActionKind::StopAndInvestigate,
                    false,
                )?;
                ensure!(classified.safe_to_resume.reason.contains("cleanup"));
                let json = serde_json::to_value(classified)?;
                ensure!(json["safe_to_resume"]["value"] == false);
                ensure!(json["next_action"].get("command").is_none());
            }
        }

        let mut retained_receipt = packet(RunObservation::NoEvidence, None);
        retained_receipt.receipt = Some(receipt(ExecutionResult::CompleteFailure, hold));
        assert_posture(
            &classify(&plan(), Path::new(".operator-state"), retained_receipt),
            DurableStatus::Interrupted,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;
        Ok(())
    }

    #[test]
    #[serial_test::serial]
    fn cleanup_incomplete_rehearsal_event_without_projection_is_not_no_evidence() -> Result<()> {
        let td = tempfile::tempdir()?;
        let state_dir = td.path().join(".operator-state");
        let mut log = EventLog::new();
        log.record(PublishEvent {
            timestamp: Timestamp::now(),
            package: "retained-outside-plan@0.1.0".into(),
            event_type: EventType::PackageCleanupIncomplete {
                message: "rehearsal process cleanup could not be confirmed".into(),
            },
        });
        log.write_to_file(&events_path(&state_dir))?;
        let before = fs::read(events_path(&state_dir))?;
        let evidence = load_evidence(
            &plan(),
            &state_dir,
            td.path(),
            Path::new(".operator-state"),
            &shipper_core::encryption::EncryptionConfig::default(),
        )?;
        ensure!(evidence.state.is_none());
        ensure!(evidence.cleanup_incomplete);
        assert_posture(
            &classify(&plan(), Path::new(".operator-state"), evidence),
            DurableStatus::Interrupted,
            Some(false),
            ActionKind::StopAndInvestigate,
            false,
        )?;
        ensure!(fs::read(events_path(&state_dir))? == before);
        ensure!(!state_dir.join(STATE_FILE).exists());
        Ok(())
    }
}

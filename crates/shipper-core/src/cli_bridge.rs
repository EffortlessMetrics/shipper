//! Unsupported bridge for the separately packaged CLI adapter.
//! Rehearsal execution explicitly forwards to the engine and can upload.

use std::path::Path;

use anyhow::Result;

use crate::types::{
    ControlledStopReason, ExecutionResult, ExecutionState, PlannedWorkspace, ReconciliationReport,
    ReleasePlan, ReleaseSpec, RuntimeOptions,
};

/// Refuse missing batch evidence before the first target runs. Success
/// grants no authority. Admission repeats the check under the target lock.
pub fn precheck_rehearsal_target(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    reporter: &mut dyn crate::engine::Reporter,
) -> Result<()> {
    precheck_batch_target(ws, opts, state_dir, reporter).map(drop)
}

/// Return whether the batch already observed publication state here. In
/// that case a later target must require existing state during admission.
pub fn precheck_batch_target(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    reporter: &mut dyn crate::engine::Reporter,
) -> Result<bool> {
    crate::engine::precheck_rehearsal_target(ws, opts, state_dir, reporter)
}

/// Identify refusal by the configured rehearsal check.
pub fn is_rehearsal_gate_error(error: &anyhow::Error) -> bool {
    error.is::<crate::engine::RehearsalGateError>()
}

/// Decode recorded fields with the same legacy execution-result rules as
/// durable status. Archive inspection cannot synthesize missing environment
/// fields from local tools or run the v1 migration.
pub fn decode_retained_receipt(bytes: &[u8]) -> serde_json::Result<crate::types::Receipt> {
    crate::state::execution_state::decode_receipt(bytes)
}

/// Workspace metadata captured before the CLI resolves workspace configuration.
///
/// Registry-dependent filtering and plan identity are computed only after the
/// caller supplies the effective target. Multiple targets share this snapshot
/// rather than rerunning Cargo or relabeling a plan for another registry.
pub struct PlanningWorkspace {
    metadata: cargo_metadata::Metadata,
}

/// Ask Cargo for its workspace root without resolving dependencies or using
/// the network. Used to check the workspace's encryption policy before full
/// planning metadata can update the lockfile or fetch dependencies.
pub fn discover_workspace_root(manifest_path: &Path) -> Result<std::path::PathBuf> {
    crate::ops::cargo::discover_workspace_root(manifest_path)
}

impl PlanningWorkspace {
    pub fn load(manifest_path: &Path) -> Result<Self> {
        Ok(Self {
            metadata: crate::ops::cargo::load_metadata(manifest_path)?,
        })
    }

    pub fn workspace_root(&self) -> &Path {
        self.metadata.workspace_root.as_std_path()
    }

    pub fn build_plan(&self, spec: &ReleaseSpec) -> Result<PlannedWorkspace> {
        crate::plan::build_plan_from_metadata(spec, &self.metadata)
    }

    /// Rehearse a plan built from this snapshot. Check a requested install
    /// against its Cargo targets before the engine uploads to staging.
    pub fn run_rehearsal(
        &self,
        ws: &PlannedWorkspace,
        opts: &RuntimeOptions,
        reporter: &mut dyn crate::engine::Reporter,
    ) -> Result<crate::engine::RehearsalOutcome> {
        crate::engine::run_rehearsal_with_metadata(ws, opts, reporter, Some(&self.metadata))
    }
}

/// Apply the engine's resume-selection guard before any selected target runs.
/// The engine also retains this check for direct publish/resume callers.
pub fn validate_resume_target(ws: &PlannedWorkspace, opts: &RuntimeOptions) -> Result<()> {
    crate::engine::validate_resume_target(ws, opts)
}

/// Only a clean initial precheck can justify first-run guidance on resume.
pub fn is_empty_resume(error: &anyhow::Error) -> bool {
    error.is::<crate::engine::NoResumeEvidence>()
}

/// Why unfinished evidence could not prove whether its publisher is alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownLivenessReason {
    MissingLock,
    CorruptLock,
    CrossHost,
    LegacyLock,
    MissingPlanIdentity,
    PlanMismatch,
    ProcessIdentityMismatch,
    ProcessProbeUnavailable,
}

/// Fail-closed liveness classification for an unfinished run segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunLiveness {
    Live,
    NotLive,
    Unknown(UnknownLivenessReason),
}

/// Current durable run segment. Finished segments cannot carry liveness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunObservation {
    NoEvidence,
    Unfinished {
        plan_id: Option<String>,
        liveness: RunLiveness,
    },
    Stopped {
        plan_id: Option<String>,
        reason: ControlledStopReason,
        package: String,
        /// `None` means the lock is absent after an authoritative controlled
        /// stop. Present lock evidence retains the normal fail-closed probe.
        liveness: Option<RunLiveness>,
    },
    Finished {
        plan_id: Option<String>,
        result: ExecutionResult,
    },
}

/// Check for unresolved ambiguity in an already verified history. Only the
/// last reconciliation per package version describes its current outcome.
pub fn has_latest_still_unknown(report: &ReconciliationReport) -> bool {
    crate::state::consistency::has_latest_still_unknown(report)
}

/// Detect retryable NotPublished posture without treating it as authorization.
pub fn has_not_published_retryable_posture(
    state: &ExecutionState,
    reconciliation: Option<&ReconciliationReport>,
) -> bool {
    crate::state::consistency::has_not_published_retryable_posture(state, reconciliation)
}

/// A missing directory is distinct from an unresolved path to a run.
pub fn state_directory_exists(path: &Path) -> Result<bool> {
    crate::state::execution_state::state_directory_exists(path)
}

/// Distinguish an invalid retained entry without matching diagnostic text.
pub fn is_invalid_evidence_entry(error: &anyhow::Error) -> bool {
    error.is::<crate::state::execution_state::InvalidEvidenceEntry>()
}

/// Check the execution entries before deriving durable advice. Unlike archive
/// inspection, a positive recommendation must account for writer requirements.
pub fn observe_run(state_dir: &Path, workspace_root: Option<&Path>) -> Result<RunObservation> {
    crate::state::execution_state::check_publication_files(state_dir)?;
    crate::state::run_observation::observe_run(state_dir, workspace_root)
}

/// Check nonterminal state and reconciliation evidence against authoritative events.
pub fn unfinished_evidence_consistent(
    events_path: &Path,
    state: &ExecutionState,
    reconciliation: Option<&ReconciliationReport>,
) -> Result<bool> {
    Ok(
        crate::state::consistency::verify_unfinished_consistency(
            events_path,
            state,
            reconciliation,
        )
        .is_ok(),
    )
}

/// Identify retained uploads that the executor can only verify for visibility.
/// The caller must separately establish consistency, identity and liveness.
pub fn acknowledged_upload_keys(
    state: &ExecutionState,
    events: &crate::state::events::EventLog,
) -> std::collections::BTreeSet<String> {
    crate::state::upload_evidence::UploadWitness::by_package(events, state)
        .into_iter()
        .filter_map(|(key, witness)| {
            let progress = state.packages.get(key)?;
            (witness.acknowledges(progress)
                && crate::runtime::execution::pkg_key(&progress.name, &progress.version) == key)
                .then(|| key.to_owned())
        })
        .collect()
}

/// Check the engine's necessary upload-witness and controlled-stop predicates
/// before advising a new attempt. This is read-only and does not reserve a
/// writer, query a registry, or replace plan/history/liveness validation.
pub fn resume_evidence_permits_advice(
    plan: &ReleasePlan,
    state_dir: &Path,
    state: &ExecutionState,
    events: &crate::state::events::EventLog,
    reconciliation: Option<&ReconciliationReport>,
    observation: &RunObservation,
) -> bool {
    crate::engine::verify_resume_advice_evidence(
        plan,
        state_dir,
        state,
        events,
        reconciliation,
        observation,
    )
    .is_ok()
}

/// Check that a controlled-stop marker agrees with state and reconciliation.
pub fn controlled_stop_evidence_consistent(
    events_path: &Path,
    state: &ExecutionState,
    reconciliation: Option<&ReconciliationReport>,
) -> Result<bool> {
    Ok(
        crate::state::consistency::verify_controlled_stop_consistency(
            events_path,
            state,
            reconciliation,
        )
        .is_ok(),
    )
}

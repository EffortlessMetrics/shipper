//! Preserve superseded receipts under the invocation lock.
//! Historical files never authorize recovery.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::state::{consistency, events, execution_state as state};
use crate::types::{
    EventType, ExecutionResult, ExecutionState, PackageState, Receipt, ReleasePlan, RuntimeOptions,
};

pub(super) enum PriorReceipt {
    Absent(PathBuf),
    Present {
        source: PathBuf,
        bytes: Vec<u8>,
        history: Option<PathBuf>,
    },
}

// Do not run local Cargo/rustc version probes to fill a legacy fingerprint
// during admission. This view is never written back or shown to the operator.
fn decode(bytes: &[u8]) -> Option<Receipt> {
    if let Ok(receipt) = state::decode_receipt(bytes) {
        return Some(receipt);
    }
    let mut legacy = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let fields = legacy.as_object_mut()?;
    let version = fields
        .entry("receipt_version")
        .or_insert_with(|| state::MINIMUM_SUPPORTED_VERSION.into());
    if version.as_str()? != state::MINIMUM_SUPPORTED_VERSION {
        return None;
    }
    fields.entry("environment").or_insert_with(|| {
        serde_json::json!({
            "shipper_version": "", "os": "", "arch": ""
        })
    });
    serde_json::from_value(legacy).ok()
}

// Previous direct calls could append the start of a new plan without
// replacing a receipt or writing a reconciliation. Attribute each file to
// its own writer using append order, never the newest timestamp.
#[derive(Default)]
struct JournalTail<'a> {
    open_plan: Option<&'a str>,
    report_writer: Option<&'a str>,
    completed: Option<(&'a str, chrono::DateTime<chrono::Utc>, &'a ExecutionResult)>,
}

impl<'a> JournalTail<'a> {
    fn from_log(log: &'a events::EventLog) -> Self {
        let mut tail = Self::default();
        let mut start = None;
        for event in log.all_events() {
            match &event.event_type {
                EventType::ExecutionStarted => {
                    tail.open_plan = None;
                    start = Some(event.timestamp);
                }
                EventType::PlanCreated { plan_id, .. } if start.is_some() => {
                    tail.open_plan = Some(plan_id);
                    if tail.completed.is_some_and(|(plan, ..)| plan != plan_id) {
                        tail.completed = None;
                    }
                }
                EventType::PublishReconciled { .. } => tail.report_writer = tail.open_plan,
                EventType::ExecutionFinished { result } => {
                    tail.report_writer = tail.open_plan;
                    tail.completed = tail
                        .open_plan
                        .take()
                        .zip(start.take())
                        .map(|(plan, time)| (plan, time, result));
                }
                EventType::ExecutionStopped { .. } => {
                    tail.completed = None;
                    tail.open_plan = None;
                    start = None;
                }
                _ => {}
            }
        }
        if start.is_some() && tail.open_plan.is_none() {
            tail.completed = None;
        }
        tail
    }

    fn matches(&self, receipt: &Receipt) -> bool {
        self.completed.is_some_and(|(plan, start, result)| {
            plan == receipt.plan_id
                && start == receipt.started_at
                && *result == receipt.execution_result
        })
    }
}

/// Older versions kept the first plan ID in state across explicit
/// overrides. Check that any newer identity is independently confirmed
/// by the journal, before projecting it in memory for consistency checks.
pub(super) fn verify_previous_override(
    dir: &Path,
    prior: &ExecutionState,
    report: &crate::types::ReconciliationReport,
    opts: &RuntimeOptions,
    requested: &str,
    log: &events::EventLog,
) -> Result<()> {
    use crate::state::consistency;
    let tail = JournalTail::from_log(log);
    let path = events::events_path(dir);
    if tail.open_plan == Some(requested) {
        // A direct call writes a new report only on reconciliation. An
        // earlier report can survive if its writer is still the latest
        // and the complete ordered evidence still matches.
        ensure!(
            (report.plan_id == requested || report.plan_id == prior.plan_id)
                && tail.report_writer == Some(report.plan_id.as_str()),
            "cannot attribute the retained report to the open plan's history"
        );
        let mut projected = prior.clone();
        requested.clone_into(&mut projected.plan_id);
        let mut current = report.clone();
        requested.clone_into(&mut current.plan_id);
        return consistency::verify_unfinished_consistency(&path, &projected, Some(&current))
            .context("cannot verify the unfinished plan override");
    }
    if report.plan_id == prior.plan_id {
        return consistency::verify_unfinished_consistency(&path, prior, Some(report))
            .context("cannot verify the previous plan before changing it");
    }
    let source = state::receipt_path(dir);
    ensure!(
        fs::symlink_metadata(&source)?.is_file(),
        "expected a regular receipt file"
    );
    let receipt = decode(&fs::read(&source)?).context("cannot verify the prior plan override")?;
    ensure!(
        receipt.plan_id == requested && report.plan_id == requested && tail.matches(&receipt),
        "the earlier override lacks a matching finalized receipt and journal"
    );
    super::bootstrap::validate_same_registry(&prior.registry, &receipt.registry, opts)?;
    let mut projected = prior.clone();
    projected.plan_id.clone_from(&receipt.plan_id);
    consistency::verify_finalization_consistency(&path, &projected, &receipt, Some(report))
        .context("cannot verify the previous plan override")
}

impl PriorReceipt {
    pub(super) fn inspect(
        dir: &Path,
        retained: Option<&ExecutionState>,
        plan: &ReleasePlan,
        opts: &RuntimeOptions,
    ) -> Result<Self> {
        let source = state::receipt_path(dir);
        let metadata = match fs::symlink_metadata(&source) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::Absent(source)),
            result => result.context("cannot inspect the existing receipt")?,
        };
        ensure!(metadata.is_file(), "expected a regular receipt file");
        let bytes = fs::read(&source).context("cannot read the existing receipt")?;
        let receipt = decode(&bytes)
            .context("cannot read the existing receipt. Preserve and inspect it before resuming")?;
        ensure!(
            state::validate_receipt_version(&receipt.receipt_version).is_ok(),
            "cannot resume with an unsupported receipt version"
        );
        let prior = retained.context("a receipt requires retained execution state")?;
        super::bootstrap::validate_same_registry(&prior.registry, &receipt.registry, opts)?;
        let path = events::events_path(dir);
        let log = events::EventLog::read_from_file(&path)
            .context("cannot verify the prior receipt against events")?;
        ensure!(
            receipt.plan_id == prior.plan_id || JournalTail::from_log(&log).matches(&receipt),
            "the prior receipt disagrees with the retained plan"
        );
        consistency::verify_retained_receipt_counts(&path, &log, prior, &receipt)?;
        // Preserve a completed receipt through a failed skip on the same
        // plan. A direct parallel call can change the plan without writing
        // a new receipt, even when its selected packages are all terminal.
        if receipt.execution_result == ExecutionResult::Success
            && prior.plan_id == plan.plan_id
            && receipt.plan_id == plan.plan_id
            && plan.packages.iter().all(|package| {
                let key = crate::runtime::execution::pkg_key(&package.name, &package.version);
                prior.packages.get(&key).is_some_and(|p| {
                    matches!(
                        p.state,
                        PackageState::Published | PackageState::Skipped { .. }
                    )
                })
            })
        {
            return Ok(Self::Present {
                source,
                bytes,
                history: None,
            });
        }
        let digest = hex::encode(Sha256::digest(&bytes));
        let history = dir.join(format!("receipt.prior.{digest}.json"));
        ensure!(
            matches!(fs::symlink_metadata(&history), Err(error) if error.kind() == ErrorKind::NotFound),
            "cannot retain the prior receipt. Inspect the history path before resuming"
        );
        Ok(Self::Present {
            source,
            history: Some(history),
            bytes,
        })
    }

    /// No reporter callback or file check makes a subsequent rename safe
    /// against replacement. A hard link creates a new name exclusively.
    /// Never remove the active name until both names contain the exact
    /// inspected bytes. A failed link leaves the original receipt in place.
    pub(super) fn retain(self) -> Result<()> {
        let (source, bytes, history) = match self {
            Self::Absent(path) => {
                ensure!(
                    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == ErrorKind::NotFound),
                    "a receipt appeared during preparation"
                );
                return Ok(());
            }
            Self::Present {
                source,
                bytes,
                history,
            } => (source, bytes, history),
        };
        let matches = |path: &Path| -> Result<bool> {
            Ok(fs::symlink_metadata(path)?.is_file() && fs::read(path)? == bytes)
        };
        ensure!(matches(&source)?, "the receipt changed during preparation");
        let Some(history) = history else {
            return Ok(());
        };
        fs::hard_link(&source, &history)
            .context("could not retain the prior receipt without overwriting history")?;
        state::fsync_parent_dir(&history);
        ensure!(
            matches(&history)? && matches(&source)?,
            "the receipt changed while retaining history"
        );
        fs::remove_file(&source).context("failed to retire the previous receipt")?;
        state::fsync_parent_dir(&source);
        Ok(())
    }
}

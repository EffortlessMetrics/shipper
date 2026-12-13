//! Validate a prior receipt before preserving or retiring its active name.
//! Direct parallel calls in earlier releases could leave a genuine receipt
//! in place even after another invocation had advanced the retry counters.

use std::path::Path;

use anyhow::{Result, ensure};
use shipper_types::{EventType, ExecutionState, PackageState, PublishEvent, Receipt};

use super::{retained_count_predates_journal, trusted_resume_skip, verify_receipt_attempt_counts};
use crate::state::events::EventLog;
use crate::state::rebuild::{StateRebuildOptions, rebuild_state_from_prefix};

pub(crate) fn verify_retained_receipt_counts(
    path: &Path,
    log: &EventLog,
    state: &ExecutionState,
    receipt: &Receipt,
) -> Result<()> {
    let events = log.all_events();
    let mut start = None;
    let mut plan = None;
    let mut completed = false;
    let mut matched = false;
    let mut newer_start = false;
    for (index, event) in events.iter().enumerate() {
        match &event.event_type {
            EventType::ExecutionStarted => {
                start = Some(event.timestamp);
                plan = None;
                newer_start = matched;
            }
            EventType::PlanCreated { plan_id, .. } => {
                plan = Some(plan_id);
            }
            EventType::ExecutionFinished { result } => {
                completed |= start.is_some() && plan.is_some();
                if start == Some(receipt.started_at)
                    && plan == Some(&receipt.plan_id)
                    && *result == receipt.execution_result
                {
                    // A clock can repeat, and receipt.finished_at is a separate
                    // sample. Every matching history must support the counts.
                    let (prefix, later) = events.split_at(index + 1);
                    verify_prefix(path, prefix, later, state, receipt)?;
                    matched = true;
                    newer_start = false;
                }
                plan = None;
                start = None;
            }
            EventType::ExecutionStopped { .. } => {
                plan = None;
                start = None;
            }
            _ => {}
        }
    }
    // A legacy log without a complete execution header can only use the
    // retained state. Never silently fall back when an execution is present.
    ensure!(
        !completed || matched,
        "receipt attempt count has no matching execution header"
    );
    // No historical header grants an exemption by itself. A current
    // receipt must also agree with the reserved state, even on partial runs.
    if !newer_start {
        verify_receipt_attempt_counts(state, receipt)?;
    }
    Ok(())
}

fn verify_prefix(
    path: &Path,
    prefix: &[PublishEvent],
    later: &[PublishEvent],
    state: &ExecutionState,
    receipt: &Receipt,
) -> Result<()> {
    let rebuilt = rebuild_state_from_prefix(
        path,
        prefix,
        StateRebuildOptions::new(receipt.registry.clone()).with_fallback_plan_id(&receipt.plan_id),
    )?;
    for package in &receipt.packages {
        let key = format!("{}@{}", package.name, package.version);
        if let Some(row) = rebuilt.packages.get(&key) {
            ensure!(
                row.state == package.state
                    || matches!(&row.state, PackageState::Skipped { reason }
                    if trusted_resume_skip(&package.state, reason)),
                "{key} receipt attempt count has no matching historical disposition"
            );
        }
        let attempts = match rebuilt.packages.get(&key) {
            Some(progress)
                if progress.attempts == 0
                    && retained_count_predates_journal(prefix, &key, &package.state) =>
            {
                // Zero can mean that an earlier count was never recorded.
                // The already-admitted state is usable only if no subsequent
                // numbered attempt could have changed its counter.
                ensure!(
                    !later.iter().any(|event| event.package == key
                        && matches!(event.event_type, EventType::PackageAttempted { .. })),
                    "{key} receipt attempt count is unproven after a later numbered attempt"
                );
                state
                    .packages
                    .get(&key)
                    .ok_or_else(|| {
                        anyhow::anyhow!("{key} receipt attempt count has no retained state")
                    })?
                    .attempts
            }
            Some(progress) => progress.attempts,
            None if package.state == PackageState::Pending => 0,
            None => anyhow::bail!("{key} receipt attempt count has no matching package evidence"),
        };
        ensure!(
            package.attempts == attempts,
            "{key} receipt attempt count drift: receipt says {} but its history supports {attempts}",
            package.attempts
        );
    }
    Ok(())
}

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::engine::Reporter;
use crate::plan::PlannedWorkspace;
use crate::state::{
    events,
    rehearsal::{CURRENT_REHEARSAL_VERSION, RehearsalReceipt},
};
use crate::types::{EventType, RuntimeOptions};

/// Check the configured rehearsal for this plan against one snapshot.
/// Only the check under the publish reservation can authorize execution.
pub(crate) fn enforce_gate(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    log: &events::EventLog,
    reporter: &mut dyn Reporter,
) -> Result<()> {
    let requested_install = opts.rehearsal_smoke_install.as_deref();
    ensure!(
        requested_install.is_none() || (opts.rehearsal_registry.is_some() && !opts.rehearsal_skip),
        "checking a smoke-install requires a rehearsal registry and its journal. Do not combine this check with --skip-rehearsal"
    );
    let Some(rehearsal_name) = opts.rehearsal_registry.as_deref() else {
        return Ok(());
    };

    ensure!(
        !rehearsal_name.trim().is_empty(),
        "a rehearsal requirement needs a nonempty staging registry name"
    );
    if opts.rehearsal_skip {
        reporter.warn(&format!(
            "--skip-rehearsal was set. Publishing without checking a passing rehearsal against '{rehearsal_name}'."
        ));
        return Ok(());
    }

    // The historical plan hash includes the API but not the Cargo name.
    // A live selection can change the upload target without changing that
    // hash. Reject a conflicting batch before its first target can start.
    ensure!(
        ws.plan.registry.name != rehearsal_name
            && (opts.registries.len() <= 1
                || opts.registries.iter().all(|r| r.name != rehearsal_name)),
        "the rehearsal registry must differ from every live Cargo target. Check --registry, the catalog selection and Cargo's mappings"
    );
    let receipt = crate::state::rehearsal::load_rehearsal(state_dir)
        .context("failed to read rehearsal receipt while enforcing hard gate")?;

    let rehearsal_path = crate::state::rehearsal::rehearsal_path(state_dir);

    let receipt = receipt.with_context(|| {
        let install = requested_install
            .map(|name| format!(" Include --smoke-install {name}."))
            .unwrap_or_default();
        format!(
            "rehearsal is required for '{rehearsal_name}' but no rehearsal receipt was found at {}. \
             Check the journal and staging registry. For a stopped or unfinished publication, \
             preserve its directory and locate the original proof. Do not rehearse over that run. \
             A fresh rehearsal uploads real packages. Only if approved and no publication is open, \
             use `shipper rehearse` with the live configuration for '{}', the same package selection, \
             --state-dir pointing to {} and '{rehearsal_name}' as the isolated target for \
             --registries and --rehearsal-registry.{install}",
            rehearsal_path.display(),
            ws.plan.registry.name,
            state_dir.display(),
        )
    })?;
    ensure!(
        receipt.schema_version == CURRENT_REHEARSAL_VERSION,
        "unsupported rehearsal receipt schema. Preserve the receipt and check the generating Shipper version"
    );
    ensure!(
        receipt.registry == rehearsal_name,
        "rehearsal receipt is stale: it records a different rehearsal registry. Check the selected registry and evidence directory"
    );
    ensure!(
        receipt.plan_id == ws.plan.plan_id,
        "rehearsal receipt is stale: plan_id differs from the current plan {}. Check the workspace, package selection and target registry",
        ws.plan.plan_id
    );
    ensure!(
        receipt.passed,
        "rehearsal against '{rehearsal_name}' did NOT pass. Inspect the rehearsal journal and check which versions are already visible before acting"
    );
    ensure!(
        receipt.packages_published == ws.plan.packages.len()
            && receipt.packages_attempted == receipt.packages_published,
        "rehearsal receipt package counts do not match the current plan. Preserve the receipt and check the journal"
    );
    verify_latest_run(ws, log, &receipt, requested_install)?;

    reporter.info(&format!(
        "rehearsal gate: passing receipt found ({} packages against '{}', plan_id {})",
        receipt.packages_published, receipt.registry, receipt.plan_id
    ));
    Ok(())
}

/// A transferred receipt can stand alone. When its journal is present, an
/// older pass cannot overrule a later start, failure, or missing completion.
/// Use append order even when the wall clock moved backwards.
fn verify_latest_run(
    ws: &PlannedWorkspace,
    log: &events::EventLog,
    receipt: &RehearsalReceipt,
    requested_install: Option<&str>,
) -> Result<()> {
    let records = log.all_events();
    let latest = records
        .iter()
        .rposition(|event| matches!(event.event_type, EventType::RehearsalStarted { .. }));
    let mut expected = ws.plan.packages.iter();
    let mut install_started = None;
    let mut installed = None;
    let mut complete = false;
    let mismatch = "rehearsal receipt disagrees with the latest journal evidence. Preserve the files and check the staging registry before acting";
    for event in records.iter().skip(latest.unwrap_or(0)) {
        match &event.event_type {
            EventType::RehearsalStarted {
                registry,
                plan_id,
                package_count,
            } => {
                // Earlier v1 writers sampled the start times separately.
                // Only the completion timestamp is shared with the receipt.
                ensure!(
                    registry == &receipt.registry
                        && plan_id == &receipt.plan_id
                        && *package_count == receipt.packages_attempted,
                    "{mismatch}"
                );
            }
            EventType::RehearsalPackagePublished { name, version, .. } => {
                ensure!(
                    latest.is_some()
                        && !complete
                        && expected
                            .next()
                            .is_some_and(|p| p.name == *name && p.version == *version),
                    "{mismatch}"
                );
            }
            EventType::RehearsalSmokeCheckStarted {
                name,
                version,
                registry,
            } => {
                ensure!(
                    latest.is_some()
                        && !complete
                        && expected.len() == 0
                        && registry == &receipt.registry
                        && install_started.is_none()
                        && ws
                            .plan
                            .packages
                            .iter()
                            .any(|p| p.name == *name && p.version == *version),
                    "{mismatch}"
                );
                install_started = Some((name, version));
            }
            EventType::RehearsalSmokeCheckSucceeded { name, version, .. } => {
                ensure!(
                    !complete && installed.is_none() && install_started == Some((name, version)),
                    "{mismatch}"
                );
                installed = Some(name.as_str());
            }
            EventType::RehearsalPackageFailed { .. }
            | EventType::RehearsalSmokeCheckFailed { .. } => bail!("{mismatch}"),
            EventType::RehearsalComplete {
                passed,
                registry,
                plan_id,
                ..
            } => {
                ensure!(
                    latest.is_some()
                        && !complete
                        && *passed
                        && expected.len() == 0
                        && registry == &receipt.registry
                        && plan_id == &receipt.plan_id
                        && event.timestamp == receipt.completed_at
                        && install_started.is_some() == installed.is_some(),
                    "{mismatch}"
                );
                complete = true;
            }
            _ => {}
        }
    }
    ensure!(latest.is_none() || complete, "{mismatch}");
    if let Some(name) = requested_install {
        ensure!(
            installed == Some(name),
            "no matching smoke-install success for '{name}' in the latest rehearsal. Check the retained journal and rehearsal plan"
        );
    }
    Ok(())
}

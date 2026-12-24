//! Resume advice must agree with the read-only part of publication admission.

use super::*;
use shipper_core::cli_bridge::{
    RunLiveness, RunObservation, observe_run, unfinished_evidence_consistent,
};
use shipper_core::lock::{LockFile, lock_path};
use shipper_core::state::rebuild::{StateRebuildOptions, rebuild_state_from_events};
use shipper_core::types::{EventType, ExecutionState, PublishEvent, ReconciliationReport};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[path = "durable_uploaded_advice.rs"]
mod durable_uploaded_advice;

const ORPHAN_STATE: &str = "SHIPPER_TEST_ADVICE_ORPHAN_STATE";
const ORPHAN_ROOT: &str = "SHIPPER_TEST_ADVICE_ORPHAN_ROOT";
const ORPHAN_PLAN: &str = "SHIPPER_TEST_ADVICE_ORPHAN_PLAN";

#[test]
fn durable_admission_orphan_lock_helper() -> Result<()> {
    let Some(state_dir) = std::env::var_os(ORPHAN_STATE) else {
        return Ok(());
    };
    let root = PathBuf::from(std::env::var_os(ORPHAN_ROOT).context("workspace root")?);
    let plan_id = std::env::var(ORPHAN_PLAN)?;
    let lock = LockFile::acquire(&PathBuf::from(state_dir), Some(&root))?;
    lock.set_plan_id(&plan_id)?;
    // Exiting this real process releases the OS guard but retains its identity.
    std::mem::forget(lock);
    Ok(())
}

fn retain_dead_publisher(fixture: &ScopeFixture, plan_id: &str) -> Result<()> {
    let root = fixture.workspace.path().canonicalize()?;
    let output = Command::new(std::env::current_exe()?)
        .timeout(Duration::from_secs(20))
        .args([
            "--exact",
            "resume_scope::durable_status_admission::durable_admission_orphan_lock_helper",
            "--nocapture",
        ])
        .env(ORPHAN_STATE, &fixture.state_dir)
        .env(ORPHAN_ROOT, &root)
        .env(ORPHAN_PLAN, plan_id)
        .output()?;
    ensure!(output.status.success(), "{output:?}");
    ensure!(lock_path(&fixture.state_dir, Some(&root)).exists());
    ensure!(matches!(
        observe_run(&fixture.state_dir, Some(&root))?,
        RunObservation::Unfinished {
            liveness: RunLiveness::NotLive,
            ..
        }
    ));
    Ok(())
}

fn producer_command(fixture: &ScopeFixture, parallel: bool, ceiling: &str) -> Command {
    let mut command = fixture.command(parallel, true);
    command
        .args(["--package", "alpha", "--max-attempts", ceiling])
        .env("SHIPPER_FAKE_PUBLISH_STDERR", "ambiguous transport close");
    command
}

fn produced_boundary(parallel: bool, retry: bool) -> Result<ScopeFixture> {
    // The real CLI first retains StillUnknown, then confirms absence. The
    // optional second upload is also confirmed absent and exhausts its budget.
    let statuses = if retry {
        vec![404, 503, 404, 404, 404]
    } else {
        vec![404, 503, 404]
    };
    let registry = spawn_bounded_registry(statuses.clone(), statuses.len());
    let fixture = ScopeFixture::new(&registry.base_url, false)?;
    let first = producer_command(&fixture, parallel, "1")
        .arg("publish")
        .output()?;
    ensure!(first.status.code() == Some(1), "{first:?}");
    let reconciled = producer_command(&fixture, parallel, "1")
        .arg("resume")
        .output()?;
    ensure!(reconciled.status.code() == Some(2), "{reconciled:?}");
    if retry {
        let stopped = producer_command(&fixture, parallel, "2")
            .arg("resume")
            .output()?;
        ensure!(stopped.status.code() == Some(1), "{stopped:?}");
        ensure!(!fixture.state_dir.join("receipt.json").exists());
    }
    registry.finish(Duration::from_secs(2))?;
    ensure!(read_publish_log(&fixture.cargo_log).len() == if retry { 2 } else { 1 });
    Ok(fixture)
}

#[derive(Clone, Copy)]
enum Boundary {
    PendingAfterAbsence,
    MissingStopMarker,
    UploadWithoutOutcome,
    HiddenByNoLaunch { provisional: bool },
    ReclassifiedAmbiguous,
    AcceptedAfterAbsence,
}

fn retain_boundary(fixture: &ScopeFixture, boundary: Boundary) -> Result<()> {
    let events_path = fixture.state_dir.join("events.jsonl");
    let mut events = fs::read_to_string(&events_path)?
        .lines()
        .map(serde_json::from_str::<PublishEvent>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let state: ExecutionState = serde_json::from_value(fixture.read("state.json")?)?;
    let mut report: ReconciliationReport =
        serde_json::from_value(fixture.read("reconciliation.json")?)?;
    match boundary {
        Boundary::HiddenByNoLaunch { provisional } => {
            let second = events
                .iter()
                .rposition(|event| {
                    matches!(
                        event.event_type,
                        EventType::PackageAttempted { attempt: 2, .. }
                    )
                })
                .context("second attempted upload")?;
            let end = if provisional {
                events
                    .iter()
                    .rposition(|event| {
                        matches!(
                            event.event_type,
                            EventType::PackageUploadUnconfirmed {
                                class: shipper_core::types::ErrorClass::Ambiguous,
                                ..
                            }
                        )
                    })
                    .context("unconfirmed second upload")?
            } else {
                second
            };
            ensure!(end >= second);
            events.truncate(end + 1);
            report.records.pop().context("second absence")?;
            for event_type in [
                EventType::PackageAttempted {
                    attempt: 3,
                    max_attempts: 4,
                    command: "cargo publish -p alpha".into(),
                },
                EventType::PackageNotLaunched {
                    attempt: 3,
                    message: "could not start Cargo".into(),
                },
            ] {
                events.push(PublishEvent {
                    timestamp: shipper_types::Timestamp::now(),
                    package: "alpha@0.1.0".into(),
                    event_type,
                });
            }
        }
        Boundary::ReclassifiedAmbiguous => {
            use shipper_core::types::ErrorClass;
            ensure!(matches!(
                events.pop().context("stop")?.event_type,
                EventType::ExecutionStopped { .. }
            ));
            let last = events.pop().context("retryable after confirmed absence")?;
            ensure!(matches!(
                last.event_type,
                EventType::PackageFailed {
                    class: ErrorClass::Retryable,
                    ..
                }
            ));
            let provisional = events
                .iter()
                .rposition(|event| {
                    matches!(
                        event.event_type,
                        EventType::PackageUploadUnconfirmed {
                            class: ErrorClass::Ambiguous,
                            ..
                        }
                    )
                })
                .context("second provisional upload")?;
            events.truncate(provisional + 1);
            events.push(last);
            report.records.pop().context("second absence")?;
            // Keep the original state, including its ambiguous attempt detail.
        }
        Boundary::AcceptedAfterAbsence => {
            ensure!(matches!(
                events.pop().context("stop")?.event_type,
                EventType::ExecutionStopped { .. }
            ));
            events.push(PublishEvent {
                timestamp: shipper_types::Timestamp::now(),
                package: "alpha@0.1.0".into(),
                event_type: EventType::PackageUploaded,
            });
        }
        Boundary::PendingAfterAbsence => {
            ensure!(matches!(
                events.pop().context("terminal marker")?.event_type,
                EventType::ExecutionFinished { .. }
            ));
            fs::remove_file(fixture.state_dir.join("receipt.json"))?;
        }
        Boundary::MissingStopMarker => {
            ensure!(matches!(
                events.pop().context("controlled-stop marker")?.event_type,
                EventType::ExecutionStopped { .. }
            ));
        }
        Boundary::UploadWithoutOutcome => {
            let attempted = events
                .iter()
                .rposition(|event| matches!(event.event_type, EventType::PackageAttempted { .. }))
                .context("second real upload attempt")?;
            events.truncate(attempted + 1);
            let outcomes = events
                .iter()
                .filter(|event| matches!(event.event_type, EventType::PublishReconciled { .. }))
                .count();
            report.records.truncate(outcomes);
        }
    }
    let mut retained_events = String::new();
    for event in &events {
        retained_events.push_str(&serde_json::to_string(event)?);
        retained_events.push('\n');
    }
    fs::write(&events_path, retained_events)?;
    let retained_state = if matches!(
        boundary,
        Boundary::UploadWithoutOutcome
            | Boundary::HiddenByNoLaunch { .. }
            | Boundary::AcceptedAfterAbsence
    ) {
        rebuild_state_from_events(
            &events_path,
            StateRebuildOptions::new(state.registry).with_fallback_plan_id(&state.plan_id),
        )?
    } else {
        state
    };
    fs::write(
        fixture.state_dir.join("state.json"),
        serde_json::to_vec(&retained_state)?,
    )?;
    fs::write(
        fixture.state_dir.join("reconciliation.json"),
        serde_json::to_vec(&report)?,
    )?;
    // State, replay, and the complete ordered per-version report agree. These
    // checks alone cannot prove that the next upload is admissible.
    ensure!(unfinished_evidence_consistent(
        &events_path,
        &retained_state,
        Some(&report)
    )?);
    ensure!(report.records.len() >= 2);
    ensure!(
        report
            .records
            .iter()
            .all(|record| record.package == "alpha@0.1.0")
    );
    ensure!(matches!(
        report.records[0].outcome,
        shipper_core::types::ReconciliationOutcome::StillUnknown { .. }
    ));
    ensure!(matches!(
        report.records[1].outcome,
        shipper_core::types::ReconciliationOutcome::NotPublished { .. }
    ));
    retain_dead_publisher(fixture, &retained_state.plan_id)
}

fn refuse_damaged_outcome(boundary: Boundary) -> Result<()> {
    for parallel in [false, true] {
        let fixture = produced_boundary(parallel, true)?;
        retain_boundary(&fixture, boundary)?;
        check_advice(&fixture, parallel, boundary)?;
        let before = evidence_bytes(&fixture.state_dir)?;
        let refused = producer_command(&fixture, parallel, "4")
            .arg("resume")
            .output()?;
        ensure!(refused.status.code() == Some(1), "{refused:?}");
        ensure!(read_publish_log(&fixture.cargo_log).len() == 2);
        ensure!(evidence_bytes(&fixture.state_dir)? == before);
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn resume_budget_advice_requires_consistent_upload_evidence() -> Result<()> {
    for parallel in [false, true] {
        let fixture = produced_boundary(parallel, true)?;
        let resume = |ceiling| {
            producer_command(&fixture, parallel, ceiling)
                .arg("resume")
                .output()
        };
        let before = evidence_bytes(&fixture.state_dir)?;
        let stopped = resume("2")?;
        ensure!(stopped.status.code() == Some(1) && stopped.stdout.is_empty());
        let report: serde_json::Value = serde_json::from_slice(&stopped.stderr)?;
        ensure!(report["category"] == "retry_budget_exhausted");
        ensure!(report["safe_to_resume"]["value"] == true);
        ensure!(report["minimum_max_attempts"] == 3);
        ensure!(evidence_bytes(&fixture.state_dir)? == before);

        // Erase only the first limit. Replay still counts both attempts,
        // but this modern journal cannot claim an old writer for attempt 1.
        let path = fixture.state_dir.join("events.jsonl");
        let mut changed = false;
        let mut damaged = Vec::new();
        for line in fs::read_to_string(&path)?.lines() {
            let mut event: PublishEvent = serde_json::from_str(line)?;
            if let EventType::PackageAttempted {
                attempt: 1,
                max_attempts,
                ..
            } = &mut event.event_type
            {
                ensure!(!changed && *max_attempts == 1);
                *max_attempts = 0;
                changed = true;
            }
            serde_json::to_writer(&mut damaged, &event)?;
            damaged.push(b'\n');
        }
        ensure!(changed);
        fs::write(path, damaged)?;
        let retained = evidence_bytes(&fixture.state_dir)?;
        for ceiling in ["2", "3"] {
            let refused = resume(ceiling)?;
            ensure!(refused.status.code() == Some(1) && refused.stdout.is_empty());
            let report: serde_json::Value = serde_json::from_slice(&refused.stderr)?;
            ensure!(report["schema_version"] == "shipper.resume.error.v1");
            ensure!(report["category"] == "state_conflict");
            ensure!(report["safe_to_resume"]["value"] == false);
            ensure!(report["next_action"].get("command").is_none());
            ensure!(
                report["detail"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("resume was refused before changing retained evidence"),
                "{report}"
            );
            ensure!(report.get("minimum_max_attempts").is_none());
            ensure!(evidence_bytes(&fixture.state_dir)? == retained);
            ensure!(read_publish_log(&fixture.cargo_log).len() == 2);
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_refuses_no_launch_hiding_an_open_attempt() -> Result<()> {
    for provisional in [false, true] {
        refuse_damaged_outcome(Boundary::HiddenByNoLaunch { provisional })?;
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_refuses_ambiguous_downgrade_without_absence() -> Result<()> {
    refuse_damaged_outcome(Boundary::ReclassifiedAmbiguous)
}

#[test]
#[serial_test::serial]
fn durable_status_refuses_acceptance_after_absence_without_a_new_call() -> Result<()> {
    refuse_damaged_outcome(Boundary::AcceptedAfterAbsence)
}

fn evidence_bytes(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut bytes = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            bytes.extend(evidence_bytes(&entry.path())?);
        } else {
            bytes.insert(entry.path(), fs::read(entry.path())?);
        }
    }
    Ok(bytes)
}

fn check_advice(fixture: &ScopeFixture, parallel: bool, boundary: Boundary) -> Result<()> {
    let before = evidence_bytes(&fixture.state_dir)?;
    let uploads = fs::read(&fixture.cargo_log)?;
    let output = producer_command(fixture, parallel, "4")
        .args(["status", "--durable"])
        .output()?;
    ensure!(output.status.success(), "{output:?}");
    let status: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    ensure!(
        evidence_bytes(&fixture.state_dir)? == before,
        "status mutated evidence"
    );
    ensure!(
        fs::read(&fixture.cargo_log)? == uploads,
        "status launched an upload"
    );
    ensure!(status["outcome"]["publication_performed"] == false);
    let (safe, expected_status, action) = match boundary {
        Boundary::PendingAfterAbsence => (true, "interrupted", "resume"),
        // An Uploaded snapshot without positive evidence still requires
        // reconciliation even when the projection matches the journal.
        Boundary::AcceptedAfterAbsence => (false, "ambiguous", "reconcile"),
        _ => (false, "evidence_disagreement", "stop_and_investigate"),
    };
    ensure!(
        status["outcome"]["safe_to_resume"]["value"] == safe,
        "{status}"
    );
    ensure!(status["outcome"]["status"] == expected_status, "{status}");
    ensure!(
        status["outcome"]["next_action"]["kind"] == action,
        "{status}"
    );
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_refuses_missing_stop_marker_after_resolved_upload() -> Result<()> {
    for parallel in [false, true] {
        let fixture = produced_boundary(parallel, true)?;
        retain_boundary(&fixture, Boundary::MissingStopMarker)?;
        check_advice(&fixture, parallel, Boundary::MissingStopMarker)?;
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_refuses_upload_without_outcome_after_resolved_upload() -> Result<()> {
    for parallel in [false, true] {
        let fixture = produced_boundary(parallel, true)?;
        retain_boundary(&fixture, Boundary::UploadWithoutOutcome)?;
        check_advice(&fixture, parallel, Boundary::UploadWithoutOutcome)?;
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_allows_unfinished_pending_after_conclusive_absence() -> Result<()> {
    for parallel in [false, true] {
        let fixture = produced_boundary(parallel, false)?;
        retain_boundary(&fixture, Boundary::PendingAfterAbsence)?;
        check_advice(&fixture, parallel, Boundary::PendingAfterAbsence)?;
    }
    Ok(())
}

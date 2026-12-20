//! Refusal boundaries on real acknowledged-upload evidence.
use super::*;

fn accepted_upload(partial: bool) -> Result<ScopeFixture> {
    let replies = if partial {
        vec![404, 503, 200]
    } else {
        vec![404, 503]
    };
    let registry = spawn_bounded_registry(replies.clone(), replies.len());
    let fixture = ScopeFixture::new(&registry.base_url, partial)?;
    let command = || visibility_command(&fixture, false, partial);
    ensure!(
        command()
            .arg("publish")
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .output()?
            .status
            .code()
            == Some(1)
    );
    if partial {
        ensure!(
            command()
                .args(["--resume-from", "beta", "resume"])
                .output()?
                .status
                .code()
                == Some(2)
        );
    }
    registry.finish(Duration::from_secs(3))?;
    let retained: ExecutionState = serde_json::from_value(fixture.read("state.json")?)?;
    ensure!(retained.packages["alpha@0.1.0"].state == PackageState::Uploaded);
    if !partial {
        retain_dead_publisher(&fixture, &retained.plan_id)?;
    }
    let advice = read_advice(&fixture, false, partial)?;
    ensure!(advice["safe_to_resume"]["value"] == true, "{advice}");
    ensure!(read_publish_log(&fixture.cargo_log).len() == 1);
    Ok(fixture)
}

#[test]
#[serial_test::serial]
fn durable_status_rejects_unfinished_omissions_despite_an_acknowledged_upload() -> Result<()> {
    for partial in [false, true] {
        let fixture = accepted_upload(partial)?;
        let mut state: ExecutionState = serde_json::from_value(fixture.read("state.json")?)?;
        let mut ghost = state.packages["alpha@0.1.0"].clone();
        ghost.name = "outside".into();
        ghost.state = PackageState::Pending;
        ghost.attempts = 0;
        state.packages.insert("outside@0.1.0".into(), ghost);
        fs::write(
            fixture.state_dir.join("state.json"),
            serde_json::to_vec(&state)?,
        )?;
        let before = evidence_bytes(&fixture.state_dir)?;
        let advice = read_advice(&fixture, false, partial)?;
        ensure!(
            advice["status"] == "evidence_disagreement"
                && advice["safe_to_resume"]["value"] == false,
            "unfinished work outside plan (partial={partial}): {advice}"
        );
        let refused = visibility_command(&fixture, false, partial)
            .arg("resume")
            .output()?;
        ensure!(refused.status.code() == Some(1), "{refused:?}");
        ensure!(
            evidence_bytes(&fixture.state_dir)? == before
                && read_publish_log(&fixture.cargo_log).len() == 1
        );
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_rejects_new_attempt_after_an_acknowledged_upload() -> Result<()> {
    let fixture = accepted_upload(false)?;
    let path = fixture.state_dir.join("events.jsonl");
    let before: ExecutionState = serde_json::from_value(fixture.read("state.json")?)?;
    let mut tail = shipper_core::state::events::EventLog::new();
    tail.record(PublishEvent {
        timestamp: shipper_types::Timestamp::now(),
        package: "alpha@0.1.0".into(),
        event_type: EventType::PackageAttempted {
            attempt: 2,
            max_attempts: 2,
            command: "cargo publish -p alpha".into(),
        },
    });
    tail.write_to_file(&path)?;
    let state = rebuild_state_from_events(&path, StateRebuildOptions::new(before.registry))?;
    fs::write(
        fixture.state_dir.join("state.json"),
        serde_json::to_vec(&state)?,
    )?;
    ensure!(
        state.packages["alpha@0.1.0"].state == PackageState::Uploaded
            && state.packages["alpha@0.1.0"].attempts == 2
    );
    ensure!(unfinished_evidence_consistent(&path, &state, None)?);
    let advice = read_advice(&fixture, false, false)?;
    ensure!(
        advice["safe_to_resume"]["value"] == false && advice["next_action"]["kind"] != "resume",
        "a later attempt lacks an outcome: {advice}"
    );
    let preserved = evidence_bytes(&fixture.state_dir)?;
    let refused = visibility_command(&fixture, false, false)
        .arg("resume")
        .output()?;
    ensure!(refused.status.code() == Some(1) && read_publish_log(&fixture.cargo_log).len() == 1);
    ensure!(evidence_bytes(&fixture.state_dir)? == preserved);
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_rejects_unresolved_peer_attempt_after_terminal_skip() -> Result<()> {
    unresolved_peer_attempt(true, false, vec![])?;
    unresolved_peer_attempt(true, true, vec![])
}

#[test]
#[serial_test::serial]
fn durable_status_rejects_resume_marker_as_only_peer_attempt_outcome() -> Result<()> {
    unresolved_peer_attempt(false, true, vec![])
}

#[test]
#[serial_test::serial]
fn durable_status_rejects_resume_marker_over_provisional_peer_upload() -> Result<()> {
    use shipper_core::types::ErrorClass;
    let output = EventType::PackageOutput {
        stdout_tail: String::new(),
        stderr_tail: "interrupted".into(),
    };
    let provisional = EventType::PackageUploadUnconfirmed {
        class: ErrorClass::Ambiguous,
        message: "interrupted".into(),
    };
    unresolved_peer_attempt(false, true, vec![output.clone(), provisional.clone()])?;
    unresolved_peer_attempt(
        false,
        true,
        vec![
            output.clone(),
            provisional,
            EventType::PackageFailed {
                class: ErrorClass::Ambiguous,
                message: "interrupted".into(),
            },
        ],
    )?;
    unresolved_peer_attempt(false, true, vec![output, EventType::PackageUploaded])?;
    unresolved_peer_attempt(
        false,
        true,
        vec![EventType::PackageNotLaunched {
            attempt: 1,
            message: "could not start Cargo".into(),
        }],
    )
}

fn unresolved_peer_attempt(
    prior_skip: bool,
    resume_marker: bool,
    checkpoints: Vec<EventType>,
) -> Result<()> {
    peer_attempt(prior_skip, resume_marker, checkpoints, 2)
}

#[test]
#[serial_test::serial]
fn durable_status_rejects_legacy_peer_in_a_modern_tail() -> Result<()> {
    peer_attempt(false, true, vec![], 0)?;
    peer_attempt(
        false,
        true,
        vec![
            EventType::PackageOutput {
                stdout_tail: String::new(),
                stderr_tail: String::new(),
            },
            EventType::ReadinessStarted {
                method: shipper_core::types::ReadinessMethod::Api,
            },
        ],
        0,
    )
}

fn peer_attempt(
    prior_skip: bool,
    resume_marker: bool,
    checkpoints: Vec<EventType>,
    max_attempts: u32,
) -> Result<()> {
    let fixture = accepted_upload(true)?;
    let path = fixture.state_dir.join("events.jsonl");
    let before: ExecutionState = serde_json::from_value(fixture.read("state.json")?)?;
    let mut events = fs::read_to_string(&path)?
        .lines()
        .map(serde_json::from_str::<PublishEvent>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(matches!(
        events.pop().context("finish")?.event_type,
        EventType::ExecutionFinished { .. }
    ));
    ensure!(
        events.iter().any(|e| e.package == "beta@0.1.0"
            && matches!(e.event_type, EventType::PackageSkipped { .. }))
    );
    if !prior_skip {
        events.retain(|e| {
            e.package != "beta@0.1.0" || !matches!(e.event_type, EventType::PackageSkipped { .. })
        });
    }
    events.push(PublishEvent {
        timestamp: shipper_types::Timestamp::now(),
        package: "beta@0.1.0".into(),
        event_type: EventType::PackageAttempted {
            attempt: 1,
            max_attempts,
            command: "cargo publish -p beta".into(),
        },
    });
    events.extend(checkpoints.into_iter().map(|event_type| PublishEvent {
        timestamp: shipper_types::Timestamp::now(),
        package: "beta@0.1.0".into(),
        event_type,
    }));
    if resume_marker {
        events.push(PublishEvent {
            timestamp: shipper_types::Timestamp::now(),
            package: "beta@0.1.0".into(),
            event_type: EventType::PackageSkipped {
                reason: "resume: state already skipped".into(),
            },
        });
    }
    let mut log = shipper_core::state::events::EventLog::new();
    for event in events {
        log.record(event);
    }
    fs::write(&path, [])?;
    log.write_to_file(&path)?;
    fs::remove_file(fixture.state_dir.join("receipt.json"))?;
    let state = rebuild_state_from_events(&path, StateRebuildOptions::new(before.registry))?;
    fs::write(
        fixture.state_dir.join("state.json"),
        serde_json::to_vec(&state)?,
    )?;
    ensure!(matches!(
        state.packages["beta@0.1.0"].state,
        PackageState::Skipped { .. }
    ));
    ensure!(state.packages["beta@0.1.0"].attempts == 1);
    ensure!(unfinished_evidence_consistent(&path, &state, None)?);
    retain_dead_publisher(&fixture, &state.plan_id)?;
    let before = evidence_bytes(&fixture.state_dir)?;
    let advice = read_advice(&fixture, false, true)?;
    ensure!(
        advice["safe_to_resume"]["value"] == false
            && advice["next_action"]["kind"] == "stop_and_investigate",
        "a skip cannot resolve an attempt (prior={prior_skip}, marker={resume_marker}): {advice}"
    );
    let refused = visibility_command(&fixture, false, true)
        .arg("resume")
        .output()?;
    ensure!(refused.status.code() == Some(1) && read_publish_log(&fixture.cargo_log).len() == 1);
    ensure!(evidence_bytes(&fixture.state_dir)? == before);
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_encrypted_acknowledged_upload_is_inspection_only() -> Result<()> {
    use shipper_core::state::execution_state::{save_state_encrypted, write_receipt_encrypted};
    const PASSPHRASE: &str = "local-acknowledgement-inspection-fixture";
    for partial in [false, true] {
        let fixture = accepted_upload(partial)?;
        let encryption = shipper_core::encryption::EncryptionConfig::new(PASSPHRASE.into());
        let state: ExecutionState = serde_json::from_value(fixture.read("state.json")?)?;
        save_state_encrypted(&fixture.state_dir, &state, &encryption)?;
        if partial {
            let receipt = serde_json::from_value(fixture.read("receipt.json")?)?;
            write_receipt_encrypted(&fixture.state_dir, &receipt, &encryption)?;
        }
        let before = evidence_bytes(&fixture.state_dir)?;
        let output = visibility_command(&fixture, false, partial)
            .args([
                "--encrypt",
                "--encrypt-passphrase",
                PASSPHRASE,
                "status",
                "--durable",
            ])
            .output()?;
        ensure!(output.status.success());
        ensure!(!String::from_utf8_lossy(&output.stderr).contains(PASSPHRASE));
        ensure!(!String::from_utf8_lossy(&output.stdout).contains(PASSPHRASE));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let advice = &report["outcome"];
        ensure!(advice["status"] == if partial { "terminal" } else { "interrupted" });
        ensure!(
            advice["safe_to_resume"]["value"] == false
                && advice["next_action"]["kind"] == "stop_and_investigate",
            "encrypted evidence is inspection only: {advice}"
        );
        ensure!(
            advice["safe_to_resume"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("encrypt"))
        );
        ensure!(
            evidence_bytes(&fixture.state_dir)? == before
                && read_publish_log(&fixture.cargo_log).len() == 1
        );
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn unreadable_encrypted_evidence_preserves_files_and_identifies_the_failed_read() -> Result<()> {
    use shipper_core::state::execution_state::{save_state_encrypted, write_receipt_encrypted};

    const KEY: &str = "local-readable-control";
    const OTHER: &str = "different-local-test-input";
    let config = shipper_core::encryption::EncryptionConfig::new(KEY.into());
    for name in ["state.json", "receipt.json"] {
        let fixture = accepted_upload(true)?;
        if name == "state.json" {
            let state = serde_json::from_value(fixture.read(name)?)?;
            save_state_encrypted(&fixture.state_dir, &state, &config)?;
        } else {
            let receipt = serde_json::from_value(fixture.read(name)?)?;
            write_receipt_encrypted(&fixture.state_dir, &receipt, &config)?;
        }
        let before = evidence_bytes(&fixture.state_dir)?;
        let observe = |value: &str| {
            visibility_command(&fixture, false, true)
                .args(["--encrypt", "status", "--durable"])
                .env("SHIPPER_ENCRYPT_KEY", value)
                .output()
        };
        let stopped = observe(OTHER)?;
        ensure!(stopped.status.code() == Some(1) && stopped.stdout.is_empty());
        let reason = String::from_utf8(stopped.stderr)?;
        ensure!(
            reason.contains(name)
                && reason.contains("original passphrase")
                && reason.contains("preserve"),
            "{reason}"
        );
        ensure!(!reason.contains(OTHER) && !reason.contains(KEY));
        let ok = observe(KEY)?;
        ensure!(ok.status.success());
        let report: serde_json::Value = serde_json::from_slice(&ok.stdout)?;
        ensure!(report["outcome"]["safe_to_resume"]["value"] == false);
        ensure!(
            evidence_bytes(&fixture.state_dir)? == before
                && read_publish_log(&fixture.cargo_log).len() == 1
        );
    }
    Ok(())
}

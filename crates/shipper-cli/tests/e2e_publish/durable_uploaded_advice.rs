//! Exercise operator advice using successful Cargo calls and real CLI continuations.
use super::*;
use shipper_core::types::PackageState;

#[path = "durable_uploaded_refusals.rs"]
mod durable_uploaded_refusals;

fn visibility_command(fixture: &ScopeFixture, parallel: bool, partial: bool) -> Command {
    let mut command = fixture.command(parallel, true);
    command.args([
        "--max-attempts",
        "1",
        "--readiness-method",
        "api",
        "--readiness-timeout",
        "0ms",
        "--verify-timeout",
        "0ms",
    ]);
    if !partial {
        command.args(["--package", "alpha"]);
    }
    command
}

fn read_advice(fixture: &ScopeFixture, parallel: bool, partial: bool) -> Result<serde_json::Value> {
    let before = evidence_bytes(&fixture.state_dir)?;
    let uploads = fs::read(&fixture.cargo_log)?;
    let output = visibility_command(fixture, parallel, partial)
        .args(["status", "--durable"])
        .output()?;
    ensure!(output.status.success(), "{output:?}");
    ensure!(evidence_bytes(&fixture.state_dir)? == before);
    ensure!(fs::read(&fixture.cargo_log)? == uploads);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    ensure!(report["outcome"]["publication_performed"] == false);
    Ok(report["outcome"].clone())
}

fn check_liveness(fixture: &ScopeFixture, parallel: bool, plan_id: &str) -> Result<()> {
    let root = fixture.workspace.path().canonicalize()?;
    let lock = LockFile::acquire(&fixture.state_dir, Some(&root))?;
    lock.set_plan_id(plan_id)?;
    let live = read_advice(fixture, parallel, false)?;
    ensure!(live["status"] == "live", "{live}");
    ensure!(
        live["safe_to_resume"]["value"] != true && live["next_action"]["kind"] != "resume",
        "{live}"
    );
    lock.release()?;
    retain_dead_publisher(fixture, plan_id)?;
    let path = lock_path(&fixture.state_dir, Some(&root));
    let original = fs::read(&path)?;
    let mut foreign: serde_json::Value = serde_json::from_slice(&original)?;
    foreign["hostname"] = "publisher-on-another-host.invalid".into();
    fs::write(&path, serde_json::to_vec(&foreign)?)?;
    ensure!(matches!(
        observe_run(&fixture.state_dir, Some(&root))?,
        RunObservation::Unfinished {
            liveness: RunLiveness::Unknown(_),
            ..
        }
    ));
    let unknown = read_advice(fixture, parallel, false)?;
    ensure!(unknown["status"] == "unknown", "{unknown}");
    ensure!(
        unknown["safe_to_resume"]["value"] != true && unknown["next_action"]["kind"] != "resume",
        "{unknown}"
    );
    fs::write(path, original)?;
    Ok(())
}

fn verify_visibility_resume(parallel: bool, partial: bool, response: u16) -> Result<()> {
    let mut replies = vec![404, 503];
    if partial {
        replies.push(200); // a scoped invocation only checks beta
    }
    replies.push(response);
    let registry = spawn_bounded_registry(replies.clone(), replies.len());
    let fixture = ScopeFixture::new(&registry.base_url, partial)?;
    let command = || visibility_command(&fixture, parallel, partial);
    let first = command()
        .arg("publish")
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .output()?;
    ensure!(first.status.code() == Some(1), "{first:?}");
    let key = "alpha@0.1.0";
    let retained =
        || -> Result<ExecutionState> { Ok(serde_json::from_value(fixture.read("state.json")?)?) };
    let uploaded = retained()?;
    ensure!(
        uploaded.packages[key].state == PackageState::Uploaded,
        "{first:?}"
    );
    ensure!(uploaded.packages[key].attempts == 1 && uploaded.attempt_history.len() == 1);
    ensure!(uploaded.attempt_history[0].error_class.is_none());
    ensure!(read_publish_log(&fixture.cargo_log).len() == 1);
    let uploads = fs::read(&fixture.cargo_log)?;
    let receipt_path = fixture.state_dir.join("receipt.json");
    ensure!(!receipt_path.exists());
    let prior = if partial {
        let suffix = command()
            .args(["--resume-from", "beta", "resume"])
            .output()?;
        ensure!(suffix.status.code() == Some(2), "{suffix:?}");
        let receipt = fixture.read("receipt.json")?;
        ensure!(
            receipt["execution_result"] == "partial_failure",
            "{receipt}"
        );
        ensure!(retained()?.packages[key].state == PackageState::Uploaded);
        Some(fs::read(&receipt_path)?)
    } else {
        check_liveness(&fixture, parallel, &uploaded.plan_id)?;
        None
    };
    let advice = read_advice(&fixture, parallel, partial)?;
    ensure!(
        advice["safe_to_resume"]["value"] == true && advice["next_action"]["kind"] == "resume",
        "acknowledged upload should resume verification only (parallel={parallel}, partial={partial}): {advice}"
    );
    ensure!(
        advice["status"] == if partial { "terminal" } else { "interrupted" },
        "{advice}"
    );
    let resumed = command().arg("resume").output()?;
    registry.finish(Duration::from_secs(3))?;
    ensure!(
        fs::read(&fixture.cargo_log)? == uploads,
        "accepted upload was submitted again"
    );
    let after = retained()?;
    ensure!(after.attempt_history == uploaded.attempt_history && after.packages[key].attempts == 1);
    if response == 200 {
        ensure!(
            resumed.status.success() && after.packages[key].state == PackageState::Published,
            "{resumed:?}"
        );
        ensure!(fixture.read("receipt.json")?["execution_result"] == "success");
    } else {
        ensure!(
            resumed.status.code() == Some(1) && after.packages[key].state == PackageState::Uploaded,
            "{resumed:?}"
        );
        ensure!(!receipt_path.exists());
        let diagnostic = std::str::from_utf8(&resumed.stderr)?;
        ensure!(
            diagnostic.contains("preserve")
                && diagnostic.contains("shipper status --durable")
                && diagnostic.contains("registry")
                && diagnostic.contains(&fixture.state_dir.display().to_string())
                && !diagnostic.contains("shipper clean")
                && !diagnostic.contains("--force")
                && !diagnostic.contains("delete state"),
            "unverified visibility must preserve the upload and guide inspection: {diagnostic}"
        );
    }
    if let Some(prior) = prior {
        let files = evidence_bytes(&fixture.state_dir)?;
        ensure!(
            files.iter().any(|(path, bytes)| path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("receipt.prior."))
                && *bytes == prior),
            "exact partial receipt did not survive"
        );
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_acknowledged_upload_cannot_mask_a_second_unresolved_attempt() -> Result<()> {
    use shipper_core::state::consistency::verify_finalization_consistency;
    use shipper_core::types::Receipt;

    for parallel in [false, true] {
        let registry = spawn_bounded_registry(vec![404, 503, 200], 3);
        let fixture = ScopeFixture::new(&registry.base_url, true)?;
        let command = || visibility_command(&fixture, parallel, true);
        let first = command()
            .arg("publish")
            .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
            .output()?;
        ensure!(first.status.code() == Some(1));
        let suffix = command()
            .args(["--resume-from", "beta", "resume"])
            .output()?;
        ensure!(suffix.status.code() == Some(2), "{suffix:?}");
        registry.finish(Duration::from_secs(3))?;
        // Replace beta's skip with a numbered attempt without any outcome.
        // Keep replay, state and the partial receipt mutually consistent.
        let path = fixture.state_dir.join("events.jsonl");
        let mut events = fs::read_to_string(&path)?
            .lines()
            .map(serde_json::from_str::<PublishEvent>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let beta = events
            .iter_mut()
            .find(|e| {
                e.package == "beta@0.1.0"
                    && matches!(e.event_type, EventType::PackageSkipped { .. })
            })
            .context("beta skip")?;
        beta.event_type = EventType::PackageAttempted {
            attempt: 1,
            max_attempts: 2,
            command: "cargo publish -p beta".into(),
        };
        let mut receipt: Receipt = serde_json::from_value(fixture.read("receipt.json")?)?;
        for finished in [true, false] {
            if !finished {
                ensure!(matches!(
                    events.pop().context("finish")?.event_type,
                    EventType::ExecutionFinished { .. }
                ));
                fs::remove_file(fixture.state_dir.join("receipt.json"))?;
            }
            let mut bytes = Vec::new();
            for event in &events {
                serde_json::to_writer(&mut bytes, event)?;
                bytes.push(b'\n');
            }
            fs::write(&path, bytes)?;
            let state = rebuild_state_from_events(
                &path,
                StateRebuildOptions::new(receipt.registry.clone()),
            )?;
            ensure!(state.packages["alpha@0.1.0"].state == PackageState::Uploaded);
            ensure!(state.packages["beta@0.1.0"].state == PackageState::Pending);
            fs::write(
                fixture.state_dir.join("state.json"),
                serde_json::to_vec(&state)?,
            )?;
            if finished {
                let row = receipt
                    .packages
                    .iter_mut()
                    .find(|p| p.name == "beta")
                    .context("beta receipt")?;
                row.state = PackageState::Pending;
                row.attempts = 1;
                fs::write(
                    fixture.state_dir.join("receipt.json"),
                    serde_json::to_vec(&receipt)?,
                )?;
                verify_finalization_consistency(&path, &state, &receipt, None)?;
            } else {
                ensure!(unfinished_evidence_consistent(&path, &state, None)?);
                retain_dead_publisher(&fixture, &state.plan_id)?;
            }
            let advice = read_advice(&fixture, parallel, true)?;
            ensure!(
                advice["status"] == "evidence_disagreement"
                    && advice["next_action"]["kind"] == "stop_and_investigate"
                    && advice["safe_to_resume"]["value"] == false,
                "{advice}"
            );
            ensure!(read_publish_log(&fixture.cargo_log).len() == 1);
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_acknowledged_upload_unfinished_resumes_visibility_only() -> Result<()> {
    for parallel in [false, true] {
        for response in [404, 503, 200] {
            verify_visibility_resume(parallel, false, response)?;
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn durable_status_acknowledged_upload_terminal_partial_resumes_visibility_only() -> Result<()> {
    for parallel in [false, true] {
        for response in [404, 503, 200] {
            verify_visibility_resume(parallel, true, response)?;
        }
    }
    Ok(())
}

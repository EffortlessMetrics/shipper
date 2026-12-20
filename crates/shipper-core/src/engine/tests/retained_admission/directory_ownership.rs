use super::*;

#[test]
#[serial]
fn different_checkout_predecessors_refuse_every_entry_without_effects() -> Result<()> {
    for parallel in [false, true] {
        for defect in ["live", "unknown", "corrupt", "conflicting"] {
            let mut fixture = Fixture::new(parallel, false);
            let supplied = fixture.seed_stop()?;
            let old_path = fixture.lock_path();
            let mut prior = fixture.released_owner_record()?;
            fixture.ws.workspace_root = fixture.ws.workspace_root.join("restored-checkout");
            fs::create_dir_all(&fixture.ws.workspace_root)?;
            if defect == "unknown" {
                prior["hostname"] = "different-host".into();
            }
            let prior_bytes = if defect == "corrupt" {
                b"corrupt retained predecessor".to_vec()
            } else {
                serde_json::to_vec(&prior)?
            };
            fs::write(&old_path, &prior_bytes)?;
            if defect == "conflicting" {
                prior["plan_id"] = "another-retained-plan".into();
                fs::write(fixture.lock_path(), serde_json::to_vec(&prior)?)?;
            }
            let temporary = fixture.state_dir.join("state.tmp");
            fs::write(&temporary, b"retained uncommitted projection")?;
            let retained = fixture.snapshot()?;
            let mut opts = fixture.opts.clone();
            opts.max_attempts = 2;
            opts.webhook.url = fixture.registry.url.clone();
            for force in [false, true] {
                opts.force = force;
                for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
                    let mut caller = supplied.clone();
                    let hits = fixture.registry.hits();
                    let cargo = fixture.cargo_calls();
                    let result = invoke(&fixture, entry, &opts, &mut caller);
                    ensure!(
                        fixture.cargo_calls() == cargo,
                        "{entry:?} dispatched Cargo for {defect}: {} calls, expected {cargo}",
                        fixture.cargo_calls()
                    );
                    ensure!(
                        fixture.registry.hits() == hits,
                        "{entry:?} contacted registry/webhook for {defect}"
                    );
                    let error = result.err().with_context(|| {
                        format!("{entry:?} ignored {defect} predecessor from another checkout")
                    })?;
                    ensure!(is_publish_admission_error(&error), "{error:#}");
                    ensure!(fixture.snapshot()? == retained);
                    ensure!(fs::read(&old_path)? == prior_bytes);
                    ensure!(fs::read(&temporary)? == b"retained uncommitted projection");
                    ensure!(crate::webhook::active_test_deliveries() == 0);
                    ensure!(serde_json::to_value(&caller)? == serde_json::to_value(&supplied)?);
                }
            }
        }
    }
    Ok(())
}

#[test]
#[serial]
fn guarded_admission_rereads_a_different_key_created_after_precheck() -> Result<()> {
    for parallel in [false, true] {
        for unknown in [false, true] {
            let fixture = Fixture::new(parallel, false);
            fixture.seed_stop()?;
            let mut opts = fixture.opts.clone();
            opts.max_attempts = 2;
            opts.force = true;
            let required =
                publish::admission::precheck(&fixture.ws, &opts, &fixture.state_dir, false)?;
            let mut prior = fixture.released_owner_record()?;
            if unknown {
                prior.as_object_mut().unwrap().remove("process_identity");
            }
            let old_key = lock::lock_path(&fixture.state_dir, Some(Path::new("previous-checkout")));
            let prior_bytes = serde_json::to_vec(&prior)?;
            fs::write(&old_key, &prior_bytes)?;
            let retained = fixture.snapshot()?;
            let hits = fixture.registry.hits();
            let error = fixture.with_cargo("71", || {
                publish::bootstrap::prepare_publish_run(
                    &fixture.ws,
                    &opts,
                    &mut CollectingReporter::default(),
                    required,
                    init_registry_client,
                )
                .err()
                .context("guarded admission ignored the different-key predecessor")
            })?;
            ensure!(is_publish_admission_error(&error), "{error:#}");
            ensure!(
                format!("{error:#}").contains("controlled-stop"),
                "{error:#}"
            );
            ensure!(fixture.snapshot()? == retained);
            ensure!(fs::read(&old_key)? == prior_bytes);
            ensure!(fixture.cargo_calls() == 1 && fixture.registry.hits() == hits);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[serial]
fn same_plan_checkpoint_in_another_checkout_retains_attempt_history() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = Fixture::new(parallel, false);
        let prior_state = fixture.seed_stop()?;
        let old_path = fixture.lock_path();
        let mut prior = fixture.released_owner_record()?;
        // Same recorded local process scope, with positively absent PID.
        prior["pid"] = serde_json::Value::from(u32::MAX);
        fs::write(&old_path, serde_json::to_vec(&prior)?)?;
        let prefix = fs::read(events::events_path(&fixture.state_dir))?;
        fixture.ws.workspace_root = fixture.ws.workspace_root.join("restored-checkout");
        fs::create_dir_all(&fixture.ws.workspace_root)?;
        let new_path = fixture.lock_path();
        ensure!(old_path != new_path);
        let mut opts = fixture.opts.clone();
        opts.max_attempts = 2;
        fixture.registry.respond_with(&[404, 200]);
        let receipt = fixture.with_cargo("0", || {
            run_resume(&fixture.ws, &opts, &mut CollectingReporter::default())
        })?;
        ensure!(receipt.execution_result == ExecutionResult::Success);
        let after = fixture.retained()?;
        ensure!(after.plan_id == prior_state.plan_id);
        ensure!(after.packages["demo@0.1.0"].attempts == 2);
        ensure!(matches!(
            after.packages["demo@0.1.0"].state,
            PackageState::Published
        ));
        ensure!(after.attempt_history.len() == 2);
        ensure!(
            serde_json::to_value(&after.attempt_history[..prior_state.attempt_history.len()])?
                == serde_json::to_value(&prior_state.attempt_history)?
        );
        ensure!(fs::read(events::events_path(&fixture.state_dir))?.starts_with(&prefix));
        ensure!(!old_path.exists() && !new_path.exists());
        ensure!(fixture.cargo_calls() == 2 && fixture.registry.hits() == 4);
        let hits = fixture.registry.hits();
        fixture.with_cargo("71", || {
            run_publish(&fixture.ws, &opts, &mut CollectingReporter::default())
        })?;
        ensure!(fixture.cargo_calls() == 2 && fixture.registry.hits() == hits);
    }
    Ok(())
}

#[test]
#[serial]
fn final_admission_rechecks_cleanup_after_a_clear_precheck() -> Result<()> {
    for parallel in [false, true] {
        let fixture = Fixture::new(parallel, false);
        fixture.seed_stop()?;
        let mut opts = fixture.opts.clone();
        opts.max_attempts = 2;
        let required = publish::admission::precheck(&fixture.ws, &opts, &fixture.state_dir, true)?;
        ensure!(required);

        // A later target's precheck can also pass. Change only its journal
        // before the caller reserves ownership and re-reads the evidence.
        let path = events::events_path(&fixture.state_dir);
        let before = fs::read(&path)?;
        let mut journal = events::EventLog::new();
        journal.record(PublishEvent {
            timestamp: Timestamp::now(),
            package: "demo@0.1.0".into(),
            event_type: EventType::PackageCleanupIncomplete {
                message: "process cleanup unconfirmed after precheck".into(),
            },
        });
        journal.write_to_file(&path)?;
        let after = fs::read(&path)?;
        let appended = after
            .strip_prefix(before.as_slice())
            .context("journal prefix changed")?;
        let added: PublishEvent = serde_json::from_slice(appended)?;
        ensure!(matches!(
            added.event_type,
            EventType::PackageCleanupIncomplete { .. }
        ));
        let retained = fixture.snapshot()?;
        let hits = fixture.registry.hits();
        let cargo = fixture.cargo_calls();
        let error = fixture.with_cargo("71", || {
            publish::bootstrap::prepare_publish_run(
                &fixture.ws,
                &opts,
                &mut CollectingReporter::default(),
                required,
                init_registry_client,
            )
            .err()
            .context("final admission must reject a new cleanup hold")
        })?;
        ensure!(
            matches!(
                classify_publish_stop(&error),
                Some(PublishStopClassification::CleanupIncomplete)
            ),
            "expected a cleanup hold, got {error:#}"
        );
        ensure!(fixture.snapshot()? == retained);
        ensure!(fixture.cargo_calls() == cargo && fixture.registry.hits() == hits);
    }
    Ok(())
}

use super::*;

#[test]
#[serial]
fn scope_edge_expanding_a_successful_plan_preserves_its_receipt_on_a_new_stop() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = Fixture::new(parallel, false);
        fixture.registry.respond_with(&[200]);
        let run = || {
            run_publish(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        };
        let first = fixture.with_cargo("71", run)?;
        ensure!(first.execution_result == ExecutionResult::Success);
        let active = state::receipt_path(&fixture.state_dir);
        let original = fs::read(&active)?;
        let digest = hex::encode(Sha256::digest(&original));
        let archive = fixture
            .state_dir
            .join(format!("receipt.prior.{digest}.json"));
        let mut added = fixture.ws.plan.packages[0].clone();
        added.name = "later-sibling".into();
        fixture.ws.plan.packages.push(added);
        fixture.ws.plan.plan_id = "expanded-plan".to_owned();
        fixture.opts.force_resume = true;
        let error = fixture
            .with_cargo("1", || {
                run_resume(
                    &fixture.ws,
                    &fixture.opts,
                    &mut CollectingReporter::default(),
                )
            })
            .expect_err("an exhausted attempt on the new package");
        ensure!(
            matches!(
                classify_publish_stop(&error),
                Some(PublishStopClassification::RecoverableNotPublished {
                    evidence_consistent: true
                })
            ),
            "{error:#}"
        );
        fixture.opts.force_resume = false;
        ensure!(fixture.retained()?.plan_id == fixture.ws.plan.plan_id);
        ensure!(
            !active.exists(),
            "stale success receipt after controlled stop"
        );
        ensure!(fs::read(&archive)? == original);
        recover(&fixture, 3)?;
        ensure!(fs::read(&archive)? == original);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_current_stop_keeps_its_attempts_across_admitted_identity_changes() -> Result<()> {
    for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
        for force in [false, true] {
            let mut fixture = Fixture::new(false, false);
            let mut supplied = fixture.seed_stop()?;
            if force {
                fixture.ws.plan.plan_id = "new-plan".to_owned();
                fixture.opts.force_resume = true;
            } else {
                fixture.ws.plan.registry.index_base =
                    Some(format!("sparse+{}/", fixture.ws.plan.registry.api_base));
            }
            let path = state::reconciliation_path(&fixture.state_dir);
            let original = fs::read(&path)?;
            let mut report: serde_json::Value = serde_json::from_slice(&original)?;
            report["registry"]["name"] = "unrelated".into();
            fs::write(&path, serde_json::to_vec(&report)?)?;
            let before = fixture.snapshot()?;
            fixture.opts.max_attempts = 2;
            let error = invoke(&fixture, entry, &fixture.opts, &mut supplied)
                .expect_err("a different registry must never gain a new identity");
            ensure!(is_publish_admission_error(&error), "{error:#}");
            ensure!(before == fixture.snapshot()?);
            ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 1);
            fs::write(&path, original)?;
            fixture.registry.respond_with(&[200]);
            invoke(&fixture, entry, &fixture.opts, &mut supplied)?;
            ensure!(fixture.registry.hits() == 3 && fixture.cargo_calls() == 1);
            let after = fixture.retained()?;
            ensure!(after.attempt_history.len() == 1);
            ensure!(after.plan_id == fixture.ws.plan.plan_id);
            ensure!(after.registry.index_base == fixture.ws.plan.registry.index_base);
            let result: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
            ensure!(result["plan_id"] == after.plan_id);
            ensure!(
                result["registry"]["index_base"]
                    == serde_json::to_value(&after.registry.index_base)?
            );
            ensure!(result["records"] == report["records"]);
        }
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_override_cannot_replace_a_report_changed_during_preparation() -> Result<()> {
    struct Changed(PathBuf);
    impl Reporter for Changed {
        fn info(&mut self, message: &str) {
            if message.starts_with("state dir:") {
                fs::write(&self.0, b"changed during preparation").unwrap();
            }
        }
        fn warn(&mut self, _: &str) {}
        fn error(&mut self, _: &str) {}
    }

    let mut fixture = Fixture::new(false, false);
    fixture.seed_stop()?;
    let path = state::reconciliation_path(&fixture.state_dir);
    let events = fs::read(events::events_path(&fixture.state_dir))?;
    fixture.ws.plan.plan_id = "replacement".to_owned();
    fixture.opts.force_resume = true;
    fixture.opts.max_attempts = 2;
    fixture.registry.respond_with(&[200]);
    let result = fixture.with_cargo("71", || {
        run_resume(&fixture.ws, &fixture.opts, &mut Changed(path.clone()))
    });
    ensure!(result.is_err(), "changed report was overwritten");
    ensure!(fs::read(path)? == b"changed during preparation");
    ensure!(fs::read(events::events_path(&fixture.state_dir))? == events);
    ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 1);
    Ok(())
}

#[test]
#[serial]
fn scope_edge_no_launch_after_a_confirmed_absence() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = Fixture::new(parallel, false);
        fixture.seed_stop()?;
        fixture.opts.max_attempts = 2;
        let missing = fixture.bin.join("missing-cargo");
        let error = fixture
            .with_cargo("71", || {
                temp_env::with_var("SHIPPER_CARGO_BIN", Some(missing.as_os_str()), || {
                    run_resume(
                        &fixture.ws,
                        &fixture.opts,
                        &mut CollectingReporter::default(),
                    )
                })
            })
            .expect_err("the second attempt was never launched");
        ensure!(
            error.is::<crate::ops::process::CommandNotLaunched>(),
            "{error:#}"
        );
        ensure!(fixture.registry.hits() == 3 && fixture.cargo_calls() == 1);
        let events = events::events_path(&fixture.state_dir);
        let valid = fs::read_to_string(&events)?;
        ensure!(valid.contains("package_not_launched"));
        let changed = valid
            .lines()
            .map(|line| {
                if line.contains("package_not_launched") {
                    line.replace("\"attempt\":2", "\"attempt\":4")
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        ensure!(valid != changed);
        fs::write(&events, changed)?;
        fixture.opts.max_attempts = 3;
        let mut supplied = fixture.retained()?;
        let result = invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied);
        ensure!(result.is_err() && fixture.registry.hits() == 3 && fixture.cargo_calls() == 1);
        fs::write(&events, valid)?;
        fixture.registry.respond_with(&[200]);
        invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
        ensure!(fixture.registry.hits() == 4 && fixture.cargo_calls() == 1);
        ensure!(fixture.retained()?.attempt_history.len() == 2);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_older_forced_plan_with_reconciliation() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = two_levels(parallel);
        let first_plan = fixture.ws.plan.plan_id.clone();
        fixture.ws.plan.plan_id = "override".to_owned();
        fixture.opts.force_resume = true;
        fixture.opts.resume_from = Some("later-sibling".into());
        fixture.registry.respond_with(&[404, 200]);
        let partial = fixture.with_cargo("1", || {
            run_publish(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(partial.execution_result == ExecutionResult::PartialFailure);
        ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 1);
        let path = state::receipt_path(&fixture.state_dir);
        let original = fs::read(&path)?;
        let digest = hex::encode(Sha256::digest(&original));
        let archive = fixture
            .state_dir
            .join(format!("receipt.prior.{digest}.json"));
        // The previous writer retained the starting plan ID in the
        // snapshot while journal, receipt and reconciliation advanced.
        let mut supplied = fixture.retained()?;
        supplied.plan_id = first_plan;
        state::save_state(&fixture.state_dir, &supplied)?;
        fixture.opts.resume_from = None;
        let saved = fixture.state_dir.join("previous.json");
        fs::rename(&path, &saved)?;
        let before = fixture.snapshot()?;
        let error = invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)
            .expect_err("a finished segment cannot take the direct unfinished path");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(before == fixture.snapshot()?);
        fs::rename(&saved, &path)?;
        let mut unmatched: serde_json::Value = serde_json::from_slice(&original)?;
        unmatched["started_at"] = "2000-01-01T00:00:00Z".into();
        fs::write(&path, serde_json::to_vec(&unmatched)?)?;
        let retained = fixture.snapshot()?;
        let refused = invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)
            .expect_err("the previous override must have its own finished execution");
        ensure!(is_publish_admission_error(&refused), "{refused:#}");
        ensure!(retained == fixture.snapshot()? && !archive.exists());
        ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 1);
        fs::write(&path, original.as_slice())?;
        fixture.registry.respond_with(&[200]);
        invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
        ensure!(fixture.registry.hits() == 3 && fixture.cargo_calls() == 1);
        ensure!(fixture.retained()?.plan_id == fixture.ws.plan.plan_id);
        ensure!(fs::read(archive)? == original);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_mixed_ordinary_retry_after_two_confirmed_absences() -> Result<()> {
    let mut fixture = Fixture::new(true, true);
    fixture.opts.parallel.max_concurrent = 2;
    let first = fixture
        .with_cargo("1", || {
            run_publish(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })
        .expect_err("both workers exhaust the original budget");
    ensure!(
        matches!(
            classify_publish_stop(&first),
            Some(PublishStopClassification::RecoverableNotPublished {
                evidence_consistent: true
            })
        ),
        "{first:#}"
    );
    ensure!(fixture.registry.hits() == 4 && fixture.cargo_calls() == 2);
    fixture.opts.parallel.enabled = false;
    fixture.opts.max_attempts = 2;
    let _ordinary = fixture.with_cargo("1", || {
        temp_env::with_var("SHIPPER_CARGO_STDERR", Some("connection refused"), || {
            run_resume(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })
    });
    let mut supplied = fixture.retained()?;
    ensure!(supplied.packages["demo@0.1.0"].attempts == 2);
    ensure!(supplied.packages["later-sibling@0.1.0"].attempts == 1);
    ensure!(fixture.cargo_calls() == 3);
    fixture.registry.respond_with(&[200, 200]);
    fixture.opts.max_attempts = 3;
    invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
    ensure!(fixture.cargo_calls() == 3);
    Ok(())
}

#[test]
#[serial]
fn scope_edge_direct_replay_with_a_smaller_plan_does_not_strand_a_later_expansion() -> Result<()> {
    let mut fixture = Fixture::new(false, true);
    fixture.registry.respond_with(&[200, 200]);
    let first = fixture.with_cargo("71", || {
        run_publish(
            &fixture.ws,
            &fixture.opts,
            &mut CollectingReporter::default(),
        )
    })?;
    ensure!(first.execution_result == ExecutionResult::Success);
    let active = state::receipt_path(&fixture.state_dir);
    let original = fs::read(&active)?;
    let digest = hex::encode(Sha256::digest(&original));
    let archive = fixture
        .state_dir
        .join(format!("receipt.prior.{digest}.json"));

    let mut supplied = fixture.retained()?;
    let sibling = fixture.ws.plan.packages.pop().context("sibling")?;
    fixture.ws.plan.plan_id = "smaller".into();
    fixture.opts.force_resume = true;
    invoke(
        &fixture,
        Entry::DirectParallel,
        &fixture.opts,
        &mut supplied,
    )?;
    ensure!(supplied.plan_id == "smaller" && fixture.registry.hits() == 2);
    let retained_prior = !active.exists() && archive.exists();

    let mut next = sibling.clone();
    next.name = "third".into();
    fixture.ws.plan.packages.extend([sibling, next]);
    fixture.ws.plan.plan_id = "larger".into();
    fixture.registry.respond_with(&[200]);
    invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
    ensure!(fixture.retained()?.plan_id == "larger");
    ensure!(retained_prior && fs::read(&archive)? == original);
    ensure!(fixture.cargo_calls() == 0 && fixture.registry.hits() == 3);
    Ok(())
}

#[test]
#[serial]
fn scope_edge_older_direct_override_has_no_finalized_receipt() -> Result<()> {
    let mut fixture = Fixture::new(true, false);
    let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
    let original_id = supplied.plan_id.clone();
    state::save_state(&fixture.state_dir, &supplied)?;
    fixture.opts.force_resume = true;
    fixture.ws.plan.plan_id = "direct-override".to_owned();
    fixture.registry.respond_with(&[404, 200]);
    fixture.with_cargo("1", || {
        let registry = test_registry_client(fixture.ws.plan.registry.clone())?;
        parallel::run_publish_parallel(
            &fixture.ws,
            &fixture.opts,
            &mut supplied,
            &fixture.state_dir,
            &registry,
            &mut CollectingReporter::default(),
        )
    })?;
    let active = state::receipt_path(&fixture.state_dir);
    ensure!(!active.exists() && state::reconciliation_path(&fixture.state_dir).exists());
    ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 1);
    // Old direct callers projected the original plan ID and left
    // finalization to the embedding application.
    let mut disk = fixture.retained()?;
    disk.plan_id = original_id;
    state::save_state(&fixture.state_dir, &disk)?;
    let path = events::events_path(&fixture.state_dir);
    let journal = fs::read_to_string(&path)?;
    let invalid = journal.replace("direct-override", "unrelated");
    ensure!(invalid != journal);
    fs::write(&path, invalid)?;
    let retained = fixture.snapshot()?;
    let refusal = invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)
        .expect_err("the newest segment must establish the requested plan");
    ensure!(is_publish_admission_error(&refusal), "{refusal:#}");
    ensure!(retained == fixture.snapshot()?);
    fs::write(&path, journal.as_bytes())?;
    invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
    ensure!(fixture.retained()?.plan_id == fixture.ws.plan.plan_id);
    ensure!(active.exists() && fixture.registry.hits() == 2 && fixture.cargo_calls() == 1);
    Ok(())
}

#[test]
#[serial]
fn scope_edge_older_direct_override_may_leave_an_earlier_partial_receipt() -> Result<()> {
    let mut fixture = two_levels(true);
    let (older, archive) = seed_partial(&fixture)?;
    let active = state::receipt_path(&fixture.state_dir);
    let mut supplied = fixture.retained()?;
    let prior_id = supplied.plan_id.clone();
    fixture.ws.plan.packages.truncate(1);
    fixture.ws.plan.dependencies.clear();
    fixture.ws.plan.plan_id = "direct-replacement".into();
    fixture.opts.force_resume = true;
    fixture.registry.respond_with(&[404, 200]);
    fixture.with_cargo("1", || {
        let registry = test_registry_client(fixture.ws.plan.registry.clone())?;
        parallel::run_publish_parallel(
            &fixture.ws,
            &fixture.opts,
            &mut supplied,
            &fixture.state_dir,
            &registry,
            &mut CollectingReporter::default(),
        )
    })?;
    ensure!(fixture.registry.hits() == 3 && fixture.cargo_calls() == 1);
    // Model the pre-upgrade projection and receipt names. The original
    // direct caller did not replace its predecessor's active receipt.
    fs::rename(&archive, &active)?;
    supplied.plan_id = prior_id;
    state::save_state(&fixture.state_dir, &supplied)?;
    invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
    ensure!(fixture.retained()?.plan_id == fixture.ws.plan.plan_id);
    ensure!(fs::read(archive)? == older && active.exists());
    ensure!(fixture.registry.hits() == 3 && fixture.cargo_calls() == 1);
    Ok(())
}

#[test]
#[serial]
fn scope_edge_changed_plan_cannot_discard_a_retained_pending_package() -> Result<()> {
    let mut fixture = two_levels(false);
    seed_partial(&fixture)?;
    let mut supplied = fixture.retained()?;
    let before = fixture.snapshot()?;
    fixture.ws.plan.packages.remove(0);
    fixture.ws.plan.dependencies.clear();
    fixture.ws.plan.plan_id = "missing-pending".to_owned();
    fixture.opts.force_resume = true;
    for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
        let error = invoke(&fixture, entry, &fixture.opts, &mut supplied)
            .expect_err("a removed pending package still prevents finalization");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(fixture.snapshot()? == before);
        ensure!(fixture.cargo_calls() == 0 && fixture.registry.hits() == 1);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_direct_override_with_a_previous_report() -> Result<()> {
    direct_override_with_prior_artifacts(true)
}

#[test]
#[serial]
fn scope_edge_direct_override_with_a_matching_receipt() -> Result<()> {
    direct_override_with_prior_artifacts(false)
}

fn direct_override_with_prior_artifacts(prior_report: bool) -> Result<()> {
    let mut fixture = two_levels(true);
    let initial_id = fixture.ws.plan.plan_id.clone();
    let active = state::receipt_path(&fixture.state_dir);
    let report_path = state::reconciliation_path(&fixture.state_dir);
    let report = if prior_report {
        // A partial A reconciled its suffix. The next direct caller
        // observes the remaining package via the ordinary precheck.
        fixture.registry.respond_with(&[404, 200]);
        fixture.opts.resume_from = Some("later-sibling".into());
        let receipt = fixture.with_cargo("1", || {
            run_publish(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(receipt.execution_result == ExecutionResult::PartialFailure);
        fixture.opts.resume_from = None;
        fixture.ws.plan.plan_id = "replacement".into();
        fixture.ws.plan.packages.truncate(1);
        fixture.ws.plan.dependencies.clear();
        Some(fs::read(&report_path)?)
    } else {
        // A forced full B completed a suffix, then a direct B
        // invocation opened another segment without finalizing it.
        fixture.ws.plan.plan_id = "replacement".into();
        seed_partial(&fixture)?;
        None
    };
    let bytes = fs::read(&active)?;
    let digest = hex::encode(Sha256::digest(&bytes));
    let archive = fixture
        .state_dir
        .join(format!("receipt.prior.{digest}.json"));
    let mut supplied = fixture.retained()?;
    fixture.opts.force_resume = true;
    fixture.registry.respond_with(&[200]);
    invoke(
        &fixture,
        Entry::DirectParallel,
        &fixture.opts,
        &mut supplied,
    )?;
    let hits = fixture.registry.hits();
    let launches = fixture.cargo_calls();
    let mut disk = fixture.retained()?;
    disk.plan_id = initial_id;
    state::save_state(&fixture.state_dir, &disk)?;
    fs::rename(&archive, &active)?;
    if let Some(original) = report {
        let mut unrelated: serde_json::Value = serde_json::from_slice(&original)?;
        unrelated["plan_id"] = "unrelated".into();
        fs::write(&report_path, serde_json::to_vec(&unrelated)?)?;
        let before = fixture.snapshot()?;
        let error = invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)
            .expect_err("the old report must come from the journal's writer");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(before == fixture.snapshot()?);
        fs::write(&report_path, original)?;
    } else {
        let mut unrelated: serde_json::Value = serde_json::from_slice(&bytes)?;
        unrelated["started_at"] = "2000-01-01T00:00:00Z".into();
        fs::write(&active, serde_json::to_vec(&unrelated)?)?;
        let before = fixture.snapshot()?;
        let error = invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)
            .expect_err("a later open execution cannot bless an unrelated receipt");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(before == fixture.snapshot()?);
        fs::write(&active, &bytes)?;
    }
    invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
    ensure!(fixture.retained()?.plan_id == "replacement");
    ensure!(fs::read(archive)? == bytes);
    ensure!(fixture.registry.hits() == hits && fixture.cargo_calls() == launches);
    Ok(())
}

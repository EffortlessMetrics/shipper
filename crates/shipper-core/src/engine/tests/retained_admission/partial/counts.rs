//! Exercise historical receipt retention with the real journal and writers.

use super::*;
use std::collections::BTreeSet;

fn append_start(fixture: &Fixture) -> Result<()> {
    let path = events::events_path(&fixture.state_dir);
    let original = events::EventLog::read_from_file(&path)?;
    let mut copy = events::EventLog::new();
    for event in original
        .all_events()
        .iter()
        .take_while(|e| e.package == "all")
    {
        copy.record(event.clone());
    }
    ensure!(
        copy.all_events()
            .iter()
            .any(|e| matches!(e.event_type, EventType::PlanCreated { .. }))
    );
    copy.write_to_file(&path)
}

fn refuse_count(fixture: &Fixture, original: &[u8], count: u32) -> Result<()> {
    let mut receipt: Receipt = serde_json::from_slice(original)?;
    ensure!(receipt.packages.len() == 1);
    receipt.packages[0].attempts = count;
    let bytes = serde_json::to_vec(&receipt)?;
    let active = state::receipt_path(&fixture.state_dir);
    fs::write(&active, &bytes)?;
    let names = || -> Result<BTreeSet<_>> {
        Ok(fs::read_dir(&fixture.state_dir)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<std::io::Result<_>>()?)
    };
    let existing = names()?;
    let retained = fixture.snapshot()?;
    let mut supplied = fixture.retained()?;
    let before = (fixture.registry.hits(), fixture.cargo_calls());
    for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
        let result = invoke(fixture, entry, &fixture.opts, &mut supplied);
        ensure!(
            retained == fixture.snapshot()? && names()? == existing,
            "{entry:?} changed evidence"
        );
        ensure!((fixture.registry.hits(), fixture.cargo_calls()) == before);
        let error = result.expect_err("missing count proof");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(
            format!("{error:#}").contains("receipt attempt count"),
            "{error:#}"
        );
    }
    fs::write(active, original)?;
    Ok(())
}

#[test]
#[serial]
fn receipt_history_a_new_start_cannot_hide_altered_partial_counts() -> Result<()> {
    for parallel in [false, true] {
        let fixture = two_levels(parallel);
        let (original, history) = seed_partial(&fixture)?;
        append_start(&fixture)?;
        refuse_count(&fixture, &original, 8)?;
        fixture.registry.respond_with(&[200]);
        let mut supplied = fixture.retained()?;
        invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
        ensure!(fs::read(history)? == original);
        ensure!(fixture.cargo_calls() == 0 && fixture.registry.hits() == 2);
    }
    Ok(())
}

#[test]
#[serial]
fn receipt_history_offline_rebuild_preserves_a_terminal_resume_skip() -> Result<()> {
    use crate::state::rebuild::{StateRebuildOptions, rebuild_state_file_from_events};
    for parallel in [false, true] {
        for already_present in [false, true] {
            let fixture = Fixture::new(parallel, false);
            fixture
                .registry
                .respond_with(if already_present { &[200] } else { &[404, 200] });
            fixture.with_cargo("0", || {
                run_publish(
                    &fixture.ws,
                    &fixture.opts,
                    &mut CollectingReporter::default(),
                )
            })?;
            let mut state = fixture.retained()?;
            let prior = state.packages["demo@0.1.0"].clone();
            ensure!(prior.attempts == u32::from(!already_present));
            invoke(&fixture, Entry::Resume, &fixture.opts, &mut state)?;
            let mut rebuilt = rebuild_state_file_from_events(
                &fixture.state_dir,
                StateRebuildOptions::new(state.registry.clone()),
            )?;
            ensure!(
                rebuilt.packages["demo@0.1.0"].state == prior.state,
                "offline rebuild replaced a terminal disposition"
            );
            ensure!(rebuilt.packages["demo@0.1.0"].attempts == prior.attempts);
            invoke(&fixture, Entry::Resume, &fixture.opts, &mut rebuilt)?;
            ensure!(fixture.cargo_calls() == usize::from(!already_present));
            ensure!(fixture.registry.hits() == if already_present { 1 } else { 2 });
        }
    }
    Ok(())
}

#[test]
#[serial]
fn receipt_history_conclusive_absence_then_visibility_preserves_the_legacy_count() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = Fixture::new(parallel, false);
        let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
        let progress = supplied.packages.get_mut("demo@0.1.0").context("demo")?;
        progress.state = PackageState::Ambiguous {
            message: "prior upload".into(),
        };
        progress.attempts = 1;
        state::save_state(&fixture.state_dir, &supplied)?;
        fixture.registry.respond_with(&[404]);
        let stopped = fixture.with_cargo("71", || {
            run_resume(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        });
        ensure!(
            fixture.registry.hits() == 1 && fixture.cargo_calls() == 0,
            "{stopped:?}"
        );
        let path = events::events_path(&fixture.state_dir);
        let log = events::EventLog::read_from_file(&path)?;
        ensure!(
            log.all_events().iter().any(|e| matches!(
                e.event_type,
                EventType::PublishReconciled {
                    outcome: crate::types::ReconciliationOutcome::NotPublished { .. }
                }
            )),
            "{stopped:?}"
        );
        fixture.registry.respond_with(&[200]);
        fixture.opts.max_attempts = 2;
        let receipt = fixture.with_cargo("71", || {
            run_resume(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(receipt.execution_result == ExecutionResult::Success);
        ensure!(receipt.packages[0].attempts == 1);
        ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 0);
        ensure!(fixture.retained()?.packages["demo@0.1.0"].attempts == 1);
        let original = fs::read(state::receipt_path(&fixture.state_dir))?;
        append_start(&fixture)?;
        for count in [0, 8] {
            refuse_count(&fixture, &original, count)?;
        }
    }
    Ok(())
}

#[test]
#[serial]
fn receipt_history_missing_header_cannot_borrow_the_current_count() -> Result<()> {
    for parallel in [false, true] {
        let fixture = two_levels(parallel);
        let (original, _) = seed_partial(&fixture)?;
        append_start(&fixture)?;
        let mut altered: Receipt = serde_json::from_slice(&original)?;
        altered.started_at += jiff::SignedDuration::from_hours(24);
        refuse_count(&fixture, &serde_json::to_vec(&altered)?, 0)?;
    }
    Ok(())
}

#[test]
#[serial]
fn receipt_history_legacy_visibility_keeps_the_independent_state_count() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = Fixture::new(parallel, false);
        fixture.opts.readiness.enabled = true;
        fixture.opts.readiness.method = crate::types::ReadinessMethod::Api;
        let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
        let progress = supplied.packages.get_mut("demo@0.1.0").context("demo")?;
        progress.state = PackageState::Uploaded;
        progress.attempts = 1;
        state::save_state(&fixture.state_dir, &supplied)?;
        fixture.registry.respond_with(&[200]);
        invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
        let original = fs::read(state::receipt_path(&fixture.state_dir))?;
        append_start(&fixture)?;
        for count in [0, 8] {
            refuse_count(&fixture, &original, count)?;
        }
        // A later attempt for this key would make the original value
        // unknowable. Neither the old nor the current counter can prove it.
        let journal = events::events_path(&fixture.state_dir);
        let mut changed_log = events::EventLog::read_from_file(&journal)?;
        changed_log.record(PublishEvent {
            timestamp: Timestamp::now(),
            package: "demo@0.1.0".into(),
            event_type: EventType::PackageAttempted {
                attempt: 2,
                max_attempts: 2,
                command: "cargo publish".into(),
            },
        });
        let mut changed = fixture.retained()?;
        changed
            .packages
            .get_mut("demo@0.1.0")
            .context("demo")?
            .attempts = 2;
        let mut old: Receipt = serde_json::from_slice(&original)?;
        for count in [0, 1, 2] {
            old.packages[0].attempts = count;
            let error = crate::state::consistency::verify_retained_receipt_counts(
                &journal,
                &changed_log,
                &changed,
                &old,
            )
            .expect_err("no independent prior counter survives");
            ensure!(
                error
                    .to_string()
                    .contains("unproven after a later numbered attempt"),
                "{error:#}"
            );
        }
        invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
        ensure!(fixture.cargo_calls() == 0 && fixture.registry.hits() == 1);
    }
    Ok(())
}

#[test]
#[serial]
fn historical_count_survives_an_interrupted_precheck() -> Result<()> {
    for parallel in [false, true] {
        for prior in [
            PackageState::Uploaded,
            PackageState::Ambiguous {
                message: "prior upload".into(),
            },
            PackageState::Failed {
                class: ErrorClass::Ambiguous,
                message: "prior upload".into(),
            },
        ] {
            let mut fixture = Fixture::new(parallel, false);
            fixture.opts.readiness.enabled = true;
            fixture.opts.readiness.method = crate::types::ReadinessMethod::Api;
            let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
            let progress = supplied.packages.get_mut("demo@0.1.0").context("demo")?;
            progress.state = prior.clone();
            progress.attempts = 1;
            state::save_state(&fixture.state_dir, &supplied)?;
            // Retain the real prefix through the package start. The old
            // state has not changed at this boundary.
            fixture.registry.respond_with(&[200]);
            let retained = fixture.snapshot()?;
            invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
            ensure!(fixture.registry.hits() == 1 && fixture.cargo_calls() == 0);
            let path = events::events_path(&fixture.state_dir);
            let log = events::EventLog::read_from_file(&path)?;
            let mut prefix = events::EventLog::new();
            for event in log.all_events() {
                prefix.record(event.clone());
                if matches!(event.event_type, EventType::PackageStarted { .. }) {
                    break;
                }
            }
            ensure!(
                matches!(
                    prefix.all_events().last().map(|e| &e.event_type),
                    Some(EventType::PackageStarted { .. })
                ),
                "{prior:?}"
            );
            fixture.restore(&retained)?;
            fs::write(&path, [])?;
            prefix.write_to_file(&path)?;
            fixture.opts.max_attempts = 2;
            fixture.registry.respond_with(&[200]);
            let receipt = fixture
                .with_cargo("0", || {
                    run_resume(
                        &fixture.ws,
                        &fixture.opts,
                        &mut CollectingReporter::default(),
                    )
                })
                .with_context(|| format!("resume after PackageStarted for {prior:?}"))?;
            ensure!(receipt.execution_result == ExecutionResult::Success);
            ensure!(receipt.packages[0].attempts == 1);
            ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 0);
        }
    }
    Ok(())
}

#[test]
#[serial]
fn failed_count_requires_a_numbered_attempt_before_another_precheck() -> Result<()> {
    for parallel in [false, true] {
        for class in [ErrorClass::Retryable, ErrorClass::Permanent] {
            let mut fixture = Fixture::new(parallel, false);
            fixture.opts.max_attempts = 2;
            let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
            let progress = supplied.packages.get_mut("demo@0.1.0").context("demo")?;
            progress.state = PackageState::Failed {
                class,
                message: "prior failure".into(),
            };
            progress.attempts = 1;
            state::save_state(&fixture.state_dir, &supplied)?;
            fixture.registry.respond_with(&[200]);
            for started in [false, true] {
                if started {
                    let mut prefix = events::EventLog::new();
                    prefix.record(PublishEvent {
                        timestamp: Timestamp::now(),
                        package: "demo@0.1.0".into(),
                        event_type: EventType::PackageStarted {
                            name: "demo".into(),
                            version: "0.1.0".into(),
                        },
                    });
                    prefix.write_to_file(&events::events_path(&fixture.state_dir))?;
                }
                let retained = fixture.snapshot()?;
                for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
                    let result = invoke(&fixture, entry, &fixture.opts, &mut supplied);
                    ensure!(
                        fixture.registry.hits() == 0 && fixture.cargo_calls() == 0,
                        "unproved failed count reached registry or Cargo via {entry:?}: {result:?}"
                    );
                    ensure!(fixture.snapshot()? == retained);
                    let error = result.expect_err("a failed attempt needs numbered evidence");
                    ensure!(is_publish_admission_error(&error), "{error:#}");
                    ensure!(
                        format!("{error:#}").contains("attempt count drift"),
                        "{error:#}"
                    );
                }
            }
        }
    }
    Ok(())
}

// Stop after the first retryable Cargo call and retain the exact Pending
// projection from the real backoff checkpoint. A lower ceiling then emits
// a partial receipt. A subsequent invocation has one remaining attempt.
fn seed_backoff(fixture: &Fixture) -> Result<()> {
    let saved = fixture.state_dir.with_file_name("backoff.json");
    let observed = saved.clone();
    let _fault = crate::state::file_sync_test_support::observe(&fixture.state_dir, move |path| {
        if path.file_name().and_then(|name| name.to_str()) == Some("state.tmp") {
            let bytes = fs::read(path)?;
            let projection: ExecutionState =
                serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
            if projection
                .attempt_history
                .last()
                .is_some_and(|a| a.next_attempt_at.is_some())
            {
                fs::write(&observed, bytes)?;
                return Err(std::io::Error::other("save the exact backoff projection"));
            }
        }
        Ok(())
    });
    let error = fixture
        .with_cargo("42", || {
            temp_env::with_var(
                "SHIPPER_CARGO_STDERR",
                Some("connection reset by peer"),
                || {
                    run_publish(
                        &fixture.ws,
                        &fixture.opts,
                        &mut CollectingReporter::default(),
                    )
                },
            )
        })
        .expect_err("interrupt before the retry");
    ensure!(
        format!("{error:#}").contains("save the exact backoff projection"),
        "{error:#}"
    );
    fs::copy(saved, state::state_path(&fixture.state_dir))?;
    ensure!(fixture.cargo_calls() == 1);
    Ok(())
}

#[test]
#[serial]
fn receipt_history_checks_the_whole_prefix_even_when_headers_collide() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = two_levels(parallel);
        fixture.opts.resume_from = Some("later-sibling".into());
        fixture.opts.max_attempts = 2;
        seed_backoff(&fixture)?;
        fixture.opts.max_attempts = 1;
        let first = fixture.with_cargo("71", || {
            run_resume(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(first.execution_result == ExecutionResult::PartialFailure);
        ensure!(first.packages[0].attempts == 1 && fixture.cargo_calls() == 1);
        let path = state::receipt_path(&fixture.state_dir);
        let original = fs::read(&path)?;
        fixture.opts.max_attempts = 2;
        fixture.registry.respond_with(&[404, 200]);
        let second = fixture.with_cargo("0", || {
            run_resume(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(second.execution_result == ExecutionResult::PartialFailure);
        ensure!(second.packages[0].attempts == 2 && fixture.cargo_calls() == 2);
        let archive = fixture.state_dir.join(format!(
            "receipt.prior.{}.json",
            hex::encode(Sha256::digest(&original))
        ));
        // Model the earlier direct writer which left the older active name.
        fs::rename(&archive, &path)?;
        ensure!(fs::read(&path)? == original);
        refuse_count(&fixture, &original, 2)?;
        let journal = events::events_path(&fixture.state_dir);
        let good = fs::read(&journal)?;
        let log = events::EventLog::read_from_file(&journal)?;
        let mut collision = events::EventLog::new();
        for mut event in log.all_events().iter().cloned() {
            if matches!(event.event_type, EventType::ExecutionStarted)
                && event.timestamp == second.started_at
            {
                event.timestamp = first.started_at;
            }
            collision.record(event);
        }
        // EventLog writes append, so replace the disposable fixture first.
        fs::write(&journal, [])?;
        collision.write_to_file(&journal)?;
        for count in [1, 2] {
            refuse_count(&fixture, &original, count)?;
        }
        let mut latest = second;
        latest.started_at = first.started_at;
        let error = crate::state::consistency::verify_finalization_consistency(
            &journal,
            &fixture.retained()?,
            &latest,
            None,
        )
        .expect_err("inspection must not choose the most recent colliding header");
        ensure!(
            error.to_string().contains("receipt attempt count"),
            "{error:#}"
        );
        fs::write(&journal, good)?;
        fixture.opts.resume_from = None;
        fixture.registry.respond_with(&[200]);
        let mut supplied = fixture.retained()?;
        invoke(&fixture, Entry::Resume, &fixture.opts, &mut supplied)?;
        ensure!(fixture.cargo_calls() == 2 && fs::read(archive)? == original);
    }
    Ok(())
}

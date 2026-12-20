//! A replay maximum can hide a reset counter across execution segments.
use super::*;

fn refuse_before_effects(
    fixture: &Fixture,
    state: &mut ExecutionState,
    log: &events::EventLog,
) -> Result<()> {
    let path = events::events_path(&fixture.state_dir);
    state::save_state(&fixture.state_dir, state)?;
    log.write_to_file(&path)?;
    let original = fixture.snapshot()?;
    for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
        let result = invoke(fixture, entry, &fixture.opts, state);
        ensure!(
            fixture.registry.hits() == 0 && fixture.cargo_calls() == 0,
            "{entry:?} acted on an unproved count: {result:?}"
        );
        ensure!(fixture.snapshot()? == original);
        let error = result.expect_err("the attempt history must be checked before dispatch");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(
            format!("{error:#}").contains("attempt count drift"),
            "{error:#}"
        );
    }
    let error = crate::state::consistency::verify_unfinished_consistency(&path, state, None)
        .expect_err("unfinished consistency must reject the same count");
    ensure!(
        format!("{error:#}").contains("attempt count drift"),
        "{error:#}"
    );
    Ok(())
}

fn record(log: &mut events::EventLog, event_type: EventType) {
    log.record(PublishEvent {
        timestamp: Timestamp::now(),
        package: "demo@0.1.0".into(),
        event_type,
    });
}

#[test]
#[serial]
fn retained_attempt_numbers_are_independent_and_can_start_above_one() -> Result<()> {
    let fixture = Fixture::new(false, true);
    let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
    let mut log = events::EventLog::new();
    for (name, attempt) in [
        ("demo", 2),
        ("later-sibling", 1),
        ("demo", 3),
        ("later-sibling", 2),
    ] {
        let package = format!("{name}@0.1.0");
        supplied
            .packages
            .get_mut(&package)
            .context("fixture package")?
            .attempts = attempt;
        log.record(PublishEvent {
            timestamp: Timestamp::now(),
            package,
            event_type: EventType::PackageAttempted {
                attempt,
                command: format!("cargo publish -p {name}"),
                max_attempts: 3,
            },
        });
    }
    let path = events::events_path(&fixture.state_dir);
    log.write_to_file(&path)?;
    crate::state::consistency::verify_retained_attempt_counts(&path, &supplied, &log)
}

#[test]
#[serial]
fn retained_attempt_numbers_must_increase_across_invocations() -> Result<()> {
    for parallel in [false, true] {
        for numbers in [&[1, 1][..], &[2, 1], &[0]] {
            let mut fixture = Fixture::new(parallel, false);
            let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
            let progress = supplied.packages.get_mut("demo@0.1.0").context("demo")?;
            // The old parallel writer could restart at 1. Even a state
            // matching the journal maximum cannot justify another upload.
            progress.attempts = numbers.iter().copied().max().unwrap();
            progress.state = PackageState::Failed {
                class: ErrorClass::Permanent,
                message: "permanent failure".into(),
            };
            fixture.opts.max_attempts = progress.attempts + 1;
            let mut log = events::EventLog::new();
            for &attempt in numbers {
                log.record(PublishEvent {
                    timestamp: Timestamp::now(),
                    package: "all".into(),
                    event_type: EventType::ExecutionStarted,
                });
                record(
                    &mut log,
                    EventType::PackageStarted {
                        name: "demo".into(),
                        version: "0.1.0".into(),
                    },
                );
                record(
                    &mut log,
                    EventType::PackageAttempted {
                        attempt,
                        command: "cargo publish -p demo".into(),
                        max_attempts: fixture.opts.max_attempts,
                    },
                );
                record(
                    &mut log,
                    EventType::PackageFailed {
                        class: ErrorClass::Permanent,
                        message: "permanent failure".into(),
                    },
                );
            }
            refuse_before_effects(&fixture, &mut supplied, &log)?;
        }
    }
    Ok(())
}

#[test]
#[serial]
fn retained_pending_count_requires_absence_to_remain_current() -> Result<()> {
    let fixture = Fixture::new(false, false);
    let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
    supplied
        .packages
        .get_mut("demo@0.1.0")
        .context("demo")?
        .attempts = 1;
    let mut log = events::EventLog::new();
    record(
        &mut log,
        EventType::PublishReconciled {
            outcome: crate::types::ReconciliationOutcome::NotPublished {
                attempts: 1,
                elapsed_ms: 1,
            },
        },
    );
    let path = events::events_path(&fixture.state_dir);
    let check = |log: &events::EventLog| {
        crate::state::consistency::verify_retained_attempt_counts(&path, &supplied, log)
    };
    check(&log)?;
    record(
        &mut log,
        EventType::ReadinessComplete {
            duration_ms: 1,
            attempts: 1,
        },
    );
    let error = check(&log).expect_err("later visibility supersedes the old absence");
    ensure!(
        error.to_string().contains("attempt count drift"),
        "{error:#}"
    );
    Ok(())
}

#[test]
#[serial]
fn retained_pending_count_cannot_borrow_a_visibility_check() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = Fixture::new(parallel, false);
        fixture.opts.max_attempts = 2;
        let mut supplied = init_state(&fixture.ws, &fixture.state_dir)?;
        supplied
            .packages
            .get_mut("demo@0.1.0")
            .context("demo")?
            .attempts = 1;
        let mut log = events::EventLog::new();
        for event_type in [
            EventType::PackageStarted {
                name: "demo".into(),
                version: "0.1.0".into(),
            },
            EventType::ReadinessStarted {
                method: crate::types::ReadinessMethod::Api,
            },
            EventType::ReadinessComplete {
                duration_ms: 1,
                attempts: 1,
            },
        ] {
            record(&mut log, event_type);
        }
        refuse_before_effects(&fixture, &mut supplied, &log)?;
    }
    Ok(())
}

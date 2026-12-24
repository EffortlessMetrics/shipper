//! v0.4.0 scheduled ordinary retries before saving the Cargo detail.
//! It also saved Uploaded immediately before recording readiness.
use super::*;
use crate::state::upload_evidence::UploadWitness;
use shipper_types::{ReadinessMethod, RegistryPolicyEvidence, RegistryPolicyPosture};

const A: &str = "a@1.0.0";

fn event(package: &str, event_type: EventType) -> PublishEvent {
    PublishEvent {
        timestamp: Timestamp::now(),
        package: package.into(),
        event_type,
    }
}
fn attempt(attempt: u32) -> PublishEvent {
    event(
        A,
        EventType::PackageAttempted {
            attempt,
            max_attempts: 0,
            command: "cargo publish -p a".into(),
        },
    )
}
fn output() -> PublishEvent {
    event(
        A,
        EventType::PackageOutput {
            stdout_tail: String::new(),
            stderr_tail: String::new(),
        },
    )
}
fn start() -> PublishEvent {
    event(
        A,
        EventType::PackageStarted {
            name: "a".into(),
            version: "1.0.0".into(),
        },
    )
}
fn readiness() -> PublishEvent {
    event(
        A,
        EventType::ReadinessStarted {
            method: ReadinessMethod::Api,
        },
    )
}
fn journal(mut events: Vec<PublishEvent>) -> EventLog {
    let mut log = EventLog::new();
    let at = Timestamp::now();
    for (i, e) in events.iter_mut().enumerate() {
        e.timestamp = at + SignedDuration::from_secs(i as i64 * 3);
    }
    for e in events {
        log.record(e);
    }
    log
}
fn second_attempt(events: Vec<PublishEvent>, allowed: bool) -> Result<()> {
    let log = journal(events);
    let state = rebuild_state_from_log(
        Path::new(EVENTS_FILE),
        &log,
        StateRebuildOptions::new(Registry::crates_io()),
    )?;
    let witness = UploadWitness::by_package(&log, &state)[A];
    let progress = &state.packages[A];
    assert_eq!(progress.attempts, 2);
    assert_eq!(progress.state, PackageState::Uploaded);
    assert_eq!(
        witness.permits(Some(progress), &state.attempt_history),
        allowed
    );
    assert_eq!(witness.acknowledges(progress), allowed);
    Ok(())
}

fn retry() -> Vec<PublishEvent> {
    let at = Timestamp::now() + SignedDuration::from_secs(30);
    vec![
        plan_created_event(),
        attempt(1),
        output(),
        event(
            A,
            EventType::RetryScheduled {
                attempt: 1,
                max_attempts: 2,
                reason: ErrorClass::Retryable,
                message: "transient".into(),
                delay_ms: 10,
                next_attempt_at: at,
            },
        ),
        event(
            A,
            EventType::PublishWaiting {
                reason: "retry backoff".into(),
                delay_ms: 10,
                until: at,
            },
        ),
        event(
            A,
            EventType::RetryBackoffStarted {
                attempt: 1,
                max_attempts: 2,
                reason: ErrorClass::Retryable,
                message: "transient".into(),
                delay_ms: 10,
                next_attempt_at: at,
            },
        ),
        attempt(2),
        output(),
        readiness(),
    ]
}

#[test]
fn legacy_backoff_needs_a_complete_retryable_sequence_on_the_same_version() -> Result<()> {
    let valid = retry();
    second_attempt(valid.clone(), true)?;
    let mut rate_limited = valid.clone();
    rate_limited.insert(
        3,
        event(
            A,
            EventType::RateLimitObserved {
                is_new_crate: true,
                retry_after_ms: None,
                message: "transient".into(),
            },
        ),
    );
    second_attempt(rate_limited, true)?;
    for index in 2..=5 {
        let mut damaged = valid.clone();
        damaged.remove(index);
        second_attempt(damaged, false)?;
        let mut peer = valid.clone();
        peer[index].package = "a@2.0.0".into();
        second_attempt(peer, false)?;
    }
    let mut ambiguous = valid.clone();
    if let EventType::RetryScheduled { reason, .. } = &mut ambiguous[3].event_type {
        *reason = ErrorClass::Ambiguous;
    }
    second_attempt(ambiguous, false)?;
    let mut shifted = valid.clone();
    if let EventType::RetryBackoffStarted {
        next_attempt_at, ..
    } = &mut shifted[5].event_type
    {
        *next_attempt_at += SignedDuration::from_millis(1);
    }
    second_attempt(shifted, false)?;
    let mut modern = valid;
    if let EventType::PackageAttempted { max_attempts, .. } = &mut modern[6].event_type {
        *max_attempts = 2;
    }
    modern.push(event(A, EventType::PackageUploaded));
    second_attempt(modern, false)
}

#[test]
fn legacy_retry_after_repeated_ambiguity_needs_absence_and_another_execution() -> Result<()> {
    let failed = || {
        event(
            A,
            EventType::PackageFailed {
                class: ErrorClass::Ambiguous,
                message: "unconfirmed".into(),
            },
        )
    };
    let valid = vec![
        plan_created_event(),
        attempt(1),
        output(),
        failed(),
        event(
            A,
            EventType::PublishReconciling {
                method: ReadinessMethod::Api,
            },
        ),
        event(
            A,
            EventType::PublishReconciled {
                outcome: ReconciliationOutcome::NotPublished {
                    attempts: 1,
                    elapsed_ms: 2,
                },
            },
        ),
        failed(),
        event("all", EventType::ExecutionStarted),
        plan_created_event(),
        start(),
        attempt(2),
        output(),
        readiness(),
    ];
    second_attempt(valid.clone(), true)?;
    // A v0.4 parallel run may have other packages in flight through
    // reconciliation. A later sequential invocation can retry this key.
    for index in 2..=7 {
        let mut interleaved = valid.clone();
        interleaved.insert(
            index,
            event(
                "b@1.0.0",
                EventType::PackageSkipped {
                    reason: "already published".into(),
                },
            ),
        );
        second_attempt(interleaved, true)?;
        for boundary in [
            output(),
            event("all", EventType::ExecutionStarted),
            event(
                "all",
                EventType::ExecutionFinished {
                    result: ExecutionResult::PartialFailure,
                },
            ),
            event("b@1.0.0", EventType::PackageUploaded),
        ] {
            let mut damaged = valid.clone();
            damaged.insert(index, boundary);
            let proof = crate::state::upload_evidence::legacy::continuations;
            assert!(!proof(&journal(damaged)).contains_key(&(A, 1)));
        }
    }
    for index in [2, 3, 4, 5, 7, 8, 9] {
        let mut damaged = valid.clone();
        damaged.remove(index);
        second_attempt(damaged, false)?;
    }
    let mut different = valid.clone();
    if let EventType::PackageFailed { message, .. } = &mut different[6].event_type {
        *message = "another result".into();
    }
    second_attempt(different, false)?;
    let mut unknown = valid;
    unknown[5] = event(
        A,
        EventType::PublishReconciled {
            outcome: ReconciliationOutcome::StillUnknown {
                attempts: 1,
                elapsed_ms: 2,
                reason: "retry later".into(),
            },
        },
    );
    second_attempt(unknown, false)
}

fn verify_recorded_ends(events: Vec<PublishEvent>, ceiling: u32) -> Result<()> {
    let dir = tempdir()?;
    let path = events_path(dir.path());
    let log = journal(events);
    log.write_to_file(&path)?;
    let mut state =
        rebuild_state_from_events(&path, StateRebuildOptions::new(Registry::crates_io()))?;
    for detail in &mut state.attempt_history {
        // Sample before the output, as in the actual writer.
        detail.ended_at = detail.started_at + SignedDuration::from_secs(1);
        detail.max_attempts = ceiling;
    }
    let receipt = receipt(
        state
            .packages
            .values()
            .map(|progress| {
                let mut row =
                    package_receipt(&progress.name, &progress.version, PackageState::Published);
                row.attempts = progress.attempts;
                row
            })
            .collect(),
    );
    verify_unfinished_consistency(&path, &state, None)?;
    verify_finalization_consistency(&path, &state, &receipt, None)?;
    let first = &mut state.attempt_history[0];
    let output = log
        .all_events()
        .iter()
        .find(|event| matches!(event.event_type, EventType::PackageOutput { .. }))
        .expect("first Cargo output");
    first.ended_at = output.timestamp + SignedDuration::from_millis(1);
    let error = verify_finalization_consistency(&path, &state, &receipt, None)
        .expect_err("the old writer sampled before the output");
    assert!(
        error.to_string().contains("attempt_history drift"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn legacy_transient_retry_preserves_both_original_cargo_completion_times() -> Result<()> {
    let mut events = retry();
    events.push(published_event("a", "1.0.0"));
    verify_recorded_ends(events, 2)
}

fn split_upload() -> Vec<PublishEvent> {
    vec![
        plan_created_event(),
        attempt(1),
        output(),
        event("all", EventType::ExecutionStarted),
        event(
            "all",
            EventType::RegistryPolicyApplied {
                evidence: RegistryPolicyEvidence {
                    posture: RegistryPolicyPosture::PublicDefault,
                    allow_private: false,
                    allow_loopback: false,
                    credential_authority: "crates.io".into(),
                    index_authority: "index.crates.io".into(),
                },
            },
        ),
        plan_created_event(),
        start(),
        readiness(),
        published_event("a", "1.0.0"),
    ]
}

#[test]
fn legacy_save_before_readiness_can_finalize_after_a_modern_visibility_check() -> Result<()> {
    verify_recorded_ends(split_upload(), 2)
}

#[test]
fn legacy_parallel_peer_can_finish_between_an_attempt_and_its_output() -> Result<()> {
    let mut events = split_upload();
    let mut peer = vec![
        attempt(1),
        output(),
        readiness(),
        published_event("b", "1.0.0"),
    ];
    for event in &mut peer {
        event.package = "b@1.0.0".into();
    }
    // The peer finishes first in both the saved history and the journal.
    events.insert(1, peer.remove(0));
    events.splice(3..3, peer);
    verify_recorded_ends(events, 2)
}

#[test]
fn legacy_visibility_proof_cannot_cross_dispositions_or_another_execution() {
    use crate::state::upload_evidence::legacy::continuations;
    for boundary in [
        output(),
        event(
            A,
            EventType::PackageFailed {
                class: ErrorClass::Ambiguous,
                message: "unconfirmed".into(),
            },
        ),
        event("all", EventType::ExecutionStarted),
        event(
            "all",
            EventType::ExecutionFinished {
                result: ExecutionResult::PartialFailure,
            },
        ),
        event("b@1.0.0", EventType::PackageUploaded),
    ] {
        let mut events = split_upload();
        events.insert(3, boundary);
        assert!(continuations(&journal(events)).is_empty());
    }
}

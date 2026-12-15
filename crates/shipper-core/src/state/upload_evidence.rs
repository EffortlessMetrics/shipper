//! Per-package upload evidence shared by admission, execution, and replay.

pub(super) mod legacy;

use std::collections::{BTreeMap, BTreeSet};

use crate::types::{
    AttemptDetail, ErrorClass, EventType, ExecutionState, PackageProgress, PackageState,
    ReconciliationOutcome,
};

#[derive(Clone, Copy, Default)]
pub(crate) enum UploadWitness {
    #[default]
    None,
    Attempted {
        number: u32,
        legacy: bool,
        output_recorded: bool,
    },
    Unconfirmed {
        number: Option<u32>,
        ambiguous: bool,
    },
    Disposed,
    NotLaunched(u32),
    Uploaded,
    LegacyUploaded {
        number: u32,
        retry: LegacyRetry,
    },
    LegacyVisibilityFailed(u32),
    ConflictingAttempt,
    Terminal,
}

// v0.4.0 charged visibility-only retries to the saved counter. Only a
// matching old schedule, wait, backoff and the next readiness start prove
// another loop. They never establish an additional Cargo invocation.
#[derive(Clone, Copy)]
pub(crate) enum LegacyRetry {
    Checking,
    Timeout,
    Scheduled(LegacyWait),
    Waiting(LegacyWait),
    Backoff,
    Closed,
}

#[derive(Clone, Copy)]
pub(crate) struct LegacyWait {
    limit: u32,
    delay_ms: u64,
    until: chrono::DateTime<chrono::Utc>,
    message: &'static str,
}

impl LegacyRetry {
    fn observe(self, number: u32, event: &EventType) -> (u32, Self) {
        const TIMEOUT: &str =
            "published locally, but version not observed on registry within timeout";
        const PROBE_ERROR: &str = "readiness check failed";
        let next = match (self, event) {
            (
                Self::Checking,
                EventType::ReadinessPoll { .. } | EventType::ReadinessPollScheduled { .. },
            ) => Self::Checking,
            (Self::Checking, EventType::ReadinessTimeout { .. }) => Self::Timeout,
            (
                Self::Checking | Self::Timeout,
                EventType::RetryScheduled {
                    attempt,
                    max_attempts,
                    reason: ErrorClass::Ambiguous,
                    delay_ms,
                    next_attempt_at,
                    message,
                },
            ) if *attempt == number && number > 0 && attempt < max_attempts => {
                // The parallel single probe reported errors without writing
                // ReadinessTimeout. A missing timeout on its own is not proof.
                let expected = if matches!(self, Self::Timeout) {
                    TIMEOUT
                } else {
                    PROBE_ERROR
                };
                if message != expected {
                    return (number, Self::Closed);
                }
                Self::Scheduled(LegacyWait {
                    limit: *max_attempts,
                    delay_ms: *delay_ms,
                    until: *next_attempt_at,
                    message: expected,
                })
            }
            (
                Self::Scheduled(wait),
                EventType::PublishWaiting {
                    reason,
                    delay_ms,
                    until,
                },
            ) if reason == "retry backoff"
                && wait.delay_ms == *delay_ms
                && wait.until == *until =>
            {
                Self::Waiting(wait)
            }
            (
                Self::Waiting(wait),
                EventType::RetryBackoffStarted {
                    attempt,
                    max_attempts,
                    reason: ErrorClass::Ambiguous,
                    delay_ms,
                    next_attempt_at,
                    message,
                },
            ) if *attempt == number
                && *max_attempts == wait.limit
                && wait.delay_ms == *delay_ms
                && wait.until == *next_attempt_at
                && message == wait.message =>
            {
                Self::Backoff
            }
            (Self::Backoff, EventType::ReadinessStarted { .. }) => {
                // The matching schedule proved number < max_attempts.
                return (number + 1, Self::Checking);
            }
            _ => Self::Closed,
        };
        (number, next)
    }
}

// An absent limit can identify the v0.4 format only in the historical
// prefix. All packages in the log share the writer boundary.
pub(super) fn marks_modern_writer(event: &EventType) -> bool {
    matches!(
        event,
        EventType::PackageAttempted {
            max_attempts: 1..,
            ..
        } | EventType::PackageUploaded
            | EventType::PackageNotLaunched { .. }
            | EventType::PackageUploadUnconfirmed { .. }
            | EventType::PackageCleanupIncomplete { .. }
            | EventType::ExecutionStopped { .. }
            | EventType::RegistryPolicyApplied { .. }
            | EventType::ReadinessError { .. }
    )
}

impl UploadWitness {
    pub(crate) fn by_package<'a>(
        log: &'a super::events::EventLog,
        state: &ExecutionState,
    ) -> BTreeMap<&'a str, Self> {
        let mut witnesses = BTreeMap::<&str, Self>::new();
        // The current writer must record completion before a resume can
        // repeat it. Keep this independent of intermediate upload outcomes
        // (including ambiguous failures) and of legacy snapshot-only skips.
        let mut awaiting_completion = BTreeSet::new();
        let mut modern = false;
        let historical = legacy::continuations(log);
        for event in log.all_events() {
            let key = event.package.as_str();
            let witness = witnesses.entry(key).or_default();
            modern |= marks_modern_writer(&event.event_type);
            match &event.event_type {
                EventType::PackageAttempted {
                    max_attempts: 0, ..
                } if modern => {
                    *witness = Self::ConflictingAttempt;
                    continue;
                }
                // Rebuild still describes the second call. Its result,
                // including proof it never launched, cannot settle the first.
                EventType::PackageAttempted { attempt, .. }
                    if matches!(witness, Self::Attempted { .. } | Self::Unconfirmed { .. }) =>
                {
                    let prior = attempt.saturating_sub(1);
                    let supported = !modern
                        && match (*witness, historical.get(&(key, prior))) {
                            (
                                Self::Attempted {
                                    number,
                                    legacy: true,
                                    output_recorded: true,
                                },
                                Some(legacy::Continuation::Retry),
                            ) => number == prior,
                            (
                                Self::Unconfirmed {
                                    number: None,
                                    ambiguous: true,
                                },
                                Some(legacy::Continuation::ReconciledRetry),
                            ) => true,
                            _ => false,
                        };
                    if !supported {
                        *witness = Self::ConflictingAttempt;
                        continue;
                    }
                }
                EventType::PackageAttempted {
                    max_attempts: 1.., ..
                }
                | EventType::PackageUploadUnconfirmed { .. }
                | EventType::PackageUploaded
                | EventType::PackageNotLaunched { .. } => {
                    awaiting_completion.insert(key);
                }
                EventType::PackagePublished { .. }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::Published { .. },
                } => {
                    awaiting_completion.remove(key);
                }
                EventType::PackageSkipped { reason } if reason == "already published" => {
                    awaiting_completion.remove(key);
                }
                EventType::PackageSkipped { .. } if awaiting_completion.contains(key) => {
                    *witness = Self::ConflictingAttempt;
                    continue;
                }
                _ => {}
            }
            *witness = witness.observe(&event.event_type);
        }
        for key in awaiting_completion {
            if state.packages.get(key).is_some_and(|progress| {
                matches!(
                    progress.state,
                    PackageState::Published | PackageState::Skipped { .. }
                )
            }) {
                witnesses.insert(key, Self::ConflictingAttempt);
            }
        }
        witnesses
    }

    pub(crate) fn observe(self, event: &EventType) -> Self {
        match (self, event) {
            // Later completion or registry visibility cannot establish
            // that starting the conflicting attempt was safe at the time.
            (Self::ConflictingAttempt, _) => self,
            // A skip records prior completion. It cannot settle a newer call.
            (Self::Terminal, EventType::PackageAttempted { .. }) => Self::ConflictingAttempt,
            (
                _,
                EventType::PackagePublished { .. }
                | EventType::PackageSkipped { .. }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::Published { .. },
                },
            ) => Self::Terminal,
            (Self::Terminal, _) => self,
            // An acceptance belongs to an open call. Keep compatibility
            // with a standalone checkpoint when no attempt was recorded.
            (
                Self::Disposed | Self::NotLaunched(_) | Self::Unconfirmed { .. },
                EventType::PackageUploaded,
            ) => Self::ConflictingAttempt,
            (_, EventType::PackageUploaded) => Self::Uploaded,
            // A second Cargo attempt cannot borrow the previous acceptance.
            // Keep the admission hold through diagnostic and retry events.
            (
                Self::Uploaded | Self::LegacyUploaded { .. } | Self::LegacyVisibilityFailed(_),
                EventType::PackageAttempted { .. },
            ) => Self::ConflictingAttempt,
            (
                Self::LegacyUploaded { number, .. },
                EventType::PackageFailed {
                    class: ErrorClass::Ambiguous,
                    ..
                },
            ) => Self::LegacyVisibilityFailed(number),
            (Self::LegacyUploaded { number, retry }, event) => {
                let (number, retry) = retry.observe(number, event);
                Self::LegacyUploaded { number, retry }
            }
            (Self::Uploaded | Self::LegacyVisibilityFailed(_), _) => self,
            (
                _,
                EventType::PackageAttempted {
                    attempt,
                    max_attempts,
                    ..
                },
            ) => Self::Attempted {
                number: *attempt,
                legacy: *max_attempts == 0,
                output_recorded: false,
            },
            (Self::Attempted { number, legacy, .. }, EventType::PackageOutput { .. }) => {
                Self::Attempted {
                    number,
                    legacy,
                    output_recorded: true,
                }
            }
            (
                Self::Attempted {
                    number,
                    legacy: false,
                    output_recorded: false,
                },
                EventType::PackageNotLaunched { attempt, .. },
            ) if number == *attempt => Self::NotLaunched(number),
            // v0.4 saved Uploaded after writing Cargo output and emitted
            // readiness before polling. Modern readiness diagnostics alone
            // cannot establish that Cargo accepted an upload.
            (
                Self::Attempted {
                    number,
                    legacy: true,
                    output_recorded: true,
                },
                EventType::ReadinessStarted { .. },
            ) => Self::LegacyUploaded {
                number,
                retry: LegacyRetry::Checking,
            },
            // An ordinary Cargo failure can close its provisional checkpoint.
            // A later failure label cannot downgrade an ambiguous upload
            // without a conclusive reconciliation for this package.
            (
                Self::Unconfirmed {
                    ambiguous: true, ..
                },
                EventType::PackageFailed { class, .. }
                | EventType::PackageUploadUnconfirmed { class, .. },
            ) if *class != ErrorClass::Ambiguous => Self::ConflictingAttempt,
            (
                _,
                EventType::PackageUploadUnconfirmed { .. }
                | EventType::PackageFailed {
                    class: ErrorClass::Ambiguous,
                    ..
                }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::StillUnknown { .. },
                },
            ) => Self::Unconfirmed {
                number: match self {
                    Self::Attempted { number, .. } => Some(number),
                    Self::Unconfirmed { number, .. } => number,
                    _ => None,
                },
                ambiguous: !matches!(
                    event,
                    EventType::PackageUploadUnconfirmed {
                        class: ErrorClass::Retryable | ErrorClass::Permanent,
                        ..
                    }
                ),
            },
            (
                _,
                EventType::PackageFailed { .. }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::NotPublished { .. },
                },
            ) => Self::Disposed,
            _ => self,
        }
    }

    /// v0.4 could finish a successful Cargo attempt with a package-level
    /// ambiguous failure when readiness ran out. Only visibility can resolve
    /// that retained state. A negative probe cannot authorize another upload.
    pub(crate) fn requires_legacy_visibility_check(self, progress: &PackageProgress) -> bool {
        matches!(self, Self::LegacyVisibilityFailed(attempt) if attempt == progress.attempts)
            && matches!(
                progress.state,
                PackageState::Failed {
                    class: ErrorClass::Ambiguous,
                    ..
                }
            )
    }

    /// Positive evidence that a retained upload can only check visibility.
    /// Missing evidence may be compatible with admission but proves nothing.
    pub(crate) fn acknowledges(self, progress: &PackageProgress) -> bool {
        match self {
            Self::Uploaded => progress.state == PackageState::Uploaded,
            // The v0.4 writer could save Uploaded just before ReadinessStarted.
            Self::LegacyUploaded { number, .. }
            | Self::Attempted {
                number,
                legacy: true,
                output_recorded: true,
            } => number == progress.attempts && progress.state == PackageState::Uploaded,
            Self::LegacyVisibilityFailed(_) => self.requires_legacy_visibility_check(progress),
            _ => false,
        }
    }

    pub(crate) fn permits(
        self,
        progress: Option<&PackageProgress>,
        attempt_history: &[AttemptDetail],
    ) -> bool {
        if matches!(self, Self::None | Self::Disposed) {
            return true;
        }
        if matches!(self, Self::ConflictingAttempt) {
            return false;
        }
        let Some(progress) = progress else {
            return false;
        };
        // Authentic old terminal snapshots already skip, including in
        // histories without a corresponding terminal event.
        if matches!(
            progress.state,
            PackageState::Published | PackageState::Skipped { .. }
        ) {
            return true;
        }
        match self {
            Self::Unconfirmed { number, .. } => {
                number.is_none_or(|number| number == progress.attempts)
                    && matches!(
                        progress.state,
                        PackageState::Ambiguous { .. }
                            | PackageState::Failed {
                                class: ErrorClass::Ambiguous,
                                ..
                            }
                    )
            }
            Self::NotLaunched(attempt) => {
                let PackageState::Failed {
                    class: ErrorClass::Retryable,
                    message,
                } = &progress.state
                else {
                    return false;
                };
                attempt == progress.attempts
                    && attempt_history.iter().any(|detail| {
                        detail.package == progress.name
                            && detail.version == progress.version
                            && detail.attempt == attempt
                            && detail.error_class == Some(ErrorClass::Retryable)
                            && detail.next_attempt_at.is_none()
                            && detail.redacted_message.as_ref() == Some(message)
                    })
            }
            _ => self.acknowledges(progress),
        }
    }
}

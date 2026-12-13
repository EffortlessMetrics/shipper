//! Per-package upload evidence shared by admission, execution, and replay.

use crate::types::{
    AttemptDetail, ErrorClass, EventType, PackageProgress, PackageState, ReconciliationOutcome,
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
    Unconfirmed(Option<u32>),
    NotLaunched(u32),
    Uploaded,
    LegacyUploaded {
        number: u32,
        retry: LegacyRetry,
    },
    LegacyVisibilityFailed(u32),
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

impl UploadWitness {
    pub(crate) fn observe(self, event: &EventType) -> Self {
        match (self, event) {
            (
                _,
                EventType::PackagePublished { .. }
                | EventType::PackageSkipped { .. }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::Published { .. },
                },
            ) => Self::Terminal,
            (Self::Terminal, _) => self,
            (_, EventType::PackageUploaded) => Self::Uploaded,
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
            ) => Self::Unconfirmed(match self {
                Self::Attempted { number, .. } => Some(number),
                Self::Unconfirmed(attempt) => attempt,
                _ => None,
            }),
            (
                _,
                EventType::PackageFailed { .. }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::NotPublished { .. },
                },
            ) => Self::None,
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

    pub(crate) fn permits(
        self,
        progress: Option<&PackageProgress>,
        attempt_history: &[AttemptDetail],
    ) -> bool {
        if matches!(self, Self::None) {
            return true;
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
            Self::Unconfirmed(attempt) => {
                attempt.is_none_or(|number| number == progress.attempts)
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
            Self::Uploaded => progress.state == PackageState::Uploaded,
            Self::LegacyUploaded { number, .. } => {
                number == progress.attempts && progress.state == PackageState::Uploaded
            }
            Self::LegacyVisibilityFailed(_) => self.requires_legacy_visibility_check(progress),
            // An authentic v0.4 snapshot could commit immediately before
            // ReadinessStarted. It can still verify visibility safely.
            Self::Attempted {
                number,
                legacy: true,
                output_recorded: true,
            } => number == progress.attempts && progress.state == PackageState::Uploaded,
            _ => false,
        }
    }
}

//! A v0.4 writer could close a Cargo attempt without the events
//! the current writer emits. Recognize only the sequences that prove it.
use std::collections::BTreeMap;

use super::marks_modern_writer;
use crate::state::events::EventLog;
use crate::types::{ErrorClass, EventType, PublishEvent, ReconciliationOutcome};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::state) enum Continuation {
    Retry,
    ReconciledRetry,
    Visibility,
}

/// Only the prefix written before the first modern event can open a
/// historical attempt. Its continuation may be a modern visibility check.
pub(in crate::state) fn continuations(log: &EventLog) -> BTreeMap<(&str, u32), Continuation> {
    let mut result = BTreeMap::new();
    let mut remaining = log.all_events();
    while let Some((event, tail)) = remaining.split_first() {
        remaining = tail;
        if marks_modern_writer(&event.event_type) {
            break;
        }
        if let EventType::PackageAttempted {
            attempt,
            max_attempts: 0,
            ..
        } = event.event_type
            && attempt > 0
            && let Some(proof) = after_attempt(&event.package, attempt, tail)
        {
            result.insert((event.package.as_str(), attempt), proof);
        }
    }
    result
}

// The parallel writer could release its log lock for Cargo or a registry
// request. Ignore only peer work, never the same package, a new writer
// or an execution boundary. Ordinary sequential retries stay contiguous.
fn after_attempt(key: &str, number: u32, rest: &[PublishEvent]) -> Option<Continuation> {
    let mut relevant = rest.iter().enumerate().filter(|(_, event)| {
        event.package == key
            || event.package == "all"
            || marks_modern_writer(&event.event_type)
            || matches!(
                event.event_type,
                EventType::ExecutionStarted
                    | EventType::ExecutionFinished { .. }
                    | EventType::PlanCreated { .. }
            )
    });
    let (_, output) = relevant.next()?;
    if output.package != key || !matches!(output.event_type, EventType::PackageOutput { .. }) {
        return None;
    }
    let next_attempt = |event: &PublishEvent| {
        let EventType::PackageAttempted {
            attempt,
            max_attempts: 0,
            ..
        } = event.event_type
        else {
            return false;
        };
        event.package == key && Some(attempt) == number.checked_add(1)
    };

    let (index, first) = relevant.next()?;
    match &first.event_type {
        // v0.4 saved Uploaded just before recording readiness.
        EventType::ExecutionStarted => {
            let probe = resumed_operation(key, rest.get(index..)?, true)?;
            matches!(probe.event_type, EventType::ReadinessStarted { .. })
                .then_some(Continuation::Visibility)
        }
        // At exhaustion both writers repeated the same failure after
        // confirmed absence. A later sequential run could raise the budget.
        EventType::PackageFailed {
            class: ErrorClass::Ambiguous,
            message,
        } if first.package == key => {
            let (_, checking) = relevant.next()?;
            let (_, result) = relevant.next()?;
            let (_, repeated) = relevant.next()?;
            if [checking, result, repeated]
                .iter()
                .any(|event| event.package != key)
                || !matches!(checking.event_type, EventType::PublishReconciling { .. })
                || !matches!(
                    result.event_type,
                    EventType::PublishReconciled {
                        outcome: ReconciliationOutcome::NotPublished { .. }
                    }
                )
                || !matches!(&repeated.event_type, EventType::PackageFailed {
                    class: ErrorClass::Ambiguous, message: second
                } if second == message)
            {
                return None;
            }
            let (start, _) = relevant.next()?;
            next_attempt(resumed_operation(key, rest.get(start..)?, false)?)
                .then_some(Continuation::ReconciledRetry)
        }
        _ if index == 1 => {
            let tail = rest.get(index + 1..)?;
            let (schedule, tail) =
                if matches!(first.event_type, EventType::RateLimitObserved { .. })
                    && first.package == key
                {
                    tail.split_first()?
                } else {
                    (first, tail)
                };
            let [wait, backoff, next, ..] = tail else {
                return None;
            };
            (next_attempt(next) && retry_wait_matches(key, number, schedule, wait, backoff))
                .then_some(Continuation::Retry)
        }
        _ => None,
    }
}

fn retry_wait_matches(
    key: &str,
    number: u32,
    schedule: &PublishEvent,
    wait: &PublishEvent,
    backoff: &PublishEvent,
) -> bool {
    let EventType::RetryScheduled {
        attempt,
        max_attempts,
        reason: ErrorClass::Retryable,
        delay_ms,
        next_attempt_at,
        message,
    } = &schedule.event_type
    else {
        return false;
    };
    [schedule, wait, backoff]
        .iter()
        .all(|event| event.package == key)
        && *attempt == number
        && attempt < max_attempts
        && matches!(&wait.event_type, EventType::PublishWaiting {
            reason, delay_ms: delay, until
        } if reason == "retry backoff" && delay == delay_ms && until == next_attempt_at)
        && matches!(&backoff.event_type, EventType::RetryBackoffStarted {
            attempt: n, max_attempts: limit, reason: ErrorClass::Retryable,
            delay_ms: delay, next_attempt_at: until, message: details,
        } if n == attempt && limit == max_attempts && delay == delay_ms
            && until == next_attempt_at && details == message)
}

fn resumed_operation<'a>(
    key: &str,
    rest: &'a [PublishEvent],
    modern: bool,
) -> Option<&'a PublishEvent> {
    let (started, mut rest) = rest.split_first()?;
    if started.package != "all" || !matches!(started.event_type, EventType::ExecutionStarted) {
        return None;
    }
    if modern {
        let (policy, tail) = rest.split_first()?;
        if policy.package != "all"
            || !matches!(policy.event_type, EventType::RegistryPolicyApplied { .. })
        {
            return None;
        }
        rest = tail;
    }
    let (plan, rest) = rest.split_first()?;
    if plan.package != "all" || !matches!(plan.event_type, EventType::PlanCreated { .. }) {
        return None;
    }
    // Other packages may precede this one in the same execution.
    let mut events = rest
        .iter()
        .take_while(|event| {
            !matches!(
                event.event_type,
                EventType::ExecutionStarted
                    | EventType::ExecutionFinished { .. }
                    | EventType::ExecutionStopped { .. }
                    | EventType::PlanCreated { .. }
            )
        })
        .filter(|event| event.package == key);
    let EventType::PackageStarted { name, version } = &events.next()?.event_type else {
        return None;
    };
    if crate::runtime::execution::pkg_key(name, version) != key {
        return None;
    }
    events.next()
}

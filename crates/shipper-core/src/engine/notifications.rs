//! One best-effort notification queue per admitted publication. No sender
//! waits for a network acknowledgment. Only the owner waits, before releasing
//! the publication lock, with one deadline for all network work.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use jiff::Timestamp;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::webhook::{self, WebhookConfig, WebhookEvent, WebhookPayload};

const CAPACITY: usize = 32;
const WORKERS: usize = 2;
const RECENT: usize = 64;
const DRAIN: Duration = Duration::from_secs(1);
type Notify = dyn Fn(&WebhookConfig, &shipper_webhook::WebhookPayload) -> Result<()> + Send + Sync;

#[derive(Clone, Copy, Default, Serialize)]
struct Counts {
    offered: u64,
    accepted: u64,
    attempted: u64,
    acknowledged: u64,
    failed: u64,
    dropped: u64,
    unknown: u64,
}

impl Counts {
    fn finish(&mut self) {
        // A queued item can expire before a worker starts it. An attempt
        // without a known response is neither dropped nor a definite failure.
        self.dropped = self.offered - self.attempted;
        self.unknown = self.attempted - self.acknowledged - self.failed;
    }
}

#[derive(Clone, Serialize)]
struct Summary {
    schema_version: &'static str,
    plan_id: String,
    #[serde(with = "shipper_types::TimestampWire")]
    started_at: Timestamp,
    #[serde(with = "shipper_types::TimestampWire")]
    observed_at: Timestamp,
    target_type: shipper_webhook::WebhookType,
    origin_sha256: Option<String>,
    timeout_secs: u64,
    queue_capacity: usize,
    workers: usize,
    drain_ms: u128,
    deadline_expired: bool,
    total: Counts,
    by_event: BTreeMap<&'static str, Counts>,
    recent_attempts: VecDeque<Attempt>,
}

impl Summary {
    fn new(plan_id: &str, config: &WebhookConfig) -> Self {
        let now = Timestamp::now();
        // The path, credentials, query, signing material and response bodies
        // must never enter a delivery record or a diagnostic.
        let origin_sha256 = reqwest::Url::parse(&config.url).ok().map(|url| {
            hex::encode(Sha256::digest(
                url.origin().ascii_serialization().as_bytes(),
            ))
        });
        Self {
            schema_version: "shipper.webhook-delivery.v1",
            plan_id: plan_id.to_owned(),
            started_at: now,
            observed_at: now,
            target_type: config.webhook_type,
            origin_sha256,
            timeout_secs: config.timeout_secs,
            queue_capacity: CAPACITY,
            workers: 0,
            drain_ms: DRAIN.as_millis(),
            deadline_expired: false,
            total: Counts::default(),
            recent_attempts: VecDeque::with_capacity(RECENT),
            by_event: [
                "publish_started",
                "publish_succeeded",
                "publish_failed",
                "publish_completed",
            ]
            .into_iter()
            .map(|name| (name, Counts::default()))
            .collect(),
        }
    }

    fn record(&mut self, kind: &'static str, change: impl Fn(&mut Counts)) {
        change(&mut self.total);
        change(self.by_event.entry(kind).or_default());
    }

    fn write(&self, dir: &Path) -> Result<()> {
        let mut tmp = tempfile::Builder::new()
            .prefix("webhook-")
            .tempfile_in(dir)?;
        serde_json::to_writer_pretty(&mut tmp, self)?;
        tmp.flush()?;
        let destination = tmp.path().with_extension("delivery.json");
        // A distinct file per run prevents a prior report being overwritten
        // and avoids a second append stream in the publication journal.
        tmp.persist_noclobber(destination)?;
        Ok(())
    }
}

fn kind(event: &WebhookEvent) -> &'static str {
    match event {
        WebhookEvent::PublishStarted { .. } => "publish_started",
        WebhookEvent::PublishSucceeded { .. } => "publish_succeeded",
        WebhookEvent::PublishFailed { .. } => "publish_failed",
        WebhookEvent::PublishCompleted { .. } => "publish_completed",
    }
}

// The local offer number is not an idempotency key. Keep only recent
// attempts so large workspaces cannot accumulate an unbounded trace.
#[derive(Clone, Serialize)]
struct Attempt {
    offer: u64,
    event: &'static str,
    package: Option<String>,
    version: Option<String>,
    outcome: &'static str,
}

impl Attempt {
    fn new(offer: u64, event: &WebhookEvent) -> Self {
        let (package, version) = match event {
            WebhookEvent::PublishSucceeded {
                package_name,
                package_version,
                ..
            }
            | WebhookEvent::PublishFailed {
                package_name,
                package_version,
                ..
            } => (Some(package_name.clone()), Some(package_version.clone())),
            _ => (None, None),
        };
        Self {
            offer,
            event: kind(event),
            package,
            version,
            outcome: "unknown",
        }
    }
}

struct State {
    queue: VecDeque<(u64, WebhookEvent)>,
    finished_workers: usize,
    stop_by: Option<Instant>,
    summary: Summary,
}

impl State {
    fn expired(&self) -> bool {
        self.stop_by.is_some_and(|t| Instant::now() >= t)
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn serve(&self, config: &WebhookConfig, notify: &Notify) {
        loop {
            let mut state = self.lock();
            while state.queue.is_empty() && state.stop_by.is_none() {
                state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.expired() {
                state.summary.deadline_expired |= !state.queue.is_empty();
                return;
            }
            let Some((offer, event)) = state.queue.pop_front() else {
                return;
            };
            let name = kind(&event);
            let trace = &mut state.summary.recent_attempts;
            if trace.len() == RECENT {
                trace.pop_front();
            }
            trace.push_back(Attempt::new(offer, &event));
            state.summary.record(name, |c| c.attempted += 1);
            drop(state);

            let payload = webhook::to_micro_payload(&WebhookPayload {
                timestamp: Timestamp::now(),
                event,
            });
            let result = notify(config, &payload);
            let mut state = self.lock();
            if state.expired() {
                // The owner's deadline snapshot is final even if a real
                // acknowledgment arrives later inside an embedding process.
                state.summary.deadline_expired = true;
                return;
            }
            let outcome = match result {
                Ok(()) => {
                    state.summary.record(name, |c| c.acknowledged += 1);
                    "acknowledged"
                }
                Err(e) if shipper_webhook::delivery_is_uncertain(&e) => "unknown",
                Err(_) => {
                    state.summary.record(name, |c| c.failed += 1);
                    "failed"
                }
            };
            if let Some(entry) = state
                .summary
                .recent_attempts
                .iter_mut()
                .rev()
                .find(|entry| entry.offer == offer)
            {
                entry.outcome = outcome;
            }
        }
    }

    fn close(&self) -> Summary {
        let deadline = Instant::now() + DRAIN;
        let mut state = self.lock();
        state.stop_by = Some(deadline);
        self.changed.notify_all();
        while state.finished_workers < state.summary.workers {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                state.summary.deadline_expired = true;
                break;
            }
            state = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        state.queue.clear();
        let report = &mut state.summary;
        report.observed_at = Timestamp::now();
        report.total.finish();
        for counts in report.by_event.values_mut() {
            counts.finish();
        }
        report.clone()
    }
}

/// Workers and the schedulers can clone this handle. Only the run owner
/// can close the queue, drain it or write a report.
#[derive(Default, Clone)]
pub(crate) struct Sender(Option<Arc<Shared>>);

impl Sender {
    pub(super) fn send(&self, event: WebhookEvent) {
        let Some(shared) = &self.0 else {
            return;
        };
        let mut state = shared.lock();
        if state.stop_by.is_some() {
            return;
        }
        let accepted = state.summary.workers != 0 && state.queue.len() < CAPACITY;
        state.summary.record(kind(&event), |c| {
            c.offered += 1;
            c.accepted += u64::from(accepted);
        });
        if accepted {
            let offer = state.summary.total.offered;
            state.queue.push_back((offer, event));
            shared.changed.notify_one();
        }
    }
}

pub(super) struct Run {
    pub(super) sender: Sender,
    state_dir: PathBuf,
}

impl Run {
    pub(super) fn start(config: &WebhookConfig, plan_id: &str, state_dir: &Path) -> Self {
        Self::with_notifier(
            config,
            plan_id,
            state_dir,
            Arc::new(shipper_webhook::send_webhook),
        )
    }

    fn with_notifier(
        config: &WebhookConfig,
        plan_id: &str,
        state_dir: &Path,
        notify: Arc<Notify>,
    ) -> Self {
        let mut run = Self {
            sender: Sender::default(),
            state_dir: state_dir.to_owned(),
        };
        if config.url.trim().is_empty() {
            return run;
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::with_capacity(CAPACITY),
                finished_workers: 0,
                stop_by: None,
                summary: Summary::new(plan_id, config),
            }),
            changed: Condvar::new(),
        });
        for _ in 0..WORKERS {
            let worker = shared.clone();
            let config = config.clone();
            let notify = notify.clone();
            if webhook::spawn_bounded(move |permit| {
                worker.serve(&config, &*notify);
                // Return capacity before waking an embedding caller that
                // may immediately start another run in this process.
                drop(permit);
                worker.lock().finished_workers += 1;
                worker.changed.notify_all();
            }) {
                shared.lock().summary.workers += 1;
            }
        }
        run.sender = Sender(Some(shared));
        run
    }
    /// The invocation lock protects the evidence write. Release it before
    /// invoking an embedder's reporter, which can block or re-enter Shipper.
    pub(super) fn execute<T>(
        self,
        lock: crate::lock::LockFile,
        reporter: &mut dyn super::Reporter,
        publish: impl FnOnce(&mut dyn super::Reporter, &Sender) -> Result<T>,
    ) -> Result<T> {
        // A local drops before the lock argument on unwinding. Otherwise
        // parameters drop in reverse order, releasing ownership too soon.
        let mut run = self;
        let result = publish(reporter, &run.sender);
        let warning = run.finish();
        drop(lock);
        if let Some(message) = warning
            && !reporter.suppress_webhook_warnings()
        {
            reporter.warn(&message);
        }
        result
    }

    fn finish(&mut self) -> Option<String> {
        let shared = self.sender.0.take()?;
        let report = shared.close();
        let counts = report.total;
        let saved = report.write(&self.state_dir).is_ok();
        (!saved || counts.acknowledged != counts.offered).then(|| {
            format!(
                "webhook delivery: {} acknowledged, {} failed, {} dropped, {} unknown. {}",
                counts.acknowledged,
                counts.failed,
                counts.dropped,
                counts.unknown,
                if saved {
                    "See the delivery summary in the state directory."
                } else {
                    "Could not retain the delivery summary."
                }
            )
        })
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // A panic or an early return outside execute must not strand workers.
        // Never call a reporter or lock global stderr from a destructor.
        let _ = self.finish();
    }
}

#[cfg(test)]
mod tests;

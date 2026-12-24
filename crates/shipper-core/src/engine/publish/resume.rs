use anyhow::Result;
use jiff::Timestamp;

use crate::engine::Reporter;
use crate::runtime::execution::short_state;
use crate::state::events;
use crate::types::{
    EventType, PackageProgress, PackageState, PlannedPackage, PublishEvent, RuntimeOptions,
};

/// Admission and finalization must agree on the scheduler's selected scope.
/// A parallel target selects its entire dependency level.
pub(in crate::engine) fn selected_package_keys(
    plan: &crate::types::ReleasePlan,
    resume_from: Option<&str>,
    parallel: bool,
) -> Result<std::collections::BTreeSet<String>> {
    let key = |package: &crate::types::PlannedPackage| {
        crate::runtime::execution::pkg_key(&package.name, &package.version)
    };
    Ok(if parallel {
        let levels = plan.group_by_levels();
        let start = crate::engine::parallel::parallel_resume_start_level(&levels, resume_from)
            .ok_or_else(|| anyhow::anyhow!("validated resume target has no publish level"))?;
        levels
            .iter()
            .skip(start)
            .flat_map(|level| level.packages.iter().map(key))
            .collect()
    } else {
        plan.packages
            .iter()
            .skip_while(|package| resume_from.is_some_and(|name| package.name != name))
            .map(key)
            .collect()
    })
}

pub(in crate::engine) enum ResumeGate {
    Publish,
    Skip,
}

pub(in crate::engine) fn apply_resume_from_gate(
    package: &PlannedPackage,
    progress: &PackageProgress,
    opts: &RuntimeOptions,
    reached_resume_point: &mut bool,
    reporter: &mut dyn Reporter,
) -> ResumeGate {
    if *reached_resume_point {
        return ResumeGate::Publish;
    }

    let Some(resume_from) = opts.resume_from.as_ref() else {
        *reached_resume_point = true;
        return ResumeGate::Publish;
    };

    if &package.name == resume_from {
        *reached_resume_point = true;
        return ResumeGate::Publish;
    }

    if matches!(
        progress.state,
        PackageState::Published | PackageState::Skipped { .. }
    ) {
        reporter.info(&format!(
            "{}@{}: already complete (skipping)",
            package.name, package.version
        ));
    } else {
        reporter.warn(&format!(
            "{}@{}: skipping (before resume point {})",
            package.name, package.version, resume_from
        ));
    }

    ResumeGate::Skip
}

pub(in crate::engine) fn record_terminal_resume_skip_event(
    progress: &PackageProgress,
    pkg_label: &str,
    events_path: &std::path::Path,
    event_log: &mut events::EventLog,
) -> Result<()> {
    event_log.record(terminal_resume_skip_event(progress, pkg_label));
    event_log.write_to_file(events_path)?;
    event_log.clear();
    Ok(())
}

pub(super) fn terminal_resume_skip_event(
    progress: &PackageProgress,
    pkg_label: &str,
) -> PublishEvent {
    let short = short_state(&progress.state);

    // #125: explicitly record resume's "state already terminal, trusting it"
    // decision so events.jsonl stays legible even though historical receipt
    // shape excludes already-terminal packages in the resume path.
    PublishEvent {
        timestamp: Timestamp::now(),
        event_type: EventType::PackageSkipped {
            reason: format!("resume: state already {short}"),
        },
        package: pkg_label.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::time::Duration;

    use tempfile::TempDir;

    use crate::encryption::EncryptionConfig;
    use crate::types::{
        ParallelConfig, PublishPolicy, ReadinessConfig, ReadinessMethod, Registry, VerifyMode,
    };
    use crate::webhook::WebhookConfig;

    #[derive(Default)]
    struct CollectingReporter {
        infos: Vec<String>,
        warns: Vec<String>,
        #[allow(dead_code)]
        errors: Vec<String>,
    }

    impl Reporter for CollectingReporter {
        fn info(&mut self, msg: &str) {
            self.infos.push(msg.to_string());
        }
        fn warn(&mut self, msg: &str) {
            self.warns.push(msg.to_string());
        }
        fn error(&mut self, msg: &str) {
            self.errors.push(msg.to_string());
        }
    }

    fn pkg(name: &str) -> PlannedPackage {
        PlannedPackage {
            name: name.to_string(),
            version: "1.2.3".to_string(),
            manifest_path: PathBuf::from(format!("{name}/Cargo.toml")),
            regime: None,
        }
    }

    fn progress(state: PackageState) -> PackageProgress {
        PackageProgress {
            name: "p".to_string(),
            version: "1.2.3".to_string(),
            attempts: 0,
            state,
            last_updated_at: Timestamp::now(),
        }
    }

    fn opts_with_resume_from(resume_from: Option<&str>) -> RuntimeOptions {
        RuntimeOptions {
            allow_dirty: true,
            skip_ownership_check: true,
            strict_ownership: false,
            no_verify: false,
            max_attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(2),
            retry_strategy: shipper_retry::RetryStrategyType::Exponential,
            retry_jitter: 0.0,
            retry_per_error: shipper_retry::PerErrorConfig::default(),
            verify_timeout: Duration::from_millis(20),
            verify_poll_interval: Duration::from_millis(1),
            state_dir: PathBuf::from(".shipper"),
            force_resume: false,
            policy: PublishPolicy::default(),
            verify_mode: VerifyMode::default(),
            readiness: ReadinessConfig {
                enabled: false,
                method: ReadinessMethod::Api,
                initial_delay: Duration::from_millis(0),
                max_delay: Duration::from_millis(0),
                max_total_wait: Duration::from_millis(0),
                poll_interval: Duration::from_millis(0),
                jitter_factor: 0.0,
                index_path: None,
                prefer_index: false,
            },
            output_lines: 10,
            force: false,
            lock_timeout: Duration::from_mins(1),
            parallel: ParallelConfig::default(),
            webhook: WebhookConfig::default(),
            encryption: EncryptionConfig::default(),
            registries: vec![Registry::crates_io()],
            registry_policies: Default::default(),
            resume_from: resume_from.map(|s| s.to_string()),
            rehearsal_registry: None,
            rehearsal_skip: false,
            rehearsal_smoke_install: None,
        }
    }

    // ---- apply_resume_from_gate ----

    #[test]
    fn gate_publishes_when_no_resume_from_configured() {
        let mut reached = false;
        let mut reporter = CollectingReporter::default();
        let opts = opts_with_resume_from(None);

        let decision = apply_resume_from_gate(
            &pkg("a"),
            &progress(PackageState::Pending),
            &opts,
            &mut reached,
            &mut reporter,
        );

        assert!(matches!(decision, ResumeGate::Publish));
        assert!(
            reached,
            "absence of resume_from should mark resume point as reached"
        );
        assert!(reporter.warns.is_empty());
        assert!(reporter.infos.is_empty());
    }

    #[test]
    fn gate_publishes_once_resume_point_already_reached() {
        // Even with resume_from set, prior packages flipped the flag — gate
        // must short-circuit to Publish without inspecting state.
        let mut reached = true;
        let mut reporter = CollectingReporter::default();
        let opts = opts_with_resume_from(Some("b"));

        let decision = apply_resume_from_gate(
            &pkg("c"),
            &progress(PackageState::Pending),
            &opts,
            &mut reached,
            &mut reporter,
        );

        assert!(matches!(decision, ResumeGate::Publish));
        assert!(reached);
        assert!(reporter.warns.is_empty());
        assert!(reporter.infos.is_empty());
    }

    #[test]
    fn gate_flips_reached_and_publishes_when_target_matches() {
        let mut reached = false;
        let mut reporter = CollectingReporter::default();
        let opts = opts_with_resume_from(Some("b"));

        let decision = apply_resume_from_gate(
            &pkg("b"),
            &progress(PackageState::Pending),
            &opts,
            &mut reached,
            &mut reporter,
        );

        assert!(matches!(decision, ResumeGate::Publish));
        assert!(
            reached,
            "matching resume_from name should mark resume point as reached"
        );
        // No skip narration when we match — caller will start publishing.
        assert!(reporter.warns.is_empty());
        assert!(reporter.infos.is_empty());
    }

    #[test]
    fn gate_skips_pending_packages_before_resume_point_with_warn() {
        let mut reached = false;
        let mut reporter = CollectingReporter::default();
        let opts = opts_with_resume_from(Some("b"));

        let decision = apply_resume_from_gate(
            &pkg("a"),
            &progress(PackageState::Pending),
            &opts,
            &mut reached,
            &mut reporter,
        );

        assert!(matches!(decision, ResumeGate::Skip));
        assert!(
            !reached,
            "pending package before resume point must NOT flip reached"
        );
        assert_eq!(reporter.warns.len(), 1, "{:?}", reporter.warns);
        assert!(reporter.warns[0].contains("a@1.2.3"));
        assert!(reporter.warns[0].contains("before resume point b"));
        assert!(
            reporter.infos.is_empty(),
            "pending pre-resume should warn, not info"
        );
    }

    #[test]
    fn gate_logs_info_for_already_published_before_resume_point() {
        let mut reached = false;
        let mut reporter = CollectingReporter::default();
        let opts = opts_with_resume_from(Some("b"));

        let decision = apply_resume_from_gate(
            &pkg("a"),
            &progress(PackageState::Published),
            &opts,
            &mut reached,
            &mut reporter,
        );

        assert!(matches!(decision, ResumeGate::Skip));
        assert!(!reached);
        assert!(
            reporter.warns.is_empty(),
            "already-Published should be info, not warn"
        );
        assert_eq!(reporter.infos.len(), 1, "{:?}", reporter.infos);
        assert!(reporter.infos[0].contains("a@1.2.3"));
        assert!(reporter.infos[0].contains("already complete"));
    }

    #[test]
    fn gate_logs_info_for_already_skipped_before_resume_point() {
        let mut reached = false;
        let mut reporter = CollectingReporter::default();
        let opts = opts_with_resume_from(Some("b"));

        let decision = apply_resume_from_gate(
            &pkg("a"),
            &progress(PackageState::Skipped {
                reason: "already published".into(),
            }),
            &opts,
            &mut reached,
            &mut reporter,
        );

        assert!(matches!(decision, ResumeGate::Skip));
        assert!(!reached);
        assert!(reporter.warns.is_empty());
        assert_eq!(reporter.infos.len(), 1);
        assert!(reporter.infos[0].contains("already complete"));
    }

    // ---- record_terminal_resume_skip_event ----

    #[track_caller]
    fn assert_persisted_skip(state: PackageState, expected_reason: &str) {
        let dir = TempDir::new().expect("tempdir");
        let events_path = dir.path().join("events.jsonl");
        let mut event_log = events::EventLog::new();
        record_terminal_resume_skip_event(
            &progress(state),
            "a@1.2.3",
            &events_path,
            &mut event_log,
        )
        .expect("write events");

        assert!(
            event_log.all_events().is_empty(),
            "flush must clear buffered events"
        );
        let log = events::EventLog::read_from_file(&events_path).expect("read events");
        let [event] = log.all_events() else {
            panic!("expected one persisted skip");
        };
        assert_eq!(event.package, "a@1.2.3");
        let EventType::PackageSkipped { reason } = &event.event_type else {
            panic!("unexpected event: {:?}", event.event_type);
        };
        assert_eq!(reason, expected_reason);
    }

    #[test]
    fn record_terminal_resume_skip_event_persists_package_skipped() {
        assert_persisted_skip(PackageState::Published, "resume: state already published");
    }

    #[test]
    fn record_terminal_resume_skip_event_writes_skipped_reason_with_state_short_form() {
        assert_persisted_skip(
            PackageState::Skipped {
                reason: "prior reason".into(),
            },
            "resume: state already skipped",
        );
    }
}

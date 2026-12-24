//! Check the documented release evidence against Shipper's readers and poller.

use super::{Context, Result, checkout, fs, shipper_cmd, tempdir};
use shipper_core::state::events::{EventLog, events_path};
use shipper_core::state::execution_state::{
    CURRENT_RECEIPT_VERSION, CURRENT_STATE_VERSION, load_state, receipt_path, state_path,
};
use shipper_core::state::rebuild::{StateRebuildOptions, rebuild_state_from_events};
use shipper_core::types::{EventType, ExecutionResult, PackageState, ReadinessMethod, Receipt};

fn example<'a>(guide: &'a str, heading: &str, language: &str) -> &'a str {
    let section = guide.split_once(heading).expect("guide section").1;
    let section = section.split("\n##").next().expect("section body");
    let fence = format!("```{language}\n");
    let body = section.split_once(&fence).expect("code example").1;
    body.split_once("```").expect("closed code example").0
}

#[test]
#[cfg_attr(shipper_packaged, ignore = "needs repository failure modes guide")]
#[serial_test::serial]
fn documented_state_and_event_log_agree_on_the_upload() -> Result<()> {
    let guide = checkout::fixture("docs/failure-modes.md");
    let state = example(&guide, "## State file format", "json");
    let events = example(&guide, "### Event log", "jsonl");
    let dir = tempdir()?;
    let journal = events_path(dir.path());
    fs::write(state_path(dir.path()), state)?;
    fs::write(&journal, events)?;
    let saved = load_state(dir.path())?.context("documented state")?;
    assert_eq!(saved.state_version, CURRENT_STATE_VERSION);
    assert_eq!(
        serde_json::to_value(&saved)?,
        serde_json::from_str::<serde_json::Value>(state)?,
        "unknown or omitted fields in the current state example"
    );

    let output = shipper_cmd()
        .current_dir(dir.path())
        .args(["inspect-events", "--format", "json", "--state-dir"])
        .arg(dir.path())
        .assert()
        .success();
    let lines = |text: &str| {
        text.lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<serde_json::Result<Vec<_>>>()
    };
    assert_eq!(
        lines(std::str::from_utf8(&output.get_output().stdout)?)?,
        lines(events)?
    );

    // The excerpt covers the first package. A pending dependent has no events yet.
    let replay =
        rebuild_state_from_events(&journal, StateRebuildOptions::new(saved.registry.clone()))?;
    assert_eq!(replay.plan_id, saved.plan_id);
    assert_eq!(saved.packages.len(), 2);
    assert_eq!(saved.attempt_history.len(), 1);
    assert_eq!(replay.packages.len(), 1, "{:?}", replay.packages.keys());
    let key = "my-core@0.3.0";
    // Replay settles the package state even if the intermediate visibility
    // events are omitted. Check the worked timeline separately.
    let log = EventLog::read_existing_from_file(&journal)?;
    let sequence: Vec<_> = log
        .events_for_package(key)
        .into_iter()
        .map(|event| &event.event_type)
        .collect();
    assert!(
        matches!(
            sequence.as_slice(),
            [
                ..,
                EventType::PackageUploaded,
                EventType::ReadinessStarted {
                    method: ReadinessMethod::Api
                },
                EventType::ReadinessPollScheduled {
                    attempt: 1,
                    delay_ms: 1000,
                    ..
                },
                EventType::ReadinessPoll {
                    attempt: 1,
                    visible: true
                },
                EventType::ReadinessComplete {
                    attempts: 1,
                    duration_ms: 2000
                },
                EventType::PackagePublished { .. }
            ]
        ),
        "unexpected visibility timeline: {sequence:?}"
    );
    let progress = &replay.packages[key];
    assert_eq!(progress.state, PackageState::Published);
    assert_eq!(progress.attempts, 1);
    assert_eq!(
        serde_json::to_value(progress)?,
        serde_json::to_value(&saved.packages[key])?
    );
    assert_eq!(replay.attempt_history, saved.attempt_history);
    assert_eq!(saved.packages["my-cli@0.3.0"].state, PackageState::Pending);
    assert_eq!(fs::read_to_string(journal)?, events);
    assert_eq!(fs::read_to_string(state_path(dir.path()))?, state);
    Ok(())
}

#[test]
#[cfg_attr(shipper_packaged, ignore = "needs repository state files reference")]
#[serial_test::serial]
fn documented_receipt_reports_success_without_a_new_upload() -> Result<()> {
    let guide = checkout::fixture("docs/reference/state-files.md");
    let text = example(&guide, "### `receipt.json`", "json");
    let dir = tempdir()?;
    let path = receipt_path(dir.path());
    fs::write(&path, text)?;
    let output = shipper_cmd()
        .current_dir(dir.path())
        .args(["inspect-receipt", "--format", "json", "--state-dir"])
        .arg(dir.path())
        .assert()
        .success();
    let receipt: Receipt = serde_json::from_slice(&output.get_output().stdout)?;
    assert_eq!(
        serde_json::to_value(&receipt)?,
        serde_json::from_str::<serde_json::Value>(text)?
    );
    assert_eq!(receipt.receipt_version, CURRENT_RECEIPT_VERSION);
    assert_eq!(receipt.execution_result, ExecutionResult::Success);
    assert_eq!(receipt.packages.len(), 1);
    let package = &receipt.packages[0];
    assert!(
        matches!(&package.state, PackageState::Skipped { reason } if reason == "already published")
    );
    assert_eq!(package.attempts, 0);
    assert!(package.evidence.attempts.is_empty());
    assert_eq!(fs::read_to_string(path)?, text);
    Ok(())
}

#[test]
#[cfg_attr(shipper_packaged, ignore = "needs repository readiness guide")]
#[serial_test::serial]
fn documented_waits_match_scheduled_polls_and_evidence() -> Result<()> {
    use shipper_core::registry::{RegistryClient, RegistryPolicy};
    use shipper_core::types::{ReadinessConfig, Registry};
    use std::time::Duration;

    let guide = checkout::fixture("docs/readiness.md");
    let settings = example(&guide, "### Configuration File", "toml");
    let dir = tempdir()?;
    let path = dir.path().join(".shipper.toml");
    fs::write(&path, settings)?;
    let mut config = shipper_config::ShipperConfig::load_from_file(&path)?.readiness;
    assert_eq!(
        serde_json::to_value(&config)?,
        serde_json::to_value(ReadinessConfig::default())?
    );

    // Use one millisecond per documented second. Only compare the delays
    // carried by the events and evidence, never elapsed wall-clock time.
    config.initial_delay /= 1000;
    config.poll_interval /= 1000;
    config.max_delay /= 1000;
    config.max_total_wait = Duration::from_secs(5);
    assert_eq!(config.jitter_factor, 0.5);
    config.jitter_factor = 0.0;
    config.method = ReadinessMethod::Index;
    let index = dir.path().join("my-core");
    fs::write(&index, r#"{"name":"my-core","vers":"0.2.0"}"#)?;
    config.index_path = Some(index.clone());
    let client = RegistryClient::with_policy(
        Registry {
            name: "readiness-guide".into(),
            api_base: "http://127.0.0.1:1".into(),
            index_base: Some("http://127.0.0.1:1/index".into()),
        },
        RegistryPolicy::rehearsal(),
    )?;
    let mut scheduled = Vec::new();
    let (visible, evidence) = client.is_version_visible_with_backoff_and_events(
        "my-core",
        "0.3.0",
        &config,
        &mut |event| {
            if let EventType::ReadinessPollScheduled {
                attempt, delay_ms, ..
            } = event.event_type
            {
                scheduled.push((attempt, delay_ms));
                if attempt == 8 {
                    fs::write(&index, r#"{"name":"my-core","vers":"0.3.0"}"#)?;
                }
            }
            Ok(())
        },
    )?;
    assert!(visible);
    assert_eq!(scheduled.len(), 8);
    let observed: Vec<_> = evidence
        .iter()
        .map(|poll| (poll.attempt, poll.delay_before.as_millis() as u64))
        .collect();
    assert_eq!(scheduled, observed);
    for (poll, delay) in scheduled {
        let range = if poll == 1 {
            format!("{delay} s")
        } else {
            format!("{} to {} s", delay / 2, delay + delay / 2)
        };
        let row = format!("| {poll} | {delay} s | {range} |");
        assert!(guide.lines().any(|line| line == row), "missing {row}");
    }
    Ok(())
}

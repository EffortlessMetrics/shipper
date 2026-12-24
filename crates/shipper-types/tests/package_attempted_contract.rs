use serde_json::json;
use shipper_types::{AttemptDetail, EventType, PublishEvent, Timestamp};

fn attempted_event(max_attempts: u32) -> PublishEvent {
    PublishEvent {
        timestamp: "2026-10-29T12:00:00Z".parse::<Timestamp>().unwrap(),
        event_type: EventType::PackageAttempted {
            attempt: 1,
            command: "cargo publish --registry fixture".to_string(),
            max_attempts,
        },
        package: "fixture@1.0.0".to_string(),
    }
}

#[test]
fn event_timestamps_preserve_legacy_precision_and_normalize_offsets() {
    let mut wire = serde_json::to_value(attempted_event(1)).unwrap();
    for (input, expected) in [
        ("2026-10-30T00:15:00.000Z", "2026-10-30T00:15:00Z"),
        ("2026-10-30T00:15:00.1Z", "2026-10-30T00:15:00.100Z"),
        ("2026-10-30T00:15:00.0001Z", "2026-10-30T00:15:00.000100Z"),
        (
            "2026-10-30T00:15:00.0000001Z",
            "2026-10-30T00:15:00.000000100Z",
        ),
        ("1969-12-31T23:59:59.990-0000", "1969-12-31T23:59:59.990Z"),
        ("2024-02-29 23:59:59.125-03:30", "2024-03-01T03:29:59.125Z"),
    ] {
        wire["timestamp"] = json!(input);
        let event: PublishEvent = serde_json::from_value(wire.clone()).expect(input);
        let encoded = serde_json::to_value(event).unwrap();
        assert_eq!(encoded["timestamp"], expected, "{input}");
    }
}

#[test]
fn event_time_refuses_reduced_or_ambiguous_input() {
    let mut wire = serde_json::to_value(attempted_event(1)).unwrap();
    for input in [
        "2026-10-30T00:15Z",
        "20261030T001500Z",
        "2026-10-30T00:15:00Z[UTC]",
        "2026-10-30T00:15:00,1Z",
        "2026-10-30T00:15:00+02",
        "2026-10-30T00:15:00-24:00",
        "2026-10-30T00:15:00+00:00:30",
        "2026-10-30T00:15:00.1234567891Z",
        "2016-12-31T23:59:60Z",
        "2026-02-29T00:15:00Z",
        "2026-10-30T00:15:00Zsuffix",
        "é",
    ] {
        wire["timestamp"] = json!(input);
        assert!(
            serde_json::from_value::<PublishEvent>(wire.clone()).is_err(),
            "{input}"
        );
    }
}

#[test]
fn attempt_detail_keeps_optional_retry_time_and_clock_rollback() {
    let mut wire = json!({
        "package":"demo", "version":"1.0.0", "attempt":1, "max_attempts":3,
        "started_at":"2026-10-30T00:00:00.120Z",
        "ended_at":"2026-10-29T23:59:59.000001Z"
    });
    let detail: AttemptDetail = serde_json::from_value(wire.clone()).unwrap();
    assert!(detail.ended_at < detail.started_at);
    assert_eq!(detail.next_attempt_at, None);
    assert_eq!(serde_json::to_value(&detail).unwrap(), wire);

    wire["next_attempt_at"] = json!("2026-10-30T00:00:02.000120Z");
    let detail: AttemptDetail = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&detail).unwrap(), wire);
    wire["next_attempt_at"] = json!("2026-10-30T00:00:02");
    assert!(serde_json::from_value::<AttemptDetail>(wire).is_err());
}

#[test]
fn event_time_preserves_fractional_seconds_and_normalizes_offsets_to_utc() {
    let mut wire = serde_json::to_value(attempted_event(1)).expect("serialize event");
    wire["timestamp"] = json!("2026-10-30T00:15:00.123456789+05:30");
    let event: PublishEvent = serde_json::from_value(wire.clone()).expect("read offset timestamp");
    assert_eq!(
        serde_json::to_value(event).unwrap()["timestamp"],
        "2026-10-29T18:45:00.123456789Z"
    );

    // A missing offset must never pick up the local machine's time zone.
    wire["timestamp"] = json!("2026-10-30T00:15:00.123456789");
    assert!(serde_json::from_value::<PublishEvent>(wire).is_err());
}

#[test]
fn package_attempted_omits_zero_max_attempts_on_the_wire() {
    let wire = serde_json::to_value(attempted_event(0)).expect("serialize event");
    assert_eq!(
        wire,
        json!({
            "timestamp": "2026-10-29T12:00:00Z",
            "event_type": {
                "type": "package_attempted",
                "attempt": 1,
                "command": "cargo publish --registry fixture"
            },
            "package": "fixture@1.0.0"
        })
    );
}

#[test]
fn package_attempted_preserves_nonzero_max_attempts_on_the_wire() {
    for max_attempts in [1, 6, u32::MAX] {
        let wire = serde_json::to_value(attempted_event(max_attempts)).expect("serialize event");
        assert_eq!(wire["event_type"]["max_attempts"], json!(max_attempts));
        let decoded: PublishEvent = serde_json::from_value(wire).expect("deserialize event");
        match decoded.event_type {
            EventType::PackageAttempted {
                attempt,
                command,
                max_attempts: decoded_max,
            } => {
                assert_eq!(attempt, 1);
                assert_eq!(command, "cargo publish --registry fixture");
                assert_eq!(decoded_max, max_attempts);
            }
            other => panic!("wrong event type: {other:?}"),
        }
    }
}

#[test]
fn legacy_package_attempted_without_max_attempts_defaults_to_zero() {
    // This literal represents the earlier event format, independently of the
    // current serializer, so removing the field's serde default is observable.
    let legacy = json!({
        "timestamp": "2026-10-29T12:00:00Z",
        "event_type": {
            "type": "package_attempted",
            "attempt": 2,
            "command": "cargo publish --registry fixture"
        },
        "package": "fixture@1.0.0"
    });
    let decoded: PublishEvent = serde_json::from_value(legacy.clone()).expect("read legacy event");
    assert!(matches!(
        &decoded.event_type,
        EventType::PackageAttempted {
            attempt: 2,
            max_attempts: 0,
            ..
        }
    ));
    assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
}

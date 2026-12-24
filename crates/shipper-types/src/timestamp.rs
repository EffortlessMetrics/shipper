//! The timestamp representation shared by stored and transmitted records.

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serializer, de};
use serde_with::{As, DeserializeAs, SerializeAs};

/// Serde adapter for a Shipper timestamp. Preserves the original UTC wire
/// precision in events, state, receipts, locks and webhook payloads.
pub type TimestampWire = As<Rfc3339>;
pub(super) type OptionalTimestampWire = As<Option<Rfc3339>>;

pub struct Rfc3339;

impl SerializeAs<Timestamp> for Rfc3339 {
    fn serialize_as<S: Serializer>(value: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        // Existing records use whole seconds, milliseconds, microseconds or
        // nanoseconds, including the trailing zeros within each group.
        let precision = match value.subsec_nanosecond() {
            0 => 0,
            n if n % 1_000_000 == 0 => 3,
            n if n % 1_000 == 0 => 6,
            _ => 9,
        };
        serializer.collect_str(&format_args!("{value:.precision$}"))
    }
}

impl<'de> DeserializeAs<'de, Timestamp> for Rfc3339 {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let raw = String::deserialize(deserializer)?;
        if !has_wire_shape(&raw) {
            return Err(de::Error::custom(
                "expected an RFC 3339 timestamp with seconds and a UTC offset",
            ));
        }
        raw.parse()
            .map_err(|_| de::Error::custom("invalid or out-of-range RFC 3339 timestamp"))
    }
}

// Jiff also parses compact, reduced-precision and zone-annotated inputs.
// Require the fields written by Shipper and keep legacy numeric offsets.
// Reject leap seconds explicitly, since Jiff would map :60 to :59.
// Jiff checks calendar validity, component ranges and subsecond precision.
fn has_wire_shape(raw: &str) -> bool {
    let Some((date, time)) = raw.split_once(['T', 't', ' ']) else {
        return false;
    };
    if date.matches('-').count() < 2 {
        return false;
    }
    let Some((clock, suffix)) = time.split_at_checked(8) else {
        return false;
    };
    if !matches!(clock.as_bytes(), [_, _, b':', _, _, b':', b'0'..=b'5', _]) {
        return false;
    }
    let zone = match suffix.strip_prefix('.') {
        Some(fraction) => fraction.trim_start_matches(|c: char| c.is_ascii_digit()),
        None => suffix,
    };
    match zone.as_bytes() {
        b"Z" | b"z" => true,
        [b'+' | b'-', h, m, b':', _, _] | [b'+' | b'-', h, m, _, _] => (*h, *m) <= (b'2', b'3'),
        _ => false,
    }
}

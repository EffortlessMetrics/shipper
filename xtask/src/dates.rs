//! Shared UTC calendar for policy reports, reminders and proposed reviews.

use jiff::{Timestamp, civil::Date, tz::Offset};

pub(crate) fn today() -> Date {
    Offset::UTC.to_datetime(Timestamp::now()).date()
}

pub(crate) fn today_iso() -> String {
    today().to_string()
}

pub(crate) fn date_is_past(date: &str, today: &str) -> bool {
    let date = date.trim();
    match (Date::strptime("%F", date), Date::strptime("%F", today)) {
        (Ok(d), Ok(t)) => d < t,
        // Keep the historical fallback for advisory file reminders. Authority
        // exceptions and profile records use their own strict validators.
        _ => date < today,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_is_due_after_the_named_utc_day() {
        assert!(date_is_past("2024-02-29", "2024-03-01"));
        assert!(!date_is_past("2024-02-29", "2024-02-29"));
        assert!(!date_is_past("2025-01-01", "2024-12-31"));
    }
}

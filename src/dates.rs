use jiff::civil::DateTime;
use jiff::{Timestamp, tz::TimeZone};

/// RFC 3339 in UTC with milliseconds, like JavaScript's `toISOString()`.
pub fn to_iso_millis(timestamp: Timestamp) -> String {
    format!("{timestamp:.3}")
}

/// Parses an ISO 8601 date or timestamp. Without an offset it is taken as UTC.
pub fn parse_iso(input: &str) -> Option<Timestamp> {
    let input = input.trim();
    input.parse::<Timestamp>().ok().or_else(|| {
        let local: DateTime = input.parse().ok()?;
        TimeZone::UTC.to_timestamp(local).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_become_utc_with_milliseconds() {
        for (input, expected) in [
            ("2026-01-05", "2026-01-05T00:00:00.000Z"),
            ("2026-01-05T10:20:30", "2026-01-05T10:20:30.000Z"),
            ("2026-01-05 10:20:30.5", "2026-01-05T10:20:30.500Z"),
            ("2026-01-05T10:20:30Z", "2026-01-05T10:20:30.000Z"),
            (
                " 2026-01-05T00:30:00.123456+02:00 ",
                "2026-01-04T22:30:00.123Z",
            ),
        ] {
            assert_eq!(
                parse_iso(input).map(to_iso_millis).as_deref(),
                Some(expected)
            );
        }
        for bad in ["", "yesterday", "2026-13-45", "2026-02-30", "05/01/2026"] {
            assert!(parse_iso(bad).is_none(), "{bad}");
        }
    }
}

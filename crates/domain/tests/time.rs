//! The UTC calendar routine against known instants.

use mintswarm_domain::time::{
    civil_from_days, days_from_civil, format_utc_seconds, parse_utc_seconds,
};

/// Seconds in a day.
const DAY: u64 = 86_400;

#[test]
fn civil_from_days_gives_known_dates() {
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(59), (1970, 3, 1));
    // 2024-02-29 is day 19_782.
    assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    assert_eq!(civil_from_days(19_783), (2024, 3, 1));
}

#[test]
fn format_utc_seconds_gives_known_instants() {
    assert_eq!(format_utc_seconds(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_utc_seconds(1_700_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(format_utc_seconds(1_709_210_096), "2024-02-29T12:34:56Z");
    // 2100 is not a leap year: 2100-02-28 is followed by 2100-03-01.
    assert_eq!(
        format_utc_seconds(4_107_542_400 - 1),
        "2100-02-28T23:59:59Z"
    );
    assert_eq!(format_utc_seconds(4_107_542_400), "2100-03-01T00:00:00Z");
    // 2400 is a leap year.
    assert_eq!(format_utc_seconds(13_574_563_200), "2400-02-29T00:00:00Z");
    assert_eq!(
        format_utc_seconds(13_574_563_200 + DAY),
        "2400-03-01T00:00:00Z"
    );
}

#[test]
fn days_from_civil_inverts_civil_from_days() {
    for days in [0, 59, 19_782, 19_783, 47_541, 157_113, 2_932_896] {
        let (year, month, day) = civil_from_days(days);
        assert_eq!(days_from_civil(year, month, day), Some(days), "day {days}");
    }
    assert_eq!(days_from_civil(1969, 12, 31), None);
    assert_eq!(days_from_civil(2023, 2, 29), None);
    assert_eq!(days_from_civil(2024, 0, 1), None);
    assert_eq!(days_from_civil(2024, 1, 0), None);
}

#[test]
fn parse_utc_seconds_inverts_format_utc_seconds() {
    for secs in [
        0,
        1_700_000_000,
        1_709_210_096,
        4_107_542_399,
        13_574_563_200,
    ] {
        let text = format_utc_seconds(secs);
        assert_eq!(parse_utc_seconds(&text), Some(secs), "{text}");
    }
    assert_eq!(parse_utc_seconds("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_utc_seconds("2024-02-29T12:34:56Z"),
        Some(1_709_210_096)
    );
    assert_eq!(
        parse_utc_seconds("2023-11-14T22:13:20Z"),
        Some(1_700_000_000)
    );
}

#[test]
fn parse_utc_seconds_refuses_every_other_form() {
    for text in [
        "2023-11-14T22:13:20",
        "2023-11-14T22:13:20+00:00",
        "2023-11-14T22:13:20.5Z",
        "2023-13-14T22:13:20Z",
        "2023-02-30T22:13:20Z",
        "2023-11-14T24:00:00Z",
        "1969-12-31T23:59:59Z",
        "2023-11-14T22:13:20Zx",
        "2023-11-14 22:13:20Z",
        "2023-11-14T22:60:20Z",
        "2023-11-14T22:13:60Z",
        "+023-11-14T22:13:20Z",
        "",
    ] {
        assert_eq!(parse_utc_seconds(text), None, "{text}");
    }
}

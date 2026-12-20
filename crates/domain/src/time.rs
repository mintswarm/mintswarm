//! Calendar time in UTC: the one proleptic Gregorian conversion the workspace uses.

use std::time::{SystemTime, UNIX_EPOCH};

/// The proleptic Gregorian date `days` days after 1970-01-01, after Howard Hinnant's
/// `civil_from_days`, for non-negative days only.
pub fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

/// The days from 1970-01-01 to the proleptic Gregorian date `year`-`month`-`day`, after Howard
/// Hinnant's `days_from_civil`, the inverse of [`civil_from_days`]; `None` before 1970 or for a
/// month or day out of range.
pub fn days_from_civil(year: u64, month: u64, day: u64) -> Option<u64> {
    if year < 1970 || !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let year = year - u64::from(month <= 2);
    let era = year / 400;
    let year_of_era = year % 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

/// The number of days in `month` of `year`.
fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `secs` seconds after the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ`, such as
/// `2023-11-14T22:13:20Z`. A year past 9999 has more than four digits.
pub fn format_utc_seconds(secs: u64) -> String {
    let (year, month, day) = civil_from_days(secs / 86_400);
    let of_day = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// Formats `time` as RFC 3339 in UTC with milliseconds, such as `2024-02-29T12:34:56.789Z`.
/// A time before the Unix epoch is given as the epoch.
pub fn format_rfc3339_utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let (year, month, day) = civil_from_days(secs / 86_400);
    let of_day = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        since.subsec_millis()
    )
}

/// The seconds after the Unix epoch that `text` names, the exact inverse of
/// [`format_utc_seconds`]: only `YYYY-MM-DDTHH:MM:SSZ` with a valid date from 1970 and a time
/// from `00:00:00` to `23:59:59` is read; anything else, an offset, fractional seconds or
/// trailing text included, is `None`.
pub fn parse_utc_seconds(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() != 20 {
        return None;
    }
    for (index, &byte) in bytes.iter().enumerate() {
        let expected = match index {
            4 | 7 => b'-',
            10 => b'T',
            13 | 16 => b':',
            19 => b'Z',
            _ => {
                if !byte.is_ascii_digit() {
                    return None;
                }
                continue;
            }
        };
        if byte != expected {
            return None;
        }
    }
    let number = |range: std::ops::Range<usize>| {
        bytes[range]
            .iter()
            .fold(0u64, |value, &digit| value * 10 + u64::from(digit - b'0'))
    };
    let (hour, minute, second) = (number(11..13), number(14..16), number(17..19));
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(number(0..4), number(5..7), number(8..10))?;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

//! The small part of RFC 3339 that the provider replies use.

/// Parse a timestamp to Unix seconds. A fraction of a second is discarded.
///
/// `naive_is_utc` accepts a value without a zone, which `google-auth` can write.
pub(crate) fn parse(text: &str, naive_is_utc: bool) -> Option<i64> {
    let bytes = text.as_bytes();
    if !text.is_ascii() || bytes.len() < 19 {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = &text[from..to];
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let separators = bytes[4] == b'-'
        && bytes[7] == b'-'
        && matches!(bytes[10], b'T' | b't')
        && bytes[13] == b':'
        && bytes[16] == b':';
    if !separators {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &fraction[digits..];
    }
    let offset_s = match rest {
        "Z" | "z" => 0,
        "" if naive_is_utc => 0,
        _ => {
            let zone = rest.as_bytes();
            if zone.len() != 6 || zone[3] != b':' {
                return None;
            }
            let sign = match zone[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let digit = |i: usize| zone[i].is_ascii_digit().then(|| i64::from(zone[i] - b'0'));
            let hours = digit(1)? * 10 + digit(2)?;
            let minutes = digit(4)? * 10 + digit(5)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            sign * (hours * 3600 + minutes * 60)
        }
    };
    Some(
        days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second.min(59)
            - offset_s,
    )
}

/// Format Unix seconds as a UTC timestamp.
pub(crate) fn format(unix_s: i64) -> String {
    let (days, seconds) = (unix_s.div_euclid(86_400), unix_s.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

// Howard Hinnant's civil calendar algorithms, with 1970-01-01 as day 0.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12 + 1;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_forms_that_google_sends() {
        assert_eq!(parse("1970-01-01T00:00:00Z", false), Some(0));
        assert_eq!(parse("2000-03-01T00:00:00Z", false), Some(951_868_800));
        assert_eq!(
            parse("2026-12-16T12:30:45.123456789Z", false),
            Some(1_797_424_245)
        );
        assert_eq!(
            parse("2026-12-16T16:30:45+04:00", false),
            Some(1_797_424_245)
        );
        assert_eq!(
            parse("2026-12-16T07:30:45-05:00", false),
            Some(1_797_424_245)
        );
    }

    #[test]
    fn a_value_without_a_zone_needs_permission() {
        assert_eq!(parse("2026-12-16T12:30:45.5", true), Some(1_797_424_245));
        assert_eq!(parse("2026-12-16T12:30:45.5", false), None);
    }

    #[test]
    fn rejects_invalid_timestamps() {
        for text in [
            "",
            "2026-12-16",
            "2026-13-01T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-12-16T24:00:00Z",
            "2026-12-16T12:30:45.Z",
            "2026-12-16T12:30:45+0400",
            "2026-12-16T12:30:45Zx",
            "2026-12-16T12:30:45+0é:0",
            "+026-12-16T12:30:45Z",
        ] {
            assert_eq!(parse(text, true), None, "{text:?}");
        }
    }

    #[test]
    fn format_round_trips() {
        for unix_s in [0, 951_868_799, 1_797_424_245, 4_102_444_800] {
            assert_eq!(parse(&format(unix_s), false), Some(unix_s));
        }
    }
}

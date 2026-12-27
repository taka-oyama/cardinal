//! Reading and showing points in time and lengths of time, both in nanoseconds.
//!
//! A point in time is written as RFC 3339 defines it. The module `time`, which programs use, is
//! in `std/time.card`.

use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

const SECOND: i128 = 1_000_000_000;
const DAY: i64 = 86_400;

/// The time now, since 1970 in UTC.
pub fn now() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

/// The days from 1970-01-01 to this date. The year starts in March here, so that a leap day is
/// its last, and 400 years are always 146097 days.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let (era, year) = (year.div_euclid(400), year.rem_euclid(400));
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + year * 365 + year / 4 - year / 100 + day_of_year - 719_468
}

/// The other way round: year, month and day.
fn date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year + year / 4 - year / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let month = (from_march + 2) % 12 + 1;
    let year = era * 400 + year + (month <= 2) as i64;
    (year, month, day_of_year - (153 * from_march + 2) / 5 + 1)
}

/// Shows a point in time as in `2026-12-27T12:00:00.250Z`. The fraction has 3, 6 or 9 digits,
/// as many as it needs.
pub fn show_instant(nanos: i128, out: &mut String) {
    let (secs, nanos) = (nanos.div_euclid(SECOND) as i64, nanos.rem_euclid(SECOND) as u32);
    let (year, month, day) = date(secs.div_euclid(DAY));
    let time = secs.rem_euclid(DAY);
    let (h, m, s) = (time / 3600, time / 60 % 60, time % 60);
    write!(out, "{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}").unwrap();
    match nanos {
        0 => {}
        n if n % 1_000_000 == 0 => write!(out, ".{:03}", n / 1_000_000).unwrap(),
        n if n % 1000 == 0 => write!(out, ".{:06}", n / 1000).unwrap(),
        n => write!(out, ".{n:09}").unwrap(),
    }
    out.push('Z');
}

/// Reads what `show_instant` writes, and other forms of RFC 3339, as in
/// `2026-12-27T21:00:00.5+09:00`. Says what is wrong with any other text.
pub fn parse_instant(text: &str) -> Result<i128, String> {
    let Some(Written {
        date,
        time,
        nanos,
        zone,
    }) = written(text)
    else {
        return Err("expected a time such as 2026-12-27T12:00:00Z".into());
    };
    let (year, month, day) = date;
    let leap = year % 4 == 0 && year % 100 != 0 || year % 400 == 0;
    let last = match month {
        2 => 28 + leap as i64,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !(1..=12).contains(&month) || !(1..=last).contains(&day) {
        return Err(format!("there is no day {year:04}-{month:02}-{day:02}"));
    }
    let (h, m, s) = time;
    if h > 23 || m > 59 || s > 59 {
        return Err(format!("there is no time {h:02}:{m:02}:{s:02}"));
    }
    let (sign, zone_h, zone_m) = zone;
    if zone_h > 23 || zone_m > 59 {
        return Err(format!("there is no time zone {zone_h:02}:{zone_m:02} from UTC"));
    }
    let secs = days(year, month, day) * DAY + h * 3600 + m * 60 + s - sign * (zone_h * 3600 + zone_m * 60);
    if !(days(0, 1, 1) * DAY..days(10_000, 1, 1) * DAY).contains(&secs) {
        return Err("the year in UTC must be from 0 to 9999".into());
    }
    Ok(secs as i128 * SECOND + nanos)
}

/// The parts of a time as they are written, which may be too large.
struct Written {
    date: (i64, i64, i64),
    time: (i64, i64, i64),
    nanos: i128,
    /// 1 or -1, and the hours and minutes from UTC.
    zone: (i64, i64, i64),
}

fn written(text: &str) -> Option<Written> {
    let mut rest = text.as_bytes();
    let date = (number(&mut rest, 4)?, part(&mut rest, b"-")?, part(&mut rest, b"-")?);
    one_of(&mut rest, b"Tt")?;
    let time = (number(&mut rest, 2)?, part(&mut rest, b":")?, part(&mut rest, b":")?);
    let mut nanos = 0;
    if one_of(&mut rest, b".").is_some() {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        nanos = number(&mut rest, digits)? as i128 * 10_i128.pow(9 - digits as u32);
    }
    let zone = match one_of(&mut rest, b"Zz+-")? {
        b'+' => (1, number(&mut rest, 2)?, part(&mut rest, b":")?),
        b'-' => (-1, number(&mut rest, 2)?, part(&mut rest, b":")?),
        _ => (1, 0, 0),
    };
    let all = Written {
        date,
        time,
        nanos,
        zone,
    };
    rest.is_empty().then_some(all)
}

/// Takes one of these characters from the front.
fn one_of(rest: &mut &[u8], chars: &[u8]) -> Option<u8> {
    let (first, after) = rest.split_first()?;
    if !chars.contains(first) {
        return None;
    }
    *rest = after;
    Some(*first)
}

/// Takes a number with exactly this many digits.
fn number(rest: &mut &[u8], digits: usize) -> Option<i64> {
    let (number, after) = rest.split_at_checked(digits)?;
    *rest = after;
    number
        .iter()
        .try_fold(0, |n, b| b.is_ascii_digit().then(|| n * 10 + (b - b'0') as i64))
}

/// Takes a sign and the two digits after it.
fn part(rest: &mut &[u8], sign: &[u8]) -> Option<i64> {
    one_of(rest, sign)?;
    number(rest, 2)
}

/// Shows a length of time as in `1d 2h 30m 4.5s`, or `250ms` if it is less than a second.
pub fn show_duration(nanos: i128, out: &mut String) {
    let left = nanos.unsigned_abs();
    let (secs, nanos_left) = (left / SECOND as u128, (left % SECOND as u128) as u32);
    let mut parts = Vec::new();
    if secs == 0 && nanos_left > 0 {
        let (unit, name) = match nanos_left {
            n if n >= 1_000_000 => (1_000_000, "ms"),
            n if n >= 1000 => (1000, "us"),
            _ => (1, "ns"),
        };
        parts.push(decimal(nanos_left as u128, unit, name));
    } else {
        for (n, name) in [
            (secs / DAY as u128, "d"),
            (secs / 3600 % 24, "h"),
            (secs / 60 % 60, "m"),
        ] {
            if n > 0 {
                parts.push(format!("{n}{name}"));
            }
        }
        if secs % 60 > 0 || nanos_left > 0 || parts.is_empty() {
            let left = secs % 60 * SECOND as u128 + nanos_left as u128;
            parts.push(decimal(left, SECOND as u128, "s"));
        }
    }
    let text = parts.join(" ");
    match (nanos < 0, parts.len()) {
        (false, _) => out.push_str(&text),
        (true, 1) => write!(out, "-{text}").unwrap(),
        (true, _) => write!(out, "-({text})").unwrap(),
    }
}

/// `n` in a unit that is `unit` long, with as many decimals as it needs.
fn decimal(n: u128, unit: u128, name: &str) -> String {
    let digits = unit.ilog10() as usize;
    let fraction = format!("{:0digits$}", n % unit);
    match fraction.trim_end_matches('0') {
        "" => format!("{}{name}", n / unit),
        fraction => format!("{}.{fraction}{name}", n / unit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(nanos: i128) -> String {
        let mut out = String::new();
        show_instant(nanos, &mut out);
        out
    }

    #[test]
    fn every_day() {
        let (first, last) = (days(0, 1, 1), days(9999, 12, 31));
        assert_eq!((first, last), (-719_528, 2_932_896));
        let mut want = (0, 1, 1);
        for d in first..=last {
            assert_eq!(date(d), want);
            let (year, month, day) = want;
            assert_eq!(days(year, month, day), d);
            // The next day is in this month, or the first of the next one.
            let text = |month: i64, day: i64| format!("{year:04}-{month:02}-{day:02}T00:00:00Z");
            want = match (parse_instant(&text(month, day + 1)), month) {
                (Ok(_), _) => (year, month, day + 1),
                (Err(_), 12) => (year + 1, 1, 1),
                (Err(_), _) => (year, month + 1, 1),
            };
        }
        assert_eq!(want, (10_000, 1, 1));
    }

    #[test]
    fn text_and_back() {
        for (nanos, text) in [
            (0, "1970-01-01T00:00:00Z"),
            (-1, "1969-12-31T23:59:59.999999999Z"),
            (1_500_000_000, "1970-01-01T00:00:01.500Z"),
            (1_000_001_000, "1970-01-01T00:00:01.000001Z"),
            (951_782_400 * SECOND, "2000-02-29T00:00:00Z"),
            (253_402_300_800 * SECOND - 1, "9999-12-31T23:59:59.999999999Z"),
            (-62_167_219_200 * SECOND, "0000-01-01T00:00:00Z"),
        ] {
            assert_eq!(shown(nanos), text);
            assert_eq!(parse_instant(text), Ok(nanos));
        }
    }

    #[test]
    fn other_forms() {
        for (text, same) in [
            ("2026-12-27t12:00:00z", "2026-12-27T12:00:00Z"),
            ("2026-12-27T21:00:00+09:00", "2026-12-27T12:00:00Z"),
            ("2026-12-27T07:30:00.25-04:30", "2026-12-27T12:00:00.250Z"),
            ("2026-12-31T23:30:00-01:00", "2027-01-01T00:30:00Z"),
            ("2026-12-27T12:00:00-00:00", "2026-12-27T12:00:00Z"),
        ] {
            assert_eq!(parse_instant(text).map(shown), Ok(same.into()));
        }
        for bad in [
            "",
            "2026-12-27",
            "2026-12-27T12:00Z",
            "2026-12-27T12:00:00",
            "2026-12-27 12:00:00Z",
            "2026-12-27T12:00:00.Z",
            "2026-12-27T12:00:00.1234567890Z",
            "2026-12-27T12:00:00+0900",
            "2026-12-27T12:00:00+24:00",
            "2026-12-27T12:00:00Z ",
            "+026-12-27T12:00:00Z",
            "2026-12-27T24:00:00Z",
            "2026-12-27T12:00:60Z",
            "2026-13-01T12:00:00Z",
            "2026-00-01T12:00:00Z",
            "2026-02-29T12:00:00Z",
            "1900-02-29T12:00:00Z",
            "2026-04-31T12:00:00Z",
            "0000-01-01T00:00:00+00:01",
            "9999-12-31T23:59:59-00:01",
            "2026-12-27T12:00:0０Z",
        ] {
            assert!(parse_instant(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn durations() {
        for (nanos, text) in [
            (0, "0s"),
            (1, "1ns"),
            (1_500, "1.5us"),
            (250_000_000, "250ms"),
            (999_999_999, "999.999999ms"),
            (SECOND, "1s"),
            (61 * SECOND + 1, "1m 1.000000001s"),
            (5400 * SECOND, "1h 30m"),
            (90_000 * SECOND, "1d 1h"),
            (-SECOND / 2, "-500ms"),
            (-5400 * SECOND, "-(1h 30m)"),
        ] {
            let mut out = String::new();
            show_duration(nanos, &mut out);
            assert_eq!(out, text);
        }
    }
}

//! Reading and showing dates, points in time and lengths of time. Dates are days since 1970, and
//! the others are in nanoseconds.
//!
//! They are written as RFC 3339 defines it. The module `time`, which programs use, is in
//! `std/time.card`, and time zones are in `zone.rs`.

use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SECOND: i128 = 1_000_000_000;
const DAY: i64 = 86_400;

/// The first and the last point in time. Its seconds since 1970 fit in an `i64`.
pub const FIRST: i128 = i64::MIN as i128 * SECOND;
pub const LAST: i128 = i64::MAX as i128 * SECOND + SECOND - 1;

/// The first and the last day, one beyond the points in time. It can be the day of one of them in
/// a time zone, whose clocks are less than a day from UTC.
const FIRST_DAY: i64 = i64::MIN.div_euclid(DAY) - 1;
const LAST_DAY: i64 = i64::MAX.div_euclid(DAY) + 1;
/// More than the years in this range.
const YEARS: i64 = 300_000_000_000;

/// The time now, since 1970 in UTC.
pub fn now() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

/// How long to wait for a length of time, or `None` if there is nothing to wait for. One that is too
/// long for a `Duration` becomes the longest, which never ends either.
pub fn to_wait(nanos: i128) -> Option<Duration> {
    let secs = u64::try_from(nanos / SECOND).unwrap_or(u64::MAX);
    (nanos > 0).then(|| Duration::new(secs, (nanos % SECOND) as u32))
}

/// The days from 1970-01-01 to this date, which must exist. The year starts in March here, so that a leap day is
/// its last, and 400 years are always 146097 days.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let (era, year) = (year.div_euclid(400), year.rem_euclid(400));
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + year * 365 + year / 4 - year / 100 + day_of_year - 719_468
}

/// The other way round: year, month and day.
pub fn date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year + year / 4 - year / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let month = (from_march + 2) % 12 + 1;
    let year = era * 400 + year + (month <= 2) as i64;
    (year, month, day_of_year - (153 * from_march + 2) / 5 + 1)
}

/// The days from 1970-01-01 to a date that may not exist.
pub fn day(year: i64, month: i64, day: i64) -> Result<i64, String> {
    let far = || Err("the date is out of range".into());
    if !(-YEARS..=YEARS).contains(&year) {
        return far();
    }
    if !(1..=12).contains(&month) || !(1..=days_in(year, month)).contains(&day) {
        return Err(format!("there is no day {year:04}-{month:02}-{day:02}"));
    }
    let days = days(year, month, day);
    if (FIRST_DAY..=LAST_DAY).contains(&days) {
        Ok(days)
    } else {
        far()
    }
}

fn days_in(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && year % 100 != 0 || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The nanoseconds from the start of a day to a time that may not exist.
pub fn time_of_day(hour: i64, minute: i64, second: i64, nanosecond: i64) -> Result<i64, String> {
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return Err(format!("there is no time {hour:02}:{minute:02}:{second:02}"));
    }
    if !(0..SECOND as i64).contains(&nanosecond) {
        return Err("the nanosecond must be from 0 to 999999999".into());
    }
    Ok((hour * 3600 + minute * 60 + second) * SECOND as i64 + nanosecond)
}

/// The same day of the month that many months later, or the last one of a shorter month.
/// Both are days from 1970-01-01. What is too far away gives a day that is out of range.
pub fn add_months(from: i64, months: i64) -> i64 {
    let (year, month, day) = date(from);
    let month = year * 12 + month - 1 + months.clamp(-24 * YEARS, 24 * YEARS);
    let (year, month) = (month.div_euclid(12), month.rem_euclid(12) + 1);
    days(year, month, day.min(days_in(year, month)))
}

/// Shows a date as in `2026-12-27`. Other years than those from 0 to 9999 have a sign and at least
/// six digits, as in `+010000` and `-000001`. That is what JavaScript has, and Java reads it too.
pub fn show_date(days: i64, out: &mut String) {
    let (year, month, day) = date(days);
    match year {
        0..=9999 => write!(out, "{year:04}").unwrap(),
        _ => write!(out, "{year:+07}").unwrap(),
    }
    write!(out, "-{month:02}-{day:02}").unwrap();
}

/// Shows a date and a time as in `2026-12-27T12:00:00.250`. The fraction has 3, 6 or 9 digits,
/// as many as it needs.
pub fn show_date_time(nanos: i128, out: &mut String) {
    let day = DAY as i128 * SECOND;
    show_date(nanos.div_euclid(day) as i64, out);
    let (time, nanos) = (nanos.rem_euclid(day) / SECOND, nanos.rem_euclid(SECOND) as u32);
    let (h, m, s) = (time / 3600, time / 60 % 60, time % 60);
    write!(out, "T{h:02}:{m:02}:{s:02}").unwrap();
    match nanos {
        0 => {}
        n if n % 1_000_000 == 0 => write!(out, ".{:03}", n / 1_000_000).unwrap(),
        n if n % 1000 == 0 => write!(out, ".{:06}", n / 1000).unwrap(),
        n => write!(out, ".{n:09}").unwrap(),
    }
}

/// Shows a point in time, in UTC, as in `2026-12-27T12:00:00.250Z`.
pub fn show_instant(nanos: i128, out: &mut String) {
    show_date_time(nanos, out);
    out.push('Z');
}

/// Reads what `show_date` writes. Says what is wrong with any other text.
pub fn parse_date(text: &str) -> Result<i64, String> {
    let mut rest = text.as_bytes();
    match written_date(&mut rest) {
        Some((y, m, d)) if rest.is_empty() => day(y, m, d),
        _ => Err("expected a date such as 2026-12-27".into()),
    }
}

/// Reads what `show_date_time` writes. The seconds can be left out, as browsers do.
pub fn parse_local(text: &str) -> Result<i128, String> {
    let mut rest = text.as_bytes();
    match written_date_time(&mut rest, true) {
        Some(local) if rest.is_empty() => local.nanos(),
        _ => Err("expected a date and a time without a zone, such as 2026-12-27T12:00:00".into()),
    }
}

/// Reads what `show_instant` writes, and other forms of RFC 3339 / ISO 8601, as in
/// `2026-12-27T21:00:00.5+09:00`, `2026-12-27T12:00Z` or `2026-12-27 12:00:00Z`.
pub fn parse_instant(text: &str) -> Result<i128, String> {
    let mut rest = text.as_bytes();
    let local = written_date_time(&mut rest, true);
    let (Some(local), Some((sign, h, m)), true) = (local, written_offset(&mut rest), rest.is_empty()) else {
        return Err("expected a time such as 2026-12-27T12:00:00Z".into());
    };
    in_range(local.nanos()? - offset_secs(sign, h, m)? as i128 * SECOND)
}

/// Adds a duration in nanoseconds to an instant, stopping if the result is out of range.
pub fn add_instant(nanos: i128, delta: i128) -> Result<i128, String> {
    nanos
        .checked_add(delta)
        .ok_or_else(|| "the time is out of range".to_string())
        .and_then(in_range)
}

/// The seconds from UTC, of hours and minutes that may be too large.
pub fn offset_secs(sign: i64, h: i64, m: i64) -> Result<i64, String> {
    if h > 23 || m > 59 {
        return Err(format!("there is no time zone {h:02}:{m:02} from UTC"));
    }
    Ok(sign * (h * 3600 + m * 60))
}

/// Nanoseconds since 1970, if they are not too many.
pub fn in_range(nanos: i128) -> Result<i128, String> {
    match (FIRST..=LAST).contains(&nanos) {
        true => Ok(nanos),
        false => Err("the time is out of range".into()),
    }
}

/// A date and a time as they are written, which may be too large.
pub struct Written {
    date: (i64, i64, i64),
    time: (i64, i64, i64),
    nanosecond: i64,
}

impl Written {
    /// The nanoseconds since 1970 began there.
    pub fn nanos(&self) -> Result<i128, String> {
        let ((year, month, d), (h, m, s)) = (self.date, self.time);
        let time = time_of_day(h, m, s, self.nanosecond);
        Ok(day(year, month, d)? as i128 * DAY as i128 * SECOND + time? as i128)
    }
}

fn written_date(rest: &mut &[u8]) -> Option<(i64, i64, i64)> {
    let sign = one_of(rest, b"+-");
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let year = match sign {
        None => number(rest, 4)?,
        _ if !(6..=12).contains(&digits) => return None,
        Some(b'+') => number(rest, digits)?,
        Some(_) => Some(-number(rest, digits)?).filter(|y| *y != 0)?,
    };
    Some((year, part(rest, b"-")?, part(rest, b"-")?))
}

pub fn written_date_time(rest: &mut &[u8], short: bool) -> Option<Written> {
    let date = written_date(rest)?;
    one_of(rest, b"Tt ")?;
    let (hour, minute) = (number(rest, 2)?, part(rest, b":")?);
    if short && !rest.starts_with(b":") {
        let time = (hour, minute, 0);
        return Some(Written {
            date,
            time,
            nanosecond: 0,
        });
    }
    let time = (hour, minute, part(rest, b":")?);
    let mut nanosecond = 0;
    if one_of(rest, b".").is_some() {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        nanosecond = number(rest, digits)? * 10_i64.pow(9 - digits as u32);
    }
    Some(Written { date, time, nanosecond })
}

/// Takes `Z`, or 1 or -1 and the hours and minutes from UTC.
pub fn written_offset(rest: &mut &[u8]) -> Option<(i64, i64, i64)> {
    match one_of(rest, b"Zz+-")? {
        b'+' => Some((1, number(rest, 2)?, part(rest, b":")?)),
        b'-' => Some((-1, number(rest, 2)?, part(rest, b":")?)),
        _ => Some((1, 0, 0)),
    }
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

/// Shows a length of time as an ISO 8601 duration, such as `PT30S`, `PT1H30M` or `-PT0.25S`.
pub fn show_iso_duration(nanos: i128, out: &mut String) {
    if nanos < 0 {
        out.push('-');
    }
    out.push_str("PT");
    let abs = nanos.unsigned_abs();
    let total_secs = abs / SECOND as u128;
    let sub_nanos = (abs % SECOND as u128) as u32;
    let hours = total_secs / 3600;
    let mins = total_secs / 60 % 60;
    let secs = total_secs % 60;
    if hours > 0 {
        write!(out, "{hours}H").unwrap();
    }
    if mins > 0 {
        write!(out, "{mins}M").unwrap();
    }
    if secs > 0 || sub_nanos > 0 || (hours == 0 && mins == 0) {
        let left = secs * SECOND as u128 + sub_nanos as u128;
        out.push_str(&decimal(left, SECOND as u128, "S"));
    }
}

/// Reads an ISO 8601 duration with exact units (`D`, `H`, `M`, `S`), such as `PT30S`, `P1DT2H` or
/// `-PT0.25S`. Years, months and weeks are rejected as their length varies.
pub fn parse_iso_duration(text: &str) -> Result<i128, String> {
    let bad = || Err("expected a duration such as PT30S".into());
    let overflow = || Err("the duration is out of range".into());
    let mut rest = text.as_bytes();
    let neg = match rest.first() {
        Some(b'-') => {
            rest = &rest[1..];
            true
        }
        Some(b'+') => {
            rest = &rest[1..];
            false
        }
        _ => false,
    };
    if !matches!(rest.first(), Some(b'P' | b'p')) {
        return bad();
    }
    rest = &rest[1..];
    if rest.is_empty() {
        return bad();
    }

    let mut total: u128 = 0;
    let mut any = false;
    let mut in_time = false;
    let mut time_any = false;
    // Strict unit order: 0 = before D, 1 = after D, 2 = after H, 3 = after M, 4 = after S.
    let mut stage = 0u8;

    while !rest.is_empty() {
        if matches!(rest[0], b'T' | b't') {
            if in_time {
                return bad();
            }
            in_time = true;
            stage = stage.max(1);
            rest = &rest[1..];
            if rest.is_empty() {
                return bad();
            }
            continue;
        }
        let mut whole: u128 = 0;
        let mut count = 0usize;
        while let Some(&b) = rest.first().filter(|b| b.is_ascii_digit()) {
            whole = whole
                .checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as u128))
                .ok_or_else(|| "the duration is out of range".to_string())?;
            rest = &rest[1..];
            count += 1;
        }
        if count == 0 {
            return bad();
        }
        let mut frac: u128 = 0;
        let mut has_frac = false;
        if rest.first() == Some(&b'.') {
            has_frac = true;
            rest = &rest[1..];
            let mut place = 100_000_000u128;
            let mut frac_digits = 0usize;
            while let Some(&b) = rest.first().filter(|b| b.is_ascii_digit()) {
                if place == 0 {
                    return bad();
                }
                frac += (b - b'0') as u128 * place;
                place /= 10;
                rest = &rest[1..];
                frac_digits += 1;
            }
            if frac_digits == 0 {
                return bad();
            }
        }
        let Some(&unit) = rest.first() else {
            return bad();
        };
        rest = &rest[1..];
        let unit = unit.to_ascii_uppercase();
        if !in_time {
            match unit {
                b'Y' | b'M' | b'W' => {
                    return Err("a duration cannot use years, months or weeks".into());
                }
                b'D' if stage == 0 && !has_frac => {
                    let add = whole
                        .checked_mul(86_400 * SECOND as u128)
                        .ok_or_else(|| "the duration is out of range".to_string())?;
                    total = total
                        .checked_add(add)
                        .ok_or_else(|| "the duration is out of range".to_string())?;
                    stage = 1;
                    any = true;
                }
                _ => return bad(),
            }
        } else {
            let (next_stage, scale) = match unit {
                b'H' if stage < 2 && !has_frac => (2, 3_600 * SECOND as u128),
                b'M' if stage < 3 && !has_frac => (3, 60 * SECOND as u128),
                b'S' if stage < 4 => (4, SECOND as u128),
                _ => return bad(),
            };
            let add = whole.checked_mul(scale).and_then(|v| v.checked_add(frac));
            let Some(add) = add else {
                return overflow();
            };
            total = match total.checked_add(add) {
                Some(v) => v,
                None => return overflow(),
            };
            stage = next_stage;
            any = true;
            time_any = true;
        }
    }
    if !any || (in_time && !time_any) {
        return bad();
    }
    if neg {
        if total == i128::MIN.unsigned_abs() {
            Ok(i128::MIN)
        } else if total <= i128::MAX as u128 {
            Ok(-(total as i128))
        } else {
            overflow()
        }
    } else if total <= i128::MAX as u128 {
        Ok(total as i128)
    } else {
        overflow()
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
        let month_len = |year: i64, month: i64| match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
            _ => 28,
        };
        let mut want = (0, 1, 1);
        for d in first..=last {
            assert_eq!(date(d), want);
            let (year, month, day) = want;
            assert_eq!(days(year, month, day), d);
            want = if day < month_len(year, month) {
                (year, month, day + 1)
            } else if month < 12 {
                (year, month + 1, 1)
            } else {
                (year + 1, 1, 1)
            };
        }
        assert_eq!(want, (10_000, 1, 1));
        // Spot-check leap and non-leap February boundaries against RFC 3339 parsing.
        for year in [0, 1900, 1970, 2000, 2024, 2026, 2100, 2400, 9999] {
            let last_feb = month_len(year, 2);
            assert!(parse_instant(&format!("{year:04}-02-{last_feb:02}T00:00:00Z")).is_ok());
            assert!(parse_instant(&format!("{year:04}-02-{:02}T00:00:00Z", last_feb + 1)).is_err());
        }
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
            (-62_167_219_201 * SECOND, "-000001-12-31T23:59:59Z"),
            (253_402_300_800 * SECOND, "+010000-01-01T00:00:00Z"),
            (FIRST, "-292277022657-01-27T08:29:52Z"),
            (LAST, "+292277026596-12-04T15:30:07.999999999Z"),
        ] {
            assert_eq!(shown(nanos), text);
            assert_eq!(parse_instant(text), Ok(nanos));
        }
    }

    #[test]
    fn other_forms() {
        for (text, same) in [
            ("2026-12-27t12:00:00z", "2026-12-27T12:00:00Z"),
            ("2026-12-27T12:00Z", "2026-12-27T12:00:00Z"),
            ("2026-12-27 12:00:00Z", "2026-12-27T12:00:00Z"),
            ("2026-12-27 12:00+09:00", "2026-12-27T03:00:00Z"),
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
            "2026-12-27T12:00:00",
            "2026-12-27  12:00:00Z",
            "2026-12-27\t12:00:00Z",
            "2026-12-27T12:00.5Z",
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
            "10000-01-01T00:00:00Z",
            "+10000-01-01T00:00:00Z",
            "-000000-01-01T00:00:00Z",
            "+292277026596-12-04T15:30:08Z",
            "-292277022657-01-27T08:29:51Z",
            "-292277022657-01-27T08:29:52+00:01",
            "+999999999999-01-01T00:00:00Z",
            "+1000000000000-01-01T00:00:00Z",
            "2026-12-27T12:00:0０Z",
        ] {
            assert!(parse_instant(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("1970-01-02"), Ok(1));
        for bad in [
            "",
            "2026-2-1",
            "2026-02-29",
            "2026-12-27T",
            "26-12-27",
            "2026-12-00",
            "2026/12/27",
        ] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
        for (text, same) in [
            ("2026-12-27T21:05", "2026-12-27T21:05:00"),
            ("2026-12-27t21:05:07.000000001", "2026-12-27T21:05:07.000000001"),
        ] {
            let mut out = String::new();
            show_date_time(parse_local(text).unwrap(), &mut out);
            assert_eq!(out, same);
        }
        for bad in [
            "2026-12-27",
            "2026-12-27T21",
            "2026-12-27T21:05Z",
            "2026-12-27T21:05:00Z",
            "2026-12-27T21:60",
        ] {
            assert!(parse_local(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn months() {
        let day = |text| parse_date(text).unwrap();
        for (from, months, to) in [
            ("2026-01-31", 1, "2026-02-28"),
            ("2024-01-31", 1, "2024-02-29"),
            ("2026-12-27", 1, "2027-01-27"),
            ("2026-12-27", -12, "2025-12-27"),
            ("2026-01-15", -1, "2025-12-15"),
            ("2024-02-29", 12, "2025-02-28"),
            ("2024-02-29", 48, "2028-02-29"),
        ] {
            assert_eq!(add_months(day(from), months), day(to), "{from} and {months}");
        }
        for from in [FIRST_DAY, 0, LAST_DAY] {
            assert!(add_months(from, i64::MAX) > LAST_DAY);
            assert!(add_months(from, i64::MIN) < FIRST_DAY);
        }
    }

    #[test]
    fn waits() {
        assert_eq!(to_wait(i128::MIN), None);
        assert_eq!(to_wait(-1), None);
        assert_eq!(to_wait(0), None);
        assert_eq!(to_wait(1), Some(Duration::from_nanos(1)));
        assert_eq!(to_wait(1_500_000_000), Some(Duration::from_millis(1500)));
        assert_eq!(to_wait(i128::MAX).map(|d| d.as_secs()), Some(u64::MAX));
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

    #[test]
    fn iso_durations() {
        for (nanos, text) in [
            (0, "PT0S"),
            (1, "PT0.000000001S"),
            (1_500, "PT0.0000015S"),
            (250_000_000, "PT0.25S"),
            (30 * SECOND, "PT30S"),
            (90 * SECOND, "PT1M30S"),
            (5400 * SECOND, "PT1H30M"),
            (86_400 * SECOND, "PT24H"),
            (-5 * SECOND, "-PT5S"),
            (-5400 * SECOND - 1, "-PT1H30M0.000000001S"),
            (i128::MAX, "PT47261439850130342147690917H41M55.884105727S"),
            (i128::MIN, "-PT47261439850130342147690917H41M55.884105728S"),
        ] {
            let mut out = String::new();
            show_iso_duration(nanos, &mut out);
            assert_eq!(out, text);
            assert_eq!(parse_iso_duration(text), Ok(nanos));
        }
        assert_eq!(parse_iso_duration("+PT30S"), Ok(30 * SECOND));
        assert_eq!(parse_iso_duration("-PT0S"), Ok(0));
        assert_eq!(parse_iso_duration("pt1h2m3.5s"), Ok((3723 * SECOND) + 500_000_000));
        assert_eq!(parse_iso_duration("P2D"), Ok(2 * 86_400 * SECOND));
        assert_eq!(parse_iso_duration("P1DT2H30M"), Ok((26 * 3600 + 30 * 60) * SECOND));
        assert_eq!(parse_iso_duration("-P1DT30S"), Ok(-(86_430 * SECOND)));
        for bad in [
            "",
            "P",
            "PT",
            "P1DT",
            "30S",
            "PT30",
            "PT.5S",
            "PT1.S",
            "PT1.0000000001S",
            "PT1.5H",
            "PT1.5M",
            "P1.5D",
            "PT1M1H",
            "PT1S1M",
            "PT1S1S",
            "P1D1D",
            "PT1ST2S",
            "P1Y",
            "P1M",
            "P1W",
            "P1Y2DT3H",
            "PT30S ",
            "PT999999999999999999999999999999999999999S",
        ] {
            assert!(parse_iso_duration(bad).is_err(), "{bad}");
        }
    }
}

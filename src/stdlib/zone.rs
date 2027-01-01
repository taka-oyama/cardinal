//! Time zones, for `time.DateTime`, `time.Date` and `time.Clock`. Their rules come from the system, or from
//! the copy in the interpreter where the system has none.
//!
//! A date and a time in a time zone is written as RFC 9557 defines it, which is RFC 3339 with the
//! name of the zone behind it: `2026-12-27T21:00:00+09:00[Asia/Tokyo]`.

use crate::time::{SECOND, in_range, offset_secs, show_date_time, written_date_time, written_offset};
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use jiff::{Timestamp, ToSpan};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{LazyLock, OnceLock, RwLock};

/// The name of the local time zone, if it has no better one.
const LOCAL: &str = "local";
const UTC: &str = "UTC";

/// A point in time, how many seconds the clocks of a time zone are ahead of UTC then, and the
/// name of the zone.
pub type Zoned = (i128, i64, String);

/// The rules of each time zone that a program has used, by its usual name. They stay the same until
/// the program ends, also if the system gets newer ones, which `jiff` would read after some minutes.
static KEPT: LazyLock<RwLock<HashMap<String, TimeZone>>> = LazyLock::new(RwLock::default);

fn kept(name: &str) -> Option<TimeZone> {
    KEPT.read().unwrap().get(name).cloned()
}

/// Keeps the rules of this time zone, unless there are some already.
fn keep(name: &str, zone: TimeZone) -> TimeZone {
    KEPT.write().unwrap().entry(name.into()).or_insert(zone).clone()
}

/// The usual name of the time zone that `text` names, such as `Asia/Tokyo` or `+09:00`.
pub fn find(text: &str) -> Result<String, String> {
    if let Some(secs) = fixed(text) {
        return Ok(offset_text(secs));
    }
    // Text cannot name a local time zone that has no name.
    if text != LOCAL && kept(text).is_some() {
        return Ok(text.into());
    }
    match TimeZone::get(text) {
        Ok(zone) if !zone.is_unknown() => {
            let name = usual(zone.iana_name().unwrap_or(text));
            keep(&name, zone);
            Ok(name)
        }
        _ => Err(format!("there is no time zone {text:?}")),
    }
}

/// The name of the local time zone: that of the variable `TZ`, or else that of the system. It is UTC
/// if neither says, but a `TZ` that names no time zone is an error. It stays the same until the
/// program ends, also if the system gets another one.
pub fn local() -> Result<String, String> {
    static NAME: OnceLock<Result<String, String>> = OnceLock::new();
    NAME.get_or_init(find_local).clone()
}

fn find_local() -> Result<String, String> {
    // `jiff` looks at `TZ` first, and at the system only if it is not set.
    match (TimeZone::try_system(), std::env::var_os("TZ")) {
        (Ok(zone), _) if !zone.is_unknown() => {
            let name = zone.iana_name().map_or(LOCAL.into(), usual);
            keep(&name, zone);
            Ok(name)
        }
        (_, Some(text)) if !text.is_empty() => Err(format!(
            "the environment variable `TZ` is {text:?}, which is not a time zone"
        )),
        _ => Ok(UTC.into()),
    }
}

/// UTC has two names that are common, and many systems use the longer one.
fn usual(name: &str) -> String {
    if name == "Etc/UTC" { UTC.into() } else { name.into() }
}

/// The seconds from UTC of a zone such as `+09:00`, which has no other name.
fn fixed(text: &str) -> Option<i64> {
    let mut rest = text.as_bytes();
    let (sign, h, m) = written_offset(&mut rest).filter(|_| text.len() == 6 && rest.is_empty())?;
    offset_secs(sign, h, m).ok()
}

/// The time zone with a name that `find` or `local` gave.
fn zone(name: &str) -> Result<TimeZone, String> {
    if let Some(secs) = fixed(name) {
        return Ok(TimeZone::fixed(
            Offset::from_seconds(secs as i32).expect("less than a day"),
        ));
    }
    match kept(name) {
        Some(zone) => Ok(zone),
        // Only UTC, which needs no `find`.
        None => TimeZone::get(name)
            .map(|zone| keep(name, zone))
            .map_err(|_| format!("there is no time zone {name:?}")),
    }
}

/// The seconds of a time with the same offset that is near enough for `jiff`, which ends with the
/// year 9999. The rules repeat every 400 years, as the calendar does. None begin before the year 0.
fn near(nanos: i128) -> i64 {
    const CYCLE: i128 = 146_097 * 86_400;
    // In the year 9987.
    const END: i128 = 253_000_000_000;
    let secs = nanos.div_euclid(SECOND).max(-63_000_000_000);
    let secs = if secs < END {
        secs
    } else {
        END - CYCLE + (secs - END) % CYCLE
    };
    secs as i64
}

/// A point in time in the time zone with this name.
pub fn at(name: &str, nanos: i128) -> Result<Zoned, String> {
    let near = Timestamp::from_second(near(nanos)).expect("in range");
    let offset = zone(name)?.to_offset(near);
    let offset = offset.seconds() as i64;
    Ok((in_range(nanos)?, offset, name.into()))
}

/// The point in time at which the clocks of a time zone show this. If they show it twice, it is
/// the first time. If they skip it, it is as much later as they skip.
pub fn shown(name: &str, local: i128) -> Result<Zoned, String> {
    let (AmbiguousOffset::Unambiguous { offset }
    | AmbiguousOffset::Gap { before: offset, .. }
    | AmbiguousOffset::Fold { before: offset, .. }) = offsets(name, local)?;
    at(name, local - offset.seconds() as i128 * SECOND)
}

fn offsets(name: &str, local: i128) -> Result<AmbiguousOffset, String> {
    let epoch = DateTime::constant(1970, 1, 1, 0, 0, 0, 0);
    let local = epoch.checked_add(near(local).seconds()).expect("in range");
    Ok(zone(name)?.to_ambiguous_timestamp(local).offset())
}

/// Writes `2026-12-27T21:00:00+09:00[Asia/Tokyo]`. There is no name if the offset is all there
/// is to know, and UTC is a `Z`.
pub fn show(nanos: i128, offset: i64, name: &str, out: &mut String) {
    show_date_time(nanos + offset as i128 * SECOND, out);
    match name {
        UTC => out.push('Z'),
        LOCAL => out.push_str(&offset_text(offset)),
        _ if fixed(name).is_some() => out.push_str(name),
        _ => write!(out, "{}[{name}]", offset_text(offset)).unwrap(),
    }
}

/// An offset as in `+09:00`. Before there were time zones, some had seconds, which are rounded.
fn offset_text(secs: i64) -> String {
    let mins = in_minutes(secs);
    let sign = if mins < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", mins.abs() / 60, mins.abs() % 60)
}

fn in_minutes(secs: i64) -> i64 {
    (secs + 30 * secs.signum()) / 60
}

/// Reads what `show` writes. Says what is wrong with any other text.
pub fn parse(text: &str) -> Result<Zoned, String> {
    let (time, name) = match text.strip_suffix(']').and_then(|t| t.split_once('[')) {
        Some((time, name)) => (time, Some(name)),
        None => (text, None),
    };
    let mut rest = time.as_bytes();
    let local = written_date_time(&mut rest, false);
    let utc = matches!(rest.first(), Some(b'Z' | b'z'));
    let (Some(local), Some((sign, h, m)), true) = (local, written_offset(&mut rest), rest.is_empty()) else {
        return Err("expected a time such as 2026-12-27T12:00:00Z or 2026-12-27T21:00:00+09:00[Asia/Tokyo]".into());
    };
    let (local, secs) = (local.nanos()?, offset_secs(sign, h, m)?);
    match name {
        None if utc => at(UTC, local),
        None => at(&offset_text(secs), local - secs as i128 * SECOND),
        // Here `Z` says when it is, but not what the clocks of the zone show.
        Some(name) if utc => at(&find(name)?, local),
        Some(name) => {
            let name = find(name)?;
            let (first, second) = match offsets(&name, local)? {
                AmbiguousOffset::Unambiguous { offset } => (Some(offset), None),
                AmbiguousOffset::Fold { before, after } => (Some(before), Some(after)),
                AmbiguousOffset::Gap { .. } => (None, None),
            };
            let offsets = [first, second].into_iter().flatten().map(|o| o.seconds() as i64);
            match offsets.into_iter().find(|o| in_minutes(*o) * 60 == secs) {
                Some(offset) => at(&name, local - offset as i128 * SECOND),
                None => Err(format!(
                    "the clocks of {name} do not show this time at {}",
                    offset_text(secs)
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{FIRST, LAST};

    fn read(text: &str) -> Result<String, String> {
        parse(text).map(|(nanos, offset, name)| {
            let mut out = String::new();
            show(nanos, offset, &name, &mut out);
            out
        })
    }

    #[test]
    fn text_and_back() {
        for text in [
            "2026-12-27T12:00:00Z",
            "2026-12-27T21:00:00+09:00",
            "2026-12-27T21:00:00.000000001+09:00[Asia/Tokyo]",
            "2026-07-01T09:00:00-04:00[America/New_York]",
            "2026-11-01T01:30:00-04:00[America/New_York]",
            "2026-11-01T01:30:00-05:00[America/New_York]",
            "1880-01-01T00:00:00+09:19[Asia/Tokyo]",
            "2026-12-27T12:00:00+00:00[Europe/London]",
            "9999-12-31T23:59:59-05:00[America/Bogota]",
            // Daylight saving goes on after the year 9999.
            "+010026-07-01T09:00:00-04:00[America/New_York]",
            "+010026-12-01T09:00:00-05:00[America/New_York]",
        ] {
            assert_eq!(read(text).as_deref(), Ok(text));
        }
        for (text, same) in [
            (
                "2026-12-27T12:00:00Z[Asia/Tokyo]",
                "2026-12-27T21:00:00+09:00[Asia/Tokyo]",
            ),
            (
                "2026-12-27T21:00:00+09:00[asia/tokyo]",
                "2026-12-27T21:00:00+09:00[Asia/Tokyo]",
            ),
            ("2026-12-27T12:00:00-00:00", "2026-12-27T12:00:00+00:00"),
        ] {
            assert_eq!(read(text).as_deref(), Ok(same));
        }
        for bad in [
            "2026-12-27T21:00:00",
            "2026-12-27T21:00:00[Asia/Tokyo]",
            "2026-12-27T21:00:00+08:00[Asia/Tokyo]",
            "2026-12-27T21:00:00+09:00[Asia/Nowhere]",
            "2026-12-27T21:00:00+09:00[]",
            "2026-12-27T21:00:00+09:00[Asia/Tokyo",
            "2026-12-27T21:00:00+09:00[Asia/Tokyo][x]",
            "2026-12-27T21:00:00+09:00[local]",
            "2026-12-27T21:00:00+09:00[../../../etc/passwd]",
            // The clocks skip this.
            "2026-03-08T02:30:00-05:00[America/New_York]",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ends() {
        for (name, first, last) in [
            (
                "UTC",
                "-292277022657-01-27T08:29:52Z",
                "+292277026596-12-04T15:30:07.999999999Z",
            ),
            (
                "+23:59",
                "-292277022657-01-28T08:28:52+23:59",
                "+292277026596-12-05T15:29:07.999999999+23:59",
            ),
            (
                "-23:59",
                "-292277022657-01-26T08:30:52-23:59",
                "+292277026596-12-03T15:31:07.999999999-23:59",
            ),
            (
                "Asia/Tokyo",
                "-292277022657-01-27T17:48:51+09:19[Asia/Tokyo]",
                "+292277026596-12-05T00:30:07.999999999+09:00[Asia/Tokyo]",
            ),
        ] {
            for (limit, beyond, want) in [(FIRST, -1, first), (LAST, 1, last)] {
                let (nanos, offset, _) = at(name, limit).unwrap();
                let mut out = String::new();
                show(nanos, offset, name, &mut out);
                assert_eq!(out, want);
                assert_eq!(parse(want), Ok((nanos, offset, name.into())));
                assert_eq!(
                    shown(name, nanos + offset as i128 * SECOND),
                    Ok((nanos, offset, name.into()))
                );
                assert!(at(name, limit + beyond).is_err());
            }
        }
    }

    #[test]
    fn skipped_and_shown_twice() {
        let at = |text: &str| {
            let (nanos, offset, name) = shown("America/New_York", crate::time::parse_local(text).unwrap()).unwrap();
            let mut out = String::new();
            show(nanos, offset, &name, &mut out);
            out
        };
        assert_eq!(at("2026-03-08T02:30"), "2026-03-08T03:30:00-04:00[America/New_York]");
        assert_eq!(at("2026-11-01T01:30"), "2026-11-01T01:30:00-04:00[America/New_York]");
    }
}

//! Making, reading and showing UUIDs, as RFC 9562 defines them.
//!
//! A UUID is kept as one number. From the top it has 48 bits, 4 for the version,
//! 12 more, 2 for the variant and the last 62.

use crate::rand;
use std::time::{SystemTime, UNIX_EPOCH};

fn random() -> Result<u128, String> {
    let mut bytes = [0; 16];
    rand::fill(&mut bytes)?;
    Ok(u128::from_be_bytes(bytes))
}

fn mark(bits: u128, version: u128) -> u128 {
    bits & !(0xf << 76) & !(0b11 << 62) | version << 76 | 0b10 << 62
}

pub fn v4() -> Result<u128, String> {
    Ok(mark(random()?, 4))
}

/// The random part of a version 7 UUID, which follows its 48 bits of time.
const TAIL: u32 = 74;

/// Makes version 7 UUIDs, each greater than the one before.
#[derive(Default)]
pub struct V7 {
    ms: u64,
    tail: u128,
}

impl V7 {
    pub fn make(&mut self) -> Result<u128, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        self.at(now.as_millis() as u64, random()?);
        Ok(mark(
            (self.ms as u128) << 80 | self.tail >> 62 << 64 | self.tail & ((1 << 62) - 1),
            7,
        ))
    }

    /// Moves on to the time `ms`, or by a random step if the clock has not moved on.
    fn at(&mut self, ms: u64, random: u128) {
        let fresh = random >> (128 - TAIL);
        if ms > self.ms {
            (self.ms, self.tail) = (ms, fresh);
            return;
        }
        self.tail += 1 + (random & 0xffff_ffff);
        if self.tail >> TAIL != 0 {
            // Clear the top bit so another overflow is far away.
            (self.ms, self.tail) = (self.ms + 1, fresh & !(1 << (TAIL - 1)));
        }
    }
}

/// Reads the usual form, such as `f81d4fae-7dec-11d0-a765-00a0c91e6bf6`.
pub fn parse(s: &str) -> Option<u128> {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return None;
    }
    let mut out = 0u128;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return None;
            }
            continue;
        }
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        out = out << 4 | digit as u128;
    }
    Some(out)
}

pub fn from_bytes(bytes: &[u8]) -> Result<u128, String> {
    let arr: [u8; 16] = bytes
        .try_into()
        .map_err(|_| format!("a uuid needs 16 bytes, found {}", bytes.len()))?;
    Ok(u128::from_be_bytes(arr))
}

pub fn to_bytes(u: u128) -> Vec<u8> {
    u.to_be_bytes().to_vec()
}

/// The RFC 9562 version, if the variant is RFC 9562 (`10`) and the version nibble is non-zero.
pub fn version(u: u128) -> Option<u8> {
    let variant = u >> 62 & 0b11;
    let ver = (u >> 76 & 0xf) as u8;
    (variant == 0b10 && ver != 0).then_some(ver)
}

/// Nanoseconds since the Unix epoch, for a version 7 UUID.
pub fn timestamp_nanos(u: u128) -> Option<i128> {
    (version(u) == Some(7)).then_some((u >> 80) as i128 * 1_000_000)
}

pub fn show(u: u128) -> String {
    let part = |from: u32, bits: u32| u >> from & ((1 << bits) - 1);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        part(96, 32),
        part(80, 16),
        part(64, 16),
        part(48, 16),
        part(0, 48)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_back() {
        let s = "f81d4fae-7dec-11d0-a765-00a0c91e6bf6";
        assert_eq!(parse(s), Some(0xf81d4fae7dec11d0a76500a0c91e6bf6));
        assert_eq!(show(parse(&s.to_uppercase()).unwrap()), s);
        assert_eq!(show(0), "00000000-0000-0000-0000-000000000000");
        for bad in [
            "",
            "f81d4fae7dec11d0a76500a0c91e6bf6",
            "{f81d4fae-7dec-11d0-a765-00a0c91e6bf6}",
            "f81d4fae-7dec-11d0-a765-00a0c91e6bfg",
            "f81d4fae-7dec-11d0-a765-00a0c91e6bf",
            "f81d4fae-7dec-11d0-a7650-0a0c91e6bf6",
            "+81d4fae-7dec-11d0-a765-00a0c91e6bf6",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn versions() {
        for _ in 0..1000 {
            let u = v4().unwrap();
            assert_eq!((u >> 76 & 0xf, u >> 62 & 0b11), (4, 0b10));
        }
        let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
        let u = V7::default().make().unwrap();
        assert_eq!((u >> 76 & 0xf, u >> 62 & 0b11), (7, 0b10));
        assert!((before..before + 60_000).contains(&(u >> 80)));
    }

    #[test]
    fn v7_grows() {
        let mut v7 = V7::default();
        let all: Vec<u128> = (0..10_000).map(|_| v7.make().unwrap()).collect();
        assert!(all.is_sorted_by(|a, b| a < b));

        // The clock stands still, goes back, and the random part runs full.
        let mut v7 = V7 { ms: 5, tail: 7 };
        v7.at(5, 0);
        assert_eq!((v7.ms, v7.tail), (5, 8));
        v7.at(3, 1);
        assert_eq!((v7.ms, v7.tail), (5, 10));
        v7.tail = (1 << TAIL) - 1;
        v7.at(5, 0);
        assert_eq!((v7.ms, v7.tail), (6, 0));
        v7.tail = (1 << TAIL) - 1;
        v7.at(6, u128::MAX);
        assert_eq!(v7.ms, 7);
        assert_eq!(v7.tail >> (TAIL - 1), 0);
    }

    #[test]
    fn bytes_version_and_timestamp() {
        let u = parse("f81d4fae-7dec-11d0-a765-00a0c91e6bf6").unwrap();
        let bytes = to_bytes(u);
        assert_eq!(bytes.len(), 16);
        assert_eq!(bytes[0], 0xf8);
        assert_eq!(bytes[15], 0xf6);
        assert_eq!(from_bytes(&bytes), Ok(u));
        assert!(from_bytes(&[0; 15]).is_err());
        assert!(from_bytes(&[0; 17]).is_err());

        assert_eq!(version(0), None);
        assert_eq!(version(u128::MAX), None);
        assert_eq!(version(u), Some(1));
        assert_eq!(timestamp_nanos(u), None);

        let r4 = v4().unwrap();
        assert_eq!(version(r4), Some(4));
        assert_eq!(timestamp_nanos(r4), None);

        let r7 = V7::default().make().unwrap();
        assert_eq!(version(r7), Some(7));
        assert_eq!(timestamp_nanos(r7), Some((r7 >> 80) as i128 * 1_000_000));
    }
}

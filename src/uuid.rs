//! Making, reading and showing UUIDs, as RFC 9562 defines them.
//!
//! A UUID is kept as one number. From the top it has 48 bits, 4 for the version,
//! 12 more, 2 for the variant and the last 62.

use std::time::{SystemTime, UNIX_EPOCH};

fn random() -> Result<u128, String> {
    let mut bytes = [0; 16];
    match getrandom::fill(&mut bytes) {
        Ok(()) => Ok(u128::from_be_bytes(bytes)),
        Err(e) => Err(format!("cannot get random numbers from the system: {e}")),
    }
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
            (self.ms, self.tail) = (self.ms + 1, fresh);
        }
    }
}

/// Reads the usual form, such as `f81d4fae-7dec-11d0-a765-00a0c91e6bf6`.
pub fn parse(s: &str) -> Option<u128> {
    let hyphens = [8, 13, 18, 23];
    let fits = |(i, b): (usize, u8)| {
        if hyphens.contains(&i) {
            b == b'-'
        } else {
            b.is_ascii_hexdigit()
        }
    };
    if s.len() != 36 || !s.bytes().enumerate().all(fits) {
        return None;
    }
    u128::from_str_radix(&s.replace('-', ""), 16).ok()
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
    }
}

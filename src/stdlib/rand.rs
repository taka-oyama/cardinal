//! Random numbers, for the module `rand`.
//!
//! What a seed gives must never change, as programs may keep the seed of a map or a replay. So
//! `Seeded`, `up_to`, `decimal` and `shuffle` have to use the same bits in the same order for
//! good. The tests here and in `tests/programs/ok/rand.card` hold some of the numbers. The trait
//! `Generator` in `src/std/rand.card` does the same as `shuffle` here.

use crate::types::IntTy;
use crate::value::{Range, Value};
use std::cell::RefCell;
use std::mem::take;

/// Fills it with what nobody can guess.
pub fn fill(bytes: &mut [u8]) -> Result<(), String> {
    getrandom::fill(bytes).map_err(|e| format!("cannot get random numbers from the system: {e}"))
}

/// Where random bits come from.
pub trait Bits {
    fn next(&mut self) -> Result<u64, String>;
}

/// The random numbers of the operating system, which nobody can guess.
pub struct System;

/// How many numbers to ask the system for at once, as asking takes long.
const AHEAD: usize = 32;

thread_local! {
    /// Numbers from the system, and how many of them are left.
    static READY: RefCell<([u64; AHEAD], usize)> = const { RefCell::new(([0; AHEAD], 0)) };
}

impl Bits for System {
    fn next(&mut self) -> Result<u64, String> {
        READY.with_borrow_mut(|(ready, left)| {
            if *left == 0 {
                let mut bytes = [0; AHEAD * 8];
                fill(&mut bytes)?;
                for (n, b) in ready.iter_mut().zip(bytes.as_chunks().0) {
                    *n = u64::from_le_bytes(*b);
                }
                *left = AHEAD;
            }
            *left -= 1;
            // One that was given out does not stay in memory.
            Ok(take(&mut ready[*left]))
        })
    }
}

/// The generator xoshiro256** by David Blackman and Sebastiano Vigna.
#[derive(Clone, Copy)]
pub struct Seeded([u64; 4]);

impl Seeded {
    /// Fills the state with SplitMix64, as its authors suggest.
    pub fn new(mut seed: u64) -> Seeded {
        Seeded([(); 4].map(|()| {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let z = (seed ^ seed >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ z >> 31
        }))
    }

    /// The state as a program keeps it, in an `arr<u64>`.
    pub fn load(state: &[Value]) -> Seeded {
        Seeded(std::array::from_fn(|i| match state[i] {
            Value::Int(IntTy::U64, n) => n as u64,
            _ => unreachable!("checked: the state has integers"),
        }))
    }

    pub fn store(self) -> [Value; 4] {
        self.0.map(|n| Value::Int(IntTy::U64, n as i64))
    }
}

impl Bits for Seeded {
    fn next(&mut self) -> Result<u64, String> {
        let s = &mut self.0;
        let n = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        Ok(n)
    }
}

/// The numbers that a generator of the program has given so far.
pub struct Given<'v> {
    numbers: std::slice::Iter<'v, Value>,
    /// Whether they were not enough. What is made of them means nothing then.
    pub needs_more: bool,
}

impl Given<'_> {
    pub fn new(numbers: &[Value]) -> Given<'_> {
        Given {
            numbers: numbers.iter(),
            needs_more: false,
        }
    }
}

impl Bits for Given<'_> {
    fn next(&mut self) -> Result<u64, String> {
        match self.numbers.next() {
            Some(Value::Int(IntTy::U64, n)) => Ok(*n as u64),
            Some(_) => unreachable!("checked: these are `u64`s"),
            None => {
                self.needs_more = true;
                Err(String::new())
            }
        }
    }
}

/// A number from 0 to `max`, all of which are equally likely. It takes as many bits as `max` has and
/// tries again if they are more than that, as a remainder would prefer some numbers.
fn up_to(bits: &mut impl Bits, max: u128) -> Result<u128, String> {
    let mask = u128::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
    loop {
        let mut n = bits.next()? as u128;
        if max > u64::MAX as u128 {
            n |= (bits.next()? as u128) << 64;
        }
        if n & mask <= max {
            return Ok(n & mask);
        }
    }
}

/// A decimal from `lo` to `hi`, in steps of which `1 << digits` lead from one to the other. `round`
/// turns it into one of the type.
fn decimal(
    bits: &mut impl Bits,
    (lo, hi, inclusive): (f64, f64, bool),
    digits: u32,
    round: fn(f64) -> f64,
) -> Result<f64, String> {
    let steps = 1u64 << digits;
    // The way from one end to the other can be too long for the type, but half of it is not.
    let part = if (hi - lo).is_finite() { 1.0 } else { 0.5 };
    let (from, way) = (lo * part, hi * part - lo * part);
    loop {
        let step = up_to(bits, (steps - !inclusive as u64) as u128)? as f64 / steps as f64;
        let x = round((from + way * step) / part);
        // Rounding can end up at the end, or past it.
        if x < hi || inclusive {
            return Ok(x.min(hi));
        }
    }
}

/// Any item of a `range`. The error says what is wrong with the range, after its text.
pub fn pick(bits: &mut impl Bits, range: &Value) -> Result<Value, String> {
    let (lo, hi, inclusive) = range.as_range().expect("checked: this is a range");
    let Some(hi) = hi else {
        return Err("it has no end".into());
    };
    let ends = match (lo, hi) {
        (Value::F32(lo), Value::F32(hi)) => (*lo as f64, *hi as f64, inclusive),
        (Value::F64(lo), Value::F64(hi)) => (*lo, *hi, inclusive),
        _ => {
            let r = Range::new(lo, Some(hi), inclusive);
            let last = r.last().ok_or("nothing is in it")?;
            // Some numbers are not characters, and these leave them out.
            let place = |n: i128| if r.ty.is_none() && n > 0xd7ff { n - 0x800 } else { n };
            let number = |n: i128| if r.ty.is_none() && n > 0xd7ff { n + 0x800 } else { n };
            let n = up_to(bits, place(last).wrapping_sub(place(r.lo)) as u128)?;
            return Ok(r.item(number(place(r.lo).wrapping_add(n as i128))));
        }
    };
    if !ends.0.is_finite() || !ends.1.is_finite() {
        return Err("both ends must be finite".into());
    }
    if ends.0 > ends.1 || ends.0 == ends.1 && !inclusive {
        return Err("nothing is in it".into());
    }
    Ok(match lo {
        Value::F32(_) => Value::F32(decimal(bits, ends, f32::MANTISSA_DIGITS, |x| x as f32 as f64)? as f32),
        _ => Value::F64(decimal(bits, ends, f64::MANTISSA_DIGITS, |x| x)?),
    })
}

/// Mixes the items, with every order equally likely.
pub fn shuffle<T>(bits: &mut impl Bits, items: &mut [T]) -> Result<(), String> {
    for last in (1..items.len()).rev() {
        items.swap(last, up_to(bits, last as u128)? as usize);
    }
    Ok(())
}

/// The most bytes that a token can have.
const LONGEST: i64 = 65_536;

/// Bytes that nobody can guess, as hex text.
pub fn token(bytes: i64) -> Result<String, String> {
    if !(1..=LONGEST).contains(&bytes) {
        return Err(format!("a token has from 1 to {LONGEST} bytes, not {bytes}"));
    }
    let mut all = vec![0; bytes as usize];
    fill(&mut all)?;
    let digit = |n: u8| char::from(b"0123456789abcdef"[n as usize]);
    Ok(all.iter().flat_map(|b| [digit(b >> 4), digit(b & 15)]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(numbers: &[u64]) -> Vec<Value> {
        numbers.iter().map(|n| Value::Int(IntTy::U64, *n as i64)).collect()
    }

    #[test]
    fn known_numbers() {
        // The same as in the crate `rand_xoshiro`.
        let mut s = Seeded([1, 2, 3, 4]);
        let first = [(); 4].map(|()| s.next().unwrap());
        assert_eq!(first, [11520, 0, 1509978240, 1215971899390074240]);
        // SplitMix64 for the seed 0.
        let seeded = Seeded::new(0).0;
        assert_eq!(seeded[..2], [0xe220a8397b1dcdaf, 0x6e789e6aa1b965f4]);
    }

    #[test]
    fn tries_again_above_the_largest() {
        let get = |n: &[u64], max| up_to(&mut Given::new(&numbers(n)), max);
        assert_eq!(get(&[7, 6, 5], 5), Ok(5));
        assert_eq!(get(&[u64::MAX], 0), Ok(0));
        assert_eq!(get(&[u64::MAX], u64::MAX as u128), Ok(u64::MAX as u128));
        assert_eq!(get(&[1, 2], u128::MAX), Ok(2 << 64 | 1));
        assert_eq!(get(&[3, 3, 0, 2], 1 << 65), Ok(2 << 64));
        assert!(get(&[7, 6], 5).is_err());
    }

    #[test]
    fn decimals_stay_inside() {
        let all = 1 << 53;
        let get = |n: &[u64], lo, hi, inclusive| {
            decimal(&mut Given::new(&numbers(n)), (lo, hi, inclusive), 53, |x| x).unwrap()
        };
        assert_eq!(get(&[0], 0.0, 1.0, false), 0.0);
        assert_eq!(get(&[all - 1], 0.0, 1.0, false), 1.0 - f64::EPSILON / 2.0);
        assert_eq!(get(&[all], 0.0, 1.0, true), 1.0);
        // This rounds up to the end, which is not in the range.
        let next = 1.0 + f64::EPSILON;
        assert_eq!(get(&[all - 1, 0], 1.0, next, false), 1.0);
        assert_eq!(get(&[all], 0.1, 0.7, true), 0.7);
        // The way between these is longer than any `float`.
        assert_eq!(get(&[0], f64::MIN, f64::MAX, true), f64::MIN);
        assert_eq!(get(&[all / 2], f64::MIN, f64::MAX, true), 0.0);
        assert_eq!(get(&[all], f64::MIN, f64::MAX, true), f64::MAX);
        assert_eq!(get(&[9], 5.0, 5.0, true), 5.0);
    }

    /// How far the counts are from equal ones, as the chi-squared test has it.
    fn unevenness(counts: &[u32]) -> f64 {
        let mean = counts.iter().sum::<u32>() as f64 / counts.len() as f64;
        counts.iter().map(|c| (*c as f64 - mean).powi(2) / mean).sum()
    }

    /// The limits are passed by chance about once in a million runs. The seeded ones are the same
    /// in every run.
    fn all_equally_likely(bits: &mut impl Bits) {
        let mut faces = [0; 6];
        let mut tenths = [0; 10];
        let mut orders = [0; 24];
        for _ in 0..240_000 {
            faces[up_to(bits, 5).unwrap() as usize] += 1;
            tenths[(decimal(bits, (0.0, 1.0, false), 53, |x| x).unwrap() * 10.0) as usize] += 1;
            let mut items = [0, 1, 2, 3].map(|n| Value::Int(IntTy::Int, n));
            shuffle(bits, &mut items).unwrap();
            let at = |n| {
                items
                    .iter()
                    .position(|v| matches!(v, Value::Int(_, m) if *m == n))
                    .unwrap()
            };
            // Which of the 24 orders it is.
            let before = |n: i64| (0..n).filter(|m| at(*m) < at(n)).count();
            orders[before(1) + 2 * before(2) + 6 * before(3)] += 1;
        }
        assert!(unevenness(&faces) < 36.0, "{faces:?}");
        assert!(unevenness(&tenths) < 46.0, "{tenths:?}");
        assert!(unevenness(&orders) < 73.0, "{orders:?}");
    }

    #[test]
    fn equally_likely() {
        all_equally_likely(&mut Seeded::new(42));
        all_equally_likely(&mut System);
    }

    #[test]
    fn tokens() {
        let (a, b) = (token(32).unwrap(), token(32).unwrap());
        assert!(a != b && a.len() == 64 && a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(token(LONGEST).unwrap().len(), 131_072);
        assert!(token(0).is_err() && token(LONGEST + 1).is_err());
    }
}

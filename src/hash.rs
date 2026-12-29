//! Hashes map keys with SipHash-1-3, as Rust does by default. Its secret keys are random, so
//! that someone who sends keys to a program cannot choose ones that all collide.
//!
//! Rust's own version takes bytes. This one takes whole numbers, which most keys are, and is
//! small enough to become part of the code around it.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Default)]
pub struct Keyed;

impl BuildHasher for Keyed {
    type Hasher = Sip;

    #[inline]
    fn build_hasher(&self) -> Sip {
        static KEYS: OnceLock<[u64; 2]> = OnceLock::new();
        let [a, b] = *KEYS.get_or_init(|| {
            let random = RandomState::new();
            [random.hash_one(0), random.hash_one(1)]
        });
        Sip::new(a, b)
    }
}

pub struct Sip {
    v: [u64; 4],
    /// How many bytes were hashed, of which only the last 8 bits matter.
    len: u64,
}

impl Sip {
    #[inline]
    fn new(a: u64, b: u64) -> Sip {
        Sip {
            v: [
                a ^ 0x736f6d6570736575,
                b ^ 0x646f72616e646f6d,
                a ^ 0x6c7967656e657261,
                b ^ 0x7465646279746573,
            ],
            len: 0,
        }
    }

    #[inline(always)]
    fn round(&mut self) {
        let [mut a, mut b, mut c, mut d] = self.v;
        a = a.wrapping_add(b);
        c = c.wrapping_add(d);
        b = b.rotate_left(13) ^ a;
        d = d.rotate_left(16) ^ c;
        a = a.rotate_left(32).wrapping_add(d);
        c = c.wrapping_add(b);
        d = d.rotate_left(21) ^ a;
        b = b.rotate_left(17) ^ c;
        self.v = [a, b, c.rotate_left(32), d];
    }

    #[inline(always)]
    fn block(&mut self, m: u64) {
        self.v[3] ^= m;
        self.round();
        self.v[0] ^= m;
    }
}

impl Hasher for Sip {
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.len = self.len.wrapping_add(8);
        self.block(n);
    }

    #[inline]
    fn write_u128(&mut self, n: u128) {
        self.write_u64(n as u64);
        self.write_u64((n >> 64) as u64);
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.write_u64(n as u64);
    }

    #[inline]
    fn write_u16(&mut self, n: u16) {
        self.write_u64(n as u64);
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    #[inline]
    fn write_i8(&mut self, n: i8) {
        self.write_u64(n as u8 as u64);
    }

    #[inline]
    fn write_i16(&mut self, n: i16) {
        self.write_u64(n as u16 as u64);
    }

    #[inline]
    fn write_i32(&mut self, n: i32) {
        self.write_u64(n as u32 as u64);
    }

    #[inline]
    fn write_i64(&mut self, n: i64) {
        self.write_u64(n as u64);
    }

    #[inline]
    fn write_i128(&mut self, n: i128) {
        self.write_u128(n as u128);
    }

    #[inline]
    fn write_isize(&mut self, n: isize) {
        self.write_u64(n as u64);
    }

    /// The length goes first, so that texts next to each other cannot be mistaken for others.
    fn write(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.write_u64(u64::from_le_bytes(last));
        }
    }

    #[inline]
    fn finish(&self) -> u64 {
        let mut end = Sip { ..*self };
        end.block(self.len << 56);
        end.v[2] ^= 0xff;
        end.round();
        end.round();
        end.round();
        end.v[0] ^ end.v[1] ^ end.v[2] ^ end.v[3]
    }
}

#[cfg(test)]
mod tests {
    use super::Sip;
    use std::hash::Hasher;

    #[test]
    fn is_the_known_hash() {
        // For whole words it must agree with a version made by others.
        for words in [vec![], vec![0], vec![1, 2], vec![u64::MAX, 7, 1 << 63]] {
            let mut ours = Sip::new(0, 0);
            let mut known = std::collections::hash_map::DefaultHasher::new();
            for w in words {
                ours.write_u64(w);
                known.write(&w.to_le_bytes());
            }
            assert_eq!(ours.finish(), known.finish());
        }
    }

    #[test]
    fn tells_texts_apart() {
        let hash = |parts: &[&str]| {
            let mut h = Sip::new(3, 4);
            parts.iter().for_each(|p| h.write(p.as_bytes()));
            h.finish()
        };
        assert_ne!(hash(&["ab", "c"]), hash(&["a", "bc"]));
        assert_ne!(hash(&["a"]), hash(&["a\0"]));
        assert_ne!(hash(&["12345678"]), hash(&["12345678", ""]));
    }

    #[test]
    fn hashes_integers_as_words() {
        let mut a = Sip::new(1, 2);
        a.write_i64(-42);
        a.write_i128(-99);
        a.write_u16(7);
        let mut b = Sip::new(1, 2);
        b.write_u64(-42i64 as u64);
        b.write_u128(-99i128 as u128);
        b.write_u64(7);
        assert_eq!(a.finish(), b.finish());
    }
}

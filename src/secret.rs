//! The type `secret`: a text that is scrambled as long as it is in memory.
//!
//! This is against crash dumps, memory that is written to disk, and freed memory that somebody else gets to
//! see. Whoever can read all memory of the running program finds the key as well.

use crate::rand;
use aws_lc_rs::cipher::{AES_256, DecryptingKey, DecryptionContext, UnboundCipherKey};
use aws_lc_rs::constant_time::verify_slices_are_equal;
use std::fmt::{self, Debug, Formatter};
use std::sync::OnceLock;
use zeroize::{Zeroize, Zeroizing};

/// How `print` and JSON show every secret.
pub const HIDDEN: &str = "***";

const KEY: usize = 32;

/// The key for all secrets, which is made when the first one is.
static ALL: OnceLock<&'static [u8; KEY]> = OnceLock::new();

pub struct Secret {
    /// Where its part of the endless key stream starts. No two secrets have the same one.
    start: [u8; 16],
    scrambled: Box<[u8]>,
}

impl Secret {
    pub fn new(text: &str) -> Result<Secret, String> {
        let mut s = Secret {
            start: [0; 16],
            scrambled: text.as_bytes().into(),
        };
        // Many clients of `http` have an empty one.
        if !text.is_empty() {
            if ALL.get().is_none() {
                // Another thread may have been faster, whose key counts then.
                let _ = ALL.set(new_key()?);
            }
            rand::fill(&mut s.start)?;
            flip(&s.start, &mut s.scrambled);
        }
        Ok(s)
    }

    /// Calls the function with the text, which is wiped afterwards.
    pub fn with_text<T>(&self, f: impl FnOnce(&str) -> T) -> T {
        f(str::from_utf8(&self.bytes()).expect("it was made of text"))
    }

    fn bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut bytes = Zeroizing::new(self.scrambled.to_vec());
        if !bytes.is_empty() {
            flip(&self.start, &mut bytes);
        }
        bytes
    }
}

/// Takes equally long wherever the two differ, so that nobody can guess one letter by letter. Only their
/// lengths may show.
impl PartialEq for Secret {
    fn eq(&self, other: &Secret) -> bool {
        verify_slices_are_equal(&self.bytes(), &other.bytes()).is_ok()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.scrambled.zeroize();
        self.start.zeroize();
    }
}

impl Debug for Secret {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.write_str(HIDDEN)
    }
}

/// Scrambles bytes, or makes them readable again. In this mode of AES the two are the same.
fn flip(start: &[u8; 16], bytes: &mut [u8]) {
    let key = ALL.get().expect("each secret that is not empty has made sure of it");
    // The library wipes its copies of the key.
    let key = UnboundCipherKey::new(&AES_256, *key).and_then(DecryptingKey::ctr);
    let start = DecryptionContext::Iv128(start.into());
    key.and_then(|key| key.decrypt(bytes, start).map(|_| ()))
        .expect("the key and the start have the right lengths");
}

fn new_key() -> Result<&'static [u8; KEY], String> {
    let key = place()?;
    rand::fill(key)?;
    Ok(key)
}

/// Room for the key in memory of its own, which the system does not write to disk.
#[cfg(unix)]
fn place() -> Result<&'static mut [u8; KEY], String> {
    use std::ptr::null_mut;
    let (access, kind) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON);
    // SAFETY: this is new memory, which nobody else has. It is all zeros, at least as large as asked for, and
    // never given back. The calls after it only change what the system does with it.
    unsafe {
        let at = libc::mmap(null_mut(), KEY, access, kind, -1, 0);
        if at == libc::MAP_FAILED {
            let why = std::io::Error::last_os_error();
            return Err(format!("cannot get memory for the key of the secrets: {why}"));
        }
        // Where the system refuses one of these, the secrets are still scrambled.
        libc::mlock(at, KEY);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::madvise(at, KEY, libc::MADV_DONTDUMP);
        Ok(&mut *at.cast())
    }
}

#[cfg(not(unix))]
fn place() -> Result<&'static mut [u8; KEY], String> {
    Ok(Box::leak(Box::new([0; KEY])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_the_text_back() {
        for text in ["", "a", "hunter2", "é日本", &"long ".repeat(1000)] {
            let s = Secret::new(text).unwrap();
            assert!(s.with_text(|t| t == text));
            assert!(s == Secret::new(text).unwrap());
            assert!(s != Secret::new(&format!("{text}.")).unwrap());
        }
        assert!(Secret::new("hunter2").unwrap() != Secret::new("hunter3").unwrap());
    }

    #[test]
    fn is_scrambled() {
        let [a, b] = [(); 2].map(|()| Secret::new("the same long text").unwrap());
        assert_ne!(*a.scrambled, *b"the same long text");
        assert_ne!(a.scrambled, b.scrambled);
        assert_eq!(format!("{a:?}"), "***");
    }

    /// The flags of the memory that holds the key: `dd` keeps it out of crash dumps, and `lo` out of swap.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_key_stays_in_memory() {
        Secret::new("x").unwrap();
        let key = ALL.get().unwrap().as_ptr() as usize;
        let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut inside = false;
        let flags = maps.lines().find_map(|l| {
            let ends = l.split(' ').next().and_then(|r| r.split_once('-'));
            if let Some((Ok(start), Ok(end))) = ends.map(|(a, b)| (parse(a), parse(b))) {
                inside = (start..end).contains(&key);
            }
            l.strip_prefix("VmFlags:").filter(|_| inside)
        });
        let flags: Vec<_> = flags.expect("the key is somewhere").split_whitespace().collect();
        assert!(flags.contains(&"dd"), "{flags:?}");
        assert!(flags.contains(&"lo"), "{flags:?}");

        fn parse(s: &str) -> Result<usize, std::num::ParseIntError> {
            usize::from_str_radix(s, 16)
        }
    }
}

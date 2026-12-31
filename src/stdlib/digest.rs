//! Hashes and signatures, for the module `hash`.

use aws_lc_rs::digest::{SHA256, SHA512, digest};
use aws_lc_rs::hmac::{HMAC_SHA256, Key, sign, verify};
use twox_hash::{XxHash3_64, XxHash3_128};

pub fn sha256(data: &[u8]) -> Vec<u8> {
    digest(&SHA256, data).as_ref().to_vec()
}

pub fn sha512(data: &[u8]) -> Vec<u8> {
    digest(&SHA512, data).as_ref().to_vec()
}

pub fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

pub fn xxh3(data: &[u8], seed: u64) -> u64 {
    XxHash3_64::oneshot_with_seed(seed, data)
}

pub fn xxh3_128(data: &[u8]) -> u128 {
    XxHash3_128::oneshot(data)
}

pub fn hmac_sha256(data: &[u8], key: &[u8]) -> Vec<u8> {
    sign(&Key::new(HMAC_SHA256, key), data).as_ref().to_vec()
}

/// Whether the signature is that of the data. It takes equally long wherever it is wrong.
pub fn verify_hmac_sha256(data: &[u8], signature: &[u8], key: &[u8]) -> bool {
    verify(&Key::new(HMAC_SHA256, key), data, signature).is_ok()
}

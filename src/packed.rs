//! Bodies that are packed with gzip or zstd, for the client and the server of the module `http`.

use flate2::Compression;
use flate2::write::{GzEncoder, MultiGzDecoder};
use hyper::header::{ACCEPT_ENCODING, CONTENT_ENCODING, HeaderMap};
use std::io::{self, Write};
use zstd::stream::write::Decoder;

/// What the client can unpack.
pub const KNOWN: &str = "zstd, gzip";
/// How far back a body with zstd can point, as a power of two. RFC 9659 allows 8 MB for HTTP. The memory it
/// takes to unpack one goes up with this.
const WINDOW: u32 = 23;

/// Collects a body, and unpacks it as it comes in.
pub enum Unpacker {
    Plain(Limited),
    Gzip(MultiGzDecoder<Limited>),
    Zstd(Decoder<'static, Limited>),
}

/// Why a body cannot be used.
#[derive(Debug, PartialEq)]
pub enum Broken {
    /// It is larger than the limit, unpacked.
    TooLarge,
    /// It is not what its headers say, or needs too much memory.
    Not(&'static str),
}

/// A text of up to `max` bytes.
pub struct Limited {
    bytes: Vec<u8>,
    max: usize,
    full: bool,
}

impl Write for Limited {
    fn write(&mut self, more: &[u8]) -> io::Result<usize> {
        if more.len() > self.max - self.bytes.len() {
            self.full = true;
            return Err(io::Error::other("too large"));
        }
        self.bytes.extend_from_slice(more);
        Ok(more.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Unpacker {
    pub fn new(headers: &HeaderMap, max: usize) -> io::Result<Unpacker> {
        let (bytes, full) = (Vec::new(), false);
        let to = Limited { bytes, max, full };
        let mut all = headers.get_all(CONTENT_ENCODING).iter();
        let packed = all.next().filter(|_| all.next().is_none());
        let packed = packed
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase());
        Ok(match packed.as_deref() {
            Some("gzip" | "x-gzip") => Unpacker::Gzip(MultiGzDecoder::new(to)),
            Some("zstd") => {
                let mut d = Decoder::new(to)?;
                d.window_log_max(WINDOW)?;
                Unpacker::Zstd(d)
            }
            _ => Unpacker::Plain(to),
        })
    }

    pub fn is_packed(&self) -> bool {
        !matches!(self, Unpacker::Plain(_))
    }

    pub fn add(&mut self, part: &[u8]) -> Result<(), Broken> {
        let done = match self {
            Unpacker::Plain(p) => p.write_all(part),
            Unpacker::Gzip(p) => p.write_all(part),
            Unpacker::Zstd(p) => p.write_all(part),
        };
        done.map_err(|_| self.broken())
    }

    /// Gives all of it, once there is no more to add.
    pub fn finish(mut self) -> Result<Vec<u8>, Broken> {
        let done = match &mut self {
            Unpacker::Plain(_) => Ok(()),
            Unpacker::Gzip(p) => p.try_finish(),
            Unpacker::Zstd(p) => p.do_finish(),
        };
        if done.is_err() {
            return Err(self.broken());
        }
        Ok(std::mem::take(&mut self.output().bytes))
    }

    fn output(&mut self) -> &mut Limited {
        match self {
            Unpacker::Plain(p) => p,
            Unpacker::Gzip(p) => p.get_mut(),
            Unpacker::Zstd(p) => p.get_mut(),
        }
    }

    fn broken(&mut self) -> Broken {
        if self.output().full {
            return Broken::TooLarge;
        }
        Broken::Not(match self {
            Unpacker::Zstd(_) => "zstd",
            _ => "gzip",
        })
    }
}

/// Whether a client says that it can unpack gzip.
pub fn takes_gzip(headers: &HeaderMap) -> bool {
    let all = headers.get_all(ACCEPT_ENCODING).iter();
    let mut any = false;
    for one in all.filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')) {
        let (name, options) = one.split_once(';').unwrap_or((one, ""));
        let q = options.split(';').find_map(|o| {
            let (name, value) = o.split_once('=')?;
            name.trim().eq_ignore_ascii_case("q").then_some(value.trim())
        });
        let wanted = q.is_none_or(|q| q.parse::<f64>().is_ok_and(|q| q > 0.0));
        match name.trim().to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => return wanted,
            "*" => any = wanted,
            _ => {}
        }
    }
    any
}

/// Packs a text with gzip, for speed more than for size.
pub fn gzip(text: &[u8]) -> Vec<u8> {
    let mut to = GzEncoder::new(Vec::with_capacity(text.len() / 4), Compression::fast());
    to.write_all(text)
        .and_then(|()| to.finish())
        .expect("a `Vec` takes all of it")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    fn unpack(kind: &'static str, parts: &[&[u8]], max: usize) -> Result<Vec<u8>, Broken> {
        let headers = HeaderMap::from_iter([(CONTENT_ENCODING, HeaderValue::from_static(kind))]);
        let mut u = Unpacker::new(&headers, max).unwrap();
        for p in parts {
            u.add(p)?;
        }
        u.finish()
    }

    #[test]
    fn unpacking() {
        let text = "Ana ".repeat(100_000).into_bytes();
        let zstd = zstd::encode_all(&*text, 3).unwrap();
        for (kind, packed) in [("gzip", gzip(&text)), ("X-Gzip", gzip(&text)), ("zstd", zstd)] {
            let name = if kind == "zstd" { "zstd" } else { "gzip" };
            let parts: Vec<&[u8]> = packed.chunks(7).collect();
            assert_eq!(unpack(kind, &parts, text.len()).as_deref(), Ok(&*text), "{kind}");
            // Two of them after each other are one text.
            assert_eq!(
                unpack(kind, &[&packed, &packed], usize::MAX).map(|t| t.len()),
                Ok(800_000)
            );
            assert_eq!(unpack(kind, &parts, text.len() - 1), Err(Broken::TooLarge), "{kind}");
            for part in [&packed[..5], &packed[..packed.len() - 1], b"not packed at all"] {
                assert_eq!(unpack(kind, &[part], usize::MAX), Err(Broken::Not(name)), "{kind}");
            }
            let mut wrong = packed.clone();
            let middle = wrong.len() - 6;
            wrong[middle] ^= 1;
            assert_eq!(unpack(kind, &[&wrong], usize::MAX), Err(Broken::Not(name)), "{kind}");
        }
        assert_eq!(unpack("br", &[b"as it is"], 8).as_deref(), Ok(&b"as it is"[..]));
        assert_eq!(unpack("br", &[b"as ", b"it is"], 7), Err(Broken::TooLarge));
    }

    #[test]
    fn a_window_that_is_too_large() {
        let pack = |window| {
            let mut e = zstd::Encoder::new(Vec::new(), 1).unwrap();
            e.window_log(window).unwrap();
            e.write_all(b"Ana").unwrap();
            e.finish().unwrap()
        };
        assert_eq!(unpack("zstd", &[&pack(23)], 9).as_deref(), Ok(&b"Ana"[..]));
        assert_eq!(unpack("zstd", &[&pack(24)], 9), Err(Broken::Not("zstd")));
    }

    #[test]
    fn who_takes_gzip() {
        let takes = |text| {
            takes_gzip(&HeaderMap::from_iter([(
                ACCEPT_ENCODING,
                HeaderValue::from_static(text),
            )]))
        };
        for yes in [
            "gzip",
            "br, GZIP;q=0.5",
            "deflate,x-gzip",
            "*",
            "br;q=1.0, *;q=0.1",
            "gzip ; q=1",
        ] {
            assert!(takes(yes), "{yes}");
        }
        for no in ["", "br", "gzip;q=0", "gzip;q=0.000, *", "*;q=0", "gzipped", "gzip;q=x"] {
            assert!(!takes(no), "{no}");
        }
        assert!(!takes_gzip(&HeaderMap::new()));
    }
}

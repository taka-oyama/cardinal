//! Addresses such as `https://example.com/users?page=2#top`, for the type `Uri` of the module `http`.
//!
//! They are read as RFC 3986 defines them, and characters that cannot stand somewhere are written as
//! `%20` and the like.

use std::borrow::Cow;
use std::fmt::Write;
use std::net::Ipv6Addr;

/// The parts of an address. All but the scheme and the host are kept as they are sent.
pub struct Uri<T> {
    pub scheme: Option<T>,
    pub host: Option<T>,
    /// Any number, if the program has put it there. One from a text is a port.
    pub port: Option<i64>,
    pub path: T,
    /// What follows the `?`.
    pub search: T,
    pub fragment: Option<T>,
}

/// What can stand in the path beside letters and digits, and also after the `?` and the `#`.
const IN_PATH: &str = "-._~!$&'()*+,;=:@/";

/// Writes a text with `%20` and the like for all but letters, digits and those in `keep`.
fn escape(s: &str, keep: &str, out: &mut String) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || keep.as_bytes().contains(&b) {
            out.push(b as char);
        } else {
            write!(out, "%{b:02X}").expect("a String takes everything");
        }
    }
}

/// Percent-encodes bytes that do not satisfy `fits`, preserving existing valid `%XX` escapes.
pub fn encode_preserving(s: &str, fits: impl Fn(u8) -> bool) -> Cow<'_, str> {
    let bytes = s.as_bytes();
    let hex = |i: usize| {
        bytes.get(i).is_some_and(u8::is_ascii_hexdigit) && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
    };
    let keep_byte = |i: usize, b: u8| if b == b'%' { hex(i + 1) } else { fits(b) };
    if bytes.iter().enumerate().all(|(i, &b)| keep_byte(i, b)) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    for (i, &b) in bytes.iter().enumerate() {
        if keep_byte(i, b) {
            out.push(b as char);
        } else {
            write!(out, "%{b:02X}").expect("a String takes everything");
        }
    }
    Cow::Owned(out)
}

/// The same for a text that may have some of it done already, so that a `%20` stays.
fn tidy(s: &str, more: &str) -> String {
    let keep = format!("{IN_PATH}{more}");
    encode_preserving(s, |b| b.is_ascii_alphanumeric() || keep.as_bytes().contains(&b)).into_owned()
}

fn tidy_path(s: &str) -> String {
    let slash = if s.is_empty() || s.starts_with('/') { "" } else { "/" };
    format!("{slash}{}", tidy(s, ""))
}

fn is_scheme(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn is_host(s: &str) -> bool {
    match s.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        Some(ip) => ip.parse::<Ipv6Addr>().is_ok(),
        None => {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        }
    }
}

fn scheme(s: &str) -> Result<String, String> {
    if is_scheme(s) {
        return Ok(s.to_ascii_lowercase());
    }
    Err(format!("{s:?} is not a scheme such as `https`"))
}

fn host(s: &str) -> Result<String, String> {
    if is_host(s) {
        return Ok(s.to_ascii_lowercase());
    }
    let why = match s.rsplit_once(':') {
        _ if s.is_empty() => return Err("the host is empty".into()),
        Some((name, port)) if is_host(name) && port.bytes().all(|b| b.is_ascii_digit()) => "; the port goes on its own",
        _ if s.contains("://") => "; `Uri.parse` reads a whole address",
        _ if s.parse::<Ipv6Addr>().is_ok() => "; write it in `[` and `]`",
        _ if s.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '.')) => {
            "; one with other letters than a to z is written as `xn--..`"
        }
        _ => "",
    };
    Err(format!("{s:?} is not a host{why}"))
}

/// Makes a text fit as one part of an address.
pub fn part(name: &str, s: &str) -> Result<String, String> {
    match name {
        "scheme" => scheme(s),
        "host" => host(s),
        "path" => Ok(tidy_path(s)),
        "fragment" => Ok(tidy(s, "?")),
        // Servers read `/users/..` as `/`, even if the points are escaped, and `/users/` as another
        // address than that of a user.
        _ if matches!(s, "" | "." | "..") => Err(format!("{s:?} cannot be a part of a path")),
        _ => {
            let mut out = String::with_capacity(s.len());
            escape(s, "-._~", &mut out);
            Ok(out)
        }
    }
}

/// The `file://` URL of an absolute path. All but letters, digits and `-._~/` is escaped, as in Python.
pub fn file(path: &str) -> String {
    let mut out = String::from("file://");
    escape(path, "-._~/", &mut out);
    out
}

pub fn parse(text: &str) -> Result<Uri<String>, String> {
    let (rest, fragment) = match text.split_once('#') {
        Some((rest, f)) => (rest, Some(tidy(f, "?"))),
        None => (text, None),
    };
    let (rest, search) = rest.split_once('?').unwrap_or((rest, ""));
    let mut uri = Uri {
        scheme: None,
        host: None,
        port: None,
        path: String::new(),
        search: tidy(search, "?"),
        fragment,
    };
    let path = match rest.split_once("://") {
        Some((name, rest)) if is_scheme(name) => {
            let (place, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            if place.contains('@') {
                // The text is left out, as it may hold a password.
                return Err(
                    "an address cannot hold a user or a password, which go in the header `Authorization`".into(),
                );
            }
            // The `:` in `[::1]` is not in front of a port.
            let (name_, port) = match place.rsplit_once(':') {
                Some((h, p)) if !p.contains(']') => (h, p),
                _ => (place, ""),
            };
            if !port.is_empty() {
                let number = port
                    .parse::<u16>()
                    .ok()
                    .filter(|_| port.bytes().all(|b| b.is_ascii_digit()));
                uri.port = Some(number.map(i64::from).ok_or_else(|| format!("{port:?} is not a port"))?);
            }
            uri.scheme = Some(scheme(name)?);
            uri.host = Some(host(name_)?);
            path
        }
        _ if rest.starts_with("//") => return Err(format!("{text:?} has a host but no scheme such as `https:`")),
        _ if rest.starts_with('/') => rest,
        _ => {
            return Err(format!(
                "expected an address that starts with `https://` or `/`, found {text:?}"
            ));
        }
    };
    uri.path = tidy_path(path);
    Ok(uri)
}

/// Adds a name and a value to what follows the `?`. Without `add`, they take the place of all values
/// with this name.
pub fn with_query(all: &str, name: &str, value: &str, add: bool) -> String {
    let mut new = String::new();
    escape(name, "-._~", &mut new);
    new.push('=');
    escape(value, "-._~", &mut new);
    let mut new = Some(new);
    let mut out: Vec<String> = Vec::new();
    for pair in all.split('&').filter(|p| !p.is_empty()) {
        let same = !add && crate::http::query(pair, name).next().is_some();
        if same {
            out.extend(new.take());
        } else {
            out.push(pair.into());
        }
    }
    out.extend(new);
    out.join("&")
}

/// Writes the address. A program can set the fields to any text, so all of them are made to fit, and
/// nothing in one of them can start the next one. A scheme and a port need a host.
pub fn show(u: &Uri<&str>, out: &mut String) {
    let path = tidy_path(u.path);
    if let Some(host) = u.host.filter(|h| !h.is_empty()) {
        let keep = |fits: bool, s: &str, out: &mut String| match fits {
            true => out.push_str(s),
            false => escape(s, "-._", out),
        };
        let scheme = u.scheme.filter(|s| is_scheme(s)).unwrap_or("https");
        out.push_str(scheme);
        out.push_str("://");
        keep(is_host(host), host, out);
        if let Some(port) = u.port {
            write!(out, ":{port}").expect("a String takes everything");
        }
    } else if path.starts_with("//") {
        // What follows would be read as a host.
        out.push_str("/.");
    } else if path.is_empty() {
        out.push('/');
    }
    out.push_str(&path);
    if !u.search.is_empty() {
        out.push('?');
        out.push_str(&tidy(u.search, "?"));
    }
    if let Some(f) = u.fragment {
        out.push('#');
        out.push_str(&tidy(f, "?"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> String {
        match parse(text) {
            Ok(u) => {
                let mut out = String::new();
                let part = |s: &'_ Option<String>| s.clone();
                let (scheme, host, fragment) = (part(&u.scheme), part(&u.host), part(&u.fragment));
                let u = Uri {
                    scheme: scheme.as_deref(),
                    host: host.as_deref(),
                    port: u.port,
                    path: &u.path,
                    search: &u.search,
                    fragment: fragment.as_deref(),
                };
                show(&u, &mut out);
                out
            }
            Err(why) => why,
        }
    }

    #[test]
    fn read_and_show() {
        for same in [
            "https://example.com",
            "https://example.com/",
            "https://example.com?a=1",
            "http://localhost:8080/a//b/?a=1&a=2&b#c?d=/e",
            "http://[::1]:80/",
            "http://[::1]",
            "/users?page=2",
            "/",
            "/#",
            "/a%20b/%C3%A9?q=a+b",
            "app://callback/x:y@z",
        ] {
            assert_eq!(shown(same), same);
        }
        for (text, want) in [
            ("HTTPS://Example.COM/A", "https://example.com/A"),
            ("https://example.com:/a", "https://example.com/a"),
            ("/a b/é/100%/%2f\\", "/a%20b/%C3%A9/100%25/%2f%5C"),
            ("/a?q=\"x y\"\n#a#b", "/a?q=%22x%20y%22%0A#a%23b"),
        ] {
            assert_eq!(shown(text), want);
            assert_eq!(shown(want), want);
        }
    }

    #[test]
    fn refused() {
        for text in [
            "",
            "example.com/a",
            "?a=1",
            " https://example.com",
            "//example.com",
            "https://",
            "https:///a",
            "https://a b/",
            "https://a\\b/",
            "https://a%2Fb/",
            "https://bücher.example/",
            "https://a:b/",
            "https://a:65536/",
            "https://a:+80/",
            "https://a:1:2/",
            "https://[::1/",
            "https://[::1]a/",
            "https://::1/",
            "https://[a]/",
            "https://a@b/",
            "https://a\\@b/",
            "javascript:alert(1)",
            "1a://b",
        ] {
            assert!(parse(text).is_err(), "{text:?} was read");
        }
    }
}

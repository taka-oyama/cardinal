//! The cookies of an `http.Session`, as RFC 6265 and browsers handle them. `SameSite` says nothing here, as
//! no request comes from a website.

use crate::time;
use hyper::Uri;
use hyper::header::{COOKIE, HeaderMap, HeaderValue, SET_COOKIE};
use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

/// The same limits as in browsers. A server could otherwise fill the memory.
const MAX_LEN: usize = 4096;
const MAX_FOR_DOMAIN: usize = 180;
const MAX: usize = 3000;

/// Domains under which anybody can have one, such as `co.uk`.
static SUFFIXES: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    let rules = include_str!("public_suffixes.txt").lines();
    rules.filter(|l| !l.starts_with("//")).collect()
});

/// The longest public suffix of `domain`, ignoring any trailing `.`.
fn public_suffix(domain: &str) -> &str {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    let mut rest = domain;
    while let Some((_, parent)) = rest.split_once('.') {
        if SUFFIXES.contains(&*format!("!{rest}")) {
            return parent;
        }
        if SUFFIXES.contains(rest) || SUFFIXES.contains(&*format!("*.{parent}")) {
            return rest;
        }
        rest = parent;
    }
    rest
}

fn is_public_suffix(domain: &str) -> bool {
    let trimmed = domain.strip_suffix('.').unwrap_or(domain);
    trimmed.is_empty() || public_suffix(trimmed) == trimmed
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// Whether the servers below the domain get it too.
    below: bool,
    /// Whether it needs a connection that nobody else can read.
    secure: bool,
    /// Without one, it lasts as long as the session.
    expires: Option<SystemTime>,
}

/// In the order in which they were first set.
#[derive(Default)]
pub struct Jar(Vec<Cookie>);

fn host(url: &Uri) -> String {
    url.host().unwrap_or_default().to_ascii_lowercase()
}

fn is_ip(host: &str) -> bool {
    host.starts_with('[') || host.parse::<IpAddr>().is_ok()
}

/// Whether nobody else can read what is sent there. This computer counts too, for servers under development.
fn is_secure(url: &Uri) -> bool {
    let host = host(url);
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    url.scheme_str() == Some("https")
        || host == "localhost"
        || host.ends_with(".localhost")
        || ip.is_ok_and(|ip| ip.is_loopback())
}

/// Whether the host is the domain or below it.
fn in_domain(host: &str, domain: &str) -> bool {
    host == domain || !is_ip(host) && host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

fn in_path(path: &str, of_cookie: &str) -> bool {
    path.strip_prefix(of_cookie)
        .is_some_and(|rest| rest.is_empty() || of_cookie.ends_with('/') || rest.starts_with('/'))
}

/// The folder of a path, for a cookie that names none.
fn folder(path: &str) -> &str {
    match path.rfind('/') {
        None | Some(0) => "/",
        Some(end) => &path[..end],
    }
}

impl Cookie {
    fn has_expired(&self, now: SystemTime) -> bool {
        self.expires.is_some_and(|end| end <= now)
    }

    fn goes_to(&self, url: &Uri, host: &str) -> bool {
        let fits = if self.below {
            in_domain(host, &self.domain)
        } else {
            host == self.domain
        };
        fits && in_path(url.path(), &self.path) && (!self.secure || is_secure(url))
    }

    /// Reads a `Set-Cookie` in the answer from `url`. Gives nothing if it is no cookie, or not one that this
    /// server can set.
    fn read(text: &str, url: &Uri, now: SystemTime) -> Option<Cookie> {
        let mut parts = text.split(';');
        let (name, value) = parts.next()?.split_once('=')?;
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || name.len() + value.len() > MAX_LEN {
            return None;
        }
        let host = host(url);
        let mut c = Cookie {
            name: name.into(),
            value: value.into(),
            domain: host.clone(),
            path: folder(url.path()).into(),
            below: false,
            secure: false,
            expires: None,
        };
        let (mut domain, mut had_domain, mut max_age) = (String::new(), false, None);
        for part in parts {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            let value = value.trim();
            match &*name.trim().to_ascii_lowercase() {
                "domain" => {
                    had_domain = true;
                    let d = value.strip_prefix('.').unwrap_or(value).to_ascii_lowercase();
                    if !d.is_empty() {
                        domain = d;
                    }
                }
                "path" if value.starts_with('/') => c.path = value.into(),
                "path" => c.path = folder(url.path()).into(),
                "secure" => c.secure = true,
                "expires" => c.expires = read_date(value).or(c.expires),
                "max-age" => max_age = read_seconds(value).or(max_age),
                _ => {}
            }
        }
        if let Some(seconds) = max_age {
            // It counts more than `Expires`, whose clock may be another one.
            c.expires = match seconds {
                0 => Some(SystemTime::UNIX_EPOCH),
                n => now.checked_add(Duration::from_secs(n)),
            };
        }
        if !domain.is_empty() {
            if !in_domain(&host, &domain) {
                return None;
            }
            let suffix = public_suffix(&host);
            let domain_trimmed = domain.strip_suffix('.').unwrap_or(&domain);
            let forbidden = is_public_suffix(&domain) || in_domain(suffix, domain_trimmed);
            if !is_ip(&host) && !forbidden {
                c.below = true;
                c.domain = domain;
            } else if host != domain {
                return None;
            }
        }
        // Names that promise how the cookie was set.
        let name = c.name.to_ascii_lowercase();
        let keeps_promise = match &*name {
            n if n.starts_with("__secure-") => c.secure,
            n if n.starts_with("__host-") => c.secure && !had_domain && c.path == "/",
            _ => true,
        };
        (keeps_promise && (!c.secure || is_secure(url))).then_some(c)
    }
}

/// The value of `Max-Age`. One in the past is 0.
fn read_seconds(text: &str) -> Option<u64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // The clock ends long before the largest number.
    let n = digits.parse().unwrap_or(u32::MAX as u64).min(u32::MAX as u64);
    Some(if digits == text { n } else { 0 })
}

/// Reads a date as in `Sun, 06 Nov 1994 08:49:37 GMT`, also in the other ways that servers write it.
pub fn read_date(text: &str) -> Option<SystemTime> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (mut clock, mut day, mut month, mut year) = (None, None, None, None);
    for part in text.split(|c: char| !c.is_ascii_alphanumeric() && c != ':') {
        let digits = part.bytes().take_while(u8::is_ascii_digit).count();
        let number = part[..digits].parse::<i64>().ok();
        if clock.is_none() && part.contains(':') {
            let mut parts = part.split(':').map(|n| n.parse::<i64>().ok());
            if let (Some(Some(h)), Some(Some(m)), Some(Some(s)), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            {
                clock = Some((h, m, s));
            }
        } else if day.is_none() && matches!(digits, 1 | 2) {
            day = number;
        } else if month.is_none()
            && let Some(start) = part.get(..3)
            && let Some(i) = MONTHS.iter().position(|m| start.eq_ignore_ascii_case(m))
        {
            month = Some(i as i64 + 1);
        } else if year.is_none() && matches!(digits, 2 | 4) {
            year = number.map(|y| match y {
                70..=99 => y + 1900,
                0..70 => y + 2000,
                _ => y,
            });
        }
    }
    let (h, m, s) = clock?;
    let year = year.filter(|y| *y >= 1601)?;
    let days = time::day(year, month?, day?).ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..=60).contains(&s) {
        return None;
    }
    let seconds = days * 86400 + h * 3600 + m * 60 + s;
    // One before 1970 is in the past in any case.
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds.max(0) as u64))
}

impl Jar {
    /// Takes the cookies in an answer from `url`.
    pub fn take(&mut self, url: &Uri, answer: &HeaderMap, now: SystemTime) {
        for text in answer.get_all(SET_COOKIE) {
            let text = str::from_utf8(text.as_bytes()).ok();
            if let Some(c) = text.and_then(|t| Cookie::read(t, url, now)) {
                self.set(c, url, now);
            }
        }
    }

    fn set(&mut self, new: Cookie, url: &Uri, now: SystemTime) {
        self.0.retain(|c| !c.has_expired(now));
        // Whoever can change what is sent in the open must not replace one that was set in secret.
        let hides = |c: &Cookie| {
            let near = in_domain(&c.domain, &new.domain) || in_domain(&new.domain, &c.domain);
            let paths = in_path(&new.path, &c.path) || in_path(&c.path, &new.path);
            c.secure && c.name == new.name && near && paths
        };
        if !is_secure(url) && self.0.iter().any(hides) {
            return;
        }
        let same = |c: &Cookie| (&c.name, &c.domain, &c.path) == (&new.name, &new.domain, &new.path);
        let old = self.0.iter().position(same);
        match (old, new.has_expired(now)) {
            (Some(i), true) => drop(self.0.remove(i)),
            (Some(i), false) => self.0[i] = new,
            (None, true) => {}
            (None, false) => {
                if self.0.iter().filter(|c| c.domain == new.domain).count() >= MAX_FOR_DOMAIN {
                    let oldest = self.0.iter().position(|c| c.domain == new.domain);
                    self.0.remove(oldest.expect("there are many"));
                } else if self.0.len() >= MAX {
                    self.0.remove(0);
                }
                self.0.push(new);
            }
        }
    }

    /// Adds the cookies for `url` to the headers of a request. One with the same name in there goes first.
    pub fn add(&self, url: &Uri, headers: &mut HeaderMap, now: SystemTime) {
        let host = host(url);
        let mut fit: Vec<&Cookie> = self
            .0
            .iter()
            .filter(|c| c.goes_to(url, &host) && !c.has_expired(now))
            .collect();
        // Those for the longest path come first, and else the oldest.
        fit.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        let own: Vec<&[u8]> = headers.get_all(COOKIE).iter().map(HeaderValue::as_bytes).collect();
        let mut all = own.join(&b"; "[..]);
        let names: HashSet<Vec<u8>> = all
            .split(|b| *b == b';')
            .filter_map(|c| c.split(|b| *b == b'=').next())
            .map(|name| name.trim_ascii().to_vec())
            .collect();
        fit.retain(|c| !names.contains(c.name.as_bytes()));
        if fit.is_empty() {
            return;
        }
        for c in fit {
            if !all.is_empty() {
                all.extend(b"; ");
            }
            all.extend(format!("{}={}", c.name, c.value).bytes());
        }
        // They came in a header, so they fit in one.
        if let Ok(all) = HeaderValue::from_bytes(&all) {
            headers.insert(COOKIE, all);
        }
    }

    pub fn all(&mut self, now: SystemTime) -> &[Cookie] {
        self.0.retain(|c| !c.has_expired(now));
        &self.0
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Uri {
        text.parse().unwrap()
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    const NOW: u64 = 1_800_000_000;

    fn set(jar: &mut Jar, from: &str, cookie: &str) {
        let mut answer = HeaderMap::new();
        answer.append(SET_COOKIE, HeaderValue::from_str(cookie).unwrap());
        jar.take(&url(from), &answer, at(NOW));
    }

    fn sent_at(jar: &Jar, to: &str, now: u64) -> String {
        let mut headers = HeaderMap::new();
        jar.add(&url(to), &mut headers, at(now));
        headers.get(COOKIE).map_or("", |v| v.to_str().unwrap()).into()
    }

    /// What `to` gets after `from` has set these.
    fn passed(from: &str, cookies: &[&str], to: &str) -> String {
        let mut jar = Jar::default();
        cookies.iter().for_each(|c| set(&mut jar, from, c));
        sent_at(&jar, to, NOW)
    }

    #[test]
    fn public_suffixes() {
        for d in ["com", "co.uk", "github.io", "x.ck", "corp", "xn--p1ai", "a.kobe.jp"] {
            assert!(is_public_suffix(d), "{d}");
        }
        for d in [
            "a.com",
            "a.co.uk",
            "www.ck",
            "a.x.ck",
            "a.corp",
            "city.kobe.jp",
            "a.github.io",
        ] {
            assert!(!is_public_suffix(d), "{d}");
        }
    }

    #[test]
    fn who_gets_a_cookie() {
        let same = "https://api.a.com/";
        let gets = |cookie: &str, to| !passed(same, &[cookie], to).is_empty();
        assert!(gets("x=1", "https://API.a.com:81/b?c") && gets("x=1", "http://api.a.com/"));
        assert!(
            !gets("x=1", "https://a.com/") && !gets("x=1", "https://b.api.a.com/") && !gets("x=1", "https://b.com/")
        );
        for domain in ["a.com", ".A.com"] {
            let cookie = format!("x=1; Domain={domain}");
            assert!(gets(&cookie, same) && gets(&cookie, "https://a.com/") && gets(&cookie, "https://b.a.com/"));
            assert!(!gets(&cookie, "https://ba.com/") && !gets(&cookie, "https://com/"));
        }
        // It cannot set one for these.
        for domain in ["com", "b.com", "b.a.com", "x.api.a.com", "pi.a.com"] {
            let cookie = format!("x=1; Domain={domain}");
            assert!(!gets(&cookie, same) && !gets(&cookie, "https://b.com/"), "{domain}");
        }
        assert_eq!(
            passed("https://a.co.uk/", &["x=1; Domain=co.uk"], "https://b.co.uk/"),
            ""
        );
        // Whoever is the suffix itself has it alone.
        let own = ["x=1; Domain=github.io"];
        assert_eq!(passed("https://github.io/", &own, "https://github.io/"), "x=1");
        assert_eq!(passed("https://github.io/", &own, "https://a.github.io/"), "");
        assert_eq!(
            passed("http://10.0.0.1/", &["x=1; Domain=10.0.0.1"], "http://10.0.0.1/"),
            "x=1"
        );
        assert_eq!(
            passed("http://10.0.0.1/", &["x=1; Domain=0.0.1"], "http://10.0.0.1/"),
            ""
        );

        // `Secure`, and the names that promise it.
        assert!(gets("x=1; secure", same) && !gets("x=1; secure", "http://api.a.com/"));
        assert_eq!(passed("http://a.com/", &["x=1; Secure"], "https://a.com/"), "");
        for local in [
            "http://localhost:1/",
            "http://a.localhost/",
            "http://127.0.0.1/",
            "http://[::1]/",
        ] {
            assert_eq!(passed(local, &["x=1; Secure"], local), "x=1");
        }
        assert!(!gets("__Secure-x=1", same) && gets("__Secure-x=1; Secure", same));
        assert!(
            gets("__Host-x=1; Secure; Path=/", same) && !gets("__Host-x=1; Secure; Path=/a", "https://api.a.com/a")
        );
        assert!(!gets("__Host-x=1; Secure; Path=/; Domain=a.com", same));
    }

    #[test]
    fn paths_and_order() {
        let from = "http://a.com/x/y";
        let gets = |cookie, to: &str| !passed(from, &[cookie], &format!("http://a.com{to}")).is_empty();
        assert!(gets("a=1", "/x") && gets("a=1", "/x/z/") && !gets("a=1", "/xy") && !gets("a=1", "/"));
        assert!(gets("a=1; Path=/", "/") && gets("a=1; path=/z/", "/z/1") && !gets("a=1; path=/z/", "/z"));
        assert!(gets("a=1; path=z", "/x") && !gets("a=1; path=z", "/z"));
        let all = ["a=1; path=/", "b=2", "c=3; path=/", "a=4; path=/", "d=\"5 =\""];
        assert_eq!(passed(from, &all, from), "b=2; d=\"5 =\"; a=4; c=3");
        for not_one in ["", "a", "=1", "; a=1"] {
            assert_eq!(passed(from, &[not_one], from), "");
        }
        assert_eq!(passed(from, &["a="], from), "a=");
        assert_eq!(passed(from, &[&format!("a={}", "x".repeat(MAX_LEN))], from), "");
    }

    #[test]
    fn how_long_they_last() {
        let from = "http://a.com/";
        let end = |cookie: &str| {
            let mut jar = Jar::default();
            set(&mut jar, from, &format!("a=1; {cookie}"));
            [NOW, NOW + 60, NOW + 10_000_000_000].map(|t| !sent_at(&jar, from, t).is_empty())
        };
        assert_eq!(end(""), [true; 3]);
        assert_eq!(end("max-age=60"), [true, false, false]);
        assert_eq!(end("max-age=61"), [true, true, false]);
        assert_eq!(end("max-age=99999999999999999999999"), [true, true, false]);
        assert_eq!(end("max-age=x"), [true; 3]);
        assert_eq!(end("max-age=0"), [false; 3]);
        assert_eq!(end("max-age=-5; expires=Fri, 01 Jan 2100 00:00:00 GMT"), [false; 3]);
        assert_eq!(end("expires=Fri, 01 Jan 2100 00:00:00 GMT"), [true, true, false]);
        assert_eq!(end("expires=Thu, 01 Jan 1970 00:00:00 GMT"), [false; 3]);
        // One in the past removes it, and only the same one.
        let gone = "a=; expires=Thu, 01-Jan-1970 00:00:01 GMT";
        assert_eq!(passed(from, &["a=1", "b=2", gone], from), "b=2");
        assert_eq!(passed("http://a.com/x/y", &["a=1; path=/", gone], from), "a=1");
    }

    #[test]
    fn dates() {
        for text in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
            "6 november 1994 8:49:37",
        ] {
            assert_eq!(read_date(text), Some(at(784_111_777)), "{text}");
        }
        for text in [
            "",
            "0",
            "-1",
            "06 Nov 1994",
            "31 Feb 1994 00:00:00",
            "06 Nov 1994 24:00:00",
            "é Nov 1994 1:1:1",
        ] {
            assert_eq!(read_date(text), None, "{text}");
        }
    }

    #[test]
    fn beside_those_of_the_request() {
        let mut jar = Jar::default();
        ["a=1", "b=2"].iter().for_each(|c| set(&mut jar, "http://a.com/", c));
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static("c=3;b=4"));
        jar.add(&url("http://a.com/"), &mut headers, at(NOW));
        assert_eq!(headers[COOKIE], "c=3;b=4; a=1");
        assert_eq!(headers.len(), 1);
    }

    #[test]
    fn one_set_in_secret_stays() {
        let mut jar = Jar::default();
        set(&mut jar, "https://a.com/", "a=1; Secure; Path=/");
        for from in ["http://a.com/", "http://b.a.com/"] {
            set(&mut jar, from, "a=2; Path=/x");
            set(&mut jar, from, "a=2; Path=/; Domain=a.com");
        }
        assert_eq!(jar.all(at(NOW)).len(), 1);
        set(&mut jar, "https://a.com/", "a=3; Path=/");
        assert_eq!(sent_at(&jar, "http://a.com/", NOW), "a=3");
    }

    #[test]
    fn there_can_only_be_so_many() {
        let mut jar = Jar::default();
        for i in 0..200 {
            set(&mut jar, "http://a.com/", &format!("a{i}=1"));
        }
        assert_eq!(jar.all(at(NOW)).len(), MAX_FOR_DOMAIN);
        assert_eq!(jar.all(at(NOW))[0].name, "a20");
        for i in 0..(MAX + 10) {
            set(&mut jar, &format!("http://a{i}.com/"), "a=1");
        }
        assert_eq!(jar.all(at(NOW)).len(), MAX);
    }

    #[test]
    fn public_suffix_superdomains_and_edge_cases() {
        // Superdomains of multi-label / wildcard PSL entries cannot receive cookies.
        assert_eq!(
            passed(
                "https://evil.s3.amazonaws.com/",
                &["sid=evil; Domain=amazonaws.com"],
                "https://victim.s3.amazonaws.com/"
            ),
            ""
        );
        assert_eq!(
            passed(
                "https://a.kobe.jp/",
                &["sid=evil; Domain=kobe.jp"],
                "https://b.kobe.jp/"
            ),
            ""
        );
        assert_eq!(
            passed("https://a.com./", &["sid=evil; Domain=com."], "https://b.com./"),
            ""
        );
        // `__Host-` must reject empty or dot-only Domain attributes.
        assert_eq!(
            passed(
                "https://a.com/",
                &["__Host-x=1; Secure; Path=/; Domain=."],
                "https://a.com/"
            ),
            ""
        );
        assert_eq!(
            passed(
                "https://a.com/",
                &["__Host-x=1; Secure; Path=/; Domain="],
                "https://a.com/"
            ),
            ""
        );
        // Cookie identity ignores `below`, so Domain vs host-only replaces cleanly.
        assert_eq!(
            passed(
                "https://a.com/",
                &["sid=1; Path=/", "sid=2; Domain=a.com; Path=/"],
                "https://a.com/"
            ),
            "sid=2"
        );
        // Insecure parent path cannot spoof a Secure cookie on a subpath.
        let mut jar = Jar::default();
        set(&mut jar, "https://a.com/app", "sid=real; Secure; Path=/app");
        set(&mut jar, "http://a.com/", "sid=evil; Path=/");
        assert_eq!(sent_at(&jar, "https://a.com/app", NOW), "sid=real");
    }
}

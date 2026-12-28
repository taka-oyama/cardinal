//! The answers that an `http.Session` keeps, as RFC 9111 has it for a cache that nobody shares.
//!
//! It only keeps what the server says it may: an answer that says for how long, or that has an `ETag` or
//! `Last-Modified` to ask with whether it still counts.

use crate::client::{Answered, is_harmless};
use crate::cookies::read_date;
use hyper::header::{
    CACHE_CONTROL, HeaderMap, HeaderName, HeaderValue, IF_MATCH, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE,
    IF_UNMODIFIED_SINCE, RANGE,
};
use hyper::{Method, Uri};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Answers with another status are not kept.
const STATUSES: [u16; 5] = [200, 203, 204, 404, 410];
/// About what an answer takes besides its text.
const OVERHEAD: usize = 256;

/// Only requests with the same one can share answers: the address, and all headers that may hold what lets the
/// program in.
type Key = (String, Vec<u8>);

struct Stored {
    key: Key,
    /// The headers of the request that the answer depends on.
    varies: Vec<(HeaderName, Vec<HeaderValue>)>,
    answer: Answered,
    /// When it came, how old it was then, and until which age it counts without asking again.
    since: SystemTime,
    age: Duration,
    lasts: Duration,
}

#[derive(Default)]
pub struct Cache {
    /// How many bytes it can take, and how many it does.
    max: usize,
    size: usize,
    /// By when they were used last, as numbers that only go up.
    all: BTreeMap<u64, Arc<Stored>>,
    places: BTreeMap<Key, Vec<u64>>,
    next: u64,
    /// How often requests may have changed what is on a server.
    changes: u64,
}

/// A request that the cache may answer, or whose answer it may keep.
pub struct Asked {
    key: Key,
    headers: HeaderMap,
    /// How old an answer can be. Without one, the server has to be asked in any case.
    max_age: Option<Duration>,
    stored: Option<Arc<Stored>>,
    changes: u64,
}

/// Goes through the parts of all headers with this name.
fn parts<'h>(headers: impl Iterator<Item = &'h str>) -> impl Iterator<Item = (String, &'h str)> {
    headers.flat_map(|h| h.split(',')).map(|part| {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        (name.trim().to_ascii_lowercase(), value.trim().trim_matches('"'))
    })
}

/// A number of seconds. One that cannot be read is 0, as the answer should be asked for again then.
fn seconds(text: &str) -> Duration {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    Duration::from_secs(if digits {
        text.parse().unwrap_or(u32::MAX as u64)
    } else {
        0
    })
}

fn values<'a>(answer: &'a Answered, name: &str) -> impl Iterator<Item = &'a str> {
    let all = answer.headers.iter().filter(move |(n, _)| n == name);
    all.map(|(_, v)| v.as_str())
}

/// Whether the header says nothing about who asks, though it may be another one each time.
fn is_note(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "cache-control" | "pragma" | "referer" | "traceparent" | "tracestate" | "x-correlation-id" | "x-request-id"
    )
}

impl Stored {
    /// Gives nothing if the clock was set back, so that nobody knows.
    fn age(&self, now: SystemTime) -> Option<Duration> {
        Some(self.age + now.duration_since(self.since).ok()?)
    }

    fn size(&self) -> usize {
        let headers = self.answer.headers.iter().map(|(n, v)| n.len() + v.len() + 48);
        OVERHEAD + self.key.0.len() + self.key.1.len() + self.answer.body.len() + headers.sum::<usize>()
    }

    fn value(&self, name: &str) -> Option<HeaderValue> {
        HeaderValue::from_str(values(&self.answer, name).next()?).ok()
    }
}

impl Asked {
    /// The answer, if there is one that still counts.
    pub fn answer(&self, now: SystemTime) -> Option<Answered> {
        let stored = self.stored.as_ref()?;
        let age = stored.age(now)?;
        if age >= stored.lasts || age > self.max_age? {
            return None;
        }
        let mut answer = stored.answer.clone();
        answer.headers.retain(|(name, _)| name != "age");
        answer.headers.push(("age".into(), age.as_secs().to_string()));
        Some(answer)
    }

    /// Has the server say only whether the old answer still counts, if there is one.
    pub fn add_conditions(&self, headers: &mut HeaderMap) {
        let Some(stored) = &self.stored else { return };
        for (from, to) in [("etag", IF_NONE_MATCH), ("last-modified", IF_MODIFIED_SINCE)] {
            if let Some(v) = stored.value(from) {
                headers.insert(to, v);
            }
        }
    }
}

impl Cache {
    pub fn new(max: usize) -> Cache {
        Cache {
            max,
            ..Cache::default()
        }
    }

    /// Gives nothing for a request that has nothing to do with the cache.
    pub fn ask(&mut self, method: &Method, url: &Uri, headers: &HeaderMap, has_body: bool) -> Option<Asked> {
        // Whoever sends these keeps the answers.
        let own = [
            RANGE,
            IF_MATCH,
            IF_NONE_MATCH,
            IF_MODIFIED_SINCE,
            IF_UNMODIFIED_SINCE,
            IF_RANGE,
        ];
        if method != Method::GET || has_body || own.iter().any(|name| headers.contains_key(name)) {
            return None;
        }
        let mut max_age = Some(Duration::MAX);
        let says = headers.get_all(CACHE_CONTROL).iter().filter_map(|v| v.to_str().ok());
        for (name, value) in parts(says) {
            match &*name {
                "no-store" => return None,
                "no-cache" => max_age = None,
                "max-age" => max_age = max_age.map(|old| old.min(seconds(value))).filter(|age| !age.is_zero()),
                _ => {}
            }
        }
        let mut secrets: Vec<_> = headers
            .iter()
            .filter(|(name, _)| !is_harmless(name) && !is_note(name))
            .map(|(name, value)| [name.as_str().as_bytes(), b":", value.as_bytes(), b"\n"].concat())
            .collect();
        secrets.sort();
        let key = (cache_url(url), secrets.concat());
        let stored = self.find(&key, headers);
        Some(Asked {
            key,
            headers: headers.clone(),
            max_age,
            stored,
            changes: self.changes,
        })
    }

    fn find(&mut self, key: &Key, headers: &HeaderMap) -> Option<Arc<Stored>> {
        let fits = |s: &Stored| (s.varies.iter()).all(|(name, values)| headers.get_all(name).iter().eq(values));
        let place = self.places.get_mut(key)?.iter_mut().find(|p| fits(&self.all[p]))?;
        let stored = self.all.remove(place).expect("it was just there");
        *place = self.next;
        self.all.insert(self.next, Arc::clone(&stored));
        self.next += 1;
        Some(stored)
    }

    fn remove(&mut self, place: u64) {
        let Some(old) = self.all.remove(&place) else { return };
        self.size -= old.size();
        if let Some(places) = self.places.get_mut(&old.key) {
            places.retain(|p| *p != place);
            if places.is_empty() {
                self.places.remove(&old.key);
            }
        }
    }

    /// Forgets the answers from an address, as a request may have changed what is there.
    pub fn forget(&mut self, url: &Uri) {
        self.changes += 1;
        let start = (cache_url(url), vec![]);
        let of_url = self
            .places
            .range(start.clone()..)
            .take_while(|(key, _)| key.0 == start.0);
        let places: Vec<u64> = of_url.flat_map(|(_, places)| places).copied().collect();
        places.into_iter().for_each(|p| self.remove(p));
    }

    /// Drops a stored answer that is no longer valid (for instance, because the URL now redirects).
    pub fn discard(&mut self, asked: Asked) {
        if let Some(stored) = asked.stored {
            let same = |p: &&u64| Arc::ptr_eq(&self.all[p], &stored);
            if let Some(place) = self.places.get(&asked.key).and_then(|places| places.iter().find(same)) {
                self.remove(*place);
            }
        }
    }

    /// Keeps an answer, if that is allowed and there is room for it. Gives what the program gets, which is the
    /// old answer if the server says that it still counts. `sent` is when the request was.
    pub fn keep(&mut self, asked: Asked, mut answer: Answered, sent: SystemTime, now: SystemTime) -> Answered {
        let Asked {
            key, headers, stored, ..
        } = asked;
        if answer.status == 304
            && let Some(old) = &stored
        {
            // What is new in the headers counts, but for those about a body, which it does not have.
            let new = answer.headers;
            answer = old.answer.clone();
            let about_body = |name: &str| matches!(name, "content-length" | "content-encoding" | "transfer-encoding");
            (answer.headers).retain(|(name, _)| {
                name != "age" && name != "date" && (about_body(name) || new.iter().all(|(n, _)| n != name))
            });
            answer
                .headers
                .extend(new.into_iter().filter(|(name, _)| !about_body(name)));
        }
        if let Some(stored) = stored {
            let same = |p: &&u64| Arc::ptr_eq(&self.all[p], &stored);
            if let Some(place) = self.places.get(&key).and_then(|places| places.iter().find(same)) {
                self.remove(*place);
            }
        }
        // It may be from before the change.
        if self.changes == asked.changes {
            self.add(key, &headers, &answer, sent, now);
        }
        answer
    }

    fn add(&mut self, key: Key, headers: &HeaderMap, answer: &Answered, sent: SystemTime, now: SystemTime) {
        if !STATUSES.contains(&answer.status) {
            return;
        }
        let (Some(lasts), Some(varies)) = (lasts(answer, now), varies(answer, headers)) else {
            return;
        };
        // Others may have kept it for a while. It takes the later one of two guesses.
        let by_date = values(answer, "date").next().and_then(read_date);
        let by_date = by_date
            .and_then(|date| now.duration_since(date).ok())
            .unwrap_or_default();
        let by_others = values(answer, "age").next().map(seconds).unwrap_or_default();
        let under_way = now.duration_since(sent).unwrap_or_default();
        let new = Stored {
            key,
            varies,
            answer: answer.clone(),
            since: now,
            age: by_date.max(by_others + under_way),
            lasts,
        };
        let size = new.size();
        if size > self.max {
            return;
        }
        // Another request may have brought the same one meanwhile.
        if let Some(places) = self.places.get(&new.key)
            && let Some(place) = places.iter().find(|p| self.all[p].varies == new.varies)
        {
            self.remove(*place);
        }
        self.size += size;
        self.places.entry(new.key.clone()).or_default().push(self.next);
        self.all.insert(self.next, Arc::new(new));
        self.next += 1;
        while self.size > self.max {
            let (oldest, _) = self.all.first_key_value().expect("they take all this room");
            self.remove(*oldest);
        }
    }
}

/// Normalizes scheme, host case, and default port so equivalent URLs share a cache key.
fn cache_url(url: &Uri) -> String {
    let scheme = url.scheme_str().unwrap_or("http").to_ascii_lowercase();
    let host = url.host().unwrap_or_default().to_ascii_lowercase();
    let default_port = if scheme == "https" { 443 } else { 80 };
    let port = url.port_u16().filter(|p| *p != default_port);
    let path = url.path_and_query().map_or("/", |p| p.as_str());
    match port {
        Some(port) => format!("{scheme}://{host}:{port}{path}"),
        None => format!("{scheme}://{host}{path}"),
    }
}

/// The headers of the request that the answer depends on. Gives nothing if it depends on more than them.
fn varies(answer: &Answered, headers: &HeaderMap) -> Option<Vec<(HeaderName, Vec<HeaderValue>)>> {
    let names = parts(values(answer, "vary")).filter(|(name, _)| !name.is_empty());
    let mut all: Vec<(HeaderName, Vec<HeaderValue>)> = names
        .map(|(name, _)| {
            let name = HeaderName::try_from(name).ok().filter(|n| n != "*")?;
            let values = headers.get_all(&name).iter().cloned().collect();
            Some((name, values))
        })
        .collect::<Option<_>>()?;
    all.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    all.dedup_by(|a, b| a.0 == b.0);
    Some(all)
}

/// Until which age an answer counts without asking again. Gives nothing if it cannot be kept.
fn lasts(answer: &Answered, now: SystemTime) -> Option<Duration> {
    let mut max_age = None;
    let mut ask = false;
    for (name, value) in parts(values(answer, "cache-control")) {
        match &*name {
            "no-store" => return None,
            "no-cache" => ask = true,
            // If there are several, the server does not know what it wants.
            "max-age" => max_age = Some(max_age.unwrap_or(Duration::MAX).min(seconds(value))),
            _ => {}
        }
    }
    let by_date = || {
        let end = values(answer, "expires").next()?;
        let start = values(answer, "date").next().and_then(read_date).unwrap_or(now);
        Some(
            read_date(end)
                .and_then(|end| end.duration_since(start).ok())
                .unwrap_or_default(),
        )
    };
    let lasts = max_age.or_else(by_date).unwrap_or_default();
    let lasts = if ask { Duration::ZERO } else { lasts };
    let can_ask = ["etag", "last-modified"]
        .iter()
        .any(|n| values(answer, n).next().is_some());
    (can_ask || !lasts.is_zero()).then_some(lasts)
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "http://a/x";

    fn at(seconds: u64) -> SystemTime {
        read_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap() + Duration::from_secs(seconds)
    }

    /// Reads headers as in `a: 1|b: 2`.
    fn lines(text: &str) -> impl Iterator<Item = (&str, &str)> {
        text.split('|').filter_map(|h| h.split_once(": "))
    }

    fn map(text: &str) -> HeaderMap {
        let all = lines(text).map(|(n, v)| (HeaderName::try_from(n).unwrap(), HeaderValue::from_str(v).unwrap()));
        all.collect()
    }

    fn answer(status: u16, headers: &str, body: &str) -> Answered {
        Answered {
            status,
            headers: lines(headers).map(|(n, v)| (n.into(), v.into())).collect(),
            body: body.into(),
        }
    }

    impl Cache {
        fn asks(&mut self, url: &str, headers: &str) -> Asked {
            let url = url.parse().unwrap();
            self.ask(&Method::GET, &url, &map(headers), false).unwrap()
        }

        /// Keeps an answer that came at the time 0.
        fn gets(&mut self, url: &str, request: &str, status: u16, headers: &str, body: &str) {
            let asked = self.asks(url, request);
            let given = self.keep(asked, answer(status, headers, body), at(0), at(0));
            assert_eq!(given.body, body);
        }

        /// The body of the answer that is there at a time.
        fn has(&mut self, url: &str, headers: &str, seconds: u64) -> Option<String> {
            Some(self.asks(url, headers).answer(at(seconds))?.body)
        }

        fn is_right(&self) {
            assert_eq!(self.size, self.all.values().map(|s| s.size()).sum::<usize>());
            let places: Vec<u64> = self.places.values().flatten().copied().collect();
            assert!(places.len() == self.all.len() && places.iter().all(|p| self.all.contains_key(p)));
            assert!(self.size <= self.max);
        }
    }

    /// How many seconds an answer with these headers lasts, from 0 to 100. Gives nothing if it is not kept.
    fn lasts(headers: &str) -> Option<u64> {
        let mut c = Cache::new(10_000);
        c.gets(URL, "", 200, headers, "x");
        c.is_right();
        c.asks(URL, "").stored.as_ref()?;
        Some((0..100).find(|t| c.has(URL, "", *t).is_none()).unwrap_or(100))
    }

    #[test]
    fn how_long_answers_last() {
        assert_eq!(lasts(""), None);
        assert_eq!(lasts("cache-control: max-age=5"), Some(5));
        assert_eq!(lasts("cache-control: public, MAX-AGE=\"5\""), Some(5));
        assert_eq!(lasts("cache-control: private, s-maxage=1, max-age=5"), Some(5));
        assert_eq!(lasts("cache-control: max-age=5|cache-control: max-age=3"), Some(3));
        assert_eq!(lasts("cache-control: max-age=99999999999999999999999"), Some(100));
        assert_eq!(lasts("cache-control: max-age=x"), None);
        assert_eq!(lasts("cache-control: max-age=5, no-store|etag: a"), None);
        // It has to be asked for again each time.
        assert_eq!(lasts("etag: a"), Some(0));
        assert_eq!(lasts("last-modified: x"), Some(0));
        assert_eq!(lasts("cache-control: max-age=5, no-cache|etag: a"), Some(0));
        assert_eq!(lasts("cache-control: max-age=5, no-cache"), None);

        let expires = "expires: Sun, 06 Nov 1994 08:49:47 GMT";
        assert_eq!(lasts(expires), Some(10));
        // By the clock of the server, which may be another one.
        assert_eq!(
            lasts(&format!("{expires}|date: Sun, 06 Nov 1994 08:49:40 GMT")),
            Some(7)
        );
        assert_eq!(lasts(&format!("{expires}|cache-control: max-age=5")), Some(5));
        assert_eq!(lasts("expires: 0"), None);

        // It was on its way for a while.
        assert_eq!(lasts("cache-control: max-age=5|age: 2"), Some(3));
        let old = "cache-control: max-age=5|date: Sun, 06 Nov 1994 08:49:33 GMT|age: 2";
        assert_eq!(lasts(old), Some(1));
        let mut c = Cache::new(1000);
        let asked = c.asks(URL, "");
        c.keep(asked, answer(200, "cache-control: max-age=5", "x"), at(0), at(3));
        assert!(c.has(URL, "", 4).is_some() && c.has(URL, "", 5).is_none());
        let old = c.asks(URL, "").answer(at(4)).unwrap();
        assert_eq!(values(&old, "age").collect::<Vec<_>>(), ["4"]);
        // The clock was set back.
        assert!(c.has(URL, "", 0).is_none());
    }

    #[test]
    fn what_a_request_can_say() {
        let mut c = Cache::new(10_000);
        c.gets(URL, "", 200, "cache-control: max-age=50", "x");
        assert!(c.has(URL, "cache-control: max-age=9", 9).is_some());
        assert!(c.has(URL, "cache-control: max-age=9", 10).is_none());
        for h in ["no-cache", "max-age=9, no-cache", "no-cache, max-age=9", "max-age=0"] {
            assert!(c.has(URL, &format!("cache-control: {h}"), 0).is_none(), "{h}");
        }
        let url = URL.parse().unwrap();
        let mut asks = |method: Method, headers, body| c.ask(&method, &url, &map(headers), body).is_some();
        assert!(asks(Method::GET, "accept: a", false) && !asks(Method::GET, "", true));
        for method in [Method::HEAD, Method::POST, Method::QUERY] {
            assert!(!asks(method, "", false));
        }
        for h in ["range: bytes=0-1", "if-none-match: a", "cache-control: no-store"] {
            assert!(!asks(Method::GET, h, false), "{h}");
        }
    }

    #[test]
    fn who_shares_an_answer() {
        const LASTS: &str = "cache-control: max-age=50";
        let mut c = Cache::new(100_000);
        let of_a = "authorization: a|user-agent: u|x-request-id: 1";
        c.gets(URL, of_a, 200, LASTS, "of a");
        c.gets(URL, "authorization: b", 200, LASTS, "of b");
        assert_eq!(c.has(URL, "x-request-id: 2|authorization: a", 1).unwrap(), "of a");
        assert_eq!(c.has(URL, "authorization: b", 1).unwrap(), "of b");
        for other in [
            "",
            "authorization: c",
            "authorization: a|cookie: x",
            "authorization: a|x-api-key: 1",
        ] {
            assert!(c.has(URL, other, 1).is_none(), "{other}");
        }
        assert!(c.has("http://a/x?y", "authorization: a", 1).is_none());

        // `Vary`
        let varies = format!("{LASTS}|vary: Accept, ,accept-language");
        c.gets(URL, "accept: 1", 200, &varies, "one");
        c.gets(URL, "accept: 2", 200, &varies, "two");
        assert_eq!(c.has(URL, "accept: 1", 1).unwrap(), "one");
        assert_eq!(c.has(URL, "accept: 2|user-agent: x", 1).unwrap(), "two");
        assert!(c.has(URL, "accept: 3", 1).is_none());
        assert!(c.has(URL, "accept: 1|accept-language: x", 1).is_none());
        c.gets(URL, "accept: 1", 200, &varies, "new");
        assert_eq!(c.has(URL, "accept: 1", 1).unwrap(), "new");
        c.gets("http://a/z", "", 200, &format!("{LASTS}|vary: *"), "x");
        assert!(c.has("http://a/z", "", 0).is_none());
        c.is_right();

        // A change on the server counts for all of them.
        let url = URL.parse().unwrap();
        c.gets("http://a/xy", "", 200, LASTS, "other");
        c.forget(&url);
        assert_eq!(c.all.len(), 1);
        assert!(c.has("http://a/xy", "", 1).is_some());
        c.is_right();
        // And for an answer that is under way.
        let asked = c.asks(URL, "");
        c.forget(&url);
        c.keep(asked, answer(200, LASTS, "old"), at(0), at(0));
        assert!(c.has(URL, "", 0).is_none());
    }

    #[test]
    fn asking_whether_it_still_counts() {
        let mut c = Cache::new(10_000);
        let first = "etag: \"a\"|last-modified: L|age: 1|content-length: 1|x: 1|cache-control: max-age=5";
        c.gets(URL, "", 200, first, "x");
        let asked = c.asks(URL, "");
        assert!(asked.answer(at(9)).is_none());
        let mut headers = HeaderMap::new();
        asked.add_conditions(&mut headers);
        assert_eq!(headers, map("if-none-match: \"a\"|if-modified-since: L"));
        let same = answer(304, "x: 2|content-length: 0|cache-control: max-age=7", "");
        let new = c.keep(asked, same, at(9), at(10));
        assert_eq!((new.status, &*new.body), (200, "x"));
        let mut got: Vec<_> = new.headers.iter().map(|(n, v)| format!("{n}: {v}")).collect();
        got.sort();
        let want = "cache-control: max-age=7|content-length: 1|etag: \"a\"|last-modified: L|x: 2";
        assert_eq!(got.join("|"), want);
        assert!(c.has(URL, "", 15).is_some() && c.has(URL, "", 16).is_none());
        c.is_right();

        // Another one takes its place, or none if it cannot be kept.
        c.gets(URL, "", 200, "etag: b|cache-control: max-age=1", "y");
        assert_eq!((c.all.len(), c.has(URL, "", 0).unwrap()), (1, "y".into()));
        c.gets(URL, "", 500, "etag: b|cache-control: max-age=1", "z");
        assert_eq!((c.all.len(), c.size), (0, 0));
    }

    #[test]
    fn room_for_some() {
        let body = "x".repeat(1000);
        let url = |i| format!("http://a/{i}");
        let lasts = "etag: a|cache-control: max-age=9";
        let mut c = Cache::new(100_000);
        c.gets(&url(0), "", 200, lasts, &body);
        // Room for three of them.
        let mut c = Cache::new(c.size * 7 / 2);
        for i in 0..3 {
            c.gets(&url(i), "", 200, lasts, &body);
        }
        // The one that was used last stays.
        assert!(c.has(&url(0), "", 0).is_some());
        c.gets(&url(3), "", 200, lasts, &body);
        let there: Vec<bool> = (0..4).map(|i| c.has(&url(i), "", 0).is_some()).collect();
        assert_eq!(there, [true, false, true, true]);
        c.gets(&url(4), "", 200, "etag: a", &body.repeat(6));
        assert_eq!(c.all.len(), 3);
        c.is_right();
    }

    #[test]
    fn normalized_keys_and_304_date() {
        let mut c = Cache::new(10_000);
        c.gets("https://Example.COM:443/x", "", 200, "cache-control: max-age=10", "v1");
        assert_eq!(c.has("https://example.com/x", "", 1), Some("v1".into()));
        c.forget(&"https://example.com/x".parse().unwrap());
        assert!(c.has("https://Example.COM:443/x", "", 1).is_none());

        // A 304 without Date must not inherit the old Date and inflate Age.
        let old = "date: Thu, 01 Jan 1970 00:00:00 GMT|etag: \"e\"|cache-control: max-age=5";
        c.gets(URL, "", 200, old, "body");
        let asked = c.asks(URL, "");
        c.keep(asked, answer(304, "cache-control: max-age=10", ""), at(100), at(100));
        assert_eq!(c.has(URL, "", 105), Some("body".into()));

        // Multiple request max-age values take the minimum.
        let mut c = Cache::new(10_000);
        c.gets(URL, "", 200, "cache-control: max-age=100", "v2");
        assert!(c.has(URL, "cache-control: max-age=5, max-age=60", 10).is_none());

        // Reordered Vary headers replace instead of duplicating.
        let mut c = Cache::new(10_000);
        c.gets(
            URL,
            "accept: a|accept-language: en",
            200,
            "cache-control: max-age=10|vary: accept, accept-language",
            "1",
        );
        c.gets(
            URL,
            "accept: a|accept-language: en",
            200,
            "cache-control: max-age=10|vary: accept-language, accept",
            "2",
        );
        assert_eq!(c.all.len(), 1);
    }
}

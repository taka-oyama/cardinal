//! What the module `http` does while the program runs: finds the function for a request, takes the
//! request apart for it, and makes a response of what it gives.
//!
//! The rest of the module is in `src/stdlib/http.card`, and `server.rs` talks to clients.

pub mod cache;
pub mod client;
pub mod cookies;
pub mod packed;
pub mod server;
pub mod uri;

use crate::builtins::{items, option, result, text};
use crate::client::{Answered, Last, Sent, Session, Way};
use crate::deep::share;
use crate::ir::{AdtInfo, Builtin};
use crate::server::{Answer, Options, Received, Server, wrong_answer, wrong_header};
use crate::source::Span;
use crate::time::{self, show_duration};
use crate::types::*;
use crate::value::{HIDDEN, Value};
use crate::vm::{Fail, Vm, panic};
use hyper::Method;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use std::borrow::Cow;
use std::rc::Rc;
use std::slice::from_ref;
use std::time::Duration;
use tokio::sync::oneshot;

/// Expected field names of `http.Request`, `http.Response`, and `http.Error` in `std/http.card`.
pub const REQUEST_FIELDS: &[&str] = &[
    "method",
    "path",
    "search",
    "headers",
    "body",
    "binary",
    "timeout",
    "max_redirects",
    "any_status",
    "secret_headers",
];
pub const RESPONSE_FIELDS: &[&str] = &["status", "headers", "body", "binary", "request"];
pub const ERROR_FIELDS: &[&str] = &["status", "message", "headers", "response", "request"];

/// Typed view over the fields of an `http.Request` value.
struct RequestView<'a>(&'a [Value]);

impl<'a> RequestView<'a> {
    fn of(v: &'a Value) -> Self {
        let f = fields(v);
        debug_assert_eq!(f.len(), REQUEST_FIELDS.len());
        Self(f)
    }
    fn method(&self) -> &'a Value {
        &self.0[0]
    }
    fn path(&self) -> &'a Value {
        &self.0[1]
    }
    fn search(&self) -> &'a Value {
        &self.0[2]
    }
    fn headers(&self) -> &'a Value {
        &self.0[3]
    }
    fn body(&self) -> &'a Value {
        &self.0[4]
    }
    fn binary(&self) -> &'a Value {
        &self.0[5]
    }
    fn timeout(&self) -> &'a Value {
        &self.0[6]
    }
    fn max_redirects(&self) -> &'a Value {
        &self.0[7]
    }
    fn any_status(&self) -> &'a Value {
        &self.0[8]
    }
    fn secret_headers(&self) -> &'a Value {
        &self.0[9]
    }
}

/// Typed view over the fields of an `http.Response` value.
struct ResponseView<'a>(&'a [Value]);

impl<'a> ResponseView<'a> {
    fn of(v: &'a Value) -> Self {
        let f = fields(v);
        debug_assert_eq!(f.len(), RESPONSE_FIELDS.len());
        Self(f)
    }
    fn status(&self) -> &'a Value {
        &self.0[0]
    }
    fn headers(&self) -> &'a Value {
        &self.0[1]
    }
    fn body(&self) -> &'a Value {
        &self.0[2]
    }
    fn binary(&self) -> &'a Value {
        &self.0[3]
    }
}

/// The variants of `http.Method`, in their order.
pub const METHODS: [&str; 10] = [
    "GET", "HEAD", "QUERY", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT",
];

/// The answer to a body with other bytes than those of text.
pub const NOT_TEXT: &str = "the body is not UTF-8";

fn number(v: &Value) -> i128 {
    v.num().map_or(0, |(_, n)| n)
}

fn method_name(v: &Value) -> &'static str {
    match v {
        Value::Enum(_, variant, _) => METHODS[*variant as usize],
        _ => unreachable!("checked: this is a method"),
    }
}

/// How long something can take, such as an unused connection. One that never ends would be too long for the clock.
fn time_limit(nanos: &Value) -> Duration {
    const YEAR: Duration = Duration::from_hours(24 * 365);
    time::to_wait(number(nanos)).map_or(Duration::ZERO, |d| d.min(YEAR))
}

/// An `http.Session`, or what a client without one has for itself.
pub fn session(max_connections: &Value, keep_alive: &Value, cookies: bool, cache: &Value) -> Value {
    let max = number(max_connections);
    Value::Session(Rc::new(Session::new(client::Options {
        // Nobody has more than this, and the largest number means that there is no limit.
        max_connections: u32::try_from(max).ok(),
        keep_alive: time_limit(keep_alive),
        cookies,
        cache: usize::try_from(number(cache)).unwrap_or(usize::MAX),
    })))
}

/// The cookies of a session as `(str, str, str, str)`: name, value, domain and path.
pub fn cookies(session: &Session) -> Value {
    let all = session.cookies().into_iter();
    Value::arr(
        all.map(|c| Value::Tuple(share([c.name, c.value, c.domain, c.path].map(Value::str).into())))
            .collect(),
    )
}

/// The routes of a program, and the structs of the module that the interpreter makes.
pub struct Http {
    pub method: u32,
    pub request: u32,
    pub response: u32,
    pub error: u32,
    pub raw: u32,
    /// The trait `Body`.
    pub body: u32,
    /// Those with fixed parts come before others that also fit.
    pub routes: Vec<Route>,
}

pub struct Route {
    pub method: String,
    pub path: Vec<Segment>,
    pub params: Vec<Param>,
}

#[derive(PartialEq)]
pub enum Segment {
    Fixed(String),
    Param,
}

pub struct Param {
    pub name: String,
    /// Whether it has a default.
    pub optional: bool,
    pub from: From,
}

/// Where the value of a parameter comes from. The numbers are places in `ir::Program::shapes`.
pub enum From {
    State,
    Request,
    /// Which of the parameters in the path it is.
    Path(usize, u32),
    Query(u32, Shown),
    Body(u32),
}

/// How often a name can follow the `?`.
#[derive(Clone, Copy)]
pub enum Shown {
    Once,
    Maybe,
    Many,
}

/// A refusal, or an error that stops the program.
enum Stop {
    Refuse(Value),
    Fail(Fail),
}

fn status(n: u16) -> Value {
    Value::int(IntTy::Int, n as i128)
}

fn header(name: &str, value: &str) -> Value {
    Value::Tuple(share(vec![Value::str(name), Value::str(value)]))
}

/// The headers in an `arr<(str, str)>`.
fn headers(v: &Value) -> impl Iterator<Item = (&str, &str)> {
    items(v).iter().map(|h| match h {
        Value::Tuple(parts) => (text(&parts[0]), text(&parts[1])),
        _ => unreachable!("checked: a header is a tuple"),
    })
}

fn fields(v: &Value) -> &[Value] {
    match v {
        Value::Struct(_, fields) => fields,
        _ => unreachable!("checked: this is a struct"),
    }
}

/// A `str` or a `bin` as the text it holds and `none`, or as `""` and its bytes if it is no text.
pub fn content(v: &Value) -> [Value; 2] {
    if v.text().is_some() {
        return [v.clone(), option(None)];
    }
    match str::from_utf8(v.as_bytes()) {
        Ok(s) => [Value::str(s), option(None)],
        Err(_) => [Value::str(""), option(Some(v.clone()))],
    }
}

/// The bytes of what `content` gave. Those of a request do not count once it got another text.
fn content_bytes<'v>(s: &'v Value, bytes: &'v Value) -> &'v [u8] {
    match bytes {
        Value::Enum(OPTION, _, Some(bytes)) if text(s).is_empty() => bytes[0].as_bytes(),
        _ => text(s).as_bytes(),
    }
}

/// The bytes of many of these as one `bin`.
pub fn joined(parts: &Value) -> Value {
    let parts = items(parts).iter().map(|p| match p {
        Value::Tuple(p) => content_bytes(&p[0], &p[1]),
        _ => unreachable!("checked: these are tuples"),
    });
    Value::bin(parts.collect::<Vec<_>>().concat())
}

/// Reads `%C3%A9` and the like. What is not UTF-8 then becomes `�`.
pub fn decode(s: &str) -> Cow<'_, str> {
    if !s.contains('%') {
        return s.into();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let digit = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
        match (bytes[i], digit(i + 1), digit(i + 2)) {
            (b'%', Some(a), Some(b)) => {
                out.push((a * 16 + b) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned().into()
}

/// The values of a name in what follows the `?`.
pub fn query<'q>(all: &'q str, name: &str) -> impl Iterator<Item = String> + use<'q> {
    let name = name.to_string();
    let read = |s: &str| decode(&s.replace('+', " ")).into_owned();
    all.split('&').filter_map(move |pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (!pair.is_empty() && read(key) == name).then(|| read(value))
    })
}

pub fn query_values(all: &str, name: &str) -> Value {
    Value::arr(query(all, name).map(Value::str).collect())
}

/// Gives the parts of the path that belong to parameters, if the route fits.
fn fits<'p>(route: &Route, parts: &[Cow<'p, str>]) -> Option<Vec<Cow<'p, str>>> {
    if route.path.len() != parts.len() {
        return None;
    }
    let mut found = Vec::new();
    for (segment, part) in route.path.iter().zip(parts) {
        match segment {
            Segment::Fixed(s) if s == part => {}
            Segment::Param if !part.is_empty() => found.push(part.clone()),
            _ => return None,
        }
    }
    Some(found)
}

/// Whether `print` leaves out this field of a `Request`, a `Response` or an `Error`.
pub fn is_left_out(info: &AdtInfo, field: usize, all: &[Value]) -> bool {
    let unset = match &all[field] {
        Value::Enum(OPTION, _, None) | Value::Bool(false) => true,
        v => v.text() == Some(""),
    };
    // The response of an error shows the request too.
    let twice = field > 0
        && info.names[field] == "request"
        && info.names[field - 1] == "response"
        && matches!(all[field - 1], Value::Enum(OPTION, _, Some(_)));
    info.private[field] && unset || twice
}

/// Whether a header name may hold a secret, so its value should not appear in logs or errors.
pub fn is_secret_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let secret = [
        "authorization",
        "cookie",
        "token",
        "secret",
        "password",
        "api-key",
        "apikey",
    ];
    secret.iter().any(|s| name.contains(s))
}

/// Whether a header name was explicitly marked secret on a `Request` or `Client`.
fn is_extra_secret(name: &str, extra: Option<&Value>) -> bool {
    let Some(extra) = extra else { return false };
    let low = name.to_ascii_lowercase();
    items(extra).iter().any(|s| text(s) == low)
}

/// These headers as `print` shows them, so that no password or key gets into a log.
pub fn without_secrets(all: &Value, extra: Option<&Value>) -> Value {
    let shown = headers(all).map(|(name, value)| {
        let hidden = is_secret_header(name) || is_extra_secret(name, extra);
        header(name, if hidden { HIDDEN } else { value })
    });
    Value::arr(shown.collect())
}

/// The address of a proxy as `print` shows it.
pub fn without_password(proxy: &Value) -> Value {
    let Value::Secret(proxy) = proxy else {
        unreachable!("checked: this is a secret")
    };
    // The password can hold anything, also a `@`.
    let Some((before, host)) = proxy.rsplit_once('@') else {
        return Value::str(proxy.as_str());
    };
    let (scheme, login) = match before.split_once("://") {
        Some((scheme, login)) => (format!("{scheme}://"), login),
        None => (String::new(), before),
    };
    Value::str(match login.split_once(':') {
        Some((name, _)) => format!("{scheme}{name}:{HIDDEN}@{host}"),
        // A name alone may be a key.
        None => format!("{scheme}{HIDDEN}@{host}"),
    })
}

/// Whether a `Content-Type` says that the body is JSON.
fn is_json(kind: &str) -> bool {
    let kind = kind.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    kind == "application/json" || kind.starts_with("application/") && kind.ends_with("+json")
}

/// The headers in an `arr<(str, str)>`, or what is wrong with one.
fn header_map(all: &Value, extra_secrets: Option<&Value>) -> Result<HeaderMap, String> {
    let mut map = HeaderMap::new();
    for (name, value) in headers(all) {
        if let Some(why) = wrong_header(name, value, "client", is_extra_secret(name, extra_secrets)) {
            return Err(why);
        }
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::try_from(value)) {
            map.append(name, value);
        }
    }
    Ok(map)
}

/// An `option` with what is wrong with the address of a proxy.
pub fn check_proxy(proxy: &str) -> Value {
    option(client::check_proxy(proxy).err().map(Value::str))
}

/// An `option` with what is wrong with the options of an `http.Client`.
pub fn check_client(base: &str, headers: &Value, secrets: &Value, extra_ca: &str) -> Value {
    let all = client::check_base(base)
        .and_then(|()| header_map(headers, Some(secrets)))
        .and_then(|_| client::check_ca(extra_ca));
    option(all.err().map(Value::str))
}

impl Vm<'_> {
    fn http(&self) -> &'_ Http {
        self.prog.http.as_ref().expect("checked: the program uses `http`")
    }

    fn error(&self, code: u16, message: &str, headers: Vec<Value>) -> Value {
        self.error_about(None, code, message, headers)
    }

    /// The error for a request to another server.
    fn error_about(&self, request: Option<Value>, code: u16, message: &str, headers: Vec<Value>) -> Value {
        let parts = vec![
            status(code),
            Value::str(message),
            Value::arr(headers),
            option(None),
            option(request),
        ];
        Value::Struct(self.http().error, share(parts))
    }

    fn response(&self, code: u16, headers: Vec<Value>, body: String, request: Value) -> Value {
        let parts = vec![
            status(code),
            Value::arr(headers),
            Value::str(body),
            option(None),
            request,
        ];
        Value::Struct(self.http().response, share(parts))
    }

    fn refuse<T>(&self, code: u16, message: &str) -> Result<T, Stop> {
        Err(Stop::Refuse(self.error(code, message, vec![])))
    }

    /// Runs the built-in functions that can call functions of the program.
    #[inline(never)]
    pub fn http_step(&mut self, b: Builtin, v: &Value, span: Span) -> Result<Value, Fail> {
        match b {
            Builtin::HttpRoute => self.http_route(v, span),
            _ => self.http_body(v, span),
        }
    }

    /// Finds the route for a request, and the arguments of its function. Gives an `ok` with both or
    /// an `err` with an `http.Error`.
    fn http_route(&mut self, request: &Value, span: Span) -> Result<Value, Fail> {
        let prog = self.prog;
        let routes = &prog.http.as_ref().expect("checked: the program uses `http`").routes;
        let req = RequestView::of(request);
        let (method, path, sent, body, binary) = (req.method(), req.path(), req.headers(), req.body(), req.binary());
        // The server refuses it too, before it is a `Request`.
        if text(body).is_empty() && matches!(binary, Value::Enum(_, _, Some(_))) {
            return Ok(result(Err(self.error(400, NOT_TEXT, vec![]))));
        }
        // The same without the body, which the server leaves out.
        let method = match method_name(method) {
            "HEAD" => "GET",
            m => m,
        };
        let path = text(path);
        let parts: Vec<_> = path.strip_prefix('/').unwrap_or(path).split('/').map(decode).collect();
        for (i, r) in routes.iter().enumerate().filter(|(_, r)| r.method == method) {
            let Some(found) = fits(r, &parts) else { continue };
            // RFC 10008 asks for this, also where the function does not read the body.
            if method == "QUERY" && !headers(sent).any(|(name, _)| name.eq_ignore_ascii_case("content-type")) {
                return Ok(result(Err(self.error(
                    400,
                    "a `QUERY` request needs a `Content-Type`",
                    vec![],
                ))));
            }
            return Ok(match self.arguments(r, request, &found, span) {
                Ok(args) => {
                    let parts = vec![Value::int(IntTy::Int, i as i128), Value::Tuple(share(args))];
                    result(Ok(Value::Tuple(share(parts))))
                }
                Err(Stop::Refuse(e)) => result(Err(e)),
                Err(Stop::Fail(p)) => return Err(p),
            });
        }
        let mut others: Vec<&str> = Vec::new();
        for r in routes.iter().filter(|r| fits(r, &parts).is_some()) {
            if !others.contains(&&*r.method) {
                others.push(&r.method);
                if r.method == "GET" {
                    others.push("HEAD");
                }
            }
        }
        Ok(result(Err(if others.is_empty() {
            self.error(404, "not found", vec![])
        } else {
            self.error(405, "method not allowed", vec![header("Allow", &others.join(", "))])
        })))
    }

    /// The argument for each parameter. One that is `nothing` is left out, and gets its default.
    fn arguments(&mut self, r: &Route, request: &Value, path: &[Cow<str>], span: Span) -> Result<Vec<Value>, Stop> {
        let req = RequestView::of(request);
        let (search, sent, body) = (req.search(), req.headers(), req.body());
        let mut out = Vec::with_capacity(r.params.len());
        for p in &r.params {
            out.push(match p.from {
                From::State => Value::Unit,
                From::Request => request.clone(),
                From::Path(i, shape) => self.param(&p.name, path[i].to_string(), shape, span)?,
                From::Query(shape, Shown::Many) => {
                    let all = query(text(search), &p.name).map(|s| self.param(&p.name, s, shape, span));
                    match all.collect::<Result<Vec<_>, _>>()? {
                        none if none.is_empty() && p.optional => Value::Missing,
                        all => Value::arr(all),
                    }
                }
                From::Query(shape, shown) => {
                    let value = query(text(search), &p.name).next();
                    let value = value.map(|s| self.param(&p.name, s, shape, span)).transpose()?;
                    match (value, shown) {
                        (Some(v), Shown::Maybe) => option(Some(v)),
                        (Some(v), _) => v,
                        (None, _) if p.optional => Value::Missing,
                        (None, Shown::Maybe) => option(None),
                        (None, _) => return self.refuse(400, &format!("`{}` is missing after the `?`", p.name)),
                    }
                }
                From::Body(_) if p.optional && text(body).is_empty() => Value::Missing,
                From::Body(shape) => {
                    // This also keeps out forms on other websites, which browsers send without asking.
                    let mut kinds = headers(sent).filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
                    if !kinds.next().is_some_and(|(_, kind)| is_json(kind)) {
                        return self.refuse(415, "send the body as JSON, with `Content-Type: application/json`");
                    }
                    match self.read_json(text(body), shape, span).map_err(Stop::Fail)? {
                        Value::Enum(_, v, Some(v_)) if v as u32 == OK => v_[0].clone(),
                        Value::Enum(_, _, Some(why)) => {
                            return self.refuse(400, &format!("in the body: {}", text(&why[0])));
                        }
                        _ => unreachable!("reading JSON gives a result"),
                    }
                }
            });
        }
        Ok(out)
    }

    fn param(&mut self, name: &str, s: String, shape: u32, span: Span) -> Result<Value, Stop> {
        match self.read_plain(s, shape, span).map_err(Stop::Fail)? {
            Ok(v) => Ok(v),
            Err(why) => self.refuse(400, &format!("{name}: {why}")),
        }
    }

    /// Makes a `result<Response, Error>` of what a function with a route gave for a request.
    #[inline(never)]
    pub fn http_reply(&mut self, v: &Value, request: &Value, span: Span) -> Result<Value, Fail> {
        let (response, error) = (self.http().response, self.http().error);
        let (code, headers, body) = match v {
            Value::Enum(RESULT, _, Some(v)) => return self.http_reply(&v[0], request, span),
            Value::Enum(OPTION, _, Some(v)) => return self.http_reply(&v[0], request, span),
            Value::Enum(OPTION, _, None) => return Ok(result(Err(self.error(404, "not found", vec![])))),
            Value::Struct(id, parts) if *id == response || *id == error => {
                let sent = if *id == response { &parts[1] } else { &parts[2] };
                let code = number(&parts[0]);
                if let Some(why) = wrong_answer(code, headers(sent)) {
                    return panic(span, why);
                }
                let v = v.clone();
                return Ok(result(if *id == response { Ok(v) } else { Err(v) }));
            }
            Value::Unit => (204, vec![], String::new()),
            v => {
                let mut out = String::new();
                self.write_json(v, &mut out, span)?;
                (200, vec![header("Content-Type", "application/json")], out)
            }
        };
        Ok(result(Ok(self.response(code, headers, body, request.clone()))))
    }

    // ---- the client ----

    /// How a value is sent: its `Content-Type`, and its content as `content` gives it. What has the trait
    /// `Body` says so itself, and all else is JSON.
    fn http_body(&mut self, v: &Value, span: Span) -> Result<Value, Fail> {
        let prog = self.prog;
        let http = prog.http.as_ref().expect("checked: the program uses `http`");
        let own = v.head().and_then(|h| prog.impls.get(&(http.body, h)));
        let parts = match (v, own) {
            // Its fields are these three, so the text need not become an `arr<u8>` first.
            (Value::Struct(id, parts), _) if *id == http.raw => parts.to_vec(),
            (_, Some(fns)) => {
                let kind = self.call_with(fns[0], from_ref(v), span)?;
                let [text, binary] = content(&self.call_with(fns[1], from_ref(v), span)?);
                vec![kind, text, binary]
            }
            _ => {
                let mut out = String::new();
                self.write_json(v, &mut out, span)?;
                vec![Value::str("application/json"), Value::str(out), option(None)]
            }
        };
        Ok(Value::Tuple(share(parts)))
    }

    /// What `HttpSend` sends, or the `err` for a request without a valid address. What else is wrong with it
    /// is a mistake of the program.
    pub fn http_sent(&self, args: &[Value], span: Span) -> Result<Result<Sent, Value>, Fail> {
        let [request, _, redirects, base, client_headers, extra_ca, proxies, _] = args else {
            unreachable!("checked: it has eight arguments")
        };
        let Value::Tuple(client_headers) = client_headers else {
            unreachable!("checked: this is a tuple of headers and secret header names")
        };
        let [of_client, client_secrets] = &client_headers[..] else {
            unreachable!("checked: headers and secret header names")
        };
        let req = RequestView::of(request);
        let (method, path, search, sent, body, binary, req_secrets) = (
            req.method(),
            req.path(),
            req.search(),
            req.headers(),
            req.body(),
            req.binary(),
            req.secret_headers(),
        );
        let Value::Tuple(proxies) = proxies else {
            unreachable!("checked: this is a tuple")
        };
        let [Value::Secret(http), Value::Secret(https), no_proxy] = &proxies[..] else {
            unreachable!("checked: these are two secrets and a text")
        };
        let method = match method_name(method) {
            "CONNECT" => return panic(span, "only a proxy gets `connect`, which is an option of `http.Client`"),
            name => Method::from_bytes(name.as_bytes()).expect("all of them are known"),
        };
        let mut address = text(path).to_string();
        if !text(search).is_empty() {
            address = format!("{address}?{}", text(search));
        }
        let (address, own) = match client::full_address(text(base), &address) {
            Ok(a) => a,
            // It was never sent, so it is as the program made it.
            Err(why) => return Ok(Err(self.not_sent(request, &why))),
        };
        let mut all = header_map(sent, Some(req_secrets)).or_else(|why| panic(span, why))?;
        // Those of the request go before those of the client.
        let from_request: Vec<HeaderName> = all.keys().cloned().collect();
        for (name, value) in header_map(of_client, Some(client_secrets))
            .or_else(|why| panic(span, why))?
            .iter()
        {
            if !from_request.contains(name) && (own || client::is_harmless(name)) {
                all.append(name, value.clone());
            }
        }
        Ok(Ok(Sent {
            method,
            address,
            headers: all,
            body: content_bytes(body, binary).to_vec().into(),
            max_redirects: u32::try_from(number(redirects)).unwrap_or(u32::MAX),
            way: Way {
                extra_ca: text(extra_ca).into(),
                proxies: [http, https].map(|p| p.to_string()),
                no_proxy: text(no_proxy).into(),
            },
        }))
    }

    fn not_sent(&self, request: &Value, why: &str) -> Value {
        result(Err(self.error_about(Some(request.clone()), 502, why, vec![])))
    }

    /// The `result<Response, Error>` for what became of a request, or for a timeout if there is no outcome.
    /// `args` are those of `HttpSend`, and `last` is what was sent in the end.
    pub fn http_outcome(&self, outcome: Option<Result<Answered, String>>, args: &[Value], last: Last) -> Value {
        let Value::Tuple(client_headers) = &args[4] else {
            unreachable!("checked: this is a tuple of headers and secret header names")
        };
        let request = self.last_request(&args[0], &client_headers[1], last);
        result(match outcome {
            Some(Ok(a)) => {
                let headers = a.headers.iter().map(|(name, value)| header(name, value)).collect();
                Ok(self.response(a.status, headers, a.body, request))
            }
            Some(Err(why)) => Err(self.error_about(Some(request), 502, &why, vec![])),
            None => {
                let mut why = String::from("timeout of ");
                show_duration(number(&args[1]), &mut why);
                why.push_str(" exceeded");
                Err(self.error_about(Some(request), 504, &why, vec![]))
            }
        })
    }

    /// The `Request` that was sent last for one of the program, with its whole address as the path.
    fn last_request(&self, request: &Value, client_secrets: &Value, last: Last) -> Value {
        let req = RequestView::of(request);
        let (sent, body, binary, timeout, max_redirects, any_status, req_secrets) = (
            req.headers(),
            req.body(),
            req.binary(),
            req.timeout(),
            req.max_redirects(),
            req.any_status(),
            req.secret_headers(),
        );
        let method = METHODS.iter().position(|m| *m == last.method.as_str());
        let method = method.expect("it was made of one of them");
        let address = last.address.to_string();
        let (path, search) = address.split_once('?').unwrap_or((&address, ""));
        let shown = |v: &HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned();
        let headers = last
            .headers
            .iter()
            .map(|(name, value)| header(name.as_str(), &shown(value)));
        let (body, binary) = match last.has_body {
            true => (body.clone(), binary.clone()),
            false => (Value::str(""), option(None)),
        };
        let mut secrets: Vec<Value> = items(req_secrets).to_vec();
        for s in items(client_secrets) {
            let name = text(s);
            let overridden = crate::http::headers(sent).any(|(h, _)| h.eq_ignore_ascii_case(name));
            if !overridden && !secrets.iter().any(|x| text(x) == name) {
                secrets.push(s.clone());
            }
        }
        let parts = vec![
            Value::Enum(self.http().method, method as u16, None),
            Value::str(path),
            Value::str(search),
            Value::arr(headers.collect()),
            body,
            binary,
            timeout.clone(),
            max_redirects.clone(),
            any_status.clone(),
            Value::arr(secrets),
        ];
        Value::Struct(self.http().request, share(parts))
    }

    // ---- the server ----

    pub fn http_listen(&mut self, host: &str, options: &[Value], span: Span) -> Result<Value, Fail> {
        let [port, max_body, keep_alive, body_time, stop_time, gzip] = options else {
            unreachable!("checked: it has six more arguments")
        };
        if self.server.as_ref().is_some_and(|s| !s.stopped()) {
            return panic(span, "this program is a server already");
        }
        // One that has stopped would end the program at the next signal.
        self.server = None;
        let options = Options {
            max_body: usize::try_from(number(max_body)).unwrap_or(usize::MAX),
            keep_alive: time_limit(keep_alive),
            body_time: time_limit(body_time),
            stop_time: time_limit(stop_time),
            gzip: matches!(gzip, Value::Bool(true)),
        };
        Ok(result(match Server::start(host, number(port) as u16, options) {
            Ok(server) => {
                self.server = Some(server);
                self.serve_here();
                Ok(Value::Unit)
            }
            Err(why) => Err(Value::str(why)),
        }))
    }

    /// The struct for a request, and where its answer goes.
    pub fn request_value(&self, r: Received) -> (Value, oneshot::Sender<Answer>) {
        let Received {
            method,
            path,
            query,
            headers,
            body,
            answer,
        } = r;
        let headers = headers.iter().map(|(name, value)| header(name, value)).collect();
        let method = Value::Enum(self.http().method, method as u16, None);
        let parts = vec![
            method,
            Value::str(path),
            Value::str(query),
            Value::arr(headers),
            Value::str(body),
            option(None),
            // What only matters for those that the program sends.
            option(None),
            option(None),
            Value::Bool(false),
            Value::arr(vec![]),
        ];
        (Value::Struct(self.http().request, share(parts)), answer)
    }

    /// All requests are answered, after the program was told to stop.
    pub fn http_done(&mut self) {
        if let Some(s) = &mut self.server {
            s.done();
        }
    }

    pub fn http_respond(&mut self, response: &Value) {
        let resp = ResponseView::of(response);
        let (code, sent, body, binary) = (resp.status(), resp.headers(), resp.body(), resp.binary());
        let answer = Answer {
            status: code.num().map_or(500, |(_, n)| n as u16),
            headers: headers(sent).map(|(n, v)| (n.into(), v.into())).collect(),
            body: content_bytes(body, binary).to_vec(),
        };
        if let Some(client) = self.take_answer() {
            // The client may have gone.
            let _ = client.send(answer);
        }
    }

    /// Shows the error that stopped the function for this request.
    pub fn http_report(&mut self, request: &Value) {
        let Some(mut p) = self.last_error.take() else { return };
        let req = RequestView::of(request);
        let (method, path) = (req.method(), req.path());
        p.notes
            .push(format!("while answering {} {:?}", method_name(method), text(path)).replace('"', ""));
        let _ = self.out.flush();
        eprintln!("{}", self.sources.render("runtime error", &p.diag()));
    }
}

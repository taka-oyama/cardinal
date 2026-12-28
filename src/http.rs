//! What the module `http` does while the program runs: finds the function for a request, takes the
//! request apart for it, and makes a response of what it gives.
//!
//! The rest of the module is in `std/http.card`, and `server.rs` talks to clients.

use crate::builtins::{items, option, result, text};
use crate::deep::share;
use crate::ir::Builtin;
use crate::server::{Answer, Received, Server, wrong_answer};
use crate::source::Span;
use crate::types::*;
use crate::value::Value;
use crate::vm::{Fail, Vm, panic};
use std::borrow::Cow;

/// The routes of a program, and the structs of the module that the interpreter makes.
pub struct Http {
    pub request: u32,
    pub response: u32,
    pub error: u32,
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
    Value::int(IntTy::U16, n as i128)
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

/// Reads `%C3%A9` and the like. What is not UTF-8 then becomes `�`.
fn decode(s: &str) -> Cow<'_, str> {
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
fn query<'q>(all: &'q str, name: &str) -> impl Iterator<Item = String> + use<'q> {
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

/// Whether a `Content-Type` says that the body is JSON.
fn is_json(kind: &str) -> bool {
    let kind = kind.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    kind == "application/json" || kind.starts_with("application/") && kind.ends_with("+json")
}

impl Vm<'_> {
    fn http(&self) -> &'_ Http {
        self.prog.http.as_ref().expect("checked: the program uses `http`")
    }

    fn error(&self, code: u16, message: &str, headers: Vec<Value>) -> Value {
        let parts = vec![status(code), Value::str(message), Value::arr(headers)];
        Value::Struct(self.http().error, share(parts))
    }

    fn refuse<T>(&self, code: u16, message: &str) -> Result<T, Stop> {
        Err(Stop::Refuse(self.error(code, message, vec![])))
    }

    /// Runs the two built-in functions that can call functions of the program.
    #[inline(never)]
    pub fn http_step(&mut self, b: Builtin, v: &Value, span: Span) -> Result<Value, Fail> {
        match b {
            Builtin::HttpRoute => self.http_route(v, span),
            _ => self.http_reply(v, span),
        }
    }

    /// Finds the route for a request, and the arguments of its function. Gives an `ok` with both or
    /// an `err` with an `http.Error`.
    fn http_route(&mut self, request: &Value, span: Span) -> Result<Value, Fail> {
        let prog = self.prog;
        let routes = &prog.http.as_ref().expect("checked: the program uses `http`").routes;
        let [method, path, ..] = fields(request) else {
            unreachable!("a request has more fields")
        };
        // The same without the body, which the server leaves out.
        let method = match text(method) {
            "HEAD" => "GET",
            m => m,
        };
        let path = text(path);
        let parts: Vec<_> = path.strip_prefix('/').unwrap_or(path).split('/').map(decode).collect();
        for (i, r) in routes.iter().enumerate().filter(|(_, r)| r.method == method) {
            let Some(found) = fits(r, &parts) else { continue };
            return Ok(match self.arguments(r, request, &found, span) {
                Ok(args) => {
                    let parts = vec![Value::int(IntTy::I64, i as i128), Value::Tuple(share(args))];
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
        let [_, _, search, sent, body] = fields(request) else {
            unreachable!("a request has five fields")
        };
        let mut out = Vec::with_capacity(r.params.len());
        for p in &r.params {
            out.push(match p.from {
                From::State => Value::Unit,
                From::Request => request.clone(),
                From::Path(i, shape) => self.param(&p.name, path[i].to_string(), shape, span)?,
                From::Query(shape, Shown::Many) => {
                    let all = query(text(search), &p.name).map(|s| self.param(&p.name, s, shape, span));
                    match all.collect::<Result<Vec<_>, _>>()? {
                        none if none.is_empty() && p.optional => Value::Unit,
                        all => Value::arr(all),
                    }
                }
                From::Query(shape, shown) => {
                    let value = query(text(search), &p.name).next();
                    let value = value.map(|s| self.param(&p.name, s, shape, span)).transpose()?;
                    match (value, shown) {
                        (Some(v), Shown::Maybe) => option(Some(v)),
                        (Some(v), _) => v,
                        (None, _) if p.optional => Value::Unit,
                        (None, Shown::Maybe) => option(None),
                        (None, _) => return self.refuse(400, &format!("`{}` is missing after the `?`", p.name)),
                    }
                }
                From::Body(_) if p.optional && text(body).is_empty() => Value::Unit,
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

    /// Makes a `result<Response, Error>` of what a function with a route gave.
    fn http_reply(&mut self, v: &Value, span: Span) -> Result<Value, Fail> {
        let (response, error) = (self.http().response, self.http().error);
        let (code, headers, body) = match v {
            Value::Enum(RESULT, _, Some(v)) => return self.http_reply(&v[0], span),
            Value::Enum(OPTION, _, Some(v)) => return self.http_reply(&v[0], span),
            Value::Enum(OPTION, _, None) => return Ok(result(Err(self.error(404, "not found", vec![])))),
            Value::Struct(id, parts) if *id == response || *id == error => {
                let sent = if *id == response { &parts[1] } else { &parts[2] };
                let code = parts[0].num().map_or(0, |(_, n)| n);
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
        let parts = vec![status(code), Value::arr(headers), Value::str(body)];
        Ok(result(Ok(Value::Struct(response, share(parts)))))
    }

    // ---- the server ----

    pub fn http_listen(&mut self, host: &str, port: &Value, max_body: &Value, span: Span) -> Result<Value, Fail> {
        if self.server.as_ref().is_some_and(|s| !s.stopped()) {
            return panic(span, "this program is a server already");
        }
        // One that has stopped would end the program at the next signal.
        self.server = None;
        let number = |v: &Value| v.num().map_or(0, |(_, n)| n);
        let max_body = usize::try_from(number(max_body)).unwrap_or(usize::MAX);
        Ok(result(match Server::start(host, number(port) as u16, max_body) {
            Ok(server) => {
                self.server = Some(server);
                Ok(Value::Unit)
            }
            Err(why) => Err(Value::str(why)),
        }))
    }

    /// Waits for the next request. Gives a `none` when the program is told to stop.
    pub fn http_next(&mut self) -> Value {
        // What the program has printed should not wait for the next client.
        let _ = self.out.flush();
        let Some(r) = self.server.as_mut().and_then(Server::next) else {
            return option(None);
        };
        let Received {
            method,
            path,
            query,
            headers,
            body,
            answer,
        } = r;
        self.waiting = Some(answer);
        let headers = headers.iter().map(|(name, value)| header(name, value)).collect();
        let parts = vec![
            Value::str(method),
            Value::str(path),
            Value::str(query),
            Value::arr(headers),
            Value::str(body),
        ];
        option(Some(Value::Struct(self.http().request, share(parts))))
    }

    pub fn http_respond(&mut self, response: &Value) {
        let [code, sent, body] = fields(response) else {
            unreachable!("a response has three fields")
        };
        let answer = Answer {
            status: code.num().map_or(500, |(_, n)| n as u16),
            headers: headers(sent).map(|(n, v)| (n.into(), v.into())).collect(),
            body: text(body).into(),
        };
        if let Some(waiting) = self.waiting.take() {
            // The client may have gone.
            let _ = waiting.send(answer);
        }
    }

    /// Shows the error that stopped the function for this request.
    pub fn http_report(&mut self, request: &Value) {
        let Some(mut p) = self.last_error.take() else { return };
        let [method, path, ..] = fields(request) else {
            unreachable!("a request has more fields")
        };
        p.notes
            .push(format!("while answering {:?} {:?}", text(method), text(path)).replace('"', ""));
        let _ = self.out.flush();
        eprintln!("{}", self.sources.render("runtime error", &p.diag()));
    }
}

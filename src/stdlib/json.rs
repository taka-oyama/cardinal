//! JSON text from values and back, for `Json.encode` and `Json.decode`.
//!
//! A value knows its own type, so writing needs no more than that. Reading goes by the `Shape` that
//! the checker made for the type. Both call the program's functions where a type has its own.

use crate::builtins;
use crate::deep::share;
use crate::ir::Shape;
use crate::source::Span;
use crate::types::*;
use crate::uuid;
use crate::value::{HIDDEN, OrdMap, Value};
use crate::vm::{Fail, Vm};
use base64::Engine;
use base64::prelude::BASE64_STANDARD as STANDARD;
use std::fmt::Write;
use std::rc::Rc;
use std::slice::from_ref;

/// How deeply arrays and objects can be nested in a text.
const MAX_DEPTH: u32 = 1000;

// ---- writing ----

fn write_text(s: &str, out: &mut String) {
    out.push('"');
    let mut done = 0;
    for (i, b) in s.bytes().enumerate() {
        let short = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0..0x20 => "",
            _ => continue,
        };
        out.push_str(&s[done..i]);
        out.push_str(short);
        if short.is_empty() {
            write!(out, "\\u{b:04x}").expect("a String takes everything");
        }
        done = i + 1;
    }
    out.push_str(&s[done..]);
    out.push('"');
}

impl Vm<'_> {
    pub fn write_json(&mut self, v: &Value, out: &mut String, span: Span) -> Result<(), Fail> {
        self.check_stack(span)?;
        match v {
            Value::Unit | Value::Missing | Value::Enum(OPTION, _, None) => out.push_str("null"),
            // JSON has no way to write these.
            Value::F32(f) if !f.is_finite() => out.push_str("null"),
            Value::F64(f) if !f.is_finite() => out.push_str("null"),
            Value::Bool(_) | Value::Int(..) | Value::Wide(..) | Value::F32(_) | Value::F64(_) => {
                v.show(self.prog, true, out)
            }
            Value::Char(c) => write_text(c.encode_utf8(&mut [0; 4]), out),
            Value::Short(_) | Value::Str(_) => write_text(builtins::text(v), out),
            Value::Bin(b) => write_text(&STANDARD.encode(b.as_slice()), out),
            Value::Uuid(u) => write_text(&uuid::show(**u), out),
            Value::Dur(n) => {
                let mut s = String::new();
                crate::time::show_iso_duration(**n, &mut s);
                write_text(&s, out);
            }
            Value::Instant(n) => {
                let mut s = String::new();
                crate::time::show_instant(**n, &mut s);
                write_text(&s, out);
            }
            Value::Secret(_) => write_text(HIDDEN, out),
            Value::Enum(OPTION, _, Some(x)) => self.write_json(&x[0], out, span)?,
            Value::Enum(JSON_VALUE, JSON_NULL, _) => out.push_str("null"),
            Value::Enum(JSON_VALUE, JSON_BOOL..=JSON_OBJ, Some(x)) => self.write_json(&x[0], out, span)?,
            Value::Arr(items) | Value::Tuple(items) => self.write_list(items, out, span)?,
            Value::Map(m) => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    let start = out.len();
                    self.write_json(k, out, span)?;
                    // A number or a `bool` as text.
                    if !out[start..].starts_with('"') {
                        out.insert(start, '"');
                        out.push('"');
                    }
                    out.push(':');
                    self.write_json(v, out, span)?;
                }
                out.push('}');
            }
            Value::Struct(id, _) | Value::Enum(id, ..) => {
                if let Some(fns) = self.prog.impls.get(&(CODEC, Head::Adt(*id))) {
                    let form = self.call_with(fns[0], from_ref(v), span)?;
                    return self.write_json(&form, out, span);
                }
                if let (Value::Enum(_, i, _), values @ [_, ..]) = (v, &self.prog.adts[*id as usize].values[..]) {
                    return self.write_json(&values[*i as usize], out, span);
                }
                // Only a field can be left out.
                let keys = &self.prog.adts[*id as usize].keys;
                let variant = |i: &u16| keys[*i as usize].as_deref().unwrap_or_default();
                match v {
                    Value::Struct(_, fields) => self.write_fields(keys, fields, out, span)?,
                    Value::Enum(_, i, None) => write_text(variant(i), out),
                    Value::Enum(_, i, Some(values)) => {
                        out.push('{');
                        write_text(variant(i), out);
                        out.push(':');
                        let named = &self.prog.adts[*id as usize].fields[*i as usize].keys;
                        match &values[..] {
                            _ if !named.is_empty() => self.write_fields(named, values, out, span)?,
                            [v] => self.write_json(v, out, span)?,
                            _ => self.write_list(values, out, span)?,
                        }
                        out.push('}');
                    }
                    _ => unreachable!("one of the two"),
                }
            }
            Value::Regex(_)
            | Value::Seq(_)
            | Value::Fn(_)
            | Value::Task(_)
            | Value::Once(_)
            | Value::Session(_)
            | Value::Iter(_) => {
                unreachable!("checked: this is `Codec`")
            }
        }
        Ok(())
    }

    /// Writes an object. What has no key is left out.
    fn write_fields(
        &mut self,
        keys: &[Option<String>],
        fields: &[Value],
        out: &mut String,
        span: Span,
    ) -> Result<(), Fail> {
        out.push('{');
        let mut first = true;
        for (key, v) in keys.iter().zip(fields) {
            let Some(key) = key else { continue };
            if !std::mem::take(&mut first) {
                out.push(',');
            }
            write_text(key, out);
            out.push(':');
            self.write_json(v, out, span)?;
        }
        out.push('}');
        Ok(())
    }

    fn write_list(&mut self, items: &[Value], out: &mut String, span: Span) -> Result<(), Fail> {
        out.push('[');
        for (i, v) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            self.write_json(v, out, span)?;
        }
        out.push(']');
        Ok(())
    }
}

/// The text in a JSON string, or a number or a `bool` as it is.
pub fn unquoted(json: &str) -> String {
    let mut r = Reader {
        text: json,
        at: 0,
        depth: 0,
    };
    r.string().unwrap_or_else(|_| json.into())
}

// ---- reading ----

/// Why a text could not be read.
enum Stop {
    /// What is wrong, where in the text, and the way there through fields and items, innermost first.
    Bad(String, usize, Vec<String>),
    /// The program stopped in a `decode` of its own.
    Fail(Fail),
}

type R<T> = Result<T, Stop>;

impl Stop {
    fn inside(self, step: impl FnOnce() -> String) -> Stop {
        match self {
            Stop::Bad(msg, at, mut path) => {
                path.push(step());
                Stop::Bad(msg, at, path)
            }
            fail => fail,
        }
    }
}

fn bad<T>(at: usize, msg: impl Into<String>) -> R<T> {
    Err(Stop::Bad(msg.into(), at, vec![]))
}

struct Reader<'t> {
    text: &'t str,
    at: usize,
    depth: u32,
}

impl<'t> Reader<'t> {
    /// The next byte that is not whitespace, or 0 at the end.
    fn peek(&mut self) -> u8 {
        let rest = &self.text.as_bytes()[self.at..];
        let spaces = rest.iter().take_while(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
        self.at += spaces.count();
        self.text.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn eat(&mut self, b: u8) -> bool {
        let found = self.peek() == b && self.at < self.text.len();
        self.at += found as usize;
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        self.peek();
        let rest = &self.text[self.at..];
        let ends = rest
            .as_bytes()
            .get(word.len())
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_');
        let found = rest.starts_with(word) && ends;
        self.at += if found { word.len() } else { 0 };
        found
    }

    /// The error for something else than what should be here.
    fn expected<T>(&mut self, what: &str) -> R<T> {
        self.peek();
        let rest = &self.text[self.at..];
        let found = match rest.chars().next() {
            None => "the end of the text".into(),
            Some('"') => "a string".into(),
            Some('[') => "an array".into(),
            Some('{') => "an object".into(),
            Some('-' | '0'..='9') => "a number".into(),
            Some(c) => match ["true", "false", "null"].iter().find(|w| rest.starts_with(**w)) {
                Some(word) => format!("`{word}`"),
                None => format!("`{c}`"),
            },
        };
        bad(self.at, format!("expected {what}, found {found}"))
    }

    fn deeper(&mut self, at: usize) -> R<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return bad(at, "this is nested too deeply");
        }
        Ok(())
    }

    /// Reads what stands between `open` and `close`, with `item` for each part and its number.
    fn list(&mut self, open: u8, close: u8, what: &str, mut item: impl FnMut(&mut Self, usize) -> R<()>) -> R<()> {
        if !self.eat(open) {
            return self.expected(what);
        }
        self.deeper(self.at - 1)?;
        let mut n = 0;
        if !self.eat(close) {
            loop {
                item(self, n)?;
                n += 1;
                if self.eat(close) {
                    break;
                }
                if !self.eat(b',') {
                    return self.expected(if close == b']' { "`,` or `]`" } else { "`,` or `}`" });
                }
            }
        }
        self.depth -= 1;
        Ok(())
    }

    fn array(&mut self, item: impl FnMut(&mut Self, usize) -> R<()>) -> R<()> {
        self.list(b'[', b']', "an array", item)
    }

    /// Reads an object, with `value` for each key and where that starts.
    fn object(&mut self, mut value: impl FnMut(&mut Self, String, usize) -> R<()>) -> R<()> {
        self.list(b'{', b'}', "an object", |r, _| {
            r.peek();
            let start = r.at;
            if r.peek() != b'"' {
                return r.expected("a key in quotes");
            }
            let key = r.string()?;
            if !r.eat(b':') {
                return r.expected("`:`");
            }
            value(r, key, start)
        })
    }

    fn string(&mut self) -> R<String> {
        if !self.eat(b'"') {
            return self.expected("a string");
        }
        let (start, mut out) = (self.at - 1, String::new());
        loop {
            let rest = &self.text[self.at..];
            let Some(n) = rest.bytes().position(|b| matches!(b, b'"' | b'\\' | 0..0x20)) else {
                return bad(start, "this string has no end");
            };
            out.push_str(&rest[..n]);
            self.at += n + 1;
            match rest.as_bytes()[n] {
                b'"' => return Ok(out),
                b'\\' => out.push(self.escape()?),
                _ => {
                    return bad(
                        self.at - 1,
                        "a string cannot hold this character as it is; write it as `\\n` or `\\u001f`",
                    );
                }
            }
        }
    }

    /// The character for an escape, whose `\` is read already.
    fn escape(&mut self) -> R<char> {
        let at = self.at - 1;
        self.at += 1;
        Ok(match self.text.as_bytes().get(self.at - 1) {
            Some(b @ (b'"' | b'\\' | b'/')) => *b as char,
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'b') => '\x08',
            Some(b'f') => '\x0c',
            Some(b'u') => {
                let high = self.hex(at)?;
                let mut code = high;
                // A character that needs two of them.
                if (0xd800..0xdc00).contains(&high) && self.text[self.at..].starts_with("\\u") {
                    let second = self.at;
                    self.at += 2;
                    let low = self.hex(second)?;
                    if (0xdc00..0xe000).contains(&low) {
                        code = 0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00);
                    }
                }
                match char::from_u32(code) {
                    Some(c) => c,
                    None => return bad(at, "this escape is only half of a character"),
                }
            }
            _ => return bad(at, "unknown escape in a string"),
        })
    }

    fn hex(&mut self, start: usize) -> R<u32> {
        let digits = self.text.get(self.at..self.at + 4);
        let digits = digits.filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(code) = digits.and_then(|s| u32::from_str_radix(s, 16).ok()) else {
            return bad(start, "`\\u` needs four hex digits");
        };
        self.at += 4;
        Ok(code)
    }

    /// The text of a number.
    fn number(&mut self) -> R<&'t str> {
        self.peek();
        let bytes = self.text.as_bytes();
        let start = self.at;
        let mut i = start + (bytes.get(start) == Some(&b'-')) as usize;
        let digits = |i: &mut usize| {
            let from = *i;
            while bytes.get(*i).is_some_and(u8::is_ascii_digit) {
                *i += 1;
            }
            *i > from
        };
        // No other digit can follow a 0 at the start.
        let mut ok = if bytes.get(i) == Some(&b'0') {
            i += 1;
            !bytes.get(i).is_some_and(u8::is_ascii_digit)
        } else {
            digits(&mut i)
        };
        if !ok && i == start {
            return self.expected("a number");
        }
        if ok && bytes.get(i) == Some(&b'.') {
            i += 1;
            ok = digits(&mut i);
        }
        if ok && matches!(bytes.get(i), Some(b'e' | b'E')) {
            i += 1;
            i += matches!(bytes.get(i), Some(b'+' | b'-')) as usize;
            ok = digits(&mut i);
        }
        if !ok {
            return bad(start, "this is not a valid number");
        }
        self.at = i;
        Ok(&self.text[start..i])
    }

    /// Reads any value, for a field that the type does not have.
    fn skip(&mut self) -> R<()> {
        match self.peek() {
            b'"' => self.string().map(|_| ()),
            b'[' => self.array(|r, _| r.skip()),
            b'{' => self.object(|r, _, _| r.skip()),
            b'-' | b'0'..=b'9' => self.number().map(|_| ()),
            _ if self.eat_word("true") || self.eat_word("false") || self.eat_word("null") => Ok(()),
            _ => self.expected("a value"),
        }
    }
}

fn find(keys: &[Option<String>], key: &str) -> Option<usize> {
    keys.iter().position(|k| k.as_deref() == Some(key))
}

/// A list of names for an error, such as "`a`, `b` or `c`".
fn one_of(names: &[Option<String>]) -> String {
    let names: Vec<_> = names.iter().flatten().map(|n| format!("`{n}`")).collect();
    match &names[..] {
        [] => "nothing".into(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} or {last}", first.join(", ")),
    }
}

impl Vm<'_> {
    /// Gives an `ok` with the value, or an `err` that says what is wrong with the text.
    pub fn read_json(&mut self, text: &str, shape: u32, span: Span) -> Result<Value, Fail> {
        let mut r = Reader { text, at: 0, depth: 0 };
        let value = self.read(&mut r, shape, span).and_then(|v| {
            r.peek();
            if r.at < text.len() {
                r.expected("the end of the text")
            } else {
                Ok(v)
            }
        });
        let (variant, v) = match value {
            Ok(v) => (OK, v),
            Err(Stop::Fail(fail)) => return Err(fail),
            Err(Stop::Bad(msg, at, path)) => {
                let before = &text[..at];
                let line = before.matches('\n').count() + 1;
                let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
                let path: String = path.iter().rev().map(String::as_str).collect();
                let path = path.strip_prefix('.').unwrap_or(&path);
                let sep = if path.is_empty() { "" } else { ": " };
                (
                    ERR,
                    Value::str(format!("{path}{sep}{msg} (line {line}, column {column})")),
                )
            }
        };
        Ok(Value::Enum(RESULT, variant as u16, Some(share(vec![v]))))
    }

    fn read(&mut self, r: &mut Reader, shape: u32, span: Span) -> R<Value> {
        let prog = self.prog;
        r.peek();
        let start = r.at;
        Ok(match &prog.shapes[shape as usize] {
            Shape::Unit if r.eat_word("null") => Value::Unit,
            Shape::Unit => return r.expected("`null`"),
            Shape::Bool if r.eat_word("true") => Value::Bool(true),
            Shape::Bool if r.eat_word("false") => Value::Bool(false),
            Shape::Bool => return r.expected("`true` or `false`"),
            Shape::Int(t) => {
                let n = r.number()?;
                match whole(n, *t) {
                    Some(v) => v,
                    None if n.contains(['.', 'e', 'E']) => {
                        return bad(start, format!("expected a whole number, found {n}"));
                    }
                    None => return bad(start, format!("{n} does not fit in `{}`", t.name())),
                }
            }
            Shape::F32 => match r.number()?.parse::<f32>() {
                Ok(f) if f.is_finite() => Value::F32(f),
                _ => return bad(start, "this number does not fit in `f32`"),
            },
            Shape::F64 => match r.number()?.parse::<f64>() {
                Ok(f) if f.is_finite() => Value::F64(f),
                _ => return bad(start, "this number does not fit in `float`"),
            },
            Shape::Str => Value::str(r.string()?),
            Shape::Secret => Value::Secret(r.string()?.into()),
            Shape::JsonValue => self.read_value(r, span)?,
            shape @ (Shape::Char | Shape::Bin | Shape::Uuid | Shape::Dur | Shape::Instant) => {
                let s = r.string()?;
                self.read_text(shape, s, start, span)?
            }
            Shape::Option(_) if r.eat_word("null") => builtins::option(None),
            Shape::Option(s) => builtins::option(Some(self.read(r, *s, span)?)),
            Shape::Arr(s) => {
                let mut items = Value::arr(vec![]);
                r.array(|r, i| {
                    items.push(self.read(r, *s, span).map_err(|e| e.inside(|| format!("[{i}]")))?);
                    Ok(())
                })?;
                items
            }
            Shape::Tuple(parts) => Value::Tuple(share(self.read_parts(r, parts, span)?)),
            Shape::Map(k, v) => {
                let mut m = OrdMap::default();
                r.object(|r, key, at| {
                    let step = format!("[{key:?}]");
                    let k = self.read_text(&prog.shapes[*k as usize], key, at, span)?;
                    let v = self.read(r, *v, span).map_err(|e| e.inside(|| step))?;
                    m.insert(k, v);
                    builtins::check_depth(span).map_err(Stop::Fail)?;
                    Ok(())
                })?;
                Value::Map(share(m))
            }
            Shape::Struct(id, shapes) => {
                let fields = self.read_fields(r, &prog.adts[*id as usize].keys, shapes, &[], span)?;
                Value::Struct(*id, share(fields))
            }
            shape @ Shape::Enum(id, variants) => {
                if r.peek() == b'"' {
                    let s = r.string()?;
                    return self.read_text(shape, s, start, span);
                }
                let keys = &prog.adts[*id as usize].keys;
                let mut value = None;
                r.object(|r, key, at| {
                    let Some(i) = find(keys, &key) else {
                        return bad(at, format!("expected {}, found {key:?}", one_of(keys)));
                    };
                    if value.is_some() {
                        return bad(at, "expected one variant, found another one");
                    }
                    let (shapes, make) = &variants[i];
                    let named = &prog.adts[*id as usize].fields[i];
                    let read = match &shapes[..] {
                        [] => return bad(at, format!("`{key}` has no value, so it is written as \"{key}\"")),
                        _ if !named.keys.is_empty() => self.read_fields(r, &named.keys, shapes, &named.optional, span),
                        [one] => self.read(r, *one, span).map(|v| vec![v]),
                        parts => self.read_parts(r, parts, span),
                    };
                    let read = read.map_err(|e| e.inside(|| format!(".{key}")))?;
                    value = Some(match make {
                        Some(make) => self.call_with(*make, &read, span).map_err(Stop::Fail)?,
                        None => Value::Enum(*id, i as u16, Some(share(read))),
                    });
                    Ok(())
                })?;
                match value {
                    Some(v) => v,
                    None => return bad(start, format!("expected {}, found an empty object", one_of(keys))),
                }
            }
            Shape::Valued(id, form) => {
                let value = self.read(r, *form, span)?;
                self.variant_for(*id, &value, start)?
            }
            Shape::As(form, decode) => {
                r.deeper(start)?;
                let form = self.read(r, *form, span)?;
                r.depth -= 1;
                self.own_decode(*decode, &form, start, span)?
            }
        })
    }

    /// Reads any JSON value into `Json.Value`.
    fn read_value(&mut self, r: &mut Reader, span: Span) -> R<Value> {
        let wrap = |tag: u16, v: Value| Value::Enum(JSON_VALUE, tag, Some(share(vec![v])));
        r.peek();
        let start = r.at;
        Ok(match r.peek() {
            b'"' => wrap(JSON_STR, Value::str(r.string()?)),
            b'[' => {
                let mut items = Value::arr(vec![]);
                r.array(|r, i| {
                    items.push(self.read_value(r, span).map_err(|e| e.inside(|| format!("[{i}]")))?);
                    Ok(())
                })?;
                wrap(JSON_ARR, items)
            }
            b'{' => {
                let mut m = OrdMap::default();
                r.object(|r, key, _| {
                    let step = format!("[{key:?}]");
                    let v = self.read_value(r, span).map_err(|e| e.inside(|| step))?;
                    m.insert(Value::str(key), v);
                    builtins::check_depth(span).map_err(Stop::Fail)?;
                    Ok(())
                })?;
                wrap(JSON_OBJ, Value::Map(share(m)))
            }
            b'-' | b'0'..=b'9' => {
                let n = r.number()?;
                if let Some(v) = whole(n, IntTy::Int) {
                    wrap(JSON_INT, v)
                } else {
                    match n.parse::<f64>() {
                        Ok(f) if f.is_finite() => wrap(JSON_FLOAT, Value::F64(f)),
                        _ => return bad(start, "this number does not fit in `float`"),
                    }
                }
            }
            _ if r.eat_word("true") => wrap(JSON_BOOL, Value::Bool(true)),
            _ if r.eat_word("false") => wrap(JSON_BOOL, Value::Bool(false)),
            _ if r.eat_word("null") => Value::Enum(JSON_VALUE, JSON_NULL, None),
            _ => return r.expected("a value"),
        })
    }

    /// Reads an object with these keys. A missing field that is `optional` is `nothing`, for the function
    /// that gives it its default.
    fn read_fields(
        &mut self,
        r: &mut Reader,
        keys: &[Option<String>],
        shapes: &[u32],
        optional: &[bool],
        span: Span,
    ) -> R<Vec<Value>> {
        r.peek();
        let start = r.at;
        let mut fields: Vec<Option<Value>> = vec![None; keys.len()];
        r.object(|r, key, _| {
            let Some(i) = find(keys, &key) else {
                return r.skip();
            };
            let v = self.read(r, shapes[i], span);
            fields[i] = Some(v.map_err(|e| e.inside(|| format!(".{key}")))?);
            Ok(())
        })?;
        let mut out = Vec::with_capacity(fields.len());
        for (i, f) in fields.into_iter().enumerate() {
            out.push(match (f, &keys[i], &self.prog.shapes[shapes[i] as usize]) {
                (Some(v), ..) => v,
                _ if optional.get(i) == Some(&true) => Value::Missing,
                (None, None, _) | (None, _, Shape::Option(_)) => builtins::option(None),
                (None, Some(key), _) => return bad(start, format!("the field `{key}` is missing")),
            });
        }
        Ok(out)
    }

    /// Reads an array that must have one item for each shape.
    fn read_parts(&mut self, r: &mut Reader, parts: &[u32], span: Span) -> R<Vec<Value>> {
        r.peek();
        let (start, mut out) = (r.at, Vec::new());
        r.array(|r, i| {
            let Some(shape) = parts.get(i) else {
                r.peek();
                return bad(r.at, format!("expected {} items, found more", parts.len()));
            };
            out.push(self.read(r, *shape, span).map_err(|e| e.inside(|| format!("[{i}]")))?);
            Ok(())
        })?;
        if out.len() < parts.len() {
            return bad(start, format!("expected {} items, found {}", parts.len(), out.len()));
        }
        Ok(out)
    }

    /// Makes a value out of plain text, such as a part of an address. An `Err` says what is wrong
    /// with the text.
    pub fn read_plain(&mut self, s: String, shape: u32, span: Span) -> Result<Result<Value, String>, Fail> {
        match self.read_text(&self.prog.shapes[shape as usize], s, 0, span) {
            Ok(v) => Ok(Ok(v)),
            Err(Stop::Bad(msg, ..)) => Ok(Err(msg)),
            Err(Stop::Fail(fail)) => Err(fail),
        }
    }

    /// Makes a value out of a string or the key of an object.
    fn read_text(&mut self, shape: &Shape, s: String, at: usize, span: Span) -> R<Value> {
        let found = |what: &str| bad(at, format!("expected {what}, found {s:?}"));
        Ok(match shape {
            Shape::Char => match s.parse() {
                Ok(c) => Value::Char(c),
                _ => return found("one character"),
            },
            Shape::Bin => match STANDARD.decode(&s) {
                Ok(b) => Value::bin(b),
                Err(_) => return found("base64"),
            },
            Shape::Uuid => match uuid::parse(&s) {
                Some(u) => Value::Uuid(Rc::new(u)),
                None => return found("a uuid"),
            },
            Shape::Dur => match crate::time::parse_iso_duration(&s) {
                Ok(n) => Value::Dur(Rc::new(n)),
                Err(msg) => return bad(at, msg),
            },
            Shape::Instant => match crate::time::parse_instant(&s) {
                Ok(n) => Value::Instant(Rc::new(n)),
                Err(msg) => return bad(at, msg),
            },
            Shape::Bool => match s.parse() {
                Ok(b) => Value::Bool(b),
                _ => return found("`true` or `false`"),
            },
            Shape::Int(t) => match whole(&s, *t) {
                Some(v) => v,
                None => return found(&format!("a number that fits in `{}`", t.name())),
            },
            Shape::F32 => match s.parse::<f32>() {
                Ok(f) if f.is_finite() => Value::F32(f),
                _ => return found("a number that fits in `f32`"),
            },
            Shape::F64 => match s.parse::<f64>() {
                Ok(f) if f.is_finite() => Value::F64(f),
                _ => return found("a number that fits in `float`"),
            },
            Shape::Enum(id, variants) => {
                let keys = &self.prog.adts[*id as usize].keys;
                match find(keys, &s) {
                    Some(i) if variants[i].0.is_empty() => Value::Enum(*id, i as u16, None),
                    Some(_) => return bad(at, format!("`{s}` needs a value, as in {{\"{s}\": ..}}")),
                    None => return found(&one_of(keys)),
                }
            }
            Shape::Valued(id, form) => {
                let value = self.read_text(&self.prog.shapes[*form as usize], s, at, span)?;
                self.variant_for(*id, &value, at)?
            }
            Shape::As(form, decode) => {
                let form = self.read_text(&self.prog.shapes[*form as usize], s, at, span)?;
                self.own_decode(*decode, &form, at, span)?
            }
            _ => Value::str(s),
        })
    }

    /// The variant that stands for a value.
    fn variant_for(&self, id: u32, value: &Value, at: usize) -> R<Value> {
        let adt = &self.prog.adts[id as usize];
        let show = |v: &Value, plain| {
            let mut out = String::new();
            v.show(self.prog, plain, &mut out);
            out
        };
        adt.by_value.get(value).cloned().ok_or_else(|| {
            let all: Vec<_> = adt.values.iter().map(|v| Some(show(v, true))).collect();
            let msg = format!("expected {}, found {}", one_of(&all), show(value, false));
            Stop::Bad(msg, at, vec![])
        })
    }

    /// Calls the `decode` of a type.
    fn own_decode(&mut self, decode: u32, form: &Value, at: usize, span: Span) -> R<Value> {
        match self.call_with(decode, from_ref(form), span).map_err(Stop::Fail)? {
            Value::Enum(RESULT, variant, Some(v)) => match &v[0] {
                v if variant as u32 == OK => Ok(v.clone()),
                msg => bad(at, builtins::text(msg)),
            },
            _ => unreachable!("checked: `decode` gives a result"),
        }
    }
}

/// A number without a point or an exponent, if it fits.
fn whole(s: &str, t: IntTy) -> Option<Value> {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Value::int(t, t.join_parts(neg, digits.parse().ok()?)?))
}

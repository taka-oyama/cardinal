//! Turns source text into tokens.

use crate::source::{Diag, Span};
use crate::types::{IntTy, Ty, other_number_type};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// A number, and the type it ends in, as in `5u8`.
    Int(u128, Option<Ty>),
    Float(f64),
    /// A number and a unit of time, as in `250ms`, in nanoseconds.
    Duration(i128),
    /// A point in time, as in `@2026-12-27T12:00:00Z`, in nanoseconds since 1970.
    Instant(i128),
    /// A compiled-and-checked regex literal, as in `/\d+/i`.
    Regex(Rc<crate::regex::Regex>),
    Char(char),
    Str(Vec<StrPart>),
    /// A byte literal, as in `b"\x89PNG"`.
    Bin(Vec<u8>),
    Ident(String),
    /// `$name`.
    Var(String),
    /// A loop's label, with its `'`.
    Label(String),
    Kw(&'static str),
    Punct(&'static str),
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StrPart {
    Lit(String),
    /// The tokens of an interpolated expression, ending in `Eof`.
    Expr(Vec<Token>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
    /// Whether a newline separates this token from the one before it.
    pub nl: bool,
}

const KEYWORDS: &[&str] = &[
    "and", "as", "break", "const", "continue", "else", "enum", "false", "fn", "for", "if", "impl", "in", "is", "loop",
    "match", "not", "or", "return", "struct", "trait", "true", "try", "while", "yield",
];

// Longest first. `..`, `..=`, `->`, `&&` and `||` are only here to say what to write instead.
// `>>` is left out so that `arr<arr<int>>` closes both lists;
// the parser joins two adjacent `>` into a shift.
const PUNCTS: &[&str] = &[
    "...", "..<", "..=", "**=", "#[", ":=", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "<<", "**", "+=", "-=",
    "*=", "/=", "%=", "&=", "|=", "^=", "..", "+", "-", "*", "/", "%", "&", "|", "^", "!", "=", "<", ">", "(", ")",
    "[", "]", "{", "}", ",", ":", ".", "?", ";",
];

fn keyword(name: &str) -> Option<&'static str> {
    let first = name.as_bytes().first();
    let mut all = KEYWORDS.iter().filter(|k| k.as_bytes().first() == first);
    all.find(|k| **k == name).copied()
}

/// The one that a text starts with. Most of them begin with another character, which is quick to tell.
fn punct(text: &str) -> Option<&'static str> {
    let first = text.as_bytes().first();
    let mut all = PUNCTS.iter().filter(|p| p.as_bytes().first() == first);
    all.find(|p| text.starts_with(**p)).copied()
}

/// The units of time that a number can end in, and their nanoseconds. There are no days, as those of a
/// calendar are not always 24 hours long.
const UNITS: [(&str, u128); 6] = [
    ("ns", 1),
    ("us", 1_000),
    ("ms", 1_000_000),
    ("s", 1_000_000_000),
    ("m", 60_000_000_000),
    ("h", 3_600_000_000_000),
];

/// The nanoseconds in `number` of a unit, without any rounding. The error is a message and a help.
fn nanos(number: &str, unit: u128) -> Result<i128, (&'static str, &'static str)> {
    if number.contains('e') {
        return Err(("a duration has no exponent", "write all of its digits, as in `1_500ms`"));
    }
    let (whole, part) = number.split_once('.').unwrap_or((number, ""));
    let part = part.trim_end_matches('0');
    let too_fine = (
        "this is finer than a nanosecond",
        "a duration is a whole number of nanoseconds",
    );
    let too_long = ("this duration is too long", "its nanoseconds have to fit in 128 bits");
    // Even of an hour, no more decimals than these can be whole nanoseconds.
    if part.len() > 13 {
        return Err(too_fine);
    }
    let scale = 10u128.pow(part.len() as u32);
    let part = part.parse().unwrap_or(0) * unit;
    if !part.is_multiple_of(scale) {
        return Err(too_fine);
    }
    let whole = whole.parse::<u128>().ok().and_then(|n| n.checked_mul(unit));
    let all = whole.and_then(|n| n.checked_add(part / scale));
    all.and_then(|n| n.try_into().ok()).ok_or(too_long)
}

/// What to write instead of something that is no unit of time, if it was meant as one.
fn unit_help(name: &str) -> Option<&'static str> {
    let more = UNITS.iter().any(|(unit, _)| {
        let after = name.strip_prefix(unit);
        after.is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    });
    if more {
        return Some("a duration has one unit; add others with `+`, as in `1h + 30m`");
    }
    Some(match name.to_lowercase().as_str() {
        // Both signs that look like this.
        "\u{b5}s" | "\u{3bc}s" => "microseconds are written as in `5us`",
        "min" | "mins" | "minute" | "minutes" => "minutes are written as in `5m`",
        "d" | "day" | "days" => "a day is not always 24 hours long; write `24h` for one that is",
        "hr" | "hrs" | "hour" | "hours" => "hours are written as in `5h`",
        "sec" | "secs" | "second" | "seconds" => "seconds are written as in `5s`",
        "msec" | "millis" | "millisecond" | "milliseconds" => "milliseconds are written as in `5ms`",
        "usec" | "micros" | "microsecond" | "microseconds" => "microseconds are written as in `5us`",
        "nsec" | "nanos" | "nanosecond" | "nanoseconds" => "nanoseconds are written as in `5ns`",
        _ => return None,
    })
}

/// Whether `/` at the cursor begins a regex literal rather than dividing the value before it.
fn can_start_regex(prev: Option<&Token>, nl: bool, parens: i32) -> bool {
    if nl && parens == 0 {
        return true;
    }
    let Some(prev) = prev else {
        return true;
    };
    match &prev.tok {
        Tok::Kw(k) => !matches!(*k, "true" | "false"),
        Tok::Punct(p) => match *p {
            ")" | "]" => false,
            "}" => nl,
            _ => true,
        },
        Tok::Label(_) => true,
        _ => false,
    }
}

/// Whether a date can start here, whose year may have a sign.
fn starts_time(text: &str) -> bool {
    text.trim_start_matches(['+', '-'])
        .starts_with(|c: char| c.is_ascii_digit())
}

/// The literal for a time with any offset, as in `@2026-12-27 12:00Z` for `2026-12-27 21:00+09:00`.
fn in_utc(text: &str) -> Option<String> {
    let nanos = crate::time::parse_instant(text).ok()?;
    if text.ends_with('Z') {
        return Some(format!("@{text}"));
    }
    let mut utc = String::from("@");
    crate::time::show_instant(nanos, &mut utc);
    if text.contains(' ') {
        utc = utc.replace('T', " ");
    }
    // Offsets are whole minutes, so seconds that were left out are still 0.
    let minutes = text.find(':')? + 3;
    if text.as_bytes().get(minutes) != Some(&b':') {
        utc = utc.replace(":00Z", "Z");
    }
    Some(utc)
}

/// Lexes only a leading `mod a.b` line, ignoring the rest of the file.
pub fn module_header(text: &str) -> Result<Option<Vec<Token>>, Diag> {
    let mut lx = Lexer {
        text,
        pos: 0,
        base: 0,
        code: None,
        regexes: HashMap::new(),
        comments: Vec::new(),
    };
    let nl = lx.skip_space()?;
    let start = lx.pos;
    if !lx.peek().is_some_and(|c| c.is_alphabetic() || c == '_') {
        return Ok(None);
    }
    if lx.ident() != "mod" {
        return Ok(None);
    }
    let mut out = vec![Token {
        tok: Tok::Ident("mod".into()),
        span: lx.span(start),
        nl,
    }];
    loop {
        let nl = lx.skip_space()?;
        if nl {
            break;
        }
        let start = lx.pos;
        match lx.peek() {
            Some('.') => {
                lx.pos += 1;
                out.push(Token {
                    tok: Tok::Punct("."),
                    span: lx.span(start),
                    nl,
                });
            }
            Some(';') => {
                lx.pos += 1;
                out.push(Token {
                    tok: Tok::Punct(";"),
                    span: lx.span(start),
                    nl,
                });
                break;
            }
            Some(c) if c.is_alphabetic() || c == '_' => {
                let name = lx.ident();
                let tok = match keyword(&name) {
                    Some(k) => Tok::Kw(k),
                    None => Tok::Ident(name),
                };
                out.push(Token {
                    tok,
                    span: lx.span(start),
                    nl,
                });
            }
            _ => break,
        }
    }
    out.push(Token {
        tok: Tok::Eof,
        span: lx.span(lx.pos),
        nl: true,
    });
    Ok(Some(out))
}

pub fn lex(text: &str, base: u32) -> Result<Vec<Token>, Diag> {
    lex_with_comments(text, base).map(|(toks, _)| toks)
}

/// Also gives where the comments are, in their order, with those in the code of strings.
pub fn lex_with_comments(text: &str, base: u32) -> Result<(Vec<Token>, Vec<Span>), Diag> {
    let mut lx = Lexer {
        text,
        pos: 0,
        base,
        code: None,
        regexes: HashMap::new(),
        comments: Vec::new(),
    };
    let toks = lx.tokens(0)?;
    Ok((toks, lx.comments))
}

struct Lexer<'a> {
    text: &'a str,
    pos: usize,
    base: u32,
    /// Where the innermost code in a string starts, and how many braces close it.
    code: Option<(Span, usize)>,
    /// Regex literals already compiled in this file, keyed by `(pattern, flags)`.
    regexes: HashMap<(String, u8), Rc<crate::regex::Regex>>,
    /// Where the comments are, for the formatter.
    comments: Vec<Span>,
}

impl Lexer<'_> {
    fn rest(&self) -> &str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn span(&self, start: usize) -> Span {
        Span {
            start: self.base + start as u32,
            end: self.base + self.pos as u32,
        }
    }

    fn take_while(&mut self, f: impl Fn(char) -> bool) -> String {
        let rest = self.rest();
        let len = rest.find(|c| !f(c)).unwrap_or(rest.len());
        let s = rest[..len].to_string();
        self.pos += len;
        s
    }

    /// Skips whitespace and comments. Gives whether a newline was passed.
    fn skip_space(&mut self) -> Result<bool, Diag> {
        let mut nl = false;
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    nl |= c == '\n';
                    self.pos += c.len_utf8();
                }
                Some('/') if self.rest().starts_with("//") => {
                    let start = self.pos;
                    self.pos += self.rest().find('\n').unwrap_or(self.rest().len());
                    self.comments.push(self.span(start));
                }
                Some('/') if self.rest().starts_with("/*") => {
                    let start = self.pos;
                    nl |= self.block_comment()?;
                    self.comments.push(self.span(start));
                }
                _ => return Ok(nl),
            }
        }
    }

    /// Lexes to the end of the text, or in a string to the `close` braces that end the code.
    fn tokens(&mut self, close: usize) -> Result<Vec<Token>, Diag> {
        let mut out = Vec::new();
        let mut depth = 0;
        let mut parens = 0i32;
        let nested = close > 0;
        let outer = self.code;
        if nested {
            self.code = Some((self.span(self.pos - close), close));
        }
        loop {
            let nl = self.skip_space()?;
            let start = self.pos;
            let Some(c) = self.peek() else {
                if nested {
                    return Err(self.unclosed(self.span(start)));
                }
                out.push(Token {
                    tok: Tok::Eof,
                    span: self.span(start),
                    nl: true,
                });
                return Ok(out);
            };
            let tok = if c.is_ascii_digit() {
                match out.last().map(|t| &t.tok) {
                    Some(Tok::Punct(".")) => self.part()?,
                    _ => self.number()?,
                }
            } else if matches!(c, '$' | '"' | '`')
                && let Some(text) = self.text()?
            {
                Tok::Str(text)
            } else if c == '$' {
                self.pos += 1;
                let name = self.ident();
                if !name.is_empty() {
                    Tok::Var(name)
                } else if self.peek() == Some('(') {
                    // `fn(&$(int, str))` takes a tuple by reference.
                    Tok::Punct("$")
                } else {
                    return Err(Diag::new(self.span(start), "expected a variable name after `$`"));
                }
            } else if c == '\'' {
                self.char_or_label()?
            } else if c == '@' && starts_time(&self.rest()[1..]) {
                self.instant()?
            } else if c == '#' && starts_time(&self.rest()[1..]) {
                return Err(self.old_instant());
            } else if c == '/' && can_start_regex(out.last(), nl, parens) {
                self.regex()?
            } else if self.rest().starts_with("b\"") {
                self.byte_lit()?
            } else if self.rest().starts_with("h\"") {
                self.hex_lit()?
            } else if c.is_alphabetic() || c == '_' {
                let name = self.ident();
                match keyword(&name) {
                    Some(k) => Tok::Kw(k),
                    None => Tok::Ident(name),
                }
            } else if self.rest().starts_with("*/")
                && !self.rest().starts_with("*/*")
                && !self.rest().starts_with("*//")
            {
                self.pos += 2;
                return Err(Diag::new(self.span(start), "this `*/` closes no comment")
                    .help("a comment ends at the `*/` that matches its `/*`"));
            } else if self.rest().starts_with("::") {
                self.pos += 2;
                return Err(Diag::new(self.span(start), "there is no `::`")
                    .help("write `.`, as in `Shape.circle(2.0)` and `use shop.cart`"));
            } else if let Some(p) = punct(self.rest()) {
                if nested && p == "}" && depth == 0 {
                    out.push(Token {
                        tok: Tok::Eof,
                        span: self.span(start),
                        nl: true,
                    });
                    let braces = "}".repeat(close);
                    if !self.rest().starts_with(&braces) {
                        self.pos += 1;
                        return Err(
                            Diag::new(self.span(start), format!("the code must end with `{braces}`"))
                                .help("a string's code has as many braces as the string has `$` in front"),
                        );
                    }
                    self.pos += close;
                    self.code = outer;
                    return Ok(out);
                }
                depth += (p == "{") as i32 - (p == "}") as i32;
                parens = (parens + matches!(p, "(" | "[") as i32 - matches!(p, ")" | "]") as i32).max(0);
                self.pos += p.len();
                Tok::Punct(p)
            } else {
                self.pos += c.len_utf8();
                return Err(Diag::new(self.span(start), format!("unexpected character `{c}`")));
            };
            out.push(Token {
                tok,
                span: self.span(start),
                nl,
            });
        }
    }

    /// `@2026-12-27T12:00:00Z` or `@2026-12-27 12:00Z`.
    fn instant(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        let text = self.text;
        let text = &text[start + 1..];
        let mut rest = text.as_bytes();
        if crate::time::written_date_time(&mut rest, true).is_none() {
            self.pos += 1;
            self.skip_word();
            return Err(
                Diag::new(self.span(start), "expected a date and a time in UTC after `@`")
                    .help("write it as in `@2026-12-27 12:00Z`"),
            );
        }
        let (local, zone) = text.split_at(text.len() - rest.len());
        self.pos += 1 + local.len();
        if zone.starts_with('Z') && !zone[1..].starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            self.pos += 1;
            return match crate::time::parse_instant(&text[..local.len() + 1]) {
                Ok(nanos) => Ok(Tok::Instant(nanos)),
                Err(msg) => Err(Diag::new(self.span(start), msg)),
            };
        }
        self.skip_word();
        let help = match in_utc(&self.text[start + 1..self.pos]) {
            Some(utc) => format!("write `{utc}`"),
            None => format!("write `@{local}Z` if it is in UTC"),
        };
        Err(Diag::new(self.span(start), "an instant must end with `Z`, for UTC").help(help))
    }

    /// The error for `#2026-12-27 12:00Z#`, as an instant was written before.
    fn old_instant(&mut self) -> Diag {
        let start = self.pos;
        let line = self.rest()[1..].lines().next().unwrap_or("");
        let (len, new) = match line.split_once('#') {
            Some((text, _)) => (text.len() + 2, in_utc(text)),
            None => (1, None),
        };
        self.pos += len;
        Diag::new(self.span(start), "an instant starts with `@`, and has no `#`").help(match new {
            Some(new) => format!("write `{new}`"),
            None => "write it as in `@2026-12-27 12:00Z`".into(),
        })
    }

    /// Goes past what looks like the rest of a time or of a name.
    fn skip_word(&mut self) {
        let rest = self.rest();
        let end = rest.find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '+' | '-' | ':'));
        self.pos += end.unwrap_or(rest.len());
    }

    /// `/pattern/flags`, validated at compile time.
    fn regex(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 1;
        let mut pattern = String::new();
        let mut in_class = false;
        let mut closed = false;
        while let Some(c) = self.peek() {
            if c == '\n' {
                break;
            }
            if c == '\\' {
                self.pos += 1;
                match self.peek() {
                    Some('\n') | None => break,
                    Some('/') => {
                        pattern.push('/');
                        self.pos += 1;
                    }
                    Some(next) => {
                        pattern.push('\\');
                        pattern.push(next);
                        self.pos += next.len_utf8();
                    }
                }
                continue;
            }
            if c == '[' && !in_class {
                in_class = true;
                pattern.push(c);
                self.pos += 1;
                continue;
            }
            if c == ']' && in_class {
                in_class = false;
                pattern.push(c);
                self.pos += 1;
                continue;
            }
            if c == '/' && !in_class {
                self.pos += 1;
                closed = true;
                break;
            }
            pattern.push(c);
            self.pos += c.len_utf8();
        }
        if !closed {
            return Err(Diag::new(self.span(start), "unclosed regex literal").help("close it with `/`, as in `/\\d+/`"));
        }
        let mut flags = 0u8;
        while let Some(c) = self.peek().filter(|c| c.is_ascii_alphabetic()) {
            let fstart = self.pos;
            self.pos += 1;
            let bit = match c {
                'i' => crate::regex::FLAG_I,
                'm' => crate::regex::FLAG_M,
                's' => crate::regex::FLAG_S,
                'x' => crate::regex::FLAG_X,
                'g' => {
                    return Err(Diag::new(self.span(fstart), "regexes do not have a `g` flag")
                        .help("use `find_all` or `replace` to match all occurrences"));
                }
                _ => {
                    return Err(Diag::new(self.span(fstart), format!("unknown regex flag `{c}`"))
                        .help("valid flags are `i`, `m`, `s` and `x`"));
                }
            };
            if flags & bit != 0 {
                return Err(Diag::new(self.span(fstart), format!("duplicate regex flag `{c}`")));
            }
            flags |= bit;
        }
        let re = match self.regexes.entry((pattern, flags)) {
            Entry::Occupied(e) => Rc::clone(e.get()),
            Entry::Vacant(e) => {
                let compiled = match crate::regex::compile(&e.key().0, e.key().1) {
                    Ok(re) => Rc::new(re),
                    Err(msg) => return Err(Diag::new(self.span(start), msg)),
                };
                Rc::clone(e.insert(compiled))
            }
        };
        Ok(Tok::Regex(re))
    }

    /// Skips a `/* */` comment, which can hold others. Gives whether it spans lines.
    fn block_comment(&mut self) -> Result<bool, Diag> {
        let start = self.pos;
        self.pos += 2;
        let open = self.span(start);
        let (mut depth, mut nested) = (1, false);
        while depth > 0 {
            let rest = self.rest();
            if rest.starts_with("/*") {
                depth += 1;
                nested = true;
                self.pos += 2;
            } else if rest.starts_with("*/") {
                depth -= 1;
                self.pos += 2;
            } else if let Some(c) = rest.chars().next() {
                self.pos += c.len_utf8();
            } else {
                let d = Diag::new(open, "this comment is never closed");
                return Err(if nested {
                    d.help("a comment can hold others, so each `/*` needs its own `*/`")
                } else {
                    d.help("close it with `*/`")
                });
            }
        }
        Ok(self.text[start..self.pos].contains('\n'))
    }

    fn ident(&mut self) -> String {
        if self.peek().is_some_and(|c| c.is_ascii_digit()) {
            return String::new();
        }
        self.take_while(|c| c.is_alphanumeric() || c == '_')
    }

    fn number(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
            if self.rest().starts_with(prefix) {
                self.pos += 2;
                // No digit is an `i` or a `u`, so a type starts there.
                let digits = self.take_while(|c| (c.is_alphanumeric() || c == '_') && c != 'i' && c != 'u');
                let n = u128::from_str_radix(&digits.replace('_', ""), radix)
                    .map_err(|_| Diag::new(self.span(start), "invalid number"))?;
                return Ok(Tok::Int(n, self.suffix(false)?));
            }
        }
        let mut s = self.take_while(|c| c.is_ascii_digit() || c == '_');
        let mut float = false;
        let mut ahead = self.rest().chars();
        if ahead.next() == Some('.') && ahead.next().is_some_and(|c| c.is_ascii_digit()) {
            float = true;
            self.pos += 1;
            s.push('.');
            s += &self.take_while(|c| c.is_ascii_digit() || c == '_');
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let mut exp = self.rest().chars().skip(1);
            let next = exp.next();
            let has_digits = match next {
                Some('+' | '-') => exp.next().is_some_and(|c| c.is_ascii_digit()),
                Some(c) => c.is_ascii_digit(),
                None => false,
            };
            if has_digits {
                float = true;
                self.pos += 1;
                s.push('e');
                if let Some(c @ ('+' | '-')) = self.peek() {
                    self.pos += 1;
                    s.push(c);
                }
                s += &self.take_while(|c| c.is_ascii_digit() || c == '_');
            }
        }
        let digits = self.span(start);
        let s = s.replace('_', "");
        if let Some(unit) = self.unit() {
            let made = nanos(&s, unit).map(Tok::Duration);
            return made.map_err(|(msg, help)| Diag::new(self.span(start), msg).help(help));
        }
        let ty = self.suffix(float)?;
        let tok = if float || ty == Some(Ty::F64) {
            s.parse().ok().map(Tok::Float)
        } else {
            s.parse().ok().map(|n| Tok::Int(n, ty))
        };
        tok.ok_or_else(|| Diag::new(digits, "invalid number"))
    }

    /// The unit of time at the end of a number, as in `250ms`, in nanoseconds.
    fn unit(&mut self) -> Option<u128> {
        let start = self.pos;
        let name = self.take_while(|c| c.is_alphanumeric() || c == '_');
        let unit = UNITS.iter().find(|(unit, _)| *unit == name);
        if unit.is_none() {
            self.pos = start;
        }
        unit.map(|(_, nanos)| *nanos)
    }

    /// The type at the end of a number, as in `5float`.
    fn suffix(&mut self, float: bool) -> Result<Option<Ty>, Diag> {
        let start = self.pos;
        let name = self.take_while(|c| c.is_alphanumeric() || c == '_');
        match name.as_str() {
            "" => Ok(None),
            "float" => Ok(Some(Ty::F64)),
            "int" if float => Err(Diag::new(self.span(start), "a decimal number cannot be `int`")),
            "int" => Ok(Some(Ty::Int(IntTy::Int))),
            _ => {
                let d = match unit_help(&name) {
                    Some(help) => Diag::new(self.span(start), format!("`{name}` is not a unit of time")).help(help),
                    None if other_number_type(&name) == Some("int") => {
                        Diag::new(self.span(start), format!("`{name}` is not a number type"))
                            .help("remove it, as a whole number is an `int`")
                    }
                    None if other_number_type(&name) == Some("float") => {
                        Diag::new(self.span(start), format!("`{name}` is not a number type"))
                            .help("write `float`, or nothing after a number with a point")
                    }
                    None => Diag::new(self.span(start), format!("`{name}` is not a number type"))
                        .help("a number can end in its type, as in `5float`, or in a unit of time, as in `250ms`"),
                };
                Err(d)
            }
        }
    }

    /// A `char` such as `'a'`, or a loop's label such as `'outer`.
    fn char_or_label(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 1;
        let mut ahead = self.rest().chars();
        match (ahead.next(), ahead.next()) {
            (Some('\\'), _) => {
                let at = self.pos;
                self.pos += 1;
                let c = self.escape(at)?;
                if self.peek() == Some('\'') {
                    self.pos += 1;
                    return Ok(Tok::Char(c));
                }
            }
            (Some('\''), Some('\'')) => {
                self.pos += 2;
                return Err(Diag::new(self.span(start), "this `'` needs a `\\` in front").help("write `'\\''`"));
            }
            (Some(c), Some('\'')) if c != '\n' => {
                self.pos += c.len_utf8() + 1;
                return Ok(Tok::Char(c));
            }
            _ => {
                let name = self.ident();
                let end = self.pos;
                // Some characters, such as an `e` with a separate accent, take several `char`s.
                self.take_while(|c| c.is_alphanumeric() || !c.is_ascii());
                if !name.is_empty() && self.peek() != Some('\'') {
                    self.pos = end;
                    return Ok(Tok::Label(format!("'{name}")));
                }
            }
        }
        Err(Diag::new(self.span(start), "a `char` holds one character")
            .help("a string is written in double quotes, and a loop's label as `'outer: loop { .. }`"))
    }

    /// The number of a tuple's part. In `$t.0.1` the `0.1` is not a decimal number.
    fn part(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        let digits = self.take_while(|c| c.is_ascii_digit());
        digits
            .parse()
            .ok()
            .filter(|n: &u128| n.to_string() == digits)
            .map(|n| Tok::Int(n, None))
            .ok_or_else(|| Diag::new(self.span(start), "invalid number"))
    }

    /// A string, if one starts here. Each `$` in front is one brace needed around code in it.
    fn text(&mut self) -> Result<Option<Vec<StrPart>>, Diag> {
        let start = self.pos;
        let code = self.rest().bytes().take_while(|b| *b == b'$').count();
        self.pos += code;
        for quote in ["\"\"\"", "```", "\"", "`"] {
            if self.rest().starts_with(quote) {
                self.pos += quote.len();
                let kind = Kind {
                    quote,
                    literal: quote.starts_with('`'),
                    code,
                };
                let open = self.span(start);
                return Ok(Some(if quote.len() == 1 {
                    self.line(kind, open)?
                } else {
                    self.lines(kind, open)?
                }));
            }
        }
        self.pos = start;
        Ok(None)
    }

    /// The rest of a string on one line.
    fn line(&mut self, kind: Kind, open: Span) -> Result<Vec<StrPart>, Diag> {
        let mut text = Text::default();
        loop {
            match self.peek() {
                Some(c) if kind.quote.starts_with(c) => break,
                None | Some('\n') => {
                    let lines = if kind.literal { "```" } else { "`\"\"\"`" };
                    if self.code.is_some() {
                        // This is more likely the end of the string around the code.
                        return Err(self.unclosed(open));
                    }
                    return Err(Diag::new(open, "this string is not closed on its line")
                        .help(format!("text over several lines goes between {lines}")));
                }
                Some(_) => self.piece(&mut text, kind)?,
            }
        }
        self.pos += 1;
        Ok(text.finish())
    }

    /// The rest of a string over several lines. The whitespace before the closing quotes is removed from each line.
    fn lines(&mut self, kind: Kind, open: Span) -> Result<Vec<StrPart>, Diag> {
        let quote = kind.quote;
        // Backticks around backticks would be hard to read in a message.
        let (shown, one) = if kind.literal {
            ("```", "backtick")
        } else {
            ("`\"\"\"`", "`\"`")
        };
        self.take_while(|c| matches!(c, ' ' | '\t' | '\r'));
        let unclosed = self.unclosed(open);
        match self.peek() {
            Some('\n') => self.pos += 1,
            None => return Err(unclosed),
            Some(_) => {
                return Err(Diag::new(
                    self.next_span(),
                    format!("the text must start on the line after {shown}"),
                )
                .help(format!("text on one line needs only one {one} at each end")));
            }
        }
        // Each line's leading whitespace, where it is, and the rest.
        let mut lines: Vec<(String, Span, Text)> = Vec::new();
        let indent = loop {
            let at = self.pos;
            let space = self.take_while(|c| c == ' ' || c == '\t');
            if self.rest().starts_with(quote) {
                self.pos += quote.len();
                break space;
            }
            let span = Span {
                start: self.base + at as u32,
                end: self.next_span().end,
            };
            let mut text = Text::default();
            loop {
                match self.peek() {
                    None => return Err(unclosed),
                    Some('\n') => break,
                    Some('\r') if self.rest().starts_with("\r\n") => self.pos += 1,
                    Some(_) if self.rest().starts_with(quote) => {
                        let at = self.pos;
                        self.pos += quote.len();
                        return Err(
                            Diag::new(self.span(at), format!("the closing {shown} must be on its own line"))
                                .help("its indentation is removed from every line of the text"),
                        );
                    }
                    Some(_) => self.piece(&mut text, kind)?,
                }
            }
            self.pos += 1;
            lines.push((space, span, text));
        };
        let mut all = Text::default();
        for (i, (space, span, line)) in lines.into_iter().enumerate() {
            if i > 0 {
                all.lit.push('\n');
            }
            match space.strip_prefix(&indent) {
                Some(rest) => all.lit += rest,
                // An empty line needs no indentation.
                None if line.lit.is_empty() && line.parts.is_empty() => {}
                None => {
                    return Err(
                        Diag::new(span, format!("this line is indented less than the closing {shown}"))
                            .help(format!("start it with the same spaces or tabs as the closing {shown}")),
                    );
                }
            }
            for part in line.parts {
                match part {
                    StrPart::Lit(s) => all.lit += &s,
                    StrPart::Expr(toks) => all.expr(toks),
                }
            }
            all.lit += &line.lit;
        }
        Ok(all.finish())
    }

    /// The error for a string that never closes, or for the code around it.
    fn unclosed(&self, string: Span) -> Diag {
        match self.code {
            Some((open, close)) => {
                let braces = "}".repeat(close);
                Diag::new(open, format!("the code in this string is never closed with `{braces}`"))
            }
            None => Diag::new(string, "this string is never closed"),
        }
    }

    /// The span of the next character.
    fn next_span(&self) -> Span {
        let mut s = self.span(self.pos);
        s.end += self.peek().map_or(0, char::len_utf8) as u32;
        s
    }

    /// Reads a character, an escape or a piece of code into `text`.
    fn piece(&mut self, text: &mut Text, kind: Kind) -> Result<(), Diag> {
        let at = self.pos;
        let Some(c) = self.peek() else { return Ok(()) };
        if c == '{' && kind.code > 0 {
            let braces = self.take_while(|c| c == '{').len();
            if braces >= 2 * kind.code {
                return Err(
                    Diag::new(self.span(at), "there are too many braces here to tell text from code")
                        .help("put another `$` in front of the string, and one more brace around the code"),
                );
            }
            // The innermost braces open the code, and any others are text.
            if braces < kind.code {
                text.lit += &"{".repeat(braces);
            } else {
                text.lit += &"{".repeat(braces - kind.code);
                let toks = self.tokens(kind.code)?;
                text.expr(toks);
            }
            return Ok(());
        }
        self.pos += c.len_utf8();
        text.lit.push(if c == '\\' && !kind.literal {
            self.escape(at)?
        } else {
            c
        });
        Ok(())
    }

    /// The character for the escape whose `\` is at `at`.
    fn escape(&mut self, at: usize) -> Result<char, Diag> {
        let e = self.peek();
        self.pos += e.map_or(0, char::len_utf8);
        Ok(match e {
            Some('n') => '\n',
            Some('t') => '\t',
            Some('r') => '\r',
            Some('0') => '\0',
            Some(c @ ('\\' | '"' | '\'' | '{' | '}')) => c,
            Some('u') if self.peek() == Some('{') => {
                self.pos += 1;
                let hex = self.take_while(|c| c.is_ascii_hexdigit());
                let ch = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
                let closed = self.peek() == Some('}');
                match ch {
                    Some(ch) if closed => {
                        self.pos += 1;
                        ch
                    }
                    _ => return Err(Diag::new(self.span(at), "invalid Unicode escape")),
                }
            }
            _ => return Err(Diag::new(self.span(at), "unknown escape")),
        })
    }

    /// A byte literal, as in `b"hello"` or `b"\x89PNG"`.
    fn byte_lit(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 2;
        let open = self.span(start);
        let mut bytes = Vec::new();
        loop {
            match self.peek() {
                Some('"') => {
                    self.pos += 1;
                    return Ok(Tok::Bin(bytes));
                }
                None | Some('\n') => {
                    if self.code.is_some() {
                        return Err(self.unclosed(open));
                    }
                    return Err(Diag::new(open, "this byte literal is not closed on its line"));
                }
                Some('\\') => {
                    let at = self.pos;
                    self.pos += 1;
                    bytes.push(self.byte_escape(at)?);
                }
                Some(c) if c.is_ascii() => {
                    self.pos += 1;
                    bytes.push(c as u8);
                }
                Some(c) => {
                    let at = self.pos;
                    self.pos += c.len_utf8();
                    return Err(
                        Diag::new(self.span(at), "a byte literal can only contain ASCII characters")
                            .help("use `\\xNN` for raw bytes, or `\"...\".to_bin()` for UTF-8 text"),
                    );
                }
            }
        }
    }

    /// The byte for an escape in a byte literal whose `\` is at `at`.
    fn byte_escape(&mut self, at: usize) -> Result<u8, Diag> {
        let e = self.peek();
        self.pos += e.map_or(0, char::len_utf8);
        Ok(match e {
            Some('n') => b'\n',
            Some('t') => b'\t',
            Some('r') => b'\r',
            Some('0') => b'\0',
            Some('\\') => b'\\',
            Some('"') => b'"',
            Some('\'') => b'\'',
            Some('x') => {
                let rest = self.rest();
                if rest.len() >= 2 && rest.as_bytes()[..2].iter().all(u8::is_ascii_hexdigit) {
                    let byte = u8::from_str_radix(&rest[..2], 16).expect("two ASCII hex digits");
                    self.pos += 2;
                    byte
                } else {
                    let mut n = 0;
                    while n < 2 && self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                        self.pos += 1;
                        n += 1;
                    }
                    return Err(Diag::new(self.span(at), "invalid byte escape")
                        .help("write two hex digits after `\\x`, as in `\\x89`"));
                }
            }
            Some('u') => {
                return Err(
                    Diag::new(self.span(at), "Unicode escapes are not allowed in a byte literal")
                        .help("use `\\xNN` for raw bytes, or `\"...\".to_bin()` for UTF-8 text"),
                );
            }
            _ => return Err(Diag::new(self.span(at), "unknown escape")),
        })
    }

    /// A hex literal, as in `h"89504e47"` or `h"dead beef"`.
    fn hex_lit(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 2;
        let open = self.span(start);
        let mut bytes = Vec::new();
        let mut hi: Option<u8> = None;
        let mut digits = 0usize;
        loop {
            match self.peek() {
                Some('"') => {
                    self.pos += 1;
                    if hi.is_some() {
                        return Err(Diag::new(
                            self.span(start),
                            format!("a hex literal needs an even number of digits, found {digits}"),
                        ));
                    }
                    return Ok(Tok::Bin(bytes));
                }
                None | Some('\n') => {
                    if self.code.is_some() {
                        return Err(self.unclosed(open));
                    }
                    return Err(Diag::new(open, "this hex literal is not closed on its line"));
                }
                Some(' ' | '\t' | '_') => {
                    self.pos += 1;
                }
                Some(c) if c.is_ascii_hexdigit() => {
                    self.pos += 1;
                    let nibble = c.to_digit(16).expect("ASCII hex digit") as u8;
                    digits += 1;
                    match hi.take() {
                        Some(h) => bytes.push((h << 4) | nibble),
                        None => hi = Some(nibble),
                    }
                }
                Some(c) => {
                    let at = self.pos;
                    self.pos += c.len_utf8();
                    return Err(Diag::new(self.span(at), "expected a hex digit")
                        .help("a hex literal can only contain 0-9, a-f, A-F, spaces and `_`"));
                }
            }
        }
    }
}

/// How a string is written.
#[derive(Clone, Copy)]
struct Kind {
    quote: &'static str,
    /// It has no escapes.
    literal: bool,
    /// How many braces open and close code in it. With none, it has no code.
    code: usize,
}

/// A string being read.
#[derive(Default)]
struct Text {
    parts: Vec<StrPart>,
    /// The text since the last interpolation.
    lit: String,
}

impl Text {
    fn expr(&mut self, toks: Vec<Token>) {
        if !self.lit.is_empty() {
            self.parts.push(StrPart::Lit(std::mem::take(&mut self.lit)));
        }
        self.parts.push(StrPart::Expr(toks));
    }

    fn finish(mut self) -> Vec<StrPart> {
        if !self.lit.is_empty() || self.parts.is_empty() {
            self.parts.push(StrPart::Lit(self.lit));
        }
        self.parts
    }
}

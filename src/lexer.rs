//! Turns source text into tokens.

use crate::source::{Diag, Span};

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Int(u128),
    Float(f64),
    Str(Vec<StrPart>),
    Ident(String),
    /// `$name` or `@name`.
    Var {
        name: String,
        mutable: bool,
    },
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
    "and", "as", "break", "const", "continue", "else", "enum", "false", "fn", "for", "if", "impl", "in", "loop",
    "match", "not", "or", "return", "struct", "trait", "true", "try", "while", "yield",
];

// Longest first. `>>` is left out so that `arr<arr<i64>>` closes both lists;
// the parser joins two adjacent `>` into a shift.
const PUNCTS: &[&str] = &[
    "..=", "::", ":=", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "<<", "+=", "-=", "*=", "/=", "%=", "&=", "|=",
    "^=", "..", "+", "-", "*", "/", "%", "&", "|", "^", "!", "=", "<", ">", "(", ")", "[", "]", "{", "}", ",", ":",
    ".", "?", ";",
];

pub fn lex(text: &str, base: u32) -> Result<Vec<Token>, Diag> {
    let mut lx = Lexer { text, pos: 0, base };
    let toks = lx.tokens(false)?;
    Ok(toks)
}

struct Lexer<'a> {
    text: &'a str,
    pos: usize,
    base: u32,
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

    /// Lexes to the end of the text, or to the `}` that closes an interpolation.
    fn tokens(&mut self, nested: bool) -> Result<Vec<Token>, Diag> {
        let mut out = Vec::new();
        let mut depth = 0;
        let open = self.pos;
        loop {
            let mut nl = false;
            loop {
                match self.peek() {
                    Some(c) if c.is_whitespace() => {
                        nl |= c == '\n';
                        self.pos += c.len_utf8();
                    }
                    Some('/') if self.rest().starts_with("//") => {
                        self.take_while(|c| c != '\n');
                    }
                    _ => break,
                }
            }
            let start = self.pos;
            let Some(c) = self.peek() else {
                if nested {
                    self.pos = open + 1;
                    return Err(Diag::new(self.span(open), "this interpolation is never closed"));
                }
                out.push(Token {
                    tok: Tok::Eof,
                    span: self.span(start),
                    nl: true,
                });
                return Ok(out);
            };
            let tok = if c.is_ascii_digit() {
                self.number()?
            } else if c == '"' {
                self.string()?
            } else if c == '$' || c == '@' {
                self.pos += 1;
                let name = self.ident();
                if name.is_empty() {
                    return Err(Diag::new(
                        self.span(start),
                        format!("expected a variable name after `{c}`"),
                    ));
                }
                Tok::Var {
                    name,
                    mutable: c == '@',
                }
            } else if c == '\'' {
                self.pos += 1;
                let name = self.ident();
                if name.is_empty() || self.peek() == Some('\'') {
                    return Err(Diag::new(
                        self.span(start),
                        "`'` starts a loop's label, as in `'outer: loop { .. }`",
                    )
                    .help("a string is written in double quotes"));
                }
                Tok::Label(format!("'{name}"))
            } else if c.is_alphabetic() || c == '_' {
                let name = self.ident();
                match KEYWORDS.iter().find(|k| **k == name) {
                    Some(k) => Tok::Kw(k),
                    None => Tok::Ident(name),
                }
            } else if let Some(p) = PUNCTS.iter().find(|p| self.rest().starts_with(**p)) {
                if nested && *p == "}" && depth == 0 {
                    out.push(Token {
                        tok: Tok::Eof,
                        span: self.span(start),
                        nl: true,
                    });
                    self.pos += 1;
                    return Ok(out);
                }
                depth += (*p == "{") as i32 - (*p == "}") as i32;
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
                let digits = self.take_while(|c| c.is_alphanumeric() || c == '_').replace('_', "");
                return u128::from_str_radix(&digits, radix)
                    .map(Tok::Int)
                    .map_err(|_| Diag::new(self.span(start), "invalid number"));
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
            float = true;
            self.pos += 1;
            s.push('e');
            if let Some(c @ ('+' | '-')) = self.peek() {
                self.pos += 1;
                s.push(c);
            }
            s += &self.take_while(|c| c.is_ascii_digit());
        }
        let junk = self.take_while(|c| c.is_alphanumeric() || c == '_');
        let s = s.replace('_', "");
        let tok = if !junk.is_empty() {
            None
        } else if float {
            s.parse().ok().map(Tok::Float)
        } else {
            s.parse().ok().map(Tok::Int)
        };
        tok.ok_or_else(|| Diag::new(self.span(start), "invalid number"))
    }

    fn string(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 1;
        let mut parts = Vec::new();
        let mut lit = String::new();
        loop {
            let at = self.pos;
            let Some(c) = self.peek() else {
                self.pos = start + 1;
                return Err(Diag::new(self.span(start), "this string is never closed"));
            };
            self.pos += c.len_utf8();
            match c {
                '"' => break,
                '{' if matches!(self.peek(), Some('$' | '@')) => {
                    if !lit.is_empty() {
                        parts.push(StrPart::Lit(std::mem::take(&mut lit)));
                    }
                    parts.push(StrPart::Expr(self.tokens(true)?));
                }
                '\\' => {
                    let e = self.peek();
                    self.pos += e.map_or(0, char::len_utf8);
                    lit.push(match e {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('0') => '\0',
                        Some(c @ ('\\' | '"' | '{' | '}')) => c,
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
                    });
                }
                c => lit.push(c),
            }
        }
        if !lit.is_empty() || parts.is_empty() {
            parts.push(StrPart::Lit(lit));
        }
        Ok(Tok::Str(parts))
    }
}

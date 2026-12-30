//! Regular expressions backed by Rust's linear-time `regex` crate.

use ::regex::{Captures, NoExpand, Regex as Raw, RegexBuilder};
use std::cell::OnceCell;
use std::hash::{Hash, Hasher};

pub const FLAG_I: u8 = 1 << 0;
pub const FLAG_M: u8 = 1 << 1;
pub const FLAG_S: u8 = 1 << 2;
pub const FLAG_X: u8 = 1 << 3;

#[derive(Debug)]
pub struct Regex {
    raw: Raw,
    /// Lazily compiled `\A(?:pattern)\z` for `full_match?`.
    full: OnceCell<Raw>,
    pattern: String,
    flags: u8,
}

pub struct MatchData {
    pub text: String,
    pub start: u64,
    pub end: u64,
    pub groups: Vec<Option<String>>,
    pub named: Vec<(String, String)>,
}

impl PartialEq for Regex {
    fn eq(&self, other: &Self) -> bool {
        self.flags == other.flags && self.pattern == other.pattern
    }
}

impl Eq for Regex {}

impl Hash for Regex {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.flags.hash(state);
        self.pattern.hash(state);
    }
}

fn build(pattern: &str, flags: u8) -> Result<Raw, String> {
    RegexBuilder::new(pattern)
        .case_insensitive(flags & FLAG_I != 0)
        .multi_line(flags & FLAG_M != 0)
        .dot_matches_new_line(flags & FLAG_S != 0)
        .ignore_whitespace(flags & FLAG_X != 0)
        .build()
        .map_err(clean_error)
}

fn clean_error(err: ::regex::Error) -> String {
    match err {
        ::regex::Error::Syntax(s) => {
            // Pull out the most descriptive line from regex-syntax's formatted message.
            let line = s
                .lines()
                .rev()
                .find(|l| l.starts_with("error: "))
                .and_then(|l| l.strip_prefix("error: "))
                .unwrap_or(s.trim());
            format!("invalid regex: {line}")
        }
        ::regex::Error::CompiledTooBig(_) => "regex is too large to compile".into(),
        other => format!("invalid regex: {other}"),
    }
}

pub fn compile(pattern: &str, flags: u8) -> Result<Regex, String> {
    let raw = build(pattern, flags)?;
    Ok(Regex {
        raw,
        full: OnceCell::new(),
        pattern: pattern.to_string(),
        flags,
    })
}

pub fn escape(text: &str) -> String {
    ::regex::escape(text)
}

impl Regex {
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    pub fn show(&self) -> String {
        let mut out = String::with_capacity(self.pattern.len() + 6);
        out.push('/');
        let mut escaped = false;
        for c in self.pattern.chars() {
            if escaped {
                out.push(c);
                escaped = false;
            } else if c == '\\' {
                out.push(c);
                escaped = true;
            } else if c == '/' {
                out.push_str("\\/");
            } else {
                out.push(c);
            }
        }
        out.push('/');
        if self.flags & FLAG_I != 0 {
            out.push('i');
        }
        if self.flags & FLAG_M != 0 {
            out.push('m');
        }
        if self.flags & FLAG_S != 0 {
            out.push('s');
        }
        if self.flags & FLAG_X != 0 {
            out.push('x');
        }
        out
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.raw.is_match(text)
    }

    pub fn is_full_match(&self, text: &str) -> bool {
        let full = self.full.get_or_init(|| {
            // Preserve flags inside an anchored group; append a newline before `)` in case `x`
            // mode ends the pattern with a `# comment`.
            let wrapped = if self.flags & FLAG_X != 0 {
                format!(r"\A(?:{}\n)\z", self.pattern)
            } else {
                format!(r"\A(?:{})\z", self.pattern)
            };
            build(&wrapped, self.flags).expect("original pattern already compiled")
        });
        full.is_match(text)
    }

    fn capture_data(&self, caps: &Captures<'_>, start: u64, end: u64) -> MatchData {
        let text = caps.get(0).map_or("", |m| m.as_str()).to_string();
        let groups = caps.iter().map(|m| m.map(|m| m.as_str().to_string())).collect();
        let mut named = Vec::new();
        for name in self.raw.capture_names().flatten() {
            if let Some(m) = caps.name(name) {
                named.push((name.to_string(), m.as_str().to_string()));
            }
        }
        MatchData {
            text,
            start,
            end,
            groups,
            named,
        }
    }

    pub fn find(&self, text: &str) -> Option<MatchData> {
        if self.raw.captures_len() > 1 {
            let caps = self.raw.captures(text)?;
            let m = caps.get(0)?;
            let start = text[..m.start()].chars().count() as u64;
            let end = start + m.as_str().chars().count() as u64;
            Some(self.capture_data(&caps, start, end))
        } else {
            let m = self.raw.find(text)?;
            let start = text[..m.start()].chars().count() as u64;
            let end = start + m.as_str().chars().count() as u64;
            let matched = m.as_str().to_string();
            Some(MatchData {
                groups: vec![Some(matched.clone())],
                text: matched,
                start,
                end,
                named: vec![],
            })
        }
    }

    pub fn find_all(&self, text: &str) -> Vec<MatchData> {
        let mut out = Vec::new();
        let mut byte_pos = 0usize;
        let mut char_pos = 0u64;
        let mut advance = |target: usize| -> u64 {
            if target > byte_pos {
                char_pos += text[byte_pos..target].chars().count() as u64;
                byte_pos = target;
            }
            char_pos
        };
        if self.raw.captures_len() > 1 {
            for caps in self.raw.captures_iter(text) {
                let m = caps.get(0).expect("full match always exists");
                let start = advance(m.start());
                let end = advance(m.end());
                out.push(self.capture_data(&caps, start, end));
            }
        } else {
            for m in self.raw.find_iter(text) {
                let start = advance(m.start());
                let end = advance(m.end());
                let matched = m.as_str().to_string();
                out.push(MatchData {
                    groups: vec![Some(matched.clone())],
                    text: matched,
                    start,
                    end,
                    named: vec![],
                });
            }
        }
        out
    }

    pub fn split(&self, text: &str) -> Vec<String> {
        self.raw.split(text).map(str::to_string).collect()
    }

    pub fn replace_all(&self, text: &str, with: &str) -> String {
        self.raw.replace_all(text, NoExpand(with)).into_owned()
    }

    pub fn replace_first(&self, text: &str, with: &str) -> String {
        self.raw.replace(text, NoExpand(with)).into_owned()
    }
}

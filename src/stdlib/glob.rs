//! The patterns of `fs.glob`, such as `photos/**/*.{png,jpg}`.
//!
//! Each part between two `/` becomes a `Regex`, whose time does not explode for any pattern. All parts that
//! may fit in a folder are tried together, so none is read twice, however many `**` there are.

use ::regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// How deep `{` can be in each other. The parser calls itself for each.
const MAX_DEPTH: usize = 50;
/// How long a pattern can be, in bytes. No path is longer than 4096 in Linux.
const MAX_LEN: usize = 1 << 14;
/// Stands for the `.` at the start of a hidden name, so that only a `.` in the pattern fits. No name has it.
const HIDDEN: char = '\0';

#[derive(Debug)]
enum Part {
    /// A name without anything special. This also goes through `..` and into what cannot be listed.
    Name(String),
    Fits(Regex),
    /// Any number of folders. There is always a part after it.
    Folders,
}

#[derive(Debug)]
pub struct Glob {
    absolute: bool,
    parts: Vec<Part>,
    /// With a `/` at the end.
    only_folders: bool,
}

/// Reads one part.
struct Parser<'a> {
    part: &'a str,
    rest: std::iter::Peekable<std::str::Chars<'a>>,
    regex: String,
    /// The text that it stands for, as long as nothing is special.
    name: Option<String>,
}

fn add_char(regex: &mut String, c: char) {
    *regex += &format!("\\x{{{:x}}}", c as u32);
}

impl Parser<'_> {
    /// Reads up to the end, or in a `{` up to the `,` or `}`. `first` is whether a name can start here. Gives
    /// whether one still can afterwards, as nothing was read.
    fn run(&mut self, depth: usize, first: bool) -> Result<bool, String> {
        let mut first = first;
        while let Some(&c) = self.rest.peek() {
            if depth > 0 && (c == ',' || c == '}') {
                break;
            }
            self.rest.next();
            match c {
                '*' => {
                    self.name = None;
                    if self.rest.peek() == Some(&'*') {
                        return Err(format!(
                            "`**` must stand alone between two `/`, unlike in `{}`",
                            self.part
                        ));
                    }
                    self.regex += "[^\\x00]*";
                }
                '?' => {
                    self.name = None;
                    self.regex += "[^\\x00]";
                }
                '[' => self.class()?,
                '{' => {
                    self.name = None;
                    if depth == MAX_DEPTH {
                        return Err(format!("it has more than {MAX_DEPTH} `{{` in each other"));
                    }
                    self.regex += "(?:";
                    let mut still = false;
                    loop {
                        still |= self.run(depth + 1, first)?;
                        match self.rest.next() {
                            Some(',') => self.regex.push('|'),
                            Some(_) => break,
                            None => return Err(self.open('{', '}')),
                        }
                    }
                    self.regex.push(')');
                    first = still;
                    continue;
                }
                '.' if first => {
                    self.regex += &format!("[.\\x{{{:x}}}]", HIDDEN as u32);
                    self.name.iter_mut().for_each(|n| n.push(c));
                }
                c => {
                    add_char(&mut self.regex, c);
                    self.name.iter_mut().for_each(|n| n.push(c));
                }
            }
            first = false;
        }
        Ok(first)
    }

    fn open(&self, start: char, end: char) -> String {
        format!("a `{start}` in `{}` has no `{end}` before the next `/`", self.part)
    }

    /// What follows a `[`.
    fn class(&mut self) -> Result<(), String> {
        let not = self.rest.next_if_eq(&'!').is_some();
        if !not && self.rest.peek() == Some(&'^') {
            return Err(format!("write `[!` instead of `[^` in `{}`", self.part));
        }
        let mut chars = vec![];
        loop {
            match self.rest.next() {
                Some(']') if !chars.is_empty() => break,
                Some(c) => chars.push(c),
                None => return Err(self.open('[', ']')),
            }
        }
        if let ([c], false) = (&chars[..], not) {
            // As `escape_glob` makes them. The part stays a plain name.
            add_char(&mut self.regex, *c);
            self.name.iter_mut().for_each(|n| n.push(*c));
            return Ok(());
        }
        if chars.starts_with(&['[', ':']) {
            return Err(format!(
                "`[[:` in `{}` is not known, write a range such as `[a-z]`",
                self.part
            ));
        }
        self.name = None;
        self.regex += if not { "[^\\x00" } else { "[" };
        let mut rest = &chars[..];
        while let [from, more @ ..] = rest {
            add_char(&mut self.regex, *from);
            rest = more;
            if let ['-', to, more @ ..] = rest {
                if from > to {
                    return Err(format!(
                        "the range `{from}-{to}` in `{}` is the wrong way round",
                        self.part
                    ));
                }
                self.regex.push('-');
                add_char(&mut self.regex, *to);
                rest = more;
            }
        }
        self.regex.push(']');
        Ok(())
    }
}

fn part(part: &str) -> Result<Part, String> {
    let mut p = Parser {
        part,
        rest: part.chars().peekable(),
        regex: "(?s)^(?:".into(),
        name: Some(String::new()),
    };
    p.run(0, true)?;
    if let Some(name) = p.name {
        return Ok(Part::Name(name));
    }
    let regex = Regex::new(&(p.regex + ")$")).map_err(|_| "it is too long".to_string())?;
    Ok(Part::Fits(regex))
}

fn fits(regex: &Regex, name: &str) -> bool {
    match name.strip_prefix('.') {
        Some(rest) => regex.is_match(&format!("{HIDDEN}{rest}")),
        None => regex.is_match(name),
    }
}

impl Glob {
    /// Gives what is wrong with a pattern if it makes no sense.
    pub fn parse(pattern: &str) -> Result<Glob, String> {
        if pattern.is_empty() {
            return Err("it is empty".into());
        }
        if pattern.len() > MAX_LEN {
            return Err("it is too long".into());
        }
        let mut parts = vec![];
        for p in pattern.split('/').filter(|p| !p.is_empty() && *p != ".") {
            match p {
                "**" if matches!(parts.last(), Some(Part::Folders)) => {}
                "**" => parts.push(Part::Folders),
                p => parts.push(part(p)?),
            }
        }
        if let Some(Part::Folders) = parts.last() {
            // All that is in them.
            parts.push(part("*")?);
        }
        Ok(Glob {
            absolute: pattern.starts_with('/'),
            parts,
            only_folders: pattern.ends_with('/'),
        })
    }

    /// The paths that fit, sorted. What cannot be read is an error, with the path that it is about.
    pub fn find(&self) -> Result<Vec<PathBuf>, (PathBuf, io::Error)> {
        if self.parts.is_empty() {
            return Ok(vec![if self.absolute { "/" } else { "." }.into()]);
        }
        let start = PathBuf::from(if self.absolute { "/" } else { "" });
        let mut found = vec![];
        // Folders, and the parts that can fit what is in them.
        let mut left = vec![(start, BTreeSet::from([0]))];
        while let Some((folder, mut now)) = left.pop() {
            for i in now.clone() {
                if let Part::Folders = self.parts[i] {
                    now.insert(i + 1);
                }
            }
            for (name, (fits, next)) in self.look(&folder, &now)? {
                let path = folder.join(name);
                let is_dir = (self.only_folders || !next.is_empty()) && path.is_dir();
                if fits && (is_dir || !self.only_folders) {
                    found.push(path.clone());
                }
                if is_dir && !next.is_empty() {
                    left.push((path, next));
                }
            }
        }
        // As an `fs.Path` does it: name by name, so that what is in a folder comes right after it.
        found.sort_by(|a, b| a.iter().cmp(b.iter()));
        Ok(found)
    }

    /// What is in the folder that fits one of these parts: whether that was the last one, and which parts can
    /// fit what is in it.
    #[allow(clippy::type_complexity, reason = "nothing else uses it")]
    fn look(
        &self,
        folder: &Path,
        now: &BTreeSet<usize>,
    ) -> Result<BTreeMap<OsString, (bool, BTreeSet<usize>)>, (PathBuf, io::Error)> {
        let mut all: BTreeMap<OsString, (bool, BTreeSet<usize>)> = BTreeMap::new();
        let mut add = |name: OsString, next: usize| {
            let (last, all_next) = all.entry(name).or_default();
            if next == self.parts.len() {
                *last = true;
            } else {
                all_next.insert(next);
            }
        };
        let mut lists = false;
        for &i in now {
            match &self.parts[i] {
                Part::Name(name) => {
                    let path = folder.join(name);
                    match fs::symlink_metadata(&path) {
                        Ok(_) => add(name.into(), i + 1),
                        Err(e) if e.kind() == ErrorKind::PermissionDenied => return Err((path, e)),
                        Err(_) => {}
                    }
                }
                _ => lists = true,
            }
        }
        if !lists {
            return Ok(all);
        }
        let shown = if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        };
        let entries = match fs::read_dir(shown) {
            Ok(entries) => entries,
            // Another program has removed it since.
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(all),
            Err(e) => return Err((shown.into(), e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| (shown.into(), e))?;
            let os_name = entry.file_name();
            let name = os_name.to_string_lossy();
            for &i in now {
                match &self.parts[i] {
                    Part::Name(_) => {}
                    Part::Fits(regex) => {
                        if fits(regex, &name) {
                            add(os_name.clone(), i + 1);
                        }
                    }
                    // Not into links, which could lead in circles.
                    Part::Folders => {
                        if !name.starts_with('.') && entry.file_type().is_ok_and(|t| t.is_dir()) {
                            // The same part again, for the folders in it.
                            add(os_name.clone(), i);
                        }
                    }
                }
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(pattern: &str, yes: &[&str], no: &[&str]) {
        let fits = |name: &str| match part(pattern).unwrap() {
            Part::Name(n) => n == name,
            Part::Fits(regex) => fits(&regex, name),
            Part::Folders => unreachable!(),
        };
        for name in yes {
            assert!(fits(name), "{pattern} should fit {name:?}");
        }
        for name in no {
            assert!(!fits(name), "{pattern} should not fit {name:?}");
        }
    }

    #[test]
    fn names() {
        check(
            "*.png",
            &["a.png", "é b.png", "a.b.png", "a\nb.png"],
            &["a.PNG", "a.png2", "png", ".png", ".a.png"],
        );
        check("a?c", &["abc", "aéc", "a.c"], &["ac", "abbc"]);
        check("*", &["a", "a.b"], &[".a", ".", "..a"]);
        check("?a", &["ba"], &[".a"]);
        check("a+(b)$", &["a+(b)$"], &["aab"]);
        check("a\\*", &["a\\b"], &["a*", "ab"]);
        check("}a,b]*", &["}a,b]"], &["a"]);
    }

    #[test]
    fn classes() {
        check("[a-c0-9]", &["a", "b", "5"], &["d", "-", "ab"]);
        check("[!a-c]x", &["dx", "-x"], &["ax", ".x", "x"]);
        check("[]a]", &["]", "a"], &["b"]);
        check("[a-]", &["a", "-"], &["b"]);
        check("[!]]*", &["a"], &["]a"]);
        check("[\\^&&~~]", &["\\", "^", "&", "~"], &["a"]);
        check("a[*]b", &["a*b"], &["axb"]);
        assert!(matches!(part("a[*][[]").unwrap(), Part::Name(n) if n == "a*["));
    }

    #[test]
    fn either_one() {
        check("*.{png,jpg}", &["a.png", "a.jpg"], &["a.gif", "a.", ".jpg"]);
        check("{a,b{1,2},}c", &["ac", "b1c", "b2c", "c"], &["bc", "a"]);
        check("{a[,}]b,c}", &["a,b", "a}b", "c"], &["ab"]);
        check("{?,[ab]c}", &["x", "ac"], &["xc", "."]);
    }

    #[test]
    fn hidden_names() {
        check(".*", &[".a", ".git"], &["a"]);
        check("{.env,*.txt}", &[".env", "a.txt"], &[".a.txt", ".txt"]);
        check("{,a}.b*", &[".b", "a.b", ".bc"], &["b"]);
        check("*.b", &["a.b"], &[".b"]);
        check("a{,.}.b*", &["a.b", "a..b"], &[".b"]);
    }

    #[test]
    fn mistakes() {
        for (pattern, want) in [
            ("", "it is empty"),
            ("**.png", "must stand alone"),
            ("a/b**", "must stand alone"),
            ("a/[b", "a `[` in `[b` has no `]`"),
            ("[]", "has no `]`"),
            ("{a/b,c}", "a `{` in `{a` has no `}` before the next `/`"),
            ("[z-a]", "the range `z-a`"),
            ("[^a]", "write `[!`"),
            ("[[:alpha:]]", "`[[:`"),
        ] {
            let why = Glob::parse(pattern).unwrap_err();
            assert!(why.contains(want), "{pattern}: {why}");
        }
        assert!(Glob::parse(&"{".repeat(MAX_LEN)).is_err());
        assert!(Glob::parse(&"a".repeat(MAX_LEN + 1)).is_err());
    }
}

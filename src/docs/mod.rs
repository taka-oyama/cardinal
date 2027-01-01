//! What a program and the interpreter declare, for `cardinal doc` and `cardinal find`.
//!
//! This only reads the files, so it works for programs with errors in their types too. Where a name is used
//! takes the checker, see `find.rs`.

mod find;
mod outline;

pub use find::find;
pub use outline::{is_path, show_files, show_names};

use crate::ast::{self, Item, Members};
use crate::lexer::{self, Tok, Token};
use crate::source::{Diag, Sources, Span};
use crate::{load, parser};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::rc::Rc;

/// A file, with its places counted from its own start.
struct Text {
    name: String,
    text: String,
    toks: Vec<Token>,
    file: Rc<ast::File>,
    built_in: bool,
    /// Whether it is the file of a built-in module, in the repository of the interpreter.
    copy: bool,
    /// What the full names of its items start with.
    prefix: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Module,
    /// A struct, an enum, or a type that no file declares.
    Type,
    Trait,
    Fn,
    Const,
    Field,
    Variant,
}

/// Something with a name.
struct Decl {
    kind: Kind,
    /// As in `shop.cart.Cart.add!`.
    full: String,
    name: String,
    file: usize,
    /// Where its name is.
    at: u32,
    /// What `code` shows of it. Empty for what no file writes out.
    head: Span,
    /// Where it begins, with its attributes.
    start: u32,
    /// The type or trait it is in, by its full name.
    owner: Option<String>,
    /// Which item of its file it is, or is in.
    item: usize,
}

/// A type with a trait, by their full names, and the item that says so.
struct Impl {
    type_: String,
    trait_: String,
    file: usize,
    item: usize,
}

pub struct Index {
    texts: Vec<Text>,
    decls: Vec<Decl>,
    impls: Vec<Impl>,
    /// The errors in the syntax of files that are left out, as they are shown.
    pub errors: Vec<String>,
    /// Which files these are.
    left_out: Vec<String>,
}

/// What a name could mean.
#[derive(Default)]
struct Matches {
    /// Those with exactly this name.
    exact: Vec<usize>,
    /// Those whose full name ends like this.
    partly: Vec<usize>,
}

/// The types that the checker knows without any declaration, other than those the prelude extends, and what
/// they are.
const PLAIN_TYPES: [(&str, &str); 2] = [
    (
        "bool",
        "`true` or `false`. `and`, `or` and `not` work with it, and a condition must be one.",
    ),
    (
        "nothing",
        "The type of what gives no value, as in `result<nothing, str>`. Its only value is `nothing`.",
    ),
];

/// What the bounds mean that only the built-in modules can write.
const HIDDEN_BOUNDS: [(&str, &str); 6] = [
    ("__Text", "text, a number or another type that can stand in an address"),
    ("__Bytes", "a `str` or a `bin`"),
    ("__Body", "an `http.Body` or `Codec`"),
    ("__Count", "a number type or `char`"),
    ("__Parse", "a type that a text can be read as, such as `int`"),
    ("__Joined", "a `str` or a `char`"),
];

impl Text {
    fn code(&self, span: Span) -> String {
        let first = self.toks.partition_point(|t| t.span.start < span.start);
        let toks = self.toks[first..].iter().take_while(|t| t.span.end <= span.end);
        let toks: Vec<&Token> = toks.filter(|t| t.tok != Tok::Eof).collect();
        let is = |i: usize, p: &str| toks.get(i).is_some_and(|t| matches!(t.tok, Tok::Punct(q) if q == p));
        let hidden =
            |i: usize| matches!(toks.get(i), Some(t) if matches!(&t.tok, Tok::Ident(n) if n.starts_with("__")));
        let mut out = String::new();
        let mut end = None;
        let mut i = 0;
        while let Some(t) = toks.get(i) {
            // What only matters to the interpreter itself.
            if self.built_in && ((is(i, ":") || is(i, "+")) && hidden(i + 1)) {
                end = Some(toks[i + 1].span.end);
                i += 2;
                continue;
            }
            // All that shows of it is `pub`.
            let word = matches!(&t.tok, Tok::Ident(n) if matches!(n.as_str(), "pub" | "over" | "native"));
            if self.built_in && word {
                i += 1;
                end = None;
                continue;
            }
            if is(i, ",")
                && t.span.end != span.end
                && [")", ">", "]", "}"].iter().any(|p| is(i + 1, p))
                && toks[i + 1].nl
            {
                i += 1;
                continue;
            }
            let opens = i > 0 && ["(", "<", "[", "#["].iter().any(|p| is(i - 1, p));
            let closes = [")", ">", "]"].iter().any(|p| is(i, p));
            if end.is_some_and(|end| end < t.span.start) && !((opens || closes) && t.nl) {
                out.push(' ');
            }
            out += &self.text[t.span.start as usize..t.span.end as usize];
            end = Some(t.span.end);
            i += 1;
        }
        out
    }

    fn line_start(&self, at: u32) -> usize {
        self.text[..at as usize].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line(&self, at: u32) -> usize {
        self.text[..at as usize].matches('\n').count() + 1
    }

    fn column(&self, at: u32) -> usize {
        self.text[self.line_start(at)..at as usize].chars().count() + 1
    }

    /// Where something begins whose first attribute is at the first of these, if it has any.
    fn start(&self, attributes: &[ast::Expr], head: Span) -> u32 {
        let first = attributes.first().map(|a| a.span.start as usize);
        first
            .and_then(|at| self.text[..at].rfind("#["))
            .map_or(head.start, |i| i as u32)
    }

    /// The lines of the `///` right above what begins here.
    fn comment(&self, start: u32) -> Vec<&str> {
        let line = self.line_start(start);
        if !self.text[line..start as usize].trim().is_empty() {
            return vec![];
        }
        let above = self.text[..line].lines().rev().map(str::trim_start);
        let mut lines: Vec<&str> = above
            .map_while(|l| l.strip_prefix("///").filter(|l| !l.starts_with('/')))
            .map(|l| l.strip_prefix(' ').unwrap_or(l).trim_end())
            .collect();
        lines.reverse();
        lines
    }

    /// What a type is called in full that this file calls `name`.
    fn resolve(&self, name: &str, types: &HashSet<String>) -> String {
        let used = |name: &str| Some(&self.file.uses.iter().find(|u| u.name.name == name)?.path.name);
        if let Some((space, item)) = name.rsplit_once('.')
            && let Some(module) = used(space)
        {
            return format!("{module}.{item}");
        }
        let own = format!("{}{name}", self.prefix);
        match used(name) {
            Some(path) => path.clone(),
            None if types.contains(&own) => own,
            None => name.into(),
        }
    }
}

impl Index {
    /// Reads the built-in modules and these files. One with an error in its syntax is left out.
    pub fn new(paths: &[String]) -> Index {
        let mut index = Index {
            texts: vec![],
            decls: vec![],
            impls: vec![],
            errors: vec![],
            left_out: vec![],
        };
        for (name, text) in load::built_ins() {
            index.add(name, text.into(), true).expect("what is built in parses");
        }
        for path in paths {
            let error = match std::fs::read_to_string(path) {
                Err(e) => format!("error: cannot read {path}: {e}\n"),
                Ok(text) => match index.add(path.clone(), text.clone(), false) {
                    Ok(()) => continue,
                    Err(d) => {
                        let mut sources = Sources::default();
                        sources.add(path, &text);
                        sources.render("error", &d)
                    }
                },
            };
            index.errors.push(error);
            index.left_out.push(path.clone());
        }
        let mut types = HashSet::new();
        for t in &index.texts {
            types.extend(t.file.items.iter().filter_map(|item| match item {
                Item::Struct { name, .. } | Item::Enum { name, .. } | Item::Trait { name, .. } => {
                    Some(format!("{}{}", t.prefix, name.name))
                }
                _ => None,
            }));
        }
        for file in 0..index.texts.len() {
            let t = &index.texts[file];
            let mut reader = Reader {
                t,
                file,
                types: &types,
                item: 0,
                decls: vec![],
                impls: vec![],
            };
            reader.file();
            let (decls, impls) = (reader.decls, reader.impls);
            index.decls.extend(decls);
            index.impls.extend(impls);
        }
        // Each `extend` of the prelude declares its type, so there can be several. The one that says what the
        // type is goes before the others.
        let bare = |d: &Decl| d.kind == Kind::Type && d.head == Span::default();
        let explained = |d: &Decl| !index.texts[d.file].comment(d.start).is_empty();
        let with: HashSet<String> = index
            .decls
            .iter()
            .filter(|d| bare(d) && explained(d))
            .map(|d| d.full.clone())
            .collect();
        let mut seen = HashSet::new();
        index
            .decls
            .retain(|d| !bare(d) || (explained(d) || !with.contains(&d.full)) && seen.insert(d.full.clone()));
        index
    }

    fn add(&mut self, name: String, text: String, built_in: bool) -> Result<(), Diag> {
        let file = parser::parse(&text, 0)?;
        let copy = !built_in && self.texts.iter().any(|t| t.built_in && t.text == text);
        self.texts.push(Text {
            prefix: file.module.as_ref().map_or(String::new(), |m| format!("{}.", m.name)),
            toks: lexer::lex(&text, 0)?,
            file: file.into(),
            name,
            text,
            built_in,
            copy,
        });
        Ok(())
    }

    fn is_built_in(&self, decl: usize) -> bool {
        self.texts[self.decls[decl].file].built_in
    }

    /// What a name, or the end of one, can stand for. It can also leave out the `!` or `?` of a method.
    fn matching(&self, name: &str) -> Matches {
        let all = |name: &str| {
            let end = format!(".{name}");
            let mut found = Matches::default();
            for (i, d) in self.decls.iter().enumerate().filter(|(_, d)| !self.texts[d.file].copy) {
                if d.full == name {
                    found.exact.push(i);
                } else if d.full.ends_with(&end) {
                    found.partly.push(i);
                }
            }
            // What the program has goes first.
            found.exact.sort_by_key(|i| self.is_built_in(*i));
            found.partly.sort_by_key(|i| self.is_built_in(*i));
            found
        };
        let some = |m: &Matches| !m.exact.is_empty() || !m.partly.is_empty();
        let marked = ["", "?", "!"]
            .iter()
            .map(|mark| all(&format!("{name}{mark}")))
            .find(some);
        marked.or_else(|| self.inherited(name)).unwrap_or_default()
    }

    /// The methods that a type has from elsewhere, for a name such as `bin.map`.
    fn inherited(&self, name: &str) -> Option<Matches> {
        let (type_, method) = name.rsplit_once('.')?;
        let end = format!(".{type_}");
        let types = self.decls.iter().filter(|d| d.kind == Kind::Type);
        let mut exact = Vec::new();
        for d in types.filter(|d| d.full == type_ || d.full.ends_with(&end)) {
            for from in self.gives(&d.full) {
                let wanted = [method.into(), format!("{method}?"), format!("{method}!")];
                let found = self
                    .decls
                    .iter()
                    .position(|m| m.kind == Kind::Fn && m.owner.as_ref() == Some(&from) && wanted.contains(&m.name));
                exact.extend(found.filter(|i| !exact.contains(i)));
            }
        }
        (!exact.is_empty()).then_some(Matches { exact, partly: vec![] })
    }

    /// The traits whose methods a type has, and `seq` for a range.
    fn gives(&self, type_: &str) -> Vec<String> {
        let of_range = (type_ == "range").then(|| "seq".to_string());
        let of_number = matches!(type_, "int" | "float").then(|| "Num".to_string());
        let traits = self.impls.iter().filter(|i| i.type_ == type_).map(|i| i.trait_.clone());
        of_range.into_iter().chain(of_number).chain(traits).collect()
    }

    /// The methods that types have of their own for a method of a trait.
    fn versions<'s>(&'s self, of: &'s Decl) -> impl Iterator<Item = usize> + 's {
        let owner = of.owner.as_deref().filter(|_| of.kind == Kind::Fn).unwrap_or("");
        let impls = self.impls.iter().filter(move |i| i.trait_ == owner);
        impls.filter_map(|i| {
            self.decls.iter().position(|d| {
                let here = (d.file, d.item) == (i.file, i.item);
                here && d.kind == Kind::Fn && d.owner.as_ref() == Some(&i.type_) && d.name == of.name
            })
        })
    }

    /// What one of the `PLAIN_TYPES` is.
    fn plain(&self, d: &Decl) -> Option<&'static str> {
        let (_, what) = PLAIN_TYPES.iter().find(|(name, _)| d.full == *name)?;
        self.texts[d.file].built_in.then_some(what)
    }

    /// The `///` of something, or of the method in a trait that it is a version of.
    fn comment(&self, d: &Decl) -> Vec<&str> {
        // What no file writes out.
        if d.kind == Kind::Fn && d.head == Span::default() {
            return match d.name.as_str() {
                "value" => vec!["The value that stands behind the variant."],
                _ => vec!["The variant with this value, or `none` if there is none."],
            };
        }
        if let Some(what) = self.plain(d) {
            return vec![what];
        }
        let own = self.texts[d.file].comment(d.start);
        if !own.is_empty() || d.kind != Kind::Fn {
            return own;
        }
        let here = self.impls.iter().filter(|i| (i.file, i.item) == (d.file, d.item));
        let mut of = here.filter_map(|i| {
            let mut all = self.decls.iter();
            all.find(|m| m.owner.as_ref() == Some(&i.trait_) && m.name == d.name)
        });
        of.next().map_or(vec![], |m| self.texts[m.file].comment(m.start))
    }

    /// Where something is, as `src/player.card:12`.
    fn place(&self, d: &Decl) -> String {
        let t = &self.texts[d.file];
        match t.built_in {
            true => "built-in".into(),
            false => format!("{}:{}", t.name, t.line(d.at)),
        }
    }

    /// The declaration as it is written, in one line.
    fn code(&self, d: &Decl) -> String {
        let t = &self.texts[d.file];
        if d.head != Span::default() {
            return t.code(d.head);
        }
        match (&t.file.items.get(d.item), d.kind) {
            (_, Kind::Module) => format!("mod {}", d.full),
            // The functions of an enum that is backed by values.
            (
                Some(Item::Enum {
                    name,
                    backing: Some(ty),
                    ..
                }),
                Kind::Fn,
            ) => match d.name.as_str() {
                "value" => format!("pub fn value($self): {ty}"),
                _ => format!("pub fn from($value: {ty}): option<{}>", name.name),
            },
            _ => format!("type {}", d.full),
        }
    }

    /// The message for a name that nothing has.
    fn no_such(&self, name: &str) -> String {
        let last = name.rsplit('.').next().unwrap_or(name);
        let last = &last.to_lowercase();
        let limit = (last.chars().count() / 3).max(1);
        let mut near: Vec<(usize, usize, &str)> = Vec::new();
        for d in &self.decls {
            let own = d.name.trim_end_matches(['!', '?']).to_lowercase();
            let far = distance(last, &own);
            // One that only starts like it can be meant too, as with `pad` or `heal_all`.
            let begins = last.len() > 2 && own.len() > 2 && (own.starts_with(last) || last.starts_with(&own));
            if far <= limit || begins {
                near.push((far, distance(name, &d.full), &d.full));
            }
        }
        near.sort();
        near.dedup_by_key(|n| n.2);
        let near: Vec<String> = near.iter().take(5).map(|n| format!("`{}`", n.2)).collect();
        let mut out = format!("error: nothing is called `{name}`\n");
        if std::path::Path::new(name).is_dir() {
            let _ = writeln!(out, " = help: for the folder, write `{name}/`");
        } else if !near.is_empty() {
            let _ = writeln!(out, " = help: there is {}", near.join(", "));
        }
        out
    }
}

/// `a.card`, or `a.card` and how many others there are.
fn counted(files: &[impl AsRef<str>]) -> String {
    let first = files.first().map_or("", AsRef::as_ref);
    match files.len() {
        0 | 1 => format!("`{first}`"),
        2 => format!("`{first}` and 1 other file"),
        n => format!("`{first}` and {} other files", n - 1),
    }
}

/// How many characters one has to add, remove or change to get from one text to the other.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let same = corner + usize::from(x != *y);
            corner = row[j + 1];
            row[j + 1] = same.min(corner + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Reads what a file declares.
struct Reader<'a> {
    t: &'a Text,
    file: usize,
    /// All types and traits by their full names.
    types: &'a HashSet<String>,
    item: usize,
    decls: Vec<Decl>,
    impls: Vec<Impl>,
}

impl Reader<'_> {
    /// `start` and `head` are those of `Decl`.
    fn add(&mut self, kind: Kind, name: &ast::Ident, owner: Option<&str>, start: u32, head: Span, public: bool) {
        let prelude = self.t.built_in && self.t.prefix.is_empty();
        // Of the prelude, programs can use all but its fields without `pub`.
        let public = public || prelude && kind != Kind::Field;
        if self.t.built_in && (!public || name.name.starts_with("__")) {
            return;
        }
        let full = match owner {
            Some(owner) => format!("{owner}.{}", name.name),
            None if kind == Kind::Module => name.name.clone(),
            None => format!("{}{}", self.t.prefix, name.name),
        };
        self.decls.push(Decl {
            kind,
            full,
            name: name.name.rsplit('.').next().unwrap_or_default().into(),
            file: self.file,
            at: name.span.start,
            head,
            start,
            owner: owner.map(str::to_string),
            item: self.item,
        });
    }

    fn file(&mut self) {
        let file = self.t.file.clone();
        if let Some(name) = &file.module {
            let start = self.t.line_start(name.span.start) as u32;
            self.item = usize::MAX;
            self.add(Kind::Module, name, None, start, Span::default(), true);
        }
        for (i, item) in file.items.iter().enumerate() {
            self.item = i;
            match item {
                Item::Struct {
                    head,
                    attributes,
                    public,
                    name,
                    fields,
                    members,
                    ..
                } => {
                    let start = self.t.start(attributes, *head);
                    self.add(Kind::Type, name, None, start, *head, *public);
                    let owner = format!("{}{}", self.t.prefix, name.name);
                    for f in fields {
                        let start = self.t.start(&f.attributes, f.head);
                        self.add(Kind::Field, &f.name, Some(&owner), start, f.head, f.public);
                    }
                    self.members(&owner, members);
                }
                Item::Enum {
                    head,
                    attributes,
                    public,
                    name,
                    variants,
                    members,
                    ..
                } => {
                    let start = self.t.start(attributes, *head);
                    self.add(Kind::Type, name, None, start, *head, *public);
                    let owner = format!("{}{}", self.t.prefix, name.name);
                    for v in variants {
                        let start = self.t.start(&v.attributes, v.head);
                        self.add(Kind::Variant, &v.name, Some(&owner), start, v.head, *public);
                    }
                    self.members(&owner, members);
                }
                Item::Trait {
                    head,
                    attributes,
                    public,
                    name,
                    fns,
                    ..
                } => {
                    let start = self.t.start(attributes, *head);
                    self.add(Kind::Trait, name, None, start, *head, *public);
                    let owner = format!("{}{}", self.t.prefix, name.name);
                    for f in fns {
                        let start = self.t.start(&f.attributes, f.head);
                        self.add(Kind::Fn, &f.name, Some(&owner), start, f.head, *public);
                    }
                }
                Item::Extend { target, members, .. } => {
                    let owner = self.t.resolve(&target.name, self.types);
                    if self.t.built_in && !self.types.contains(&owner) {
                        let name = ast::Ident {
                            name: owner.clone(),
                            span: target.span,
                        };
                        let prefix = self.t.prefix.is_empty();
                        if prefix {
                            let start = self.t.line_start(target.span.start) as u32;
                            self.add(Kind::Type, &name, None, start, Span::default(), true);
                        }
                    }
                    self.members(&owner, members);
                }
                Item::Fn(f) => {
                    let start = self.t.start(&f.attributes, f.head);
                    self.add(Kind::Fn, &f.name, None, start, f.head, f.public);
                }
                Item::Const(c) => {
                    let start = self.t.start(&c.attributes, c.head);
                    self.add(Kind::Const, &c.name, None, start, c.head, c.public);
                }
                Item::Test(_) => {}
            }
        }
        if self.t.built_in && self.t.prefix.is_empty() {
            for (name, _) in PLAIN_TYPES {
                let name = ast::Ident {
                    name: name.into(),
                    span: Span::default(),
                };
                self.item = usize::MAX;
                self.add(Kind::Type, &name, None, 0, Span::default(), true);
            }
        }
    }

    fn members(&mut self, owner: &str, members: &Members) {
        for t in &members.traits {
            self.impls.push(Impl {
                type_: owner.into(),
                trait_: self.t.resolve(&t.name.name, self.types),
                file: self.file,
                item: self.item,
            });
        }
        for c in &members.consts {
            let start = self.t.start(&c.attributes, c.head);
            self.add(Kind::Const, &c.name, Some(owner), start, c.head, c.public);
        }
        for f in &members.fns {
            let start = self.t.start(&f.attributes, f.head);
            self.add(Kind::Fn, &f.name, Some(owner), start, f.head, f.public);
        }
    }
}

/// Where all declarations are, by their file, their place and their name.
fn by_place(index: &Index) -> HashMap<(&str, u32, &str), usize> {
    let decls = index.decls.iter().enumerate();
    decls
        .map(|(i, d)| ((index.texts[d.file].name.as_str(), d.at, d.name.as_str()), i))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All that is built in has a `///`, or is a version of a method in a trait that has one. The names of
    /// variants, headers and status codes say enough.
    #[test]
    fn every_built_in_is_explained() {
        let index = Index::new(&[]);
        let names = |d: &Decl| {
            let owner = d.owner.as_deref().unwrap_or("");
            d.kind == Kind::Variant || d.kind == Kind::Const && matches!(owner, "http.Header" | "http.Status")
        };
        let bare = index.decls.iter().filter(|d| !names(d) && index.comment(d).is_empty());
        let bare: Vec<&str> = bare.map(|d| d.full.as_str()).collect();
        assert!(
            bare.is_empty(),
            "these need a `///` in `src/stdlib`:\n{}",
            bare.join("\n")
        );
    }
}

//! Modules: what a name means in the file that uses it.
//!
//! The tables of the checker hold every item under its full name. A name from the
//! prelude stands alone, as in `option`. One from a file without a module starts
//! with `.`, so that no other file can reach it.

use super::*;
use std::cell::RefCell;

/// What a file can call by a short name.
pub(super) struct Names {
    /// What comes before the names of its own items.
    prefix: String,
    used: HashMap<String, Used>,
    /// Those of `used` that the file mentions.
    seen: RefCell<HashSet<String>>,
    /// Whether it comes with the interpreter.
    built_in: bool,
}

impl Names {
    pub(super) fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Remembers that the file needs the `use` that brings in this name.
    fn see(&self, name: &str) {
        if !self.seen.borrow().contains(name) {
            self.seen.borrow_mut().insert(name.into());
        }
    }

    pub(super) fn has_seen(&self, name: &str) -> bool {
        self.seen.borrow().contains(name)
    }
}

enum Used {
    Module(String),
    /// Its full name. A type and a function can share one.
    Item(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ItemKind {
    Type,
    Trait,
    Fn,
    Const,
}

impl ItemKind {
    const ALL: [ItemKind; 4] = [ItemKind::Type, ItemKind::Trait, ItemKind::Fn, ItemKind::Const];
}

fn item_info(item: &Item) -> Option<(&ast::Ident, ItemKind)> {
    match item {
        Item::Struct { name, .. } | Item::Enum { name, .. } => Some((name, ItemKind::Type)),
        Item::Trait { name, .. } => Some((name, ItemKind::Trait)),
        Item::Const(c) => Some((&c.name, ItemKind::Const)),
        Item::Fn(f) if f.native.is_none() => Some((&f.name, ItemKind::Fn)),
        Item::Fn(_) | Item::Extend { .. } | Item::Test(_) => None,
    }
}

/// The name a constant should have: capitals, with one `_` between words. `HttpPort2` gives `HTTP_PORT2`.
pub(super) fn in_capitals(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
        let starts_word = i > 0 && c.is_uppercase() && (chars[i - 1].is_lowercase() || next_is_lower);
        if (starts_word || c == '_') && !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        if c != '_' {
            out.extend(c.to_uppercase());
        }
    }
    out.trim_end_matches('_').into()
}

/// The error for a constant whose name is written in another way.
pub(super) fn not_in_capitals(name: &ast::Ident) -> Option<Diag> {
    let right = in_capitals(&name.name);
    if right == name.name {
        return None;
    }
    let d = Diag::new(
        name.span,
        format!(
            "the constant `{}` must be in capitals, with `_` between words",
            name.name
        ),
    );
    Some(d.help(if right.starts_with(char::is_alphabetic) {
        format!("write `{right}`")
    } else {
        "name it as in `MAX_SIZE`".into()
    }))
}

/// The word an item starts with, unless it is marked `pub`.
fn private_word(item: &Item) -> Option<&'static str> {
    match item {
        Item::Struct { public: false, .. } => Some("struct"),
        Item::Enum { public: false, .. } => Some("enum"),
        Item::Trait { public: false, .. } => Some("trait"),
        Item::Const(c) if !c.public => Some("const"),
        Item::Fn(f) if !f.public => Some("fn"),
        _ => None,
    }
}

impl Checker<'_> {
    /// The error for something that is private to the module whose names start with `prefix`.
    /// `code` is what follows the `pub` that it needs.
    pub(super) fn private(&self, what: &str, prefix: &str, code: &str, span: Span) -> Diag {
        if self.is_built_in(prefix) {
            return Diag::new(span, format!("{what} is private to the interpreter"));
        }
        let place = match prefix.trim_end_matches('.') {
            "" => "the file it is in".into(),
            module => format!("the module `{module}`"),
        };
        Diag::new(span, format!("{what} is private to {place}"))
            .help(format!("write `pub {code}` there to use it from other modules"))
    }

    /// How a type gets a trait that it lacks, for the help of an error. `body` is empty, or starts with
    /// a space.
    pub(super) fn impl_for(&self, id: u32, trait_: &str, body: &str) -> String {
        let adt = &self.adts[id as usize];
        let word = match adt.kind {
            _ if self.is_built_in(&adt.module) => "extend",
            AdtKind::Struct(_) => "struct",
            AdtKind::Enum(_) => "enum",
        };
        let backing = match &adt.backing {
            Some(t) if word == "enum" => format!(": {}", self.show(t)),
            _ => String::new(),
        };
        format!("`{word} {}{backing} impl {trait_}{body}`", adt.shown)
    }

    /// Whether the module whose names start with `prefix` comes with the interpreter.
    pub(super) fn is_built_in(&self, prefix: &str) -> bool {
        self.names.iter().any(|n| n.built_in && n.prefix == prefix)
    }

    /// Whether the current file comes with the interpreter.
    pub(super) fn in_built_in(&self) -> bool {
        self.names[self.file].built_in
    }

    /// Finds out what each `use` brings in. The files it names are loaded already.
    pub(super) fn resolve_uses(&mut self, files: &[Rc<ast::File>]) -> R<()> {
        let mut consts = HashSet::new();
        for (i, f) in files.iter().enumerate() {
            let prefix = match &f.module {
                Some(n) => format!("{}.", n.name),
                None if i == PRELUDE => String::new(),
                None => ".".into(),
            };
            for item in &f.items {
                let Some((name, kind)) = item_info(item) else {
                    continue;
                };
                let full = format!("{prefix}{}", name.name);
                if let Item::Const(_) = item {
                    consts.insert(full.clone());
                }
                if let Some(word) = private_word(item) {
                    self.private.insert((full.clone(), kind), word);
                } else {
                    self.public_names.insert(full.clone());
                }
                self.all_names.insert(full);
            }
            self.modules.extend(f.module.iter().map(|n| n.name.clone()));
            // Their text is in front of the program's.
            let first = f.module.as_ref().map(|n| n.span.start);
            self.names.push(Names {
                prefix,
                used: HashMap::new(),
                seen: RefCell::default(),
                built_in: i == PRELUDE || first.is_some_and(|at| at < self.user_start),
            });
        }
        for (i, f) in files.iter().enumerate() {
            self.file = i;
            for u in &f.uses {
                let target = self.use_target(u)?;
                let renamed = u.name.span != u.path.span;
                if renamed && matches!(&target, Used::Item(full) if consts.contains(full)) {
                    self.diags.extend(not_in_capitals(&u.name));
                }
                self.names[i].used.insert(u.name.name.clone(), target);
            }
        }
        Ok(())
    }

    fn use_target(&self, u: &ast::Use) -> R<Used> {
        let (path, name) = (&u.path.name, &u.name.name);
        let own = self.own(name);
        if own == *path {
            return Err(
                Diag::new(u.path.span, format!("`{name}` is in the module of this file"))
                    .help("remove this, as a file can use the names of its own module"),
            );
        }
        let shadowable = ["Add", "Sub", "Mul", "Div", "Rem", "Pow", "Neg"].contains(&name.as_str());
        let taken =
            if is_builtin_type(name) || builtins::is_reserved(name) || !shadowable && self.all_names.contains(name) {
                Some("is a built-in name")
            } else if self.all_names.contains(&own) || self.names[self.file].used.contains_key(name) {
                Some("already exists in this file")
            } else {
                None
            };
        if let Some(why) = taken {
            return Err(Diag::new(u.name.span, format!("`{name}` {why}"))
                .help(format!("give this one another name, as in `use {path} as ..`")));
        }
        if self.modules.contains(path) {
            return Ok(Used::Module(path.clone()));
        }
        if let Some(d) = self.hidden(path, u.path.span) {
            return Err(d);
        }
        if self.all_names.contains(path) {
            return Ok(Used::Item(path.clone()));
        }
        let (space, item) = path.rsplit_once('.').expect("checked: a module of one part exists");
        let d = Diag::new(u.path.span, format!("the module `{space}` has no `{item}`"));
        Err(self.moved(d, space, item))
    }

    /// Adds where an item of a built-in module is, if one would look for it in this one.
    fn moved(&self, d: Diag, module: &str, item: &str) -> Diag {
        match (module, item) {
            ("env", "args") if self.is_built_in("env.") => {
                d.help("write `proc.args`, with `use proc` at the top of the file")
            }
            ("time", "Duration" | "duration") if self.is_built_in("time.") => {
                d.help("write `dur`, which needs no `use`")
            }
            ("time", "Instant" | "instant") if self.is_built_in("time.") => {
                d.help("write `instant`, which needs no `use`")
            }
            ("http", "get" | "delete") if self.is_built_in("http.") => d.help(format!(
                "write `Client.new().{item}($url)`, with `use http.Client` at the top of the file"
            )),
            ("http", "query" | "post" | "put" | "patch") if self.is_built_in("http.") => d.help(format!(
                "write `Client.new().{item}($url, $value)`, with `use http.Client` at the top of the file"
            )),
            ("fs", "join") if self.is_built_in("fs.") => {
                d.help("write `$folder / $name`, where `$folder` is a `Path`, made with `Path.new(..)`")
            }
            ("http", "send") if self.is_built_in("http.") => {
                d.help("write `Client.new().send($request)`, with `use http.Client` at the top of the file")
            }
            ("http", "close_connections") if self.is_built_in("http.") => {
                d.help("write `$session.close_connections()`, with the `http.Session` that the clients have")
            }
            _ => d,
        }
    }

    /// Whether the current file can call the methods that a type has from a trait. If the type does
    /// not name it, the file has to, so that its readers can find them. `head` is
    /// `None` for a type parameter, whose bounds name its traits.
    pub(super) fn reaches_trait(&self, tid: u32, head: Option<Head>) -> bool {
        let t = &self.traits[tid as usize];
        if self.is_inside(&t.module) {
            return true;
        }
        let in_type = |head| self.impls.get(&(tid, head)).is_some_and(|i| i.inside);
        t.public && head.is_none_or(|h| t.module.is_empty() || in_type(h) || self.has_use(&t.full_name()))
    }

    /// Whether a `use` of the current file brings in the item with this full name.
    fn has_use(&self, full: &str) -> bool {
        let names = &self.names[self.file];
        let mut used = names.used.iter();
        let found = used.find(|(_, u)| matches!(u, Used::Item(item) if item == full));
        found.inspect(|(name, _)| names.see(name)).is_some()
    }

    /// The error for a method of a trait that the current file does not reach.
    pub(super) fn unreached_trait(&self, tid: u32, method: &ast::Ident) -> Diag {
        let t = &self.traits[tid as usize];
        let what = format!("`{}` comes from the trait `{}`, which", method.name, t.name);
        if !t.public {
            return self.private(&what, &t.module, &format!("trait {}", t.name), method.span);
        }
        if t.module == "." {
            return Diag::new(method.span, format!("{what} is in a file without a module"))
                .help("start that file with a `mod` line to use the trait in others");
        }
        Diag::new(method.span, format!("{what} this file does not name"))
            .help(format!("write `use {}` at the top of the file", t.full_name()))
    }

    /// Whether the current file is in the module whose names start like this, and so sees what is private there.
    /// The built-in modules also see what is private in the prelude.
    pub(super) fn is_inside(&self, prefix: &str) -> bool {
        self.names[self.file].prefix() == prefix || prefix.is_empty() && self.in_built_in()
    }

    /// What the names of the current file's own items start with.
    pub(super) fn prefix(&self) -> String {
        self.names[self.file].prefix().into()
    }

    /// The error for an item of a specific kind in another module that is not `pub`.
    pub(super) fn hidden_kind(&self, full: &str, kind: ItemKind, span: Span) -> Option<Diag> {
        let word = self.private.get(&(full.into(), kind))?;
        let (prefix, name) = match full.rsplit_once('.') {
            Some((module, name)) => (format!("{module}."), name),
            None if full.starts_with("__") => (String::new(), full),
            None => return None,
        };
        (!self.is_inside(&prefix)).then(|| self.private(&format!("`{name}`"), &prefix, &format!("{word} {name}"), span))
    }

    /// The error for a name in another module when every item with that name is not `pub`.
    pub(super) fn hidden(&self, full: &str, span: Span) -> Option<Diag> {
        if self.public_names.contains(full) {
            return None;
        }
        ItemKind::ALL.into_iter().find_map(|k| self.hidden_kind(full, k, span))
    }

    /// The full name of this file's own `name`.
    pub(super) fn own(&self, name: &str) -> String {
        format!("{}{name}", self.names[self.file].prefix)
    }

    /// Finds what a name in this file means in one of the tables.
    pub(super) fn look<T: Clone>(&self, table: &HashMap<String, T>, kind: ItemKind, name: &str) -> Option<T> {
        let names = &self.names[self.file];
        if let Some((space, item)) = name.rsplit_once('.') {
            return match names.used.get(space) {
                Some(Used::Module(full)) => {
                    let full = format!("{full}.{item}");
                    let hidden = self.hidden_kind(&full, kind, Span::default()).is_some();
                    let found = table.get(&full).filter(|_| !hidden);
                    found.inspect(|_| names.see(space)).cloned()
                }
                // `Type.Field`, `Type.Variant`, `Json.Value`, `regex.Match` and `str.NaturalKey`
                _ if matches!(space, "Type" | "Json" | "regex" | "str") => table.get(name).cloned(),
                _ => None,
            };
        }
        let found = match names.used.get(name) {
            Some(Used::Item(full)) => {
                let hidden = self.hidden_kind(full, kind, Span::default()).is_some();
                table.get(full).filter(|_| !hidden).inspect(|_| names.see(name))
            }
            _ => table.get(&self.own(name)),
        };
        found
            .or_else(|| {
                let hidden = self.hidden_kind(name, kind, Span::default()).is_some();
                table.get(name).filter(|_| !hidden)
            })
            .cloned()
    }

    pub(super) fn is_module(&self, name: &str) -> bool {
        let names = &self.names[self.file];
        let found = matches!(names.used.get(name), Some(Used::Module(_)));
        if found {
            names.see(name);
        }
        found
    }

    /// The error for a name that means nothing here. `what` tells what it should be.
    pub(super) fn no_such(&self, what: &str, name: &str, span: Span) -> Diag {
        let used = &self.names[self.file].used;
        let kind = match what {
            "function" => Some(ItemKind::Fn),
            "trait" => Some(ItemKind::Trait),
            "constant" => Some(ItemKind::Const),
            "type" | "struct" | "enum" | "struct or enum" => Some(ItemKind::Type),
            _ => None,
        };
        let hidden_for = |full: &str| {
            kind.and_then(|k| self.hidden_kind(full, k, span))
                .or_else(|| self.hidden(full, span))
        };
        if let Some((space, item)) = name.rsplit_once('.') {
            return match used.get(space) {
                Some(Used::Module(full)) => hidden_for(&format!("{full}.{item}")).unwrap_or_else(|| {
                    let d = Diag::new(span, format!("the module `{full}` has no {what} `{item}`"));
                    self.moved(d, full, item)
                }),
                _ if matches!(space, "Type" | "Json" | "regex" | "str") => {
                    Diag::new(span, format!("unknown {what} `{name}`"))
                }
                _ => self.not_used(Diag::new(span, format!("unknown module `{space}`")), space),
            };
        }
        if let Some(Used::Item(full)) = used.get(name)
            && let Some(d) = hidden_for(full)
        {
            return d;
        }
        let d = Diag::new(span, format!("unknown {what} `{name}`"));
        let end = format!(".{name}");
        let mut others: Vec<_> = self
            .all_names
            .iter()
            .filter(|n| n.len() > end.len() && n.ends_with(&end) && self.hidden(n, span).is_none())
            .collect();
        others.sort();
        match others.first() {
            Some(full) => d.help(format!("write `use {full}` at the top of the file")),
            None => builtins::rust_name(d, name),
        }
    }

    /// The error for a path that names no struct, enum or module, though something in it is used.
    pub(super) fn no_such_path(&self, path: &ast::Ident) -> Diag {
        let d = self.no_such("struct or enum", &path.name, path.span);
        if self.modules.contains(&path.name) {
            let d = Diag::new(path.span, format!("unknown path `{}`", path.name));
            return self.not_used(d, &path.name);
        }
        if let Some((space, item)) = path.name.rsplit_once('.') {
            return match self.names[self.file].used.get(space) {
                Some(Used::Module(full)) if d.help.is_none() => {
                    d.help(format!("a module in it needs a line of its own: `use {full}.{item}`"))
                }
                _ => d,
            };
        }
        let name = &path.name;
        if d.help.is_some() {
            d
        } else if let Some(help) = self.use_line(name) {
            Diag::new(path.span, format!("unknown struct, enum or module `{name}`")).help(help)
        } else if name.starts_with(char::is_uppercase) {
            d
        } else {
            Diag::new(path.span, format!("unknown name `{name}`")).help(format!(
                "variables are written `${name}`, and a module needs `use {name}` at the top of the file"
            ))
        }
    }

    /// Says how to use the module that a path starts with.
    pub(super) fn not_used(&self, d: Diag, space: &str) -> Diag {
        d.help(self.use_line(space).unwrap_or_else(|| {
            format!("a file starts with a `use` line for each module it needs, as in `use {space}`")
        }))
    }

    /// How to reach a module that is loaded, but not under this name.
    fn use_line(&self, space: &str) -> Option<String> {
        let used = self.names[self.file].used.iter();
        if let Some((short, _)) = used
            .into_iter()
            .find(|(_, u)| matches!(u, Used::Module(m) if m == space))
        {
            return Some(format!("this file calls it `{short}`"));
        }
        let end = format!(".{space}");
        let mut full: Vec<_> = self
            .modules
            .iter()
            .filter(|n| *n == space || n.ends_with(&end))
            .collect();
        full.sort();
        full.first()
            .map(|full| format!("write `use {full}` at the top of the file"))
    }
}

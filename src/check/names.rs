//! Modules: what a name means in the file that uses it.
//!
//! The tables of the checker hold every item under its full name. A name from the
//! prelude stands alone, as in `option`. One from a file without a module starts
//! with `.`, so that no other file can reach it.

use super::*;

/// What a file can call by a short name.
pub(super) struct Names {
    /// What comes before the names of its own items.
    prefix: String,
    used: HashMap<String, Used>,
}

enum Used {
    Module(String),
    /// Its full name. A type and a function can share one.
    Item(String),
}

fn item_name(item: &Item) -> Option<&ast::Ident> {
    match item {
        Item::Struct { name, .. } | Item::Enum { name, .. } | Item::Trait { name, .. } | Item::Const { name, .. } => {
            Some(name)
        }
        Item::Fn(f) => Some(&f.name),
        Item::Impl { .. } | Item::Test(_) => None,
    }
}

impl Checker<'_> {
    /// Finds out what each `use` brings in. The files it names are loaded already.
    pub(super) fn resolve_uses(&mut self, files: &[ast::File]) -> R<()> {
        for (i, f) in files.iter().enumerate() {
            let prefix = match &f.module {
                Some(n) => format!("{}.", n.name),
                None if i == PRELUDE => String::new(),
                None => ".".into(),
            };
            for name in f.items.iter().filter_map(item_name) {
                self.all_names.insert(format!("{prefix}{}", name.name));
            }
            self.modules.extend(f.module.iter().map(|n| n.name.clone()));
            let used = HashMap::new();
            self.names.push(Names { prefix, used });
        }
        for (i, f) in files.iter().enumerate() {
            self.file = i;
            for u in &f.uses {
                let target = self.use_target(u)?;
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
        let taken = if is_builtin_type(name) || builtins::is_reserved(name) || self.all_names.contains(name) {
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
        if self.all_names.contains(path) {
            return Ok(Used::Item(path.clone()));
        }
        let (space, item) = path.rsplit_once('.').expect("checked: a module of one part exists");
        err(u.path.span, format!("the module `{space}` has no `{item}`"))
    }

    /// The full name of this file's own `name`.
    pub(super) fn own(&self, name: &str) -> String {
        format!("{}{name}", self.names[self.file].prefix)
    }

    /// Finds what a name in this file means in one of the tables.
    pub(super) fn look<T: Clone>(&self, table: &HashMap<String, T>, name: &str) -> Option<T> {
        let used = &self.names[self.file].used;
        if let Some((space, item)) = name.rsplit_once('.') {
            return match used.get(space) {
                Some(Used::Module(full)) => table.get(&format!("{full}.{item}")).cloned(),
                _ => None,
            };
        }
        let found = match used.get(name) {
            Some(Used::Item(full)) => table.get(full),
            _ => table.get(&self.own(name)),
        };
        found.or_else(|| table.get(name)).cloned()
    }

    pub(super) fn is_module(&self, name: &str) -> bool {
        matches!(self.names[self.file].used.get(name), Some(Used::Module(_)))
    }

    /// The error for a name that means nothing here. `what` tells what it should be.
    pub(super) fn no_such(&self, what: &str, name: &str, span: Span) -> Diag {
        let used = &self.names[self.file].used;
        if let Some((space, item)) = name.rsplit_once('.') {
            return match used.get(space) {
                Some(Used::Module(full)) => Diag::new(span, format!("the module `{full}` has no {what} `{item}`")),
                _ => self.not_used(Diag::new(span, format!("unknown module `{space}`")), space),
            };
        }
        let d = Diag::new(span, format!("unknown {what} `{name}`"));
        let end = format!(".{name}");
        let mut others: Vec<_> = self
            .all_names
            .iter()
            .filter(|n| n.len() > end.len() && n.ends_with(&end))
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
                Some(Used::Module(full)) => {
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
                "variables are written `${name}` or `@{name}`, and a module needs `use {name}` at the top of the file"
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

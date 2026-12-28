//! Finds and parses the files of a program.
//!
//! The module `shop.cart` is in the file `shop/cart.card` and in the files of the folder
//! `shop/cart`, whichever of them start with `mod shop.cart`.

use crate::ast::{File, Ident, Use};
use crate::parser;
use crate::source::{Diag, Sources, Span};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

/// The modules that come with the interpreter, written in Cardinal.
const BUILT_IN: [(&str, &str); 5] = [
    ("env", include_str!("std/env.card")),
    ("http", include_str!("std/http.card")),
    ("proc", include_str!("std/proc.card")),
    ("rand", include_str!("std/rand.card")),
    ("time", include_str!("std/time.card")),
];

pub struct Program {
    pub sources: Sources,
    /// The prelude, the file the program starts with, and those it uses.
    pub files: Vec<File>,
    /// Where the text of the file it starts with is.
    pub entry: Span,
    path: PathBuf,
    /// The folder that all modules start from.
    root: PathBuf,
    /// Where the texts of the built-in modules are.
    built_in: Vec<u32>,
    /// The modules looked for so far, and whether they exist.
    modules: HashMap<String, bool>,
    /// What is in the folders looked at so far.
    folders: HashMap<PathBuf, HashSet<String>>,
    /// Files that a module might be in, but that name none.
    unnamed: Vec<PathBuf>,
}

/// Why a program could not be loaded.
pub enum Error {
    Read(io::Error),
    /// Errors in the text, as they are shown.
    Text(Vec<String>),
}

fn parts(module: &str) -> PathBuf {
    module.split('.').collect()
}

/// How a path is shown: from the current folder, if it is inside that.
fn shown(path: &Path) -> String {
    let here = std::env::current_dir().ok();
    let short = here.and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf));
    short.as_deref().unwrap_or(path).display().to_string()
}

impl Program {
    /// Reads the file a program starts with, but not yet the others.
    pub fn open(path: &str) -> Result<Program, Error> {
        let text = std::fs::read_to_string(path).map_err(Error::Read)?;
        let mut sources = Sources::default();
        let prelude = include_str!("prelude.card");
        let prelude_start = sources.add("<prelude>", prelude);
        // Errors in what comes before the program are shown where the program calls it.
        let built_in = BUILT_IN.map(|(name, text)| sources.add(&format!("<{name}>"), text));
        let start = sources.add(path, &text);
        let end = start + text.trim_end().len() as u32;
        let prelude = parser::parse(prelude, prelude_start).expect("the prelude parses");
        let show = |d: &Diag| Error::Text(vec![sources.render("error", d)]);
        let file = parser::parse(&text, start).map_err(|d| show(&d))?;
        let path = std::path::absolute(path).map_err(Error::Read)?;
        let root = match &file.module {
            Some(n) => root_of(&path, &n.name).ok_or_else(|| show(&misplaced(n)))?,
            None => path.parent().unwrap_or(&path).to_path_buf(),
        };
        Ok(Program {
            sources,
            files: vec![prelude, file],
            entry: Span { start, end },
            path,
            root,
            built_in: built_in.into(),
            modules: HashMap::new(),
            folders: HashMap::new(),
            unnamed: vec![],
        })
    }

    /// Reads the files of all modules that the program uses.
    pub fn load(&mut self) -> Result<(), Error> {
        let mut diags = Vec::new();
        if let Some(own) = self.files[1].module.clone() {
            self.module(&own, &own.name, &mut diags);
        }
        let mut next = 1;
        while let Some(file) = self.files.get(next) {
            for u in file.uses.clone() {
                self.find(&u, &mut diags);
            }
            next += 1;
        }
        if diags.is_empty() {
            if self.files.iter().any(|f| f.durations) {
                self.durations();
            }
            return Ok(());
        }
        diags.sort_by_key(|d| d.span.start);
        Err(Error::Text(
            diags.iter().map(|d| self.sources.render("error", d)).collect(),
        ))
    }

    /// Loads the built-in module `time` for durations such as `5s`, which need no `use`.
    fn durations(&mut self) {
        let named = |f: &&File| f.module.as_ref().is_some_and(|n| n.name == "time");
        let (built_in, own): (Vec<&File>, Vec<_>) = (self.files.iter().filter(named))
            .partition(|f| f.module.as_ref().is_some_and(|n| n.span.start < self.entry.start));
        if !built_in.is_empty() {
            return;
        }
        let hidden = !own.is_empty();
        let mut file = self.built_in("time").expect("a built-in module");
        if hidden && let Some(n) = &mut file.module {
            // No `use` can name this, so it is not mixed up with the program's own `time`.
            n.name = "<time>".into();
        }
        self.files.push(file);
    }

    fn built_in(&self, name: &str) -> Option<File> {
        let i = BUILT_IN.iter().position(|(n, _)| *n == name)?;
        let file = parser::parse(BUILT_IN[i].1, self.built_in[i]);
        Some(file.expect("a built-in module parses"))
    }

    /// Loads what a `use` names: a module, or the one that an item is in.
    fn find(&mut self, u: &Use, diags: &mut Vec<Diag>) {
        let path = &u.path;
        let (space, _) = path.name.rsplit_once('.').unwrap_or((&path.name, ""));
        let errors = diags.len();
        if self.module(path, &path.name, diags) || space != path.name && self.module(path, space, diags) {
            return;
        }
        // A file that cannot be read may be the one that is missing.
        if diags.len() > errors {
            return;
        }
        let d = Diag::new(path.span, format!("there is no module `{space}`"));
        let file = self.root.join(parts(space));
        let file_name = shown(&file.with_extension("card"));
        let forgotten = self
            .unnamed
            .iter()
            .find(|f| f.with_extension("") == file || f.parent() == Some(&file));
        diags.push(d.help(match forgotten {
            Some(f) => format!("start `{}` with `mod {space}`", shown(f)),
            None => format!(
                "it would be in the file `{file_name}` or in the folder `{}`",
                shown(&file)
            ),
        }));
    }

    /// Loads all files of a module. Gives whether there are any.
    fn module(&mut self, at: &Ident, name: &str, diags: &mut Vec<Diag>) -> bool {
        if let Some(found) = self.modules.get(name) {
            return *found;
        }
        let place = parts(name);
        let mut paths = vec![place.with_extension("card")];
        if self.exists(&place) {
            let mut inside: Vec<_> = self.folder(&self.root.join(&place)).iter().cloned().collect();
            inside.retain(|n| n.ends_with(".card"));
            inside.sort();
            paths.extend(inside.iter().map(|n| place.join(n)));
        }
        let mut found = false;
        for path in paths {
            let full = self.root.join(&path);
            if full == self.path {
                found |= self.files[1].module.as_ref().is_some_and(|n| n.name == name);
            } else if self.exists(&path) && full.is_file() {
                found |= self.file(at, &full, name, diags);
            }
        }
        // One of the program itself hides a built-in one.
        if !found && let Some(file) = self.built_in(name) {
            self.files.push(file);
            found = true;
        }
        self.modules.insert(name.into(), found);
        found
    }

    /// Loads a file if it belongs to the module.
    fn file(&mut self, at: &Ident, path: &Path, module: &str, diags: &mut Vec<Diag>) -> bool {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                diags.push(Diag::new(at.span, format!("cannot read `{}`: {e}", shown(path))));
                return false;
            }
        };
        match parser::module(&text) {
            Ok(None) => {
                self.unnamed.push(path.into());
                return false;
            }
            // It belongs to another module that can be here.
            Ok(Some(n)) if n.name != module && root_of(path, &n.name).as_ref() == Some(&self.root) => return false,
            _ => {}
        }
        let start = self.sources.add(&shown(path), &text);
        match parser::parse(&text, start) {
            Ok(f) => match &f.module {
                Some(n) if n.name != module => diags.push(misplaced(n)),
                _ => {
                    self.files.push(f);
                    return true;
                }
            },
            Err(d) => diags.push(d),
        }
        false
    }

    /// Whether this is in the root folder, also in the case of its letters, which some systems ignore.
    fn exists(&mut self, path: &Path) -> bool {
        let mut folder = self.root.clone();
        path.iter().all(|part| {
            let there = self.folder(&folder).contains(&*part.to_string_lossy());
            folder.push(part);
            there
        })
    }

    fn folder(&mut self, path: &Path) -> &HashSet<String> {
        self.folders.entry(path.into()).or_insert_with(|| {
            let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
            entries.map(|e| e.file_name().to_string_lossy().into_owned()).collect()
        })
    }
}

/// The folder that modules start from, if the file can be in this module.
fn root_of(path: &Path, module: &str) -> Option<PathBuf> {
    let place = parts(module);
    let folder = path.parent()?;
    [folder.to_path_buf(), path.with_extension("")]
        .into_iter()
        .find(|p| p.ends_with(&place))
        .and_then(|p| p.ancestors().nth(place.iter().count()).map(Path::to_path_buf))
}

fn misplaced(module: &Ident) -> Diag {
    let place = parts(&module.name).display().to_string();
    Diag::new(
        module.span,
        format!("a file here cannot be in the module `{}`", module.name),
    )
    .help(format!(
        "move it to `{place}.card` or into the folder `{place}`, or change this line"
    ))
}

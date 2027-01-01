//! `cardinal find`: where a name is declared, and every place that uses it.

use super::*;
use crate::check::{self, Found, Target};
use crate::load::{Error, Program};
use std::collections::BTreeSet;
use std::io;

/// The places that use each declaration: the file, and where the name is in it.
type Uses = HashMap<usize, BTreeSet<(usize, u32)>>;

/// What a name stands for, as all programs say it. Each counts the places in its files together.
enum Meaning {
    /// What has this name at this place in this file.
    At(String, u32, String),
    Named(String),
}

/// A place in a file where a name is, and what it stands for.
type Note = (String, u32, Meaning);

/// Shows where the name is declared, and which of the files use it. Gives whether something was found, and all
/// of the files could be checked.
pub fn find(name: &str, files: &[String], out: &mut dyn io::Write) -> io::Result<bool> {
    let all: HashSet<&str> = files.iter().map(String::as_str).collect();
    let mut index_files = files.to_vec();
    let mut notes: Vec<Note> = Vec::new();
    // A file that several others use says the same each time.
    let mut checked: HashSet<String> = HashSet::new();
    let mut errors: Vec<String> = Vec::new();
    let mut broken: Vec<&str> = Vec::new();
    for path in files {
        if checked.contains(path) {
            continue;
        }
        let (sources, found) = match look_into(path) {
            Ok(found) => found,
            Err(new) => {
                broken.push(path);
                for e in new {
                    if !errors.contains(&e) {
                        errors.push(e);
                    }
                }
                continue;
            }
        };
        for (span, target) in found {
            let (file, _) = sources.place(span.start);
            if !all.contains(file) || checked.contains(file) {
                continue;
            }
            // In a path such as `shop.Cart`, the last part is what it names.
            let (Target::Named(full) | Target::Declared(_, full)) = &target;
            let last = full.rsplit('.').next().unwrap_or(full).to_string();
            let before = sources.text(span).rfind(&last).unwrap_or(0) as u32;
            let (file, at) = sources.place(span.start + before);
            let meaning = match target {
                Target::Named(full) => Meaning::Named(full),
                Target::Declared(at, _) => {
                    let (file, at) = sources.place(at);
                    Meaning::At(file.into(), at, last)
                }
            };
            notes.push((file.into(), at, meaning));
        }
        for file in sources.names().filter(|n| !n.starts_with('<')) {
            checked.insert(file.into());
            if !index_files.iter().any(|f| f == file) {
                index_files.push(file.into());
            }
        }
    }

    eprint!("{}", errors.join("\n"));
    if !errors.is_empty() {
        eprintln!();
    }
    let index = Index::new(&index_files);
    let uses = uses(&index, notes);
    let Matches { exact, partly } = index.matching(name);
    let mut found: Vec<usize> = exact.into_iter().chain(partly).collect();
    // The versions that types have of a trait's method show with it.
    let versions: HashSet<usize> = found.iter().flat_map(|i| index.versions(&index.decls[*i])).collect();
    found.retain(|i| !versions.contains(i));
    let places = |i: usize| -> BTreeSet<&(usize, u32)> {
        let all = std::iter::once(i).chain(index.versions(&index.decls[i]));
        all.filter_map(|i| uses.get(&i)).flatten().collect()
    };
    let (shown_ones, unused): (Vec<usize>, Vec<usize>) = found
        .into_iter()
        .partition(|i| !index.is_built_in(*i) || !places(*i).is_empty());

    // The full name tells them apart, and says what the last part of a name alone belongs to.
    let headed =
        shown_ones.len() > 1 || !name.contains('.') && shown_ones.iter().any(|i| index.decls[*i].owner.is_some());
    let mut shown = false;
    for i in shown_ones {
        let d = &index.decls[i];
        let built_in = index.is_built_in(i);
        if shown {
            writeln!(out)?;
        }
        shown = true;
        if headed {
            writeln!(out, "{}", d.full)?;
        }
        match built_in {
            true => writeln!(out, "built-in: definition: {}", index.code(d))?,
            false => writeln!(out, "{}: definition: {}", index.exactly(d.file, d.at), index.code(d))?,
        }
        for version in index
            .versions(d)
            .filter(|i| !index.is_built_in(*i))
            .map(|i| &index.decls[i])
        {
            let place = index.exactly(version.file, version.at);
            let type_ = version.owner.as_deref().unwrap_or_default();
            writeln!(out, "{place}: definition in {type_}: {}", index.code(version))?;
        }
        for (file, at) in places(i) {
            let t = &index.texts[*file];
            let line = t.text[t.line_start(*at)..].lines().next().unwrap_or_default();
            writeln!(out, "{}: {}", index.exactly(*file, *at), line.trim())?;
        }
    }
    out.flush()?;
    if !shown {
        match unused.first() {
            Some(i) => eprintln!("nothing here uses the built-in `{}`", index.decls[*i].full),
            None => eprint!("{}", index.no_such(name)),
        }
    }
    if !broken.is_empty() {
        let files = counted(&broken);
        eprintln!("\nThe uses in {files} are missing, as there is an error in what belongs to them.");
    }
    Ok(shown && broken.is_empty())
}

/// The files of a program, and what all names in them stand for.
type Noted = (Sources, Vec<(Span, Target)>);

/// Checks a file and those it uses. Gives the errors if there are any.
fn look_into(path: &str) -> Result<Noted, Vec<String>> {
    let shown = |e| match e {
        Error::Read(e) => vec![format!("error: cannot read {path}: {e}\n")],
        Error::Text(errors) => errors,
    };
    let mut program = Program::open(path).map_err(shown)?;
    program.load().map_err(shown)?;
    let Span { start, end } = program.entry;
    let found = Found::default();
    check::check(&program.files, start, Span { start: end, end }, false, Some(&found)).map_err(|diags| {
        diags
            .iter()
            .map(|d| program.sources.render("error", d))
            .collect::<Vec<_>>()
    })?;
    Ok((program.sources, found.into_inner()))
}

fn uses(index: &Index, notes: Vec<Note>) -> Uses {
    let places = by_place(index);
    let files: HashMap<&str, usize> = (0..).zip(&index.texts).map(|(i, t)| (t.name.as_str(), i)).collect();
    let mut named: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, d) in index.decls.iter().enumerate() {
        named.entry(&d.full).or_default().push(i);
    }
    let mut uses = Uses::new();
    for (file, at, meaning) in notes {
        let Some(file) = files.get(file.as_str()) else { continue };
        let found = match &meaning {
            Meaning::Named(full) => named.get(full.as_str()).cloned().unwrap_or_default(),
            Meaning::At(from, at, name) => places
                .get(&(from.as_str(), *at, name.as_str()))
                .copied()
                .into_iter()
                .collect(),
        };
        for i in found {
            uses.entry(i).or_default().insert((*file, at));
        }
    }
    uses
}

impl Index {
    /// A place as `src/player.card:12:10`.
    fn exactly(&self, file: usize, at: u32) -> String {
        let t = &self.texts[file];
        format!("{}:{}:{}", t.name, t.line(at), t.column(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::StrPart;

    /// The names that follow a `.` or stand in front of a `(`, also in the code of strings.
    fn names(toks: &[Token], out: &mut Vec<(String, Span)>) {
        for (i, t) in toks.iter().enumerate() {
            if let Tok::Str(parts) = &t.tok {
                for part in parts {
                    if let StrPart::Expr(toks) = part {
                        names(toks, out);
                    }
                }
            }
            let is = |i: Option<usize>, p: &[&str]| {
                let t = i.and_then(|i| toks.get(i));
                t.is_some_and(|t| matches!(t.tok, Tok::Punct(q) if p.contains(&q)))
            };
            let Tok::Ident(name) = &t.tok else { continue };
            let declared = i.checked_sub(1).is_some_and(|i| toks[i].tok == Tok::Kw("fn"));
            if is(i.checked_sub(1), &["."]) || is(Some(i + 1), &["("]) && !declared && name != "test" && name != "pub" {
                out.push((name.clone(), t.span));
            }
        }
    }

    /// How many names a file has that could be looked for, and those that the checker has not noted.
    fn not_noted(path: String) -> (usize, Vec<String>) {
        let Ok((_, found)) = look_into(&path) else {
            return (0, vec![]);
        };
        let text = std::fs::read_to_string(&path).unwrap();
        let start = Program::open(&path).ok().unwrap().entry.start;
        // The declarations name themselves, and a mark such as `!` is a token of its own.
        let mut places: HashSet<u32> = found.iter().flat_map(|(s, _)| [s.start, s.end, s.end - 1]).collect();
        let index = Index::new(std::slice::from_ref(&path));
        let declared = index.decls.iter().filter(|d| index.texts[d.file].name == path);
        places.extend(declared.map(|d| start + d.at));
        let mut all = Vec::new();
        names(&lexer::lex(&text, start).unwrap(), &mut all);
        let count = all.len();
        all.retain(|(_, s)| !places.contains(&s.start) && !places.contains(&s.end));
        let line = |s: Span| text[..(s.start - start) as usize].matches('\n').count() + 1;
        let missing = all.iter().map(|(name, s)| format!("{path}:{}: {name}", line(*s)));
        (count, missing.collect())
    }

    /// Every name that could be looked for must be found, in all programs of the tests.
    #[test]
    fn every_name_is_noted() {
        let files: Vec<String> = ["examples", "tests/programs/ok"]
            .iter()
            .flat_map(|folder| std::fs::read_dir(folder).unwrap())
            .map(|entry| entry.unwrap().path().display().to_string())
            .collect();
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        let results: Vec<_> = std::thread::scope(|s| {
            let parts = files.chunks(files.len().div_ceil(threads));
            let runs: Vec<_> = parts
                .map(|part| s.spawn(|| part.iter().cloned().map(not_noted).collect::<Vec<_>>()))
                .collect();
            runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
        });
        let count: usize = results.iter().map(|(count, _)| count).sum();
        let missing: Vec<String> = results.into_iter().flat_map(|(_, missing)| missing).collect();
        assert!(count > 1000);
        assert!(
            missing.is_empty(),
            "{} of {count}:\n{}",
            missing.len(),
            missing.join("\n")
        );
    }
}

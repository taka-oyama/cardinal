//! The `cardinal` command.

mod ast;
mod builtins;
mod check;
mod interp;
mod ir;
mod lexer;
mod parser;
mod source;
mod types;
mod uuid;
mod value;

use ast::Item;
use source::{Sources, Span};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "Usage:
  cardinal <file.card>         check and run a program
  cardinal run <file.card>     the same
  cardinal check <file.card>   check a program without running it
  cardinal test [path ..]      run the tests in files and folders, or in this folder
  cardinal --version           show the version";

/// What to do with the files.
enum Task {
    Run(String),
    Check(String),
    Test(Vec<String>),
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let task = match args.as_slice() {
        ["--version" | "-V"] => {
            println!("cardinal {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["check", path] => Task::Check(path.to_string()),
        ["test"] => Task::Test(vec![".".into()]),
        ["test", paths @ ..] if !paths.iter().any(|p| p.starts_with('-')) => {
            Task::Test(paths.iter().map(|p| p.to_string()).collect())
        }
        ["run", path] | [path] if !path.starts_with('-') => Task::Run(path.to_string()),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    // Deeply nested programs recurse in Rust too, so they get a large stack.
    let thread = std::thread::Builder::new()
        .stack_size(interp::STACK_SIZE)
        .spawn(move || match task {
            Task::Run(path) => run(&path),
            Task::Check(path) => Source::read(&path).is_some_and(|s| s.check(!s.has_tests()).is_some()),
            Task::Test(paths) => test(&paths),
        });
    match thread.expect("a thread can be started").join() {
        Ok(true) => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

/// A parsed file, with the prelude.
struct Source {
    sources: Sources,
    items: Vec<Item>,
    /// The part of all text that is the file's own.
    span: Span,
}

impl Source {
    /// Reads a file, and shows what is wrong if that fails.
    fn read(path: &str) -> Option<Source> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("error: cannot read {path}: {e}");
                return None;
            }
        };
        let mut sources = Sources::default();
        let prelude = include_str!("prelude.card");
        let prelude_start = sources.add("<prelude>", prelude);
        let start = sources.add(path, &text);
        let end = start + text.trim_end().len() as u32;
        let mut items = parser::parse(prelude, prelude_start).expect("the prelude parses");
        match parser::parse(&text, start) {
            Ok(i) => items.extend(i),
            Err(d) => {
                eprintln!("{}", sources.render("error", &d));
                return None;
            }
        }
        let span = Span { start, end };
        Some(Source { sources, items, span })
    }

    fn has_tests(&self) -> bool {
        self.items.iter().any(|i| matches!(i, Item::Test(_)))
    }

    /// Checks the program, and shows what is wrong with it.
    fn check(&self, needs_main: bool) -> Option<ir::Program> {
        let Span { start, end } = self.span;
        match check::check(&self.items, start, Span { start: end, end }, needs_main) {
            Ok(p) => Some(p),
            Err(diags) => {
                for d in diags {
                    eprintln!("{}", self.sources.render("error", &d));
                }
                None
            }
        }
    }
}

fn run(path: &str) -> bool {
    let Some(source) = Source::read(path) else {
        return false;
    };
    let Some(prog) = source.check(true) else {
        return false;
    };
    drop(source.items);
    let mut out = BufWriter::new(io::stdout());
    let result = interp::run(&prog, &mut out);
    let flushed = out.flush();
    match result {
        Err(p) => {
            eprint!("{}", source.sources.render("runtime error", &p.diag()));
            false
        }
        Ok(()) => flushed.is_ok(),
    }
}

/// Runs the tests in all these files and folders. Files without tests are left out.
fn test(paths: &[String]) -> bool {
    let mut files = Vec::new();
    let mut broken = 0;
    for path in paths {
        if let Err(e) = find_files(Path::new(path), &mut files) {
            eprintln!("error: cannot read {path}: {e}");
            broken += 1;
        }
    }
    let mut out = BufWriter::new(io::stdout());
    let (mut passed, mut failed) = (0, 0);
    for path in files {
        let path = path.strip_prefix(".").unwrap_or(&path).display().to_string();
        let Some(source) = Source::read(&path) else {
            broken += 1;
            continue;
        };
        if !source.has_tests() {
            continue;
        }
        let Some(prog) = source.check(false) else {
            broken += 1;
            continue;
        };
        let _ = writeln!(out, "{path}");
        for test in &prog.tests {
            match interp::run_test(&prog, test, &mut out) {
                Ok(()) => {
                    passed += 1;
                    let _ = writeln!(out, "  ✓ {}", test.name);
                }
                Err(p) => {
                    failed += 1;
                    let _ = writeln!(out, "  ✗ {}", test.name);
                    for line in source.sources.render("error", &p.diag()).lines() {
                        let _ = writeln!(out, "    {line}");
                    }
                }
            }
            // Show each result at once, since the next test may take long.
            let _ = out.flush();
        }
        let _ = writeln!(out);
    }
    let mut summary = match (passed, failed) {
        (0, 0) => "no tests found".to_string(),
        (_, 0) => format!("{passed} passed"),
        _ => format!("{passed} passed, {failed} failed"),
    };
    if broken > 0 {
        summary += &format!(", {broken} could not be tested");
    }
    let shown = writeln!(out, "{summary}").and_then(|()| out.flush());
    failed == 0 && broken == 0 && shown.is_ok()
}

/// Adds the file, or all `.card` files in the folder and those inside it, in the order of their names.
fn find_files(path: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    if !std::fs::metadata(path)?.is_dir() {
        files.push(path.into());
        return Ok(());
    }
    let mut entries = std::fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let hidden = e.file_name().to_string_lossy().starts_with('.');
        // A link to a folder could lead back here, so only real ones are entered.
        if e.file_type()?.is_dir() {
            if !hidden {
                find_files(&e.path(), files)?;
            }
        } else if e.path().extension().is_some_and(|x| x == "card") && e.path().is_file() {
            files.push(e.path());
        }
    }
    Ok(())
}

//! The Cardinal language interpreter library.

mod check;
mod front;
mod http;
mod stdlib;
mod vm;

pub(crate) use front::{ast, lexer, load, parser, source};
pub(crate) use http::{cache, client, cookies, packed, server, uri};
pub(crate) use stdlib::{bell, input, json, rand, reflect, regex, signals, time, uuid, zone};
pub(crate) use vm::{builtins, bytecode, compile, deep, hash, inline, ir, scopes, types, value};

use ast::Item;
use load::Program;
use source::Span;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub const STACK_SIZE: usize = vm::STACK_SIZE;

const USAGE: &str = "Usage:
  cardinal <file.card> [arg ..]       check and run a program, which gets the arguments
  cardinal run <file.card> [arg ..]   the same
  cardinal check <file.card>          check a program without running it
  cardinal test [path ..]             run the tests in files and folders, or in this folder
    --only <text>                     only those with the text in their name
    --quiet                           show only the tests that fail
  cardinal --version                  show the version";

/// What to do with the files.
enum Task {
    /// The file, and the arguments for the program.
    Run(String, Vec<OsString>),
    Check(String),
    Test(Tests),
}

/// Which tests to run, and how to show them.
#[derive(Default)]
struct Tests {
    paths: Vec<String>,
    /// A part of the names of those to run.
    only: Option<String>,
    /// Shows only those that fail.
    quiet: bool,
}

impl Tests {
    /// Reads what follows `cardinal test`. Gives nothing if it makes no sense.
    fn parse(words: &[&str]) -> Option<Tests> {
        let mut tests = Tests::default();
        let mut words = words.iter();
        while let Some(&word) = words.next() {
            match word {
                "--only" if tests.only.is_none() => tests.only = Some(words.next()?.to_string()),
                "--quiet" => tests.quiet = true,
                _ if word.starts_with('-') => return None,
                _ => tests.paths.push(word.into()),
            }
        }
        if tests.paths.is_empty() {
            tests.paths.push(".".into());
        }
        Some(tests)
    }

    fn include(&self, name: &str) -> bool {
        self.only.as_ref().is_none_or(|text| name.contains(text))
    }
}

/// Entry point for the `cardinal` CLI binary.
pub fn cli() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let words: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let task = match words.as_slice() {
        ["--version" | "-V"] => {
            println!("cardinal {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["check", path] if !path.starts_with('-') => Task::Check(path.to_string()),
        ["test", rest @ ..] => match Tests::parse(rest) {
            Some(tests) => Task::Test(tests),
            None => return usage(),
        },
        // All that follows the file is for the program, also what looks like an option of this command.
        ["run", path, rest @ ..] if !path.starts_with('-') => {
            Task::Run(path.to_string(), args.split_off(args.len() - rest.len()))
        }
        // A command that is not complete is not a file.
        ["run" | "check", ..] => return usage(),
        [path, rest @ ..] if !path.starts_with('-') => {
            Task::Run(path.to_string(), args.split_off(args.len() - rest.len()))
        }
        _ => return usage(),
    };
    // Deeply nested programs recurse in Rust too, so they get a large stack.
    let thread = std::thread::Builder::new()
        .stack_size(vm::STACK_SIZE)
        .spawn(move || match task {
            Task::Run(path, args) => run(&path, &args).unwrap_or_else(|errors| {
                report(Err(errors));
                vm::EXIT_FAILURE
            }),
            Task::Check(path) => u8::from(!report(only_check(&path))),
            Task::Test(tests) => u8::from(!test(&tests)),
        });
    // Without a result, the interpreter itself has crashed.
    let code = thread.expect("a thread can be started").join();
    code.unwrap_or(vm::EXIT_PANIC).into()
}

/// Loads, checks, and compiles `path` in-process, returning rendered compiler errors if any fail.
/// Returns `None` if the program compiles cleanly (and therefore needs to be executed).
pub fn compile_errors(path: &str) -> Option<String> {
    let program = match load(path, None) {
        Ok(Some(p)) => p,
        Ok(None) => return None,
        Err(errors) => return Some(errors.join("\n")),
    };
    let mut prog = match check(&program, true) {
        Ok(p) => p,
        Err(errors) => return Some(errors.join("\n")),
    };
    scopes::close(&mut prog);
    inline::inline(&mut prog);
    let sources = program.sources;
    drop(program.files);
    match compile::compile(&prog) {
        Ok(_) => None,
        Err(d) => Some(sources.render("error", &d)),
    }
}

/// Shows how to call the command, for a call that makes no sense.
fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::FAILURE
}

/// Reads a file and those it uses. Gives nothing for a file without any of the `tests`, if only
/// those matter.
fn load(path: &str, tests: Option<&Tests>) -> Result<Option<Program>, Vec<String>> {
    let shown = |e| match e {
        load::Error::Read(e) => vec![format!("error: cannot read {path}: {e}\n")],
        load::Error::Text(errors) => errors,
    };
    let mut program = Program::open(path).map_err(shown)?;
    if tests.is_some_and(|tests| !has_tests(&program, tests)) {
        return Ok(None);
    }
    program.load().map_err(shown)?;
    Ok(Some(program))
}

fn has_tests(program: &Program, tests: &Tests) -> bool {
    let entry = &program.files[check::ENTRY];
    entry
        .items
        .iter()
        .any(|i| matches!(i, Item::Test(f) if tests.include(&f.name.name)))
}

/// Checks a program, or gives what is wrong with it.
fn check(program: &Program, needs_main: bool) -> Result<ir::Program, Vec<String>> {
    let Span { start, end } = program.entry;
    check::check(&program.files, start, Span { start: end, end }, needs_main)
        .map_err(|diags| diags.iter().map(|d| program.sources.render("error", d)).collect())
}

fn only_check(path: &str) -> Result<(), Vec<String>> {
    let Some(program) = load(path, None)? else {
        return Ok(());
    };
    // A file with a module or tests is a part of a program.
    let part = has_tests(&program, &Tests::default()) || program.files[check::ENTRY].module.is_some();
    check(&program, !part).map(|_| ())
}

/// Runs a program and shows the error that it stops with. Gives its exit code, or what is wrong
/// with it if it cannot run.
fn run(path: &str, args: &[OsString]) -> Result<u8, Vec<String>> {
    let Some(program) = load(path, None)? else {
        return Ok(vm::EXIT_OK);
    };
    let mut prog = check(&program, true)?;
    scopes::close(&mut prog);
    inline::inline(&mut prog);
    let sources = program.sources;
    drop(program.files);
    let code = compile::compile(&prog).map_err(|d| vec![sources.render("error", &d)])?;
    let mut out = BufWriter::new(io::stdout());
    let (code, error) = vm::run(&code, args, &sources, &mut out);
    let flushed = out.flush();
    if let Some(p) = error {
        eprint!("{}", sources.render("runtime error", &p.diag()));
    } else if flushed.is_err() {
        // `print` stops the program for this too, if it is what notices.
        return Ok(vm::EXIT_PANIC);
    }
    Ok(code)
}

/// Shows errors and tells whether there were none.
fn report(result: Result<(), Vec<String>>) -> bool {
    let Err(errors) = result else {
        return true;
    };
    eprint!("{}", errors.join("\n"));
    false
}

/// Runs the tests in files and folders. Files without any to run are left out.
fn test(tests: &Tests) -> bool {
    let mut files = Vec::new();
    let mut broken = 0;
    for path in &tests.paths {
        if let Err(e) = find_files(Path::new(path), &mut files) {
            eprintln!("error: cannot read {path}: {e}");
            broken += 1;
        }
    }
    let mut out = BufWriter::new(io::stdout());
    let (mut passed, mut failed) = (0, 0);
    // Files that share a broken one would all show its errors.
    let mut seen = HashSet::new();
    for path in files {
        let path = path.strip_prefix(".").unwrap_or(&path).display().to_string();
        let checked = match load(&path, Some(tests)) {
            Ok(None) => continue,
            Ok(Some(program)) => check(&program, false).map(|prog| (program.sources, prog)),
            Err(errors) => Err(errors),
        };
        let (sources, mut prog) = match checked {
            Ok(p) => p,
            Err(mut errors) => {
                broken += 1;
                errors.retain(|e| seen.insert(e.clone()));
                report(Err(errors));
                continue;
            }
        };
        scopes::close(&mut prog);
        inline::inline(&mut prog);
        let code = match compile::compile(&prog) {
            Ok(code) => code,
            Err(d) => {
                broken += 1;
                report(Err(vec![sources.render("error", &d)]));
                continue;
            }
        };
        // With `quiet`, a file shows once one of its tests fails.
        let mut named = !tests.quiet;
        if named {
            let _ = writeln!(out, "{path}");
        }
        let all = prog.tests.iter().zip(&code.tests);
        for (test, call) in all.filter(|(t, _)| t.file == check::ENTRY && tests.include(&t.name)) {
            // What a test prints only matters then if it fails.
            let mut printed = Vec::new();
            let to: &mut dyn Write = if tests.quiet { &mut printed } else { &mut out };
            match vm::run_test(&code, call, &sources, to) {
                Ok(()) => {
                    passed += 1;
                    if !tests.quiet {
                        let _ = writeln!(out, "  ✓ {}", test.name);
                    }
                }
                Err(p) => {
                    failed += 1;
                    if !named {
                        named = true;
                        let _ = writeln!(out, "{path}");
                    }
                    let _ = out.write_all(&printed);
                    let _ = writeln!(out, "  ✗ {}", test.name);
                    for line in sources.render("error", &p.diag()).lines() {
                        let _ = writeln!(out, "    {line}");
                    }
                }
            }
            // Show each result at once, since the next test may take long.
            let _ = out.flush();
        }
        if !tests.quiet {
            let _ = writeln!(out);
        }
    }
    // A text that no name has is most likely a mistake, so it must not look like a success.
    let missed = tests.only.as_ref().filter(|_| passed + failed == 0);
    let mut summary = match (passed, failed) {
        _ if let Some(text) = missed => format!("no tests found with {text:?} in their name"),
        (0, 0) => "no tests found".to_string(),
        (_, 0) => format!("{passed} passed"),
        _ => format!("{passed} passed, {failed} failed"),
    };
    if broken > 0 {
        summary += &format!(", {broken} could not be tested");
    }
    let shown = writeln!(out, "{summary}").and_then(|()| out.flush());
    failed == 0 && broken == 0 && missed.is_none() && shown.is_ok()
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
        } else if !hidden && e.path().extension().is_some_and(|x| x == "card") && e.path().is_file() {
            files.push(e.path());
        }
    }
    Ok(())
}

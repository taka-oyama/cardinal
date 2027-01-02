//! The Cardinal language interpreter library.

mod check;
mod docs;
mod front;
mod http;
mod stdlib;
mod vm;

pub(crate) use front::{ast, format, lexer, load, parser, source};
pub(crate) use http::{cache, client, cookies, packed, server, uri};
pub(crate) use stdlib::{
    accounts, bell, digest, files, glob, input, json, natural, path, rand, reflect, regex, signals, time, uuid, zone,
};
pub(crate) use vm::{builtins, bytecode, compile, deep, hash, heap, inline, ir, scopes, types, value};

use ast::Item;
use load::Program;
use source::{Diag, Span};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub const STACK_SIZE: usize = vm::STACK_SIZE;

const USAGE: &str = "Usage:
  cardinal [option ..] <file.card> [arg ..]       check and run a program, which gets the arguments
  cardinal run [option ..] <file.card> [arg ..]   the same
    --stacktrace                                  show a stack trace on runtime errors (also CARDINAL_STACKTRACE)
    --no-stacktrace                               do not show a stack trace on runtime errors
    --inline, --no-inline                         turn function inlining on or off (also CARDINAL_INLINE; off with --stacktrace)
  cardinal check [path ..]                        check files and folders, or this folder, without running anything
    --deny-warnings                               fail if there are warnings
    --deny-deprecations                           fail if something deprecated is used
  cardinal test [path ..]                         run the tests in files and folders, or in this folder
    --only <text>                                 only those with the text in their name
    --quiet                                       show only the tests that fail
    --stacktrace                                  show a stack trace on test errors (also CARDINAL_STACKTRACE)
    --no-stacktrace                               do not show a stack trace on test errors
    --inline, --no-inline                         turn function inlining on or off (also CARDINAL_INLINE; off with --stacktrace)
  cardinal doc [path|name ..]                     show files and folders, or this folder, without the code in them, or
                                                  what a name such as Player.heal! or str.trim stands for
    --pub                                         leave out what is not pub
  cardinal find <name> [path ..]                  show where a name is declared, and where files and folders, or this
                                                  folder, use it
  cardinal fmt [path ..]                          lay out files and folders, or this folder, in the one style
    --check                                       change nothing, and list the files that would change
  cardinal --version                              show the version";

/// Options for running programs and tests.
#[derive(Clone, Copy, Default)]
struct RunOpts {
    stacktrace: Option<bool>,
    inline: Option<bool>,
}

/// Resolved options for running programs and tests.
#[derive(Clone, Copy)]
struct RuntimeOpts {
    stacktrace: bool,
    inline: bool,
}

impl RunOpts {
    fn take_flag(&mut self, word: &str) -> bool {
        match word {
            "--stacktrace" => self.stacktrace = Some(true),
            "--no-stacktrace" => self.stacktrace = Some(false),
            "--inline" => self.inline = Some(true),
            "--no-inline" => self.inline = Some(false),
            _ => return false,
        }
        true
    }

    fn resolve(self) -> Result<RuntimeOpts, String> {
        let stacktrace = match self.stacktrace {
            Some(v) => v,
            None => env_bool("CARDINAL_STACKTRACE")?.unwrap_or(false),
        };
        let inline = match self.inline {
            Some(v) => v,
            None => env_bool("CARDINAL_INLINE")?.unwrap_or(!stacktrace),
        };
        Ok(RuntimeOpts { stacktrace, inline })
    }
}

fn env_bool(name: &str) -> Result<Option<bool>, String> {
    match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("error: `{name}` is not valid UTF-8\n")),
        Ok(s) if s.is_empty() => Ok(None),
        Ok(s) if s.eq_ignore_ascii_case("1") || s.eq_ignore_ascii_case("true") => Ok(Some(true)),
        Ok(s) if s.eq_ignore_ascii_case("0") || s.eq_ignore_ascii_case("false") => Ok(Some(false)),
        Ok(s) => Err(format!("error: `{name}` must be 0, 1, false or true, not {s:?}\n")),
    }
}

fn parse_run(words: &[&str], args: &mut Vec<OsString>) -> Option<(String, Vec<OsString>, RunOpts)> {
    let mut opts = RunOpts::default();
    for (i, &word) in words.iter().enumerate() {
        if opts.take_flag(word) {
            continue;
        }
        if word.starts_with('-') {
            return None;
        }
        let rest_len = words.len() - i - 1;
        let prog_args = args.split_off(args.len() - rest_len);
        return Some((word.to_string(), prog_args, opts));
    }
    None
}

/// What to do with the files.
enum Task {
    /// The file, the arguments for the program, and runtime options.
    Run(String, Vec<OsString>, RuntimeOpts),
    Check(Check),
    Test(Tests, RuntimeOpts),
    Doc(Doc),
    /// The name, and the files and folders.
    Find(String, Vec<String>),
    Format(Format),
}

/// What to show the declarations of.
#[derive(Default)]
struct Doc {
    paths: Vec<String>,
    names: Vec<String>,
    /// Leaves out what is not `pub`.
    public: bool,
}

impl Doc {
    /// Reads what follows `cardinal doc`. Gives nothing if it makes no sense.
    fn parse(words: &[&str]) -> Option<Doc> {
        let mut doc = Doc::default();
        for &word in words {
            match word {
                "--pub" => doc.public = true,
                _ if word.starts_with('-') => return None,
                _ if docs::is_path(word) => doc.paths.push(word.into()),
                _ => doc.names.push(word.into()),
            }
        }
        if doc.paths.is_empty() && doc.names.is_empty() {
            doc.paths.push(".".into());
        }
        Some(doc)
    }
}

/// Which files to check.
#[derive(Default)]
struct Check {
    paths: Vec<String>,
    /// Whether warnings make it fail.
    deny_warnings: bool,
    /// The same for the uses of what is deprecated.
    deny_deprecations: bool,
}

impl Check {
    /// Reads what follows `cardinal check`. Gives nothing if it makes no sense.
    fn parse(words: &[&str]) -> Option<Check> {
        let mut check = Check::default();
        for &word in words {
            match word {
                "--deny-warnings" => check.deny_warnings = true,
                "--deny-deprecations" => check.deny_deprecations = true,
                _ if word.starts_with('-') => return None,
                _ => check.paths.push(word.into()),
            }
        }
        if check.paths.is_empty() {
            check.paths.push(".".into());
        }
        Some(check)
    }
}

/// Which files to format.
#[derive(Default)]
struct Format {
    paths: Vec<String>,
    /// Only lists the files that would change.
    check: bool,
}

impl Format {
    /// Reads what follows `cardinal fmt`. Gives nothing if it makes no sense.
    fn parse(words: &[&str]) -> Option<Format> {
        let mut format = Format::default();
        for &word in words {
            match word {
                "--check" => format.check = true,
                _ if word.starts_with('-') => return None,
                _ => format.paths.push(word.into()),
            }
        }
        if format.paths.is_empty() {
            format.paths.push(".".into());
        }
        Some(format)
    }
}

/// Which tests to run, and how to show them.
#[derive(Default)]
struct Tests {
    paths: Vec<String>,
    /// A part of the names of those to run.
    only: Option<String>,
    /// Shows only those that fail.
    quiet: bool,
    opts: RunOpts,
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
                _ if tests.opts.take_flag(word) => {}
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
    let start = vm::Start::now();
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
        ["check", rest @ ..] => match Check::parse(rest) {
            Some(check) => Task::Check(check),
            None => return usage(),
        },
        ["test", rest @ ..] => match Tests::parse(rest) {
            Some(tests) => match tests.opts.resolve() {
                Ok(opts) => Task::Test(tests, opts),
                Err(e) => {
                    eprint!("{e}");
                    return ExitCode::FAILURE;
                }
            },
            None => return usage(),
        },
        ["doc", rest @ ..] => match Doc::parse(rest) {
            Some(doc) => Task::Doc(doc),
            None => return usage(),
        },
        ["find", name, paths @ ..] if [name].into_iter().chain(paths).all(|w| !w.starts_with('-')) => {
            let paths = if paths.is_empty() { &["."] } else { paths };
            Task::Find(name.to_string(), paths.iter().map(|p| p.to_string()).collect())
        }
        ["fmt", rest @ ..] => match Format::parse(rest) {
            Some(format) => Task::Format(format),
            None => return usage(),
        },
        // All that follows the file is for the program, also what looks like an option of this command.
        ["run", rest @ ..] => match parse_run(rest, &mut args) {
            Some((path, prog_args, opts)) => match opts.resolve() {
                Ok(opts) => Task::Run(path, prog_args, opts),
                Err(e) => {
                    eprint!("{e}");
                    return ExitCode::FAILURE;
                }
            },
            None => return usage(),
        },
        // A command that is not complete is not a file.
        ["find", ..] => return usage(),
        rest => match parse_run(rest, &mut args) {
            Some((path, prog_args, opts)) => match opts.resolve() {
                Ok(opts) => Task::Run(path, prog_args, opts),
                Err(e) => {
                    eprint!("{e}");
                    return ExitCode::FAILURE;
                }
            },
            None => return usage(),
        },
    };
    // Deeply nested programs recurse in Rust too, so they get a large stack.
    let thread = std::thread::Builder::new()
        .stack_size(vm::STACK_SIZE)
        .spawn(move || match task {
            Task::Run(path, args, opts) => run(&path, &args, start, opts).unwrap_or_else(|errors| {
                report(Err(errors));
                vm::EXIT_FAILURE
            }),
            Task::Check(task) => u8::from(!check_all(&task)),
            Task::Test(tests, opts) => u8::from(!test(&tests, start, opts)),
            Task::Doc(task) => u8::from(!doc(&task)),
            Task::Find(name, paths) => u8::from(!find(&name, &paths)),
            Task::Format(format) => u8::from(!format_files(&format)),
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

/// Checks a program. Gives it, or what is wrong with it.
fn check(program: &Program, needs_main: bool) -> Result<ir::Program, Vec<String>> {
    check_with(program, needs_main, None).map(|(prog, _)| prog)
}

fn check_with(
    program: &Program,
    needs_main: bool,
    found: Option<&check::Found>,
) -> Result<(ir::Program, check::Notices), Vec<String>> {
    let Span { start, end } = program.entry;
    check::check(&program.files, start, Span { start: end, end }, needs_main, found)
        .map_err(|diags| diags.iter().map(|d| program.sources.render("error", d)).collect())
}

/// Checks a file and those it uses, and gives their warnings and the uses of what is deprecated.
fn only_check(path: &str, needs_main: bool) -> Result<[Vec<String>; 2], Vec<String>> {
    let Some(program) = load(path, None)? else {
        return Ok([vec![], vec![]]);
    };
    // A file with a module or tests is a part of a program.
    let part = has_tests(&program, &Tests::default()) || program.files[check::ENTRY].module.is_some();
    let (_, notices) = check_with(&program, needs_main && !part, Some(&check::Found::default()))?;
    let shown = |kind: &str, all: Vec<Diag>| all.iter().map(|d| program.sources.render(kind, d)).collect();
    Ok([
        shown("warning", notices.warnings),
        shown("deprecated", notices.deprecations),
    ])
}

/// Checks all these files and folders, and tells whether nothing is wrong. Only a file that is
/// checked alone needs a `main`, as others may not be there to run.
fn check_all(task: &Check) -> bool {
    let (files, unread) = find_shown(&task.paths);
    let alone = matches!(&task.paths[..], [path] if !Path::new(path).is_dir());
    // The errors, the warnings and the uses of what is deprecated.
    let mut counts = [unread, 0, 0];
    // A file that several others use would show the same each time.
    let mut seen = HashSet::new();
    for path in &files {
        let found = match only_check(path, alone) {
            Ok([warnings, deprecations]) => [vec![], warnings, deprecations],
            Err(errors) => [errors, vec![], vec![]],
        };
        for (count, texts) in counts.iter_mut().zip(found) {
            for text in texts {
                if !seen.contains(&text) {
                    if !seen.is_empty() {
                        eprintln!();
                    }
                    eprint!("{text}");
                    *count += 1;
                    seen.insert(text);
                }
            }
        }
    }
    let [errors, warnings, deprecations] = counts;
    let mut shown = true;
    if !alone {
        let counted = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        let mut summary = match files.len() {
            0 => "no files found".to_string(),
            n => format!("{} checked", counted(n, "file")),
        };
        let problems = [(errors, "error"), (warnings, "warning"), (deprecations, "deprecation")];
        for (i, (n, what)) in problems.into_iter().filter(|(n, _)| *n > 0).enumerate() {
            summary += if i == 0 { ": " } else { ", " };
            summary += &counted(n, what);
        }
        shown = writeln!(io::stdout(), "{summary}").is_ok();
    }
    let denied = warnings > 0 && task.deny_warnings || deprecations > 0 && task.deny_deprecations;
    errors == 0 && !denied && shown
}

/// Runs a program and shows the error that it stops with. Gives its exit code, or what is wrong
/// with it if it cannot run.
fn run(path: &str, args: &[OsString], start: vm::Start, opts: RuntimeOpts) -> Result<u8, Vec<String>> {
    let Some(program) = load(path, None)? else {
        return Ok(vm::EXIT_OK);
    };
    let mut prog = check(&program, true)?;
    scopes::close(&mut prog);
    if opts.inline {
        inline::inline(&mut prog);
    }
    let sources = program.sources;
    drop(program.files);
    let code = compile::compile(&prog).map_err(|d| vec![sources.render("error", &d)])?;
    let launch = vm::Launch {
        path: &program.path,
        args: Some(args),
        start,
        stacktrace: opts.stacktrace,
    };
    let mut out = BufWriter::new(io::stdout());
    let (code, error) = vm::run(&code, launch, &sources, &mut out);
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
fn test(tests: &Tests, start: vm::Start, opts: RuntimeOpts) -> bool {
    let (files, mut broken) = find_all(&tests.paths);
    let mut out = BufWriter::new(io::stdout());
    let (mut passed, mut failed) = (0, 0);
    // Files that share a broken one would all show its errors.
    let mut seen = HashSet::new();
    for path in files {
        let path = path.strip_prefix(".").unwrap_or(&path).display().to_string();
        let checked = match load(&path, Some(tests)) {
            Ok(None) => continue,
            Ok(Some(program)) => check(&program, false).map(|prog| (program.sources, program.path, prog)),
            Err(errors) => Err(errors),
        };
        let (sources, file, mut prog) = match checked {
            Ok(p) => p,
            Err(mut errors) => {
                broken += 1;
                errors.retain(|e| seen.insert(e.clone()));
                report(Err(errors));
                continue;
            }
        };
        scopes::close(&mut prog);
        if opts.inline {
            inline::inline(&mut prog);
        }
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
        let launch = vm::Launch {
            path: &file,
            args: None,
            start,
            stacktrace: opts.stacktrace,
        };
        let all = prog.tests.iter().zip(&code.tests);
        for (test, call) in all.filter(|(t, _)| t.file == check::ENTRY && tests.include(&t.name)) {
            // What a test prints only matters then if it fails.
            let mut printed = Vec::new();
            let to: &mut dyn Write = if tests.quiet { &mut printed } else { &mut out };
            match vm::run_test(&code, call, launch, &sources, to) {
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

/// Finds the files in all these paths, and shows and counts the paths that cannot be read.
fn find_all(paths: &[String]) -> (Vec<PathBuf>, usize) {
    let mut files = Vec::new();
    let mut unread = 0;
    for path in paths {
        if let Err(e) = find_files(Path::new(path), &mut files) {
            eprintln!("error: cannot read {path}: {e}");
            unread += 1;
        }
    }
    (files, unread)
}

/// The same, named as in the messages of a file that uses them. A file in several of the paths is there once.
fn find_shown(paths: &[String]) -> (Vec<String>, usize) {
    let (found, unread) = find_all(paths);
    let mut seen = HashSet::new();
    let files = found.iter().map(|p| load::shown(p)).filter(|p| seen.insert(p.clone()));
    (files.collect(), unread)
}

/// Shows what is declared in files and folders, or under a name. Gives whether all of it was found.
fn doc(task: &Doc) -> bool {
    let mut out = BufWriter::new(io::stdout());
    let mut show = || {
        let mut all = true;
        if !task.paths.is_empty() {
            let (files, unread) = find_shown(&task.paths);
            all = docs::show_files(&files, task.public, &mut out)? && unread == 0;
        }
        if !task.names.is_empty() {
            if !task.paths.is_empty() {
                writeln!(out)?;
            }
            let (files, _) = find_shown(&[".".into()]);
            all &= docs::show_names(&task.names, &docs::Index::new(&files), task.public, &mut out)?;
        }
        out.flush()?;
        io::Result::Ok(all)
    };
    show().unwrap_or(false)
}

/// Shows where a name is declared and used. Gives whether it is, and whether all files could be checked.
fn find(name: &str, paths: &[String]) -> bool {
    let (files, unread) = find_shown(paths);
    let mut out = BufWriter::new(io::stdout());
    let found = docs::find(name, &files, &mut out).and_then(|all| out.flush().map(|()| all));
    found.unwrap_or(false) && unread == 0
}

/// Formats files and folders, and shows the names of those that change. Gives whether all is well, which
/// with `check` means that none would change. A file with an error in its syntax stays as it is.
fn format_files(task: &Format) -> bool {
    let (files, unread) = find_all(&task.paths);
    let mut errors = Vec::new();
    let mut out = io::stdout().lock();
    let mut changes = false;
    for path in files {
        let path = path.strip_prefix(".").unwrap_or(&path);
        let shown = path.display();
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) => {
                errors.push(format!("error: cannot read {shown}: {e}\n"));
                continue;
            }
        };
        let new = match format::format(&text) {
            Ok(new) => new,
            Err(d) => {
                let mut sources = source::Sources::default();
                sources.add(&shown.to_string(), &text);
                errors.push(sources.render("error", &d));
                continue;
            }
        };
        if new == text {
            continue;
        }
        if !task.check
            && let Err(e) = std::fs::write(path, new)
        {
            errors.push(format!("error: cannot write {shown}: {e}\n"));
            continue;
        }
        changes = true;
        if writeln!(out, "{shown}").is_err() {
            return false;
        }
    }
    let result = if errors.is_empty() { Ok(()) } else { Err(errors) };
    report(result) && unread == 0 && !(task.check && changes)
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

//! Runs the programs in `tests/programs`, the examples, the code in `docs/spec.md` and `README.md`, and what the
//! `///` comments in `src/stdlib` show.
//!
//! `//> text` is a line the program must print, in order. `//! text` is part of what it must write
//! to standard error, which is the error it stops with or comes from `eprint`. `//= exit code 2` is
//! the exit code it must end with, where that does not follow from the rest. A `//>` alone is an empty line.
//! Spaces at the end of a printed line do not count, as `cardinal fmt` removes them from the comments.
//!
//! Set `CARDINAL_TEST=<substring>` to run only matching `.card` files or Markdown blocks.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Serializes tests that bind fixed localhost ports via `http.serve(...)` so parallel runs never collide.
static SERVER_LOCK: Mutex<()> = Mutex::new(());

fn filter() -> Option<String> {
    std::env::var("CARDINAL_TEST").ok().filter(|s| !s.is_empty())
}

/// Runs `items` in parallel across worker threads with Cardinal's stack size, returning failures in input order.
fn run_parallel<T: Send + Sync, F: Fn(&T) -> Option<String> + Sync>(items: &[T], f: F) -> Vec<String> {
    if items.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(items.len());
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<String>>> = (0..items.len()).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..workers {
            std::thread::Builder::new()
                .stack_size(cardinal::STACK_SIZE)
                .spawn_scoped(s, || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= items.len() {
                            break;
                        }
                        if let Some(fail) = f(&items[i]) {
                            *results[i].lock().unwrap() = Some(fail);
                        }
                    }
                })
                .expect("worker thread starts");
        }
    });
    results.into_iter().filter_map(|m| m.into_inner().unwrap()).collect()
}

/// Evaluates captured `(status, stdout, stderr)` against the expectations in `text`.
fn check_output(text: &str, status_code: Option<i32>, status_text: &str, stdout: &str, stderr: &str) -> Option<String> {
    let marked = |mark: &str| -> Vec<String> {
        text.lines()
            .filter_map(|l| {
                let text = l.split_once(mark).map(|(_, s)| s);
                text.or_else(|| l.ends_with(mark.trim_end()).then_some(""))
            })
            .map(str::to_string)
            .collect()
    };
    let (want, errors) = (marked("//> "), marked("//! "));
    let code = marked("//= exit code ").first().map(|c| c.parse::<i32>().unwrap());
    if want.is_empty() && errors.is_empty() && code.is_none() {
        return Some("it expects nothing\n".into());
    }
    // An error repeats the source line, whose own `//!` mark must not count as a match.
    let shown: Vec<&str> = stderr.lines().map(|l| l.split("//! ").next().unwrap_or(l)).collect();
    let shown = shown.join("\n");
    let code = code.unwrap_or(match shown.split_once("runtime error: ") {
        _ if errors.is_empty() => 0,
        Some((_, e)) if !e.starts_with("main returned err(") => 101,
        _ if shown.lines().any(|l| l.starts_with("error: ")) => 1,
        // It only used `eprint`.
        None => 0,
        _ => 1,
    });
    let ok = stdout.lines().map(str::trim_end).eq(want.iter().map(|l| l.trim_end()))
        && errors.iter().all(|e| shown.contains(e.as_str()))
        && status_code == Some(code);
    (!ok).then(|| format!("-- {status_text}, not {code}\n-- stdout\n{stdout}-- stderr\n{stderr}"))
}

/// Runs the program at `path`, whose text is `text`, and says what is wrong if it does not do what it should.
fn failure(path: &Path, text: &str) -> Option<String> {
    let has_want = text.contains("//> ");
    let has_errors = text.contains("//! ");
    let has_code = text.contains("//= exit code ");
    if !has_want && !has_errors && !has_code {
        return Some("it expects nothing\n".into());
    }
    // Compile-error tests can run directly in-process with the cached prelude, avoiding ~1,000 subprocess spawns.
    if !has_want
        && has_errors
        && !has_code
        && let Some(stderr) = cardinal::compile_errors(path.to_str().unwrap())
    {
        return check_output(text, Some(1), "exit status: 1", "", &stderr);
    }
    let _guard = text.contains("http.serve(").then(|| SERVER_LOCK.lock().unwrap());
    let mut command = Command::new(env!("CARGO_BIN_EXE_cardinal"));
    if text.contains("use fs") {
        // It gets an empty folder of its own for its files.
        let name = path.to_str().unwrap().replace(['/', '\\', ':'], "_");
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("files").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        command.current_dir(dir);
    }
    let out = command
        .arg(path)
        // The spec shows what happens without these.
        .env_remove("PORT")
        .env_remove("DATABASE_URL")
        .env_remove("API_KEY")
        .env_remove("OLD_API_KEY")
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    );
    check_output(text, out.status.code(), &out.status.to_string(), &stdout, &stderr)
}

fn no_failures(count: usize, filtered: bool, failures: Vec<String>) {
    if !filtered {
        assert!(count > 0);
    }
    assert!(
        failures.is_empty(),
        "{} of {count} failed\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn run_dir(dir: &str) {
    let filter = filter();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    paths.sort();
    let mut jobs = Vec::new();
    for path in paths {
        if path.is_dir() {
            continue;
        }
        if let Some(ref f) = filter
            && !path.to_string_lossy().contains(f.as_str())
        {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        // The programs use this file.
        if text.starts_with("mod ") && !text.contains("//! ") {
            continue;
        }
        // A server goes on forever. `test_command` runs its tests.
        if text.contains("\n  http.serve") {
            continue;
        }
        jobs.push((path, text));
    }
    let failures = run_parallel(&jobs, |(path, text)| {
        failure(path, text).map(|f| format!("== {}\n{f}", path.display()))
    });
    no_failures(jobs.len(), filter.is_some(), failures);
}

#[test]
fn programs_that_work() {
    run_dir("tests/programs/ok");
}

#[test]
fn programs_that_fail() {
    run_dir("tests/programs/fail");
}

#[test]
fn programs_in_several_files() {
    run_dir("tests/projects/ok");
    run_dir("tests/projects/fail");
}

#[test]
fn examples() {
    run_dir("examples");
}

/// Runs the code blocks in a Markdown file that name no language. One without a `main` holds statements
/// of it, and a line such as `// shop/cart.card` starts another file.
fn run_blocks(file: &str) {
    let filter = filter();
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(file);
    let mut jobs = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((i, fence)) = lines.next() {
        if !fence.starts_with("```") {
            continue;
        }
        let block: Vec<&str> = lines.by_ref().map(|(_, l)| l).take_while(|l| *l != "```").collect();
        if fence != "```" {
            continue;
        }
        let label = format!("{file}:{}", i + 1);
        if let Some(ref f) = filter
            && !label.contains(f.as_str())
        {
            continue;
        }
        let mut files = vec![("main.card", String::new())];
        for line in &block {
            match line.strip_prefix("// ").filter(|name| name.ends_with(".card")) {
                Some(name) => files.push((name, String::new())),
                None => files.last_mut().unwrap().1 += &format!("{line}\n"),
            }
        }
        if files.len() > 1 {
            files.remove(0);
        } else if !files[0].1.contains("fn main()") {
            files[0].1 = format!("fn main() {{\n{}}}\n", files[0].1);
        }
        let dir = root.join(format!("line_{}", i + 1));
        for (name, text) in &files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let main = files.into_iter().find(|(name, _)| *name == "main.card").unwrap().1;
        jobs.push((label, dir, main));
    }
    let failures = run_parallel(&jobs, |(label, dir, main)| {
        // A server goes on forever, so only its tests run.
        if !main.contains("\n  http.serve")
            && let Some(f) = failure(&dir.join("main.card"), main)
        {
            return Some(format!("== {label}\n{f}"));
        }
        // Running a program leaves out its tests.
        if main.contains("\ntest(") {
            let (out, errors, ok) = run_tests(&[dir.to_str().unwrap()]);
            if !ok {
                return Some(format!("== {label}\n{out}{errors}"));
            }
        }
        None
    });
    no_failures(jobs.len(), filter.is_some(), failures);
}

#[test]
fn spec() {
    run_blocks("docs/spec.md");
}

#[test]
fn readme() {
    run_blocks("README.md");
}

#[test]
fn agents() {
    run_blocks("AGENTS.md");
}

/// The programs in the `///` comments of `src/stdlib`, with the file and line of each. A paragraph is one if it
/// has a mark or a `test`. If it has no `main`, it holds statements of it, and a line with `//>` prints its value.
/// Those in a module that needs a `use` have it.
///
/// Each public `native` function must have one, as only a call shows that its types fit its Rust code.
fn documented() -> (Vec<(String, String)>, Vec<String>) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/stdlib");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    paths.retain(|p| p.extension().is_some_and(|e| e == "card"));
    paths.sort();
    let (mut programs, mut without) = (Vec::new(), Vec::new());
    for path in paths {
        let file = path.file_stem().unwrap().to_str().unwrap().to_string();
        let text = std::fs::read_to_string(&path).unwrap();
        // The lines of the comment above, each with its number.
        let mut comment: Vec<(usize, &str)> = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim_start();
            if let Some(text) = line.strip_prefix("///") {
                comment.push((i + 1, text.strip_prefix(' ').unwrap_or(text)));
                continue;
            }
            let before = programs.len();
            for lines in comment.split(|(_, l)| l.is_empty()) {
                let is_test = lines.iter().any(|(_, l)| l.starts_with("test("));
                if is_test || lines.iter().any(|(_, l)| l.contains("//>") || l.contains("//!")) {
                    let mut text = program(lines, is_test);
                    if file != "prelude" {
                        text = format!("use {file}\n{text}");
                    }
                    programs.push((format!("{file}_{}", lines[0].0), text));
                }
            }
            comment.clear();
            let name = line.strip_prefix("pub ").unwrap_or(line).strip_prefix("native fn ");
            if let Some(name) = name
                && !name.starts_with("__")
                && programs.len() == before
            {
                without.push(format!("{file}.card:{} `{line}` has no example\n", i + 1));
            }
        }
    }
    (programs, without)
}

fn program(lines: &[(usize, &str)], is_test: bool) -> String {
    let whole = is_test || lines.iter().any(|(_, l)| l.starts_with("fn main()"));
    let mut text = String::new();
    for (_, line) in lines {
        text += &match line.split_once("//>") {
            Some((code, want)) if !whole && !code.trim().is_empty() && !code.starts_with("print(") => {
                format!("print({})   //>{want}\n", code.trim_end())
            }
            _ => format!("{line}\n"),
        };
    }
    match whole {
        true => text,
        false => format!("fn main() {{\n{text}}}\n"),
    }
}

#[test]
fn documented_functions() {
    let filter = filter();
    let (mut programs, mut failures) = documented();
    if let Some(ref f) = filter {
        programs.retain(|(name, _)| name.contains(f.as_str()));
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("documented");
    std::fs::create_dir_all(&dir).unwrap();
    failures.extend(run_parallel(&programs, |(name, text)| {
        let path = dir.join(format!("{name}.card"));
        std::fs::write(&path, text).unwrap();
        let failure = match text.starts_with("test(") {
            true => {
                let (out, errors, ok) = run_tests(&[path.to_str().unwrap()]);
                (!ok).then(|| out + &errors)
            }
            false => failure(&path, text),
        };
        failure.map(|f| format!("== {name}\n{text}{f}"))
    }));
    no_failures(programs.len(), filter.is_some(), failures);
}

/// Runs `cardinal test` on these paths, and gives its output, its errors and whether it succeeded.
fn run_tests(paths: &[&str]) -> (String, String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_cardinal"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg("test")
        .args(paths)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr), out.status.success())
}

#[test]
fn test_command() {
    // In a folder, hidden folders and files without tests are left out.
    let want = include_str!("suites/expected.txt").to_string();
    assert_eq!(run_tests(&["tests/suites"]), (want, String::new(), false));

    let (out, errors, ok) = run_tests(&["examples", "tests/suites/more/only.card"]);
    assert!(ok, "{out}{errors}");
    assert!(
        out.starts_with("examples/api.card\n  ✓ adds and finishes a task\n\nexamples/tests.card\n"),
        "{out}"
    );
    assert!(out.ends_with("\n\n5 passed\n"), "{out}");

    // A file with errors does not stop the others.
    let (out, errors, ok) = run_tests(&[
        "tests/programs/fail/test_checked.card",
        "nowhere",
        "examples/tests.card",
    ]);
    assert!(!ok);
    assert!(out.ends_with("\n\n3 passed, 2 could not be tested\n"), "{out}");
    assert!(
        errors.contains("expected `int`") && errors.contains("cannot read nowhere"),
        "{errors}"
    );

    assert_eq!(
        run_tests(&["tests/suites/untested.card"]),
        ("no tests found\n".into(), String::new(), true)
    );

    let (out, errors, ok) = run_tests(&["tests/programs/ok/once.card"]);
    assert!(ok, "{out}{errors}");
}

#[test]
fn test_only() {
    // Files without such a test are left out, also if they have errors.
    let adds = "tests/suites/parts/mean.card\n  ✓ adds\n\ntests/suites/parts/sum.card\n  ✓ adds\n\n\
                tests/suites/total.card\n  ✓ adds up a list\n\n3 passed\n";
    let broken = "tests/programs/fail/test_checked.card";
    for args in [
        ["--only", "adds", "tests/suites", broken],
        ["tests/suites", broken, "--only", "adds"],
    ] {
        assert_eq!(run_tests(&args), (adds.into(), String::new(), true));
    }

    // A text that no name has is not a success.
    let none = "no tests found with \"Adds\" in their name\n";
    assert_eq!(
        run_tests(&["--only", "Adds", "tests/suites"]),
        (none.into(), String::new(), false)
    );

    for args in [&["--only"][..], &["--only", "a", "--only", "b"], &["--loud"]] {
        let (out, errors, ok) = run_tests(args);
        assert!(
            !ok && out.is_empty() && errors.starts_with("Usage:"),
            "{args:?}: {out}{errors}"
        );
    }
}

#[test]
fn test_quiet() {
    // The same as without it, but for the tests that pass, the files without others, and empty lines.
    let mut want = String::new();
    for file in include_str!("suites/expected.txt").split("\n\n") {
        if file.contains("✗") || file.ends_with(" failed\n") {
            for line in file.lines().filter(|line| !line.starts_with("  ✓")) {
                want += &format!("{line}\n");
            }
        }
    }
    assert_eq!(run_tests(&["--quiet", "tests/suites"]), (want, String::new(), false));

    // What a test prints is left out with it.
    let (out, errors, ok) = run_tests(&["--quiet", "tests/suites/prints.card"]);
    assert_eq!((out.as_str(), errors.as_str(), ok), ("1 passed\n", "", true));

    let (out, _, ok) = run_tests(&["tests/suites", "--quiet", "--only", "on the way"]);
    assert!(!ok);
    assert!(
        out.starts_with("tests/suites/total.card\nhalf is 0.5\n  ✗ prints on the way\n"),
        "{out}"
    );
    assert!(out.ends_with("\n0 passed, 1 failed\n"), "{out}");
}

/// Runs `cardinal check` with these arguments in `tests`, and gives its output, its errors and its exit code.
fn run_check(args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_cardinal"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"))
        .arg("check")
        .args(args)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr), out.status.code())
}

/// Each `//? text` in `tests/warnings` is a warning for its line, and there are no others.
#[test]
fn warnings() {
    check_marked("warnings", "warning", "warnings");
}

/// The same for the uses of what is deprecated, in `tests/deprecations`.
#[test]
fn deprecations() {
    check_marked("deprecations", "deprecated", "deprecations");

    // They only fail if they are asked to, and do not count as warnings.
    let of = |args: &[&str]| run_check(&[args, &["deprecations"]].concat()).2;
    assert_eq!(of(&["--deny-warnings"]), Some(0));
    assert_eq!(of(&["--deny-deprecations"]), Some(1));
    assert_eq!(of(&["--deny-warnings", "--deny-deprecations"]), Some(1));
    assert_eq!(run_check(&["--deny-deprecations", "checks/warns.card"]).2, Some(0));
    let (out, errors, code) = run_check(&["warnings/variables.card", "deprecations/main.card"]);
    assert!(
        out.starts_with("2 files checked: ") && out.ends_with(" warnings, 4 deprecations\n"),
        "{out}{errors}"
    );
    assert_eq!(code, Some(0));

    // Only `cardinal check` shows them.
    let out = Command::new(env!("CARGO_BIN_EXE_cardinal"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["run", "tests/deprecations/main.card"])
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
}

/// Checks the files in a folder of `tests`. Each `//? text` in them has to show as this `kind` of problem for its
/// line, or for the one above if it stands alone, and there are no others.
fn check_marked(folder: &str, kind: &str, kinds: &str) {
    let (out, errors, code) = run_check(&[folder]);
    let mut found = Vec::new();
    let mut lines = errors.lines();
    while let Some(line) = lines.next() {
        if let Some((found_kind, msg)) = line.split_once(": ").filter(|_| line.starts_with(char::is_alphabetic)) {
            assert_eq!(found_kind, kind, "{errors}");
            let place = lines.next().unwrap().split_once("--> ").unwrap().1;
            found.push(format!("{}: {msg}", place.rsplit_once(':').unwrap().0));
        }
    }
    let mut want = Vec::new();
    let mut files = 0;
    let mut folders = vec![PathBuf::from(folder)];
    while let Some(folder) = folders.pop() {
        for e in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(&folder)).unwrap() {
            let path = folder.join(e.unwrap().file_name());
            let full = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(&path);
            if full.is_dir() {
                folders.push(path);
                continue;
            }
            files += 1;
            let mut at = 0;
            for (i, line) in std::fs::read_to_string(full).unwrap().lines().enumerate() {
                if !line.trim_start().starts_with("//? ") {
                    at = i + 1;
                }
                if let Some((_, msg)) = line.split_once("//? ") {
                    want.push(format!("{}:{at}: {msg}", path.display()));
                }
            }
        }
    }
    found.sort();
    want.sort();
    assert_eq!(found, want);
    assert_eq!(out, format!("{files} files checked: {} {kinds}\n", want.len()));
    assert_eq!(code, Some(0));
}

#[test]
fn check_command() {
    // A single file says nothing if all is well, and needs a `main` unless it is a part of a program.
    assert_eq!(
        run_check(&["../examples/shop.card"]),
        (String::new(), String::new(), Some(0))
    );
    assert_eq!(run_check(&["suites/more/only.card"]).2, Some(0));
    let (out, errors, code) = run_check(&["checks/unfinished.card"]);
    assert!(errors.contains("there is no `main` function"), "{errors}");
    assert_eq!((out.as_str(), code), ("", Some(1)));

    // In a folder or among others it needs none, and each file counts once.
    let clean = ("1 file checked\n".to_string(), String::new(), Some(0));
    assert_eq!(
        run_check(&["checks/unfinished.card", "./checks/unfinished.card"]),
        clean
    );
    let (out, errors, code) = run_check(&["checks", "checks/unfinished.card"]);
    assert_eq!(
        (out.as_str(), code),
        ("4 files checked: 1 error, 1 warning\n", Some(1)),
        "{errors}"
    );
    // Two programs use the broken file, whose error shows once.
    assert_eq!(
        errors.matches("error: expected `int`, found `str`").count(),
        1,
        "{errors}"
    );
    assert_eq!(errors.matches("checks/shared.card:").count(), 1, "{errors}");

    // Warnings only fail if they are asked to.
    assert_eq!(run_check(&["checks/warns.card"]).2, Some(0));
    for args in [
        ["--deny-warnings", "checks/warns.card"],
        ["checks/warns.card", "--deny-warnings"],
    ] {
        let (out, errors, code) = run_check(&args);
        assert!(errors.starts_with("warning: `$x` is never used\n"), "{errors}");
        assert_eq!((out.as_str(), code), ("", Some(1)));
    }
    assert_eq!(run_check(&["--deny-warnings", "../examples"]).2, Some(0));

    let (out, errors, code) = run_check(&["nowhere", "checks/unfinished.card"]);
    assert_eq!((out.as_str(), code), ("1 file checked: 1 error\n", Some(1)));
    assert!(errors.starts_with("error: cannot read nowhere: "), "{errors}");
    assert_eq!(run_check(&["checks/unfinished.card", "--deny"]).2, Some(1));

    // Only `cardinal check` shows warnings.
    for command in ["run", "test"] {
        let out = Command::new(env!("CARGO_BIN_EXE_cardinal"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([command, "tests/checks/warns.card"])
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    }
}

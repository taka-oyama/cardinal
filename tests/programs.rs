//! Runs the programs in `tests/programs`, the examples and the code in `docs/spec.md` and `README.md`.
//!
//! `//> text` is a line the program must print, in order. `//! text` is part of what it must write
//! to standard error, which is the error it stops with or comes from `eprint`. `//= exit code 2` is
//! the exit code it must end with, where that does not follow from the rest.

use std::path::Path;
use std::process::Command;

/// Runs the program at `path`, whose text is `text`, and says what is wrong if it does not do what it should.
fn failure(path: &Path, text: &str) -> Option<String> {
    let marked = |mark: &str| -> Vec<String> {
        text.lines()
            .filter_map(|l| l.split_once(mark))
            .map(|(_, s)| s.to_string())
            .collect()
    };
    let (want, errors) = (marked("//> "), marked("//! "));
    let code = marked("//= exit code ").first().map(|c| c.parse::<i32>().unwrap());
    if want.is_empty() && errors.is_empty() && code.is_none() {
        return Some("it expects nothing\n".into());
    }
    let out = Command::new(env!("CARGO_BIN_EXE_cardinal"))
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
    let ok = stdout.lines().eq(want.iter().map(String::as_str))
        && errors.iter().all(|e| shown.contains(e.as_str()))
        && out.status.code() == Some(code);
    (!ok).then(|| format!("-- {}, not {code}\n-- stdout\n{stdout}-- stderr\n{stderr}", out.status))
}

fn no_failures(count: usize, failures: Vec<String>) {
    assert!(count > 0);
    assert!(
        failures.is_empty(),
        "{} of {count} failed\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn run_dir(dir: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut failures = Vec::new();
    let mut count = 0;
    let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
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
        count += 1;
        failures.extend(failure(&path, &text).map(|f| format!("== {}\n{f}", path.display())));
    }
    no_failures(count, failures);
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
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(file);
    let mut failures = Vec::new();
    let mut count = 0;
    let mut lines = text.lines().enumerate();
    while let Some((i, fence)) = lines.next() {
        if !fence.starts_with("```") {
            continue;
        }
        let block: Vec<&str> = lines.by_ref().map(|(_, l)| l).take_while(|l| *l != "```").collect();
        if fence != "```" {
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
        let (_, main) = files.iter().find(|(name, _)| *name == "main.card").unwrap();
        count += 1;
        // A server goes on forever, so only its tests run.
        if !main.contains("\n  http.serve") {
            failures.extend(failure(&dir.join("main.card"), main).map(|f| format!("== {file}:{}\n{f}", i + 1)));
        }
        // Running a program leaves out its tests.
        if main.contains("\ntest(") {
            let (out, errors, ok) = run_tests(&[dir.to_str().unwrap()]);
            if !ok {
                failures.push(format!("== {file}:{}\n{out}{errors}", i + 1));
            }
        }
    }
    no_failures(count, failures);
}

#[test]
fn spec() {
    run_blocks("docs/spec.md");
}

#[test]
fn readme() {
    run_blocks("README.md");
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
        errors.contains("expected `integer`") && errors.contains("cannot read nowhere"),
        "{errors}"
    );

    assert_eq!(
        run_tests(&["tests/suites/untested.card"]),
        ("no tests found\n".into(), String::new(), true)
    );
}

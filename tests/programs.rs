//! Runs the programs in `tests/programs` and the examples.
//!
//! `//> text` is a line the program must print, in order. `//! text` is part of
//! the error it must stop with; a program without one must succeed.

use std::path::Path;
use std::process::Command;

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
        let marked = |mark: &str| -> Vec<String> {
            text.lines()
                .filter_map(|l| l.split_once(mark))
                .map(|(_, s)| s.to_string())
                .collect()
        };
        let (want, errors) = (marked("//> "), marked("//! "));
        assert!(
            !want.is_empty() || !errors.is_empty(),
            "{} expects nothing",
            path.display()
        );
        let out = Command::new(env!("CARGO_BIN_EXE_cardinal"))
            .arg(&path)
            .output()
            .unwrap();
        let (stdout, stderr) = (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        );
        // An error repeats the source line, whose own `//!` mark must not count as a match.
        let shown: Vec<&str> = stderr.lines().map(|l| l.split("//! ").next().unwrap_or(l)).collect();
        let shown = shown.join("\n");
        count += 1;
        let ok = stdout.lines().eq(want.iter().map(String::as_str))
            && errors.iter().all(|e| shown.contains(e.as_str()))
            && out.status.code() == Some(!errors.is_empty() as i32);
        if !ok {
            failures.push(format!("== {}\n-- stdout\n{stdout}-- stderr\n{stderr}", path.display()));
        }
    }
    assert!(count > 0);
    assert!(
        failures.is_empty(),
        "{} of {count} failed\n{}",
        failures.len(),
        failures.join("\n")
    );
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
        out.starts_with("examples/tests.card\n  ✓ adds up the prices\n"),
        "{out}"
    );
    assert!(out.ends_with("\n\n4 passed\n"), "{out}");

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

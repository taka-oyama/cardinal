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
        let text = std::fs::read_to_string(&path).unwrap();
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
fn examples() {
    run_dir("examples");
}

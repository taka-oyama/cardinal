//! `cardinal doc` and `cardinal find`. `tests/docs/expected.txt` has commands in the folders beside it, with what
//! they show.

use std::path::Path;
use std::process::{Command, Output};
use std::thread;

fn run(folder: &str, args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cardinal"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/docs").join(folder))
        .args(args.split_whitespace())
        .output()
        .unwrap()
}

/// What `expected.txt` has for a command, which is a line such as `shop$ cardinal doc Player`.
fn transcript(command: &str) -> String {
    let (folder, args) = command.split_once("$ cardinal ").unwrap();
    let out = run(folder, args);
    let mut text = format!("{command}\n{}", String::from_utf8(out.stdout).unwrap());
    if !out.stderr.is_empty() {
        text += &format!("-- errors\n{}", String::from_utf8(out.stderr).unwrap());
    }
    if !out.status.success() {
        text += &format!("-- {}\n", out.status.to_string().replace("status: ", "code "));
    }
    text + "\n"
}

#[test]
fn commands() {
    let want = include_str!("docs/expected.txt");
    let commands: Vec<&str> = want.lines().filter(|l| l.contains("$ cardinal ")).collect();
    let found: Vec<String> = thread::scope(|s| {
        let runs: Vec<_> = commands.iter().map(|c| s.spawn(|| transcript(c))).collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    let found = found.concat();
    if found != want {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("expected.txt");
        std::fs::write(&path, &found).unwrap();
        let (i, (found, want)) = found
            .lines()
            .zip(want.lines())
            .enumerate()
            .find(|(_, (f, w))| f != w)
            .unwrap_or_default();
        panic!(
            "line {} of `tests/docs/expected.txt` should be\n{want}\nbut it is\n{found}\nAll that the commands show now is in {}",
            i + 1,
            path.display()
        );
    }
}

/// What only the files of the built-in modules can use never shows.
#[test]
fn hidden_built_ins() {
    for name in [
        "ds", "env", "fs", "hash", "http", "math", "os", "proc", "rand", "time", "str", "int", "float", "arr", "map",
        "path",
    ] {
        let out = run("shop", &format!("doc {name}"));
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success(), "{name}");
        assert!(!text.contains("__") && !text.contains("native "), "{text}");
    }
    assert!(!run("shop", "doc __fs_read").status.success());
}

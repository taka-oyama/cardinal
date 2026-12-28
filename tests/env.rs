//! Runs programs that use the modules `env` and `proc`, with arguments, environment variables and exit codes.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;

fn file(name: &str, text: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, text).unwrap();
    path
}

fn cardinal() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cardinal"))
}

/// The output, the errors and whether it succeeded.
fn run(command: &mut Command) -> (String, String, bool) {
    let out = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr), out.status.success())
}

#[track_caller]
fn prints(command: &mut Command, want: &str) {
    assert_eq!(run(command), (want.into(), String::new(), true));
}

#[track_caller]
fn fails(command: &mut Command, want: &str) {
    let (out, errors, ok) = run(command);
    assert!(!ok && errors.contains(want), "{out}{errors}");
}

const ARGS: &str = "use proc\nfn main() { print(proc.args()) }\n";

#[test]
fn arguments() {
    let path = file("args.card", ARGS);
    prints(cardinal().arg(&path), "[]\n");
    prints(cardinal().arg("run").arg(&path), "[]\n");
    // They are not for the interpreter, whatever they look like.
    let args = ["one", "two words", "", "--version", "--", "-h", "é"];
    let want = "[\"one\", \"two words\", \"\", \"--version\", \"--\", \"-h\", \"é\"]\n";
    prints(cardinal().arg(&path).args(args), want);
    prints(cardinal().arg("run").arg(&path).args(args), want);
}

#[test]
fn incomplete_commands() {
    let path = file("args_check.card", ARGS);
    fails(cardinal().arg("check").arg(&path).arg("one"), "Usage:");
    fails(cardinal().arg("run"), "Usage:");
    fails(cardinal().args(["run", "-x"]), "Usage:");
    fails(cardinal().args(["test", "-x"]), "Usage:");
    fails(cardinal().arg("-x").arg(&path), "Usage:");
}

#[test]
fn no_arguments_in_tests() {
    let path = file(
        "args_test.card",
        "use proc\ntest(\"none\") { assert(proc.args().empty?()) }\n",
    );
    let (out, errors, ok) = run(cardinal().arg("test").arg(path));
    assert!(ok, "{out}{errors}");
}

const VARIABLE: &str = r#"
use env
fn main() {
  print(env.get("CARDINAL_X"))
  print(env.require("CARDINAL_X"))
}
"#;

#[test]
fn variables() {
    let path = file("variable.card", VARIABLE);
    prints(
        cardinal().arg(&path).env("CARDINAL_X", "a = ü"),
        "some(\"a = ü\")\na = ü\n",
    );

    let (out, errors, ok) = run(cardinal().arg(&path).env_remove("CARDINAL_X"));
    assert!(!ok);
    assert_eq!(out, "none\n");
    assert!(
        errors.contains("runtime error: the environment variable `CARDINAL_X` is not set\n"),
        "{errors}"
    );
    // The error points to the call in the program.
    assert!(errors.contains("variable.card:5:9\n"), "{errors}");
}

#[test]
fn empty_variables() {
    let path = file("empty_variable.card", VARIABLE);
    let (out, errors, ok) = run(cardinal().arg(&path).env("CARDINAL_X", ""));
    assert!(!ok);
    assert_eq!(out, "some(\"\")\n");
    assert!(
        errors.contains("runtime error: the environment variable `CARDINAL_X` is empty\n"),
        "{errors}"
    );
    assert!(errors.contains("empty_variable.card:5:9\n"), "{errors}");
    // Only an empty text counts as empty.
    prints(cardinal().arg(&path).env("CARDINAL_X", " "), "some(\" \")\n \n");

    let path = file(
        "allow_empty.card",
        "use env\nfn main() { print([env.require(\"CARDINAL_X\", allow_empty: true)]) }\n",
    );
    prints(cardinal().arg(&path).env("CARDINAL_X", ""), "[\"\"]\n");
    prints(cardinal().arg(&path).env("CARDINAL_X", "a"), "[\"a\"]\n");
    fails(
        cardinal().arg(&path).env_remove("CARDINAL_X"),
        "the environment variable `CARDINAL_X` is not set",
    );
}

#[test]
fn impossible_names() {
    let path = file(
        "names.card",
        "use env\nfn main() { print([\"\", \"=\", \"A=B\", \"A\\0\"].map(env.get)) }\n",
    );
    prints(cardinal().arg(path), "[none, none, none, none]\n");
}

#[cfg(unix)]
#[test]
fn not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let bad = OsStr::from_bytes(b"secret\xff");

    let (out, errors, ok) = run(cardinal()
        .arg(file("bad_variable.card", VARIABLE))
        .env("CARDINAL_X", bad));
    assert!(!ok && out.is_empty());
    assert!(
        errors.contains("the environment variable `CARDINAL_X` is not valid UTF-8"),
        "{errors}"
    );
    assert!(!errors.contains("secret"), "{errors}");

    let path = file("bad_args.card", ARGS);
    fails(
        cardinal().arg(path).arg("fine").arg(bad),
        r#"the argument "secret\xFF" is not valid UTF-8"#,
    );
    // It only matters to programs that ask for it.
    let path = file("no_args.card", "fn main() { print(1) }\n");
    prints(cardinal().arg(path).arg(bad), "1\n");
    fails(cardinal().arg(bad), "cannot read secret");
}

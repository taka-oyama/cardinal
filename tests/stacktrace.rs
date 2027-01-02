//! Tests `--stacktrace`, `--inline` / `--no-inline`, and the matching environment variables.

use std::path::PathBuf;
use std::process::Command;

fn file(name: &str, text: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, text).unwrap();
    path
}

fn cardinal() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cardinal"));
    cmd.env_remove("CARDINAL_STACKTRACE").env_remove("CARDINAL_INLINE");
    cmd
}

fn run(command: &mut Command) -> (String, String, i32) {
    let out = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr), out.status.code().unwrap_or(-1))
}

#[test]
fn off_by_default_and_enabled_by_flag_or_env() {
    let path = file(
        "trace_basic.card",
        r#"
fn leaf($xs: arr<int>, $i: int): int { $xs[$i] }
fn middle($xs: arr<int>): int { leaf($xs, 5) }
fn main() { print(middle([1, 2])) }
"#,
    );

    // Off by default: no stack trace section.
    let (_, err, code) = run(cardinal().arg(&path));
    assert_eq!(code, 101);
    assert!(err.contains("runtime error:"), "{err}");
    assert!(!err.contains("stack trace:"), "{err}");

    // Enabled by CLI flag (both direct and `run`) and by env var.
    for mut cmd in [
        {
            let mut c = cardinal();
            c.arg("--stacktrace").arg(&path);
            c
        },
        {
            let mut c = cardinal();
            c.args(["run", "--stacktrace"]).arg(&path);
            c
        },
        {
            let mut c = cardinal();
            c.env("CARDINAL_STACKTRACE", "1").arg(&path);
            c
        },
        {
            let mut c = cardinal();
            c.env("CARDINAL_STACKTRACE", "true").arg(&path);
            c
        },
    ] {
        let (_, err, code) = run(&mut cmd);
        assert_eq!(code, 101, "{err}");
        assert!(err.contains("stack trace:\n"), "{err}");
        let trace = err.split_once("stack trace:\n").unwrap().1;
        let lines: Vec<&str> = trace.lines().collect();
        assert_eq!(lines.len(), 3, "{err}");
        assert!(lines[0].contains("at leaf (") && lines[0].ends_with(":2)"), "{err}");
        assert!(lines[1].contains("at middle (") && lines[1].ends_with(":3)"), "{err}");
        assert!(lines[2].contains("at main (") && lines[2].ends_with(":4)"), "{err}");
    }

    // `--no-stacktrace` overrides `CARDINAL_STACKTRACE=1`.
    let (_, err, code) = run(
        cardinal()
            .env("CARDINAL_STACKTRACE", "1")
            .arg("--no-stacktrace")
            .arg(&path),
    );
    assert_eq!(code, 101);
    assert!(!err.contains("stack trace:"), "{err}");
}

#[test]
fn inline_override_with_stacktrace() {
    let path = file(
        "trace_inline.card",
        r#"
fn tiny($x: int): int { 1 / $x }
fn main() { print(tiny(0)) }
"#,
    );

    // With `--stacktrace`, inlining is off by default so `tiny` is present.
    let (_, err, code) = run(cardinal().arg("--stacktrace").arg(&path));
    assert_eq!(code, 101);
    assert!(err.contains("at tiny ("), "{err}");
    assert!(err.contains("at main ("), "{err}");

    // With `--inline` or `CARDINAL_INLINE=1`, `tiny` is inlined into `main`.
    for mut cmd in [
        {
            let mut c = cardinal();
            c.args(["--stacktrace", "--inline"]).arg(&path);
            c
        },
        {
            let mut c = cardinal();
            c.env("CARDINAL_STACKTRACE", "1")
                .env("CARDINAL_INLINE", "1")
                .arg(&path);
            c
        },
    ] {
        let (_, err, code) = run(&mut cmd);
        assert_eq!(code, 101, "{err}");
        assert!(err.contains("stack trace:\n"), "{err}");
        assert!(!err.contains("at tiny ("), "{err}");
        assert!(err.contains("at main ("), "{err}");
    }

    // `--no-inline` overrides `CARDINAL_INLINE=1`.
    let (_, err, code) = run(
        cardinal()
            .env("CARDINAL_INLINE", "1")
            .args(["--stacktrace", "--no-inline"])
            .arg(&path),
    );
    assert_eq!(code, 101);
    assert!(err.contains("at tiny ("), "{err}");
    assert!(err.contains("at main ("), "{err}");
}

#[test]
fn methods_closures_prelude_and_defer() {
    let path = file(
        "trace_rich.card",
        r#"
struct Boxed {
  pub fn explode($self) {
    $v: option<int> = none
    print($v.unwrap())
  }
}

fn call_it($b: Boxed) {
  defer { _ = 1 + 1 }
  $f := || { $b.explode() }
  $f()
}

fn main() {
  call_it(Boxed {})
}
"#,
    );

    let (_, err, code) = run(cardinal().arg("--stacktrace").arg(&path));
    assert_eq!(code, 101, "{err}");
    assert!(err.contains("runtime error: unwrap on none"), "{err}");
    let trace = err.split_once("stack trace:\n").unwrap().1;
    let lines: Vec<&str> = trace.lines().collect();
    assert_eq!(lines.len(), 4, "{err}");
    assert!(lines[0].contains("at Boxed.explode (") && lines[0].ends_with(":5)"), "{err}");
    assert!(lines[1].contains("at closure (") && lines[1].ends_with(":11)"), "{err}");
    assert!(lines[2].contains("at call_it (") && lines[2].ends_with(":12)"), "{err}");
    assert!(lines[3].contains("at main (") && lines[3].ends_with(":16)"), "{err}");
    assert!(!trace.contains("<prelude>"), "{err}");
}

#[test]
fn reentrant_order_callback_and_tasks() {
    let path = file(
        "trace_order.card",
        r#"
struct Bad impl Ord<int> {
  n: int
  pub fn order($self): int {
    if $self.n == 2 { panic("bad order") }
    $self.n
  }
}

fn sort_all(@xs: arr<Bad>) {
  @xs.sort!()
}

fn main() {
  sort_all([Bad { n: 1 }, Bad { n: 2 }])
}
"#,
    );

    let (_, err, code) = run(cardinal().arg("--stacktrace").arg(&path));
    assert_eq!(code, 101, "{err}");
    let trace = err.split_once("stack trace:\n").unwrap().1;
    let lines: Vec<&str> = trace.lines().collect();
    assert_eq!(lines.len(), 3, "{err}");
    assert!(lines[0].contains("at Bad.order (") && lines[0].ends_with(":5)"), "{err}");
    assert!(lines[1].contains("at sort_all (") && lines[1].ends_with(":11)"), "{err}");
    assert!(lines[2].contains("at main (") && lines[2].ends_with(":15)"), "{err}");

    let task_path = file(
        "trace_task.card",
        r#"
fn boom() { panic("from task") }
fn main() {
  $t := spawn { boom() }
  $t.wait()
}
"#,
    );
    let (_, err, code) = run(cardinal().arg("--stacktrace").arg(&task_path));
    assert_eq!(code, 101, "{err}");
    let trace = err.split_once("stack trace:\n").unwrap().1;
    assert!(trace.contains("at boom ("), "{err}");
    assert!(trace.contains("at closure ("), "{err}");
}

#[test]
fn recursion_is_collapsed() {
    let path = file(
        "trace_rec.card",
        r#"
fn down($n: int) {
  if $n == 0 { panic("bottom") }
  down($n - 1)
}
fn main() { down(100) }
"#,
    );

    let (_, err, code) = run(cardinal().arg("--stacktrace").arg(&path));
    assert_eq!(code, 101, "{err}");
    let trace = err.split_once("stack trace:\n").unwrap().1;
    let lines: Vec<&str> = trace.lines().collect();
    assert_eq!(lines.len(), 4, "{err}");
    assert!(lines[0].contains("at down (") && lines[0].ends_with(":3)"), "{err}");
    assert!(lines[1].contains("at down (") && lines[1].ends_with(":4)"), "{err}");
    assert!(lines[2].contains("... repeated 99 more times"), "{err}");
    assert!(lines[3].contains("at main (") && lines[3].ends_with(":6)"), "{err}");
}

#[test]
fn tests_and_program_args_and_main_err() {
    let test_path = file(
        "trace_test.card",
        r#"
fn helper() { panic("oops") }
test("catches") { assert(panics?(helper(), "oops")) }
test("fails") { helper() }
"#,
    );

    let (out, _, code) = run(cardinal().args(["test", "--stacktrace"]).arg(&test_path));
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("✓ catches"), "{out}");
    assert!(out.contains("✗ fails"), "{out}");
    assert!(out.contains("stack trace:\n"), "{out}");
    assert!(out.contains("at helper ("), "{out}");
    assert!(out.contains("at test(\"fails\") ("), "{out}");

    // Flags after the file belong to the Cardinal program.
    let args_path = file(
        "trace_args.card",
        "use proc\nfn main() { print(proc.args()) }\n",
    );
    let (out, err, code) = run(
        cardinal()
            .args(["--stacktrace", "--no-inline"])
            .arg(&args_path)
            .args(["--stacktrace", "--inline"]),
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "[\"--stacktrace\", \"--inline\"]\n");

    // `main` returning `err` has no stack trace.
    let err_path = file(
        "trace_main_err.card",
        "fn main(): result<nothing, str> { err(\"bad\") }\n",
    );
    let (_, err, code) = run(cardinal().arg("--stacktrace").arg(&err_path));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("main returned err(\"bad\")"), "{err}");
    assert!(!err.contains("stack trace:"), "{err}");

    // Invalid env var value fails cleanly.
    let (_, err, code) = run(cardinal().env("CARDINAL_STACKTRACE", "maybe").arg(&args_path));
    assert_eq!(code, 1);
    assert!(err.contains("CARDINAL_STACKTRACE"), "{err}");

    let (_, err, code) = run(cardinal().env("CARDINAL_INLINE", "yes").arg(&args_path));
    assert_eq!(code, 1);
    assert!(err.contains("CARDINAL_INLINE"), "{err}");
}

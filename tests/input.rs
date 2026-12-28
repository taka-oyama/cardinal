//! `read_line` beside other tasks.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

fn start(name: &str, text: &str) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("input_{name}.card"));
    std::fs::write(&path, format!("use time\n{text}")).unwrap();
    let mut p = Command::new(env!("CARGO_BIN_EXE_cardinal"))
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (input, out) = (p.stdin.take().unwrap(), p.stdout.take().unwrap());
    (p, input, BufReader::new(out))
}

#[track_caller]
fn prints(out: &mut impl BufRead, want: &str) {
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert_eq!(line, format!("{want}\n"));
}

#[track_caller]
fn ends(mut p: Child, mut out: impl Read, want: &str) {
    let mut rest = String::new();
    out.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, want);
    assert!(p.wait().unwrap().success());
}

#[test]
fn others_run_while_it_waits() {
    let (p, mut input, mut out) = start(
        "others",
        r#"
        fn main() {
          spawn { for $i in 1...3 { time.sleep(5ms); print($i) } }
          print(read_line())
          print(read_line())
          print(read_line())
        }"#,
    );
    for i in 1..=3 {
        prints(&mut out, &i.to_string());
    }
    input.write_all("one\r\ntwo é".as_bytes()).unwrap();
    prints(&mut out, "some(\"one\")");
    drop(input);
    ends(p, out, "some(\"two é\")\nnone\n");
}

/// The line that comes later is for the next one that asks.
#[test]
fn a_cancelled_one_loses_no_line() {
    let (p, mut input, mut out) = start(
        "cancelled",
        r#"
        fn main() {
          print(spawn { read_line() }.wait_for(20ms))
          print(spawn { read_line() }.wait_for(20ms))
          print(read_line())
          $many := [1, 2, 3].map(|$_| spawn { read_line() })
          print($many.map(|$t| $t.wait().unwrap_or("-")))
          print(read_line())
        }"#,
    );
    prints(&mut out, "none");
    prints(&mut out, "none");
    input.write_all(b"a\n").unwrap();
    prints(&mut out, "some(\"a\")");
    input.write_all(b"b\nc\nd\ne").unwrap();
    drop(input);
    ends(p, out, "[\"b\", \"c\", \"d\"]\nsome(\"e\")\n");
}

/// A function that compares cannot be interrupted.
#[test]
fn it_holds_up_all_in_a_function_that_compares() {
    let (p, mut input, mut out) = start(
        "compares",
        r#"
        struct Asked impl Sortable<str> {
          n: i64
          pub fn order($self): str { read_line().unwrap_or("") }
        }
        fn main() {
          $t := spawn { read_line() }
          print($t.wait_for(20ms))
          @all := [Asked { n: 1 }, Asked { n: 2 }]
          @all.sort!()
          print(@all.map(|$a| $a.n))
        }"#,
    );
    prints(&mut out, "none");
    input.write_all(b"b\na\n").unwrap();
    ends(p, out, "[2, 1]\n");
}

#[test]
fn large_input_beside_a_task() {
    let (p, mut input, out) = start(
        "large",
        r#"
        fn main() {
          $count := spawn {
            @n := 0
            @size: u64 = 0
            while read_line() is some($line) { @n += 1; @size += $line.len() }
            (@n, @size)
          }
          print($count.wait())
        }"#,
    );
    let text = "0123456789\n".repeat(200_000);
    std::thread::spawn(move || input.write_all(text.as_bytes()));
    ends(p, out, "(200000, 2000000)\n");
}

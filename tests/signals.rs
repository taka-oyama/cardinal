//! `proc.stop_requested?`: programs that get signals, and what they still do after them.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

struct Program {
    process: Child,
    out: BufReader<ChildStdout>,
    errors: BufReader<ChildStderr>,
}

impl Program {
    fn start(name: &str, text: &str) -> Program {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("signals_{name}.card"));
        std::fs::write(&path, format!("use proc\nuse time\n{text}")).unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_cardinal"))
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Program {
            out: BufReader::new(process.stdout.take().unwrap()),
            errors: BufReader::new(process.stderr.take().unwrap()),
            process,
        }
    }

    /// Reads one line that it prints.
    #[track_caller]
    fn prints(&mut self, want: &str) {
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        assert_eq!(line, format!("{want}\n"));
    }

    fn address(&mut self) -> String {
        let mut line = String::new();
        self.errors.read_line(&mut line).unwrap();
        let address = line.trim().strip_prefix("listening on http://");
        address.expect(&line).to_string()
    }

    fn signal(&self, signal: i32) {
        // SAFETY: the process is a child that nothing has waited for, so the number is still its own.
        unsafe { libc::kill(self.process.id() as i32, signal) };
    }

    /// Waits for its end, and gives its exit code and the rest that it prints.
    fn end(&mut self) -> (Option<i32>, String) {
        let mut rest = String::new();
        self.out.read_to_string(&mut rest).unwrap();
        (self.process.wait().unwrap().code(), rest)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn get(address: &str, path: &str) -> String {
    let mut s = TcpStream::connect(address).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    s.write_all(request.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn the_program_finishes_its_work() {
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let mut p = Program::start(
            &format!("finishes_{signal}"),
            r#"
            fn main() -> u8 {
              while not proc.stop_requested?(wait: 10ms) { print("job") }
              $watch := time.Stopwatch.start()
              time.sleep(300ms)                  // not cut short
              print($watch.elapsed() >= 300ms)
              print(proc.stop_requested?())      // it stays
              print(proc.stop_requested?(wait: 24h))
              7
            }"#,
        );
        p.prints("job");
        p.signal(signal);
        let (code, rest) = p.end();
        assert_eq!(rest.trim_start_matches("job\n"), "true\ntrue\ntrue\n");
        assert_eq!(code, Some(7));
    }
}

#[test]
fn a_signal_ends_all_waits_for_it() {
    let mut p = Program::start(
        "waits",
        r#"
        fn main() {
          $tasks := [1, 2, 3].map(|$n| spawn { $stop := proc.stop_requested?(wait: 24h); print($n); $stop })
          $asleep := spawn { time.sleep(500ms); print("slept") }
          spawn { print("ready") }
          print($tasks.map(|$t| $t.wait()))
        }"#,
    );
    p.prints("ready");
    let start = Instant::now();
    p.signal(libc::SIGTERM);
    // In the order in which they started to wait. The sleep goes on.
    assert_eq!(p.end(), (Some(0), "1\n2\n3\n[true, true, true]\nslept\n".into()));
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

#[test]
fn a_signal_ends_a_wait_in_a_function_that_compares() {
    let mut p = Program::start(
        "compares",
        r#"
        struct Slow impl Sortable<i64> {
          n: i64
          pub fn order($self) -> i64 { print("ready"); if proc.stop_requested?(wait: 24h) { -$self.n } else { $self.n } }
        }
        fn main() { @all := [Slow { n: 1 }, Slow { n: 2 }]; @all.sort!(); print(@all.map(|$s| $s.n)) }"#,
    );
    p.prints("ready");
    p.signal(libc::SIGTERM);
    let (code, rest) = p.end();
    assert_eq!((code, rest.lines().last()), (Some(0), Some("[2, 1]")));
}

#[test]
fn the_second_signal_ends_it_at_once() {
    for (name, rest) in [("busy", "loop {}"), ("asleep", "time.sleep(24h)")] {
        let mut p = Program::start(
            name,
            &format!(
                "fn main() {{
                  proc.stop_requested?()
                  print(\"ready\")
                  time.sleep(1ms)
                  while not proc.stop_requested?(wait: 24h) {{}}
                  eprint(\"last work\")
                  {rest}
                }}"
            ),
        );
        p.prints("ready");
        p.signal(libc::SIGTERM);
        let mut line = String::new();
        p.errors.read_line(&mut line).unwrap();
        assert_eq!(line, "last work\n");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(p.process.try_wait().unwrap(), None);
        p.signal(libc::SIGTERM);
        assert_eq!(p.end().0, Some(1), "{name}");
    }
}

const SERVER: &str = r#"
use http
use http.Route

#[Route.get("/slow")]
fn slow() -> str { print("asked"); time.sleep(700ms); print("answered"); "done" }

#[Route.get("/quick")]
fn quick() -> bool { proc.stop_requested?() }

fn work() {
  @rounds := 0
  while not proc.stop_requested?(wait: 20ms) { @rounds += 1 }
  print("last work")
  // Longer than the server gives a program that does not ask for signals. Nothing else runs meanwhile.
  $watch := time.Stopwatch.start()
  while $watch.elapsed() < 1500ms {}
  print($"worked: {@rounds > 0}")
}
"#;

#[test]
fn work_beside_a_server_ends_with_it() {
    let main = "fn main() { spawn { work() }; http.serve(port: 0); print(\"served\") }";
    let mut p = Program::start("server", &format!("{SERVER}{main}"));
    let address = p.address();
    std::thread::sleep(Duration::from_millis(100));
    assert!(get(&address, "/quick").ends_with("\r\n\r\nfalse"));
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| get(&address, "/slow"));
        p.prints("asked");
        p.signal(libc::SIGTERM);
        // The one open request still gets its answer.
        assert!(slow.join().unwrap().ends_with("\r\n\r\n\"done\""));
    });
    let want = "last work\nworked: true\nanswered\nserved\n";
    assert_eq!(p.end(), (Some(0), want.into()));
}

/// The server would otherwise start as if nothing had happened, since the program has survived it.
#[test]
fn a_signal_before_the_server_starts_ends_it_too() {
    let main = "fn main() {
      print(proc.stop_requested?())
      time.sleep(500ms)
      http.serve(port: 0)
      print(\"served\")
    }";
    let mut p = Program::start("early", &format!("{SERVER}{main}"));
    p.prints("false");
    p.signal(libc::SIGTERM);
    assert_eq!(p.end(), (Some(0), "served\n".into()));
}

/// The first call can come after the signal, if a server has noticed that one.
#[test]
fn a_first_call_after_the_signal() {
    let main = "fn main() { http.serve(port: 0); print(proc.stop_requested?(wait: 24h)); time.sleep(24h) }";
    let mut p = Program::start("late", &format!("{SERVER}{main}"));
    p.address();
    p.signal(libc::SIGTERM);
    p.prints("true");
    p.signal(libc::SIGTERM);
    assert_eq!(p.end().0, Some(1));
}

/// Without a call, a signal ends the program as the system does.
#[test]
fn a_program_that_never_asks() {
    use std::os::unix::process::ExitStatusExt;
    let mut p = Program::start(
        "never",
        "fn main() { if proc.args().len() > 0 { proc.stop_requested?() }; print(1); time.sleep(24h) }",
    );
    p.prints("1");
    p.signal(libc::SIGTERM);
    assert_eq!(p.process.wait().unwrap().signal(), Some(libc::SIGTERM));
}

/// It is always false there, and a signal still ends the tests.
#[test]
fn in_a_test() {
    use std::os::unix::process::ExitStatusExt;
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("signals_in_a_test.card");
    let text =
        "use proc\ntest(\"a\") { assert(not proc.stop_requested?()); assert(not proc.stop_requested?(wait: 1ms)) }
        test(\"b\") { while not proc.stop_requested?(wait: 24h) {} }";
    std::fs::write(&path, text).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cardinal"));
    let mut child = command.arg("test").arg(path).stdout(Stdio::piped()).spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("✓ a") {
        assert!(out.read_line(&mut line).unwrap() > 0, "{line}");
    }
    // SAFETY: as above.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGINT));
}

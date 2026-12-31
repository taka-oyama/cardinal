//! `proc.stop_requested?` and `proc.next_signal`: programs that get signals, and what they still do
//! after them.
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
        use std::os::unix::process::CommandExt;
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("signals_{name}.card"));
        std::fs::write(&path, format!("use proc\nuse time\n{text}")).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cardinal"));
        cmd.arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Reset signal dispositions in the child so non-interactive runners that inherit `SIG_IGN`
        // for `SIGINT`/`SIGHUP` still let the child terminate on default signals.
        // SAFETY: `libc::signal` is async-signal-safe and called before `exec`.
        unsafe {
            cmd.pre_exec(|| {
                for sig in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM, libc::SIGUSR1, libc::SIGUSR2] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let mut process = cmd.spawn().unwrap();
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

    /// The signal that ends it.
    fn ended_by(&mut self) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        self.process.wait().unwrap().signal()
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
            fn main(): int {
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
        struct Slow impl Ord<int> {
          n: int
          pub fn order($self): int { print("ready"); if proc.stop_requested?(wait: 24h) { -$self.n } else { $self.n } }
        }
        fn main() { $all := [Slow { n: 1 }, Slow { n: 2 }]; $all.sort!(); print($all.map(|$s| $s.n)) }"#,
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
fn slow(): str { print("asked"); time.sleep(700ms); print("answered"); "done" }

#[Route.get("/quick")]
fn quick(): bool { proc.stop_requested?() }

fn work() {
  $rounds := 0
  while not proc.stop_requested?(wait: 20ms) { $rounds += 1 }
  print("last work")
  // Longer than the server gives a program that does not ask for signals. Nothing else runs meanwhile.
  $watch := time.Stopwatch.start()
  while $watch.elapsed() < 1500ms {}
  print($"worked: {$rounds > 0}")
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

/// A command that goes on with its work, and tells how far it is.
#[test]
fn other_signals_do_not_end_the_work() {
    let mut p = Program::start(
        "progress",
        r#"
        fn main(): int {
          $done := 0
          print(proc.next_signal([.usr1]))
          while not proc.stop_requested?(wait: 1ms) {
            $done += 1
            if proc.next_signal([.usr1]) is some(_) { print($"some done: {$done > 0}") }
          }
          print("stopped")
          7
        }"#,
    );
    p.prints("none");
    for _ in 0..3 {
        p.signal(libc::SIGUSR1);
        p.prints("some done: true");
    }
    p.signal(libc::SIGTERM);
    assert_eq!(p.end(), (Some(7), "stopped\n".into()));
}

/// Several can arrive before the program asks. Each one counts once, and stays until it is asked for.
#[test]
fn signals_that_arrive_before_it_asks() {
    let mut p = Program::start(
        "before",
        r#"
        fn main() {
          print(proc.next_signal([.hup, .usr1, .usr2]))
          time.sleep(500ms)                        // not cut short
          print(proc.next_signal([]))
          print(proc.next_signal([.usr1]))
          print(proc.next_signal([.usr1], wait: 10ms))
          print(proc.next_signal([.usr2, .hup], wait: 24h))
          print(proc.next_signal([.usr2, .hup, .usr1], wait: 24h))
          print(proc.next_signal([.usr2, .hup, .usr1], wait: -1s))
        }"#,
    );
    p.prints("none");
    for signal in [libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2, libc::SIGUSR1] {
        p.signal(signal);
    }
    let want = "none\nsome(usr1)\nnone\nsome(usr2)\nsome(hup)\nnone\n";
    assert_eq!(p.end(), (Some(0), want.into()));
}

/// The ones it has not asked for do what they always did, and so do those to stop.
#[test]
fn signals_that_it_does_not_ask_for() {
    for signal in [libc::SIGUSR2, libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
        let mut p = Program::start(
            &format!("not_asked_{signal}"),
            "fn main() { print(proc.next_signal([.usr1])); proc.next_signal([.usr1], wait: 24h) }",
        );
        p.prints("none");
        p.signal(signal);
        assert_eq!(p.ended_by(), Some(signal));
    }
    // Nor is it enough that the program could ask.
    let mut p = Program::start(
        "not_asked_yet",
        "fn main() { print(1); time.sleep(24h); proc.next_signal([.usr1]) }",
    );
    p.prints("1");
    p.signal(libc::SIGUSR1);
    assert_eq!(p.ended_by(), Some(libc::SIGUSR1));
}

#[test]
fn a_wait_for_other_signals() {
    let mut p = Program::start(
        "other_waits",
        r#"
        fn main() {
          $beside := spawn { time.sleep(1ms); print("beside") }
          print(proc.next_signal([.hup], wait: 50ms))
          proc.stop_requested?()
          print("ready")
          print(proc.next_signal([.usr1, .hup], wait: 24h))
          print(proc.next_signal([.usr1, .hup], wait: 24h))   // a request to stop ends it
          print(proc.next_signal([.usr1, .hup], wait: 24h))   // and it does not wait after that
          print(proc.stop_requested?())
        }"#,
    );
    p.prints("beside");
    p.prints("none");
    p.prints("ready");
    p.signal(libc::SIGHUP);
    p.prints("some(hup)");
    p.signal(libc::SIGTERM);
    assert_eq!(p.end(), (Some(0), "none\nnone\ntrue\n".into()));
}

/// Each signal goes to one of them, the one that has waited longest.
#[test]
fn tasks_that_wait_for_the_same_signal() {
    let mut p = Program::start(
        "same",
        r#"
        fn main() {
          proc.stop_requested?()
          for $n in 1...3 {
            spawn { $s := proc.next_signal([.usr1, .usr2], wait: 24h); print(($n, $s)) }
          }
          spawn { print("ready") }
        }"#,
    );
    p.prints("ready");
    p.signal(libc::SIGUSR2);
    p.prints("(1, some(usr2))");
    p.signal(libc::SIGUSR1);
    p.prints("(2, some(usr1))");
    p.signal(libc::SIGTERM);
    assert_eq!(p.end(), (Some(0), "(3, none)\n".into()));
}

#[test]
fn another_signal_in_a_function_that_compares() {
    let mut p = Program::start(
        "other_compares",
        r#"
        struct Slow impl Ord<int> {
          n: int
          pub fn order($self): int {
            print("ready")
            if proc.next_signal([.usr1], wait: 24h) is some(_) { -$self.n } else { $self.n }
          }
        }
        fn main() {
          proc.next_signal([.usr1])
          print([Slow { n: 1 }] == [Slow { n: 1 }])
          $one := [Slow { n: 1 }, Slow { n: 2 }]
          $one.sort!()
          print("sorted")
        }"#,
    );
    p.prints("true");
    let mut line = String::new();
    loop {
        line.clear();
        p.out.read_line(&mut line).unwrap();
        match line.trim() {
            "ready" => p.signal(libc::SIGUSR1),
            other => break assert_eq!(other, "sorted"),
        }
    }
    assert_eq!(p.end(), (Some(0), String::new()));
}

#[test]
fn other_signals_beside_a_server() {
    let main = "fn main() {
      spawn {
        while not proc.stop_requested?() {
          $signal := proc.next_signal([.hup], wait: 24h)
          print($signal)
        }
      }
      http.serve(port: 0)
      print(\"served\")
    }";
    let mut p = Program::start("server_other", &format!("{SERVER}{main}"));
    let address = p.address();
    for _ in 0..2 {
        // The task has started once there is an answer.
        assert!(get(&address, "/quick").ends_with("\r\n\r\nfalse"));
        p.signal(libc::SIGHUP);
        p.prints("some(hup)");
    }
    p.signal(libc::SIGTERM);
    let (code, rest) = p.end();
    let mut lines: Vec<&str> = rest.lines().collect();
    lines.sort_unstable();
    assert_eq!((code, lines), (Some(0), vec!["none", "served"]));
}

/// A task that never asks whether to stop does not keep the last requests from their answers.
#[test]
fn a_loop_beside_a_server_that_does_not_ask_to_stop() {
    let main = "fn main() {
      spawn { loop { proc.next_signal([.hup], wait: 24h) } }
      http.serve(port: 0)
      print(\"served\")
    }";
    let mut p = Program::start("server_loop", &format!("{SERVER}{main}"));
    let address = p.address();
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| get(&address, "/slow"));
        p.prints("asked");
        p.signal(libc::SIGTERM);
        assert!(slow.join().unwrap().ends_with("\r\n\r\n\"done\""));
    });
    p.prints("answered");
    p.signal(libc::SIGTERM);
    assert_eq!(p.end().0, Some(1));
}

/// There are none in a test, and they still end it.
#[test]
fn other_signals_in_a_test() {
    use std::os::unix::process::ExitStatusExt;
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("signals_other_in_a_test.card");
    let text = "use proc\ntest(\"a\") { assert(proc.next_signal([.usr1], wait: 1ms) == none) }
        test(\"b\") { proc.next_signal([.usr1], wait: 24h) }";
    std::fs::write(&path, text).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cardinal"));
    let mut child = command.arg("test").arg(path).stdout(Stdio::piped()).spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("✓ a") {
        assert!(out.read_line(&mut line).unwrap() > 0, "{line}");
    }
    // SAFETY: as above.
    unsafe { libc::kill(child.id() as i32, libc::SIGUSR1) };
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGUSR1));
}

/// With `wait_or_stop`, the tasks end at once, whatever they wait for.
#[test]
fn a_signal_cancels_tasks() {
    let mut p = Program::start(
        "cancels",
        r#"
        use http
        #[http.Route.get("/")]
        fn root() {}
        fn slow(): str { spawn { time.sleep(1h) }; time.sleep(1h); "late" }
        fn main() {
          $tasks := [spawn { slow() }, spawn { read_line().unwrap_or("") }, spawn { http.serve(port: 0); "served" }]
          $done := spawn { "done" }
          print($done.wait_or_stop())
          print($tasks[0..<2].map(|$t| $t.wait_or_stop()))
          // The signal also stops the server, which may be done first.
          print($tasks[2].wait_or_stop().unwrap_or("served"))
          print(proc.stop_requested?())
        }"#,
    );
    p.prints("some(\"done\")");
    p.address();
    std::thread::sleep(Duration::from_millis(100));
    let start = Instant::now();
    p.signal(libc::SIGTERM);
    assert_eq!(p.end(), (Some(0), "[none, none]\nserved\ntrue\n".into()));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

/// The server had taken over what a signal does.
#[test]
fn a_signal_ends_the_program_after_its_server_was_cancelled() {
    let mut p = Program::start(
        "cancelled_server",
        r#"
        use http
        #[http.Route.get("/")]
        fn root() {}
        fn main() {
          print(spawn { http.serve(port: 0) }.wait_for(50ms))
          time.sleep(1h)
        }"#,
    );
    p.prints("none");
    p.signal(libc::SIGTERM);
    assert_eq!(p.end(), (Some(1), String::new()));
}

#[test]
fn timer_wait_or_stop_ends_on_signal() {
    let mut p = Program::start(
        "timer_stop",
        r#"
        use time.{Stopwatch, Timer}
        fn main() {
          $long := Timer.start(24h)
          $ready := spawn { print("ready") }
          print($long.wait_or_stop())
          print(not $long.expired?())
          // Already-expired timer also reports `false` once stop was requested.
          print(Timer.start(0s).wait_or_stop())
          // `wait` is not cut short by the signal.
          $watch := Stopwatch.start()
          Timer.start(100ms).wait()
          print($watch.elapsed() >= 100ms)
        }"#,
    );
    p.prints("ready");
    let start = Instant::now();
    p.signal(libc::SIGTERM);
    assert_eq!(p.end(), (Some(0), "false\ntrue\nfalse\ntrue\n".into()));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

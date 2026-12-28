//! Starts `http.serve_with` and talks to it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROGRAM: &str = r#"
use http
use http.{Request, Response, Route}
use time
use time.Duration

struct App { count: i64 }
struct Add { by: i64 }
extend Add impl Codable

#[Route.post("/add")]
fn add(&@app: App, $a: Add) -> i64 {
  print($"adding {$a.by}")
  @app.count += $a.by
  @app.count
}

#[Route.get("/count")]
fn count(&$app: App) -> i64 { $app.count }

#[Route.get("/fail")]
fn fail(&@app: App) -> i64 { [1][@app.count] }

#[Route.get("/slow")]
fn slow() -> str {
  @i := 0
  while @i < 3_000_000 { @i += 1 }
  "done"
}

#[Route.get("/sleep")]
fn sleep() -> str {
  time.sleep(Duration.from_millis(500))
  "slept"
}

fn main() {
  @app := App { count: 0 }
  http.serve_with(&@app, port: 0, max_body: 100)
  print($"stopped at {@app.count}")
  if @app.count == 9 { time.sleep(Duration.from_days(1)) }
}
"#;

struct Server {
    process: Child,
    errors: BufReader<std::process::ChildStderr>,
    address: String,
}

impl Server {
    fn start(name: &str) -> Server {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.card"));
        std::fs::write(&path, PROGRAM).unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_cardinal"))
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut errors = BufReader::new(process.stderr.take().unwrap());
        let mut line = String::new();
        errors.read_line(&mut line).unwrap();
        let address = line
            .trim()
            .strip_prefix("listening on http://")
            .expect(&line)
            .to_string();
        Server {
            process,
            errors,
            address,
        }
    }

    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(&self.address).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s
    }

    /// Sends a text and gives all that comes back until the connection closes.
    fn send(&self, text: &str) -> String {
        let mut s = self.connect();
        s.write_all(text.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[cfg(unix)]
    fn terminate(&self) {
        let id = self.process.id().to_string();
        assert!(Command::new("kill").args(["-TERM", &id]).status().unwrap().success());
    }

    fn get(&self, path: &str) -> String {
        self.send(&format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn post(body: &str) -> String {
    format!(
        "POST /add HTTP/1.1\r\nHost: a\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[track_caller]
fn has(answer: &str, status: &str, body: &str) {
    let (head, found) = answer.split_once("\r\n\r\n").expect(answer);
    assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{answer}");
    assert_eq!(found, body);
}

#[test]
fn answers() {
    let mut s = Server::start("answers");
    has(&s.send(&post(r#"{"by": 5}"#)), "200", "5");
    has(&s.get("/count"), "200", "5");
    has(&s.get("/nowhere"), "404", r#"{"error":"not found"}"#);
    has(
        &s.send("HEAD /count HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"),
        "200",
        "",
    );

    // An error in a function does not stop the others, and is shown with its place.
    has(&s.get("/fail?secret"), "500", r#"{"error":"internal server error"}"#);
    let mut shown = String::new();
    while !shown.contains("while answering") {
        assert!(s.errors.read_line(&mut shown).unwrap() > 0, "{shown}");
    }
    assert!(shown.contains("index 5 is out of range for length 1"), "{shown}");
    assert!(shown.contains("= while answering GET /fail\n"), "{shown}");
    has(&s.get("/count"), "200", "5");

    let long = format!(r#"{{"by": {}1}}"#, " ".repeat(100));
    has(&s.send(&post(&long)), "413", r#"{"error":"the body is too large"}"#);
    let chunked = "POST /add HTTP/1.1\r\nHost: a\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n";
    let chunk = format!("80\r\n{}\r\n0\r\n\r\n", " ".repeat(128));
    has(
        &s.send(&format!("{chunked}{chunk}")),
        "413",
        r#"{"error":"the body is too large"}"#,
    );
    assert!(s.send("nonsense\r\n\r\n").starts_with("HTTP/1.1 400"));
}

#[test]
fn slow_clients_hold_up_nobody() {
    let s = Server::start("slow_clients");
    let waiting: Vec<TcpStream> = (0..200)
        .map(|_| {
            let mut c = s.connect();
            c.write_all(post(r#"{"by": 1}"#).trim_end_matches('}').as_bytes())
                .unwrap();
            c
        })
        .collect();
    has(&s.get("/count"), "200", "0");
    // They end at last, all at once.
    for mut c in &waiting {
        c.write_all(b"}").unwrap();
    }
    for mut c in waiting {
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    }
    has(&s.get("/count"), "200", "200");
}

#[cfg(unix)]
#[test]
fn stops_after_the_last_answer() {
    let mut s = Server::start("stops");
    has(&s.send(&post(r#"{"by": 7}"#)), "200", "7");
    // One client that waits for an answer, and one that has nothing to ask.
    let (mut busy, _idle) = (s.connect(), s.connect());
    busy.write_all(b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let start = Instant::now();
    s.terminate();
    let mut out = String::new();
    busy.read_to_string(&mut out).unwrap();
    has(&out, "200", "\"done\"");
    assert!(s.process.wait().unwrap().success());
    assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
    let mut printed = String::new();
    s.process.stdout.take().unwrap().read_to_string(&mut printed).unwrap();
    assert_eq!(printed, "adding 7\nstopped at 7\n");
}

/// It is as slow as any other function: the others wait, and its answer is still sent.
#[cfg(unix)]
#[test]
fn stops_after_a_sleep() {
    let mut s = Server::start("stops_after_a_sleep");
    let (mut asleep, mut next) = (s.connect(), s.connect());
    asleep.write_all(b"GET /sleep HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    next.write_all(b"GET /count HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    s.terminate();
    for (client, want) in [(&mut asleep, "\"slept\""), (&mut next, "0")] {
        let mut out = String::new();
        client.read_to_string(&mut out).unwrap();
        has(&out, "200", want);
    }
    assert!(s.process.wait().unwrap().success());
}

/// The first signal ends the server, and the second one what the program does after it.
#[cfg(unix)]
#[test]
fn a_signal_ends_what_follows() {
    let mut s = Server::start("what_follows");
    has(&s.send(&post(r#"{"by": 9}"#)), "200", "9");
    s.terminate();
    let mut out = BufReader::new(s.process.stdout.take().unwrap());
    let mut line = String::new();
    while line != "stopped at 9\n" {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0);
    }
    // The program goes on by itself.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(s.process.try_wait().unwrap(), None);
    s.terminate();
    assert_eq!(s.process.wait().unwrap().code(), Some(1));
}

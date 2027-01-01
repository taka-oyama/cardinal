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

struct App { mut count: int }
struct Add { by: int }
extend Add impl Codec

#[Route.post("/add")]
fn add(&$app: App, $a: Add): int {
  print($"adding {$a.by}")
  $app.count += $a.by
  $app.count
}

#[Route.get("/count")]
fn count(&$app: App): int { $app.count }

#[Route.get("/fail")]
fn fail(&$app: App): int { [1][$app.count] }

#[Route.get("/slow")]
fn slow(): str {
  $i := 0
  while $i < 3_000_000 { $i += 1 }
  "done"
}

#[Route.get("/sleep")]
fn sleep(): str {
  time.sleep(dur.from_millis(500))
  "slept"
}

#[Route.get("/look")]
fn look(&$app: App): int {
  $before := $app.count
  time.sleep(dur.from_millis(500))
  $app.count - $before
}

#[Route.get("/hold")]
fn hold(&$app: App): int {
  $before := $app.count
  time.sleep(dur.from_millis(500))
  $app.count = $before + 1
  $app.count
}

#[Route.get("/parts")]
fn parts(): result<int, http.Error> {
  $parts := [1, 2, 3].map(|$n| spawn { time.sleep(dur.from_millis(300)); $n })
  ok($parts.map(|$t| $t.wait()).fold(0, |$a, $b| $a + $b))
}

#[Route.get("/broken")]
fn broken(&$app: App): int {
  $app.count += 1
  spawn { time.sleep(dur.from_days(1)) }
  $n := $app.count
  $t := spawn { [1][$n] }
  $t.wait()
}

fn main() {
  $app := App { count: 0 }
  http.serve_with(&$app, port: 0, max_body: 100)
  print($"stopped at {$app.count}")
  if $app.count == 9 { time.sleep(dur.from_days(1)) }
}
"#;

struct Server {
    process: Child,
    errors: BufReader<std::process::ChildStderr>,
    address: String,
}

impl Server {
    fn start(name: &str) -> Server {
        Server::run(name, PROGRAM)
    }

    fn run(name: &str, program: &str) -> Server {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.card"));
        std::fs::write(&path, program).unwrap();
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
    // Functions only get methods that are in `http.Method`.
    has(
        &s.send("BREW /count HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"),
        "501",
        r#"{"error":"the method is not known"}"#,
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

/// Gets the paths at once and gives the answers, and how long all of them took.
fn all_at_once(s: &Server, paths: &[&str]) -> (Vec<String>, Duration) {
    let start = Instant::now();
    let answers = std::thread::scope(|scope| {
        let threads: Vec<_> = paths.iter().map(|p| scope.spawn(|| s.get(p))).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    (answers, start.elapsed())
}

#[test]
fn waits_overlap() {
    let s = Server::start("waits_overlap");
    let (answers, time) = all_at_once(&s, &["/sleep"; 50]);
    answers.iter().for_each(|a| has(a, "200", "\"slept\""));
    assert!(time < Duration::from_secs(5), "{time:?}");
    let (answers, time) = all_at_once(&s, &["/parts"; 20]);
    answers.iter().for_each(|a| has(a, "200", "6"));
    assert!(time < Duration::from_secs(3), "{time:?}");
}

#[test]
fn one_changes_the_state_or_many_read_it() {
    let s = Server::start("state");
    let (answers, time) = all_at_once(&s, &["/look"; 20]);
    answers.iter().for_each(|a| has(a, "200", "0"));
    assert!(time < Duration::from_secs(5), "{time:?}");

    // None of them sees a change of another one, and no change is lost.
    let (answers, _) = all_at_once(&s, &["/hold", "/look", "/hold", "/look", "/hold"]);
    has(&answers[1], "200", "0");
    has(&answers[3], "200", "0");
    has(&s.get("/count"), "200", "3");

    // Who does not use the state need not wait for it.
    std::thread::scope(|scope| {
        let hold = scope.spawn(|| s.get("/hold"));
        std::thread::sleep(Duration::from_millis(150));
        has(&s.get("/nowhere"), "404", r#"{"error":"not found"}"#);
        assert!(!hold.is_finished());
        has(&s.get("/count"), "200", "4");
    });
}

/// Neither the state nor the other tasks of the request are left behind.
#[test]
fn an_error_in_a_task_ends_its_request() {
    let mut s = Server::start("broken");
    has(&s.get("/broken"), "500", r#"{"error":"internal server error"}"#);
    let mut shown = String::new();
    while !shown.contains("while answering") {
        assert!(s.errors.read_line(&mut shown).unwrap() > 0, "{shown}");
    }
    assert!(shown.contains("index 1 is out of range for length 1"), "{shown}");
    assert!(shown.contains("= while answering GET /broken\n"), "{shown}");
    has(&s.get("/count"), "200", "1");
    has(&s.get("/hold"), "200", "2");
    #[cfg(unix)]
    {
        s.terminate();
        assert!(s.process.wait().unwrap().success());
    }
}

/// Its answer is still sent, and the others do not wait for it.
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

/// A server that gives up on unused connections after that time.
fn keeps_alive(name: &str, time: &str) -> Server {
    let program = r#"
use http
use http.{Request, Response, Route}
use time

#[Route.get("/quick")]
fn quick(): str { "quick" }

#[Route.get("/slow")]
fn slow(): str {
  time.sleep(900ms)
  "slow"
}

#[Route.get("/large")]
fn large($request: Request): Response {
  $text := "0123456789"
  for $_ in 0..<20 { $text = $"{$text}{$text}" }
  Response.new($request).with_text($text)
}

fn main() { http.serve(port: 0, keep_alive_timeout: TIME) }
"#;
    Server::run(name, &program.replace("TIME", time))
}

/// Sends a request and reads the answer, which ends with that text.
fn ask(s: &mut TcpStream, path: &str, end: &str) -> String {
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes())
        .unwrap();
    read_to(s, end)
}

fn read_to(s: &mut TcpStream, end: &str) -> String {
    let (mut out, mut part) = (Vec::new(), [0; 1 << 16]);
    while !out.ends_with(end.as_bytes()) {
        let n = s.read(&mut part).unwrap();
        assert!(n > 0, "it ended after {} bytes", out.len());
        out.extend_from_slice(&part[..n]);
    }
    String::from_utf8(out).unwrap()
}

#[test]
fn unused_connections_are_closed() {
    let s = keeps_alive("keep_alive", "400ms");
    let mut c = s.connect();
    ask(&mut c, "/quick", "\"quick\"");
    std::thread::sleep(Duration::from_millis(200));
    ask(&mut c, "/quick", "\"quick\"");
    std::thread::sleep(Duration::from_millis(300));
    // What takes longer than that is not unused: a function that works, ..
    ask(&mut c, "/slow", "\"slow\"");
    // .. a client that is slow to send the start of its request, ..
    c.write_all(b"GET /quick HTTP/1.1\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(900));
    c.write_all(b"Host: a\r\n\r\n").unwrap();
    read_to(&mut c, "\"quick\"");
    // .. and one that is slow to read the answer.
    c.write_all(b"GET /large HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    let mut size = 0;
    let mut part = vec![0; 1 << 16];
    while size < 10 << 20 {
        let n = c.read(&mut part).unwrap();
        assert!(n > 0, "it ended after {size} bytes");
        size += n;
    }
    let start = Instant::now();
    while c.read(&mut part).unwrap() > 0 {}
    let time = start.elapsed();
    assert!(
        time > Duration::from_millis(300) && time < Duration::from_secs(3),
        "{time:?}"
    );
    // The first request of a client has more time.
    let mut c = s.connect();
    std::thread::sleep(Duration::from_millis(700));
    ask(&mut c, "/quick", "\"quick\"");
}

#[test]
fn connections_for_one_request() {
    let s = keeps_alive("no_keep_alive", "0s");
    for (path, end) in [("/quick", "\"quick\""), ("/slow", "\"slow\"")] {
        let mut c = s.connect();
        let answer = ask(&mut c, path, end);
        assert!(answer.contains("connection: close"), "{answer}");
        assert_eq!(c.read(&mut [0; 1]).unwrap(), 0);
    }
}

/// A server that waits this long for bodies, and for the last answers.
fn with_limits(name: &str, body: &str, stop: &str) -> Server {
    let program = r#"
use http
use http.{Request, Route}
use time

struct App { mut size: int }

#[Route.post("/size")]
fn size(&$app: App, $request: Request): int {
  $app.size = $request.body.len()
  $app.size
}

#[Route.get("/sleep")]
fn sleep(): str {
  time.sleep(24h)
  "slept"
}

fn main() {
  $app := App { size: 0 }
  http.serve_with(&$app, port: 0, body_timeout: BODY, stop_timeout: STOP)
}
"#;
    Server::run(name, &program.replace("BODY", body).replace("STOP", stop))
}

#[test]
fn slow_bodies() {
    let s = with_limits("slow_bodies", "600ms", "24h");
    let head = "POST /size HTTP/1.1\r\nHost: a\r\nContent-Type: application/json\r\nContent-Length: 5\r\n\r\n";
    let mut c = s.connect();
    c.write_all(format!("{head}[\"a").as_bytes()).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    c.write_all(b"\"]").unwrap();
    read_to(&mut c, "\r\n\r\n5");
    let start = Instant::now();
    c.write_all(format!("{head}[\"a").as_bytes()).unwrap();
    let answer = read_to(&mut c, "}");
    has(&answer, "408", r#"{"error":"the body took too long"}"#);
    let time = start.elapsed();
    assert!(
        time > Duration::from_millis(500) && time < Duration::from_secs(5),
        "{time:?}"
    );
}

#[cfg(unix)]
#[test]
fn slow_last_answers() {
    let mut s = with_limits("slow_last_answers", "24h", "600ms");
    let mut c = s.connect();
    c.write_all(b"GET /sleep HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    s.terminate();
    // The connection is closed without an answer.
    assert_eq!(c.read(&mut [0; 1]).unwrap_or(0), 0);
    let time = start.elapsed();
    assert!(
        time > Duration::from_millis(500) && time < Duration::from_secs(5),
        "{time:?}"
    );
    assert_eq!(s.process.wait().unwrap().code(), Some(1));
}

#[test]
fn packed_answers() {
    let program = r#"
use http
use http.{Header, Request, Response, Route}

#[Route.get("/{n}")]
fn text($n: int, $request: Request): Response {
  $r := Response.new($request).with_text((1...$n).to_arr().map(|$_| "Ana ").join(""))
  match $request.query("kind") {
    some("own") => $r.with_header(Header.CONTENT_ENCODING, "own")
    some("part") => $r.with_status(206)
    some("vary") => $r.with_header(Header.VARY, "Origin, accept-encoding")
    _ => $r
  }
}

fn main() {
  print(http.handle(Request.new(.get, "/1000").with_header(Header.ACCEPT_ENCODING, "gzip")).headers.len())
  http.serve(port: 0, gzip: true)
}
"#;
    let s = Server::run("gzip", program);
    // Gives the start of the answer and its body, unpacked if it was packed.
    let get = |method: &str, path: &str, takes: &str| {
        let mut c = s.connect();
        let request =
            format!("{method} {path} HTTP/1.1\r\nHost: a\r\nAccept-Encoding: {takes}\r\nConnection: close\r\n\r\n");
        c.write_all(request.as_bytes()).unwrap();
        let mut all = Vec::new();
        c.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8(all[..end].to_vec()).unwrap();
        let mut body = all[end..].to_vec();
        if head.contains("content-encoding: gzip") && !body.is_empty() {
            assert!(
                body.len() * 20 < 4 * path[1..].parse::<usize>().unwrap_or(1000),
                "{head}"
            );
            let mut text = Vec::new();
            flate2::read::GzDecoder::new(&*body).read_to_end(&mut text).unwrap();
            body = text;
        }
        (head, String::from_utf8(body).unwrap())
    };
    let vary = "vary: Accept-Encoding\r\n";
    // The last one takes longer to pack.
    for n in [1000, 1_000_000] {
        let (head, body) = get("GET", &format!("/{n}"), "br, gzip");
        assert!(
            head.contains("content-encoding: gzip\r\n") && head.contains(vary),
            "{head}"
        );
        assert_eq!(body, "Ana ".repeat(n));
    }
    let (head, _) = get("HEAD", "/1000", "gzip");
    assert!(head.contains("content-encoding: gzip\r\n"), "{head}");
    let (head, _) = get("GET", "/1000?kind=vary", "gzip");
    assert!(
        head.contains("content-encoding: gzip\r\n") && !head.contains(vary),
        "{head}"
    );
    let (head, body) = get("GET", "/1000", "br");
    assert!(!head.contains("content-encoding") && head.contains(vary), "{head}");
    assert_eq!(body.len(), 4000);
    for path in ["/100", "/1000?kind=own", "/1000?kind=part", "/x"] {
        let (head, _) = get("GET", path, "gzip");
        assert!(!head.contains("gzip") && !head.contains(vary), "{head}");
    }
}

#[test]
fn bodies_that_are_no_text() {
    let program = r#"
use http
use http.{Raw, Request, Response, Route}

#[Route.get("/image")]
fn image($request: Request): Response {
  $bytes := b"\x89P\0\xff"
  Response.new($request).with_body(Raw.new($bytes, content_type: "image/png"))
}

fn main() { http.serve(port: 0) }
"#;
    let s = Server::run("binary", program);
    let mut c = s.connect();
    // The answer has nothing of the request, such as its headers.
    c.write_all(b"GET /image HTTP/1.1\r\nHost: a\r\nX-Own: 1\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut all = Vec::new();
    c.read_to_end(&mut all).unwrap();
    assert!(all.ends_with(b"\r\n\r\n\x89P\0\xff"), "{all:?}");
    let head = String::from_utf8_lossy(&all);
    assert!(
        head.contains("content-type: image/png\r\n") && head.contains("content-length: 4\r\n"),
        "{head}"
    );
    assert!(!head.contains("x-own"), "{head}");
}

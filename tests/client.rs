//! `http.Client` against servers that note what they get: which connections stay open, what a redirect
//! passes on, HTTPS and proxies.

use rustls::crypto::aws_lc_rs;
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);

/// Writes a program and gives the command that runs it. The program gets the arguments that are added.
fn program(name: &str, text: &str) -> Command {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("client_{name}.card"));
    std::fs::write(
        &path,
        format!("use env\nuse http\nuse http.{{Client, Request, Session}}\nuse proc\n{text}"),
    )
    .unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_cardinal"));
    c.arg(path);
    // Cargo sets this one.
    c.env_remove("SSL_CERT_DIR");
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "REQUEST_METHOD"] {
        c.env_remove(name).env_remove(name.to_lowercase());
    }
    c
}

/// Runs it to its end and checks what it prints.
#[track_caller]
fn prints(c: &mut Command, want: &str) {
    let out = c.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{errors}");
    assert!(out.status.success(), "{errors}");
}

/// Reads a request up to the end of its body. Gives nothing if the connection closes.
fn read_request(s: &mut impl BufRead) -> Option<String> {
    let mut text = String::new();
    while !text.ends_with("\r\n\r\n") {
        if s.read_line(&mut text).ok()? == 0 {
            return None;
        }
    }
    let length = text.lines().find_map(|l| l.strip_prefix("content-length: "));
    let mut body = vec![0; length.map_or(0, |n| n.parse().unwrap())];
    s.read_exact(&mut body).ok()?;
    Some(text + &String::from_utf8(body).unwrap())
}

fn ok(body: &str) -> String {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

/// Something that listens and handles each connection on a thread of its own. Gives its address.
fn listen(handle: impl Fn(usize, TcpStream) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let handle = Arc::new(handle);
    std::thread::spawn(move || {
        for (i, s) in listener.incoming().enumerate() {
            let (s, handle) = (s.unwrap(), Arc::clone(&handle));
            s.set_read_timeout(Some(LONG)).unwrap();
            std::thread::spawn(move || handle(i, s));
        }
    });
    address
}

/// A server that gives the number of the connection and the request to `answer`. It closes the
/// connection when there is no answer, and passes on each request and `closed` when the client does.
fn serve(answer: impl Fn(usize, &str) -> Option<String> + Send + Sync + 'static) -> (String, Receiver<String>) {
    let (sender, seen) = channel();
    let sender = Mutex::new(sender);
    let tell = move |what: String| drop(sender.lock().unwrap().send(what));
    let address = listen(move |i, s| {
        let mut s = BufReader::new(s);
        while let Some(r) = read_request(&mut s) {
            let a = answer(i, &r);
            tell(r);
            match a {
                Some(a) => s.get_mut().write_all(a.as_bytes()).unwrap(),
                None => return,
            }
        }
        tell("closed".into());
    });
    (address, seen)
}

#[test]
fn connections_are_used_again() {
    let (address, _) = serve(|i, r| {
        if r.contains("/slow") {
            std::thread::sleep(Duration::from_millis(300));
        }
        Some(ok(&i.to_string()))
    });
    let mut c = program(
        "again",
        r#"
        fn main() {
          $at := $"http://{proc.args()[0]}/"
          $session := Session.new()
          $a := Client.new(session: $session)
          $b := Client.new(base_url: $at, session: $session)
          print([$a.get($at), $b.get("/"), $b.with_env_proxy().get("/")].map(|$r| $r.unwrap().body))
          // Two at once take two of them.
          $both := [spawn { $b.get("/slow") }, spawn { $b.get("/slow") }]
          print($both.map(|$t| $t.wait().unwrap().body).contains?("1"))
          // Without a session, only copies share them.
          $own := Client.new()
          $copy := $own
          print([$own.get($at), $copy.get($at), Client.new().get($at)].map(|$r| $r.unwrap().body))
        }"#,
    );
    prints(c.arg(address), "[\"0\", \"0\", \"0\"]\ntrue\n[\"2\", \"2\", \"3\"]\n");
}

#[test]
fn a_cancelled_request_closes_its_connection() {
    // It never ends its answer.
    let (address, seen) = serve(|_, _| Some("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf".into()));
    let mut c = program(
        "cancelled",
        r#"
        fn main() {
          $at := $"http://{proc.args()[0]}/"
          print(Client.new(timeout: 300ms).get($at).err().unwrap().status)
          print(spawn { Client.new().get($at) }.wait_for(300ms))
          print(read_line())
        }"#,
    );
    let mut p = c
        .arg(address)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The program still runs when they are closed.
    let what = [(); 4].map(|()| seen.recv_timeout(LONG).unwrap());
    assert_eq!(what.iter().filter(|w| *w == "closed").count(), 2, "{what:?}");
    assert_eq!(p.try_wait().unwrap(), None);
    p.stdin.take().unwrap().write_all(b"x\n").unwrap();
    let mut out = String::new();
    p.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert_eq!(out, "504\nnone\nsome(\"x\")\n");
    p.wait().unwrap();
}

#[test]
fn servers_that_give_no_answer() {
    // The first request on a connection gets an answer, and the next one finds it closed.
    let used = Mutex::new(Vec::new());
    let (closes, seen) = serve(move |i, r| {
        let mut used = used.lock().unwrap();
        if used.contains(&i) || r.contains("/never") {
            return None;
        }
        used.push(i);
        Some(ok("yes"))
    });
    let (nonsense, _) = serve(|_, _| Some("220 smtp ready\r\n\r\n".into()));
    let (bytes, _) = serve(|_, _| Some("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n".into()));
    let mut c = program(
        "no_answer",
        r#"
        fn main() {
          $at := proc.args().map(|$a| $"http://{$a}")
          $api := Client.new()
          print($api.get($at[0]).unwrap().body)
          print($api.get($at[0]).unwrap().body)               // asks again
          print($api.query($at[0], 1).unwrap().body)          // asks again too
          print($api.post($at[0], 1).err().unwrap().message)  // does not
          print($api.get($"{$at[0]}/never").err().unwrap().message)
          print($api.get($at[1]).err().unwrap().message.starts_with?("the server did not answer with valid HTTP"))
          print($api.send(Request.new(.get, $at[2]).with_timeout(100ms)).err().unwrap().status)
        }"#,
    );
    let closed = "the server closed the connection without an answer";
    prints(
        c.args([closes, nonsense, bytes]),
        &format!("yes\nyes\nyes\n{closed}\n{closed}\ntrue\n504\n"),
    );
    assert_eq!(seen.try_iter().filter(|r| r.starts_with("POST")).count(), 1);
}

#[test]
fn servers_that_start_again() {
    // It forgets its 5 connections and closes each of them when the next request comes, but takes new ones.
    let all = Barrier::new(5);
    let used = Mutex::new(HashSet::new());
    let (address, seen) = serve(move |i, _| {
        if !used.lock().unwrap().insert(i) {
            return None;
        }
        if i < 5 {
            all.wait();
        }
        Some(ok(&i.to_string()))
    });
    let mut c = program(
        "start_again",
        r#"
        fn main() {
          $at := $"http://{proc.args()[0]}"
          $api := Client.new()
          $tasks := (1...5).to_arr().map(|$_| spawn { $api.get($at).unwrap().status })
          print($tasks.map(|$t| $t.wait()))
          print($api.get($at).map(|$r| $r.body).map_err(|$e| $e.message))
        }"#,
    );
    prints(c.arg(address), "[200, 200, 200, 200, 200]\nok(\"5\")\n");
    // The last one was sent on all of them.
    assert_eq!(seen.try_iter().filter(|r| r != "closed").count(), 5 + 5 + 1);
}

#[test]
fn what_redirects_pass_on() {
    let (other, seen_by_other) = serve(|_, _| Some(ok("other")));
    let to = other.clone();
    let (first, seen_by_first) = serve(move |_, r| {
        let found = |status, to: &str| format!("HTTP/1.1 {status} x\r\nLocation: {to}\r\nContent-Length: 3\r\n\r\nxxx");
        Some(match r.split(' ').nth(1).unwrap() {
            "/keep" => found(307, "here"),
            "/get" => found(303, "/here"),
            "/other" => found(308, &format!("//{to}/there")),
            "/file" => found(302, "file:///etc/passwd"),
            _ => ok("first"),
        })
    });
    let mut c = program(
        "redirects",
        r#"
        fn main() {
          $api := Client.new(base_url: $"http://{proc.args()[0]}", headers: [("X-Key", "k"), ("Accept", "a")])
          $other := proc.args()[1]
          for $path in ["/keep", "/get", "/other"] {
            $request := Request.new(.post, $path).with_body([1]).with_header("Authorization", "secret")
            print($api.send($request).unwrap().body)
          }
          print($api.get($"http://{$other}/full").unwrap().body)
          print($api.get("/file").err().unwrap().message)
        }"#,
    );
    let cannot = "cannot follow a redirect: the address must start with `http://` or `https://`";
    prints(
        c.args([first, other]),
        &format!("first\nfirst\nother\nother\n{cannot}\n"),
    );
    let of = |seen: Receiver<String>, path: &str| {
        let r = seen
            .try_iter()
            .filter(|r| r.contains(&format!(" {path} ")))
            .collect::<Vec<_>>();
        r.into_iter().map(|r| r.to_lowercase()).collect::<Vec<_>>()
    };
    let here = of(seen_by_first, "/here");
    assert!(
        here[0].starts_with("post") && here[0].ends_with("\r\n\r\n[1]"),
        "{here:?}"
    );
    assert!(here[1].starts_with("get") && here[1].ends_with("\r\n\r\n"), "{here:?}");
    assert!(!here[1].contains("content-"), "{here:?}");
    assert!(
        here.iter().all(|r| r.contains("secret") && r.contains("x-key: k")),
        "{here:?}"
    );
    let there: Vec<_> = seen_by_other
        .try_iter()
        .map(|r| r.to_lowercase())
        .filter(|r| r != "closed")
        .collect();
    assert_eq!(there.len(), 2);
    assert!(
        there[0].starts_with("post /there") && there[0].ends_with("[1]"),
        "{there:?}"
    );
    assert!(there[0].contains("content-type: application/json"), "{there:?}");
    for r in there {
        assert!(
            !r.contains("secret") && !r.contains("x-key") && r.contains("accept: a"),
            "{r}"
        );
    }
}

/// The sums leave numbers where the variables of the next function are, which must not be sent. The loops
/// keep those functions out of `main`.
#[test]
fn bodies_that_are_nothing() {
    let (address, _) = serve(|_, r| Some(ok(r.split_once("\r\n\r\n").unwrap().1)));
    let sum = (0..24).fold("$n - 100".to_string(), |s, _| format!("($n - 100) - ({s})"));
    let methods = ["post", "put", "patch", "query"];
    let sends = methods.map(|m| {
        format!(
            "fn {m}($c: Client): str {{ for _ in 0..<1 {{ return $c.{m}(\"/\", nothing).unwrap().body }}; \"\" }}\n"
        )
    });
    let calls = methods.map(|m| format!("print({sum})\nprint({m}($c))\n"));
    let main = "$n := -1\n$c := Client.new(base_url: $\"http://{proc.args()[0]}\")";
    let text = format!("{}fn main() {{\n{main}\n{}}}", sends.concat(), calls.concat());
    prints(program("nothing", &text).arg(address), &"-101\nnull\n".repeat(4));
}

#[test]
fn bodies_that_are_no_text() {
    let (sender, seen) = channel();
    let sender = Mutex::new(sender);
    // It asks for each request once more, somewhere else.
    let address = listen(move |_, s| {
        let mut s = BufReader::new(s);
        loop {
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if s.read_line(&mut head).unwrap() == 0 {
                    return;
                }
            }
            let value = |name: &str| Some(head.lines().find_map(|l| l.strip_prefix(name))?.to_string());
            let mut body = vec![0; value("content-length: ").unwrap().parse().unwrap()];
            s.read_exact(&mut body).unwrap();
            sender
                .lock()
                .unwrap()
                .send((value("content-type: ").unwrap(), body))
                .unwrap();
            let answer = match head.contains(" /again ") {
                true => ok("done"),
                false => "HTTP/1.1 307 x\r\nLocation: /again\r\nContent-Length: 0\r\n\r\n".into(),
            };
            s.get_mut().write_all(answer.as_bytes()).unwrap();
        }
    });
    let mut c = program(
        "bodies",
        r#"
        use http.{Multipart, Raw}
        fn main() {
          $all := bin.from_arr((0...255).to_arr().map(|$n| $n as u8))
          $at := $"http://{proc.args()[0]}/"
          print(Client.new().post($at, Raw.new($all, content_type: "image/png")).unwrap().body)
          $form := Multipart.new().with_field("a", "é").with_file("f", $all, filename: "x.png", content_type: "image/png")
          print(Client.new().put($at, $form).unwrap().body)
        }"#,
    );
    prints(c.arg(address), "done\ndone\n");
    let all: Vec<u8> = (0..=255).collect();
    let seen: Vec<_> = seen.try_iter().collect();
    assert_eq!(seen.len(), 4);
    assert!(seen[0] == seen[1] && seen[2] == seen[3], "{seen:?}");
    assert_eq!(seen[0], ("image/png".into(), all.clone()));
    let b = seen[2].0.strip_prefix("multipart/form-data; boundary=").unwrap();
    let mut want = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\né\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"f\"; filename=\"x.png\"\r\n\
         Content-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    want.extend(all);
    want.extend(format!("\r\n--{b}--\r\n").into_bytes());
    assert_eq!(seen[2].1, want);
}

// ---- HTTPS and proxies ----

/// A certificate authority and a server for `localhost` that it trusts. Gives the address of the server
/// and the certificate of the authority.
fn serve_https(body: &'static str) -> (String, String) {
    let (ca_key, key) = (rcgen::KeyPair::generate().unwrap(), rcgen::KeyPair::generate().unwrap());
    let mut ca = rcgen::CertificateParams::new(vec![]).unwrap();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca, ca_key);
    let own = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    let cert = own.signed_by(&key, &issuer).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let config = Arc::new(config);
    let address = listen(move |_, s| {
        let tls = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
        let mut s = BufReader::new(rustls::StreamOwned::new(tls, s));
        while read_request(&mut s).is_some() {
            s.get_mut().write_all(ok(body).as_bytes()).unwrap();
        }
    });
    (address.replace("127.0.0.1", "localhost"), ca_cert.pem())
}

#[test]
fn https() {
    let (address, ca) = serve_https("safe");
    let mut c = program(
        "https",
        r#"
        fn main() {
          $url := $"https://{proc.args()[0]}/"
          $own := Client.new(extra_ca: proc.args()[1])
          print(($own.get($url).unwrap().body, $own.get($url).unwrap().body))
          print(Client.new().get($url).err().unwrap().message.starts_with?("cannot connect: invalid peer certificate"))
          // The certificate is for another name.
          print($own.get($url.replace("localhost", "127.0.0.1")).err().unwrap().message.contains?("not valid for name"))
          print($own.get($url.replace("https", "http")).err().some?())
        }"#,
    );
    prints(
        c.args([&address, &ca]).env_remove("SSL_CERT_FILE"),
        "(\"safe\", \"safe\")\ntrue\ntrue\ntrue\n",
    );

    // The certificates of the system can be somewhere else.
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("client_ca.pem");
    std::fs::write(&file, ca).unwrap();
    let mut c = program(
        "https_system",
        r#"fn main() { print(Client.new().get($"https://{proc.args()[0]}").map(|$r| $r.body).map_err(|$e| $e.message)) }"#,
    );
    prints(c.arg(&address).env("SSL_CERT_FILE", file), "ok(\"safe\")\n");
    let mut c = program(
        "https_none",
        r#"fn main() { print(Client.new().get($"https://{proc.args()[0]}").err().unwrap().message.contains?("ca-certificates")) }"#,
    );
    let none = Path::new(env!("CARGO_TARGET_TMPDIR")).join("client_no_ca.pem");
    std::fs::write(&none, "").unwrap();
    prints(c.arg(&address).env("SSL_CERT_FILE", none), "true\n");
}

/// A proxy that asks for `me` and `p@ss`, and answers requests without HTTPS itself. It connects to
/// `localhost` only.
fn proxy() -> (String, Receiver<String>) {
    let (sender, seen) = channel();
    let sender = Mutex::new(sender);
    let address = listen(move |_, s| {
        let mut s = BufReader::new(s);
        while let Some(r) = read_request(&mut s) {
            sender.lock().unwrap().send(r.clone()).unwrap();
            let to = r.split(' ').nth(1).unwrap();
            // It stands for `me:p@ss`.
            let known = r.to_lowercase().contains("proxy-authorization: basic bwu6cebzcw==");
            if !known {
                let no = "HTTP/1.1 407 x\r\nContent-Length: 0\r\n\r\n";
                s.get_mut().write_all(no.as_bytes()).unwrap();
            } else if !r.starts_with("CONNECT") {
                s.get_mut().write_all(ok(&format!("proxy {to}")).as_bytes()).unwrap();
            } else if !to.starts_with("localhost:") {
                s.get_mut().write_all(b"HTTP/1.1 502 x\r\n\r\n").unwrap();
                return;
            } else {
                s.get_mut().write_all(b"HTTP/1.1 200 x\r\n\r\n").unwrap();
                let (mut a, mut b) = (s.into_inner(), TcpStream::connect(to).unwrap());
                let (mut a2, mut b2) = (a.try_clone().unwrap(), b.try_clone().unwrap());
                std::thread::spawn(move || std::io::copy(&mut a2, &mut b2));
                let _ = std::io::copy(&mut b, &mut a);
                return;
            }
        }
    });
    (address, seen)
}

#[test]
fn through_a_proxy() {
    let (secure, ca) = serve_https("safe");
    let (proxy, seen) = proxy();
    let mut c = program(
        "proxy",
        r#"
        fn main() {
          $secure := proc.args()[0]
          $ca := proc.args()[1]
          $proxy := proc.args()[2]
          $api := Client.new(extra_ca: $ca, proxy: some($"http://me:p%40ss@{$proxy}"))
          print($api.get("http://a.example/x?y").unwrap().body)
          print($api.get($"https://{$secure}/").unwrap().body)
          print($api.get("https://b.example/").err().unwrap().message)
          $wrong := Client.new(proxy: some($"http://me:no@{$proxy}"))
          print($wrong.get("http://a.example/").err().unwrap().message)
          print($wrong.get("https://a.example/").err().unwrap().message)
          print(Client.new(proxy: some("localhost:1")).get("http://a.example/").err().unwrap().message)
          print(Client.new(proxy: some("localhost:1")).get("https://a.example/").err().unwrap().message)
          print(Client.new(extra_ca: $ca, proxy: some("")).get($"https://{$secure}/").unwrap().body)
        }"#,
    );
    prints(
        c.args([&secure, &ca, &proxy]),
        "proxy http://a.example/x?y\n\
         safe\n\
         the proxy does not connect to the server\n\
         Request failed with status code 407\n\
         the proxy asks for another name or password\n\
         cannot connect to the proxy: connection refused\n\
         cannot connect to the proxy: connection refused\n\
         safe\n",
    );
    let seen: Vec<String> = seen.try_iter().collect();
    assert!(seen[1].starts_with(&format!("CONNECT {secure} HTTP/1.1")), "{seen:?}");
}

#[test]
fn packed_answers() {
    let gzip = |text: &[u8]| {
        let mut to = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        to.write_all(text).unwrap();
        to.finish().unwrap()
    };
    // A small answer that is larger than 100 MB unpacked.
    let huge = zstd::encode_all(std::io::repeat(b'a').take(101 << 20), 1).unwrap();
    assert!(huge.len() < 100_000);
    let (sender, seen) = channel();
    let sender = Mutex::new(sender);
    let address = listen(move |_, s| {
        let mut s = BufReader::new(s);
        while let Some(r) = read_request(&mut s) {
            let (kind, body) = match r.split(' ').nth(1).unwrap() {
                "/gzip" => ("gzip", gzip("[1,\"é\"]".as_bytes())),
                "/zstd" => ("zstd", zstd::encode_all("[1,\"é\"]".as_bytes(), 1).unwrap()),
                "/plain" => ("identity", b"plain".to_vec()),
                "/half" => ("gzip", gzip(b"half")[..15].to_vec()),
                "/wrong" => ("zstd", b"wrong".to_vec()),
                "/huge" => ("zstd", huge.clone()),
                _ => ("gzip", vec![]),
            };
            sender.lock().unwrap().send(r).unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Encoding: {kind}\r\nContent-Length: {}\r\nX: y\r\n\r\n",
                body.len()
            );
            let _ = s.get_mut().write_all(&[head.as_bytes(), &body].concat());
        }
    });
    let mut c = program(
        "packed",
        r#"
        fn main() {
          $api := Client.new(base_url: $"http://{proc.args()[0]}")
          $gzip := $api.get("/gzip").unwrap()
          print(($gzip.status, $gzip.headers, $gzip.body))
          print($api.get("/zstd").unwrap().decode<(i64, str)>().unwrap())
          for $path in ["/plain", "/none"] {
            $r := $api.get($path).unwrap()
            print(($r.body, $r.header("content-encoding"), $r.header("content-length")))
          }
          for $path in ["/half", "/wrong", "/huge"] {
            $e := $api.get($path).err().unwrap()
            print(($e.status, $e.message, $e.response.some?()))
          }
          print($api.send(Request.new(.get, "/zstd").with_header("Accept-Encoding", "br")).unwrap().body)
          print($api.send(Request.new(.get, "/plain").with_header("Range", "bytes=0-9")).unwrap().body)
        }"#,
    );
    prints(
        c.arg(address),
        "(200, [(\"x\", \"y\")], \"[1,\\\"é\\\"]\")\n\
         (1, \"é\")\n\
         (\"plain\", some(\"identity\"), some(\"5\"))\n\
         (\"\", some(\"gzip\"), some(\"0\"))\n\
         (502, \"the answer is not valid gzip\", false)\n\
         (502, \"the answer is not valid zstd\", false)\n\
         (502, \"the answer is larger than 100 MB\", false)\n\
         [1,\"é\"]\n\
         plain\n",
    );
    let seen: Vec<String> = seen.try_iter().collect();
    let asked = |r: &String| {
        r.lines()
            .find_map(|l| Some(l.strip_prefix("accept-encoding: ")?.to_string()))
    };
    let asked: Vec<_> = seen.iter().map(asked).collect();
    assert!(
        asked[..7].iter().all(|a| a.as_deref() == Some("zstd, gzip")),
        "{asked:?}"
    );
    assert_eq!(asked[7..], [Some("br".into()), None]);
}

#[test]
fn how_long_connections_stay_open() {
    let (address, seen) = serve(|i, _| Some(ok(&i.to_string())));
    let mut c = program(
        "keep_alive",
        r#"
        use time
        fn main() {
          $at := $"http://{proc.args()[0]}/"
          $get := |$c: Client| $c.get($at).unwrap().body.parse<i64>().unwrap()
          $keeps := |$time: dur, $max: u32| {
            Client.new(session: Session.new(keep_alive_timeout: $time, max_connections: $max))
          }
          $api := $keeps(300ms, 9)
          print([$get($api), $get($api)])
          time.sleep(400ms)
          print($get($api))
          $once := $keeps(0s, 9)
          $limited := $keeps(0s, 1)
          print([$get($once), $get($once), $get($limited), $get($limited)])
        }"#,
    );
    prints(c.arg(address), "[0, 0]\n1\n[2, 3, 4, 5]\n");
    let seen: Vec<String> = seen.try_iter().collect();
    let once = seen.iter().filter(|r| r.contains("connection: close"));
    assert_eq!(once.count(), 4, "{seen:?}");
}

#[test]
fn clients_with_the_same_proxy_share_its_connections() {
    let (secure, ca) = serve_https("safe");
    let (proxy, seen) = proxy();
    let mut c = program(
        "proxy_shared",
        r#"
        fn main() {
          $url := $"https://{proc.args()[0]}/"
          $ca := proc.args()[1]
          $proxy := proc.args()[2]
          $session := Session.new()
          $same := |$p: str| Client.new(extra_ca: $ca, proxy: some($p), session: $session)
          print($same($"http://me:p%40ss@{$proxy}").get($url).unwrap().body)
          print($same($"me:p@ss@{$proxy}/").get($url).unwrap().body)
          print(Client.new(extra_ca: $ca, session: $session).with_env_proxy().get($url).unwrap().body)
          print($same($"me:no@{$proxy}").get($url).err().unwrap().message)
          print($same("").get($url).unwrap().body)
        }"#,
    );
    prints(
        c.args([&secure, &ca, &proxy])
            .env("HTTPS_PROXY", format!("http://me:p%40ss@{proxy}"))
            .env("NO_PROXY", "a.example"),
        "safe\nsafe\nsafe\nthe proxy asks for another name or password\nsafe\n",
    );
    let seen: Vec<String> = seen.try_iter().collect();
    assert_eq!(seen.len(), 2, "{seen:?}");
}

/// Starts it with a terminal's end of its input and output kept open.
fn start(c: &mut Command) -> std::process::Child {
    c.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

/// Has a program go on that waits for a line, and gives all that it has printed in the end.
fn end(mut p: std::process::Child) -> String {
    assert_eq!(p.try_wait().unwrap(), None);
    p.stdin.take().unwrap().write_all(b"x\n").unwrap();
    let mut out = String::new();
    p.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert!(p.wait().unwrap().success());
    out
}

fn wait_until_closed(seen: &Receiver<String>, count: usize) {
    let mut closed = 0;
    while closed < count {
        closed += usize::from(seen.recv_timeout(LONG).unwrap() == "closed");
    }
}

#[test]
fn connections_that_the_program_closes() {
    let (address, seen) = serve(|i, _| Some(ok(&i.to_string())));
    let (secure, ca) = serve_https("safe");
    let mut c = program(
        "close",
        r#"
        fn main() {
          $session := Session.new(max_connections: 1)
          $session.close_connections()    // there are none yet
          $at := $"http://{proc.args()[0]}/"
          $a := Client.new(session: $session)
          $safe := Client.new(extra_ca: proc.args()[2], session: $session)
          $other := Client.new()
          $all := || {
            print($safe.get($"https://{proc.args()[1]}/").unwrap().body)
            [$a.get($at), $safe.get($at), $a.get($at), $other.get($at)].map(|$r| $r.unwrap().body)
          }
          print($all())
          print($all())
          $session.close_connections()
          $session.close_connections()
          // The other client keeps its own.
          print($all())
          $session.close_connections()
          print(read_line())
          print($other.get($at).unwrap().body)
        }"#,
    );
    let p = start(c.args([address, secure, ca]));
    // The program still runs when they are closed.
    wait_until_closed(&seen, 4);
    let (a, b) = ("[\"0\", \"1\", \"0\", \"2\"]", "[\"3\", \"4\", \"3\", \"2\"]");
    assert_eq!(end(p), format!("safe\n{a}\nsafe\n{a}\nsafe\n{b}\nsome(\"x\")\n2\n"));
}

#[test]
fn connections_close_with_the_last_client() {
    let (address, seen) = serve(|i, _| Some(ok(&i.to_string())));
    let mut c = program(
        "close_unused",
        r#"
        struct App { api: Client }
        fn once($at: str): str { Client.new(session: Session.new()).get($at).unwrap().body }
        fn kept($at: str): App {
          $session := Session.new()
          $api := Client.new(session: $session)
          print($api.get($at).unwrap().body)
          App { api: Client.new(session: $session) }
        }
        fn main() {
          $at := $"http://{proc.args()[0]}/"
          print(once($at))
          print(spawn { Client.new().get($at).unwrap().body }.wait())
          for $i in 1...2 { print(Client.new().get($at).unwrap().body) }
          @app := some(kept($at))
          print(@app.unwrap().api.get($at).unwrap().body)
          print(read_line())
          @app = none
          print(read_line())
        }"#,
    );
    let mut p = start(c.arg(address));
    wait_until_closed(&seen, 4);
    // The app has the last one.
    std::thread::sleep(Duration::from_millis(100));
    assert!(seen.try_iter().all(|r| r != "closed"));
    p.stdin.as_mut().unwrap().write_all(b"x\n").unwrap();
    wait_until_closed(&seen, 1);
    assert_eq!(end(p), "0\n1\n2\n3\n4\n4\nsome(\"x\")\nsome(\"x\")\n");
}

/// Each of these leaves something that held a session, in another way.
#[test]
fn connections_close_at_the_end_of_a_scope() {
    let ways = [
        r#"if true { $s := Session.new(); $c := Client.new(session: $s); say($c, $at) }"#,
        r#"$f := || { $c := Client.new(); say($c, $at) }
          $f()"#,
        r#"match some(Client.new()) { some($c) => say($c, $at), none => {} }"#,
        r#"if some(Client.new()) is some($c) { say($c, $at) }"#,
        r#"print({ $c := Client.new(); $c.get($at).unwrap().body })"#,
        r#"for $x in 1...9 { $c := Client.new(); if $x == 1 { continue }; say($c, $at); break }"#,
        r#"for $c in [Client.new()] { say($c, $at) }"#,
        r#"@all := [Client.new()]
          for &@c in &@all { say(@c, $at) }
          @all.clear!()"#,
        r#"@n := 0
          while some(Client.new()) is some($c) and @n < 1 { @n += 1; say($c, $at) }"#,
        r#"print(loop { $c := Client.new(); break $c.get($at).unwrap().body })"#,
        r#"print(some(Client.new()).map(|$c| $c.get($at).unwrap().body).unwrap())"#,
        r#"spawn { $c := Client.new(); { $d := $c; say($d, $at) } }.wait()"#,
    ];
    let (address, seen) = serve(|i, _| Some(ok(&i.to_string())));
    let steps: Vec<_> = ways.iter().map(|w| format!("{w}\n          read_line()")).collect();
    let mut c = program(
        "close_scopes",
        &format!(
            r#"
        fn say($c: Client, $at: str) {{ print($c.get($at).unwrap().body) }}
        fn main() {{
          $at := $"http://{{proc.args()[0]}}/"
          {}
        }}"#,
            steps.join("\n          ")
        ),
    );
    let mut p = start(c.arg(address));
    for _ in ways {
        // The program waits right after the scope, and only goes on once it is closed.
        wait_until_closed(&seen, 1);
        p.stdin.as_mut().unwrap().write_all(b"x\n").unwrap();
    }
    let want: String = (0..ways.len()).map(|i| format!("{i}\n")).collect();
    assert_eq!(end(p), want);
}

/// Answers with the cookies that it gets. `/login` sets one and leads to `/me`.
fn with_cookies() -> String {
    let (address, _) = serve(|_, r| {
        let has = r.lines().find_map(|l| l.strip_prefix("cookie: ")).unwrap_or("nothing");
        let set = |cookie: &str| format!("Set-Cookie: {cookie}\r\n");
        Some(if r.starts_with("GET /login ") {
            let set = set("id=7; HttpOnly") + &set("old=1; Max-Age=0") + &set("shop=x; Path=/shop");
            format!("HTTP/1.1 302 Found\r\nLocation: /me\r\n{set}Content-Length: 0\r\n\r\n")
        } else if r.starts_with("GET /wrong ") {
            let set = set("no=1; Domain=example.com") + &set("id=8; Path=/");
            format!("HTTP/1.1 404 Not Found\r\n{set}Content-Length: 0\r\n\r\n")
        } else {
            ok(has)
        })
    });
    address
}

#[test]
fn cookies() {
    let at = with_cookies();
    // Cookies count for all ports of a host.
    let other = with_cookies().replace("127.0.0.1", "localhost");
    let mut c = program(
        "cookies",
        r#"
        fn main() {
          $at := $"http://{proc.args()[0]}"
          $session := Session.new()
          $api := Client.new(base_url: $at, session: $session)
          $same := Client.new(session: $session)
          print($api.get("/login").unwrap().body)
          print($same.get($"{$at}/shop/1").unwrap().body)
          print($session.cookies().map(|$c| $"{$c.name}={$c.value} {$c.domain} {$c.path}"))
          print($session.cookies()[0])
          print($api.get("/wrong").err().unwrap().response.unwrap().status)
          print($api.send(Request.new(.get, "/").with_header("Cookie", "own=1")).unwrap().body)
          // Others do not get them.
          print($same.get($"http://{proc.args()[1]}/").unwrap().body)
          print(Client.new(base_url: $at, session: Session.new()).get("/").unwrap().body)
          $session.clear_cookies()
          print($"{$api.get("/").unwrap().body} {$session.cookies()}")
          // A client without a session keeps none.
          print(Client.new(base_url: $at).get("/login").unwrap().body)
        }"#,
    );
    let want = "id=7\nshop=x; id=7\n[\"id=7 127.0.0.1 /\", \"shop=x 127.0.0.1 /shop\"]\n\
                Cookie { name: \"id\", value: \"***\", domain: \"127.0.0.1\", path: \"/\" }\n404\n\
                own=1; id=8\nnothing\nnothing\nnothing []\nnothing\n";
    prints(c.args([at, other]), want);
}

#[test]
fn answers_that_are_kept() {
    let counted = Mutex::new(0);
    let (address, seen) = serve(move |_, r| {
        let mut n = counted.lock().unwrap();
        *n += 1;
        let (status, headers) = match r.split(' ').nth(1).unwrap() {
            "/fresh" => ("200 OK", "Cache-Control: max-age=60\r\n"),
            "/moved" => ("302 Found", "Location: /fresh\r\n"),
            "/tag" if r.contains("if-none-match: \"a\"") => {
                return Some("HTTP/1.1 304 Not Modified\r\nETag: \"a\"\r\n\r\n".into());
            }
            "/tag" => ("200 OK", "ETag: \"a\"\r\n"),
            _ => ("200 OK", ""),
        };
        let body = n.to_string();
        Some(format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        ))
    });
    let mut c = program(
        "kept",
        r#"
        fn main() {
          $at := $"http://{proc.args()[0]}"
          $session := Session.new(cache_size: 1_000_000)
          $api := Client.new(base_url: $at, session: $session)
          $ask := |$r: Request| $api.send($r).unwrap().body
          $get := |$path: str| $ask(Request.new(.get, $path))
          print([$get("/fresh"), $get("/fresh"), Client.new(session: $session).get($"{$at}/fresh").unwrap().body])
          print([$get("/plain"), $get("/plain")])
          print([$get("/tag"), $get("/tag"), $"{$api.get("/tag").unwrap().status}"])
          print($get("/moved"))
          // Each user has their own.
          $of := |$who: str| $ask(Request.new(.get, "/fresh").with_header("Authorization", $who))
          print([$of("a"), $of("b"), $of("a"), $get("/fresh")])
          print([$ask(Request.new(.get, "/fresh").with_header("Cache-Control", "no-cache")), $get("/fresh")])
          $api.post("/fresh", 1).unwrap()
          print($get("/fresh"))
          $session.close_connections()
          print($get("/fresh"))
          // Nothing is kept unless there is room for it.
          for $s in [Session.new(), Session.new(cache_size: 100)] {
            $api := Client.new(base_url: $at, session: $s)
            print($api.get("/fresh").unwrap().body != $api.get("/fresh").unwrap().body)
          }
        }"#,
    );
    let want = "[\"1\", \"1\", \"1\"]\n[\"2\", \"3\"]\n[\"4\", \"4\", \"200\"]\n1\n\
                [\"8\", \"9\", \"8\", \"1\"]\n[\"10\", \"10\"]\n12\n12\ntrue\ntrue\n";
    prints(c.arg(address), want);
    let asked: Vec<_> = seen.try_iter().filter(|r| r.contains("if-none-match")).collect();
    assert_eq!(asked.len(), 2);
}

#[test]
fn closing_connections_beside_requests() {
    let (sender, slow) = channel::<()>();
    let slow = Mutex::new(slow);
    let (address, seen) = serve(move |i, r| {
        if r.contains("/slow") {
            slow.lock().unwrap().recv_timeout(LONG).unwrap();
        }
        Some(ok(&i.to_string()))
    });
    let main = |options: &str| {
        format!(
            r#"
            fn main() {{
              $at := $"http://{{proc.args()[0]}}/"
              $session := Session.new({options})
              $api := Client.new(session: $session)
              $slow := spawn {{ $api.post($"{{$at}}slow", 1).unwrap().body }}
              print($api.get($at).unwrap().body)
              $session.close_connections()
              read_line()
              print($api.get($at).unwrap().body)
              read_line()
              print($slow.wait())
              print($api.get($at).unwrap().body)
              read_line()
            }}"#
        )
    };
    // With a limit, the third connection only opens because the one without a request is closed.
    for (name, options, first) in [("close_beside", "", 0), ("close_limit", "max_connections: 2", 3)] {
        let mut p = program(name, &main(options))
            .arg(&address)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = p.stdin.take().unwrap();
        let next = || seen.recv_timeout(LONG).unwrap();
        // The slow request is noted once it has its answer.
        assert!(next().starts_with("GET"));
        assert_eq!(next(), "closed");
        input.write_all(b"\n").unwrap();
        assert!(next().starts_with("GET"));
        sender.send(()).unwrap();
        input.write_all(b"\n").unwrap();
        let mut rest = [next(), next(), next()].map(|r| r.split(' ').next().unwrap().to_string());
        rest.sort();
        assert_eq!(rest, ["GET", "POST", "closed"]);
        assert_eq!(p.try_wait().unwrap(), None);
        drop(input);
        let mut out = String::new();
        p.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let mut got: Vec<usize> = out.lines().map(|l| l.parse().unwrap()).collect();
        // Which of the first two connections is the slow one is open.
        assert_eq!(got[1], first + 2, "{out}");
        assert_eq!(got[3], first + 2, "{out}");
        got.sort();
        assert_eq!(got, [first, first + 1, first + 2, first + 2], "{out}");
        assert!(p.wait().unwrap().success());
        assert_eq!(next(), "closed");
    }
}

#[test]
fn nothing_is_lost_when_connections_close() {
    let (address, _) = serve(|_, _| Some(ok("yes")));
    let mut c = program(
        "close_often",
        r#"
        fn main() {
          $at := $"http://{proc.args()[0]}/"
          for $session in [Session.new(), Session.new(max_connections: 3)] {
            $api := Client.new(session: $session)
            $all := (1...40).to_arr().map(|$i| spawn {
              for $n in 1...25 {
                // It would not be sent twice.
                $api.post($at, $n).unwrap()
                if $n % 5 == 0 { $session.close_connections() }
              }
            })
            for $t in $all { $t.wait() }
          }
          print("done")
        }"#,
    );
    prints(c.arg(address), "done\n");
}

/// Checks a session with `max_connections`. The server gives the number of the connection, after 20 ms.
fn limited(name: &str, main: &str, want: &str) -> Vec<String> {
    let (address, seen) = serve(|i, r| {
        let long = if r.contains("/slow") { 400 } else { 20 };
        std::thread::sleep(Duration::from_millis(long));
        // The client has to open another one then.
        let end = if r.contains("/last") {
            "Connection: close\r\n"
        } else {
            ""
        };
        Some(format!("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n{end}\r\n{i}"))
    });
    let main = format!("fn main() {{\n$at := $\"http://{{proc.args()[0]}}\"\n{main}\n}}");
    prints(program(name, &main).arg(address), want);
    seen.try_iter().filter(|r| r != "closed").collect()
}

#[test]
fn a_client_with_a_limit() {
    // Never more than 3, also with those that wait for the next request.
    let seen = limited(
        "limit",
        r#"
        $api := Client.new(base_url: $at, session: Session.new(max_connections: 3))
        $all := (1...60).to_arr().map(|$i| spawn $api.get($"/{$i}").unwrap())
        @used: map<str, i64> = [:]
        for $t in $all { @used[$t.wait().body] = 1 }
        @keys := @used.keys()
        @keys.sort!()
        print(@keys)
        "#,
        "[\"0\", \"1\", \"2\"]\n",
    );
    assert_eq!(seen.len(), 60);

    // One after the other, in their order. The wait counts for the timeout, and who gives up leaves the queue.
    let seen = limited(
        "limit_order",
        r#"
        $api := Client.new(base_url: $at, session: Session.new(max_connections: 1))
        $slow := spawn { $api.get("/slow").unwrap().body }
        $late := spawn { $api.send(Request.new(.get, "/late").with_timeout(100ms)).err().unwrap().message }
        $cancelled := spawn $api.get("/cancelled").unwrap()
        $rest := (1...9).to_arr().map(|$i| spawn { $api.with_env_proxy().get($"/{$i}").unwrap().body })
        print($cancelled.wait_for(50ms).none?())
        print($late.wait())
        print($slow.wait())
        print($rest.map(|$t| $t.wait()).join(""))
        "#,
        "true\ntimeout of 100ms exceeded\n0\n000000000\n",
    );
    let paths: Vec<&str> = seen.iter().map(|r| r.split(' ').nth(1).unwrap()).collect();
    assert_eq!(paths.join(""), "/slow/1/2/3/4/5/6/7/8/9");

    // A request that is cancelled while the server works on it gives its place to the next one, and so does a
    // connection that the server closes.
    limited(
        "limit_places",
        r#"
        $api := Client.new(base_url: $at, session: Session.new(max_connections: 1))
        print((spawn $api.get("/slow").unwrap()).wait_for(100ms).none?())
        print($api.get("/last").unwrap().body)
        print($api.get("/last").unwrap().body)
        print($api.get("/").unwrap().body)
        // Another session has a limit of its own.
        $other := Client.new(base_url: $at, session: Session.new(max_connections: 1))
        $slow := spawn { $api.get("/slow").unwrap().body }
        print($other.send(Request.new(.get, "/").with_timeout(300ms)).unwrap().body)
        print($slow.wait())
        "#,
        "true\n1\n2\n3\n4\n3\n",
    );
}

/// The connections that a client has open.
#[derive(Default)]
struct Open {
    /// Those that wait for requests.
    used: usize,
    /// Those with their last answer, until the client closes them.
    ending: Vec<TcpStream>,
    most: usize,
}

#[test]
fn closed_connections_count_until_they_are_gone() {
    let open = Arc::new(Mutex::new(Open::default()));
    let seen = Arc::clone(&open);
    let address = listen(move |_, s| {
        {
            let mut open = open.lock().unwrap();
            open.used += 1;
            // Asks the connections themselves, as this thread may run long after the client closed one.
            let waits = |s: &TcpStream| s.peek(&mut [0]).is_err_and(|e| e.kind() == ErrorKind::WouldBlock);
            open.ending.retain(waits);
            open.most = open.most.max(open.used + open.ending.len());
        }
        let mut s = BufReader::new(s);
        while let Some(r) = read_request(&mut s) {
            if !r.contains("0 HTTP") {
                s.get_mut().write_all(ok("").as_bytes()).unwrap();
                continue;
            }
            let mut s = s.into_inner();
            let mut open = open.lock().unwrap();
            let end = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
            s.write_all(end.as_bytes()).unwrap();
            // The client can have closed it already.
            let _ = s.shutdown(Shutdown::Write);
            s.set_nonblocking(true).unwrap();
            open.used -= 1;
            open.ending.push(s);
            return;
        }
    });
    let mut c = program(
        "limit_closed",
        r#"
        fn main() {
          $api := Client.new(base_url: $"http://{proc.args()[0]}", session: Session.new(max_connections: 5))
          $all := (1...1000).to_arr().map(|$i| spawn $api.get($"/{$i}").unwrap())
          print($all.map(|$t| $t.wait().status).to_seq().all?(|$s| $s == 200))
        }"#,
    );
    prints(c.arg(address), "true\n");
    assert_eq!(seen.lock().unwrap().most, 5);
}

#[test]
fn redirects_between_servers_with_a_limit() {
    // Each of them sends to the other one, so nobody can keep a place while waiting for the next.
    let there = Arc::new(Mutex::new(String::new()));
    let to = Arc::clone(&there);
    let (a, _) = serve(move |_, r| {
        let to = to.lock().unwrap();
        Some(match r.contains("/end") {
            true => ok("a"),
            false => format!("HTTP/1.1 302 x\r\nLocation: http://{to}/end\r\nContent-Length: 0\r\n\r\n"),
        })
    });
    let to = a.clone();
    let (b, _) = serve(move |_, r| {
        Some(match r.contains("/end") {
            true => ok("b"),
            false => format!("HTTP/1.1 302 x\r\nLocation: http://{to}/end\r\nContent-Length: 0\r\n\r\n"),
        })
    });
    *there.lock().unwrap() = b.clone();
    let mut c = program(
        "limit_redirects",
        r#"
        fn main() {
          $api := Client.new(timeout: 5s, session: Session.new(max_connections: 1))
          $at := proc.args().map(|$a| $"http://{$a}/")
          $all := (0..<40).to_arr().map(|$i| spawn { $api.get($at[$i % 2]).unwrap().body })
          print($all.map(|$t| $t.wait()).join(""))
        }"#,
    );
    prints(c.args([a, b]), &format!("{}\n", "ba".repeat(20)));
}

#[test]
fn proxies_from_the_environment() {
    let (address, _) = serve(|_, r| Some(ok(&format!("direct {}", r.split(' ').nth(1).unwrap()))));
    let (proxy, _seen) = proxy();
    let proxy = format!("me:p%40ss@{proxy}");
    let start = |name: &str| {
        let mut c = program(
            name,
            r#"
            fn get($api: Client, $url: str): str { match $api.get($url) { ok($r) => $r.body, err($e) => $e.message } }
            fn main() {
              $url := $"http://{proc.args()[0]}/"
              $api := Client.new(timeout: 5s)
              print(get($api, $url))
              print(get($api.with_env_proxy(), $url))
              print(get($api.with_env_proxy(), "https://a.example"))
            }"#,
        );
        c.arg(&address);
        c
    };
    let through = format!("proxy http://{address}/");
    let unknown = "cannot connect: the host was not found";
    let refused = "the proxy does not connect to the server";
    let gives = |c: &mut Command, http: &str, https: &str| prints(c, &format!("direct /\n{http}\n{https}\n"));
    gives(&mut start("env_none"), "direct /", unknown);
    gives(start("env_http").env("HTTP_PROXY", &proxy), &through, unknown);
    gives(start("env_lower").env("http_proxy", &proxy), &through, unknown);
    gives(start("env_https").env("HTTPS_PROXY", &proxy), "direct /", refused);
    gives(start("env_all").env("ALL_PROXY", &proxy), &through, refused);
    gives(
        start("env_not")
            .env("ALL_PROXY", &proxy)
            .env("NO_PROXY", "x.example, 127.0.0.0/8"),
        "direct /",
        refused,
    );
    // A web server puts a header of the client in this variable, for programs that it starts.
    gives(
        start("env_cgi").env("HTTP_PROXY", &proxy).env("REQUEST_METHOD", "GET"),
        "direct /",
        unknown,
    );

    let out = start("env_wrong")
        .env("ALL_PROXY", "socks5://me:secret@a")
        .output()
        .unwrap();
    let errors = String::from_utf8(out.stderr).unwrap();
    assert!(
        errors.contains("the environment variable `ALL_PROXY`: the address must start with"),
        "{errors}"
    );
    assert!(!errors.contains("secret"), "{errors}");
}

#[test]
fn a_mistake_in_the_options_stops_the_program() {
    for (code, want) in [
        (
            r#"Client.new(base_url: "a.example")"#,
            "`base_url`: the address must start with",
        ),
        (r#"Client.new(extra_ca: "x")"#, "`extra_ca` holds no certificate"),
        (
            r#"Client.new(headers: [("a b", "")])"#,
            "\"a b\" cannot be the name of a header",
        ),
        (
            "Session.new(max_connections: 0)",
            "`max_connections` must be at least 1",
        ),
        (
            "Session.new(keep_alive_timeout: 1s - 2s)",
            "`keep_alive_timeout` cannot be negative",
        ),
        (
            r#"Client.new(proxy: some("ftp://me:secret@a"))"#,
            "`proxy`: the address must start with `http://`",
        ),
        (
            r#"Client.new().with_proxy(secret.new("ftp://me:super_secret@a"))"#,
            "`proxy`: the address must start with `http://`",
        ),
        (
            r#"Client.new().send(Request.new(.get, "http://a").with_header("a", "\n"))"#,
            "the header `a` cannot hold",
        ),
        (
            r#"Client.new().with_bearer(secret.new("super_secret\n"))"#,
            "the header `Authorization` cannot hold this value",
        ),
        (
            r#"Client.new().send(Request.new(.get, "http://a").with_bearer(secret.new("super_secret\n")))"#,
            "the header `Authorization` cannot hold this value",
        ),
        (
            r#"Client.new().with_secret_header("X-Key", secret.new("super_secret\n"))"#,
            "the header `X-Key` cannot hold this value",
        ),
        (
            r#"Client.new().send(Request.new(.get, "http://a").with_secret_header("X-Key", secret.new("super_secret\n")))"#,
            "the header `X-Key` cannot hold this value",
        ),
        (
            r#"Client.new().send(Request.new(.get, "http://a").with_header("Connection", "close"))"#,
            "the client sets the header `Connection` itself",
        ),
        (
            r#"Client.new().send(Request.new(.connect, "http://a"))"#,
            "only a proxy gets `connect`",
        ),
    ] {
        let out = program("mistake", &format!("fn main() {{ print({code}) }}"))
            .output()
            .unwrap();
        let errors = String::from_utf8(out.stderr).unwrap();
        let message = errors.lines().next().unwrap_or("");
        assert!(
            message.contains(want) && !errors.contains("secret,") && !message.contains("super_secret"),
            "{errors}"
        );
        assert_eq!(out.status.code(), Some(101), "{errors}");
    }
}

#[test]
fn bearer_tokens() {
    let (address, _) = serve(|_, request| {
        let auth = request
            .lines()
            .find_map(|l| l.strip_prefix("authorization: "))
            .unwrap_or("none");
        Some(ok(auth))
    });
    let mut c = program(
        "bearer",
        r#"
        fn main() {
          $api := Client.new(base_url: $"http://{proc.args()[0]}").with_bearer(secret.new("client-tok"))
          print($"{$api}".contains?("client-tok"))
          print((try! $api.get("/")).body)
          print((try! $api.send(Request.new(.get, "/").with_bearer(secret.new("req-tok")))).body)
        }"#,
    );
    prints(c.arg(address), "false\nBearer client-tok\nBearer req-tok\n");
}

#[test]
fn secret_headers_on_client_and_request() {
    let (address, _) = serve(|_, request| {
        let keys: Vec<_> = request.lines().filter_map(|l| l.strip_prefix("x-key: ")).collect();
        let tags: Vec<_> = request.lines().filter_map(|l| l.strip_prefix("x-tag: ")).collect();
        Some(ok(&format!("keys={};tags={}", keys.join(","), tags.join(","))))
    });
    let mut c = program(
        "secret_headers",
        r#"
        fn main() {
          $api := Client.new(base_url: $"http://{proc.args()[0]}")
            .with_header("X-Tag", "a")
            .with_added_header("X-Tag", "b")
            .with_secret_header("X-Key", secret.new("client-key").prepend("k:"))
            .with_added_secret_header("X-Key", secret.new("second-key"))
          print($"{$api}".contains?("client-key") or $"{$api}".contains?("second-key"))
          $r1 := try! $api.get("/")
          print($r1.body)
          print($"{$r1.request}".contains?("client-key") or $"{$r1.request}".contains?("second-key"))
          $r2 := try! $api.send(Request.new(.get, "/").with_header("X-Key", "plain-key"))
          print($r2.body)
          print($"{$r2.request}".contains?("plain-key"))
        }"#,
    );
    prints(
        c.arg(address),
        "false\nkeys=k:client-key,second-key;tags=a,b\nfalse\nkeys=plain-key;tags=a,b\ntrue\n",
    );
}

#[test]
fn client_with_secret_proxy() {
    let (proxy, _) = serve(|_, request| {
        let auth = request
            .lines()
            .find_map(|l| l.strip_prefix("proxy-authorization: "))
            .unwrap_or("none");
        Some(ok(auth))
    });
    let mut c = program(
        "secret_proxy",
        r#"
        fn main() {
          $addr := proc.args()[0]
          $p := secret.new("pw").prepend("http://me:").append($"@{$addr}")
          $api := Client.new().with_proxy($p)
          print($"{$api}".contains?("pw"))
          print((try! $api.get("http://example.test/")).body)
        }"#,
    );
    prints(c.arg(proxy), "false\nBasic bWU6cHc=\n");
}

#[test]
fn many_wait_at_the_same_time() {
    let (address, _) = serve(|_, _| {
        std::thread::sleep(Duration::from_millis(300));
        Some(ok("1"))
    });
    let mut c = program(
        "many",
        r#"
        fn main() {
          $url := $"http://{proc.args()[0]}/"
          $tasks := (1...100).to_arr().map(|$_| spawn { Client.new().get($url).unwrap().body.parse<i64>().unwrap() })
          print($tasks.map(|$t| $t.wait()).to_seq().fold(0, |$a, $b| $a + $b))
        }"#,
    );
    let start = Instant::now();
    prints(c.arg(address), "100\n");
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

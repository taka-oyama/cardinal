//! The part of `http.serve` that talks to clients.
//!
//! It reads requests and sends responses on threads of its own, for many clients at once. The
//! program runs on the thread it always had, and takes the requests from a queue, so slow clients do
//! not hold it up.

use crate::http::{METHODS, NOT_TEXT};
use crate::packed::{gzip, takes_gzip};
use crate::signals;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{CONTENT_ENCODING, CONTENT_TYPE, ETAG, HeaderName, HeaderValue, VARY};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::future::pending;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Sleep, sleep, sleep_until, timeout};

/// How many requests can wait for the program. More of them wait with their clients.
const QUEUE: usize = 1024;
/// How long a client can take to send all that comes before the body.
const HEAD_TIME: Duration = Duration::from_secs(30);
/// How long a client can take to send a body.
const BODY_TIME: Duration = Duration::from_secs(30);
/// How long the last responses can take when the program is told to stop.
const STOP_TIME: Duration = Duration::from_secs(10);

/// Packing a shorter answer saves nothing, as it fits into one packet anyway.
const SMALL_BODY: u64 = 1 << 10;
/// Packing a longer answer takes about a millisecond or more.
const LARGE_BODY: u64 = 128 << 10;

type Response = hyper::Response<Full<Bytes>>;

/// What the program asks for in `http.serve`.
#[derive(Clone, Copy)]
pub struct Options {
    /// The largest body, in bytes.
    pub max_body: usize,
    /// How long to keep a connection that nobody uses.
    pub keep_alive: Duration,
    /// Whether to pack answers.
    pub gzip: bool,
}

/// A request, and where its answer goes.
pub struct Received {
    /// The place in `http::METHODS`.
    pub method: usize,
    pub path: String,
    /// What follows the `?`.
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub answer: oneshot::Sender<Answer>,
}

pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub struct Server {
    requests: mpsc::Receiver<Received>,
    /// Told once the program has answered the last requests, after it was told to stop.
    noticed: Option<oneshot::Sender<()>>,
    /// Stops all of it when dropped.
    runtime: Option<Runtime>,
}

impl Server {
    /// Starts to listen, and says so.
    pub fn start(host: &str, port: u16, options: Options) -> Result<Server, String> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .enable_all()
            .build()
            .map_err(|e| format!("cannot start a server: {e}"))?;
        let cannot = |e| format!("cannot listen on {host}, port {port}: {e}");
        let listener = runtime.block_on(TcpListener::bind((host, port))).map_err(cannot)?;
        let address = listener.local_addr().map_err(cannot)?;
        // Before anyone knows the address, so that a signal is never missed.
        let signals = signals::listen().map_err(|e| format!("cannot start a server: {e}"))?;
        signals::set_serves(true);
        let (queue, requests) = mpsc::channel(QUEUE);
        let (noticed, program_noticed) = oneshot::channel();
        runtime.spawn(accept(listener, signals.subscribe(), queue, options, program_noticed));
        eprintln!("listening on http://{address}");
        Ok(Server {
            requests,
            noticed: Some(noticed),
            runtime: Some(runtime),
        })
    }

    /// Waits for a request, but no longer than until `end`. After that it gives nothing, and `Some(None)`
    /// once the program is told to stop and the last answers are sent. A change of `news` ends the wait
    /// too.
    pub fn next(&mut self, end: Option<Instant>, news: Option<watch::Receiver<()>>) -> Option<Option<Received>> {
        if end.is_none() && news.is_none() {
            return Some(self.requests.blocking_recv());
        }
        let runtime = self.runtime.as_ref().expect("only `drop` takes it");
        runtime.block_on(async {
            let too_late = async {
                match end {
                    Some(end) => sleep_until(end.into()).await,
                    None => pending().await,
                }
            };
            let changed = async {
                match news {
                    Some(mut news) => drop(news.changed().await),
                    None => pending().await,
                }
            };
            tokio::select! {
                r = self.requests.recv() => Some(r),
                _ = too_late => None,
                _ = changed => None,
            }
        })
    }

    /// The same without waiting.
    pub fn try_next(&mut self) -> Option<Option<Received>> {
        match self.requests.try_recv() {
            Ok(r) => Some(Some(r)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        }
    }

    /// The program is done with the last requests, and does something else now. From here on a signal
    /// ends it, whatever it does, until this is dropped.
    pub fn done(&mut self) {
        if let Some(noticed) = self.noticed.take() {
            let _ = noticed.send(());
        }
    }

    pub fn stopped(&self) -> bool {
        self.noticed.is_none()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(r) = self.runtime.take() {
            r.shutdown_background();
        }
        signals::set_serves(false);
    }
}

/// Takes in clients until the program is told to stop. The program sees the end of the queue when
/// this and all clients are done.
async fn accept(
    listener: TcpListener,
    mut signals: watch::Receiver<u32>,
    queue: mpsc::Sender<Received>,
    options: Options,
    program_noticed: oneshot::Receiver<()>,
) {
    let (stop, stopped) = watch::channel(false);
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            client = listener.accept() => match client {
                Ok((stream, _)) => {
                    clients.spawn(serve(stream, queue.clone(), stopped.clone(), options));
                }
                // Such as too many open files. It may go better once a client has left.
                Err(_) => sleep(Duration::from_millis(50)).await,
            },
            Some(_) = clients.join_next() => {}
            _ = signals.changed() => break,
        }
    }
    drop(listener);
    let _ = stop.send(true);
    let all = async { while clients.join_next().await.is_some() {} };
    tokio::select! {
        _ = timeout(STOP_TIME, all) => {}
        // Asked twice, so somebody is in a hurry.
        _ = signals.changed() => std::process::exit(1),
    }
    clients.shutdown().await;
    drop(queue);
    // By now the program goes on, unless it is stuck in a function that answers. What it does next
    // may take long, and only this still ends it at a signal. One that asks for signals itself can be
    // busy with its last work instead, and has all the time it needs.
    if timeout(Duration::from_secs(1), program_noticed).await.is_ok() || signals::program_asks() {
        let _ = signals.changed().await;
    }
    std::process::exit(1);
}

/// Answers the requests of one client.
async fn serve(stream: TcpStream, queue: mpsc::Sender<Received>, mut stopped: watch::Receiver<bool>, options: Options) {
    let _ = stream.set_nodelay(true);
    let turn = Arc::new(AtomicU32::new(0));
    let service = service_fn(async |request| {
        turn.fetch_add(1, Ordering::Relaxed);
        let answer = answer(request, &queue, options).await;
        turn.fetch_add(1, Ordering::Relaxed);
        answer
    });
    let line = Line {
        stream,
        keep_alive: options.keep_alive,
        turn: Arc::clone(&turn),
        seen: 0,
        waits: Waits::Head,
        since: None,
        write_since: None,
        blocked: false,
        timer: Box::pin(sleep(HEAD_TIME)),
    };
    let client = http1::Builder::new()
        // `Line` does this better: it knows whether the client still takes the last answer.
        .header_read_timeout(None)
        .keep_alive(!options.keep_alive.is_zero())
        .serve_connection(TokioIo::new(line), service);
    tokio::pin!(client);
    tokio::select! {
        _ = client.as_mut() => return,
        _ = stopped.wait_for(|s| *s) => client.as_mut().graceful_shutdown(),
    }
    let _ = client.await;
}

/// What a client is to send next.
#[derive(Clone, Copy, PartialEq)]
enum Waits {
    /// Another request, or nothing any more.
    Request,
    /// The rest of a request, or the first one.
    Head,
}

/// The connection to a client. It ends once the client has sent nothing for too long.
struct Line {
    stream: TcpStream,
    keep_alive: Duration,
    /// Goes up when a request goes to `answer` and when it comes back. So it is odd in between.
    turn: Arc<AtomicU32>,
    /// The last `turn` that this has seen.
    seen: u32,
    waits: Waits,
    /// Set once it waits. Asking for the time takes a moment, so this is left for when it has to.
    since: Option<Instant>,
    /// Set while a write is blocked waiting for a slow client.
    write_since: Option<Instant>,
    /// Whether the client has not taken all of the last answer yet.
    blocked: bool,
    timer: Pin<Box<Sleep>>,
}

impl Line {
    /// Whether the client is to send something, and not to get an answer.
    fn waits(&mut self) -> bool {
        let turn = self.turn.load(Ordering::Relaxed);
        if turn != self.seen {
            self.seen = turn;
            self.waits = Waits::Request;
            self.since = None;
        }
        turn.is_multiple_of(2) && !self.blocked
    }

    /// Whether that took too long. If not, the task wakes up when it does.
    fn poll_too_late(&mut self, cx: &mut Context) -> Poll<()> {
        let time = match self.waits {
            Waits::Request => self.keep_alive,
            Waits::Head => HEAD_TIME,
        };
        let end = *self.since.get_or_insert_with(Instant::now) + time;
        // Setting the timer costs more than to look again when it rings too early.
        if self.timer.deadline() > end.into() {
            self.timer.as_mut().reset(end.into());
        }
        while self.timer.as_mut().poll(cx).is_ready() {
            if Instant::now() >= end {
                return Poll::Ready(());
            }
            self.timer.as_mut().reset(end.into());
        }
        Poll::Pending
    }
}

impl AsyncRead for Line {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context, buf: &mut ReadBuf) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.stream).poll_read(cx, buf);
        if !self.waits() {
            return read;
        }
        if read.is_pending() {
            // Like this, it looks as if the client had closed the connection.
            return self.poll_too_late(cx).map(Ok);
        }
        if self.waits == Waits::Request && buf.filled().len() > before {
            self.waits = Waits::Head;
            self.since = None;
        }
        read
    }
}

impl Line {
    fn wrote(&mut self, cx: &mut Context, result: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        let was_blocked = std::mem::replace(&mut self.blocked, result.is_pending());
        if result.is_pending() {
            let end = *self.write_since.get_or_insert_with(Instant::now) + HEAD_TIME;
            if self.timer.deadline() > end.into() {
                self.timer.as_mut().reset(end.into());
            }
            while self.timer.as_mut().poll(cx).is_ready() {
                if Instant::now() >= end {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "write timed out")));
                }
                self.timer.as_mut().reset(end.into());
            }
            return Poll::Pending;
        }
        self.write_since = None;
        if was_blocked && self.waits() && self.waits == Waits::Request {
            // There may be no more reads until the timer rings, so this sets it.
            self.since = None;
            let _ = self.poll_too_late(cx);
        }
        result
    }
}

impl AsyncWrite for Line {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context, buf: &[u8]) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.wrote(cx, result)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context, bufs: &[IoSlice]) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.wrote(cx, result)
    }
}

async fn answer(
    request: Request<Incoming>,
    queue: &mpsc::Sender<Received>,
    options: Options,
) -> Result<Response, Infallible> {
    let unpacks = options.gzip && takes_gzip(request.headers());
    Ok(match pass_on(request, queue, options.max_body).await {
        Ok(a) if options.gzip => packed(response(a), unpacks).await,
        Ok(a) => response(a),
        Err((status, why)) => refusal(status, why),
    })
}

/// Lets the program answer, unless it cannot take the request.
async fn pass_on(
    request: Request<Incoming>,
    queue: &mpsc::Sender<Received>,
    max_body: usize,
) -> Result<Answer, (StatusCode, &'static str)> {
    let (head, body) = request.into_parts();
    let known = METHODS.iter().position(|m| *m == head.method.as_str());
    let method = known.ok_or((StatusCode::NOT_IMPLEMENTED, "the method is not known"))?;
    let too_large = (StatusCode::PAYLOAD_TOO_LARGE, "the body is too large");
    // Most clients say how much they will send.
    if body.size_hint().lower() > max_body as u64 {
        return Err(too_large);
    }
    let body = match timeout(BODY_TIME, Limited::new(body, max_body).collect()).await {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(e)) if e.is::<LengthLimitError>() => return Err(too_large),
        Ok(Err(_)) => return Err((StatusCode::BAD_REQUEST, "the body cannot be read")),
        Err(_) => return Err((StatusCode::REQUEST_TIMEOUT, "the body took too long")),
    };
    let body = String::from_utf8(body.into()).map_err(|_| (StatusCode::BAD_REQUEST, NOT_TEXT))?;
    let text = |v: &HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned();
    let (sender, answer) = oneshot::channel();
    let received = Received {
        method,
        path: head.uri.path().into(),
        query: head.uri.query().unwrap_or_default().into(),
        headers: head.headers.iter().map(|(n, v)| (n.as_str().into(), text(v))).collect(),
        body,
        answer: sender,
    };
    let gone = |_| (StatusCode::SERVICE_UNAVAILABLE, "the server is stopping");
    queue.send(received).await.map_err(|_| gone(()))?;
    answer.await.map_err(|_| gone(()))
}

/// Packs an answer with gzip if that is of use.
async fn packed(r: Response, unpacks: bool) -> Response {
    let (mut head, body) = r.into_parts();
    let size = body.size_hint().lower();
    // A part of a text is one of the text as it is.
    let whole = head.status != StatusCode::PARTIAL_CONTENT;
    if size < SMALL_BODY || !whole || head.headers.contains_key(CONTENT_ENCODING) {
        return Response::from_parts(head, body);
    }
    // For caches: other clients get another answer.
    let mut vary = head.headers.get_all(VARY).iter().filter_map(|v| v.to_str().ok());
    let said = |v: &str| {
        v.split(',')
            .any(|v| ["*", "accept-encoding"].contains(&&*v.trim().to_ascii_lowercase()))
    };
    if !vary.any(said) {
        head.headers.append(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if !unpacks {
        return Response::from_parts(head, body);
    }
    let Ok(text) = body.collect().await.map(|b| b.to_bytes());
    let small = if size > LARGE_BODY {
        // It would hold up others for too long here.
        let packed = spawn_blocking(move || gzip(&text)).await;
        packed.expect("nothing in there panics")
    } else {
        gzip(&text)
    };
    head.headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    // Representations with different content codings cannot share a strong ETag (RFC 9110 §8.8.3.2).
    if let Some(etag) = head.headers.get(ETAG).and_then(|v| v.to_str().ok())
        && etag.starts_with('"')
        && let Ok(weak) = HeaderValue::from_str(&format!("W/{etag}"))
    {
        head.headers.insert(ETAG, weak);
    }
    Response::from_parts(head, Full::new(small.into()))
}

fn response(a: Answer) -> Response {
    let mut r = Response::new(Full::new(a.body.into()));
    *r.status_mut() = StatusCode::from_u16(a.status).expect("`wrong_answer` checked it");
    for (name, value) in a.headers {
        // Those that cannot be sent were refused earlier.
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::try_from(value)) {
            r.headers_mut().append(name, value);
        }
    }
    r
}

/// The answer to what never reaches the program, in the form of `http.Error`. `why` has no quotes.
fn refusal(status: StatusCode, why: &str) -> Response {
    let mut r = Response::new(Full::new(format!("{{\"error\":\"{why}\"}}").into()));
    *r.status_mut() = status;
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

/// Says what is wrong with a response that cannot be sent.
pub fn wrong_answer<'a>(status: i128, mut headers: impl Iterator<Item = (&'a str, &'a str)>) -> Option<String> {
    if !(200..=599).contains(&status) {
        return Some(format!(
            "{status} is not the status of a response, which is from 200 to 599"
        ));
    }
    headers.find_map(|(name, value)| wrong_header(name, value, "server", false))
}

/// Says what is wrong with a header that cannot be sent. `who` sends it.
pub fn wrong_header(name: &str, value: &str, who: &str, hide_value: bool) -> Option<String> {
    if HeaderName::try_from(name).is_err() {
        return Some(format!("{name:?} cannot be the name of a header"));
    }
    if HeaderValue::try_from(value).is_err() {
        return Some(if hide_value || crate::http::is_secret_header(name) {
            format!("the header `{name}` cannot hold this value")
        } else {
            format!("the header `{name}` cannot hold {value:?}")
        });
    }
    // These say how the body is sent, which is not up to the program.
    if ["content-length", "transfer-encoding", "connection"].contains(&&*name.to_ascii_lowercase()) {
        return Some(format!("the {who} sets the header `{name}` itself"));
    }
    None
}

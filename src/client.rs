//! The part of the module `http` that sends requests to other servers.
//!
//! It works on a thread of its own, so any number of requests can wait at the same time. Whoever drops a
//! `Pending` gives up on that request, and its connection is closed.

use crate::bell::bell;
use crate::http::decode;
use crate::value::Waiter;
use base64::Engine;
use base64::prelude::BASE64_STANDARD as STANDARD;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{
    CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LOCATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LOCATION,
    PROXY_AUTHORIZATION, USER_AGENT,
};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::connect::proxy::Tunnel;
use hyper_util::client::legacy::connect::{Connected, Connection, HttpConnector};
use hyper_util::client::legacy::{self, Client as Pool};
use hyper_util::client::proxy::matcher::Matcher;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::io::{self, ErrorKind, IoSlice};
use std::mem::take;
use std::pin::Pin;
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::sync::{OnceCell, oneshot};
use tokio::task::AbortHandle;
use tower_service::Service;

/// How large the body of an answer can be. Without a limit, another server could fill the memory.
const MAX_BODY: usize = 100 << 20;
/// Up to this size, the body of a redirect is read, so that its connection can be used again.
const SMALL_BODY: u64 = 64 << 10;
/// How long a connection stays open for the next request to the same server.
const IDLE_TIME: Duration = Duration::from_secs(30);

pub struct Sent {
    pub method: Method,
    pub address: Uri,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub max_redirects: u32,
    pub way: Way,
}

/// How to reach a server, besides its address. Requests with the same one share their connections.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Way {
    /// Certificates to trust besides those of the system, as text.
    pub extra_ca: String,
    /// The addresses of the proxies for `http` and `https`. An empty one means none.
    pub proxies: [String; 2],
    /// Servers to reach without them, separated by commas.
    pub no_proxy: String,
}

pub struct Answered {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// An answer, or why there is none.
type Outcome = Result<Answered, String>;

/// A request that has been sent.
pub struct Pending {
    outcome: oneshot::Receiver<Outcome>,
    work: AbortHandle,
}

impl Pending {
    /// Gives nothing if it still waits. Must not be called again after it gave something.
    pub fn outcome(&mut self) -> Option<Outcome> {
        match self.outcome.try_recv() {
            Ok(o) => Some(o),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => Some(Err("the request was given up".into())),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.work.abort();
    }
}

pub struct Client {
    /// Stops all of it when dropped.
    runtime: Option<Runtime>,
    pools: Arc<Pools>,
    done: mpsc::Sender<Waiter>,
    waiting: mpsc::Receiver<Waiter>,
}

impl Client {
    pub fn start() -> io::Result<Client> {
        // For the thread of the program, before another one rings.
        bell();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("http")
            .enable_all()
            .build()?;
        let (done, waiting) = mpsc::channel();
        let pools = Arc::default();
        Ok(Client {
            runtime: Some(runtime),
            pools,
            done,
            waiting,
        })
    }

    /// Sends a request. When it has an outcome, that task can go on.
    pub fn send(&self, request: Sent, waiter: Option<Waiter>) -> Pending {
        let (sender, outcome) = oneshot::channel();
        let (pools, done) = (Arc::clone(&self.pools), self.done.clone());
        let runtime = self.runtime.as_ref().expect("only `drop` takes it");
        let work = runtime.spawn(async move {
            let _ = sender.send(pools.follow(request).await);
            if let Some(w) = waiter {
                let _ = done.send(w);
            }
            bell().ring();
        });
        Pending {
            outcome,
            work: work.abort_handle(),
        }
    }

    /// Those whose requests have an outcome since the last call.
    pub fn done(&self) -> impl Iterator<Item = Waiter> {
        self.waiting.try_iter()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(r) = self.runtime.take() {
            r.shutdown_background();
        }
    }
}

// ---- connections ----

/// Open connections, which are used again.
#[derive(Default)]
struct Pools {
    plain: Mutex<HashMap<Way, (PlainPool, Arc<Proxies>)>>,
    /// Those with HTTPS. Each is made for the first request that needs it, as reading the certificates takes
    /// a while.
    secure: Mutex<HashMap<Way, Arc<OnceCell<SecurePool>>>>,
}

type PlainPool = Pool<Dial, Full<Bytes>>;
type SecurePool = Pool<HttpsConnector<Dial>, Full<Bytes>>;

fn pool<C>(connector: C) -> Pool<C, Full<Bytes>>
where
    C: legacy::connect::Connect + Clone,
{
    Pool::builder(TokioExecutor::new())
        .pool_timer(TokioTimer::new())
        .pool_idle_timeout(IDLE_TIME)
        .build(connector)
}

/// Reads the certificates in a text.
fn read_ca(text: &str) -> Result<RootCertStore, String> {
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(text.as_bytes()) {
        let c = c.map_err(|_| "`extra_ca` holds a certificate that cannot be read")?;
        roots
            .add(c)
            .map_err(|_| "`extra_ca` holds a certificate that cannot be read")?;
    }
    Ok(roots)
}

pub fn check_ca(text: &str) -> Result<(), String> {
    if !text.is_empty() && read_ca(text)?.is_empty() {
        return Err("`extra_ca` holds no certificate, which starts with `-----BEGIN CERTIFICATE-----`".into());
    }
    Ok(())
}

/// Trusts the certificates that the system does, and these.
fn secure_pool(way: &Way) -> Result<SecurePool, String> {
    let mut roots = read_ca(&way.extra_ca)?;
    // Systems have some that cannot be read, which must not stop the others.
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err("this system has no certificates to check a server with; \
                    install them, often as the package `ca-certificates`"
            .into());
    }
    let config = ClientConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_only()
        .enable_http1()
        .wrap_connector(Dial::new(way)?);
    Ok(pool(connector))
}

impl Pools {
    /// Sends a request and those that the answers redirect it to.
    async fn follow(&self, mut r: Sent) -> Outcome {
        r.headers.entry(USER_AGENT).or_insert(HeaderValue::from_static(concat!(
            "cardinal/",
            env!("CARGO_PKG_VERSION")
        )));
        for n in 0..=r.max_redirects {
            let answer = self.send(&r).await?;
            // Without redirects, their answers are like any other.
            let Some(to) = redirect(&answer).filter(|_| r.max_redirects > 0) else {
                return read(answer).await;
            };
            let to = join(&r.address, &to).map_err(|e| format!("cannot follow a redirect: {e}"))?;
            if n == r.max_redirects {
                break;
            }
            r.redirect(answer.status(), to);
            let body = answer.into_body();
            if body.size_hint().upper().is_some_and(|n| n <= SMALL_BODY) {
                let _ = body.collect().await;
            }
        }
        Err(format!("maximum of {} redirects exceeded", r.max_redirects))
    }

    async fn send(&self, r: &Sent) -> Result<Response<Incoming>, String> {
        let e = match self.send_once(r).await? {
            Ok(answer) => return Ok(answer),
            Err(e) => e,
        };
        // Most likely the server closed a connection that was open from before, just as this one used it.
        // It is safe to ask again if it makes no difference how often the server gets the request.
        if !e.is_connect() && r.method.is_idempotent() && was_closed(&e) {
            return self.send_once(r).await?.map_err(|e| why(&e));
        }
        Err(why(&e))
    }

    async fn send_once(&self, r: &Sent) -> Result<Result<Response<Incoming>, legacy::Error>, String> {
        let mut request = Request::new(Full::new(r.body.clone()));
        *request.method_mut() = r.method.clone();
        *request.uri_mut() = r.address.clone();
        *request.headers_mut() = r.headers.clone();
        if r.address.scheme_str() == Some("http") {
            let known = self.plain.lock().expect("nothing here panics").get(&r.way).cloned();
            let (pool, proxies) = match known {
                Some(known) => known,
                None => {
                    let dial = Dial::new(&r.way)?;
                    let proxies = Arc::clone(&dial.proxies);
                    let mut all = self.plain.lock().expect("nothing here panics");
                    all.entry(r.way.clone()).or_insert((pool(dial), proxies)).clone()
                }
            };
            if let Some(login) = proxies.find(&r.address).and_then(|p| p.login.clone()) {
                request.headers_mut().insert(PROXY_AUTHORIZATION, login);
            }
            return Ok(pool.request(request).await);
        }
        let cell = {
            let mut all = self.secure.lock().expect("nothing here panics");
            Arc::clone(all.entry(r.way.clone()).or_default())
        };
        let load = async || {
            let way = r.way.clone();
            let made = tokio::task::spawn_blocking(move || secure_pool(&way)).await;
            made.unwrap_or_else(|e| Err(e.to_string()))
        };
        let pool = cell.get_or_try_init(load).await;
        Ok(pool.map_err(|e| format!("cannot connect: {e}"))?.request(request).await)
    }
}

// ---- proxies ----

#[derive(Clone)]
struct Proxy {
    address: Uri,
    /// The value of `Proxy-Authorization`.
    login: Option<HeaderValue>,
}

/// Reads the address of a proxy, where there is one. What is wrong with it is said without the password.
fn read_proxy(text: &str) -> Result<Option<Proxy>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let (scheme, rest) = text.split_once("://").unwrap_or(("http", text));
    if !scheme.eq_ignore_ascii_case("http") {
        return Err("the address must start with `http://`, as other proxies cannot be used".into());
    }
    let (login, host) = match rest.rsplit_once('@') {
        Some((login, host)) => (Some(login), host),
        None => (None, rest),
    };
    let address = address(&format!("http://{host}"))?;
    if address.path_and_query().is_some_and(|p| p.as_str() != "/") {
        return Err("the address must end after the port".into());
    }
    let login = login.map(|login| {
        let (name, password) = login.split_once(':').unwrap_or((login, ""));
        let login = format!("{}:{}", decode(name), decode(password));
        let value = format!("Basic {}", STANDARD.encode(login));
        let mut value = HeaderValue::try_from(value).expect("it only has letters and digits");
        value.set_sensitive(true);
        value
    });
    Ok(Some(Proxy { address, login }))
}

pub fn check_proxy(text: &str) -> Result<(), String> {
    read_proxy(text).map(|_| ())
}

struct Proxies {
    http: Option<Proxy>,
    https: Option<Proxy>,
    /// Finds a proxy for all servers but those to reach without one. Which proxy that is does not matter.
    others: Option<Matcher>,
}

impl Proxies {
    fn new(way: &Way) -> Result<Proxies, String> {
        let [http, https] = &way.proxies;
        let not_for = &way.no_proxy;
        let all = not_for.split(',').any(|s| s.trim() == "*");
        Ok(Proxies {
            http: read_proxy(http)?.filter(|_| !all),
            https: read_proxy(https)?.filter(|_| !all),
            others: (!not_for.is_empty()).then(|| Matcher::builder().all("http://proxy").no(not_for.as_str()).build()),
        })
    }

    fn find(&self, to: &Uri) -> Option<&Proxy> {
        let proxy = if to.scheme_str() == Some("http") {
            &self.http
        } else {
            &self.https
        };
        let proxy = proxy.as_ref()?;
        let direct = self.others.as_ref().is_some_and(|m| m.intercept(to).is_none());
        (!direct).then_some(proxy)
    }
}

/// Opens connections to servers, also through a proxy.
#[derive(Clone)]
struct Dial {
    tcp: HttpConnector,
    proxies: Arc<Proxies>,
}

impl Dial {
    fn new(way: &Way) -> Result<Dial, String> {
        let mut tcp = HttpConnector::new();
        tcp.set_nodelay(true);
        tcp.enforce_http(false);
        let proxies = Arc::new(Proxies::new(way)?);
        Ok(Dial { tcp, proxies })
    }
}

/// Why there is no connection through a proxy.
#[derive(Debug)]
struct ProxyFailed(String);

impl Display for ProxyFailed {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for ProxyFailed {}

impl Service<Uri> for Dial {
    type Response = Line;
    type Error = Box<dyn Error + Send + Sync>;
    type Future = Pin<Box<dyn Future<Output = Result<Line, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context) -> Poll<Result<(), Self::Error>> {
        self.tcp.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, to: Uri) -> Self::Future {
        let mut tcp = self.tcp.clone();
        let Some(Proxy { address, login }) = self.proxies.find(&to).cloned() else {
            let connecting = tcp.call(to);
            return Box::pin(async {
                let (stream, asks_proxy) = (connecting.await?, false);
                Ok(Line { stream, asks_proxy })
            });
        };
        // Only a request with HTTPS needs a connection that the proxy does not look into.
        let asks_proxy = to.scheme_str() == Some("http");
        Box::pin(async move {
            let cannot = |e: &(dyn Error + 'static)| format!("cannot connect to the proxy: {}", reason(e));
            let stream = if asks_proxy {
                tcp.call(address).await.map_err(|e| cannot(&e))
            } else {
                let mut tunnel = Tunnel::new(address, tcp);
                if let Some(login) = login {
                    tunnel = tunnel.with_auth(login);
                }
                tunnel.call(to).await.map_err(|e| match e.to_string() {
                    s if s.ends_with("authorization required") => "the proxy asks for another name or password".into(),
                    _ if e.source().is_some() => cannot(&e),
                    _ => "the proxy does not connect to the server".into(),
                })
            };
            let stream = stream.map_err(ProxyFailed)?;
            Ok(Line { stream, asks_proxy })
        })
    }
}

/// A connection.
struct Line {
    stream: TokioIo<TcpStream>,
    /// Whether the requests are for a proxy, which gets the whole address.
    asks_proxy: bool,
}

impl Connection for Line {
    fn connected(&self) -> Connected {
        self.stream.connected().proxy(self.asks_proxy)
    }
}

impl Read for Line {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context, buf: ReadBufCursor) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl Write for Line {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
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
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }
}

// ---- answers ----

async fn read(answer: Response<Incoming>) -> Outcome {
    let (head, body) = answer.into_parts();
    let body = Limited::new(body, MAX_BODY).collect().await.map_err(|e| {
        if e.is::<LengthLimitError>() {
            format!("the answer is larger than {} MB", MAX_BODY >> 20)
        } else {
            "the connection was lost in the middle of the answer".into()
        }
    })?;
    let body = String::from_utf8(body.to_bytes().into()).map_err(|_| "the answer is not UTF-8 text")?;
    let text = |v: &HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned();
    Ok(Answered {
        status: head.status.as_u16(),
        headers: head.headers.iter().map(|(n, v)| (n.as_str().into(), text(v))).collect(),
        body,
    })
}

// ---- redirects ----

/// Where an answer sends the client.
fn redirect(answer: &Response<Incoming>) -> Option<String> {
    let to = matches!(answer.status().as_u16(), 301 | 302 | 303 | 307 | 308);
    let to = to.then(|| answer.headers().get(LOCATION)).flatten()?;
    Some(String::from_utf8_lossy(to.as_bytes()).into_owned())
}

/// Scheme, host and port.
fn server(address: &Uri) -> (&str, String, u16) {
    let scheme = address.scheme_str().unwrap_or_default();
    let default = if scheme == "https" { 443 } else { 80 };
    let host = address.host().unwrap_or_default().to_ascii_lowercase();
    (scheme, host, address.port_u16().unwrap_or(default))
}

/// Whether what is meant for the first may go to the second.
fn same_server(a: &Uri, b: &Uri) -> bool {
    let (a, b) = (server(a), server(b));
    // The same server, but with a connection that nobody else can read.
    let now_secure = (a.0, a.2, b.0, b.2) == ("http", 80, "https", 443) && a.1 == b.1;
    a == b || now_secure
}

/// Whether a server that a header is not meant for can have it. Any other may hold what lets the program
/// in, such as `Authorization`, `Cookie` or `X-Api-Key`.
pub fn is_harmless(header: &HeaderName) -> bool {
    let name = header.as_str();
    name == "user-agent" || name.starts_with("accept") || name.starts_with("content-")
}

impl Sent {
    /// Makes it the request that follows an answer with that status, as browsers do.
    fn redirect(&mut self, status: StatusCode, to: Uri) {
        let becomes_get = match status.as_u16() {
            301 | 302 => self.method == Method::POST,
            303 => self.method != Method::HEAD,
            _ => false,
        };
        if becomes_get {
            self.method = Method::GET;
            self.body = Bytes::new();
            for name in [CONTENT_TYPE, CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LOCATION] {
                self.headers.remove(name);
            }
        }
        if !same_server(&self.address, &to) {
            let headers = take(&mut self.headers);
            let mut name = None;
            for (next, value) in headers {
                // Only the first one with a name has it.
                name = next.or(name);
                if let Some(name) = name.as_ref().filter(|n| is_harmless(n)) {
                    self.headers.append(name.clone(), value);
                }
            }
        }
        self.address = to;
    }
}

// ---- addresses ----

pub fn check_base(base: &str) -> Result<(), String> {
    if base.is_empty() {
        return Ok(());
    }
    address(base).map_err(|why| format!("`base_url`: {why}"))?;
    if base.contains(['?', '#']) {
        return Err("`base_url`: a path is added to it, so it cannot hold a `?` or `#`".into());
    }
    Ok(())
}

/// The address for a request of a client, and whether its server is the one that the client is for.
pub fn full_address(base: &str, text: &str) -> Result<(Uri, bool), String> {
    if base.is_empty() {
        return Ok((address(text)?, true));
    }
    if text.starts_with('/') {
        return Ok((address(&format!("{}{text}", base.trim().trim_end_matches('/')))?, true));
    }
    let to = address(text).map_err(|why| why.replace("start with", "start with `/`,"))?;
    let own = same_server(&address(base)?, &to);
    Ok((to, own))
}

/// Reads an address. What cannot stand in one, such as a space, is written as `%20` or the like.
pub fn address(text: &str) -> Result<Uri, String> {
    let text = text.trim();
    let scheme = text.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    let Some(scheme) = scheme.filter(|s| s == "http" || s == "https") else {
        return Err("the address must start with `http://` or `https://`".into());
    };
    let rest = &text[scheme.len() + 3..];
    let rest = rest.split('#').next().unwrap_or_default();
    let (host, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    if host.contains('@') {
        return Err("a name and a password cannot stand in the address, send the header `Authorization`".into());
    }
    let slash = if path.starts_with('/') { "" } else { "/" };
    let found = format!("{scheme}://{host}{slash}{}", encode(path)).parse::<Uri>();
    match found {
        Ok(uri) if uri.host().is_some_and(|h| !h.is_empty()) && (!host.contains(':') || valid_port(&uri, host)) => {
            Ok(uri)
        }
        _ => Err("the address has no valid host".into()),
    }
}

/// Whether what follows the host is a port, or the host is an IPv6 address without one.
fn valid_port(address: &Uri, host: &str) -> bool {
    host.ends_with(']') || address.port_u16().is_some()
}

fn encode(path: &str) -> Cow<'_, str> {
    let fits = |b: u8| b.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&b);
    if path.bytes().all(fits) {
        return path.into();
    }
    let mut out = String::with_capacity(path.len() + 16);
    for b in path.bytes() {
        match fits(b) {
            true => out.push(b as char),
            false => out += &format!("%{b:02X}"),
        }
    }
    out.into()
}

/// The address that a redirect from `base` means, which can leave out the first parts.
fn join(base: &Uri, to: &str) -> Result<Uri, String> {
    let to = to.trim().split('#').next().unwrap_or_default();
    let scheme = base.scheme_str().unwrap_or_default();
    // Such as `https:` or `mailto:`. A `:` after a `/` or `?` is a part of the path.
    let first = to.split(['/', '?']).next().unwrap_or_default();
    if first.contains(':') {
        return address(to);
    }
    if to.starts_with("//") {
        return address(&format!("{scheme}:{to}"));
    }
    let host = base.authority().map_or("", |a| a.as_str());
    let path = if to.is_empty() {
        base.path_and_query().map_or("/", |p| p.as_str()).to_string()
    } else if to.starts_with('?') {
        format!("{}{to}", base.path())
    } else {
        let (path, query) = to.split_at(to.find('?').unwrap_or(to.len()));
        let folder = base.path().rsplit_once('/').map_or("", |(folder, _)| folder);
        let path = match path.starts_with('/') {
            true => path.to_string(),
            false => format!("{folder}/{path}"),
        };
        format!("{}{query}", without_dots(&path))
    };
    address(&format!("{scheme}://{host}{path}"))
}

/// Works out the parts `.` and `..` of a path that starts with a `/`.
fn without_dots(path: &str) -> String {
    let mut out = Vec::new();
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    for (i, part) in parts.iter().enumerate() {
        match *part {
            "." | ".." => {
                if *part == ".." {
                    out.pop();
                }
                // They mean a folder.
                if i + 1 == parts.len() {
                    out.push("");
                }
            }
            p => out.push(p),
        }
    }
    format!("/{}", out.join("/"))
}

// ---- errors ----

/// An error and those that caused it.
fn causes<'e>(e: &'e (dyn Error + 'static)) -> impl Iterator<Item = &'e (dyn Error + 'static)> {
    std::iter::successors(Some(e), |&e| {
        // The `source` of this one leaves out the error it holds.
        let held = e.downcast_ref::<io::Error>().and_then(io::Error::get_ref);
        held.map(|e| e as &(dyn Error + 'static)).or_else(|| e.source())
    })
}

/// Whether the server closed the connection before it answered.
fn was_closed(e: &legacy::Error) -> bool {
    causes(e).any(|e| {
        let closed = e
            .downcast_ref::<hyper::Error>()
            .is_some_and(|e| e.is_incomplete_message());
        let kind = e.downcast_ref::<io::Error>().map(io::Error::kind);
        closed || matches!(kind, Some(ErrorKind::ConnectionReset | ErrorKind::BrokenPipe))
    })
}

/// The first cause of an error, in a few words.
fn reason(e: &(dyn Error + 'static)) -> String {
    if causes(e).any(|e| e.to_string().starts_with("dns error")) {
        return "the host was not found".into();
    }
    let last = causes(e).last().map(ToString::to_string).unwrap_or_default();
    // Such as `Connection refused (os error 111)`.
    let mut letters = last.split(" (os error").next().unwrap_or_default().chars();
    let first = letters.next().map(|c| c.to_ascii_lowercase());
    first.into_iter().chain(letters).collect()
}

fn why(e: &legacy::Error) -> String {
    if let Some(e) = causes(e).find_map(|e| e.downcast_ref::<ProxyFailed>()) {
        return e.to_string();
    }
    if e.is_connect() {
        return format!("cannot connect: {}", reason(e));
    }
    if was_closed(e) {
        return "the server closed the connection without an answer".into();
    }
    format!("the server did not answer with valid HTTP: {}", reason(e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::{ACCEPT, AUTHORIZATION};

    #[test]
    fn addresses() {
        let read = |s| address(s).map(|a| a.to_string());
        let ok = |s, want: &str| assert_eq!(read(s), Ok(want.to_string()), "{s}");
        ok("https://a.b", "https://a.b/");
        ok("HTTP://a.b:81?x=1#y", "http://a.b:81/?x=1");
        ok("http://a/New York/é?q=\"%20", "http://a/New%20York/%C3%A9?q=%22%20");
        ok("http://[::1]:80/", "http://[::1]:80/");
        ok("http://[::1]", "http://[::1]/");
        for s in [
            "",
            "a.b",
            "/x",
            "ftp://a",
            "é://a",
            "http://",
            "http://:80",
            "http:///x",
            "http://a b/",
        ] {
            assert!(read(s).is_err(), "{s}");
        }
        for s in ["http://a:b@c/", "http://a:x/", "http://a:99999/", "http://a\nb/"] {
            assert!(read(s).is_err(), "{s}");
        }
    }

    #[test]
    fn addresses_of_a_client() {
        let read = |base, s| full_address(base, s).map(|(a, own)| (a.to_string(), own));
        let ok = |base, s, want: &str, own| assert_eq!(read(base, s), Ok((want.to_string(), own)), "{base} {s}");
        ok("", "http://a/b", "http://a/b", true);
        ok("https://a/v1/", "/b?c", "https://a/v1/b?c", true);
        ok("https://a/v1", "//b/c", "https://a/v1//b/c", true);
        ok("https://a/v1", "https://a/b", "https://a/b", true);
        ok("https://a/v1", "http://a/b", "http://a/b", false);
        ok("https://a/v1", "https://b/b", "https://b/b", false);
        assert!(read("", "/b").is_err() && read("https://a", "b").is_err());
        assert!(check_base("a").is_err() && check_base("http://a?b").is_err() && check_base("http://a/").is_ok());
    }

    #[test]
    fn proxies() {
        let read = |s| read_proxy(s).map(|p| p.map(|p| (p.address.to_string(), p.login)));
        assert!(matches!(read(" "), Ok(None)));
        assert_eq!(read("a.b:3128"), read("HTTP://a.b:3128"));
        assert_eq!(read("HTTP://a.b:3128"), Ok(Some(("http://a.b:3128/".into(), None))));
        let login = Some(HeaderValue::from_static("Basic YTpiOkBj"));
        assert_eq!(read("http://a:b:%40c@d/"), Ok(Some(("http://d/".into(), login))));
        for s in [
            "https://a",
            "socks5://me:secret@a",
            "http://me:secret@",
            "http://me:secret@a/b",
            "http://a:secret",
        ] {
            assert!(read(s).is_err_and(|e| !e.contains("secret")), "{s}");
        }
    }

    #[test]
    fn servers_without_a_proxy() {
        let direct = |not_for: &str, to| {
            let proxies = ["a", "b:1"].map(String::from);
            let way = Way {
                extra_ca: String::new(),
                proxies,
                no_proxy: not_for.into(),
            };
            let to = address(to).unwrap();
            let found = Proxies::new(&way).unwrap().find(&to).map(|p| p.address.to_string());
            let own = if to.scheme_str() == Some("http") {
                "http://a/"
            } else {
                "http://b:1/"
            };
            assert!(found.as_deref().is_none_or(|p| p == own));
            found.is_none()
        };
        for to in ["http://c.d", "https://x.C.d:5", "http://10.1.2.3", "https://[::1]:80"] {
            assert!(!direct("", to) && !direct("d.e, xc.d,11.0.0.0/8", to), "{to}");
            assert!(direct("c.d,10.0.0.0/8, ::1", to) && direct("a,*", to), "{to}");
        }
    }

    #[test]
    fn redirects() {
        let base = address("https://a.b:1/x/y?z=1").unwrap();
        let ok = |to, want: &str| assert_eq!(join(&base, to).unwrap().to_string(), want, "{to}");
        ok("http://c/d", "http://c/d");
        ok("//c/d", "https://c/d");
        ok("/d?e=/../f", "https://a.b:1/d?e=/../f");
        ok("d", "https://a.b:1/x/d");
        ok("../../d/./e/..", "https://a.b:1/d/");
        ok("?q", "https://a.b:1/x/y?q");
        ok("", "https://a.b:1/x/y?z=1");
        ok("./d:e", "https://a.b:1/x/d:e");
        assert!(join(&base, "mailto:a@b").is_err());
    }

    #[test]
    fn what_another_server_gets() {
        let start = |from| {
            let secret = HeaderValue::from_static("x");
            Sent {
                method: Method::POST,
                address: address(from).unwrap(),
                headers: [AUTHORIZATION, CONTENT_TYPE, ACCEPT, ACCEPT].into_iter().fold(
                    HeaderMap::new(),
                    |mut all, name| {
                        all.append(name, secret.clone());
                        all
                    },
                ),
                body: "x".into(),
                max_redirects: 10,
                way: Way::default(),
            }
        };
        let keeps = |from, to| {
            let mut r = start(from);
            r.redirect(StatusCode::TEMPORARY_REDIRECT, address(to).unwrap());
            assert!(r.method == Method::POST && r.body == "x" && r.headers.contains_key(CONTENT_TYPE));
            assert_eq!(r.headers.get_all(ACCEPT).iter().count(), 2);
            r.headers.contains_key(AUTHORIZATION)
        };
        assert!(keeps("http://a/", "http://A:80/x"));
        assert!(keeps("http://a/", "https://a/"));
        assert!(!keeps("https://a/", "http://a/"));
        assert!(!keeps("http://a/", "http://a:81/"));
        assert!(!keeps("http://a/", "http://b.a/"));

        let mut r = start("http://a/");
        r.redirect(StatusCode::FOUND, address("http://a/b").unwrap());
        assert!(r.method == Method::GET && r.body.is_empty() && !r.headers.contains_key(CONTENT_TYPE));

        // Unlike a `POST`, a `QUERY` stays one.
        let mut r = start("http://a/");
        r.method = Method::QUERY;
        for status in [301, 302, 307, 308] {
            r.redirect(StatusCode::from_u16(status).unwrap(), address("http://a/b").unwrap());
            assert!(r.method == Method::QUERY && r.body == "x" && r.headers.contains_key(CONTENT_TYPE));
        }
        r.redirect(StatusCode::SEE_OTHER, address("http://a/b").unwrap());
        assert!(r.method == Method::GET && r.body.is_empty());
    }
}

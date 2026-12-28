//! The part of the module `http` that sends requests to other servers.
//!
//! It works on a thread of its own, so any number of requests can wait at the same time. Whoever drops a
//! `Pending` gives up on that request, and its connection is closed.

use crate::bell::bell;
use crate::cache::{Asked, Cache};
use crate::cookies::{Cookie, Jar};
use crate::http::decode;
use crate::packed::{Broken, KNOWN, Unpacker};
use crate::value::Waiter;
use base64::Engine;
use base64::prelude::BASE64_STANDARD as STANDARD;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{
    ACCEPT_ENCODING, CONNECTION, CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LENGTH, CONTENT_LOCATION, CONTENT_TYPE,
    HeaderMap, HeaderName, HeaderValue, LOCATION, PROXY_AUTHORIZATION, RANGE, USER_AGENT,
};
use hyper::http::Extensions;
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::connect::proxy::Tunnel;
use hyper_util::client::legacy::connect::{
    CaptureConnection, Connected, Connection, HttpConnector, capture_connection,
};
use hyper_util::client::legacy::{self, Client as Pool};
use hyper_util::client::proxy::matcher::Matcher;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::client::Resumption;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::future::poll_fn;
use std::io::{self, ErrorKind, IoSlice};
use std::mem::take;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, mpsc};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant, SystemTime};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::task_local;
use tower_service::Service;

/// How large the body of an answer can be. Without a limit, another server could fill the memory.
const MAX_BODY: usize = 100 << 20;
/// Up to this size, the body of a redirect is read, so that its connection can be used again.
const SMALL_BODY: u64 = 64 << 10;

pub struct Sent {
    pub method: Method,
    pub address: Uri,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub max_redirects: u32,
    pub way: Way,
}

/// What a program sees of a request that it has sent. After a redirect, this is the one that followed it.
#[derive(Clone)]
pub struct Last {
    pub method: Method,
    pub address: Uri,
    /// Those of the request and of the client, but not what is added here, such as cookies.
    pub headers: HeaderMap,
    /// Whether it still has the body that the program gave it.
    pub has_body: bool,
}

/// How to reach a server, besides its address.
#[derive(Default)]
pub struct Way {
    /// Certificates to trust besides those of the system, as text.
    pub extra_ca: String,
    /// The addresses of the proxies for `http` and `https`. An empty one means none.
    pub proxies: [String; 2],
    /// Servers to reach without them, separated by commas.
    pub no_proxy: String,
}

#[derive(Clone)]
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
    last: Arc<Mutex<Last>>,
    work: AbortHandle,
}

impl Pending {
    /// The request that was sent last, also if there is no outcome yet.
    pub fn last(&self) -> Last {
        self.last.lock().expect(NO_PANIC).clone()
    }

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

/// Sends the requests of a program.
pub struct Client {
    /// Stops all of it when dropped.
    runtime: Option<Runtime>,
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
        Ok(Client {
            runtime: Some(runtime),
            done,
            waiting,
        })
    }

    /// Sends a request. When it has an outcome, that task can go on.
    pub fn send(&self, session: &Session, request: Sent, waiter: Option<Waiter>) -> Pending {
        let (sender, outcome) = oneshot::channel();
        let (pools, done) = (Arc::clone(&session.pools.borrow()), self.done.clone());
        let runtime = self.runtime.as_ref().expect("only `drop` takes it");
        // Done here, so that requests get their places in the order in which the program sends them.
        let requests = pools.lasting.requests.as_ref();
        let place = requests.map(|l| l.take(&server_name(&request.address)));
        let last = Arc::new(Mutex::new(request.last()));
        let seen = Arc::clone(&last);
        let work = runtime.spawn(async move {
            let _ = sender.send(pools.follow(request, place, &seen).await);
            if let Some(w) = waiter {
                let _ = done.send(w);
            }
            bell().ring();
        });
        Pending {
            outcome,
            last,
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

// ---- sessions ----

/// What a session is made with.
pub struct Options {
    /// How many connections it can have to one server.
    pub max_connections: Option<u32>,
    /// How long a connection stays open for the next request to the same server.
    pub keep_alive: Duration,
    pub cookies: bool,
    /// How many bytes of answers it keeps.
    pub cache: usize,
}

/// What requests have in common: an `http.Session`, or what a client without one has for itself. Once it is
/// dropped, its connections close.
pub struct Session {
    pools: RefCell<Arc<Pools>>,
}

impl Session {
    pub fn new(o: Options) -> Session {
        let lasting = Lasting {
            keep_alive: o.keep_alive,
            max_connections: o.max_connections,
            requests: o.max_connections.map(Places::new),
            open: Mutex::default(),
            cookies: o.cookies.then(Mutex::default),
            cache: (o.cache > 0).then(|| Mutex::new(Cache::new(o.cache))),
        };
        Session {
            pools: RefCell::new(Arc::new(Pools::new(lasting.into()))),
        }
    }

    /// Closes the connections that no request uses, and the others once their requests are over. Only requests
    /// from before can still use one of them, as later ones get pools of their own.
    pub fn close_connections(&self) {
        let new = Pools::new(Arc::clone(&self.pools.borrow().lasting));
        let old = self.pools.replace(Arc::new(new));
        old.close.send_replace(true);
    }

    pub fn cookies(&self) -> Vec<Cookie> {
        let pools = self.pools.borrow();
        let all = pools.lasting.cookies.as_ref();
        all.map_or(vec![], |c| c.lock().expect(NO_PANIC).all(SystemTime::now()).to_vec())
    }

    pub fn clear_cookies(&self) {
        if let Some(c) = &self.pools.borrow().lasting.cookies {
            c.lock().expect(NO_PANIC).clear();
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.write_str("Session")
    }
}

/// Why a lock cannot be broken.
const NO_PANIC: &str = "nothing here panics";

// ---- connections ----

/// What limits how much there can be at the same time for each server.
struct Places {
    max: u32,
    of: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl Places {
    fn new(max: u32) -> Arc<Places> {
        Arc::new(Places {
            max,
            of: Mutex::default(),
        })
    }

    /// Gives a place for that server once there is one. The call itself already joins the queue, and dropping
    /// what it gives leaves it.
    fn take(&self, server: &str) -> impl Future<Output = OwnedSemaphorePermit> + use<> {
        let places = {
            let mut of = self.of.lock().expect(NO_PANIC);
            if !of.contains_key(server) {
                // Whoever has a place or waits for one has a copy of the `Arc`.
                of.retain(|_, places| Arc::strong_count(places) > 1);
                of.insert(server.into(), Arc::new(Semaphore::new(self.max as usize)));
            }
            Arc::clone(&of[server])
        };
        let mut waiting = Box::pin(places.acquire_owned());
        let first = waiting.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        async move {
            let place = match first {
                Poll::Ready(p) => p,
                Poll::Pending => waiting.await,
            };
            place.expect("nothing closes it")
        }
    }
}

/// The requests of a session share their connections if all of this is the same.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    extra_ca: String,
    proxy: Option<Proxy>,
}

/// Open connections, which are used again.
struct Set {
    dial: Dial,
    plain: Pool<Dial, Full<Bytes>>,
    /// Those with HTTPS.
    secure: OnceLock<Pool<HttpsConnector<Dial>, Full<Bytes>>>,
    trusted: Trusted,
}

/// What a client trusts, once a request has needed it, as reading the certificates takes a while.
type Trusted = Arc<OnceCell<ClientConfig>>;

struct Pools {
    sets: Mutex<Sets>,
    /// Whether their connections should close.
    close: watch::Sender<bool>,
    lasting: Arc<Lasting>,
}

/// What stays when the program closes its connections.
struct Lasting {
    keep_alive: Duration,
    max_connections: Option<u32>,
    /// With a limit, the requests under way.
    requests: Option<Arc<Places>>,
    /// With a limit, the open connections.
    open: Mutex<HashMap<Key, Arc<Places>>>,
    cookies: Option<Mutex<Jar>>,
    cache: Option<Mutex<Cache>>,
}

#[derive(Default)]
struct Sets {
    /// With the time when each was used last.
    all: HashMap<Key, (Arc<Set>, Instant)>,
    cleared: Option<Instant>,
}

impl Sets {
    /// Drops those whose connections have all been closed by now. A program can make new clients all the time.
    fn clear(&mut self, now: Instant, keep_alive: Duration) {
        if self.cleared.is_some_and(|t| now < t + Duration::from_secs(1)) {
            return;
        }
        self.cleared = Some(now);
        self.all
            .retain(|_, (set, used)| Arc::strong_count(set) > 1 || now < *used + keep_alive);
    }
}

fn pool<C>(connector: C, keep_alive: Duration) -> Pool<C, Full<Bytes>>
where
    C: legacy::connect::Connect + Clone,
{
    Pool::builder(TokioExecutor::new())
        .pool_timer(TokioTimer::new())
        .pool_idle_timeout(keep_alive)
        .pool_max_idle_per_host(if keep_alive.is_zero() { 0 } else { usize::MAX })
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
fn trust(extra_ca: &str) -> Result<ClientConfig, String> {
    let mut roots = read_ca(extra_ca)?;
    // Systems have some that cannot be read, which must not stop the others.
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err("this system has no certificates to check a server with; \
                    install them, often as the package `ca-certificates`"
            .into());
    }
    Ok(
        ClientConfig::builder_with_provider(aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

impl Set {
    async fn secure(
        &self,
        key: &Key,
        keep_alive: Duration,
    ) -> Result<&Pool<HttpsConnector<Dial>, Full<Bytes>>, String> {
        let load = async || {
            let extra_ca = key.extra_ca.clone();
            let read = tokio::task::spawn_blocking(move || trust(&extra_ca)).await;
            read.unwrap_or_else(|e| Err(e.to_string()))
        };
        let trusted = self.trusted.get_or_try_init(load).await;
        let trusted = trusted.map_err(|e| format!("cannot connect: {e}"))?;
        Ok(self.secure.get_or_init(|| {
            let mut config = trusted.clone();
            // Copies would share what they know of earlier connections.
            config.resumption = Resumption::default();
            pool(
                HttpsConnectorBuilder::new()
                    .with_tls_config(config)
                    .https_only()
                    .enable_http1()
                    .wrap_connector(self.dial.clone()),
                keep_alive,
            )
        }))
    }
}

/// What to trust with these certificates besides those of the system. All sessions share it.
fn trusted(extra_ca: &str) -> Trusted {
    static ALL: LazyLock<Mutex<HashMap<String, Trusted>>> = LazyLock::new(Mutex::default);
    let mut all = ALL.lock().expect(NO_PANIC);
    if !all.contains_key(extra_ca) {
        all.retain(|extra_ca, t| extra_ca.is_empty() || Arc::strong_count(t) > 1);
    }
    Arc::clone(all.entry(extra_ca.into()).or_default())
}

impl Lasting {
    fn open(&self, key: &Key) -> Option<Arc<Places>> {
        let max = self.max_connections?;
        let mut open = self.open.lock().expect(NO_PANIC);
        if !open.contains_key(key) {
            // Each `Dial` has a copy of the `Arc`, and so does each connection, which can last longer.
            open.retain(|_, places| Arc::strong_count(places) > 1);
            open.insert(key.clone(), Places::new(max));
        }
        Some(Arc::clone(&open[key]))
    }

    /// The headers to send a request with, which has the cookies for its server, and what the cache knows.
    fn ask(&self, r: &Sent) -> (HeaderMap, Option<Asked>) {
        let mut headers = r.headers.clone();
        if let Some(c) = &self.cookies {
            let c = c.lock().expect(NO_PANIC);
            c.add(&r.address, &mut headers, SystemTime::now());
        }
        let cache = self.cache.as_ref().map(|c| c.lock().expect(NO_PANIC));
        let asked = cache.and_then(|mut c| c.ask(&r.method, &r.address, &headers, !r.body.is_empty()));
        (headers, asked)
    }

    /// Takes the cookies of an answer, and notes what it may have changed.
    fn learn(&self, r: &Sent, answer: &Response<Incoming>) {
        if let Some(c) = &self.cookies {
            let mut c = c.lock().expect(NO_PANIC);
            c.take(&r.address, answer.headers(), SystemTime::now());
        }
        let reads = r.method.is_safe() || r.method == Method::QUERY;
        let failed = answer.status().is_client_error() || answer.status().is_server_error();
        if let Some(c) = self.cache.as_ref().filter(|_| !reads && !failed) {
            c.lock().expect(NO_PANIC).forget(&r.address);
        }
    }
}

impl Pools {
    fn new(lasting: Arc<Lasting>) -> Pools {
        Pools {
            sets: Mutex::default(),
            close: watch::Sender::new(false),
            lasting,
        }
    }

    fn set(&self, key: &Key) -> Arc<Set> {
        let now = Instant::now();
        let mut sets = self.sets.lock().expect(NO_PANIC);
        if let Some((set, used)) = sets.all.get_mut(key) {
            *used = now;
            return Arc::clone(set);
        }
        sets.clear(now, self.lasting.keep_alive);
        let dial = Dial::new(key, self.lasting.open(key), self.close.subscribe());
        let set = Arc::new(Set {
            plain: pool(dial.clone(), self.lasting.keep_alive),
            dial,
            secure: OnceLock::new(),
            trusted: trusted(&key.extra_ca),
        });
        sets.all.insert(key.clone(), (Arc::clone(&set), now));
        set
    }

    /// Sends a request and those that the answers redirect it to. With a limit, it comes with a place in the
    /// queue for the first server. After each redirect, `last` is the request that follows it.
    async fn follow(
        &self,
        mut r: Sent,
        mut queued: Option<impl Future<Output = OwnedSemaphorePermit>>,
        last: &Mutex<Last>,
    ) -> Outcome {
        let mut added = Vec::new();
        // A part of a packed answer could not be unpacked.
        if !r.headers.contains_key(RANGE) {
            added.push((ACCEPT_ENCODING, KNOWN));
        }
        let proxies = Proxies::new(&r.way)?;
        added.push((USER_AGENT, concat!("cardinal/", env!("CARGO_PKG_VERSION"))));
        added.retain(|(name, _)| !r.headers.contains_key(name));
        for (name, value) in &added {
            r.headers.insert(name, HeaderValue::from_static(value));
        }
        let lasting = &*self.lasting;
        let mut place = None;
        for n in 0..=r.max_redirects {
            let (mut headers, asked) = loop {
                // Asked again after a wait, as the requests before this one may have brought a cookie or the
                // same answer.
                let (headers, asked) = lasting.ask(&r);
                if let Some(answer) = asked.as_ref().and_then(|a| a.answer(SystemTime::now())) {
                    return Ok(answer);
                }
                match &lasting.requests {
                    Some(limit) if place.is_none() => {
                        place = Some(match queued.take() {
                            Some(place) => place.await,
                            None => limit.take(&server_name(&r.address)).await,
                        });
                    }
                    _ => break (headers, asked),
                }
            };
            if let Some(a) = &asked {
                a.add_conditions(&mut headers);
            }
            let sent = SystemTime::now();
            let answer = self.send(&r, &headers, &proxies).await?;
            lasting.learn(&r, &answer);
            // Without redirects, their answers are like any other.
            let Some(to) = redirect(&answer).filter(|_| r.max_redirects > 0) else {
                let answer = read(answer).await?;
                return Ok(match (&lasting.cache, asked) {
                    (Some(c), Some(asked)) => {
                        let mut c = c.lock().expect(NO_PANIC);
                        c.keep(asked, answer, sent, SystemTime::now())
                    }
                    _ => answer,
                });
            };
            if let (Some(c), Some(asked)) = (&lasting.cache, asked) {
                c.lock().expect(NO_PANIC).discard(asked);
            }
            let to = join(&r.address, &to).map_err(|e| format!("cannot follow a redirect: {e}"))?;
            if n == r.max_redirects {
                break;
            }
            let stays = server(&r.address) == server(&to);
            r.redirect(answer.status(), to);
            let mut next = r.last();
            for (name, _) in &added {
                next.headers.remove(name);
            }
            *last.lock().expect(NO_PANIC) = next;
            // The head holds the connection, so it has to last as long as the body.
            let (_head, body) = answer.into_parts();
            if body.size_hint().upper().is_some_and(|n| n <= SMALL_BODY) {
                let _ = body.collect().await;
            }
            if !stays {
                // Whoever waits for a place must not keep another one.
                place = None;
            }
        }
        Err(format!("maximum of {} redirects exceeded", r.max_redirects))
    }

    async fn send(&self, r: &Sent, headers: &HeaderMap, proxies: &Proxies) -> Result<Response<Incoming>, String> {
        let mut again = true;
        loop {
            let Failed { error, used_before } = match self.send_once(r, headers, proxies).await? {
                Ok(answer) => return Ok(answer),
                Err(e) => e,
            };
            // It is safe to ask again if it makes no difference how often the server gets the request.
            if error.is_connect() || !r.method.is_idempotent() || !was_closed(&error) {
                return Err(why(&error));
            }
            // A server that stops or starts again closes all its connections, and any number of them can still
            // be in the pool. So those from before say nothing about whether the server answers now. Each is
            // tried only once, as it is gone then. A new one gets a second chance.
            if !used_before && !take(&mut again) {
                return Err(why(&error));
            }
        }
    }

    async fn send_once(
        &self,
        r: &Sent,
        headers: &HeaderMap,
        proxies: &Proxies,
    ) -> Result<Result<Response<Incoming>, Failed>, String> {
        let mut request = Request::new(Full::new(r.body.clone()));
        *request.method_mut() = r.method.clone();
        *request.uri_mut() = r.address.clone();
        *request.headers_mut() = headers.clone();
        if self.lasting.keep_alive.is_zero() {
            request
                .headers_mut()
                .insert(CONNECTION, HeaderValue::from_static("close"));
        }
        let key = Key {
            extra_ca: r.way.extra_ca.clone(),
            proxy: proxies.find(&r.address).cloned(),
        };
        let set = self.set(&key);
        let (_under_way, over) = watch::channel(());
        let connection = capture_connection(&mut request);
        let answer = if r.address.scheme_str() == Some("http") {
            if let Some(login) = key.proxy.as_ref().and_then(|p| p.login.clone()) {
                request.headers_mut().insert(PROXY_AUTHORIZATION, login);
            }
            set.plain.request(request)
        } else {
            set.secure(&key, self.lasting.keep_alive).await?.request(request)
        };
        let mut answer = pin!(OVER.scope(over, answer));
        let mut hold = None;
        // Done with each step, so that there is no moment in which the connection has a request but no `Hold`.
        let answer = poll_fn(|cx| {
            let step = answer.as_mut().poll(cx);
            hold = Hold::on(&connection);
            step
        });
        Ok(match answer.await {
            Ok(mut answer) => {
                if let Some(hold) = hold {
                    hold.answered.store(true, Ordering::Relaxed);
                    answer.extensions_mut().insert(hold);
                }
                Ok(answer)
            }
            Err(error) => Err(Failed {
                error,
                used_before: hold.is_some_and(|h| h.answered.load(Ordering::Relaxed)),
            }),
        })
    }
}

/// Why a request got no answer.
struct Failed {
    error: legacy::Error,
    /// Whether its connection had given an answer to an earlier one.
    used_before: bool,
}

// ---- proxies ----

#[derive(Clone, PartialEq, Eq, Hash)]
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
    let (auth, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if !tail.is_empty() && tail != "/" {
        return Err("the address must end after the port".into());
    }
    let (login, host) = match auth.rsplit_once('@') {
        Some((login, host)) => (Some(login), host),
        None => (None, auth),
    };
    let address = address(&format!("http://{host}"))?;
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
    proxy: Option<Proxy>,
    /// With a limit, the open connections, also those that no request uses.
    places: Option<Arc<Places>>,
    /// Whether the connections should close.
    close: watch::Receiver<bool>,
}

task_local! {
    /// Changes once there is an answer, or nobody waits for one any more.
    static OVER: watch::Receiver<()>;
}

impl Dial {
    fn new(key: &Key, places: Option<Arc<Places>>, close: watch::Receiver<bool>) -> Dial {
        let mut tcp = HttpConnector::new();
        tcp.set_nodelay(true);
        tcp.enforce_http(false);
        Dial {
            tcp,
            proxy: key.proxy.clone(),
            places,
            close,
        }
    }

    async fn connect(self, to: Uri) -> Result<(TokioIo<TcpStream>, bool), Box<dyn Error + Send + Sync>> {
        let mut tcp = self.tcp;
        let Some(Proxy { address, login }) = self.proxy else {
            return Ok((tcp.call(to).await?, false));
        };
        let cannot = |e: &(dyn Error + 'static)| format!("cannot connect to the proxy: {}", reason(e));
        // Only a request with HTTPS needs a connection that the proxy does not look into.
        let asks_proxy = to.scheme_str() == Some("http");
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
        Ok((stream.map_err(ProxyFailed)?, asks_proxy))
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
        let dial = self.clone();
        // The pool keeps those for `http://a` and `http://a:80` apart, so there are places for each.
        let place = self.places.as_ref().map(|p| p.take(&to.to_string().to_lowercase()));
        // The first part of this runs in the task of the request.
        let over = OVER.try_with(Clone::clone);
        let end = End::new(self.close.clone(), over.clone().ok());
        let places = self.places.clone();
        Box::pin(async move {
            let place = match (place, over) {
                (Some(place), Ok(mut over)) => tokio::select! {
                    place = place => Some(place),
                    // The request got a connection that another one had used. The pool still wants this one.
                    _ = over.changed() => return Err("no longer needed".into()),
                },
                (Some(place), Err(_)) => Some(place.await),
                (None, _) => None,
            };
            let (stream, asks_proxy) = dial.connect(to).await?;
            Ok(Line {
                stream,
                asks_proxy,
                end,
                _place: place,
                _places: places,
            })
        })
    }
}

/// What a connection and its requests know of each other.
#[derive(Clone)]
struct Holds {
    /// Lets the connection know how many requests use it.
    held: Arc<watch::Sender<()>>,
    /// Whether it has given an answer.
    answered: Arc<AtomicBool>,
}

/// Kept by a request as long as it uses a connection.
#[derive(Clone)]
struct Hold {
    _held: watch::Receiver<()>,
    answered: Arc<AtomicBool>,
}

impl Hold {
    /// Gives nothing if the request has no connection yet.
    fn on(connection: &CaptureConnection) -> Option<Hold> {
        let mut extras = Extensions::new();
        connection.connection_metadata().as_ref()?.get_extras(&mut extras);
        let holds: &Holds = extras.get()?;
        Some(Hold {
            _held: holds.held.subscribe(),
            answered: Arc::clone(&holds.answered),
        })
    }
}

/// Tells when a connection has to close.
struct End {
    holds: Holds,
    /// Nothing once it has come.
    waiting: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl End {
    /// `over` is that of the request for which the connection is opened.
    fn new(mut close: watch::Receiver<bool>, over: Option<watch::Receiver<()>>) -> End {
        let holds = Holds {
            held: Arc::new(watch::Sender::new(())),
            answered: Arc::default(),
        };
        let held = Arc::clone(&holds.held);
        let waiting = Box::pin(async move {
            if close.wait_for(|close| *close).await.is_err() {
                // The pools are gone, and close what they have on their own.
                std::future::pending::<()>().await;
            }
            // It may not have started to use it. In the end, it can also use another one.
            if let Some(mut over) = over {
                let _ = over.changed().await;
            }
            held.closed().await;
        });
        End {
            holds,
            waiting: Some(waiting),
        }
    }

    fn has_come(&mut self, cx: &mut Context) -> bool {
        if self.waiting.as_mut().is_some_and(|w| w.as_mut().poll(cx).is_ready()) {
            self.waiting = None;
        }
        self.waiting.is_none()
    }
}

/// A connection.
struct Line {
    stream: TokioIo<TcpStream>,
    /// Whether the requests are for a proxy, which gets the whole address.
    asks_proxy: bool,
    end: End,
    /// Kept until it is closed.
    _place: Option<OwnedSemaphorePermit>,
    _places: Option<Arc<Places>>,
}

impl Connection for Line {
    fn connected(&self) -> Connected {
        let connected = self.stream.connected().proxy(self.asks_proxy);
        connected.extra(self.end.holds.clone())
    }
}

impl Read for Line {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context, buf: ReadBufCursor) -> Poll<io::Result<()>> {
        if self.end.has_come(cx) {
            // As if the server had closed it, which can happen at any time.
            return Poll::Ready(Ok(()));
        }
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
    let (mut head, body) = answer.into_parts();
    let too_large = || format!("the answer is larger than {} MB", MAX_BODY >> 20);
    let broken = |b| match b {
        Broken::TooLarge => too_large(),
        Broken::Not(kind) => format!("the answer is not valid {kind}"),
    };
    let mut unpacker = Unpacker::new(&head.headers, MAX_BODY).map_err(|e| e.to_string())?;
    let mut body = pin!(Limited::new(body, MAX_BODY));
    let mut any = false;
    while let Some(part) = body.frame().await {
        let part = part.map_err(|e| match e.is::<LengthLimitError>() {
            true => too_large(),
            false => "the connection was lost in the middle of the answer".into(),
        })?;
        if let Some(part) = part.data_ref().filter(|p| !p.is_empty()) {
            any = true;
            unpacker.add(part).map_err(broken)?;
        }
    }
    // The answer to a `HEAD` says how it would be packed, but has nothing to unpack.
    let body = if any {
        if unpacker.is_packed() {
            head.headers.remove(CONTENT_ENCODING);
            head.headers.remove(CONTENT_LENGTH);
        }
        unpacker.finish().map_err(broken)?
    } else {
        Vec::new()
    };
    let body = String::from_utf8(body).map_err(|_| "the answer is not UTF-8 text")?;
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

fn server_name(address: &Uri) -> String {
    let (scheme, host, port) = server(address);
    format!("{scheme}://{host}:{port}")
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
    matches!(
        header.as_str(),
        "user-agent"
            | "accept"
            | "accept-charset"
            | "accept-encoding"
            | "accept-language"
            | "content-type"
            | "content-encoding"
            | "content-language"
            | "content-location"
    )
}

impl Sent {
    pub fn last(&self) -> Last {
        Last {
            method: self.method.clone(),
            address: self.address.clone(),
            headers: self.headers.clone(),
            has_body: !self.body.is_empty(),
        }
    }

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
    if host.contains('%') {
        return Err("the address has no valid host".into());
    }
    let host = host.to_ascii_lowercase();
    let slash = if path.starts_with('/') { "" } else { "/" };
    let found = format!("{scheme}://{host}{slash}{}", encode(path)).parse::<Uri>();
    match found {
        Ok(uri) if uri.host().is_some_and(|h| !h.is_empty()) && (!host.contains(':') || valid_port(&uri, &host)) => {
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
    let fits = |b: u8| b.is_ascii_graphic() && !b"\"<>\\^`{|[]}".contains(&b);
    let bytes = path.as_bytes();
    let hex = |i: usize| {
        bytes.get(i).is_some_and(u8::is_ascii_hexdigit) && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
    };
    let ok = bytes
        .iter()
        .enumerate()
        .all(|(i, &b)| fits(b) && (b != b'%' || hex(i + 1)));
    if ok {
        return path.into();
    }
    let mut out = String::with_capacity(path.len() + 16);
    for (i, &b) in bytes.iter().enumerate() {
        if fits(b) && (b != b'%' || hex(i + 1)) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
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
        ok("HTTPS://Example.COM/100%/[x]", "https://example.com/100%25/%5Bx%5D");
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
        for s in [
            "http://a:b@c/",
            "http://a:x/",
            "http://a:99999/",
            "http://a\nb/",
            "https://a%2Fb/",
        ] {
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
    fn sets_are_dropped_when_nobody_uses_them() {
        const IDLE_TIME: Duration = Duration::from_secs(30);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _inside = runtime.enter();
        let session = Session::new(Options {
            max_connections: Some(1),
            keep_alive: IDLE_TIME,
            cookies: false,
            cache: 0,
        });
        let pools = session.pools.borrow();
        let set = |ca: &str| {
            pools.set(&Key {
                extra_ca: ca.into(),
                proxy: None,
            })
        };
        let under_way = set("1");
        set("2");
        let after = |time| {
            let mut sets = pools.sets.lock().unwrap();
            sets.clear(Instant::now() + time, IDLE_TIME);
            sets.all.len()
        };
        assert_eq!(after(IDLE_TIME / 2), 2);
        assert_eq!(after(IDLE_TIME * 2), 1);
        assert!(Arc::ptr_eq(&under_way, &set("1")));
        drop(under_way);
        assert_eq!(after(IDLE_TIME * 4), 0);
        set("3");
        assert_eq!(pools.lasting.open.lock().unwrap().len(), 1);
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

        // Custom headers starting with `accept` or `content-` are not treated as harmless.
        assert!(!is_harmless(&HeaderName::from_static("accept-token")));
        assert!(!is_harmless(&HeaderName::from_static("content-secret")));
        assert!(is_harmless(&ACCEPT));
        assert!(is_harmless(&CONTENT_TYPE));

        // Proxy URLs with paths/queries/fragments containing `@` are rejected.
        assert!(read_proxy("http://proxy:8080/?a@b").is_err());
        assert!(read_proxy("http://proxy:8080#frag").is_err());
    }
}

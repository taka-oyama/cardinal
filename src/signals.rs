//! Signals: being told to stop, by Ctrl+C or `SIGTERM`, and others such as `SIGUSR1`.
//!
//! Until something here listens for a signal, the system ends the program at that signal. From then
//! on, a thread takes note of it, and `http.serve`, `proc.stop_requested?` and `proc.next_signal` look
//! at that.

use std::io::Result;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::Thread;
use std::time::Instant;
use tokio::runtime::Handle;
use tokio::sync::watch;

static SIGNALS: OnceLock<Signals> = OnceLock::new();
/// Whether the program asks itself if it should stop. Then only the second signal to stop ends it.
static PROGRAM_ASKS: AtomicBool = AtomicBool::new(false);

pub struct Signals {
    /// Runs on the thread that takes note of the signals.
    runtime: Handle,
    /// The thread that runs the program, which each signal wakes.
    program: Thread,
    /// Whether it listens for those to stop.
    counts: AtomicBool,
    counter: watch::Sender<u32>,
    /// How many there were to stop. Nothing has looked at this one, so all of them are new to its copies.
    count: watch::Receiver<u32>,
    others: [Other; 3],
    /// Changes at each signal, after what else changes.
    news: watch::Sender<()>,
}

/// A signal that does not ask to stop. Its place is that of its variant in the enum `Signal` of
/// `src/std/proc.card`.
#[derive(Default)]
struct Other {
    listens: AtomicBool,
    /// Whether there was one that nobody has taken yet.
    arrived: AtomicBool,
}

/// Starts the thread, unless something has done so before. Only the thread that runs the program can
/// call this and what listens.
fn start() -> Result<&'static Signals> {
    if let Some(s) = SIGNALS.get() {
        return Ok(s);
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build()?;
    let (counter, count) = watch::channel(0);
    let signals = Signals {
        runtime: runtime.handle().clone(),
        program: std::thread::current(),
        counts: AtomicBool::new(false),
        counter,
        count,
        others: Default::default(),
        news: watch::Sender::new(()),
    };
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || runtime.block_on(std::future::pending::<()>()))?;
    Ok(SIGNALS.get_or_init(|| signals))
}

/// Starts to count the signals to stop, unless something has done so before.
pub fn listen() -> Result<&'static Signals> {
    let s = start()?;
    if !s.counts.load(Ordering::SeqCst) {
        // From here on none is missed.
        let sources = {
            let _inside = s.runtime.enter();
            Sources::new()?
        };
        s.runtime.spawn(s.count_all(sources));
        s.counts.store(true, Ordering::SeqCst);
    }
    Ok(s)
}

/// The same for `proc.stop_requested?`.
pub fn listen_for_program() -> Result<&'static Signals> {
    let s = listen()?;
    if !program_asks() {
        PROGRAM_ASKS.store(true, Ordering::SeqCst);
    }
    Ok(s)
}

/// Starts to take note of these others, for `proc.next_signal`. Those to stop still do what they did.
pub fn listen_for(others: &[usize]) -> Result<&'static Signals> {
    let s = start()?;
    for &i in others {
        let other = &s.others[i];
        if !other.listens.load(Ordering::SeqCst) {
            s.note(i)?;
            other.listens.store(true, Ordering::SeqCst);
        }
    }
    Ok(s)
}

pub fn program_asks() -> bool {
    PROGRAM_ASKS.load(Ordering::SeqCst)
}

impl Signals {
    pub fn stop_requested(&self) -> bool {
        *self.count.borrow() > 0
    }

    /// Changes at each signal to stop from now on. If the program asks for them itself, an earlier one
    /// counts too. It may have come while the program was not a server yet, and did not end it.
    pub fn subscribe(&self) -> watch::Receiver<u32> {
        let mut count = self.count.clone();
        if !program_asks() {
            count.mark_unchanged();
        }
        count
    }

    /// Changes at each signal of any kind from now on.
    pub fn news(&self) -> watch::Receiver<()> {
        self.news.subscribe()
    }

    /// The first of these others that has arrived. It has to arrive again before this gives it again.
    pub fn take(&self, others: &[usize]) -> Option<usize> {
        let mut others = others.iter().copied();
        others.find(|&i| self.others[i].arrived.swap(false, Ordering::SeqCst))
    }

    async fn count_all(&'static self, mut sources: Sources) {
        loop {
            sources.next().await;
            self.counter.send_modify(|n| *n = n.saturating_add(1));
            // Asked twice, so somebody is in a hurry, or the program is stuck.
            if program_asks() && *self.count.borrow() > 1 {
                std::process::exit(1);
            }
            self.tell();
        }
    }

    #[cfg(unix)]
    fn note(&'static self, other: usize) -> Result<()> {
        use tokio::signal::unix::{SignalKind, signal};
        let kinds = [
            SignalKind::hangup(),
            SignalKind::user_defined1(),
            SignalKind::user_defined2(),
        ];
        let mut source = {
            let _inside = self.runtime.enter();
            signal(kinds[other])?
        };
        self.runtime.spawn(async move {
            while source.recv().await.is_some() {
                self.others[other].arrived.store(true, Ordering::SeqCst);
                self.tell();
            }
        });
        Ok(())
    }

    /// Other systems do not have them.
    #[cfg(not(unix))]
    fn note(&'static self, _: usize) -> Result<()> {
        Ok(())
    }

    /// Wakes the program.
    fn tell(&self) {
        self.news.send_replace(());
        self.program.unpark();
    }
}

/// Blocks the thread that runs the program until `done`, which it asks after each signal, or until `end`.
pub fn wait(end: Instant, mut done: impl FnMut() -> bool) {
    while !done() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        // It can also return for no reason.
        std::thread::park_timeout(left);
    }
}

/// Where the signals to stop come from.
struct Sources {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Sources {
    fn new() -> Result<Sources> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Sources {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
    }
}

#[cfg(not(unix))]
impl Sources {
    fn new() -> Result<Sources> {
        Ok(Sources {})
    }

    async fn next(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }
}

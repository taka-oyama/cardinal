//! Being told to stop, by Ctrl+C or `SIGTERM`.
//!
//! Until something here is used, the system ends the program at a signal. From then on, a thread
//! counts the signals, and `http.serve` and `proc.stop_requested?` look at that count.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::Thread;
use std::time::Instant;
use tokio::sync::watch;

static SIGNALS: OnceLock<Signals> = OnceLock::new();
/// Whether the program asks for signals itself. Then only the second one ends it.
static PROGRAM_ASKS: AtomicBool = AtomicBool::new(false);

pub struct Signals {
    /// How many there were. Nothing has looked at this one, so all of them are new to its copies.
    count: watch::Receiver<u32>,
}

/// Starts to count signals, unless something has done so before. Only the thread that runs the program
/// can call it, as each signal wakes that one.
pub fn listen() -> std::io::Result<&'static Signals> {
    if let Some(s) = SIGNALS.get() {
        return Ok(s);
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build()?;
    // From here on none is missed.
    let sources = {
        let _inside = runtime.enter();
        Sources::new()?
    };
    let (counter, count) = watch::channel(0);
    let program = std::thread::current();
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || runtime.block_on(count_all(sources, &counter, &program)))?;
    Ok(SIGNALS.get_or_init(|| Signals { count }))
}

/// The same for `proc.stop_requested?`.
pub fn listen_for_program() -> std::io::Result<&'static Signals> {
    let s = listen()?;
    PROGRAM_ASKS.store(true, Ordering::SeqCst);
    Ok(s)
}

pub fn program_asks() -> bool {
    PROGRAM_ASKS.load(Ordering::SeqCst)
}

impl Signals {
    pub fn stop_requested(&self) -> bool {
        *self.count.borrow() > 0
    }

    /// Changes at each signal from now on. If the program asks for them itself, an earlier one counts
    /// too. It may have come while the program was not a server yet, and did not end it.
    pub fn subscribe(&self) -> watch::Receiver<u32> {
        let mut count = self.count.clone();
        if !program_asks() {
            count.mark_unchanged();
        }
        count
    }

    /// Blocks the thread that runs the program until the first signal, or until `end`.
    pub fn wait(&self, end: Instant) {
        while !self.stop_requested() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            // It can also return for no reason.
            std::thread::park_timeout(left);
        }
    }
}

/// Waits until there was a signal, now or before.
pub async fn requested(mut count: watch::Receiver<u32>) {
    let _ = count.wait_for(|n| *n > 0).await;
}

async fn count_all(mut sources: Sources, counter: &watch::Sender<u32>, program: &Thread) {
    loop {
        sources.next().await;
        counter.send_modify(|n| *n = n.saturating_add(1));
        // Asked twice, so somebody is in a hurry, or the program is stuck.
        if program_asks() && *counter.borrow() > 1 {
            std::process::exit(1);
        }
        program.unpark();
    }
}

/// Where the signals come from.
struct Sources {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Sources {
    fn new() -> std::io::Result<Sources> {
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
    fn new() -> std::io::Result<Sources> {
        Ok(Sources {})
    }

    async fn next(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }
}

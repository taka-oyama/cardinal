//! Wakes the thread that runs the program when something happened on another one: a signal, the answer
//! to a request, or a line of input.
//!
//! Whoever has news puts it where the program finds it, and then rings.

use std::sync::OnceLock;
use std::thread::Thread;
use std::time::Instant;
use tokio::sync::watch;

static BELL: OnceLock<Bell> = OnceLock::new();

pub struct Bell {
    news: watch::Sender<()>,
    program: Thread,
}

/// The bell of this process. The thread that runs the program has to be the first to call this.
pub fn bell() -> &'static Bell {
    BELL.get_or_init(|| Bell {
        news: watch::Sender::new(()),
        program: std::thread::current(),
    })
}

impl Bell {
    pub fn ring(&self) {
        self.news.send_replace(());
        self.program.unpark();
    }

    /// Changes each time it rings from now on.
    pub fn news(&self) -> watch::Receiver<()> {
        self.news.subscribe()
    }
}

/// Blocks the thread that runs the program until `done`, which it asks each time the bell rings, or until
/// `end`.
pub fn wait(end: Option<Instant>, mut done: impl FnMut() -> bool) {
    while !done() {
        // Both can also return for no reason.
        let Some(end) = end else {
            std::thread::park();
            continue;
        };
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::park_timeout(left);
    }
}

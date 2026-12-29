//! Standard input for `read_line`.
//!
//! The program reads it itself while it has nothing else to do. If other tasks could run meanwhile, a
//! thread waits for the next line instead. That line belongs to whoever asks next, also if the task that
//! wanted it has been cancelled.

use crate::bell::bell;
use std::io::{BufRead, BufReader, Result, Stdin, stdin};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, MutexGuard};

type Reader = BufReader<Stdin>;
/// A line with its end, which is empty at the end of the input.
type Line = Result<String>;

/// It is the same for all tests of a run.
static INPUT: Mutex<Input> = Mutex::new(Input {
    reader: None,
    reading: None,
    line: None,
});

pub struct Input {
    /// Not there before it is needed, and while a thread has it.
    reader: Option<Reader>,
    /// Gets it back, with what it has read.
    reading: Option<Receiver<(Reader, Line)>>,
    /// What a thread has read and nobody has taken yet.
    line: Option<Line>,
}

/// Only the thread that runs the program uses it.
pub fn input() -> MutexGuard<'static, Input> {
    INPUT.lock().expect("nothing here panics")
}

fn read(reader: &mut Reader) -> Line {
    let mut line = String::new();
    reader.read_line(&mut line).map(|_| line)
}

impl Input {
    /// The next line, if there is no need to wait for it. Otherwise it starts to wait, and rings once
    /// there is one.
    pub fn next(&mut self) -> Option<Line> {
        if let Some(line) = self.take() {
            return Some(line);
        }
        if self.reading.is_some() {
            return None;
        }
        let reader = self.reader.take().unwrap_or_else(|| BufReader::new(stdin()));
        if reader.buffer().contains(&b'\n') {
            return Some(self.read_now(reader));
        }
        // So that the reader is not lost if there can be no thread.
        let (give, get) = channel::<Reader>();
        let (sender, receiver) = channel();
        let thread = std::thread::Builder::new().name("input".into()).spawn(move || {
            if let Ok(mut reader) = get.recv() {
                let line = read(&mut reader);
                let _ = sender.send((reader, line));
                bell().ring();
            }
        });
        if thread.is_err() {
            return Some(self.read_now(reader));
        }
        let _ = give.send(reader);
        self.reading = Some(receiver);
        None
    }

    /// The next line. This holds up the program until there is one, unless a thread waits for it already.
    pub fn next_now(&mut self) -> Option<Line> {
        if self.line.is_some() || self.reading.is_some() {
            return self.next();
        }
        let reader = self.reader.take().unwrap_or_else(|| BufReader::new(stdin()));
        Some(self.read_now(reader))
    }

    fn read_now(&mut self, mut reader: Reader) -> Line {
        let line = read(&mut reader);
        self.reader = Some(reader);
        line
    }

    /// Whether a thread has read a line that nobody has taken yet.
    pub fn arrived(&mut self) -> bool {
        if let Some(Ok((reader, line))) = self.reading.as_ref().map(Receiver::try_recv) {
            (self.reader, self.reading, self.line) = (Some(reader), None, Some(line));
        }
        self.line.is_some()
    }

    fn take(&mut self) -> Option<Line> {
        self.arrived();
        self.line.take()
    }
}

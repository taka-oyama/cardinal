//! Tasks, which `spawn` starts.
//!
//! They all run on one thread. One runs until it has to wait for something, and then the next one
//! that is ready goes on. So whatever is not running stands at an operation that waits, see
//! `Builtin::waits`, which runs again when the task goes on. The task that runs has its stack in
//! `Vm`, and those of the others are kept in `Tasks::others`.
//!
//! A task belongs to the code that started it, which waits for it before it ends. An error that a
//! task does not handle goes on in the task it belongs to, at the operation that waits there. Tasks
//! of code that an error has stopped are dropped, and so is one that is cancelled, with those that it has
//! started. Whatever they wait for, such as a request, ends when it is dropped.
//!
//! A task in which a `defer` has code to run is not dropped. It goes on with a `Panic` that only ends it, and
//! which leaves its functions as an error does. What has cancelled it waits for that.
//!
//! What happens on other threads rings a bell, see `bell.rs`.

use super::*;
use crate::accounts::{self, Who};
use crate::bell::{self, bell};
use crate::client::Pending;
use crate::files::{self, Files, Job};
use crate::input::input;
use crate::server::Received;
use crate::signals;
use crate::time;
use crate::value::{OnceCell, Task, Waiter};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::time::Duration;
use tokio::sync::watch;

/// The number of the task that runs `main`. It belongs to nothing.
const MAIN: usize = 0;
const MAX_TASKS: usize = 1 << 20;
/// How many stacks of tasks that have ended are kept for others, and how large these can be.
const MAX_SPARE: usize = 1024;
const MAX_SPARE_SIZE: usize = 4096;

/// A task that waits, or has not started yet.
#[derive(Default)]
struct Stopped<'m> {
    stack: Vec<Value>,
    frames: Vec<Frame<'m>>,
    handlers: Vec<Handler>,
    lent: Vec<Lent>,
    groups: Vec<Group>,
    own: Own,
}

/// What belongs to a task besides its stack.
#[derive(Default)]
struct Own {
    /// Changes each time it starts to wait, so that nothing wakes it later for what it waited for before.
    turn: u64,
    /// The task that it belongs to, and which of its groups.
    owner: Option<(usize, usize)>,
    /// What the values of type `task` share with it.
    shared: Option<Shared<RefCell<Task>>>,
    started: bool,
    /// Whether what it waited for has happened. The operation that waits asks this when it runs again.
    woken: bool,
    /// What it goes on with instead of the operation at which it waits.
    error: Option<Fail>,
    /// Whether it was cancelled, but still has the code of a `defer` to run.
    cancelled: bool,
    /// Whether it waits for the end of a task that it has cancelled.
    cancels: bool,
    /// The turn in which a signal to stop wakes it too, or one of these others.
    until_signal: Option<(u64, Vec<usize>)>,
    /// The one of the others that has woken it, which nothing else gets.
    signal: Option<usize>,
    /// The request to another server that it waits for.
    request: Option<Pending>,
    /// The work on a file that it waits for.
    file: Option<files::Pending>,
    /// The look at the users or groups of the system that it waits for.
    account: Option<files::Pending<accounts::Outcome>>,
    /// Whether it has the state of the routes, and if so, whether it can change it.
    lock: Option<bool>,
    /// Where the answer to the request goes that it was started for.
    answer: Option<oneshot::Sender<Answer>>,
    /// `Once` cells currently being initialized by this task.
    initializing: Vec<Shared<RefCell<OnceCell>>>,
}

/// The tasks of an `ir::Expr::Tasks`. Its variable has their place in `Tasks::groups`.
#[derive(Default)]
struct Group {
    running: usize,
    /// Set if their owner waits for all of them.
    waiting: Option<Waiter>,
}

/// The state that `http.serve_with` gives to the routes. Either one of them can change it, or many
/// can read it.
#[derive(Default)]
struct State {
    value: Value,
    writing: bool,
    reading: usize,
    /// Those that wait for it, and whether they want to change it. They get it in this order, so that
    /// many that read cannot keep out one that changes it.
    queue: VecDeque<(Waiter, bool)>,
}

#[derive(Default)]
pub(super) struct Tasks<'m> {
    /// All that have not ended by their number. There is none at the one that runs.
    others: Vec<Option<Box<Stopped<'m>>>>,
    free: Vec<usize>,
    #[allow(clippy::vec_box, reason = "each one moves to `others` and back")]
    spare: Vec<Box<Stopped<'m>>>,
    /// The one that runs.
    current: usize,
    own: Own,
    groups: Vec<Group>,
    /// The last one that was given out.
    turn: u64,
    /// Those that can go on, in that order.
    ready: VecDeque<Waiter>,
    /// Those that sleep, by the time when that ends. The turn, which comes next, keeps those that end
    /// together in order.
    sleeping: BinaryHeap<Reverse<(Instant, u64, usize)>>,
    /// When to look for those in it that no longer sleep, by their number.
    crowded: usize,
    /// Those that wait for a line of input.
    reading: Vec<Waiter>,
    files: Files,
    /// Changes each time the bell rings. Set by the first operation that listens to it.
    news: Option<watch::Receiver<()>>,
    /// The task that started the server.
    serving: Option<usize>,
    /// The one that waits for requests, and what it gets, which is nothing if there will be no more.
    listening: Option<Waiter>,
    received: Option<Option<Received>>,
    /// Where the answer to the last request goes, until a task is started for it.
    answer: Option<oneshot::Sender<Answer>>,
    state: State,
}

/// What ends a task that is cancelled.
#[cold]
pub(super) fn cancels() -> Fail {
    let mut p = Panic::new(Span::default(), "this task was cancelled");
    p.cancels = true;
    Box::new(p)
}

impl Stopped<'_> {
    /// Whether a `defer` in it has code to run, or an error is on its way through it.
    fn must_go_on(&self) -> bool {
        self.own.error.is_some()
            || self
                .handlers
                .iter()
                .any(|h| !matches!(h.handles, Handles::Catch { .. }))
    }
}

/// When a wait that starts now ends. One that never ends takes a century.
fn end_of(length: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(length)
        .unwrap_or_else(|| now + Duration::from_secs(100 * 365 * 86_400))
}

/// The place of a `proc.Signal` among those that `Signals` takes note of.
fn place_of_signal(v: &Value) -> usize {
    let Value::Enum(_, variant, _) = v else {
        unreachable!("checked: this is a signal")
    };
    *variant as usize
}

impl Tasks<'_> {
    pub fn new() -> Self {
        Tasks {
            others: vec![None],
            own: Own {
                started: true,
                ..Own::default()
            },
            ..Tasks::default()
        }
    }

    /// How many groups the current task has, which are those of the code that runs.
    pub fn groups(&self) -> usize {
        self.groups.len()
    }

    /// Whether the current task was cancelled, and only goes on for the code of a `defer`.
    pub fn cancelled(&self) -> bool {
        self.own.cancelled
    }

    /// How many `Once` cells the current task is currently initializing.
    pub fn initializing(&self) -> usize {
        self.own.initializing.len()
    }

    /// Has the current task wait. What wakes it needs the result.
    fn wait(&mut self) -> Waiter {
        self.turn += 1;
        self.own.turn = self.turn;
        Waiter {
            task: self.current,
            turn: self.turn,
        }
    }

    /// The same, until that time.
    fn sleep(&mut self, end: Instant) -> Waiter {
        if self.sleeping.len() >= self.crowded.max(1024) {
            // Those that waited for something else as well, such as a request, went on before their time.
            let mut all = take(&mut self.sleeping);
            all.retain(|Reverse((_, turn, task))| {
                self.is_waiting(Waiter {
                    task: *task,
                    turn: *turn,
                })
            });
            self.crowded = all.len() * 2;
            self.sleeping = all;
        }
        let w = self.wait();
        self.sleeping.push(Reverse((end, w.turn, w.task)));
        w
    }

    fn is_waiting(&self, w: Waiter) -> bool {
        self.others[w.task].as_ref().is_some_and(|t| t.own.turn == w.turn)
    }

    fn wake(&mut self, w: impl IntoIterator<Item = Waiter>) {
        self.ready.extend(w);
    }

    /// Gives the state to those that have waited longest, if they can have it now.
    fn pass_on_state(&mut self) {
        loop {
            let s = &mut self.state;
            let Some((w, change)) = s
                .queue
                .pop_front_if(|(_, change)| !s.writing && !(*change && s.reading > 0))
            else {
                return;
            };
            if !self.is_waiting(w) {
                continue;
            }
            let s = &mut self.state;
            if change {
                s.writing = true;
            } else {
                s.reading += 1;
            }
            self.ready.push_back(w);
        }
    }
}

impl<'m> Vm<'m> {
    /// Runs code that nothing has called, and the tasks that it starts.
    pub(super) fn run(&mut self, code: &'m Code<'m>) -> R<Value> {
        self.reserve(code.regs, Span::default())?;
        self.frames.push(Frame::first(code, 0));
        loop {
            let outcome = match self.tasks.own.error.take() {
                Some(p) => {
                    self.stop_waiting();
                    Err(p)
                }
                None => self.exec(),
            };
            match outcome {
                Ok(Some(v)) if self.tasks.current == MAIN => return Ok(v),
                Ok(Some(v)) => {
                    self.end_task(v);
                    self.next_task();
                }
                Ok(None) => {
                    self.set_aside();
                    self.next_task();
                }
                Err(p) => self.stop_task(p)?,
            }
        }
    }

    // ---- switching ----

    /// Exchanges the current task for another one.
    fn swap(&mut self, t: &mut Stopped<'m>) {
        std::mem::swap(&mut self.stack, &mut t.stack);
        std::mem::swap(&mut self.frames, &mut t.frames);
        std::mem::swap(&mut self.handlers, &mut t.handlers);
        std::mem::swap(&mut self.lent, &mut t.lent);
        std::mem::swap(&mut self.tasks.groups, &mut t.groups);
        std::mem::swap(&mut self.tasks.own, &mut t.own);
    }

    /// Keeps the current task for later. Then nothing runs.
    fn set_aside(&mut self) {
        let mut t = self.tasks.spare.pop().unwrap_or_default();
        self.swap(&mut t);
        self.tasks.others[self.tasks.current] = Some(t);
    }

    /// Goes on with a task. Before, nothing runs, so what is left of the last one is spare.
    fn go_on(&mut self, task: usize) {
        let mut t = self.tasks.others[task].take().expect("it waits");
        self.swap(&mut t);
        self.tasks.current = task;
        if self.tasks.spare.len() < MAX_SPARE {
            self.tasks.spare.push(t);
        }
    }

    /// Goes on with the next task that is ready, or waits until there is one.
    fn next_task(&mut self) {
        loop {
            if !self.tasks.sleeping.is_empty() {
                self.wake_sleeping();
            }
            if let Some(news) = &mut self.tasks.news
                && news.has_changed().unwrap_or(false)
            {
                // First, so that one that arrives from now on is news again.
                news.mark_unchanged();
                self.wake_for_news();
            }
            if self.tasks.listening.is_some()
                && let Some(r) = self.server.as_mut().expect("it was started").try_next()
            {
                self.receive(r);
            }
            while let Some(w) = self.tasks.ready.pop_front() {
                if self.tasks.is_waiting(w) {
                    self.go_on(w.task);
                    let own = &mut self.tasks.own;
                    own.woken = replace(&mut own.started, true);
                    return;
                }
            }
            self.idle();
        }
    }

    fn wake_sleeping(&mut self) {
        let now = Instant::now();
        while let Some(Reverse((end, turn, task))) = self.tasks.sleeping.peek().copied()
            && end <= now
        {
            self.tasks.sleeping.pop();
            self.tasks.wake([Waiter { task, turn }]);
        }
    }

    /// Wakes those that wait for something that has happened on another thread.
    fn wake_for_news(&mut self) {
        if self.signals.is_some() {
            self.wake_for_signals();
        }
        if let Some(c) = &self.client {
            self.tasks.wake(c.done());
        }
        let done = self.tasks.files.done();
        self.tasks.wake(done);
        if !self.tasks.reading.is_empty() && input().arrived() {
            // The first one gets the line, unless it is cancelled before its turn. The others wait again.
            let reading = take(&mut self.tasks.reading);
            self.tasks.wake(reading);
        }
    }

    /// Wakes those that wait for a signal that has arrived, in the order in which they started to wait.
    /// One to stop wakes all of them, and any other only the first that waits for it.
    fn wake_for_signals(&mut self) {
        let signals = self.signals.expect("checked by the caller");
        let stop = signals.stop_requested();
        let t = &mut self.tasks;
        let others = t.others.iter_mut().enumerate();
        let mut waiting: Vec<(usize, &mut Own)> = others
            .filter_map(|(task, o)| {
                let own = &mut o.as_mut()?.own;
                let waits = own.until_signal.as_ref().is_some_and(|(turn, _)| *turn == own.turn);
                // One that has got a signal, but had no turn since, gets no second one.
                (waits && own.signal.is_none()).then_some((task, own))
            })
            .collect();
        waiting.sort_unstable_by_key(|(_, own)| own.turn);
        for (task, own) in waiting {
            own.signal = own.until_signal.as_ref().and_then(|(_, others)| signals.take(others));
            if stop || own.signal.is_some() {
                t.ready.push_back(Waiter { task, turn: own.turn });
            }
        }
    }

    fn receive(&mut self, r: Option<Received>) {
        self.tasks.received = Some(r);
        let listening = self.tasks.listening.take();
        self.tasks.wake(listening);
    }

    /// Waits for whatever comes first, as no task can go on.
    fn idle(&mut self) {
        while let Some(Reverse((_, turn, task))) = self.tasks.sleeping.peek().copied()
            && !self.tasks.is_waiting(Waiter { task, turn })
        {
            self.tasks.sleeping.pop();
        }
        let end = self.tasks.sleeping.peek().map(|Reverse((end, ..))| *end);
        // What was printed should not wait too. If that fails, the next one that prints or sleeps
        // finds out.
        let _ = self.out.flush();
        let news = &self.tasks.news;
        if self.tasks.listening.is_some() {
            let server = self.server.as_mut().expect("it was started");
            if let Some(r) = server.next(end, news.clone()) {
                self.receive(r);
            }
        } else {
            // A task only waits for others that it has started or that are older, so they never all
            // wait for each other. Some task sleeps, or waits for news.
            match (news, end) {
                (None, Some(end)) => std::thread::sleep(end.saturating_duration_since(Instant::now())),
                (news, end) => {
                    let news = news.as_ref().expect("some task waits");
                    bell::wait(end, || news.has_changed().unwrap_or(false));
                }
            }
        }
    }

    // ---- the life of a task ----

    /// Starts to run code that can have tasks, and gives its variable.
    pub fn new_tasks(&mut self) -> Value {
        self.tasks.groups.push(Group::default());
        Value::Int(self.tasks.groups.len() as i64 - 1)
    }

    /// Makes a task that runs `code` once the current one waits.
    pub fn spawn(&mut self, group: &Value, code: &Value, span: Span) -> R<Value> {
        let (Value::Int(group), Value::Fn(f)) = (group, code) else {
            unreachable!("the checker made these arguments")
        };
        let group = *group as usize;
        let task = match self.tasks.free.pop() {
            Some(task) => task,
            None if self.tasks.others.len() > MAX_TASKS => {
                return panic(span, format!("there are more than {MAX_TASKS} tasks at once"));
            }
            None => {
                self.tasks.others.push(None);
                self.tasks.others.len() - 1
            }
        };
        let code = &self.module.fns[f.func as usize];
        let mut t = self.tasks.spare.pop().unwrap_or_default();
        if t.stack.len() < code.regs {
            t.stack.resize_with(code.regs, Value::default);
        }
        for (r, v) in &f.captures {
            t.stack[*r as usize] = v.clone();
        }
        t.frames.push(Frame::first(code, 0));
        let shared = share(RefCell::new(Task {
            place: task,
            ..Task::default()
        }));
        self.tasks.turn += 1;
        let turn = self.tasks.turn;
        t.own = Own {
            turn,
            owner: Some((self.tasks.current, group)),
            shared: Some(Rc::clone(&shared)),
            answer: self.tasks.answer.take(),
            ..Own::default()
        };
        self.tasks.others[task] = Some(t);
        self.tasks.groups[group].running += 1;
        self.tasks.wake([Waiter { task, turn }]);
        Ok(Value::Task(shared))
    }

    /// The current task has ended with a result. Then nothing runs.
    fn end_task(&mut self, result: Value) {
        let own = take(&mut self.tasks.own);
        let shared = own.shared.expect("only the main task has none");
        let waiting = {
            let mut t = shared.borrow_mut();
            t.result = Some(result);
            take(&mut t.waiting)
        };
        self.tasks.wake(waiting);
        let (owner, group) = own.owner.expect("only the main task has none");
        self.leave(owner, group);
        self.tasks.free.push(self.tasks.current);
        if self.stack.len() > MAX_SPARE_SIZE {
            self.stack = vec![];
        }
    }

    /// A task of this group is no more.
    fn leave(&mut self, owner: usize, group: usize) {
        let groups = match &mut self.tasks.others[owner] {
            Some(t) => &mut t.groups,
            None => &mut self.tasks.groups,
        };
        let group = &mut groups[group];
        group.running -= 1;
        if group.running == 0 {
            let waiting = group.waiting.take();
            self.tasks.wake(waiting);
        }
    }

    /// The current task no longer waits for what it did.
    fn stop_waiting(&mut self) {
        let t = &mut self.tasks;
        t.groups.iter_mut().for_each(|g| g.waiting = None);
        let own = &mut t.own;
        (own.request, own.file, own.account) = (None, None, None);
        (own.woken, own.cancels) = (false, false);
        if t.listening.is_some_and(|w| w.task == t.current) {
            t.listening = None;
        }
        let signal = t.own.signal.take();
        self.put_back_signal(signal);
    }

    /// Gives a signal that a task has got, but not asked for since, to the next one that waits for it.
    fn put_back_signal(&mut self, signal: Option<usize>) {
        if let Some(signal) = signal
            && let Some(signals) = self.signals
        {
            signals.put_back(signal);
            self.wake_for_signals();
        }
    }

    /// An error has stopped the current task. It goes on where the error is handled, there or in the
    /// tasks that it belongs to. Otherwise the program stops.
    fn stop_task(&mut self, mut p: Fail) -> R<()> {
        loop {
            match self.unwind(p, 0) {
                Unwound::Handled => return Ok(()),
                Unwound::Waits(p) => {
                    self.tasks.own.error = Some(p);
                    self.set_aside();
                    self.next_task();
                    return Ok(());
                }
                Unwound::Left(e) => p = e,
            }
            let own = take(&mut self.tasks.own);
            self.abort_cells(self.tasks.current, own.initializing);
            let Some((owner, group)) = own.owner else {
                return Err(p);
            };
            if let Some(shared) = own.shared {
                let waiting = {
                    let mut s = shared.borrow_mut();
                    s.cancelled = true;
                    take(&mut s.waiting)
                };
                self.tasks.wake(waiting);
            }
            if self.tasks.serving == Some(self.tasks.current) {
                self.server = None;
                let t = &mut self.tasks;
                (t.serving, t.listening, t.received) = (None, None, None);
                t.state = State::default();
            }
            // Unlike after a result, its registers may still have values.
            self.stack.clear();
            self.lent.clear();
            self.tasks.free.push(self.tasks.current);
            let t = self.tasks.others[owner].as_mut().expect("it waits");
            // If the owner runs the code of a `defer` from after the start of this task, that ends first.
            let first = t.handlers.iter_mut().find(|h| h.runs_deferred() && h.tasks > group);
            if let Some(Handler {
                handles: Handles::Deferred(before),
                ..
            }) = first
            {
                if !p.cancels {
                    *before = Some(match before.take() {
                        Some(before) => before.and(p, "a task", self.sources),
                        None => p,
                    });
                }
                p = cancels();
            }
            if p.cancels {
                self.leave(owner, group);
                self.next_task();
                return Ok(());
            }
            self.go_on(owner);
            self.stop_waiting();
            self.tasks.groups[group].running -= 1;
            if let Some(before) = self.tasks.own.error.take() {
                p = before.and(p, "a task", self.sources);
            }
        }
    }

    /// Ends the groups of the current task from number `from` on, whose code an error has stopped, and the tasks in
    /// them. Gives `false` if it must wait for some of those first, whose end then wakes it.
    pub(super) fn stop_tasks(&mut self, from: usize) -> bool {
        let busy = |t: &Tasks| t.groups[from..].iter().position(|g| g.running > 0);
        if busy(&self.tasks).is_some() {
            let current = self.tasks.current;
            self.end_tasks(|_, (task, group)| task == current && group >= from);
            if let Some(i) = busy(&self.tasks) {
                let w = self.tasks.wait();
                self.tasks.groups[from + i].waiting = Some(w);
                return false;
            }
        }
        self.tasks.groups.truncate(from);
        true
    }

    /// Ends the tasks that `picks` tells, given by their number and by the task and the group that they belong to,
    /// with all those that they have started. Most are dropped. Those with code of a `defer` go on until that has run.
    fn end_tasks(&mut self, picks: impl Fn(usize, (usize, usize)) -> bool) {
        let count = self.tasks.others.len();
        // Those with such code, and those that must wait for one of them.
        let mut goes_on = vec![false; count];
        for i in 0..count {
            if self.tasks.others[i].as_ref().is_some_and(|t| t.must_go_on()) {
                let mut task = Some(i);
                while let Some(i) = task
                    && !replace(&mut goes_on[i], true)
                {
                    let owner = self.tasks.others[i].as_ref().and_then(|t| t.own.owner);
                    task = owner.map(|(task, _)| task);
                }
            }
        }
        let mut dropped = vec![false; count];
        loop {
            let mut more = false;
            for i in 0..count {
                let Some(owner) = self.tasks.others[i].as_ref().and_then(|t| t.own.owner) else {
                    continue;
                };
                let with_owner = dropped[owner.0];
                if with_owner || picks(i, owner) && !goes_on[i] {
                    self.drop_task(i);
                    if !with_owner {
                        self.leave(owner.0, owner.1);
                    }
                    (dropped[i], more) = (true, true);
                }
            }
            if !more {
                break;
            }
        }
        for i in (0..count).filter(|i| goes_on[*i]) {
            let owner = self.tasks.others[i].as_ref().and_then(|t| t.own.owner);
            if owner.is_some_and(|owner| picks(i, owner)) {
                self.interrupt(i);
            }
        }
    }

    /// Has a task that does not run leave its functions, unless it does so already. The code of a `defer` that it
    /// runs ends first.
    fn interrupt(&mut self, task: usize) {
        let turns = &mut self.tasks;
        let t = turns.others[task].as_mut().expect("it has not ended");
        t.own.cancelled = true;
        t.own
            .shared
            .as_ref()
            .expect("only the main task has none")
            .borrow_mut()
            .cancelled = true;
        if t.own.error.is_some() || t.handlers.iter().any(Handler::runs_deferred) {
            return;
        }
        t.own.error = Some(cancels());
        turns.turn += 1;
        t.own.turn = turns.turn;
        turns.ready.push_back(Waiter { task, turn: t.own.turn });
    }

    /// Drops a task that does not run, and with it what it waits for.
    fn drop_task(&mut self, task: usize) {
        let mut t = self.tasks.others[task].take().expect("it has not ended");
        self.tasks.free.push(task);
        let initializing = take(&mut t.own.initializing);
        self.abort_cells(task, initializing);
        let shared = t.own.shared.as_ref().expect("only the main task has none");
        let waiting = {
            let mut s = shared.borrow_mut();
            s.cancelled = true;
            take(&mut s.waiting)
        };
        self.tasks.wake(waiting);
        self.put_back_signal(t.own.signal);
        if self.tasks.serving == Some(task) {
            // Its requests are tasks of this one, so they are dropped too.
            self.server = None;
            let t = &mut self.tasks;
            (t.serving, t.listening, t.received) = (None, None, None);
            t.state = State::default();
        }
    }

    /// Ends a task where it waits, together with those that it has started. Gives `false` if the code of a `defer`
    /// has to run first.
    fn cancel(&mut self, task: usize) -> bool {
        let t = self.tasks.others[task].as_ref().expect("it waits");
        // The usual case, which need not look at all tasks.
        if t.groups.iter().all(|g| g.running == 0) {
            if t.must_go_on() {
                self.interrupt(task);
                return false;
            }
            let (owner, group) = t.own.owner.expect("only the main task has none");
            self.drop_task(task);
            self.leave(owner, group);
            return true;
        }
        self.end_tasks(|i, _| i == task);
        self.tasks.others[task].is_none()
    }

    // ---- what waits ----

    /// Runs a built-in function that may have to wait, with its arguments in the registers from `args`
    /// on. Gives nothing if it does. Then it must run again when the task goes on.
    #[inline(never)]
    pub(super) fn wait(&mut self, b: Builtin, args: usize, span: Span) -> R<Option<Value>> {
        let woken = take(&mut self.tasks.own.woken);
        match b {
            Builtin::ReadLine => {
                // Show a prompt before waiting for the answer.
                let _ = self.out.flush();
                let mut line = if self.inside > 0 || self.alone() {
                    input().next_now()
                } else {
                    self.hear();
                    input().next()
                };
                if line.is_none() && self.inside > 0 {
                    bell::wait(None, || input().arrived());
                    line = input().next_now();
                }
                let Some(line) = line else {
                    self.hear();
                    let w = self.tasks.wait();
                    self.tasks.reading.push(w);
                    return Ok(None);
                };
                let line = line.or_else(|e| panic(span, format!("cannot read standard input: {e}")))?;
                let end = line
                    .strip_suffix('\n')
                    .map_or(line.as_str(), |l| l.strip_suffix('\r').unwrap_or(l));
                return Ok(Some(builtins::option((!line.is_empty()).then(|| Value::str(end)))));
            }
            Builtin::Sleep => {
                let Value::Wide(nanos) = &self.stack[args] else {
                    unreachable!("checked: this is a duration")
                };
                if woken {
                    return Ok(Some(Value::Unit));
                }
                let Some(length) = time::to_wait(**nanos) else {
                    return Ok((!self.let_others_go()).then_some(Value::Unit));
                };
                self.write_before_wait(span)?;
                if self.inside > 0 {
                    std::thread::sleep(length);
                    return Ok(Some(Value::Unit));
                }
                self.tasks.sleep(end_of(length));
            }
            Builtin::StopRequested => {
                let Value::Wide(nanos) = &self.stack[args] else {
                    unreachable!("checked: this is a number of nanoseconds")
                };
                let nanos = **nanos;
                let requested = self.stop_requested(span)?;
                let length = time::to_wait(nanos).filter(|_| !requested && !woken);
                let Some(length) = length else {
                    return Ok(Some(Value::Bool(requested)));
                };
                self.write_before_wait(span)?;
                let end = end_of(length);
                if self.inside > 0 {
                    match self.signals {
                        Some(s) => bell::wait(Some(end), || s.stop_requested()),
                        None => std::thread::sleep(length),
                    }
                    return Ok(Some(Value::Bool(self.stop_requested(span)?)));
                }
                let w = self.tasks.sleep(end);
                self.tasks.own.until_signal = Some((w.turn, vec![]));
            }
            Builtin::NextSignal => {
                let (Value::Arr(wanted), Value::Wide(nanos)) = (&self.stack[args], &self.stack[args + 1]) else {
                    unreachable!("checked: these are signals and a number of nanoseconds")
                };
                let (wanted, nanos) = (wanted.clone(), **nanos);
                let places: Vec<usize> = wanted.iter().map(place_of_signal).collect();
                let result = |place: Option<usize>| {
                    let found = place.and_then(|p| places.iter().position(|q| *q == p));
                    Ok(Some(builtins::option(found.map(|i| wanted[i].clone()))))
                };
                let given = self.tasks.own.signal.take();
                if !self.in_test {
                    self.listens(signals::listen_for(&places), span)?;
                }
                let signals = self.signals;
                let found = given.or_else(|| signals?.take(&places));
                let length = time::to_wait(nanos).filter(|_| found.is_none() && !woken);
                let Some(length) = length else {
                    return result(found);
                };
                self.write_before_wait(span)?;
                let stop = || signals.is_some_and(|s| s.stop_requested());
                if stop() {
                    // A loop that does not ask for this must not keep the others from their last work.
                    return if self.let_others_go() { Ok(None) } else { result(None) };
                }
                let end = end_of(length);
                if self.inside > 0 {
                    let mut found = None;
                    bell::wait(Some(end), || {
                        found = signals.and_then(|s| s.take(&places));
                        found.is_some() || stop()
                    });
                    return result(found);
                }
                let w = self.tasks.sleep(end);
                self.tasks.own.until_signal = Some((w.turn, places));
            }
            Builtin::Wait | Builtin::WaitFor | Builtin::WaitOrStop => {
                let Value::Task(t) = &self.stack[args] else {
                    unreachable!("checked: this is a task")
                };
                let t = Rc::clone(t);
                if take(&mut self.tasks.own.cancels) {
                    return Ok(Some(builtins::option(None)));
                }
                if let Some(v) = &t.borrow().result {
                    return Ok(Some(match b {
                        Builtin::Wait => v.clone(),
                        _ => builtins::option(Some(v.clone())),
                    }));
                }
                if t.borrow().cancelled {
                    return panic(span, "this task was cancelled, so it has no result");
                }
                self.can_wait(span)?;
                let place = t.borrow().place;
                let mut cancels = false;
                let w = match b {
                    Builtin::Wait => self.tasks.wait(),
                    Builtin::WaitFor => {
                        let Value::Dur(nanos) = &self.stack[args + 1] else {
                            unreachable!("checked: this is a duration");
                        };
                        match time::to_wait(**nanos).filter(|_| !woken) {
                            Some(length) => {
                                self.write_before_wait(span)?;
                                self.tasks.sleep(end_of(length))
                            }
                            None => {
                                cancels = true;
                                self.tasks.wait()
                            }
                        }
                    }
                    _ => {
                        cancels = self.stop_requested(span)?;
                        let w = self.tasks.wait();
                        if !cancels {
                            self.write_before_wait(span)?;
                            self.tasks.own.until_signal = Some((w.turn, vec![]));
                        }
                        w
                    }
                };
                if cancels {
                    if self.cancel(place) {
                        return Ok(Some(builtins::option(None)));
                    }
                    self.tasks.own.cancels = true;
                }
                t.borrow_mut().waiting.push(w);
            }
            Builtin::WaitAll => {
                let Value::Int(group) = self.stack[args] else {
                    unreachable!("`NewTasks` made it")
                };
                let group = group as usize;
                debug_assert_eq!(group + 1, self.tasks.groups.len());
                if self.tasks.groups[group].running == 0 {
                    self.tasks.groups.pop();
                    return Ok(Some(Value::Unit));
                }
                self.can_wait(span)?;
                let w = self.tasks.wait();
                self.tasks.groups[group].waiting = Some(w);
            }
            Builtin::OnceAcquire => {
                let Value::Once(cell) = &self.stack[args] else {
                    unreachable!("checked: this is a `Once`")
                };
                let cell = Rc::clone(cell);
                let mut state = cell.borrow_mut();
                match &mut *state {
                    OnceCell::Ready(v) => return Ok(Some(builtins::option(Some(v.clone())))),
                    OnceCell::Empty => {
                        *state = OnceCell::Running {
                            owner: self.tasks.current,
                            waiting: vec![],
                        };
                        drop(state);
                        self.tasks.own.initializing.push(cell);
                        return Ok(Some(builtins::option(None)));
                    }
                    OnceCell::Running { owner, .. } => {
                        if *owner == self.tasks.current {
                            return panic(span, "a `once` initializer cannot read itself");
                        }
                        drop(state);
                        self.can_wait(span)?;
                        let w = self.tasks.wait();
                        if let OnceCell::Running { waiting, .. } = &mut *cell.borrow_mut() {
                            waiting.push(w);
                        }
                    }
                }
            }
            Builtin::HttpNext => {
                if let Some(r) = self.tasks.received.take() {
                    let request = r.map(|r| self.http_request(r));
                    return Ok(Some(builtins::option(request)));
                }
                self.can_wait(span)?;
                // What the program has printed should not wait for the next client.
                let _ = self.out.flush();
                self.tasks.listening = Some(self.tasks.wait());
            }
            Builtin::HttpLock => {
                let change = self.stack[args] == Value::Bool(true);
                if !woken {
                    let s = &mut self.tasks.state;
                    if !s.queue.is_empty() || s.writing || change && s.reading > 0 {
                        self.can_wait(span)?;
                        let w = self.tasks.wait();
                        self.tasks.state.queue.push_back((w, change));
                        return Ok(None);
                    }
                    if change {
                        s.writing = true;
                    } else {
                        s.reading += 1;
                    }
                }
                self.tasks.own.lock = Some(change);
                let s = &mut self.tasks.state;
                return Ok(Some(match change {
                    true => take(&mut s.value),
                    false => s.value.clone(),
                }));
            }
            Builtin::HttpSend => {
                let Value::Wide(nanos) = &self.stack[args + 1] else {
                    unreachable!("checked: this is a number of nanoseconds")
                };
                let nanos = **nanos;
                if let Some(mut p) = self.tasks.own.request.take() {
                    let outcome = p.outcome();
                    return Ok(Some(self.http_outcome(outcome, &self.stack[args..args + 8], p.last())));
                }
                let sent = match self.http_sent(&self.stack[args..args + 8], span)? {
                    Ok(sent) => sent,
                    Err(e) => return Ok(Some(e)),
                };
                let Some(length) = time::to_wait(nanos) else {
                    return Ok(Some(self.http_outcome(None, &self.stack[args..args + 8], sent.last())));
                };
                self.write_before_wait(span)?;
                self.hear();
                if self.client.is_none() {
                    let started = Client::start();
                    self.client = Some(started.or_else(|e| panic(span, format!("cannot send requests: {e}")))?);
                }
                let client = self.client.as_ref().expect("it was just started");
                let Value::Session(session) = &self.stack[args + 7] else {
                    unreachable!("checked: this is what a session holds")
                };
                let end = end_of(length);
                if self.inside > 0 {
                    let mut pending = client.send(session, sent, None);
                    let mut outcome = None;
                    bell::wait(Some(end), || {
                        outcome = pending.outcome();
                        outcome.is_some()
                    });
                    return Ok(Some(self.http_outcome(
                        outcome,
                        &self.stack[args..args + 8],
                        pending.last(),
                    )));
                }
                let w = self.tasks.sleep(end);
                self.tasks.own.request = Some(client.send(session, sent, Some(w)));
            }
            Builtin::Files(op) => {
                if let Some(mut p) = self.tasks.own.file.take() {
                    return Ok(Some(files::value(p.outcome())));
                }
                let direct = self.inside > 0 || self.alone();
                if !direct {
                    self.hear();
                }
                let args = &self.stack[args..];
                let mut job = Job {
                    op,
                    path: builtins::text(&args[0]).into(),
                    to: "".into(),
                    data: Cow::Borrowed(&[]),
                    overwrite: true,
                    mode: None,
                    ids: (None, None),
                };
                match op {
                    FileOp::Copy | FileOp::Move => job.to = builtins::text(&args[1]).into(),
                    FileOp::Write | FileOp::Append => {
                        job.data = match &args[1] {
                            Value::Bin(b) => Cow::Borrowed(&b[..]),
                            s => Cow::Borrowed(builtins::text(s).as_bytes()),
                        }
                    }
                    _ => {}
                }
                if let FileOp::Copy | FileOp::Move | FileOp::Write = op {
                    job.overwrite = args[2] == Value::Bool(true);
                }
                let mode = match op {
                    FileOp::Write => &args[3],
                    FileOp::MakeDir | FileOp::Chmod => &args[1],
                    _ => &Value::Unit,
                };
                if let Value::Int(mode) = mode {
                    // All others are `fs.DEFAULT_MODE`.
                    job.mode = u32::try_from(*mode).ok().filter(|m| *m <= 0o777);
                }
                if let (FileOp::Chown, [_, Value::Int(uid), Value::Int(gid), ..]) = (op, args) {
                    // The number that is left is `fs.SAME_ID`.
                    let id = |n: i64| u32::try_from(n).ok().filter(|n| *n != u32::MAX);
                    job.ids = (id(*uid), id(*gid));
                }
                if !direct {
                    let w = self.tasks.wait();
                    self.tasks.own.file = self.tasks.files.start(&job, w);
                }
                if self.tasks.own.file.is_none() {
                    return Ok(Some(files::value(files::run(&job))));
                }
            }
            Builtin::Account { group } => {
                let outcome = if let Some(mut p) = self.tasks.own.account.take() {
                    p.take()
                        .unwrap_or_else(|| Err("the look at the users was given up".into()))
                } else {
                    let who = match &self.stack[args] {
                        Value::Int(id) => Who::Id(*id),
                        name => Who::Name(builtins::text(name).into()),
                    };
                    let job = accounts::Job { group, who };
                    if self.inside == 0 && !self.alone() {
                        self.hear();
                        let w = self.tasks.wait();
                        let job = job.clone();
                        self.tasks.own.account = self.tasks.files.start_other(w, move || accounts::run(&job));
                        if self.tasks.own.account.is_some() {
                            return Ok(None);
                        }
                    }
                    accounts::run(&job)
                };
                return match outcome {
                    Ok(found) => Ok(Some(accounts::value(found))),
                    Err(e) => panic(span, e),
                };
            }
            _ => unreachable!("only these wait"),
        }
        Ok(None)
    }

    /// Whether there is no other task that could run while this one waits.
    fn alone(&self) -> bool {
        self.tasks.others.len() == self.tasks.free.len() + 1
    }

    /// Has the current task wait until the others that are ready had a turn, if there may be some.
    fn let_others_go(&mut self) -> bool {
        let t = &mut self.tasks;
        let none = t.ready.is_empty()
            && t.sleeping.is_empty()
            && t.reading.is_empty()
            && t.listening.is_none()
            && !t.files.busy();
        if self.inside > 0 || none {
            return false;
        }
        let w = t.wait();
        t.wake([w]);
        true
    }

    /// Writes what was printed, which should not wait too. If nobody reads it any more, a program that
    /// prints and sleeps in a loop would otherwise go on for long.
    fn write_before_wait(&mut self, span: Span) -> R<()> {
        self.out
            .flush()
            .or_else(|_| panic(span, "cannot write to standard output"))
    }

    /// Whether there was a signal to stop. From the first call on, a signal does not end the program by
    /// itself. In a test there is none, and it does.
    fn stop_requested(&mut self, span: Span) -> R<bool> {
        if self.in_test {
            return Ok(false);
        }
        Ok(self.listens(signals::listen_for_program(), span)?.stop_requested())
    }

    /// Notes that the program listens for signals, so that they wake its tasks.
    fn listens(&mut self, signals: std::io::Result<&'static Signals>, span: Span) -> R<&'static Signals> {
        let s = signals.or_else(|e| panic(span, format!("cannot listen for signals: {e}")))?;
        self.signals = Some(s);
        self.hear();
        Ok(s)
    }

    /// From now on, the tasks go on when the bell rings.
    fn hear(&mut self) {
        if self.tasks.news.is_none() {
            self.tasks.news = Some(bell().news());
        }
    }

    /// Refuses to wait for a task in a function that the interpreter has called itself, as the others
    /// could not go on before that returns.
    fn can_wait(&self, span: Span) -> R<()> {
        if self.inside > 0 {
            return panic(
                span,
                "a function that compares, orders or converts values cannot wait for a task",
            );
        }
        Ok(())
    }

    /// Stores `value` in a `Once` cell that the current task is initializing, and wakes waiters.
    pub(super) fn once_set(&mut self, cell: &Shared<RefCell<OnceCell>>, value: Value) {
        self.remove_initializing(cell);
        let waiting = match replace(&mut *cell.borrow_mut(), OnceCell::Ready(value)) {
            OnceCell::Running { waiting, .. } => waiting,
            _ => vec![],
        };
        self.tasks.wake(waiting);
    }

    /// Resets a `Once` cell that the current task failed to initialize, and wakes waiters to retry.
    pub(super) fn once_abort(&mut self, cell: &Shared<RefCell<OnceCell>>) {
        self.remove_initializing(cell);
        let waiting = match replace(&mut *cell.borrow_mut(), OnceCell::Empty) {
            OnceCell::Running { waiting, .. } => waiting,
            _ => vec![],
        };
        self.tasks.wake(waiting);
    }

    /// Aborts any `Once` cells that the current task started initializing from index `from` on.
    pub(super) fn abort_onces(&mut self, from: usize) {
        let cells: Vec<_> = self.tasks.own.initializing.drain(from..).collect();
        self.abort_cells(self.tasks.current, cells);
    }

    fn abort_cells(&mut self, owner: usize, cells: Vec<Shared<RefCell<OnceCell>>>) {
        for cell in cells {
            let waiting = match &mut *cell.borrow_mut() {
                OnceCell::Running { owner: o, waiting } if *o == owner => take(waiting),
                _ => continue,
            };
            *cell.borrow_mut() = OnceCell::Empty;
            self.tasks.wake(waiting);
        }
    }

    fn remove_initializing(&mut self, cell: &Shared<RefCell<OnceCell>>) {
        if let Some(i) = self.tasks.own.initializing.iter().rposition(|c| Rc::ptr_eq(c, cell)) {
            self.tasks.own.initializing.remove(i);
        }
    }

    // ---- requests ----

    /// The current task has started the server, which ends with it.
    pub fn serve_here(&mut self) {
        self.tasks.serving = Some(self.tasks.current);
    }

    /// The struct for a request. The next task that starts gets to answer it.
    fn http_request(&mut self, r: Received) -> Value {
        let (request, answer) = self.request_value(r);
        self.tasks.answer = Some(answer);
        request
    }

    /// Where the answer to the current task's request goes.
    pub fn take_answer(&mut self) -> Option<oneshot::Sender<Answer>> {
        self.tasks.own.answer.take()
    }

    pub fn share_state(&mut self, value: &Value) {
        self.tasks.state = State {
            value: value.clone(),
            ..State::default()
        };
    }

    pub fn unshare_state(&mut self) -> Value {
        take(&mut self.tasks.state).value
    }

    /// Gives back the state, if the current task has it.
    pub fn unlock_state(&mut self, value: &Value) {
        let s = &mut self.tasks.state;
        match self.tasks.own.lock.take() {
            Some(true) => {
                s.value = value.clone();
                s.writing = false;
            }
            Some(false) => s.reading -= 1,
            None => return,
        }
        self.tasks.pass_on_state();
    }
}

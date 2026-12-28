//! Tasks, which `spawn` starts.
//!
//! They all run on one thread. One runs until it has to wait for something, and then the next one
//! that is ready goes on. So whatever is not running stands at an operation that waits, see
//! `Builtin::waits`, which runs again when the task goes on. The task that runs has its stack in
//! `Vm`, and those of the others are kept in `Tasks::others`.
//!
//! A task belongs to the code that started it, which waits for it before it ends. An error that a
//! task does not handle goes on in the task it belongs to, at the operation that waits there. Tasks
//! of code that an error has stopped are dropped.

use super::*;
use crate::server::Received;
use crate::signals;
use crate::time;
use crate::value::{Task, Waiter};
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
    /// The turn in which a signal to stop wakes it too, or one of these others.
    until_signal: Option<(u64, Vec<usize>)>,
    /// The one of the others that has woken it, which nothing else gets.
    signal: Option<usize>,
    /// Whether it has the state of the routes, and if so, whether it can change it.
    lock: Option<bool>,
    /// Where the answer to the request goes that it was started for.
    answer: Option<oneshot::Sender<Answer>>,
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
    /// Changes at each signal. Set together with `Vm::signals`.
    news: Option<watch::Receiver<()>>,
    /// The one that waits for requests, and what it gets, which is nothing if there will be no more.
    listening: Option<Waiter>,
    received: Option<Option<Received>>,
    /// Where the answer to the last request goes, until a task is started for it.
    answer: Option<oneshot::Sender<Answer>>,
    state: State,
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
        let s = &mut self.state;
        while let Some((w, change)) = s
            .queue
            .pop_front_if(|(_, change)| !s.writing && !(*change && s.reading > 0))
        {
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
            match self.exec() {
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
                self.wake_for_signals();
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

    /// Wakes those that wait for a signal that has arrived, in the order in which they started to wait.
    /// One to stop wakes all of them, and any other only the first that waits for it.
    fn wake_for_signals(&mut self) {
        let signals = self.signals.expect("it is set together with `news`");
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
        // Those that a signal wakes are among the ones that sleep.
        let news = &self.tasks.news;
        if self.tasks.listening.is_some() {
            let server = self.server.as_mut().expect("it was started");
            if let Some(r) = server.next(end, news.clone()) {
                self.receive(r);
            }
        } else {
            // A task only waits for others that it has started or that are older, so they never all
            // wait for each other.
            let end = end.expect("some task sleeps");
            match news {
                Some(news) => signals::wait(end, || news.has_changed().unwrap_or(false)),
                None => std::thread::sleep(end.saturating_duration_since(Instant::now())),
            }
        }
    }

    // ---- the life of a task ----

    /// Starts to run code that can have tasks, and gives its variable.
    pub fn new_tasks(&mut self) -> Value {
        self.tasks.groups.push(Group::default());
        Value::Int(IntTy::I64, self.tasks.groups.len() as i64 - 1)
    }

    /// Makes a task that runs `code` once the current one waits.
    pub fn spawn(&mut self, group: &Value, code: &Value, span: Span) -> R<Value> {
        let (Value::Int(_, group), Value::Fn(f)) = (group, code) else {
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
        let shared = share(RefCell::new(Task::default()));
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
        let owner = self.tasks.others[owner].as_mut().expect("it waits for this one");
        let group = &mut owner.groups[group];
        group.running -= 1;
        if group.running == 0 {
            let waiting = group.waiting.take();
            self.tasks.wake(waiting);
        }
        self.tasks.free.push(self.tasks.current);
        if self.stack.len() > MAX_SPARE_SIZE {
            self.stack = vec![];
        }
    }

    /// An error has stopped the current task. It goes on where the error is handled, there or in the
    /// tasks that it belongs to. Otherwise the program stops.
    fn stop_task(&mut self, mut p: Fail) -> R<()> {
        loop {
            match self.unwind(p, 0) {
                Ok(()) => return Ok(()),
                Err(e) => p = e,
            }
            let Some((owner, group)) = take(&mut self.tasks.own).owner else {
                return Err(p);
            };
            // Unlike after a result, its registers may still have values.
            self.stack.clear();
            self.lent.clear();
            self.tasks.free.push(self.tasks.current);
            self.go_on(owner);
            // It no longer waits for what it did.
            self.tasks.groups.iter_mut().for_each(|g| g.waiting = None);
            self.tasks.groups[group].running -= 1;
        }
    }

    /// Drops the groups of the current task from number `from` on, whose code an error has stopped, and
    /// the tasks in them.
    pub(super) fn drop_tasks(&mut self, from: usize) {
        let left = self.tasks.groups.drain(from..).any(|g| g.running > 0);
        if !left {
            return;
        }
        let current = self.tasks.current;
        let mut dropped = vec![false; self.tasks.others.len()];
        loop {
            let mut more = false;
            for (i, t) in self.tasks.others.iter_mut().enumerate() {
                let owner = t.as_ref().and_then(|t| t.own.owner);
                if owner.is_some_and(|(task, group)| task == current && group >= from || dropped[task]) {
                    *t = None;
                    self.tasks.free.push(i);
                    (dropped[i], more) = (true, true);
                }
            }
            if !more {
                return;
            }
        }
    }

    // ---- what waits ----

    /// Runs a built-in function that may have to wait, with its arguments in the registers from `args`
    /// on. Gives nothing if it does. Then it must run again when the task goes on.
    #[inline(never)]
    pub(super) fn wait(&mut self, b: Builtin, args: usize, span: Span) -> R<Option<Value>> {
        let woken = take(&mut self.tasks.own.woken);
        match b {
            Builtin::Sleep => {
                let Value::Wide(_, nanos) = &self.stack[args] else {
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
                let Value::Wide(_, nanos) = &self.stack[args] else {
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
                        Some(s) => signals::wait(end, || s.stop_requested()),
                        None => std::thread::sleep(length),
                    }
                    return Ok(Some(Value::Bool(self.stop_requested(span)?)));
                }
                let w = self.tasks.sleep(end);
                self.tasks.own.until_signal = Some((w.turn, vec![]));
            }
            Builtin::NextSignal => {
                let (Value::Arr(wanted), Value::Wide(_, nanos)) = (&self.stack[args], &self.stack[args + 1]) else {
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
                    signals::wait(end, || {
                        found = signals.and_then(|s| s.take(&places));
                        found.is_some() || stop()
                    });
                    return result(found);
                }
                let w = self.tasks.sleep(end);
                self.tasks.own.until_signal = Some((w.turn, places));
            }
            Builtin::Wait => {
                let Value::Task(t) = &self.stack[args] else {
                    unreachable!("checked: this is a task")
                };
                let mut t = t.borrow_mut();
                if let Some(v) = &t.result {
                    return Ok(Some(v.clone()));
                }
                self.can_wait(span)?;
                t.waiting.push(self.tasks.wait());
            }
            Builtin::WaitAll => {
                let Value::Int(_, group) = self.stack[args] else {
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
                let w = self.tasks.wait();
                let s = &mut self.tasks.state;
                if !woken {
                    // It may get it at once.
                    s.queue.push_back((w, change));
                    if s.queue.len() > 1 || s.writing || change && s.reading > 0 {
                        return Ok(None);
                    }
                    s.queue.clear();
                    if change {
                        s.writing = true;
                    } else {
                        s.reading += 1;
                    }
                }
                self.tasks.own.lock = Some(change);
                return Ok(Some(match change {
                    true => take(&mut s.value),
                    false => s.value.clone(),
                }));
            }
            _ => unreachable!("only these wait"),
        }
        Ok(None)
    }

    /// Has the current task wait until the others that are ready had a turn, if there may be some.
    fn let_others_go(&mut self) -> bool {
        let t = &mut self.tasks;
        if self.inside > 0 || t.ready.is_empty() && t.sleeping.is_empty() && t.listening.is_none() {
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
        if self.signals.is_none() {
            self.signals = Some(s);
            self.tasks.news = Some(s.news());
        }
        Ok(s)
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

    // ---- requests ----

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

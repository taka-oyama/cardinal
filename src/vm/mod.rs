//! Runs bytecode.
//!
//! All running functions keep their registers on one stack, each above those of
//! its caller. The arguments of a call are the first registers of the callee.
//!
//! A `&@` argument is moved into the callee's registers for the call and moved
//! back afterwards. Nothing else can see the value in between, so this behaves
//! like a reference, and the value stays unshared and can be changed in place.
//!
//! The main loop reads registers through a pointer without checks. This relies
//! on two things: the compiler only names registers below `Code::regs`, and
//! `Vm::reserve` makes room for that many before a function starts.

pub mod builtins;
pub mod bytecode;
pub mod compile;
pub mod deep;
mod eq;
pub mod hash;
pub mod heap;
pub mod inline;
pub mod ir;
mod places;
pub mod scopes;
mod tasks;
pub mod types;
pub mod value;
pub use places::index;
use places::*;

use crate::ast::BinOp;
use crate::bytecode::*;
use crate::client::Client;
use crate::deep::{Shared, share};
use crate::ir::{Builtin, FileOp, Pat, Program};
use crate::reflect::KnownField;
use crate::regex;
use crate::server::{Answer, Server};
use crate::signals::Signals;
use crate::source::{Diag, Sources, Span};
use crate::types::*;
use crate::uuid;
use crate::value::{Equality, FnVal, InFull, Iter, OrdMap, Range, Seq, Value};
use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::mem::{replace, take};
use std::rc::Rc;
use std::slice::from_ref;
use std::time::Instant;
use tasks::Tasks;
use tokio::sync::oneshot;
use unicode_segmentation::UnicodeSegmentation;

/// The size of the thread's stack. Deeply nested code and values need it, and calls of `order` inside others. Other calls do not.
pub const STACK_SIZE: usize = 256 << 20;
/// How many registers and calls there can be at once.
const MAX_REGISTERS: usize = 16 << 20;
const MAX_CALLS: usize = 1 << 20;

/// An error that stops the program.
#[derive(Debug)]
pub struct Panic {
    pub span: Span,
    pub msg: String,
    /// More about what happened, a line each.
    pub notes: Vec<String>,
    /// Call frames when stack traces are enabled.
    pub trace: Vec<String>,
    /// Whether this is no error, but ends a task that was cancelled.
    cancels: bool,
    /// Whether the current call level's frames have already been captured.
    traced: bool,
    /// The caller's span when a nested `run_at` call returns an error.
    resume_span: Option<Span>,
}

impl Panic {
    fn new(span: Span, msg: impl Into<String>) -> Self {
        Panic {
            span,
            msg: msg.into(),
            notes: vec![],
            trace: vec![],
            cancels: false,
            traced: false,
            resume_span: None,
        }
    }

    /// What goes on if another one came while code ran because of this one. `what` tells which code that was.
    fn and(mut self: Fail, mut later: Fail, what: &str, sources: &Sources) -> Fail {
        if self.cancels {
            return later;
        }
        if !later.cancels {
            let place = sources.line(later.span);
            self.notes
                .push(format!("{what} stopped too, at {place}: {}", later.msg));
            self.notes.append(&mut later.notes);
        }
        self
    }

    pub fn diag(self) -> Diag {
        let mut d = Diag::new(self.span, self.msg);
        d.notes = self.notes;
        d.trace = self.trace;
        d
    }
}

pub type Fail = Box<Panic>;
type R<T> = Result<T, Fail>;

#[cold]
pub fn panic<T>(span: Span, msg: impl Into<String>) -> R<T> {
    Err(Box::new(Panic::new(span, msg)))
}

/// The exit codes that a program can end with on its own, as in `src/std/proc.card`.
pub const EXIT_OK: u8 = 0;
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_PANIC: u8 = 101;

/// When the interpreter started, by both clocks.
#[derive(Clone, Copy)]
pub struct Start {
    /// In nanoseconds since 1970.
    pub time: i128,
    /// It never goes back.
    pub clock: Instant,
}

impl Start {
    pub fn now() -> Self {
        Start {
            time: crate::time::now(),
            clock: Instant::now(),
        }
    }
}

/// What a program can ask about how it was started.
#[derive(Clone, Copy)]
pub struct Launch<'a> {
    /// Its file, as an absolute path.
    pub path: &'a std::path::Path,
    /// There are none if it is a test.
    pub args: Option<&'a [OsString]>,
    pub start: Start,
    /// Whether to attach a stack trace to runtime errors.
    pub stacktrace: bool,
}

/// Runs `main`. Gives its exit code, and the error to show if it stopped with one or `main` returned an `err`.
pub fn run(module: &Module, launch: Launch, sources: &Sources, out: &mut dyn Write) -> (u8, Option<Panic>) {
    let (main, span) = module.main.as_ref().expect("checked: there is a `main` to run");
    let v = match start(module, main, launch, sources, out) {
        Ok(v) => v,
        Err(p) => return (EXIT_PANIC, Some(*p)),
    };
    let v = match &v {
        Value::Enum(RESULT, variant, Some(e)) if *variant as u32 == ERR => {
            let msg = format!("main returned err({})", shown(module.prog, &e[0]));
            return (EXIT_FAILURE, Some(Panic::new(*span, msg)));
        }
        Value::Enum(RESULT, _, Some(held)) => &held[0],
        v => v,
    };
    match v {
        Value::Int(code) => match u8::try_from(*code) {
            Ok(code) => (code, None),
            Err(_) => {
                let msg = format!("{code} is not an exit code, which is from 0 to 255");
                (EXIT_PANIC, Some(Panic::new(*span, msg)))
            }
        },
        _ => (EXIT_OK, None),
    }
}

/// Runs the call of one test. It shares nothing with the others.
pub fn run_test(
    module: &Module,
    call: &Code,
    launch: Launch,
    sources: &Sources,
    out: &mut dyn Write,
) -> Result<(), Panic> {
    start(module, call, launch, sources, out).map(|_| ()).map_err(|p| *p)
}

/// Runs code that nothing has called.
fn start(module: &Module, code: &Code, launch: Launch, sources: &Sources, out: &mut dyn Write) -> R<Value> {
    deep::start();
    let mut vm = Vm {
        module,
        prog: module.prog,
        launch,
        in_test: launch.args.is_none(),
        out,
        in_terminal: std::io::stdout().is_terminal(),
        stack: vec![],
        frames: vec![],
        consts: vec![],
        handlers: vec![],
        lent: vec![],
        impls: [None; IMPLS],
        uuids: uuid::V7::default(),
        regexes: regex::Cache::default(),
        known_types: vec![None; module.prog.types.len()],
        known_fields: vec![],
        no_items: Value::arr(vec![]),
        text: String::new(),
        sources,
        last_error: None,
        server: None,
        client: None,
        signals: None,
        tasks: Tasks::new(),
        inside: 0,
    };
    for c in &module.consts {
        let v = vm.run(c)?;
        vm.consts.push(v);
    }
    vm.run(code)
}

/// A function that is running, or waits for one that it called.
struct Frame<'m> {
    code: &'m Code<'m>,
    /// The next operation. Only kept up to date while the function waits.
    pc: usize,
    base: usize,
    /// The caller's register for the result.
    dst: Reg,
    /// How many of its first registers the caller still needs.
    keep: u8,
    link: Link,
}

enum Link {
    None,
    /// A call that the virtual machine makes itself.
    Own,
    /// A closure that has variables of others, which it must give back.
    Closure(Shared<FnVal>),
    /// A function that uses `yield`. The loop it feeds is the caller.
    Seq(Shared<RefCell<Iter>>),
}

/// What an error in some code meets.
struct Handler {
    handles: Handles,
    /// How many functions were running.
    frames: usize,
    /// How many loops had taken what they change.
    lent: usize,
    /// How many groups of tasks there were.
    tasks: usize,
    /// How many `Once` cells this task was initializing.
    initializing: usize,
    /// Where to go on.
    to: usize,
}

enum Handles {
    /// The error ends here, in a test or a server.
    Catch {
        /// The registers of all functions. Code that stops half way leaves gaps where it had taken values out.
        /// There is none if those are filled instead, which keeps what the code had changed.
        stack: Option<Vec<Value>>,
        dst: Reg,
        text: Value,
    },
    /// The code of a `defer` still has to run, with the registers from `top` on.
    Defer { top: Reg },
    /// It runs, and then this error goes on, if there is one.
    Deferred(Option<Fail>),
}

/// How far an error has got.
enum Unwound {
    Handled,
    /// The task must wait until others have ended that it has started. Then the error goes on.
    Waits(Fail),
    /// Nothing handles it.
    Left(Fail),
}

impl Handler {
    fn runs_deferred(&self) -> bool {
        matches!(self.handles, Handles::Deferred(_))
    }
}

/// A loop that has taken what it changes from a place, in the function number `frame`.
struct Lent {
    frame: usize,
    at: Reg,
    var: Reg,
    path: u32,
}

impl<'m> Frame<'m> {
    /// For a function that no code of the program has called.
    fn first(code: &'m Code<'m>, base: usize) -> Self {
        Frame {
            code,
            pc: 0,
            base,
            dst: 0,
            keep: 0,
            link: Link::Own,
        }
    }
}

const IMPLS: usize = 64;

pub struct Vm<'m> {
    module: &'m Module<'m>,
    pub prog: &'m Program,
    /// How the program was started.
    pub launch: Launch<'m>,
    in_test: bool,
    pub out: &'m mut dyn Write,
    /// Whether someone may be watching the output, so that it should not wait.
    pub in_terminal: bool,
    pub(crate) stack: Vec<Value>,
    frames: Vec<Frame<'m>>,
    pub consts: Vec<Value>,
    handlers: Vec<Handler>,
    lent: Vec<Lent>,
    /// The implementations of traits that were used last.
    impls: [Option<(u32, Head, &'m [u32])>; IMPLS],
    pub uuids: uuid::V7,
    /// Bounded cache for dynamic `regex.new(...)` calls.
    pub regexes: regex::Cache,
    /// What `Type.of` has given, by its place in the types of the program.
    pub known_types: Vec<Option<Value>>,
    /// The fields in it. A `Type.Field` holds its place here.
    pub known_fields: Vec<KnownField>,
    /// An `arr` without items, for all fields without attributes.
    pub no_items: Value,
    /// Where `Format` makes its text.
    text: String,
    pub sources: &'m Sources,
    /// The error that a `Handler` handled last.
    pub last_error: Option<Fail>,
    /// What `http.serve` started.
    pub server: Option<Server>,
    /// Sends requests, from the first one on.
    pub client: Option<Client>,
    /// Set once the program has called `proc.stop_requested?` or `proc.next_signal`, but not in a test.
    signals: Option<&'static Signals>,
    tasks: Tasks<'m>,
    /// How many functions run that the interpreter has called itself, each inside the one before.
    inside: usize,
}

/// The value as an error shows it.
pub fn shown(prog: &Program, v: &Value) -> String {
    let mut s = String::new();
    v.show(prog, false, &mut s);
    if deep::stopped() {
        return "(nested too deeply to show)".into();
    }
    s
}

// ---- registers ----

/// Copies a value. The usual ones are just bits.
#[inline(always)]
fn copy(v: &Value) -> Value {
    v.clone()
}

/// Overwrites a register.
///
/// # Safety
/// `r` must point to a register of the running function, or one it has room for.
#[inline(always)]
unsafe fn put(r: *mut Value, v: Value) {
    // SAFETY: the caller guarantees that `r` points to a value.
    unsafe {
        if (*r).is_plain() {
            r.write(v);
        } else {
            *r = v;
        }
    }
}

/// Drops any heap value in a register without touching plain ones.
///
/// # Safety
/// `r` must point to a register of the running function, or one it has room for.
#[inline(always)]
unsafe fn clear(r: *mut Value) {
    // SAFETY: the caller guarantees that `r` points to a value.
    unsafe {
        if !(*r).is_plain() {
            *r = Value::Unit;
        }
    }
}

/// Divides by numbers of 32 bits if possible, which is much faster on many machines.
macro_rules! divide {
    ($x:expr, $y:expr, $op:tt, $checked:ident) => {
        if ($x | $y) as u64 >> 32 == 0 && $y != 0 {
            Some(($x as u32 $op $y as u32) as i64)
        } else {
            $x.$checked($y)
        }
    };
}

impl<'m> Vm<'m> {
    pub fn show(&self, v: &Value) -> String {
        shown(self.prog, v)
    }

    /// Runs code inside of a function, with registers that start at `base` and are ready.
    fn run_at(&mut self, code: &'m Code<'m>, base: usize) -> R<Value> {
        let outer = self.frames.len();
        self.frames.push(Frame::first(code, base));
        self.inside += 1;
        let result = loop {
            match self.exec() {
                Ok(v) => break Ok(v.expect("nothing waits in here")),
                Err(p) => match self.unwind(p, outer) {
                    Unwound::Handled => {}
                    Unwound::Waits(_) => unreachable!("the tasks that start in here never run"),
                    Unwound::Left(p) => break Err(p),
                },
            }
        };
        self.inside -= 1;
        result
    }

    /// Makes room for registers up to `end`. This may move all of them.
    #[inline(always)]
    fn reserve(&mut self, end: usize, span: Span) -> R<()> {
        if end > self.stack.len() || self.frames.len() >= MAX_CALLS {
            return self.grow(end, span);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, end: usize, span: Span) -> R<()> {
        if end > MAX_REGISTERS || self.frames.len() >= MAX_CALLS {
            return panic(span, "stack overflow: calls are nested too deeply");
        }
        self.stack.resize_with((2 * end).max(256), Value::default);
        Ok(())
    }

    /// The same for a call, which has taken its arguments by now.
    #[cold]
    #[inline(never)]
    fn grow_for_call(&mut self, end: usize, code: &Code, base: usize, pc: usize) -> R<()> {
        let grown = self.grow(end, code.spans[pc - 1]);
        if grown.is_err() {
            self.give_back(code, base, pc);
        }
        grown
    }

    /// Records the user call stack on `p` before unwinding pops or redirects frames.
    #[cold]
    #[inline(never)]
    fn capture_trace(&self, p: &mut Panic, outer: usize) {
        if p.cancels || self.frames.len() <= outer {
            return;
        }
        let first_span = if let Some(span) = p.resume_span.take() {
            span
        } else if p.traced {
            return;
        } else {
            p.traced = true;
            p.span
        };
        let mut collapsed: Vec<(&str, Span, usize)> = Vec::new();
        let top = self.frames.len() - 1;
        for i in (outer..=top).rev() {
            let frame = &self.frames[i];
            let span = if i == top {
                first_span
            } else if frame.pc > 0 {
                frame.code.spans[frame.pc - 1]
            } else {
                continue;
            };
            let Some(name) = frame.code.name else {
                continue;
            };
            if span.start < self.prog.user_start {
                continue;
            }
            if let Some(last) = collapsed.last_mut()
                && last.0 == name
                && last.1 == span
            {
                last.2 += 1;
            } else {
                collapsed.push((name, span, 1));
            }
        }
        const MAX_HEAD: usize = 40;
        const MAX_TAIL: usize = 10;
        let push_entry = |trace: &mut Vec<String>, name: &str, span: Span, count: usize| {
            let place = self.sources.line(span);
            trace.push(format!("at {name} ({place})"));
            if count > 1 {
                trace.push(format!("... repeated {} more times", count - 1));
            }
        };
        if collapsed.len() <= MAX_HEAD + MAX_TAIL {
            for (name, span, count) in collapsed {
                push_entry(&mut p.trace, name, span, count);
            }
        } else {
            for &(name, span, count) in &collapsed[..MAX_HEAD] {
                push_entry(&mut p.trace, name, span, count);
            }
            let omitted: usize = collapsed[MAX_HEAD..collapsed.len() - MAX_TAIL]
                .iter()
                .map(|&(_, _, c)| c)
                .sum();
            p.trace.push(format!("... ({omitted} more frames omitted)"));
            for &(name, span, count) in &collapsed[collapsed.len() - MAX_TAIL..] {
                push_entry(&mut p.trace, name, span, count);
            }
        }
    }

    /// Leaves functions until one can handle the error, or only `outer` ones are left. If this has to wait for other
    /// tasks, it goes on with the same error once they have ended.
    #[cold]
    fn unwind(&mut self, mut p: Fail, outer: usize) -> Unwound {
        if self.launch.stacktrace {
            self.capture_trace(&mut p, outer);
        }
        let cancelled = self.tasks.cancelled();
        // Whether what the code had changed must get back to where it was taken from.
        let keeps = match self.handlers.last() {
            Some(h) => cancelled || !matches!(h.handles, Handles::Catch { stack: Some(_), .. }),
            None => false,
        };
        loop {
            if self.frames.len() == outer {
                if outer == 0 && !self.stop_tasks(0) {
                    return Unwound::Waits(p);
                }
                return Unwound::Left(p);
            }
            if let Some(h) = self.handlers.pop_if(|h| h.frames == self.frames.len()) {
                if !self.stop_tasks(h.tasks) {
                    self.handlers.push(h);
                    return Unwound::Waits(p);
                }
                if keeps {
                    self.end_loops(h.lent);
                }
                self.abort_onces(h.initializing);
                let skips = cancelled && !self.runs_deferred();
                let f = self.frames.last_mut().expect("the function with the handler runs");
                match h.handles {
                    Handles::Deferred(None) => continue,
                    Handles::Deferred(Some(first)) => {
                        p = first.and(p, "the code of a `defer`", self.sources);
                        continue;
                    }
                    Handles::Defer { top } => {
                        f.pc = h.to;
                        // What is left of the code would otherwise share values with the program.
                        let temps = f.base + top as usize..f.base + f.code.regs;
                        self.stack[temps].fill_with(Value::default);
                        let handles = Handles::Deferred(Some(p));
                        self.handlers.push(Handler { handles, ..h });
                        return Unwound::Handled;
                    }
                    // Nothing keeps a cancelled task from ending, except the code of a `defer`.
                    Handles::Catch { .. } if skips => continue,
                    Handles::Catch { stack, dst, text } => {
                        f.pc = h.to;
                        let at = f.base + dst as usize;
                        if let Some(stack) = stack {
                            let size = self.stack.len();
                            self.stack = stack;
                            self.stack.resize_with(size, Value::default);
                            self.lent.truncate(h.lent);
                        } else {
                            self.stack[at + 2..f.base + f.code.regs].fill_with(Value::default);
                        }
                        let notes = match &text {
                            t if t.text().is_some_and(|t| t != p.msg) => vec![
                                format!("expected message: {}", self.show(&text)),
                                format!("found message:    {}", self.show(&Value::str(p.msg.as_str()))),
                            ],
                            _ => vec![],
                        };
                        self.stack[at] = Value::Bool(notes.is_empty());
                        self.stack[at + 1] = Value::arr(notes.into_iter().map(Value::str).collect());
                        self.last_error = Some(p);
                        return Unwound::Handled;
                    }
                }
            }
            if keeps {
                self.end_loops(0);
            }
            let left = self.frames.pop().expect("a function runs");
            if keeps {
                if let Link::Closure(_) = left.link {
                    self.unlink(&left);
                }
                if let Link::Closure(_) | Link::None = left.link {
                    let caller = self.frames.last().expect("something called it");
                    let (code, base, pc) = (caller.code, caller.base, caller.pc);
                    self.give_back(code, base, pc);
                }
                self.stack[left.base..left.base + left.code.regs].fill_with(Value::default);
            }
            // Blame the caller, not the prelude's own source.
            if self.frames.len() > outer && p.span.start < self.prog.user_start {
                let caller = self.frames.last().expect("there are more than the outer ones");
                p.span = caller.code.spans[caller.pc - 1];
            }
        }
    }

    /// Notes where an error in the code that follows goes on.
    fn handle(&mut self, handles: Handles, to: u32) {
        self.handlers.push(Handler {
            handles,
            frames: self.frames.len(),
            lent: self.lent.len(),
            tasks: self.tasks.groups(),
            initializing: self.tasks.initializing(),
            to: to as usize,
        });
    }

    #[inline(never)]
    fn handle_step(&mut self, step: HandleStep, top: Reg, to: u32) -> R<()> {
        match step {
            HandleStep::Defer => self.handle(Handles::Defer { top }, to),
            HandleStep::RunDeferred => {
                let h = self.handlers.last_mut().expect("noted at the `defer`");
                h.handles = Handles::Deferred(None);
            }
            HandleStep::Uncatch => {
                self.handlers.pop();
            }
            HandleStep::EndDeferred => {
                let h = self.handlers.pop().expect("noted when its code began");
                if let Handles::Deferred(Some(p)) = h.handles {
                    return Err(p);
                }
                if self.tasks.cancelled() && !self.runs_deferred() {
                    return Err(tasks::cancels());
                }
            }
        }
        Ok(())
    }

    /// Whether the current task runs the code of a `defer`.
    fn runs_deferred(&self) -> bool {
        self.handlers.iter().any(Handler::runs_deferred)
    }

    /// Puts back what a call has taken, when the function stopped with an error. `pc` is the
    /// operation after the call.
    #[cold]
    fn give_back(&mut self, code: &Code, base: usize, pc: usize) {
        let Ok(i) = code.lent.binary_search_by_key(&pc, |(at, _)| *at) else {
            return;
        };
        for (r, path) in &code.lent[i].1 {
            let v = take(&mut self.stack[base + *r as usize]);
            self.assign(base, path, v).expect("it was there before the call");
        }
    }

    #[inline(never)]
    fn lend(&mut self, at: Reg, var: Reg, path: u32) {
        let frame = self.frames.len();
        self.lent.push(Lent { frame, at, var, path });
    }

    #[inline(never)]
    fn unlend(&mut self) {
        self.lent.pop();
    }

    /// Does the same for the loops of the innermost function, which has stopped in them.
    fn end_loops(&mut self, from: usize) {
        let frame = self.frames.len();
        while self.lent.len() > from
            && let Some(l) = self.lent.pop_if(|l| l.frame == frame)
        {
            let f = self.frames.last().expect("a function runs");
            let (code, base) = (f.code, f.base);
            let item = take(&mut self.stack[base + l.var as usize]);
            let at = base + l.at as usize;
            let Value::Int(i) = self.stack[at + 1] else {
                unreachable!("this is the position of the loop")
            };
            let mut over = take(&mut self.stack[at]);
            put_item(&mut over, i as usize, item);
            let path = &code.paths[l.path as usize];
            self.assign(base, path, over).expect("it was there before the loop");
        }
    }

    /// Runs until the function returns that `run_at` or `run` started. Gives nothing if the task has to wait
    /// before that. Then this can go on once it is ready.
    fn exec(&mut self) -> R<Option<Value>> {
        let module = self.module;
        let mut code: &'m Code<'m>;
        // The next operation.
        let mut ip: *const Op;
        let mut base: usize;
        let mut regs: *mut Value;

        macro_rules! op_at {
            ($n:expr) => {{
                debug_assert!(($n as usize) < code.ops.len());
                // SAFETY: the compiler keeps jumps inside the code.
                #[allow(unused_unsafe)]
                unsafe {
                    code.ops.as_ptr().add($n as usize)
                }
            }};
        }
        /// The number of the next operation.
        macro_rules! pc {
            () => {
                // SAFETY: `ip` always points into this code.
                unsafe { ip.offset_from_unsigned(code.ops.as_ptr()) }
            };
        }
        /// Goes on with the innermost function.
        macro_rules! resume {
            () => {{
                let f = self.frames.last().expect("a function runs");
                code = f.code;
                ip = op_at!(f.pc);
                base = f.base;
                // SAFETY: `reserve` made room for the registers of this function.
                regs = unsafe { self.stack.as_mut_ptr().add(base) };
            }};
        }
        /// Starts a function, whose registers must be ready.
        macro_rules! enter {
            ($code:expr, $base:expr, $pc:expr, $dst:expr, $keep:expr, $link:expr) => {{
                code = $code;
                base = $base;
                ip = op_at!($pc);
                // SAFETY: `reserve` was called for it.
                regs = unsafe { self.stack.as_mut_ptr().add(base) };
                self.frames.push(Frame {
                    code,
                    pc: 0,
                    base,
                    dst: $dst,
                    keep: $keep,
                    link: $link,
                });
            }};
        }
        /// Finds the registers again after code of the program ran, which may have moved them.
        macro_rules! refresh {
            () => {
                // SAFETY: there still are as many registers as `reserve` made.
                regs = unsafe { self.stack.as_mut_ptr().add(base) }
            };
        }
        /// Makes room for the registers of a function. This may move all of them, so what was read
        /// with `get` before must not be used after it.
        macro_rules! reserve {
            ($end:expr) => {
                if $end > self.stack.len() || self.frames.len() >= MAX_CALLS {
                    self.grow_for_call($end, code, base, pc!())?;
                }
            };
        }
        /// Remembers where to go on after a call.
        macro_rules! wait {
            () => {
                self.frames.last_mut().expect("a function runs").pc = pc!()
            };
        }
        macro_rules! at {
            ($r:expr) => {{
                debug_assert!(($r as usize) < code.regs);
                // SAFETY: the compiler only names registers that the function has.
                #[allow(unused_unsafe)]
                unsafe {
                    regs.add($r as usize)
                }
            }};
        }
        macro_rules! get {
            ($r:expr) => {{
                let r = at!($r);
                // SAFETY: registers always hold a value.
                unsafe { &*r }
            }};
        }
        macro_rules! set {
            ($r:expr, $v:expr) => {{
                let v = $v;
                let r = at!($r);
                // SAFETY: as in `at`.
                unsafe { put(r, v) }
            }};
        }
        macro_rules! take {
            ($r:expr) => {{
                let r = at!($r);
                // SAFETY: as in `at`. Nothing else refers to the register now.
                unsafe { r.replace(Value::Unit) }
            }};
        }
        /// Moves a temporary out, and copies a variable.
        macro_rules! grab {
            ($r:expr) => {
                if $r >= code.slots {
                    take!($r)
                } else {
                    copy(get!($r))
                }
            };
        }
        macro_rules! clear {
            ($r:expr) => {{
                let r = at!($r);
                // SAFETY: as in `at`.
                unsafe { clear(r) }
            }};
        }
        /// Empties a register that was read, unless it is a variable.
        macro_rules! done {
            ($r:expr) => {
                if $r >= code.slots {
                    clear!($r);
                }
            };
        }
        /// Registers next to each other.
        macro_rules! window {
            ($first:expr, $count:expr) => {{
                debug_assert!($first as usize + $count as usize <= code.regs);
                // SAFETY: as in `at`. Nothing else refers to these registers now.
                unsafe { std::slice::from_raw_parts_mut(regs.add($first as usize), $count as usize) }
            }};
        }
        macro_rules! span {
            () => {
                code.spans[pc!() - 1]
            };
        }
        /// Handles an error of math, which goes on elsewhere if it is an overflow in a `checked`.
        macro_rules! overflow {
            ($error:expr) => {
                // SAFETY: as for the operation itself. Math is never the last one.
                match after_overflow($error, unsafe { &*ip }) {
                    Ok(to) => ip = op_at!(to),
                    Err(p) => return Err(p),
                }
            };
        }
        /// The result of math, if there is one.
        macro_rules! fits {
            ($result:expr) => {
                match $result {
                    Ok(v) => v,
                    Err(p) => {
                        overflow!(p);
                        continue;
                    }
                }
            };
        }
        macro_rules! arith {
            ($op:ident, $dst:expr, $a:expr, $b:expr, $x:ident, $y:ident, $int:expr, $sign:tt) => {
                'done: {
                    match (get!($a), get!($b)) {
                        (Value::Int($x), Value::Int($y)) => {
                            if let Some(n) = $int {
                                set!($dst, Value::Int(n));
                                break 'done;
                            }
                        }
                        (Value::F64(x), Value::F64(y)) => {
                            set!($dst, Value::F64(x $sign y));
                            break 'done;
                        }
                        _ => {}
                    }
                    if let Err(p) = self.operator(BinOp::$op, base, code, [$dst, $a, $b], span!()) {
                        overflow!(p);
                    }
                }
            };
        }
        macro_rules! arith_int {
            ($op:ident, $dst:expr, $a:expr, $n:expr, $x:ident, $y:ident, $int:expr) => {
                'done: {
                    let $y = &($n as i64);
                    match get!($a) {
                        Value::Int($x) => {
                            if let Some(n) = $int {
                                set!($dst, Value::Int(n));
                                break 'done;
                            }
                        }
                        _ => {}
                    }
                    match with_int(BinOp::$op, get!($a), $n, span!()) {
                        Ok(v) => {
                            done!($a);
                            set!($dst, v);
                        }
                        Err(p) => overflow!(p),
                    }
                }
            };
        }
        /// Math in an `unchecked`.
        macro_rules! wrap {
            ($op:ident, $dst:expr, $a:expr, $b:expr, $x:ident, $y:ident, $int:expr, $sign:tt) => {
                match (get!($a), get!($b)) {
                    (Value::Int($x), Value::Int($y)) => {
                        set!($dst, Value::Int($int));
                    }
                    (Value::F64(x), Value::F64(y)) => set!($dst, Value::F64(x $sign y)),
                    _ => self.wrapping(BinOp::$op, base, code, [$dst, $a, $b], span!())?,
                }
            };
        }
        macro_rules! wrap_int {
            ($op:ident, $dst:expr, $a:expr, $n:expr, $x:ident, $y:ident, $int:expr) => {{
                let $y = &($n as i64);
                match get!($a) {
                    Value::Int($x) => {
                        set!($dst, Value::Int($int));
                    }
                    Value::Dur(_) => {
                        let v = with_int(BinOp::$op, get!($a), $n, span!())?;
                        done!($a);
                        set!($dst, v);
                    }
                    _ => unreachable!("only `int` and `dur` have small literals"),
                }
            }};
        }
        macro_rules! jump_if {
            ($cond:expr, $to:expr) => {
                if $cond {
                    ip = op_at!($to);
                }
            };
        }
        macro_rules! compare {
            ($op:ident, $when:expr, $a:expr, $b:expr, $to:expr, $sign:tt) => {{
                let holds = match (get!($a), get!($b)) {
                    (Value::Int(x), Value::Int(y)) => x $sign y,
                    (Value::F64(x), Value::F64(y)) => x $sign y,
                    (a, b) => {
                        let holds = match builtins::binary(BinOp::$op, a, b) {
                            Ok(v) => matches!(v, Value::Bool(true)),
                            Err(m) => return panic(span!(), m),
                        };
                        done!($a);
                        done!($b);
                        holds
                    }
                };
                jump_if!(holds == $when, $to);
            }};
        }
        macro_rules! compare_int {
            ($op:ident, $when:expr, $a:expr, $n:expr, $to:expr, $sign:tt) => {{
                let holds = match get!($a) {
                    Value::Int(x) => *x $sign $n as i64,
                    _ => unreachable!("only `int` has small literals"),
                };
                jump_if!(holds == $when, $to);
            }};
        }

        resume!();
        loop {
            // SAFETY: the compiler ends the code with a return and keeps jumps inside, so this
            // stays in the code, and the one after a return is never read.
            let op = unsafe { &*ip };
            ip = unsafe { ip.add(1) };
            match *op {
                Op::Copy { dst, src } => set!(dst, copy(get!(src))),
                Op::Take { dst, src } => set!(dst, take!(src)),
                Op::Clear { reg } => clear!(reg),
                Op::Unit { dst } => set!(dst, Value::Unit),
                Op::Missing { dst } => set!(dst, Value::Missing),
                Op::Bool { dst, value } => set!(dst, Value::Bool(value)),
                Op::Int { dst, n } => set!(dst, Value::Int(n as i64)),
                Op::Lit { dst, lit } => set!(dst, copy(&self.prog.pool[lit as usize])),
                Op::Const { dst, id } => set!(dst, copy(&self.consts[id as usize])),

                Op::Add { dst, a, b } => arith!(Add, dst, a, b, x, y, x.checked_add(*y), +),
                Op::Sub { dst, a, b } => arith!(Sub, dst, a, b, x, y, x.checked_sub(*y), -),
                Op::Mul { dst, a, b } => arith!(Mul, dst, a, b, x, y, x.checked_mul(*y), *),
                Op::Div { dst, a, b } => arith!(Div, dst, a, b, x, y, divide!(*x, *y, /, checked_div), /),
                Op::Rem { dst, a, b } => arith!(Rem, dst, a, b, x, y, divide!(*x, *y, %, checked_rem), %),
                Op::Pow { dst, a, b } => match (get!(a), get!(b)) {
                    (Value::F64(x), Value::F64(y)) => set!(dst, Value::F64(x.powf(*y))),
                    _ => {
                        if let Err(p) = self.operator(BinOp::Pow, base, code, [dst, a, b], span!()) {
                            overflow!(p);
                        }
                    }
                },
                Op::AddInt { dst, a, n } => arith_int!(Add, dst, a, n, x, y, x.checked_add(*y)),
                Op::SubInt { dst, a, n } => arith_int!(Sub, dst, a, n, x, y, x.checked_sub(*y)),
                Op::MulInt { dst, a, n } => arith_int!(Mul, dst, a, n, x, y, x.checked_mul(*y)),
                Op::DivInt { dst, a, n } => arith_int!(Div, dst, a, n, x, y, divide!(*x, *y, /, checked_div)),
                Op::RemInt { dst, a, n } => arith_int!(Rem, dst, a, n, x, y, divide!(*x, *y, %, checked_rem)),
                Op::WrapAdd { dst, a, b } => wrap!(Add, dst, a, b, x, y, x.wrapping_add(*y), +),
                Op::WrapSub { dst, a, b } => wrap!(Sub, dst, a, b, x, y, x.wrapping_sub(*y), -),
                Op::WrapMul { dst, a, b } => wrap!(Mul, dst, a, b, x, y, x.wrapping_mul(*y), *),
                Op::WrapDiv { dst, a, b } => match (get!(a), get!(b)) {
                    (Value::Int(x), Value::Int(y)) if *y != 0 => {
                        set!(dst, Value::Int(x.wrapping_div(*y)));
                    }
                    _ => self.wrapping(BinOp::Div, base, code, [dst, a, b], span!())?,
                },
                Op::WrapPow { dst, a, b } => self.wrapping(BinOp::Pow, base, code, [dst, a, b], span!())?,
                Op::WrapAddInt { dst, a, n } => wrap_int!(Add, dst, a, n, x, y, x.wrapping_add(*y)),
                Op::WrapSubInt { dst, a, n } => wrap_int!(Sub, dst, a, n, x, y, x.wrapping_sub(*y)),
                Op::WrapMulInt { dst, a, n } => wrap_int!(Mul, dst, a, n, x, y, x.wrapping_mul(*y)),
                Op::WrapNeg { dst, a } => match get!(a) {
                    Value::Int(x) => set!(dst, Value::Int(x.wrapping_neg())),
                    Value::F64(x) => set!(dst, Value::F64(-*x)),
                    _ => {
                        let v = builtins::wrapping_negate(get!(a)).or_else(|m| panic(span!(), m))?;
                        set!(dst, v);
                    }
                },
                Op::Binary { op, dst, a, b } => {
                    let v = match (get!(a), get!(b)) {
                        (Value::Int(x), Value::Int(y)) => match op {
                            BinOp::BitAnd => Value::Int(*x & *y),
                            BinOp::BitOr => Value::Int(*x | *y),
                            BinOp::BitXor => Value::Int(*x ^ *y),
                            BinOp::Shl if (*y as u64) < 64 => Value::Int(x.wrapping_shl(*y as u32)),
                            BinOp::Shr if (*y as u64) < 64 => Value::Int(x.wrapping_shr(*y as u32)),
                            BinOp::Eq => Value::Bool(x == y),
                            BinOp::Ne => Value::Bool(x != y),
                            BinOp::Lt => Value::Bool(x < y),
                            BinOp::Le => Value::Bool(x <= y),
                            BinOp::Gt => Value::Bool(x > y),
                            BinOp::Ge => Value::Bool(x >= y),
                            _ => builtins::binary(op, get!(a), get!(b)).or_else(|m| panic(span!(), m))?,
                        },
                        (Value::F64(x), Value::F64(y)) => match op {
                            BinOp::Eq => Value::Bool(x == y),
                            BinOp::Ne => Value::Bool(x != y),
                            BinOp::Lt => Value::Bool(x < y),
                            BinOp::Le => Value::Bool(x <= y),
                            BinOp::Gt => Value::Bool(x > y),
                            BinOp::Ge => Value::Bool(x >= y),
                            _ => builtins::binary(op, get!(a), get!(b)).or_else(|m| panic(span!(), m))?,
                        },
                        (x, y) => {
                            let v = builtins::binary(op, x, y).or_else(|m| panic(span!(), m))?;
                            done!(a);
                            done!(b);
                            v
                        }
                    };
                    set!(dst, v);
                }
                Op::Compare { op, dst, a, b } => {
                    self.compare_at(op, base, code, [dst, a, b], span!())?;
                    refresh!();
                }
                Op::Neg { dst, a } => match get!(a) {
                    Value::Int(x) if *x != i64::MIN => set!(dst, Value::Int(-*x)),
                    Value::F64(x) => set!(dst, Value::F64(-*x)),
                    _ => {
                        let v = fits!(builtins::negate(get!(a)).or_else(|m| panic(span!(), m)));
                        set!(dst, v);
                    }
                },
                Op::Cast { dst, a, to } => {
                    let to = &self.prog.pool[to as usize];
                    let v = match (get!(a), to) {
                        (Value::Int(n), Value::F64(_)) => Value::F64(*n as f64),
                        (v, to) => fits!(builtins::cast(v, to).or_else(|m| panic(span!(), m))),
                    };
                    set!(dst, v);
                }

                Op::Jump { to } => ip = op_at!(to),
                Op::JumpIf { reg, when, to } => match get!(reg) {
                    Value::Bool(b) => jump_if!(*b == when, to),
                    _ => unreachable!("checked: this is a bool"),
                },
                Op::JumpGiven { reg, to } => jump_if!(!matches!(get!(reg), Value::Missing), to),
                Op::JumpSame { when, a, b, to } => {
                    let same = self.same_at(base, code, [a, b], span!())?;
                    refresh!();
                    jump_if!(same == when, to);
                }
                Op::JumpEq { when, a, b, to } => compare!(Eq, when, a, b, to, ==),
                Op::JumpNe { when, a, b, to } => compare!(Ne, when, a, b, to, !=),
                Op::JumpLt { when, a, b, to } => compare!(Lt, when, a, b, to, <),
                Op::JumpLe { when, a, b, to } => compare!(Le, when, a, b, to, <=),
                Op::JumpGt { when, a, b, to } => compare!(Gt, when, a, b, to, >),
                Op::JumpGe { when, a, b, to } => compare!(Ge, when, a, b, to, >=),
                Op::JumpEqInt { when, a, n, to } => compare_int!(Eq, when, a, n, to, ==),
                Op::JumpNeInt { when, a, n, to } => compare_int!(Ne, when, a, n, to, !=),
                Op::JumpLtInt { when, a, n, to } => compare_int!(Lt, when, a, n, to, <),
                Op::JumpLeInt { when, a, n, to } => compare_int!(Le, when, a, n, to, <=),
                Op::JumpGtInt { when, a, n, to } => compare_int!(Gt, when, a, n, to, >),
                Op::JumpGeInt { when, a, n, to } => compare_int!(Ge, when, a, n, to, >=),
                Op::JumpVariant { src, variant, to } => match get!(src) {
                    Value::Enum(_, v, _) => jump_if!(*v != variant, to),
                    _ => unreachable!("checked: this is an enum"),
                },
                Op::JumpLit { src, lit, to } => {
                    jump_if!(*get!(src) != self.prog.pool[lit as usize], to);
                }
                Op::JumpPat { src, pat, to } => {
                    let v = get!(src).clone();
                    let fits = self.matches(base, code.pats[pat as usize], &v);
                    builtins::check_depth(span!())?;
                    refresh!();
                    jump_if!(!fits, to);
                }

                Op::Part { dst, src, i } => {
                    let v = match get!(src) {
                        Value::Struct(_, f) | Value::Tuple(f) | Value::Enum(_, _, Some(f)) => copy(&f[i as usize]),
                        _ => unreachable!("checked: this has parts"),
                    };
                    set!(dst, v);
                }
                Op::Index { dst, src, i } => {
                    let v = match get!(src) {
                        Value::Bin(b) => Value::Int(b[index(get!(i), b.len(), span!())?] as i64),
                        src => copy(item(self.prog, src, get!(i), span!())?),
                    };
                    set!(dst, v);
                }
                Op::IndexTwo { dst, src, i, j } => {
                    let row = item(self.prog, get!(src), get!(i), span!())?;
                    let v = match row {
                        Value::Bin(b) => Value::Int(b[index(get!(j), b.len(), code.spans[pc!()])?] as i64),
                        row => copy(item(self.prog, row, get!(j), code.spans[pc!()])?),
                    };
                    set!(dst, v);
                    ip = op_at!(pc!() + 1);
                }
                Op::IndexPart { dst, src, i, part } => {
                    let v = match item(self.prog, get!(src), get!(i), span!())? {
                        Value::Struct(_, f) | Value::Tuple(f) => copy(&f[part as usize]),
                        _ => unreachable!("checked: this has parts"),
                    };
                    set!(dst, v);
                }
                Op::Skipped => {}
                Op::Load { dst, path } => {
                    let path = &code.paths[path as usize];
                    let mut v = get!(path.root);
                    for s in &path.steps {
                        v = match (s, v) {
                            (Step::Field(i), Value::Struct(_, f) | Value::Tuple(f)) => &f[*i as usize],
                            (Step::Index(i, span), v) => item(self.prog, v, get!(*i), *span)?,
                            _ => unreachable!("checked: the step fits the value"),
                        };
                    }
                    set!(dst, copy(v));
                }
                Op::TakeFrom { dst, path } => {
                    let v = take(self.place(base, &code.paths[path as usize])?);
                    set!(dst, v);
                }
                Op::SetIndex { root, i, val } => {
                    let v = grab!(val);
                    // SAFETY: as in `at`. Nothing else refers to the register now.
                    let root = unsafe { &mut *at!(root) };
                    match (root, get!(i)) {
                        (Value::Arr(a), i) => {
                            let i = index(i, a.len(), span!())?;
                            // SAFETY: `v` is not in the arr, so writing it leaves the arr intact.
                            unsafe { put(&mut unique(a)[i], v) }
                        }
                        (Value::Map(m), k) => insert(m, k.clone(), v, span!())?,
                        (Value::Queue(q), i) => {
                            let i = index(i, q.len(), span!())?;
                            Rc::make_mut(q)[i] = v;
                        }
                        _ => unreachable!("checked: only arr, map and queues are indexed"),
                    }
                }
                Op::Set { path, val } => {
                    let v = grab!(val);
                    self.assign(base, &code.paths[path as usize], v)?;
                }
                Op::Update { op, wraps, path, val } => {
                    let by = copy(get!(val));
                    let v = self.place(base, &code.paths[path as usize])?;
                    'done: {
                        match (&mut *v, &by) {
                            (Value::Int(a), Value::Int(b)) if !wraps => {
                                let r = match op {
                                    BinOp::Add => a.checked_add(*b),
                                    BinOp::Sub => a.checked_sub(*b),
                                    BinOp::Mul => a.checked_mul(*b),
                                    _ => None,
                                };
                                if let Some(n) = r {
                                    *a = n;
                                    break 'done;
                                }
                            }
                            (Value::F64(a), Value::F64(b)) if op == BinOp::Add => {
                                *a += b;
                                break 'done;
                            }
                            (Value::F64(a), Value::F64(b)) if op == BinOp::Sub => {
                                *a -= b;
                                break 'done;
                            }
                            (Value::Short(_) | Value::Str(_), b) => {
                                v.append(builtins::text(b), b.is_ascii());
                                break 'done;
                            }
                            (Value::Bin(a), Value::Bin(b)) => {
                                Rc::make_mut(a).extend_from_slice(b);
                                break 'done;
                            }
                            _ => {}
                        }
                        if !wraps
                            && matches!(
                                op,
                                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow
                            )
                        {
                            if let Err(p) = update_slow(op, wraps, v, &by, span!()) {
                                overflow!(p);
                            }
                        } else {
                            update_slow(op, wraps, v, &by, span!())?;
                        }
                    }
                }

                Op::Arr { dst, args, count } => {
                    let v = Value::arr(window!(args, count).iter_mut().map(take).collect());
                    set!(dst, v);
                }
                Op::Tuple { dst, args, count } => {
                    let v = Value::Tuple(share(window!(args, count).iter_mut().map(take).collect()));
                    set!(dst, v);
                }
                Op::Map { dst, args, count } => self.map_op(base, dst, args, count, span!())?,
                Op::Insert { map, key, val } => {
                    let (k, v) = (take!(key), take!(val));
                    match window!(map, 1) {
                        [Value::Map(m)] => insert(m, k, v, span!())?,
                        _ => unreachable!("the compiler made a map"),
                    }
                }
                Op::Struct { dst, args, count, id } => {
                    let fields = window!(args, count).iter_mut().map(take).collect();
                    set!(dst, Value::Struct(id, share(fields)));
                }
                Op::Enum {
                    count,
                    variant,
                    dst,
                    args,
                    id,
                } => {
                    let parts = (count > 0).then(|| share(window!(args, count).iter_mut().map(take).collect()));
                    set!(dst, Value::Enum(id, variant, parts));
                }
                Op::Format { dst, args, format } => self.format_op(base, code, dst, args, format, span!())?,
                Op::Range { inclusive, dst, lo, hi } => {
                    let r = Range::new(get!(lo), (hi != NO_REG).then(|| get!(hi)), inclusive);
                    set!(dst, Value::Seq(share(Seq::Range(r))));
                }
                Op::Closure { dst, closure } => {
                    let v = self.closure_op(base, &code.closures[closure as usize]);
                    set!(dst, v);
                }

                Op::Call { keep, dst, args, func } => {
                    let f = &module.fns[func as usize];
                    let new = base + args as usize;
                    reserve!(new + f.regs);
                    wait!();
                    enter!(f, new, 0, dst, keep, Link::None);
                }
                Op::CallGen { dst, args, func } => {
                    let f = &module.fns[func as usize];
                    let new = base + args as usize;
                    reserve!(new + f.regs);
                    wait!();
                    let v = self.seq(func, new);
                    resume!();
                    set!(dst, v);
                }
                Op::CallTrait {
                    keep,
                    dst,
                    args,
                    method,
                } => {
                    let method = &code.traits[method as usize];
                    let head = get!(args).head().expect("checked: the type implements the trait");
                    let func = self.implementation(method.trait_, method.method, head);
                    let f = &module.fns[func as usize];
                    let new = base + args as usize;
                    reserve!(new + f.regs);
                    wait!();
                    if f.generator {
                        let v = self.seq(func, new);
                        resume!();
                        set!(dst, v);
                    } else {
                        enter!(f, new, 0, dst, keep, Link::None);
                    }
                }
                Op::CallValue { keep, dst, args, func } => {
                    let Value::Fn(c) = get!(func) else {
                        unreachable!("checked: this is a function")
                    };
                    let c = Rc::clone(c);
                    let f = &module.fns[c.func as usize];
                    let new = base + args as usize;
                    reserve!(new + f.regs);
                    wait!();
                    for (r, v) in &c.captures {
                        self.stack[new + *r as usize] = copy(v);
                    }
                    // The function that has the variable is waiting for this call, so it won't miss it.
                    for (r, home) in &c.refs {
                        self.stack[new + *r as usize] = take(&mut self.stack[*home]);
                    }
                    if f.generator {
                        let v = self.seq(c.func, new);
                        resume!();
                        set!(dst, v);
                    } else {
                        let link = if c.refs.is_empty() {
                            Link::None
                        } else {
                            Link::Closure(c)
                        };
                        enter!(f, new, 0, dst, keep, link);
                    }
                }
                Op::Overlap { refs } => self.overlap_op(base, &code.overlaps[refs as usize], span!())?,
                Op::Size { what, dst, src } => set!(dst, builtins::size(what, get!(src))),
                Op::Builtin {
                    count,
                    dst,
                    args,
                    builtin,
                } => {
                    let v = match code.builtins[builtin as usize] {
                        // These may run functions of the program, which can move the registers.
                        Builtin::JsonEncode => {
                            let (v, mut out) = (get!(args).clone(), String::new());
                            self.write_json(&v, &mut out, span!())?;
                            refresh!();
                            Value::str(out)
                        }
                        Builtin::JsonDecode(shape) => {
                            let text = get!(args).clone();
                            let v = self.read_json(builtins::text(&text), shape, span!())?;
                            refresh!();
                            v
                        }
                        // They share one arm, as another one makes the loop slower.
                        b @ (Builtin::ReadLine
                        | Builtin::Sleep
                        | Builtin::StopRequested
                        | Builtin::NextSignal
                        | Builtin::Wait
                        | Builtin::WaitFor
                        | Builtin::WaitOrStop
                        | Builtin::WaitAll
                        | Builtin::OnceAcquire
                        | Builtin::HttpNext
                        | Builtin::HttpLock
                        | Builtin::HttpSend
                        | Builtin::Files(_)
                        | Builtin::Account { .. }
                        | Builtin::HttpRoute
                        | Builtin::HttpReply
                        | Builtin::HttpBody
                        | Builtin::ArrContains(Some(_))) => {
                            let Some(v) = self.wait_or_run(b, base + args as usize, span!())? else {
                                // It runs again when the task goes on.
                                self.frames.last_mut().expect("a function runs").pc = pc!() - 1;
                                return Ok(None);
                            };
                            refresh!();
                            v
                        }
                        b => {
                            let v = fits!(self.builtin(b, base + args as usize, count as usize, span!()));
                            refresh!();
                            v
                        }
                    };
                    if args >= code.slots {
                        for r in args..args + count as Reg {
                            clear!(r);
                        }
                    }
                    set!(dst, v);
                }
                Op::Change { dst, change } => {
                    self.change_op(base, code, dst, change, span!())?;
                    refresh!();
                }
                Op::Push { arr, val } => {
                    let v = grab!(val);
                    match (window!(arr, 1), v) {
                        ([Value::Arr(a)], v) => unique(a).push(v),
                        ([Value::Bin(b)], v) => Rc::make_mut(b).push(v.as_byte().or_else(|m| panic(span!(), m))?),
                        ([s @ (Value::Short(_) | Value::Str(_))], Value::Char(c)) => {
                            s.append(c.encode_utf8(&mut [0; 4]), c.is_ascii());
                        }
                        _ => unreachable!("checked: this has `push!`"),
                    }
                }
                Op::Return { src, top } => {
                    let f = self.frames.last().expect("a function runs");
                    // Most calls need nothing else.
                    if let Link::None = f.link {
                        let (keep, dst) = (f.keep as Reg, f.dst);
                        let v = if src < keep { copy(get!(src)) } else { take!(src) };
                        for r in keep..top {
                            clear!(r);
                        }
                        // SAFETY: there is one, and without a link it owns nothing that must be dropped.
                        unsafe { self.frames.set_len(self.frames.len() - 1) };
                        resume!();
                        set!(dst, v);
                        continue;
                    }
                    let f = self.frames.pop().expect("a function runs");
                    let given_back = matches!(f.link, Link::Closure(_));
                    let v = if src < f.keep as Reg || given_back && src < code.slots {
                        copy(get!(src))
                    } else {
                        take!(src)
                    };
                    self.unlink(&f);
                    for r in f.keep as Reg..top {
                        clear!(r);
                    }
                    if let Link::Own = f.link {
                        return Ok(Some(v));
                    }
                    resume!();
                    if let Link::Seq(_) = f.link {
                        continue;
                    }
                    set!(f.dst, v);
                }
                Op::ReturnUnit { top } => {
                    let f = self.frames.last().expect("a function runs");
                    if let Link::None = f.link {
                        let (keep, dst) = (f.keep as Reg, f.dst);
                        for r in keep..top {
                            clear!(r);
                        }
                        // SAFETY: there is one, and without a link it owns nothing that must be dropped.
                        unsafe { self.frames.set_len(self.frames.len() - 1) };
                        resume!();
                        set!(dst, Value::Unit);
                        continue;
                    }
                    let f = self.frames.pop().expect("a function runs");
                    self.unlink(&f);
                    for r in f.keep as Reg..top {
                        clear!(r);
                    }
                    if let Link::Own = f.link {
                        return Ok(Some(Value::Unit));
                    }
                    resume!();
                    if let Link::Seq(_) = f.link {
                        continue;
                    }
                    set!(f.dst, Value::Unit);
                }
                Op::Yield { src } => {
                    let v = grab!(src);
                    let f = self.frames.pop().expect("a function runs");
                    let Link::Seq(it) = f.link else {
                        unreachable!("checked: only a running seq yields")
                    };
                    if let Iter::Call { at, regs: saved, .. } = &mut *it.borrow_mut() {
                        *at = pc!();
                        window!(0, code.regs).swap_with_slice(saved);
                    }
                    // The loop that takes the item waits at its `Next`.
                    resume!();
                    let Op::Next { var, to, .. } = code.ops[pc!() - 1] else {
                        unreachable!("only `Next` runs a seq")
                    };
                    set!(var, v);
                    ip = op_at!(to);
                }
                Op::Try { dst, src, to } => {
                    // `some` and `ok` are both the first variant.
                    if let Value::Enum(_, 0, Some(p)) = get!(src) {
                        let v = copy(&p[0]);
                        done!(src);
                        set!(dst, v);
                        ip = op_at!(to);
                    }
                }

                Op::RangeStart { inclusive, at, var, to } => match (get!(at), get!(at + 1)) {
                    (Value::Int(lo), Value::Int(hi)) => {
                        let (lo, hi) = (*lo, *hi);
                        if lo < hi || inclusive && lo == hi {
                            set!(var, Value::Int(lo));
                            set!(at + 1, Value::Int(hi - !inclusive as i64));
                        } else {
                            ip = op_at!(to);
                        }
                    }
                    (lo, hi) => match range_start_slow(lo, hi, inclusive) {
                        Some((first, last)) => {
                            set!(var, copy(&first));
                            set!(at, first);
                            set!(at + 1, last);
                        }
                        None => ip = op_at!(to),
                    },
                },
                Op::RangeNext { at, var, to } => match (get!(at), get!(at + 1)) {
                    (Value::Int(i), Value::Int(last)) => {
                        if *i != *last {
                            let n = i.wrapping_add(1);
                            // SAFETY: `at` holds `Value::Int`, which is plain.
                            unsafe { at!(at).write(Value::Int(n)) };
                            set!(var, Value::Int(n));
                            ip = op_at!(to);
                        }
                    }
                    (cur, last) => {
                        if let Some(n) = range_next_slow(cur, last) {
                            set!(var, copy(&n));
                            set!(at, n);
                            ip = op_at!(to);
                        }
                    }
                },
                Op::Iter { at } => {
                    let v = self.iterate(take!(at));
                    set!(at, v);
                    set!(at + 1, Value::Int(0));
                }
                Op::Next { at, key, var, to } => {
                    let Value::Int(i) = *get!(at + 1) else {
                        unreachable!("this is the position of the loop")
                    };
                    let i = i as usize;
                    // Most loops are over an arr.
                    if let Value::Arr(a) = get!(at) {
                        if let Some(v) = a.get(i) {
                            let v = copy(v);
                            // SAFETY: `at + 1` holds `Value::Int`, which is plain.
                            unsafe { at!(at + 1).write(Value::Int(i as i64 + 1)) };
                            set!(var, v);
                            ip = op_at!(to);
                        } else {
                            set!(at, Value::Unit);
                        }
                        continue;
                    }
                    if let Value::Bin(b) = get!(at) {
                        if let Some(&byte) = b.get(i) {
                            // SAFETY: `at + 1` holds `Value::Int`, which is plain.
                            unsafe { at!(at + 1).write(Value::Int(i as i64 + 1)) };
                            set!(var, Value::Int(byte as i64));
                            ip = op_at!(to);
                        } else {
                            set!(at, Value::Unit);
                        }
                        continue;
                    }
                    if let Value::Iter(it) = get!(at)
                        && let Iter::Call { func, at, regs: saved } = &mut *it.borrow_mut()
                    {
                        let f = &module.fns[*func as usize];
                        let new = base + code.regs;
                        // Before `reserve`, which may move the register that `it` is in.
                        let link = Link::Seq(Rc::clone(it));
                        reserve!(new + f.regs);
                        wait!();
                        self.stack[new..new + f.regs].swap_with_slice(saved);
                        enter!(f, new, *at, 0, 0, link);
                        continue;
                    }
                    match self.next_slow(base, at, key, i, span!())? {
                        Some((v, next_i)) => {
                            // SAFETY: `at + 1` holds `Value::Int`, which is plain.
                            unsafe { at!(at + 1).write(Value::Int(next_i as i64)) };
                            set!(var, v);
                            ip = op_at!(to);
                        }
                        None => clear!(at),
                    }
                }
                Op::RefNext { at, key, var, to } => {
                    let [over, Value::Int(i)] = window!(at, 2) else {
                        unreachable!("this is the position of the loop")
                    };
                    let next = match over {
                        Value::Arr(a) => unique(a).get_mut(*i as usize).map(take),
                        Value::Map(m) => m.entry_from(*i as usize).map(|(i, k, _)| (i, copy(k))).map(|(n, k)| {
                            *i = n as i64;
                            if key != NO_REG {
                                set!(key, k);
                            }
                            entry(m, n).map(take).expect("found just above")
                        }),
                        _ => unreachable!("checked: this can be looped over"),
                    };
                    if let Some(v) = next {
                        set!(var, v);
                        ip = op_at!(to);
                    }
                }
                Op::RefBack { at, var } => {
                    let v = take!(var);
                    let [over, Value::Int(i)] = window!(at, 2) else {
                        unreachable!("this is the position of the loop")
                    };
                    let n = *i as usize;
                    *i += 1;
                    put_item(over, n, v);
                }

                Op::Fail { why, a, b, msg } => return Err(self.fail_op(why, base, a, b, msg, span!())),
                Op::Reach { path } => {
                    self.place(base, &code.paths[path as usize])?;
                }
                Op::Lend { at, var, path } => self.lend(at, var, path),
                Op::Unlend => self.unlend(),
                Op::Catch { dst, keeps, to } => self.catch_op(base, code, dst, keeps, to),
                Op::EndCatch { dst, src } => self.end_catch_op(base, dst, src),
                Op::Handle { step, top, to } => self.handle_step(step, top, to)?,
                // The math before it has a result.
                Op::OnOverflow { .. } => {}
            }
        }
    }
}

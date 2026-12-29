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

mod tasks;

use crate::ast::BinOp;
use crate::builtins;
use crate::bytecode::*;
use crate::client::Client;
use crate::deep::{self, Shared, share};
use crate::ir::{Builtin, Pat, Program};
use crate::reflect::KnownField;
use crate::server::{Answer, Server};
use crate::signals::Signals;
use crate::source::{Diag, Sources, Span};
use crate::types::*;
use crate::uuid;
use crate::value::{Equality, FnVal, InFull, Iter, OrdMap, Range, Seq, Value, byte_item};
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
}

impl Panic {
    pub fn diag(self) -> Diag {
        let mut d = Diag::new(self.span, self.msg);
        d.notes = self.notes;
        d
    }
}

pub type Fail = Box<Panic>;
type R<T> = Result<T, Fail>;

#[cold]
pub fn panic<T>(span: Span, msg: impl Into<String>) -> R<T> {
    let (msg, notes) = (msg.into(), vec![]);
    Err(Box::new(Panic { span, msg, notes }))
}

/// The exit codes that a program can end with on its own, as in `src/std/proc.card`.
pub const EXIT_OK: u8 = 0;
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_PANIC: u8 = 101;

/// Runs `main`. The program can ask for `args`. Gives its exit code, and the error to show if it
/// stopped with one or `main` returned an `err`.
pub fn run(module: &Module, args: &[OsString], sources: &Sources, out: &mut dyn Write) -> (u8, Option<Panic>) {
    let (main, span) = module.main.as_ref().expect("checked: there is a `main` to run");
    let v = match start(module, main, Some(args), sources, out) {
        Ok(v) => v,
        Err(p) => return (EXIT_PANIC, Some(*p)),
    };
    let v = match &v {
        Value::Enum(RESULT, variant, Some(e)) if *variant as u32 == ERR => {
            let msg = format!("main returned err({})", shown(module.prog, &e[0]));
            let (span, notes) = (*span, vec![]);
            return (EXIT_FAILURE, Some(Panic { span, msg, notes }));
        }
        Value::Enum(RESULT, _, Some(held)) => &held[0],
        v => v,
    };
    match v {
        Value::Int(IntTy::U8, code) => (*code as u8, None),
        _ => (EXIT_OK, None),
    }
}

/// Runs the call of one test. It shares nothing with the others.
pub fn run_test(module: &Module, call: &Code, sources: &Sources, out: &mut dyn Write) -> Result<(), Panic> {
    start(module, call, None, sources, out).map(|_| ()).map_err(|p| *p)
}

/// Runs code that nothing has called. There are no `args` if it is a test.
fn start(module: &Module, code: &Code, args: Option<&[OsString]>, sources: &Sources, out: &mut dyn Write) -> R<Value> {
    deep::start();
    let mut vm = Vm {
        module,
        prog: module.prog,
        args: args.unwrap_or_default(),
        in_test: args.is_none(),
        out,
        in_terminal: std::io::stdout().is_terminal(),
        stack: vec![],
        frames: vec![],
        consts: vec![],
        handlers: vec![],
        lent: vec![],
        impls: [None; IMPLS],
        uuids: uuid::V7::default(),
        started: Instant::now(),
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

/// Where to go on after an error, in a test.
struct Handler {
    /// How many functions were running.
    frames: usize,
    /// Their registers. Code that stops half way leaves gaps where it had taken values out. There is
    /// none if those are filled instead, which keeps what the code had changed.
    stack: Option<Vec<Value>>,
    /// How many loops had taken what they change.
    lent: usize,
    /// How many groups of tasks there were.
    tasks: usize,
    dst: Reg,
    to: usize,
    text: Value,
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
    /// What follows the program on the command line.
    pub args: &'m [OsString],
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
    /// When the program started.
    pub started: Instant,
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
    if v.is_plain() {
        // SAFETY: a plain value owns nothing, so there can be two of it.
        unsafe { std::ptr::read(v) }
    } else {
        v.clone()
    }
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
                Err(p) => {
                    if let Err(p) = self.unwind(p, outer) {
                        break Err(p);
                    }
                }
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

    /// Leaves functions until one can handle the error, or only `outer` ones are left.
    #[cold]
    fn unwind(&mut self, mut p: Fail, outer: usize) -> R<()> {
        // Whether what the code had changed must get back to where it was taken from.
        let keeps = self.handlers.last().is_some_and(|h| h.stack.is_none());
        loop {
            if let Some(h) = self.handlers.pop_if(|h| h.frames == self.frames.len()) {
                if keeps {
                    self.end_loops(h.lent);
                }
                if let Some(stack) = h.stack {
                    let size = self.stack.len();
                    self.stack = stack;
                    self.stack.resize_with(size, Value::default);
                    self.lent.truncate(h.lent);
                } else {
                    // What is left of the code would otherwise share values with the program.
                    let f = self.frames.last().expect("the function with the handler runs");
                    let temps = f.base + h.dst as usize + 2..f.base + f.code.regs;
                    self.stack[temps].fill_with(Value::default);
                }
                self.drop_tasks(h.tasks);
                let f = self.frames.last_mut().expect("the function with the handler runs");
                f.pc = h.to;
                let at = f.base + h.dst as usize;
                let notes = match &h.text {
                    t if t.text().is_some_and(|t| t != p.msg) => vec![
                        format!("expected message: {}", self.show(&h.text)),
                        format!("found message:    {}", self.show(&Value::str(p.msg.as_str()))),
                    ],
                    _ => vec![],
                };
                self.stack[at] = Value::Bool(notes.is_empty());
                self.stack[at + 1] = Value::arr(notes.into_iter().map(Value::str).collect());
                self.last_error = Some(p);
                return Ok(());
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
            if self.frames.len() == outer {
                if outer == 0 {
                    self.drop_tasks(0);
                }
                return Err(p);
            }
            let caller = self.frames.last().expect("there are more than the outer ones");
            // Blame the caller, not the prelude's own source.
            if p.span.start < self.prog.user_start {
                p.span = caller.code.spans[caller.pc - 1];
            }
        }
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
            let Value::Int(_, i) = self.stack[at + 1] else {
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
        /// Empties a register that was read, unless it is a variable.
        macro_rules! done {
            ($r:expr) => {
                if $r >= code.slots {
                    set!($r, Value::Unit);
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
                        (Value::Int(IntTy::I64, $x), Value::Int(_, $y)) => {
                            if let Some(n) = $int {
                                set!($dst, Value::Int(IntTy::I64, n));
                                break 'done;
                            }
                        }
                        (Value::F64(x), Value::F64(y)) => {
                            set!($dst, Value::F64(x $sign y));
                            break 'done;
                        }
                        (Value::Int(t, x), Value::Int(_, y)) => {
                            if let Some(n) = builtins::quick(BinOp::$op, *t, *x, *y) {
                                set!($dst, Value::Int(*t, n));
                                break 'done;
                            }
                        }
                        (Value::F32(x), Value::F32(y)) => {
                            set!($dst, Value::F32(x $sign y));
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
                        Value::Int(IntTy::I64, $x) => {
                            if let Some(n) = $int {
                                set!($dst, Value::Int(IntTy::I64, n));
                                break 'done;
                            }
                        }
                        Value::Int(t, x) => {
                            if let Some(n) = builtins::quick(BinOp::$op, *t, *x, *$y) {
                                set!($dst, Value::Int(*t, n));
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
        /// Math in an `unchecked`. The result is cut down for types of less than 64 bits.
        macro_rules! wrap {
            ($op:ident, $dst:expr, $a:expr, $b:expr, $x:ident, $y:ident, $int:expr, $sign:tt) => {
                match (get!($a), get!($b)) {
                    (Value::Int(IntTy::I64, $x), Value::Int(_, $y)) => {
                        set!($dst, Value::Int(IntTy::I64, $int));
                    }
                    (Value::F64(x), Value::F64(y)) => set!($dst, Value::F64(x $sign y)),
                    (Value::Int(t, $x), Value::Int(_, $y)) => {
                        set!($dst, Value::Int(*t, t.cut($int)));
                    }
                    _ => self.wrapping(BinOp::$op, base, code, [$dst, $a, $b], span!())?,
                }
            };
        }
        macro_rules! wrap_int {
            ($op:ident, $dst:expr, $a:expr, $n:expr, $x:ident, $y:ident, $int:expr) => {{
                let $y = &($n as i64);
                match get!($a) {
                    Value::Int(IntTy::I64, $x) => {
                        set!($dst, Value::Int(IntTy::I64, $int));
                    }
                    Value::Int(t, $x) => {
                        set!($dst, Value::Int(*t, t.cut($int)));
                    }
                    Value::Dur(_) => {
                        let v = with_int(BinOp::$op, get!($a), $n, span!())?;
                        done!($a);
                        set!($dst, v);
                    }
                    _ => unreachable!("only integers of up to 64 bits and dur have small literals"),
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
                    (Value::Int(t, x), Value::Int(_, y)) => {
                        if *t == IntTy::U64 { (*x as u64) $sign (*y as u64) } else { x $sign y }
                    }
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
                    Value::Int(t, x) => {
                        let n = $n as i64;
                        if *t == IntTy::U64 { (*x as u64) $sign (n as u64) } else { *x $sign n }
                    }
                    _ => unreachable!("only integers of up to 64 bits have small literals"),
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
                Op::Clear { reg } => set!(reg, Value::Unit),
                Op::Unit { dst } => set!(dst, Value::Unit),
                Op::Missing { dst } => set!(dst, Value::Missing),
                Op::Bool { dst, value } => set!(dst, Value::Bool(value)),
                Op::Lit { dst, lit } => set!(dst, copy(&self.prog.pool[lit as usize])),
                Op::Const { dst, id } => set!(dst, self.consts[id as usize].clone()),

                Op::Add { dst, a, b } => arith!(Add, dst, a, b, x, y, x.checked_add(*y), +),
                Op::Sub { dst, a, b } => arith!(Sub, dst, a, b, x, y, x.checked_sub(*y), -),
                Op::Mul { dst, a, b } => arith!(Mul, dst, a, b, x, y, x.checked_mul(*y), *),
                Op::Div { dst, a, b } => arith!(Div, dst, a, b, x, y, divide!(*x, *y, /, checked_div), /),
                Op::Rem { dst, a, b } => arith!(Rem, dst, a, b, x, y, divide!(*x, *y, %, checked_rem), %),
                Op::AddInt { dst, a, n } => arith_int!(Add, dst, a, n, x, y, x.checked_add(*y)),
                Op::SubInt { dst, a, n } => arith_int!(Sub, dst, a, n, x, y, x.checked_sub(*y)),
                Op::MulInt { dst, a, n } => arith_int!(Mul, dst, a, n, x, y, x.checked_mul(*y)),
                Op::DivInt { dst, a, n } => arith_int!(Div, dst, a, n, x, y, divide!(*x, *y, /, checked_div)),
                Op::RemInt { dst, a, n } => arith_int!(Rem, dst, a, n, x, y, divide!(*x, *y, %, checked_rem)),
                Op::WrapAdd { dst, a, b } => wrap!(Add, dst, a, b, x, y, x.wrapping_add(*y), +),
                Op::WrapSub { dst, a, b } => wrap!(Sub, dst, a, b, x, y, x.wrapping_sub(*y), -),
                Op::WrapMul { dst, a, b } => wrap!(Mul, dst, a, b, x, y, x.wrapping_mul(*y), *),
                Op::WrapDiv { dst, a, b } => match (get!(a), get!(b)) {
                    (Value::Int(t, x), Value::Int(_, y)) if *y != 0 => {
                        let n = match t {
                            IntTy::U64 => (*x as u64 / *y as u64) as i64,
                            _ => t.cut(x.wrapping_div(*y)),
                        };
                        set!(dst, Value::Int(*t, n));
                    }
                    _ => self.wrapping(BinOp::Div, base, code, [dst, a, b], span!())?,
                },
                Op::WrapAddInt { dst, a, n } => wrap_int!(Add, dst, a, n, x, y, x.wrapping_add(*y)),
                Op::WrapSubInt { dst, a, n } => wrap_int!(Sub, dst, a, n, x, y, x.wrapping_sub(*y)),
                Op::WrapMulInt { dst, a, n } => wrap_int!(Mul, dst, a, n, x, y, x.wrapping_mul(*y)),
                Op::WrapNeg { dst, a } => {
                    let v = builtins::wrapping_negate(get!(a)).or_else(|m| panic(span!(), m))?;
                    set!(dst, v);
                }
                Op::WrapCast { dst, a, to } => {
                    let to = &self.prog.pool[to as usize];
                    let v = builtins::wrapping_cast(get!(a), to).or_else(|m| panic(span!(), m))?;
                    set!(dst, v);
                }
                Op::Binary { op, dst, a, b } => {
                    let v = builtins::binary(op, get!(a), get!(b)).or_else(|m| panic(span!(), m))?;
                    done!(a);
                    done!(b);
                    set!(dst, v);
                }
                Op::Compare { op, dst, a, b } => {
                    self.compare_at(op, base, code, [dst, a, b], span!())?;
                    refresh!();
                }
                Op::Neg { dst, a } => {
                    let v = fits!(builtins::negate(get!(a)).or_else(|m| panic(span!(), m)));
                    set!(dst, v);
                }
                Op::Cast { dst, a, to } => {
                    let to = &self.prog.pool[to as usize];
                    let v = match (get!(a), to) {
                        (Value::Int(IntTy::I64, n), Value::F64(_)) => Value::F64(*n as f64),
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
                    let v = copy(item(self.prog, get!(src), get!(i), span!())?);
                    set!(dst, v);
                }
                Op::IndexTwo { dst, src, i, j } => {
                    let row = item(self.prog, get!(src), get!(i), span!())?;
                    let v = copy(item(self.prog, row, get!(j), code.spans[pc!()])?);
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
                    let v = match self.slot(base, &code.paths[path as usize])? {
                        Slot::Value(v) => take(v),
                        Slot::Byte(b) => byte_item(*b).clone(),
                    };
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
                        (Value::Bytes(a), i) => {
                            let i = index(i, a.len(), span!())?;
                            set_byte(a, i, v);
                        }
                        (Value::Map(m), k) => insert(m, k.clone(), v, span!())?,
                        _ => unreachable!("checked: only arr and map are indexed"),
                    }
                }
                Op::Set { path, val } => {
                    let v = grab!(val);
                    self.assign(base, &code.paths[path as usize], v)?;
                }
                Op::Update { op, wraps, path, val } => {
                    let by = copy(get!(val));
                    let v = match self.slot(base, &code.paths[path as usize])? {
                        Slot::Value(v) => v,
                        Slot::Byte(b) => {
                            let r = update_byte(op, wraps, b, &by).or_else(|m| panic(span!(), m));
                            if matches!(op, BinOp::Shl | BinOp::Shr) {
                                r?;
                            } else {
                                fits!(r);
                            }
                            continue;
                        }
                    };
                    match (&mut *v, &by) {
                        (Value::F64(a), Value::F64(b)) if op == BinOp::Add => *a += b,
                        (Value::F64(a), Value::F64(b)) if op == BinOp::Sub => *a -= b,
                        (Value::Short(_) | Value::Str(_), b) => v.append(builtins::text(b)),
                        _ if matches!(op, BinOp::Shl | BinOp::Shr) => {
                            *v = builtins::binary(op, v, &by).or_else(|m| panic(span!(), m))?;
                        }
                        _ if wraps && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) => {
                            *v = match (v.num(), by.num()) {
                                (Some((t, x)), Some((_, y))) => builtins::wrapping(op, t, x, y),
                                _ => builtins::binary(op, v, &by),
                            }
                            .or_else(|m| panic(span!(), m))?;
                        }
                        _ => *v = fits!(builtins::binary(op, v, &by).or_else(|m| panic(span!(), m))),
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
                Op::Map { dst, args, count } => {
                    let mut m = OrdMap::default();
                    for pair in window!(args, count).chunks_exact_mut(2) {
                        m.insert(take(&mut pair[0]), take(&mut pair[1]));
                    }
                    builtins::check_depth(span!())?;
                    set!(dst, Value::Map(share(m)));
                }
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
                Op::Format { dst, args, format } => {
                    let mut s = take(&mut self.text);
                    s.clear();
                    let mut r = args;
                    for p in &code.formats[format as usize] {
                        match p {
                            Piece::Lit(l) => s.push_str(l),
                            Piece::Value => {
                                get!(r).show(self.prog, true, &mut s);
                                done!(r);
                                r += 1;
                            }
                        }
                    }
                    builtins::check_depth(span!())?;
                    set!(dst, Value::str(s.as_str()));
                    // Its memory is used again, unless that is a lot.
                    if s.capacity() <= 1 << 16 {
                        self.text = s;
                    }
                }
                Op::Range { inclusive, dst, lo, hi } => {
                    let r = Range::new(get!(lo), (hi != NO_REG).then(|| get!(hi)), inclusive);
                    set!(dst, Value::Seq(share(Seq::Range(r))));
                }
                Op::Closure { dst, closure } => {
                    let c = &code.closures[closure as usize];
                    let v = FnVal {
                        func: c.func,
                        captures: c.copies.iter().map(|(from, to)| (*to, copy(get!(*from)))).collect(),
                        refs: c.refs.iter().map(|(from, to)| (*to, base + *from as usize)).collect(),
                    };
                    set!(dst, Value::Fn(share(v)));
                }

                Op::Call { keep, dst, args, func } => {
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
                Op::Overlap { refs } => {
                    let refs = &code.overlaps[refs as usize];
                    for (n, (a, m1)) in refs.iter().enumerate() {
                        for (b, m2) in &refs[..n] {
                            let same = |(x, y): (&Step, &Step)| match (x, y) {
                                (Step::Field(x), Step::Field(y)) => x == y,
                                (Step::Index(x, _), Step::Index(y, _)) => get!(*x) == get!(*y),
                                _ => false,
                            };
                            if (*m1 || *m2) && a.root == b.root && a.steps.iter().zip(&b.steps).all(same) {
                                return panic(span!(), "this call takes two references to the same value");
                            }
                        }
                    }
                    builtins::check_depth(span!())?;
                }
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
                        | Builtin::HttpNext
                        | Builtin::HttpLock
                        | Builtin::HttpSend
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
                            set!(r, Value::Unit);
                        }
                    }
                    set!(dst, v);
                }
                Op::Change { dst, change } => {
                    let c = &code.changes[change as usize];
                    if let Builtin::Sort | Builtin::SortByKeys = c.builtin {
                        let sorted = self.sort_own(base, c, span!())?;
                        refresh!();
                        if sorted {
                            for r in c.args..c.args + c.count {
                                set!(r, Value::Unit);
                            }
                            set!(dst, Value::Unit);
                            continue;
                        }
                    }
                    let count = c.count as usize;
                    let mut args = [const { Value::Unit }; 2];
                    for (slot, arg) in (base + c.args as usize..).zip(&mut args[..count]) {
                        *arg = take(&mut self.stack[slot]);
                    }
                    let prog = self.prog;
                    let recv = self.place(base, &c.path)?;
                    let v = builtins::change(prog, c.builtin, recv, &mut args[..count], span!())?;
                    refresh!();
                    set!(dst, v);
                }
                Op::Push { arr, val } => {
                    let v = grab!(val);
                    match (window!(arr, 1), v) {
                        ([Value::Arr(a)], v) if !matches!(v, Value::Int(IntTy::U8, _)) => unique(a).push(v),
                        ([a @ (Value::Arr(_) | Value::Bytes(_))], v) => a.push(v),
                        ([s @ (Value::Short(_) | Value::Str(_))], Value::Char(c)) => {
                            s.append(c.encode_utf8(&mut [0; 4]));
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
                            set!(r, Value::Unit);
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
                        set!(r, Value::Unit);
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
                    let f = self.frames.pop().expect("a function runs");
                    if !matches!(f.link, Link::None) {
                        self.unlink(&f);
                    }
                    for r in f.keep as Reg..top {
                        set!(r, Value::Unit);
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

                Op::RangeStart { inclusive, at, var, to } => {
                    let state = match (get!(at), get!(at + 1)) {
                        (Value::Int(t, lo), Value::Int(_, hi)) if *t != IntTy::U64 => (*lo < *hi
                            || inclusive && lo == hi)
                            .then(|| (Value::Int(*t, *lo), Value::Int(*t, *hi - !inclusive as i64))),
                        (lo, hi) => {
                            let r = Range::new(lo, Some(hi), inclusive);
                            r.last().map(|last| (r.item(r.lo), r.item(last)))
                        }
                    };
                    match state {
                        Some((first, last)) => {
                            set!(var, copy(&first));
                            set!(at, first);
                            set!(at + 1, last);
                        }
                        None => ip = op_at!(to),
                    }
                }
                Op::RangeNext { at, var, to } => {
                    let next = match (get!(at), get!(at + 1)) {
                        (Value::Int(t, i), Value::Int(_, last)) => {
                            (i != last).then(|| Value::Int(*t, i.wrapping_add(1)))
                        }
                        (i, last) if i == last => None,
                        (i, last) => {
                            let r = Range::new(i, Some(last), true);
                            Some(r.item(r.next(r.lo)))
                        }
                    };
                    if let Some(i) = next {
                        set!(var, copy(&i));
                        set!(at, i);
                        ip = op_at!(to);
                    }
                }
                Op::Iter { at } => {
                    let v = self.iterate(take!(at));
                    set!(at, v);
                    set!(at + 1, Value::Int(IntTy::I64, 0));
                }
                Op::Next { at, key, var, to } => {
                    let Value::Int(_, i) = *get!(at + 1) else {
                        unreachable!("this is the position of the loop")
                    };
                    let i = i as usize;
                    // Most loops are over an arr.
                    if let Value::Arr(a) = get!(at) {
                        if let Some(v) = a.get(i) {
                            let v = copy(v);
                            set!(at + 1, Value::Int(IntTy::I64, i as i64 + 1));
                            set!(var, v);
                            ip = op_at!(to);
                        } else {
                            set!(at, Value::Unit);
                        }
                        continue;
                    }
                    if let Value::Bytes(a) = get!(at) {
                        if let Some(b) = a.get(i) {
                            // Taken as a whole, which is much faster to read again than one written in parts.
                            let v = copy(byte_item(*b));
                            set!(at + 1, Value::Int(IntTy::I64, i as i64 + 1));
                            set!(var, v);
                            ip = op_at!(to);
                        } else {
                            set!(at, Value::Unit);
                        }
                        continue;
                    }
                    let next = match get!(at) {
                        Value::Map(m) => m.entry_from(i).map(|(i, k, v)| {
                            if key != NO_REG {
                                set!(key, copy(k));
                            }
                            (copy(v), i + 1)
                        }),
                        s @ (Value::Short(_) | Value::Str(_)) => builtins::text(s)[i..]
                            .chars()
                            .next()
                            .map(|c| (Value::Char(c), i + c.len_utf8())),
                        Value::Iter(it) => {
                            if let Iter::Call { func, at, regs: saved } = &mut *it.borrow_mut() {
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
                            self.advance(&mut it.borrow_mut(), span!())?.map(|v| (v, 0))
                        }
                        _ => unreachable!("checked: this can be looped over"),
                    };
                    match next {
                        Some((v, i)) => {
                            set!(at + 1, Value::Int(IntTy::I64, i as i64));
                            set!(var, v);
                            ip = op_at!(to);
                        }
                        None => set!(at, Value::Unit),
                    }
                }
                Op::RefNext { at, key, var, to } => {
                    let [over, Value::Int(_, i)] = window!(at, 2) else {
                        unreachable!("this is the position of the loop")
                    };
                    let next = match over {
                        Value::Arr(a) => unique(a).get_mut(*i as usize).map(take),
                        Value::Bytes(a) => a.get(*i as usize).map(|b| copy(byte_item(*b))),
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
                    let [over, Value::Int(_, i)] = window!(at, 2) else {
                        unreachable!("this is the position of the loop")
                    };
                    let n = *i as usize;
                    *i += 1;
                    put_item(over, n, v);
                }

                Op::Fail { why, a, b, msg } => {
                    let notes = match why {
                        Why::Plain => vec![],
                        Why::Compare => vec![
                            format!("left:  {}", self.show(get!(a))),
                            format!("right: {}", self.show(get!(b))),
                        ],
                        Why::Is => vec![format!("found: {}", self.show(get!(a)))],
                        Why::Panics => match get!(a) {
                            Value::Arr(notes) => notes.iter().map(|n| builtins::text(n).to_string()).collect(),
                            _ => unreachable!("`Catch` leaves notes"),
                        },
                    };
                    let msg = match msg {
                        NO_REG => "assertion failed".into(),
                        r => format!("assertion failed: {}", builtins::text(get!(r))),
                    };
                    let span = span!();
                    return Err(Box::new(Panic { span, msg, notes }));
                }
                Op::Reach { path } => {
                    self.slot(base, &code.paths[path as usize])?;
                }
                Op::Lend { at, var, path } => self.lend(at, var, path),
                Op::Unlend => self.unlend(),
                Op::Catch { dst, keeps, to } => {
                    let text = take!(dst + 1);
                    self.handlers.push(Handler {
                        frames: self.frames.len(),
                        stack: (!keeps).then(|| self.stack[..base + code.regs].to_vec()),
                        lent: self.lent.len(),
                        tasks: self.tasks.groups(),
                        dst,
                        to: to as usize,
                        text,
                    });
                }
                Op::EndCatch { dst, src } => {
                    self.handlers.pop();
                    let note = match take!(src) {
                        Value::Unit => "it did not stop with an error".into(),
                        v => format!("it did not stop with an error, and gave {}", self.show(&v)),
                    };
                    set!(dst, Value::Bool(false));
                    set!(dst + 1, Value::arr(vec![Value::str(note)]));
                }
                Op::Uncatch => {
                    self.handlers.pop();
                }
                // The math before it has a result.
                Op::OnOverflow { .. } => {}
            }
        }
    }

    // ---- operators and patterns ----

    /// Operators on other values than the usual ones. `regs` are the result and the operands.
    #[inline(never)]
    fn operator(&mut self, op: BinOp, base: usize, code: &Code, regs: [Reg; 3], span: Span) -> R<()> {
        let [dst, a, b] = regs.map(|r| base + r as usize);
        let temps = base + code.slots as usize;
        let v = match (&self.stack[a], &self.stack[b]) {
            // Text that nobody else needs grows in place.
            (Value::Short(_) | Value::Str(_), y) if a == dst || a >= temps => {
                let y = y.clone();
                let mut v = take(&mut self.stack[a]);
                v.append(builtins::text(&y));
                v
            }
            (x, y) => builtins::binary(op, x, y).or_else(|m| panic(span, m))?,
        };
        for r in [a, b] {
            if r >= temps {
                self.stack[r] = Value::Unit;
            }
        }
        self.stack[dst] = v;
        Ok(())
    }

    /// The same in an `unchecked`.
    #[inline(never)]
    fn wrapping(&mut self, op: BinOp, base: usize, code: &Code, regs: [Reg; 3], span: Span) -> R<()> {
        let [dst, a, b] = regs.map(|r| base + r as usize);
        let (Some((t, x)), Some((_, y))) = (self.stack[a].num(), self.stack[b].num()) else {
            return self.operator(op, base, code, regs, span);
        };
        let v = builtins::wrapping(op, t, x, y).or_else(|m| panic(span, m))?;
        for r in [a, b] {
            if r >= base + code.slots as usize {
                self.stack[r] = Value::Unit;
            }
        }
        self.stack[dst] = v;
        Ok(())
    }

    /// Sets the variables of a pattern and says whether the value fits it.
    #[inline(never)]
    fn matches(&mut self, base: usize, p: &Pat, v: &Value) -> bool {
        let mut bound = Vec::new();
        self.matches_with(base, p, v, &mut bound)
    }

    fn matches_with(&mut self, base: usize, p: &Pat, v: &Value, bound: &mut Vec<u32>) -> bool {
        let mark = bound.len();
        let pool = &self.prog.pool;
        let ok = match p {
            Pat::Wild => true,
            Pat::Bind(slot) => {
                self.stack[base + *slot as usize] = v.clone();
                bound.push(*slot);
                true
            }
            Pat::Lit(i) => pool[*i as usize] == *v,
            Pat::Const(i) => self.consts[*i as usize] == *v,
            Pat::Range(lo, hi, inclusive) => {
                let end = |i: u32| v.compare(&pool[i as usize]);
                lo.is_none_or(|i| end(i).is_some_and(|o| o.is_ge()))
                    && hi.is_none_or(|i| end(i).is_some_and(|o| o.is_lt() || *inclusive && o.is_eq()))
            }
            Pat::Or(alts) => alts.iter().any(|a| self.matches_with(base, a, v, bound)),
            Pat::Variant(i, parts) => match v {
                Value::Enum(_, j, payload) if *i == *j as u32 => match payload {
                    Some(vals) => parts
                        .iter()
                        .zip(vals.iter())
                        .all(|(p, v)| self.matches_with(base, p, v, bound)),
                    None => true,
                },
                _ => false,
            },
            Pat::Tuple(parts) => match v {
                Value::Tuple(vals) => parts
                    .iter()
                    .zip(vals.iter())
                    .all(|(p, v)| self.matches_with(base, p, v, bound)),
                _ => unreachable!("checked: this is a tuple"),
            },
        };
        if !ok {
            for slot in bound.drain(mark..) {
                self.stack[base + slot as usize] = Value::Unit;
            }
        }
        ok
    }

    // ---- places ----

    /// What is at a place, to be changed.
    fn slot(&mut self, base: usize, path: &Path) -> R<Slot<'_>> {
        self.walk(base, path.root, &path.steps)
    }

    /// The same where it cannot be an item of an `arr<u8>`.
    fn place(&mut self, base: usize, path: &Path) -> R<&mut Value> {
        Ok(self.slot(base, path)?.value())
    }

    fn walk(&mut self, base: usize, root: Reg, steps: &[Step]) -> R<Slot<'_>> {
        let prog = self.prog;
        let (vars, rest) = self.stack[base..].split_at_mut(root as usize + 1);
        // An index is in another register than the root, before or after it.
        let (root, vars) = vars.split_last_mut().expect("the root is in it");
        let mut v = root;
        for s in steps {
            v = match (s, v) {
                (Step::Field(i), Value::Struct(_, f) | Value::Tuple(f)) => &mut unique(f)[*i as usize],
                (Step::Index(r, span), v) => {
                    let r = *r as usize;
                    let i = if r < vars.len() {
                        &vars[r]
                    } else {
                        &rest[r - vars.len() - 1]
                    };
                    match v {
                        Value::Arr(a) => {
                            let i = index(i, a.len(), *span)?;
                            &mut unique(a)[i]
                        }
                        // A `u8` has no parts, so this is the last step.
                        Value::Bytes(a) => {
                            let i = index(i, a.len(), *span)?;
                            return Ok(Slot::Byte(&mut Rc::make_mut(a)[i]));
                        }
                        Value::Map(m) => match Rc::make_mut(m).get_mut(i) {
                            Some(v) => v,
                            None => return no_key(prog, i, *span),
                        },
                        _ => unreachable!("checked: only arr and map are indexed"),
                    }
                }
                _ => unreachable!("checked: the step fits the value"),
            };
        }
        Ok(Slot::Value(v))
    }

    #[inline(never)]
    fn assign(&mut self, base: usize, path: &Path, v: Value) -> R<()> {
        // Assigning to a new map key adds it, so the last step is not a lookup.
        if let Some((Step::Index(r, span), steps)) = path.steps.split_last() {
            let k = self.stack[base + *r as usize].clone();
            match self.walk(base, path.root, steps)?.value() {
                Value::Map(m) => insert(m, k, v, *span)?,
                Value::Arr(a) => {
                    let i = index(&k, a.len(), *span)?;
                    unique(a)[i] = v;
                }
                Value::Bytes(a) => {
                    let i = index(&k, a.len(), *span)?;
                    set_byte(a, i, v);
                }
                _ => unreachable!("checked: only arr and map are indexed"),
            }
        } else {
            *self.place(base, path)? = v;
        }
        Ok(())
    }

    // ---- calls ----

    /// The `seq` for a call of a function that uses `yield`, whose arguments are at `new`.
    fn seq(&mut self, func: u32, new: usize) -> Value {
        let slots = self.module.fns[func as usize].slots as usize;
        let args = self.stack[new..new + slots].iter_mut().map(take).collect();
        Value::Seq(share(Seq::Call { func, args }))
    }

    /// The function that implements a method of a trait for this value.
    #[inline(always)]
    fn implementation(&mut self, trait_: u32, method: u32, head: Head) -> u32 {
        let n = match head {
            Head::Adt(id) => id as usize + 16,
            Head::Int(t) => t as usize,
            _ => 10,
        };
        let place = (n + 31 * trait_ as usize) % IMPLS;
        let fns = match self.impls[place] {
            Some((t, h, fns)) if t == trait_ && h == head => fns,
            _ => {
                let fns = self.prog.impls[&(trait_, head)].as_slice();
                self.impls[place] = Some((trait_, head, fns));
                fns
            }
        };
        fns[method as usize]
    }

    /// What some functions do when they return.
    #[inline(never)]
    fn unlink(&mut self, f: &Frame) {
        match &f.link {
            Link::None | Link::Own => {}
            Link::Closure(c) => {
                for (r, home) in &c.refs {
                    self.stack[*home] = take(&mut self.stack[f.base + *r as usize]);
                }
            }
            Link::Seq(_) => {
                // The loop goes on after its `Next`, as it does when there are no more items.
                let caller = self.frames.last().expect("a loop takes the items");
                if let Op::Next { at, .. } = caller.code.ops[caller.pc - 1] {
                    self.stack[caller.base + at as usize] = Value::Unit;
                }
            }
        }
    }

    // ---- loops ----

    /// The state of a loop over this value.
    fn iterate(&self, mut v: Value) -> Value {
        loop {
            if let Some((lo, hi, inclusive)) = v.as_range() {
                return Value::Iter(share(RefCell::new(Range::new(lo, hi, inclusive).into())));
            }
            let Value::Seq(s) = &v else {
                return v;
            };
            let it = match &***s {
                Seq::Items(items) => {
                    v = items.clone();
                    continue;
                }
                Seq::Graphemes(s) => Iter::Graphemes(s.clone(), 0),
                Seq::Range(r) => (*r).into(),
                Seq::Call { func, args } => {
                    let mut regs = Vec::with_capacity(self.module.fns[*func as usize].regs);
                    regs.extend_from_slice(args);
                    regs.resize_with(regs.capacity(), Value::default);
                    Iter::Call {
                        func: *func,
                        at: 0,
                        regs,
                    }
                }
            };
            return Value::Iter(share(RefCell::new(it)));
        }
    }

    /// The next item of a `seq` that no function makes.
    fn advance(&self, it: &mut Iter, span: Span) -> R<Option<Value>> {
        Ok(match it {
            Iter::Graphemes(s, at) => builtins::text(s)[*at..].graphemes(true).next().map(|g| {
                *at += g.len();
                Value::str(g)
            }),
            Iter::Range(r, state) => match *state {
                Some((i, last)) => {
                    *state = (i != last).then(|| (r.next(i), last));
                    Some(r.item(i))
                }
                None if r.open => {
                    let name = r.ty.map_or("char", IntTy::name);
                    let last = self.show(&r.item(r.hi));
                    return panic(span, format!("this range has no end, but `{name}` stops at {last}"));
                }
                None => None,
            },
            Iter::Call { .. } => unreachable!("`Next` runs the function"),
        })
    }

    // ---- values with an `==` of their own ----

    /// `==` for values that may hold a NaN, or a type that implements `Eq`.
    fn equal(&mut self, a: &Value, b: &Value, span: Span) -> R<bool> {
        let mut own = Own {
            vm: self,
            span,
            error: None,
        };
        let same = a.equals(b, &mut own);
        if let Some(e) = own.error {
            return Err(e);
        }
        builtins::check_depth(span)?;
        Ok(same)
    }

    /// Runs one of these, whose arguments are in the registers from `args` on. Gives nothing if the task
    /// has to wait for it.
    #[inline(never)]
    fn wait_or_run(&mut self, b: Builtin, args: usize, span: Span) -> R<Option<Value>> {
        if b.waits() {
            return self.wait(b, args, span);
        }
        let v = self.stack[args].clone();
        Ok(Some(match (b, &v) {
            (Builtin::ArrContains(Some(place)), Value::Arr(items)) => {
                let item = self.stack[args + 1].clone();
                Value::Bool(if self.prog.in_full[place as usize] {
                    self.contains(items, &item, span)?
                } else {
                    let found = items.contains(&item);
                    builtins::check_depth(span)?;
                    found
                })
            }
            // No program decides what is equal here.
            (Builtin::ArrContains(_), Value::Bytes(items)) => {
                Value::Bool(items.contains(&self.stack[args + 1].as_byte()))
            }
            (Builtin::HttpReply, _) => {
                let request = self.stack[args + 1].clone();
                self.http_reply(&v, &request, span)?
            }
            _ => self.http_step(b, &v, span)?,
        }))
    }

    /// `contains?` for values that take `equal`.
    fn contains(&mut self, items: &[Value], v: &Value, span: Span) -> R<bool> {
        for item in items.iter() {
            if self.equal(item, v, span)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ---- the order of values that implement `Sortable` ----

    pub fn check_stack(&self, span: Span) -> R<()> {
        if deep::is_low() {
            return panic(span, "stack overflow: calls are nested too deeply");
        }
        Ok(())
    }

    /// Calls a function that takes its arguments by value, above the registers of the running one.
    pub fn call_with(&mut self, func: u32, args: &[Value], span: Span) -> R<Value> {
        self.check_stack(span)?;
        let f = self.frames.last().expect("a function runs");
        let new = f.base + f.code.regs;
        let code = &self.module.fns[func as usize];
        self.reserve(new + code.regs, span)?;
        self.stack[new..new + args.len()].clone_from_slice(args);
        self.run_at(code, new)
    }

    /// The value with its `order` in place of everything that has one. What is left has a built-in
    /// order.
    fn key(&mut self, v: &Value, span: Span) -> R<Value> {
        Ok(match v {
            v if !v.has_own_order() => v.clone(),
            Value::Arr(items) => Value::arr(self.keys(items, span)?),
            Value::Tuple(parts) => Value::Tuple(share(self.keys(parts, span)?)),
            _ => {
                let order = self.implementation(SORTABLE, 0, v.head().expect("checked: this is Sortable"));
                let by = self.call_with(order, from_ref(v), span)?;
                // It may be sorted by something that has an `order` as well.
                self.key(&by, span)?
            }
        })
    }

    fn keys(&mut self, vs: &[Value], span: Span) -> R<Vec<Value>> {
        vs.iter().map(|v| self.key(v, span)).collect()
    }

    /// Whether two registers are equal, where that takes `equal`. This uses up temporaries.
    #[inline(never)]
    fn same_at(&mut self, base: usize, code: &Code, regs: [Reg; 2], span: Span) -> R<bool> {
        let [a, b] = regs.map(|r| base + r as usize);
        let same = if self.prog.own_equal {
            let (x, y) = (self.stack[a].clone(), self.stack[b].clone());
            self.equal(&x, &y, span)?
        } else {
            // Nothing runs, so the values can stay where they are.
            let same = self.stack[a].equals(&self.stack[b], &mut InFull);
            builtins::check_depth(span)?;
            same
        };
        for r in [a, b] {
            if r >= base + code.slots as usize {
                self.stack[r] = Value::Unit;
            }
        }
        Ok(same)
    }

    /// Compares two registers by their order, which may run functions of the program, or as `same_at`.
    #[inline(never)]
    fn compare_at(&mut self, op: BinOp, base: usize, code: &Code, regs: [Reg; 3], span: Span) -> R<()> {
        if let BinOp::Eq | BinOp::Ne = op {
            let same = self.same_at(base, code, [regs[1], regs[2]], span)?;
            self.stack[base + regs[0] as usize] = Value::Bool(same == (op == BinOp::Eq));
            return Ok(());
        }
        let [dst, a, b] = regs.map(|r| base + r as usize);
        let (x, y) = (self.stack[a].clone(), self.stack[b].clone());
        let holds = self.compare(op, &x, &y, span)?;
        for r in [a, b] {
            if r >= base + code.slots as usize {
                self.stack[r] = Value::Unit;
            }
        }
        self.stack[dst] = Value::Bool(holds);
        Ok(())
    }

    fn compare(&mut self, op: BinOp, a: &Value, b: &Value, span: Span) -> R<bool> {
        let (a, b) = (self.key(a, span)?, self.key(b, span)?);
        Ok(builtins::binary(op, &a, &b) == Ok(Value::Bool(true)))
    }

    /// Sorts an arr if the program decides the order, or else says that it does not. An error
    /// leaves the arr as it was.
    fn sort_own(&mut self, base: usize, c: &Change, span: Span) -> R<bool> {
        let by = if c.count > 0 {
            self.stack[base + c.args as usize].clone()
        } else {
            self.place(base, &c.path)?.clone()
        };
        let Value::Arr(by) = by else {
            return Ok(false);
        };
        if !by.iter().any(Value::has_own_order) {
            return Ok(false);
        }
        let keys = Value::arr(self.keys(&by, span)?);
        drop(by);
        let prog = self.prog;
        builtins::change(prog, Builtin::SortByKeys, self.place(base, &c.path)?, &mut [keys], span)?;
        Ok(true)
    }
}

/// Compares values with the functions of the program where their types implement `Eq`.
struct Own<'v, 'm> {
    vm: &'v mut Vm<'m>,
    span: Span,
    /// What stopped it. The rest is not compared then.
    error: Option<Fail>,
}

impl Equality for Own<'_, '_> {
    const SHARED: bool = false;

    fn own(&mut self, adt: u32, a: &Value, b: &Value) -> Option<bool> {
        let equal = self.vm.prog.adts[adt as usize].equal?;
        if self.error.is_some() {
            return Some(false);
        }
        match self.vm.call_with(equal, &[a.clone(), b.clone()], self.span) {
            Ok(v) => Some(matches!(v, Value::Bool(true))),
            Err(e) => {
                self.error = Some(e);
                Some(false)
            }
        }
    }
}

/// Where to go on after an error of math, if it is an overflow in a `checked`. `next` is the
/// operation after the math.
#[cold]
#[inline(never)]
fn after_overflow(error: Fail, next: &Op) -> R<u32> {
    match next {
        Op::OnOverflow { to } if error.msg != builtins::BY_ZERO => Ok(*to),
        _ => Err(error),
    }
}

/// `a op n`, where the usual case has failed or is not this one.
#[cold]
#[inline(never)]
fn with_int(op: BinOp, a: &Value, n: i32, span: Span) -> R<Value> {
    let t = match a {
        Value::Int(t, _) => *t,
        Value::Dur(_) => IntTy::I64,
        _ => unreachable!("only integers of up to 64 bits and dur have small literals"),
    };
    builtins::binary(op, a, &Value::Int(t, n as i64)).or_else(|m| panic(span, m))
}

/// A place that can be changed.
enum Slot<'v> {
    Value(&'v mut Value),
    /// An item of an `arr<u8>`.
    Byte(&'v mut u8),
}

impl<'v> Slot<'v> {
    fn value(self) -> &'v mut Value {
        match self {
            Slot::Value(v) => v,
            Slot::Byte(_) => unreachable!("checked: this is no u8"),
        }
    }
}

/// The items of an arr or the parts of a value, to be changed. They are copied first if
/// others share them.
#[inline(always)]
fn unique(v: &mut Shared<Vec<Value>>) -> &mut Vec<Value> {
    &mut *Rc::make_mut(v)
}

// These two are not part of the main loop, as that is slower with more in it.

/// `op=` for an item of an `arr<u8>`.
#[inline(never)]
fn update_byte(op: BinOp, wraps: bool, b: &mut u8, by: &Value) -> Result<(), String> {
    let v = match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div if wraps => {
            builtins::wrapping(op, IntTy::U8, *b as i128, by.as_byte() as i128)?
        }
        _ => builtins::binary(op, byte_item(*b), by)?,
    };
    *b = v.as_byte();
    Ok(())
}

#[inline(never)]
fn set_byte(a: &mut Rc<Vec<u8>>, i: usize, v: Value) {
    Rc::make_mut(a)[i] = v.as_byte();
}

/// Gives an item back that a loop had taken.
#[inline(always)]
fn put_item(over: &mut Value, n: usize, item: Value) {
    match over {
        Value::Arr(a) => unique(a)[n] = item,
        Value::Bytes(a) => {
            // After an error, it can be with a function that has not given it back.
            if let Value::Int(_, b) = item {
                Rc::make_mut(a)[n] = b as u8;
            }
        }
        Value::Map(m) => *entry(m, n).expect("the item came from here") = item,
        _ => unreachable!("checked: this can be looped over"),
    }
}

/// Sets the value of a key.
#[inline(always)]
fn insert(m: &mut Shared<OrdMap>, k: Value, v: Value, span: Span) -> R<()> {
    Rc::make_mut(m).insert(k, v);
    builtins::check_depth(span)
}

fn entry(m: &mut Shared<OrdMap>, i: usize) -> Option<&mut Value> {
    Rc::make_mut(m).entry_mut(i)?.as_mut().map(|(_, v)| v)
}

/// The item of an arr or a map.
#[inline(always)]
fn item<'v>(prog: &Program, v: &'v Value, i: &Value, span: Span) -> R<&'v Value> {
    match (v, i) {
        (Value::Arr(a), i) => {
            // A negative number becomes a large one, and is out of range too.
            if let Value::Int(_, n) = i
                && let Some(v) = a.get(*n as usize)
            {
                return Ok(v);
            }
            Ok(&a[index(i, a.len(), span)?])
        }
        (Value::Bytes(a), i) => Ok(byte_item(a[index(i, a.len(), span)?])),
        (Value::Map(m), k) => match m.get(k) {
            Some(v) => Ok(v),
            None => no_key(prog, k, span),
        },
        _ => unreachable!("checked: only arr and map are indexed"),
    }
}

#[cold]
fn no_key<T>(prog: &Program, k: &Value, span: Span) -> R<T> {
    // The search may have stopped early.
    builtins::check_depth(span)?;
    panic(span, format!("the map has no key {}", shown(prog, k)))
}

/// Checks an index against a length.
#[inline]
pub fn index(i: &Value, len: usize, span: Span) -> R<usize> {
    if let Value::Int(_, n) = i
        && (*n as usize) < len
    {
        return Ok(*n as usize);
    }
    let (t, v) = i.num().expect("checked: an index is an integer");
    let (neg, mag) = t.parts(v);
    if neg || mag >= len as u128 {
        let sign = if neg { "-" } else { "" };
        return panic(span, format!("index {sign}{mag} is out of range for length {len}"));
    }
    Ok(mag as usize)
}

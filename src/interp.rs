//! Runs a checked program by walking its tree.
//!
//! A `&@` argument is moved into the callee's frame for the call and moved back
//! afterwards. Nothing else can see the value in between, so this behaves like
//! a reference, and the value stays unshared and can be changed in place.

use crate::ast::BinOp;
use crate::builtins;
use crate::ir::*;
use crate::source::{Diag, Span};
use crate::types::*;
use crate::uuid;
use crate::value::{FnVal, OrdMap, Range, Seq, Value};
use std::cmp::Ordering;
use std::io::Write;
use std::mem::take;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

/// How much of the thread's stack a program may use.
pub const STACK_SIZE: usize = 256 << 20;
const STACK_LIMIT: usize = STACK_SIZE - (32 << 20);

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

/// Why an expression did not produce a value.
pub enum Flow {
    /// How many loops to pass before the one that ends, and the value it gives.
    Break(u32, Value),
    Continue(u32),
    Return(Value),
    /// The body of the loop with this number ended early, in the given way,
    /// so the `seq` it loops over stops too.
    Stop(usize, Box<Flow>),
    Panic(Box<Panic>),
}

impl Flow {
    /// What a loop that this passes through hands to the code around it.
    fn past_loop(self) -> Flow {
        match self {
            Flow::Break(n, v) => Flow::Break(n - 1, v),
            Flow::Continue(n) => Flow::Continue(n - 1),
            f => f,
        }
    }
}

type R<T> = Result<T, Flow>;

pub fn panic<T>(span: Span, msg: impl Into<String>) -> R<T> {
    let (msg, notes) = (msg.into(), vec![]);
    Err(Flow::Panic(Box::new(Panic { span, msg, notes })))
}

/// A `Place` whose indices have been worked out.
struct Target {
    slot: usize,
    steps: Vec<At>,
}

enum At {
    Field(u32),
    Index(Value, Span),
}

impl At {
    fn same(&self, other: &At) -> bool {
        match (self, other) {
            (At::Field(a), At::Field(b)) => a == b,
            (At::Index(a, _), At::Index(b, _)) => a == b,
            _ => false,
        }
    }
}

pub struct Interp<'p> {
    pub prog: &'p Program,
    pub out: &'p mut dyn Write,
    /// The locals of every running function.
    stack: Vec<Value>,
    base: usize,
    consts: Vec<Value>,
    native_base: usize,
    /// The loop that takes what the running function yields.
    sink: Option<Rc<Sink<'p>>>,
    loops: usize,
    pub uuids: uuid::V7,
}

/// A loop over a `seq`. Its body runs inside the `yield` that feeds it.
struct Sink<'p> {
    id: usize,
    base: usize,
    body: &'p For,
    outer: Option<Rc<Sink<'p>>>,
}

fn native_sp() -> usize {
    let x = 0u8;
    &x as *const u8 as usize
}

/// Runs `main`. An `Err` it returns is an error of the program.
pub fn run(prog: &Program, out: &mut dyn Write) -> Result<(), Panic> {
    let (main, call) = prog.main.as_ref().expect("checked: there is a `main` to run");
    let v = start(prog, out, *main, call)?;
    if let Value::Enum(RESULT, variant, Some(e)) = v
        && variant as u32 == ERR {
        let mut msg = String::from("main returned err(");
        e[0].show(prog, false, &mut msg);
        return Err(Panic {
            span: call.span,
            msg: msg + ")",
            notes: vec![],
        });
    }
    Ok(())
}

/// Runs one test. It shares nothing with the others.
pub fn run_test(prog: &Program, test: &Test, out: &mut dyn Write) -> Result<(), Panic> {
    start(prog, out, test.func, &test.call).map(|_| ())
}

fn start(prog: &Program, out: &mut dyn Write, func: u32, call: &Call) -> Result<Value, Panic> {
    let mut it = Interp {
        prog,
        out,
        stack: vec![],
        base: 0,
        consts: vec![],
        native_base: native_sp(),
        sink: None,
        loops: 0,
        uuids: uuid::V7::default(),
    };
    let stop = |f| match f {
        Flow::Panic(p) => *p,
        _ => unreachable!("checked: control flow stays inside functions"),
    };
    for (e, slots) in &prog.consts {
        it.stack.resize(*slots as usize, Value::Unit);
        let v = it.eval(e).map_err(stop)?;
        it.consts.push(v);
        it.stack.clear();
    }
    it.call_args(call, None, |_, _| func).map_err(stop)
}

impl<'p> Interp<'p> {
    pub fn show(&self, v: &Value) -> String {
        let mut s = String::new();
        v.show(self.prog, true, &mut s);
        s
    }

    fn show_quoted(&self, v: &Value) -> String {
        let mut s = String::new();
        v.show(self.prog, false, &mut s);
        s
    }

    // ---- places ----

    fn target(&mut self, p: &'p Place) -> R<Target> {
        let slot = self.base + p.slot as usize;
        let mut steps = Vec::with_capacity(p.steps.len());
        for s in &p.steps {
            steps.push(match s {
                Step::Field(i) => At::Field(*i),
                Step::Index(e, span) => At::Index(self.eval(e)?, *span),
            });
        }
        Ok(Target { slot, steps })
    }

    fn no_key<T>(&self, k: &Value, span: Span) -> R<T> {
        panic(span, format!("the map has no key {}", self.show_quoted(k)))
    }

    fn step_ref<'v>(&self, v: &'v Value, at: &At) -> R<&'v Value> {
        match (v, at) {
            (Value::Struct(_, f) | Value::Tuple(f), At::Field(i)) => Ok(&f[*i as usize]),
            (Value::Arr(a), At::Index(i, span)) => Ok(&a[index(i, a.len(), *span)?]),
            (Value::Map(m), At::Index(k, span)) => match m.get(k) {
                Some(v) => Ok(v),
                None => self.no_key(k, *span),
            },
            _ => unreachable!("checked: the step fits the value"),
        }
    }

    fn get_mut(&mut self, t: &Target) -> R<&mut Value> {
        self.walk_mut(t.slot, &t.steps)
    }

    fn walk_mut(&mut self, slot: usize, steps: &[At]) -> R<&mut Value> {
        let prog = self.prog;
        let mut v = &mut self.stack[slot];
        for at in steps {
            v = match (v, at) {
                (Value::Struct(_, f) | Value::Tuple(f), At::Field(i)) => &mut Rc::make_mut(f)[*i as usize],
                (Value::Arr(a), At::Index(i, span)) => {
                    let i = index(i, a.len(), *span)?;
                    &mut Rc::make_mut(a)[i]
                }
                (Value::Map(m), At::Index(k, span)) => match Rc::make_mut(m).get_mut(k) {
                    Some(v) => v,
                    None => {
                        let mut s = String::new();
                        k.show(prog, false, &mut s);
                        return panic(*span, format!("the map has no key {s}"));
                    }
                },
                _ => unreachable!("checked: the step fits the value"),
            };
        }
        Ok(v)
    }

    fn load(&mut self, p: &'p Place) -> R<Value> {
        let slot = self.base + p.slot as usize;
        match p.steps.as_slice() {
            [] => Ok(self.stack[slot].clone()),
            [Step::Index(e, span)] => {
                let at = At::Index(self.eval(e)?, *span);
                self.step_ref(&self.stack[slot], &at).cloned()
            }
            steps if steps.iter().all(|s| matches!(s, Step::Field(_))) => {
                let mut v = &self.stack[slot];
                for s in steps {
                    if let (Value::Struct(_, f) | Value::Tuple(f), Step::Field(i)) = (v, s) {
                        v = &f[*i as usize];
                    }
                }
                Ok(v.clone())
            }
            _ => {
                let t = self.target(p)?;
                self.load_target(&t)
            }
        }
    }

    fn load_target(&self, t: &Target) -> R<Value> {
        let mut v = &self.stack[t.slot];
        for at in &t.steps {
            v = self.step_ref(v, at)?;
        }
        Ok(v.clone())
    }

    #[inline(never)]
    fn assign(&mut self, p: &'p Place, v: Value) -> R<()> {
        let mut t = self.target(p)?;
        // Assigning to a new map key adds it, so the last step is not a lookup.
        if let Some(At::Index(..)) = t.steps.last() {
            let Some(At::Index(k, span)) = t.steps.pop() else {
                unreachable!()
            };
            match self.get_mut(&t)? {
                Value::Map(m) => Rc::make_mut(m).insert(k, v),
                Value::Arr(a) => {
                    let i = index(&k, a.len(), span)?;
                    Rc::make_mut(a)[i] = v;
                }
                _ => unreachable!("checked: only arr and map are indexed"),
            }
            return Ok(());
        }
        *self.get_mut(&t)? = v;
        Ok(())
    }

    fn assign_parts(&mut self, to: &'p Dest, v: Value) -> R<()> {
        match (to, v) {
            (Dest::Skip, _) => Ok(()),
            (Dest::Place(p), v) => self.assign(p, v),
            (Dest::Parts(to), Value::Tuple(vals)) => {
                let vals = Rc::unwrap_or_clone(vals);
                to.iter().zip(vals).try_for_each(|(t, v)| self.assign_parts(t, v))
            }
            _ => unreachable!("checked: this is a tuple"),
        }
    }

    fn assign_op(&mut self, p: &'p Place, op: BinOp, rhs: Value, span: Span) -> R<()> {
        let apply = |v: &mut Value| -> R<()> {
            match (&mut *v, &rhs) {
                (Value::Str(a), Value::Str(b)) => Rc::make_mut(a).push_str(b),
                _ => *v = builtins::arith(op, v, &rhs).or_else(|m| panic(span, m))?,
            }
            Ok(())
        };
        if p.steps.is_empty() {
            let slot = self.base + p.slot as usize;
            return apply(&mut self.stack[slot]);
        }
        let t = self.target(p)?;
        apply(self.get_mut(&t)?)
    }

    // ---- calls ----

    fn check_stack(&self, span: Span) -> R<()> {
        if self.native_base.abs_diff(native_sp()) > STACK_LIMIT {
            return panic(span, "stack overflow: calls are nested too deeply");
        }
        Ok(())
    }

    #[inline(never)]
    fn call_args(
        &mut self,
        call: &'p Call,
        closure: Option<&FnVal>,
        pick: impl FnOnce(&Self, usize) -> u32,
    ) -> R<Value> {
        self.check_stack(call.span)?;
        let frame = self.stack.len();
        let r = self.call_in(frame, call, closure, pick);
        self.stack.truncate(frame);
        match r {
            // Blame the caller, not the prelude's own source.
            Err(Flow::Panic(mut p)) if p.span.start < self.prog.user_start => {
                p.span = call.span;
                Err(Flow::Panic(p))
            }
            r => r,
        }
    }

    fn call_in(
        &mut self,
        frame: usize,
        call: &'p Call,
        closure: Option<&FnVal>,
        pick: impl FnOnce(&Self, usize) -> u32,
    ) -> R<Value> {
        let mut refs: Vec<(usize, Target, bool)> = Vec::new();
        for (i, a) in call.args.iter().enumerate() {
            let v = match a {
                // A `return` in here leaves the caller, not the function being called.
                Arg::Value(e) => self.eval(e)?,
                Arg::Ref { place, mutable } => {
                    let t = self.target(place)?;
                    let v = if *mutable { Value::Unit } else { self.load_target(&t)? };
                    if *mutable || call.check_overlap {
                        refs.push((i, t, *mutable));
                    }
                    v
                }
            };
            self.stack.push(v);
        }
        if call.check_overlap {
            for (n, (_, a, m1)) in refs.iter().enumerate() {
                for (_, b, m2) in &refs[..n] {
                    let overlaps = a.slot == b.slot && a.steps.iter().zip(&b.steps).all(|(x, y)| x.same(y));
                    if (*m1 || *m2) && overlaps {
                        return panic(call.span, "this call takes two references to the same value");
                    }
                }
            }
        }
        for (i, t, mutable) in &refs {
            if *mutable {
                self.stack[frame + i] = take(self.get_mut(t)?);
            }
        }
        let prog = self.prog;
        let func = pick(self, frame);
        let f = &prog.fns[func as usize];
        self.stack.resize(frame + f.slots as usize, Value::Unit);
        if let Some(c) = closure {
            for (slot, v) in &c.captures {
                self.stack[frame + *slot as usize] = v.clone();
            }
            // The function that has the variable is waiting for this call, so it won't miss it.
            for (slot, home) in &c.refs {
                self.stack[frame + *slot as usize] = take(&mut self.stack[*home]);
            }
        }
        if f.generator {
            let args = self.stack.split_off(frame);
            return Ok(Value::Seq(Rc::new(Seq::Call { func, args })));
        }
        let base = std::mem::replace(&mut self.base, frame);
        let r = self.eval(&f.body);
        self.base = base;
        let v = match r {
            Ok(v) | Err(Flow::Return(v)) => v,
            Err(f) => return Err(f),
        };
        for (slot, home) in closure.iter().flat_map(|c| &c.refs) {
            self.stack[*home] = take(&mut self.stack[frame + *slot as usize]);
        }
        for (i, t, mutable) in &refs {
            if *mutable {
                let v = take(&mut self.stack[frame + i]);
                *self.get_mut(t)? = v;
            }
        }
        Ok(v)
    }

    // ---- expressions ----

    /// The value of a literal or a whole variable, without copying it.
    #[inline]
    fn at_hand(&self, e: &Expr) -> Option<&Value> {
        match e {
            Expr::Lit(i) => Some(&self.prog.pool[*i as usize]),
            Expr::Load(p) if p.steps.is_empty() => Some(&self.stack[self.base + p.slot as usize]),
            _ => None,
        }
    }

    fn boolean(&mut self, e: &'p Expr) -> R<bool> {
        match self.eval(e)? {
            Value::Bool(b) => Ok(b),
            _ => unreachable!("checked: this is a bool"),
        }
    }

    /// Stops the program unless `cond` holds. For a comparison it shows both sides.
    fn assert(&mut self, cond: &'p Expr, msg: Option<&'p Expr>, span: Span) -> R<Value> {
        use BinOp::{Eq, Ge, Gt, Le, Lt, Ne};
        let mut notes = vec![];
        let holds = match cond {
            Expr::Binary(op @ (Eq | Ne | Lt | Le | Gt | Ge), l, r, at) => {
                let (l, r) = (self.eval(l)?, self.eval(r)?);
                let holds = builtins::binary(*op, &l, &r).or_else(|m| panic(*at, m))? == Value::Bool(true);
                if !holds {
                    notes.push(format!("left:  {}", self.show_quoted(&l)));
                    notes.push(format!("right: {}", self.show_quoted(&r)));
                }
                holds
            }
            Expr::Compare(op, l, r, at) => {
                let (l, r) = (self.eval(l)?, self.eval(r)?);
                let holds = self.compare(*op, &l, &r, *at)?;
                if !holds {
                    notes.push(format!("left:  {}", self.show_quoted(&l)));
                    notes.push(format!("right: {}", self.show_quoted(&r)));
                }
                holds
            }
            Expr::Is(value, pat) => {
                let v = self.eval(value)?;
                let holds = self.matches(pat, &v);
                if !holds {
                    notes.push(format!("found: {}", self.show_quoted(&v)));
                }
                holds
            }
            Expr::Panics(code, text) => {
                let result = self.panics(code, text.as_deref())?;
                let holds = result.is_ok();
                notes.extend(result.err().into_iter().flatten());
                holds
            }
            _ => self.boolean(cond)?,
        };
        if holds {
            return Ok(Value::Unit);
        }
        let msg = match msg {
            Some(m) => format!("assertion failed: {}", builtins::text(&self.eval(m)?)),
            None => "assertion failed".into(),
        };
        Err(Flow::Panic(Box::new(Panic { span, msg, notes })))
    }

    /// Whether `code` stops with an error, whose message must be `text`, or else what happened instead.
    /// After an error the test goes on as if the code never ran.
    fn panics(&mut self, code: &'p Expr, text: Option<&'p Expr>) -> R<Result<(), Vec<String>>> {
        let text = match text {
            Some(t) => Some(self.eval(t)?),
            None => None,
        };
        // Code that stops half way leaves gaps where it had taken values out of variables.
        let (stack, base, sink) = (self.stack.clone(), self.base, self.sink.clone());
        let p = match self.eval(code) {
            Err(Flow::Panic(p)) => p,
            Err(flow) => return Err(flow),
            Ok(Value::Unit) => return Ok(Err(vec!["it did not stop with an error".into()])),
            Ok(v) => {
                let v = self.show_quoted(&v);
                return Ok(Err(vec![format!("it did not stop with an error, and gave {v}")]));
            }
        };
        (self.stack, self.base, self.sink) = (stack, base, sink);
        Ok(match text {
            Some(t) if p.msg != builtins::text(&t) => Err(vec![
                format!("expected message: {}", self.show_quoted(&t)),
                format!("found message:    {}", self.show_quoted(&Value::str(p.msg))),
            ]),
            _ => Ok(()),
        })
    }

    fn list(&mut self, es: &'p [Expr]) -> R<Vec<Value>> {
        es.iter().map(|e| self.eval(e)).collect()
    }

    pub fn eval(&mut self, e: &'p Expr) -> R<Value> {
        match e {
            Expr::Unit => Ok(Value::Unit),
            Expr::Lit(i) => Ok(self.prog.pool[*i as usize].clone()),
            Expr::Const(i) => Ok(self.consts[*i as usize].clone()),
            Expr::Load(p) => self.load(p),
            Expr::Call(f, call) => self.call_args(call, None, |_, _| *f),
            Expr::CallValue(f, call) => match self.eval(f)? {
                Value::Fn(f) => self.call_args(call, Some(&f), |_, _| f.func),
                _ => unreachable!("checked: this is a function"),
            },
            Expr::TraitCall(t, m, call) => self.call_args(call, None, |it, recv| {
                let head = it.stack[recv].head().expect("checked: the type implements the trait");
                it.prog.impls[&(*t, head)][*m as usize]
            }),
            Expr::Binary(op, l, r, span) => {
                // Most operands are literals and variables, which need no copy.
                let result = match (self.at_hand(l), self.at_hand(r)) {
                    (Some(l), Some(r)) => builtins::binary(*op, l, r),
                    (None, Some(_)) => {
                        let l = self.eval(l)?;
                        builtins::binary(*op, &l, self.at_hand(r).expect("checked just above"))
                    }
                    _ => {
                        let l = self.eval(l)?;
                        let r = self.eval(r)?;
                        builtins::binary(*op, &l, &r)
                    }
                };
                result.or_else(|m| panic(*span, m))
            }
            Expr::Compare(op, l, r, span) => {
                let l = self.eval(l)?;
                let r = self.eval(r)?;
                Ok(Value::Bool(self.compare(*op, &l, &r, *span)?))
            }
            Expr::And(l, r) => Ok(Value::Bool(self.boolean(l)? && self.boolean(r)?)),
            Expr::Or(l, r) => Ok(Value::Bool(self.boolean(l)? || self.boolean(r)?)),
            Expr::Not(x) => Ok(Value::Bool(!self.boolean(x)?)),
            Expr::If(c, a, b) => {
                if self.boolean(c)? {
                    self.eval(a)
                } else if let Some(b) = b {
                    self.eval(b)
                } else {
                    Ok(Value::Unit)
                }
            }
            Expr::Block(es) => {
                let mut v = Value::Unit;
                for e in es {
                    v = self.eval(e)?;
                }
                Ok(v)
            }
            Expr::Drop(e) => self.eval(e).map(|_| Value::Unit),
            Expr::Let(slot, e) => {
                let v = self.eval(e)?;
                let i = self.base + *slot as usize;
                self.stack[i] = v;
                Ok(Value::Unit)
            }
            Expr::Assign(p, e) => {
                let v = self.eval(e)?;
                if p.steps.is_empty() {
                    let i = self.base + p.slot as usize;
                    self.stack[i] = v;
                } else {
                    self.assign(p, v)?;
                }
                Ok(Value::Unit)
            }
            Expr::AssignOp(p, op, e, span) => {
                let v = self.eval(e)?;
                self.assign_op(p, *op, v, *span)?;
                Ok(Value::Unit)
            }
            Expr::Match(v, arms) => {
                let v = self.eval(v)?;
                for (pat, guard, body) in arms {
                    if self.matches(pat, &v)
                        && match guard {
                            Some(g) => self.boolean(g)?,
                            None => true,
                        }
                    {
                        drop(v);
                        return self.eval(body);
                    }
                }
                unreachable!("checked: a match covers every value")
            }
            Expr::Return(e) => {
                let v = self.eval(e)?;
                Err(Flow::Return(v))
            }
            Expr::Yield(e) => {
                let v = self.eval(e)?;
                self.give(v)
            }
            Expr::Break(n, value) => {
                let v = match value {
                    Some(e) => self.eval(e)?,
                    None => Value::Unit,
                };
                Err(Flow::Break(*n, v))
            }
            Expr::Continue(n) => Err(Flow::Continue(*n)),
            Expr::Loop(body) => loop {
                match self.eval(body) {
                    Ok(_) | Err(Flow::Continue(0)) => {}
                    Err(Flow::Break(0, v)) => return Ok(v),
                    Err(f) => return Err(f.past_loop()),
                }
            },
            Expr::While(c, body) => {
                while self.boolean(c)? {
                    if self.stops(body)? {
                        break;
                    }
                }
                Ok(Value::Unit)
            }
            Expr::ForRange {
                slot,
                lo,
                hi,
                inclusive,
                body,
            } => self.for_range(*slot, lo, hi, *inclusive, body),
            Expr::For(over, f) => self.for_each(over, f),
            Expr::ForRef(place, f) => self.for_ref(place, f),
            Expr::Builtin(b, args, span) => {
                let args = self.list(args)?;
                self.builtin(*b, args, *span)
            }
            Expr::BuiltinMut(b, place, args, span) => self.builtin_mut(*b, place, args, *span),
            _ => self.build(e),
        }
    }

    /// The less frequent expressions, kept apart so `eval` uses less stack.
    #[inline(never)]
    fn build(&mut self, e: &'p Expr) -> R<Value> {
        Ok(match e {
            Expr::Interp(pieces) => {
                let mut s = String::new();
                for p in pieces {
                    match p {
                        Piece::Lit(l) => s.push_str(l),
                        Piece::Expr(e) => {
                            let v = self.eval(e)?;
                            v.show(self.prog, true, &mut s);
                        }
                    }
                }
                Value::str(s)
            }
            Expr::Arr(es) => Value::arr(self.list(es)?),
            Expr::Tuple(es) => Value::Tuple(Rc::new(self.list(es)?)),
            Expr::Range(lo, hi, inclusive) => {
                Value::Seq(Rc::new(Seq::Range(self.range(lo, hi.as_deref(), *inclusive)?)))
            }
            Expr::Is(value, pat) => {
                let v = self.eval(value)?;
                Value::Bool(self.matches(pat, &v))
            }
            Expr::Assert(cond, msg, span) => self.assert(cond, msg.as_deref(), *span)?,
            Expr::Panics(code, text) => Value::Bool(self.panics(code, text.as_deref())?.is_ok()),
            Expr::Unpack(pat, e) => {
                let v = self.eval(e)?;
                self.matches(pat, &v);
                Value::Unit
            }
            Expr::AssignParts(to, e) => {
                let v = self.eval(e)?;
                self.assign_parts(to, v)?;
                Value::Unit
            }
            Expr::Map(pairs) => {
                let mut m = OrdMap::default();
                for (k, v) in pairs {
                    let k = self.eval(k)?;
                    m.insert(k, self.eval(v)?);
                }
                Value::Map(Rc::new(m))
            }
            Expr::Struct(id, fields) => {
                let mut vals = vec![Value::Unit; fields.len()];
                for (i, e) in fields {
                    vals[*i as usize] = self.eval(e)?;
                }
                Value::Struct(*id, Rc::new(vals))
            }
            Expr::Variant(id, v, es) if es.is_empty() => Value::Enum(*id, *v as u16, None),
            Expr::Variant(id, v, es) => Value::Enum(*id, *v as u16, Some(Rc::new(self.list(es)?))),
            Expr::Field(b, i) => {
                let v = self.eval(b)?;
                self.step_ref(&v, &At::Field(*i))?.clone()
            }
            Expr::Index(b, i, span) => {
                let v = self.eval(b)?;
                let at = At::Index(self.eval(i)?, *span);
                self.step_ref(&v, &at)?.clone()
            }
            Expr::Closure(func, uses) => {
                let (mut captures, mut refs) = (Vec::new(), Vec::new());
                for c in uses {
                    let home = self.base + c.from as usize;
                    if c.by_ref {
                        refs.push((c.to, home));
                    } else {
                        captures.push((c.to, self.stack[home].clone()));
                    }
                }
                Value::Fn(Rc::new(FnVal {
                    func: *func,
                    captures,
                    refs,
                }))
            }
            Expr::Neg(x, span) => {
                let v = self.eval(x)?;
                builtins::negate(&v).or_else(|m| panic(*span, m))?
            }
            Expr::Cast(x, to, span) => {
                let v = self.eval(x)?;
                builtins::cast(&v, &self.prog.pool[*to as usize]).or_else(|m| panic(*span, m))?
            }
            Expr::Try(x) => match self.eval(x)? {
                // `Some` and `Ok` are both the first variant.
                Value::Enum(_, 0, Some(p)) => p[0].clone(),
                other => return Err(Flow::Return(other)),
            },
            _ => unreachable!("handled in `eval`"),
        })
    }

    fn matches(&mut self, p: &'p Pat, v: &Value) -> bool {
        match p {
            Pat::Wild => true,
            Pat::Bind(slot) => {
                let i = self.base + *slot as usize;
                self.stack[i] = v.clone();
                true
            }
            Pat::Lit(i) => self.prog.pool[*i as usize] == *v,
            Pat::Range(lo, hi, inclusive) => {
                let end = |i: u32| v.compare(&self.prog.pool[i as usize]);
                lo.is_none_or(|i| end(i).is_some_and(|o| o.is_ge()))
                    && hi.is_none_or(|i| end(i).is_some_and(|o| o.is_lt() || *inclusive && o.is_eq()))
            }
            Pat::Or(alts) => alts.iter().any(|a| self.matches(a, v)),
            Pat::Variant(i, parts) => match v {
                Value::Enum(_, j, payload) if *i == *j as u32 => match payload {
                    Some(vals) => parts.iter().zip(vals.iter()).all(|(p, v)| self.matches(p, v)),
                    None => true,
                },
                _ => false,
            },
            Pat::Tuple(parts) => match v {
                Value::Tuple(vals) => parts.iter().zip(vals.iter()).all(|(p, v)| self.matches(p, v)),
                _ => unreachable!("checked: this is a tuple"),
            },
        }
    }

    // ---- loops ----

    /// Runs a loop body once and says whether the loop should stop.
    fn stops(&mut self, body: &'p Expr) -> R<bool> {
        match self.eval(body) {
            Ok(_) | Err(Flow::Continue(0)) => Ok(false),
            Err(Flow::Break(0, _)) => Ok(true),
            Err(f) => Err(f.past_loop()),
        }
    }

    #[inline(never)]
    fn for_range(&mut self, slot: u32, lo: &'p Expr, hi: &'p Expr, inclusive: bool, body: &'p Expr) -> R<Value> {
        let r = self.range(lo, Some(hi), inclusive)?;
        self.count(slot, r, body).map(|_| Value::Unit)
    }

    fn range(&mut self, lo: &'p Expr, hi: Option<&'p Expr>, inclusive: bool) -> R<Range> {
        let end = |v: Value| match v {
            Value::Char(c) => (None, c as i128),
            v => v.num().map(|(t, n)| (Some(t), n)).expect("checked: a range has integers or chars"),
        };
        let (ty, lo) = end(self.eval(lo)?);
        let hi = match hi {
            Some(hi) => Some(end(self.eval(hi)?).1),
            None => None,
        };
        Ok(Range {
            ty,
            lo,
            hi: hi.unwrap_or(ty.map_or(char::MAX as i128, IntTy::max)),
            inclusive,
            open: hi.is_none(),
        })
    }

    /// Runs a loop's body for every number in a range, and says whether it was stopped.
    fn count(&mut self, slot: u32, r: Range, body: &'p Expr) -> R<bool> {
        let less = |a: i128, b: i128| {
            if r.ty == Some(IntTy::U128) {
                (a as u128) < b as u128
            } else {
                a < b
            }
        };
        let slot = self.base + slot as usize;
        let mut i = r.lo;
        while less(i, r.hi) || r.inclusive && i == r.hi {
            self.stack[slot] = r.item(i);
            if self.stops(body)? {
                return Ok(true);
            }
            if i == r.hi {
                break;
            }
            i = r.next(i);
        }
        Ok(false)
    }

    fn set(&mut self, slot: Option<u32>, v: Value) {
        if let Some(s) = slot {
            let i = self.base + s as usize;
            self.stack[i] = v;
        }
    }

    #[inline(never)]
    fn for_each(&mut self, over: &'p Expr, f: &'p For) -> R<Value> {
        let v = self.eval(over)?;
        self.each(&v, f)
    }

    fn each(&mut self, over: &Value, f: &'p For) -> R<Value> {
        match over {
            Value::Arr(a) => {
                for v in a.iter() {
                    self.set(Some(f.var), v.clone());
                    if self.stops(&f.body)? {
                        break;
                    }
                }
            }
            Value::Map(m) => {
                for (k, v) in m.iter() {
                    self.set(f.key, k.clone());
                    self.set(Some(f.var), v.clone());
                    if self.stops(&f.body)? {
                        break;
                    }
                }
            }
            Value::Str(s) => {
                for c in s.chars() {
                    self.set(Some(f.var), Value::Char(c));
                    if self.stops(&f.body)? {
                        break;
                    }
                }
            }
            Value::Seq(s) => match &**s {
                Seq::Items(v) => return self.each(v, f),
                Seq::Graphemes(s) => {
                    for g in s.graphemes(true) {
                        self.set(Some(f.var), Value::str(g));
                        if self.stops(&f.body)? {
                            break;
                        }
                    }
                }
                Seq::Range(r) => {
                    if !self.count(f.var, *r, &f.body)? && r.open {
                        let name = r.ty.map_or("char", IntTy::name);
                        let last = self.show_quoted(&r.item(r.hi));
                        return panic(f.span, format!("this range has no end, but `{name}` stops at {last}"));
                    }
                }
                Seq::Call { func, args } => return self.run_seq(*func, args, f),
            },
            _ => unreachable!("checked: this can be looped over"),
        }
        Ok(Value::Unit)
    }

    /// Runs a function that uses `yield`, with `f` as the loop it feeds.
    #[inline(never)]
    fn run_seq(&mut self, func: u32, args: &[Value], f: &'p For) -> R<Value> {
        self.check_stack(f.span)?;
        self.loops += 1;
        let id = self.loops;
        let outer = self.sink.take();
        self.sink = Some(Rc::new(Sink {
            id,
            base: self.base,
            body: f,
            outer: outer.clone(),
        }));
        let frame = self.stack.len();
        let prog = self.prog;
        let func = &prog.fns[func as usize];
        self.stack.extend_from_slice(args);
        self.stack.resize(frame + func.slots as usize, Value::Unit);
        let base = std::mem::replace(&mut self.base, frame);
        let r = self.eval(&func.body);
        self.base = base;
        self.stack.truncate(frame);
        self.sink = outer;
        match r {
            Ok(_) | Err(Flow::Return(_)) => Ok(Value::Unit),
            Err(Flow::Stop(i, how)) if i == id => match *how {
                Flow::Break(0, _) => Ok(Value::Unit),
                how => Err(how.past_loop()),
            },
            Err(Flow::Panic(mut p)) if p.span.start < self.prog.user_start => {
                p.span = f.span;
                Err(Flow::Panic(p))
            }
            Err(f) => Err(f),
        }
    }

    /// Runs the body of the loop that takes a yielded value.
    #[inline(never)]
    fn give(&mut self, v: Value) -> R<Value> {
        let sink = self.sink.clone().expect("checked: only a running seq yields");
        let inner = std::mem::replace(&mut self.sink, sink.outer.clone());
        let base = std::mem::replace(&mut self.base, sink.base);
        self.set(Some(sink.body.var), v);
        let r = self.eval(&sink.body.body);
        self.base = base;
        self.sink = inner;
        match r {
            Ok(_) | Err(Flow::Continue(0)) => Ok(Value::Unit),
            Err(Flow::Panic(p)) => Err(Flow::Panic(p)),
            Err(how) => Err(Flow::Stop(sink.id, Box::new(how))),
        }
    }

    /// Moves the collection out for the loop and each element into the loop variable.
    #[inline(never)]
    fn for_ref(&mut self, place: &'p Place, f: &'p For) -> R<Value> {
        let t = self.target(place)?;
        let mut over = take(self.get_mut(&t)?);
        let var = self.base + f.var as usize;
        let mut result = Ok(false);
        let mut i = 0;
        while let Ok(false) = result {
            match &mut over {
                Value::Arr(a) => {
                    let Some(v) = Rc::make_mut(a).get_mut(i) else { break };
                    self.stack[var] = take(v);
                    result = self.stops(&f.body);
                    *v = take(&mut self.stack[var]);
                }
                Value::Map(m) => {
                    let Some(entry) = Rc::make_mut(m).entry_mut(i) else {
                        break;
                    };
                    if let Some((k, v)) = entry {
                        self.set(f.key, k.clone());
                        self.stack[var] = take(v);
                        result = self.stops(&f.body);
                        *v = take(&mut self.stack[var]);
                    }
                }
                _ => unreachable!("checked: this can be looped over"),
            }
            i += 1;
        }
        if !matches!(result, Err(Flow::Panic(_))) {
            *self.get_mut(&t)? = over;
        }
        result.map(|_| Value::Unit)
    }

    #[inline(never)]
    fn builtin_mut(&mut self, b: Builtin, place: &'p Place, args: &'p [Expr], span: Span) -> R<Value> {
        let t = self.target(place)?;
        let args = self.list(args)?;
        if let (Builtin::Sort | Builtin::SortByKeys, Value::Arr(items)) = (b, &*self.get_mut(&t)?) {
            let items = items.clone();
            let keys = match args.first() {
                Some(Value::Arr(keys)) => keys,
                _ => &items,
            };
            if keys.iter().any(Value::has_own_order) {
                let order = self.sorted(keys, span)?;
                let sorted = order.iter().map(|i| items[*i].clone()).collect();
                *self.get_mut(&t)? = Value::arr(sorted);
                return Ok(Value::Unit);
            }
        }
        builtins::change(b, self.get_mut(&t)?, args, span)
    }

    // ---- the order of values that implement `Sortable` ----

    /// Calls `before?` of the value's type, if it has one.
    fn before(&mut self, a: &Value, b: &Value, span: Span) -> Option<R<bool>> {
        let (Value::Struct(..) | Value::Enum(..) | Value::Map(_) | Value::Seq(_)) = a else {
            return None;
        };
        let func = self.prog.impls[&(SORTABLE, a.head()?)][0];
        Some(
            self.call_with(func, [a.clone(), b.clone()], span)
                .map(|v| v == Value::Bool(true)),
        )
    }

    /// Calls a function with values that are not in the code of the program.
    fn call_with(&mut self, func: u32, args: [Value; 2], span: Span) -> R<Value> {
        self.check_stack(span)?;
        let f = &self.prog.fns[func as usize];
        let frame = self.stack.len();
        self.stack.extend(args);
        self.stack.resize(frame + f.slots as usize, Value::Unit);
        let base = std::mem::replace(&mut self.base, frame);
        let r = self.eval(&f.body);
        self.base = base;
        self.stack.truncate(frame);
        match r {
            Ok(v) | Err(Flow::Return(v)) => Ok(v),
            Err(f) => Err(f),
        }
    }

    fn compare(&mut self, op: BinOp, a: &Value, b: &Value, span: Span) -> R<bool> {
        let (first, second, wanted) = match op {
            BinOp::Lt => (a, b, true),
            BinOp::Ge => (a, b, false),
            BinOp::Gt => (b, a, true),
            _ => (b, a, false),
        };
        if let Some(before) = self.before(first, second, span) {
            return Ok(before? == wanted);
        }
        let order = self.order(a, b, false, span)?;
        Ok(order.is_some_and(|o| match op {
            BinOp::Lt => o.is_lt(),
            BinOp::Le => o.is_le(),
            BinOp::Gt => o.is_gt(),
            _ => o.is_ge(),
        }))
    }

    /// Like `Value::compare`, or like `Value::sort_order` if `total`, but asks the program about
    /// values with an order of their own.
    fn order(&mut self, a: &Value, b: &Value, total: bool, span: Span) -> R<Option<Ordering>> {
        if let Some(before) = self.before(a, b, span) {
            if before? {
                return Ok(Some(Ordering::Less));
            }
            let after = self.before(b, a, span).expect("both have one type")?;
            return Ok(Some(if after { Ordering::Greater } else { Ordering::Equal }));
        }
        match (a, b) {
            (Value::Arr(x), Value::Arr(y)) | (Value::Tuple(x), Value::Tuple(y)) => {
                for (x, y) in x.iter().zip(y.iter()) {
                    match self.order(x, y, total, span)? {
                        Some(Ordering::Equal) => {}
                        o => return Ok(o),
                    }
                }
                Ok(Some(x.len().cmp(&y.len())))
            }
            _ if total => Ok(Some(a.sort_order(b))),
            _ => Ok(a.compare(b)),
        }
    }

    /// The places of the values in their order. Equal ones stay as they are. Unlike Rust's own way
    /// to sort, this one accepts answers from the program that contradict each other.
    fn sorted(&mut self, keys: &[Value], span: Span) -> R<Vec<usize>> {
        let mut places: Vec<usize> = (0..keys.len()).collect();
        let mut width = 1;
        while width < keys.len() {
            let mut merged = Vec::with_capacity(keys.len());
            for run in places.chunks(2 * width) {
                let (mut left, mut right) = run.split_at(width.min(run.len()));
                while let ([l, rest_l @ ..], [r, rest_r @ ..]) = (left, right) {
                    let (l, r) = (*l, *r);
                    let first = match self.before(&keys[r], &keys[l], span) {
                        Some(before) => before?,
                        None => self.order(&keys[r], &keys[l], true, span)? == Some(Ordering::Less),
                    };
                    if first {
                        merged.push(r);
                        right = rest_r;
                    } else {
                        merged.push(l);
                        left = rest_l;
                    }
                }
                merged.extend(left);
                merged.extend(right);
            }
            places = merged;
            width *= 2;
        }
        Ok(places)
    }
}

/// Checks an index against a length.
pub fn index(i: &Value, len: usize, span: Span) -> R<usize> {
    let (t, v) = i.num().expect("checked: an index is an integer");
    let (neg, mag) = t.parts(v);
    if neg || mag >= len as u128 {
        let sign = if neg { "-" } else { "" };
        return panic(span, format!("index {sign}{mag} is out of range for length {len}"));
    }
    Ok(mag as usize)
}

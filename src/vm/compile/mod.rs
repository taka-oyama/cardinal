//! Turns a checked program into bytecode.
//!
//! An expression is compiled to put its value in a given register, and writes
//! that register last, so `@x = (@x.1, @x.0)` can build the tuple right in `@x`.

use crate::ast::BinOp;
use crate::bytecode::*;
use crate::ir::{self, Arg, Builtin, Call, Dest, Expr, For, Pat, Place, Program};
use crate::source::{Diag, Span};
use crate::types::{NONE, OPTION, SOME};
use crate::value::Value;
use std::mem::replace;

/// More parts than this are added one by one, to use fewer registers.
const MANY: usize = 32;
mod expr;
mod places;
mod stmt;

/// Compiles the whole program. The error is that a function is too large.
pub fn compile(prog: &Program) -> Result<Module<'_>, Diag> {
    Ok(Module {
        prog,
        fns: prog.fns.iter().map(|f| function(prog, f)).collect::<Result<_, _>>()?,
        consts: prog
            .consts
            .iter()
            .map(|(e, slots)| {
                let mut c = Compiler::new(prog, *slots);
                c.code.name = Some("const");
                c.tail(e);
                c.finish()
            })
            .collect::<Result<_, _>>()?,
        main: match &prog.main {
            Some((func, call)) => Some((entry(prog, *func, call)?, call.span)),
            None => None,
        },
        tests: prog
            .tests
            .iter()
            .map(|t| entry(prog, t.func, &t.call))
            .collect::<Result<_, _>>()?,
    })
}

/// Code that only calls a function.
fn entry<'p>(prog: &'p Program, func: u32, call: &'p Call) -> Result<Code<'p>, Diag> {
    let mut c = Compiler::new(prog, 0);
    let dst = c.temp();
    c.call(Callee::Func(func), call, dst);
    c.emit(Op::Return { src: dst, top: dst }, call.span);
    c.finish()
}

fn function<'p>(prog: &'p Program, f: &'p ir::Func) -> Result<Code<'p>, Diag> {
    let mut c = Compiler::new(prog, f.slots);
    c.code.name = f.name.as_deref();
    c.code.generator = f.generator;
    if f.wraps {
        c.overflow = Overflow::Wraps;
    }
    Changed(&mut c.changed).expr(&f.body);
    c.tail(&f.body);
    c.finish()
}

#[derive(Clone, Copy)]
struct Label(usize);

/// What the code being compiled is inside of.
enum Scope<'p> {
    Loop {
        end: Label,
        next: Label,
        /// Where the loop's value goes.
        value: Option<Reg>,
        /// Temporaries from here on belong to the loop.
        temps: usize,
        /// Temporaries from here on belong to the loop's body.
        body_temps: usize,
        /// For a loop that moves its items: its state, its variable and where the items are from.
        moved: Option<(Reg, Reg, Path)>,
    },
    /// Code whose errors are caught.
    Catch,
    /// Code that waits for its tasks in the end. The register tells which ones these are.
    Tasks(Reg),
    /// Code after a `defer`, and what that runs in the end.
    Defer(&'p Expr),
    /// Code with variables that are emptied in the end.
    Variables(&'p [u32]),
    /// The code of a function that was put in its place. Its value goes to `dst`.
    Inline { end: Label, dst: Reg, temps: usize },
}

/// What an overflow does, which the innermost `checked` or `unchecked` around the code says.
enum Overflow {
    Stops,
    Wraps,
    /// Leaves a `checked`.
    Leaves {
        none: Label,
        /// How many scopes are around it.
        scopes: usize,
        /// The temporaries that may be in use when math in it overflows.
        temps: std::ops::Range<usize>,
    },
}

enum Callee {
    Func(u32),
    Value(Reg),
    Trait(u32, u32),
}

struct Compiler<'p> {
    prog: &'p Program,
    code: Code<'p>,
    /// Whether each variable can change after it is declared.
    changed: Vec<bool>,
    slots: usize,
    /// The first free register.
    top: usize,
    /// Where each label is, once that is known. Until the end, jumps go to labels.
    labels: Vec<u32>,
    scopes: Vec<Scope<'p>>,
    overflow: Overflow,
    /// The last place in the source that was given.
    span: Span,
    too_large: Option<Span>,
}

impl<'p> Compiler<'p> {
    fn new(prog: &'p Program, slots: u32) -> Self {
        let slots = slots as usize;
        let span = prog.main.as_ref().map_or(Span::default(), |(_, call)| call.span);
        Compiler {
            prog,
            code: Code {
                regs: slots,
                ..Code::default()
            },
            changed: vec![false; slots],
            slots,
            top: slots,
            labels: vec![],
            scopes: vec![],
            overflow: Overflow::Stops,
            span,
            too_large: (slots >= NO_REG as usize).then_some(span),
        }
    }

    fn finish(mut self) -> Result<Code<'p>, Diag> {
        // Labels may stand at the very end, even if no jump gets there.
        self.emit(Op::ReturnUnit { top: self.slots as Reg }, self.span);
        if let Some(span) = self.too_large {
            return Err(Diag::new(span, "the function with this code is too large to run"));
        }
        for op in &mut self.code.ops {
            if let Some(to) = op.target() {
                *to = self.labels[*to as usize];
                assert!((*to as usize) < self.code.spans.len(), "every label has a place");
            }
        }
        // Collapse chains of unconditional jumps (`Jump -> Jump`).
        for i in 0..self.code.ops.len() {
            let Some(mut target) = self.code.ops[i].target().copied() else {
                continue;
            };
            let mut steps = 0;
            while let Op::Jump { to: next } = self.code.ops[target as usize] {
                if next == target || steps >= 16 {
                    break;
                }
                target = next;
                steps += 1;
            }
            if let Some(to) = self.code.ops[i].target() {
                *to = target;
            }
        }
        self.code.slots = self.slots as Reg;
        Ok(self.code)
    }

    /// A number as a smaller type. If it does not fit, the function is refused in the end.
    fn small<T: TryFrom<usize> + Default>(&mut self, n: usize) -> T {
        T::try_from(n).unwrap_or_else(|_| {
            self.too_large.get_or_insert(self.span);
            T::default()
        })
    }

    fn emit(&mut self, op: Op, span: Span) {
        self.span = span;
        self.code.ops.push(op);
        self.code.spans.push(span);
    }

    fn op(&mut self, op: Op) {
        self.emit(op, self.span);
    }

    // ---- registers ----

    fn temp(&mut self) -> Reg {
        self.temps(1)
    }

    /// Registers next to each other.
    fn temps(&mut self, n: usize) -> Reg {
        let first = self.top;
        self.top += n;
        self.code.regs = self.code.regs.max(self.top);
        if self.top >= NO_REG as usize {
            self.too_large.get_or_insert(self.span);
            return 0;
        }
        first as Reg
    }

    fn is_temp(&self, r: Reg) -> bool {
        r as usize >= self.slots
    }

    /// Empties a register that was read and is not needed anymore, unless it is a variable.
    fn done(&mut self, r: Reg) {
        if self.is_temp(r) {
            self.op(Op::Clear { reg: r });
        }
    }

    /// The same, if the value of `e` is in it, which may need no cleaning.
    fn done_with(&mut self, r: Reg, e: &Expr) {
        if !self.plain(e) {
            self.done(r);
        }
    }

    /// Whether the value surely holds nothing that others could share.
    fn plain(&self, e: &Expr) -> bool {
        match e {
            Expr::Lit(i) => self.prog.pool[*i as usize].is_plain(),
            Expr::Inline(i) => self.plain(&i.body),
            _ => gives_plain(e),
        }
    }

    /// Moves a temporary or copies a variable.
    fn put(&mut self, dst: Reg, src: Reg) {
        if dst == src {
        } else if self.is_temp(src) {
            self.op(Op::Take { dst, src });
        } else {
            self.op(Op::Copy { dst, src });
        }
    }

    /// The register that has the value of `e`: that of a variable, or a new temporary.
    /// `later` runs before the register is read, and must not change it.
    fn operand(&mut self, e: &'p Expr, later: &[&'p Expr]) -> Reg {
        if let Expr::Load(p) = e
            && p.steps.is_empty()
            && (!self.changed[p.slot as usize] || later.iter().all(|e| changes_nothing(e, &mut 20)))
        {
            return p.slot as Reg;
        }
        self.fresh(e)
    }

    fn fresh(&mut self, e: &'p Expr) -> Reg {
        let t = self.temp();
        self.into(e, t);
        t
    }

    // ---- jumps ----

    fn label(&mut self) -> Label {
        self.labels.push(u32::MAX);
        Label(self.labels.len() - 1)
    }

    fn place(&mut self, l: Label) {
        self.labels[l.0] = self.code.ops.len() as u32;
    }

    fn jump(&mut self, l: Label) {
        self.op(Op::Jump { to: l.0 as u32 });
    }

    /// Jumps if the condition has the value `when`.
    fn cond(&mut self, e: &'p Expr, when: bool, to: Label) {
        let top = self.top;
        match e {
            Expr::Not(x) => self.cond(x, !when, to),
            Expr::And(l, r) | Expr::Or(l, r) => {
                // The value of the left side that decides alone.
                let decides = matches!(e, Expr::Or(..));
                if when == decides {
                    self.cond(l, when, to);
                    self.cond(r, when, to);
                } else {
                    let skip = self.label();
                    self.cond(l, decides, skip);
                    self.cond(r, when, to);
                    self.place(skip);
                }
            }
            Expr::Binary(op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), l, r, span)
            | Expr::Compare(op, l, r, _, span)
                if !self.in_full(e) =>
            {
                if let Some(n) = self.small_int(r) {
                    let a = self.operand(l, &[]);
                    self.emit(compare_int(*op, when, a, n, to.0 as u32), *span);
                } else if let Some(n) = self.small_int(l) {
                    let b = self.operand(r, &[]);
                    self.emit(compare_int(flip_compare(*op), when, b, n, to.0 as u32), *span);
                } else {
                    let a = self.operand(l, &[r]);
                    let b = self.operand(r, &[]);
                    self.emit(compare(*op, when, a, b, to.0 as u32), *span);
                }
            }
            Expr::Compare(op @ (BinOp::Eq | BinOp::Ne), l, r, _, span) => {
                let a = self.operand(l, &[r]);
                let b = self.operand(r, &[]);
                let (when, to) = (when == (*op == BinOp::Eq), to.0 as u32);
                self.emit(Op::JumpSame { when, a, b, to }, *span);
            }
            Expr::Is(value, pat) => {
                let v = self.operand(value, &[]);
                if !when && (!self.is_temp(v) || self.plain(value)) {
                    self.test(pat, v, Some(to));
                } else {
                    let (fails, end) = (self.label(), self.label());
                    self.test(pat, v, Some(fails));
                    self.done_with(v, value);
                    self.jump(if when { to } else { end });
                    self.place(fails);
                    self.done_with(v, value);
                    if !when {
                        self.jump(to);
                    }
                    self.place(end);
                }
            }
            Expr::Lit(i) => {
                if self.prog.pool[*i as usize] == Value::Bool(when) {
                    self.jump(to);
                }
            }
            Expr::Inline(i) if !i.returns && i.clear.is_empty() => {
                let around = self.start_inline(i);
                self.cond(&i.body, when, to);
                self.overflow = around;
            }
            _ => {
                let reg = self.operand(e, &[]);
                self.op(Op::JumpIf {
                    reg,
                    when,
                    to: to.0 as u32,
                });
            }
        }
        self.top = top;
    }

    /// Whether a comparison needs more than a look at the two values, see `Program::in_full`.
    fn in_full(&self, e: &Expr) -> bool {
        match e {
            Expr::Compare(_, _, _, Some(place), _) => self.prog.in_full[*place as usize],
            Expr::Compare(..) => true,
            _ => false,
        }
    }

    /// The literal, if it is an integer that fits in an operation.
    fn small_int(&self, e: &Expr) -> Option<i32> {
        match e {
            Expr::Lit(i) => match self.prog.pool[*i as usize] {
                Value::Int(n) => i32::try_from(n).ok(),
                _ => None,
            },
            _ => None,
        }
    }

    // ---- patterns ----

    /// Sets the variables of a pattern, or jumps if the value does not fit it. Without
    /// `fails` the value is known to fit.
    fn test(&mut self, p: &'p Pat, src: Reg, fails: Option<Label>) {
        match p {
            Pat::Wild => {}
            Pat::Bind(slot) => self.op(Op::Copy { dst: *slot as Reg, src }),
            Pat::Lit(lit) => {
                if let Some(to) = fails {
                    self.op(Op::JumpLit {
                        src,
                        lit: *lit,
                        to: to.0 as u32,
                    });
                }
            }
            Pat::Variant(_, parts) | Pat::Tuple(parts)
                if parts.iter().all(|p| matches!(p, Pat::Wild | Pat::Bind(_))) =>
            {
                if let (Pat::Variant(i, _), Some(to)) = (p, fails) {
                    let variant = self.small(*i as usize);
                    self.op(Op::JumpVariant {
                        src,
                        variant,
                        to: to.0 as u32,
                    });
                }
                for (i, p) in parts.iter().enumerate() {
                    if let Pat::Bind(slot) = p {
                        let i = self.small(i);
                        self.op(Op::Part {
                            dst: *slot as Reg,
                            src,
                            i,
                        });
                    }
                }
            }
            _ => {
                let to = fails.unwrap_or_else(|| self.label());
                let pat = self.code.pats.len() as u32;
                self.code.pats.push(p);
                self.op(Op::JumpPat {
                    src,
                    pat,
                    to: to.0 as u32,
                });
                if fails.is_none() {
                    self.place(to);
                }
            }
        }
    }

    /// Compiles a `match`, and each of its arms with `arm`.
    fn arms(
        &mut self,
        value: &'p Expr,
        arms: &'p [(Pat, Option<Expr>, Expr)],
        mut arm: impl FnMut(&mut Self, &'p Expr),
    ) {
        let guards: Vec<&Expr> = arms.iter().filter_map(|(_, g, _)| g.as_ref()).collect();
        let v = self.operand(value, &guards);
        let end = self.label();
        for (i, (pat, guard, body)) in arms.iter().enumerate() {
            let last = i + 1 == arms.len();
            let next = self.label();
            // The arms cover every value, so what gets to the last one fits.
            self.test(pat, v, if last { None } else { Some(next) });
            if let Some(g) = guard {
                let mut bound = Vec::new();
                pat_slots(pat, &mut bound);
                if bound.is_empty() {
                    self.cond(g, false, next);
                } else {
                    let ok = self.label();
                    self.cond(g, true, ok);
                    for slot in bound {
                        self.op(Op::Clear { reg: slot as Reg });
                    }
                    self.jump(next);
                    self.place(ok);
                }
            }
            self.done_with(v, value);
            arm(self, body);
            if !last {
                self.jump(end);
            }
            self.place(next);
        }
        self.place(end);
    }
}

fn compare(op: BinOp, when: bool, a: Reg, b: Reg, to: u32) -> Op {
    match op {
        BinOp::Eq => Op::JumpEq { when, a, b, to },
        BinOp::Ne => Op::JumpNe { when, a, b, to },
        BinOp::Lt => Op::JumpLt { when, a, b, to },
        BinOp::Le => Op::JumpLe { when, a, b, to },
        BinOp::Gt => Op::JumpGt { when, a, b, to },
        BinOp::Ge => Op::JumpGe { when, a, b, to },
        _ => unreachable!("this is not a comparison"),
    }
}

fn compare_int(op: BinOp, when: bool, a: Reg, n: i32, to: u32) -> Op {
    match op {
        BinOp::Eq => Op::JumpEqInt { when, a, n, to },
        BinOp::Ne => Op::JumpNeInt { when, a, n, to },
        BinOp::Lt => Op::JumpLtInt { when, a, n, to },
        BinOp::Le => Op::JumpLeInt { when, a, n, to },
        BinOp::Gt => Op::JumpGtInt { when, a, n, to },
        BinOp::Ge => Op::JumpGeInt { when, a, n, to },
        _ => unreachable!("this is not a comparison"),
    }
}

fn flip_compare(op: BinOp) -> BinOp {
    match op {
        BinOp::Eq => BinOp::Eq,
        BinOp::Ne => BinOp::Ne,
        BinOp::Lt => BinOp::Gt,
        BinOp::Le => BinOp::Ge,
        BinOp::Gt => BinOp::Lt,
        BinOp::Ge => BinOp::Le,
        _ => unreachable!("this is not a comparison"),
    }
}

/// Whether an expression has a type whose values hold nothing that others could share. `false`
/// if that is not clear.
pub fn gives_plain(e: &Expr) -> bool {
    match e {
        Expr::Unit | Expr::Missing | Expr::Not(_) | Expr::And(..) | Expr::Or(..) | Expr::Is(..) | Expr::Compare(..) => {
            true
        }
        Expr::Binary(op, ..) => matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        ),
        Expr::Builtin(b, ..) => matches!(
            b,
            Builtin::Len | Builtin::IsEmpty | Builtin::ByteLen | Builtin::Between | Builtin::InRange
        ),
        Expr::Inline(i) => !i.returns && gives_plain(&i.body),
        Expr::Scoped(_, e) | Expr::Defer(_, e) => gives_plain(e),
        _ => false,
    }
}

fn pat_slots(p: &Pat, out: &mut Vec<u32>) {
    match p {
        Pat::Bind(slot) if !out.contains(slot) => out.push(*slot),
        Pat::Or(alts) => {
            if let Some(first) = alts.first() {
                pat_slots(first, out);
            }
        }
        Pat::Variant(_, parts) | Pat::Tuple(parts) => parts.iter().for_each(|p| pat_slots(p, out)),
        _ => {}
    }
}

/// Whether this is a statement, which has the value `nothing`.
fn gives_nothing(e: &Expr) -> bool {
    if let Expr::Scoped(_, e) | Expr::Defer(_, e) = e {
        return gives_nothing(e);
    }
    matches!(
        e,
        Expr::Unit
            | Expr::If(_, _, None)
            | Expr::Drop(_)
            | Expr::Let(..)
            | Expr::Default(..)
            | Expr::Unpack(..)
            | Expr::While(..)
            | Expr::For(..)
            | Expr::ForRef(..)
            | Expr::ForRange { .. }
            | Expr::Yield(_)
            | Expr::Assign(..)
            | Expr::AssignParts(..)
            | Expr::AssignOp(..)
            | Expr::Assert(..)
    )
}

fn index_of(s: &ir::Step) -> Option<&Expr> {
    match s {
        ir::Step::Index(e, _) => Some(e),
        ir::Step::Field(_) => None,
    }
}

/// What a call works out for an argument. For a reference this is not all that it does.
fn parts_of_arg(a: &Arg) -> Vec<&Expr> {
    match a {
        Arg::Value(e) => vec![e],
        // Only arguments that are values can hold the called function, so taking this one leaves it.
        Arg::Ref { place, .. } => place.steps.iter().filter_map(index_of).collect(),
    }
}

/// Whether the expression surely changes no variable. Looks at up to `left` expressions.
fn changes_nothing(e: &Expr, left: &mut u32) -> bool {
    if *left == 0 {
        return false;
    }
    *left -= 1;
    match e {
        Expr::Unit | Expr::Missing | Expr::Lit(_) | Expr::Const(_) => true,
        Expr::Load(p) => p.steps.iter().filter_map(index_of).all(|e| changes_nothing(e, left)),
        Expr::Binary(_, a, b, _)
        | Expr::Compare(_, a, b, ..)
        | Expr::And(a, b)
        | Expr::Or(a, b)
        | Expr::Index(a, b, _) => changes_nothing(a, left) && changes_nothing(b, left),
        Expr::Not(a)
        | Expr::Neg(a, _)
        | Expr::Checked(a)
        | Expr::Unchecked(a)
        | Expr::Cast(a, ..)
        | Expr::Scoped(_, a)
        | Expr::Field(a, _) => changes_nothing(a, left),
        Expr::Builtin(_, es, _) | Expr::Arr(es) | Expr::Tuple(es) | Expr::Block(es) => {
            es.iter().all(|e| changes_nothing(e, left))
        }
        // What it sets are its own variables.
        Expr::Inline(i) => i.lets.iter().all(|(_, e)| changes_nothing(e, left)) && changes_nothing(&i.body, left),
        Expr::Let(_, e) => changes_nothing(e, left),
        _ => false,
    }
}

/// Finds the variables that change after they are declared.
pub struct Changed<'c>(pub &'c mut Vec<bool>);

impl Changed<'_> {
    fn place(&mut self, p: &Place, changes: bool) {
        self.0[p.slot as usize] |= changes;
        p.steps.iter().filter_map(index_of).for_each(|e| self.expr(e));
    }

    fn dest(&mut self, d: &Dest) {
        match d {
            Dest::Place(p) => self.place(p, true),
            Dest::Parts(parts) => parts.iter().for_each(|d| self.dest(d)),
            Dest::Skip => {}
        }
    }

    pub fn call(&mut self, c: &Call) {
        for a in &c.args {
            match a {
                Arg::Value(e) => self.expr(e),
                Arg::Ref { place, mutable } => self.place(place, *mutable),
            }
        }
    }

    pub fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Inline(i) => {
                i.lets.iter().for_each(|(_, e)| self.expr(e));
                self.expr(&i.body);
            }
            Expr::Unit | Expr::Missing | Expr::Lit(_) | Expr::Const(_) | Expr::Continue(_) => {}
            Expr::Load(p) => self.place(p, false),
            Expr::Interp(pieces) => {
                for p in pieces {
                    if let ir::Piece::Expr(e) = p {
                        self.expr(e);
                    }
                }
            }
            Expr::Arr(es) | Expr::Tuple(es) | Expr::Variant(_, _, es) | Expr::Builtin(_, es, _) | Expr::Block(es) => {
                es.iter().for_each(|e| self.expr(e));
            }
            Expr::Map(pairs) => {
                for (k, v) in pairs {
                    self.expr(k);
                    self.expr(v);
                }
            }
            Expr::Struct(_, fields) => fields.iter().for_each(|(_, e)| self.expr(e)),
            Expr::Call(_, c) | Expr::TraitCall(_, _, c) => self.call(c),
            Expr::CallValue(f, c) => {
                self.expr(f);
                self.call(c);
            }
            Expr::Closure(_, uses) => {
                for c in uses.iter().filter(|c| c.by_ref) {
                    self.0[c.from as usize] = true;
                }
            }
            Expr::BuiltinMut(_, p, es, _) => {
                self.place(p, true);
                es.iter().for_each(|e| self.expr(e));
            }
            Expr::Binary(_, a, b, _)
            | Expr::Compare(_, a, b, ..)
            | Expr::And(a, b)
            | Expr::Or(a, b)
            | Expr::Index(a, b, _)
            | Expr::Defer(a, b)
            | Expr::While(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            Expr::Range(a, b, _) | Expr::Assert(a, b, _) | Expr::Panics(a, b) => {
                self.expr(a);
                b.iter().for_each(|e| self.expr(e));
            }
            Expr::Not(a)
            | Expr::Is(a, _)
            | Expr::Neg(a, _)
            | Expr::Checked(a)
            | Expr::Unchecked(a)
            | Expr::Cast(a, ..)
            | Expr::Try(a)
            | Expr::Field(a, _)
            | Expr::Drop(a)
            | Expr::Let(_, a)
            | Expr::Default(_, a)
            | Expr::Caught(a)
            | Expr::Tasks(_, a)
            | Expr::Scoped(_, a)
            | Expr::Unpack(_, a)
            | Expr::Loop(a)
            | Expr::Return(a)
            | Expr::Yield(a) => self.expr(a),
            Expr::Break(_, a) => a.iter().for_each(|e| self.expr(e)),
            Expr::If(c, a, b) => {
                self.expr(c);
                self.expr(a);
                b.iter().for_each(|e| self.expr(e));
            }
            Expr::Match(v, arms) => {
                self.expr(v);
                for (_, guard, body) in arms {
                    guard.iter().for_each(|e| self.expr(e));
                    self.expr(body);
                }
            }
            Expr::For(over, f) => {
                self.expr(over);
                self.expr(&f.body);
            }
            Expr::ForRef(p, f) => {
                self.place(p, true);
                self.expr(&f.body);
            }
            Expr::ForRange { lo, hi, body, .. } => {
                self.expr(lo);
                self.expr(hi);
                self.expr(body);
            }
            Expr::Assign(p, e) => {
                self.place(p, true);
                self.expr(e);
            }
            Expr::AssignParts(d, e) => {
                self.dest(d);
                self.expr(e);
            }
            Expr::AssignOp(p, _, e, _) => {
                self.place(p, true);
                self.expr(e);
            }
        }
    }
}

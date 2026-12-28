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
                let a = self.operand(l, &[r]);
                if let Some(n) = self.small_int(r) {
                    self.emit(compare_int(*op, when, a, n, to.0 as u32), *span);
                } else {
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
                Value::Int(_, n) => i32::try_from(n).ok(),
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

    // ---- places ----

    /// Works out the indices of a place. `later` runs before the place is used.
    fn path(&mut self, p: &'p Place, later: &[&'p Expr]) -> Path {
        let indices: Vec<&Expr> = p
            .steps
            .iter()
            .filter_map(index_of)
            .chain(later.iter().copied())
            .collect();
        let mut n = 0;
        let steps = p.steps.iter().map(|s| match s {
            ir::Step::Field(i) => Step::Field(*i),
            ir::Step::Index(e, span) => {
                n += 1;
                Step::Index(self.operand(e, &indices[n..]), *span)
            }
        });
        Path {
            steps: steps.collect(),
            root: p.slot as Reg,
        }
    }

    /// The same for a place that is used again after other code ran, with its indices in
    /// registers from `at` on, or in variables that do not change.
    fn lasting_path(&mut self, p: &'p Place, at: &mut Reg) -> Path {
        let steps = p.steps.iter().map(|s| match s {
            ir::Step::Field(i) => Step::Field(*i),
            ir::Step::Index(e, span) => {
                if let Expr::Load(v) = e
                    && v.steps.is_empty()
                    && !self.changed[v.slot as usize]
                {
                    return Step::Index(v.slot as Reg, *span);
                }
                let r = *at;
                *at += 1;
                self.into(e, r);
                Step::Index(r, *span)
            }
        });
        Path {
            steps: steps.collect(),
            root: p.slot as Reg,
        }
    }

    fn add_path(&mut self, p: Path) -> u32 {
        self.code.paths.push(p);
        self.code.paths.len() as u32 - 1
    }

    /// Empties the temporaries of a path.
    fn done_path(&mut self, steps: &[Step], p: &'p Place) {
        for (s, from) in steps.iter().zip(&p.steps) {
            if let (Step::Index(r, _), ir::Step::Index(e, _)) = (s, from) {
                self.done_with(*r, e);
            }
        }
    }

    fn load(&mut self, p: &'p Place, dst: Reg) {
        let path = self.path(p, &[]);
        let steps = path.steps.clone();
        let src = path.root;
        match *steps.as_slice() {
            [] => self.op(Op::Copy { dst, src }),
            [Step::Field(i)] => {
                let i = self.small(i as usize);
                self.op(Op::Part { dst, src, i });
            }
            [Step::Index(i, span)] => self.emit(Op::Index { dst, src, i }, span),
            [Step::Index(i, span), Step::Index(j, second)] => {
                self.emit(Op::IndexTwo { dst, src, i, j }, span);
                self.emit(Op::Skipped, second);
            }
            [Step::Index(i, span), Step::Field(part)] => {
                let part = self.small(part as usize);
                self.emit(Op::IndexPart { dst, src, i, part }, span);
            }
            _ => {
                let path = self.add_path(path);
                self.op(Op::Load { dst, path });
            }
        }
        self.done_path(&steps, p);
    }

    /// Puts the value of a register in a place. A temporary is used up.
    fn assign(&mut self, p: &'p Place, val: Reg) {
        if p.steps.is_empty() {
            return self.put(p.slot as Reg, val);
        }
        let top = self.top;
        let path = self.path(p, &[]);
        let steps = path.steps.clone();
        self.set(path, val);
        self.done_path(&steps, p);
        self.top = top;
    }

    fn set(&mut self, path: Path, val: Reg) {
        match *path.steps.as_slice() {
            [] => self.op(Op::Take {
                dst: path.root,
                src: val,
            }),
            [Step::Index(i, span)] => self.emit(
                Op::SetIndex {
                    root: path.root,
                    i,
                    val,
                },
                span,
            ),
            _ => {
                let path = self.add_path(path);
                self.op(Op::Set { path, val });
            }
        }
    }

    fn take(&mut self, dst: Reg, path: Path) {
        if path.steps.is_empty() {
            self.op(Op::Take { dst, src: path.root });
        } else {
            let path = self.add_path(path);
            self.op(Op::TakeFrom { dst, path });
        }
    }

    fn assign_parts(&mut self, to: &'p Dest, val: Reg) {
        match to {
            Dest::Skip => self.done(val),
            Dest::Place(p) => self.assign(p, val),
            Dest::Parts(parts) => {
                for (i, to) in parts.iter().enumerate() {
                    if let Dest::Skip = to {
                        continue;
                    }
                    let top = self.top;
                    let t = self.temp();
                    let i = self.small(i);
                    self.op(Op::Part { dst: t, src: val, i });
                    self.assign_parts(to, t);
                    self.top = top;
                }
                self.done(val);
            }
        }
    }

    // ---- calls ----

    fn call(&mut self, callee: Callee, call: &'p Call, dst: Reg) {
        let top = self.top;
        self.span = call.span;
        let changes = |a: &Arg| matches!(a, Arg::Ref { mutable: true, .. });
        let lasting = |a: &Arg| changes(a) || call.check_overlap && matches!(a, Arg::Ref { .. });
        let mutable = call.args.iter().any(changes);
        // What the function changed is moved back before the result gets to a variable.
        let result = if mutable && !self.is_temp(dst) {
            self.temp()
        } else {
            dst
        };
        // The indices of references must outlast the call, so they are not among the arguments.
        let mut indices = 0;
        for a in &call.args {
            if let Arg::Ref { place, .. } = a
                && lasting(a)
            {
                indices += place.steps.iter().filter_map(index_of).count();
            }
        }
        let first = self.temps(indices);
        let mut index = first;
        let args = self.temps(call.args.len());
        let mut paths = Vec::new();
        for i in 0..call.args.len() {
            let i = call.order.get(i).map_or(i, |i| *i as usize);
            let (r, a) = (args + i as Reg, &call.args[i]);
            let top = self.top;
            match a {
                Arg::Value(e) => self.into(e, r),
                Arg::Ref { place, mutable } if lasting(a) => {
                    let path = self.lasting_path(place, &mut index);
                    if !mutable {
                        self.copy_from(r, path.clone());
                    }
                    paths.push((r, path, *mutable));
                }
                Arg::Ref { place, .. } => self.load(place, r),
            }
            self.top = top;
        }
        if call.check_overlap {
            let refs = self.code.overlaps.len() as u32;
            let all = paths.iter().map(|(_, p, mutable)| (p.clone(), *mutable));
            self.code.overlaps.push(all.collect());
            self.emit(Op::Overlap { refs }, call.span);
        }
        let lent: Vec<(Reg, Path)> = (paths.into_iter().filter(|p| p.2))
            .map(|(r, path, _)| (r, path))
            .collect();
        // An error must not come when some of them are taken already.
        for (_, path) in lent.iter().skip(1) {
            if path.steps.iter().any(|s| matches!(s, Step::Index(..))) {
                let path = self.add_path(path.clone());
                self.op(Op::Reach { path });
            }
        }
        for (r, path) in &lent {
            self.take(*r, path.clone());
        }
        let keep = if mutable { self.small(call.args.len()) } else { 0 };
        let op = match callee {
            Callee::Func(func) => Op::Call {
                keep,
                dst: result,
                args,
                func,
            },
            Callee::Value(func) => Op::CallValue {
                keep,
                dst: result,
                args,
                func,
            },
            Callee::Trait(trait_, method) => {
                self.code.traits.push(TraitMethod { trait_, method });
                Op::CallTrait {
                    keep,
                    dst: result,
                    args,
                    method: self.code.traits.len() as u32 - 1,
                }
            }
        };
        self.emit(op, call.span);
        if !lent.is_empty() {
            self.code.lent.push((self.code.ops.len(), lent.clone()));
        }
        for (r, path) in lent {
            self.set(path, r);
        }
        if mutable {
            for (r, a) in (args..).zip(&call.args) {
                if !changes(a) {
                    self.done(r);
                }
            }
        }
        for r in first..index {
            self.done(r);
        }
        self.put(dst, result);
        self.top = top;
    }

    /// Sets the parameters of a function that was put in its place. What an overflow does around it
    /// does not go for its code.
    fn start_inline(&mut self, i: &'p ir::Inline) -> Overflow {
        if !i.clear.is_empty() {
            self.scopes.push(Scope::Variables(&i.clear));
        }
        for (slot, e) in &i.lets {
            self.into(e, *slot as Reg);
        }
        let inside = if i.wraps { Overflow::Wraps } else { Overflow::Stops };
        replace(&mut self.overflow, inside)
    }

    fn end_inline(&mut self, i: &ir::Inline, around: Overflow) {
        self.overflow = around;
        if !i.clear.is_empty() {
            self.scopes.pop();
        }
        for slot in &i.clear {
            self.op(Op::Clear { reg: *slot as Reg });
        }
    }

    fn copy_from(&mut self, dst: Reg, path: Path) {
        if path.steps.is_empty() {
            self.op(Op::Copy { dst, src: path.root });
        } else {
            let path = self.add_path(path);
            self.op(Op::Load { dst, path });
        }
    }

    /// Puts the values in registers next to each other.
    fn list(&mut self, es: impl ExactSizeIterator<Item = &'p Expr>) -> Reg {
        let first = self.temps(es.len());
        for (r, e) in (first..).zip(es) {
            self.into(e, r);
        }
        first
    }

    /// Arguments of a built-in function, which may read a lone variable where it is.
    fn builtin_args(&mut self, es: &'p [Expr]) -> Reg {
        match es {
            [e] => self.operand(e, &[]),
            _ => self.list(es.iter()),
        }
    }

    // ---- leaving loops and functions ----

    /// Undoes what the scopes from number `from` on have set up. Its inner ones come first.
    fn leave(&mut self, from: usize) {
        for i in (from..self.scopes.len()).rev() {
            match &self.scopes[i] {
                Scope::Catch => self.op(Op::Uncatch),
                Scope::Tasks(tasks) => {
                    let tasks = *tasks;
                    self.wait_all(tasks);
                }
                Scope::Variables(slots) => {
                    let slots = *slots;
                    self.empty(slots);
                }
                Scope::Loop { moved: None, .. } | Scope::Inline { .. } => {}
                Scope::Loop {
                    moved: Some((at, var, path)),
                    ..
                } => {
                    let (at, var, path) = (*at, *var, path.clone());
                    self.op(Op::RefBack { at, var });
                    self.unlend();
                    self.set(path, at);
                }
            }
        }
    }

    fn empty(&mut self, slots: &[u32]) {
        for slot in slots {
            self.op(Op::Clear { reg: *slot as Reg });
        }
    }

    /// Compiles the code of an `Expr::Scoped` with `code`.
    fn scoped(&mut self, slots: &'p [u32], code: impl FnOnce(&mut Self)) {
        self.scopes.push(Scope::Variables(slots));
        code(self);
        self.scopes.pop();
        self.empty(slots);
    }

    /// Compiles code with tasks. `code` compiles what is in it.
    fn tasks(&mut self, slot: u32, code: impl FnOnce(&mut Self)) {
        let tasks = slot as Reg;
        self.call_builtin(Builtin::NewTasks, tasks, tasks, 0);
        self.scopes.push(Scope::Tasks(tasks));
        code(self);
        self.scopes.pop();
    }

    fn wait_all(&mut self, tasks: Reg) {
        let top = self.top;
        let dst = self.temp();
        self.call_builtin(Builtin::WaitAll, dst, tasks, 1);
        self.top = top;
    }

    /// Calls a built-in function whose arguments are in the registers from `args` on.
    fn call_builtin(&mut self, b: Builtin, dst: Reg, args: Reg, count: usize) {
        self.code.builtins.push(b);
        let builtin = self.code.builtins.len() as u32 - 1;
        let count = self.small(count);
        self.op(Op::Builtin {
            count,
            dst,
            args,
            builtin,
        });
    }

    fn unlend(&mut self) {
        if !self.code.generator {
            self.op(Op::Unlend);
        }
    }

    fn must_undo(&self, from: usize) -> bool {
        self.scopes[from..].iter().any(|s| {
            matches!(
                s,
                Scope::Catch | Scope::Tasks(_) | Scope::Variables(_) | Scope::Loop { moved: Some(_), .. }
            )
        })
    }

    /// The scope of the loop that has `n` loops inside it here.
    fn loop_at(&self, n: u32) -> usize {
        let loops = self.scopes.iter().enumerate().rev();
        let mut loops = loops.filter(|(_, s)| matches!(s, Scope::Loop { .. }));
        loops.nth(n as usize).expect("checked: there is such a loop").0
    }

    /// Which scope is that of the innermost function that was put in its place.
    fn inline_at(&self) -> Option<usize> {
        self.scopes.iter().rposition(|s| matches!(s, Scope::Inline { .. }))
    }

    /// Leaves the function that was put in its place with the scope `at`, whose value is set.
    fn leave_inline(&mut self, at: usize) {
        let Scope::Inline { end, temps, .. } = self.scopes[at] else {
            unreachable!("found by `inline_at`")
        };
        for r in temps..self.top {
            self.op(Op::Clear { reg: r as Reg });
        }
        self.jump(end);
    }

    fn return_value(&mut self, e: &'p Expr) {
        if let Some(at) = self.inline_at() {
            let Scope::Inline { dst, .. } = self.scopes[at] else {
                unreachable!("found by `inline_at`")
            };
            if self.must_undo(at) {
                let v = self.fresh(e);
                self.leave(at);
                self.op(Op::Take { dst, src: v });
            } else {
                self.into(e, dst);
            }
            return self.leave_inline(at);
        }
        let src = if self.must_undo(0) {
            self.fresh(e)
        } else {
            self.operand(e, &[])
        };
        self.leave(0);
        self.op(Op::Return {
            src,
            top: self.top as Reg,
        });
    }

    /// Compiles the last expression of a function, and returns its value.
    fn tail(&mut self, e: &'p Expr) {
        let top = self.top;
        match e {
            Expr::Block(es) if !es.is_empty() => {
                let (last, es) = es.split_last().expect("it is not empty");
                for e in es {
                    self.effect(e);
                }
                self.tail(last);
            }
            Expr::If(c, a, Some(b)) => {
                let other = self.label();
                self.cond(c, false, other);
                self.tail(a);
                self.place(other);
                self.tail(b);
            }
            Expr::Match(v, arms) => self.arms(v, arms, |c, e| c.tail(e)),
            Expr::Return(e) => self.tail(e),
            Expr::Inline(i) => {
                let around = self.start_inline(i);
                self.tail(&i.body);
                self.overflow = around;
            }
            Expr::Unchecked(e) => {
                let around = replace(&mut self.overflow, Overflow::Wraps);
                self.tail(e);
                self.overflow = around;
            }
            Expr::Tasks(slot, e) => self.tasks(*slot, |c| c.tail(e)),
            // All variables are gone when the function returns.
            Expr::Scoped(_, e) => self.tail(e),
            e if gives_nothing(e) => {
                self.effect(e);
                self.leave(0);
                self.op(Op::ReturnUnit { top: self.top as Reg });
            }
            e => self.return_value(e),
        }
        self.top = top;
    }

    // ---- statements ----

    /// Compiles an expression whose value is not needed.
    fn effect(&mut self, e: &'p Expr) {
        let top = self.top;
        match e {
            Expr::Unit | Expr::Missing | Expr::Lit(_) => {}
            Expr::Block(es) => es.iter().for_each(|e| self.effect(e)),
            Expr::Drop(e) => match &**e {
                e @ (Expr::Block(_)
                | Expr::Scoped(..)
                | Expr::If(..)
                | Expr::Match(..)
                | Expr::Unchecked(_)
                | Expr::Inline(_)) => self.effect(e),
                e => {
                    let t = self.fresh(e);
                    self.done_with(t, e);
                }
            },
            Expr::If(c, a, b) => {
                let (other, end) = (self.label(), self.label());
                self.cond(c, false, other);
                self.effect(a);
                if let Some(b) = b {
                    self.jump(end);
                    self.place(other);
                    self.effect(b);
                } else {
                    self.place(other);
                }
                self.place(end);
            }
            Expr::Match(v, arms) => self.arms(v, arms, |c, e| c.effect(e)),
            Expr::Unchecked(e) => {
                let around = replace(&mut self.overflow, Overflow::Wraps);
                self.effect(e);
                self.overflow = around;
            }
            Expr::Scoped(slots, e) => self.scoped(slots, |c| c.effect(e)),
            Expr::Let(slot, e) => self.into(e, *slot as Reg),
            Expr::Inline(i) if !i.returns => {
                let around = self.start_inline(i);
                self.effect(&i.body);
                self.end_inline(i, around);
            }
            Expr::Default(slot, e) => {
                let given = self.label();
                self.op(Op::JumpGiven {
                    reg: *slot as Reg,
                    to: given.0 as u32,
                });
                self.into(e, *slot as Reg);
                self.place(given);
            }
            Expr::Unpack(pat, e) => {
                let v = self.operand(e, &[]);
                self.test(pat, v, None);
                self.done_with(v, e);
            }
            Expr::Assign(p, e) if p.steps.is_empty() => self.into(e, p.slot as Reg),
            Expr::Assign(p, e) => {
                let indices: Vec<&Expr> = p.steps.iter().filter_map(index_of).collect();
                let v = self.operand(e, &indices);
                self.assign(p, v);
            }
            Expr::AssignParts(Dest::Parts(to), e) if matches!(&**e, Expr::Tuple(es) if es.len() == to.len()) => {
                let Expr::Tuple(es) = &**e else { unreachable!() };
                let first = self.list(es.iter());
                for (r, to) in (first..).zip(to) {
                    self.assign_parts(to, r);
                }
            }
            Expr::AssignParts(to, e) => {
                let v = self.fresh(e);
                self.assign_parts(to, v);
            }
            Expr::AssignOp(p, op, e, span) => {
                if p.steps.is_empty() {
                    let dst = p.slot as Reg;
                    self.operator(*op, dst, dst, e, *span);
                } else {
                    let indices: Vec<&Expr> = p.steps.iter().filter_map(index_of).collect();
                    let val = self.operand(e, &indices);
                    let path = self.path(p, &[]);
                    let steps = path.steps.clone();
                    let path = self.add_path(path);
                    let (op, wraps) = (*op, matches!(self.overflow, Overflow::Wraps));
                    self.emit(Op::Update { op, wraps, path, val }, *span);
                    if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem) {
                        self.on_overflow();
                    }
                    self.done_with(val, e);
                    self.done_path(&steps, p);
                }
            }
            Expr::Loop(body) => self.loop_(body, None),
            Expr::While(c, body) => {
                let (start, next, end) = (self.label(), self.label(), self.label());
                self.jump(next);
                self.place(start);
                self.body(body, next, end, self.top, None);
                self.place(next);
                self.cond(c, true, start);
                self.place(end);
            }
            Expr::ForRange {
                slot,
                lo,
                hi,
                inclusive,
                body,
            } => {
                let at = self.list([&**lo, &**hi].into_iter());
                let var = *slot as Reg;
                let (start, next, end) = (self.label(), self.label(), self.label());
                self.op(Op::RangeStart {
                    inclusive: *inclusive,
                    at,
                    var,
                    to: end.0 as u32,
                });
                self.place(start);
                self.body(body, next, end, self.top, None);
                self.place(next);
                self.op(Op::RangeNext {
                    at,
                    var,
                    to: start.0 as u32,
                });
                self.place(end);
                self.op(Op::Clear { reg: at });
                self.op(Op::Clear { reg: at + 1 });
            }
            Expr::For(over, f) => {
                let at = self.temps(2);
                self.into(over, at);
                self.op(Op::Iter { at });
                self.items(f, at, top, None);
            }
            Expr::ForRef(place, f) => {
                let count = place.steps.iter().filter_map(index_of).count();
                let first = self.temps(count);
                let at = self.temps(2);
                let mut index = first;
                let path = self.lasting_path(place, &mut index);
                self.take(at, path.clone());
                self.op(Op::Iter { at });
                // One that yields only changes variables of its own, which are gone after an error.
                if !self.code.generator {
                    let path = self.add_path(path.clone());
                    let var = f.var as Reg;
                    self.op(Op::Lend { at, var, path });
                }
                self.items(f, at, top, Some(path));
            }
            Expr::Return(e) => self.return_value(e),
            Expr::Yield(e) => {
                let src = self.operand(e, &[]);
                self.op(Op::Yield { src });
            }
            Expr::Break(n, value) => {
                let to = self.loop_at(*n);
                let Scope::Loop {
                    end, value: dst, temps, ..
                } = self.scopes[to]
                else {
                    unreachable!("this is a loop")
                };
                match (value, dst) {
                    (Some(e), Some(dst)) if self.must_undo(to) => {
                        let v = self.fresh(e);
                        self.leave(to);
                        self.op(Op::Take { dst, src: v });
                    }
                    (Some(e), Some(dst)) => self.into(e, dst),
                    (Some(e), None) => {
                        self.effect_of_value(e);
                        self.leave(to);
                    }
                    (None, dst) => {
                        self.leave(to);
                        if let Some(dst) = dst {
                            self.op(Op::Unit { dst });
                        }
                    }
                }
                for r in temps..top {
                    self.op(Op::Clear { reg: r as Reg });
                }
                self.jump(end);
            }
            Expr::Continue(n) => {
                let to = self.loop_at(*n);
                let Scope::Loop { next, body_temps, .. } = self.scopes[to] else {
                    unreachable!("this is a loop")
                };
                self.leave(to + 1);
                for r in body_temps..top {
                    self.op(Op::Clear { reg: r as Reg });
                }
                self.jump(next);
            }
            Expr::Assert(cond, msg, span) => self.assert(cond, msg.as_deref(), *span),
            Expr::BuiltinMut(Builtin::Push, p, args, _) if p.steps.is_empty() => {
                let val = self.operand(&args[0], &[]);
                self.op(Op::Push {
                    arr: p.slot as Reg,
                    val,
                });
            }
            _ => {
                let t = self.fresh(e);
                self.done_with(t, e);
            }
        }
        self.top = top;
    }

    fn effect_of_value(&mut self, e: &'p Expr) {
        let top = self.top;
        let t = self.fresh(e);
        self.done_with(t, e);
        self.top = top;
    }

    /// The body of a loop. It ends at the label `next`.
    fn body(&mut self, body: &'p Expr, next: Label, end: Label, temps: usize, value: Option<Reg>) {
        self.scopes.push(Scope::Loop {
            end,
            next,
            value,
            temps,
            body_temps: self.top,
            moved: None,
        });
        self.effect(body);
        self.scopes.pop();
    }

    fn loop_(&mut self, body: &'p Expr, value: Option<Reg>) {
        let (start, end) = (self.label(), self.label());
        self.place(start);
        self.body(body, start, end, self.top, value);
        self.jump(start);
        self.place(end);
    }

    /// The loop over a collection, whose state is in `at`. Its temporaries start at `temps`.
    /// If `from` is given, it moves the items out of the collection and back, and then the
    /// collection to `from`.
    fn items(&mut self, f: &'p For, at: Reg, temps: usize, from: Option<Path>) {
        let (start, next, end, done) = (self.label(), self.label(), self.label(), self.label());
        let var = f.var as Reg;
        let key = f.key.map_or(NO_REG, |k| k as Reg);
        let test = if from.is_some() { done } else { next };
        self.jump(test);
        self.place(start);
        let moves = from.is_some();
        self.scopes.push(Scope::Loop {
            end,
            next,
            value: None,
            temps,
            body_temps: self.top,
            moved: from.clone().map(|p| (at, var, p)),
        });
        self.effect(&f.body);
        self.scopes.pop();
        self.place(next);
        if moves {
            self.op(Op::RefBack { at, var });
        }
        self.place(done);
        let to = start.0 as u32;
        let op = if moves {
            Op::RefNext { at, key, var, to }
        } else {
            Op::Next { at, key, var, to }
        };
        self.emit(op, f.span);
        if let Some(path) = from {
            self.unlend();
            self.set(path, at);
            for r in temps..at as usize {
                self.op(Op::Clear { reg: r as Reg });
            }
        }
        self.place(end);
    }

    fn assert(&mut self, cond: &'p Expr, msg: Option<&'p Expr>, span: Span) {
        use BinOp::{Eq, Ge, Gt, Le, Lt, Ne};
        let holds = self.label();
        // The values that a message shows are kept until it is made.
        let mut used = vec![];
        let (why, a, b) = match cond {
            Expr::Binary(op @ (Eq | Ne | Lt | Le | Gt | Ge), l, r, at) | Expr::Compare(op, l, r, _, at) => {
                let later: Vec<&Expr> = [&**r].into_iter().chain(msg).collect();
                let a = self.operand(l, &later);
                let b = self.operand(r, &later[1..]);
                let (x, y) = (self.temp(), self.temp());
                // A comparison uses up temporaries, so it gets copies.
                self.op(Op::Copy { dst: x, src: a });
                self.op(Op::Copy { dst: y, src: b });
                let to = holds.0 as u32;
                if self.in_full(cond) {
                    let (op, dst, a, b) = (*op, x, x, y);
                    self.emit(Op::Compare { op, dst, a, b }, *at);
                    let (reg, when) = (x, true);
                    self.op(Op::JumpIf { reg, when, to });
                } else {
                    self.emit(compare(*op, true, x, y, to), *at);
                }
                used.extend([(a, &**l), (b, &**r)]);
                (Why::Compare, a, b)
            }
            Expr::Is(value, pat) => {
                let v = self.operand(value, &msg.into_iter().collect::<Vec<_>>());
                let fails = self.label();
                self.test(pat, v, Some(fails));
                self.jump(holds);
                self.place(fails);
                used.push((v, &**value));
                (Why::Is, v, NO_REG)
            }
            Expr::Panics(code, text) => {
                let r = self.temps(2);
                self.catch(code, text.as_deref(), r, false);
                self.op(Op::JumpIf {
                    reg: r,
                    when: true,
                    to: holds.0 as u32,
                });
                used.push((r + 1, cond));
                (Why::Panics, r + 1, NO_REG)
            }
            _ => {
                self.cond(cond, true, holds);
                (Why::Plain, NO_REG, NO_REG)
            }
        };
        let msg = msg.map_or(NO_REG, |m| self.fresh(m));
        self.emit(Op::Fail { why, a, b, msg }, span);
        self.place(holds);
        for (r, e) in used {
            if !self.plain(e) {
                self.done(r);
            }
        }
    }

    /// Runs code that should stop with an error. `dst` tells whether it did, with the message
    /// `text`, and the register after it gets an arr of what else happened. `keeps` tells whether
    /// what the code had changed stays that way.
    fn catch(&mut self, code: &'p Expr, text: Option<&'p Expr>, dst: Reg, keeps: bool) {
        match text {
            Some(t) => self.into(t, dst + 1),
            None => self.op(Op::Unit { dst: dst + 1 }),
        }
        let end = self.label();
        self.op(Op::Catch {
            dst,
            keeps,
            to: end.0 as u32,
        });
        self.scopes.push(Scope::Catch);
        let inside = match self.overflow {
            Overflow::Wraps => Overflow::Wraps,
            // This code handles its own errors.
            _ => Overflow::Stops,
        };
        let around = replace(&mut self.overflow, inside);
        let src = self.fresh(code);
        self.overflow = around;
        self.scopes.pop();
        self.op(Op::EndCatch { dst, src });
        self.place(end);
    }

    // ---- expressions ----

    /// `dst = a op b`, where `b` is still to be compiled.
    fn operator(&mut self, op: BinOp, dst: Reg, a: Reg, b: &'p Expr, span: Span) {
        let wraps = matches!(self.overflow, Overflow::Wraps);
        if let Some(n) = self.small_int(b) {
            let op = match op {
                BinOp::Add if wraps => Some(Op::WrapAddInt { dst, a, n }),
                BinOp::Sub if wraps => Some(Op::WrapSubInt { dst, a, n }),
                BinOp::Mul if wraps => Some(Op::WrapMulInt { dst, a, n }),
                BinOp::Add => Some(Op::AddInt { dst, a, n }),
                BinOp::Sub => Some(Op::SubInt { dst, a, n }),
                BinOp::Mul => Some(Op::MulInt { dst, a, n }),
                BinOp::Div if n > 0 => Some(Op::DivInt { dst, a, n }),
                BinOp::Rem if n > 0 => Some(Op::RemInt { dst, a, n }),
                _ => None,
            };
            if let Some(op) = op {
                self.emit(op, span);
                return self.on_overflow();
            }
        }
        let b = self.operand(b, &[]);
        let op = match op {
            BinOp::Add if wraps => Op::WrapAdd { dst, a, b },
            BinOp::Sub if wraps => Op::WrapSub { dst, a, b },
            BinOp::Mul if wraps => Op::WrapMul { dst, a, b },
            BinOp::Div if wraps => Op::WrapDiv { dst, a, b },
            BinOp::Add => Op::Add { dst, a, b },
            BinOp::Sub => Op::Sub { dst, a, b },
            BinOp::Mul => Op::Mul { dst, a, b },
            BinOp::Div => Op::Div { dst, a, b },
            BinOp::Rem => Op::Rem { dst, a, b },
            op => return self.emit(Op::Binary { op, dst, a, b }, span),
        };
        self.emit(op, span);
        self.on_overflow();
    }

    /// Follows every operation that may overflow.
    fn on_overflow(&mut self) {
        let Overflow::Leaves { none, scopes, temps } = &mut self.overflow else {
            return;
        };
        temps.end = temps.end.max(self.top);
        let (none, scopes) = (*none, *scopes);
        if !self.must_undo(scopes) {
            return self.op(Op::OnOverflow { to: none.0 as u32 });
        }
        let (out, on) = (self.label(), self.label());
        self.op(Op::OnOverflow { to: out.0 as u32 });
        self.jump(on);
        self.place(out);
        self.leave(scopes);
        self.jump(none);
        self.place(on);
    }

    /// Puts the value of `e` in `dst`, which is written last.
    fn into(&mut self, e: &'p Expr, dst: Reg) {
        let top = self.top;
        match e {
            Expr::Unit => self.op(Op::Unit { dst }),
            Expr::Missing => self.op(Op::Missing { dst }),
            Expr::Lit(i) => self.op(Op::Lit { dst, lit: *i }),
            Expr::Const(i) => self.op(Op::Const { dst, id: *i }),
            Expr::Load(p) if p.steps.is_empty() && p.slot == dst as u32 => {}
            Expr::Load(p) => self.load(p, dst),
            Expr::Call(f, call) => self.call(Callee::Func(*f), call, dst),
            Expr::Inline(i) => {
                let around = self.start_inline(i);
                if i.returns {
                    let end = self.label();
                    let temps = self.top;
                    self.scopes.push(Scope::Inline { end, dst, temps });
                    self.into(&i.body, dst);
                    self.scopes.pop();
                    self.place(end);
                } else {
                    self.into(&i.body, dst);
                }
                self.end_inline(i, around);
            }
            Expr::CallValue(f, call) => {
                let args: Vec<&Expr> = call.args.iter().flat_map(parts_of_arg).collect();
                let r = self.operand(f, &args);
                self.call(Callee::Value(r), call, dst);
                self.done(r);
            }
            Expr::TraitCall(t, m, call) => self.call(Callee::Trait(*t, *m), call, dst),
            Expr::Binary(op, l, r, span) => {
                let a = self.operand(l, &[r]);
                self.operator(*op, dst, a, r, *span);
            }
            Expr::Compare(op, l, r, _, span) if !self.in_full(e) => {
                let a = self.operand(l, &[r]);
                self.operator(*op, dst, a, r, *span);
            }
            Expr::Compare(op, l, r, _, span) => {
                let a = self.operand(l, &[r]);
                let b = self.operand(r, &[]);
                self.emit(Op::Compare { op: *op, dst, a, b }, *span);
            }
            Expr::And(..) | Expr::Or(..) | Expr::Not(_) | Expr::Is(..) => {
                let (no, end) = (self.label(), self.label());
                self.cond(e, false, no);
                self.op(Op::Bool { dst, value: true });
                self.jump(end);
                self.place(no);
                self.op(Op::Bool { dst, value: false });
                self.place(end);
            }
            Expr::If(c, a, b) => {
                let (other, end) = (self.label(), self.label());
                self.cond(c, false, other);
                self.into(a, dst);
                self.jump(end);
                self.place(other);
                match b {
                    Some(b) => self.into(b, dst),
                    None => self.op(Op::Unit { dst }),
                }
                self.place(end);
            }
            Expr::Match(v, arms) => self.arms(v, arms, |c, e| c.into(e, dst)),
            Expr::Block(es) => match es.split_last() {
                Some((last, es)) => {
                    es.iter().for_each(|e| self.effect(e));
                    self.into(last, dst);
                }
                None => self.op(Op::Unit { dst }),
            },
            Expr::Scoped(slots, e) => self.scoped(slots, |c| c.into(e, dst)),
            Expr::Loop(body) => self.loop_(body, Some(dst)),
            Expr::Interp(pieces) => {
                let mut format = Vec::new();
                let mut values = Vec::new();
                for p in pieces {
                    format.push(match p {
                        ir::Piece::Lit(s) => Piece::Lit(s.clone()),
                        ir::Piece::Expr(e) => {
                            values.push(e);
                            Piece::Value
                        }
                    });
                }
                let args = match values.as_slice() {
                    [e] => self.operand(e, &[]),
                    _ => self.list(values.into_iter()),
                };
                self.code.formats.push(format);
                self.op(Op::Format {
                    dst,
                    args,
                    format: self.code.formats.len() as u32 - 1,
                });
            }
            Expr::Arr(es) if es.len() <= MANY => {
                let args = self.list(es.iter());
                let count = es.len() as Reg;
                self.op(Op::Arr { dst, args, count });
            }
            Expr::Arr(es) => {
                let arr = self.temp();
                self.op(Op::Arr {
                    dst: arr,
                    args: arr,
                    count: 0,
                });
                for e in es {
                    let top = self.top;
                    let val = self.fresh(e);
                    self.op(Op::Push { arr, val });
                    self.top = top;
                }
                self.put(dst, arr);
            }
            Expr::Tuple(es) => {
                let args = self.list(es.iter());
                let count = self.small(es.len());
                self.op(Op::Tuple { dst, args, count });
            }
            Expr::Map(pairs) if pairs.len() <= MANY => {
                let all: Vec<&Expr> = pairs.iter().flat_map(|(k, v)| [k, v]).collect();
                let count = all.len() as Reg;
                let args = self.list(all.into_iter());
                self.op(Op::Map { dst, args, count });
            }
            Expr::Map(pairs) => {
                let map = self.temp();
                self.op(Op::Map {
                    dst: map,
                    args: map,
                    count: 0,
                });
                for (k, v) in pairs {
                    let top = self.top;
                    let key = self.fresh(k);
                    let val = self.fresh(v);
                    self.op(Op::Insert { map, key, val });
                    self.top = top;
                }
                self.put(dst, map);
            }
            Expr::Struct(id, fields) => {
                let args = self.temps(fields.len());
                for (i, e) in fields {
                    self.into(e, args + *i as Reg);
                }
                let count = self.small(fields.len());
                self.op(Op::Struct {
                    dst,
                    args,
                    count,
                    id: *id,
                });
            }
            Expr::Variant(id, v, es) => {
                let args = self.list(es.iter());
                let count = self.small(es.len());
                let variant = self.small(*v as usize);
                self.op(Op::Enum {
                    count,
                    variant,
                    dst,
                    args,
                    id: *id,
                });
            }
            Expr::Field(b, i) => {
                let src = self.operand(b, &[]);
                let i = self.small(*i as usize);
                self.op(Op::Part { dst, src, i });
                self.done(src);
            }
            Expr::Index(b, i, span) => {
                let src = self.operand(b, &[i]);
                let at = self.operand(i, &[]);
                self.emit(Op::Index { dst, src, i: at }, *span);
                self.done(src);
                self.done_with(at, i);
            }
            Expr::Closure(func, uses) => {
                let pick = |by_ref| {
                    let used = uses.iter().filter(move |c| c.by_ref == by_ref);
                    used.map(|c| (c.from as Reg, c.to as Reg)).collect()
                };
                self.code.closures.push(Closure {
                    func: *func,
                    copies: pick(false),
                    refs: pick(true),
                });
                self.op(Op::Closure {
                    dst,
                    closure: self.code.closures.len() as u32 - 1,
                });
            }
            Expr::Builtin(b @ (Builtin::Len | Builtin::IsEmpty | Builtin::ByteLen), es, _) => {
                let what = match b {
                    Builtin::Len => Size::Len,
                    Builtin::IsEmpty => Size::IsEmpty,
                    _ => Size::ByteLen,
                };
                let src = self.operand(&es[0], &[]);
                self.op(Op::Size { what, dst, src });
                self.done(src);
            }
            Expr::Builtin(b, es, span) => {
                let args = self.builtin_args(es);
                let b = match (b, &self.overflow) {
                    (Builtin::Pow, Overflow::Wraps) => Builtin::WrappingPow,
                    (Builtin::Abs, Overflow::Wraps) => Builtin::WrappingAbs,
                    _ => *b,
                };
                self.span = *span;
                self.call_builtin(b, dst, args, es.len());
                if matches!(b, Builtin::Pow | Builtin::Abs) {
                    self.on_overflow();
                }
            }
            Expr::BuiltinMut(b, p, es, span) => {
                let later: Vec<&Expr> = es.iter().collect();
                let path = self.path(p, &later);
                let steps = path.steps.clone();
                let args = self.list(es.iter());
                let count = self.small(es.len());
                self.code.changes.push(Change {
                    builtin: *b,
                    path,
                    args,
                    count,
                });
                let change = self.code.changes.len() as u32 - 1;
                self.emit(Op::Change { dst, change }, *span);
                self.done_path(&steps, p);
            }
            Expr::Range(lo, hi, inclusive) => {
                let later: Vec<&Expr> = hi.iter().map(|e| &**e).collect();
                let lo = self.operand(lo, &later);
                let hi = hi.as_ref().map_or(NO_REG, |e| self.operand(e, &[]));
                self.op(Op::Range {
                    inclusive: *inclusive,
                    dst,
                    lo,
                    hi,
                });
            }
            Expr::Panics(code, text) => {
                let r = self.temps(2);
                self.catch(code, text.as_deref(), r, false);
                self.op(Op::Clear { reg: r + 1 });
                self.op(Op::Take { dst, src: r });
            }
            Expr::Caught(code) => {
                let r = self.temps(2);
                self.catch(code, None, r, true);
                self.op(Op::Clear { reg: r + 1 });
                self.op(Op::Take { dst, src: r });
            }
            Expr::Neg(x, span) => {
                let a = self.operand(x, &[]);
                let wraps = matches!(self.overflow, Overflow::Wraps);
                let op = if wraps {
                    Op::WrapNeg { dst, a }
                } else {
                    Op::Neg { dst, a }
                };
                self.emit(op, *span);
                self.on_overflow();
            }
            // One around a whole function is compiled by `tail`.
            Expr::Tasks(slot, code) => self.tasks(*slot, |c| {
                let v = c.fresh(code);
                c.wait_all(*slot as Reg);
                c.put(dst, v);
            }),
            Expr::Unchecked(x) => {
                let around = replace(&mut self.overflow, Overflow::Wraps);
                self.into(x, dst);
                self.overflow = around;
            }
            Expr::Checked(x) => {
                let (none, end) = (self.label(), self.label());
                let inside = Overflow::Leaves {
                    none,
                    scopes: self.scopes.len(),
                    temps: self.top..self.top,
                };
                let around = replace(&mut self.overflow, inside);
                let args = self.fresh(x);
                let Overflow::Leaves { temps, .. } = replace(&mut self.overflow, around) else {
                    unreachable!("set above")
                };
                let option = |count, variant| Op::Enum {
                    count,
                    variant: variant as u16,
                    dst,
                    args,
                    id: OPTION,
                };
                self.op(option(1, SOME));
                self.jump(end);
                self.place(none);
                for r in temps {
                    self.op(Op::Clear { reg: r as Reg });
                }
                self.op(option(0, NONE));
                self.place(end);
            }
            Expr::Cast(x, to, span) => {
                let a = self.operand(x, &[]);
                let (wraps, to) = (matches!(self.overflow, Overflow::Wraps), *to);
                let op = if wraps {
                    Op::WrapCast { dst, a, to }
                } else {
                    Op::Cast { dst, a, to }
                };
                self.emit(op, *span);
                self.on_overflow();
            }
            Expr::Try(x) => {
                let src = self.operand(x, &[]);
                let good = self.label();
                self.op(Op::Try {
                    dst,
                    src,
                    to: good.0 as u32,
                });
                if let Some(at) = self.inline_at() {
                    let Scope::Inline { dst, .. } = self.scopes[at] else {
                        unreachable!("found by `inline_at`")
                    };
                    if self.must_undo(at) && !self.is_temp(src) {
                        let t = self.temp();
                        self.put(t, src);
                        self.leave(at);
                        self.put(dst, t);
                    } else {
                        self.leave(at);
                        self.put(dst, src);
                    }
                    self.leave_inline(at);
                    self.place(good);
                    self.top = top;
                    return;
                }
                let undo = self.must_undo(0);
                let v = if undo && !self.is_temp(src) {
                    let t = self.temp();
                    self.put(t, src);
                    t
                } else {
                    src
                };
                self.leave(0);
                self.op(Op::Return {
                    src: v,
                    top: self.top as Reg,
                });
                self.place(good);
            }
            // These never give a value.
            Expr::Return(_) | Expr::Break(..) | Expr::Continue(_) => self.effect(e),
            e => {
                debug_assert!(gives_nothing(e), "every expression with a value is compiled above");
                self.effect(e);
                self.op(Op::Unit { dst });
            }
        }
        self.top = top;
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
        Expr::Scoped(_, e) => gives_plain(e),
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
    if let Expr::Scoped(_, e) = e {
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

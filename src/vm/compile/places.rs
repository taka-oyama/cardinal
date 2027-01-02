use super::*;

impl<'p> Compiler<'p> {
    // ---- places ----

    /// Works out the indices of a place. `later` runs before the place is used.
    pub(super) fn path(&mut self, p: &'p Place, later: &[&'p Expr]) -> Path {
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
    pub(super) fn lasting_path(&mut self, p: &'p Place, at: &mut Reg) -> Path {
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

    pub(super) fn add_path(&mut self, p: Path) -> u32 {
        self.code.paths.push(p);
        self.code.paths.len() as u32 - 1
    }

    /// Empties the temporaries of a path.
    pub(super) fn done_path(&mut self, steps: &[Step], p: &'p Place) {
        for (s, from) in steps.iter().zip(&p.steps) {
            if let (Step::Index(r, _), ir::Step::Index(e, _)) = (s, from) {
                self.done_with(*r, e);
            }
        }
    }

    pub(super) fn load(&mut self, p: &'p Place, dst: Reg) {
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
    pub(super) fn assign(&mut self, p: &'p Place, val: Reg) {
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

    pub(super) fn set(&mut self, path: Path, val: Reg) {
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

    pub(super) fn take(&mut self, dst: Reg, path: Path) {
        if path.steps.is_empty() {
            self.op(Op::Take { dst, src: path.root });
        } else {
            let path = self.add_path(path);
            self.op(Op::TakeFrom { dst, path });
        }
    }

    pub(super) fn assign_parts(&mut self, to: &'p Dest, val: Reg) {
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

    pub(super) fn call(&mut self, callee: Callee, call: &'p Call, dst: Reg) {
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
            Callee::Func(func) if self.prog.fns[func as usize].generator => Op::CallGen {
                dst: result,
                args,
                func,
            },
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
    pub(super) fn start_inline(&mut self, i: &'p ir::Inline) -> Overflow {
        if !i.clear.is_empty() {
            self.scopes.push(Scope::Variables(&i.clear));
        }
        for (slot, e) in &i.lets {
            self.into(e, *slot as Reg);
        }
        let inside = if i.wraps { Overflow::Wraps } else { Overflow::Stops };
        replace(&mut self.overflow, inside)
    }

    pub(super) fn end_inline(&mut self, i: &ir::Inline, around: Overflow) {
        self.overflow = around;
        if !i.clear.is_empty() {
            self.scopes.pop();
        }
        for slot in &i.clear {
            self.op(Op::Clear { reg: *slot as Reg });
        }
    }

    pub(super) fn copy_from(&mut self, dst: Reg, path: Path) {
        if path.steps.is_empty() {
            self.op(Op::Copy { dst, src: path.root });
        } else {
            let path = self.add_path(path);
            self.op(Op::Load { dst, path });
        }
    }

    /// Puts the values in registers next to each other.
    pub(super) fn list(&mut self, es: impl ExactSizeIterator<Item = &'p Expr>) -> Reg {
        let first = self.temps(es.len());
        for (r, e) in (first..).zip(es) {
            self.into(e, r);
        }
        first
    }

    /// Arguments of a built-in function, which may read a lone variable where it is.
    pub(super) fn builtin_args(&mut self, es: &'p [Expr]) -> Reg {
        match es {
            [e] => self.operand(e, &[]),
            _ => self.list(es.iter()),
        }
    }

    // ---- leaving loops and functions ----

    /// Undoes what the scopes from number `from` on have set up. Its inner ones come first.
    pub(super) fn leave(&mut self, from: usize) {
        for i in (from..self.scopes.len()).rev() {
            match &self.scopes[i] {
                Scope::Catch => self.handle(HandleStep::Uncatch),
                Scope::Tasks(tasks) => {
                    let tasks = *tasks;
                    self.wait_all(tasks);
                }
                Scope::Defer(code) => {
                    let code = *code;
                    // It is not inside of what has been left already.
                    let left = self.scopes.split_off(i);
                    self.handle(HandleStep::RunDeferred);
                    self.deferred(code);
                    self.scopes.extend(left);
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

    pub(super) fn empty(&mut self, slots: &[u32]) {
        for slot in slots {
            self.op(Op::Clear { reg: *slot as Reg });
        }
    }

    /// Compiles the code of an `Expr::Scoped` with `code`.
    pub(super) fn scoped(&mut self, slots: &'p [u32], code: impl FnOnce(&mut Self)) {
        self.scopes.push(Scope::Variables(slots));
        code(self);
        self.scopes.pop();
        self.empty(slots);
    }

    /// Compiles what follows a `defer` with `rest`, and then its code. An error in `rest` goes on at that code too.
    pub(super) fn deferring<T>(&mut self, code: &'p Expr, rest: impl FnOnce(&mut Self) -> T) -> T {
        let start = self.label();
        self.op(Op::Handle {
            step: HandleStep::Defer,
            top: self.top as Reg,
            to: start.0 as u32,
        });
        self.scopes.push(Scope::Defer(code));
        let v = rest(self);
        self.scopes.pop();
        self.handle(HandleStep::RunDeferred);
        self.place(start);
        self.deferred(code);
        v
    }

    fn handle(&mut self, step: HandleStep) {
        self.op(Op::Handle { step, top: 0, to: 0 });
    }

    /// Compiles the code of a `defer`.
    fn deferred(&mut self, code: &'p Expr) {
        let inside = match self.overflow {
            Overflow::Wraps => Overflow::Wraps,
            // This code handles its own errors.
            _ => Overflow::Stops,
        };
        let around = replace(&mut self.overflow, inside);
        self.effect(code);
        self.overflow = around;
        self.handle(HandleStep::EndDeferred);
    }

    /// Compiles code with tasks. `code` compiles what is in it.
    pub(super) fn tasks(&mut self, slot: u32, code: impl FnOnce(&mut Self)) {
        let tasks = slot as Reg;
        self.call_builtin(Builtin::NewTasks, tasks, tasks, 0);
        self.scopes.push(Scope::Tasks(tasks));
        code(self);
        self.scopes.pop();
    }

    pub(super) fn wait_all(&mut self, tasks: Reg) {
        let top = self.top;
        let dst = self.temp();
        self.call_builtin(Builtin::WaitAll, dst, tasks, 1);
        self.top = top;
    }

    /// Calls a built-in function whose arguments are in the registers from `args` on.
    pub(super) fn call_builtin(&mut self, b: Builtin, dst: Reg, args: Reg, count: usize) {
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

    pub(super) fn unlend(&mut self) {
        if !self.code.generator {
            self.op(Op::Unlend);
        }
    }

    pub(super) fn must_undo(&self, from: usize) -> bool {
        self.scopes[from..].iter().any(|s| {
            matches!(
                s,
                Scope::Catch
                    | Scope::Tasks(_)
                    | Scope::Defer(_)
                    | Scope::Variables(_)
                    | Scope::Loop { moved: Some(_), .. }
            )
        })
    }

    /// The scope of the loop that has `n` loops inside it here.
    pub(super) fn loop_at(&self, n: u32) -> usize {
        let loops = self.scopes.iter().enumerate().rev();
        let mut loops = loops.filter(|(_, s)| matches!(s, Scope::Loop { .. }));
        loops.nth(n as usize).expect("checked: there is such a loop").0
    }

    /// Which scope is that of the innermost function that was put in its place.
    pub(super) fn inline_at(&self) -> Option<usize> {
        self.scopes.iter().rposition(|s| matches!(s, Scope::Inline { .. }))
    }

    /// Leaves the function that was put in its place with the scope `at`, whose value is set.
    pub(super) fn leave_inline(&mut self, at: usize) {
        let Scope::Inline { end, temps, .. } = self.scopes[at] else {
            unreachable!("found by `inline_at`")
        };
        for r in temps..self.top {
            self.op(Op::Clear { reg: r as Reg });
        }
        self.jump(end);
    }

    pub(super) fn return_value(&mut self, e: &'p Expr) {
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
    pub(super) fn tail(&mut self, e: &'p Expr) {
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
}

use super::*;

impl<'a> Checker<'a> {
    // ---- expressions ----

    pub(in crate::check) fn expr(&mut self, e: &'a Expr, want: &Want) -> R<(E, Ty)> {
        let allow_once_new = std::mem::take(&mut self.cx.allow_once_new);
        match &e.kind {
            // These pass `want` on to their branches.
            ExprKind::Block(b) => return self.block(b, want),
            ExprKind::If(cond, then, other) => return self.if_expr(cond, then, other.as_deref(), want, e.span),
            ExprKind::Match(value, arms) => return self.match_expr(value, arms, want, e.span),
            _ => {}
        }
        if allow_once_new
            && let ExprKind::Method { recv, name, .. } = &e.kind
            && name.name == "new"
            && self.path_in_front(recv).is_some_and(|p| p.name == "once")
        {
            self.cx.allow_once_new = true;
        }
        let (ir, ty) = match &e.kind {
            ExprKind::Closure(c) => self.closure(c, want, e.span)?,
            ExprKind::Spawn(c) => self.spawn(c, want, e.span)?,
            ExprKind::Struct(name, fields) => self.struct_lit(name, fields, want, e.span)?,
            ExprKind::With(base, fields) => self.struct_with(base, fields, want, e.span)?,
            ExprKind::Loop(label, body) => self.loop_expr(label.as_ref(), body, want)?,
            ExprKind::Arr(items) => self.arr_lit(items, want, e.span)?,
            ExprKind::Tuple(parts) => self.tuple_lit(parts, want)?,
            ExprKind::Map(pairs) => self.map_lit(pairs, want, e.span)?,
            ExprKind::Variant(name, args) => self.short_variant(name, args.as_deref(), want, e.span)?,
            _ => self.infer(e, want)?,
        };
        match want {
            Want::Any => Ok((ir, ty)),
            // A range is no `seq`, but it becomes one where a `seq` is needed.
            Want::Ty(t)
                if let (Ty::Adt(RANGE, from), Ty::Adt(SEQ, to)) = (self.shallow(&ty), self.shallow(t))
                    && self.unify(&from[0], &to[0]) =>
            {
                self.need(&from[0], Need::Count, e.span);
                Ok((self.range_seq(ir, e.span), t.clone()))
            }
            Want::Ty(t) => {
                self.coerce(&ty, t, e.span)
                    .map_err(|d| self.name_variant(d, t, &e.kind))?;
                let never = self.shallow(&ty) == Ty::Never;
                Ok((ir, if never { Ty::Never } else { t.clone() }))
            }
            Want::Nothing => self.unused(e, ir, ty),
        }
    }

    /// What is left of an expression whose value nothing uses.
    pub(super) fn unused(&mut self, e: &'a Expr, ir: E, ty: Ty) -> R<(E, Ty)> {
        match self.shallow(&ty) {
            t @ (Ty::Never | Ty::Unit) => Ok((ir, t)),
            Ty::Adt(RESULT, _) => Err(Diag::new(e.span, "this `result` is ignored, and it may hold an error")
                .help("handle it with `try` or `match`, or write `_ = ..` to ignore it")),
            Ty::Adt(TASK, t) if matches!(self.shallow(&t[0]), Ty::Adt(RESULT, _)) => {
                let msg = "the `result` of this task is ignored, and it may hold an error";
                Err(Diag::new(e.span, msg).help("keep the task and use `wait()`, or write `_ = ..` to ignore it"))
            }
            Ty::Adt(SEQ, _) => Err(Diag::new(e.span, "this `seq` is not used, so none of it runs")
                .help("loop over it with `for`, or write `_ = ..` to ignore it")),
            _ if matches!(ir, E::Struct(RANGE, _)) => {
                Err(Diag::new(e.span, "this range is not used").help("loop over it with `for`"))
            }
            _ if matches!(ir, E::Panics(..)) => {
                Err(Diag::new(e.span, "nothing checks the answer of `panics?`").help("write `assert(panics?(..))`"))
            }
            _ => {
                // In a `panics?`, it matters that the code stops.
                if !self.cx.f.in_panics {
                    self.dropped(e, &ir, &ty)?;
                }
                Ok((E::Drop(Box::new(ir)), Ty::Unit))
            }
        }
    }

    /// Checks a closure passed to a parameter that is not `deferred`, and tells what it uses.
    pub(super) fn immediate_closure(&mut self, c: &'a Closure, ty: &Ty, span: Span) -> R<(E, Vec<Use>)> {
        let runs = if c.yields { Runs::Later } else { Runs::Now };
        let (e, t, uses) = self.closure_as(c, &Want::Ty(ty.clone()), runs, span)?;
        self.coerce(&t, ty, span)?;
        Ok((e, uses))
    }

    pub(super) fn closure(&mut self, c: &'a Closure, want: &Want, span: Span) -> R<(E, Ty)> {
        let (e, t, _) = self.closure_as(c, want, Runs::Later, span)?;
        Ok((e, t))
    }

    /// `spawn { .. }` and `spawn f(..)`
    pub(super) fn spawn(&mut self, code: &'a Closure, want: &Want, span: Span) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let result = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Adt(TASK, t) => Some(t[0].clone()),
                _ => None,
            },
            _ => None,
        };
        let result = result.unwrap_or_else(|| self.fresh(VarKind::Any, span));
        let tasks = self.tasks(span)?;
        let want = Want::Ty(Ty::Fn([].into(), result.clone().into()));
        let body = &code.body;
        let (code, _, _) = self.closure_as(code, &want, Runs::AsTask, span).map_err(|d| {
            match waits_at(body, d.span) {
                Some(wait) if d.help.is_none() => d.help(format!(
                    "`spawn` starts all that follows it, so keep the task first: `$task := spawn ..`, then `$task.{wait}`"
                )),
                _ => d,
            }
        })?;
        Ok((
            E::Builtin(ir::Builtin::Spawn, vec![self.load_fn(tasks).0, code], span),
            builtins::task(result),
        ))
    }

    /// The slot that tells which tasks belong to the function that this is in. An immediate closure
    /// uses that of the function around it.
    pub(super) fn tasks(&mut self, span: Span) -> R<u32> {
        let innermost = self.cx.outer.len();
        let mut depth = innermost;
        while self.frame(depth).immediate && !self.frame(depth).in_panics {
            depth -= 1;
        }
        let owner = self.frame(depth);
        if owner.yields.is_some() {
            return Err(Diag::new(span, "a function that uses `yield` cannot start a task")
                .help("a loop can leave it before it ends, and then nothing would wait for the task"));
        }
        if owner.in_default {
            return Err(Diag::new(span, "the default of a parameter cannot start a task")
                .help("take an `option`, and start the task in the function"));
        }
        if owner.tasks.is_none() {
            let slot = owner.locals.len() as u32;
            owner.locals.push(Local {
                mutable: false,
                decl: None,
                captured: false,
                in_task: false,
                lent: false,
                immediate: false,
                ty: Ty::Int(IntTy::Int),
            });
            owner.scopes[owner.tasks_scope].insert(TASKS.into(), slot);
            owner.tasks = Some(slot);
        }
        Ok(self.find(TASKS, innermost, span)?.expect("it is there now"))
    }

    pub(super) fn closure_as(&mut self, c: &'a Closure, want: &Want, runs: Runs, span: Span) -> R<(E, Ty, Vec<Use>)> {
        let immediate = runs == Runs::Now;
        let expected = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Fn(params, ret) => Some((params, ret)),
                _ => None,
            },
            _ => None,
        };
        if let Some((params, _)) = &expected
            && params.len() != c.params.len()
        {
            let (want, got) = (params.len(), c.params.len());
            let s = if want == 1 { "" } else { "s" };
            let d = Diag::new(span, format!("expected a function of {want} parameter{s}, found {got}"));
            return Err(match &params[..] {
                [(_, t)] if matches!(self.shallow(t), Ty::Tuple(parts) if parts.len() == got) => {
                    let mark = |p: &ast::ClosureParam| match p.name.name.as_str() {
                        "" => "_".into(),
                        name => format!("${name}"),
                    };
                    let names: Vec<String> = c.params.iter().map(mark).collect();
                    let names = names.join(", ");
                    d.help(match c.short {
                        true => format!("it gets one tuple, so write `|({names})| ..`"),
                        false => format!("it gets one tuple, so take it apart with `({names})`"),
                    })
                }
                _ => d,
            });
        }
        let mut params = Vec::new();
        for (i, p) in c.params.iter().enumerate() {
            let mut mode = caller_mode(p.mode);
            let mut ty = match &p.ty {
                Some(t) => Some(self.lower_here(t)?),
                None => None,
            };
            if let Some((expected, _)) = &expected {
                let (m, t) = &expected[i];
                if p.ty.is_none() {
                    mode.immediate = m.immediate;
                }
                if m.by_ref != mode.by_ref {
                    let how = if m.by_ref { "by reference, as `&@`" } else { "by value" };
                    return err(p.name.span, format!("this parameter is passed {how}"));
                }
                match &ty {
                    Some(ty) => self.coerce(ty, t, p.name.span)?,
                    None => ty = Some(t.clone()),
                }
            }
            let ty = match ty {
                Some(t) => t,
                None => self.fresh(VarKind::Any, p.name.span),
            };
            params.push((mode, ty));
        }
        let ret = match (&c.ret, &expected) {
            (Some(t), _) => self.lower_here(t)?,
            (None, _) if !c.short => Ty::Unit,
            (None, Some((_, ret))) => (**ret).clone(),
            (None, None) => self.fresh(VarKind::Any, span),
        };

        let frame = Frame {
            // The first scope holds the variables copied from outside.
            scopes: vec![HashMap::new(), HashMap::new()],
            ret: ret.clone(),
            immediate,
            is_task: runs == Runs::AsTask,
            wraps: self.cx.f.wraps,
            math: self.cx.f.wraps.then(Vec::new),
            ..Frame::default()
        };
        let outer = std::mem::replace(&mut self.cx.f, frame);
        self.cx.outer.push(outer);
        for (p, (mode, ty)) in c.params.iter().zip(&params) {
            let slot = self.declare_local(&p.name.name, p.mode.mutable, ty.clone(), p.name.span)?;
            self.cx.f.locals[slot as usize].immediate = mode.immediate;
            self.lend(slot, mode.by_ref);
            // The type of the function can ask for a reference.
            if let Some(decl) = self.cx.f.locals[slot as usize].decl.filter(|_| mode.by_ref) {
                self.cx.decls[decl].needs_at = true;
            }
        }
        if c.yields {
            no_refs(c.params.iter().zip(&params).map(|(p, (mode, _))| (*mode, p.name.span)))?;
            let item = self.fresh(VarKind::Any, span);
            self.coerce(&Ty::Adt(SEQ, [item.clone()].into()), &ret, span)?;
            self.cx.f.yields = Some(item);
            self.cx.f.ret = Ty::Unit;
        }
        let want = match self.shallow(&self.cx.f.ret) {
            Ty::Unit => Want::Nothing,
            Ty::Var(_) => Want::Any,
            t => Want::Ty(t),
        };
        let mut parts = Vec::new();
        for (slot, (p, (_, ty))) in c.params.iter().zip(&params).enumerate() {
            if let Some(pat) = &p.pat {
                parts.push(self.unpack_slot(pat, slot as u32, ty)?);
            }
        }
        let (body, t) = self.expr(&c.body, &want)?;
        let body = after(parts, body);
        let ret_now = self.cx.f.ret.clone();
        if let Want::Any = want {
            self.coerce(&t, &ret_now, c.body.span)?;
            if self.shallow(&t) == Ty::Never && matches!(self.shallow(&ret_now), Ty::Var(_)) {
                // It never returns, so any type will do.
                self.unify(&ret_now, &Ty::Unit);
            }
        }
        let outer = self.cx.outer.pop().expect("pushed above");
        let frame = std::mem::replace(&mut self.cx.f, outer);
        frame.math.iter().flatten().for_each(|t| self.math(t));
        self.closures.push(ir::Func {
            name: Some("closure".into()),
            generator: c.yields,
            wraps: frame.wraps,
            user: span.start >= self.user_start,
            slots: frame.locals.len() as u32,
            held: self.held(&frame),
            body: with_tasks(frame.tasks, body),
        });
        match runs {
            Runs::Now => {}
            Runs::Later => self.need(&ret, Need::NoTask(Holder::Closure), span),
            Runs::AsTask => self.need(&ret, Need::NoTask(Holder::Task), span),
        }
        let func = (self.fns.len() + self.closures.len() - 1) as u32;
        let mut uses = Vec::new();
        let mut captures = Vec::new();
        for (from, to) in frame.captures {
            let own = frame.uses.iter().filter(|(slot, ..)| *slot == to);
            let own: Vec<Use> = own.map(|(_, path, changes)| (from, path.clone(), *changes)).collect();
            let by_ref = own.iter().any(|(.., changes)| *changes);
            captures.push(ir::Capture { from, to, by_ref });
            uses.extend(own);
            if !immediate {
                // It copies the whole variable.
                uses.push((from, vec![], false));
            }
        }
        let all = self.cx.f.immediate;
        let noted = uses.iter().filter(|(.., changes)| all || *changes);
        self.cx.f.uses.extend(noted.cloned());
        Ok((E::Closure(func, captures), Ty::Fn(params.into(), ret.into()), uses))
    }

    pub(super) fn if_expr(
        &mut self,
        cond: &'a Expr,
        then: &'a Block,
        other: Option<&'a Expr>,
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        self.cx.f.scopes.push(HashMap::new());
        let cond = self.condition(cond)?;
        let Some(other) = other else {
            if let Want::Ty(t) = want
                && !self.unify(&Ty::Unit, t)
            {
                return Err(no_else(span));
            }
            let (then, _) = self.block(then, &Want::Nothing)?;
            self.end_condition();
            return Ok((E::If(Box::new(cond), Box::new(then), None), Ty::Unit));
        };
        let (then, t1) = self.block(then, want)?;
        self.end_condition();
        let (other, t2) = self.expr(other, &self.join_want(want, &t1))?;
        let ty = if self.shallow(&t1) == Ty::Never { t2 } else { t1 };
        Ok((E::If(Box::new(cond), Box::new(then), Some(Box::new(other))), ty))
    }

    /// Checks a condition. The variables of its `is` patterns go to the innermost scope,
    /// which should cover what only runs if the condition holds.
    pub(super) fn condition(&mut self, e: &'a Expr) -> R<E> {
        match &e.kind {
            ExprKind::Binary(BinOp::And, l, r) => {
                let l = self.condition(l)?;
                Ok(E::And(Box::new(l), Box::new(self.condition(r)?)))
            }
            ExprKind::Is(value, pat) => {
                let (v, t) = self.expr(value, &Want::Any)?;
                let (p, cover) = self.pattern(pat, &t, false)?;
                if cover.always() {
                    let d = Diag::new(pat.span, "this pattern fits every value, so `is` would always be true");
                    return Err(d.help(match &pat.kind {
                        PatKind::Var { .. } => "use `==` to compare with a variable",
                        _ => "use `:=` to take a value apart",
                    }));
                }
                Ok(E::Is(Box::new(v), p))
            }
            _ => Ok(self.expr(e, &Want::Ty(Ty::Bool))?.0),
        }
    }

    /// Closes the scope of a condition's variables.
    pub(super) fn end_condition(&mut self) {
        let scope = self.cx.f.scopes.pop().expect("opened for the condition");
        self.cx.gone.extend(scope.into_keys());
    }

    /// `try`, `try?` or `try!` in front of `inner`, and of all steps in it if it is a chain.
    pub(super) fn try_expr(&mut self, kind: TryKind, inner: &'a Expr, span: Span) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let mut chain = Chain {
            kind,
            opened: false,
            exits: vec![],
        };
        let o = self.try_chain(inner, &mut chain)?;
        let (e, t) = self.read(o, inner.span)?;
        let t = self.known(&t, inner.span)?;
        let (e, t) = match &t {
            Ty::Adt(OPTION, _) if kind == TryKind::Maybe && !chain.opened => {
                return err(span, "this is already an `option`, so it needs no `try?`");
            }
            Ty::Adt(OPTION, _) if kind == TryKind::Maybe => (e, t),
            Ty::Adt(RESULT, args) if kind == TryKind::Maybe => {
                (self.call_own(RESULT, "ok", e, span), builtins::option(args[0].clone()))
            }
            Ty::Adt(id @ (OPTION | RESULT), args) => self.open(e, *id, args, &mut chain, span)?,
            _ if !chain.opened => {
                let t = self.show(&self.apply(&t));
                let word = kind.word();
                return err(
                    inner.span,
                    format!("`{word}` needs an `option` or `result`, found `{t}`"),
                );
            }
            _ if kind == TryKind::Maybe => (E::Variant(OPTION, SOME, vec![e]), builtins::option(t)),
            _ => (e, t),
        };
        // What follows a step only runs if that gave a value.
        let e = chain.exits.into_iter().rev().fold(e, |rest, (step, good, slot)| {
            let value = ir::Pat::Variant(good, vec![ir::Pat::Bind(slot)]);
            let none = E::Variant(OPTION, NONE, vec![]);
            E::Match(Box::new(step), vec![(value, None, rest), (ir::Pat::Wild, None, none)])
        });
        Ok((e, t))
    }

    /// Checks the calls, fields and indexes under a `try`. Each goes to the value inside an `option`
    /// or `result` that does not have it itself.
    pub(super) fn try_chain(&mut self, e: &'a Expr, chain: &mut Chain) -> R<Operand> {
        let span = e.span;
        match &e.kind {
            ExprKind::Var { .. } => self.place_in(e),
            ExprKind::Field(b, f) if self.path_in_front(b).is_none() => {
                let o = self.try_chain(b, chain)?;
                let o = self.go_inside(o, None, chain, b.span)?;
                self.field_in(o, f, b.span)
            }
            ExprKind::Index(b, i) => {
                let o = self.try_chain(b, chain)?;
                let o = self.go_inside(o, None, chain, b.span)?;
                self.index_in(o, i, b.span, span)
            }
            ExprKind::Method {
                recv,
                name,
                targs,
                args,
            } if self.path_in_front(recv).is_none() => {
                let once_recv = self.is_self_field(recv);
                if once_recv {
                    self.cx.allow_once_recv = true;
                }
                let o = self.try_chain(recv, chain);
                self.cx.allow_once_recv = false;
                let once_field = self.cx.once_field.take();
                let o = o?;
                let o = self.go_inside(o, Some(&name.name), chain, recv.span)?;
                if let Operand::Place(p) = &o {
                    self.note_use(p, false);
                }
                let (e, t) = self.method_of(o, recv.span, name, targs, args, span)?;
                self.check_once_method(once_field, name, args, &e, span)?;
                Ok(Operand::Value(e, t, None))
            }
            ExprKind::CallValue(callee, args) => {
                let held = self.immediate_fn(callee)?;
                let (f, t) = match held {
                    Some(slot) => self.load_fn(slot),
                    None => {
                        let o = self.try_chain(callee, chain)?;
                        let o = self.go_inside(o, None, chain, callee.span)?;
                        self.read(o, callee.span)?
                    }
                };
                let (e, t) = self.call_of_value(f, &t, held, callee, args, span)?;
                Ok(Operand::Value(e, t, None))
            }
            _ => self.operand(e),
        }
    }

    /// Goes from an `option` or `result` to the value inside, unless it has the method that is
    /// called next. Without a `method`, a field, an index or a call is next, which they never have.
    pub(super) fn go_inside(
        &mut self,
        mut o: Operand,
        method: Option<&str>,
        chain: &mut Chain,
        at: Span,
    ) -> R<Operand> {
        loop {
            let (Operand::Place(PlaceInfo { ty, .. }) | Operand::Value(_, ty, _)) = &o;
            let ty = ty.clone();
            let ty = self.known(&ty, at)?;
            let Ty::Adt(id @ (OPTION | RESULT), args) = &ty else {
                return Ok(o);
            };
            if let Some(m) = method {
                // For a slip such as `some`, it is better to hear about `some?`.
                let slip = self.marked_method(&ty, m).is_some() && !self.can_call(&args[0], m);
                if slip || self.has_method(Head::Adt(*id), m) {
                    return Ok(o);
                }
            }
            let (e, _) = self.read(o, at)?;
            let (e, t) = self.open(e, *id, args, chain, at)?;
            chain.opened = true;
            o = Operand::Value(e, t, None);
        }
    }

    /// The value inside `e`, an `option` or `result` with these type arguments, or the way out that
    /// the `try` stands for.
    pub(super) fn open(&mut self, e: E, id: u32, args: &[Ty], chain: &mut Chain, span: Span) -> R<(E, Ty)> {
        let value = args[0].clone();
        match chain.kind {
            TryKind::Plain => {
                self.can_leave("try", span)?;
                self.try_plain(e, id, args, span)
            }
            TryKind::Force => Ok((self.call_own(id, "unwrap", e, span), value)),
            TryKind::Maybe => {
                let slot = self.declare_local("", false, value.clone(), span)?;
                chain.exits.push((e, if id == OPTION { SOME } else { OK }, slot));
                Ok((E::Load(ir::Place { slot, steps: vec![] }), value))
            }
        }
    }

    /// Calls a method of `option` or `result` that takes nothing else.
    pub(super) fn call_own(&self, id: u32, method: &str, e: E, span: Span) -> E {
        let fid = self.methods[&(Head::Adt(id), method.to_string())];
        let call = ir::Call {
            args: vec![ir::Arg::Value(e)],
            ..call_of(span)
        };
        E::Call(fid, Box::new(call))
    }

    /// `try` on `e`, an `option` or `result` with these type arguments.
    pub(super) fn try_plain(&mut self, e: E, id: u32, args: &[Ty], span: Span) -> R<(E, Ty)> {
        let value = args[0].clone();
        // The return type of a short closure may be open until its first `try`.
        if let Ty::Var(_) = self.shallow(&self.cx.f.ret) {
            let open = self.fresh(VarKind::Any, span);
            let args = [open].into_iter().chain(args.iter().skip(1).cloned()).collect();
            let ret = self.cx.f.ret.clone();
            self.unify(&ret, &Ty::Adt(id, args));
        }
        match self.shallow(&self.cx.f.ret) {
            Ty::Adt(OPTION, _) if id == OPTION => {}
            Ty::Adt(RESULT, ret) if id == RESULT => self.coerce(&args[1], &ret[1], span)?,
            _ => {
                let what = if id == OPTION { "an `option`" } else { "a `result`" };
                let d = Diag::new(span, format!("`try` on {what} needs a function that returns {what}"));
                return Err(d.help(match self.shallow(&self.cx.f.ret) {
                    Ty::Adt(RESULT, _) => "make it a `result` first, with `ok_or` and the error for `none`",
                    _ => "`try!` works anywhere, and stops the program if there is no value",
                }));
            }
        }
        Ok((E::Try(Box::new(e)), value))
    }

    /// What a later branch must give, once an earlier one gave `first`.
    pub(super) fn join_want(&self, want: &Want, first: &Ty) -> Want {
        match want {
            Want::Any if self.shallow(first) != Ty::Never => Want::Ty(first.clone()),
            w => w.clone(),
        }
    }

    pub(super) fn match_expr(&mut self, value: &'a Expr, arms: &'a [Arm], want: &Want, span: Span) -> R<(E, Ty)> {
        let (v, vt) = self.expr(value, &Want::Any)?;
        let mut out = Vec::new();
        let mut covers = Vec::new();
        let mut ty = Ty::Never;
        if self.found.is_some() {
            self.arm_patterns
                .extend(arms.iter().map(|arm| (arm.pat.span, span.start)));
        }
        for arm in arms {
            self.cx.f.scopes.push(HashMap::new());
            let (pat, cover) = self.pattern(&arm.pat, &vt, false)?;
            let guard = match &arm.guard {
                Some(g) => Some(self.condition(g)?),
                None => {
                    covers.push(cover);
                    None
                }
            };
            let (body, t) = self.expr(&arm.body, &self.join_want(want, &ty))?;
            self.cx.f.scopes.pop();
            if ty == Ty::Never {
                ty = self.shallow(&t);
            }
            out.push((pat, guard, body));
        }
        if let Some(case) = self.uncovered(covers, &vt) {
            return Err(Diag::new(
                Span {
                    start: span.start,
                    end: value.span.end,
                },
                format!("this `match` does not cover `{case}`"),
            )
            .help("add an arm for it, or a final `_ => ..`"));
        }
        Ok((E::Match(Box::new(v), out), ty))
    }

    /// Checks a pattern that has to fit every value of the type, as nothing handles the others.
    pub(super) fn unpack(&mut self, p: &'a Pat, ty: &Ty) -> R<ir::Pat> {
        let (pat, cover) = self.pattern(p, ty, false)?;
        if let Some(case) = self.uncovered(vec![cover], ty) {
            return Err(Diag::new(p.span, format!("this does not cover `{case}`"))
                .help("use `match`, which can handle every case"));
        }
        Ok(pat)
    }

    pub(super) fn unpack_slot(&mut self, p: &'a Pat, slot: u32, ty: &Ty) -> R<E> {
        let load = E::Load(ir::Place { slot, steps: vec![] });
        Ok(E::Unpack(self.unpack(p, ty)?, Box::new(load)))
    }

    pub(super) fn pattern(&mut self, p: &'a Pat, ty: &Ty, in_or: bool) -> R<(ir::Pat, Cover)> {
        Ok(match &p.kind {
            PatKind::Wild => (ir::Pat::Wild, Cover::Any),
            PatKind::Var { name, mutable } => {
                if in_or {
                    return err(p.span, "a pattern joined with `|` cannot declare variables");
                }
                let slot = self.declare_local(name, *mutable, ty.clone(), p.span)?;
                (ir::Pat::Bind(slot), Cover::Any)
            }
            PatKind::Int { value, neg, ty: own } => {
                // Whether the patterns cover every case would change if this became a `Num` later.
                if let Ty::Var(_) = self.shallow(ty) {
                    self.need(ty, Need::Int, p.span);
                }
                let t = self.int_pat(own.as_ref(), ty, p.span)?;
                (
                    ir::Pat::Lit(self.lit(
                        t,
                        Lit::Int {
                            neg: *neg,
                            value: *value,
                        },
                        p.span,
                    )),
                    Cover::Ints(Cut::before(*neg, *value), Cut::before(*neg, *value).next()),
                )
            }
            PatKind::Float(f) => {
                self.coerce(&Ty::F64, ty, p.span)?;
                (ir::Pat::Lit(self.lit(Ty::F64, Lit::Float(*f), p.span)), Cover::Literal)
            }
            PatKind::Range { lo, hi, inclusive } => {
                let mut end = |p: &'a Option<Box<Pat>>| match p {
                    Some(p) => match self.pattern(p, ty, in_or)?.0 {
                        ir::Pat::Lit(i) => Ok(Some(i)),
                        _ => unreachable!("the ends are literals"),
                    },
                    None => Ok(None),
                };
                let (first, last) = (end(lo)?, end(hi)?);
                let Some(cover) = range_cover(lo.as_deref(), hi.as_deref(), *inclusive) else {
                    return Err(Diag::new(p.span, "nothing is in this range").help("write the lower end first"));
                };
                (ir::Pat::Range(first, last, *inclusive), cover)
            }
            PatKind::Bool(b) => {
                self.coerce(&Ty::Bool, ty, p.span)?;
                self.pool.push(Value::Bool(*b));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Bool(*b))
            }
            PatKind::Char(c) => {
                self.coerce(&Ty::Char, ty, p.span)?;
                self.pool.push(Value::Char(*c));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Str(s) => {
                self.coerce(&Ty::Str, ty, p.span)?;
                self.pool.push(Value::str(s.as_str()));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Bin(bytes) => {
                self.coerce(&Ty::Bin, ty, p.span)?;
                self.pool.push(Value::bin(bytes.clone()));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Path(text) => {
                self.coerce(&Ty::Path, ty, p.span)?;
                self.pool.push(Value::Path(Rc::new(text.clone())));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Instant(nanos) => {
                self.coerce(&Ty::Instant, ty, p.span)?;
                self.pool.push(Value::Instant(std::rc::Rc::new(*nanos)));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Regex(re) => {
                let lit = self.pooled_regex(Rc::clone(re));
                if self.shallow(ty) == Ty::Regex {
                    (ir::Pat::Lit(lit), Cover::Literal)
                } else {
                    self.coerce(&Ty::Str, ty, p.span)?;
                    (ir::Pat::Regex(lit), Cover::Literal)
                }
            }
            PatKind::Ref(_) => {
                return Err(Diag::new(p.span, "a pattern copies values, so it cannot have a `&`")
                    .help("use the whole value and its parts, as in `@pair.0`"));
            }
            PatKind::Tuple(pats) => {
                let mut t = self.shallow(ty);
                if self.unknown(&t) {
                    let parts = pats.iter().map(|p| self.fresh(VarKind::Any, p.span)).collect();
                    t = Ty::Tuple(parts);
                    self.coerce(&t, ty, p.span)?;
                }
                let tys = match &t {
                    Ty::Tuple(tys) if tys.len() == pats.len() => tys.clone(),
                    _ => {
                        let t = self.show(&self.apply(&t));
                        return err(p.span, format!("expected `{t}`, found a tuple of {}", pats.len()));
                    }
                };
                let parts = pats.iter().zip(tys.iter()).map(|(p, t)| self.pattern(p, t, in_or));
                let (pats, covers) = parts.collect::<R<Vec<_>>>()?.into_iter().unzip();
                (ir::Pat::Tuple(pats), Cover::Tuple(covers))
            }
            PatKind::Or(alts) => {
                let parts = alts.iter().map(|a| self.pattern(a, ty, true)).collect::<R<Vec<_>>>()?;
                let (pats, covers) = parts.into_iter().unzip();
                (ir::Pat::Or(pats), Cover::Or(covers))
            }
            PatKind::Variant {
                enum_: None,
                dot,
                name,
                args,
            } if name.name == "nothing" && !dot && args.as_ref().is_none_or(Vec::is_empty) => {
                self.coerce(&Ty::Unit, ty, p.span)?;
                (ir::Pat::Wild, Cover::Any)
            }
            PatKind::Variant {
                enum_,
                dot: false,
                name,
                args: None,
            } if let Some(id) = self.const_in_pattern(enum_.as_ref(), name, ty) => {
                let path = enum_.as_ref().map_or(name.clone(), |n| n.join(name));
                if let Some(front) = enum_
                    && let Some(head) = self.head_named(&front.name)
                {
                    self.note_head(head, front);
                }
                (self.const_pattern(id, &path, name.span, ty)?, Cover::Literal)
            }
            PatKind::Variant { enum_, dot, name, args } => {
                let t = self.known(ty, p.span)?;
                if !dot && args.is_none() {
                    self.is_no_const(enum_.as_ref(), name, &t, p.span)?;
                }
                let shown = self.show(&self.apply(&t));
                let Ty::Adt(id, targs) = &t else {
                    let d = Diag::new(p.span, format!("`{shown}` has no variant `{}`", name.name));
                    return Err(if *dot {
                        d
                    } else {
                        d.help(if is_builtin_type(&name.name) {
                            "a pattern is about the value, as its type is always known".into()
                        } else {
                            format!("a variable is written `${0}` or `@{0}`", name.name)
                        })
                    });
                };
                let adt = &self.adts[*id as usize];
                if let Some(n) = enum_ {
                    let named = self.look(&self.adt_names, names::ItemKind::Type, &n.name);
                    let is_self = n.name == "self" && self.cx.types.get("self").and_then(Ty::head) == t.head();
                    if named != Some(*id) && !is_self {
                        return err(n.span, format!("expected a variant of `{shown}`, found `{}`", n.name));
                    }
                }
                let AdtKind::Enum(variants) = &adt.kind else {
                    return err(p.span, format!("`{shown}` is a struct, so it has no variants"));
                };
                let Some(i) = variants.iter().position(|(n, _)| *n == name.name) else {
                    return err(name.span, format!("`{shown}` has no variant `{}`", name.name));
                };
                if let Some(n) = enum_ {
                    self.note_head(Head::Adt(*id), n);
                }
                self.note_part(*id, &name.name, name.span);
                if enum_.is_none() && !dot && *id > RESULT {
                    let call = if args.is_some() { "(..)" } else { "" };
                    let owner = &adt.shown;
                    return Err(Diag::new(
                        p.span,
                        format!("variant `{}` needs a `.` or `{owner}.` in front", name.name),
                    )
                    .help(format!("write `.{}{call}` or `{owner}.{}{call}`", name.name, name.name)));
                }
                let s: Subst = adt.params.iter().copied().zip(targs.iter().cloned()).collect();
                let payload: Vec<Ty> = variants[i].1.iter().map(|t| subst(t, &s)).collect();
                if *id == RESULT && i as u32 == OK && args.as_ref().is_some_and(Vec::is_empty) {
                    self.ok_nothing(&payload[0], "write `ok(_)` to match any value", p.span)?;
                    return Ok((
                        ir::Pat::Variant(OK, vec![ir::Pat::Wild]),
                        Cover::Variant(OK, vec![Cover::Any]),
                    ));
                }
                let args = args.as_deref().unwrap_or_default();
                let fields = adt.fields[i].names.clone();
                // By name, or without any, fields that have names can be left out.
                let by_name = !fields.is_empty() && args.iter().all(|(field, _)| field.is_some());
                let too_many = args.len() > payload.len();
                if (too_many
                    || payload.len() != args.len() && !by_name && args.iter().all(|(field, _)| field.is_none()))
                    && !args.iter().any(|(field, _)| field.is_some())
                {
                    let msg = format!("`{}` holds {} value(s), found {}", name.name, payload.len(), args.len());
                    let d = Diag::new(p.span, msg);
                    return Err(match fields.first() {
                        Some(f) => d.help(format!(
                            "to leave some out, go by their names, as in `.{}({f}: ${f})`",
                            name.name
                        )),
                        None => d,
                    });
                }
                let mut parts = vec![(ir::Pat::Wild, Cover::Any); payload.len()];
                let mut given = HashSet::new();
                let mut had_name = false;
                for (pos, (field, a)) in args.iter().enumerate() {
                    let idx = match field {
                        Some(f) => {
                            had_name = true;
                            field_at(&name.name, &fields, f)?
                        }
                        None => {
                            if had_name {
                                return err(a.span, "an argument without a name cannot follow one with a name");
                            }
                            if pos >= payload.len() {
                                return err(
                                    p.span,
                                    format!("`{}` holds {} value(s), found {}", name.name, payload.len(), args.len()),
                                );
                            }
                            pos
                        }
                    };
                    if !given.insert(idx) {
                        let (span, dup) = match field {
                            Some(f) => (f.span, f.name.as_str()),
                            None => (a.span, fields.get(idx).map_or("this", String::as_str)),
                        };
                        return err(span, format!("`{dup}` is given twice"));
                    }
                    parts[idx] = self.pattern(a, &payload[idx], in_or)?;
                }
                let (pats, covers) = parts.into_iter().unzip();
                (ir::Pat::Variant(i as u32, pats), Cover::Variant(i as u32, covers))
            }
        })
    }

    /// The constant that a name in a pattern for a value of type `ty` stands for. A variant of that
    /// type goes first.
    pub(super) fn const_in_pattern(&self, front: Option<&ast::Ident>, name: &ast::Ident, ty: &Ty) -> Option<u32> {
        match (front, self.shallow(ty)) {
            (None, Ty::Adt(id, _)) if id <= RESULT && self.variant_named(id, &name.name).is_some() => None,
            (None, _) => self.find_const(&name.name),
            (Some(front), _) => self.find_const(&front.join(name).name),
        }
    }

    /// Says what is wrong with a name in a pattern that looks like a constant, but is none that can be used.
    pub(super) fn is_no_const(&mut self, front: Option<&ast::Ident>, name: &ast::Ident, ty: &Ty, span: Span) -> R<()> {
        let is_adt = matches!(ty, Ty::Adt(..));
        match front {
            Some(front) if !is_adt || self.is_module(&front.name) => {
                self.named_in(front, name, &Want::Any, span)?;
            }
            None if !is_adt && names::in_capitals(&name.name) == name.name => {
                self.name(&name.name, &Want::Any, span)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// A constant as a pattern, which fits the values that equal it. `path` is how it is written.
    pub(super) fn const_pattern(&mut self, id: u32, path: &ast::Ident, name: Span, ty: &Ty) -> R<ir::Pat> {
        self.reach_const(id, name)?;
        let (mut value, own) = self.constant(id, path.span)?;
        if own == Ty::Regex && self.shallow(ty) == Ty::Str {
            return Ok(match value {
                E::Const(code) => ir::Pat::ConstRegex(code),
                E::Lit(lit) => ir::Pat::Regex(lit),
                _ => unreachable!("a constant is always E::Const"),
            });
        }
        if let Err(d) = self.coerce(&own, ty, path.span) {
            // Only the value can be converted, as a pattern cannot.
            let numbers = self.is_num(&own) && self.is_num(&self.apply(ty));
            return Err(if numbers {
                d.help(format!(
                    "convert the value that is compared, with `as {}`",
                    self.show(&own)
                ))
            } else {
                d
            });
        }
        self.require(&own, Need::Bound(EQUAL), path.span)?;
        // The others are the same as with `==`, without calling a function.
        if self.in_full(&own) {
            let own_equal = self.has_own_equal(&own);
            let why = if own_equal {
                "an `==` of its own"
            } else {
                "a decimal number"
            };
            return Err(
                Diag::new(path.span, format!("a constant with {why} cannot be a pattern"))
                    .help(format!("use a guard, as in `$x if $x == {}`", path.name)),
            );
        }
        loop {
            match value {
                E::Lit(i) => return Ok(ir::Pat::Lit(i)),
                E::Const(i) => match self.const_code[i as usize].0 {
                    ref code @ (E::Lit(_) | E::Const(_)) => value = code.clone(),
                    _ => return Ok(ir::Pat::Const(i)),
                },
                _ => unreachable!("a constant is code of its own"),
            }
        }
    }

    /// The type of a number in a pattern for a value of type `ty`. `own` is the type it ends in.
    pub(super) fn int_pat(&mut self, own: Option<&Ty>, ty: &Ty, span: Span) -> R<Ty> {
        let Some(own) = own else {
            let t = self.fresh(VarKind::Int, span);
            self.coerce(&t, ty, span)?;
            return Ok(t);
        };
        if !self.unify(own, ty) {
            let (want, got) = (self.show(&self.apply(ty)), self.show(own));
            return Err(Diag::new(span, format!("expected `{want}`, found `{got}`"))
                .help("change the type at the end of the number, or leave it out"));
        }
        Ok(own.clone())
    }

    pub(in crate::check) fn not_in_const(&self, span: Span) -> R<()> {
        match self.cx.f.fixed {
            Some(what) => err(span, format!("{what} cannot call functions or return")),
            None => Ok(()),
        }
    }

    /// Checks an expression, using `want` as a hint where its type is otherwise ambiguous.
    pub(super) fn infer(&mut self, e: &'a Expr, want: &Want) -> R<(E, Ty)> {
        let span = e.span;
        Ok(match &e.kind {
            ExprKind::Int(value, own) => self.int_lit(false, *value, own.as_ref(), span),
            ExprKind::Neg(inner) if matches!(inner.kind, ExprKind::Int(..)) => {
                let ExprKind::Int(value, own) = &inner.kind else {
                    unreachable!()
                };
                self.int_lit(true, *value, own.as_ref(), span)
            }
            ExprKind::Float(f) => (E::Lit(self.lit(Ty::F64, Lit::Float(*f), span)), Ty::F64),
            ExprKind::Duration(nanos) => self.duration(*nanos),
            ExprKind::Instant(nanos) => (self.pooled(Value::Instant(std::rc::Rc::new(*nanos))), Ty::Instant),
            ExprKind::Regex(re) => (E::Lit(self.pooled_regex(Rc::clone(re))), Ty::Regex),
            ExprKind::Neg(inner) if matches!(inner.kind, ExprKind::Duration(_)) => {
                let ExprKind::Duration(nanos) = &inner.kind else {
                    unreachable!()
                };
                self.duration(-nanos)
            }
            ExprKind::Bool(b) => (self.pooled(Value::Bool(*b)), Ty::Bool),
            ExprKind::Char(c) => (self.pooled(Value::Char(*c)), Ty::Char),
            ExprKind::Str(pieces) => {
                if let [ast::Piece::Lit(s)] = pieces.as_slice() {
                    return Ok((self.pooled(Value::str(s.as_str())), Ty::Str));
                }
                let mut out = Vec::new();
                for p in pieces {
                    out.push(match p {
                        ast::Piece::Lit(s) => ir::Piece::Lit(s.clone()),
                        ast::Piece::Expr(e) => ir::Piece::Expr(self.expr(e, &Want::Any)?.0),
                    });
                }
                (E::Interp(out), Ty::Str)
            }
            ExprKind::Bin(bytes) => (self.pooled(Value::bin(bytes.clone())), Ty::Bin),
            ExprKind::Path(text) => (self.pooled(Value::Path(Rc::new(text.clone()))), Ty::Path),
            ExprKind::Var { .. } => {
                let o = self.operand(e)?;
                self.by_value(o, span)?
            }
            ExprKind::Field(b, f) => {
                if let Some(path) = self.path_in_front(b) {
                    return self.named_in(&path, f, want, span);
                }
                if Self::is_place(e) {
                    let o = self.operand(e)?;
                    return self.by_value(o, span);
                }
                let (b_ir, t) = self.expr(b, &Want::Any)?;
                let (i, t, _) = self.field(&t, f, b.span)?;
                (E::Field(Box::new(b_ir), i), t)
            }
            ExprKind::Index(b, i) => {
                if Self::is_place(e) {
                    let o = self.operand(e)?;
                    return self.by_value(o, span);
                }
                let (b_ir, t) = self.expr(b, &Want::Any)?;
                self.index_of(b_ir, t, i, b.span, span)?
            }
            ExprKind::Name(n) => return self.name(n, want, span),
            ExprKind::Call { name, targs, args } => self.call(None, name, targs, args, want, span)?,
            ExprKind::CallValue(callee, args) => {
                self.not_in_const(span)?;
                let held = self.immediate_fn(callee)?;
                let (f, t) = match held {
                    Some(slot) => self.load_fn(slot),
                    None => self.expr(callee, &Want::Any)?,
                };
                self.call_of_value(f, &t, held, callee, args, span)?
            }
            ExprKind::Method {
                recv,
                name,
                targs,
                args,
            } => match self.path_in_front(recv) {
                Some(path) => self.call(Some(&path), name, targs, args, want, span)?,
                None => self.method(recv, name, targs, args, span)?,
            },
            ExprKind::Neg(inner) => {
                let (i, t) = self.expr(inner, &Want::Any)?;
                if self.operator(NEG, &t).is_some() {
                    return self.call_operator(NEG, &t, vec![i], span);
                }
                self.need(&t, Need::Negate, span);
                self.math(&t);
                (E::Neg(Box::new(i), span), t)
            }
            ExprKind::Not(inner) => {
                let (i, _) = self.expr(inner, &Want::Ty(Ty::Bool))?;
                (E::Not(Box::new(i)), Ty::Bool)
            }
            ExprKind::Is(..) | ExprKind::Binary(BinOp::And, ..) => {
                self.cx.f.scopes.push(HashMap::new());
                let c = self.condition(e)?;
                self.end_condition();
                (c, Ty::Bool)
            }
            ExprKind::Binary(op, l, r) => self.binary(*op, l, r, span)?,
            ExprKind::Range { lo, hi, inclusive } => {
                // A type that is known tells what is wrong with a number in it.
                let item = match want {
                    Want::Ty(t) => match self.shallow(t) {
                        Ty::Adt(RANGE | SEQ, item) => Want::Ty(item[0].clone()),
                        _ => Want::Any,
                    },
                    _ => Want::Any,
                };
                let (first, t) = self.expr(lo, &item)?;
                self.need(&t, Need::Range, lo.span);
                let end = match hi {
                    Some(hi) => E::Variant(OPTION, SOME, vec![self.expr(hi, &Want::Ty(t.clone()))?.0]),
                    None => E::Variant(OPTION, NONE, vec![]),
                };
                let inclusive = self.pooled(Value::Bool(*inclusive));
                (
                    E::Struct(RANGE, vec![(0, first), (1, end), (2, inclusive)]),
                    builtins::range(t),
                )
            }
            ExprKind::Cast(inner, to) => {
                let to_ty = self.lower_here(to)?;
                if let Ty::Any(_) = to_ty {
                    let (i, t) = self.expr(inner, &Want::Any)?;
                    self.coerce(&t, &to_ty, inner.span)?;
                    return Ok((i, to_ty));
                }
                let (i, t) = self.expr(inner, &Want::Any)?;
                let need = match to_ty {
                    Ty::Int(_) => Need::Code,
                    _ if self.is_num(&to_ty) => Need::Number,
                    Ty::Char => Need::Int,
                    _ => {
                        let d = Diag::new(to.span, "`as` only converts to number types and `char`");
                        return Err(match to_ty {
                            Ty::Param(p) => self.add_bound(d, p, "Num"),
                            _ => d,
                        });
                    }
                };
                self.need(&t, need, inner.span);
                // It never wraps, but gives `none` in a `checked`.
                if !self.cx.f.wraps {
                    self.math(&to_ty);
                }
                (E::Cast(Box::new(i), self.zero(&to_ty, span), span), to_ty)
            }
            ExprKind::Try(kind, inner) => self.try_expr(*kind, inner, span)?,
            ExprKind::While(label, cond, body) => {
                self.cx.f.scopes.push(HashMap::new());
                let c = self.condition(cond)?;
                self.push_loop(label.as_ref())?;
                let (b, _) = self.block(body, &Want::Nothing)?;
                self.cx.f.loops.pop();
                self.end_condition();
                (E::While(Box::new(c), Box::new(b)), Ty::Unit)
            }
            ExprKind::For { label, pat, iter, body } => (self.for_loop(label.as_ref(), pat, iter, body)?, Ty::Unit),
            ExprKind::Return(value) => {
                self.not_in_const(span)?;
                self.can_leave("return", span)?;
                let ret = self.cx.f.ret.clone();
                let v = match value {
                    Some(v) if self.cx.f.yields.is_some() => {
                        return Err(Diag::new(v.span, "a function that uses `yield` cannot return a value")
                            .help("give the value with `yield`, and end early with a plain `return`"));
                    }
                    Some(v) => self.expr(v, &Want::Ty(ret))?.0,
                    None => {
                        self.coerce(&Ty::Unit, &ret, span)?;
                        E::Unit
                    }
                };
                (E::Return(Box::new(v)), Ty::Never)
            }
            ExprKind::Yield(value) => {
                self.can_leave("yield", span)?;
                let Some(t) = self.cx.f.yields.clone() else {
                    return err(span, "`yield` only works inside a function");
                };
                (E::Yield(Box::new(self.expr(value, &Want::Ty(t))?.0)), Ty::Unit)
            }
            ExprKind::Break(label, value) => (self.break_expr(label.as_ref(), value.as_deref(), span)?, Ty::Never),
            ExprKind::Continue(label) => (
                E::Continue(self.find_loop("continue", label.as_ref(), span)?.1),
                Ty::Never,
            ),
            ExprKind::Assign { target, op, value } => self.assign(target, *op, value, span)?,
            ExprKind::Ignore(value) => (E::Drop(Box::new(self.expr(value, &Want::Any)?.0)), Ty::Unit),
            ExprKind::Block(_)
            | ExprKind::If(..)
            | ExprKind::Match(..)
            | ExprKind::Closure(_)
            | ExprKind::Spawn(_)
            | ExprKind::Struct(..)
            | ExprKind::With(..)
            | ExprKind::Loop(..)
            | ExprKind::Arr(_)
            | ExprKind::Map(_)
            | ExprKind::Variant(..)
            | ExprKind::Tuple(_) => {
                unreachable!("handled in `expr`")
            }
        })
    }

    /// The type or module that stands in front of a `.`, as in `Shape.circle(2.0)`. There is
    /// none if a value does, as in `LIMITS.len()`. A path that means nothing is taken for one.
    pub(super) fn path_in_front(&self, e: &Expr) -> Option<ast::Ident> {
        let mut names = Vec::new();
        let mut first = e;
        while let ExprKind::Field(b, name) = &first.kind {
            names.push(name);
            first = b;
        }
        let ExprKind::Name(name) = &first.kind else {
            return None;
        };
        let mut path = ast::Ident {
            name: name.clone(),
            span: first.span,
        };
        loop {
            let next = names.pop();
            if self.head_named(&path.name).is_some() {
                // Nested prelude types such as `Json.Value` and `Type.Field`.
                if let Some(sub) = next
                    && self.head_named(&path.join(sub).name).is_some()
                {
                    path = path.join(sub);
                    continue;
                }
                // What follows a type is a value.
                return next.is_none().then_some(path);
            }
            let n = &path.name;
            if self.find_const(n).is_some()
                || self.look(&self.fn_names, names::ItemKind::Fn, n).is_some()
                || builtins::is_reserved(n)
            {
                return None;
            }
            let Some(next) = next else {
                return Some(path);
            };
            path = path.join(next);
        }
    }

    /// A value named by its type or module, as in `Color.red` or `shop.LIMIT`.
    pub(super) fn named_in(&mut self, path: &ast::Ident, name: &ast::Ident, want: &Want, span: Span) -> R<(E, Ty)> {
        let full = path.join(name).name;
        if self.is_module(&path.name) {
            return self.name(&full, want, span);
        }
        if let Some(head) = self.head_named(&path.name) {
            self.note_head(head, path);
            if let Some(c) = self.type_const(head, &name.name) {
                self.reach_const(c, name.span)?;
                return self.constant(c, span);
            }
            if !matches!(head, Head::Adt(_))
                && let Some(&fid) = self.methods.get(&(head, name.name.clone()))
            {
                self.reach_fn(fid, name.span)?;
                return Err(Diag::new(span, format!("`{full}` is a function"))
                    .help("call it, or put the call in a closure to pass it on"));
            }
        }
        let of_json = path.name == "Json" && matches!(name.name.as_str(), "encode" | "decode");
        let is_fn = of_json || path.name == "Type" && name.name == "of";
        if is_fn || self.native_type_fn(path, name)?.is_some() {
            return Err(Diag::new(span, format!("`{full}` is a function")).help(format!("call it, as in `{full}()`")));
        }
        if let Some(tid) = self.find_trait(&path.name) {
            if !self.trait_methods(tid).contains(&name.name.as_str()) {
                return Err(self.no_trait_method(tid, name));
            }
            return Err(
                Diag::new(span, format!("`{full}` is a method")).help(format!("call it, as in `{full}($value)`"))
            );
        }
        let id = self.adt_in_path(path)?;
        if let Some(v) = self.variant_named(id, &name.name) {
            self.note_part(id, &name.name, name.span);
            return self.variant(id, v, None, want, span);
        }
        if let Some(fid) = self.methods.get(&(Head::Adt(id), name.name.clone())) {
            self.reach_fn(*fid, name.span)?;
            return Err(Diag::new(span, format!("`{full}` is a function"))
                .help("call it, or put the call in a closure to pass it on"));
        }
        if path.name == "self"
            && let Some(value) = self.variable("self")
        {
            return Err(Diag::new(path.span, "`self` alone is the type, not the value")
                .help(format!("write `{value}.{}`", name.name)));
        }
        let what = match &self.adts[id as usize].kind {
            AdtKind::Struct(_) => "constant",
            AdtKind::Enum(_) => "variant or constant",
        };
        err(name.span, format!("`{}` has no {what} `{}`", path.name, name.name))
    }

    /// A constant, or a function as a value.
    pub(super) fn name(&mut self, n: &str, want: &Want, span: Span) -> R<(E, Ty)> {
        if let Some(c) = self.find_const(n) {
            return self.constant(c, span);
        }
        if n == "nothing" {
            return Ok((E::Unit, Ty::Unit));
        }
        if self.in_built_in() && n == "__uuid_nil" {
            return Ok((self.pooled(Value::Uuid(std::rc::Rc::new(0))), Ty::Uuid));
        }
        if self.in_built_in() && n == "__uuid_max" {
            return Ok((self.pooled(Value::Uuid(std::rc::Rc::new(u128::MAX))), Ty::Uuid));
        }
        if self.in_built_in() && n == "__dur_zero" {
            return Ok((self.pooled(Value::Dur(std::rc::Rc::new(0))), Ty::Dur));
        }
        if self.in_built_in() {
            let special = match n {
                "__float_inf" => Some((Value::F64(f64::INFINITY), Ty::F64)),
                "__float_nan" => Some((Value::F64(f64::NAN), Ty::F64)),
                "__float_min" => Some((Value::F64(f64::MIN), Ty::F64)),
                "__float_max" => Some((Value::F64(f64::MAX), Ty::F64)),
                _ => None,
            };
            if let Some((v, ty)) = special {
                return Ok((self.pooled(v), ty));
            }
        }
        if n == "none" {
            self.note_part(OPTION, n, span);
            return self.variant(OPTION, NONE, None, want, span);
        }
        if let Some(fid) = self.look(&self.fn_names, names::ItemKind::Fn, n) {
            self.note_fn(fid, span);
            let sig = self.fns[fid as usize].clone();
            let s = self.instantiate(&sig.params, span);
            self.check_http_call(fid, &s, span)?;
            let params = sig.inputs.iter().map(|(m, t)| (caller_mode(*m), subst(t, &s)));
            let ty = Ty::Fn(params.collect(), subst(&sig.ret, &s).into());
            let value = self.fn_value(fid);
            if let (E::Lit(l), Some(types)) = (&value, self.used(&s, span)) {
                self.fn_values.insert(*l, (fid, types));
            }
            return Ok((value, ty));
        }
        if self.is_module(n) {
            return Err(Diag::new(span, format!("`{n}` is a module, not a value"))
                .help(format!("name something in it, as in `{n}.name`")));
        }
        if n == "self" {
            return Err(if let Some(value) = self.variable("self") {
                Diag::new(span, "`self` alone is the type, not the value").help(format!("write `{value}`"))
            } else if self.cx.types.contains_key("self") {
                Diag::new(span, "`self` is a type, not a value")
            } else {
                Diag::new(span, "`self` only means something in a type, a `trait` or an `extend`")
            });
        }
        let d = self.no_such("name", n, span);
        Err(if let "checked" | "unchecked" = n {
            d.help(format!("write `{n}(..)` or `{n} {{ .. }}`"))
        } else if builtins::is_function(n) {
            d.help(format!(
                "a built-in function is not a value; wrap it, as in `|$x| {n}($x)`"
            ))
        } else if d.help.is_some() || n.contains('.') {
            d
        } else if let Want::Ty(t) = want
            && self.has_variant(t, n)
        {
            d.help(format!("write `.{n}`"))
        } else if let Some(type_) = self.type_with_const(n) {
            d.help(format!("write `{type_}.{n}`"))
        } else {
            d.help(format!("variables are written `${n}` or `@{n}`"))
        })
    }

    /// A type that has a constant with this name, preferably the one that this stands in.
    pub(super) fn type_with_const(&self, name: &str) -> Option<&str> {
        let own = self.head_named("self").and_then(|h| self.type_const(h, name));
        if own.is_some() {
            return Some("self");
        }
        let consts = self.type_consts.iter();
        let types = consts.filter(|((_, n), all)| n == name && all.iter().any(|c| self.sees_const(*c)));
        types
            .filter_map(|((head, _), _)| if let Head::Adt(id) = head { Some(*id) } else { None })
            .min()
            .map(|id| self.adts[id as usize].name.as_str())
    }

    /// `250ms`.
    pub(super) fn duration(&mut self, nanos: i128) -> (E, Ty) {
        let value = Value::Dur(std::rc::Rc::new(nanos));
        (self.pooled(value), Ty::Dur)
    }

    pub(super) fn int_lit(&mut self, neg: bool, value: u128, own: Option<&Ty>, span: Span) -> (E, Ty) {
        let t = own.cloned().unwrap_or_else(|| self.fresh(VarKind::Int, span));
        (E::Lit(self.lit(t.clone(), Lit::Int { neg, value }, span)), t)
    }

    pub(super) fn binary(&mut self, op: BinOp, l: &'a Expr, r: &'a Expr, span: Span) -> R<(E, Ty)> {
        if op == BinOp::Or {
            let (l, _) = self.expr(l, &Want::Ty(Ty::Bool))?;
            let (r, _) = self.expr(r, &Want::Ty(Ty::Bool))?;
            return Ok((E::Or(Box::new(l), Box::new(r)), Ty::Bool));
        }
        // In `.open == $status` the right side tells the enum.
        let right = match (&l.kind, &r.kind) {
            (ExprKind::Variant(..), ExprKind::Variant(..)) => None,
            (ExprKind::Variant(..), _) => Some(self.expr(r, &Want::Any)?),
            _ => None,
        };
        let (li, lt) = match &right {
            Some((_, t)) => self.expr(l, &self.join_want(&Want::Any, t))?,
            None => self.expr(l, &Want::Any)?,
        };
        if let Some(tid) = operators::of(op)
            && let Some(rt) = self.operator(tid, &lt)
        {
            let ri = self.right_side(tid, &lt, rt, r)?;
            return self.call_operator(tid, &lt, vec![li, ri], span);
        }
        if self.shallow(&lt) == Ty::Instant {
            if op == BinOp::Add {
                let (ri, _) = self.expr(r, &Want::Ty(Ty::Dur))?;
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Instant));
            }
            if op == BinOp::Sub {
                let (ri, rt) = self.expr(r, &Want::Any)?;
                if let Err(d) = self.coerce(&rt, &Ty::Instant, r.span) {
                    return Err(if self.shallow(&rt) == Ty::Dur && d.help.is_none() {
                        d.help(
                            "subtracting two `instant`s gives a `dur`; use `.sub($duration)` for an earlier `instant`",
                        )
                    } else {
                        d
                    });
                }
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Dur));
            }
        }
        if self.shallow(&lt) == Ty::Dur && matches!(op, BinOp::Mul | BinOp::Div) {
            let (ri, _) = self.expr(r, &Want::Ty(Ty::Int(IntTy::Int)))?;
            self.math(&lt);
            return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Dur));
        }
        if self.shallow(&lt) == Ty::Path {
            if op == BinOp::Add {
                let ri = self.right_side(ADD, &lt, Ty::Path, r)?;
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Path));
            }
            if op == BinOp::Div {
                let ri = self.right_side(DIV, &lt, Ty::Str, r)?;
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Path));
            }
        }
        self.no_math_with_adt(op, &lt, span)?;
        if matches!(op, BinOp::Shl | BinOp::Shr) {
            let (ri, rt) = self.expr(r, &Want::Any)?;
            self.need(&lt, Need::Arith(op), l.span);
            self.need(&rt, Need::Int, r.span);
            return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), lt));
        }
        let (ri, rt) = match right {
            Some(right) => right,
            None => match self.expr(r, &self.join_want(&Want::Any, &lt)) {
                Ok(right) => right,
                Err(d) => return Err(self.other_side(d, op, r)),
            },
        };
        let t = if self.shallow(&lt) == Ty::Never { rt } else { lt };
        let (need, ty) = match op {
            BinOp::Eq | BinOp::Ne => {
                self.need(&t, Need::Bound(EQUAL), span);
                return Ok((self.equality(op == BinOp::Ne, &t, li, ri, span)?, Ty::Bool));
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                self.need(&t, Need::Bound(ORDERED), span);
                if self.has_own_order(&t) {
                    if let Some(fids) = self.shallow(&t).head().and_then(|h| self.impl_fns.get(&(ORD, h))) {
                        self.note_fn(fids[0], span);
                    }
                    self.not_in_const(span)?;
                    return Ok((E::Compare(op, Box::new(li), Box::new(ri), None, span), Ty::Bool));
                }
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Bool));
            }
            _ => (Need::Arith(op), t.clone()),
        };
        if matches!(
            op,
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow
        ) {
            self.math(&t);
        }
        self.need(&t, need, span);
        Ok((E::Binary(op, Box::new(li), Box::new(ri), span), ty))
    }

    /// Structs and enums have no operators but those that compare. This says so before the
    /// right side is asked to be of the same type.
    pub(super) fn no_math_with_adt(&self, op: BinOp, left: &Ty, span: Span) -> R<()> {
        use BinOp::*;
        match self.shallow(left) {
            t @ Ty::Adt(..) if !matches!(op, Eq | Ne | Lt | Le | Gt | Ge | And | Or) => {
                self.require(&self.apply(&t), Need::Arith(op), span)
            }
            _ => Ok(()),
        }
    }

    /// The places that `(@a, @b) = ..` changes, and their types.
    pub(super) fn dest(&mut self, e: &'a Expr) -> R<(ir::Dest, Ty)> {
        match &e.kind {
            ExprKind::Name(n) if n == "_" => Ok((ir::Dest::Skip, self.fresh(VarKind::Any, e.span))),
            ExprKind::Tuple(parts) => {
                let parts = parts.iter().map(|p| self.dest(p)).collect::<R<Vec<_>>>()?;
                let (parts, tys): (Vec<_>, Vec<_>) = parts.into_iter().unzip();
                Ok((ir::Dest::Parts(parts), Ty::Tuple(tys.into())))
            }
            _ => {
                self.cx.changes_next = Self::is_place(e);
                let p = self.mutable_place(e, "change")?;
                Ok((ir::Dest::Place(p.ir), p.ty))
            }
        }
    }

    pub(super) fn assign(&mut self, target: &'a Expr, op: Option<BinOp>, value: &'a Expr, span: Span) -> R<(E, Ty)> {
        if let (ExprKind::Tuple(_), None) = (&target.kind, op) {
            let (dest, t) = self.dest(target)?;
            let (v, _) = self.expr(value, &Want::Ty(t))?;
            return Ok((E::AssignParts(dest, Box::new(v)), Ty::Unit));
        }
        self.cx.changes_next = Self::is_place(target);
        let p = if let ExprKind::Index(base, idx) = &target.kind {
            let base_op = if Self::is_place(base) {
                self.place_in(base)?
            } else {
                let (ir, ty) = self.expr(base, &Want::Any)?;
                Operand::Value(ir, ty, self.constant_in(base))
            };
            if let Operand::Place(ref p) = base_op
                && self.shallow(&p.ty) == Ty::Bin
            {
                let (idx_ir, item) = self.index(&p.ty, idx, base.span)?;
                if item.is_none() {
                    return Err(Diag::new(target.span, "cannot change a slice, which is a copy")
                        .help("change the items by their index, or store the slice in a variable with `@`"));
                }
                if op.is_some() {
                    return Err(
                        Diag::new(span, "compound assignment is not supported on a byte of a `bin`")
                            .help("assign the byte directly, as in `@b[i] = @b[i] + 1`"),
                    );
                }
                let p = self.mutable(base_op, "change", base.span)?;
                let (v, _) = self.expr(value, &Want::Ty(Ty::Int(IntTy::Int)))?;
                return Ok((
                    E::BuiltinMut(ir::Builtin::BinSet, p.ir, vec![idx_ir, v], span),
                    Ty::Unit,
                ));
            }
            let o = self.index_in(base_op, idx, base.span, target.span)?;
            if let Operand::Place(ref p) = o {
                self.note_use(p, false);
            }
            self.mutable(o, "change", target.span)?
        } else {
            self.mutable_place(target, "change")?
        };
        if let Some(op) = op {
            if self.shallow(&p.ty) == Ty::Instant && op == BinOp::Add {
                let (v, _) = self.expr(value, &Want::Ty(Ty::Dur))?;
                return Ok((E::AssignOp(p.ir, op, Box::new(v), span), Ty::Unit));
            }
            if self.shallow(&p.ty) == Ty::Instant && op == BinOp::Sub {
                return Err(Diag::new(span, "`instant` cannot be used in arithmetic")
                    .help("subtracting two `instant`s gives a `dur`; use `@x = @x.sub($duration)` to move it back"));
            }
            if self.shallow(&p.ty) == Ty::Dur && matches!(op, BinOp::Mul | BinOp::Div) {
                let (v, _) = self.expr(value, &Want::Ty(Ty::Int(IntTy::Int)))?;
                self.math(&p.ty);
                return Ok((E::AssignOp(p.ir, op, Box::new(v), span), Ty::Unit));
            }
            if self.shallow(&p.ty) == Ty::Path {
                if op == BinOp::Add {
                    let v = self.right_side(ADD, &p.ty, Ty::Path, value)?;
                    return Ok((E::AssignOp(p.ir, op, Box::new(v), span), Ty::Unit));
                }
                if op == BinOp::Div {
                    let v = self.right_side(DIV, &p.ty, Ty::Str, value)?;
                    return Ok((E::AssignOp(p.ir, op, Box::new(v), span), Ty::Unit));
                }
            }
            if let Some(tid) = operators::of(op)
                && let Some(right) = self.operator(tid, &p.ty)
            {
                let v = self.right_side(tid, &p.ty, right, value)?;
                return self.assign_operator(tid, p.ir, &p.ty, v, span);
            }
            self.no_math_with_adt(op, &p.ty, span)?;
        }
        let (v, _) = self.expr(value, &Want::Ty(p.ty.clone()))?;
        let v = Box::new(v);
        Ok(match op {
            None => (E::Assign(p.ir, v), Ty::Unit),
            Some(op) => {
                self.need(&p.ty, Need::Arith(op), span);
                if matches!(
                    op,
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow
                ) {
                    self.math(&p.ty);
                }
                (E::AssignOp(p.ir, op, v, span), Ty::Unit)
            }
        })
    }

    pub(super) fn push_loop(&mut self, label: Option<&ast::Ident>) -> R<()> {
        if let Some(l) = label
            && self.cx.f.loops.iter().any(|x| x.label.as_ref() == Some(&l.name))
        {
            return err(l.span, format!("a loop around this is already called `{}`", l.name));
        }
        self.cx.f.loops.push(Loop {
            label: label.map(|l| l.name.clone()),
            ..Loop::default()
        });
        Ok(())
    }

    /// The place of a loop among the enclosing ones, and how many are inside it.
    pub(super) fn find_loop(&self, word: &str, label: Option<&ast::Ident>, span: Span) -> R<(usize, u32)> {
        let loops = &self.cx.f.loops;
        let i = match label {
            Some(l) => match loops.iter().position(|x| x.label.as_ref() == Some(&l.name)) {
                Some(i) => i,
                None => return err(l.span, format!("no loop around this is called `{}`", l.name)),
            },
            None if loops.is_empty() => return err(span, "this is not inside a loop"),
            None => loops.len() - 1,
        };
        if self.cx.f.in_defer.is_some_and(|outside| i < outside) {
            return Err(cannot_leave_defer(word, span)
                .help("the loop is around the `defer`, whose block is already ending when this runs"));
        }
        Ok((i, (loops.len() - 1 - i) as u32))
    }

    pub(super) fn loop_expr(&mut self, label: Option<&ast::Ident>, body: &'a Block, want: &Want) -> R<(E, Ty)> {
        self.push_loop(label)?;
        let this = self.cx.f.loops.last_mut().expect("just pushed");
        this.gives = true;
        if let Want::Ty(t) = want {
            this.ty = Some(t.clone());
        }
        let (b, _) = self.block(body, &Want::Nothing)?;
        let this = self.cx.f.loops.pop().expect("pushed above");
        let ty = this.ty.filter(|_| this.breaks).unwrap_or(Ty::Never);
        Ok((E::Loop(Box::new(b)), ty))
    }

    pub(super) fn break_expr(&mut self, label: Option<&ast::Ident>, value: Option<&'a Expr>, span: Span) -> R<E> {
        let (i, inside) = self.find_loop("break", label, span)?;
        self.cx.f.loops[i].breaks = true;
        let known = self.cx.f.loops[i].ty.clone();
        let Some(value) = value else {
            if self.cx.f.loops[i].gives {
                match known {
                    Some(t) => self.coerce(&Ty::Unit, &t, span)?,
                    None => self.cx.f.loops[i].ty = Some(Ty::Unit),
                }
            }
            return Ok(E::Break(inside, None));
        };
        if !self.cx.f.loops[i].gives {
            return Err(Diag::new(value.span, "only `loop` can give a value")
                .help("`while` and `for` may end without reaching a `break`, so store the value in a variable"));
        }
        let (e, t) = self.expr(value, &known.clone().map_or(Want::Any, Want::Ty))?;
        if known.is_none() && self.shallow(&t) != Ty::Never {
            self.cx.f.loops[i].ty = Some(t);
        }
        Ok(E::Break(inside, Some(Box::new(e))))
    }

    pub(super) fn for_loop(
        &mut self,
        label: Option<&ast::Ident>,
        pat: &'a Pat,
        iter: &'a Iter,
        body: &'a Block,
    ) -> R<E> {
        let (source, over, over_span) = match iter {
            Iter::Value(Expr {
                kind:
                    ExprKind::Range {
                        lo,
                        hi: Some(hi),
                        inclusive,
                    },
                ..
            }) => {
                loop_ref(pat, false)?;
                let (first, t) = self.expr(lo, &Want::Any)?;
                self.need(&t, Need::Count, lo.span);
                let (hi, _) = self.expr(hi, &Want::Ty(t.clone()))?;
                if let PatKind::Tuple(_) = pat.kind {
                    return err(pat.span, "a range gives one number at a time");
                }
                let (_, slot, body) = self.loop_body(label, None, (pat, t), body)?;
                return Ok(E::ForRange {
                    slot,
                    lo: Box::new(first),
                    hi: Box::new(hi),
                    inclusive: *inclusive,
                    body: Box::new(body),
                });
            }
            Iter::Value(e) => {
                let (ir, t) = self.expr(e, &Want::Any)?;
                (Ok(ir), t, e.span)
            }
            Iter::Ref(e) => {
                let p = self.mutable_place(e, "change")?;
                (Err((p.ir, p.path)), p.ty, e.span)
            }
        };
        let mut over = self.known(&over, over_span)?;
        let mut source = source;
        if let (Ok(ir), Iter::Value(_)) = (&mut source, iter)
            && !matches!(
                over,
                Ty::Arr(_) | Ty::Map(..) | Ty::Str | Ty::Bin | Ty::Adt(SEQ | RANGE, _)
            )
            && self.item_of(&over).is_some()
        {
            (*ir, over) = self.items_of(std::mem::take(ir), &over, over_span)?;
        }
        let (key, var) = match (&over, &pat.kind) {
            (Ty::Map(k, v), PatKind::Tuple(pats)) if pats.len() == 2 => {
                if let PatKind::Ref(_) = pats[0].kind {
                    return err(pats[0].span, "a map key cannot be taken by reference");
                }
                (Some((&pats[0], (**k).clone())), (&pats[1], (**v).clone()))
            }
            (Ty::Map(..), _) => {
                return Err(Diag::new(over_span, "looping over a `map` needs a key and a value")
                    .help("write `for ($key, $value) in ..`"));
            }
            (Ty::Arr(t), _) => (None, (pat, (**t).clone())),
            (Ty::Str, _) if source.is_ok() => (None, (pat, Ty::Char)),
            (Ty::Bin, _) if source.is_ok() => (None, (pat, Ty::Int(IntTy::Int))),
            (Ty::Adt(SEQ, t), _) if source.is_ok() => (None, (pat, t[0].clone())),
            (Ty::Adt(RANGE, t), _) if source.is_ok() => {
                self.need(&t[0], Need::Count, over_span);
                (None, (pat, t[0].clone()))
            }
            _ => {
                let t = self.apply(&over);
                let d = Diag::new(over_span, format!("cannot loop over `{}` like this", self.show(&t)));
                return Err(match self.item_of(&t) {
                    Some(_) => d.help("remove the `&`, which only works for an `arr` or a `map`"),
                    None => self.iterable_help(d, &t),
                });
            }
        };
        loop_ref(var.0, matches!(iter, Iter::Ref(_)))?;
        if let PatKind::Tuple(_) = var.0.kind
            && !matches!(self.shallow(&var.1), Ty::Tuple(_))
            && !self.unknown(&var.1)
        {
            let t = self.show(&self.apply(&var.1));
            return Err(Diag::new(var.0.span, format!("the items are `{t}`, not tuples"))
                .help("only a `map` gives a key and a value"));
        }
        match source {
            Ok(ir) => {
                let (key, var, body) = self.loop_body(label, key, var, body)?;
                Ok(E::For(
                    Box::new(ir),
                    Box::new(ir::For {
                        span: over_span,
                        key,
                        var,
                        body,
                    }),
                ))
            }
            Err((place, path)) => {
                self.cx.f.borrowed.push((place.slot, path));
                let (key, var, body) = self.loop_body(label, key, var, body)?;
                self.cx.f.borrowed.pop();
                Ok(E::ForRef(
                    place,
                    Box::new(ir::For {
                        span: over_span,
                        key,
                        var,
                        body,
                    }),
                ))
            }
        }
    }

    /// Calls `to_seq` of a value whose type is `Iter`.
    pub(super) fn items_of(&mut self, value: E, t: &Ty, span: Span) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let info = &self.traits[ITER as usize];
        let (sig, self_param) = (info.methods[0].0.clone(), info.self_param);
        self.need(t, Need::Bound(Bound::Trait(ITER)), span);
        let s = self.instantiate_from(Subst::from([(self_param, t.clone())]), &sig.params, span);
        self.link_items(None)?;
        let call = ir::Call {
            args: vec![ir::Arg::Value(value)],
            types: self.used(&s, span),
            ..call_of(span)
        };
        Ok((E::TraitCall(ITER, 0, Box::new(call)), subst(&sig.ret, &s)))
    }

    pub(super) fn loop_body(
        &mut self,
        label: Option<&ast::Ident>,
        key: Option<(&'a Pat, Ty)>,
        var: (&'a Pat, Ty),
        body: &'a Block,
    ) -> R<(Option<u32>, u32, E)> {
        self.scoped(|c| {
            let mut parts = Vec::new();
            let key = match key {
                Some((p, t)) => Some(c.loop_var(p, t, &mut parts)?),
                None => None,
            };
            let var = c.loop_var(var.0, var.1, &mut parts)?;
            c.push_loop(label)?;
            let (b, _) = c.block(body, &Want::Nothing)?;
            c.cx.f.loops.pop();
            Ok((key, var, after(parts, b)))
        })
    }

    /// The slot a loop puts a value in. `parts` gets what takes the value apart.
    pub(super) fn loop_var(&mut self, p: &'a Pat, ty: Ty, parts: &mut Vec<E>) -> R<u32> {
        match &p.kind {
            PatKind::Var { name, mutable } => self.declare_local(name, *mutable, ty, p.span),
            PatKind::Ref(name) => {
                let slot = self.declare_local(name, true, ty, p.span)?;
                self.lend(slot, true);
                Ok(slot)
            }
            _ => {
                let slot = self.declare_local("", false, ty.clone(), p.span)?;
                parts.push(self.unpack_slot(p, slot, &ty)?);
                Ok(slot)
            }
        }
    }
}

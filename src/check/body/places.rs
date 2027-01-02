use super::*;

impl<'a> Checker<'a> {
    // ---- variables and places ----

    pub(in crate::check) fn declare_local(&mut self, name: &str, mutable: bool, ty: Ty, span: Span) -> R<u32> {
        let slot = self.cx.f.locals.len() as u32;
        let decl = (!name.is_empty()).then_some(self.cx.decls.len());
        // In a `panics?`, it matters that the code stops, and not what it works out.
        let read = self.cx.f.in_panics;
        self.cx.decls.extend(decl.map(|_| Decl::new(name, mutable, span, read)));
        let local = Local {
            mutable,
            decl,
            captured: false,
            in_task: false,
            lent: false,
            immediate: false,
            ty,
        };
        self.cx.f.locals.push(local);
        if name.is_empty() {
            return Ok(slot);
        }
        let scope = self.cx.f.scopes.last_mut().expect("a scope is open");
        if let Some(old) = scope.insert(name.into(), slot) {
            let old = ast::show_var(name, self.cx.f.locals[old as usize].mutable);
            return Err(Diag::new(span, format!("`{old}` already exists in this scope"))
                .help("use `=` to change a variable with `@`, or pick another name"));
        }
        Ok(slot)
    }

    /// Notes whether a new variable is a reference.
    pub(super) fn lend(&mut self, slot: u32, lent: bool) {
        let local = &mut self.cx.f.locals[slot as usize];
        local.lent = lent;
        if let Some(decl) = local.decl {
            self.cx.decls[decl].lent = lent;
        }
    }

    /// Finds a variable by name. One from outside a closure is copied into it.
    /// `depth` counts the frames around the one to look in.
    pub(super) fn find(&mut self, name: &str, depth: usize, span: Span) -> R<Option<u32>> {
        let frame = self.frame(depth);
        if let Some(slot) = frame.scopes.iter().rev().find_map(|s| s.get(name)) {
            return Ok(Some(*slot));
        }
        if depth == 0 {
            return Ok(None);
        }
        let Some(from) = self.find(name, depth - 1, span)? else {
            return Ok(None);
        };
        let Frame { immediate, is_task, .. } = *self.frame(depth);
        let outer = self.frame(depth - 1);
        if outer.borrowed.iter().any(|(slot, _)| *slot == from) {
            return err(
                span,
                "a closure cannot use this while the loop around it is changing it",
            );
        }
        let mut local = outer.locals[from as usize].clone();
        let shown = ast::show_var(name, local.mutable);
        if !immediate {
            if local.immediate {
                return Err(not_deferred(&shown, span));
            }
            if is_task && local.lent {
                let d = Diag::new(
                    span,
                    format!("a task cannot use `{shown}`, which is only a reference here"),
                );
                return Err(d.help("copy what it needs into a variable before the `spawn`"));
            }
            (local.captured, local.in_task, local.lent) = (true, is_task, false);
        }
        let frame = self.frame(depth);
        let slot = frame.locals.len() as u32;
        frame.locals.push(local);
        frame.scopes[0].insert(name.into(), slot);
        frame.captures.push((from, slot));
        Ok(Some(slot))
    }

    pub(super) fn frame(&mut self, depth: usize) -> &mut Frame {
        match self.cx.outer.get_mut(depth) {
            Some(f) => f,
            None => &mut self.cx.f,
        }
    }

    pub(super) fn lookup(&mut self, name: &str, mutable: bool, span: Span) -> R<u32> {
        let shown = ast::show_var(name, mutable);
        let Some(slot) = self.find(name, self.cx.outer.len(), span)? else {
            let help = if self.find_const(name).is_some() {
                format!("the constant is written `{name}`")
            } else if self.cx.later.iter().any(|n| n == name) {
                "a default can only use the parameters before its own".into()
            } else if self.cx.gone.iter().any(|n| n == name) {
                "a variable from an `is` can be used after `and`, and in the block of its `if` or `while`".into()
            } else {
                format!("declare it with `{shown} := ..`")
            };
            return Err(Diag::new(span, format!("unknown variable `{shown}`")).help(help));
        };
        let changes = std::mem::take(&mut self.cx.changes_next);
        let local = &self.cx.f.locals[slot as usize];
        if local.mutable != mutable {
            let right = ast::show_var(name, local.mutable);
            let can = if local.mutable { "can" } else { "cannot" };
            let d = Diag::new(span, format!("`{name}` {can} change, so it is written `{right}`"));
            return Err(match mutable {
                true => d.help(format!("write `{shown}` where it is declared too, if it should change")),
                false => d,
            });
        }
        if let Some(decl) = local.decl.map(|i| &mut self.cx.decls[i]) {
            // Others see what happens to a variable that is lent.
            match changes && !local.lent {
                true => decl.changed = true,
                false => decl.read = true,
            }
        }
        Ok(slot)
    }

    pub(in crate::check) fn is_place(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var { .. } => true,
            ExprKind::Field(b, _) | ExprKind::Index(b, _) => Self::is_place(b),
            _ => false,
        }
    }

    /// What `is_place` says is a variable or the way into one. It is a value from a slice on, as in
    /// `$xs[1...3][0]`.
    pub(super) fn place(&mut self, e: &'a Expr) -> R<Operand> {
        let o = self.place_in(e)?;
        if let Operand::Place(p) = &o {
            self.note_use(p, false);
        }
        Ok(o)
    }

    /// Remembers what an immediate closure uses, for the call it is passed to. What changes is
    /// remembered everywhere, for the calls that it is an argument of.
    pub(super) fn note_use(&mut self, p: &PlaceInfo, changes: bool) {
        if self.cx.f.immediate || changes {
            self.cx.f.uses.push((p.ir.slot, p.path.clone(), changes));
        }
    }

    /// The slot of a function that may only be used until the call ends, if `e` is one.
    pub(super) fn immediate_fn(&mut self, e: &'a Expr) -> R<Option<u32>> {
        let ExprKind::Var { name, mutable } = &e.kind else {
            return Ok(None);
        };
        let slot = self.lookup(name, *mutable, e.span)?;
        if !self.cx.f.locals[slot as usize].immediate {
            return Ok(None);
        }
        if self.cx.f.immediate {
            // Calling it may change what it captured, so nothing else may call it meanwhile.
            self.cx.f.uses.push((slot, vec![], true));
        }
        Ok(Some(slot))
    }

    pub(super) fn place_in(&mut self, e: &'a Expr) -> R<Operand> {
        Ok(Operand::Place(match &e.kind {
            ExprKind::Var { name, mutable } => {
                let slot = self.lookup(name, *mutable, e.span)?;
                let root = ast::show_var(name, *mutable);
                if self.cx.f.locals[slot as usize].immediate {
                    return Err(not_deferred(&root, e.span));
                }
                PlaceInfo {
                    ir: ir::Place { slot, steps: vec![] },
                    path: vec![],
                    ty: self.cx.f.locals[slot as usize].ty.clone(),
                    root,
                    mutable: *mutable,
                    kept: None,
                    captured: self.cx.f.locals[slot as usize].captured,
                    in_task: self.cx.f.locals[slot as usize].in_task,
                }
            }
            ExprKind::Field(b, f) => {
                let o = self.place_in(b)?;
                return self.field_in(o, f, b.span);
            }
            ExprKind::Index(b, i) => {
                let o = self.place_in(b)?;
                return self.index_in(o, i, b.span, e.span);
            }
            _ => return err(e.span, "this is not a variable"),
        }))
    }

    /// A field of `o`, which stands at `at`.
    pub(super) fn field_in(&mut self, o: Operand, f: &ast::Ident, at: Span) -> R<Operand> {
        Ok(match o {
            Operand::Place(mut p) => {
                let (i, ty, kept) = self.field(&p.ty, f, at)?;
                if matches!(self.shallow(&ty), Ty::Adt(ONCE, _)) && self.file != PRELUDE {
                    if !self.cx.allow_once_recv {
                        return Err(Diag::new(
                            f.span,
                            format!(
                                "the `once` field `{}` can only be accessed via `$self.{}.get()`, `.get_or_init(..)` or `.get_or_try_init(..)`",
                                f.name, f.name
                            ),
                        ));
                    }
                    if p.ir.steps.is_empty()
                        && matches!(p.root.as_str(), "$self" | "@self")
                        && let Ty::Adt(adt_id, _) = self.shallow(&p.ty)
                        && self.cx.owner_adt == Some(adt_id)
                        && self.is_method_self(p.ir.slot)
                    {
                        self.cx.once_field = Some((adt_id, i, f.name.clone(), p.ir.slot));
                    } else {
                        return Err(Diag::new(
                            f.span,
                            format!(
                                "the `once` field `{}` can only be accessed on `$self` inside a method of its struct",
                                f.name
                            ),
                        ));
                    }
                }
                p.kept = p.kept.or(kept);
                p.ir.steps.push(ir::Step::Field(i));
                p.path.push(Some(i));
                p.ty = ty;
                Operand::Place(p)
            }
            Operand::Value(v, t, constant) => {
                let (i, t, _) = self.field(&t, f, at)?;
                if matches!(self.shallow(&t), Ty::Adt(ONCE, _)) && self.file != PRELUDE {
                    return Err(Diag::new(
                        f.span,
                        format!(
                            "the `once` field `{}` can only be accessed on `$self` inside a method of its struct",
                            f.name
                        ),
                    ));
                }
                Operand::Value(E::Field(Box::new(v), i), t, constant)
            }
        })
    }

    /// Whether `slot` in the current frame refers to the enclosing method's `self` parameter (slot 0 of the outermost frame).
    fn is_method_self(&self, mut slot: u32) -> bool {
        let root = self.cx.outer.first().unwrap_or(&self.cx.f);
        for frame in std::iter::once(&self.cx.f).chain(self.cx.outer.iter().rev()) {
            if std::ptr::eq(frame, root) {
                return slot == 0;
            }
            let Some((outer, _)) = frame.captures.iter().find(|&&(_, inner)| inner == slot) else {
                return false;
            };
            slot = *outer;
        }
        false
    }

    /// The field that an index of a `ds.Queue` looks into, with its type.
    fn indexed_field(&self, t: &Ty) -> Option<(u32, Ty)> {
        match self.shallow(t) {
            Ty::Adt(id, args) if self.adts[id as usize].look == ir::Look::Queue => {
                Some((0, Ty::Arr(args[0].clone().into())))
            }
            _ => None,
        }
    }

    /// What is at an index of `o`, which stands at `at`. All of it stands at `span`.
    pub(super) fn index_in(&mut self, o: Operand, i: &'a Expr, at: Span, span: Span) -> R<Operand> {
        let mut p = match o {
            Operand::Place(mut p) => {
                if let Some((field, t)) = self.indexed_field(&p.ty) {
                    p.ir.steps.push(ir::Step::Field(field));
                    p.path.push(Some(field));
                    p.ty = t;
                }
                p
            }
            Operand::Value(v, t, constant) => {
                let (v, t) = self.index_of(v, t, i, at, span)?;
                return Ok(Operand::Value(v, t, constant));
            }
        };
        let (index, ty) = self.index(&p.ty, i, at)?;
        let Some(ty) = ty else {
            self.note_use(&p, false);
            self.check_free(&p, at)?;
            return Ok(Operand::Value(self.slice(E::Load(p.ir), index, span), p.ty, None));
        };
        if self.shallow(&p.ty) == Ty::Bin {
            self.note_use(&p, false);
            self.check_free(&p, at)?;
            return Ok(Operand::Value(
                E::Index(Box::new(E::Load(p.ir)), Box::new(index), span),
                ty,
                None,
            ));
        }
        p.ir.steps.push(ir::Step::Index(index, span));
        p.path.push(None);
        p.ty = ty;
        Ok(Operand::Place(p))
    }

    /// Checks that no loop is holding a place that is read or changed now.
    pub(super) fn check_free(&self, p: &PlaceInfo, span: Span) -> R<()> {
        let held = |(slot, path): &(u32, Path)| *slot == p.ir.slot && overlap(path, &p.path) != Overlap::No;
        if self.cx.f.borrowed.iter().any(held) {
            return Err(Diag::new(span, "this is being changed by the loop around it")
                .help("use the loop variable, or loop over a copy"));
        }
        Ok(())
    }

    pub(super) fn mutable_place(&mut self, e: &'a Expr, action: &str) -> R<PlaceInfo> {
        let recv = self.operand(e)?;
        self.mutable(recv, action, e.span)
    }

    pub(super) fn mutable(&mut self, o: Operand, action: &str, span: Span) -> R<PlaceInfo> {
        let p = match o {
            Operand::Place(p) => p,
            Operand::Value(.., Some(name)) => {
                let own = name.rsplit('.').next().unwrap_or(&name).to_lowercase();
                return Err(Diag::new(span, format!("cannot {action} the constant `{name}`"))
                    .help(format!("copy it into a variable first, as in `@{own} := {name}`")));
            }
            Operand::Value(e, ..) if in_slice(&e) => {
                return Err(Diag::new(span, format!("cannot {action} a slice, which is a copy"))
                    .help("change the items by their index, or store the slice in a variable with `@`"));
            }
            Operand::Value(..) => {
                return Err(Diag::new(span, format!("cannot {action} a temporary value"))
                    .help("store it in a variable with `@` first"));
            }
        };
        self.check_free(&p, span)?;
        if let Some(kept) = &p.kept {
            return Err(self.cannot_change(kept, action, span));
        }
        if !p.mutable {
            let d = Diag::new(
                span,
                format!("cannot {action} `{}`, as only variables with `@` can change", p.root),
            );
            return Err(d.help(match p.root.as_str() {
                "$self" => "take `&@self` to change the value, or `@self` to change a copy of it".into(),
                root => format!("declare it as `@{}`", &root[1..]),
            }));
        }
        if p.in_task {
            let msg = format!(
                "cannot {action} `{}` here, because a task has its own copy of it",
                p.root
            );
            return Err(Diag::new(span, msg).help("have the task give a value, which `wait()` returns"));
        }
        if p.captured {
            return Err(Diag::new(
                span,
                format!(
                    "cannot {action} `{}` here, because a closure that may run later has its own copy of it",
                    p.root
                ),
            )
            .help("take the variable as a `&@` parameter, or pass the closure straight to a parameter that is not `deferred`"));
        }
        self.note_use(&p, true);
        if let Some(decl) = self.cx.f.locals[p.ir.slot as usize].decl {
            self.cx.decls[decl].needs_at = true;
        }
        Ok(p)
    }

    /// The error for a change of a field that is `ro`, or `pub(ro)` in another module.
    fn cannot_change(&self, kept: &Kept, action: &str, span: Span) -> Diag {
        let (adt, field) = (&self.adts[kept.adt as usize], &kept.field);
        if adt.fixed.contains(field) {
            let msg = format!("cannot {action} the field `{field}` of `{}`, which is `ro`", adt.name);
            return Diag::new(span, msg).help(format!(
                "only the whole `{}` can be replaced, as by a copy `.. with {{ {field}: .. }}`",
                adt.name
            ));
        }
        self.only_read(kept.adt, field, action, span)
    }

    /// The error for what another module does with a field that is `pub(ro)`.
    pub(super) fn only_read(&self, id: u32, field: &str, action: &str, span: Span) -> Diag {
        let adt = &self.adts[id as usize];
        let msg = format!(
            "cannot {action} the field `{field}` of `{}` here, which is `pub(ro)`",
            adt.name
        );
        Diag::new(span, msg).help(match adt.module.trim_end_matches('.') {
            _ if self.is_built_in(&adt.module) => "only the interpreter can change it".into(),
            "" => "only the file it is in can change it".into(),
            module => format!("only the module `{module}` can change it"),
        })
    }

    /// Checks an expression that may be used either by value or by reference.
    pub(super) fn operand(&mut self, e: &'a Expr) -> R<Operand> {
        if Self::is_place(e) {
            return self.place(e);
        }
        let (ir, ty) = self.expr(e, &Want::Any)?;
        Ok(Operand::Value(ir, ty, self.constant_in(e)))
    }

    /// The constant that an expression names, or takes a part of, as in `ROUTES["home"].path`.
    pub(super) fn constant_in(&self, e: &Expr) -> Option<String> {
        let name = match &e.kind {
            ExprKind::Name(n) => n.clone(),
            ExprKind::Field(b, name) => match self.path_in_front(b) {
                Some(path) => path.join(name).name,
                None => return self.constant_in(b),
            },
            ExprKind::Index(b, _) => return self.constant_in(b),
            _ => return None,
        };
        self.find_const(&name).map(|_| name)
    }

    /// The value of what `try_chain` gives, which has not noted its use yet.
    pub(super) fn read(&mut self, o: Operand, span: Span) -> R<(E, Ty)> {
        if let Operand::Place(p) = &o {
            self.note_use(p, false);
        }
        self.by_value(o, span)
    }

    pub(super) fn by_value(&self, o: Operand, span: Span) -> R<(E, Ty)> {
        match o {
            Operand::Value(e, t, _) => Ok((e, t)),
            Operand::Place(p) => {
                self.check_free(&p, span)?;
                Ok((E::Load(p.ir), p.ty))
            }
        }
    }

    /// Gives the place of the field, its type and whether something keeps it from changing here.
    pub(super) fn field(&mut self, ty: &Ty, f: &ast::Ident, span: Span) -> R<(u32, Ty, Option<Kept>)> {
        let ty = self.known(ty, span)?;
        if let Ty::Adt(id, args) = &ty {
            let adt = &self.adts[*id as usize];
            if let AdtKind::Struct(fields) = &adt.kind
                && let Some(i) = fields.iter().position(|(n, _)| *n == f.name)
            {
                let s: Subst = adt.params.iter().copied().zip(args.iter().cloned()).collect();
                let kept = adt.fixed.contains(&f.name) || self.is_only_read(*id, &f.name);
                let kept = kept.then(|| Kept {
                    adt: *id,
                    field: f.name.clone(),
                });
                let found = (i as u32, subst(&fields[i].1, &s), kept);
                self.reach_field(*id, f)?;
                return Ok(found);
            }
        }
        if let Ty::Tuple(parts) = &ty
            && let Ok(i) = f.name.parse::<u32>()
            && let Some(t) = parts.get(i as usize)
        {
            return Ok((i, t.clone(), None));
        }
        let d = Diag::new(
            f.span,
            format!("`{}` has no field `{}`", self.show(&self.apply(&ty)), f.name),
        );
        Err(match &ty {
            Ty::Tuple(parts) => d.help(format!("its parts are `.0` to `.{}`", parts.len() - 1)),
            _ if let Some(h) = ty.head()
                && self.type_const(h, &f.name).is_some() =>
            {
                let type_ = self.show(&self.apply(&ty));
                d.help(format!("this constant belongs to the type: `{type_}.{}`", f.name))
            }
            _ => match self.inside(&ty) {
                Some(inner) if self.has_field(&inner, &f.name) => self.needs_try(d, &inner),
                _ => self.maybe_variant(d, f),
            },
        })
    }

    pub(super) fn has_field(&self, ty: &Ty, name: &str) -> bool {
        match ty {
            Ty::Adt(id, _) => match &self.adts[*id as usize].kind {
                AdtKind::Struct(fields) => fields.iter().any(|(n, _)| n == name),
                AdtKind::Enum(_) => false,
            },
            Ty::Tuple(parts) => name.parse::<usize>().is_ok_and(|i| i < parts.len()),
            _ => false,
        }
    }

    /// An index into a value of type `ty`, and the type of what is there. A range has none, as it gives
    /// another `arr`.
    pub(super) fn index(&mut self, ty: &Ty, i: &'a Expr, span: Span) -> R<(E, Option<Ty>)> {
        match self.known(ty, span)? {
            Ty::Arr(elem) => {
                let (e, t) = self.expr(i, &Want::Any)?;
                if let Ty::Adt(RANGE, item) = self.shallow(&t) {
                    self.need(&item[0], Need::Int, i.span);
                    return Ok((e, None));
                }
                self.need(&t, Need::Int, i.span);
                Ok((e, Some((*elem).clone())))
            }
            Ty::Bin => {
                let (e, t) = self.expr(i, &Want::Any)?;
                if let Ty::Adt(RANGE, item) = self.shallow(&t) {
                    self.need(&item[0], Need::Int, i.span);
                    return Ok((e, None));
                }
                self.need(&t, Need::Int, i.span);
                Ok((e, Some(Ty::Int(IntTy::Int))))
            }
            Ty::Map(k, v) => {
                let (e, _) = self.expr(i, &Want::Ty((*k).clone()))?;
                Ok((e, Some((*v).clone())))
            }
            t => {
                let d = Diag::new(span, format!("`{}` cannot be indexed", self.show(&self.apply(&t))));
                Err(if t == Ty::Str {
                    d.help("use `slice(start, end)`, or loop over its characters")
                } else if let Some(inner @ (Ty::Arr(_) | Ty::Bin | Ty::Map(..))) = self.inside(&t) {
                    self.needs_try(d, &inner)
                } else {
                    d
                })
            }
        }
    }

    /// `v[i]` for a value of type `ty`, which stands at `at`.
    pub(super) fn index_of(&mut self, v: E, ty: Ty, i: &'a Expr, at: Span, span: Span) -> R<(E, Ty)> {
        let (v, ty) = match self.indexed_field(&ty) {
            Some((field, t)) => (E::Field(Box::new(v), field), t),
            None => (v, ty),
        };
        Ok(match self.index(&ty, i, at)? {
            (i, Some(item)) => (E::Index(Box::new(v), Box::new(i), span), item),
            (i, None) => (self.slice(v, i, span), ty),
        })
    }

    // ---- blocks ----

    pub(super) fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        self.cx.f.scopes.push(HashMap::new());
        let r = f(self);
        self.cx.f.scopes.pop();
        r
    }

    pub(super) fn block(&mut self, b: &'a Block, want: &Want) -> R<(E, Ty)> {
        self.scoped(|c| c.stmts(b, want))
    }

    /// Checks code that only ends when the tasks that it starts have.
    pub(super) fn own_tasks(&mut self, f: impl FnOnce(&mut Self) -> R<(E, Ty)>) -> R<(E, Ty)> {
        let frame = &mut self.cx.f;
        let around = (frame.tasks.take(), frame.tasks_scope);
        let scope = frame.scopes.len() - 1;
        frame.tasks_scope = scope;
        let of_scope = frame.scopes[scope].remove(TASKS);
        let (code, ty) = f(self)?;
        let frame = &mut self.cx.f;
        let code = with_tasks(frame.tasks, code);
        frame.scopes[scope].remove(TASKS);
        frame.scopes[scope].extend(of_scope.map(|slot| (TASKS.into(), slot)));
        (frame.tasks, frame.tasks_scope) = around;
        Ok((code, ty))
    }

    /// Checks code whose errors of math are not those of a `checked` around it.
    pub(super) fn own_math<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        if self.cx.f.wraps {
            return f(self);
        }
        let around = self.cx.f.math.take();
        let result = f(self);
        self.cx.f.math = around;
        result
    }

    /// Checks the code of a `defer`, whose value nothing uses.
    fn deferred(&mut self, code: &'a Expr, span: Span) -> R<E> {
        self.not_in_const(span)?;
        if self.cx.f.yields.is_some() {
            return Err(Diag::new(span, "a function that uses `yield` cannot use `defer`")
                .help("a loop can leave it before it ends, and then nothing would run this"));
        }
        let loops = self.cx.f.loops.len();
        let around = self.cx.f.in_defer.replace(loops);
        let (e, _) = self.own_math(|c| {
            c.scoped(|c| {
                c.own_tasks(|c| match &code.kind {
                    // What a call gives can only be ignored here, so it needs no `_ =` in front.
                    ExprKind::Call { .. } | ExprKind::CallValue(..) | ExprKind::Method { .. } => {
                        let (e, t) = c.expr(code, &Want::Any)?;
                        match c.shallow(&t) {
                            Ty::Adt(RESULT, _) => Ok((E::Drop(Box::new(e)), Ty::Unit)),
                            _ => c.unused(code, e, t),
                        }
                    }
                    _ => c.expr(code, &Want::Nothing),
                })
            })
        })?;
        self.cx.f.in_defer = around;
        Ok(e)
    }

    pub(super) fn stmts(&mut self, b: &'a Block, want: &Want) -> R<(E, Ty)> {
        self.stmts_from(b, 0, false, want)
    }

    /// Checks the statements from number `first` on. `never` tells whether those before them leave the block.
    fn stmts_from(&mut self, b: &'a Block, first: usize, mut never: bool, want: &Want) -> R<(E, Ty)> {
        let mut out = Vec::new();
        let mut last = None;
        for (i, s) in b.stmts.iter().enumerate().skip(first) {
            match s {
                Stmt::Defer { code, span } => {
                    if i + 1 == b.stmts.len() && span.start >= self.user_start {
                        let d = Diag::new(
                            *span,
                            "nothing follows this `defer` in its block, so its code runs at once",
                        );
                        self.warnings.push(
                            d.help("leave out the word `defer`, or move this to the block at whose end it should run"),
                        );
                    }
                    let code = self.deferred(code, *span)?;
                    // The tasks that start from here on end first, as they may need what the code cleans up.
                    let (rest, t) = self.own_tasks(|c| c.stmts_from(b, i + 1, never, want))?;
                    out.push(E::Defer(Box::new(code), Box::new(rest)));
                    let e = if out.len() == 1 { out.remove(0) } else { E::Block(out) };
                    return Ok((e, t));
                }
                Stmt::Let { pat, ty, value } => {
                    if let ExprKind::If(_, _, None) = value.kind {
                        return Err(no_else(value.span));
                    }
                    let (e, t, got) = match ty {
                        Some(t) => {
                            let t = self.lower_here(t)?;
                            let (e, got) = self.expr(value, &Want::Ty(t.clone()))?;
                            (e, t, got)
                        }
                        None => {
                            let (e, t) = self.expr(value, &Want::Any)?;
                            (e, t.clone(), t)
                        }
                    };
                    never |= self.shallow(&got) == Ty::Never;
                    out.push(match &pat.kind {
                        PatKind::Var { name, mutable } => {
                            let slot = self.declare_local(name, *mutable, t, pat.span)?;
                            self.cx.decls.last_mut().expect("just declared").alone = true;
                            E::Let(slot, Box::new(e))
                        }
                        _ => E::Unpack(self.unpack(pat, &t)?, Box::new(e)),
                    });
                }
                Stmt::Expr(e) if i + 1 == b.stmts.len() && !never => {
                    let (e, t) = self.expr(e, want)?;
                    out.push(e);
                    last = Some(t);
                }
                Stmt::Expr(e) => {
                    let (e, t) = self.expr(e, &Want::Nothing)?;
                    never |= t == Ty::Never;
                    out.push(e);
                }
            }
        }
        let ty = match last {
            _ if never => Ty::Never,
            Some(t) => t,
            None => {
                out.push(E::Unit);
                if let Want::Ty(t) = want {
                    let end = Span {
                        start: b.span.end - 1,
                        end: b.span.end,
                    };
                    if !self.unify(&Ty::Unit, t) {
                        let want = self.show(&self.apply(t));
                        return err(end, format!("this block must end with a value of type `{want}`"));
                    }
                }
                Ty::Unit
            }
        };
        let e = if out.len() == 1 { out.remove(0) } else { E::Block(out) };
        Ok((e, ty))
    }
}

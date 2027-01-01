use super::*;

impl<'a> Checker<'a> {
    // ---- structs, variants and calls ----

    pub(super) fn find_adt(&self, name: &str) -> Option<u32> {
        if name == "self"
            && let Some(Ty::Adt(id, _)) = self.cx.types.get("self")
        {
            return Some(*id);
        }
        self.look(&self.adt_names, names::ItemKind::Type, name)
    }

    /// The type with this name, which can also be a built-in one.
    pub(super) fn head_named(&self, name: &str) -> Option<Head> {
        if name == "self" {
            return self.cx.types.get("self")?.head();
        }
        let simple = [
            ("bool", Head::Bool),
            ("char", Head::Char),
            ("int", Head::Int(IntTy::Int)),
            ("float", Head::F64),
            ("str", Head::Str),
            ("bin", Head::Bin),
            ("uuid", Head::Uuid),
            ("dur", Head::Dur),
            ("instant", Head::Instant),
            ("secret", Head::Secret),
            ("regex", Head::Regex),
            ("path", Head::Path),
            ("arr", Head::Arr),
            ("map", Head::Map),
        ];
        let found = simple.into_iter().find(|(n, _)| *n == name);
        found
            .map(|(_, head)| head)
            .or_else(|| self.find_adt(name).map(Head::Adt))
    }

    /// The trait with this name, unless a type parameter hides it.
    pub(super) fn find_trait(&self, name: &str) -> Option<u32> {
        let hidden = self.cx.types.contains_key(name);
        self.look(&self.trait_names, names::ItemKind::Trait, name)
            .filter(|_| !hidden)
    }

    pub(super) fn adt_named(&self, t: &ast::Ident) -> R<u32> {
        self.find_adt(&t.name)
            .inspect(|id| self.note_head(Head::Adt(*id), t))
            .ok_or_else(|| self.no_such("struct or enum", &t.name, t.span))
    }

    /// The type in front of the last name in a path. A module or a variable could be meant too.
    pub(super) fn adt_in_path(&self, t: &ast::Ident) -> R<u32> {
        let n = &t.name;
        if let Some(id) = self.find_adt(n) {
            let of_http = |name| self.http_type(name) == Some(id);
            if !self.in_built_in() && (of_http("Client") || of_http("Session")) {
                self.sessions.set(true);
            }
            return Ok(id);
        }
        if n == "self"
            && let Some(value) = self.variable("self")
        {
            return Err(Diag::new(t.span, "`self` alone is the type, not the value").help(format!("write `{value}`")));
        }
        if is_builtin_type(n) || self.cx.types.contains_key(n) {
            return err(t.span, format!("the type `{n}` has no functions of its own"));
        }
        if let Some(variable) = self.variable(n) {
            return Err(
                Diag::new(t.span, format!("unknown name `{n}`")).help(format!("the variable is written `{variable}`"))
            );
        }
        Err(self.no_such_path(t))
    }

    /// A variable as it is written, found by its name without the `$` or `@`.
    pub(super) fn variable(&self, name: &str) -> Option<String> {
        let mut frames = self.cx.outer.iter().chain([&self.cx.f]).rev();
        let mutable = frames.find_map(|f| {
            let slot = f.scopes.iter().rev().find_map(|s| s.get(name))?;
            Some(f.locals[*slot as usize].mutable)
        })?;
        Some(ast::show_var(name, mutable))
    }

    pub(in crate::check) fn variant_named(&self, id: u32, name: &str) -> Option<u32> {
        match &self.adts[id as usize].kind {
            AdtKind::Enum(v) => v.iter().position(|(n, _)| n == name).map(|i| i as u32),
            AdtKind::Struct(_) => None,
        }
    }

    /// Fresh type arguments for a struct or enum.
    pub(super) fn new_adt(&mut self, id: u32, span: Span) -> (Subst, Ty) {
        let params = self.adts[id as usize].params.clone();
        let s = self.instantiate(&params, span);
        let args = params.iter().map(|p| s[p].clone()).collect();
        let ty = Ty::Adt(id, args);
        if id > TYPE_KIND && !params.is_empty() {
            self.need(&ty, Need::NoTask(Holder::Type), span);
        }
        (s, ty)
    }

    pub(super) fn arr_lit(&mut self, items: &'a [ast::ArrItem], want: &Want, span: Span) -> R<(E, Ty)> {
        let t = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Arr(t) => (*t).clone(),
                _ => self.fresh(VarKind::Any, span),
            },
            _ => self.fresh(VarKind::Any, span),
        };
        let ty = Ty::Arr(t.clone().into());
        let mut parts = Vec::new();
        for run in items.chunk_by(|a, b| !a.spread && !b.spread) {
            if let [ast::ArrItem { spread: true, expr }] = run {
                parts.push(self.expr(expr, &Want::Ty(ty.clone()))?.0);
                continue;
            }
            let run = run.iter().map(|i| Ok(self.expr(&i.expr, &Want::Ty(t.clone()))?.0));
            parts.push(E::Arr(run.collect::<R<_>>()?));
        }
        // A built-in takes only so many arguments.
        while parts.len() > 1 {
            let mut rest = parts.into_iter().peekable();
            parts = vec![];
            while rest.peek().is_some() {
                parts.push(E::Builtin(ir::Builtin::Merge, rest.by_ref().take(100).collect(), span));
            }
        }
        Ok((parts.pop().unwrap_or(E::Arr(vec![])), ty))
    }

    pub(super) fn map_lit(&mut self, pairs: &'a [(Expr, Expr)], want: &Want, span: Span) -> R<(E, Ty)> {
        let known = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Map(k, v) => Some(((*k).clone(), (*v).clone())),
                _ => None,
            },
            _ => None,
        };
        let (kt, vt) = known.unwrap_or_else(|| (self.fresh(VarKind::Any, span), self.fresh(VarKind::Any, span)));
        self.need(&kt, Need::Bound(Bound::Hash), span);
        let mut out = Vec::new();
        for (k, v) in pairs {
            let k = self.expr(k, &Want::Ty(kt.clone()))?.0;
            out.push((k, self.expr(v, &Want::Ty(vt.clone()))?.0));
        }
        Ok((E::Map(out), Ty::Map(kt.into(), vt.into())))
    }

    pub(super) fn tuple_lit(&mut self, parts: &'a [Expr], want: &Want) -> R<(E, Ty)> {
        let tys: Vec<Ty> = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Tuple(tys) if tys.len() == parts.len() => tys.to_vec(),
                _ => vec![],
            },
            _ => vec![],
        };
        let mut out = Vec::new();
        let mut got = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            let t = match tys.get(i) {
                Some(t) => t.clone(),
                None => self.fresh(VarKind::Any, p.span),
            };
            out.push(self.expr(p, &Want::Ty(t.clone()))?.0);
            got.push(t);
        }
        Ok((E::Tuple(out), Ty::Tuple(got.into())))
    }

    pub(super) fn struct_lit(
        &mut self,
        name: &ast::Ident,
        fields: &'a [(ast::Ident, Expr)],
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        if let Some((enum_, v)) = name.name.rsplit_once('.')
            && let Some(id) = self.find_adt(enum_)
            && let Some(i) = self.variant_named(id, v)
        {
            let first = self.adts[id as usize].fields[i as usize].names.first();
            let field = first.map_or(String::new(), |f| format!("{f}: "));
            return Err(Diag::new(name.span, format!("`{v}` is a variant, not a struct"))
                .help(format!("write `{}({field}..)`", name.name)));
        }
        let id = self.adt_named(name)?;
        if id == RANGE {
            return Err(Diag::new(name.span, "a range is not made by its fields").help("write `1...5` or `1..<5`"));
        }
        let AdtKind::Struct(decl) = &self.adts[id as usize].kind else {
            return err(
                name.span,
                format!("`{}` is an enum; name one of its variants", name.name),
            );
        };
        let decl = decl.clone();
        for (f, _) in fields {
            self.reach_field(id, f)?;
        }
        self.all_fields(id, name)?;
        let (s, ty) = self.new_adt(id, name.span);
        if let Want::Ty(t) = want
            && matches!(self.shallow(t), Ty::Adt(other, _) if other == id)
        {
            // Closures in the fields need to know the type arguments.
            self.unify(&ty, t);
        }
        let mut out: Vec<(u32, E)> = Vec::new();
        for (f, value) in fields {
            let Some(i) = decl.iter().position(|(n, _)| *n == f.name) else {
                return err(f.span, format!("`{}` has no field `{}`", name.name, f.name));
            };
            if out.iter().any(|(j, _)| *j == i as u32) {
                return err(f.span, format!("field `{}` is given twice", f.name));
            }
            let field_ty = subst(&decl[i].1, &s);
            let is_once = matches!(self.shallow(&field_ty), Ty::Adt(ONCE, _));
            if is_once {
                self.cx.allow_once_new = true;
            }
            let res = self.expr(value, &Want::Ty(field_ty));
            self.cx.allow_once_new = false;
            let (e, _) = res?;
            out.push((i as u32, e));
        }
        let missing: Vec<String> = (0..decl.len())
            .filter(|i| !out.iter().any(|(j, _)| *j == *i as u32))
            .map(|i| format!("`{}`", decl[i].0))
            .collect();
        if !missing.is_empty() {
            return err(span, format!("`{}` is missing {}", name.name, missing.join(", ")));
        }
        Ok((E::Struct(id, out), ty))
    }

    pub(super) fn struct_with(
        &mut self,
        base: &'a Expr,
        fields: &'a [(ast::Ident, Expr)],
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        let (base_ir, base_ty) = self.expr(base, want)?;
        let base_ty = self.known(&base_ty, base.span)?;
        let Ty::Adt(id, args) = &base_ty else {
            return err(
                base.span,
                format!(
                    "`with` only works on a struct, found `{}`",
                    self.show(&self.apply(&base_ty))
                ),
            );
        };
        let id = *id;
        if id == RANGE {
            return Err(
                Diag::new(base.span, "a range cannot be updated with `with`").help("write `lo...hi` or `lo..<hi`")
            );
        }
        let AdtKind::Struct(decl) = &self.adts[id as usize].kind else {
            return err(
                base.span,
                format!("`{}` is an enum, not a struct", self.adts[id as usize].shown),
            );
        };
        if fields.is_empty() {
            return err(span, "`with` needs at least one field");
        }
        let decl = decl.clone();
        let name = ast::Ident {
            name: self.adts[id as usize].shown.clone(),
            span: base.span,
        };
        for (f, _) in fields {
            self.reach_field(id, f)?;
            if self.is_only_read(id, &f.name) {
                return Err(self.only_read(id, &f.name, "set", f.span));
            }
        }
        // The copy keeps a field that is `pub(ro)`, so only setting one matters.
        if !self.adts[id as usize].private.is_empty() {
            self.all_fields(id, &name)?;
        }
        let s: Subst = self.adts[id as usize]
            .params
            .iter()
            .copied()
            .zip(args.iter().cloned())
            .collect();
        let slot = self.declare_local("", false, base_ty.clone(), span)?;
        let mut stmts = vec![E::Let(slot, Box::new(base_ir))];
        let mut seen: Vec<u32> = Vec::new();
        for (f, value) in fields {
            let Some(i) = decl.iter().position(|(n, _)| *n == f.name) else {
                return err(f.span, format!("`{}` has no field `{}`", name.name, f.name));
            };
            if seen.contains(&(i as u32)) {
                return err(f.span, format!("field `{}` is given twice", f.name));
            }
            seen.push(i as u32);
            let field_ty = subst(&decl[i].1, &s);
            let is_once = matches!(self.shallow(&field_ty), Ty::Adt(ONCE, _));
            if is_once {
                self.cx.allow_once_new = true;
            }
            let res = self.expr(value, &Want::Ty(field_ty));
            self.cx.allow_once_new = false;
            let (e, _) = res?;
            stmts.push(E::Assign(
                ir::Place {
                    slot,
                    steps: vec![ir::Step::Field(i as u32)],
                },
                Box::new(e),
            ));
        }
        // Reset any untouched `once` fields so the copy does not inherit stale cached values.
        for (i, (_, ty)) in decl.iter().enumerate() {
            if !seen.contains(&(i as u32)) && matches!(self.shallow(&subst(ty, &s)), Ty::Adt(ONCE, _)) {
                stmts.push(E::Assign(
                    ir::Place {
                        slot,
                        steps: vec![ir::Step::Field(i as u32)],
                    },
                    Box::new(E::Builtin(ir::Builtin::OnceNew, vec![], span)),
                ));
            }
        }
        stmts.push(E::Load(ir::Place { slot, steps: vec![] }));
        Ok((E::Block(stmts), base_ty))
    }

    /// Refuses to make a struct whose module keeps some of its fields to itself.
    pub(super) fn all_fields(&self, id: u32, name: &ast::Ident) -> R<()> {
        let adt = &self.adts[id as usize];
        if adt.private.is_empty() && adt.only_read.is_empty() || self.is_inside(&adt.module) {
            return Ok(());
        }
        if adt.module.is_empty() {
            return err(name.span, format!("only the interpreter can make a `{}`", adt.name));
        }
        let mut makers: Vec<&str> = Vec::new();
        for ((head, f), fid) in &self.methods {
            let sig = &self.fns[*fid as usize];
            let makes = matches!(sig.ret, Ty::Adt(made, _) if made == id) && !sig.has_self;
            if *head == Head::Adt(id) && makes && self.reach_fn(*fid, name.span).is_ok() {
                makers.push(f);
            }
        }
        makers.sort_by_key(|f| (*f != "new", *f));
        let module = adt.module.trim_end_matches('.');
        let msg = format!(
            "`{}` has {}, so only the module `{module}` can make it like this",
            adt.name,
            match adt.private.first() {
                Some(_) => "private fields".into(),
                None => format!("the `pub(ro)` field `{}`", adt.only_read[0]),
            }
        );
        Err(Diag::new(name.span, msg).help(match makers.first() {
            Some(f) => format!("write `{}.{f}(..)`", name.name),
            None => "add a `pub fn` there that makes one, or write `pub` in front of its fields".into(),
        }))
    }

    /// `.name` or `.name(..)`, which goes by the type that is expected.
    pub(super) fn short_variant(
        &mut self,
        name: &ast::Ident,
        args: Option<&'a [ast::Arg]>,
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        let t = match want {
            Want::Ty(t) if !self.unknown(t) => self.shallow(t),
            _ => {
                let d = Diag::new(span, format!("the enum of `.{}` is not known here", name.name));
                return Err(d.help(match self.enum_with(&name.name) {
                    Some("option" | "result") => format!("write `{}` without the `.`", name.name),
                    Some(enum_) => format!("write it in front, as in `{enum_}.{}`", name.name),
                    None => "write it in front, as in `Status.open`".into(),
                }));
            }
        };
        if let Ty::Adt(id, _) = t
            && let Some(v) = self.variant_named(id, &name.name)
        {
            let adt = &self.adts[id as usize];
            if let Some(d) = self.hidden_kind(&format!("{}{}", adt.module, adt.name), names::ItemKind::Type, span) {
                return Err(d);
            }
            self.note_part(id, &name.name, name.span);
            return self.variant(id, v, args, want, span);
        }
        let d = self.no_short_variant(&t, name, args.unwrap_or_default());
        Err(if d.help.is_none() && self.dot_lines.contains(&name.span.start) {
            d.help("a statement such as `match` ends with its `}`; to go on from its value, put it in parentheses")
        } else {
            d
        })
    }

    /// The error for a `.name` when `t`, which is expected there, has no such variant.
    pub(super) fn no_short_variant(&self, t: &Ty, name: &ast::Ident, args: &[ast::Arg]) -> Diag {
        let shown = self.show(&self.apply(t));
        let name_ = &name.name;
        let d = Diag::new(name.span, format!("`{shown}` has no variant `{name_}`"));
        let Ty::Adt(id, targs) = t else {
            return d;
        };
        let rest = if args.is_empty() { "" } else { "(..)" };
        let adt = &self.adts[*id as usize];
        if self.type_const(Head::Adt(*id), name_).is_some()
            || self.methods.contains_key(&(Head::Adt(*id), name_.clone()))
        {
            return d.help(format!(
                "only variants can be this short, so write `{}.{name_}{rest}`",
                adt.name
            ));
        }
        if let AdtKind::Struct(_) = adt.kind {
            return Diag::new(name.span, format!("`{shown}` is a struct, so it has no variants"));
        }
        let wraps: &[&str] = match *id {
            OPTION => &["some"],
            RESULT => &["ok", "err"],
            _ => &[],
        };
        match wraps.iter().zip(targs.iter()).find(|(_, t)| self.has_variant(t, name_)) {
            Some((wrap, _)) => d.help(format!("write `{wrap}(.{name_}{rest})`")),
            None => d,
        }
    }

    pub(super) fn has_variant(&self, t: &Ty, name: &str) -> bool {
        matches!(self.shallow(t), Ty::Adt(id, _) if self.variant_named(id, name).is_some())
    }

    /// An enum with this variant that can be named here.
    pub(super) fn enum_with(&self, variant: &str) -> Option<&str> {
        let mut enums = (0..self.adts.len() as u32)
            .rev()
            .filter(|id| self.variant_named(*id, variant).is_some());
        let id = enums.find(|id| self.find_adt(&self.adts[*id as usize].name) == Some(*id))?;
        Some(&self.adts[id as usize].name)
    }

    /// Explains an unknown field or method that may be meant as a variant on a line of its own.
    pub(super) fn maybe_variant(&self, d: Diag, name: &ast::Ident) -> Diag {
        match self.enum_with(&name.name) {
            Some(enum_) if self.dot_lines.contains(&name.span.start) => d.help(format!(
                "a line that starts with `.` goes on with the line before; for the variant, write `{enum_}.{}`",
                name.name
            )),
            _ => d,
        }
    }

    /// Checks that `ok()`, which is short for `ok(nothing)`, stands where the value is of type `ty`.
    pub(super) fn ok_nothing(&mut self, ty: &Ty, help: &str, span: Span) -> R<()> {
        if self.unify(&Ty::Unit, ty) {
            return Ok(());
        }
        let ty = self.show(&self.apply(ty));
        Err(Diag::new(span, format!("`ok()` is missing its value, which is of type `{ty}`")).help(help))
    }

    /// Makes a variant. `args` is none if it is written without parentheses.
    pub(super) fn variant(
        &mut self,
        id: u32,
        v: u32,
        args: Option<&'a [ast::Arg]>,
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        let is_ok = id == RESULT && v == OK && args.is_some_and(<[_]>::is_empty);
        let args = args.unwrap_or_default();
        let AdtKind::Enum(variants) = &self.adts[id as usize].kind else {
            unreachable!("found by name")
        };
        let (name, payload) = variants[v as usize].clone();
        let fields = self.adts[id as usize].fields[v as usize].names.clone();
        for n in args.iter().filter_map(|a| a.name.as_ref()) {
            field_at(&name, &fields, n)?;
        }
        if let Some(a) = args.iter().find(|a| a.by_ref) {
            return err(a.expr.span, "a reference cannot be stored; pass the value");
        }
        let (s, ty) = self.new_adt(id, span);
        if let Want::Ty(t) = want
            && matches!(self.shallow(t), Ty::Adt(other, _) if other == id)
        {
            // Short variants and closures in it need to know the type arguments.
            self.unify(&ty, t);
        }
        if let Some(make) = self.adts[id as usize].makers[v as usize] {
            let sig = self.fns[make as usize].clone();
            let (given, order) = self.match_args(&sig.name, &sig.named, payload.len(), args, span)?;
            if self.cx.f.fixed.is_none() && !(order.is_sorted() && order.len() == payload.len()) {
                let call = self.args(&sig, &s, None, args, span)?;
                return Ok((E::Call(make, Box::new(call)), ty));
            }
            let mut out = vec![E::Unit; payload.len()];
            for i in order {
                let a = given[i].expect("it is in the order");
                out[i] = self.expr(&a.expr, &Want::Ty(subst(&payload[i], &s)))?.0;
            }
            // Constants call no functions, so what is left out must be a constant as well.
            for i in (0..payload.len()).filter(|i| given[*i].is_none()) {
                out[i] = E::Const(self.fixed_default(make, i, &s, span)?);
            }
            return Ok((E::Variant(id, v, out), ty));
        }
        if is_ok {
            self.ok_nothing(
                &subst(&payload[0], &s),
                "write `ok(..)` with the value, as `ok()` is short for `ok(nothing)`",
                span,
            )?;
            return Ok((E::Variant(id, v, vec![E::Unit]), ty));
        }
        if args.len() != payload.len() {
            return err(
                span,
                format!("`{name}` holds {} value(s), found {}", payload.len(), args.len()),
            );
        }
        let mut out = Vec::new();
        for (a, t) in args.iter().zip(&payload) {
            out.push(self.expr(&a.expr, &Want::Ty(subst(t, &s)))?.0);
        }
        Ok((E::Variant(id, v, out), ty))
    }

    /// The default of field `i` of a variant as a constant, for another constant that leaves it out.
    /// `make` is the function that makes the variant, and `s` has what its type parameters are here.
    pub(super) fn fixed_default(&mut self, make: u32, i: usize, s: &Subst, span: Span) -> R<u32> {
        let job = self
            .jobs
            .iter()
            .find(|j| j.fid == make)
            .expect("bodies are checked later");
        let (file, func) = (job.file, job.func);
        let mut scope = job.scope.clone();
        for t in scope.values_mut() {
            *t = self.apply(&subst(t, s));
        }
        let ty = self.apply(&subst(&self.fns[make as usize].inputs[i].1, s));
        let name = &func.params[i].name.name;
        let known = scope.values().all(infer::is_closed);
        // A default can make the same variant again.
        if known && !self.fixing.contains(&(make, i)) {
            self.fixing.push((make, i));
            let value = func.params[i].default.as_ref().expect("a call can leave it out");
            let made = self.fixed(file, scope, "a constant", |c| {
                let (e, _) = c.expr(value, &Want::Ty(ty.clone()))?;
                c.finish()?;
                Ok((e, ty))
            });
            self.fixing.pop();
            if let Ok((code, _)) = made {
                return Ok(code);
            }
        }
        Err(
            Diag::new(span, format!("a constant cannot use the default of `{name}`"))
                .help(format!("give it here, as in `{name}: ..`")),
        )
    }

    pub(super) fn call(
        &mut self,
        type_: Option<&ast::Ident>,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        if let Some(t) = type_ {
            if self.is_module(&t.name) {
                return self.call(None, &t.join(name), targs, args, want, span);
            }
            if let Some(head) = self.head_named(&t.name) {
                self.note_head(head, t);
            }
            if t.name == "Json" && self.variant_named(JSON, &name.name).is_none() {
                return self.json(name, targs, args, span);
            }
            if t.name == "Type" {
                return self.type_of(name, targs, args, span);
            }
            if let Some(head) = self.head_named(&t.name) {
                if let Some(c) = self.type_const(head, &name.name) {
                    no_type_args(name, targs)?;
                    self.not_in_const(span)?;
                    self.reach_const(c, name.span)?;
                    let full = t.join(name).name;
                    let (f, t) = self.constant(c, name.span)?;
                    return self.call_value(f, &t, full, None, args, name.span, span);
                }
                if !matches!(head, Head::Adt(_))
                    && let Some(&fid) = self.methods.get(&(head, name.name.clone()))
                {
                    self.not_in_const(span)?;
                    self.reach_fn(fid, name.span)?;
                    if self.fns[fid as usize].has_self {
                        let own = self.variable("self").filter(|_| t.name == "self");
                        let value = own.as_deref().unwrap_or("$value");
                        return Err(Diag::new(name.span, format!("`{}` is a method", name.name))
                            .help(format!("call it on a value: `{value}.{}(..)`", name.name)));
                    }
                    return self.call_fn(fid, name, targs, args, span);
                }
            }
            if let Some(home) = self.native_type_fn(t, name)? {
                self.not_in_const(span)?;
                if let Some(call) = self.call_native(home, name, targs, args, span)? {
                    return Ok(call);
                }
            }
            if let Some(tid) = self.find_trait(&t.name) {
                self.note_trait(tid, t.span);
                return self.trait_fn(tid, name, targs, args, span);
            }
            let id = self.adt_in_path(t)?;
            if let Some(v) = self.variant_named(id, &name.name) {
                self.note_part(id, &name.name, name.span);
                no_type_args(name, targs)?;
                return self.variant(id, v, Some(args), want, span);
            }
            self.not_in_const(span)?;
            let key = (Head::Adt(id), name.name.clone());
            let added = self.added_methods.get(&key).map(|(_, fid)| fid);
            let Some(&fid) = self.methods.get(&key).or(added) else {
                return err(name.span, format!("`{}` has no function `{}`", t.name, name.name));
            };
            self.reach_fn(fid, name.span)?;
            if self.fns[fid as usize].has_self {
                let own = self.variable("self").filter(|_| t.name == "self");
                let value = own.as_deref().unwrap_or("$value");
                return Err(Diag::new(name.span, format!("`{}` is a method", name.name))
                    .help(format!("call it on a value: `{value}.{}(..)`", name.name)));
            }
            if id == ONCE && name.name == "new" && self.file != PRELUDE && !self.cx.allow_once_new {
                return Err(Diag::new(
                    span,
                    "`once.new()` can only be used to initialize a private struct field",
                )
                .help("write `once.new()` directly in the struct literal, or use `lazy.new(..)`"));
            }
            self.cx.allow_once_new = false;
            return self.call_fn(fid, name, targs, args, span);
        }
        let variant = match name.name.as_str() {
            "some" => Some((OPTION, SOME)),
            "ok" => Some((RESULT, OK)),
            "err" => Some((RESULT, ERR)),
            _ => None,
        };
        if let Some((id, v)) = variant {
            self.note_part(id, &name.name, name.span);
            no_type_args(name, targs)?;
            return self.variant(id, v, Some(args), want, span);
        }
        self.note_native(Home::File, &name.name, name.span);
        self.not_in_const(span)?;
        if name.name == "assert" {
            no_type_args(name, targs)?;
            let (cond, msg) =
                self.assertion(name, args, "a condition and a message", &Want::Ty(Ty::Bool), true, span)?;
            return Ok((E::Assert(cond, msg, span), Ty::Unit));
        }
        if name.name == "panics?" {
            no_type_args(name, targs)?;
            if !self.cx.in_test {
                return Err(Diag::new(name.span, "`panics?` only works in a test")
                    .help("a program cannot go on after it stops"));
            }
            no_names(&name.name, args)?;
            let (first, text_arg) = match args {
                [a] => (a, None),
                [a, b] => (a, Some(b)),
                _ => {
                    let n = args.len();
                    return err(
                        span,
                        format!(
                            "`{}` takes code and the message of its error, found {n} arguments",
                            name.name
                        ),
                    );
                }
            };
            if let Some(a) = args.iter().find(|a| a.by_ref) {
                return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
            }
            // Errors in it are its own to handle.
            let math = if self.cx.f.wraps { None } else { self.cx.f.math.take() };
            // And it only ends when its tasks have.
            let f = &mut self.cx.f;
            f.scopes.push(HashMap::new());
            let around = (f.tasks.take(), f.tasks_scope, f.in_panics);
            (f.tasks_scope, f.in_panics) = (f.scopes.len() - 1, true);
            let code = self.expr(&first.expr, &Want::Any)?.0;
            let f = &mut self.cx.f;
            f.scopes.pop();
            let code = Box::new(with_tasks(f.tasks, code));
            (f.tasks, f.tasks_scope, f.in_panics) = around;
            if !self.cx.f.wraps {
                self.cx.f.math = math;
            }
            let text = match text_arg {
                Some(t) => Some(Box::new(self.expr(&t.expr, &Want::Ty(Ty::Str))?.0)),
                None => None,
            };
            return Ok((E::Panics(code, text), Ty::Bool));
        }
        if name.name == "__caught" && self.in_built_in() {
            no_type_args(name, targs)?;
            self.arg_count(&name.name, 1, args, span)?;
            let (code, _) = self.expr(&args[0].expr, &Want::Any)?;
            return Ok((E::Caught(Box::new(code)), Ty::Bool));
        }
        if matches!(name.name.as_str(), "__share" | "__unshare") && self.in_built_in() {
            no_type_args(name, targs)?;
            self.arg_count(&name.name, 1, args, span)?;
            let place = self.mutable_place(&args[0].expr, "change")?.ir;
            // It is moved, as a copy would have to be made in full at the first change.
            let e = match name.name.as_str() {
                "__share" => {
                    let state = E::Load(place.clone());
                    E::Block(vec![
                        E::Builtin(ir::Builtin::HttpShare, vec![state], span),
                        E::Assign(place, Box::new(E::Unit)),
                    ])
                }
                _ => E::Assign(place, Box::new(E::Builtin(ir::Builtin::HttpUnshare, vec![], span))),
            };
            return Ok((e, Ty::Unit));
        }
        if name.name == "checked" || name.name == "unchecked" {
            no_type_args(name, targs)?;
            return self.checked(name, args, want, span);
        }
        if let Some(call) = self.call_native(Home::File, name, targs, args, span)? {
            return Ok(call);
        }
        if let Some(c) = self.find_const(&name.name) {
            no_type_args(name, targs)?;
            let (f, t) = self.constant(c, name.span)?;
            return self.call_value(f, &t, name.name.clone(), None, args, name.span, span);
        }
        match self.look(&self.fn_names, names::ItemKind::Fn, &name.name) {
            Some(fid) => self.call_fn(fid, name, targs, args, span),
            None => {
                let d = self.no_such("function", &name.name, name.span);
                Err(match want {
                    Want::Ty(t) if d.help.is_none() && self.has_variant(t, &name.name) => {
                        d.help(format!("write `.{}(..)`", name.name))
                    }
                    _ => d,
                })
            }
        }
    }

    /// A call of a `native` function outside of types, or of one of a type.
    fn call_native(
        &mut self,
        home: Home,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<Option<(E, Ty)>> {
        let Some(call) = self.native_fn(home, &name.name, span)? else {
            return Ok(None);
        };
        self.note_native(home, &name.name, name.span);
        no_type_args(name, targs)?;
        let (given, _) = self.match_args(&name.name, call.named(), call.inputs.len(), args, span)?;
        let args = self.native_args(&call, given, "argument")?;
        Ok(Some((E::Builtin(call.builtin, args, span), call.ret)))
    }

    /// Where the function `name` of a type stands, such as `uuid.v4`, if its code is in Rust.
    pub(super) fn native_type_fn(&self, type_: &ast::Ident, name: &ast::Ident) -> R<Option<Home>> {
        let head = self.head_named(&type_.name);
        if let Some(head) = head.filter(|h| self.has_native_type_fn(*h, &name.name)) {
            return Ok(Some(Home::Type(head)));
        }
        builtins::no_type_fn(&type_.name, name).map_or(Ok(None), Err)
    }

    /// `checked($a + $b)`, which gives `none` if math in it overflows, or `unchecked`, where it wraps.
    pub(super) fn checked(&mut self, name: &ast::Ident, args: &'a [ast::Arg], want: &Want, span: Span) -> R<(E, Ty)> {
        self.arg_count(&name.name, 1, args, span)?;
        let value = &args[0];
        if value.by_ref {
            return err(value.expr.span, format!("`{}` takes its argument by value", name.name));
        }
        let wraps = name.name == "unchecked";
        let around = (self.cx.f.math.replace(vec![]), self.cx.f.wraps);
        self.cx.f.wraps = wraps;
        let want = match want {
            Want::Ty(t) if wraps => Want::Ty(t.clone()),
            Want::Ty(t) => match self.shallow(t) {
                Ty::Adt(OPTION, t) => Want::Ty(t[0].clone()),
                _ => Want::Any,
            },
            _ => Want::Any,
        };
        let (e, t) = self.expr(&value.expr, &want)?;
        let math = self.cx.f.math.take().expect("set above");
        (self.cx.f.math, self.cx.f.wraps) = around;
        self.cx.overflows.push((math, wraps, value.expr.span));
        let e = Box::new(e);
        Ok(match wraps {
            true => (E::Unchecked(e), t),
            false => (E::Checked(e), builtins::option(t)),
        })
    }

    /// Remembers that there is math on this type, if it is in a `checked` or an `unchecked`.
    pub(super) fn math(&mut self, t: &Ty) {
        if let Some(math) = &mut self.cx.f.math {
            math.push(t.clone());
        }
    }

    /// Refuses one that does nothing, as it may be meant to reach into a function.
    pub(super) fn finish_overflows(&mut self) -> R<()> {
        for (math, wraps, span) in std::mem::take(&mut self.cx.overflows) {
            let types: Vec<Ty> = math.iter().map(|t| self.apply(t)).collect();
            if !(types.iter()).any(|t| self.is_num(t) && *t != Ty::F64 || !wraps && matches!(t, Ty::Char | Ty::Dur)) {
                let help = match types.contains(&Ty::F64) {
                    true => "math on `float` gives `inf` instead",
                    false if wraps => "`unchecked` is for the math written in it, not that in functions",
                    false => "`checked` is for the math written in it, not that in functions and closures",
                };
                return Err(Diag::new(span, "nothing here can overflow").help(help));
            }
        }
        Ok(())
    }

    /// The arguments of an assertion. The second is a `str` and can be left out.
    pub(super) fn assertion(
        &mut self,
        name: &ast::Ident,
        args: &'a [ast::Arg],
        takes: &str,
        want: &Want,
        show: bool,
        span: Span,
    ) -> R<(Box<E>, Option<Box<E>>)> {
        no_names(&name.name, args)?;
        let (first, text) = match args {
            [a] => (a, None),
            [a, b] => (a, Some(b)),
            _ => {
                let n = args.len();
                return err(span, format!("`{}` takes {takes}, found {n} arguments", name.name));
            }
        };
        if let Some(a) = args.iter().find(|a| a.by_ref) {
            return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
        }
        let prev = self.cx.shown;
        if show {
            self.cx.shown = Some(first.expr.span);
        }
        let first = Box::new(self.expr(&first.expr, want)?.0);
        self.cx.shown = prev;
        let text = match text {
            Some(t) => Some(Box::new(self.expr(&t.expr, &Want::Ty(Ty::Str))?.0)),
            None => None,
        };
        Ok((first, text))
    }

    pub(super) fn load_fn(&self, slot: u32) -> (E, Ty) {
        let ty = self.cx.f.locals[slot as usize].ty.clone();
        (E::Load(ir::Place { slot, steps: vec![] }), ty)
    }

    /// Calls the function that `f`, of type `t`, holds. It is written as `callee`.
    pub(super) fn call_of_value(
        &mut self,
        f: E,
        t: &Ty,
        held: Option<u32>,
        callee: &Expr,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        let name = match &callee.kind {
            ExprKind::Var { name, mutable } => ast::show_var(name, *mutable),
            _ => self.show(&self.apply(t)),
        };
        self.call_value(f, t, name, held, args, callee.span, span)
    }

    /// Calls the function that `f`, of type `t`, holds. `held` is its slot if it is not deferred.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_value(
        &mut self,
        f: E,
        t: &Ty,
        name: String,
        held: Option<u32>,
        args: &'a [ast::Arg],
        f_span: Span,
        span: Span,
    ) -> R<(E, Ty)> {
        let t = self.known(t, f_span)?;
        let Ty::Fn(params, ret) = &t else {
            let t = self.show(&self.apply(&t));
            return err(f_span, format!("`{t}` is not a function, so it cannot be called"));
        };
        let sig = Sig {
            name,
            at: f_span.start,
            params: vec![],
            outer: 0,
            unnamed: 0,
            has_self: false,
            inputs: params.to_vec(),
            ret: (**ret).clone(),
            named: vec![],
        };
        let call = self.args_with(&sig, &Subst::new(), None, held, args, span)?;
        Ok((E::CallValue(Box::new(f), Box::new(call)), sig.ret))
    }

    /// Checks the arguments of something whose parameters have no names and no defaults.
    pub(in crate::check) fn arg_count(&self, name: &str, want: usize, args: &[ast::Arg], span: Span) -> R<()> {
        no_names(name, args)?;
        if want == args.len() {
            return Ok(());
        }
        Err(wrong_count(name, want, want, args.len(), span))
    }

    /// Finds the argument for each parameter after the receiver, and the order they are written in.
    /// `params` is what `Sig::named` holds.
    pub(in crate::check) fn match_args(
        &self,
        name: &str,
        params: &[(String, bool)],
        takes: usize,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(Vec<Option<&'a ast::Arg>>, Vec<usize>)> {
        if params.is_empty() {
            self.arg_count(name, takes, args, span)?;
        }
        let optional = params.iter().filter(|(_, optional)| *optional).count();
        let names = || {
            let names = params.iter().filter(|(n, _)| !n.is_empty());
            names.map(|(n, _)| format!("`{n}`")).collect::<Vec<_>>().join(", ")
        };
        let mut out = vec![None; takes];
        let mut order = Vec::new();
        let mut named = false;
        for (i, a) in args.iter().enumerate() {
            let at = match &a.name {
                None if named => {
                    return err(a.expr.span, "an argument without a name cannot follow one with a name");
                }
                None if i >= takes => {
                    return Err(wrong_count(name, takes - optional, takes, args.len(), span));
                }
                None => i,
                Some(n) => match params.iter().position(|(p, _)| *p == n.name) {
                    Some(i) => i,
                    None => {
                        let d = Diag::new(n.span, format!("`{}` has no parameter `{}`", name, n.name));
                        let names = names();
                        return Err(if names.is_empty() {
                            d
                        } else {
                            d.help(format!("it has {names}"))
                        });
                    }
                },
            };
            named |= a.name.is_some();
            if let (Some(_), Some(n)) = (out[at], &a.name) {
                return err(n.span, format!("`{}` is given twice", n.name));
            }
            out[at] = Some(a);
            order.push(at);
        }
        let missing = |i: &usize| out[*i].is_none() && !params.get(*i).is_some_and(|(_, optional)| *optional);
        if let Some(i) = (0..takes).find(missing) {
            if named {
                return err(
                    span,
                    match params[i].0.as_str() {
                        "" => format!("`{}` is missing argument {}, which has no name", name, i + 1),
                        param => format!("`{name}` is missing `{param}`"),
                    },
                );
            }
            return Err(wrong_count(name, takes - optional, takes, args.len(), span));
        }
        Ok((out, order))
    }

    /// Applies explicit type arguments to a function's own type parameters.
    pub(in crate::check) fn apply_targs(&mut self, sig: &Sig, s: &Subst, targs: &[TypeExpr], span: Span) -> R<()> {
        if targs.is_empty() {
            return Ok(());
        }
        let own = &sig.params[sig.outer..sig.params.len() - sig.unnamed];
        if own.len() != targs.len() {
            return err(
                span,
                format!(
                    "`{}` takes {} type argument(s), found {}",
                    sig.name,
                    own.len(),
                    targs.len()
                ),
            );
        }
        for (p, t) in own.iter().zip(targs) {
            let t = self.lower_here(t)?;
            self.unify(&s[p], &t);
        }
        Ok(())
    }

    pub(super) fn call_fn(
        &mut self,
        fid: u32,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        self.note_fn(fid, name.span);
        let sig = self.fns[fid as usize].clone();
        let s = self.instantiate(&sig.params, name.span);
        self.apply_targs(&sig, &s, targs, name.span)?;
        let call = self.args(&sig, &s, None, args, span)?;
        self.check_http_call(fid, &s, span)?;
        Ok((E::Call(fid, Box::new(call)), subst(&sig.ret, &s)))
    }

    /// Checks arguments against a signature. `recv` is the receiver of a method call.
    pub(super) fn args(
        &mut self,
        sig: &Sig,
        s: &Subst,
        recv: Option<(Operand, Span)>,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<ir::Call> {
        self.args_with(sig, s, recv, None, args, span)
    }

    /// Like `args`, for calling the immediate function in slot `held`.
    pub(super) fn args_with(
        &mut self,
        sig: &Sig,
        s: &Subst,
        recv: Option<(Operand, Span)>,
        held: Option<u32>,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<ir::Call> {
        let skip = recv.is_some() as usize;
        let (given, written) = self.match_args(&sig.name, &sig.named, sig.inputs.len() - skip, args, span)?;
        // The receiver comes first, and defaults are worked out in the function.
        let mut order: Vec<u32> = (0..skip as u32).collect();
        order.extend(written.iter().map(|i| (i + skip) as u32));
        if order.is_sorted() {
            order.clear();
        } else {
            order.extend(
                (0..given.len())
                    .filter(|i| given[*i].is_none())
                    .map(|i| (i + skip) as u32),
            );
        }
        let mut out = Vec::new();
        let mut refs: Vec<Use> = Vec::new();
        // What closures use while the call runs.
        let mut uses: Vec<Use> = held.map(|slot| (slot, vec![], true)).into_iter().collect();
        // The same for each argument that is a closure, and what working out each other one changes.
        let mut closures: Vec<(usize, Vec<Use>)> = Vec::new();
        let mut changes: Vec<(usize, Vec<Use>, Span)> = Vec::new();
        let mut check_overlap = false;
        let mut recv = recv;
        let args = sig.inputs.iter().zip(std::iter::repeat_n(None, skip).chain(given));
        for (i, ((mode, open), arg)) in args.enumerate() {
            let ty = subst(open, s);
            let noted = self.cx.f.uses.len();
            let (o, span, action) = match arg {
                None => {
                    let Some((o, span)) = recv.take() else {
                        // See `is_open`.
                        if matches!(open, Ty::Param(p) if self.params[*p as usize].unnamed) {
                            self.unify(&ty, &Ty::Str);
                        }
                        out.push(ir::Arg::Value(E::Missing));
                        continue;
                    };
                    (o, span, "call a method that changes")
                }
                Some(a) if a.by_ref != mode.by_ref => {
                    let how = if mode.by_ref { "reference" } else { "value" };
                    return Err(
                        Diag::new(a.expr.span, format!("`{}` takes this by {how}", sig.name)).help(if mode.by_ref {
                            "put `&` in front of the argument"
                        } else {
                            "remove the `&`"
                        }),
                    );
                }
                Some(a) if mode.immediate => {
                    let (e, new) = match &a.expr.kind {
                        ExprKind::Closure(c) => self.immediate_closure(c, &ty, a.expr.span)?,
                        _ => match self.immediate_fn(&a.expr)? {
                            Some(slot) => {
                                let (e, t) = self.load_fn(slot);
                                self.coerce(&t, &ty, a.expr.span)?;
                                (e, vec![(slot, vec![], true)])
                            }
                            None => (self.expr(&a.expr, &Want::Ty(ty))?.0, vec![]),
                        },
                    };
                    self.no_clash(&new, uses.iter().chain(&refs), a.expr.span)?;
                    match &a.expr.kind {
                        // One with `yield` has a copy of its own.
                        ExprKind::Closure(c) if c.yields => {}
                        ExprKind::Closure(_) => closures.push((i, new.clone())),
                        _ => changes.push((i, self.changes_since(noted), a.expr.span)),
                    }
                    uses.extend(new);
                    out.push(ir::Arg::Value(e));
                    continue;
                }
                Some(a) if !mode.by_ref => {
                    let e = match (self.item_wanted(open, s), &a.expr.kind) {
                        // So its items know what they should be.
                        (Some(item), ExprKind::Arr(_)) => {
                            let (e, t) = self.expr(&a.expr, &Want::Ty(Ty::Arr(item.into())))?;
                            self.coerce(&t, &ty, a.expr.span)?;
                            e
                        }
                        _ => self.expr(&a.expr, &Want::Ty(ty))?.0,
                    };
                    self.link_items(Some(a.expr.span))?;
                    changes.push((i, self.changes_since(noted), a.expr.span));
                    out.push(ir::Arg::Value(e));
                    continue;
                }
                Some(a) if matches!(a.expr.kind, ExprKind::Variant(..)) => {
                    return err(a.expr.span, "`&` needs a variable");
                }
                Some(a) => {
                    let o = self.operand(&a.expr)?;
                    // Those in an index. The reference itself is among `refs`.
                    changes.push((i, self.changes_since(noted), a.expr.span));
                    (o, a.expr.span, "take a reference to")
                }
            };
            if !mode.by_ref {
                let (e, t) = self.by_value(o, span)?;
                self.coerce(&t, &ty, span)?;
                out.push(ir::Arg::Value(e));
                continue;
            }
            let p = self.mutable(o, action, span)?;
            self.coerce_exact(&p.ty, &ty, span)?;
            for (slot, path, _) in &refs {
                if *slot != p.ir.slot {
                    continue;
                }
                match overlap(path, &p.path) {
                    Overlap::No => {}
                    Overlap::Maybe => check_overlap = true,
                    Overlap::Yes => {
                        return Err(Diag::new(
                            span,
                            "this call takes two references to the same value, and can change it",
                        )
                        .help("pass one of them by value, or copy it first"));
                    }
                }
            }
            let new = (p.ir.slot, p.path, true);
            self.no_clash(std::slice::from_ref(&new), uses.iter(), span)?;
            refs.push(new);
            out.push(ir::Arg::Ref {
                place: p.ir,
                mutable: true,
            });
        }
        // Whether a closure sees a change that is made after it stands there would be hard to tell.
        let turn = |i: usize| order.iter().position(|o| *o as usize == i).unwrap_or(i);
        for (c, used) in &closures {
            for (_, new, span) in changes.iter().filter(|(i, ..)| turn(*i) > turn(*c)) {
                self.no_clash(new, used.iter(), *span)?;
            }
        }
        Ok(ir::Call {
            args: out,
            order,
            check_overlap,
            maybe_left_out: false,
            types: self.used(s, span),
            span,
        })
    }

    /// What the items of an argument must be, if its parameter is an `Iter<..>`.
    pub(super) fn item_wanted(&self, param: &Ty, s: &Subst) -> Option<Ty> {
        match param {
            Ty::Param(p) => Some(subst(self.params[*p as usize].item.as_ref()?, s)),
            _ => None,
        }
    }

    /// The variables that changed since there were `noted` uses. An immediate function is none.
    pub(super) fn changes_since(&self, noted: usize) -> Vec<Use> {
        let new = self.cx.f.uses[noted..].iter();
        new.filter(|(slot, _, changes)| *changes && !self.cx.f.locals[*slot as usize].immediate)
            .cloned()
            .collect()
    }

    /// Checks that a call does not change something in two ways, when one of them is a closure.
    pub(super) fn no_clash<'u>(&self, new: &[Use], old: impl Iterator<Item = &'u Use>, span: Span) -> R<()> {
        for (slot, path, changes) in old {
            for (s, p, c) in new {
                if s == slot && (*c || *changes) && overlap(path, p) != Overlap::No {
                    let d = if self.cx.f.locals[*s as usize].immediate {
                        Diag::new(
                            span,
                            "this call uses the same function twice, and it may change variables",
                        )
                        .help("mark the function `deferred`, so that it changes nothing outside it")
                    } else {
                        Diag::new(span, "a closure in this call uses the same variable as another argument, and one of them changes it")
                            .help("copy the variable first, or collect the changes and make them after the call")
                    };
                    return Err(d);
                }
            }
        }
        Ok(())
    }

    pub(super) fn method(
        &mut self,
        recv: &'a Expr,
        name: &'a ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let once_recv = self.is_self_field(recv);
        if once_recv {
            self.cx.allow_once_recv = true;
        }
        let o = self.operand(recv);
        self.cx.allow_once_recv = false;
        let once_field = self.cx.once_field.take();
        let o = o?;
        let (e, ty) = self.method_of(o, recv.span, name, targs, args, span)?;
        self.check_once_method(once_field, name, args, &e, span)?;
        Ok((e, ty))
    }

    /// Whether `e` is `$self.<field>` or `@self.<field>`.
    pub(super) fn is_self_field(&self, e: &Expr) -> bool {
        matches!(
            &e.kind,
            ExprKind::Field(base, _) if matches!(&base.kind, ExprKind::Var { name, .. } if name == "self")
        )
    }

    /// Enforces single-initialization and self-only capture on `$self.<once_field>.get_or_[try_]init(..)`.
    pub(super) fn check_once_method(
        &mut self,
        once_field: Option<(u32, u32, String, u32)>,
        name: &ast::Ident,
        args: &[ast::Arg],
        ir: &E,
        span: Span,
    ) -> R<()> {
        let Some((adt_id, field_idx, field_name, self_slot)) = once_field else {
            return Ok(());
        };
        if !matches!(name.name.as_str(), "get" | "get_or_init" | "get_or_try_init") {
            return Err(Diag::new(
                name.span,
                format!(
                    "the `once` field `{field_name}` can only be accessed via `$self.{field_name}.get()`, `.get_or_init(..)` or `.get_or_try_init(..)`"
                ),
            ));
        }
        if name.name == "get" {
            return Ok(());
        }
        if self.once_inits.insert((adt_id, field_idx), span).is_some() {
            let struct_name = &self.adts[adt_id as usize].name;
            return Err(Diag::new(
                span,
                format!("the `once` field `{field_name}` of `{struct_name}` can only be initialized in one place"),
            )
            .help("call the method that initializes it, or use `.get()` to read it without initializing"));
        }
        if let E::Call(_, call) = ir {
            let ok = call.args.iter().all(|a| match a {
                ir::Arg::Value(e) => expr_uses_only_slot(e, self_slot),
                ir::Arg::Ref { place, .. } => place.slot == self_slot,
            });
            if !ok {
                let at = args.first().map_or(span, |a| a.expr.span);
                return Err(Diag::new(
                    at,
                    "a `once` initializer can only use `self`, not other variables or parameters",
                )
                .help(
                    "store what it needs in a field of the struct so the cached value never depends on who calls first",
                ));
            }
        }
        Ok(())
    }

    /// Calls a method of `recv`, which stands at `recv_span`.
    pub(super) fn method_of(
        &mut self,
        mut recv: Operand,
        recv_span: Span,
        name: &'a ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        let (Operand::Place(PlaceInfo { ty, .. }) | Operand::Value(_, ty, _)) = &recv;
        let ty = ty.clone();
        let mut ty = self.known(&ty, recv_span)?;

        if let Ty::Adt(id @ (TYPE | FIELD | VARIANT), _) = ty
            && let Some(m) = self.type_method(id, name, targs, span)?
        {
            self.arg_count(&name.name, m.args.len(), args, span)?;
            let mut out = vec![self.by_value(recv, recv_span)?.0];
            for (a, t) in args.iter().zip(m.args) {
                if a.by_ref {
                    return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
                }
                out.push(self.expr(&a.expr, &Want::Ty(t))?.0);
            }
            if m.needs_module {
                out.push(self.pooled(Value::str(self.prefix())));
            }
            return Ok((E::Builtin(m.builtin, out, span), m.ret));
        }
        // `$field.get<T>($x).unwrap()` is common, and faster without an `option` in between.
        if let Ty::Adt(OPTION, inner) = &ty
            && name.name == "unwrap"
            && targs.is_empty()
            && args.is_empty()
            && let Operand::Value(E::Builtin(b, ..), ..) = &mut recv
            && let ir::Builtin::FieldGet(asked) = *b
        {
            *b = ir::Builtin::FieldUnwrap(asked, span);
            self.note_fn(self.methods[&(Head::Adt(OPTION), name.name.clone())], name.span);
            return Ok((self.by_value(recv, recv_span)?.0, inner[0].clone()));
        }
        if let Some(m) = self.native_method(&ty, &name.name, targs, span)? {
            self.note_native_method(&ty, name);
            if let ir::Builtin::Pow | ir::Builtin::Abs = m.builtin {
                self.math(&ty);
            }
            let (given, order) = self.match_args(&name.name, m.named(), m.inputs.len(), args, span)?;
            let recv_ir = if m.changes {
                Err(self.mutable(recv, "call a method that changes", recv_span)?.ir)
            } else {
                Ok(self.by_value(recv, recv_span)?.0)
            };
            let mut out = self.native_args(&m, given, "arguments")?;
            let e = match recv_ir {
                Err(place) => E::BuiltinMut(m.builtin, place, out, span),
                Ok(r) => {
                    out.insert(0, r);
                    if let ir::Builtin::Between | ir::Builtin::InRange = m.builtin {
                        self.in_range(m.builtin, out, span)?
                    } else if order.is_sorted() {
                        E::Builtin(m.builtin, out, span)
                    } else {
                        // They are worked out as written, after the receiver.
                        let mut steps = Vec::new();
                        for i in std::iter::once(0).chain(order.iter().map(|i| i + 1)) {
                            let t = if i == 0 { &ty } else { &m.inputs[i - 1] };
                            let slot = self.declare_local("", false, t.clone(), span)?;
                            let load = E::Load(ir::Place { slot, steps: vec![] });
                            steps.push(E::Let(slot, Box::new(std::mem::replace(&mut out[i], load))));
                        }
                        steps.push(E::Builtin(m.builtin, out, span));
                        E::Block(steps)
                    }
                }
            };
            return Ok((e, m.ret));
        }

        // It has the methods of `seq`, unless it has one with the same name.
        if let Ty::Adt(RANGE, item) = &ty
            && !self.has_method(Head::Adt(RANGE), &name.name)
            && self.has_method(Head::Adt(SEQ), &name.name)
        {
            let item = item[0].clone();
            self.need(&item, Need::Count, recv_span);
            let e = self.by_value(recv, recv_span)?.0;
            let e = self.range_seq(e, recv_span);
            ty = builtins::seq(item);
            recv = Operand::Value(e, ty.clone(), None);
        }

        let key = ty.head().map(|head| (head, name.name.clone()));
        let own = key.as_ref().and_then(|k| self.methods.get(k)).copied();
        let candidates: Vec<u32> = match &ty {
            Ty::Any(t) => vec![*t],
            Ty::Param(p) => {
                let bounds = self.params[*p as usize].bounds.iter();
                bounds
                    .filter_map(|b| if let Bound::Trait(t) = b { Some(*t) } else { None })
                    .collect()
            }
            t => match t.head() {
                Some(h) => (0..self.traits.len() as u32)
                    .filter(|t| self.impls.contains_key(&(*t, h)))
                    .collect(),
                None => vec![],
            },
        };
        let mut found = Vec::new();
        for t in candidates {
            if let Some(m) = self.traits[t as usize]
                .methods
                .iter()
                .position(|(m, _)| m.name == name.name)
            {
                let fid = ty.head().map(|h| self.impl_fns[&(t, h)][m]);
                found.push((
                    t,
                    match fid.filter(|f| self.serves.contains_key(f)) {
                        Some(fid) => Version::Added(fid),
                        None => Version::Trait(m),
                    },
                ));
            }
        }
        if let Some((tid, fid)) = key.and_then(|k| self.added_methods.get(&k)) {
            found.push((*tid, Version::Own(*fid)));
        }
        // One function can be for several traits.
        let mut seen: HashSet<u32> = own.into_iter().collect();
        found.retain(|(_, v)| !matches!(v, Version::Added(fid) if seen.contains(fid)));
        let (mut found, hidden): (Vec<_>, Vec<_>) =
            found.into_iter().partition(|(t, _)| self.reaches_trait(*t, ty.head()));
        found.retain(|(_, v)| !matches!(v, Version::Added(fid) if !seen.insert(*fid)));
        if let Some(fid) = own {
            let traits = &self.serves[&fid];
            match self.reach_fn(fid, name.span) {
                Err(d) if found.is_empty() => return Err(d),
                Err(_) => {}
                // One that is for no trait goes first, as nothing else could name it.
                Ok(()) if traits.is_empty() => found = vec![(0, Version::Own(fid))],
                Ok(()) => found.insert(0, (traits[0], Version::Own(fid))),
            }
        }
        let shown = self.show(&self.apply(&ty));
        let (tid, version) = match found.as_slice() {
            [one] => *one,
            [] if !hidden.is_empty() => {
                let public = hidden.iter().find(|(t, _)| self.traits[*t as usize].public);
                return Err(self.unreached_trait(public.unwrap_or(&hidden[0]).0, name));
            }
            [] => {
                let help = match name.name.as_str() {
                    "order" if self.supports(&ty, Bound::Trait(ORD)) => "compare the values themselves, with `<`",
                    "encode" if self.supports(&ty, Bound::Trait(CODEC)) => "write `Json.encode(..)`",
                    m => match operators::named(m) {
                        Some(tid) if self.supports(&ty, Bound::Trait(tid)) => operators::use_sign(tid),
                        _ => "",
                    },
                };
                if !help.is_empty() && matches!(ty, Ty::Param(_)) {
                    let d = format!("`{shown}` may be a built-in type, which has no `{}`", name.name);
                    return Err(Diag::new(name.span, d).help(help));
                }
                if self.has_native_method(&ty, &name.name) {
                    no_type_args(name, targs)?;
                }
                let d = Diag::new(name.span, format!("`{shown}` has no method `{}`", name.name));
                let field = match &ty {
                    Ty::Adt(id, _) => match &self.adts[*id as usize].kind {
                        AdtKind::Struct(f) => f.iter().any(|(n, t)| *n == name.name && matches!(t, Ty::Fn(..))),
                        AdtKind::Enum(_) => false,
                    },
                    _ => false,
                };
                if field {
                    return Err(d.help(format!(
                        "to call the function in the field, write `(value.{})(..)`",
                        name.name
                    )));
                }
                return Err(match self.marked_method(&ty, &name.name) {
                    Some(m) => d.help(format!("the method is called `{m}`")),
                    None => match self.inside(&ty) {
                        Some(inner) if self.can_call(&inner, &name.name) => self.needs_try(d, &inner),
                        _ => self.maybe_variant(d, name),
                    },
                });
            }
            _ => {
                let msg = format!("more than one trait gives `{shown}` a method `{}`", name.name);
                let traits = found.iter().map(|(t, _)| &self.traits[*t as usize].name);
                let calls: Vec<String> = traits.map(|t| format!("`{t}.{}(..)`", name.name)).collect();
                return Err(Diag::new(name.span, msg).help(format!("say which one, with {}", calls.join(" or "))));
            }
        };
        let m = match version {
            Version::Trait(m) => m,
            Version::Added(fid) | Version::Own(fid) => {
                if let Version::Added(_) = version {
                    self.need(&ty, Need::Bound(Bound::Trait(tid)), name.span);
                }
                self.note_fn(fid, name.span);
                let sig = self.fns[fid as usize].clone();
                if !sig.has_self {
                    let t = self.show(&ty);
                    let t = t.split('<').next().unwrap_or(&t);
                    return Err(Diag::new(name.span, format!("`{}` does not take `self`", name.name))
                        .help(format!("call it as `{t}.{}(..)`", name.name)));
                }
                let s = self.instantiate(&sig.params, name.span);
                self.unify(&subst(&sig.inputs[0].1, &s), &ty);
                self.apply_targs(&sig, &s, targs, name.span)?;
                let call = self.args(&sig, &s, Some((recv, recv_span)), args, span)?;
                return Ok((E::Call(fid, Box::new(call)), subst(&sig.ret, &s)));
            }
        };
        let tr = &self.traits[tid as usize];
        let (sig, self_param) = (tr.methods[m].0.clone(), tr.self_param);
        self.note_sig(&sig, name.span);
        self.need(&ty, Need::Bound(Bound::Trait(tid)), name.span);
        let s = self.instantiate_from(Subst::from([(self_param, ty.clone())]), &sig.params, name.span);
        self.link_items(None)?;
        self.apply_targs(&sig, &s, targs, name.span)?;
        let call = Box::new(self.args(&sig, &s, Some((recv, recv_span)), args, span)?);
        let ret = subst(&sig.ret, &s);
        // With a type that is known here, it is the default, which can go in place of the call.
        let default = ty.head().map(|h| self.impl_fns[&(tid, h)][m]);
        Ok((
            match default {
                Some(fid) => E::Call(fid, call),
                None => E::TraitCall(tid, m as u32, call),
            },
            ret,
        ))
    }

    /// Whether a method with this name is declared for a type, by itself or by a trait.
    pub(super) fn has_method(&self, head: Head, name: &str) -> bool {
        let key = (head, name.to_string());
        let mut traits = (0..self.traits.len() as u32)
            // A range has these as a `seq`, so that they are lazy.
            .filter(|t| (*t, head) != (ITER, Head::Adt(RANGE)))
            .filter(|t| self.impls.contains_key(&(*t, head)));
        self.methods.contains_key(&key)
            || self.added_methods.contains_key(&key)
            || traits.any(|t| self.traits[t as usize].methods.iter().any(|(m, _)| m.name == name))
    }

    /// The type of the value inside an `option` or `result`.
    pub(super) fn inside(&self, ty: &Ty) -> Option<Ty> {
        match self.shallow(ty) {
            Ty::Adt(OPTION | RESULT, args) => Some(self.shallow(&args[0])),
            _ => None,
        }
    }

    pub(super) fn needs_try(&self, d: Diag, inner: &Ty) -> Diag {
        let inner = self.show(&self.apply(inner));
        d.help(format!("put `try` in front to go on with the `{inner}` inside"))
    }

    /// Whether a value of this type has such a method, declared or built in.
    pub(super) fn can_call(&self, ty: &Ty, name: &str) -> bool {
        let ty = self.shallow(ty);
        if let Ty::Any(t) = &ty {
            return self.trait_methods(*t).contains(&name);
        }
        if let Ty::Param(p) = &ty {
            let mut bounds = self.params[*p as usize].bounds.iter();
            return bounds.any(|b| matches!(b, Bound::Trait(t) if self.trait_methods(*t).contains(&name)));
        }
        ty.head().is_some_and(|h| self.has_method(h, name))
            || matches!(ty, Ty::Adt(RANGE, _)) && self.has_method(Head::Adt(SEQ), name)
            || self.has_native_method(&ty, name)
    }

    /// `between?` or `contains?`, whose arguments are in this order. If the range is written out, this
    /// makes two comparisons of it.
    pub(super) fn in_range(&mut self, method: ir::Builtin, mut args: Vec<E>, span: Span) -> R<E> {
        let first = method == ir::Builtin::InRange;
        let range = args.remove(!first as usize);
        let value = args.remove(0);
        let (lo, hi, inclusive) = match self.range_ends(range) {
            Ok(ends) => ends,
            Err(range) if first => return Ok(E::Builtin(method, vec![range, value], span)),
            Err(range) => return Ok(E::Builtin(method, vec![value, range], span)),
        };
        // In the order in which they are worked out.
        let mut parts: Vec<E> = [Some(lo), hi].into_iter().flatten().collect();
        let at = if first { parts.len() } else { 0 };
        parts.insert(at, value);
        let mut steps = Vec::new();
        // A variable is read later than it stands here, so nothing may change it in between. And what
        // may stop the program does so even if the first comparison decides.
        let fixed = |e: &E| matches!(e, E::Lit(_) | E::Const(_));
        if !parts.iter().all(|e| fixed(e) || is_variable(e)) {
            for e in parts.iter_mut().filter(|e| !fixed(e)) {
                let slot = self.declare_local("", false, Ty::Unit, span)?;
                let load = E::Load(ir::Place { slot, steps: vec![] });
                steps.push(E::Let(slot, Box::new(std::mem::replace(e, load))));
            }
        }
        let value = parts.remove(at);
        let mut ends = parts.into_iter();
        let mut compare = |op, value: E| {
            let end = ends.next()?;
            Some(E::Binary(op, Box::new(value), Box::new(end), span))
        };
        let above = compare(BinOp::Ge, value.clone()).expect("a range has a start");
        let below = compare(if inclusive { BinOp::Le } else { BinOp::Lt }, value);
        let both = match below {
            Some(below) => E::And(Box::new(above), Box::new(below)),
            None => above,
        };
        if steps.is_empty() {
            return Ok(both);
        }
        steps.push(both);
        Ok(E::Block(steps))
    }

    /// The items of an `arr` at the positions in a range.
    pub(super) fn slice(&self, items: E, range: E, span: Span) -> E {
        match self.range_ends(range) {
            Ok((lo, hi, inclusive)) => {
                let args = [Some(items), Some(lo), hi].into_iter().flatten().collect();
                E::Builtin(ir::Builtin::SliceEnds(inclusive), args, span)
            }
            Err(range) => E::Builtin(ir::Builtin::SliceRange, vec![items, range], span),
        }
    }

    /// A `seq` of the numbers in a range.
    pub(super) fn range_seq(&self, range: E, span: Span) -> E {
        match self.range_ends(range) {
            Ok((lo, hi, inclusive)) => E::Range(Box::new(lo), hi.map(Box::new), inclusive),
            Err(range) => E::Builtin(ir::Builtin::ToSeq, vec![range], span),
        }
    }

    /// The start of a range that is written out in this place, its end if it has one, and whether that
    /// belongs to it.
    pub(super) fn range_ends(&self, range: E) -> Result<(E, Option<E>, bool), E> {
        let E::Struct(RANGE, fields) = range else {
            return Err(range);
        };
        let mut fields = fields.into_iter().map(|(_, e)| e);
        match (fields.next(), fields.next(), fields.next()) {
            (Some(start), Some(E::Variant(_, _, mut end)), Some(E::Lit(inclusive))) => {
                let inclusive = matches!(self.pool[inclusive as usize], Value::Bool(true));
                Ok((start, end.pop(), inclusive))
            }
            _ => unreachable!("only `...` and `..<` make one"),
        }
    }

    /// `Prints.show($card)`, which says whose `show` is meant. The value is passed like any argument.
    pub(super) fn trait_fn(
        &mut self,
        tid: u32,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let Some(m) = self.trait_methods(tid).iter().position(|n| *n == name.name) else {
            return Err(self.no_trait_method(tid, name));
        };
        if matches!(tid, ORD | CODEC) || operators::is_operator(tid) {
            no_type_args(name, targs)?;
            return self.form_fn(tid, m, name, args, span);
        }
        let tr = &self.traits[tid as usize];
        let (mut sig, self_param) = (tr.methods[m].0.clone(), tr.self_param);
        self.note_sig(&sig, name.span);
        // Here `self` is a parameter like the others, but without a name.
        if !sig.named.is_empty() {
            sig.named.insert(0, (String::new(), false));
        }
        let value = self.fresh(VarKind::Any, name.span);
        let s = self.instantiate_from(Subst::from([(self_param, value)]), &sig.params, name.span);
        self.apply_targs(&sig, &s, targs, name.span)?;
        let call = Box::new(self.args(&sig, &s, None, args, span)?);
        let at = args.first().map_or(name.span, |a| a.expr.span);
        self.need(&s[&self_param], Need::Bound(Bound::Trait(tid)), at);
        Ok((E::TraitCall(tid, m as u32, call), subst(&sig.ret, &s)))
    }

    /// `Ord.order($card)`, `Codec.encode($card)` or `Add.add($a, $b)`, for types with a function of their own for it.
    pub(super) fn form_fn(
        &mut self,
        tid: u32,
        m: usize,
        name: &ast::Ident,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        if name.name == "decode" {
            return Err(Diag::new(name.span, "`decode` takes no value of the type")
                .help("call it on the type, as in `Color.decode(..)`"));
        }
        self.arg_count(&name.name, operators::sides(tid), args, span)?;
        let arg = &args[0];
        if let Some(arg) = args.iter().find(|a| a.by_ref) {
            return err(arg.expr.span, format!("`{}` takes its argument by value", name.name));
        }
        let (value, t) = self.expr(&arg.expr, &Want::Any)?;
        let t = self.known(&t, arg.expr.span)?;
        let fns = t
            .head()
            .filter(|h| self.impls.contains_key(&(tid, *h)))
            .and_then(|h| self.impl_fns.get(&(tid, h)));
        let Some(fid) = fns.map(|fns| fns[m]) else {
            let msg = format!("`{}` has no `{}` of its own", self.show(&self.apply(&t)), name.name);
            return Err(Diag::new(arg.expr.span, msg).help(match tid {
                ORD => "compare the values themselves, with `<`",
                CODEC => "write `Json.encode(..)`",
                _ => operators::use_sign(tid),
            }));
        };
        self.note_fn(fid, name.span);
        let sig = self.fns[fid as usize].clone();
        let s = self.instantiate(&sig.params, name.span);
        let first = subst(&sig.inputs[0].1, &s);
        self.coerce(&t, &first, arg.expr.span)?;
        let mut values = vec![ir::Arg::Value(value)];
        for (arg, (_, t)) in args.iter().zip(&sig.inputs).skip(1) {
            values.push(ir::Arg::Value(self.expr(&arg.expr, &Want::Ty(subst(t, &s)))?.0));
        }
        let call = ir::Call {
            args: values,
            types: self.used(&s, span),
            ..call_of(span)
        };
        Ok((E::Call(fid, Box::new(call)), subst(&sig.ret, &s)))
    }

    /// The name of a method that differs only by its `!` or `?`.
    pub(super) fn marked_method(&self, ty: &Ty, name: &str) -> Option<String> {
        let other = match (ty, name) {
            (Ty::Str | Ty::Bin | Ty::Arr(_) | Ty::Map(..), "length" | "size") | (Ty::Str, "count") => "len",
            (Ty::Str, "chars") => "to_seq",
            _ => "",
        };
        if !other.is_empty() {
            return Some(other.into());
        }
        for m in [format!("{name}!"), format!("{name}?")] {
            let own = ty.head().and_then(|h| self.methods.get(&(h, m.clone())));
            if own.is_some_and(|f| self.reach_fn(*f, Span::default()).is_ok()) || self.has_native_method(ty, &m) {
                return Some(m);
            }
        }
        None
    }
}

/// Whether `e` only references local slot `allowed` (i.e. `self`) and no other locals or parameters.
fn expr_uses_only_slot(e: &E, allowed: u32) -> bool {
    fn walk(e: &mut E, allowed: u32, ok: &mut bool) {
        if !*ok {
            return;
        }
        if let E::Closure(_, captures) = e {
            if captures.iter().any(|c| c.from != allowed) {
                *ok = false;
            }
            return;
        }
        crate::inline::places(e, &mut |p, _| {
            if p.slot != allowed {
                *ok = false;
            }
        });
        crate::inline::children(e, &mut |c| walk(c, allowed, ok));
    }
    let mut ok = true;
    walk(&mut e.clone(), allowed, &mut ok);
    ok
}

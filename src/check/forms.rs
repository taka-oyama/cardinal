//! `Sortable` and `Codable`, whose `impl` names another type to use in place of the value: the one
//! it is sorted by, or the one it is written down as.
//!
//! Without a type, `impl Codable for Player {}` goes by the fields, or by the variants of an enum.

use super::infer::subst;
use super::*;

/// An `impl` of one of the two, to be looked at again once all of them are known.
pub(super) struct NewForm {
    tid: u32,
    ty: Ty,
    span: Span,
}

/// A function that such an `impl` must have. It takes `$self`, or a value of another type.
struct Wanted {
    name: &'static str,
    takes: Option<Ty>,
    gives: Ty,
}

impl<'a> Checker<'a> {
    /// Checks `impl Sortable<..> for ..` and `impl Codable<..> for ..`. `form` is the type between
    /// the `<` and the `>`.
    pub(super) fn declare_form(
        &mut self,
        tid: u32,
        (ty, params): (&Ty, Vec<u32>),
        form: Option<&TypeExpr>,
        target: &TypeExpr,
        fns: &'a [ast::Fn],
        scope: &Scope,
    ) -> R<()> {
        let sorts = tid == SORTABLE;
        let trait_name = self.traits[tid as usize].name.clone();
        let head = ty.head().expect("an `impl` is for a type with a head");
        if sorts && !matches!(head, Head::Adt(_) | Head::Map) {
            return err(target.span, format!("`{}` has an order already", target.name));
        }
        if !sorts && !matches!(head, Head::Adt(_)) {
            return err(target.span, format!("`{}` is `Codable` already", target.name));
        }
        if !sorts && matches!(head, Head::Adt(id) if id <= SEQ) {
            return err(target.span, "only structs and enums can implement `Codable`");
        }
        if self.impls.contains_key(&(tid, head)) {
            return err(
                target.span,
                format!("`{}` already implements `{trait_name}`", target.name),
            );
        }
        let Some(form) = form else {
            if sorts || !fns.is_empty() {
                return Err(self.no_form(tid, ty, target, fns, scope));
            }
            self.can_show_fields(ty, target.span)?;
            self.add_form(tid, ty, params, None, target.span);
            return Ok(());
        };

        let form_ty = self.lower(form, scope)?;
        self.type_needs.push((form_ty.clone(), Bound::Trait(tid), form.span));
        let first = Wanted {
            name: if sorts { "order" } else { "encode" },
            takes: None,
            gives: form_ty.clone(),
        };
        let mut wanted = vec![first];
        if !sorts {
            wanted.push(Wanted {
                name: "decode",
                takes: Some(form_ty.clone()),
                gives: builtins::result(ty.clone(), Ty::Str),
            });
        }
        let fids = self.form_fns(&trait_name, &wanted, (head, &params), target, fns, scope)?;
        self.impl_fns.insert((tid, head), fids);
        self.add_form(tid, ty, params, Some(form_ty), form.span);
        Ok(())
    }

    fn add_form(&mut self, tid: u32, ty: &Ty, arg_params: Vec<u32>, form: Option<Ty>, span: Span) {
        let head = ty.head().expect("an `impl` is for a type with a head");
        self.impls.insert((tid, head), Impl { arg_params, form });
        let ty = ty.clone();
        self.new_forms.push(NewForm { tid, ty, span });
    }

    /// The functions of the `impl`, in the order in which they are wanted. They can be called like
    /// other methods.
    fn form_fns(
        &mut self,
        trait_name: &str,
        wanted: &[Wanted],
        (head, params): (Head, &[u32]),
        target: &TypeExpr,
        fns: &'a [ast::Fn],
        scope: &Scope,
    ) -> R<Vec<u32>> {
        let mut fids = vec![None; wanted.len()];
        for f in fns {
            let name = &f.name.name;
            let Some(i) = wanted.iter().position(|w| w.name == name) else {
                let names: Vec<String> = wanted.iter().map(|w| format!("`{}`", w.name)).collect();
                return Err(
                    Diag::new(f.name.span, format!("`{trait_name}` has no function `{name}`"))
                        .help(format!("it has {}", names.join(" and "))),
                );
            };
            let want = &wanted[i];
            let (sig, scope) = self.sig(f, params, scope)?;
            let plain = sig.params.len() == sig.outer && sig.inputs.iter().all(|(m, _)| !m.by_ref);
            let takes = match (&want.takes, &sig.inputs[..]) {
                (None, [_]) => sig.has_self,
                (Some(want), [(_, t)]) => !sig.has_self && t == want,
                _ => false,
            };
            if !plain || !takes || sig.ret != want.gives {
                return Err(
                    Diag::new(f.name.span, format!("`{name}` does not match `{trait_name}`"))
                        .help(format!("it must be `{}`", self.show_wanted(want))),
                );
            }
            let key = (head, name.clone());
            let is_variant = matches!(head, Head::Adt(id) if self.variant_named(id, name).is_some());
            if self.methods.contains_key(&key) || is_variant && !sig.has_self {
                return err(f.name.span, format!("`{name}` already exists on `{}`", target.name));
            }
            let fid = self.add_fn(sig, f, scope);
            self.methods.insert(key, fid);
            fids[i] = Some(fid);
        }
        let found = fids.iter().zip(wanted).map(|(fid, want)| {
            fid.ok_or_else(|| {
                Diag::new(target.span, format!("this `impl` is missing `{}`", want.name))
                    .help(format!("add `{}`", self.show_wanted(want)))
            })
        });
        found.collect()
    }

    fn show_wanted(&self, w: &Wanted) -> String {
        let takes = match &w.takes {
            Some(t) => format!("$value: {}", self.show(t)),
            None => "$self".into(),
        };
        format!("fn {}({takes}) -> {}", w.name, self.show(&w.gives))
    }

    /// The error for an `impl` that does not name the other type. It takes a guess from what the
    /// function gives.
    fn no_form(&mut self, tid: u32, ty: &Ty, target: &TypeExpr, fns: &[ast::Fn], scope: &Scope) -> Diag {
        let (name, what, usual) = match tid {
            SORTABLE => ("order", "sorted by", "i64"),
            _ => ("encode", "written as", "str"),
        };
        let gives = fns.iter().find(|f| f.name.name == name).and_then(|f| f.ret.as_ref());
        let form = match gives.map(|t| self.lower(t, scope)) {
            Some(Ok(t)) => self.show(&t),
            _ => usual.into(),
        };
        let (shown, trait_name) = (self.show(ty), &self.traits[tid as usize].name);
        let span = fns.first().map_or(target.span, |f| f.name.span);
        Diag::new(span, format!("this `impl` does not say what `{shown}` is {what}"))
            .help(format!("write `impl {trait_name}<{form}> for {shown}`"))
    }

    /// Only the module of a type may decide to show its private fields.
    fn can_show_fields(&self, ty: &Ty, span: Span) -> R<()> {
        let Ty::Adt(id, _) = ty else { return Ok(()) };
        let adt = &self.adts[*id as usize];
        if adt.private.is_empty() || self.is_inside(&adt.module) {
            return Ok(());
        }
        let place = adt.module.trim_end_matches('.');
        let msg = format!("`{}` has private fields, which this would show", self.show(ty));
        Err(Diag::new(span, msg).help(match self.is_built_in(&adt.module) {
            true => format!("say what to write, as in `impl Codable<i64> for {}`", adt.shown),
            false => format!("write this `impl` in the module `{place}`"),
        }))
    }

    /// Checks what every `impl` of the two builds on.
    pub(super) fn check_forms(&mut self) -> R<()> {
        for NewForm { tid, ty, span } in std::mem::take(&mut self.new_forms) {
            if self.form(tid, &ty).is_none() {
                self.check_contents(&ty, span)?;
            } else if self.needs_itself(tid, &ty, &mut vec![]) {
                let (ty, what) = (self.show(&ty), if tid == SORTABLE { "sorts" } else { "writes" });
                let how = if tid == SORTABLE { "by" } else { "as" };
                return err(span, format!("this {what} `{ty}` {how} itself, over and over"));
            }
        }
        Ok(())
    }

    /// The type that stands in for this one in `Sortable` or `Codable`, if its `impl` names one.
    pub(super) fn form(&self, tid: u32, t: &Ty) -> Option<Ty> {
        let imp = self.impls.get(&(tid, t.head()?))?;
        let args = imp.arg_params.iter().copied().zip(infer::type_args(t));
        Some(subst(imp.form.as_ref()?, &args.collect()))
    }

    /// Whether the form of a type always holds the type again, or ever larger ones.
    fn needs_itself(&self, tid: u32, t: &Ty, path: &mut Vec<Ty>) -> bool {
        if let Ty::Tuple(parts) = t {
            return parts.iter().any(|t| self.needs_itself(tid, t, path));
        }
        let Some(form) = self.form(tid, t) else { return false };
        if path.contains(t) || path.len() > 200 {
            return true;
        }
        path.push(t.clone());
        let found = self.needs_itself(tid, &form, path);
        path.pop();
        found
    }
}

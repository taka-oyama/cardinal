//! `Ord<..>` and `Codec<..>`, which name another type to use in place of the value: the one it is
//! sorted by, or the one it is written down as.
//!
//! Without a type, `Codec` goes by the fields, or by the variants of an enum.

use super::infer::subst;
use super::*;

/// A type with one of the two, to be looked at again once all of them are known.
pub(super) struct NewForm {
    tid: u32,
    ty: Ty,
    span: Span,
}

/// A function that such a type must have. It takes `$self`, a value of another type, or both.
pub(super) struct Wanted {
    pub name: &'static str,
    pub has_self: bool,
    pub takes: Option<Ty>,
    pub gives: Ty,
}

impl<'a> Checker<'a> {
    /// Checks `impl Ord<..>` and `impl Codec<..>`.
    pub(super) fn declare_form(&mut self, tid: u32, owner: &Owner, trait_: &ast::TraitName, fns: &Fns<'a>) -> R<()> {
        let Owner { name, ty, head, .. } = owner;
        let (head, span) = (*head, trait_.name.span);
        let sorts = tid == ORD;
        let trait_name = &trait_.name.name;
        if sorts && head == Head::Secret {
            return err(span, "`secret` cannot be ordered");
        }
        if sorts && !matches!(head, Head::Adt(_) | Head::Map) {
            return err(span, format!("`{name}` has an order already"));
        }
        if sorts && matches!(head, Head::Adt(SEQ | TASK | ONCE)) {
            return err(span, "only structs and enums can implement `Ord`");
        }
        if !sorts && (!matches!(head, Head::Adt(_)) || head == Head::Adt(JSON_VALUE)) {
            return err(span, format!("`{name}` is `Codec` already"));
        }
        if !sorts && matches!(head, Head::Adt(id) if id <= RANGE || id == TASK || id == ONCE) {
            return err(span, "only structs and enums can implement `Codec`");
        }
        if self.impls.contains_key(&(tid, head)) {
            return err(span, format!("`{name}` already implements `{trait_name}`"));
        }
        let Some(form) = &trait_.form else {
            if sorts || self.trait_methods(tid).iter().any(|n| fns.contains_key(n)) {
                return Err(self.no_form(tid, owner, trait_, fns));
            }
            self.can_show_fields(ty, span)?;
            self.add_form(tid, owner, trait_, None);
            return Ok(());
        };

        let form_ty = self.lower(form, owner.scope)?;
        self.type_needs.push((form_ty.clone(), Bound::Trait(tid), form.span));
        let first = Wanted {
            name: if sorts { "order" } else { "encode" },
            has_self: true,
            takes: None,
            gives: form_ty.clone(),
        };
        let mut wanted = vec![first];
        if !sorts {
            wanted.push(Wanted {
                name: "decode",
                has_self: false,
                takes: Some(form_ty.clone()),
                gives: builtins::result(ty.clone(), Ty::Str),
            });
        }
        let fids = self.form_fns(tid, &wanted, owner, trait_, fns)?;
        self.impl_fns.insert((tid, head), fids);
        self.add_form(tid, owner, trait_, Some(form_ty));
        Ok(())
    }

    fn add_form(&mut self, tid: u32, owner: &Owner, trait_: &ast::TraitName, form: Option<Ty>) {
        let new = Impl {
            arg_params: owner.arg_params.clone(),
            form,
            inside: owner.inside,
        };
        self.impls.insert((tid, owner.head), new);
        let span = trait_.form.as_ref().map_or(trait_.name.span, |f| f.span);
        let ty = owner.ty.clone();
        self.new_forms.push(NewForm { tid, ty, span });
    }

    /// The functions of the trait, in the order in which they are wanted. They can be called like other
    /// methods.
    pub(super) fn form_fns(
        &mut self,
        tid: u32,
        wanted: &[Wanted],
        owner: &Owner,
        trait_: &ast::TraitName,
        fns: &Fns<'a>,
    ) -> R<Vec<u32>> {
        let trait_name = &trait_.name.name;
        let mut fids = Vec::new();
        for want in wanted {
            let name = want.name;
            let Some(&(fid, f)) = fns.get(name) else {
                let msg = format!("`{}` is missing method `{name}` of `{trait_name}`", owner.name);
                return Err(Diag::new(trait_.name.span, msg).help(format!("add `{}`", self.show_wanted(want))));
            };
            let sig = &self.fns[fid as usize];
            let plain = sig.params.len() == sig.outer && sig.inputs.iter().all(|(m, _)| !m.by_ref);
            let after_self = &sig.inputs[usize::from(sig.has_self)..];
            let takes = sig.has_self == want.has_self && after_self.iter().map(|(_, t)| t).eq(&want.takes);
            if !plain || !takes || sig.ret != want.gives {
                let mut help = format!("it must be `{}`", self.show_wanted(want));
                if self.serves[&fid].len() > 1 {
                    let (type_, form) = (owner.name, trait_);
                    help += &format!("; `extend {type_} impl {form}` can have a version of its own");
                }
                return Err(Diag::new(f.name.span, format!("`{name}` does not match `{trait_name}`")).help(help));
            }
            if !owner.inside {
                self.added_methods.insert((owner.head, name.into()), (tid, fid));
            }
            fids.push(fid);
        }
        Ok(fids)
    }

    pub(super) fn show_wanted(&self, w: &Wanted) -> String {
        let takes = match &w.takes {
            Some(t) if w.has_self => format!("$self, $other: {}", self.show(t)),
            Some(t) => format!("$value: {}", self.show(t)),
            None => "$self".into(),
        };
        format!("pub fn {}({takes}): {}", w.name, self.show(&w.gives))
    }

    /// The error for a trait that does not name the other type. It takes a guess from what the function
    /// gives.
    fn no_form(&mut self, tid: u32, owner: &Owner, trait_: &ast::TraitName, fns: &Fns<'a>) -> Diag {
        let (name, what, usual) = match tid {
            ORD => ("order", "sorted by", "int"),
            _ => ("encode", "written as", "str"),
        };
        let form = match fns.get(name) {
            Some((fid, _)) => self.show(&self.fns[*fid as usize].ret),
            None => usual.into(),
        };
        let (shown, trait_name) = (self.show(&owner.ty), &trait_.name.name);
        Diag::new(trait_.name.span, format!("this does not say what `{shown}` is {what}"))
            .help(format!("write `impl {trait_name}<{form}>`"))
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
            true => format!(
                "say what to write, as in `extend {} impl Codec<int> {{ .. }}`",
                adt.shown
            ),
            false => format!("write this in the module `{place}`"),
        }))
    }

    /// Checks what every type with one of the two builds on.
    pub(super) fn check_forms(&mut self) -> R<()> {
        for NewForm { tid, ty, span } in std::mem::take(&mut self.new_forms) {
            if self.form(tid, &ty).is_none() {
                self.check_contents(&ty, span)?;
            } else if self.needs_itself(tid, &ty, &mut vec![]) {
                let (ty, what) = (self.show(&ty), if tid == ORD { "sorts" } else { "writes" });
                let how = if tid == ORD { "by" } else { "as" };
                return err(span, format!("this {what} `{ty}` {how} itself, over and over"));
            }
        }
        Ok(())
    }

    /// The type that stands in for this one in `Ord` or `Codec`, if it names one.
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

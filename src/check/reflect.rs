//! `Type.of`, which tells a program about a struct or an enum, and the methods of what it gives.

use super::infer::{VarKind, subst};
use super::*;
use crate::ir::{Builtin as B, Expr as E, TypeInfo};

/// A call of `Type.of`, whose type is looked at once it is known.
pub(super) struct Reflected {
    place: u32,
    ty: Ty,
    /// Whether it has a value that can tell the type as well.
    has_value: bool,
    span: Span,
}

/// A method of what `Type.of` gives.
pub(super) struct TypeMethod {
    pub builtin: B,
    /// The arguments after the value itself.
    pub args: Vec<Ty>,
    /// Whether it gets the module that calls it as well, for private fields.
    pub needs_module: bool,
    pub ret: Ty,
}

impl<'a> Checker<'a> {
    /// `Type.of<T>()` and `Type.of($value)`.
    pub(super) fn type_of(
        &mut self,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        const USE: &str = "write `Type.of<User>()` or `Type.of($user)`";
        if name.name != "of" {
            return Err(Diag::new(name.span, format!("`Type` has no function `{}`", name.name)).help(USE));
        }
        self.not_in_const(span)?;
        body::no_names("Type.of", args)?;
        let (value, ty) = match (targs, args) {
            ([t], []) => (E::Unit, self.lower_here(t)?),
            ([], [a]) if a.by_ref => return err(a.expr.span, "`of` takes its argument by value"),
            ([], [a]) => self.expr(&a.expr, &body::Want::Any)?,
            _ => return Err(Diag::new(span, "`Type.of` takes a type or a value").help(USE)),
        };
        let place = self.types.len() as u32;
        self.types.push(TypeInfo::OfValue);
        let has_value = !args.is_empty();
        self.cx.reflected.push(Reflected {
            place,
            ty,
            has_value,
            span: args.first().map_or(span, |a| a.expr.span),
        });
        let e = E::Builtin(B::TypeOf(place), vec![value], span);
        Ok((e, Ty::Adt(TYPE, [].into())))
    }

    /// Says what the calls of `Type.of` in this function are about.
    pub(super) fn finish_types(&mut self) -> R<()> {
        for r in std::mem::take(&mut self.cx.reflected) {
            let ty = self.apply(&r.ty);
            self.types[r.place as usize] = match &ty {
                t if let Some(p) = infer::a_param(t) => {
                    if matches!(t, Ty::Param(_)) && r.has_value {
                        TypeInfo::OfValue
                    } else {
                        let name = &self.params[p as usize].name;
                        let msg = format!("only the caller knows `{name}`");
                        return Err(Diag::new(r.span, msg).help(format!(
                            "pass a value of it: `Type.of($value)`, not `Type.of<{name}>()`"
                        )));
                    }
                }
                Ty::Adt(id, args) => self.adt_info(*id, args),
                Ty::Arr(_) => TypeInfo::Plain("arr".into()),
                Ty::Map(..) => TypeInfo::Plain("map".into()),
                Ty::Tuple(_) => TypeInfo::Plain("tuple".into()),
                Ty::Fn(..) => TypeInfo::Plain("fn".into()),
                t => TypeInfo::Plain(self.show(t)),
            };
        }
        Ok(())
    }

    /// The types in a struct or an enum with these type arguments.
    fn adt_info(&self, id: u32, args: &[Ty]) -> TypeInfo {
        let adt = &self.adts[id as usize];
        let s: Subst = adt.params.iter().copied().zip(args.iter().cloned()).collect();
        let with_name = |t: &Ty| {
            let t = subst(t, &s);
            let name = self.show(&t);
            (t, name)
        };
        TypeInfo::Adt(
            id,
            match &adt.kind {
                AdtKind::Struct(fields) => vec![fields.iter().map(|(_, t)| with_name(t)).collect()],
                AdtKind::Enum(variants) => variants
                    .iter()
                    .map(|(_, ts)| ts.iter().map(with_name).collect())
                    .collect(),
            },
        )
    }

    /// Adds every struct and enum to the types, if a value may have to tell which one it is. Gives
    /// the place of the first one.
    pub(super) fn add_all_types(&mut self) -> u32 {
        let first = self.types.len() as u32;
        if self.types.iter().any(|t| matches!(t, TypeInfo::OfValue)) {
            for id in 0..self.adts.len() as u32 {
                let args: Vec<Ty> = self.adts[id as usize].params.iter().map(|p| Ty::Param(*p)).collect();
                let info = self.adt_info(id, &args);
                self.types.push(info);
            }
        }
        first
    }

    /// The built-in methods of `Type`, `Type.Field` and `Type.Variant`.
    pub(super) fn type_method(
        &mut self,
        id: u32,
        name: &ast::Ident,
        targs: &[TypeExpr],
        span: Span,
    ) -> R<Option<TypeMethod>> {
        let example = match (id, name.name.as_str()) {
            (TYPE, "variant_of") => {
                if !targs.is_empty() {
                    return err(name.span, "`variant_of` takes no type arguments");
                }
                return Ok(Some(TypeMethod {
                    builtin: B::VariantOf,
                    args: vec![self.fresh(VarKind::Any, span)],
                    needs_module: false,
                    ret: builtins::option(Ty::Adt(VARIANT, [].into())),
                }));
            }
            (FIELD, "get") => "get<i64>($user)",
            (_, "attribute") => "attribute<Label>()",
            (_, "attributes") => "attributes<Label>()",
            _ => return Ok(None),
        };
        let [t] = targs else {
            return Err(Diag::new(
                name.span,
                format!("`{}` needs to know the type of what it gives", name.name),
            )
            .help(format!("write it out, as in `.{example}`")));
        };
        let (at, t) = (t.span, self.lower_here(t)?);
        if let Some(p) = infer::a_param(&t) {
            let p = &self.params[p as usize].name;
            return err(
                at,
                format!("this has to be known here, and only the caller knows `{p}`"),
            );
        }
        if name.name == "get" {
            let known = self.asked.iter().position(|a| *a == t);
            let asked = known.unwrap_or(self.asked.len()) as u32;
            if known.is_none() {
                self.asked.push(t.clone());
            }
            return Ok(Some(TypeMethod {
                builtin: B::FieldGet(asked),
                args: vec![self.fresh(VarKind::Any, span)],
                needs_module: true,
                ret: builtins::option(t),
            }));
        }
        let Ty::Adt(adt, args) = &t else {
            return err(
                at,
                format!("an attribute is a struct or an enum, not `{}`", self.show(&t)),
            );
        };
        let adt = *adt;
        if adt <= RANGE {
            return err(
                at,
                format!("an attribute is a struct or an enum, not `{}`", self.show(&t)),
            );
        }
        if !args.is_empty() {
            return err(
                at,
                format!("`{}` has type arguments, so it cannot be an attribute", self.show(&t)),
            );
        }
        let (builtin, ret) = match name.name.as_str() {
            "attribute" => (B::Attribute(adt), builtins::option(t)),
            _ => (B::Attributes(adt), Ty::Arr(t.into())),
        };
        Ok(Some(TypeMethod {
            builtin,
            args: vec![],
            needs_module: false,
            ret,
        }))
    }
}

//! `Type.of`, which tells a program about a struct or an enum, and the methods of what it gives.

use super::infer::{VarKind, subst};
use super::*;
use crate::ir::{Builtin as B, Expr as E, TypeInfo, TypeKindInfo};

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
            if matches!(ty, Ty::Any(_)) && r.has_value {
                self.types[r.place as usize] = TypeInfo::OfValue;
                continue;
            }
            if let Some(p) = infer::a_param(&ty) {
                if matches!(ty, Ty::Param(_)) && r.has_value {
                    self.types[r.place as usize] = TypeInfo::OfValue;
                    continue;
                }
                let name = &self.params[p as usize].name;
                let msg = format!("only the caller knows `{name}`");
                return Err(Diag::new(r.span, msg).help(format!(
                    "pass a value of it: `Type.of($value)`, not `Type.of<{name}>()`"
                )));
            }
            self.fill_type_info(r.place, &ty, 0);
        }
        Ok(())
    }

    /// Registers `ty` in `self.types`, reusing an existing slot for identical types (breaking
    /// cycles in recursive structs and enums).
    fn register_type(&mut self, ty: &Ty, depth: u32) -> u32 {
        if let Some(&place) = self.type_places.get(ty) {
            return place;
        }
        let place = self.types.len() as u32;
        if depth > 32 {
            // Guards against non-regular polymorphic recursion such as `enum N<T> { more(N<arr<T>>) }`.
            self.types.push(TypeInfo::Plain {
                name: self.show(ty),
                args: vec![],
                kind: TypeKindInfo::Primitive,
            });
            return place;
        }
        self.types.push(TypeInfo::OfValue);
        self.type_places.insert(ty.clone(), place);
        self.fill_type_info(place, ty, depth);
        place
    }

    /// Populates `self.types[place]` for `ty`, registering any nested argument and field types.
    fn fill_type_info(&mut self, place: u32, ty: &Ty, depth: u32) {
        self.type_places.entry(ty.clone()).or_insert(place);
        let info = match ty {
            Ty::Adt(id, args) => {
                let id = *id;
                let arg_places = args.iter().map(|a| self.register_type(a, depth + 1)).collect();
                let fields = self.adt_fields(id, args, depth + 1);
                TypeInfo::Adt {
                    id,
                    args: arg_places,
                    fields,
                }
            }
            Ty::Arr(e) => {
                let elem = self.register_type(e, depth + 1);
                TypeInfo::Plain {
                    name: "arr".into(),
                    args: vec![elem],
                    kind: TypeKindInfo::Arr(elem),
                }
            }
            Ty::Map(k, v) => {
                let kp = self.register_type(k, depth + 1);
                let vp = self.register_type(v, depth + 1);
                TypeInfo::Plain {
                    name: "map".into(),
                    args: vec![kp, vp],
                    kind: TypeKindInfo::Map(kp, vp),
                }
            }
            Ty::Tuple(parts) => {
                let ps: Vec<u32> = parts.iter().map(|p| self.register_type(p, depth + 1)).collect();
                TypeInfo::Plain {
                    name: "tuple".into(),
                    args: ps.clone(),
                    kind: TypeKindInfo::Tuple(ps),
                }
            }
            Ty::Fn(params, ret) => {
                let ps = params.iter().map(|(_, t)| self.register_type(t, depth + 1)).collect();
                let r = self.register_type(ret, depth + 1);
                TypeInfo::Plain {
                    name: "fn".into(),
                    args: vec![],
                    kind: TypeKindInfo::Fn { params: ps, ret: r },
                }
            }
            Ty::Any(_) => TypeInfo::Plain {
                name: self.show(ty),
                args: vec![],
                kind: TypeKindInfo::Trait,
            },
            t => TypeInfo::Plain {
                name: self.show(t),
                args: vec![],
                kind: TypeKindInfo::Primitive,
            },
        };
        self.types[place as usize] = info;
    }

    /// The substituted field types, display names, and registered type places for a struct or enum.
    fn adt_fields(&mut self, id: u32, args: &[Ty], depth: u32) -> Vec<Vec<(Ty, String, u32)>> {
        let adt = &self.adts[id as usize];
        let s: Subst = adt.params.iter().copied().zip(args.iter().cloned()).collect();
        let raw: Vec<Vec<Ty>> = match &adt.kind {
            AdtKind::Struct(fields) => vec![fields.iter().map(|(_, t)| subst(t, &s)).collect()],
            AdtKind::Enum(variants) => variants
                .iter()
                .map(|(_, ts)| ts.iter().map(|t| subst(t, &s)).collect())
                .collect(),
        };
        raw.into_iter()
            .map(|variant| {
                variant
                    .into_iter()
                    .map(|t| {
                        let name = self.show(&t);
                        let place = self.register_type(&t, depth);
                        (t, name, place)
                    })
                    .collect()
            })
            .collect()
    }

    /// Adds every struct and enum to the types, if a value may have to tell which one it is. Gives
    /// the place of the first one.
    pub(super) fn add_all_types(&mut self) -> u32 {
        let first = self.types.len() as u32;
        if self.types.iter().any(|t| matches!(t, TypeInfo::OfValue)) {
            let count = self.adts.len();
            // Keep `[first .. first + count)` contiguous for `first_adt_type + id` lookup.
            self.types.resize_with(self.types.len() + count, || TypeInfo::OfValue);
            let mut entries = Vec::with_capacity(count);
            for id in 0..count as u32 {
                let args: Vec<Ty> = self.adts[id as usize].params.iter().map(|p| Ty::Param(*p)).collect();
                let ty = Ty::Adt(id, args.clone().into());
                let place = first + id;
                self.type_places.entry(ty.clone()).or_insert(place);
                entries.push((place, ty));
            }
            for (place, ty) in entries {
                self.fill_type_info(place, &ty, 0);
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
            (TYPE, "args") => {
                if !targs.is_empty() {
                    return err(name.span, "`args` takes no type arguments");
                }
                return Ok(Some(TypeMethod {
                    builtin: B::TypeArgs,
                    args: vec![],
                    needs_module: false,
                    ret: Ty::Arr(Ty::Adt(TYPE, [].into()).into()),
                }));
            }
            (TYPE, "kind") => {
                if !targs.is_empty() {
                    return err(name.span, "`kind` takes no type arguments");
                }
                return Ok(Some(TypeMethod {
                    builtin: B::TypeKind,
                    args: vec![],
                    needs_module: false,
                    ret: Ty::Adt(TYPE_KIND, [].into()),
                }));
            }
            (FIELD, "type") => {
                if !targs.is_empty() {
                    return err(name.span, "`type` takes no type arguments");
                }
                return Ok(Some(TypeMethod {
                    builtin: B::FieldType,
                    args: vec![],
                    needs_module: false,
                    ret: Ty::Adt(TYPE, [].into()),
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

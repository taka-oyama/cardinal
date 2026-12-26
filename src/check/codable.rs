//! `Codable`, which says how a struct or an enum is written down, and `Json`, which uses it.
//!
//! `impl Codable for Player {}` goes by the fields, or by the variants of an enum. With a type, as
//! in `impl Codable<str> for Color`, the value is turned into that type and back by two functions.

use super::infer::subst;
use super::*;
use crate::ir::{Builtin as B, Expr as E, Shape};

/// How a type that implements `Codable` is written down.
#[derive(Clone)]
pub(super) enum Codec {
    Fields,
    /// As another type, in which the type parameters of the `impl` can occur.
    As {
        ty: Ty,
        params: Vec<u32>,
        decode: u32,
    },
}

/// An `impl` of `Codable`, to be looked at again once all of them are known.
pub(super) struct NewCodable {
    id: u32,
    params: Vec<u32>,
    span: Span,
}

const CODABLE_BOUND: Bound = Bound::Trait(CODABLE);

impl<'a> Checker<'a> {
    /// Checks `impl Codable for ..`. `form` is the type it is written as, if there is one.
    pub(super) fn declare_codable(
        &mut self,
        (ty, params): (&Ty, Vec<u32>),
        form: Option<&TypeExpr>,
        target: &TypeExpr,
        fns: &'a [ast::Fn],
        scope: &Scope,
    ) -> R<()> {
        let &Ty::Adt(id, _) = ty else {
            return err(target.span, format!("`{}` is `Codable` already", target.name));
        };
        if id <= SEQ {
            return err(target.span, "only structs and enums can implement `Codable`");
        }
        let key = (CODABLE, Head::Adt(id));
        let shown = self.show(ty);
        if self.impls.contains_key(&key) {
            return err(target.span, format!("`{}` already implements `Codable`", target.name));
        }
        let Some(form) = form else {
            if let Some(f) = fns.first() {
                let form = match (&f.ret, f.name.name.as_str()) {
                    (Some(t), "encode") => self.lower(t, scope).map_or("str".into(), |t| self.show(&t)),
                    _ => "str".into(),
                };
                return Err(Diag::new(
                    f.name.span,
                    format!("this `impl` does not say what `{shown}` is written as"),
                )
                .help(format!("write `impl Codable<{form}> for {shown}`")));
            }
            let adt = &self.adts[id as usize];
            if !adt.private.is_empty() && !self.is_inside(&adt.module) {
                let place = adt.module.trim_end_matches('.');
                return Err(Diag::new(
                    target.span,
                    format!("`{shown}` has private fields, which this would show"),
                )
                .help(format!("write this `impl` in the module `{place}`")));
            }
            self.codecs.insert(id, Codec::Fields);
            let new = Impl {
                arg_params: params.clone(),
            };
            self.impls.insert(key, new);
            let span = target.span;
            self.new_codables.push(NewCodable { id, params, span });
            return Ok(());
        };

        let form_ty = self.lower(form, scope)?;
        self.type_needs.push((form_ty.clone(), CODABLE_BOUND, form.span));
        let form_name = self.show(&form_ty);
        let result = builtins::result(ty.clone(), Ty::Str);
        let wanted = [
            ("encode", format!("fn encode($self) -> {form_name}")),
            (
                "decode",
                format!("fn decode($value: {form_name}) -> {}", self.show(&result)),
            ),
        ];
        let mut fids = [None; 2];
        for f in fns {
            let name = &f.name.name;
            let Some(i) = wanted.iter().position(|(n, _)| n == name) else {
                return Err(Diag::new(f.name.span, format!("`Codable` has no function `{name}`"))
                    .help("it has `encode` and `decode`"));
            };
            let (sig, scope) = self.sig(f, &params, scope)?;
            let plain = sig.params.len() == sig.outer && sig.inputs.iter().all(|(m, _)| !m.by_ref);
            let fits = match i {
                0 => sig.has_self && sig.inputs.len() == 1 && sig.ret == form_ty,
                _ => !sig.has_self && matches!(&sig.inputs[..], [(_, t)] if *t == form_ty) && sig.ret == result,
            };
            if !plain || !fits {
                return Err(Diag::new(f.name.span, format!("`{name}` does not match `Codable`"))
                    .help(format!("it must be `{}`", wanted[i].1)));
            }
            // They can be called like other methods.
            let key = (Head::Adt(id), name.clone());
            if self.methods.contains_key(&key) || i == 1 && self.variant_named(id, name).is_some() {
                return err(f.name.span, format!("`{name}` already exists on `{}`", target.name));
            }
            let fid = self.add_fn(sig, f, scope);
            self.methods.insert(key, fid);
            fids[i] = Some(fid);
        }
        let missing = |i: usize| {
            Diag::new(target.span, format!("this `impl` is missing `{}`", wanted[i].0))
                .help(format!("add `{}`", wanted[i].1))
        };
        let encode = fids[0].ok_or_else(|| missing(0))?;
        let decode = fids[1].ok_or_else(|| missing(1))?;
        self.impl_fns.insert(key, vec![encode, decode]);
        let ty = form_ty;
        let codec = Codec::As {
            ty,
            params: params.clone(),
            decode,
        };
        self.codecs.insert(id, codec);
        self.impls.insert(
            key,
            Impl {
                arg_params: params.clone(),
            },
        );
        let span = form.span;
        self.new_codables.push(NewCodable { id, params, span });
        Ok(())
    }

    /// Checks what every `impl` of `Codable` builds on.
    pub(super) fn check_codables(&mut self) -> R<()> {
        for new in std::mem::take(&mut self.new_codables) {
            let args: Vec<Ty> = new.params.iter().map(|p| Ty::Param(*p)).collect();
            let ty = Ty::Adt(new.id, args.into());
            if let Codec::As { .. } = self.codecs[&new.id] {
                let mut form = self.form(&ty);
                for _ in 0..self.codecs.len() {
                    form = form.and_then(|t| self.form(&t));
                }
                if form.is_some() {
                    let msg = format!("this writes `{}` as itself, over and over", self.show(&ty));
                    return err(new.span, msg);
                }
                continue;
            }
            for (name, t) in self.contents(&ty) {
                if !self.supports(&t, CODABLE_BOUND) {
                    let what = match &self.adts[new.id as usize].kind {
                        AdtKind::Struct(_) => "field",
                        AdtKind::Enum(_) => "variant",
                    };
                    let (ty, shown) = (self.show(&ty), self.show(&t));
                    let msg = format!("`{ty}` cannot be `Codable`, as its {what} `{name}` holds `{shown}`");
                    let d = Diag::new(new.span, msg);
                    return Err(match self.codable_help(&t) {
                        Some(help) => d.help(help),
                        None => d,
                    });
                }
            }
        }
        Ok(())
    }

    /// The type that this one is written as, if it has functions for that.
    fn form(&self, t: &Ty) -> Option<Ty> {
        let Ty::Adt(id, args) = t else { return None };
        let Codec::As { ty, params, .. } = self.codecs.get(id)? else {
            return None;
        };
        Some(subst(ty, &params.iter().copied().zip(args.iter().cloned()).collect()))
    }

    /// The fields of a struct, or the values in the variants of an enum, with their types.
    fn contents(&self, t: &Ty) -> Vec<(String, Ty)> {
        let Ty::Adt(id, args) = t else { return vec![] };
        let adt = &self.adts[*id as usize];
        let s: Subst = adt.params.iter().copied().zip(args.iter().cloned()).collect();
        match &adt.kind {
            AdtKind::Struct(fields) => fields.iter().map(|(n, t)| (n.clone(), subst(t, &s))).collect(),
            AdtKind::Enum(variants) => {
                let values = variants.iter().flat_map(|(n, ts)| ts.iter().map(move |t| (n, t)));
                values.map(|(n, t)| (n.clone(), subst(t, &s))).collect()
            }
        }
    }

    /// Whether a type can be the key of a map that is written down, where keys are text.
    pub(super) fn is_text_key(&self, t: &Ty) -> bool {
        match t {
            Ty::Str | Ty::Char | Ty::Uuid | Ty::Bool | Ty::Int(_) => true,
            Ty::Adt(id, _) => match (self.codecs.get(id), &self.adts[*id as usize].kind) {
                (Some(Codec::Fields), AdtKind::Enum(v)) => v.iter().all(|(_, values)| values.is_empty()),
                (Some(Codec::As { .. }), _) => self.form(t).is_some_and(|t| self.is_text_key(&t)),
                _ => false,
            },
            _ => false,
        }
    }

    /// What to write so that a type, or the part of it that is not `Codable`, gets to be it.
    pub(super) fn codable_help(&self, t: &Ty) -> Option<String> {
        let missing = |t: &&Ty| !self.supports(t, CODABLE_BOUND);
        match t {
            Ty::Arr(e) => self.codable_help(e),
            Ty::Map(k, _) if !self.is_text_key(k) => Some(format!(
                "`{}` cannot be a key here; use `str`, `char`, `bool`, `uuid` or an integer",
                self.show(k)
            )),
            Ty::Map(_, v) => self.codable_help(v),
            Ty::Tuple(parts) => self.codable_help(parts.iter().find(missing)?),
            Ty::Param(p) => {
                let name = &self.params[*p as usize].name;
                Some(format!("add a bound: `<{name}: Codable>`"))
            }
            Ty::Adt(SEQ, _) => Some("collect the items with `to_arr()`".into()),
            Ty::Adt(id, args) => {
                if *id > SEQ && !self.codecs.contains_key(id) {
                    let adt = &self.adts[*id as usize];
                    let by = match adt.kind {
                        AdtKind::Struct(_) => "fields",
                        AdtKind::Enum(_) => "variants",
                    };
                    return Some(format!("write `impl Codable for {} {{}}` to go by its {by}", adt.shown));
                }
                self.codable_help(args.iter().find(missing)?)
            }
            _ => None,
        }
    }

    /// `Json.encode(..)` and `Json.decode<T>(..)`.
    pub(super) fn json(
        &mut self,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let decode = match name.name.as_str() {
            "encode" => false,
            "decode" => true,
            _ => {
                return Err(Diag::new(name.span, format!("`Json` has no function `{}`", name.name))
                    .help("it has `Json.encode($value)` and `Json.decode<T>($text)`"));
            }
        };
        self.arg_count(&name.name, 1, args.len(), span)?;
        if targs.len() > decode as usize {
            let takes = if decode {
                "one type argument"
            } else {
                "no type arguments"
            };
            return err(name.span, format!("`{}` takes {takes}", name.name));
        }
        let arg = &args[0];
        if arg.by_ref {
            return err(arg.expr.span, format!("`{}` takes its argument by value", name.name));
        }
        if !decode {
            let (v, t) = self.expr(&arg.expr, &body::Want::Any)?;
            self.need(&t, Need::Bound(CODABLE_BOUND), arg.expr.span);
            return Ok((E::Builtin(B::JsonEncode, vec![v], span), Ty::Str));
        }
        let t = match targs {
            [t] => self.lower_here(t)?,
            _ => self.fresh(infer::VarKind::Any, name.span),
        };
        let (text, _) = self.expr(&arg.expr, &body::Want::Ty(Ty::Str))?;
        let at = targs.first().map_or(name.span, |t| t.span);
        self.need(&t, Need::Bound(CODABLE_BOUND), at);
        // Its shape is filled in once all types are known.
        let shape = self.shapes.len() as u32;
        self.shapes.push(Shape::Unit);
        self.cx.decodes.push((shape, t.clone(), at));
        let e = E::Builtin(B::JsonDecode(shape), vec![text], span);
        Ok((e, builtins::result(t, Ty::Str)))
    }

    /// Works out what the calls of `Json.decode` in this function make.
    pub(super) fn finish_decodes(&mut self) -> R<()> {
        for (place, t, span) in std::mem::take(&mut self.cx.decodes) {
            let t = self.apply(&t);
            if let Some(p) = a_param(&t) {
                let name = &self.params[p as usize].name;
                let msg = format!("`Json.decode` has to know the type, and only the caller knows `{name}`");
                return Err(Diag::new(span, msg).help("decode where the type is known, and pass the value on"));
            }
            let shape = self.shape(&t, 0, span)?;
            self.shapes[place as usize] = self.shapes[shape as usize].clone();
        }
        Ok(())
    }

    fn shape(&mut self, t: &Ty, depth: u32, span: Span) -> R<u32> {
        if let Some((_, i)) = self.shape_ids.iter().find(|(other, _)| other == t) {
            return Ok(*i);
        }
        if depth > 200 {
            return err(span, "this type holds ever larger versions of itself");
        }
        let place = self.shapes.len() as u32;
        self.shapes.push(Shape::Unit);
        self.shape_ids.push((t.clone(), place));
        let mut of = |t: &Ty| self.shape(t, depth + 1, span);
        let shape = match t {
            Ty::Unit => Shape::Unit,
            Ty::Bool => Shape::Bool,
            Ty::Int(t) => Shape::Int(*t),
            Ty::F32 => Shape::F32,
            Ty::F64 => Shape::F64,
            Ty::Char => Shape::Char,
            Ty::Str => Shape::Str,
            Ty::Uuid => Shape::Uuid,
            Ty::Arr(e) => Shape::Arr(of(e)?),
            Ty::Map(k, v) => Shape::Map(of(k)?, of(v)?),
            Ty::Tuple(parts) => Shape::Tuple(parts.iter().map(of).collect::<R<_>>()?),
            Ty::Adt(OPTION, args) => Shape::Option(of(&args[0])?),
            Ty::Adt(id, _) => match self.form(t) {
                Some(form) => {
                    let Codec::As { decode, .. } = self.codecs[id] else {
                        unreachable!("it has a form")
                    };
                    Shape::As(self.shape(&form, depth + 1, span)?, decode)
                }
                None => {
                    let values = self.contents(t);
                    let values = values.iter().map(|(_, t)| self.shape(t, depth + 1, span));
                    let mut values = values.collect::<R<Vec<_>>>()?.into_iter();
                    match &self.adts[*id as usize].kind {
                        AdtKind::Struct(_) => Shape::Struct(*id, values.collect()),
                        AdtKind::Enum(variants) => {
                            let variants = variants.iter().map(|(_, ts)| values.by_ref().take(ts.len()).collect());
                            Shape::Enum(*id, variants.collect())
                        }
                    }
                }
            },
            _ => unreachable!("checked: `{t:?}` is `Codable`"),
        };
        self.shapes[place as usize] = shape;
        Ok(place)
    }
}

/// A type parameter in a type, if there is one.
fn a_param(t: &Ty) -> Option<u32> {
    match t {
        Ty::Param(p) => Some(*p),
        _ => infer::type_args(t).iter().find_map(a_param),
    }
}

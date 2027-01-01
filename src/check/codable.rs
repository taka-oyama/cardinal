//! What is `Codec`, which says how a struct or an enum is written down, and `Json`, which uses it.

use super::infer::subst;
use super::*;
use crate::ir::{Builtin as B, Expr as E, Shape};

const CODEC_BOUND: Bound = Bound::Trait(CODEC);
/// What to do about a type that cannot be a part of an address.
pub(super) const TEXT_TYPES: &str = "use `str`, a number, `uuid` or another type that is text";

impl<'a> Checker<'a> {
    /// Checks a type that is written down by its fields or variants.
    pub(super) fn check_contents(&self, ty: &Ty, span: Span) -> R<()> {
        let Ty::Adt(id, _) = ty else { return Ok(()) };
        let adt = &self.adts[*id as usize];
        let is_enum = matches!(adt.kind, AdtKind::Enum(_));
        for (i, (name, t)) in self.contents(ty).into_iter().enumerate() {
            if !is_enum && adt.keys[i].is_none() {
                continue;
            }
            if !self.supports(&t, CODEC_BOUND) {
                let what = if is_enum { "variant" } else { "field" };
                let (ty, shown) = (self.show(ty), self.show(&t));
                let msg = format!("`{ty}` cannot be `Codec`, as its {what} `{name}` holds `{shown}`");
                let d = Diag::new(span, msg);
                return Err(match self.codable_help(&t) {
                    Some(help) => d.help(help),
                    None => d,
                });
            }
        }
        Ok(())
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
        self.is_text_in(t, false, &mut vec![])
    }

    /// Whether a type can be a part of an address. Unlike a key, this can be a decimal number.
    pub(super) fn is_text(&self, t: &Ty) -> bool {
        self.is_text_in(t, true, &mut vec![])
    }

    fn is_text_in(&self, t: &Ty, float: bool, seen: &mut Vec<Ty>) -> bool {
        match t {
            Ty::Str | Ty::Char | Ty::Uuid | Ty::Dur | Ty::Instant | Ty::Path | Ty::Bool | Ty::Int(_) => true,
            Ty::F64 => float,
            Ty::Param(_) => float && self.is_num(t),
            Ty::Adt(id, _) => match (self.form(CODEC, t), &self.adts[*id as usize].kind) {
                (Some(form), _) => {
                    if seen.contains(t) || seen.len() > 200 {
                        return false;
                    }
                    seen.push(t.clone());
                    let ok = self.is_text_in(&form, float, seen);
                    seen.pop();
                    ok
                }
                (None, AdtKind::Enum(v)) => {
                    self.impls.contains_key(&(CODEC, Head::Adt(*id))) && v.iter().all(|(_, values)| values.is_empty())
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// What to write so that a type, or the part of it that is not `Codec`, gets to be it.
    pub(super) fn codable_help(&self, t: &Ty) -> Option<String> {
        let missing = |t: &&Ty| !self.supports(t, CODEC_BOUND);
        match t {
            Ty::Arr(e) => self.codable_help(e),
            Ty::Map(k, _) if !self.is_text_key(k) => Some(format!(
                "`{}` cannot be a key here; use `str`, `char`, `bool`, `uuid` or `int`",
                self.show(k)
            )),
            Ty::Map(_, v) => self.codable_help(v),
            Ty::Tuple(parts) => self.codable_help(parts.iter().find(missing)?),
            Ty::Param(p) => self.bound_help(*p, "Codec"),
            Ty::Adt(TASK, _) => Some("`wait()` gives its result".into()),
            Ty::Adt(SEQ, _) => Some("collect the items with `to_arr()`".into()),
            Ty::Adt(ONCE | LAZY, _) => None,
            Ty::Adt(id, args) => {
                if *id > RANGE && !self.impls.contains_key(&(CODEC, Head::Adt(*id))) {
                    let adt = &self.adts[*id as usize];
                    if self.is_built_in(&adt.module) {
                        let shown = &adt.shown;
                        return Some(format!(
                            "say what to write, as in `extend {shown} impl Codec<int> {{ .. }}`"
                        ));
                    }
                    let by = match adt.kind {
                        AdtKind::Struct(_) => "fields",
                        AdtKind::Enum(_) if adt.backing.is_some() => "values",
                        AdtKind::Enum(_) => "variants",
                    };
                    return Some(format!("write {} to go by its {by}", self.impl_for(*id, "Codec", "")));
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
        self.note_native(Home::Type(Head::Adt(JSON)), &name.name, name.span);
        self.arg_count(&name.name, 1, args, span)?;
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
            self.need(&t, Need::Bound(CODEC_BOUND), arg.expr.span);
            return Ok((E::Builtin(B::JsonEncode, vec![v], span), Ty::Str));
        }
        let t = match targs {
            [t] => self.lower_here(t)?,
            _ => self.fresh(infer::VarKind::Any, name.span),
        };
        let (text, _) = self.expr(&arg.expr, &body::Want::Ty(Ty::Str))?;
        let at = targs.first().map_or(name.span, |t| t.span);
        self.need(&t, Need::Bound(CODEC_BOUND), at);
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
            if infer::a_param(&t).is_some() {
                self.open_decodes.insert(place, (t, span));
                continue;
            }
            let shape = self.shape(&t, 0, span)?;
            self.shapes[place as usize] = self.shapes[shape as usize].clone();
            self.shape_ids.push((t, place, span));
        }
        Ok(())
    }

    /// Refuses to make a struct whose JSON leaves out something that it needs. The type of a field
    /// that is left out does not matter.
    fn leave_out(&self, t: &Ty, fields: &mut [(String, Ty)], span: Span) -> R<()> {
        let Ty::Adt(id, _) = t else { return Ok(()) };
        for ((name, ty), key) in fields.iter_mut().zip(&self.adts[*id as usize].keys) {
            if key.is_none() {
                if !matches!(ty, Ty::Adt(OPTION, _)) {
                    let msg = format!(
                        "`{}` cannot be decoded, as its field `{name}` is left out",
                        self.show(t)
                    );
                    return Err(Diag::new(span, msg).help("make it an `option`, which is `none` then"));
                }
                *ty = Ty::Unit;
            }
        }
        Ok(())
    }

    pub(super) fn shape(&mut self, t: &Ty, depth: u32, span: Span) -> R<u32> {
        if let Some((_, i, _)) = self.shape_ids.iter().find(|(other, ..)| other == t) {
            return Ok(*i);
        }
        if depth > 200 {
            return err(span, "this type holds ever larger versions of itself");
        }
        let place = self.shapes.len() as u32;
        self.shapes.push(Shape::Unit);
        self.shape_ids.push((t.clone(), place, span));
        let mut of = |t: &Ty| self.shape(t, depth + 1, span);
        let shape = match t {
            Ty::Unit => Shape::Unit,
            Ty::Bool => Shape::Bool,
            Ty::Int(t) => Shape::Int(*t),
            Ty::F64 => Shape::F64,
            Ty::Char => Shape::Char,
            Ty::Str => Shape::Str,
            Ty::Bin => Shape::Bin,
            Ty::Uuid => Shape::Uuid,
            Ty::Dur => Shape::Dur,
            Ty::Instant => Shape::Instant,
            Ty::Secret => Shape::Secret,
            Ty::Path => Shape::Path,
            Ty::Arr(e) => Shape::Arr(of(e)?),
            Ty::Map(k, v) => Shape::Map(of(k)?, of(v)?),
            Ty::Tuple(parts) => Shape::Tuple(parts.iter().map(of).collect::<R<_>>()?),
            Ty::Adt(OPTION, args) => Shape::Option(of(&args[0])?),
            Ty::Adt(JSON_VALUE, _) => Shape::JsonValue,
            Ty::Adt(id, _) => match self.form(CODEC, t) {
                Some(form) => {
                    let decode = self.impl_fns[&(CODEC, Head::Adt(*id))][1];
                    Shape::As(self.shape(&form, depth + 1, span)?, decode)
                }
                None if self.adts[*id as usize].backing.is_some() => {
                    let backing = self.adts[*id as usize].backing.clone().expect("just seen");
                    Shape::Valued(*id, self.shape(&backing, depth + 1, span)?)
                }
                None => {
                    let mut values = self.contents(t);
                    if let AdtKind::Struct(_) = self.adts[*id as usize].kind {
                        self.leave_out(t, &mut values, span)?;
                    }
                    let values = values.iter().map(|(_, t)| self.shape(t, depth + 1, span));
                    let mut values = values.collect::<R<Vec<_>>>()?.into_iter();
                    match &self.adts[*id as usize].kind {
                        AdtKind::Struct(_) => Shape::Struct(*id, values.collect()),
                        AdtKind::Enum(variants) => {
                            let adt = &self.adts[*id as usize];
                            let variants = variants.iter().enumerate().map(|(i, (_, ts))| {
                                let has_defaults = adt.fields[i].optional.contains(&true);
                                let make = adt.makers[i].filter(|_| has_defaults);
                                (values.by_ref().take(ts.len()).collect(), make)
                            });
                            Shape::Enum(*id, variants.collect())
                        }
                    }
                }
            },
            _ => unreachable!("checked: `{t:?}` is `Codec`"),
        };
        self.shapes[place as usize] = shape;
        Ok(place)
    }
}

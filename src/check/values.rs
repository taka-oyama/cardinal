//! Enums whose variants stand for values, as in `enum Status: i64 { not_found = 404 }`.

use super::*;
use crate::ir::{Builtin as B, Expr as E};
use crate::value::OrdMap;

impl<'a> Checker<'a> {
    /// Works out what the variants of all enums with values stand for. The constants they may use are
    /// known by now.
    pub(super) fn check_values(&mut self, files: &'a [Rc<ast::File>]) {
        for (file, f) in files.iter().enumerate() {
            self.file = file;
            for item in &f.items {
                let Item::Enum { name, variants, .. } = item else {
                    continue;
                };
                let id = self.adt_names[&self.own(&name.name)];
                match self.values(id, variants) {
                    Ok(values) => self.adts[id as usize].values = values,
                    Err(d) => self.diags.push(d),
                }
            }
        }
    }

    fn values(&mut self, id: u32, variants: &'a [ast::Variant]) -> R<Vec<Value>> {
        let adt = &self.adts[id as usize];
        let Some(ty) = adt.backing.clone() else {
            return Ok(vec![]);
        };
        let args = adt.params.iter().map(|p| Ty::Param(*p)).collect();
        let scope = Scope::from([("self".into(), Ty::Adt(id, args))]);
        let mut out: Vec<Value> = Vec::new();
        for v in variants {
            let e = v.value.as_ref().expect("the parser asks for it");
            let (code, _) = self.fixed(self.file, scope.clone(), "the value of a variant", |c| {
                c.typed_value(ty.clone(), e)
            })?;
            let Some(value) = self.known_value(&self.const_code[code as usize].0) else {
                return Err(Diag::new(e.span, "this has to be known before the program runs")
                    .help("write it out, or use a constant that does"));
            };
            if let Some(i) = out.iter().position(|other| *other == value) {
                let (one, other) = (&variants[i].name.name, &v.name.name);
                return err(e.span, format!("`{one}` and `{other}` have the same value"));
            }
            out.push(value);
        }
        Ok(out)
    }

    /// The value of code that is a literal or a constant that is one.
    fn known_value(&self, e: &E) -> Option<Value> {
        match e {
            E::Lit(i) => Some(self.pool[*i as usize].clone()),
            E::Const(i) => self.known_value(&self.const_code[*i as usize].0),
            _ => None,
        }
    }

    /// The code of `value` or `from`, the only functions that are queued without a body or a variant.
    pub(super) fn value_fn(&self, job: &Job) -> E {
        let Ty::Adt(id, _) = job.scope["self"] else {
            unreachable!("only enums have these")
        };
        let builtin = match job.func.self_mode {
            Some(_) => B::ValueOf(id),
            None => B::FromValue(id),
        };
        let first = ir::Place { slot: 0, steps: vec![] };
        E::Builtin(builtin, vec![E::Load(first)], job.func.name.span)
    }

    /// Names the variant to write if the value of one stands where the enum is needed.
    pub(super) fn name_variant(&self, d: Diag, enum_: &Ty, found: &ast::ExprKind) -> Diag {
        let Ty::Adt(id, _) = self.shallow(enum_) else { return d };
        let ast::ExprKind::Str(pieces) = found else { return d };
        let [ast::Piece::Lit(found)] = pieces.as_slice() else {
            return d;
        };
        let adt = &self.adts[id as usize];
        let AdtKind::Enum(variants) = &adt.kind else { return d };
        let same = |v: &Value| v.text().is_some_and(|t| t.eq_ignore_ascii_case(found));
        match adt.values.iter().position(same) {
            Some(i) => d.help(format!("write `.{}`", variants[i].0)),
            None => d,
        }
    }

    /// What to write if one type is an enum with values and the other fits what these are.
    pub(super) fn value_help(&self, enum_: &Ty, other: &Ty) -> Option<String> {
        let Ty::Adt(id, _) = enum_ else { return None };
        let adt = &self.adts[*id as usize];
        let fits = match (adt.backing.as_ref()?, other) {
            (Ty::Int(_), Ty::Var(v)) => self.cx.vars[*v as usize].kind == infer::VarKind::Int,
            (backing, other) => backing == other,
        };
        fits.then(|| {
            format!(
                "`.value()` gives the value of a variant, and `{}.from(..)` finds the variant for a value",
                adt.shown
            )
        })
    }
}

/// Which variant of the enum `id` stands for each value.
pub(super) fn by_value(id: u32, values: &[Value]) -> OrdMap {
    let mut out = OrdMap::default();
    for (i, v) in values.iter().enumerate() {
        out.insert(v.clone(), Value::Enum(id, i as u16, None));
    }
    out
}

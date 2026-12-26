//! Finds a value that no arm of a `match` covers.

use super::*;

/// A pattern reduced to what matters for coverage.
#[derive(Clone, Debug)]
pub(super) enum Cover {
    Any,
    Variant(u32, Vec<Cover>),
    Tuple(Vec<Cover>),
    Bool(bool),
    /// One value of a type with too many values to list.
    Literal,
    Or(Vec<Cover>),
}

impl Checker<'_> {
    /// A case missing from `arms`, written as a pattern.
    pub(super) fn uncovered(&self, arms: Vec<Cover>, ty: &Ty) -> Option<String> {
        let rows = arms.into_iter().map(|c| vec![c]).collect();
        self.missing(rows, std::slice::from_ref(ty)).map(|mut w| w.remove(0))
    }

    fn missing(&self, rows: Vec<Vec<Cover>>, tys: &[Ty]) -> Option<Vec<String>> {
        let Some((ty, rest)) = tys.split_first() else {
            return if rows.is_empty() { Some(vec![]) } else { None };
        };
        let mut flat: Vec<Vec<Cover>> = Vec::new();
        let mut todo = rows;
        todo.reverse();
        while let Some(mut row) = todo.pop() {
            if let Cover::Or(alts) = &row[0] {
                for alt in alts.clone().into_iter().rev() {
                    let mut r = row.clone();
                    r[0] = alt;
                    todo.push(r);
                }
            } else {
                flat.push(std::mem::take(&mut row));
            }
        }
        // Rows that match the first column's value `with` its parts spread out.
        let narrow = |parts: usize, with: &dyn Fn(&Cover) -> Option<Vec<Cover>>| -> Vec<Vec<Cover>> {
            flat.iter()
                .filter_map(|row| {
                    let mut head = match &row[0] {
                        Cover::Any => vec![Cover::Any; parts],
                        c => with(c)?,
                    };
                    head.extend_from_slice(&row[1..]);
                    Some(head)
                })
                .collect()
        };
        let ty = self.apply(ty);
        let listed = flat
            .iter()
            .any(|r| matches!(r[0], Cover::Variant(..) | Cover::Tuple(_) | Cover::Bool(_)));
        match &ty {
            Ty::Adt(id, args) if listed => {
                let adt = &self.adts[*id as usize];
                let AdtKind::Enum(variants) = &adt.kind else {
                    unreachable!("variants belong to enums")
                };
                let s: Subst = adt.params.iter().copied().zip(args.iter().cloned()).collect();
                for (i, (name, payload)) in variants.iter().enumerate() {
                    let n = payload.len();
                    let sub = narrow(n, &|c| match c {
                        Cover::Variant(j, parts) if *j as usize == i => Some(parts.clone()),
                        _ => None,
                    });
                    let mut tys: Vec<Ty> = payload.iter().map(|t| infer::subst(t, &s)).collect();
                    tys.extend_from_slice(rest);
                    if let Some(mut w) = self.missing(sub, &tys) {
                        let tail = w.split_off(n);
                        let mut head = if *id <= RESULT {
                            name.clone()
                        } else {
                            format!("{}::{name}", adt.name)
                        };
                        if n > 0 {
                            head += &format!("({})", w.join(", "));
                        }
                        return Some([vec![head], tail].concat());
                    }
                }
                None
            }
            Ty::Tuple(parts) if listed => {
                let sub = narrow(parts.len(), &|c| match c {
                    Cover::Tuple(parts) => Some(parts.clone()),
                    _ => None,
                });
                let mut w = self.missing(sub, &[parts, rest].concat())?;
                let tail = w.split_off(parts.len());
                Some([vec![format!("({})", w.join(", "))], tail].concat())
            }
            Ty::Bool if listed => [true, false].into_iter().find_map(|b| {
                let sub = narrow(0, &|c| matches!(c, Cover::Bool(x) if *x == b).then(Vec::new));
                let w = self.missing(sub, rest)?;
                Some([vec![b.to_string()], w].concat())
            }),
            _ => {
                let w = self.missing(narrow(0, &|_| None), rest)?;
                Some([vec!["_".to_string()], w].concat())
            }
        }
    }
}

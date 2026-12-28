//! Finds a value that no arm of a `match` covers.

use super::*;

/// A pattern reduced to what matters for coverage.
#[derive(Clone, Debug)]
pub(super) enum Cover {
    Any,
    Variant(u32, Vec<Cover>),
    Tuple(Vec<Cover>),
    Bool(bool),
    /// The integers from one cut up to another.
    Ints(Cut, Cut),
    /// Some values of a type with too many values to list.
    Literal,
    Or(Vec<Cover>),
}

/// A place between two integers. The first part is 0 before negative numbers, 1 before the
/// others and 2 after the largest `u128`, so cuts are ordered like the numbers after them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Cut(u8, u128);

impl Cut {
    pub(super) const START: Cut = Cut(0, 0);
    pub(super) const END: Cut = Cut(2, 0);

    pub(super) fn before(neg: bool, value: u128) -> Cut {
        if neg && value > 0 {
            Cut(0, u128::MAX - value)
        } else {
            Cut(1, value)
        }
    }

    /// The cut after the number that follows this one.
    pub(super) fn next(self) -> Cut {
        match (self.0, self.1.checked_add(1)) {
            (0, Some(u128::MAX)) => Cut(1, 0),
            (side, Some(n)) => Cut(side, n),
            (_, None) => Cut::END,
        }
    }

    /// The cuts around all numbers of a type. A type not known yet may be any of them, and so may
    /// a type parameter.
    fn around(ty: &Ty) -> (Cut, Cut) {
        let Ty::Int(t) = ty else {
            return (Cut::START, Cut::END);
        };
        let last = Cut::before(false, t.max() as u128);
        let first = Cut::before(t.signed(), if t.signed() { t.max() as u128 + 1 } else { 0 });
        (first, last.next())
    }
}

impl Cover {
    /// Whether the pattern fits every value, whatever the type.
    pub(super) fn always(&self) -> bool {
        match self {
            Cover::Any => true,
            Cover::Tuple(parts) => parts.iter().all(Cover::always),
            Cover::Or(alts) => alts.iter().any(Cover::always),
            _ => false,
        }
    }
}

impl std::fmt::Display for Cut {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.0 {
            0 => write!(f, "-{}", u128::MAX - self.1),
            _ => write!(f, "{}", self.1),
        }
    }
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
        let listed = flat.iter().any(|r| {
            matches!(
                r[0],
                Cover::Variant(..) | Cover::Tuple(_) | Cover::Bool(_) | Cover::Ints(..)
            )
        });
        let rest_of = |c: &Self| {
            let w = c.missing(narrow(0, &|_| None), rest)?;
            Some([vec!["_".to_string()], w].concat())
        };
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
                            format!("{}.{name}", adt.shown)
                        };
                        // Fields with names can be left out.
                        let names = &adt.fields[i].names;
                        if !names.is_empty() {
                            let given = names.iter().zip(w).filter(|(_, w)| w != "_");
                            w = given.map(|(f, w)| format!("{f}: {w}")).collect();
                        }
                        if !w.is_empty() {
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
            // Ranges of whole numbers do not cover what is between them in a decimal type.
            Ty::Param(_) if !self.is_int(&ty) => rest_of(self),
            Ty::Int(_) | Ty::Var(_) | Ty::Param(_) if listed => {
                let (start, end) = Cut::around(&ty);
                let mut cuts = vec![start, end];
                for row in &flat {
                    if let Cover::Ints(from, to) = row[0] {
                        cuts.extend([from, to].into_iter().filter(|c| start < *c && *c < end));
                    }
                }
                cuts.sort();
                cuts.dedup();
                cuts.windows(2).find_map(|w| {
                    let (a, b) = (w[0], w[1]);
                    let sub = narrow(0, &|c| match c {
                        Cover::Ints(from, to) => (*from <= a && b <= *to).then(Vec::new),
                        _ => None,
                    });
                    let w = self.missing(sub, rest)?;
                    let case = if (a, b) == (start, end) {
                        "_".into()
                    } else if a != Cut::START && a.next() == b {
                        a.to_string()
                    } else if a == start {
                        format!("..<{b}")
                    } else if b == end {
                        format!("{a}...")
                    } else {
                        format!("{a}..<{b}")
                    };
                    Some([vec![case], w].concat())
                })
            }
            Ty::Bool if listed => [true, false].into_iter().find_map(|b| {
                let sub = narrow(0, &|c| matches!(c, Cover::Bool(x) if *x == b).then(Vec::new));
                let w = self.missing(sub, rest)?;
                Some([vec![b.to_string()], w].concat())
            }),
            _ => rest_of(self),
        }
    }
}

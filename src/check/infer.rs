//! Type inference by unification, and checks on what types support.

use super::codable::TEXT_TYPES;
use super::*;
use crate::ast::BinOp;
use crate::ir::Look;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VarKind {
    Any,
    /// Any number type, `int` if nothing else decides.
    Number,
    /// An integer literal: any integer type, `int` if nothing else decides.
    Int,
    /// A decimal literal: `f32` or `float`, `float` if nothing else decides.
    Float,
}

pub(super) struct Var {
    pub kind: VarKind,
    pub bound: Option<Ty>,
    pub span: Span,
}

/// A type parameter in a type, if there is one.
pub(super) fn a_param(t: &Ty) -> Option<u32> {
    match t {
        Ty::Param(p) => Some(*p),
        _ => type_args(t).iter().find_map(a_param),
    }
}

pub(super) fn type_args(t: &Ty) -> Vec<Ty> {
    match t {
        Ty::Arr(e) => vec![(**e).clone()],
        Ty::Map(k, v) => vec![(**k).clone(), (**v).clone()],
        Ty::Adt(_, args) | Ty::Tuple(args) => args.to_vec(),
        Ty::Fn(params, ret) => params.iter().map(|(_, t)| t).chain([&**ret]).cloned().collect(),
        _ => vec![],
    }
}

fn map_args(t: &Ty, f: &mut dyn FnMut(&Ty) -> Ty) -> Ty {
    match t {
        Ty::Arr(e) => Ty::Arr(Rc::new(f(e))),
        Ty::Map(k, v) => Ty::Map(Rc::new(f(k)), Rc::new(f(v))),
        Ty::Tuple(parts) => Ty::Tuple(parts.iter().map(f).collect()),
        Ty::Adt(id, args) => Ty::Adt(*id, args.iter().map(f).collect()),
        Ty::Fn(params, ret) => {
            let params = params.iter().map(|(m, t)| (*m, f(t))).collect();
            Ty::Fn(params, Rc::new(f(ret)))
        }
        t => t.clone(),
    }
}

/// Whether a type depends on a type parameter.
pub(super) fn has_param(t: &Ty) -> bool {
    has(t, &|t| matches!(t, Ty::Param(_)))
}

/// Whether there is a task in a value of this type.
pub(super) fn has_task(t: &Ty) -> bool {
    has(t, &|t| matches!(t, Ty::Adt(TASK, _)))
}

/// Whether nothing in this type is left open, by a type parameter or by inference.
pub(super) fn is_closed(t: &Ty) -> bool {
    !has(t, &|t| matches!(t, Ty::Param(_) | Ty::Var(_)))
}

pub(super) fn has(t: &Ty, what: &dyn Fn(&Ty) -> bool) -> bool {
    let mut found = what(t);
    map_args(t, &mut |a| {
        found |= has(a, what);
        a.clone()
    });
    found
}

pub(super) fn subst(t: &Ty, s: &Subst) -> Ty {
    match t {
        Ty::Param(p) => s.get(p).cloned().unwrap_or_else(|| t.clone()),
        t => map_args(t, &mut |a| subst(a, s)),
    }
}

impl Checker<'_> {
    pub(super) fn fresh(&mut self, kind: VarKind, span: Span) -> Ty {
        self.cx.vars.push(Var {
            kind,
            bound: None,
            span,
        });
        Ty::Var(self.cx.vars.len() as u32 - 1)
    }

    /// The type with its outermost variable resolved.
    pub(super) fn shallow(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        while let Ty::Var(v) = t {
            match &self.cx.vars[v as usize].bound {
                Some(b) => t = b.clone(),
                None => break,
            }
        }
        t
    }

    /// The type with every variable resolved as far as known.
    pub(super) fn apply(&self, t: &Ty) -> Ty {
        map_args(&self.shallow(t), &mut |a| self.apply(a))
    }

    /// Whether nothing at all is known about the type yet.
    pub(super) fn unknown(&self, t: &Ty) -> bool {
        matches!(self.shallow(t), Ty::Var(v) if self.cx.vars[v as usize].kind == VarKind::Any)
    }

    /// The type, which must be known here because a method, field or pattern depends on it.
    pub(super) fn known(&mut self, t: &Ty, span: Span) -> R<Ty> {
        let mut t = self.shallow(t);
        if let Ty::Var(_) = t
            && !self.cx.items.is_empty()
        {
            self.link_items(None)?;
            t = self.shallow(&t);
        }
        if let Ty::Var(v) = t {
            self.default_var(v);
            if self.cx.vars[v as usize].bound.is_none() {
                return Err(Diag::new(span, "the type of this is not known yet").help("add a type annotation"));
            }
        }
        Ok(self.shallow(&t))
    }

    pub(super) fn default_var(&mut self, v: u32) {
        let var = &mut self.cx.vars[v as usize];
        if var.bound.is_none() {
            var.bound = match var.kind {
                VarKind::Any => None,
                VarKind::Int | VarKind::Number => Some(Ty::Int(IntTy::Int)),
                VarKind::Float => Some(Ty::F64),
            };
        }
    }

    fn occurs(&self, v: u32, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Var(w) => v == w,
            t => type_args(&t).iter().any(|a| self.occurs(v, a)),
        }
    }

    pub(super) fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        match (&a, &b) {
            _ if a == b => true,
            (Ty::Var(v), t) | (t, Ty::Var(v)) => {
                let kind = self.cx.vars[*v as usize].kind;
                if let Ty::Var(w) = t {
                    let other = self.cx.vars[*w as usize].kind;
                    let (from, to) = match (kind, other) {
                        (VarKind::Any, _) => (*v, *w),
                        (_, VarKind::Any) => (*w, *v),
                        (VarKind::Number, _) => (*v, *w),
                        (_, VarKind::Number) => (*w, *v),
                        _ if kind == other => (*v, *w),
                        _ => return false,
                    };
                    self.cx.vars[from as usize].bound = Some(Ty::Var(to));
                    return true;
                }
                let fits = match kind {
                    VarKind::Any => !self.occurs(*v, t),
                    VarKind::Number => self.is_num(t),
                    // An integer literal can be a `Num` too. What has to be an integer says so
                    // with a `Need`.
                    VarKind::Int => self.is_int(t) || self.is_num(t) && !self.is_float(t),
                    VarKind::Float => self.is_float(t),
                };
                if fits {
                    self.cx.vars[*v as usize].bound = Some(t.clone());
                }
                fits
            }
            (Ty::Arr(_), Ty::Arr(_)) | (Ty::Map(..), Ty::Map(..)) => self.unify_args(&a, &b),
            (Ty::Fn(x, _), Ty::Fn(y, _)) if x.iter().map(|p| p.0).eq(y.iter().map(|p| p.0)) => self.unify_args(&a, &b),
            (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => self.unify_args(&a, &b),
            (Ty::Adt(x, _), Ty::Adt(y, _)) if x == y => self.unify_args(&a, &b),
            _ => false,
        }
    }

    fn unify_args(&mut self, a: &Ty, b: &Ty) -> bool {
        type_args(a).iter().zip(&type_args(b)).all(|(x, y)| self.unify(x, y))
    }

    /// Requires a value of type `got` to be usable as `want`.
    pub(super) fn coerce(&mut self, got: &Ty, want: &Ty, span: Span) -> R<()> {
        self.coerce_with(got, want, true, span)
    }

    /// Like `coerce`, but forbids upcasting to `any Trait` (required for invariant `&$ ` references).
    pub(super) fn coerce_exact(&mut self, got: &Ty, want: &Ty, span: Span) -> R<()> {
        self.coerce_with(got, want, false, span)
    }

    fn coerce_with(&mut self, got: &Ty, want: &Ty, allow_any: bool, span: Span) -> R<()> {
        if self.shallow(got) == Ty::Never || self.unify(got, want) {
            return Ok(());
        }
        if allow_any && let Ty::Any(tid) = self.shallow(want) {
            let mut g = self.shallow(got);
            if let Ty::Var(v) = g {
                self.default_var(v);
                g = self.shallow(&g);
            }
            if !matches!(g, Ty::Var(_)) {
                if infer::is_closed(&g) {
                    if self.supports(&g, Bound::Trait(tid)) {
                        self.require(&g, Need::NoTask(Holder::Any), span)?;
                        return Ok(());
                    }
                } else if g.head().is_none_or(|h| self.impls.contains_key(&(tid, h))) {
                    self.need(&g, Need::Bound(Bound::Trait(tid)), span);
                    self.need(&g, Need::NoTask(Holder::Any), span);
                    return Ok(());
                }
            }
        }
        let (got, want) = (self.apply(got), self.apply(want));
        let mut d = Diag::new(
            span,
            format!("expected `{}`, found `{}`", self.show(&want), self.show(&got)),
        );
        let is_num = |t: &Ty| self.is_num(t);
        // The bound that a number without a known type needs.
        let bound_of = |t: &Ty| match t {
            Ty::Var(v) => match self.cx.vars[*v as usize].kind {
                VarKind::Int => Some("Integer"),
                VarKind::Float => Some("Floating"),
                VarKind::Number => Some("Num"),
                VarKind::Any => None,
            },
            _ => None,
        };
        let decimal = match want {
            Ty::Var(v) => self.cx.vars[v as usize].kind == VarKind::Float,
            _ => self.is_float(&want),
        };
        if decimal && matches!(got, Ty::Var(_)) {
            d = d.help("a decimal literal needs a point, as in `1.0`");
        } else if let Some(help) = self.value_help(&want, &got).or_else(|| self.value_help(&got, &want)) {
            d = d.help(help);
        } else if let Ty::Param(p) = want
            && self.params[p as usize].unnamed
            && bound_of(&got).is_none()
        {
            let name = &self.params[p as usize].name;
            d = d.help(match got {
                Ty::Param(q) if self.params[q as usize].unnamed && self.params[q as usize].name == *name => {
                    format!("each `{name}` can be another type; for one type, write `<T: {name}>` and use `T` for both")
                }
                _ if is_num(&want) && is_num(&got) => {
                    format!("write `<T: {name}>` and use `T` in its place, to convert this with `as T`")
                }
                _ => format!("`{name}` is one type here, which each call of the function picks"),
            });
        } else if let (Ty::Param(p), other) | (other, Ty::Param(p)) = (&want, &got)
            && let Some(bound) = bound_of(other)
        {
            // One that is a number already is of the other kind.
            let param = Ty::Param(*p);
            if !is_num(&param) {
                d = self.add_bound(d, *p, bound);
            } else if !self.is_int(&param) && !self.is_float(&param) {
                d = d.help("its type may be an integer; a whole number from 0 to `int.MAX` fits every type");
            }
        } else if is_num(&want) && is_num(&got) {
            d = d.help(format!("convert it with `as {}`", self.show(&want)));
        } else if (&want, &got) == (&Ty::Str, &Ty::Char) {
            d = d.help("put it in a string, as in `$\"{$c}\"`");
        } else if (&want, &got) == (&Ty::Str, &Ty::Uuid) {
            d = d.help("put it in a string, as in `$\"{$id}\"`");
        } else if (&want, &got) == (&Ty::Uuid, &Ty::Str) {
            d = d.help("read it with `.parse<uuid>()`, which gives a `result`");
        } else if (&want, &got) == (&Ty::Str, &Ty::Secret) {
            d = d.help("`reveal()` gives its text");
        } else if (&want, &got) == (&Ty::Secret, &Ty::Str) {
            d = d.help("make one with `secret.new(..)`");
        } else if (&want, &got) == (&Ty::Bin, &Ty::Str) {
            d = d.help("convert it with `.to_bin()`, or use a byte literal `b\"..\"`");
        } else if (&want, &got) == (&Ty::Bin, &Ty::Secret) {
            d = d.help("`reveal().to_bin()` gives the bytes of its text, but a password can be guessed from its hash");
        } else if (&want, &got) == (&Ty::Str, &Ty::Bin) {
            d = d.help("decode UTF-8 with `.to_str()`, which gives a `result`");
        } else if matches!(&want, Ty::Dur) && (is_num(&got) || bound_of(&got).is_some()) {
            d = d.help("say which unit it is in, as in `5s`, `250ms` or `dur.from_secs($n)`");
        } else if let (Ty::Adt(id, _), Ty::Str) = (&want, &got)
            && self.adts[*id as usize].look == Look::TimeZone
        {
            d = d.help("make one with `TimeZone.new(..)`, which gives a `result`");
        } else if let (Ty::Adt(id, _), Ty::Str) = (&want, &got)
            && self.adts[*id as usize].look == Look::Path
        {
            d = d.help("make one with `Path.new(..)`, with `use fs.Path` at the top of the file");
        } else if let (Ty::Str, Ty::Adt(id, _)) = (&want, &got)
            && self.adts[*id as usize].look == Look::Path
        {
            d = d.help("`.to_str()` gives the text of a `Path`");
        } else if (&want, &got) == (&Ty::Char, &Ty::Str) {
            d = d.help("a `char` is written in single quotes, as in `'a'`");
        } else if let (Ty::Adt(SEQ, _), Ty::Adt(RANGE, _)) | (Ty::Adt(RANGE, _), Ty::Adt(SEQ, _)) = (&want, &got) {
            d = d.help("`to_seq()` makes a `seq` of a range");
        } else if let Ty::Any(tid) = want {
            let name = &self.traits[tid as usize].name;
            if !allow_any && self.supports(&got, Bound::Trait(tid)) {
                d = d.help(format!(
                    "a `&$` reference must already have type `any {name}`, as the function could replace it with another `{name}`"
                ));
            } else {
                d = d.help(format!("`{}` does not implement `{name}`", self.show(&got)));
            }
        } else if let (Ty::Arr(_), Ty::Adt(SEQ | RANGE, _)) = (&want, &got) {
            d = d.help("collect the items with `to_arr()`");
        }
        Err(d)
    }

    pub(super) fn instantiate(&mut self, params: &[u32], span: Span) -> Subst {
        self.instantiate_from(Subst::new(), params, span)
    }

    /// The same if some of the parameters are known already.
    pub(super) fn instantiate_from(&mut self, mut s: Subst, params: &[u32], span: Span) -> Subst {
        for p in params {
            if s.contains_key(p) {
                continue;
            }
            let kind = match Ty::Param(*p) {
                t if self.is_int(&t) => VarKind::Int,
                t if self.is_float(&t) => VarKind::Float,
                t if self.is_num(&t) => VarKind::Number,
                _ => VarKind::Any,
            };
            let v = self.fresh(kind, span);
            for b in self.params[*p as usize].bounds.clone() {
                self.need(&v, Need::Bound(b), span);
            }
            s.insert(*p, v);
        }
        for p in params {
            if let Some(item) = &self.params[*p as usize].item {
                self.cx.items.push((s[p].clone(), subst(item, &s), span));
            }
        }
        s
    }

    /// The type of the items that a `for` gets from a value of this type, if it is `Iter`.
    pub(super) fn item_of(&self, t: &Ty) -> Option<Ty> {
        match t {
            Ty::Param(p) => self.params[*p as usize].item.clone(),
            t => self.form(ITER, t),
        }
    }

    /// Settles what the items are of each `Iter<..>` whose own type is known by now. `at` is the
    /// argument that made it known, if one did.
    pub(super) fn link_items(&mut self, at: Option<Span>) -> R<()> {
        for (t, item, span) in std::mem::take(&mut self.cx.items) {
            if self.unknown(&t) {
                self.cx.items.push((t, item, span));
                continue;
            }
            let span = at.unwrap_or(span);
            let t = self.known(&t, span)?;
            let Some(found) = self.item_of(&t) else {
                self.require(&self.apply(&t), Need::Bound(Bound::Trait(ITER)), span)?;
                continue;
            };
            if !self.unify(&found, &item) {
                let [t, found, item] = [&t, &found, &item].map(|t| self.show(&self.apply(t)));
                let msg = format!("expected `Iter<{item}>`, found `{t}`");
                return Err(Diag::new(span, msg).help(format!("its items are `{found}`")));
            }
        }
        Ok(())
    }

    pub(super) fn need(&mut self, t: &Ty, need: Need, span: Span) {
        self.cx.needs.push((t.clone(), need, span));
    }

    // ---- what types support ----

    /// Whether it is an integer type, or a type parameter that stands for one.
    pub(super) fn is_int(&self, t: &Ty) -> bool {
        match t {
            Ty::Int(_) => true,
            Ty::Param(p) => self.params[*p as usize].bounds.contains(&ANY_INT),
            _ => false,
        }
    }

    /// Whether it is `f32` or `float`, or a type parameter that stands for one.
    pub(super) fn is_float(&self, t: &Ty) -> bool {
        match t {
            Ty::F32 | Ty::F64 => true,
            Ty::Param(p) => self.params[*p as usize].bounds.contains(&ANY_FLOAT),
            _ => false,
        }
    }

    /// Whether it is a number type, or a type parameter that stands for one.
    pub(super) fn is_num(&self, t: &Ty) -> bool {
        self.is_int(t)
            || self.is_float(t)
            || matches!(t, Ty::Param(p) if self.params[*p as usize].bounds.contains(&ANY_NUM))
    }

    /// How to give a type parameter another bound. The `self` of a trait can have none.
    pub(super) fn bound_help(&self, param: u32, bound: &str) -> Option<String> {
        let p = &self.params[param as usize];
        match p.name.as_str() {
            "self" => None,
            // An `Integer` or a `Floating` is a `Num` already.
            "Num" if p.unnamed && matches!(bound, "Integer" | "Floating") => {
                Some(format!("write `{bound}`, or take a type parameter: `<T: {bound}>`"))
            }
            name if p.unnamed => Some(format!("take a type parameter: `<T: {name} + {bound}>`")),
            name => Some(format!("add a bound: `<{name}: {bound}>`")),
        }
    }

    pub(super) fn add_bound(&self, d: Diag, param: u32, bound: &str) -> Diag {
        match self.bound_help(param, bound) {
            Some(help) => d.help(help),
            None => d,
        }
    }

    pub(super) fn require(&self, t: &Ty, need: Need, span: Span) -> R<()> {
        let is_int = self.is_int(t);
        let is_num = self.is_num(t);
        let (ok, what) = match need {
            _ if *t == Ty::Never => return Ok(()),
            Need::Bound(b) => {
                let name = match b {
                    EQUAL => "be compared with `==`",
                    Bound::Hash => "be a map key",
                    Bound::Text => "stand in an address or a form",
                    Bound::Bytes => "be sent as it is",
                    Bound::Body => "be sent as a body",
                    Bound::Count => return self.require(t, Need::Count, span),
                    Bound::Parse => return self.require(t, Need::Parse, span),
                    Bound::Joined => "be joined",
                    ORDERED => "be ordered",
                    Bound::Trait(CODEC) => "be encoded or decoded",
                    Bound::Trait(id) => {
                        if self.satisfies(t, b, &mut vec![]) {
                            return Ok(());
                        }
                        let name = &self.traits[id as usize].name;
                        let d = Diag::new(span, format!("`{}` does not implement `{name}`", self.show(t)));
                        return Err(match t {
                            // Only one of numbers without a next one is not.
                            Ty::Adt(RANGE, item) if id == ITER => return self.require(&item[0], Need::Count, span),
                            Ty::Param(p) if id == ITER => self.add_bound(d, *p, "Iter<..>"),
                            Ty::Adt(..) if id == ITER => self.iterable_help(d, t),
                            Ty::Str if id == ITER => d.help("`to_seq()` gives its `char`s"),
                            Ty::Param(p) => self.add_bound(d, *p, name),
                            _ if operators::is_operator(id) => self.operator_help(d, id, t),
                            _ => d,
                        });
                    }
                };
                (self.satisfies(t, b, &mut vec![]), name)
            }
            Need::Arith(BinOp::Add) => (is_num || matches!(t, Ty::Str | Ty::Bin | Ty::Dur), "be added"),
            Need::Arith(BinOp::Sub) => (is_num || *t == Ty::Dur, "be used in arithmetic"),
            Need::Arith(BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow) => (is_num, "be used in arithmetic"),
            Need::Arith(_) => (is_int, "be used with bit operators"),
            Need::Count if !self.satisfies(t, Bound::Count, &mut vec![]) => {
                let d = Diag::new(span, format!("a range cannot go through `{}`", self.show(t)));
                return Err(d.help(if is_num {
                    "a range of decimals can only check a number, as in `$x.between?(0.0...1.0)`"
                } else {
                    "it takes integers or `char`"
                }));
            }
            Need::Count => return Ok(()),
            Need::Range if !is_num && *t != Ty::Char => {
                let d = Diag::new(span, format!("there is no range of `{}`", self.show(t)));
                return Err(match t {
                    Ty::Param(p) => self.add_bound(d, *p, "Num"),
                    _ => d.help("it takes numbers or `char`"),
                });
            }
            Need::Range => return Ok(()),
            Need::Code => (is_num || *t == Ty::Char, "be converted to an integer"),
            Need::Int => (is_int, "be used where an integer is needed"),
            Need::Number => (is_num, "be converted to a number"),
            Need::Negate => (self.is_float(t) || matches!(t, Ty::Int(i) if i.signed()), "be negated"),
            Need::NoTask(holder) => {
                if !has_task(t) {
                    return Ok(());
                }
                let (msg, help) = match holder {
                    Holder::Function => (
                        "a function cannot return a task",
                        "it only ends when its tasks have, so return what `wait()` gives",
                    ),
                    Holder::Closure => (
                        "a closure that may run later cannot return a task",
                        "it only ends when its tasks have; the `map` of an `arr` runs its closure at once, and can get one",
                    ),
                    Holder::Task => (
                        "the result of a task cannot be a task",
                        "it only ends when the tasks in it have, so give what `wait()` gives",
                    ),
                    Holder::Type => (
                        "a struct or an enum cannot hold a task",
                        "the function that starts a task waits for it, so store its result instead",
                    ),
                    Holder::Any => (
                        "a trait object cannot hold a task",
                        "the function that starts a task waits for it, so store its result instead",
                    ),
                };
                return Err(Diag::new(span, msg).help(help));
            }
            Need::Parse => (self.supports(t, Bound::Parse), "be parsed from a `str`"),
        };
        if ok {
            return Ok(());
        }
        let d = Diag::new(span, format!("`{}` cannot {what}", self.show(t)));
        Err(match (need, t) {
            (Need::Arith(_) | Need::Negate, _) if self.has_operator(need, t) => {
                Diag::new(span, "the type of this is only known later on").help("add a type annotation")
            }
            (Need::Arith(op), Ty::Adt(id, _)) => match time_help(op, self.adts[*id as usize].look) {
                Some(help) => d.help(help),
                None => match operators::of(op) {
                    Some(tid) => self.operator_help(d, tid, t),
                    None => d,
                },
            },
            (Need::Negate, Ty::Dur) => d.help("write `$x * -1`, or put the `-` inside, as in `(-5s).add(1s)`"),
            (Need::Negate, Ty::Adt(..)) => self.operator_help(d, NEG, t),
            (Need::Bound(EQUAL), Ty::Adt(..)) => self.operator_help(d, EQ, t),
            (Need::Bound(Bound::Hash), t) if self.has_own_equal(t) => {
                d.help("it has an `==` of its own, and a `map` needs one that compares all of a key")
            }
            (Need::Code | Need::Number, Ty::Adt(id, _)) if self.adts[*id as usize].backing.is_some() => {
                d.help("`.value()` gives the value of a variant")
            }
            (Need::Bound(ORDERED), _) => match self.order_help(t) {
                Some(help) => d.help(help),
                None => d,
            },
            (Need::Bound(Bound::Trait(CODEC)), _) => match self.codable_help(t) {
                Some(help) => d.help(help),
                None => d,
            },
            (Need::Negate, Ty::Param(_)) if is_num => {
                d.help("its type may be unsigned; `0 - $x` works if the result fits")
            }
            // What is a number already is a `Floating` that needs to be an integer.
            (Need::Arith(_) | Need::Int | Need::Code | Need::Number | Need::Negate, Ty::Param(p)) if !is_num => {
                let bound = match need {
                    Need::Arith(BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr) | Need::Int => {
                        "Integer"
                    }
                    Need::Negate => "Floating",
                    _ => "Num",
                };
                self.add_bound(d, *p, bound)
            }
            // No `Floating` can be a key.
            (Need::Bound(Bound::Hash), t) if is_num => match self.is_float(t) {
                true => d,
                false => d.help("decimal numbers cannot be one; use `Integer`"),
            },
            (Need::Bound(Bound::Text), Ty::Secret) => d.help("`reveal()` gives its text"),
            (Need::Bound(Bound::Text), _) => d.help(TEXT_TYPES),
            (Need::Parse, Ty::Secret) => d.help("make one with `secret.new(..)`"),
            (Need::Bound(Bound::Bytes), _) => d.help("it takes a `str` or a `bin`"),
            (Need::Bound(Bound::Body), _) => match (self.codable_help(t), t) {
                (Some(help), Ty::Adt(id, _)) if *id > LAZY && !self.supports(t, Bound::Trait(CODEC)) => {
                    d.help(format!("{help}, or implement `http.Body` to send it in another way"))
                }
                (Some(help), _) => d.help(help),
                (None, _) => d,
            },
            (Need::Bound(EQUAL), Ty::Param(p)) => self.add_bound(d, *p, "Eq"),
            (Need::Bound(Bound::Hash), Ty::Param(p)) => self.add_bound(d, *p, "Hash"),
            _ => d,
        })
    }

    /// Tells how a struct or an enum becomes something that a `for` can go through.
    pub(super) fn iterable_help(&self, d: Diag, t: &Ty) -> Diag {
        match t {
            Ty::Adt(TASK, _) => d.help("`wait()` gives its result"),
            Ty::Adt(id, _) if *id > LAZY => d.help(format!(
                "write {} with `pub fn to_seq($self): seq<int>`, or with another type",
                self.impl_for(*id, "Iter<int>", " { .. }")
            )),
            _ => d,
        }
    }

    /// What to write so that a type, or the part of it that has no order, gets one.
    fn order_help(&self, t: &Ty) -> Option<String> {
        let ordered = |t: &Ty| self.satisfies(t, ORDERED, &mut vec![]);
        match t {
            Ty::Arr(e) => self.order_help(e),
            Ty::Tuple(parts) => self.order_help(parts.iter().find(|t| !ordered(t))?),
            Ty::Param(p) => self.bound_help(*p, "Ord"),
            Ty::Adt(TASK, _) => Some("`wait()` gives its result".into()),
            Ty::Adt(ONCE | LAZY, _) => None,
            Ty::Adt(id, args) if *id > RANGE => {
                if !self.impls.contains_key(&(ORD, Head::Adt(*id))) {
                    return Some(format!(
                        "write {} with `pub fn order($self): int`, or with another type",
                        self.impl_for(*id, "Ord<int>", " { .. }")
                    ));
                }
                if !self.satisfies(t, EQUAL, &mut vec![]) {
                    let t = self.show(t);
                    return Some(format!("`Ord` needs `==` too, which `{t}` does not have"));
                }
                self.order_help(args.iter().find(|t| !ordered(t))?)
            }
            _ => None,
        }
    }

    /// Whether comparing two values of this type by order may run the `order` of a type.
    pub(super) fn has_own_order(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Adt(..) | Ty::Map(..) => true,
            t @ Ty::Param(_) => !self.is_num(&t),
            Ty::Arr(e) => self.has_own_order(&e),
            Ty::Tuple(parts) => parts.iter().any(|t| self.has_own_order(t)),
            Ty::Var(v) => self.cx.vars[v as usize].kind == VarKind::Any,
            _ => false,
        }
    }

    pub(super) fn supports(&self, t: &Ty, b: Bound) -> bool {
        self.satisfies(t, b, &mut vec![])
    }

    fn satisfies(&self, t: &Ty, b: Bound, seen: &mut Vec<(Ty, Bound)>) -> bool {
        // A recursive type satisfies a bound if nothing in the cycle breaks it.
        if seen.contains(&(t.clone(), b)) {
            return true;
        }
        if seen.len() > 200 {
            return false;
        }
        seen.push((t.clone(), b));
        let ok = self.satisfies_inner(t, b, seen);
        seen.pop();
        ok
    }

    fn satisfies_inner(&self, t: &Ty, b: Bound, seen: &mut Vec<(Ty, Bound)>) -> bool {
        if let Ty::Any(tid) = t {
            return match b {
                Bound::Trait(id) => id == *tid,
                Bound::Body => self.body_trait() == Some(*tid),
                _ => false,
            };
        }
        if let Ty::Param(p) = t {
            let bounds = &self.params[*p as usize].bounds;
            // What every number type has.
            let of_num = matches!(
                b,
                EQUAL | ORDERED | Bound::Trait(CODEC | ADD | SUB | MUL | DIV | REM | POW)
            );
            return bounds.contains(&b)
                || b == EQUAL && bounds.iter().any(|b| matches!(*b, ORDERED | Bound::Hash))
                || (of_num || b == Bound::Hash) && self.is_int(t)
                || (of_num || b == ANY_NUM || matches!(b, Bound::Text | Bound::Parse)) && self.is_num(t)
                || b == Bound::Trait(NEG) && self.is_float(t)
                || b == Bound::Count && self.is_int(t)
                || b == Bound::Trait(CODEC) && bounds.contains(&Bound::Text)
                || b == Bound::Body
                    && (self.satisfies(t, Bound::Trait(CODEC), seen)
                        || self.body_trait().is_some_and(|own| bounds.contains(&Bound::Trait(own))));
        }
        match b {
            _ if *t == Ty::Never => {}
            ANY_INT => return self.is_int(t),
            ANY_FLOAT => return self.is_float(t),
            ANY_NUM => return self.is_num(t),
            Bound::Count => return self.is_int(t) || *t == Ty::Char,
            Bound::Text => return self.is_text(t),
            Bound::Bytes => return matches!(t, Ty::Str | Ty::Bin),
            Bound::Joined => return matches!(t, Ty::Str | Ty::Char),
            Bound::Parse => {
                return self.is_num(t) || matches!(t, Ty::Bool | Ty::Char | Ty::Uuid | Ty::Dur | Ty::Instant);
            }
            Bound::Body => {
                // One that has the trait is always sent by it, so its bounds must be met.
                let own = self
                    .body_trait()
                    .zip(t.head())
                    .filter(|own| self.impls.contains_key(own));
                return self.satisfies(t, Bound::Trait(own.map_or(CODEC, |(own, _)| own)), seen);
            }
            _ => {}
        }
        if let Bound::Trait(tid @ ADD..=NEG) = b
            && !matches!(t, Ty::Adt(..))
        {
            return match t {
                Ty::Int(i) => tid != NEG || i.signed(),
                Ty::F32 | Ty::F64 => true,
                Ty::Str | Ty::Bin => tid == ADD,
                Ty::Dur => matches!(tid, ADD | SUB),
                _ => false,
            };
        }
        let codable = b == Bound::Trait(CODEC);
        let own_equal = t.head().is_some_and(|h| self.impls.contains_key(&(EQ, h)));
        if own_equal && b == Bound::Hash {
            return false;
        }
        let built_in = match t {
            Ty::Adt(id, _) => codable && (*id <= RANGE || *id == JSON_VALUE) || b == EQUAL && !own_equal,
            Ty::Map(..) => codable || b == EQUAL,
            _ => codable || matches!(b, ORDERED | EQUAL),
        };
        if let Bound::Trait(id) = b
            && !built_in
        {
            let Some(imp) = t.head().and_then(|h| self.impls.get(&(id, h))) else {
                return false;
            };
            // `T: Ord` allows `==` as well.
            let equal = b != ORDERED || self.satisfies(t, EQUAL, seen);
            // As a bound, an operator takes the same type on both sides.
            let same = !matches!(id, ADD..=NEG) || self.form(id, t).is_none_or(|right| right == *t);
            let args = type_args(t);
            let sub: Subst = imp.arg_params.iter().copied().zip(args.iter().cloned()).collect();
            return equal
                && same
                && imp.arg_params.iter().zip(&args).all(|(p, arg)| {
                    let info = &self.params[*p as usize];
                    info.bounds.iter().all(|b| self.satisfies(arg, *b, seen))
                        && info
                            .item
                            .as_ref()
                            .is_none_or(|want| self.item_of(arg).is_some_and(|got| got == subst(want, &sub)))
                });
        }
        match t {
            Ty::Int(_) | Ty::Bool | Ty::Char | Ty::Str | Ty::Bin | Ty::Uuid | Ty::Dur | Ty::Instant | Ty::Never => true,
            Ty::F32 | Ty::F64 => b != Bound::Hash,
            Ty::Secret => b == EQUAL || codable,
            Ty::Regex => matches!(b, EQUAL | Bound::Hash),
            Ty::Unit => b == EQUAL || codable,
            Ty::Arr(e) => self.satisfies(e, b, seen),
            Ty::Map(k, v) => (b == EQUAL || codable && self.is_text_key(k)) && self.satisfies(v, b, seen),
            Ty::Tuple(parts) => parts.iter().all(|t| self.satisfies(t, b, seen)),
            Ty::Adt(SEQ | TASK | ONCE, _) | Ty::Fn(..) | Ty::Any(_) => false,
            Ty::Adt(JSON_VALUE, _) => b == EQUAL || codable,
            Ty::Adt(RESULT, _) if codable => false,
            Ty::Adt(RANGE, args) if codable => {
                (self.is_num(&args[0]) || args[0] == Ty::Char) && self.satisfies(&args[0], b, seen)
            }
            Ty::Adt(id, args) => {
                let adt = &self.adts[*id as usize];
                let s: Subst = adt.params.iter().copied().zip(args.iter().cloned()).collect();
                let mut all = |tys: &mut dyn Iterator<Item = &Ty>| {
                    for t in tys {
                        if !self.satisfies(&subst(t, &s), b, seen) {
                            return false;
                        }
                    }
                    true
                };
                match &adt.kind {
                    AdtKind::Struct(f) => all(&mut f.iter().map(|(_, t)| t)),
                    AdtKind::Enum(v) => all(&mut v.iter().flat_map(|(_, t)| t)),
                }
            }
            Ty::Param(_) | Ty::Var(_) => false,
        }
    }

    pub(super) fn show(&self, t: &Ty) -> String {
        let args = |args: &[Ty]| args.iter().map(|a| self.show(a)).collect::<Vec<_>>().join(", ");
        match t {
            Ty::Int(i) => i.name().into(),
            Ty::F32 => "f32".into(),
            Ty::F64 => "float".into(),
            Ty::Bool => "bool".into(),
            Ty::Char => "char".into(),
            Ty::Str => "str".into(),
            Ty::Bin => "bin".into(),
            Ty::Uuid => "uuid".into(),
            Ty::Dur => "dur".into(),
            Ty::Instant => "instant".into(),
            Ty::Secret => "secret".into(),
            Ty::Regex => "regex".into(),
            Ty::Unit => "nothing".into(),
            Ty::Never => "never".into(),
            Ty::Arr(e) => format!("arr<{}>", self.show(e)),
            Ty::Map(k, v) => format!("map<{}, {}>", self.show(k), self.show(v)),
            Ty::Tuple(parts) => format!("({})", args(parts)),
            Ty::Adt(id, a) if a.is_empty() => self.adts[*id as usize].shown.clone(),
            Ty::Adt(id, a) => format!("{}<{}>", self.adts[*id as usize].shown, args(a)),
            Ty::Fn(params, ret) => {
                let params: Vec<String> = params
                    .iter()
                    .map(|(m, t)| {
                        let mark = match m.by_ref {
                            false if !m.immediate && matches!(self.shallow(t), Ty::Fn(..)) => "deferred ",
                            false => "",
                            true => "&$",
                        };
                        format!("{mark}{}", self.show(t))
                    })
                    .collect();
                let ret = self.show(ret);
                let ret = if ret == "nothing" {
                    String::new()
                } else {
                    format!(": {ret}")
                };
                format!("fn({}){ret}", params.join(", "))
            }
            Ty::Any(id) => format!("any {}", self.traits[*id as usize].name),
            Ty::Param(p) => self.params[*p as usize].name.clone(),
            Ty::Var(v) => match self.cx.vars.get(*v as usize).map(|v| v.kind) {
                Some(VarKind::Int) => "integer".into(),
                Some(VarKind::Float) => "decimal".into(),
                Some(VarKind::Number) => "number".into(),
                _ => "_".into(),
            },
        }
    }
}

/// The method of a time that does what an operator does for numbers.
fn time_help(op: BinOp, look: Look) -> Option<&'static str> {
    Some(match (op, look) {
        (BinOp::Add, Look::DateTime) => "use its method `add`, as in `$x.add($duration)`",
        (BinOp::Add, Look::Date) => "use its method `add_days`, as in `$x.add_days(1)`",
        (BinOp::Sub, Look::Date) => {
            "use its method `days_since` for the days between two, or `add_days` for an earlier one, as in `$x.add_days(-1)`"
        }
        (BinOp::Sub, Look::DateTime) => {
            "use its method `since` for the time between two, or `sub` for an earlier one, as in `$x.sub($duration)`"
        }
        _ => return None,
    })
}

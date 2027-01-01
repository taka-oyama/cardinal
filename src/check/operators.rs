//! Operators that structs and enums have through the traits `Eq`, `Add` and the like, and what `==` has to
//! look at.

use super::forms::Wanted;
use super::infer::{subst, type_args};
use super::*;
use crate::ast::{BinOp, Expr, ExprKind, Piece};
use crate::ir::{Expr as E, Step};
use body::Want;

pub(super) fn is_operator(tid: u32) -> bool {
    (EQ..=NEG).contains(&tid)
}

/// The trait for an operator, but not for `==`.
pub(super) fn of(op: BinOp) -> Option<u32> {
    Some(match op {
        BinOp::Add => ADD,
        BinOp::Sub => SUB,
        BinOp::Mul => MUL,
        BinOp::Div => DIV,
        BinOp::Rem => REM,
        BinOp::Pow => POW,
        _ => return None,
    })
}

/// What the one method of such a trait is called.
pub(super) fn method(tid: u32) -> &'static str {
    match tid {
        EQ => "eq",
        ADD => "add",
        SUB => "sub",
        MUL => "mul",
        DIV => "div",
        REM => "rem",
        POW => "pow",
        NEG => "neg",
        _ => unreachable!("not a trait of an operator"),
    }
}

pub(super) fn named(name: &str) -> Option<u32> {
    (EQ..=NEG).find(|t| method(*t) == name)
}

/// How to use the operator instead of its method.
pub(super) fn use_sign(tid: u32) -> &'static str {
    match tid {
        EQ => "write `$a == $b`",
        ADD => "write `$a + $b`",
        SUB => "write `$a - $b`",
        MUL => "write `$a * $b`",
        DIV => "write `$a / $b`",
        REM => "write `$a % $b`",
        POW => "write `$a ** $b`",
        _ => "write `-$a`",
    }
}

/// How many values the function of one of the traits that the checker knows takes.
pub(super) fn sides(tid: u32) -> usize {
    match tid {
        EQ..=POW => 2,
        _ => 1,
    }
}

/// What a value can hold that makes `==` look at all of it.
#[derive(Default)]
pub(super) struct Holds {
    decimal: bool,
    /// A type with an `==` of its own.
    own: bool,
    /// The type parameters that may hold either.
    pub open: Vec<u32>,
}

impl<'a> Checker<'a> {
    /// Checks `impl Add<..>`, `impl Eq` and the like.
    pub(super) fn declare_operator(
        &mut self,
        tid: u32,
        owner: &Owner,
        trait_: &ast::TraitName,
        fns: &Fns<'a>,
    ) -> R<()> {
        let (span, name) = (trait_.name.span, &trait_.name.name);
        let Head::Adt(id @ JSON..) = owner.head else {
            return err(span, format!("only your own structs and enums can implement `{name}`"));
        };
        if id <= LAZY || !self.in_built_in() && self.is_built_in(&self.adts[id as usize].module) {
            return err(span, format!("only your own structs and enums can implement `{name}`"));
        }
        if self.impls.contains_key(&(tid, owner.head)) {
            return Err(Diag::new(span, format!("`{}` already implements `{name}`", owner.name))
                .help("a type has one version of each operator; use a method for another one"));
        }
        let right = match &trait_.form {
            Some(t) => self.lower(t, owner.scope)?,
            None => owner.ty.clone(),
        };
        let wanted = wanted(tid, &owner.ty, &right);
        let fids = self.form_fns(tid, &[wanted], owner, trait_, fns)?;
        self.impl_fns.insert((tid, owner.head), fids);
        let new = Impl {
            arg_params: owner.arg_params.clone(),
            form: matches!(tid, ADD..=POW).then_some(right),
            inside: owner.inside,
        };
        self.impls.insert((tid, owner.head), new);
        Ok(())
    }

    /// Gives the built-in types functions for the operators they have, for code that only knows a
    /// `T: Add`. They are not in `impls`, as nothing else can call them.
    pub(super) fn declare_built_in_operators(&mut self) {
        for tid in ADD..=NEG {
            let fid = self.fn_names[&format!("__{}", method(tid))];
            let text = (tid == ADD).then_some(Head::Str);
            let bin = (tid == ADD).then_some(Head::Bin);
            let dur = matches!(tid, ADD | SUB).then_some(Head::Dur);
            let path = (tid == ADD).then_some(Head::Path);
            for head in [Head::Int(IntTy::Int), Head::F64]
                .into_iter()
                .chain(text)
                .chain(bin)
                .chain(dur)
                .chain(path)
            {
                self.impl_fns.insert((tid, head), vec![fid]);
            }
        }
    }

    /// The type on the right side of an operator, if a struct or an enum on the left has it, or a type
    /// parameter that is no number.
    pub(super) fn operator(&self, tid: u32, left: &Ty) -> Option<Ty> {
        match self.apply(left) {
            t @ Ty::Adt(id, _) => {
                self.impls.get(&(tid, Head::Adt(id)))?;
                Some(self.form(tid, &t).unwrap_or(t))
            }
            t @ Ty::Param(p) => {
                let has = self.params[p as usize].bounds.contains(&Bound::Trait(tid)) && !self.is_num(&t);
                has.then_some(t)
            }
            _ => None,
        }
    }

    /// Whether a type that an operator does not work for has it as a trait.
    pub(super) fn has_operator(&self, need: Need, t: &Ty) -> bool {
        let tid = match need {
            Need::Arith(op) => of(op),
            Need::Negate => Some(NEG),
            _ => None,
        };
        tid.is_some_and(|tid| self.operator(tid, t).is_some())
    }

    /// Whether it is a `path`.
    pub(super) fn is_path(&self, t: &Ty) -> bool {
        matches!(t, Ty::Path)
    }

    /// The value on the right side of an operator of `left`, which wants a `want` there.
    pub(super) fn right_side(&mut self, tid: u32, left: &Ty, want: Ty, right: &'a Expr) -> R<E> {
        self.expr(right, &Want::Ty(want)).map(|(e, _)| e).map_err(|d| {
            if d.span != right.span || !self.is_path(&self.shallow(left)) {
                return d;
            }
            match self.expr(right, &Want::Any).map(|(_, t)| self.shallow(&t)) {
                Ok(t) if tid == DIV && self.is_path(&t) => d.help("`+` joins two paths, and `/` adds a `str`"),
                Ok(Ty::Str) if tid == ADD => match &right.kind {
                    ExprKind::Str(p) if matches!(p.first(), Some(Piece::Lit(s)) if s.starts_with('.')) => {
                        d.help("to add this to the name, write `$path.with_name($path.name() + ..)`")
                    }
                    _ => d.help("`/` adds a `str` to a path, and `+` joins two paths"),
                },
                _ => d,
            }
        })
    }

    /// Calls the function for an operator. The first value has the type `t`, which has the operator.
    pub(super) fn call_operator(&mut self, tid: u32, t: &Ty, values: Vec<E>, span: Span) -> R<(E, Ty)> {
        let t = self.shallow(t);
        self.not_in_const(span)?;
        let mut call = ir::Call {
            args: values.into_iter().map(ir::Arg::Value).collect(),
            ..call_of(span)
        };
        let Some(head) = t.head() else {
            self.note_trait(tid, span);
            let s = Subst::from([(self.traits[tid as usize].self_param, t.clone())]);
            call.types = self.used(&s, span);
            return Ok((E::TraitCall(tid, 0, Box::new(call)), t));
        };
        let fid = self.impl_fns[&(tid, head)][0];
        self.note_fn(fid, span);
        let sig = self.fns[fid as usize].clone();
        let s = self.instantiate(&sig.params, span);
        self.unify(&subst(&sig.inputs[0].1, &s), &t);
        call.types = self.used(&s, span);
        Ok((E::Call(fid, Box::new(call)), subst(&sig.ret, &s)))
    }

    /// `@a += $b` for such a type.
    pub(super) fn assign_operator(
        &mut self,
        tid: u32,
        mut place: ir::Place,
        t: &Ty,
        value: E,
        span: Span,
    ) -> R<(E, Ty)> {
        // The place is read and then changed, but its indices are only worked out once.
        let mut before = Vec::new();
        for step in &mut place.steps {
            let Step::Index(e, _) = step else { continue };
            let simple = match e {
                E::Lit(_) | E::Const(_) => true,
                E::Load(p) => p.steps.is_empty(),
                _ => false,
            };
            if !simple {
                let slot = self.declare_local("", false, Ty::Unit, span)?;
                let index = E::Load(ir::Place { slot, steps: vec![] });
                before.push(E::Let(slot, Box::new(std::mem::replace(e, index))));
            }
        }
        let mut old = E::Load(place.clone());
        if !before.is_empty() {
            before.push(old);
            old = E::Block(before);
        }
        let (mut new, _) = self.call_operator(tid, t, vec![old, value], span)?;
        if let E::Call(_, call) | E::TraitCall(_, _, call) = &mut new {
            // As for numbers, the value goes first.
            call.order = vec![1, 0];
        }
        Ok((E::Assign(place, Box::new(new)), Ty::Unit))
    }

    /// Explains an error about the right side of an operator that only this side has.
    pub(super) fn other_side(&mut self, d: Diag, op: BinOp, right: &'a Expr) -> Diag {
        let Some(tid) = of(op).filter(|_| d.help.is_none() && d.span == right.span) else {
            return d;
        };
        match self.expr(right, &Want::Any) {
            Ok((_, t))
                if self.operator(tid, &t).is_some()
                    || self.shallow(&t) == Ty::Dur && matches!(tid, ADD | SUB | MUL | DIV)
                    || self.shallow(&t) == Ty::Instant && tid == ADD
                    || self.shallow(&t) == Ty::Path && matches!(tid, ADD | DIV) =>
            {
                let sign = use_sign(tid).split(' ').nth(2).unwrap_or_default();
                d.help(format!("the type on the left decides what `{sign}` does"))
            }
            _ => d,
        }
    }

    /// Tells how a type gets an operator that it lacks.
    pub(super) fn operator_help(&self, d: Diag, tid: u32, t: &Ty) -> Diag {
        let Ty::Adt(id, _) = t else { return d };
        if *id <= LAZY || self.is_built_in(&self.adts[*id as usize].module) {
            return d;
        }
        if let Some(right) = self.form(tid, t) {
            return d.help(format!(
                "its `{}` takes a `{}`, and a bound needs one that takes the type itself",
                method(tid),
                self.show(&right)
            ));
        }
        d.help(format!(
            "write {} with `{}`",
            self.impl_for(*id, &self.traits[tid as usize].name, " { .. }"),
            self.show_wanted(&wanted(tid, t, t))
        ))
    }

    // ---- `==` ----

    /// `$a == $b`, or `!=`, for two values of a type.
    pub(super) fn equality(&mut self, not: bool, t: &Ty, a: E, b: E, span: Span) -> R<E> {
        let own = matches!(self.shallow(t), Ty::Adt(id, _) if self.impls.contains_key(&(EQ, Head::Adt(id))));
        if own && self.cx.shown != Some(span) {
            let (same, _) = self.call_operator(EQ, t, vec![a, b], span)?;
            return Ok(if not { E::Not(Box::new(same)) } else { same });
        }
        if own && let Some(fids) = self.shallow(t).head().and_then(|h| self.impl_fns.get(&(EQ, h))) {
            self.note_fn(fids[0], span);
        }
        let op = if not { BinOp::Ne } else { BinOp::Eq };
        let (a, b) = (Box::new(a), Box::new(b));
        Ok(match self.compared(t, span) {
            None => E::Binary(op, a, b, span),
            place => E::Compare(op, a, b, place, span),
        })
    }

    /// Notes that values of a type are compared with `==`, unless they hold no others.
    pub(super) fn compared(&mut self, t: &Ty, span: Span) -> Option<u32> {
        let t = self.shallow(t);
        let holds_others = match &t {
            Ty::Arr(_) | Ty::Map(..) | Ty::Tuple(_) | Ty::Adt(..) => true,
            Ty::Param(_) => !self.is_num(&t),
            Ty::Var(_) => self.unknown(&t),
            _ => false,
        };
        if !holds_others {
            return None;
        }
        self.equals.push(t);
        let place = self.equals.len() as u32 - 1;
        self.cx.equals.push((place, span));
        Some(place)
    }

    pub(super) fn finish_equals(&mut self) -> R<()> {
        for (place, span) in take(&mut self.cx.equals) {
            let t = self.apply(&self.equals[place as usize]);
            if self.holds(&t).own {
                self.not_in_const(span)?;
            }
            self.equals[place as usize] = t;
        }
        Ok(())
    }

    /// Whether `==` must go through all of a value of this type, even if both sides share their data.
    pub(super) fn in_full(&self, t: &Ty) -> bool {
        let Holds { decimal, own, open } = self.holds(t);
        decimal || own || !open.is_empty()
    }

    pub(super) fn has_own_equal(&self, t: &Ty) -> bool {
        self.holds(t).own
    }

    pub(super) fn holds(&self, t: &Ty) -> Holds {
        let mut out = Holds::default();
        self.look_in(t, &mut vec![], &mut out);
        out
    }

    fn look_in(&self, t: &Ty, seen: &mut Vec<Ty>, out: &mut Holds) {
        match t {
            Ty::F64 => out.decimal = true,
            // Nothing should be left open. If it is, looking at everything is right in any case.
            Ty::Var(_) => out.decimal = true,
            Ty::Param(_) if self.supports(t, Bound::Hash) => {}
            Ty::Param(p) => out.open.push(*p),
            Ty::Arr(e) => self.look_in(e, seen, out),
            // The keys hold neither.
            Ty::Map(_, v) => self.look_in(v, seen, out),
            Ty::Tuple(parts) => parts.iter().for_each(|t| self.look_in(t, seen, out)),
            Ty::Adt(id, _) if self.impls.contains_key(&(EQ, Head::Adt(*id))) => out.own = true,
            Ty::Adt(id, _) => {
                if seen.contains(t) {
                    return;
                }
                if seen.len() > 200 {
                    out.decimal = true;
                    return;
                }
                seen.push(t.clone());
                let adt = &self.adts[*id as usize];
                let s: Subst = adt.params.iter().copied().zip(type_args(t)).collect();
                let mut look = |t: &Ty| self.look_in(&subst(t, &s), seen, out);
                match &adt.kind {
                    AdtKind::Struct(fields) => fields.iter().for_each(|(_, t)| look(t)),
                    AdtKind::Enum(variants) => variants.iter().flat_map(|(_, t)| t).for_each(look),
                }
                seen.pop();
            }
            Ty::Int(_)
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Bin
            | Ty::Uuid
            | Ty::Dur
            | Ty::Instant
            | Ty::Secret
            | Ty::Regex
            | Ty::Path
            | Ty::Unit
            | Ty::Never
            | Ty::Fn(..)
            | Ty::Any(_) => {}
        }
    }
}

/// The function that a type needs for an operator, with `right` on the right side.
fn wanted(tid: u32, t: &Ty, right: &Ty) -> Wanted {
    Wanted {
        name: method(tid),
        has_self: true,
        takes: (tid != NEG).then(|| right.clone()),
        gives: if tid == EQ { Ty::Bool } else { t.clone() },
    }
}

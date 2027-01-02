//! Puts small functions where they are called, which saves the call.
//!
//! Its variables get slots of their own in the calling function. A parameter that the function
//! does not change needs none if its argument is a variable or a literal: what reads the parameter
//! reads that instead. A closure that is written in a call of a function such as `map` goes into
//! the function, together with which it goes into the caller.

use crate::compile::{Changed, gives_plain};
use crate::ir::*;
use crate::source::Span;
use crate::value::Value;
use std::mem::take;

/// How many expressions a function may have.
const SMALL: usize = 30;
/// The same for a function that gets a closure, and for that.
const SMALL_WITH_CLOSURE: usize = 80;
/// How many expressions and variables a function may get from others.
const MAX_ADDED: usize = 2000;
const MAX_SLOTS: u32 = 1000;

/// Changes the functions of a program that `check` made.
pub fn inline(prog: &mut Program) {
    let mut state = vec![State::Waiting; prog.fns.len()];
    for id in 0..prog.fns.len() as u32 {
        // Those of the prelude only if they are used.
        if prog.fns[id as usize].user {
            Inliner::visit(prog, &mut state, id);
        }
    }
}

#[derive(Clone)]
enum State {
    Waiting,
    /// It is being worked on, so this is a call of a function by itself.
    Busy,
    Done(Facts),
}

/// What the calls of a function need to know about it.
#[derive(Clone, Default)]
struct Facts {
    size: usize,
    /// It has something that only works in a function of its own.
    fixed: bool,
    loops: bool,
    returns: bool,
    /// How often each variable is read or changed.
    uses: Vec<u32>,
    /// How often each is called.
    called: Vec<u32>,
    changed: Vec<bool>,
    /// Which ones a closure in it uses.
    captured: Vec<bool>,
    /// Which ones are given to a function as a reference.
    lent: Vec<bool>,
    /// Which ones are parameters with a default.
    defaults: Vec<bool>,
}

/// How the code of a function changes on its way into another one.
struct Own {
    to: Vec<To>,
    /// Its new variables that must be emptied in the end.
    clear: Vec<u32>,
    /// What to blame for errors, instead of code of the prelude.
    span: Option<Span>,
}

struct Inliner<'a> {
    prog: &'a mut Program,
    state: &'a mut [State],
    /// The function that is worked on.
    slots: u32,
    added: usize,
}

/// What a variable of the function is in the caller.
#[derive(Clone)]
enum To {
    /// Not known yet.
    New,
    Slot(u32),
    /// A part of a variable, given by its fields.
    Part(u32, Vec<u32>),
    Lit(u32),
    /// A closure that is only called.
    Closure(u32, Vec<(u32, u32, bool)>),
}

impl<'a> Inliner<'a> {
    fn visit(prog: &'a mut Program, state: &'a mut [State], id: u32) {
        state[id as usize] = State::Busy;
        let f = &mut prog.fns[id as usize];
        let mut body = take(&mut f.body);
        let mut i = Inliner {
            slots: f.slots,
            prog,
            state,
            added: 0,
        };
        i.expr(&mut body);
        let slots = i.slots;
        i.state[id as usize] = State::Done(facts(&mut body, slots as usize));
        let f = &mut i.prog.fns[id as usize];
        f.body = body;
        f.slots = slots;
    }

    fn facts(&mut self, id: u32) -> Option<Facts> {
        if let State::Waiting = self.state[id as usize] {
            Inliner::visit(self.prog, self.state, id);
        }
        match &self.state[id as usize] {
            State::Done(f) if !f.fixed && f.size <= SMALL_WITH_CLOSURE && !self.prog.fns[id as usize].generator => {
                Some(f.clone())
            }
            _ => None,
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        self.expr_inner(e, true);
    }

    fn expr_inner(&mut self, e: &mut Expr, fold_cmp: bool) {
        if let Expr::Assert(cond, msg, _) = e {
            self.expr_inner(cond, false);
            if let Some(m) = msg {
                self.expr_inner(m, true);
            }
            return;
        }
        children(e, &mut |e| self.expr_inner(e, true));
        if let Expr::Call(id, call) = e
            && let Some(new) = self.call(*id, call)
        {
            *e = new;
        }
        self.fold(e, fold_cmp);
    }

    /// Folds pure operations on plain literals when they cannot fail or overflow.
    fn fold(&mut self, e: &mut Expr, fold_cmp: bool) {
        let folded = match e {
            Expr::Binary(op, l, r, _)
                if fold_cmp
                    || !matches!(
                        op,
                        crate::ast::BinOp::Eq
                            | crate::ast::BinOp::Ne
                            | crate::ast::BinOp::Lt
                            | crate::ast::BinOp::Le
                            | crate::ast::BinOp::Gt
                            | crate::ast::BinOp::Ge
                    ) =>
            {
                match (&**l, &**r) {
                    (Expr::Lit(a), Expr::Lit(b)) => {
                        match crate::builtins::binary(*op, &self.prog.pool[*a as usize], &self.prog.pool[*b as usize]) {
                            Ok(v @ (Value::Int(_) | Value::F64(_) | Value::Bool(_))) => Some(v),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            Expr::Neg(x, _) => match &**x {
                Expr::Lit(a) => match crate::builtins::negate(&self.prog.pool[*a as usize]) {
                    Ok(v @ (Value::Int(_) | Value::F64(_))) => Some(v),
                    _ => None,
                },
                _ => None,
            },
            Expr::Not(x) => match &**x {
                Expr::Lit(a) => match self.prog.pool[*a as usize] {
                    Value::Bool(b) => Some(Value::Bool(!b)),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        if let Some(v) = folded {
            let id = self.prog.pool.len() as u32;
            self.prog.pool.push(v);
            *e = Expr::Lit(id);
        }
    }

    fn call(&mut self, id: u32, call: &mut Call) -> Option<Expr> {
        let facts = self.facts(id)?;
        if call.check_overlap
            || call.maybe_left_out
            || self.added + facts.size > MAX_ADDED
            || self.slots + facts.uses.len() as u32 > MAX_SLOTS
        {
            return None;
        }
        // The closures that can go into the function.
        let closures: Vec<bool> = (call.args.iter().enumerate())
            .map(|(p, a)| match a {
                Arg::Value(Expr::Closure(c, _)) => {
                    let calls = facts.called[p];
                    calls > 0
                        && calls <= 2
                        && calls == facts.uses[p]
                        && self.facts(*c).is_some_and(|c| c.size <= SMALL && !c.loops)
                }
                _ => false,
            })
            .collect();
        if !closures.contains(&true) && (facts.size > SMALL || facts.loops) {
            return None;
        }

        // What changes while the arguments are worked out or the function runs.
        let mut changed = vec![false; self.slots as usize];
        Changed(&mut changed).call(call);
        let mut roots = Vec::new();
        for (p, a) in call.args.iter().enumerate() {
            if let Arg::Ref { place, mutable: true } = a {
                let fields = fields(place)?;
                if facts.captured[p] && !fields.is_empty() || roots.contains(&place.slot) {
                    return None;
                }
                roots.push(place.slot);
            }
        }
        for a in &call.args {
            if let Arg::Value(Expr::Closure(_, uses)) = a
                && uses.iter().any(|c| c.by_ref && roots.contains(&c.from))
            {
                return None;
            }
        }

        let mut to = vec![To::New; facts.uses.len()];
        let mut lets = Vec::new();
        let mut clear = Vec::new();
        for i in 0..call.args.len() {
            let p = call.order.get(i).map_or(i, |p| *p as usize);
            let stays = !facts.changed[p] && !facts.captured[p];
            let value = match &mut call.args[p] {
                Arg::Ref { place, mutable: true } => {
                    to[p] = part(place.slot, fields(place)?);
                    continue;
                }
                // It is left out, and `Default` gives it a value. Without a default, it is a `nothing`
                // that the call gives, and its variable must hold that, not what was there before.
                Arg::Value(Expr::Missing) if facts.defaults[p] => continue,
                Arg::Value(Expr::Closure(c, uses)) if closures[p] => {
                    // The checker makes sure that no later argument changes one of these.
                    let uses = uses.iter().map(|c| (c.from, c.to, c.by_ref));
                    to[p] = To::Closure(*c, uses.collect());
                    continue;
                }
                Arg::Value(Expr::Lit(l)) if stays && !facts.lent[p] => {
                    to[p] = To::Lit(*l);
                    continue;
                }
                Arg::Value(Expr::Load(place)) | Arg::Ref { place, .. } => {
                    if stays
                        && !changed[place.slot as usize]
                        && let Some(fields) = fields(place)
                        && (fields.is_empty() || facts.uses[p] <= 2)
                    {
                        to[p] = part(place.slot, fields);
                        continue;
                    }
                    Expr::Load(Place {
                        slot: place.slot,
                        steps: take(&mut place.steps),
                    })
                }
                Arg::Value(e) => take(e),
            };
            let slot = self.slot();
            if !self.plain(&value) {
                clear.push(slot);
            }
            lets.push((slot, value));
            to[p] = To::Slot(slot);
        }

        let mut body = self.prog.fns[id as usize].body.clone();
        self.added += facts.size;
        let mut own = Own {
            to,
            clear,
            span: (!self.prog.fns[id as usize].user).then_some(call.span),
        };
        self.rename(&mut body, &mut own);
        Some(Expr::Inline(Box::new(Inline {
            lets,
            body,
            clear: own.clear,
            wraps: self.prog.fns[id as usize].wraps,
            returns: facts.returns,
        })))
    }

    fn slot(&mut self) -> u32 {
        self.slots += 1;
        self.slots - 1
    }

    /// Makes the code of a function use the variables of the caller.
    fn rename(&mut self, e: &mut Expr, own: &mut Own) {
        self.rename_inner(e, own, true);
    }

    fn rename_inner(&mut self, e: &mut Expr, own: &mut Own, fold_cmp: bool) {
        if let Expr::Assert(cond, msg, at) = e {
            if let Some(span) = own.span {
                *at = span;
            }
            self.rename_inner(cond, own, false);
            if let Some(m) = msg {
                self.rename_inner(m, own, true);
            }
            return;
        }
        // A call of a closure that is known.
        if let Expr::CallValue(f, call) = e
            && let Expr::Load(p) = &**f
            && let To::Closure(id, uses) = &own.to[p.slot as usize]
        {
            let (id, uses) = (*id, uses.clone());
            for a in &mut call.args {
                match a {
                    Arg::Value(e) => self.rename(e, own),
                    Arg::Ref { place, .. } => self.place(place, own),
                }
            }
            let span = call.span;
            *e = self.closure(id, &uses, call, own.span.unwrap_or(span));
            return;
        }
        // One that is given or left out is known here.
        if let Expr::Default(slot, value) = e {
            *e = match own.to[*slot as usize] {
                To::New => Expr::Let(*slot, take(value)),
                _ => Expr::Block(vec![]),
            };
        }
        if let Expr::Load(p) = e
            && let To::Lit(l) = own.to[p.slot as usize]
        {
            *e = Expr::Lit(self.part_of(l, p));
            return;
        }
        // The slots of new variables come first, as only here it is known what they hold.
        match e {
            Expr::Let(slot, value) => {
                let holds = !self.plain(value);
                self.variable(slot, own, holds);
            }
            Expr::ForRange { slot, .. } => self.variable(slot, own, false),
            Expr::Inline(i) => {
                // It empties its own variables.
                i.lets.iter_mut().for_each(|(slot, _)| self.variable(slot, own, false));
                i.clear.iter_mut().for_each(|slot| self.variable(slot, own, false));
            }
            // The same goes for this one.
            Expr::Scoped(slots, _) => slots.iter_mut().for_each(|slot| self.variable(slot, own, false)),
            _ => {}
        }
        children(e, &mut |e| self.rename(e, own));
        if let Some(span) = own.span {
            spans(e, span);
        }
        match e {
            Expr::Load(p) | Expr::BuiltinMut(_, p, ..) | Expr::Assign(p, _) | Expr::AssignOp(p, ..) => {
                self.root(p, own);
            }
            Expr::ForRef(p, f) => {
                self.root(p, own);
                self.variable(&mut f.var, own, true);
                f.key.iter_mut().for_each(|k| self.variable(k, own, true));
            }
            Expr::For(_, f) => {
                self.variable(&mut f.var, own, true);
                f.key.iter_mut().for_each(|k| self.variable(k, own, true));
            }
            Expr::Call(_, c) | Expr::CallValue(_, c) | Expr::TraitCall(_, _, c) => {
                for a in &mut c.args {
                    if let Arg::Ref { place, .. } = a {
                        self.root(place, own);
                    }
                }
            }
            Expr::Closure(_, uses) => uses.iter_mut().for_each(|c| self.variable(&mut c.from, own, true)),
            Expr::Is(_, pat) | Expr::Unpack(pat, _) => self.pat(pat, own),
            Expr::Match(_, arms) => arms.iter_mut().for_each(|(p, ..)| self.pat(p, own)),
            Expr::AssignParts(d, _) => self.dest(d, own),
            _ => {}
        }
        self.fold(e, fold_cmp);
    }

    /// The code of a closure at a place where it is called. The arguments already are the caller's.
    fn closure(&mut self, id: u32, uses: &[(u32, u32, bool)], call: &mut Call, span: Span) -> Expr {
        let f = &self.prog.fns[id as usize];
        let mut body = f.body.clone();
        let (wraps, user) = (f.wraps, f.user);
        let State::Done(facts) = self.state[id as usize].clone() else {
            unreachable!("it was looked at before")
        };
        self.added += facts.size;
        let mut own = Own {
            to: vec![To::New; facts.uses.len()],
            clear: vec![],
            span: (!user).then_some(span),
        };
        let mut lets = Vec::new();
        for (from, to, by_ref) in uses {
            let to = *to as usize;
            if *by_ref || !facts.changed[to] && !facts.captured[to] {
                own.to[to] = To::Slot(*from);
            } else {
                let slot = self.slot();
                let steps = vec![];
                lets.push((slot, Expr::Load(Place { slot: *from, steps })));
                own.clear.push(slot);
                own.to[to] = To::Slot(slot);
            }
        }
        // What changes while the arguments are worked out.
        let mut changed = vec![false; self.slots as usize];
        Changed(&mut changed).call(call);
        for i in 0..call.args.len() {
            let p = call.order.get(i).map_or(i, |p| *p as usize);
            let value = match &mut call.args[p] {
                Arg::Value(Expr::Lit(l)) if !facts.changed[p] && !facts.captured[p] && !facts.lent[p] => {
                    own.to[p] = To::Lit(*l);
                    continue;
                }
                // It is a variable of the function that calls the closure, or not changed by it. Nor does
                // another argument change it.
                Arg::Value(Expr::Load(place))
                    if !facts.changed[p]
                        && !facts.captured[p]
                        && place.steps.is_empty()
                        && !changed[place.slot as usize]
                        && !uses.iter().any(|(from, _, by_ref)| *by_ref && *from == place.slot) =>
                {
                    own.to[p] = To::Slot(place.slot);
                    continue;
                }
                Arg::Value(e) => take(e),
                Arg::Ref { .. } => unreachable!("such calls are not counted in `called`"),
            };
            let slot = self.slot();
            if !self.plain(&value) {
                own.clear.push(slot);
            }
            lets.push((slot, value));
            own.to[p] = To::Slot(slot);
        }
        self.rename(&mut body, &mut own);
        Expr::Inline(Box::new(Inline {
            lets,
            body,
            clear: own.clear,
            wraps,
            returns: facts.returns,
        }))
    }

    /// `holds` tells whether it may have to be emptied in the end.
    fn variable(&mut self, slot: &mut u32, own: &mut Own, holds: bool) {
        let to = &mut own.to[*slot as usize];
        if let To::New = to {
            *to = To::Slot(self.slots);
            if holds {
                own.clear.push(self.slots);
            }
            self.slots += 1;
        }
        let To::Slot(new) = *to else {
            unreachable!("this variable is not a part of another")
        };
        *slot = new;
    }

    fn root(&mut self, p: &mut Place, own: &mut Own) {
        if let To::Part(slot, fields) = &own.to[p.slot as usize] {
            p.slot = *slot;
            p.steps.splice(0..0, fields.iter().map(|f| Step::Field(*f)));
        } else {
            self.variable(&mut p.slot, own, false);
        }
    }

    fn pat(&mut self, p: &mut Pat, own: &mut Own) {
        match p {
            Pat::Wild | Pat::Lit(_) | Pat::Const(_) | Pat::Regex(_) | Pat::ConstRegex(_) | Pat::Range(..) => {}
            Pat::Bind(slot) => self.variable(slot, own, true),
            Pat::Variant(_, parts) | Pat::Tuple(parts) | Pat::Or(parts) => {
                parts.iter_mut().for_each(|p| self.pat(p, own));
            }
        }
    }

    fn dest(&mut self, d: &mut Dest, own: &mut Own) {
        match d {
            // Its indices are among the children.
            Dest::Place(p) => self.root(p, own),
            Dest::Parts(parts) => parts.iter_mut().for_each(|d| self.dest(d, own)),
            Dest::Skip => {}
        }
    }

    /// The literal for a place in a variable that is this one. Only a duration such as `5s` has fields.
    fn part_of(&mut self, lit: u32, place: &Place) -> u32 {
        if place.steps.is_empty() {
            return lit;
        }
        let mut value = self.prog.pool[lit as usize].clone();
        for i in fields(place).expect("a duration cannot be indexed") {
            let Value::Struct(_, parts) = &value else {
                unreachable!("checked: it has fields")
            };
            value = parts[i as usize].clone();
        }
        self.prog.pool.push(value);
        self.prog.pool.len() as u32 - 1
    }

    fn plain(&self, e: &Expr) -> bool {
        match e {
            // A short text may become a longer one.
            Expr::Lit(l) => {
                let v = &self.prog.pool[*l as usize];
                v.is_plain() && v.text().is_none()
            }
            e => gives_plain(e),
        }
    }

    fn place(&mut self, p: &mut Place, own: &mut Own) {
        for s in &mut p.steps {
            if let Step::Index(e, _) = s {
                self.rename(e, own);
            }
        }
        self.root(p, own);
    }
}

fn part(slot: u32, fields: Vec<u32>) -> To {
    if fields.is_empty() {
        To::Slot(slot)
    } else {
        To::Part(slot, fields)
    }
}

/// The way into a variable, if it only has fields.
fn fields(p: &Place) -> Option<Vec<u32>> {
    let field = |s: &Step| match s {
        Step::Field(i) => Some(*i),
        Step::Index(..) => None,
    };
    p.steps.iter().map(field).collect()
}

fn facts(body: &mut Expr, slots: usize) -> Facts {
    let mut f = Facts {
        uses: vec![0; slots],
        called: vec![0; slots],
        changed: vec![false; slots],
        captured: vec![false; slots],
        lent: vec![false; slots],
        defaults: vec![false; slots],
        ..Facts::default()
    };
    Changed(&mut f.changed).expr(body);
    f.expr(body);
    f
}

impl Facts {
    fn expr(&mut self, e: &mut Expr) {
        self.size += 1;
        if let Expr::CallValue(f, call) = e
            && let Expr::Load(p) = &**f
            && call.args.iter().all(|a| matches!(a, Arg::Value(_)))
        {
            self.called[p.slot as usize] += 1;
        }
        match e {
            Expr::Yield(_) | Expr::Panics(..) | Expr::Caught(_) | Expr::Tasks(..) | Expr::Defer(..) => {
                self.fixed = true
            }
            Expr::Loop(_) | Expr::While(..) | Expr::For(..) | Expr::ForRef(..) | Expr::ForRange { .. } => {
                self.loops = true;
            }
            Expr::Return(_) | Expr::Try(_) => self.returns = true,
            Expr::Default(slot, _) => self.defaults[*slot as usize] = true,
            Expr::Closure(_, uses) => {
                for c in uses {
                    self.uses[c.from as usize] += 1;
                    self.captured[c.from as usize] = true;
                }
            }
            _ => {}
        }
        places(e, &mut |p, lent| {
            self.uses[p.slot as usize] += 1;
            self.lent[p.slot as usize] |= lent;
        });
        children(e, &mut |e| self.expr(e));
    }
}

/// Goes through the places that an expression names itself, and whether each is an argument.
pub fn places(e: &mut Expr, f: &mut dyn FnMut(&mut Place, bool)) {
    fn dest(d: &mut Dest, f: &mut dyn FnMut(&mut Place, bool)) {
        match d {
            Dest::Place(p) => f(p, false),
            Dest::Parts(parts) => parts.iter_mut().for_each(|d| dest(d, f)),
            Dest::Skip => {}
        }
    }
    match e {
        Expr::Load(p)
        | Expr::BuiltinMut(_, p, ..)
        | Expr::Assign(p, _)
        | Expr::AssignOp(p, ..)
        | Expr::ForRef(p, _) => f(p, false),
        Expr::AssignParts(d, _) => dest(d, f),
        Expr::Call(_, c) | Expr::CallValue(_, c) | Expr::TraitCall(_, _, c) => {
            for a in &mut c.args {
                if let Arg::Ref { place, .. } = a {
                    f(place, true);
                }
            }
        }
        _ => {}
    }
}

/// Goes through the expressions right inside another one.
pub fn children(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    places(e, &mut |p, _| {
        for s in &mut p.steps {
            if let Step::Index(e, _) = s {
                f(e);
            }
        }
    });
    match e {
        Expr::Unit
        | Expr::Missing
        | Expr::Lit(_)
        | Expr::Const(_)
        | Expr::Load(_)
        | Expr::Closure(..)
        | Expr::Continue(_)
        | Expr::Break(_, None) => {}
        Expr::Interp(pieces) => {
            for p in pieces {
                if let Piece::Expr(e) = p {
                    f(e);
                }
            }
        }
        Expr::Arr(es)
        | Expr::Tuple(es)
        | Expr::Variant(_, _, es)
        | Expr::Builtin(_, es, _)
        | Expr::BuiltinMut(_, _, es, _)
        | Expr::Block(es) => es.iter_mut().for_each(f),
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                f(k);
                f(v);
            }
        }
        Expr::Struct(_, fields) => fields.iter_mut().for_each(|(_, e)| f(e)),
        Expr::Call(_, c) | Expr::TraitCall(_, _, c) => values(c, f),
        Expr::CallValue(callee, c) => {
            f(callee);
            values(c, f);
        }
        Expr::Inline(i) => {
            i.lets.iter_mut().for_each(|(_, e)| f(e));
            f(&mut i.body);
        }
        Expr::Field(a, _)
        | Expr::Default(_, a)
        | Expr::Caught(a)
        | Expr::Tasks(_, a)
        | Expr::Scoped(_, a)
        | Expr::Not(a)
        | Expr::Is(a, _)
        | Expr::Neg(a, _)
        | Expr::Checked(a)
        | Expr::Unchecked(a)
        | Expr::Cast(a, ..)
        | Expr::Try(a)
        | Expr::Drop(a)
        | Expr::Let(_, a)
        | Expr::Unpack(_, a)
        | Expr::Loop(a)
        | Expr::Return(a)
        | Expr::Yield(a)
        | Expr::Break(_, Some(a))
        | Expr::Assign(_, a)
        | Expr::AssignParts(_, a)
        | Expr::AssignOp(_, _, a, _) => f(a),
        Expr::Index(a, b, _)
        | Expr::Binary(_, a, b, _)
        | Expr::Compare(_, a, b, ..)
        | Expr::And(a, b)
        | Expr::Or(a, b)
        | Expr::Defer(a, b)
        | Expr::While(a, b) => {
            f(a);
            f(b);
        }
        Expr::Range(a, b, _) | Expr::Assert(a, b, _) | Expr::Panics(a, b) => {
            f(a);
            b.iter_mut().for_each(|b| f(b));
        }
        Expr::If(c, a, b) => {
            f(c);
            f(a);
            b.iter_mut().for_each(|b| f(b));
        }
        Expr::Match(v, arms) => {
            f(v);
            for (_, guard, body) in arms {
                guard.iter_mut().for_each(&mut *f);
                f(body);
            }
        }
        Expr::For(over, l) => {
            f(over);
            f(&mut l.body);
        }
        Expr::ForRef(_, l) => f(&mut l.body),
        Expr::ForRange { lo, hi, body, .. } => {
            f(lo);
            f(hi);
            f(body);
        }
    }
}

fn values(c: &mut Call, f: &mut dyn FnMut(&mut Expr)) {
    for a in &mut c.args {
        if let Arg::Value(e) = a {
            f(e);
        }
    }
}

/// Gives an expression, without those in it, another place in the source.
fn spans(e: &mut Expr, to: Span) {
    places(e, &mut |p, _| {
        for s in &mut p.steps {
            if let Step::Index(_, span) = s {
                *span = to;
            }
        }
    });
    match e {
        Expr::Index(_, _, span)
        | Expr::Builtin(_, _, span)
        | Expr::BuiltinMut(_, _, _, span)
        | Expr::Binary(_, _, _, span)
        | Expr::Compare(_, _, _, _, span)
        | Expr::Assert(_, _, span)
        | Expr::Neg(_, span)
        | Expr::Cast(_, _, span)
        | Expr::AssignOp(_, _, _, span) => *span = to,
        Expr::Call(_, c) | Expr::CallValue(_, c) | Expr::TraitCall(_, _, c) => c.span = to,
        Expr::For(_, f) | Expr::ForRef(_, f) => f.span = to,
        _ => {}
    }
}

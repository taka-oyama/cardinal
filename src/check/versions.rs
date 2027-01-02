//! Makes versions of generic functions, one for each choice of types they are called with.
//!
//! Most generic code does not need this, as values know enough about themselves. But a value that
//! is still to be made does not, so `Json.decode<T>` has to know `T` before the program runs. So
//! does a number in the code that is a `T`, such as the `1` in `$x + 1`, or an `as T`. That
//! goes for the function it is in, for those that call it with a type parameter of their own, and
//! so on, up to code that names the types.
//!
//! An `==` in generic code works in any case, but has to look at everything if there can be a NaN. So such a
//! function gets another version for types without decimals, where values that share their data are equal
//! without a look at it. The function itself stays, for all other types and for calls that only the run
//! can tell more about.

use super::infer::{a_param, subst, type_args};
use super::*;
use crate::inline::children;
use crate::ir::{Builtin as B, Expr as E, Func, Pat, Shape};
use std::mem::take;

/// How often a function can be in the way to one of its own versions.
const MAX_NESTED: usize = 50;
/// How many parts the types of a version can have.
const MAX_PARTS: usize = 1000;

/// What the type parameters of a generic function are in a call of it.
pub(super) struct Used {
    pub types: Subst,
    pub span: Span,
}

/// Why a function cannot do without versions.
#[derive(Clone)]
struct Reason {
    /// A type that it must know, and where.
    ty: Ty,
    span: Span,
    /// What it does with the type.
    verb: &'static str,
}

const DECODE: &str = "decode";
const MAKE: &str = "make";

/// What a function has that only works if its type parameters are known.
#[derive(Default)]
struct Found {
    reasons: Vec<Reason>,
    calls: Vec<(Callee, u32)>,
    closures: Vec<u32>,
    /// The type parameters that decide how an `==` works.
    compared: Vec<u32>,
}

#[derive(Clone, Copy)]
enum Callee {
    Fn(u32),
    Trait(u32, u32),
}

/// A function whose code is still to be made.
struct New {
    id: u32,
    of: u32,
    known: Known,
}

/// What is known about the types in the code that is being changed.
struct Known {
    types: Subst,
    /// The call that needs this version, in code that names the types. There is none for such code
    /// itself.
    from: Option<Span>,
    /// The functions whose versions led to this one.
    within: Vec<u32>,
    /// Whether the types are those of the call. Otherwise they only say if they can hold a decimal, and one
    /// of these stands for all that do.
    exact: bool,
}

/// What stands for a type in such a version, by whether `==` looks at all of it.
fn stand_in(in_full: bool) -> Ty {
    if in_full { Ty::F64 } else { Ty::Bool }
}

struct Versions<'c, 'a> {
    c: &'c mut Checker<'a>,
    /// All functions, and then their closures and the versions.
    fns: Vec<Func>,
    /// Why each function needs versions, if it does.
    needs: Vec<Option<Reason>>,
    made: HashMap<u32, Vec<(Vec<Ty>, u32)>>,
    /// The type parameters of each function that decide how an `==` in it works, or in what it calls.
    compared: Vec<Vec<u32>>,
    /// The last one goes first.
    waiting: Vec<New>,
    error: Option<Diag>,
}

impl<'a> Checker<'a> {
    /// Notes the types in a call of a generic function, which may not be settled yet.
    pub(super) fn used(&mut self, s: &Subst, span: Span) -> Option<u32> {
        if s.is_empty() {
            return None;
        }
        let place = self.uses.len() as u32;
        self.uses.push(Used { types: s.clone(), span });
        self.cx.uses.push(place);
        Some(place)
    }

    pub(super) fn finish_uses(&mut self) {
        for place in take(&mut self.cx.uses) {
            let types = &self.uses[place as usize].types;
            let types = types.iter().map(|(p, t)| (*p, self.apply(t))).collect();
            self.uses[place as usize].types = types;
        }
    }

    /// Replaces the calls of functions that need versions, and adds these to `fns`.
    pub(super) fn make_versions(&mut self, fns: Vec<Func>) -> R<Vec<Func>> {
        let open_equal = |c: &Self| c.equals.iter().any(|t| !c.holds(t).open.is_empty());
        if self.open_decodes.is_empty() && self.open_lits.is_empty() && !open_equal(self) {
            return Ok(fns);
        }
        let mut v = Versions {
            c: self,
            needs: vec![],
            compared: vec![],
            fns,
            made: HashMap::new(),
            waiting: vec![],
            error: None,
        };
        v.find_needs();
        v.check_natives()?;
        v.run()?;
        Ok(v.fns)
    }

    /// The type parameters of a function that a type has for a trait, for this type.
    fn owner_types(&self, tid: u32, t: &Ty) -> Subst {
        let head = t.head().expect("only types with a head have traits");
        let params = &self.impls[&(tid, head)].arg_params;
        params.iter().copied().zip(type_args(t)).collect()
    }
}

impl Versions<'_, '_> {
    fn find_needs(&mut self) {
        self.needs = vec![None; self.fns.len()];
        let mut all = Vec::new();
        for f in 0..self.c.fns.len() {
            let mut found = Found::default();
            self.find(f, &mut found);
            self.needs[f] = found.reasons.first().cloned();
            all.push(found);
        }
        loop {
            let mut more = false;
            for (f, found) in all.iter().enumerate() {
                if self.needs[f].is_some() {
                    continue;
                }
                let call = (found.calls.iter()).find_map(|(callee, place)| Some((self.reason(*callee)?.verb, place)));
                if let Some((verb, place)) = call {
                    let used = &self.c.uses[*place as usize];
                    let open = used.types.values().find(|t| a_param(t).is_some());
                    self.needs[f] = open.map(|t| Reason {
                        ty: t.clone(),
                        span: used.span,
                        verb,
                    });
                    more = true;
                }
            }
            if !more {
                break;
            }
        }
        for (f, found) in all.iter().enumerate() {
            for c in &found.closures {
                self.needs[*c as usize] = self.needs[f].clone();
            }
        }
        self.find_compared(&all);
    }

    fn find_compared(&mut self, all: &[Found]) {
        self.compared = all.iter().map(|found| found.compared.clone()).collect();
        loop {
            let mut more = false;
            for (f, found) in all.iter().enumerate() {
                for (callee, place) in &found.calls {
                    for t in self.compared_in(*callee, &self.c.uses[*place as usize].types) {
                        for p in self.c.holds(&t).open {
                            if !self.compared[f].contains(&p) {
                                self.compared[f].push(p);
                                more = true;
                            }
                        }
                    }
                }
            }
            if !more {
                break;
            }
        }
    }

    /// The types that decide how an `==` works in a function that is called with these.
    fn compared_in(&self, callee: Callee, types: &Subst) -> Vec<Ty> {
        let Some((f, types)) = self.callee(callee, types.clone()) else {
            return vec![];
        };
        let params = self.compared.get(f as usize).into_iter().flatten();
        params.filter_map(|p| types.get(p).cloned()).collect()
    }

    /// The function that a call means, and the types to call it with. There is none for a method of a trait
    /// if only the run knows the type.
    fn callee(&self, callee: Callee, types: Subst) -> Option<(u32, Subst)> {
        match callee {
            Callee::Fn(f) => Some((f, types)),
            Callee::Trait(tid, m) => {
                types[&self.c.traits[tid as usize].self_param].head()?;
                Some(self.pick(tid, m, types))
            }
        }
    }

    /// Goes through the code of a function and of the closures in it.
    fn find(&mut self, f: usize, found: &mut Found) {
        let mut body = take(&mut self.fns[f].body);
        self.find_in(&mut body, found);
        self.fns[f].body = body;
    }

    fn find_in(&mut self, e: &mut E, found: &mut Found) {
        let call = match e {
            E::Call(f, call) => call.types.map(|t| (Callee::Fn(*f), t)),
            E::TraitCall(t, m, call) => call.types.map(|types| (Callee::Trait(*t, *m), types)),
            E::Lit(l) => self.c.fn_values.get(l).map(|(f, types)| (Callee::Fn(*f), *types)),
            _ => None,
        };
        let open = |(_, place): &(Callee, u32)| {
            let types = &self.c.uses[*place as usize].types;
            types.values().any(|t| a_param(t).is_some())
        };
        found.calls.extend(call.filter(open));
        literals(e, &mut |l| {
            let lit = self.c.open_lits.get(l);
            found.reasons.extend(lit.map(|(ty, _, span)| Reason {
                ty: ty.clone(),
                span: *span,
                verb: MAKE,
            }));
        });
        match e {
            E::Compare(_, _, _, Some(place), _) | E::Builtin(B::ArrContains(Some(place)), ..) => {
                found
                    .compared
                    .extend(self.c.holds(&self.c.equals[*place as usize]).open);
            }
            E::Builtin(B::JsonDecode(shape), ..) => {
                let decode = self.c.open_decodes.get(shape);
                found.reasons.extend(decode.map(|(ty, span)| Reason {
                    ty: ty.clone(),
                    span: *span,
                    verb: DECODE,
                }));
            }
            E::Closure(f, _) => {
                found.closures.push(*f);
                self.find(*f as usize, found);
            }
            _ => {}
        }
        children(e, &mut |e| self.find_in(e, found));
    }

    fn reason(&self, callee: Callee) -> Option<&Reason> {
        match callee {
            // The versions themselves need none.
            Callee::Fn(f) => self.needs.get(f as usize)?.as_ref(),
            Callee::Trait(tid, m) => {
                let mut impls = self.c.impl_fns.iter().filter(|((t, _), _)| *t == tid);
                impls.find_map(|(_, fns)| self.needs[fns[m as usize] as usize].as_ref())
            }
        }
    }

    fn callee_needs(&self, callee: Callee) -> bool {
        self.reason(callee).is_some()
    }

    /// Refuses versions of what the run calls by itself, as it only has the value to go by.
    fn check_natives(&self) -> R<()> {
        let body = self.c.body_trait();
        let any = &self.c.used_as_any;
        let impl_fns = self.c.impl_fns.iter().flat_map(|((t, _), fns)| match *t {
            ORD | CODEC | EQ => &fns[..1],
            t if Some(t) == body || any.contains(&t) => &fns[..],
            _ => &[],
        });
        let default_fns = any.iter().flat_map(|t| {
            self.c.traits[*t as usize]
                .methods
                .iter()
                .filter_map(|(_, default)| default.as_ref())
        });
        let found = impl_fns
            .chain(default_fns)
            .filter_map(|f| Some((*f, self.needs[*f as usize].as_ref()?)));
        let Some((f, Reason { ty, span, verb })) = found.min_by_key(|(_, r)| r.span.start) else {
            return Ok(());
        };
        let name = &self.c.fns[f as usize].name;
        let msg = format!(
            "`{name}` cannot {verb} a `{}`, as it only gets the value",
            self.c.show(ty)
        );
        Err(Diag::new(*span, msg).help(match *verb {
            DECODE => "decode before, and keep what you need in a field",
            _ => "convert to a type such as `float` first, as in `$x as float`",
        }))
    }

    fn run(&mut self) -> R<()> {
        // What needs no version stays as it is, except for its calls of what does.
        let plain = Known {
            types: Subst::new(),
            from: None,
            within: vec![],
            exact: true,
        };
        for f in 0..self.fns.len() {
            if self.needs[f].is_none() {
                let mut body = take(&mut self.fns[f].body);
                self.change(&mut body, &plain)?;
                self.fns[f].body = body;
            }
        }
        for i in 0..self.c.const_code.len() {
            let mut code = take(&mut self.c.const_code[i].0);
            self.change(&mut code, &plain)?;
            self.c.const_code[i].0 = code;
        }
        let mut shapes = 0;
        loop {
            if let Some(New { id, of, known }) = self.waiting.pop() {
                let mut body = self.fns[of as usize].body.clone();
                self.change(&mut body, &known)?;
                self.fns[id as usize].body = body;
            } else if shapes < self.c.shapes.len() {
                self.shape(shapes)?;
                shapes += 1;
            } else {
                break;
            }
        }
        // Nothing calls these any more.
        for (f, needs) in self.fns.iter_mut().zip(&self.needs) {
            if needs.is_some() {
                f.body = E::Unit;
            }
        }
        Ok(())
    }

    /// A shape may be read with a `decode` that needs a version, or with defaults that do.
    fn shape(&mut self, place: usize) -> R<()> {
        let mut shape = self.c.shapes[place].clone();
        let fns: Vec<&mut u32> = match &mut shape {
            Shape::As(_, decode) => vec![decode],
            Shape::Enum(_, variants) => variants.iter_mut().filter_map(|(_, make)| make.as_mut()).collect(),
            _ => return Ok(()),
        };
        for f in fns {
            if self.needs[*f as usize].is_none() {
                continue;
            }
            let ids = &self.c.shape_ids;
            let (t, _, span) = ids
                .iter()
                .find(|(_, i, _)| *i as usize == place)
                .expect("made for a type");
            let types = match self.c.shapes[place] {
                Shape::Enum(id, _) => {
                    let params = &self.c.adts[id as usize].params;
                    params.iter().copied().zip(type_args(t)).collect()
                }
                _ => self.c.owner_types(CODEC, t),
            };
            *f = self.version(*f, &types, *span, &[])?;
        }
        self.c.shapes[place] = shape;
        Ok(())
    }

    fn change(&mut self, e: &mut E, known: &Known) -> R<()> {
        self.expr(e, known);
        self.error.take().map_or(Ok(()), Err)
    }

    fn expr(&mut self, e: &mut E, known: &Known) {
        if self.error.is_some() {
            return;
        }
        if let Err(d) = self.one(e, known) {
            self.error = Some(d);
            return;
        }
        children(e, &mut |e| self.expr(e, known));
    }

    /// Changes an expression, but not those in it.
    fn one(&mut self, e: &mut E, known: &Known) -> R<()> {
        self.make_literals(e, known)?;
        self.quick_version(e, known);
        match e {
            E::Compare(_, _, _, Some(place), _) | E::Builtin(B::ArrContains(Some(place)), ..) => {
                let t = &self.c.equals[*place as usize];
                let new = subst(t, &known.types);
                if self.c.in_full(t) && !self.c.in_full(&new) {
                    self.c.equals.push(new);
                    *place = self.c.equals.len() as u32 - 1;
                }
            }
            E::Call(f, call) if self.callee_needs(Callee::Fn(*f)) => {
                let (types, from) = self.types(Callee::Fn(*f), call.types.expect("it is generic"), known)?;
                *f = self.version(*f, &types, from, &known.within)?;
                call.types = None;
            }
            E::TraitCall(tid, m, call) if self.callee_needs(Callee::Trait(*tid, *m)) => {
                let place = call.types.expect("`self` is a type parameter");
                let (types, from) = self.types(Callee::Trait(*tid, *m), place, known)?;
                let (f, types) = self.pick(*tid, *m, types);
                let f = match self.needs[f as usize] {
                    Some(_) => self.version(f, &types, from, &known.within)?,
                    None => f,
                };
                if let E::TraitCall(_, _, mut call) = take(e) {
                    call.types = None;
                    *e = E::Call(f, call);
                }
            }
            E::Lit(l) => {
                if let Some(&(f, types)) = self.c.fn_values.get(l)
                    && self.callee_needs(Callee::Fn(f))
                {
                    let (types, from) = self.types(Callee::Fn(f), types, known)?;
                    let f = self.version(f, &types, from, &known.within)?;
                    *e = self.c.fn_value(f);
                }
            }
            E::Builtin(B::JsonDecode(shape), ..) => {
                if let Some((t, span)) = self.c.open_decodes.get(shape) {
                    let (t, span) = (subst(t, &known.types), *span);
                    self.is_known(&t, span, DECODE)?;
                    *shape = self.c.shape(&t, 0, known.from.unwrap_or(span))?;
                }
            }
            // The closures of other code are in `fns` as well.
            E::Closure(f, _) if known.from.is_some() => {
                let mut new = self.fns[*f as usize].clone();
                self.change(&mut new.body, known)?;
                *f = self.fns.len() as u32;
                self.fns.push(new);
            }
            _ => {}
        }
        Ok(())
    }

    /// Has an expression call the version of a function whose `==` need not look at everything, if there is
    /// one for these types. What `needs` its types gets a version for them anyway.
    fn quick_version(&mut self, e: &mut E, known: &Known) {
        let (callee, place) = match e {
            E::Call(f, call) => (Callee::Fn(*f), call.types),
            E::TraitCall(t, m, call) => (Callee::Trait(*t, *m), call.types),
            E::Lit(l) => match self.c.fn_values.get(l) {
                Some((f, types)) => (Callee::Fn(*f), Some(*types)),
                None => return,
            },
            _ => return,
        };
        let Some(place) = place.filter(|_| !self.callee_needs(callee)) else {
            return;
        };
        let used = &self.c.uses[place as usize];
        if let Callee::Trait(tid, _) = callee {
            // What stands for a type has no methods.
            let t = &used.types[&self.c.traits[tid as usize].self_param];
            if !known.exact && t.head().is_none() {
                return;
            }
        }
        let types = used.types.iter().map(|(p, t)| (*p, subst(t, &known.types))).collect();
        let Some((of, types)) = self.callee(callee, types) else {
            return;
        };
        let Some(params) = self.compared.get(of as usize) else {
            return;
        };
        let in_full: Vec<(u32, bool)> = params
            .iter()
            .map(|p| (*p, types.get(p).is_none_or(|t| self.c.in_full(t))))
            .collect();
        if in_full.iter().all(|(_, in_full)| *in_full) {
            return;
        }
        let f = self.for_equal(of, &in_full, self.c.uses[place as usize].span);
        match e {
            E::Call(callee, call) => {
                *callee = f;
                call.types = None;
            }
            E::TraitCall(..) => {
                if let E::TraitCall(_, _, mut call) = take(e) {
                    call.types = None;
                    *e = E::Call(f, call);
                }
            }
            _ => *e = self.c.fn_value(f),
        }
    }

    /// The version of a function for types that can hold a decimal or not.
    fn for_equal(&mut self, of: u32, in_full: &[(u32, bool)], from: Span) -> u32 {
        let types: Subst = in_full.iter().map(|(p, full)| (*p, stand_in(*full))).collect();
        let list: Vec<Ty> = in_full.iter().map(|(p, _)| types[p].clone()).collect();
        let made = self.made.entry(of).or_default();
        if let Some((_, id)) = made.iter().find(|(types, _)| *types == list) {
            return *id;
        }
        let known = Known {
            types,
            from: Some(from),
            within: vec![],
            exact: false,
        };
        self.add_version(of, list, known)
    }

    fn add_version(&mut self, of: u32, list: Vec<Ty>, known: Known) -> u32 {
        let id = self.fns.len() as u32;
        self.made.entry(of).or_default().push((list, id));
        let f = &self.fns[of as usize];
        self.fns.push(Func {
            name: f.name.clone(),
            body: E::Unit,
            held: f.held.clone(),
            ..*f
        });
        self.waiting.push(New { id, of, known });
        id
    }

    /// Gives the literals of an expression the types that they have in this version.
    fn make_literals(&mut self, e: &mut E, known: &Known) -> R<()> {
        let mut result = Ok(());
        literals(e, &mut |l| {
            let Some((t, lit, span)) = self.c.open_lits.get(l) else {
                return;
            };
            let t = subst(t, &known.types);
            if let Err(d) = self.is_known(&t, *span, MAKE) {
                result = Err(d);
                return;
            }
            let value = lit.value(&t).expect("it fits every type it can have");
            self.c.pool.push(value);
            *l = self.c.pool.len() as u32 - 1;
        });
        result
    }

    /// The types in a call, and where the code is that names them.
    fn types(&self, callee: Callee, place: u32, known: &Known) -> R<(Subst, Span)> {
        let verb = self.reason(callee).map_or(DECODE, |r| r.verb);
        let used = &self.c.uses[place as usize];
        let types: Subst = (used.types.iter()).map(|(p, t)| (*p, subst(t, &known.types))).collect();
        for t in types.values() {
            self.is_known(t, used.span, verb)?;
        }
        Ok((types, known.from.unwrap_or(used.span)))
    }

    fn is_known(&self, t: &Ty, span: Span, verb: &str) -> R<()> {
        let Some(p) = a_param(t) else { return Ok(()) };
        // Only the closures in constants are in no function.
        let name = &self.c.params[p as usize].name;
        let msg = format!("a constant is the same for every version of its type, so it cannot {verb} a `{name}`");
        Err(Diag::new(span, msg).help("use a function"))
    }

    /// The function that a type has for a method of a trait, and the types to call it with.
    fn pick(&self, tid: u32, m: u32, types: Subst) -> (u32, Subst) {
        let info = &self.c.traits[tid as usize];
        let t = &types[&info.self_param];
        let head = t.head().expect("only types with a head have traits");
        let f = self.c.impl_fns[&(tid, head)][m as usize];
        // Those for operators have no methods of their own. What numbers have for these needs no types.
        let Some((sig, default)) = info.methods.get(m as usize) else {
            let known = self.c.impls.contains_key(&(tid, head));
            return (
                f,
                if known {
                    self.c.owner_types(tid, t)
                } else {
                    Subst::new()
                },
            );
        };
        if *default == Some(f) {
            return (f, types);
        }
        let own = &self.c.fns[f as usize];
        let mut out = self.c.owner_types(tid, t);
        let params = own.params[own.outer..].iter().zip(&sig.params[sig.outer..]);
        out.extend(params.map(|(p, of_trait)| (*p, types[of_trait].clone())));
        (f, out)
    }

    /// The version of a function for these types, whose code may only be made later.
    fn version(&mut self, of: u32, types: &Subst, from: Span, within: &[u32]) -> R<u32> {
        let sig = &self.c.fns[of as usize];
        let list: Vec<Ty> = sig.params.iter().map(|p| types[p].clone()).collect();
        let made = self.made.entry(of).or_default();
        if let Some((_, id)) = made.iter().find(|(types, _)| *types == list) {
            return Ok(*id);
        }
        let nested = within.iter().filter(|f| **f == of).count();
        if nested > MAX_NESTED || list.iter().map(parts).sum::<usize>() > MAX_PARTS {
            let msg = format!("this makes `{}` call itself with ever larger types", sig.name);
            return Err(Diag::new(from, msg).help("each of them would need a version of its own"));
        }
        let known = Known {
            types: types.clone(),
            from: Some(from),
            within: within.iter().copied().chain([of]).collect(),
            exact: true,
        };
        Ok(self.add_version(of, list, known))
    }
}

/// Calls `f` for the places in the pool of the literals in an expression, but not in those inside it.
fn literals(e: &mut E, f: &mut dyn FnMut(&mut u32)) {
    match e {
        E::Lit(l) | E::Cast(_, l, _) | E::Builtin(B::Parse(l), ..) => f(l),
        E::Is(_, p) | E::Unpack(p, _) => pattern_literals(p, f),
        E::Match(_, arms) => arms.iter_mut().for_each(|(p, ..)| pattern_literals(p, f)),
        _ => {}
    }
}

fn pattern_literals(p: &mut Pat, f: &mut dyn FnMut(&mut u32)) {
    match p {
        Pat::Wild | Pat::Bind(_) | Pat::Const(_) | Pat::ConstRegex(_) => {}
        Pat::Lit(l) | Pat::Regex(l) => f(l),
        Pat::Range(lo, hi, _) => lo.iter_mut().chain(hi).for_each(f),
        Pat::Variant(_, parts) | Pat::Tuple(parts) | Pat::Or(parts) => {
            parts.iter_mut().for_each(|p| pattern_literals(p, f));
        }
    }
}

/// How many types a type is made of.
fn parts(t: &Ty) -> usize {
    1 + type_args(t).iter().map(parts).sum::<usize>()
}

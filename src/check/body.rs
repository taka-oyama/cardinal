//! Checks function bodies.

use super::exhaustive::{Cover, Cut};
use super::infer::{VarKind, subst};
use super::*;
use crate::ast::{Arm, BinOp, Block, Closure, Expr, ExprKind, Iter, Pat, PatKind, Stmt, TryKind};
use crate::deep::share;
use crate::ir::Expr as E;
use crate::value::FnVal;

/// State for the function being checked, shared with the closures inside it.
#[derive(Default)]
pub(super) struct FnCx {
    pub vars: Vec<infer::Var>,
    pub needs: Vec<(Ty, Need, Span)>,
    /// Types with an `Iter<..>` as a bound, and what their items must be.
    pub items: Vec<(Ty, Ty, Span)>,
    lits: Vec<(u32, Ty, Lit, Span)>,
    /// The shapes that `Json.decode` needs, by the type it makes.
    pub decodes: Vec<(u32, Ty, Span)>,
    pub reflected: Vec<reflect::Reflected>,
    /// The places of its calls of generic functions in `Checker::uses`.
    pub uses: Vec<u32>,
    /// The types of the math in each `checked` and `unchecked`.
    overflows: Vec<(Vec<Ty>, bool, Span)>,
    types: Scope,
    /// Where a comparison is whose two sides an `assert` shows, so that it must stay one.
    pub shown: Option<Span>,
    /// What each `==` compares: the place in `Checker::equals`, and where it is.
    pub equals: Vec<(u32, Span)>,
    in_test: bool,
    /// Variables of `is` patterns that can no longer be used.
    gone: Vec<String>,
    /// The parameters that the default being checked cannot use, as they come after it.
    later: Vec<String>,
    /// The innermost function or closure.
    f: Frame,
    /// The ones around it, innermost last.
    outer: Vec<Frame>,
}

#[derive(Default)]
struct Frame {
    locals: Vec<Local>,
    /// Innermost last. Maps a name without its prefix to a local.
    scopes: Vec<HashMap<String, u32>>,
    /// Variables of the enclosing frame that a closure uses: their slot there and here.
    captures: Vec<(u32, u32)>,
    /// A closure that only runs during the call it is passed to, so it can change those variables.
    immediate: bool,
    /// The parts of variables it uses.
    uses: Vec<Use>,
    ret: Ty,
    loops: Vec<Loop>,
    /// Places a `for &@x in &@place` loop is changing.
    borrowed: Vec<(u32, Path)>,
    /// What this is the value of, if it is one that is worked out before the program runs.
    fixed: Option<&'static str>,
    /// The types of the math so far in the innermost `checked` or `unchecked`.
    math: Option<Vec<Ty>>,
    /// Whether that one is an `unchecked`.
    wraps: bool,
    /// What `yield` gives, in a function that uses it.
    yields: Option<Ty>,
    /// Whether this is in the default of a parameter, which cannot leave the function.
    in_default: bool,
    /// Whether this is the code of a task.
    is_task: bool,
    /// The slot that tells the run which tasks belong to it, once it has some, and the scope for that.
    tasks: Option<u32>,
    tasks_scope: usize,
    /// Whether this is in a `panics?`, which has tasks of its own.
    in_panics: bool,
}

/// What `Frame::tasks` is called in its scope. No variable can have this name.
const TASKS: &str = "spawn {";

/// When a closure runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Runs {
    /// During the call that it is passed to, so it can change the variables around it.
    Now,
    Later,
    /// As a task.
    AsTask,
}

#[derive(Clone)]
struct Local {
    mutable: bool,
    /// A closure's copy of a variable outside it.
    captured: bool,
    /// Whether that closure is the code of a task.
    in_task: bool,
    /// What only the function has that it is lent to: a `&` parameter, or the variable of a `&` loop.
    lent: bool,
    /// A function that may only be used until the call ends.
    immediate: bool,
    ty: Ty,
}

/// A place a call uses while it runs, and whether it changes it.
type Use = (u32, Path, bool);

/// What a method call on a value can mean.
#[derive(Clone, Copy)]
enum Version {
    /// A method of a trait, by its number there.
    Trait(usize),
    /// The function of a trait for this type.
    Added(u32),
    /// A function that the type has in any case.
    Own(u32),
}

#[derive(Default)]
struct Loop {
    label: Option<String>,
    /// It is a `loop`, so a `break` may give a value.
    gives: bool,
    breaks: bool,
    /// The type of the value, once known.
    ty: Option<Ty>,
}

#[derive(Clone, Copy)]
pub(super) enum Lit {
    Int { neg: bool, value: u128 },
    Float(f64),
    Zero,
}

impl Lit {
    /// The literal as a value of this type, if it fits.
    pub(super) fn value(self, ty: &Ty) -> Option<Value> {
        Some(match (self, ty) {
            (Lit::Int { neg, value }, Ty::Int(it)) => Value::int(*it, it.join_parts(neg, value)?),
            // For a `Num`, where only small ones are allowed.
            (Lit::Int { neg: false, value }, Ty::F32) => Value::F32(value as f32),
            (Lit::Int { neg: false, value }, Ty::F64) => Value::F64(value as f64),
            (Lit::Float(f), Ty::F32) if (f as f32).is_finite() => Value::F32(f as f32),
            (Lit::Float(f), Ty::F64) if f.is_finite() => Value::F64(f),
            (Lit::Float(_), _) => return None,
            (_, Ty::Int(it)) => Value::int(*it, 0),
            (_, Ty::F32) => Value::F32(0.0),
            (_, Ty::F64) => Value::F64(0.0),
            (_, Ty::Bool) => Value::Bool(false),
            (_, Ty::Char) => Value::Char('\0'),
            (_, Ty::Uuid) => Value::Uuid(Default::default()),
            (_, Ty::Dur) => Value::Dur(Default::default()),
            (_, Ty::Instant) => Value::Instant(Default::default()),
            _ => unreachable!("literal of type {ty:?}"),
        })
    }

    /// Whether it fits whatever number type a type parameter turns out to be.
    fn fits_all(self, float: bool) -> bool {
        match float {
            true => self.value(&Ty::F32).is_some() && self.value(&Ty::F64).is_some(),
            false => IntTy::ALL.iter().all(|t| self.value(&Ty::Int(*t)).is_some()),
        }
    }
}

/// The way into a variable as far as the checker knows it. `None` is an index.
type Path = Vec<Option<u32>>;

#[derive(PartialEq, Eq)]
enum Overlap {
    No,
    /// Depends on the indices.
    Maybe,
    Yes,
}

fn overlap(a: &Path, b: &Path) -> Overlap {
    let mut maybe = false;
    for (x, y) in a.iter().zip(b) {
        match (x, y) {
            (Some(x), Some(y)) if x != y => return Overlap::No,
            (Some(_), Some(_)) => {}
            _ => maybe = true,
        }
    }
    if maybe { Overlap::Maybe } else { Overlap::Yes }
}

struct PlaceInfo {
    ir: ir::Place,
    path: Path,
    ty: Ty,
    /// The variable, as written.
    root: String,
    mutable: bool,
    captured: bool,
    in_task: bool,
}

enum Operand {
    Place(PlaceInfo),
    /// Its last part is the constant it comes from, if any.
    Value(E, Ty, Option<String>),
}

/// What is known so far about the steps under a `try`.
struct Chain {
    kind: TryKind,
    /// Whether one of them went on with the value inside an `option` or `result`.
    opened: bool,
    /// For `try?`: the steps that may end it early, the variant that goes on and the slot for what
    /// it holds.
    exits: Vec<(E, u32, u32)>,
}

/// What the surrounding code does with an expression's value.
#[derive(Clone)]
pub(super) enum Want {
    Any,
    Ty(Ty),
    Nothing,
}

/// Refuses names in front of arguments, for what has no names for them.
pub(super) fn no_names(what: &str, args: &[ast::Arg]) -> R<()> {
    match args.iter().find_map(|a| a.name.as_ref()) {
        Some(n) => Err(Diag::new(n.span, format!("the arguments of `{what}` have no names"))
            .help("it takes them by position only")),
        None => Ok(()),
    }
}

/// Where the field with this name is in a variant. There are no `fields` if they have no names.
fn field_at(variant: &str, fields: &[String], name: &ast::Ident) -> R<usize> {
    if fields.is_empty() {
        return Err(Diag::new(name.span, format!("what `{variant}` holds has no names")).help("go by position instead"));
    }
    fields.iter().position(|f| *f == name.name).ok_or_else(|| {
        let names: Vec<String> = fields.iter().map(|f| format!("`{f}`")).collect();
        Diag::new(name.span, format!("`{variant}` has no field `{}`", name.name))
            .help(format!("it has {}", names.join(", ")))
    })
}

fn wrong_count(name: &str, least: usize, most: usize, got: usize, span: Span) -> Diag {
    let s = if most == 1 { "" } else { "s" };
    let takes = if least == most {
        most.to_string()
    } else {
        format!("{least} to {most}")
    };
    Diag::new(span, format!("`{name}` takes {takes} argument{s}, found {got}"))
}

/// A parameter's mode as far as callers care: whether a value is mutable inside is private.
pub(super) fn caller_mode(m: ast::Mode) -> ast::Mode {
    ast::Mode {
        mutable: m.by_ref && m.mutable,
        ..m
    }
}

fn no_type_args(name: &ast::Ident, targs: &[TypeExpr]) -> R<()> {
    if !targs.is_empty() {
        return err(name.span, format!("`{}` takes no type arguments", name.name));
    }
    Ok(())
}

/// A `seq` may be used after the call that made it, so it cannot hold references or immediate functions.
fn no_refs(params: impl Iterator<Item = (ast::Mode, Span)>) -> R<()> {
    for (mode, span) in params {
        if mode.by_ref {
            return Err(Diag::new(span, "a function that uses `yield` cannot take a reference")
                .help("the `seq` may be used after the call ends, so pass the value"));
        }
        if mode.immediate {
            return Err(Diag::new(
                span,
                "a function that uses `yield` calls this later, so it must be `deferred`",
            )
            .help("write its type as `deferred fn(..)`"));
        }
    }
    Ok(())
}

/// Runs `first` before `body`, which gives the value.
fn after(mut first: Vec<E>, body: E) -> E {
    if first.is_empty() {
        return body;
    }
    first.push(body);
    E::Block(first)
}

/// Code that has tasks, if it does.
fn with_tasks(slot: Option<u32>, code: E) -> E {
    match slot {
        Some(slot) => E::Tasks(slot, Box::new(code)),
        None => code,
    }
}

/// What a range of patterns covers, or `None` if nothing is in it.
fn range_cover(lo: Option<&Pat>, hi: Option<&Pat>, inclusive: bool) -> Option<Cover> {
    let order = match (lo.map(|p| &p.kind), hi.map(|p| &p.kind)) {
        (Some(PatKind::Float(a, _)), Some(PatKind::Float(b, _))) => a.partial_cmp(b),
        (Some(PatKind::Char(a)), Some(PatKind::Char(b))) => Some(a.cmp(b)),
        _ => None,
    };
    if let Some(o) = order {
        return (o.is_lt() || inclusive && o.is_eq()).then_some(Cover::Literal);
    }
    let cut = |p: Option<&Pat>, none| match p.map(|p| &p.kind) {
        Some(PatKind::Int { value, neg, .. }) => Some(Cut::before(*neg, *value)),
        Some(_) => None,
        None => Some(none),
    };
    let (Some(from), Some(to)) = (cut(lo, Cut::START), cut(hi, Cut::END)) else {
        return Some(Cover::Literal);
    };
    let to = if inclusive && hi.is_some() { to.next() } else { to };
    (from < to).then_some(Cover::Ints(from, to))
}

/// Whether a loop variable is `&@x`, alone or as a map's value.
fn changes(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Ref { mutable, .. } => *mutable,
        PatKind::Tuple(parts) => parts.last().is_some_and(changes),
        _ => false,
    }
}

/// Checks that a loop's `&` is on both sides of the `in`, or on neither.
fn loop_ref(p: &Pat, by_ref: bool) -> R<()> {
    match &p.kind {
        PatKind::Tuple(_) if by_ref => Err(Diag::new(p.span, "a tuple in a `&` loop cannot be taken apart")
            .help("name the whole tuple, as in `for &@pair in &@pairs`, and use `@pair.0`")),
        PatKind::Ref { .. } if !by_ref => Err(both_refs(p.span)),
        PatKind::Ref { .. } | PatKind::Tuple(_) => Ok(()),
        _ if by_ref => Err(both_refs(p.span)),
        _ => Ok(()),
    }
}

fn both_refs(span: Span) -> Diag {
    Diag::new(
        span,
        "`&` must be on both the loop variable and what it loops over, or neither",
    )
    .help("write `for &@x in &@xs` or `for $x in $xs`")
}

fn no_else(span: Span) -> Diag {
    Diag::new(span, "this `if` needs an `else`, because its value is used")
}

fn not_deferred(name: &str, span: Span) -> Diag {
    Diag::new(
        span,
        format!("`{name}` may not be used after this call, so it can only be called or passed on"),
    )
    .help(format!("to keep it, mark the parameter: `{name}: deferred fn(..)`"))
}

impl<'a> Checker<'a> {
    // ---- whole functions and constants ----

    pub(super) fn check_fn(&mut self, job: &Job<'a>) -> R<ir::Func> {
        let sig = self.fns[job.fid as usize].clone();
        self.file = job.file;
        self.cx = FnCx {
            types: job.scope.clone(),
            in_test: self.tests.iter().any(|t| t.func == job.fid),
            ..FnCx::default()
        };
        self.cx.f.ret = sig.ret.clone();
        self.cx.f.scopes.push(HashMap::new());
        let mut inputs = sig.inputs.iter();
        let mut slots = Vec::new();
        if let Some((_, span)) = job.func.self_mode {
            let (mode, ty) = inputs.next().expect("self is the first input");
            let slot = self.declare_local("self", mode.mutable, ty.clone(), span)?;
            self.cx.f.locals[slot as usize].lent = mode.by_ref;
        }
        for (p, (mode, ty)) in job.func.params.iter().zip(inputs) {
            let slot = self.declare_local(&p.name.name, mode.mutable, ty.clone(), p.name.span)?;
            let local = &mut self.cx.f.locals[slot as usize];
            (local.immediate, local.lent) = (mode.immediate, mode.by_ref);
            slots.push((p, slot, ty));
        }
        let mut parts = Vec::new();
        for (i, (p, slot, ty)) in slots.into_iter().enumerate() {
            let default = match &p.default {
                _ if job.default_of.is_some() => None,
                Some(d) if job.methods.is_empty() => Some(self.default_value(job.func, i, d, ty)?),
                _ => {
                    let mut methods = job.methods.iter();
                    methods.find_map(|(tid, m)| self.trait_default(*tid, *m, i, &sig, p.name.span))
                }
            };
            parts.extend(default.map(|e| E::Default(slot, Box::new(e))));
            if let Some(pat) = &p.pat {
                parts.push(self.unpack_slot(pat, slot, ty)?);
            }
        }
        if let Some(i) = job.default_of {
            let value = job.func.params[i].default.as_ref().expect("queued for its default");
            let value = self.default_value(job.func, i, value, &sig.ret)?;
            self.finish()?;
            return Ok(ir::Func {
                generator: false,
                wraps: false,
                user: job.func.name.span.start >= self.user_start,
                slots: self.cx.f.locals.len() as u32,
                held: self.held(&self.cx.f),
                body: after(parts, value),
            });
        }
        if job.func.yields {
            let Ty::Adt(SEQ, item) = &sig.ret else {
                let span = job.func.ret.as_ref().map_or(job.func.name.span, |t| t.span);
                return Err(
                    Diag::new(span, format!("`{}` uses `yield`, so it must return a `seq`", sig.name))
                        .help("write `: seq<T>`, where `T` is the type of what it yields"),
                );
            };
            let own = job.func.self_mode.into_iter();
            no_refs(own.chain(job.func.params.iter().map(|p| (p.mode, p.name.span))))?;
            self.cx.f.yields = Some(item[0].clone());
            self.cx.f.ret = Ty::Unit;
        }
        let want = if self.cx.f.ret == Ty::Unit {
            Want::Nothing
        } else {
            Want::Ty(sig.ret.clone())
        };
        let body = match (job.makes, &job.func.body) {
            (Some((id, v)), _) => {
                let fields = 0..sig.inputs.len() as u32;
                E::Variant(id, v, fields.map(|slot| self.load_fn(slot).0).collect())
            }
            (None, Some(body)) => self.block(body, &want)?.0,
            (None, None) => self.value_fn(job),
        };
        let body = with_tasks(self.cx.f.tasks, after(parts, body));
        self.finish()?;
        Ok(ir::Func {
            generator: job.func.yields,
            wraps: false,
            user: job.func.name.span.start >= self.user_start,
            slots: self.cx.f.locals.len() as u32,
            held: self.held(&self.cx.f),
            body,
        })
    }

    /// Which variables of a function may hold an `http.Session`.
    fn held(&self, f: &Frame) -> Vec<bool> {
        let Some(kept) = self.http_type("Kept") else {
            return vec![];
        };
        f.locals
            .iter()
            .map(|l| self.may_hold(&l.ty, kept, &mut vec![]))
            .collect()
    }

    /// Whether a value of this type may have one of the struct `inner` in it.
    fn may_hold(&self, t: &Ty, inner: u32, seen: &mut Vec<u32>) -> bool {
        match self.shallow(t) {
            Ty::Adt(SEQ, _) => true,
            Ty::Adt(id, args) => {
                if id == inner || args.iter().any(|t| self.may_hold(t, inner, seen)) {
                    return true;
                }
                if seen.contains(&id) {
                    return false;
                }
                seen.push(id);
                match &self.adts[id as usize].kind {
                    AdtKind::Struct(f) => f.iter().any(|(_, t)| self.is_known_to_hold(t, inner, seen)),
                    AdtKind::Enum(v) => v
                        .iter()
                        .flat_map(|(_, t)| t)
                        .any(|t| self.is_known_to_hold(t, inner, seen)),
                }
            }
            Ty::Arr(t) => self.may_hold(&t, inner, seen),
            Ty::Map(k, v) => self.may_hold(&k, inner, seen) || self.may_hold(&v, inner, seen),
            Ty::Tuple(parts) => parts.iter().any(|t| self.may_hold(t, inner, seen)),
            // Nothing in the type tells what a closure has copied.
            Ty::Fn(..) | Ty::Param(_) | Ty::Var(_) => true,
            _ => false,
        }
    }

    /// The same for a type in a declaration, whose own type parameters are looked at where it is used.
    fn is_known_to_hold(&self, t: &Ty, inner: u32, seen: &mut Vec<u32>) -> bool {
        !matches!(t, Ty::Param(_)) && self.may_hold(t, inner, seen)
    }

    /// Whether this is the type of a parameter that takes any type with a trait, in a built-in module.
    /// Its default can be a `str`, which its type then is for a call that leaves it out.
    fn is_open(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Param(p) if self.params[*p as usize].unnamed) && self.in_built_in()
    }

    /// Checks the default of a function's parameter number `i`, which can use the ones before it.
    fn default_value(&mut self, func: &'a ast::Fn, i: usize, value: &'a Expr, ty: &Ty) -> R<E> {
        let all = self.cx.f.scopes[0].clone();
        self.cx.later = func.params[i..].iter().map(|p| p.name.name.clone()).collect();
        for name in &self.cx.later {
            self.cx.f.scopes[0].remove(name);
        }
        self.cx.f.in_default = true;
        let want = if self.is_open(ty) { Ty::Str } else { ty.clone() };
        let (e, _) = self.expr(value, &Want::Ty(want))?;
        self.cx.f.in_default = false;
        self.cx.later.clear();
        self.cx.f.scopes[0] = all;
        Ok(e)
    }

    /// The default that a trait gives parameter number `i` of its method `m`, if it does. It comes
    /// from a method of its own, which takes the parameters before that one.
    fn trait_default(&mut self, tid: u32, m: u32, i: usize, sig: &Sig, span: Span) -> Option<E> {
        let info = &self.traits[tid as usize];
        let methods = &info.methods;
        let of = &methods[m as usize].0;
        if !of.named.get(i).is_some_and(|(_, optional)| *optional) {
            return None;
        }
        let name = default_method(&of.name, i);
        let m = methods.iter().position(|(m, _)| m.name == name);
        let args = sig.inputs[..=i].iter().enumerate().map(|(slot, (mode, _))| {
            let place = ir::Place {
                slot: slot as u32,
                steps: vec![],
            };
            match mode.by_ref {
                true => ir::Arg::Ref {
                    place,
                    mutable: mode.mutable,
                },
                false => ir::Arg::Value(E::Load(place)),
            }
        });
        let args = args.collect();
        // What the type parameters of the trait's method are here.
        let own = sig.params[sig.outer..].iter().map(|p| Ty::Param(*p));
        let mut types: Subst = of.params[of.outer..].iter().copied().zip(own).collect();
        types.insert(info.self_param, sig.inputs[0].1.clone());
        let call = ir::Call {
            args,
            types: self.used(&types, span),
            ..call_of(span)
        };
        Some(E::TraitCall(
            tid,
            m.expect("declared with the trait") as u32,
            Box::new(call),
        ))
    }

    /// Refuses to leave the function from the default of a parameter.
    fn not_in_default(&self, word: &str, span: Span) -> R<()> {
        if self.cx.f.in_default {
            return err(
                span,
                format!("`{word}` cannot leave the function from the default of a parameter"),
            );
        }
        Ok(())
    }

    pub(super) fn check_consts(&mut self) {
        let mut failed = Vec::new();
        for id in 0..self.consts.len() as u32 {
            let span = self.consts[id as usize].decl.name.span;
            if let Err(d) = self.constant(id, span) {
                self.diags.push(d.clone());
                failed.push((id, d));
            }
        }
        for (id, d) in failed {
            if matches!(self.consts[id as usize].state, ConstState::New) {
                self.consts[id as usize].state = ConstState::Failed(d);
            }
        }
    }

    /// The constant that a path names, as `LIMIT`, `shop.LIMIT` or `Player.MAX_HP` do.
    fn find_const(&self, path: &str) -> Option<u32> {
        self.look(&self.const_names, names::ItemKind::Const, path).or_else(|| {
            let (type_, name) = path.rsplit_once('.')?;
            self.type_const(self.head_named(type_)?, name)
        })
    }

    /// The constant of a type that this file means by a name. One of its own module goes first, and
    /// those that other modules add in an `extend` do not count.
    fn type_const(&self, head: Head, name: &str) -> Option<u32> {
        let all = self.type_consts.get(&(head, name.into()))?;
        let own = |id: &&u32| self.in_module_of(**id);
        all.iter()
            .find(own)
            .or_else(|| all.iter().find(|id| !self.consts[**id as usize].added))
            .copied()
    }

    fn in_module_of(&self, constant: u32) -> bool {
        self.is_inside(self.names[self.consts[constant as usize].file].prefix())
    }

    /// Whether the current file can use a constant.
    pub(super) fn sees_const(&self, id: u32) -> bool {
        let c = &self.consts[id as usize];
        c.file == PRELUDE || !c.added && c.decl.public || self.in_module_of(id)
    }

    /// Refuses a constant of a type that is private to another module.
    fn reach_const(&self, id: u32, span: Span) -> R<()> {
        if self.sees_const(id) {
            return Ok(());
        }
        let c = &self.consts[id as usize];
        let (name, module) = (&c.decl.name.name, &self.names[c.file]);
        Err(self.private(&format!("`{name}`"), module.prefix(), &format!("const {name}"), span))
    }

    /// Refuses a method that is private to another module.
    pub(super) fn reach_fn(&self, fid: u32, span: Span) -> R<()> {
        match self.private_fns.get(&fid) {
            Some(module) if !self.is_inside(module) => {
                let name = &self.fns[fid as usize].name;
                Err(self.private(&format!("`{name}`"), module, &format!("fn {name}"), span))
            }
            _ => Ok(()),
        }
    }

    /// Refuses a field that is private to another module.
    fn reach_field(&self, adt: u32, name: &ast::Ident) -> R<()> {
        let adt = &self.adts[adt as usize];
        if !adt.private.contains(&name.name) || self.is_inside(&adt.module) {
            return Ok(());
        }
        let what = format!("the field `{}` of `{}`", name.name, adt.name);
        Err(self.private(&what, &adt.module, &name.name, name.span))
    }

    /// Where the code of a constant is, and its type. Constants can stand in any order, so one
    /// that is not checked yet is checked now.
    fn constant(&mut self, id: u32, span: Span) -> R<(E, Ty)> {
        let c = &mut self.consts[id as usize];
        let ast::Const { name, ty, value, .. } = c.decl;
        match std::mem::replace(&mut c.state, ConstState::Open) {
            ConstState::New => {}
            ConstState::Open => return err(span, format!("the constant `{}` needs its own value", name.name)),
            ConstState::Failed(d) => {
                c.state = ConstState::Failed(d.clone());
                return Err(d);
            }
            ConstState::Done(i, ty) => {
                c.state = ConstState::Done(i, ty.clone());
                return Ok((E::Const(i), ty));
            }
        }
        let (file, types) = (c.file, c.types.clone());
        let result = self.fixed(file, types, "a constant", |c| c.const_value(ty, value));
        self.consts[id as usize].state = ConstState::New;
        let (i, ty) = result?;
        self.consts[id as usize].state = ConstState::Done(i, ty.clone());
        Ok((E::Const(i), ty))
    }

    /// Checks a value that is worked out before the program runs. Gives the place of its code and
    /// its type.
    pub(super) fn fixed(
        &mut self,
        file: usize,
        types: Scope,
        what: &'static str,
        check: impl FnOnce(&mut Self) -> R<(E, Ty)>,
    ) -> R<(u32, Ty)> {
        let outer = (std::mem::replace(&mut self.file, file), std::mem::take(&mut self.cx));
        self.cx.types = types;
        self.cx.f.fixed = Some(what);
        self.cx.f.scopes.push(HashMap::new());
        let result = check(self);
        let slots = self.cx.f.locals.len() as u32;
        (self.file, self.cx) = outer;
        let (code, ty) = result?;
        self.const_code.push((code, slots));
        Ok((self.const_code.len() as u32 - 1, ty))
    }

    /// The value in `#[..]`. A struct without fields can stand there by its name alone.
    pub(super) fn attribute_value(&mut self, e: &'a Expr) -> R<(E, Ty)> {
        let (value, ty) = match self.path_in_front(e) {
            Some(p) if self.find_adt(&p.name).is_some() => self.struct_lit(&p, &[], &Want::Any, e.span)?,
            Some(p) => return Err(self.no_such_path(&p)),
            None => self.expr(e, &Want::Any)?,
        };
        self.finish()?;
        Ok((value, self.apply(&ty)))
    }

    fn const_value(&mut self, ty: &TypeExpr, value: &'a Expr) -> R<(E, Ty)> {
        let span = ty.span;
        let ty = self.lower_here(ty)?;
        if infer::has_param(&ty) {
            return err(
                span,
                format!(
                    "a constant is the same for every version of its type, so it cannot be a `{}`",
                    self.show(&ty)
                ),
            );
        }
        self.typed_value(ty, value)
    }

    /// Checks a value of a known type that nothing else belongs to.
    pub(super) fn typed_value(&mut self, ty: Ty, value: &'a Expr) -> R<(E, Ty)> {
        let (e, _) = self.expr(value, &Want::Ty(ty.clone()))?;
        self.finish()?;
        Ok((e, ty))
    }

    /// Settles what inference left open once the whole body is known.
    fn finish(&mut self) -> R<()> {
        // The numbers in `Raw.new([137, 80], ..)` are bytes.
        for i in 0..self.cx.needs.len() {
            if let (t, Need::Bound(Bound::Bytes), _) = &self.cx.needs[i]
                && let Ty::Arr(item) = self.shallow(t)
            {
                self.unify(&item, &Ty::Int(IntTy::U8));
            }
        }
        self.link_items(None)?;
        for v in 0..self.cx.vars.len() as u32 {
            self.default_var(v);
        }
        for v in &self.cx.vars {
            if v.bound.is_none() {
                return Err(Diag::new(v.span, "the type of this cannot be inferred").help("add a type annotation"));
            }
        }
        for (t, need, span) in std::mem::take(&mut self.cx.needs) {
            self.require(&self.apply(&t), need, span)?;
        }
        for (i, t, lit, span) in std::mem::take(&mut self.cx.lits) {
            let t = self.apply(&t);
            if let Ty::Param(p) = t {
                if self.is_float(&t) && !lit.fits_all(true) {
                    return Err(
                        Diag::new(span, "this number does not fit in `f32`, which the type may be")
                            .help("take it as a parameter, or use `f64`"),
                    );
                }
                if !self.is_float(&t) && !lit.fits_all(false) {
                    let d = Diag::new(span, "this number does not fit in every integer type");
                    return Err(d.help(match &self.params[p as usize] {
                        p if p.unnamed => {
                            format!(
                                "0 to 127 do; for others, write `<T: {}>` and put `as T` after the number",
                                p.name
                            )
                        }
                        p => format!(
                            "0 to 127 do; `as {}` after another one stops the program if it does not fit",
                            p.name
                        ),
                    }));
                }
                self.open_lits.insert(i, (t, lit, span));
                continue;
            }
            let Some(value) = lit.value(&t) else {
                return err(span, format!("this number does not fit in `{}`", self.show(&t)));
            };
            self.pool[i as usize] = value;
        }
        self.finish_overflows()?;
        self.finish_equals()?;
        self.finish_types()?;
        self.finish_uses();
        self.finish_decodes()
    }

    pub(super) fn lower_here(&mut self, t: &TypeExpr) -> R<Ty> {
        let scope = std::mem::take(&mut self.cx.types);
        let ty = self.lower(t, &scope);
        self.cx.types = scope;
        for (t, b, span) in std::mem::take(&mut self.type_needs) {
            self.need(&t, Need::Bound(b), span);
        }
        ty
    }

    fn lit(&mut self, ty: Ty, lit: Lit, span: Span) -> u32 {
        self.pool.push(Value::Unit);
        let i = self.pool.len() as u32 - 1;
        self.cx.lits.push((i, ty, lit, span));
        i
    }

    /// A pooled zero of `ty`, which tells the interpreter the type to convert to.
    pub(super) fn zero(&mut self, ty: &Ty, span: Span) -> u32 {
        self.lit(ty.clone(), Lit::Zero, span)
    }

    /// A function without captures as a value.
    pub(super) fn fn_value(&mut self, func: u32) -> E {
        let f = FnVal {
            func,
            captures: vec![],
            refs: vec![],
        };
        self.pooled(Value::Fn(share(f)))
    }

    pub(super) fn pooled(&mut self, v: Value) -> E {
        self.pool.push(v);
        E::Lit(self.pool.len() as u32 - 1)
    }

    // ---- variables and places ----

    pub(super) fn declare_local(&mut self, name: &str, mutable: bool, ty: Ty, span: Span) -> R<u32> {
        let slot = self.cx.f.locals.len() as u32;
        let local = Local {
            mutable,
            captured: false,
            in_task: false,
            lent: false,
            immediate: false,
            ty,
        };
        self.cx.f.locals.push(local);
        if name.is_empty() {
            return Ok(slot);
        }
        let scope = self.cx.f.scopes.last_mut().expect("a scope is open");
        if let Some(old) = scope.insert(name.into(), slot) {
            let old = if self.cx.f.locals[old as usize].mutable {
                '@'
            } else {
                '$'
            };
            return Err(Diag::new(span, format!("`{old}{name}` already exists in this scope"))
                .help("use `=` to change a mutable variable, or pick another name"));
        }
        Ok(slot)
    }

    /// Finds a variable by name. One from outside a closure is copied into it.
    /// `depth` counts the frames around the one to look in.
    fn find(&mut self, name: &str, depth: usize, span: Span) -> R<Option<u32>> {
        let frame = self.frame(depth);
        if let Some(slot) = frame.scopes.iter().rev().find_map(|s| s.get(name)) {
            return Ok(Some(*slot));
        }
        if depth == 0 {
            return Ok(None);
        }
        let Some(from) = self.find(name, depth - 1, span)? else {
            return Ok(None);
        };
        let Frame { immediate, is_task, .. } = *self.frame(depth);
        let outer = self.frame(depth - 1);
        if outer.borrowed.iter().any(|(slot, _)| *slot == from) {
            return err(
                span,
                "a closure cannot use this while the loop around it is changing it",
            );
        }
        let mut local = outer.locals[from as usize].clone();
        if !immediate {
            if local.immediate {
                return Err(not_deferred(&format!("${name}"), span));
            }
            if is_task && local.lent {
                let sigil = if local.mutable { '@' } else { '$' };
                let d = Diag::new(
                    span,
                    format!("a task cannot use `{sigil}{name}`, which is only a reference here"),
                );
                return Err(d.help("copy what it needs into a variable before the `spawn`"));
            }
            (local.captured, local.in_task, local.lent) = (true, is_task, false);
        }
        let frame = self.frame(depth);
        let slot = frame.locals.len() as u32;
        frame.locals.push(local);
        frame.scopes[0].insert(name.into(), slot);
        frame.captures.push((from, slot));
        Ok(Some(slot))
    }

    fn frame(&mut self, depth: usize) -> &mut Frame {
        match self.cx.outer.get_mut(depth) {
            Some(f) => f,
            None => &mut self.cx.f,
        }
    }

    fn lookup(&mut self, name: &str, mutable: bool, span: Span) -> R<u32> {
        let sigil = |m| if m { '@' } else { '$' };
        let shown = format!("{}{name}", sigil(mutable));
        let Some(slot) = self.find(name, self.cx.outer.len(), span)? else {
            let help = if self.find_const(name).is_some() {
                let why = if mutable { ", and cannot change" } else { "" };
                format!("the constant is written `{name}`{why}")
            } else if self.cx.later.iter().any(|n| n == name) {
                "a default can only use the parameters before its own".into()
            } else if self.cx.gone.iter().any(|n| n == name) {
                "a variable from an `is` can be used after `and`, and in the block of its `if` or `while`".into()
            } else {
                format!("declare it with `{shown} := ..`")
            };
            return Err(Diag::new(span, format!("unknown variable `{shown}`")).help(help));
        };
        let local = &self.cx.f.locals[slot as usize];
        if local.mutable != mutable {
            let kind = if local.mutable { "mutable" } else { "immutable" };
            return Err(Diag::new(
                span,
                format!("`{name}` is {kind}, so it is written `{}{name}`", sigil(local.mutable)),
            ));
        }
        Ok(slot)
    }

    fn is_place(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var { .. } => true,
            ExprKind::Field(b, _) | ExprKind::Index(b, _) => Self::is_place(b),
            _ => false,
        }
    }

    /// What `is_place` says is a variable or the way into one. It is a value from a slice on, as in
    /// `$xs[1...3][0]`.
    fn place(&mut self, e: &'a Expr) -> R<Operand> {
        let o = self.place_in(e)?;
        if let Operand::Place(p) = &o {
            self.note_use(p, false);
        }
        Ok(o)
    }

    /// Remembers what an immediate closure uses, for the call it is passed to. What changes is
    /// remembered everywhere, for the calls that it is an argument of.
    fn note_use(&mut self, p: &PlaceInfo, changes: bool) {
        if self.cx.f.immediate || changes {
            self.cx.f.uses.push((p.ir.slot, p.path.clone(), changes));
        }
    }

    /// The slot of a function that may only be used until the call ends, if `e` is one.
    fn immediate_fn(&mut self, e: &'a Expr) -> R<Option<u32>> {
        let ExprKind::Var { name, mutable } = &e.kind else {
            return Ok(None);
        };
        let slot = self.lookup(name, *mutable, e.span)?;
        if !self.cx.f.locals[slot as usize].immediate {
            return Ok(None);
        }
        if self.cx.f.immediate {
            // Calling it may change what it captured, so nothing else may call it meanwhile.
            self.cx.f.uses.push((slot, vec![], true));
        }
        Ok(Some(slot))
    }

    fn place_in(&mut self, e: &'a Expr) -> R<Operand> {
        Ok(Operand::Place(match &e.kind {
            ExprKind::Var { name, mutable } => {
                let slot = self.lookup(name, *mutable, e.span)?;
                if self.cx.f.locals[slot as usize].immediate {
                    let name = format!("{}{name}", if *mutable { '@' } else { '$' });
                    return Err(not_deferred(&name, e.span));
                }
                PlaceInfo {
                    ir: ir::Place { slot, steps: vec![] },
                    path: vec![],
                    ty: self.cx.f.locals[slot as usize].ty.clone(),
                    root: format!("{}{name}", if *mutable { '@' } else { '$' }),
                    mutable: *mutable,
                    captured: self.cx.f.locals[slot as usize].captured,
                    in_task: self.cx.f.locals[slot as usize].in_task,
                }
            }
            ExprKind::Field(b, f) => {
                let o = self.place_in(b)?;
                return self.field_in(o, f, b.span);
            }
            ExprKind::Index(b, i) => {
                let o = self.place_in(b)?;
                return self.index_in(o, i, b.span, e.span);
            }
            _ => return err(e.span, "this is not a variable"),
        }))
    }

    /// A field of `o`, which stands at `at`.
    fn field_in(&mut self, o: Operand, f: &ast::Ident, at: Span) -> R<Operand> {
        Ok(match o {
            Operand::Place(mut p) => {
                let (i, ty) = self.field(&p.ty, f, at)?;
                p.ir.steps.push(ir::Step::Field(i));
                p.path.push(Some(i));
                p.ty = ty;
                Operand::Place(p)
            }
            Operand::Value(v, t, constant) => {
                let (i, t) = self.field(&t, f, at)?;
                Operand::Value(E::Field(Box::new(v), i), t, constant)
            }
        })
    }

    /// What is at an index of `o`, which stands at `at`. All of it stands at `span`.
    fn index_in(&mut self, o: Operand, i: &'a Expr, at: Span, span: Span) -> R<Operand> {
        let mut p = match o {
            Operand::Place(p) => p,
            Operand::Value(v, t, constant) => {
                let (v, t) = self.index_of(v, t, i, at, span)?;
                return Ok(Operand::Value(v, t, constant));
            }
        };
        let (index, ty) = self.index(&p.ty, i, at)?;
        let Some(ty) = ty else {
            self.note_use(&p, false);
            self.check_free(&p, at)?;
            return Ok(Operand::Value(self.slice(E::Load(p.ir), index, span), p.ty, None));
        };
        p.ir.steps.push(ir::Step::Index(index, span));
        p.path.push(None);
        p.ty = ty;
        Ok(Operand::Place(p))
    }

    /// Checks that no loop is holding a place that is read or changed now.
    fn check_free(&self, p: &PlaceInfo, span: Span) -> R<()> {
        let held = |(slot, path): &(u32, Path)| *slot == p.ir.slot && overlap(path, &p.path) != Overlap::No;
        if self.cx.f.borrowed.iter().any(held) {
            return Err(Diag::new(span, "this is being changed by the loop around it")
                .help("use the loop variable, or loop over a copy"));
        }
        Ok(())
    }

    fn mutable_place(&mut self, e: &'a Expr, action: &str) -> R<PlaceInfo> {
        let recv = self.operand(e)?;
        self.mutable(recv, action, e.span)
    }

    fn mutable(&mut self, o: Operand, action: &str, span: Span) -> R<PlaceInfo> {
        let p = match o {
            Operand::Place(p) => p,
            Operand::Value(.., Some(name)) => {
                let own = name.rsplit('.').next().unwrap_or(&name).to_lowercase();
                return Err(Diag::new(span, format!("cannot {action} the constant `{name}`"))
                    .help(format!("copy it into a variable first, as in `@{own} := {name}`")));
            }
            Operand::Value(e, ..) if in_slice(&e) => {
                return Err(Diag::new(span, format!("cannot {action} a slice, which is a copy"))
                    .help("change the items by their index, or store the slice in a mutable variable"));
            }
            Operand::Value(..) => {
                return Err(Diag::new(span, format!("cannot {action} a temporary value"))
                    .help("store it in a mutable variable first"));
            }
        };
        self.check_free(&p, span)?;
        if !p.mutable {
            return Err(
                Diag::new(span, format!("cannot {action} `{}` because it is immutable", p.root))
                    .help(format!("make it mutable: `@{}`", &p.root[1..])),
            );
        }
        if p.in_task {
            let msg = format!(
                "cannot {action} `{}` here, because a task has its own copy of it",
                p.root
            );
            return Err(Diag::new(span, msg).help("have the task give a value, which `wait()` returns"));
        }
        if p.captured {
            return Err(Diag::new(
                span,
                format!(
                    "cannot {action} `{}` here, because a closure that may run later has its own copy of it",
                    p.root
                ),
            )
            .help("take the variable as a `&@` parameter, or pass the closure straight to a parameter that is not `deferred`"));
        }
        self.note_use(&p, true);
        Ok(p)
    }

    /// Checks an expression that may be used either by value or by reference.
    fn operand(&mut self, e: &'a Expr) -> R<Operand> {
        if Self::is_place(e) {
            return self.place(e);
        }
        let (ir, ty) = self.expr(e, &Want::Any)?;
        Ok(Operand::Value(ir, ty, self.constant_in(e)))
    }

    /// The constant that an expression names, or takes a part of, as in `ROUTES["home"].path`.
    fn constant_in(&self, e: &Expr) -> Option<String> {
        let name = match &e.kind {
            ExprKind::Name(n) => n.clone(),
            ExprKind::Field(b, name) => match self.path_in_front(b) {
                Some(path) => path.join(name).name,
                None => return self.constant_in(b),
            },
            ExprKind::Index(b, _) => return self.constant_in(b),
            _ => return None,
        };
        self.find_const(&name).map(|_| name)
    }

    /// The value of what `try_chain` gives, which has not noted its use yet.
    fn read(&mut self, o: Operand, span: Span) -> R<(E, Ty)> {
        if let Operand::Place(p) = &o {
            self.note_use(p, false);
        }
        self.by_value(o, span)
    }

    fn by_value(&self, o: Operand, span: Span) -> R<(E, Ty)> {
        match o {
            Operand::Value(e, t, _) => Ok((e, t)),
            Operand::Place(p) => {
                self.check_free(&p, span)?;
                Ok((E::Load(p.ir), p.ty))
            }
        }
    }

    fn field(&mut self, ty: &Ty, f: &ast::Ident, span: Span) -> R<(u32, Ty)> {
        let ty = self.known(ty, span)?;
        if let Ty::Adt(id, args) = &ty {
            let adt = &self.adts[*id as usize];
            if let AdtKind::Struct(fields) = &adt.kind
                && let Some(i) = fields.iter().position(|(n, _)| *n == f.name)
            {
                let s: Subst = adt.params.iter().copied().zip(args.iter().cloned()).collect();
                let found = (i as u32, subst(&fields[i].1, &s));
                self.reach_field(*id, f)?;
                return Ok(found);
            }
        }
        if let Ty::Tuple(parts) = &ty
            && let Ok(i) = f.name.parse::<u32>()
            && let Some(t) = parts.get(i as usize)
        {
            return Ok((i, t.clone()));
        }
        let d = Diag::new(
            f.span,
            format!("`{}` has no field `{}`", self.show(&self.apply(&ty)), f.name),
        );
        Err(match &ty {
            Ty::Tuple(parts) => d.help(format!("its parts are `.0` to `.{}`", parts.len() - 1)),
            _ if let Some(h) = ty.head()
                && self.type_const(h, &f.name).is_some() =>
            {
                let type_ = self.show(&self.apply(&ty));
                d.help(format!("this constant belongs to the type: `{type_}.{}`", f.name))
            }
            _ => match self.inside(&ty) {
                Some(inner) if self.has_field(&inner, &f.name) => self.needs_try(d, &inner),
                _ => self.maybe_variant(d, f),
            },
        })
    }

    fn has_field(&self, ty: &Ty, name: &str) -> bool {
        match ty {
            Ty::Adt(id, _) => match &self.adts[*id as usize].kind {
                AdtKind::Struct(fields) => fields.iter().any(|(n, _)| n == name),
                AdtKind::Enum(_) => false,
            },
            Ty::Tuple(parts) => name.parse::<usize>().is_ok_and(|i| i < parts.len()),
            _ => false,
        }
    }

    /// An index into a value of type `ty`, and the type of what is there. A range has none, as it gives
    /// another `arr`.
    fn index(&mut self, ty: &Ty, i: &'a Expr, span: Span) -> R<(E, Option<Ty>)> {
        match self.known(ty, span)? {
            Ty::Arr(elem) => {
                let (e, t) = self.expr(i, &Want::Any)?;
                if let Ty::Adt(RANGE, item) = self.shallow(&t) {
                    self.need(&item[0], Need::Int, i.span);
                    return Ok((e, None));
                }
                self.need(&t, Need::Int, i.span);
                Ok((e, Some((*elem).clone())))
            }
            Ty::Map(k, v) => {
                let (e, _) = self.expr(i, &Want::Ty((*k).clone()))?;
                Ok((e, Some((*v).clone())))
            }
            t => {
                let d = Diag::new(span, format!("`{}` cannot be indexed", self.show(&self.apply(&t))));
                Err(if t == Ty::Str {
                    d.help("use `slice(start, end)`, or loop over its characters")
                } else if let Some(inner @ (Ty::Arr(_) | Ty::Map(..))) = self.inside(&t) {
                    self.needs_try(d, &inner)
                } else {
                    d
                })
            }
        }
    }

    /// `v[i]` for a value of type `ty`, which stands at `at`.
    fn index_of(&mut self, v: E, ty: Ty, i: &'a Expr, at: Span, span: Span) -> R<(E, Ty)> {
        Ok(match self.index(&ty, i, at)? {
            (i, Some(item)) => (E::Index(Box::new(v), Box::new(i), span), item),
            (i, None) => (self.slice(v, i, span), ty),
        })
    }

    // ---- blocks ----

    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        self.cx.f.scopes.push(HashMap::new());
        let r = f(self);
        self.cx.f.scopes.pop();
        r
    }

    fn block(&mut self, b: &'a Block, want: &Want) -> R<(E, Ty)> {
        self.scoped(|c| c.stmts(b, want))
    }

    fn stmts(&mut self, b: &'a Block, want: &Want) -> R<(E, Ty)> {
        let mut out = Vec::new();
        let mut never = false;
        let mut last = None;
        for (i, s) in b.stmts.iter().enumerate() {
            match s {
                Stmt::Let { pat, ty, value } => {
                    if let ExprKind::If(_, _, None) = value.kind {
                        return Err(no_else(value.span));
                    }
                    let (e, t, got) = match ty {
                        Some(t) => {
                            let t = self.lower_here(t)?;
                            let (e, got) = self.expr(value, &Want::Ty(t.clone()))?;
                            (e, t, got)
                        }
                        None => {
                            let (e, t) = self.expr(value, &Want::Any)?;
                            (e, t.clone(), t)
                        }
                    };
                    never |= self.shallow(&got) == Ty::Never;
                    out.push(match &pat.kind {
                        PatKind::Var { name, mutable } => {
                            E::Let(self.declare_local(name, *mutable, t, pat.span)?, Box::new(e))
                        }
                        _ => E::Unpack(self.unpack(pat, &t)?, Box::new(e)),
                    });
                }
                Stmt::Expr(e) if i + 1 == b.stmts.len() && !never => {
                    let (e, t) = self.expr(e, want)?;
                    out.push(e);
                    last = Some(t);
                }
                Stmt::Expr(e) => {
                    let (e, t) = self.expr(e, &Want::Nothing)?;
                    never |= t == Ty::Never;
                    out.push(e);
                }
            }
        }
        let ty = match last {
            _ if never => Ty::Never,
            Some(t) => t,
            None => {
                out.push(E::Unit);
                if let Want::Ty(t) = want {
                    let end = Span {
                        start: b.span.end - 1,
                        end: b.span.end,
                    };
                    if !self.unify(&Ty::Unit, t) {
                        let want = self.show(&self.apply(t));
                        return err(end, format!("this block must end with a value of type `{want}`"));
                    }
                }
                Ty::Unit
            }
        };
        let e = if out.len() == 1 { out.remove(0) } else { E::Block(out) };
        Ok((e, ty))
    }

    // ---- expressions ----

    pub(super) fn expr(&mut self, e: &'a Expr, want: &Want) -> R<(E, Ty)> {
        match &e.kind {
            // These pass `want` on to their branches.
            ExprKind::Block(b) => return self.block(b, want),
            ExprKind::If(cond, then, other) => return self.if_expr(cond, then, other.as_deref(), want, e.span),
            ExprKind::Match(value, arms) => return self.match_expr(value, arms, want, e.span),
            _ => {}
        }
        let (ir, ty) = match &e.kind {
            ExprKind::Closure(c) => self.closure(c, want, e.span)?,
            ExprKind::Spawn(c) => self.spawn(c, want, e.span)?,
            ExprKind::Struct(name, fields) => self.struct_lit(name, fields, want, e.span)?,
            ExprKind::Loop(label, body) => self.loop_expr(label.as_ref(), body, want)?,
            ExprKind::Arr(items) => self.arr_lit(items, want, e.span)?,
            ExprKind::Tuple(parts) => self.tuple_lit(parts, want)?,
            ExprKind::Map(pairs) => self.map_lit(pairs, want, e.span)?,
            ExprKind::Variant(name, args) => self.short_variant(name, args.as_deref(), want, e.span)?,
            _ => self.infer(e, want)?,
        };
        match want {
            Want::Any => Ok((ir, ty)),
            // A range is no `seq`, but it becomes one where a `seq` is needed.
            Want::Ty(t)
                if let (Ty::Adt(RANGE, from), Ty::Adt(SEQ, to)) = (self.shallow(&ty), self.shallow(t))
                    && self.unify(&from[0], &to[0]) =>
            {
                self.need(&from[0], Need::Count, e.span);
                Ok((self.range_seq(ir, e.span), t.clone()))
            }
            Want::Ty(t) => {
                self.coerce(&ty, t, e.span)
                    .map_err(|d| self.name_variant(d, t, &e.kind))?;
                let never = self.shallow(&ty) == Ty::Never;
                Ok((ir, if never { Ty::Never } else { t.clone() }))
            }
            Want::Nothing => match self.shallow(&ty) {
                t @ (Ty::Never | Ty::Unit) => Ok((ir, t)),
                Ty::Adt(RESULT, _) => Err(Diag::new(e.span, "this `result` is ignored, and it may hold an error")
                    .help("handle it with `try` or `match`, or write `_ = ..` to ignore it")),
                Ty::Adt(TASK, t) if matches!(self.shallow(&t[0]), Ty::Adt(RESULT, _)) => {
                    let msg = "the `result` of this task is ignored, and it may hold an error";
                    Err(Diag::new(e.span, msg).help("keep the task and use `wait()`, or write `_ = ..` to ignore it"))
                }
                Ty::Adt(SEQ, _) => Err(Diag::new(e.span, "this `seq` is not used, so none of it runs")
                    .help("loop over it with `for`, or write `_ = ..` to ignore it")),
                _ if matches!(ir, E::Struct(RANGE, _)) => {
                    Err(Diag::new(e.span, "this range is not used").help("loop over it with `for`"))
                }
                _ if matches!(ir, E::Panics(..)) => {
                    Err(Diag::new(e.span, "nothing checks the answer of `panics?`").help("write `assert(panics?(..))`"))
                }
                _ => Ok((E::Drop(Box::new(ir)), Ty::Unit)),
            },
        }
    }

    /// Checks a closure passed to a parameter that is not `deferred`, and tells what it uses.
    fn immediate_closure(&mut self, c: &'a Closure, ty: &Ty, span: Span) -> R<(E, Vec<Use>)> {
        let runs = if c.yields { Runs::Later } else { Runs::Now };
        let (e, t, uses) = self.closure_as(c, &Want::Ty(ty.clone()), runs, span)?;
        self.coerce(&t, ty, span)?;
        Ok((e, uses))
    }

    fn closure(&mut self, c: &'a Closure, want: &Want, span: Span) -> R<(E, Ty)> {
        let (e, t, _) = self.closure_as(c, want, Runs::Later, span)?;
        Ok((e, t))
    }

    /// `spawn { .. }` and `spawn f(..)`
    fn spawn(&mut self, code: &'a Closure, want: &Want, span: Span) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let result = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Adt(TASK, t) => Some(t[0].clone()),
                _ => None,
            },
            _ => None,
        };
        let result = result.unwrap_or_else(|| self.fresh(VarKind::Any, span));
        let tasks = self.tasks(span)?;
        let want = Want::Ty(Ty::Fn([].into(), result.clone().into()));
        let body = &code.body;
        let (code, _, _) = self.closure_as(code, &want, Runs::AsTask, span).map_err(|d| {
            match waits_at(body, d.span) {
                Some(wait) if d.help.is_none() => d.help(format!(
                    "`spawn` starts all that follows it, so keep the task first: `$task := spawn ..`, then `$task.{wait}`"
                )),
                _ => d,
            }
        })?;
        Ok((
            E::Builtin(ir::Builtin::Spawn, vec![self.load_fn(tasks).0, code], span),
            builtins::task(result),
        ))
    }

    /// The slot that tells which tasks belong to the function that this is in. An immediate closure
    /// uses that of the function around it.
    fn tasks(&mut self, span: Span) -> R<u32> {
        let innermost = self.cx.outer.len();
        let mut depth = innermost;
        while self.frame(depth).immediate && !self.frame(depth).in_panics {
            depth -= 1;
        }
        let owner = self.frame(depth);
        if owner.yields.is_some() {
            return Err(Diag::new(span, "a function that uses `yield` cannot start a task")
                .help("a loop can leave it before it ends, and then nothing would wait for the task"));
        }
        if owner.in_default {
            return Err(Diag::new(span, "the default of a parameter cannot start a task")
                .help("take an `option`, and start the task in the function"));
        }
        if owner.tasks.is_none() {
            let slot = owner.locals.len() as u32;
            owner.locals.push(Local {
                mutable: false,
                captured: false,
                in_task: false,
                lent: false,
                immediate: false,
                ty: Ty::Int(IntTy::I64),
            });
            owner.scopes[owner.tasks_scope].insert(TASKS.into(), slot);
            owner.tasks = Some(slot);
        }
        Ok(self.find(TASKS, innermost, span)?.expect("it is there now"))
    }

    fn closure_as(&mut self, c: &'a Closure, want: &Want, runs: Runs, span: Span) -> R<(E, Ty, Vec<Use>)> {
        let immediate = runs == Runs::Now;
        let expected = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Fn(params, ret) => Some((params, ret)),
                _ => None,
            },
            _ => None,
        };
        if let Some((params, _)) = &expected
            && params.len() != c.params.len()
        {
            let (want, got) = (params.len(), c.params.len());
            let s = if want == 1 { "" } else { "s" };
            let d = Diag::new(span, format!("expected a function of {want} parameter{s}, found {got}"));
            return Err(match &params[..] {
                [(_, t)] if matches!(self.shallow(t), Ty::Tuple(parts) if parts.len() == got) => {
                    let mark = |p: &ast::ClosureParam| match p.name.name.as_str() {
                        "" => "_".into(),
                        name => format!("${name}"),
                    };
                    let names: Vec<String> = c.params.iter().map(mark).collect();
                    let names = names.join(", ");
                    d.help(match c.short {
                        true => format!("it gets one tuple, so write `|({names})| ..`"),
                        false => format!("it gets one tuple, so take it apart with `({names})`"),
                    })
                }
                _ => d,
            });
        }
        let mut params = Vec::new();
        for (i, p) in c.params.iter().enumerate() {
            let mut mode = caller_mode(p.mode);
            let mut ty = match &p.ty {
                Some(t) => Some(self.lower_here(t)?),
                None => None,
            };
            if let Some((expected, _)) = &expected {
                let (m, t) = &expected[i];
                if p.ty.is_none() {
                    mode.immediate = m.immediate;
                }
                if (m.by_ref, m.mutable) != (mode.by_ref, mode.mutable) {
                    let how = match (m.by_ref, m.mutable) {
                        (false, _) => "by value",
                        (true, false) => "by reference, as `&$`",
                        (true, true) => "by reference, as `&@`",
                    };
                    return err(p.name.span, format!("this parameter is passed {how}"));
                }
                match &ty {
                    Some(ty) => self.coerce(ty, t, p.name.span)?,
                    None => ty = Some(t.clone()),
                }
            }
            let ty = match ty {
                Some(t) => t,
                None => self.fresh(VarKind::Any, p.name.span),
            };
            params.push((mode, ty));
        }
        let ret = match (&c.ret, &expected) {
            (Some(t), _) => self.lower_here(t)?,
            (None, _) if !c.short => Ty::Unit,
            (None, Some((_, ret))) => (**ret).clone(),
            (None, None) => self.fresh(VarKind::Any, span),
        };

        let frame = Frame {
            // The first scope holds the variables copied from outside.
            scopes: vec![HashMap::new(), HashMap::new()],
            ret: ret.clone(),
            immediate,
            is_task: runs == Runs::AsTask,
            wraps: self.cx.f.wraps,
            math: self.cx.f.wraps.then(Vec::new),
            ..Frame::default()
        };
        let outer = std::mem::replace(&mut self.cx.f, frame);
        self.cx.outer.push(outer);
        for (p, (mode, ty)) in c.params.iter().zip(&params) {
            let slot = self.declare_local(&p.name.name, p.mode.mutable, ty.clone(), p.name.span)?;
            let local = &mut self.cx.f.locals[slot as usize];
            (local.immediate, local.lent) = (mode.immediate, mode.by_ref);
        }
        if c.yields {
            no_refs(c.params.iter().zip(&params).map(|(p, (mode, _))| (*mode, p.name.span)))?;
            let item = self.fresh(VarKind::Any, span);
            self.coerce(&Ty::Adt(SEQ, [item.clone()].into()), &ret, span)?;
            self.cx.f.yields = Some(item);
            self.cx.f.ret = Ty::Unit;
        }
        let want = match self.shallow(&self.cx.f.ret) {
            Ty::Unit => Want::Nothing,
            Ty::Var(_) => Want::Any,
            t => Want::Ty(t),
        };
        let mut parts = Vec::new();
        for (slot, (p, (_, ty))) in c.params.iter().zip(&params).enumerate() {
            if let Some(pat) = &p.pat {
                parts.push(self.unpack_slot(pat, slot as u32, ty)?);
            }
        }
        let (body, t) = self.expr(&c.body, &want)?;
        let body = after(parts, body);
        let ret_now = self.cx.f.ret.clone();
        if let Want::Any = want {
            self.coerce(&t, &ret_now, c.body.span)?;
            if self.shallow(&t) == Ty::Never && matches!(self.shallow(&ret_now), Ty::Var(_)) {
                // It never returns, so any type will do.
                self.unify(&ret_now, &Ty::Unit);
            }
        }
        let outer = self.cx.outer.pop().expect("pushed above");
        let frame = std::mem::replace(&mut self.cx.f, outer);
        frame.math.iter().flatten().for_each(|t| self.math(t));
        self.closures.push(ir::Func {
            generator: c.yields,
            wraps: frame.wraps,
            user: span.start >= self.user_start,
            slots: frame.locals.len() as u32,
            held: self.held(&frame),
            body: with_tasks(frame.tasks, body),
        });
        match runs {
            Runs::Now => {}
            Runs::Later => self.need(&ret, Need::NoTask(Holder::Closure), span),
            Runs::AsTask => self.need(&ret, Need::NoTask(Holder::Task), span),
        }
        let func = (self.fns.len() + self.closures.len() - 1) as u32;
        let mut uses = Vec::new();
        let mut captures = Vec::new();
        for (from, to) in frame.captures {
            let own = frame.uses.iter().filter(|(slot, ..)| *slot == to);
            let own: Vec<Use> = own.map(|(_, path, changes)| (from, path.clone(), *changes)).collect();
            let by_ref = own.iter().any(|(.., changes)| *changes);
            captures.push(ir::Capture { from, to, by_ref });
            uses.extend(own);
            if !immediate {
                // It copies the whole variable.
                uses.push((from, vec![], false));
            }
        }
        let all = self.cx.f.immediate;
        let noted = uses.iter().filter(|(.., changes)| all || *changes);
        self.cx.f.uses.extend(noted.cloned());
        Ok((E::Closure(func, captures), Ty::Fn(params.into(), ret.into()), uses))
    }

    fn if_expr(
        &mut self,
        cond: &'a Expr,
        then: &'a Block,
        other: Option<&'a Expr>,
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        self.cx.f.scopes.push(HashMap::new());
        let cond = self.condition(cond)?;
        let Some(other) = other else {
            if let Want::Ty(t) = want
                && !self.unify(&Ty::Unit, t)
            {
                return Err(no_else(span));
            }
            let (then, _) = self.block(then, &Want::Nothing)?;
            self.end_condition();
            return Ok((E::If(Box::new(cond), Box::new(then), None), Ty::Unit));
        };
        let (then, t1) = self.block(then, want)?;
        self.end_condition();
        let (other, t2) = self.expr(other, &self.join_want(want, &t1))?;
        let ty = if self.shallow(&t1) == Ty::Never { t2 } else { t1 };
        Ok((E::If(Box::new(cond), Box::new(then), Some(Box::new(other))), ty))
    }

    /// Checks a condition. The variables of its `is` patterns go to the innermost scope,
    /// which should cover what only runs if the condition holds.
    fn condition(&mut self, e: &'a Expr) -> R<E> {
        match &e.kind {
            ExprKind::Binary(BinOp::And, l, r) => {
                let l = self.condition(l)?;
                Ok(E::And(Box::new(l), Box::new(self.condition(r)?)))
            }
            ExprKind::Is(value, pat) => {
                let (v, t) = self.expr(value, &Want::Any)?;
                let (p, cover) = self.pattern(pat, &t, false)?;
                if cover.always() {
                    let d = Diag::new(pat.span, "this pattern fits every value, so `is` would always be true");
                    return Err(d.help(match &pat.kind {
                        PatKind::Var { .. } => "use `==` to compare with a variable",
                        _ => "use `:=` to take a value apart",
                    }));
                }
                Ok(E::Is(Box::new(v), p))
            }
            _ => Ok(self.expr(e, &Want::Ty(Ty::Bool))?.0),
        }
    }

    /// Closes the scope of a condition's variables.
    fn end_condition(&mut self) {
        let scope = self.cx.f.scopes.pop().expect("opened for the condition");
        self.cx.gone.extend(scope.into_keys());
    }

    /// `try`, `try?` or `try!` in front of `inner`, and of all steps in it if it is a chain.
    fn try_expr(&mut self, kind: TryKind, inner: &'a Expr, span: Span) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let mut chain = Chain {
            kind,
            opened: false,
            exits: vec![],
        };
        let o = self.try_chain(inner, &mut chain)?;
        let (e, t) = self.read(o, inner.span)?;
        let t = self.known(&t, inner.span)?;
        let (e, t) = match &t {
            Ty::Adt(OPTION, _) if kind == TryKind::Maybe && !chain.opened => {
                return err(span, "this is already an `option`, so it needs no `try?`");
            }
            Ty::Adt(OPTION, _) if kind == TryKind::Maybe => (e, t),
            Ty::Adt(RESULT, args) if kind == TryKind::Maybe => {
                (self.call_own(RESULT, "ok", e, span), builtins::option(args[0].clone()))
            }
            Ty::Adt(id @ (OPTION | RESULT), args) => self.open(e, *id, args, &mut chain, span)?,
            _ if !chain.opened => {
                let t = self.show(&self.apply(&t));
                let word = kind.word();
                return err(
                    inner.span,
                    format!("`{word}` needs an `option` or `result`, found `{t}`"),
                );
            }
            _ if kind == TryKind::Maybe => (E::Variant(OPTION, SOME, vec![e]), builtins::option(t)),
            _ => (e, t),
        };
        // What follows a step only runs if that gave a value.
        let e = chain.exits.into_iter().rev().fold(e, |rest, (step, good, slot)| {
            let value = ir::Pat::Variant(good, vec![ir::Pat::Bind(slot)]);
            let none = E::Variant(OPTION, NONE, vec![]);
            E::Match(Box::new(step), vec![(value, None, rest), (ir::Pat::Wild, None, none)])
        });
        Ok((e, t))
    }

    /// Checks the calls, fields and indexes under a `try`. Each goes to the value inside an `option`
    /// or `result` that does not have it itself.
    fn try_chain(&mut self, e: &'a Expr, chain: &mut Chain) -> R<Operand> {
        let span = e.span;
        match &e.kind {
            ExprKind::Var { .. } => self.place_in(e),
            ExprKind::Field(b, f) if self.path_in_front(b).is_none() => {
                let o = self.try_chain(b, chain)?;
                let o = self.go_inside(o, None, chain, b.span)?;
                self.field_in(o, f, b.span)
            }
            ExprKind::Index(b, i) => {
                let o = self.try_chain(b, chain)?;
                let o = self.go_inside(o, None, chain, b.span)?;
                self.index_in(o, i, b.span, span)
            }
            ExprKind::Method {
                recv,
                name,
                targs,
                args,
            } if self.path_in_front(recv).is_none() => {
                let o = self.try_chain(recv, chain)?;
                let o = self.go_inside(o, Some(&name.name), chain, recv.span)?;
                if let Operand::Place(p) = &o {
                    self.note_use(p, false);
                }
                let (e, t) = self.method_of(o, recv.span, name, targs, args, span)?;
                Ok(Operand::Value(e, t, None))
            }
            ExprKind::CallValue(callee, args) => {
                let held = self.immediate_fn(callee)?;
                let (f, t) = match held {
                    Some(slot) => self.load_fn(slot),
                    None => {
                        let o = self.try_chain(callee, chain)?;
                        let o = self.go_inside(o, None, chain, callee.span)?;
                        self.read(o, callee.span)?
                    }
                };
                let (e, t) = self.call_of_value(f, &t, held, callee, args, span)?;
                Ok(Operand::Value(e, t, None))
            }
            _ => self.operand(e),
        }
    }

    /// Goes from an `option` or `result` to the value inside, unless it has the method that is
    /// called next. Without a `method`, a field, an index or a call is next, which they never have.
    fn go_inside(&mut self, mut o: Operand, method: Option<&str>, chain: &mut Chain, at: Span) -> R<Operand> {
        loop {
            let (Operand::Place(PlaceInfo { ty, .. }) | Operand::Value(_, ty, _)) = &o;
            let ty = ty.clone();
            let ty = self.known(&ty, at)?;
            let Ty::Adt(id @ (OPTION | RESULT), args) = &ty else {
                return Ok(o);
            };
            if let Some(m) = method {
                // For a slip such as `is_ok`, it is better to hear about `ok?`.
                let slip = self.marked_method(&ty, m)?.is_some() && !self.can_call(&args[0], m, at)?;
                if slip || self.has_method(Head::Adt(*id), m) {
                    return Ok(o);
                }
            }
            let (e, _) = self.read(o, at)?;
            let (e, t) = self.open(e, *id, args, chain, at)?;
            chain.opened = true;
            o = Operand::Value(e, t, None);
        }
    }

    /// The value inside `e`, an `option` or `result` with these type arguments, or the way out that
    /// the `try` stands for.
    fn open(&mut self, e: E, id: u32, args: &[Ty], chain: &mut Chain, span: Span) -> R<(E, Ty)> {
        let value = args[0].clone();
        match chain.kind {
            TryKind::Plain => {
                self.not_in_default("try", span)?;
                self.try_plain(e, id, args, span)
            }
            TryKind::Force => Ok((self.call_own(id, "unwrap", e, span), value)),
            TryKind::Maybe => {
                let slot = self.declare_local("", false, value.clone(), span)?;
                chain.exits.push((e, if id == OPTION { SOME } else { OK }, slot));
                Ok((E::Load(ir::Place { slot, steps: vec![] }), value))
            }
        }
    }

    /// Calls a method of `option` or `result` that takes nothing else.
    fn call_own(&self, id: u32, method: &str, e: E, span: Span) -> E {
        let fid = self.methods[&(Head::Adt(id), method.to_string())];
        let call = ir::Call {
            args: vec![ir::Arg::Value(e)],
            ..call_of(span)
        };
        E::Call(fid, Box::new(call))
    }

    /// `try` on `e`, an `option` or `result` with these type arguments.
    fn try_plain(&mut self, e: E, id: u32, args: &[Ty], span: Span) -> R<(E, Ty)> {
        let value = args[0].clone();
        // The return type of a short closure may be open until its first `try`.
        if let Ty::Var(_) = self.shallow(&self.cx.f.ret) {
            let open = self.fresh(VarKind::Any, span);
            let args = [open].into_iter().chain(args.iter().skip(1).cloned()).collect();
            let ret = self.cx.f.ret.clone();
            self.unify(&ret, &Ty::Adt(id, args));
        }
        match self.shallow(&self.cx.f.ret) {
            Ty::Adt(OPTION, _) if id == OPTION => {}
            Ty::Adt(RESULT, ret) if id == RESULT => self.coerce(&args[1], &ret[1], span)?,
            _ => {
                let what = if id == OPTION { "an `option`" } else { "a `result`" };
                let d = Diag::new(span, format!("`try` on {what} needs a function that returns {what}"));
                return Err(d.help(match self.shallow(&self.cx.f.ret) {
                    Ty::Adt(RESULT, _) => "make it a `result` first, with `ok_or` and the error for `none`",
                    _ => "`try!` works anywhere, and stops the program if there is no value",
                }));
            }
        }
        Ok((E::Try(Box::new(e)), value))
    }

    /// What a later branch must give, once an earlier one gave `first`.
    fn join_want(&self, want: &Want, first: &Ty) -> Want {
        match want {
            Want::Any if self.shallow(first) != Ty::Never => Want::Ty(first.clone()),
            w => w.clone(),
        }
    }

    fn match_expr(&mut self, value: &'a Expr, arms: &'a [Arm], want: &Want, span: Span) -> R<(E, Ty)> {
        let (v, vt) = self.expr(value, &Want::Any)?;
        let mut out = Vec::new();
        let mut covers = Vec::new();
        let mut ty = Ty::Never;
        for arm in arms {
            self.cx.f.scopes.push(HashMap::new());
            let (pat, cover) = self.pattern(&arm.pat, &vt, false)?;
            let guard = match &arm.guard {
                Some(g) => Some(self.condition(g)?),
                None => {
                    covers.push(cover);
                    None
                }
            };
            let (body, t) = self.expr(&arm.body, &self.join_want(want, &ty))?;
            self.cx.f.scopes.pop();
            if ty == Ty::Never {
                ty = self.shallow(&t);
            }
            out.push((pat, guard, body));
        }
        if let Some(case) = self.uncovered(covers, &vt) {
            return Err(Diag::new(
                Span {
                    start: span.start,
                    end: value.span.end,
                },
                format!("this `match` does not cover `{case}`"),
            )
            .help("add an arm for it, or a final `_ => ..`"));
        }
        Ok((E::Match(Box::new(v), out), ty))
    }

    /// Checks a pattern that has to fit every value of the type, as nothing handles the others.
    fn unpack(&mut self, p: &'a Pat, ty: &Ty) -> R<ir::Pat> {
        let (pat, cover) = self.pattern(p, ty, false)?;
        if let Some(case) = self.uncovered(vec![cover], ty) {
            return Err(Diag::new(p.span, format!("this does not cover `{case}`"))
                .help("use `match`, which can handle every case"));
        }
        Ok(pat)
    }

    fn unpack_slot(&mut self, p: &'a Pat, slot: u32, ty: &Ty) -> R<E> {
        let load = E::Load(ir::Place { slot, steps: vec![] });
        Ok(E::Unpack(self.unpack(p, ty)?, Box::new(load)))
    }

    fn pattern(&mut self, p: &'a Pat, ty: &Ty, in_or: bool) -> R<(ir::Pat, Cover)> {
        Ok(match &p.kind {
            PatKind::Wild => (ir::Pat::Wild, Cover::Any),
            PatKind::Var { name, mutable } => {
                if in_or {
                    return err(p.span, "a pattern joined with `|` cannot declare variables");
                }
                let slot = self.declare_local(name, *mutable, ty.clone(), p.span)?;
                (ir::Pat::Bind(slot), Cover::Any)
            }
            PatKind::Int { value, neg, ty: own } => {
                // Whether the patterns cover every case would change if this became a `Num` later.
                if let Ty::Var(_) = self.shallow(ty) {
                    self.need(ty, Need::Int, p.span);
                }
                let t = self.number_pat(own.as_ref(), VarKind::Int, ty, p.span)?;
                (
                    ir::Pat::Lit(self.lit(
                        t,
                        Lit::Int {
                            neg: *neg,
                            value: *value,
                        },
                        p.span,
                    )),
                    Cover::Ints(Cut::before(*neg, *value), Cut::before(*neg, *value).next()),
                )
            }
            PatKind::Float(f, own) => {
                let t = self.number_pat(own.as_ref(), VarKind::Float, ty, p.span)?;
                (ir::Pat::Lit(self.lit(t, Lit::Float(*f), p.span)), Cover::Literal)
            }
            PatKind::Range { lo, hi, inclusive } => {
                let mut end = |p: &'a Option<Box<Pat>>| match p {
                    Some(p) => match self.pattern(p, ty, in_or)?.0 {
                        ir::Pat::Lit(i) => Ok(Some(i)),
                        _ => unreachable!("the ends are literals"),
                    },
                    None => Ok(None),
                };
                let (first, last) = (end(lo)?, end(hi)?);
                let Some(cover) = range_cover(lo.as_deref(), hi.as_deref(), *inclusive) else {
                    return Err(Diag::new(p.span, "nothing is in this range").help("write the lower end first"));
                };
                (ir::Pat::Range(first, last, *inclusive), cover)
            }
            PatKind::Bool(b) => {
                self.coerce(&Ty::Bool, ty, p.span)?;
                self.pool.push(Value::Bool(*b));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Bool(*b))
            }
            PatKind::Char(c) => {
                self.coerce(&Ty::Char, ty, p.span)?;
                self.pool.push(Value::Char(*c));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Str(s) => {
                self.coerce(&Ty::Str, ty, p.span)?;
                self.pool.push(Value::str(s.as_str()));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Instant(nanos) => {
                self.coerce(&Ty::Instant, ty, p.span)?;
                self.pool.push(Value::Instant(std::rc::Rc::new(*nanos)));
                (ir::Pat::Lit(self.pool.len() as u32 - 1), Cover::Literal)
            }
            PatKind::Ref { .. } => {
                return Err(Diag::new(p.span, "a pattern copies values, so it cannot have a `&`")
                    .help("use the whole value and its parts, as in `@pair.0`"));
            }
            PatKind::Tuple(pats) => {
                let mut t = self.shallow(ty);
                if self.unknown(&t) {
                    let parts = pats.iter().map(|p| self.fresh(VarKind::Any, p.span)).collect();
                    t = Ty::Tuple(parts);
                    self.coerce(&t, ty, p.span)?;
                }
                let tys = match &t {
                    Ty::Tuple(tys) if tys.len() == pats.len() => tys.clone(),
                    _ => {
                        let t = self.show(&self.apply(&t));
                        return err(p.span, format!("expected `{t}`, found a tuple of {}", pats.len()));
                    }
                };
                let parts = pats.iter().zip(tys.iter()).map(|(p, t)| self.pattern(p, t, in_or));
                let (pats, covers) = parts.collect::<R<Vec<_>>>()?.into_iter().unzip();
                (ir::Pat::Tuple(pats), Cover::Tuple(covers))
            }
            PatKind::Or(alts) => {
                let parts = alts.iter().map(|a| self.pattern(a, ty, true)).collect::<R<Vec<_>>>()?;
                let (pats, covers) = parts.into_iter().unzip();
                (ir::Pat::Or(pats), Cover::Or(covers))
            }
            PatKind::Variant {
                enum_: None,
                dot,
                name,
                args,
            } if name.name == "nothing" && !dot && args.as_ref().is_none_or(Vec::is_empty) => {
                self.coerce(&Ty::Unit, ty, p.span)?;
                (ir::Pat::Wild, Cover::Any)
            }
            PatKind::Variant {
                enum_,
                dot: false,
                name,
                args: None,
            } if let Some(id) = self.const_in_pattern(enum_.as_ref(), name, ty) => {
                let path = enum_.as_ref().map_or(name.clone(), |n| n.join(name));
                (self.const_pattern(id, &path, name.span, ty)?, Cover::Literal)
            }
            PatKind::Variant { enum_, dot, name, args } => {
                let t = self.known(ty, p.span)?;
                if !dot && args.is_none() {
                    self.is_no_const(enum_.as_ref(), name, &t, p.span)?;
                }
                let shown = self.show(&self.apply(&t));
                let Ty::Adt(id, targs) = &t else {
                    let d = Diag::new(p.span, format!("`{shown}` has no variant `{}`", name.name));
                    return Err(if *dot {
                        d
                    } else {
                        d.help(if is_builtin_type(&name.name) {
                            "a pattern is about the value, as its type is always known".into()
                        } else {
                            format!("a variable is written `${0}` or `@{0}`", name.name)
                        })
                    });
                };
                let adt = &self.adts[*id as usize];
                if let Some(n) = enum_ {
                    let named = self.look(&self.adt_names, names::ItemKind::Type, &n.name);
                    let is_self = n.name == "self" && self.cx.types.get("self").and_then(Ty::head) == t.head();
                    if named != Some(*id) && !is_self {
                        let d = Diag::new(n.span, format!("expected a variant of `{shown}`, found `{}`", n.name));
                        return Err(builtins::rust_name(d, &n.name));
                    }
                }
                let AdtKind::Enum(variants) = &adt.kind else {
                    return err(p.span, format!("`{shown}` is a struct, so it has no variants"));
                };
                let Some(i) = variants.iter().position(|(n, _)| *n == name.name) else {
                    let d = Diag::new(name.span, format!("`{shown}` has no variant `{}`", name.name));
                    return Err(builtins::rust_name(d, &name.name));
                };
                let s: Subst = adt.params.iter().copied().zip(targs.iter().cloned()).collect();
                let payload: Vec<Ty> = variants[i].1.iter().map(|t| subst(t, &s)).collect();
                if *id == RESULT && i as u32 == OK && args.as_ref().is_some_and(Vec::is_empty) {
                    self.ok_nothing(&payload[0], "write `ok(_)` to match any value", p.span)?;
                    return Ok((
                        ir::Pat::Variant(OK, vec![ir::Pat::Wild]),
                        Cover::Variant(OK, vec![Cover::Any]),
                    ));
                }
                let args = args.as_deref().unwrap_or_default();
                let fields = adt.fields[i].names.clone();
                // By name, or without any, fields that have names can be left out.
                let by_name = !fields.is_empty() && args.iter().all(|(field, _)| field.is_some());
                let too_many = args.len() > payload.len();
                if (too_many
                    || payload.len() != args.len() && !by_name && args.iter().all(|(field, _)| field.is_none()))
                    && !args.iter().any(|(field, _)| field.is_some())
                {
                    let msg = format!("`{}` holds {} value(s), found {}", name.name, payload.len(), args.len());
                    let d = Diag::new(p.span, msg);
                    return Err(match fields.first() {
                        Some(f) => d.help(format!(
                            "to leave some out, go by their names, as in `.{}({f}: ${f})`",
                            name.name
                        )),
                        None => d,
                    });
                }
                let mut parts = vec![(ir::Pat::Wild, Cover::Any); payload.len()];
                let mut given = HashSet::new();
                let mut had_name = false;
                for (pos, (field, a)) in args.iter().enumerate() {
                    let idx = match field {
                        Some(f) => {
                            had_name = true;
                            field_at(&name.name, &fields, f)?
                        }
                        None => {
                            if had_name {
                                return err(a.span, "an argument without a name cannot follow one with a name");
                            }
                            if pos >= payload.len() {
                                return err(
                                    p.span,
                                    format!("`{}` holds {} value(s), found {}", name.name, payload.len(), args.len()),
                                );
                            }
                            pos
                        }
                    };
                    if !given.insert(idx) {
                        let (span, dup) = match field {
                            Some(f) => (f.span, f.name.as_str()),
                            None => (a.span, fields.get(idx).map_or("this", String::as_str)),
                        };
                        return err(span, format!("`{dup}` is given twice"));
                    }
                    parts[idx] = self.pattern(a, &payload[idx], in_or)?;
                }
                let (pats, covers) = parts.into_iter().unzip();
                (ir::Pat::Variant(i as u32, pats), Cover::Variant(i as u32, covers))
            }
        })
    }

    /// The constant that a name in a pattern for a value of type `ty` stands for. A variant of that
    /// type goes first.
    fn const_in_pattern(&self, front: Option<&ast::Ident>, name: &ast::Ident, ty: &Ty) -> Option<u32> {
        match (front, self.shallow(ty)) {
            (None, Ty::Adt(id, _)) if self.variant_named(id, &name.name).is_some() => None,
            (None, _) => self.find_const(&name.name),
            (Some(front), _) => self.find_const(&front.join(name).name),
        }
    }

    /// Says what is wrong with a name in a pattern that looks like a constant, but is none that can be used.
    fn is_no_const(&mut self, front: Option<&ast::Ident>, name: &ast::Ident, ty: &Ty, span: Span) -> R<()> {
        let is_adt = matches!(ty, Ty::Adt(..));
        match front {
            Some(front) if !is_adt || self.is_module(&front.name) => {
                self.named_in(front, name, &Want::Any, span)?;
            }
            None if !is_adt && names::in_capitals(&name.name) == name.name => {
                self.name(&name.name, &Want::Any, span)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// A constant as a pattern, which fits the values that equal it. `path` is how it is written.
    fn const_pattern(&mut self, id: u32, path: &ast::Ident, name: Span, ty: &Ty) -> R<ir::Pat> {
        self.reach_const(id, name)?;
        let (mut value, own) = self.constant(id, path.span)?;
        if let Err(d) = self.coerce(&own, ty, path.span) {
            // Only the value can be converted, as a pattern cannot.
            let numbers = self.is_num(&own) && self.is_num(&self.apply(ty));
            return Err(if numbers {
                d.help(format!(
                    "convert the value that is compared, with `as {}`",
                    self.show(&own)
                ))
            } else {
                d
            });
        }
        self.require(&own, Need::Bound(EQUAL), path.span)?;
        // The others are the same as with `==`, without calling a function.
        if self.in_full(&own) {
            let own_equal = self.has_own_equal(&own);
            let why = if own_equal {
                "an `==` of its own"
            } else {
                "a decimal number"
            };
            return Err(
                Diag::new(path.span, format!("a constant with {why} cannot be a pattern"))
                    .help(format!("use a guard, as in `$x if $x == {}`", path.name)),
            );
        }
        loop {
            match value {
                E::Lit(i) => return Ok(ir::Pat::Lit(i)),
                E::Const(i) => match self.const_code[i as usize].0 {
                    ref code @ (E::Lit(_) | E::Const(_)) => value = code.clone(),
                    _ => return Ok(ir::Pat::Const(i)),
                },
                _ => unreachable!("a constant is code of its own"),
            }
        }
    }

    /// The type of a number in a pattern for a value of type `ty`. `own` is the type it ends in.
    fn number_pat(&mut self, own: Option<&Ty>, kind: VarKind, ty: &Ty, span: Span) -> R<Ty> {
        let Some(own) = own else {
            let t = self.fresh(kind, span);
            self.coerce(&t, ty, span)?;
            return Ok(t);
        };
        if !self.unify(own, ty) {
            let (want, got) = (self.show(&self.apply(ty)), self.show(own));
            return Err(Diag::new(span, format!("expected `{want}`, found `{got}`"))
                .help("change the type at the end of the number, or leave it out"));
        }
        Ok(own.clone())
    }

    pub(super) fn not_in_const(&self, span: Span) -> R<()> {
        match self.cx.f.fixed {
            Some(what) => err(span, format!("{what} cannot call functions or return")),
            None => Ok(()),
        }
    }

    /// Checks an expression, using `want` as a hint where its type is otherwise ambiguous.
    fn infer(&mut self, e: &'a Expr, want: &Want) -> R<(E, Ty)> {
        let span = e.span;
        Ok(match &e.kind {
            ExprKind::Int(value, own) => self.int_lit(false, *value, own.as_ref(), span),
            ExprKind::Neg(inner) if matches!(inner.kind, ExprKind::Int(..)) => {
                let ExprKind::Int(value, own) = &inner.kind else {
                    unreachable!()
                };
                self.int_lit(true, *value, own.as_ref(), span)
            }
            ExprKind::Float(f, own) => {
                let t = own.clone().unwrap_or_else(|| self.fresh(VarKind::Float, span));
                (E::Lit(self.lit(t.clone(), Lit::Float(*f), span)), t)
            }
            ExprKind::Duration(nanos) => self.duration(*nanos),
            ExprKind::Instant(nanos) => (self.pooled(Value::Instant(std::rc::Rc::new(*nanos))), Ty::Instant),
            ExprKind::Neg(inner) if matches!(inner.kind, ExprKind::Duration(_)) => {
                let ExprKind::Duration(nanos) = &inner.kind else {
                    unreachable!()
                };
                self.duration(-nanos)
            }
            ExprKind::Bool(b) => (self.pooled(Value::Bool(*b)), Ty::Bool),
            ExprKind::Char(c) => (self.pooled(Value::Char(*c)), Ty::Char),
            ExprKind::Str(pieces) => {
                if let [ast::Piece::Lit(s)] = pieces.as_slice() {
                    return Ok((self.pooled(Value::str(s.as_str())), Ty::Str));
                }
                let mut out = Vec::new();
                for p in pieces {
                    out.push(match p {
                        ast::Piece::Lit(s) => ir::Piece::Lit(s.clone()),
                        ast::Piece::Expr(e) => ir::Piece::Expr(self.expr(e, &Want::Any)?.0),
                    });
                }
                (E::Interp(out), Ty::Str)
            }
            ExprKind::Var { .. } => {
                let o = self.operand(e)?;
                self.by_value(o, span)?
            }
            ExprKind::Field(b, f) => {
                if let Some(path) = self.path_in_front(b) {
                    return self.named_in(&path, f, want, span);
                }
                if Self::is_place(e) {
                    let o = self.operand(e)?;
                    return self.by_value(o, span);
                }
                let (b_ir, t) = self.expr(b, &Want::Any)?;
                let (i, t) = self.field(&t, f, b.span)?;
                (E::Field(Box::new(b_ir), i), t)
            }
            ExprKind::Index(b, i) => {
                if Self::is_place(e) {
                    let o = self.operand(e)?;
                    return self.by_value(o, span);
                }
                let (b_ir, t) = self.expr(b, &Want::Any)?;
                self.index_of(b_ir, t, i, b.span, span)?
            }
            ExprKind::Name(n) => return self.name(n, want, span),
            ExprKind::Call { name, targs, args } => self.call(None, name, targs, args, want, span)?,
            ExprKind::CallValue(callee, args) => {
                self.not_in_const(span)?;
                let held = self.immediate_fn(callee)?;
                let (f, t) = match held {
                    Some(slot) => self.load_fn(slot),
                    None => self.expr(callee, &Want::Any)?,
                };
                self.call_of_value(f, &t, held, callee, args, span)?
            }
            ExprKind::Method {
                recv,
                name,
                targs,
                args,
            } => match self.path_in_front(recv) {
                Some(path) => self.call(Some(&path), name, targs, args, want, span)?,
                None => self.method(recv, name, targs, args, span)?,
            },
            ExprKind::Neg(inner) => {
                let (i, t) = self.expr(inner, &Want::Any)?;
                if self.operator(NEG, &t).is_some() {
                    return self.call_operator(NEG, &t, vec![i], span);
                }
                self.need(&t, Need::Negate, span);
                self.math(&t);
                (E::Neg(Box::new(i), span), t)
            }
            ExprKind::Not(inner) => {
                let (i, _) = self.expr(inner, &Want::Ty(Ty::Bool))?;
                (E::Not(Box::new(i)), Ty::Bool)
            }
            ExprKind::Is(..) | ExprKind::Binary(BinOp::And, ..) => {
                self.cx.f.scopes.push(HashMap::new());
                let c = self.condition(e)?;
                self.end_condition();
                (c, Ty::Bool)
            }
            ExprKind::Binary(op, l, r) => self.binary(*op, l, r, span)?,
            ExprKind::Range { lo, hi, inclusive } => {
                // A type that is known tells what is wrong with a number in it.
                let item = match want {
                    Want::Ty(t) => match self.shallow(t) {
                        Ty::Adt(RANGE | SEQ, item) => Want::Ty(item[0].clone()),
                        _ => Want::Any,
                    },
                    _ => Want::Any,
                };
                let (first, t) = self.expr(lo, &item)?;
                self.need(&t, Need::Range, lo.span);
                let end = match hi {
                    Some(hi) => E::Variant(OPTION, SOME, vec![self.expr(hi, &Want::Ty(t.clone()))?.0]),
                    None => E::Variant(OPTION, NONE, vec![]),
                };
                let inclusive = self.pooled(Value::Bool(*inclusive));
                (
                    E::Struct(RANGE, vec![(0, first), (1, end), (2, inclusive)]),
                    builtins::range(t),
                )
            }
            ExprKind::Cast(inner, to) => {
                let (i, t) = self.expr(inner, &Want::Any)?;
                let to_ty = self.lower_here(to)?;
                let need = match to_ty {
                    _ if self.is_int(&to_ty) => Need::Code,
                    _ if self.is_num(&to_ty) => Need::Number,
                    Ty::Char => Need::Int,
                    _ => {
                        let d = Diag::new(to.span, "`as` only converts to number types and `char`");
                        return Err(match to_ty {
                            Ty::Param(p) => self.add_bound(d, p, "Num"),
                            _ => d,
                        });
                    }
                };
                self.need(&t, need, inner.span);
                self.math(&to_ty);
                (E::Cast(Box::new(i), self.zero(&to_ty, span), span), to_ty)
            }
            ExprKind::Try(kind, inner) => self.try_expr(*kind, inner, span)?,
            ExprKind::While(label, cond, body) => {
                self.cx.f.scopes.push(HashMap::new());
                let c = self.condition(cond)?;
                self.push_loop(label.as_ref())?;
                let (b, _) = self.block(body, &Want::Nothing)?;
                self.cx.f.loops.pop();
                self.end_condition();
                (E::While(Box::new(c), Box::new(b)), Ty::Unit)
            }
            ExprKind::For { label, pat, iter, body } => (self.for_loop(label.as_ref(), pat, iter, body)?, Ty::Unit),
            ExprKind::Return(value) => {
                self.not_in_const(span)?;
                self.not_in_default("return", span)?;
                let ret = self.cx.f.ret.clone();
                let v = match value {
                    Some(v) if self.cx.f.yields.is_some() => {
                        return Err(Diag::new(v.span, "a function that uses `yield` cannot return a value")
                            .help("give the value with `yield`, and end early with a plain `return`"));
                    }
                    Some(v) => self.expr(v, &Want::Ty(ret))?.0,
                    None => {
                        self.coerce(&Ty::Unit, &ret, span)?;
                        E::Unit
                    }
                };
                (E::Return(Box::new(v)), Ty::Never)
            }
            ExprKind::Yield(value) => {
                self.not_in_default("yield", span)?;
                let Some(t) = self.cx.f.yields.clone() else {
                    return err(span, "`yield` only works inside a function");
                };
                (E::Yield(Box::new(self.expr(value, &Want::Ty(t))?.0)), Ty::Unit)
            }
            ExprKind::Break(label, value) => (self.break_expr(label.as_ref(), value.as_deref(), span)?, Ty::Never),
            ExprKind::Continue(label) => (E::Continue(self.find_loop(label.as_ref(), span)?.1), Ty::Never),
            ExprKind::Assign { target, op, value } => self.assign(target, *op, value, span)?,
            ExprKind::Ignore(value) => (E::Drop(Box::new(self.expr(value, &Want::Any)?.0)), Ty::Unit),
            ExprKind::Block(_)
            | ExprKind::If(..)
            | ExprKind::Match(..)
            | ExprKind::Closure(_)
            | ExprKind::Spawn(_)
            | ExprKind::Struct(..)
            | ExprKind::Loop(..)
            | ExprKind::Arr(_)
            | ExprKind::Map(_)
            | ExprKind::Variant(..)
            | ExprKind::Tuple(_) => {
                unreachable!("handled in `expr`")
            }
        })
    }

    /// The type or module that stands in front of a `.`, as in `Shape.circle(2.0)`. There is
    /// none if a value does, as in `LIMITS.len()`. A path that means nothing is taken for one.
    fn path_in_front(&self, e: &Expr) -> Option<ast::Ident> {
        let mut names = Vec::new();
        let mut first = e;
        while let ExprKind::Field(b, name) = &first.kind {
            names.push(name);
            first = b;
        }
        let ExprKind::Name(name) = &first.kind else {
            return None;
        };
        let mut path = ast::Ident {
            name: name.clone(),
            span: first.span,
        };
        loop {
            let next = names.pop();
            if self.head_named(&path.name).is_some() {
                // Nested prelude types such as `Json.Value` and `Type.Field`.
                if let Some(sub) = next
                    && self.head_named(&path.join(sub).name).is_some()
                {
                    path = path.join(sub);
                    continue;
                }
                // What follows a type is a value.
                return next.is_none().then_some(path);
            }
            let n = &path.name;
            if self.find_const(n).is_some()
                || self.look(&self.fn_names, names::ItemKind::Fn, n).is_some()
                || builtins::is_reserved(n)
            {
                return None;
            }
            let Some(next) = next else {
                return Some(path);
            };
            path = path.join(next);
        }
    }

    /// A value named by its type or module, as in `Color.red` or `shop.LIMIT`.
    fn named_in(&mut self, path: &ast::Ident, name: &ast::Ident, want: &Want, span: Span) -> R<(E, Ty)> {
        let full = path.join(name).name;
        if self.is_module(&path.name) {
            return self.name(&full, want, span);
        }
        if let Some(head) = self.head_named(&path.name) {
            if let Some(c) = self.type_const(head, &name.name) {
                self.reach_const(c, name.span)?;
                return self.constant(c, span);
            }
            if !matches!(head, Head::Adt(_))
                && let Some(&fid) = self.methods.get(&(head, name.name.clone()))
            {
                self.reach_fn(fid, name.span)?;
                return Err(Diag::new(span, format!("`{full}` is a function"))
                    .help("call it, or put the call in a closure to pass it on"));
            }
        }
        let of_json = path.name == "Json" && matches!(name.name.as_str(), "encode" | "decode");
        let is_fn = of_json || path.name == "Type" && name.name == "of";
        if is_fn || self.type_fn(path, name)?.is_some() {
            return Err(Diag::new(span, format!("`{full}` is a function")).help(format!("call it, as in `{full}()`")));
        }
        if let Some(tid) = self.find_trait(&path.name) {
            if !self.trait_methods(tid).contains(&name.name.as_str()) {
                return Err(self.no_trait_method(tid, name));
            }
            return Err(
                Diag::new(span, format!("`{full}` is a method")).help(format!("call it, as in `{full}($value)`"))
            );
        }
        let id = self.adt_in_path(path)?;
        if let Some(v) = self.variant_named(id, &name.name) {
            return self.variant(id, v, None, want, span);
        }
        if let Some(fid) = self.methods.get(&(Head::Adt(id), name.name.clone())) {
            self.reach_fn(*fid, name.span)?;
            return Err(Diag::new(span, format!("`{full}` is a function"))
                .help("call it, or put the call in a closure to pass it on"));
        }
        if path.name == "self"
            && let Some(value) = self.variable("self")
        {
            return Err(Diag::new(path.span, "`self` alone is the type, not the value")
                .help(format!("write `{value}.{}`", name.name)));
        }
        let what = match &self.adts[id as usize].kind {
            AdtKind::Struct(_) => "constant",
            AdtKind::Enum(_) => "variant or constant",
        };
        err(name.span, format!("`{}` has no {what} `{}`", path.name, name.name))
    }

    /// A constant, or a function as a value.
    fn name(&mut self, n: &str, want: &Want, span: Span) -> R<(E, Ty)> {
        if let Some(c) = self.find_const(n) {
            return self.constant(c, span);
        }
        if n == "nothing" {
            return Ok((E::Unit, Ty::Unit));
        }
        if self.in_built_in() && n == "__uuid_nil" {
            return Ok((self.pooled(Value::Uuid(std::rc::Rc::new(0))), Ty::Uuid));
        }
        if self.in_built_in() && n == "__uuid_max" {
            return Ok((self.pooled(Value::Uuid(std::rc::Rc::new(u128::MAX))), Ty::Uuid));
        }
        if self.in_built_in() && n == "__dur_zero" {
            return Ok((self.pooled(Value::Dur(std::rc::Rc::new(0))), Ty::Dur));
        }
        if n == "none" {
            return self.variant(OPTION, NONE, None, want, span);
        }
        if let Some(fid) = self.look(&self.fn_names, names::ItemKind::Fn, n) {
            let sig = self.fns[fid as usize].clone();
            let s = self.instantiate(&sig.params, span);
            self.check_http_call(fid, &s, span)?;
            let params = sig.inputs.iter().map(|(m, t)| (caller_mode(*m), subst(t, &s)));
            let ty = Ty::Fn(params.collect(), subst(&sig.ret, &s).into());
            let value = self.fn_value(fid);
            if let (E::Lit(l), Some(types)) = (&value, self.used(&s, span)) {
                self.fn_values.insert(*l, (fid, types));
            }
            return Ok((value, ty));
        }
        if self.is_module(n) {
            return Err(Diag::new(span, format!("`{n}` is a module, not a value"))
                .help(format!("name something in it, as in `{n}.name`")));
        }
        if n == "self" {
            return Err(if let Some(value) = self.variable("self") {
                Diag::new(span, "`self` alone is the type, not the value").help(format!("write `{value}`"))
            } else if self.cx.types.contains_key("self") {
                Diag::new(span, "`self` is a type, not a value")
            } else {
                Diag::new(span, "`self` only means something in a type, a `trait` or an `extend`")
            });
        }
        let d = self.no_such("name", n, span);
        Err(if let "checked" | "unchecked" = n {
            d.help(format!("write `{n}(..)` or `{n} {{ .. }}`"))
        } else if builtins::is_function(n) {
            d.help(format!(
                "a built-in function is not a value; wrap it, as in `|$x| {n}($x)`"
            ))
        } else if d.help.is_some() || n.contains('.') {
            d
        } else if let Want::Ty(t) = want
            && self.has_variant(t, n)
        {
            d.help(format!("write `.{n}`"))
        } else if let Some(type_) = self.type_with_const(n) {
            d.help(format!("write `{type_}.{n}`"))
        } else {
            d.help(format!("variables are written `${n}` or `@{n}`"))
        })
    }

    /// A type that has a constant with this name, preferably the one that this stands in.
    fn type_with_const(&self, name: &str) -> Option<&str> {
        let own = self.head_named("self").and_then(|h| self.type_const(h, name));
        if own.is_some() {
            return Some("self");
        }
        let consts = self.type_consts.iter();
        let types = consts.filter(|((_, n), all)| n == name && all.iter().any(|c| self.sees_const(*c)));
        types
            .filter_map(|((head, _), _)| if let Head::Adt(id) = head { Some(*id) } else { None })
            .min()
            .map(|id| self.adts[id as usize].name.as_str())
    }

    /// `250ms`.
    fn duration(&mut self, nanos: i128) -> (E, Ty) {
        let value = Value::Dur(std::rc::Rc::new(nanos));
        (self.pooled(value), Ty::Dur)
    }

    fn int_lit(&mut self, neg: bool, value: u128, own: Option<&Ty>, span: Span) -> (E, Ty) {
        let t = own.cloned().unwrap_or_else(|| self.fresh(VarKind::Int, span));
        (E::Lit(self.lit(t.clone(), Lit::Int { neg, value }, span)), t)
    }

    fn binary(&mut self, op: BinOp, l: &'a Expr, r: &'a Expr, span: Span) -> R<(E, Ty)> {
        if op == BinOp::Or {
            let (l, _) = self.expr(l, &Want::Ty(Ty::Bool))?;
            let (r, _) = self.expr(r, &Want::Ty(Ty::Bool))?;
            return Ok((E::Or(Box::new(l), Box::new(r)), Ty::Bool));
        }
        // In `.open == $status` the right side tells the enum.
        let right = match (&l.kind, &r.kind) {
            (ExprKind::Variant(..), ExprKind::Variant(..)) => None,
            (ExprKind::Variant(..), _) => Some(self.expr(r, &Want::Any)?),
            _ => None,
        };
        let (li, lt) = match &right {
            Some((_, t)) => self.expr(l, &self.join_want(&Want::Any, t))?,
            None => self.expr(l, &Want::Any)?,
        };
        if let Some(tid) = operators::of(op)
            && let Some(rt) = self.operator(tid, &lt)
        {
            let ri = self.expr(r, &Want::Ty(rt))?.0;
            return self.call_operator(tid, &lt, vec![li, ri], span);
        }
        if self.shallow(&lt) == Ty::Instant {
            if op == BinOp::Add {
                let (ri, _) = self.expr(r, &Want::Ty(Ty::Dur))?;
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Instant));
            }
            if op == BinOp::Sub {
                let (ri, rt) = self.expr(r, &Want::Any)?;
                if let Err(d) = self.coerce(&rt, &Ty::Instant, r.span) {
                    return Err(if self.shallow(&rt) == Ty::Dur && d.help.is_none() {
                        d.help(
                            "subtracting two `instant`s gives a `dur`; use `.sub($duration)` for an earlier `instant`",
                        )
                    } else {
                        d
                    });
                }
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Dur));
            }
        }
        if self.shallow(&lt) == Ty::Dur && matches!(op, BinOp::Mul | BinOp::Div) {
            let (ri, _) = self.expr(r, &Want::Ty(Ty::Int(IntTy::I64)))?;
            self.math(&lt);
            return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Dur));
        }
        self.no_math_with_adt(op, &lt, span)?;
        if matches!(op, BinOp::Shl | BinOp::Shr) {
            let (ri, rt) = self.expr(r, &Want::Any)?;
            self.need(&lt, Need::Arith(op), l.span);
            self.need(&rt, Need::Int, r.span);
            return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), lt));
        }
        let (ri, rt) = match right {
            Some(right) => right,
            None => match self.expr(r, &self.join_want(&Want::Any, &lt)) {
                Ok(right) => right,
                Err(d) => return Err(self.other_side(d, op, r)),
            },
        };
        let t = if self.shallow(&lt) == Ty::Never { rt } else { lt };
        let (need, ty) = match op {
            BinOp::Eq | BinOp::Ne => {
                self.need(&t, Need::Bound(EQUAL), span);
                return Ok((self.equality(op == BinOp::Ne, &t, li, ri, span)?, Ty::Bool));
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                self.need(&t, Need::Bound(ORDERED), span);
                if self.has_own_order(&t) {
                    self.not_in_const(span)?;
                    return Ok((E::Compare(op, Box::new(li), Box::new(ri), None, span), Ty::Bool));
                }
                return Ok((E::Binary(op, Box::new(li), Box::new(ri), span), Ty::Bool));
            }
            _ => (Need::Arith(op), t.clone()),
        };
        if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem) {
            self.math(&t);
        }
        self.need(&t, need, span);
        Ok((E::Binary(op, Box::new(li), Box::new(ri), span), ty))
    }

    /// Structs and enums have no operators but those that compare. This says so before the
    /// right side is asked to be of the same type.
    fn no_math_with_adt(&self, op: BinOp, left: &Ty, span: Span) -> R<()> {
        use BinOp::*;
        match self.shallow(left) {
            t @ Ty::Adt(..) if !matches!(op, Eq | Ne | Lt | Le | Gt | Ge | And | Or) => {
                self.require(&self.apply(&t), Need::Arith(op), span)
            }
            _ => Ok(()),
        }
    }

    /// The places that `(@a, @b) = ..` changes, and their types.
    fn dest(&mut self, e: &'a Expr) -> R<(ir::Dest, Ty)> {
        match &e.kind {
            ExprKind::Name(n) if n == "_" => Ok((ir::Dest::Skip, self.fresh(VarKind::Any, e.span))),
            ExprKind::Tuple(parts) => {
                let parts = parts.iter().map(|p| self.dest(p)).collect::<R<Vec<_>>>()?;
                let (parts, tys): (Vec<_>, Vec<_>) = parts.into_iter().unzip();
                Ok((ir::Dest::Parts(parts), Ty::Tuple(tys.into())))
            }
            _ => {
                let p = self.mutable_place(e, "change")?;
                Ok((ir::Dest::Place(p.ir), p.ty))
            }
        }
    }

    fn assign(&mut self, target: &'a Expr, op: Option<BinOp>, value: &'a Expr, span: Span) -> R<(E, Ty)> {
        if let (ExprKind::Tuple(_), None) = (&target.kind, op) {
            let (dest, t) = self.dest(target)?;
            let (v, _) = self.expr(value, &Want::Ty(t))?;
            return Ok((E::AssignParts(dest, Box::new(v)), Ty::Unit));
        }
        let p = self.mutable_place(target, "change")?;
        if let Some(op) = op {
            if self.shallow(&p.ty) == Ty::Instant && op == BinOp::Add {
                let (v, _) = self.expr(value, &Want::Ty(Ty::Dur))?;
                return Ok((E::AssignOp(p.ir, op, Box::new(v), span), Ty::Unit));
            }
            if self.shallow(&p.ty) == Ty::Instant && op == BinOp::Sub {
                return Err(Diag::new(span, "`instant` cannot be used in arithmetic")
                    .help("subtracting two `instant`s gives a `dur`; use `@x = @x.sub($duration)` to move it back"));
            }
            if self.shallow(&p.ty) == Ty::Dur && matches!(op, BinOp::Mul | BinOp::Div) {
                let (v, _) = self.expr(value, &Want::Ty(Ty::Int(IntTy::I64)))?;
                self.math(&p.ty);
                return Ok((E::AssignOp(p.ir, op, Box::new(v), span), Ty::Unit));
            }
            if let Some(tid) = operators::of(op)
                && let Some(right) = self.operator(tid, &p.ty)
            {
                let v = self.expr(value, &Want::Ty(right))?.0;
                return self.assign_operator(tid, p.ir, &p.ty, v, span);
            }
            self.no_math_with_adt(op, &p.ty, span)?;
        }
        let (v, _) = self.expr(value, &Want::Ty(p.ty.clone()))?;
        let v = Box::new(v);
        Ok(match op {
            None => (E::Assign(p.ir, v), Ty::Unit),
            Some(op) => {
                self.need(&p.ty, Need::Arith(op), span);
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem) {
                    self.math(&p.ty);
                }
                (E::AssignOp(p.ir, op, v, span), Ty::Unit)
            }
        })
    }

    fn push_loop(&mut self, label: Option<&ast::Ident>) -> R<()> {
        if let Some(l) = label
            && self.cx.f.loops.iter().any(|x| x.label.as_ref() == Some(&l.name))
        {
            return err(l.span, format!("a loop around this is already called `{}`", l.name));
        }
        self.cx.f.loops.push(Loop {
            label: label.map(|l| l.name.clone()),
            ..Loop::default()
        });
        Ok(())
    }

    /// The place of a loop among the enclosing ones, and how many are inside it.
    fn find_loop(&self, label: Option<&ast::Ident>, span: Span) -> R<(usize, u32)> {
        let loops = &self.cx.f.loops;
        let i = match label {
            Some(l) => match loops.iter().position(|x| x.label.as_ref() == Some(&l.name)) {
                Some(i) => i,
                None => return err(l.span, format!("no loop around this is called `{}`", l.name)),
            },
            None if loops.is_empty() => return err(span, "this is not inside a loop"),
            None => loops.len() - 1,
        };
        Ok((i, (loops.len() - 1 - i) as u32))
    }

    fn loop_expr(&mut self, label: Option<&ast::Ident>, body: &'a Block, want: &Want) -> R<(E, Ty)> {
        self.push_loop(label)?;
        let this = self.cx.f.loops.last_mut().expect("just pushed");
        this.gives = true;
        if let Want::Ty(t) = want {
            this.ty = Some(t.clone());
        }
        let (b, _) = self.block(body, &Want::Nothing)?;
        let this = self.cx.f.loops.pop().expect("pushed above");
        let ty = this.ty.filter(|_| this.breaks).unwrap_or(Ty::Never);
        Ok((E::Loop(Box::new(b)), ty))
    }

    fn break_expr(&mut self, label: Option<&ast::Ident>, value: Option<&'a Expr>, span: Span) -> R<E> {
        if let Some(Expr {
            kind: ExprKind::Name(n),
            span,
        }) = value
            && self
                .cx
                .f
                .loops
                .iter()
                .any(|l| l.label.as_ref().is_some_and(|l| l[1..] == *n))
            && self.find_const(n).is_none()
        {
            return Err(Diag::new(*span, "a label starts with `'`").help(format!("write `break '{n}`")));
        }
        let (i, inside) = self.find_loop(label, span)?;
        self.cx.f.loops[i].breaks = true;
        let known = self.cx.f.loops[i].ty.clone();
        let Some(value) = value else {
            if self.cx.f.loops[i].gives {
                match known {
                    Some(t) => self.coerce(&Ty::Unit, &t, span)?,
                    None => self.cx.f.loops[i].ty = Some(Ty::Unit),
                }
            }
            return Ok(E::Break(inside, None));
        };
        if !self.cx.f.loops[i].gives {
            return Err(Diag::new(value.span, "only `loop` can give a value")
                .help("`while` and `for` may end without reaching a `break`, so store the value in a variable"));
        }
        let (e, t) = self.expr(value, &known.clone().map_or(Want::Any, Want::Ty))?;
        if known.is_none() && self.shallow(&t) != Ty::Never {
            self.cx.f.loops[i].ty = Some(t);
        }
        Ok(E::Break(inside, Some(Box::new(e))))
    }

    fn for_loop(&mut self, label: Option<&ast::Ident>, pat: &'a Pat, iter: &'a Iter, body: &'a Block) -> R<E> {
        let (source, over, over_span) = match iter {
            Iter::Value(Expr {
                kind:
                    ExprKind::Range {
                        lo,
                        hi: Some(hi),
                        inclusive,
                    },
                ..
            }) => {
                loop_ref(pat, false)?;
                let (first, t) = self.expr(lo, &Want::Any)?;
                self.need(&t, Need::Count, lo.span);
                let (hi, _) = self.expr(hi, &Want::Ty(t.clone()))?;
                if let PatKind::Tuple(_) = pat.kind {
                    return err(pat.span, "a range gives one number at a time");
                }
                let (_, slot, body) = self.loop_body(label, None, (pat, t), body)?;
                return Ok(E::ForRange {
                    slot,
                    lo: Box::new(first),
                    hi: Box::new(hi),
                    inclusive: *inclusive,
                    body: Box::new(body),
                });
            }
            Iter::Value(e) => {
                let (ir, t) = self.expr(e, &Want::Any)?;
                (Ok(ir), t, e.span)
            }
            Iter::Ref(e) if changes(pat) => {
                let p = self.mutable_place(e, "change")?;
                (Err((p.ir, p.path)), p.ty, e.span)
            }
            Iter::Ref(e) if self.constant_in(e).is_some() => {
                let (ir, t) = self.expr(e, &Want::Any)?;
                (Ok(ir), t, e.span)
            }
            Iter::Ref(e) => {
                if !Self::is_place(e) {
                    return err(e.span, "`&` needs a variable");
                }
                let Operand::Place(p) = self.place(e)? else {
                    return err(e.span, "`&` needs a variable");
                };
                self.check_free(&p, e.span)?;
                (Ok(E::Load(p.ir)), p.ty, e.span)
            }
        };
        let mut over = self.known(&over, over_span)?;
        let mut source = source;
        if let (Ok(ir), Iter::Value(_)) = (&mut source, iter)
            && !matches!(over, Ty::Arr(_) | Ty::Map(..) | Ty::Str | Ty::Adt(SEQ | RANGE, _))
            && self.item_of(&over).is_some()
        {
            (*ir, over) = self.items_of(std::mem::take(ir), &over, over_span)?;
        }
        let (key, var) = match (&over, &pat.kind) {
            (Ty::Map(k, v), PatKind::Tuple(pats)) if pats.len() == 2 => {
                if let PatKind::Ref { .. } = pats[0].kind {
                    return err(pats[0].span, "a map key cannot be taken by reference");
                }
                (Some((&pats[0], (**k).clone())), (&pats[1], (**v).clone()))
            }
            (Ty::Map(..), _) => {
                return Err(Diag::new(over_span, "looping over a `map` needs a key and a value")
                    .help("write `for ($key, $value) in ..`"));
            }
            (Ty::Arr(t), _) => (None, (pat, (**t).clone())),
            (Ty::Str, _) if source.is_ok() => (None, (pat, Ty::Char)),
            (Ty::Adt(SEQ, t), _) if source.is_ok() => (None, (pat, t[0].clone())),
            (Ty::Adt(RANGE, t), _) if source.is_ok() => {
                self.need(&t[0], Need::Count, over_span);
                (None, (pat, t[0].clone()))
            }
            _ => {
                let t = self.apply(&over);
                let d = Diag::new(over_span, format!("cannot loop over `{}` like this", self.show(&t)));
                return Err(match self.item_of(&t) {
                    Some(_) => d.help("remove the `&`, which only works for an `arr` or a `map`"),
                    None => self.iterable_help(d, &t),
                });
            }
        };
        loop_ref(var.0, matches!(iter, Iter::Ref(_)))?;
        if let PatKind::Tuple(_) = var.0.kind
            && !matches!(self.shallow(&var.1), Ty::Tuple(_))
            && !self.unknown(&var.1)
        {
            let t = self.show(&self.apply(&var.1));
            return Err(Diag::new(var.0.span, format!("the items are `{t}`, not tuples"))
                .help("only a `map` gives a key and a value"));
        }
        match source {
            Ok(ir) => {
                let (key, var, body) = self.loop_body(label, key, var, body)?;
                Ok(E::For(
                    Box::new(ir),
                    Box::new(ir::For {
                        span: over_span,
                        key,
                        var,
                        body,
                    }),
                ))
            }
            Err((place, path)) => {
                self.cx.f.borrowed.push((place.slot, path));
                let (key, var, body) = self.loop_body(label, key, var, body)?;
                self.cx.f.borrowed.pop();
                Ok(E::ForRef(
                    place,
                    Box::new(ir::For {
                        span: over_span,
                        key,
                        var,
                        body,
                    }),
                ))
            }
        }
    }

    /// Calls `to_seq` of a value whose type is `Iter`.
    fn items_of(&mut self, value: E, t: &Ty, span: Span) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let info = &self.traits[ITER as usize];
        let (sig, self_param) = (info.methods[0].0.clone(), info.self_param);
        self.need(t, Need::Bound(Bound::Trait(ITER)), span);
        let s = self.instantiate_from(Subst::from([(self_param, t.clone())]), &sig.params, span);
        self.link_items(None)?;
        let call = ir::Call {
            args: vec![ir::Arg::Value(value)],
            types: self.used(&s, span),
            ..call_of(span)
        };
        Ok((E::TraitCall(ITER, 0, Box::new(call)), subst(&sig.ret, &s)))
    }

    fn loop_body(
        &mut self,
        label: Option<&ast::Ident>,
        key: Option<(&'a Pat, Ty)>,
        var: (&'a Pat, Ty),
        body: &'a Block,
    ) -> R<(Option<u32>, u32, E)> {
        self.scoped(|c| {
            let mut parts = Vec::new();
            let key = match key {
                Some((p, t)) => Some(c.loop_var(p, t, &mut parts)?),
                None => None,
            };
            let var = c.loop_var(var.0, var.1, &mut parts)?;
            c.push_loop(label)?;
            let (b, _) = c.block(body, &Want::Nothing)?;
            c.cx.f.loops.pop();
            Ok((key, var, after(parts, b)))
        })
    }

    /// The slot a loop puts a value in. `parts` gets what takes the value apart.
    fn loop_var(&mut self, p: &'a Pat, ty: Ty, parts: &mut Vec<E>) -> R<u32> {
        match &p.kind {
            PatKind::Var { name, mutable } | PatKind::Ref { name, mutable } => {
                let slot = self.declare_local(name, *mutable, ty, p.span)?;
                self.cx.f.locals[slot as usize].lent = matches!(p.kind, PatKind::Ref { .. });
                Ok(slot)
            }
            _ => {
                let slot = self.declare_local("", false, ty.clone(), p.span)?;
                parts.push(self.unpack_slot(p, slot, &ty)?);
                Ok(slot)
            }
        }
    }

    // ---- structs, variants and calls ----

    fn find_adt(&self, name: &str) -> Option<u32> {
        if name == "self"
            && let Some(Ty::Adt(id, _)) = self.cx.types.get("self")
        {
            return Some(*id);
        }
        self.look(&self.adt_names, names::ItemKind::Type, name)
    }

    /// The type with this name, which can also be a built-in one.
    fn head_named(&self, name: &str) -> Option<Head> {
        if name == "self" {
            return self.cx.types.get("self")?.head();
        }
        let simple = [
            ("bool", Head::Bool),
            ("char", Head::Char),
            ("f32", Head::F32),
            ("f64", Head::F64),
            ("str", Head::Str),
            ("uuid", Head::Uuid),
            ("dur", Head::Dur),
            ("instant", Head::Instant),
            ("secret", Head::Secret),
            ("arr", Head::Arr),
            ("map", Head::Map),
        ];
        let ints = IntTy::ALL.iter().map(|t| (t.name(), Head::Int(*t)));
        let found = simple.into_iter().chain(ints).find(|(n, _)| *n == name);
        found
            .map(|(_, head)| head)
            .or_else(|| self.find_adt(name).map(Head::Adt))
    }

    /// The trait with this name, unless a type parameter hides it.
    fn find_trait(&self, name: &str) -> Option<u32> {
        let hidden = self.cx.types.contains_key(name);
        self.look(&self.trait_names, names::ItemKind::Trait, name)
            .filter(|_| !hidden)
    }

    fn adt_named(&self, t: &ast::Ident) -> R<u32> {
        self.find_adt(&t.name)
            .ok_or_else(|| self.no_such("struct or enum", &t.name, t.span))
    }

    /// The type in front of the last name in a path. A module or a variable could be meant too.
    fn adt_in_path(&self, t: &ast::Ident) -> R<u32> {
        let n = &t.name;
        if let Some(id) = self.find_adt(n) {
            let of_http = |name| self.http_type(name) == Some(id);
            if !self.in_built_in() && (of_http("Client") || of_http("Session")) {
                self.sessions.set(true);
            }
            return Ok(id);
        }
        if n == "self"
            && let Some(value) = self.variable("self")
        {
            return Err(Diag::new(t.span, "`self` alone is the type, not the value").help(format!("write `{value}`")));
        }
        if is_builtin_type(n) || self.cx.types.contains_key(n) {
            return err(t.span, format!("the type `{n}` has no functions of its own"));
        }
        if let Some(variable) = self.variable(n) {
            return Err(
                Diag::new(t.span, format!("unknown name `{n}`")).help(format!("the variable is written `{variable}`"))
            );
        }
        Err(self.no_such_path(t))
    }

    /// A variable as it is written, found by its name without the `$` or `@`.
    fn variable(&self, name: &str) -> Option<String> {
        let mut frames = self.cx.outer.iter().chain([&self.cx.f]).rev();
        let mutable = frames.find_map(|f| {
            let slot = f.scopes.iter().rev().find_map(|s| s.get(name))?;
            Some(f.locals[*slot as usize].mutable)
        })?;
        Some(format!("{}{name}", if mutable { '@' } else { '$' }))
    }

    pub(super) fn variant_named(&self, id: u32, name: &str) -> Option<u32> {
        match &self.adts[id as usize].kind {
            AdtKind::Enum(v) => v.iter().position(|(n, _)| n == name).map(|i| i as u32),
            AdtKind::Struct(_) => None,
        }
    }

    /// Fresh type arguments for a struct or enum.
    fn new_adt(&mut self, id: u32, span: Span) -> (Subst, Ty) {
        let params = self.adts[id as usize].params.clone();
        let s = self.instantiate(&params, span);
        let args = params.iter().map(|p| s[p].clone()).collect();
        let ty = Ty::Adt(id, args);
        if id > JSON_CASE && !params.is_empty() {
            self.need(&ty, Need::NoTask(Holder::Type), span);
        }
        (s, ty)
    }

    fn arr_lit(&mut self, items: &'a [ast::ArrItem], want: &Want, span: Span) -> R<(E, Ty)> {
        let t = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Arr(t) => (*t).clone(),
                _ => self.fresh(VarKind::Any, span),
            },
            _ => self.fresh(VarKind::Any, span),
        };
        let ty = Ty::Arr(t.clone().into());
        let mut parts = Vec::new();
        for run in items.chunk_by(|a, b| !a.spread && !b.spread) {
            if let [ast::ArrItem { spread: true, expr }] = run {
                parts.push(self.expr(expr, &Want::Ty(ty.clone()))?.0);
                continue;
            }
            let run = run.iter().map(|i| Ok(self.expr(&i.expr, &Want::Ty(t.clone()))?.0));
            parts.push(E::Arr(run.collect::<R<_>>()?));
        }
        // A built-in takes only so many arguments.
        while parts.len() > 1 {
            let mut rest = parts.into_iter().peekable();
            parts = vec![];
            while rest.peek().is_some() {
                parts.push(E::Builtin(ir::Builtin::Merge, rest.by_ref().take(100).collect(), span));
            }
        }
        Ok((parts.pop().unwrap_or(E::Arr(vec![])), ty))
    }

    fn map_lit(&mut self, pairs: &'a [(Expr, Expr)], want: &Want, span: Span) -> R<(E, Ty)> {
        let known = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Map(k, v) => Some(((*k).clone(), (*v).clone())),
                _ => None,
            },
            _ => None,
        };
        let (kt, vt) = known.unwrap_or_else(|| (self.fresh(VarKind::Any, span), self.fresh(VarKind::Any, span)));
        self.need(&kt, Need::Bound(Bound::Hash), span);
        let mut out = Vec::new();
        for (k, v) in pairs {
            let k = self.expr(k, &Want::Ty(kt.clone()))?.0;
            out.push((k, self.expr(v, &Want::Ty(vt.clone()))?.0));
        }
        Ok((E::Map(out), Ty::Map(kt.into(), vt.into())))
    }

    fn tuple_lit(&mut self, parts: &'a [Expr], want: &Want) -> R<(E, Ty)> {
        let tys: Vec<Ty> = match want {
            Want::Ty(t) => match self.shallow(t) {
                Ty::Tuple(tys) if tys.len() == parts.len() => tys.to_vec(),
                _ => vec![],
            },
            _ => vec![],
        };
        let mut out = Vec::new();
        let mut got = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            let t = match tys.get(i) {
                Some(t) => t.clone(),
                None => self.fresh(VarKind::Any, p.span),
            };
            out.push(self.expr(p, &Want::Ty(t.clone()))?.0);
            got.push(t);
        }
        Ok((E::Tuple(out), Ty::Tuple(got.into())))
    }

    fn struct_lit(
        &mut self,
        name: &ast::Ident,
        fields: &'a [(ast::Ident, Expr)],
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        if let Some((enum_, v)) = name.name.rsplit_once('.')
            && let Some(id) = self.find_adt(enum_)
            && let Some(i) = self.variant_named(id, v)
        {
            let first = self.adts[id as usize].fields[i as usize].names.first();
            let field = first.map_or(String::new(), |f| format!("{f}: "));
            return Err(Diag::new(name.span, format!("`{v}` is a variant, not a struct"))
                .help(format!("write `{}({field}..)`", name.name)));
        }
        let id = self.adt_named(name)?;
        if id == RANGE {
            return Err(Diag::new(name.span, "a range is not made by its fields").help("write `1...5` or `1..<5`"));
        }
        let AdtKind::Struct(decl) = &self.adts[id as usize].kind else {
            return err(
                name.span,
                format!("`{}` is an enum; name one of its variants", name.name),
            );
        };
        let decl = decl.clone();
        for (f, _) in fields {
            self.reach_field(id, f)?;
        }
        self.all_fields(id, name)?;
        let (s, ty) = self.new_adt(id, name.span);
        if let Want::Ty(t) = want
            && matches!(self.shallow(t), Ty::Adt(other, _) if other == id)
        {
            // Closures in the fields need to know the type arguments.
            self.unify(&ty, t);
        }
        let mut out: Vec<(u32, E)> = Vec::new();
        for (f, value) in fields {
            let Some(i) = decl.iter().position(|(n, _)| *n == f.name) else {
                return err(f.span, format!("`{}` has no field `{}`", name.name, f.name));
            };
            if out.iter().any(|(j, _)| *j == i as u32) {
                return err(f.span, format!("field `{}` is given twice", f.name));
            }
            let (e, _) = self.expr(value, &Want::Ty(subst(&decl[i].1, &s)))?;
            out.push((i as u32, e));
        }
        let missing: Vec<String> = (0..decl.len())
            .filter(|i| !out.iter().any(|(j, _)| *j == *i as u32))
            .map(|i| format!("`{}`", decl[i].0))
            .collect();
        if !missing.is_empty() {
            return err(span, format!("`{}` is missing {}", name.name, missing.join(", ")));
        }
        Ok((E::Struct(id, out), ty))
    }

    /// Refuses to make a struct whose module keeps some of its fields to itself.
    fn all_fields(&self, id: u32, name: &ast::Ident) -> R<()> {
        let adt = &self.adts[id as usize];
        if adt.private.is_empty() || self.is_inside(&adt.module) {
            return Ok(());
        }
        if adt.module.is_empty() {
            return err(name.span, format!("only the interpreter can make a `{}`", adt.name));
        }
        let mut makers: Vec<&str> = Vec::new();
        for ((head, f), fid) in &self.methods {
            let sig = &self.fns[*fid as usize];
            let makes = matches!(sig.ret, Ty::Adt(made, _) if made == id) && !sig.has_self;
            if *head == Head::Adt(id) && makes && self.reach_fn(*fid, name.span).is_ok() {
                makers.push(f);
            }
        }
        makers.sort_by_key(|f| (*f != "new", *f));
        let module = adt.module.trim_end_matches('.');
        let msg = format!(
            "`{}` has private fields, so only the module `{module}` can make it like this",
            adt.name
        );
        Err(Diag::new(name.span, msg).help(match makers.first() {
            Some(f) => format!("write `{}.{f}(..)`", name.name),
            None => "add a `pub fn` there that makes one, or write `pub` in front of its fields".into(),
        }))
    }

    /// `.name` or `.name(..)`, which goes by the type that is expected.
    fn short_variant(
        &mut self,
        name: &ast::Ident,
        args: Option<&'a [ast::Arg]>,
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        let t = match want {
            Want::Ty(t) if !self.unknown(t) => self.shallow(t),
            _ => {
                let d = Diag::new(span, format!("the enum of `.{}` is not known here", name.name));
                return Err(d.help(match self.enum_with(&name.name) {
                    Some("option" | "result") => format!("write `{}` without the `.`", name.name),
                    Some(enum_) => format!("write it in front, as in `{enum_}.{}`", name.name),
                    None => "write it in front, as in `Status.open`".into(),
                }));
            }
        };
        if let Ty::Adt(id, _) = t
            && let Some(v) = self.variant_named(id, &name.name)
        {
            let adt = &self.adts[id as usize];
            if let Some(d) = self.hidden_kind(&format!("{}{}", adt.module, adt.name), names::ItemKind::Type, span) {
                return Err(d);
            }
            return self.variant(id, v, args, want, span);
        }
        let d = self.no_short_variant(&t, name, args.unwrap_or_default());
        Err(if d.help.is_none() && self.dot_lines.contains(&name.span.start) {
            d.help("a statement such as `match` ends with its `}`; to go on from its value, put it in parentheses")
        } else {
            d
        })
    }

    /// The error for a `.name` when `t`, which is expected there, has no such variant.
    fn no_short_variant(&self, t: &Ty, name: &ast::Ident, args: &[ast::Arg]) -> Diag {
        let shown = self.show(&self.apply(t));
        let name_ = &name.name;
        let d = Diag::new(name.span, format!("`{shown}` has no variant `{name_}`"));
        let Ty::Adt(id, targs) = t else {
            return d;
        };
        let rest = if args.is_empty() { "" } else { "(..)" };
        let adt = &self.adts[*id as usize];
        if self.type_const(Head::Adt(*id), name_).is_some()
            || self.methods.contains_key(&(Head::Adt(*id), name_.clone()))
        {
            return d.help(format!(
                "only variants can be this short, so write `{}.{name_}{rest}`",
                adt.name
            ));
        }
        if let AdtKind::Struct(_) = adt.kind {
            return Diag::new(name.span, format!("`{shown}` is a struct, so it has no variants"));
        }
        let wraps: &[&str] = match *id {
            OPTION => &["some"],
            RESULT => &["ok", "err"],
            _ => &[],
        };
        match wraps.iter().zip(targs.iter()).find(|(_, t)| self.has_variant(t, name_)) {
            Some((wrap, _)) => d.help(format!("write `{wrap}(.{name_}{rest})`")),
            None => builtins::rust_name(d, name_),
        }
    }

    fn has_variant(&self, t: &Ty, name: &str) -> bool {
        matches!(self.shallow(t), Ty::Adt(id, _) if self.variant_named(id, name).is_some())
    }

    /// An enum with this variant that can be named here.
    fn enum_with(&self, variant: &str) -> Option<&str> {
        let mut enums = (0..self.adts.len() as u32)
            .rev()
            .filter(|id| self.variant_named(*id, variant).is_some());
        let id = enums.find(|id| self.find_adt(&self.adts[*id as usize].name) == Some(*id))?;
        Some(&self.adts[id as usize].name)
    }

    /// Explains an unknown field or method that may be meant as a variant on a line of its own.
    fn maybe_variant(&self, d: Diag, name: &ast::Ident) -> Diag {
        match self.enum_with(&name.name) {
            Some(enum_) if self.dot_lines.contains(&name.span.start) => d.help(format!(
                "a line that starts with `.` goes on with the line before; for the variant, write `{enum_}.{}`",
                name.name
            )),
            _ => d,
        }
    }

    /// Checks that `ok()`, which is short for `ok(nothing)`, stands where the value is of type `ty`.
    fn ok_nothing(&mut self, ty: &Ty, help: &str, span: Span) -> R<()> {
        if self.unify(&Ty::Unit, ty) {
            return Ok(());
        }
        let ty = self.show(&self.apply(ty));
        Err(Diag::new(span, format!("`ok()` is missing its value, which is of type `{ty}`")).help(help))
    }

    /// Makes a variant. `args` is none if it is written without parentheses.
    fn variant(&mut self, id: u32, v: u32, args: Option<&'a [ast::Arg]>, want: &Want, span: Span) -> R<(E, Ty)> {
        let is_ok = id == RESULT && v == OK && args.is_some_and(<[_]>::is_empty);
        let args = args.unwrap_or_default();
        let AdtKind::Enum(variants) = &self.adts[id as usize].kind else {
            unreachable!("found by name")
        };
        let (name, payload) = variants[v as usize].clone();
        let fields = self.adts[id as usize].fields[v as usize].names.clone();
        for n in args.iter().filter_map(|a| a.name.as_ref()) {
            field_at(&name, &fields, n)?;
        }
        if let Some(a) = args.iter().find(|a| a.by_ref) {
            return err(a.expr.span, "a reference cannot be stored; pass the value");
        }
        let (s, ty) = self.new_adt(id, span);
        if let Want::Ty(t) = want
            && matches!(self.shallow(t), Ty::Adt(other, _) if other == id)
        {
            // Short variants and closures in it need to know the type arguments.
            self.unify(&ty, t);
        }
        if let Some(make) = self.adts[id as usize].makers[v as usize] {
            let sig = self.fns[make as usize].clone();
            let (given, order) = self.match_args(&sig.name, &sig.named, payload.len(), args, span)?;
            if self.cx.f.fixed.is_none() && !(order.is_sorted() && order.len() == payload.len()) {
                let call = self.args(&sig, &s, None, args, span)?;
                return Ok((E::Call(make, Box::new(call)), ty));
            }
            let mut out = vec![E::Unit; payload.len()];
            for i in order {
                let a = given[i].expect("it is in the order");
                out[i] = self.expr(&a.expr, &Want::Ty(subst(&payload[i], &s)))?.0;
            }
            // Constants call no functions, so what is left out must be a constant as well.
            for i in (0..payload.len()).filter(|i| given[*i].is_none()) {
                out[i] = E::Const(self.fixed_default(make, i, &s, span)?);
            }
            return Ok((E::Variant(id, v, out), ty));
        }
        if is_ok {
            self.ok_nothing(
                &subst(&payload[0], &s),
                "write `ok(..)` with the value, as `ok()` is short for `ok(nothing)`",
                span,
            )?;
            return Ok((E::Variant(id, v, vec![E::Unit]), ty));
        }
        if args.len() != payload.len() {
            return err(
                span,
                format!("`{name}` holds {} value(s), found {}", payload.len(), args.len()),
            );
        }
        let mut out = Vec::new();
        for (a, t) in args.iter().zip(&payload) {
            out.push(self.expr(&a.expr, &Want::Ty(subst(t, &s)))?.0);
        }
        Ok((E::Variant(id, v, out), ty))
    }

    /// The default of field `i` of a variant as a constant, for another constant that leaves it out.
    /// `make` is the function that makes the variant, and `s` has what its type parameters are here.
    fn fixed_default(&mut self, make: u32, i: usize, s: &Subst, span: Span) -> R<u32> {
        let job = self
            .jobs
            .iter()
            .find(|j| j.fid == make)
            .expect("bodies are checked later");
        let (file, func) = (job.file, job.func);
        let mut scope = job.scope.clone();
        for t in scope.values_mut() {
            *t = self.apply(&subst(t, s));
        }
        let ty = self.apply(&subst(&self.fns[make as usize].inputs[i].1, s));
        let name = &func.params[i].name.name;
        let known = scope.values().all(infer::is_closed);
        // A default can make the same variant again.
        if known && !self.fixing.contains(&(make, i)) {
            self.fixing.push((make, i));
            let value = func.params[i].default.as_ref().expect("a call can leave it out");
            let made = self.fixed(file, scope, "a constant", |c| {
                let (e, _) = c.expr(value, &Want::Ty(ty.clone()))?;
                c.finish()?;
                Ok((e, ty))
            });
            self.fixing.pop();
            if let Ok((code, _)) = made {
                return Ok(code);
            }
        }
        Err(
            Diag::new(span, format!("a constant cannot use the default of `{name}`"))
                .help(format!("give it here, as in `{name}: ..`")),
        )
    }

    fn call(
        &mut self,
        type_: Option<&ast::Ident>,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        want: &Want,
        span: Span,
    ) -> R<(E, Ty)> {
        if let Some(t) = type_ {
            if self.is_module(&t.name) {
                return self.call(None, &t.join(name), targs, args, want, span);
            }
            if t.name == "Json" && self.variant_named(JSON, &name.name).is_none() {
                return self.json(name, targs, args, span);
            }
            if t.name == "Type" {
                return self.type_of(name, targs, args, span);
            }
            if let Some(head) = self.head_named(&t.name) {
                if let Some(c) = self.type_const(head, &name.name) {
                    no_type_args(name, targs)?;
                    self.not_in_const(span)?;
                    self.reach_const(c, name.span)?;
                    let full = t.join(name).name;
                    let (f, t) = self.constant(c, name.span)?;
                    return self.call_value(f, &t, full, None, args, name.span, span);
                }
                if !matches!(head, Head::Adt(_))
                    && let Some(&fid) = self.methods.get(&(head, name.name.clone()))
                {
                    self.not_in_const(span)?;
                    self.reach_fn(fid, name.span)?;
                    if self.fns[fid as usize].has_self {
                        let own = self.variable("self").filter(|_| t.name == "self");
                        let value = own.as_deref().unwrap_or("$value");
                        return Err(Diag::new(name.span, format!("`{}` is a method", name.name))
                            .help(format!("call it on a value: `{value}.{}(..)`", name.name)));
                    }
                    return self.call_fn(fid, name, targs, args, span);
                }
            }
            if let Some((b, takes, ty)) = self.type_fn(t, name)? {
                no_type_args(name, targs)?;
                self.not_in_const(span)?;
                self.arg_count(&name.name, takes.len(), args, span)?;
                let mut given = Vec::new();
                for (a, t) in args.iter().zip(takes) {
                    if a.by_ref {
                        return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
                    }
                    given.push(self.expr(&a.expr, &Want::Ty(t))?.0);
                }
                return Ok((E::Builtin(b, given, span), ty));
            }
            if let Some(tid) = self.find_trait(&t.name) {
                return self.trait_fn(tid, name, targs, args, span);
            }
            let id = self.adt_in_path(t)?;
            if let Some(v) = self.variant_named(id, &name.name) {
                no_type_args(name, targs)?;
                return self.variant(id, v, Some(args), want, span);
            }
            self.not_in_const(span)?;
            let key = (Head::Adt(id), name.name.clone());
            let added = self.added_methods.get(&key).map(|(_, fid)| fid);
            let Some(&fid) = self.methods.get(&key).or(added) else {
                let d = Diag::new(name.span, format!("`{}` has no function `{}`", t.name, name.name));
                return Err(self.made_with_new(d, id, &name.name));
            };
            self.reach_fn(fid, name.span)?;
            if self.fns[fid as usize].has_self {
                let own = self.variable("self").filter(|_| t.name == "self");
                let value = own.as_deref().unwrap_or("$value");
                return Err(Diag::new(name.span, format!("`{}` is a method", name.name))
                    .help(format!("call it on a value: `{value}.{}(..)`", name.name)));
            }
            return self.call_fn(fid, name, targs, args, span);
        }
        let variant = match name.name.as_str() {
            "some" => Some((OPTION, SOME)),
            "ok" => Some((RESULT, OK)),
            "err" => Some((RESULT, ERR)),
            _ => None,
        };
        if let Some((id, v)) = variant {
            no_type_args(name, targs)?;
            return self.variant(id, v, Some(args), want, span);
        }
        self.not_in_const(span)?;
        if name.name == "assert" {
            no_type_args(name, targs)?;
            let (cond, msg) =
                self.assertion(name, args, "a condition and a message", &Want::Ty(Ty::Bool), true, span)?;
            return Ok((E::Assert(cond, msg, span), Ty::Unit));
        }
        if name.name == "panics?" {
            no_type_args(name, targs)?;
            if !self.cx.in_test {
                return Err(Diag::new(name.span, "`panics?` only works in a test")
                    .help("a program cannot go on after it stops"));
            }
            no_names(&name.name, args)?;
            let (first, text_arg) = match args {
                [a] => (a, None),
                [a, b] => (a, Some(b)),
                _ => {
                    let n = args.len();
                    return err(
                        span,
                        format!(
                            "`{}` takes code and the message of its error, found {n} arguments",
                            name.name
                        ),
                    );
                }
            };
            if let Some(a) = args.iter().find(|a| a.by_ref) {
                return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
            }
            // Errors in it are its own to handle.
            let math = if self.cx.f.wraps { None } else { self.cx.f.math.take() };
            // And it only ends when its tasks have.
            let f = &mut self.cx.f;
            f.scopes.push(HashMap::new());
            let around = (f.tasks.take(), f.tasks_scope, f.in_panics);
            (f.tasks_scope, f.in_panics) = (f.scopes.len() - 1, true);
            let code = self.expr(&first.expr, &Want::Any)?.0;
            let f = &mut self.cx.f;
            f.scopes.pop();
            let code = Box::new(with_tasks(f.tasks, code));
            (f.tasks, f.tasks_scope, f.in_panics) = around;
            if !self.cx.f.wraps {
                self.cx.f.math = math;
            }
            let text = match text_arg {
                Some(t) => Some(Box::new(self.expr(&t.expr, &Want::Ty(Ty::Str))?.0)),
                None => None,
            };
            return Ok((E::Panics(code, text), Ty::Bool));
        }
        if name.name == "__caught" && self.in_built_in() {
            no_type_args(name, targs)?;
            self.arg_count(&name.name, 1, args, span)?;
            let (code, _) = self.expr(&args[0].expr, &Want::Any)?;
            return Ok((E::Caught(Box::new(code)), Ty::Bool));
        }
        if matches!(name.name.as_str(), "__share" | "__unshare") && self.in_built_in() {
            no_type_args(name, targs)?;
            self.arg_count(&name.name, 1, args, span)?;
            let place = self.mutable_place(&args[0].expr, "change")?.ir;
            // It is moved, as a copy would have to be made in full at the first change.
            let e = match name.name.as_str() {
                "__share" => {
                    let state = E::Load(place.clone());
                    E::Block(vec![
                        E::Builtin(ir::Builtin::HttpShare, vec![state], span),
                        E::Assign(place, Box::new(E::Unit)),
                    ])
                }
                _ => E::Assign(place, Box::new(E::Builtin(ir::Builtin::HttpUnshare, vec![], span))),
            };
            return Ok((e, Ty::Unit));
        }
        if name.name == "checked" || name.name == "unchecked" {
            no_type_args(name, targs)?;
            return self.checked(name, args, want, span);
        }
        if let Some((b, inputs, ret)) = self.builtin_fn(&name.name) {
            no_type_args(name, targs)?;
            let named = builtins::param_names(&name.name);
            let (given, _) = self.match_args(&name.name, &named, inputs.len(), args, span)?;
            let mut out = Vec::new();
            // What is left out is at the end.
            for (a, t) in given.into_iter().flatten().zip(inputs) {
                if a.by_ref {
                    return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
                }
                out.push(self.expr(&a.expr, &t.map_or(Want::Any, Want::Ty))?.0);
            }
            return Ok((E::Builtin(b, out, span), ret));
        }
        if let Some(c) = self.find_const(&name.name) {
            no_type_args(name, targs)?;
            let (f, t) = self.constant(c, name.span)?;
            return self.call_value(f, &t, name.name.clone(), None, args, name.span, span);
        }
        match self.look(&self.fn_names, names::ItemKind::Fn, &name.name) {
            Some(fid) => self.call_fn(fid, name, targs, args, span),
            None => {
                let d = self.no_such("function", &name.name, name.span);
                Err(match want {
                    Want::Ty(t) if d.help.is_none() && self.has_variant(t, &name.name) => {
                        d.help(format!("write `.{}(..)`", name.name))
                    }
                    _ => d,
                })
            }
        }
    }

    /// `checked($a + $b)`, which gives `none` if math in it overflows, or `unchecked`, where it wraps.
    fn checked(&mut self, name: &ast::Ident, args: &'a [ast::Arg], want: &Want, span: Span) -> R<(E, Ty)> {
        self.arg_count(&name.name, 1, args, span)?;
        let value = &args[0];
        if value.by_ref {
            return err(value.expr.span, format!("`{}` takes its argument by value", name.name));
        }
        let wraps = name.name == "unchecked";
        let around = (self.cx.f.math.replace(vec![]), self.cx.f.wraps);
        self.cx.f.wraps = wraps;
        let want = match want {
            Want::Ty(t) if wraps => Want::Ty(t.clone()),
            Want::Ty(t) => match self.shallow(t) {
                Ty::Adt(OPTION, t) => Want::Ty(t[0].clone()),
                _ => Want::Any,
            },
            _ => Want::Any,
        };
        let (e, t) = self.expr(&value.expr, &want)?;
        let math = self.cx.f.math.take().expect("set above");
        (self.cx.f.math, self.cx.f.wraps) = around;
        self.cx.overflows.push((math, wraps, value.expr.span));
        let e = Box::new(e);
        Ok(match wraps {
            true => (E::Unchecked(e), t),
            false => (E::Checked(e), builtins::option(t)),
        })
    }

    /// Remembers that there is math on this type, if it is in a `checked` or an `unchecked`.
    fn math(&mut self, t: &Ty) {
        if let Some(math) = &mut self.cx.f.math {
            math.push(t.clone());
        }
    }

    /// Refuses one that does nothing, as it may be meant to reach into a function.
    fn finish_overflows(&mut self) -> R<()> {
        for (math, wraps, span) in std::mem::take(&mut self.cx.overflows) {
            let types: Vec<Ty> = math.iter().map(|t| self.apply(t)).collect();
            if !(types.iter()).any(|t| self.is_num(t) && !self.is_float(t) || !wraps && matches!(t, Ty::Char | Ty::Dur))
            {
                let float = types.iter().find(|t| self.is_float(t));
                return Err(Diag::new(span, "nothing here can overflow").help(match float {
                    Some(t) => format!("math on `{}` gives `inf` instead", self.show(t)),
                    None if wraps => "`unchecked` is for the math written in it, not that in functions".into(),
                    None => "`checked` is for the math written in it, not that in functions and closures".into(),
                }));
            }
        }
        Ok(())
    }

    /// The arguments of an assertion. The second is a `str` and can be left out.
    fn assertion(
        &mut self,
        name: &ast::Ident,
        args: &'a [ast::Arg],
        takes: &str,
        want: &Want,
        show: bool,
        span: Span,
    ) -> R<(Box<E>, Option<Box<E>>)> {
        no_names(&name.name, args)?;
        let (first, text) = match args {
            [a] => (a, None),
            [a, b] => (a, Some(b)),
            _ => {
                let n = args.len();
                return err(span, format!("`{}` takes {takes}, found {n} arguments", name.name));
            }
        };
        if let Some(a) = args.iter().find(|a| a.by_ref) {
            return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
        }
        let prev = self.cx.shown;
        if show {
            self.cx.shown = Some(first.expr.span);
        }
        let first = Box::new(self.expr(&first.expr, want)?.0);
        self.cx.shown = prev;
        let text = match text {
            Some(t) => Some(Box::new(self.expr(&t.expr, &Want::Ty(Ty::Str))?.0)),
            None => None,
        };
        Ok((first, text))
    }

    fn load_fn(&self, slot: u32) -> (E, Ty) {
        let ty = self.cx.f.locals[slot as usize].ty.clone();
        (E::Load(ir::Place { slot, steps: vec![] }), ty)
    }

    /// Calls the function that `f`, of type `t`, holds. It is written as `callee`.
    fn call_of_value(
        &mut self,
        f: E,
        t: &Ty,
        held: Option<u32>,
        callee: &Expr,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        let name = match &callee.kind {
            ExprKind::Var { name, mutable } => format!("{}{name}", if *mutable { '@' } else { '$' }),
            _ => self.show(&self.apply(t)),
        };
        self.call_value(f, t, name, held, args, callee.span, span)
    }

    /// Calls the function that `f`, of type `t`, holds. `held` is its slot if it is not deferred.
    #[allow(clippy::too_many_arguments)]
    fn call_value(
        &mut self,
        f: E,
        t: &Ty,
        name: String,
        held: Option<u32>,
        args: &'a [ast::Arg],
        f_span: Span,
        span: Span,
    ) -> R<(E, Ty)> {
        let t = self.known(t, f_span)?;
        let Ty::Fn(params, ret) = &t else {
            let t = self.show(&self.apply(&t));
            return err(f_span, format!("`{t}` is not a function, so it cannot be called"));
        };
        let sig = Sig {
            name,
            params: vec![],
            outer: 0,
            unnamed: 0,
            has_self: false,
            inputs: params.to_vec(),
            ret: (**ret).clone(),
            named: vec![],
        };
        let call = self.args_with(&sig, &Subst::new(), None, held, args, span)?;
        Ok((E::CallValue(Box::new(f), Box::new(call)), sig.ret))
    }

    /// Checks the arguments of something whose parameters have no names and no defaults.
    pub(super) fn arg_count(&self, name: &str, want: usize, args: &[ast::Arg], span: Span) -> R<()> {
        no_names(name, args)?;
        if want == args.len() {
            return Ok(());
        }
        Err(wrong_count(name, want, want, args.len(), span))
    }

    /// Finds the argument for each parameter after the receiver, and the order they are written in.
    /// `params` is what `Sig::named` holds.
    fn match_args(
        &self,
        name: &str,
        params: &[(String, bool)],
        takes: usize,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(Vec<Option<&'a ast::Arg>>, Vec<usize>)> {
        if params.is_empty() {
            self.arg_count(name, takes, args, span)?;
        }
        let optional = params.iter().filter(|(_, optional)| *optional).count();
        let names = || {
            let names = params.iter().filter(|(n, _)| !n.is_empty());
            names.map(|(n, _)| format!("`{n}`")).collect::<Vec<_>>().join(", ")
        };
        let mut out = vec![None; takes];
        let mut order = Vec::new();
        let mut named = false;
        for (i, a) in args.iter().enumerate() {
            let at = match &a.name {
                None if named => {
                    return err(a.expr.span, "an argument without a name cannot follow one with a name");
                }
                None if i >= takes => {
                    return Err(wrong_count(name, takes - optional, takes, args.len(), span));
                }
                None => i,
                Some(n) => match params.iter().position(|(p, _)| *p == n.name) {
                    Some(i) => i,
                    None => {
                        let d = Diag::new(n.span, format!("`{}` has no parameter `{}`", name, n.name));
                        let names = names();
                        return Err(if names.is_empty() {
                            d
                        } else {
                            d.help(format!("it has {names}"))
                        });
                    }
                },
            };
            named |= a.name.is_some();
            if let (Some(_), Some(n)) = (out[at], &a.name) {
                return err(n.span, format!("`{}` is given twice", n.name));
            }
            out[at] = Some(a);
            order.push(at);
        }
        let missing = |i: &usize| out[*i].is_none() && !params.get(*i).is_some_and(|(_, optional)| *optional);
        if let Some(i) = (0..takes).find(missing) {
            if named {
                return err(
                    span,
                    match params[i].0.as_str() {
                        "" => format!("`{}` is missing argument {}, which has no name", name, i + 1),
                        param => format!("`{name}` is missing `{param}`"),
                    },
                );
            }
            return Err(wrong_count(name, takes - optional, takes, args.len(), span));
        }
        Ok((out, order))
    }

    /// Applies explicit type arguments to a function's own type parameters.
    fn apply_targs(&mut self, sig: &Sig, s: &Subst, targs: &[TypeExpr], span: Span) -> R<()> {
        if targs.is_empty() {
            return Ok(());
        }
        let own = &sig.params[sig.outer..sig.params.len() - sig.unnamed];
        if own.len() != targs.len() {
            return err(
                span,
                format!(
                    "`{}` takes {} type argument(s), found {}",
                    sig.name,
                    own.len(),
                    targs.len()
                ),
            );
        }
        for (p, t) in own.iter().zip(targs) {
            let t = self.lower_here(t)?;
            self.unify(&s[p], &t);
        }
        Ok(())
    }

    fn call_fn(
        &mut self,
        fid: u32,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        let sig = self.fns[fid as usize].clone();
        let s = self.instantiate(&sig.params, name.span);
        self.apply_targs(&sig, &s, targs, name.span)?;
        let call = self.args(&sig, &s, None, args, span)?;
        self.check_http_call(fid, &s, span)?;
        Ok((E::Call(fid, Box::new(call)), subst(&sig.ret, &s)))
    }

    /// Checks arguments against a signature. `recv` is the receiver of a method call.
    fn args(
        &mut self,
        sig: &Sig,
        s: &Subst,
        recv: Option<(Operand, Span)>,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<ir::Call> {
        self.args_with(sig, s, recv, None, args, span)
    }

    /// Like `args`, for calling the immediate function in slot `held`.
    fn args_with(
        &mut self,
        sig: &Sig,
        s: &Subst,
        recv: Option<(Operand, Span)>,
        held: Option<u32>,
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<ir::Call> {
        let skip = recv.is_some() as usize;
        let (given, written) = self.match_args(&sig.name, &sig.named, sig.inputs.len() - skip, args, span)?;
        // The receiver comes first, and defaults are worked out in the function.
        let mut order: Vec<u32> = (0..skip as u32).collect();
        order.extend(written.iter().map(|i| (i + skip) as u32));
        if order.is_sorted() {
            order.clear();
        } else {
            order.extend(
                (0..given.len())
                    .filter(|i| given[*i].is_none())
                    .map(|i| (i + skip) as u32),
            );
        }
        let mut out = Vec::new();
        let mut refs: Vec<Use> = Vec::new();
        // What closures use while the call runs.
        let mut uses: Vec<Use> = held.map(|slot| (slot, vec![], true)).into_iter().collect();
        // The same for each argument that is a closure, and what working out each other one changes.
        let mut closures: Vec<(usize, Vec<Use>)> = Vec::new();
        let mut changes: Vec<(usize, Vec<Use>, Span)> = Vec::new();
        let mut check_overlap = false;
        let mut recv = recv;
        let args = sig.inputs.iter().zip(std::iter::repeat_n(None, skip).chain(given));
        for (i, ((mode, open), arg)) in args.enumerate() {
            let ty = subst(open, s);
            let noted = self.cx.f.uses.len();
            let (o, span, action) = match arg {
                None => {
                    let Some((o, span)) = recv.take() else {
                        // See `is_open`.
                        if matches!(open, Ty::Param(p) if self.params[*p as usize].unnamed) {
                            self.unify(&ty, &Ty::Str);
                        }
                        out.push(ir::Arg::Value(E::Missing));
                        continue;
                    };
                    (o, span, "call a method that changes")
                }
                Some(a) if a.by_ref != mode.by_ref => {
                    let how = if mode.by_ref { "reference" } else { "value" };
                    return Err(
                        Diag::new(a.expr.span, format!("`{}` takes this by {how}", sig.name)).help(if mode.by_ref {
                            "put `&` in front of the argument"
                        } else {
                            "remove the `&`"
                        }),
                    );
                }
                Some(a) if mode.immediate => {
                    let (e, new) = match &a.expr.kind {
                        ExprKind::Closure(c) => self.immediate_closure(c, &ty, a.expr.span)?,
                        _ => match self.immediate_fn(&a.expr)? {
                            Some(slot) => {
                                let (e, t) = self.load_fn(slot);
                                self.coerce(&t, &ty, a.expr.span)?;
                                (e, vec![(slot, vec![], true)])
                            }
                            None => (self.expr(&a.expr, &Want::Ty(ty))?.0, vec![]),
                        },
                    };
                    self.no_clash(&new, uses.iter().chain(&refs), a.expr.span)?;
                    match &a.expr.kind {
                        // One with `yield` has a copy of its own.
                        ExprKind::Closure(c) if c.yields => {}
                        ExprKind::Closure(_) => closures.push((i, new.clone())),
                        _ => changes.push((i, self.changes_since(noted), a.expr.span)),
                    }
                    uses.extend(new);
                    out.push(ir::Arg::Value(e));
                    continue;
                }
                Some(a) if !mode.by_ref => {
                    let e = match (self.item_wanted(open, s), &a.expr.kind) {
                        // So its items know what they should be.
                        (Some(item), ExprKind::Arr(_)) => {
                            let (e, t) = self.expr(&a.expr, &Want::Ty(Ty::Arr(item.into())))?;
                            self.coerce(&t, &ty, a.expr.span)?;
                            e
                        }
                        _ => self.expr(&a.expr, &Want::Ty(ty))?.0,
                    };
                    self.link_items(Some(a.expr.span))?;
                    changes.push((i, self.changes_since(noted), a.expr.span));
                    out.push(ir::Arg::Value(e));
                    continue;
                }
                Some(a) if matches!(a.expr.kind, ExprKind::Variant(..)) => {
                    return err(a.expr.span, "`&` needs a variable");
                }
                Some(a) => {
                    let o = self.operand(&a.expr)?;
                    // Those in an index. The reference itself is among `refs`.
                    changes.push((i, self.changes_since(noted), a.expr.span));
                    (o, a.expr.span, "take a mutable reference to")
                }
            };
            let p = match o {
                o if mode.mutable && mode.by_ref => self.mutable(o, action, span)?,
                Operand::Place(p) if mode.by_ref => {
                    self.check_free(&p, span)?;
                    p
                }
                // A method may read its receiver from a temporary. A constant is always there.
                o if arg.is_none() || matches!(o, Operand::Value(.., Some(_))) => {
                    let (e, t) = self.by_value(o, span)?;
                    self.coerce(&t, &ty, span)?;
                    out.push(ir::Arg::Value(e));
                    continue;
                }
                _ => return err(span, "`&` needs a variable"),
            };
            self.coerce(&p.ty, &ty, span)?;
            for (slot, path, mutable) in &refs {
                if *slot != p.ir.slot || !(mode.mutable || *mutable) {
                    continue;
                }
                match overlap(path, &p.path) {
                    Overlap::No => {}
                    Overlap::Maybe => check_overlap = true,
                    Overlap::Yes => {
                        return Err(Diag::new(
                            span,
                            "this call takes two references to the same value, and can change it",
                        )
                        .help("pass one of them by value, or copy it first"));
                    }
                }
            }
            let new = (p.ir.slot, p.path, mode.mutable);
            self.no_clash(std::slice::from_ref(&new), uses.iter(), span)?;
            refs.push(new);
            out.push(ir::Arg::Ref {
                place: p.ir,
                mutable: mode.mutable,
            });
        }
        // Whether a closure sees a change that is made after it stands there would be hard to tell.
        let turn = |i: usize| order.iter().position(|o| *o as usize == i).unwrap_or(i);
        for (c, used) in &closures {
            for (_, new, span) in changes.iter().filter(|(i, ..)| turn(*i) > turn(*c)) {
                self.no_clash(new, used.iter(), *span)?;
            }
        }
        Ok(ir::Call {
            args: out,
            order,
            check_overlap,
            maybe_left_out: false,
            types: self.used(s, span),
            span,
        })
    }

    /// What the items of an argument must be, if its parameter is an `Iter<..>`.
    fn item_wanted(&self, param: &Ty, s: &Subst) -> Option<Ty> {
        match param {
            Ty::Param(p) => Some(subst(self.params[*p as usize].item.as_ref()?, s)),
            _ => None,
        }
    }

    /// The variables that changed since there were `noted` uses. An immediate function is none.
    fn changes_since(&self, noted: usize) -> Vec<Use> {
        let new = self.cx.f.uses[noted..].iter();
        new.filter(|(slot, _, changes)| *changes && !self.cx.f.locals[*slot as usize].immediate)
            .cloned()
            .collect()
    }

    /// Checks that a call does not change something in two ways, when one of them is a closure.
    fn no_clash<'u>(&self, new: &[Use], old: impl Iterator<Item = &'u Use>, span: Span) -> R<()> {
        for (slot, path, changes) in old {
            for (s, p, c) in new {
                if s == slot && (*c || *changes) && overlap(path, p) != Overlap::No {
                    let d = if self.cx.f.locals[*s as usize].immediate {
                        Diag::new(
                            span,
                            "this call uses the same function twice, and it may change variables",
                        )
                        .help("mark the function `deferred`, so that it changes nothing outside it")
                    } else {
                        Diag::new(span, "a closure in this call uses the same variable as another argument, and one of them changes it")
                            .help("copy the variable first, or collect the changes and make them after the call")
                    };
                    return Err(d);
                }
            }
        }
        Ok(())
    }

    fn method(
        &mut self,
        recv: &'a Expr,
        name: &'a ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let o = self.operand(recv)?;
        self.method_of(o, recv.span, name, targs, args, span)
    }

    /// Calls a method of `recv`, which stands at `recv_span`.
    fn method_of(
        &mut self,
        mut recv: Operand,
        recv_span: Span,
        name: &'a ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        let (Operand::Place(PlaceInfo { ty, .. }) | Operand::Value(_, ty, _)) = &recv;
        let ty = ty.clone();
        let mut ty = self.known(&ty, recv_span)?;

        if let Ty::Adt(id @ (TYPE | FIELD | VARIANT), _) = ty
            && let Some(m) = self.type_method(id, name, targs, span)?
        {
            self.arg_count(&name.name, m.args.len(), args, span)?;
            let mut out = vec![self.by_value(recv, recv_span)?.0];
            for (a, t) in args.iter().zip(m.args) {
                if a.by_ref {
                    return err(a.expr.span, format!("`{}` takes its argument by value", name.name));
                }
                out.push(self.expr(&a.expr, &Want::Ty(t))?.0);
            }
            if m.needs_module {
                out.push(self.pooled(Value::str(self.prefix())));
            }
            return Ok((E::Builtin(m.builtin, out, span), m.ret));
        }
        // `$field.get<T>($x).unwrap()` is common, and faster without an `option` in between.
        if let Ty::Adt(OPTION, inner) = &ty
            && name.name == "unwrap"
            && targs.is_empty()
            && args.is_empty()
            && let Operand::Value(E::Builtin(b, ..), ..) = &mut recv
            && let ir::Builtin::FieldGet(asked) = *b
        {
            *b = ir::Builtin::FieldUnwrap(asked, span);
            return Ok((self.by_value(recv, recv_span)?.0, inner[0].clone()));
        }
        let mut tys = Vec::new();
        if matches!(ty, Ty::Str) && name.name == "parse" {
            for t in targs {
                tys.push(self.lower_here(t)?);
            }
        }
        let targs_given = !targs.is_empty() && tys.is_empty();
        if !targs_given && let Some(m) = self.builtin_method(&ty, &name.name, &tys, span)? {
            if let ir::Builtin::Pow | ir::Builtin::Abs = m.builtin {
                self.math(&ty);
            }
            if let Some((t, need)) = m.needs {
                self.need(&t, need, span);
            }
            let named = builtins::method_param_names(m.builtin);
            let (given, order) = self.match_args(&name.name, &named, m.args.len(), args, span)?;
            let recv_ir = if m.mutates {
                Err(self.mutable(recv, "call a method that changes", recv_span)?.ir)
            } else {
                Ok(self.by_value(recv, recv_span)?.0)
            };
            let mut out = Vec::new();
            // What is left out at the end is not passed.
            let passed = given.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
            for (a, t) in given.into_iter().take(passed).zip(m.args) {
                let Some(a) = a else {
                    // Only `join` has such a parameter, its `prefix`.
                    out.push(self.pooled(Value::str("")));
                    continue;
                };
                if a.by_ref {
                    return err(a.expr.span, format!("`{}` takes its arguments by value", name.name));
                }
                out.push(self.expr(&a.expr, &Want::Ty(t))?.0);
            }
            let e = match recv_ir {
                Err(place) => E::BuiltinMut(m.builtin, place, out, span),
                Ok(r) => {
                    out.insert(0, r);
                    if let ir::Builtin::Between | ir::Builtin::InRange = m.builtin {
                        self.in_range(m.builtin, out, span)?
                    } else if order.is_sorted() {
                        E::Builtin(m.builtin, out, span)
                    } else {
                        // They are worked out as written, after the receiver.
                        let mut steps = Vec::new();
                        for i in std::iter::once(0).chain(order.iter().map(|i| i + 1)) {
                            let slot =
                                self.declare_local("", false, if i == 0 { ty.clone() } else { Ty::Str }, span)?;
                            let load = E::Load(ir::Place { slot, steps: vec![] });
                            steps.push(E::Let(slot, Box::new(std::mem::replace(&mut out[i], load))));
                        }
                        steps.push(E::Builtin(m.builtin, out, span));
                        E::Block(steps)
                    }
                }
            };
            return Ok((e, m.ret));
        }

        // It has the methods of `seq`, unless it has one with the same name.
        if let Ty::Adt(RANGE, item) = &ty
            && !self.has_method(Head::Adt(RANGE), &name.name)
            && self.has_method(Head::Adt(SEQ), &name.name)
        {
            let item = item[0].clone();
            self.need(&item, Need::Count, recv_span);
            let e = self.by_value(recv, recv_span)?.0;
            let e = self.range_seq(e, recv_span);
            ty = builtins::seq(item);
            recv = Operand::Value(e, ty.clone(), None);
        }

        let key = ty.head().map(|head| (head, name.name.clone()));
        let own = key.as_ref().and_then(|k| self.methods.get(k)).copied();
        let candidates: Vec<u32> = match &ty {
            Ty::Param(p) => {
                let bounds = self.params[*p as usize].bounds.iter();
                bounds
                    .filter_map(|b| if let Bound::Trait(t) = b { Some(*t) } else { None })
                    .collect()
            }
            t => match t.head() {
                Some(h) => (0..self.traits.len() as u32)
                    .filter(|t| self.impls.contains_key(&(*t, h)))
                    .collect(),
                None => vec![],
            },
        };
        let mut found = Vec::new();
        for t in candidates {
            if let Some(m) = self.traits[t as usize]
                .methods
                .iter()
                .position(|(m, _)| m.name == name.name)
            {
                let fid = ty.head().map(|h| self.impl_fns[&(t, h)][m]);
                found.push((
                    t,
                    match fid.filter(|f| self.serves.contains_key(f)) {
                        Some(fid) => Version::Added(fid),
                        None => Version::Trait(m),
                    },
                ));
            }
        }
        if let Some((tid, fid)) = key.and_then(|k| self.added_methods.get(&k)) {
            found.push((*tid, Version::Own(*fid)));
        }
        // One function can be for several traits.
        let mut seen: HashSet<u32> = own.into_iter().collect();
        found.retain(|(_, v)| !matches!(v, Version::Added(fid) if seen.contains(fid)));
        let (mut found, hidden): (Vec<_>, Vec<_>) =
            found.into_iter().partition(|(t, _)| self.reaches_trait(*t, ty.head()));
        found.retain(|(_, v)| !matches!(v, Version::Added(fid) if !seen.insert(*fid)));
        if let Some(fid) = own {
            let traits = &self.serves[&fid];
            match self.reach_fn(fid, name.span) {
                Err(d) if found.is_empty() => return Err(d),
                Err(_) => {}
                // One that is for no trait goes first, as nothing else could name it.
                Ok(()) if traits.is_empty() => found = vec![(0, Version::Own(fid))],
                Ok(()) => found.insert(0, (traits[0], Version::Own(fid))),
            }
        }
        let shown = self.show(&self.apply(&ty));
        let (tid, version) = match found.as_slice() {
            [one] => *one,
            [] if !hidden.is_empty() => {
                let public = hidden.iter().find(|(t, _)| self.traits[*t as usize].public);
                return Err(self.unreached_trait(public.unwrap_or(&hidden[0]).0, name));
            }
            [] => {
                let help = match name.name.as_str() {
                    "order" if self.supports(&ty, Bound::Trait(ORD)) => "compare the values themselves, with `<`",
                    "encode" if self.supports(&ty, Bound::Trait(CODEC)) => "write `Json.encode(..)`",
                    m => match operators::named(m) {
                        Some(tid) if self.supports(&ty, Bound::Trait(tid)) => operators::use_sign(tid),
                        _ => "",
                    },
                };
                if !help.is_empty() && matches!(ty, Ty::Param(_)) {
                    let d = format!("`{shown}` may be a built-in type, which has no `{}`", name.name);
                    return Err(Diag::new(name.span, d).help(help));
                }
                let d = Diag::new(name.span, format!("`{shown}` has no method `{}`", name.name));
                let field = match &ty {
                    Ty::Adt(id, _) => match &self.adts[*id as usize].kind {
                        AdtKind::Struct(f) => f.iter().any(|(n, t)| *n == name.name && matches!(t, Ty::Fn(..))),
                        AdtKind::Enum(_) => false,
                    },
                    _ => false,
                };
                if field {
                    return Err(d.help(format!(
                        "to call the function in the field, write `(value.{})(..)`",
                        name.name
                    )));
                }
                return Err(match self.marked_method(&ty, &name.name)? {
                    Some(m) => d.help(format!("the method is called `{m}`")),
                    None => match self.inside(&ty) {
                        Some(inner) if self.can_call(&inner, &name.name, name.span)? => self.needs_try(d, &inner),
                        _ => self.maybe_variant(d, name),
                    },
                });
            }
            _ => {
                let msg = format!("more than one trait gives `{shown}` a method `{}`", name.name);
                let traits = found.iter().map(|(t, _)| &self.traits[*t as usize].name);
                let calls: Vec<String> = traits.map(|t| format!("`{t}.{}(..)`", name.name)).collect();
                return Err(Diag::new(name.span, msg).help(format!("say which one, with {}", calls.join(" or "))));
            }
        };
        let m = match version {
            Version::Trait(m) => m,
            Version::Added(fid) | Version::Own(fid) => {
                if let Version::Added(_) = version {
                    self.need(&ty, Need::Bound(Bound::Trait(tid)), name.span);
                }
                let sig = self.fns[fid as usize].clone();
                if !sig.has_self {
                    let t = self.show(&ty);
                    let t = t.split('<').next().unwrap_or(&t);
                    return Err(Diag::new(name.span, format!("`{}` does not take `self`", name.name))
                        .help(format!("call it as `{t}.{}(..)`", name.name)));
                }
                let s = self.instantiate(&sig.params, name.span);
                self.unify(&subst(&sig.inputs[0].1, &s), &ty);
                self.apply_targs(&sig, &s, targs, name.span)?;
                let call = self.args(&sig, &s, Some((recv, recv_span)), args, span)?;
                return Ok((E::Call(fid, Box::new(call)), subst(&sig.ret, &s)));
            }
        };
        let tr = &self.traits[tid as usize];
        let (sig, self_param) = (tr.methods[m].0.clone(), tr.self_param);
        self.need(&ty, Need::Bound(Bound::Trait(tid)), name.span);
        let s = self.instantiate_from(Subst::from([(self_param, ty.clone())]), &sig.params, name.span);
        self.link_items(None)?;
        self.apply_targs(&sig, &s, targs, name.span)?;
        let call = Box::new(self.args(&sig, &s, Some((recv, recv_span)), args, span)?);
        let ret = subst(&sig.ret, &s);
        // With a type that is known here, it is the default, which can go in place of the call.
        let default = ty.head().map(|h| self.impl_fns[&(tid, h)][m]);
        Ok((
            match default {
                Some(fid) => E::Call(fid, call),
                None => E::TraitCall(tid, m as u32, call),
            },
            ret,
        ))
    }

    /// Whether a method with this name is declared for a type, by itself or by a trait.
    fn has_method(&self, head: Head, name: &str) -> bool {
        let key = (head, name.to_string());
        let mut traits = (0..self.traits.len() as u32)
            // A range has these as a `seq`, so that they are lazy.
            .filter(|t| (*t, head) != (ITER, Head::Adt(RANGE)))
            .filter(|t| self.impls.contains_key(&(*t, head)));
        self.methods.contains_key(&key)
            || self.added_methods.contains_key(&key)
            || traits.any(|t| self.traits[t as usize].methods.iter().any(|(m, _)| m.name == name))
    }

    /// The type of the value inside an `option` or `result`.
    fn inside(&self, ty: &Ty) -> Option<Ty> {
        match self.shallow(ty) {
            Ty::Adt(OPTION | RESULT, args) => Some(self.shallow(&args[0])),
            _ => None,
        }
    }

    fn needs_try(&self, d: Diag, inner: &Ty) -> Diag {
        let inner = self.show(&self.apply(inner));
        d.help(format!("put `try` in front to go on with the `{inner}` inside"))
    }

    /// Whether a value of this type has such a method, declared or built in.
    fn can_call(&mut self, ty: &Ty, name: &str, span: Span) -> R<bool> {
        let ty = self.shallow(ty);
        if let Ty::Param(p) = &ty {
            let mut bounds = self.params[*p as usize].bounds.iter();
            return Ok(bounds.any(|b| matches!(b, Bound::Trait(t) if self.trait_methods(*t).contains(&name))));
        }
        Ok(ty.head().is_some_and(|h| self.has_method(h, name))
            || matches!(ty, Ty::Adt(RANGE, _)) && self.has_method(Head::Adt(SEQ), name)
            || self.builtin_method(&ty, name, &[], span)?.is_some())
    }

    /// `between?` or `contains?`, whose arguments are in this order. If the range is written out, this
    /// makes two comparisons of it.
    fn in_range(&mut self, method: ir::Builtin, mut args: Vec<E>, span: Span) -> R<E> {
        let first = method == ir::Builtin::InRange;
        let range = args.remove(!first as usize);
        let value = args.remove(0);
        let (lo, hi, inclusive) = match self.range_ends(range) {
            Ok(ends) => ends,
            Err(range) if first => return Ok(E::Builtin(method, vec![range, value], span)),
            Err(range) => return Ok(E::Builtin(method, vec![value, range], span)),
        };
        // In the order in which they are worked out.
        let mut parts: Vec<E> = [Some(lo), hi].into_iter().flatten().collect();
        let at = if first { parts.len() } else { 0 };
        parts.insert(at, value);
        let mut steps = Vec::new();
        // A variable is read later than it stands here, so nothing may change it in between. And what
        // may stop the program does so even if the first comparison decides.
        let fixed = |e: &E| matches!(e, E::Lit(_) | E::Const(_));
        if !parts.iter().all(|e| fixed(e) || is_variable(e)) {
            for e in parts.iter_mut().filter(|e| !fixed(e)) {
                let slot = self.declare_local("", false, Ty::Unit, span)?;
                let load = E::Load(ir::Place { slot, steps: vec![] });
                steps.push(E::Let(slot, Box::new(std::mem::replace(e, load))));
            }
        }
        let value = parts.remove(at);
        let mut ends = parts.into_iter();
        let mut compare = |op, value: E| {
            let end = ends.next()?;
            Some(E::Binary(op, Box::new(value), Box::new(end), span))
        };
        let above = compare(BinOp::Ge, value.clone()).expect("a range has a start");
        let below = compare(if inclusive { BinOp::Le } else { BinOp::Lt }, value);
        let both = match below {
            Some(below) => E::And(Box::new(above), Box::new(below)),
            None => above,
        };
        if steps.is_empty() {
            return Ok(both);
        }
        steps.push(both);
        Ok(E::Block(steps))
    }

    /// The items of an `arr` at the positions in a range.
    fn slice(&self, items: E, range: E, span: Span) -> E {
        match self.range_ends(range) {
            Ok((lo, hi, inclusive)) => {
                let args = [Some(items), Some(lo), hi].into_iter().flatten().collect();
                E::Builtin(ir::Builtin::SliceEnds(inclusive), args, span)
            }
            Err(range) => E::Builtin(ir::Builtin::SliceRange, vec![items, range], span),
        }
    }

    /// A `seq` of the numbers in a range.
    fn range_seq(&self, range: E, span: Span) -> E {
        match self.range_ends(range) {
            Ok((lo, hi, inclusive)) => E::Range(Box::new(lo), hi.map(Box::new), inclusive),
            Err(range) => E::Builtin(ir::Builtin::ToSeq, vec![range], span),
        }
    }

    /// The start of a range that is written out in this place, its end if it has one, and whether that
    /// belongs to it.
    fn range_ends(&self, range: E) -> Result<(E, Option<E>, bool), E> {
        let E::Struct(RANGE, fields) = range else {
            return Err(range);
        };
        let mut fields = fields.into_iter().map(|(_, e)| e);
        match (fields.next(), fields.next(), fields.next()) {
            (Some(start), Some(E::Variant(_, _, mut end)), Some(E::Lit(inclusive))) => {
                let inclusive = matches!(self.pool[inclusive as usize], Value::Bool(true));
                Ok((start, end.pop(), inclusive))
            }
            _ => unreachable!("only `...` and `..<` make one"),
        }
    }

    /// `Prints.show($card)`, which says whose `show` is meant. The value is passed like any argument.
    fn trait_fn(
        &mut self,
        tid: u32,
        name: &ast::Ident,
        targs: &[TypeExpr],
        args: &'a [ast::Arg],
        span: Span,
    ) -> R<(E, Ty)> {
        self.not_in_const(span)?;
        let Some(m) = self.trait_methods(tid).iter().position(|n| *n == name.name) else {
            return Err(self.no_trait_method(tid, name));
        };
        if matches!(tid, ORD | CODEC) || operators::is_operator(tid) {
            no_type_args(name, targs)?;
            return self.form_fn(tid, m, name, args, span);
        }
        let tr = &self.traits[tid as usize];
        let (mut sig, self_param) = (tr.methods[m].0.clone(), tr.self_param);
        // Here `self` is a parameter like the others, but without a name.
        if !sig.named.is_empty() {
            sig.named.insert(0, (String::new(), false));
        }
        let value = self.fresh(VarKind::Any, name.span);
        let s = self.instantiate_from(Subst::from([(self_param, value)]), &sig.params, name.span);
        self.apply_targs(&sig, &s, targs, name.span)?;
        let call = Box::new(self.args(&sig, &s, None, args, span)?);
        let at = args.first().map_or(name.span, |a| a.expr.span);
        self.need(&s[&self_param], Need::Bound(Bound::Trait(tid)), at);
        Ok((E::TraitCall(tid, m as u32, call), subst(&sig.ret, &s)))
    }

    /// `Ord.order($card)`, `Codec.encode($card)` or `Add.add($a, $b)`, for types with a function of their own for it.
    fn form_fn(&mut self, tid: u32, m: usize, name: &ast::Ident, args: &'a [ast::Arg], span: Span) -> R<(E, Ty)> {
        if name.name == "decode" {
            return Err(Diag::new(name.span, "`decode` takes no value of the type")
                .help("call it on the type, as in `Color.decode(..)`"));
        }
        self.arg_count(&name.name, operators::sides(tid), args, span)?;
        let arg = &args[0];
        if let Some(arg) = args.iter().find(|a| a.by_ref) {
            return err(arg.expr.span, format!("`{}` takes its argument by value", name.name));
        }
        let (value, t) = self.expr(&arg.expr, &Want::Any)?;
        let t = self.known(&t, arg.expr.span)?;
        let fns = t
            .head()
            .filter(|h| self.impls.contains_key(&(tid, *h)))
            .and_then(|h| self.impl_fns.get(&(tid, h)));
        let Some(fid) = fns.map(|fns| fns[m]) else {
            let msg = format!("`{}` has no `{}` of its own", self.show(&self.apply(&t)), name.name);
            return Err(Diag::new(arg.expr.span, msg).help(match tid {
                ORD => "compare the values themselves, with `<`",
                CODEC => "write `Json.encode(..)`",
                _ => operators::use_sign(tid),
            }));
        };
        let sig = self.fns[fid as usize].clone();
        let s = self.instantiate(&sig.params, name.span);
        let first = subst(&sig.inputs[0].1, &s);
        self.coerce(&t, &first, arg.expr.span)?;
        let mut values = vec![ir::Arg::Value(value)];
        for (arg, (_, t)) in args.iter().zip(&sig.inputs).skip(1) {
            values.push(ir::Arg::Value(self.expr(&arg.expr, &Want::Ty(subst(t, &s)))?.0));
        }
        let call = ir::Call {
            args: values,
            types: self.used(&s, span),
            ..call_of(span)
        };
        Ok((E::Call(fid, Box::new(call)), subst(&sig.ret, &s)))
    }

    /// The name of a method that differs only by its `!` or `?`, or by an `is_` in place of the `?`.
    fn marked_method(&mut self, ty: &Ty, name: &str) -> R<Option<String>> {
        let other = match (ty, name) {
            (Ty::Str | Ty::Arr(_) | Ty::Map(..), "length" | "size") | (Ty::Str, "count") => "len",
            (Ty::Str, "chars") => "to_seq",
            _ => "",
        };
        if !other.is_empty() {
            return Ok(Some(other.into()));
        }
        let plain = name.strip_prefix("is_").unwrap_or(name);
        for m in [format!("{name}!"), format!("{plain}?")] {
            let own = ty.head().and_then(|h| self.methods.get(&(h, m.clone())));
            if own.is_some_and(|f| self.reach_fn(*f, Span::default()).is_ok())
                || self.builtin_method(ty, &m, &[], Span::default())?.is_some()
            {
                return Ok(Some(m));
            }
        }
        Ok(None)
    }
}

/// How to write the step of this chain that waits for a task, if its name is at `span`.
fn waits_at(e: &Expr, span: Span) -> Option<&'static str> {
    match &e.kind {
        ExprKind::Method { recv, name, args, .. } => {
            let wait = match (&*name.name, args.len()) {
                ("wait", 0) => Some("wait()"),
                ("wait_or_stop", 0) => Some("wait_or_stop()"),
                ("wait_for", 1) => Some("wait_for(..)"),
                _ => None,
            };
            wait.filter(|_| name.span == span).or_else(|| waits_at(recv, span))
        }
        ExprKind::Field(e, _) | ExprKind::Index(e, _) | ExprKind::CallValue(e, _) => waits_at(e, span),
        _ => None,
    }
}

/// Whether this only reads a variable, or a field in one.
fn is_variable(e: &E) -> bool {
    matches!(e, E::Load(p) if p.steps.iter().all(|s| matches!(s, ir::Step::Field(_))))
}

/// Whether this is a part of an `arr`, given by a range, or something in one.
fn in_slice(e: &E) -> bool {
    match e {
        E::Index(e, ..) | E::Field(e, _) => in_slice(e),
        E::Builtin(b, ..) => matches!(b, ir::Builtin::SliceRange | ir::Builtin::SliceEnds(_)),
        _ => false,
    }
}

//! Checks function bodies.

use super::exhaustive::{Cover, Cut};
use super::infer::{VarKind, subst};
use super::unused::Decl;
use super::*;
use crate::ast::{Arm, BinOp, Block, Closure, Expr, ExprKind, Iter, Pat, PatKind, Stmt, TryKind};
use crate::deep::share;
use crate::ir::Expr as E;
use crate::value::FnVal;

mod calls;
mod expr;
mod places;

/// State for the function being checked, shared with the closures inside it.
#[derive(Default)]
pub(super) struct FnCx {
    pub vars: Vec<infer::Var>,
    pub needs: Vec<(Ty, Need, Span)>,
    /// Types with an `Iter<..>` as a bound, and what their items must be.
    pub items: Vec<(Ty, Ty, Span)>,
    pub(super) lits: Vec<(u32, Ty, Lit, Span)>,
    /// The shapes that `Json.decode` needs, by the type it makes.
    pub decodes: Vec<(u32, Ty, Span)>,
    pub reflected: Vec<reflect::Reflected>,
    /// The places of its calls of generic functions in `Checker::uses`.
    pub uses: Vec<u32>,
    /// All variables with a name.
    pub decls: Vec<Decl>,
    /// Warnings about values that are dropped, and their types.
    pub dropped: Vec<(Diag, Ty)>,
    /// Whether the variable that is looked up next is only changed there, and not read.
    changes_next: bool,
    /// The types of the math in each `checked` and `unchecked`.
    overflows: Vec<(Vec<Ty>, bool, Span)>,
    types: Scope,
    /// Where a comparison is whose two sides an `assert` shows, so that it must stay one.
    pub shown: Option<Span>,
    /// What each `==` compares: the place in `Checker::equals`, and where it is.
    pub equals: Vec<(u32, Span)>,
    in_test: bool,
    /// The struct whose method is being checked, if this is a method of a struct (including trait impls and extends).
    owner_adt: Option<u32>,
    /// Whether `Once.new()` is allowed for the direct expression currently being checked (struct literal field).
    allow_once_new: bool,
    /// Whether reading a `Once` field on `$self` is allowed right now (method receiver).
    allow_once_recv: bool,
    /// The `(struct_id, field_index, field_name, self_slot)` of a `$self.<once_field>` receiver just read.
    once_field: Option<(u32, u32, String, u32)>,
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
    /// Set in the code of a `defer`, which cannot leave it: how many loops are around that.
    in_defer: Option<usize>,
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
    /// Whether it is written with a `@`.
    mutable: bool,
    /// Where it is in `FnCx::decls`. A closure's copy shares that of the variable outside.
    decl: Option<usize>,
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
            // For a `Num`.
            (Lit::Int { neg, value }, Ty::F64) => Value::F64(if neg { -(value as f64) } else { value as f64 }),
            (Lit::Float(f), Ty::F64) if f.is_finite() => Value::F64(f),
            (Lit::Float(_), _) => return None,
            (_, Ty::Int(it)) => Value::int(*it, 0),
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
    fn fits_all(self) -> bool {
        self.value(&Ty::Int(IntTy::Int)).is_some()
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

/// A field that cannot change: one that is `ro`, or `pub(ro)` in another module.
struct Kept {
    adt: u32,
    field: String,
}

struct PlaceInfo {
    ir: ir::Place,
    path: Path,
    ty: Ty,
    /// The variable, as written.
    root: String,
    /// Whether it is written with a `@`.
    mutable: bool,
    /// The first field on the way that cannot change here.
    kept: Option<Kept>,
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

/// A parameter's mode as far as callers care: whether the function changes its copy of a value is its own matter.
pub(super) fn caller_mode(m: ast::Mode) -> ast::Mode {
    ast::Mode { mutable: m.by_ref, ..m }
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
        (Some(PatKind::Float(a)), Some(PatKind::Float(b))) => a.partial_cmp(b),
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

/// Checks that a loop's `&` is on both sides of the `in`, or on neither.
fn loop_ref(p: &Pat, by_ref: bool) -> R<()> {
    match &p.kind {
        PatKind::Tuple(_) if by_ref => Err(Diag::new(p.span, "a tuple in a `&` loop cannot be taken apart")
            .help("name the whole tuple, as in `for &@pair in &@pairs`, and use `@pair.0`")),
        PatKind::Ref(_) if !by_ref => Err(both_refs(p.span)),
        PatKind::Ref(_) | PatKind::Tuple(_) => Ok(()),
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

fn cannot_leave_defer(word: &str, span: Span) -> Diag {
    Diag::new(span, format!("`{word}` cannot leave the code of a `defer`"))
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
        let owner_adt = if job.func.self_mode.is_some()
            && let Some((_, Ty::Adt(id, _))) = sig.inputs.first()
            && matches!(self.adts[*id as usize].kind, AdtKind::Struct(_))
        {
            Some(*id)
        } else {
            None
        };
        self.cx = FnCx {
            types: job.scope.clone(),
            in_test: self.tests.iter().any(|t| t.func == job.fid),
            owner_adt,
            ..FnCx::default()
        };
        self.cx.f.ret = sig.ret.clone();
        self.cx.f.scopes.push(HashMap::new());
        let mut inputs = sig.inputs.iter();
        let mut slots = Vec::new();
        if let Some((_, span)) = job.func.self_mode {
            let (mode, ty) = inputs.next().expect("self is the first input");
            let slot = self.declare_local("self", mode.mutable, ty.clone(), span)?;
            self.lend(slot, mode.by_ref);
        }
        for (p, (mode, ty)) in job.func.params.iter().zip(inputs) {
            let slot = self.declare_local(&p.name.name, mode.mutable, ty.clone(), p.name.span)?;
            self.cx.f.locals[slot as usize].immediate = mode.immediate;
            self.lend(slot, mode.by_ref);
            slots.push((p, slot, ty));
        }
        // A trait or a route says which parameters these have, and the others are not read here.
        let of_trait = !job.methods.is_empty() || self.serves.get(&job.fid).is_some_and(|t| !t.is_empty());
        if of_trait || self.has_route(job.func) || job.default_of.is_some() || job.func.body.is_none() {
            self.cx.decls.iter_mut().for_each(|d| d.read = true);
        }
        // So does a trait for a reference, but not for a value, whose `@` is the function's own matter.
        let unread = job.default_of.is_some() || job.func.body.is_none();
        self.cx
            .decls
            .iter_mut()
            .for_each(|d| d.needs_at = unread || of_trait && d.lent);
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
                name: job.name.clone(),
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
            name: job.name.clone(),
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
            Ty::Fn(..) | Ty::Any(_) | Ty::Param(_) | Ty::Var(_) => true,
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
                true => ir::Arg::Ref { place, mutable: true },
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

    /// Refuses to leave the function from the default of a parameter or from a `defer`.
    fn can_leave(&self, word: &str, span: Span) -> R<()> {
        if self.cx.f.in_defer.is_some() {
            let d = cannot_leave_defer(word, span);
            return Err(match word {
                "try" => d.help("use `match` for the error, `_ = ..` to ignore it, or `try!` to stop the program"),
                _ => d.help("its block is already ending when this runs"),
            });
        }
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
        self.note_part(adt, &name.name, name.span);
        let adt = &self.adts[adt as usize];
        if !adt.private.contains(&name.name) || self.is_inside(&adt.module) {
            return Ok(());
        }
        let what = format!("the field `{}` of `{}`", name.name, adt.name);
        Err(self.private(&what, &adt.module, &name.name, name.span))
    }

    /// Whether this field is `pub(ro)` in another module, so that it can only be read here.
    fn is_only_read(&self, adt: u32, field: &str) -> bool {
        let adt = &self.adts[adt as usize];
        adt.only_read.iter().any(|f| f == field) && !self.is_inside(&adt.module)
    }

    /// Where the code of a constant is, and its type. Constants can stand in any order, so one
    /// that is not checked yet is checked now.
    fn constant(&mut self, id: u32, span: Span) -> R<(E, Ty)> {
        let c = &mut self.consts[id as usize];
        let ast::Const { name, ty, value, .. } = c.decl;
        if let Some(found) = self.found
            && span.start != name.span.start
        {
            found::add(found, self.user_start, span, name.span.start, &name.name);
        }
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
                if !lit.fits_all() {
                    let name = &self.params[p as usize].name;
                    return err(
                        span,
                        format!("this number does not fit in `int`, which `{name}` can be"),
                    );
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
        self.finish_unused();
        self.finish_decodes()
    }

    pub(super) fn lower_here(&mut self, t: &TypeExpr) -> R<Ty> {
        let scope = std::mem::take(&mut self.cx.types);
        let ty = self.lower(t, &scope);
        self.cx.types = scope;
        self.check_any_uses()?;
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

    pub(super) fn pooled_regex(&mut self, re: Rc<crate::regex::Regex>) -> u32 {
        if let Some(&idx) = self.regex_pool.get(&re) {
            return idx;
        }
        let idx = self.pool.len() as u32;
        self.pool.push(Value::Regex(Rc::clone(&re)));
        self.regex_pool.insert(re, idx);
        idx
    }
}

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

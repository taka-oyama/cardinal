//! Warnings: values that are dropped, variables that are never read and imports that are not needed.
//!
//! All of these are about code that has no effect, so none of them is an error. Only the program's own
//! files get them.

use super::*;
use crate::ir::{Arg, Builtin, Expr as E, Piece, Place, Step};

/// A variable, as far as warnings need to know it.
pub(super) struct Decl {
    name: String,
    /// Whether it is written with a `@`.
    mutable: bool,
    span: Span,
    /// Declared by a `:=` or a `=` of its own, so that nothing needs a `_` in its place.
    pub alone: bool,
    pub read: bool,
    /// Whether a part of the program gives it another value.
    pub changed: bool,
    /// Whether something changes it, or a part of it. Only then it needs its `@`.
    pub needs_at: bool,
    /// Whether it is a reference.
    pub lent: bool,
}

impl Decl {
    pub(super) fn new(name: &str, mutable: bool, span: Span, read: bool) -> Decl {
        Decl {
            name: name.into(),
            mutable,
            span,
            alone: false,
            read,
            changed: false,
            needs_at: false,
            lent: false,
        }
    }

    fn warning(&self) -> Option<Diag> {
        let name = &self.name;
        if name.starts_with('_') {
            return None;
        }
        let shown = ast::show_var(name, self.mutable);
        let other = ast::show_var(&format!("_{name}"), self.mutable);
        let warn = |msg: String, help: String| Some(Diag::new(self.span, format!("`{shown}` {msg}")).help(help));
        if self.read || name == "self" {
            if !self.mutable || self.needs_at {
                return None;
            }
            return warn(
                "never changes".into(),
                match name.as_str() {
                    "self" if self.lent => "take `$self`, and leave out the `!` in the name".into(),
                    "self" => "take `$self`".into(),
                    _ if self.lent => format!("write `${name}` and leave out the `&`, or call it `{other}`"),
                    _ => format!("write `${name}`, or call it `{other}`"),
                },
            );
        }
        match (self.changed, self.alone) {
            (true, _) => warn(
                "is changed, but never read".into(),
                format!("remove it, or call it `{other}`"),
            ),
            (_, true) => warn("is never used".into(), format!("remove it, or call it `{other}`")),
            _ => warn(
                "is never used".into(),
                format!("write `_` in its place, or call it `{other}`"),
            ),
        }
    }
}

/// Built-in functions that do more than give a value: they stop the program, wait or answer a request.
/// Those that end in `!`, give nothing or give a `result` need no place here.
const ACTS: &[&str] = &[
    "unwrap",
    "expect",
    "require",
    "require_secret",
    "next_signal",
    "stop_requested?",
    "wait_or_stop",
    "handle",
    "handle_with",
];

impl Checker<'_> {
    /// Warns about a value that nothing uses, if working it out does nothing else.
    pub(super) fn dropped(&mut self, e: &ast::Expr, ir: &E, ty: &Ty) -> R<()> {
        if e.span.start < self.user_start {
            return Ok(());
        }
        if let ast::ExprKind::Method { recv, name, args, .. } = &e.kind
            && Self::is_place(recv)
            && self.has_changing_twin(ir)?
        {
            let args = if args.is_empty() { "" } else { ".." };
            let d = Diag::new(e.span, format!("`{}` gives a copy, which is not used", name.name));
            let help = format!("write `{}!({args})` to change the value itself", name.name);
            self.cx.dropped.push((d.help(help), ty.clone()));
        } else if self.is_quiet(ir) {
            let d = Diag::new(e.span, "this value is not used");
            let help = match e.kind {
                ast::ExprKind::Binary(ast::BinOp::Eq, ..) => "write `=` to change a variable",
                _ => "remove this, or write `_ = ..` to ignore it",
            };
            self.cx.dropped.push((d.help(help), ty.clone()));
        }
        Ok(())
    }

    /// Whether this calls a method such as `sort`, next to which there is a `sort!`.
    fn has_changing_twin(&mut self, ir: &E) -> R<bool> {
        let fid = match ir {
            E::Builtin(b, ..) => return Ok(matches!(b, Builtin::SecretAppend | Builtin::SecretPrepend)),
            E::Call(fid, _) => *fid,
            _ => return Ok(false),
        };
        let sig = &self.fns[fid as usize];
        if !sig.has_self || sig.inputs[0].0.by_ref {
            return Ok(false);
        }
        let (twin, ty) = (format!("{}!", sig.name), sig.inputs[0].1.clone());
        let own = ty.head().and_then(|head| self.methods.get(&(head, twin.clone())));
        Ok(own.is_some_and(|f| self.reach_fn(*f, Span::default()).is_ok()) || self.has_native_method(&ty, &twin))
    }

    /// Whether working this out does nothing but give a value. A call of the program's own functions may
    /// always do more.
    fn is_quiet(&self, e: &E) -> bool {
        let all = |es: &[E]| es.iter().all(|e| self.is_quiet(e));
        match e {
            E::Unit | E::Missing | E::Lit(_) | E::Const(_) | E::Closure(..) => true,
            E::Load(place) => self.is_quiet_place(place),
            E::Interp(pieces) => pieces.iter().all(|p| match p {
                Piece::Lit(_) => true,
                Piece::Expr(e) => self.is_quiet(e),
            }),
            E::Arr(es) | E::Tuple(es) | E::Variant(_, _, es) | E::Block(es) => all(es),
            E::Map(pairs) => pairs.iter().all(|(k, v)| self.is_quiet(k) && self.is_quiet(v)),
            E::Struct(_, fields) => fields.iter().all(|(_, e)| self.is_quiet(e)),
            E::Field(a, _)
            | E::Not(a)
            | E::Is(a, _)
            | E::Neg(a, _)
            | E::Checked(a)
            | E::Unchecked(a)
            | E::Cast(a, ..)
            | E::Let(_, a)
            | E::Unpack(_, a) => self.is_quiet(a),
            E::Index(a, b, _) | E::Binary(_, a, b, _) | E::Compare(_, a, b, ..) | E::And(a, b) | E::Or(a, b) => {
                self.is_quiet(a) && self.is_quiet(b)
            }
            E::Range(a, b, _) => self.is_quiet(a) && b.as_ref().is_none_or(|b| self.is_quiet(b)),
            E::If(c, a, b) => self.is_quiet(c) && self.is_quiet(a) && b.as_ref().is_none_or(|b| self.is_quiet(b)),
            E::Match(v, arms) => {
                let quiet_arm = |guard: &Option<E>, body| guard.iter().all(|g| self.is_quiet(g)) && self.is_quiet(body);
                self.is_quiet(v) && arms.iter().all(|(_, guard, body)| quiet_arm(guard, body))
            }
            E::Builtin(b, args, _) => {
                use Builtin::*;
                let acts = matches!(b, Print | EPrint | Panic | Spawn | FieldUnwrap(..));
                !acts && !b.waits() && all(args)
            }
            E::Call(fid, call) => {
                let inputs = &self.fns[*fid as usize].inputs;
                self.is_quiet_fn(*fid)
                    && call.args.iter().zip(inputs).all(|(a, (_, ty))| match a {
                        Arg::Value(e) if matches!(ty, Ty::Fn(..)) => self.is_quiet_callback(e),
                        Arg::Value(e) => self.is_quiet(e),
                        Arg::Ref { mutable, .. } => !mutable,
                    })
            }
            _ => false,
        }
    }

    fn is_quiet_place(&self, place: &Place) -> bool {
        place.steps.iter().all(|s| match s {
            Step::Field(_) => true,
            Step::Index(e, _) => self.is_quiet(e),
        })
    }

    /// Whether a call of this only gives a value, apart from what the functions do that it is given.
    fn is_quiet_fn(&self, fid: u32) -> bool {
        let sig = &self.fns[fid as usize];
        // Going through a `seq` runs the code that makes its items, and a `lazy` value is made once.
        let runs = matches!(sig.inputs.first(), Some((_, Ty::Adt(SEQ | LAZY | ONCE, _))));
        self.built_in_fns[fid as usize]
            && !runs
            && !matches!(sig.ret, Ty::Unit | Ty::Never | Ty::Adt(RESULT, _))
            && !sig.name.ends_with('!')
            && !ACTS.contains(&sig.name.as_str())
    }

    /// The same for a call of a function that is passed on.
    fn is_quiet_callback(&self, e: &E) -> bool {
        let func = match e {
            E::Closure(func, _) => *func,
            E::Lit(i) => match &self.pool[*i as usize] {
                Value::Fn(f) => f.func,
                _ => return false,
            },
            _ => return false,
        };
        match (func as usize).checked_sub(self.fns.len()) {
            Some(closure) => self.is_quiet(&self.closures[closure].body),
            None => self.is_quiet_fn(func),
        }
    }

    /// Turns what was noticed in a body into warnings, once its types are known.
    pub(super) fn finish_unused(&mut self) {
        for (d, ty) in take(&mut self.cx.dropped) {
            if !matches!(self.apply(&ty), Ty::Unit | Ty::Never) {
                self.warnings.push(d);
            }
        }
        let decls = take(&mut self.cx.decls);
        let own = decls.iter().filter(|d| d.span.start >= self.user_start);
        self.warnings.extend(own.filter_map(Decl::warning));
    }

    /// Warns about each `use` whose name its file never mentions.
    pub(super) fn check_uses(&mut self, files: &[Rc<ast::File>]) {
        for (file, names) in files.iter().zip(&self.names) {
            for u in &file.uses {
                let name = &u.name.name;
                let module = self.module_of(&u.path.name);
                let also = |o: &ast::Use| names.has_seen(&o.name.name) && self.module_of(&o.path.name) == module;
                let needed = names.has_seen(name)
                    || name.starts_with('_')
                    || !file.uses.iter().any(also) && self.loads_more(files, module);
                if u.path.span.start >= self.user_start && !needed {
                    let d = Diag::new(u.name.span, format!("nothing in this file uses `{name}`"));
                    self.warnings.push(d.help("remove this from the `use` lines"));
                }
            }
        }
    }

    /// The module that a `use` of this path reads.
    fn module_of<'p>(&self, path: &'p str) -> &'p str {
        match path.rsplit_once('.') {
            Some((module, _)) if !self.modules.contains(path) => module,
            _ => path,
        }
    }

    /// Whether a `use` of this module does something by itself, as it makes the program read files with
    /// routes, or with an `extend`, which holds everywhere.
    fn loads_more(&self, files: &[Rc<ast::File>], module: &str) -> bool {
        let mut modules = vec![module];
        let mut next = 0;
        while let Some(&module) = modules.get(next) {
            next += 1;
            for f in files {
                let Some(own) = f.module.as_ref().filter(|m| m.name == module) else {
                    continue;
                };
                if own.span.start < self.user_start {
                    continue;
                }
                let acts = |i: &Item| match i {
                    Item::Extend { .. } => true,
                    Item::Fn(f) => self.has_route(f),
                    _ => false,
                };
                if f.items.iter().any(acts) {
                    return true;
                }
                for u in &f.uses {
                    let module = self.module_of(&u.path.name);
                    if !modules.contains(&module) {
                        modules.push(module);
                    }
                }
            }
        }
        false
    }
}

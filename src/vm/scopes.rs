//! Empties variables where their scope ends, so that the connections of an `http.Session` close there.
//!
//! Without this, a variable keeps its value until its function returns, which only makes a difference for a
//! session. So this leaves alone programs that have none, and variables that cannot hold one.

use crate::inline::children;
use crate::ir::{Expr, Pat, Program};
use std::mem::take;

/// Changes the functions of a program that `check` made.
pub fn close(prog: &mut Program) {
    if !prog.sessions {
        return;
    }
    for f in &mut prog.fns {
        let mut own = Vec::new();
        scope(&mut f.body, &f.held, &mut own);
        wrap(&mut f.body, own);
    }
}

fn wrap(e: &mut Expr, slots: Vec<u32>) {
    if !slots.is_empty() {
        *e = Expr::Scoped(slots, Box::new(take(e)));
    }
}

/// Wraps all scopes in an expression. The variables that it declares for the code around it go to `around`.
fn scope(e: &mut Expr, held: &[bool], around: &mut Vec<u32>) {
    if let Expr::While(cond, body) = e {
        let (mut of_cond, mut of_body) = (Vec::new(), Vec::new());
        scope(cond, held, &mut of_cond);
        scope(body, held, &mut of_body);
        of_body.extend(&of_cond);
        wrap(body, of_body);
        return wrap(e, of_cond);
    }
    if let Expr::Defer(code, rest) = e {
        for part in [code, rest] {
            let mut own = Vec::new();
            scope(part, held, &mut own);
            wrap(part, own);
        }
        return;
    }
    if let Expr::For(over, f) = e {
        let mut own = Vec::new();
        scope(over, held, &mut own);
        let mut of_body = Vec::new();
        for slot in [Some(f.var), f.key].into_iter().flatten() {
            if held.get(slot as usize) == Some(&true) && !of_body.contains(&slot) {
                of_body.push(slot);
            }
        }
        scope(&mut f.body, held, &mut of_body);
        wrap(&mut f.body, of_body);
        return wrap(e, own);
    }
    if let Expr::If(cond, then, else_) = e {
        let (mut of_cond, mut of_then) = (Vec::new(), Vec::new());
        scope(cond, held, &mut of_cond);
        scope(then, held, &mut of_then);
        of_then.extend(&of_cond);
        wrap(then, of_then);
        if let Some(el) = else_ {
            let mut of_else = Vec::new();
            scope(el, held, &mut of_else);
            wrap(el, of_else);
            if !of_cond.is_empty() {
                let clear = Expr::Scoped(of_cond.clone(), Box::new(Expr::Unit));
                **el = Expr::Block(vec![clear, take(&mut **el)]);
            }
        }
        return wrap(e, of_cond);
    }
    if let Expr::Match(val, arms) = e {
        let mut own = Vec::new();
        scope(val, held, &mut own);
        for (pat, guard, body) in arms {
            let mut arm_slots = Vec::new();
            variables(pat, &mut |slot| {
                if held.get(slot as usize) == Some(&true) && !arm_slots.contains(&slot) {
                    arm_slots.push(slot);
                }
            });
            if let Some(g) = guard {
                let mut of_guard = Vec::new();
                scope(g, held, &mut of_guard);
                for slot in of_guard {
                    if !arm_slots.contains(&slot) {
                        arm_slots.push(slot);
                    }
                    if !own.contains(&slot) {
                        own.push(slot);
                    }
                }
            }
            let mut of_body = Vec::new();
            scope(body, held, &mut of_body);
            of_body.extend(&arm_slots);
            wrap(body, of_body);
        }
        return wrap(e, own);
    }
    let mut own = Vec::new();
    let mut declare = |slot: u32| {
        if held.get(slot as usize) == Some(&true) && !own.contains(&slot) {
            own.push(slot);
        }
    };
    match e {
        Expr::Let(slot, _) => declare(*slot),
        Expr::Unpack(pat, _) | Expr::Is(_, pat) => variables(pat, &mut declare),
        Expr::ForRef(_, f) => [Some(f.var), f.key].into_iter().flatten().for_each(declare),
        _ => {}
    }
    children(e, &mut |e| scope(e, held, &mut own));
    match e {
        Expr::Block(_) | Expr::Loop(_) | Expr::ForRef(..) | Expr::ForRange { .. } => wrap(e, own),
        _ => around.extend(own),
    }
}

fn variables(pat: &Pat, f: &mut impl FnMut(u32)) {
    match pat {
        Pat::Wild | Pat::Lit(_) | Pat::Const(_) | Pat::Regex(_) | Pat::ConstRegex(_) | Pat::Range(..) => {}
        Pat::Bind(slot) => f(*slot),
        Pat::Variant(_, parts) | Pat::Tuple(parts) | Pat::Or(parts) => parts.iter().for_each(|p| variables(p, f)),
    }
}

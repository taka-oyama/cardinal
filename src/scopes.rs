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
    let mut own = Vec::new();
    let mut declare = |slot: u32| {
        if held.get(slot as usize) == Some(&true) && !own.contains(&slot) {
            own.push(slot);
        }
    };
    match e {
        Expr::Let(slot, _) => declare(*slot),
        Expr::Unpack(pat, _) | Expr::Is(_, pat) => variables(pat, &mut declare),
        Expr::Match(_, arms) => arms.iter().for_each(|(pat, ..)| variables(pat, &mut declare)),
        Expr::For(_, f) | Expr::ForRef(_, f) => [Some(f.var), f.key].into_iter().flatten().for_each(declare),
        _ => {}
    }
    children(e, &mut |e| scope(e, held, &mut own));
    match e {
        Expr::Block(_)
        | Expr::If(..)
        | Expr::Match(..)
        | Expr::Loop(_)
        | Expr::For(..)
        | Expr::ForRef(..)
        | Expr::ForRange { .. } => wrap(e, own),
        _ => around.extend(own),
    }
}

fn variables(pat: &Pat, f: &mut impl FnMut(u32)) {
    match pat {
        Pat::Wild | Pat::Lit(_) | Pat::Const(_) | Pat::Range(..) => {}
        Pat::Bind(slot) => f(*slot),
        Pat::Variant(_, parts) | Pat::Tuple(parts) | Pat::Or(parts) => parts.iter().for_each(|p| variables(p, f)),
    }
}

use super::*;

impl<'p> Compiler<'p> {
    // ---- statements ----

    /// Compiles an expression whose value is not needed.
    pub(super) fn effect(&mut self, e: &'p Expr) {
        let top = self.top;
        match e {
            Expr::Unit | Expr::Missing | Expr::Lit(_) => {}
            Expr::Block(es) => es.iter().for_each(|e| self.effect(e)),
            Expr::Drop(e) => match &**e {
                e @ (Expr::Block(_)
                | Expr::Scoped(..)
                | Expr::Defer(..)
                | Expr::If(..)
                | Expr::Match(..)
                | Expr::Unchecked(_)
                | Expr::Inline(_)) => self.effect(e),
                e => {
                    let t = self.fresh(e);
                    self.done_with(t, e);
                }
            },
            Expr::If(c, a, b) => {
                let (other, end) = (self.label(), self.label());
                self.cond(c, false, other);
                self.effect(a);
                if let Some(b) = b {
                    self.jump(end);
                    self.place(other);
                    self.effect(b);
                } else {
                    self.place(other);
                }
                self.place(end);
            }
            Expr::Match(v, arms) => self.arms(v, arms, |c, e| c.effect(e)),
            Expr::Unchecked(e) => {
                let around = replace(&mut self.overflow, Overflow::Wraps);
                self.effect(e);
                self.overflow = around;
            }
            Expr::Scoped(slots, e) => self.scoped(slots, |c| c.effect(e)),
            Expr::Defer(code, rest) => self.deferring(code, |c| c.effect(rest)),
            Expr::Let(slot, e) => self.into(e, *slot as Reg),
            Expr::Inline(i) if !i.returns => {
                let around = self.start_inline(i);
                self.effect(&i.body);
                self.end_inline(i, around);
            }
            Expr::Default(slot, e) => {
                let given = self.label();
                self.op(Op::JumpGiven {
                    reg: *slot as Reg,
                    to: given.0 as u32,
                });
                self.into(e, *slot as Reg);
                self.place(given);
            }
            Expr::Unpack(pat, e) => {
                let v = self.operand(e, &[]);
                self.test(pat, v, None);
                self.done_with(v, e);
            }
            Expr::Assign(p, e) if p.steps.is_empty() => self.into(e, p.slot as Reg),
            Expr::Assign(p, e) => {
                let indices: Vec<&Expr> = p.steps.iter().filter_map(index_of).collect();
                let v = self.operand(e, &indices);
                self.assign(p, v);
            }
            Expr::AssignParts(Dest::Parts(to), e) if matches!(&**e, Expr::Tuple(es) if es.len() == to.len()) => {
                let Expr::Tuple(es) = &**e else { unreachable!() };
                let first = self.list(es.iter());
                for (r, to) in (first..).zip(to) {
                    self.assign_parts(to, r);
                }
            }
            Expr::AssignParts(to, e) => {
                let v = self.fresh(e);
                self.assign_parts(to, v);
            }
            Expr::AssignOp(p, op, e, span) => {
                if p.steps.is_empty() {
                    let dst = p.slot as Reg;
                    self.operator(*op, dst, dst, e, *span);
                } else {
                    let indices: Vec<&Expr> = p.steps.iter().filter_map(index_of).collect();
                    let val = self.operand(e, &indices);
                    let path = self.path(p, &[]);
                    let steps = path.steps.clone();
                    let path = self.add_path(path);
                    let (op, wraps) = (*op, matches!(self.overflow, Overflow::Wraps));
                    self.emit(Op::Update { op, wraps, path, val }, *span);
                    if matches!(
                        op,
                        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow
                    ) {
                        self.on_overflow();
                    }
                    self.done_with(val, e);
                    self.done_path(&steps, p);
                }
            }
            Expr::Loop(body) => self.loop_(body, None),
            Expr::While(c, body) => {
                let (start, next, end) = (self.label(), self.label(), self.label());
                self.jump(next);
                self.place(start);
                self.body(body, next, end, self.top, None);
                self.place(next);
                self.cond(c, true, start);
                self.place(end);
            }
            Expr::ForRange {
                slot,
                lo,
                hi,
                inclusive,
                body,
            } => {
                let at = self.list([&**lo, &**hi].into_iter());
                let var = *slot as Reg;
                let (start, next, end) = (self.label(), self.label(), self.label());
                self.op(Op::RangeStart {
                    inclusive: *inclusive,
                    at,
                    var,
                    to: end.0 as u32,
                });
                self.place(start);
                self.body(body, next, end, self.top, None);
                self.place(next);
                self.op(Op::RangeNext {
                    at,
                    var,
                    to: start.0 as u32,
                });
                self.place(end);
                self.op(Op::Clear { reg: at });
                self.op(Op::Clear { reg: at + 1 });
            }
            Expr::For(over, f) => {
                let at = self.temps(2);
                self.into(over, at);
                self.op(Op::Iter { at });
                self.items(f, at, top, None);
            }
            Expr::ForRef(place, f) => {
                let count = place.steps.iter().filter_map(index_of).count();
                let first = self.temps(count);
                let at = self.temps(2);
                let mut index = first;
                let path = self.lasting_path(place, &mut index);
                self.take(at, path.clone());
                self.op(Op::Iter { at });
                // One that yields only changes variables of its own, which are gone after an error.
                if !self.code.generator {
                    let path = self.add_path(path.clone());
                    let var = f.var as Reg;
                    self.op(Op::Lend { at, var, path });
                }
                self.items(f, at, top, Some(path));
            }
            Expr::Return(e) => self.return_value(e),
            Expr::Yield(e) => {
                let src = self.operand(e, &[]);
                self.op(Op::Yield { src });
            }
            Expr::Break(n, value) => {
                let to = self.loop_at(*n);
                let Scope::Loop {
                    end, value: dst, temps, ..
                } = self.scopes[to]
                else {
                    unreachable!("this is a loop")
                };
                match (value, dst) {
                    (Some(e), Some(dst)) if self.must_undo(to) => {
                        let v = self.fresh(e);
                        self.leave(to);
                        self.op(Op::Take { dst, src: v });
                    }
                    (Some(e), Some(dst)) => self.into(e, dst),
                    (Some(e), None) => {
                        self.effect_of_value(e);
                        self.leave(to);
                    }
                    (None, dst) => {
                        self.leave(to);
                        if let Some(dst) = dst {
                            self.op(Op::Unit { dst });
                        }
                    }
                }
                for r in temps..top {
                    self.op(Op::Clear { reg: r as Reg });
                }
                self.jump(end);
            }
            Expr::Continue(n) => {
                let to = self.loop_at(*n);
                let Scope::Loop { next, body_temps, .. } = self.scopes[to] else {
                    unreachable!("this is a loop")
                };
                self.leave(to + 1);
                for r in body_temps..top {
                    self.op(Op::Clear { reg: r as Reg });
                }
                self.jump(next);
            }
            Expr::Assert(cond, msg, span) => self.assert(cond, msg.as_deref(), *span),
            Expr::BuiltinMut(Builtin::Push, p, args, _) if p.steps.is_empty() => {
                let val = self.operand(&args[0], &[]);
                self.op(Op::Push {
                    arr: p.slot as Reg,
                    val,
                });
            }
            _ => {
                let t = self.fresh(e);
                self.done_with(t, e);
            }
        }
        self.top = top;
    }

    pub(super) fn effect_of_value(&mut self, e: &'p Expr) {
        let top = self.top;
        let t = self.fresh(e);
        self.done_with(t, e);
        self.top = top;
    }

    /// The body of a loop. It ends at the label `next`.
    pub(super) fn body(&mut self, body: &'p Expr, next: Label, end: Label, temps: usize, value: Option<Reg>) {
        self.scopes.push(Scope::Loop {
            end,
            next,
            value,
            temps,
            body_temps: self.top,
            moved: None,
        });
        self.effect(body);
        self.scopes.pop();
    }

    pub(super) fn loop_(&mut self, body: &'p Expr, value: Option<Reg>) {
        let (start, end) = (self.label(), self.label());
        self.place(start);
        self.body(body, start, end, self.top, value);
        self.jump(start);
        self.place(end);
    }

    /// The loop over a collection, whose state is in `at`. Its temporaries start at `temps`.
    /// If `from` is given, it moves the items out of the collection and back, and then the
    /// collection to `from`.
    pub(super) fn items(&mut self, f: &'p For, at: Reg, temps: usize, from: Option<Path>) {
        let (start, next, end, done) = (self.label(), self.label(), self.label(), self.label());
        let var = f.var as Reg;
        let key = f.key.map_or(NO_REG, |k| k as Reg);
        let test = if from.is_some() { done } else { next };
        self.jump(test);
        self.place(start);
        let moves = from.is_some();
        self.scopes.push(Scope::Loop {
            end,
            next,
            value: None,
            temps,
            body_temps: self.top,
            moved: from.clone().map(|p| (at, var, p)),
        });
        self.effect(&f.body);
        self.scopes.pop();
        self.place(next);
        if moves {
            self.op(Op::RefBack { at, var });
        }
        self.place(done);
        let to = start.0 as u32;
        let op = if moves {
            Op::RefNext { at, key, var, to }
        } else {
            Op::Next { at, key, var, to }
        };
        self.emit(op, f.span);
        if let Some(path) = from {
            self.unlend();
            self.set(path, at);
            for r in temps..at as usize {
                self.op(Op::Clear { reg: r as Reg });
            }
        }
        self.place(end);
    }

    pub(super) fn assert(&mut self, cond: &'p Expr, msg: Option<&'p Expr>, span: Span) {
        use BinOp::{Eq, Ge, Gt, Le, Lt, Ne};
        let holds = self.label();
        // The values that a message shows are kept until it is made.
        let mut used = vec![];
        let (why, a, b) = match cond {
            Expr::Binary(op @ (Eq | Ne | Lt | Le | Gt | Ge), l, r, at) | Expr::Compare(op, l, r, _, at) => {
                let later: Vec<&Expr> = [&**r].into_iter().chain(msg).collect();
                let a = self.operand(l, &later);
                let b = self.operand(r, &later[1..]);
                let (x, y) = (self.temp(), self.temp());
                // A comparison uses up temporaries, so it gets copies.
                self.op(Op::Copy { dst: x, src: a });
                self.op(Op::Copy { dst: y, src: b });
                let to = holds.0 as u32;
                if self.in_full(cond) {
                    let (op, dst, a, b) = (*op, x, x, y);
                    self.emit(Op::Compare { op, dst, a, b }, *at);
                    let (reg, when) = (x, true);
                    self.op(Op::JumpIf { reg, when, to });
                } else {
                    self.emit(compare(*op, true, x, y, to), *at);
                }
                used.extend([(a, &**l), (b, &**r)]);
                (Why::Compare, a, b)
            }
            Expr::Is(value, pat) => {
                let v = self.operand(value, &msg.into_iter().collect::<Vec<_>>());
                let fails = self.label();
                self.test(pat, v, Some(fails));
                self.jump(holds);
                self.place(fails);
                used.push((v, &**value));
                (Why::Is, v, NO_REG)
            }
            Expr::Panics(code, text) => {
                let r = self.temps(2);
                self.catch(code, text.as_deref(), r, false);
                self.op(Op::JumpIf {
                    reg: r,
                    when: true,
                    to: holds.0 as u32,
                });
                used.push((r + 1, cond));
                (Why::Panics, r + 1, NO_REG)
            }
            _ => {
                self.cond(cond, true, holds);
                (Why::Plain, NO_REG, NO_REG)
            }
        };
        let msg = msg.map_or(NO_REG, |m| self.fresh(m));
        self.emit(Op::Fail { why, a, b, msg }, span);
        self.place(holds);
        for (r, e) in used {
            if !self.plain(e) {
                self.done(r);
            }
        }
    }

    /// Runs code that should stop with an error. `dst` tells whether it did, with the message
    /// `text`, and the register after it gets an arr of what else happened. `keeps` tells whether
    /// what the code had changed stays that way.
    pub(super) fn catch(&mut self, code: &'p Expr, text: Option<&'p Expr>, dst: Reg, keeps: bool) {
        match text {
            Some(t) => self.into(t, dst + 1),
            None => self.op(Op::Unit { dst: dst + 1 }),
        }
        let end = self.label();
        self.op(Op::Catch {
            dst,
            keeps,
            to: end.0 as u32,
        });
        self.scopes.push(Scope::Catch);
        let inside = match self.overflow {
            Overflow::Wraps => Overflow::Wraps,
            // This code handles its own errors.
            _ => Overflow::Stops,
        };
        let around = replace(&mut self.overflow, inside);
        let src = self.fresh(code);
        self.overflow = around;
        self.scopes.pop();
        self.op(Op::EndCatch { dst, src });
        self.place(end);
    }
}

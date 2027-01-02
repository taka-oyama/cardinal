use super::*;

impl<'p> Compiler<'p> {
    // ---- expressions ----

    /// `dst = a op b`, where `b` is still to be compiled.
    pub(super) fn operator(&mut self, op: BinOp, dst: Reg, a: Reg, b: &'p Expr, span: Span) {
        let wraps = matches!(self.overflow, Overflow::Wraps);
        if let Some(n) = self.small_int(b) {
            let op = match op {
                BinOp::Add if wraps => Some(Op::WrapAddInt { dst, a, n }),
                BinOp::Sub if wraps => Some(Op::WrapSubInt { dst, a, n }),
                BinOp::Mul if wraps => Some(Op::WrapMulInt { dst, a, n }),
                BinOp::Add => Some(Op::AddInt { dst, a, n }),
                BinOp::Sub => Some(Op::SubInt { dst, a, n }),
                BinOp::Mul => Some(Op::MulInt { dst, a, n }),
                BinOp::Div if n > 0 => Some(Op::DivInt { dst, a, n }),
                BinOp::Rem if n > 0 => Some(Op::RemInt { dst, a, n }),
                _ => None,
            };
            if let Some(op) = op {
                self.emit(op, span);
                return self.on_overflow();
            }
        }
        let b = self.operand(b, &[]);
        let op = match op {
            BinOp::Add if wraps => Op::WrapAdd { dst, a, b },
            BinOp::Sub if wraps => Op::WrapSub { dst, a, b },
            BinOp::Mul if wraps => Op::WrapMul { dst, a, b },
            BinOp::Div if wraps => Op::WrapDiv { dst, a, b },
            BinOp::Pow if wraps => Op::WrapPow { dst, a, b },
            BinOp::Add => Op::Add { dst, a, b },
            BinOp::Sub => Op::Sub { dst, a, b },
            BinOp::Mul => Op::Mul { dst, a, b },
            BinOp::Div => Op::Div { dst, a, b },
            BinOp::Rem => Op::Rem { dst, a, b },
            BinOp::Pow => Op::Pow { dst, a, b },
            op => return self.emit(Op::Binary { op, dst, a, b }, span),
        };
        self.emit(op, span);
        self.on_overflow();
    }

    /// Follows every operation that may overflow.
    pub(super) fn on_overflow(&mut self) {
        let Overflow::Leaves { none, scopes, temps } = &mut self.overflow else {
            return;
        };
        temps.end = temps.end.max(self.top);
        let (none, scopes) = (*none, *scopes);
        if !self.must_undo(scopes) {
            return self.op(Op::OnOverflow { to: none.0 as u32 });
        }
        let (out, on) = (self.label(), self.label());
        self.op(Op::OnOverflow { to: out.0 as u32 });
        self.jump(on);
        self.place(out);
        self.leave(scopes);
        self.jump(none);
        self.place(on);
    }

    /// Puts the value of `e` in `dst`, which is written last.
    pub(super) fn into(&mut self, e: &'p Expr, dst: Reg) {
        let top = self.top;
        match e {
            Expr::Unit => self.op(Op::Unit { dst }),
            Expr::Missing => self.op(Op::Missing { dst }),
            Expr::Lit(i) => match self.small_int(e) {
                Some(n) => self.op(Op::Int { dst, n }),
                None => self.op(Op::Lit { dst, lit: *i }),
            },
            Expr::Const(i) => self.op(Op::Const { dst, id: *i }),
            Expr::Load(p) if p.steps.is_empty() && p.slot == dst as u32 => {}
            Expr::Load(p) => self.load(p, dst),
            Expr::Call(f, call) => self.call(Callee::Func(*f), call, dst),
            Expr::Inline(i) => {
                let around = self.start_inline(i);
                if i.returns {
                    let end = self.label();
                    let temps = self.top;
                    self.scopes.push(Scope::Inline { end, dst, temps });
                    self.into(&i.body, dst);
                    self.scopes.pop();
                    self.place(end);
                } else {
                    self.into(&i.body, dst);
                }
                self.end_inline(i, around);
            }
            Expr::CallValue(f, call) => {
                let args: Vec<&Expr> = call.args.iter().flat_map(parts_of_arg).collect();
                let r = self.operand(f, &args);
                self.call(Callee::Value(r), call, dst);
                self.done(r);
            }
            Expr::TraitCall(t, m, call) => self.call(Callee::Trait(*t, *m), call, dst),
            Expr::Binary(op, l, r, span) => {
                if matches!(op, BinOp::Add | BinOp::Mul) && self.small_int(r).is_none() && self.small_int(l).is_some() {
                    let a = self.operand(r, &[]);
                    self.operator(*op, dst, a, l, *span);
                } else {
                    let a = self.operand(l, &[r]);
                    self.operator(*op, dst, a, r, *span);
                }
            }
            Expr::Compare(op, l, r, _, span) if !self.in_full(e) => {
                let a = self.operand(l, &[r]);
                self.operator(*op, dst, a, r, *span);
            }
            Expr::Compare(op, l, r, _, span) => {
                let a = self.operand(l, &[r]);
                let b = self.operand(r, &[]);
                self.emit(Op::Compare { op: *op, dst, a, b }, *span);
            }
            Expr::And(..) | Expr::Or(..) | Expr::Not(_) | Expr::Is(..) => {
                let (no, end) = (self.label(), self.label());
                self.cond(e, false, no);
                self.op(Op::Bool { dst, value: true });
                self.jump(end);
                self.place(no);
                self.op(Op::Bool { dst, value: false });
                self.place(end);
            }
            Expr::If(c, a, b) => {
                let (other, end) = (self.label(), self.label());
                self.cond(c, false, other);
                self.into(a, dst);
                self.jump(end);
                self.place(other);
                match b {
                    Some(b) => self.into(b, dst),
                    None => self.op(Op::Unit { dst }),
                }
                self.place(end);
            }
            Expr::Match(v, arms) => self.arms(v, arms, |c, e| c.into(e, dst)),
            Expr::Block(es) => match es.split_last() {
                Some((last, es)) => {
                    es.iter().for_each(|e| self.effect(e));
                    self.into(last, dst);
                }
                None => self.op(Op::Unit { dst }),
            },
            Expr::Scoped(slots, e) => self.scoped(slots, |c| c.into(e, dst)),
            Expr::Defer(code, rest) => {
                let v = self.deferring(code, |c| c.fresh(rest));
                self.put(dst, v);
            }
            Expr::Loop(body) => self.loop_(body, Some(dst)),
            Expr::Interp(pieces) => {
                let mut format = Vec::new();
                let mut values = Vec::new();
                for p in pieces {
                    format.push(match p {
                        ir::Piece::Lit(s) => Piece::Lit(s.clone()),
                        ir::Piece::Expr(e) => {
                            values.push(e);
                            Piece::Value
                        }
                    });
                }
                let args = match values.as_slice() {
                    [e] => self.operand(e, &[]),
                    _ => self.list(values.into_iter()),
                };
                self.code.formats.push(format);
                self.op(Op::Format {
                    dst,
                    args,
                    format: self.code.formats.len() as u32 - 1,
                });
            }
            Expr::Arr(es) if es.len() <= MANY => {
                let args = self.list(es.iter());
                let count = es.len() as Reg;
                self.op(Op::Arr { dst, args, count });
            }
            Expr::Arr(es) => {
                let arr = self.temp();
                self.op(Op::Arr {
                    dst: arr,
                    args: arr,
                    count: 0,
                });
                for e in es {
                    let top = self.top;
                    let val = self.fresh(e);
                    self.op(Op::Push { arr, val });
                    self.top = top;
                }
                self.put(dst, arr);
            }
            Expr::Tuple(es) => {
                let args = self.list(es.iter());
                let count = self.small(es.len());
                self.op(Op::Tuple { dst, args, count });
            }
            Expr::Map(pairs) if pairs.len() <= MANY => {
                let all: Vec<&Expr> = pairs.iter().flat_map(|(k, v)| [k, v]).collect();
                let count = all.len() as Reg;
                let args = self.list(all.into_iter());
                self.op(Op::Map { dst, args, count });
            }
            Expr::Map(pairs) => {
                let map = self.temp();
                self.op(Op::Map {
                    dst: map,
                    args: map,
                    count: 0,
                });
                for (k, v) in pairs {
                    let top = self.top;
                    let key = self.fresh(k);
                    let val = self.fresh(v);
                    self.op(Op::Insert { map, key, val });
                    self.top = top;
                }
                self.put(dst, map);
            }
            Expr::Struct(id, fields) => {
                let args = self.temps(fields.len());
                for (i, e) in fields {
                    self.into(e, args + *i as Reg);
                }
                let count = self.small(fields.len());
                self.op(Op::Struct {
                    dst,
                    args,
                    count,
                    id: *id,
                });
            }
            Expr::Variant(id, v, es) => {
                let args = self.list(es.iter());
                let count = self.small(es.len());
                let variant = self.small(*v as usize);
                self.op(Op::Enum {
                    count,
                    variant,
                    dst,
                    args,
                    id: *id,
                });
            }
            Expr::Field(b, i) => {
                let src = self.operand(b, &[]);
                let i = self.small(*i as usize);
                self.op(Op::Part { dst, src, i });
                self.done(src);
            }
            Expr::Index(b, i, span) => {
                let src = self.operand(b, &[i]);
                let at = self.operand(i, &[]);
                self.emit(Op::Index { dst, src, i: at }, *span);
                self.done(src);
                self.done_with(at, i);
            }
            Expr::Closure(func, uses) => {
                let pick = |by_ref| {
                    let used = uses.iter().filter(move |c| c.by_ref == by_ref);
                    used.map(|c| (c.from as Reg, c.to as Reg)).collect()
                };
                self.code.closures.push(Closure {
                    func: *func,
                    copies: pick(false),
                    refs: pick(true),
                });
                self.op(Op::Closure {
                    dst,
                    closure: self.code.closures.len() as u32 - 1,
                });
            }
            Expr::Builtin(b @ (Builtin::Len | Builtin::IsEmpty | Builtin::ByteLen), es, _) => {
                let what = match b {
                    Builtin::Len => Size::Len,
                    Builtin::IsEmpty => Size::IsEmpty,
                    _ => Size::ByteLen,
                };
                let src = self.operand(&es[0], &[]);
                self.op(Op::Size { what, dst, src });
                self.done(src);
            }
            Expr::Builtin(b, es, span) => {
                let args = self.builtin_args(es);
                let b = match (b, &self.overflow) {
                    (Builtin::Pow, Overflow::Wraps) => Builtin::WrappingPow,
                    (Builtin::Abs, Overflow::Wraps) => Builtin::WrappingAbs,
                    _ => *b,
                };
                self.span = *span;
                self.call_builtin(b, dst, args, es.len());
                if matches!(b, Builtin::Pow | Builtin::Abs) {
                    self.on_overflow();
                }
            }
            Expr::BuiltinMut(b, p, es, span) => {
                let later: Vec<&Expr> = es.iter().collect();
                let path = self.path(p, &later);
                let steps = path.steps.clone();
                let args = self.list(es.iter());
                let count = self.small(es.len());
                self.code.changes.push(Change {
                    builtin: *b,
                    path,
                    args,
                    count,
                });
                let change = self.code.changes.len() as u32 - 1;
                self.emit(Op::Change { dst, change }, *span);
                self.done_path(&steps, p);
            }
            Expr::Range(lo, hi, inclusive) => {
                let later: Vec<&Expr> = hi.iter().map(|e| &**e).collect();
                let lo = self.operand(lo, &later);
                let hi = hi.as_ref().map_or(NO_REG, |e| self.operand(e, &[]));
                self.op(Op::Range {
                    inclusive: *inclusive,
                    dst,
                    lo,
                    hi,
                });
            }
            Expr::Panics(code, text) => {
                let r = self.temps(2);
                self.catch(code, text.as_deref(), r, false);
                self.op(Op::Clear { reg: r + 1 });
                self.op(Op::Take { dst, src: r });
            }
            Expr::Caught(code) => {
                let r = self.temps(2);
                self.catch(code, None, r, true);
                self.op(Op::Clear { reg: r + 1 });
                self.op(Op::Take { dst, src: r });
            }
            Expr::Neg(x, span) => {
                let a = self.operand(x, &[]);
                let wraps = matches!(self.overflow, Overflow::Wraps);
                let op = if wraps {
                    Op::WrapNeg { dst, a }
                } else {
                    Op::Neg { dst, a }
                };
                self.emit(op, *span);
                self.on_overflow();
            }
            // One around a whole function is compiled by `tail`.
            Expr::Tasks(slot, code) => self.tasks(*slot, |c| {
                let v = c.fresh(code);
                c.wait_all(*slot as Reg);
                c.put(dst, v);
            }),
            Expr::Unchecked(x) => {
                let around = replace(&mut self.overflow, Overflow::Wraps);
                self.into(x, dst);
                self.overflow = around;
            }
            Expr::Checked(x) => {
                let (none, end) = (self.label(), self.label());
                let inside = Overflow::Leaves {
                    none,
                    scopes: self.scopes.len(),
                    temps: self.top..self.top,
                };
                let around = replace(&mut self.overflow, inside);
                let args = self.fresh(x);
                let Overflow::Leaves { temps, .. } = replace(&mut self.overflow, around) else {
                    unreachable!("set above")
                };
                let option = |count, variant| Op::Enum {
                    count,
                    variant: variant as u16,
                    dst,
                    args,
                    id: OPTION,
                };
                self.op(option(1, SOME));
                self.jump(end);
                self.place(none);
                for r in temps {
                    self.op(Op::Clear { reg: r as Reg });
                }
                self.op(option(0, NONE));
                self.place(end);
            }
            Expr::Cast(x, to, span) => {
                let a = self.operand(x, &[]);
                let op = Op::Cast { dst, a, to: *to };
                self.emit(op, *span);
                self.on_overflow();
            }
            Expr::Try(x) => {
                let src = self.operand(x, &[]);
                let good = self.label();
                self.op(Op::Try {
                    dst,
                    src,
                    to: good.0 as u32,
                });
                if let Some(at) = self.inline_at() {
                    let Scope::Inline { dst, .. } = self.scopes[at] else {
                        unreachable!("found by `inline_at`")
                    };
                    if self.must_undo(at) && !self.is_temp(src) {
                        let t = self.temp();
                        self.put(t, src);
                        self.leave(at);
                        self.put(dst, t);
                    } else {
                        self.leave(at);
                        self.put(dst, src);
                    }
                    self.leave_inline(at);
                    self.place(good);
                    self.top = top;
                    return;
                }
                let undo = self.must_undo(0);
                let v = if undo && !self.is_temp(src) {
                    let t = self.temp();
                    self.put(t, src);
                    t
                } else {
                    src
                };
                self.leave(0);
                self.op(Op::Return {
                    src: v,
                    top: self.top as Reg,
                });
                self.place(good);
            }
            // These never give a value.
            Expr::Return(_) | Expr::Break(..) | Expr::Continue(_) => self.effect(e),
            e => {
                debug_assert!(gives_nothing(e), "every expression with a value is compiled above");
                self.effect(e);
                self.op(Op::Unit { dst });
            }
        }
        self.top = top;
    }
}

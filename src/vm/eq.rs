use super::*;

impl<'m> Vm<'m> {
    // ---- values with an `==` of their own ----

    /// `==` for values that may hold a NaN, or a type that implements `Eq`.
    pub(super) fn equal(&mut self, a: &Value, b: &Value, span: Span) -> R<bool> {
        let mut own = Own {
            vm: self,
            span,
            error: None,
        };
        let same = a.equals(b, &mut own);
        if let Some(e) = own.error {
            return Err(e);
        }
        builtins::check_depth(span)?;
        Ok(same)
    }

    /// Runs one of these, whose arguments are in the registers from `args` on. Gives nothing if the task
    /// has to wait for it.
    #[inline(never)]
    pub(super) fn wait_or_run(&mut self, b: Builtin, args: usize, span: Span) -> R<Option<Value>> {
        if b.waits() {
            return self.wait(b, args, span);
        }
        let v = self.stack[args].clone();
        Ok(Some(match (b, &v) {
            (Builtin::ArrContains(Some(place)), Value::Arr(items)) => {
                let item = self.stack[args + 1].clone();
                Value::Bool(if self.prog.in_full[place as usize] {
                    self.contains(items, &item, span)?
                } else {
                    let found = items.contains(&item);
                    builtins::check_depth(span)?;
                    found
                })
            }
            (Builtin::HttpReply, _) => {
                let request = self.stack[args + 1].clone();
                self.http_reply(&v, &request, span)?
            }
            _ => self.http_step(b, &v, span)?,
        }))
    }

    /// `contains?` for values that take `equal`.
    pub(super) fn contains(&mut self, items: &[Value], v: &Value, span: Span) -> R<bool> {
        for item in items.iter() {
            if self.equal(item, v, span)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ---- the order of values that implement `Ord` ----

    pub fn check_stack(&self, span: Span) -> R<()> {
        if deep::is_low() {
            return panic(span, "stack overflow: calls are nested too deeply");
        }
        Ok(())
    }

    /// Calls a function that takes its arguments by value, above the registers of the running one.
    pub fn call_with(&mut self, func: u32, args: &[Value], span: Span) -> R<Value> {
        self.check_stack(span)?;
        let f = self.frames.last().expect("a function runs");
        let new = f.base + f.code.regs;
        let code = &self.module.fns[func as usize];
        self.reserve(new + code.regs, span)?;
        self.stack[new..new + args.len()].clone_from_slice(args);
        let result = self.run_at(code, new);
        if let Err(mut p) = result {
            if self.launch.stacktrace && !p.cancels {
                p.resume_span = Some(span);
            }
            return Err(p);
        }
        result
    }

    /// The value with its `order` in place of everything that has one. What is left has a built-in
    /// order.
    pub(super) fn key(&mut self, v: &Value, span: Span) -> R<Value> {
        Ok(match v {
            v if !v.has_own_order() => v.clone(),
            Value::Arr(items) => Value::arr(self.keys(items, span)?),
            Value::Tuple(parts) => Value::Tuple(share(self.keys(parts, span)?)),
            _ => {
                let order = self.implementation(ORD, 0, v.head().expect("checked: this is Ord"));
                let by = self.call_with(order, from_ref(v), span)?;
                // It may be sorted by something that has an `order` as well.
                self.key(&by, span)?
            }
        })
    }

    pub(super) fn keys(&mut self, vs: &[Value], span: Span) -> R<Vec<Value>> {
        vs.iter().map(|v| self.key(v, span)).collect()
    }

    /// What an item that goes into a `ds.Heap` is ordered by, or `Missing` if that is the item itself.
    #[inline(never)]
    pub(super) fn heap_key(&mut self, at: usize, span: Span) -> R<Value> {
        if !self.stack[at].has_own_order() {
            return Ok(Value::Missing);
        }
        let item = self.stack[at].clone();
        self.key(&item, span)
    }

    /// Whether two registers are equal, where that takes `equal`. This uses up temporaries.
    #[inline(never)]
    pub(super) fn same_at(&mut self, base: usize, code: &Code, regs: [Reg; 2], span: Span) -> R<bool> {
        let [a, b] = regs.map(|r| base + r as usize);
        let same = if self.prog.own_equal {
            let (x, y) = (self.stack[a].clone(), self.stack[b].clone());
            self.equal(&x, &y, span)?
        } else {
            // Nothing runs, so the values can stay where they are.
            let same = self.stack[a].equals(&self.stack[b], &mut InFull);
            builtins::check_depth(span)?;
            same
        };
        for r in [a, b] {
            if r >= base + code.slots as usize {
                self.stack[r] = Value::Unit;
            }
        }
        Ok(same)
    }

    /// Compares two registers by their order, which may run functions of the program, or as `same_at`.
    #[inline(never)]
    pub(super) fn compare_at(&mut self, op: BinOp, base: usize, code: &Code, regs: [Reg; 3], span: Span) -> R<()> {
        if let BinOp::Eq | BinOp::Ne = op {
            let same = self.same_at(base, code, [regs[1], regs[2]], span)?;
            self.stack[base + regs[0] as usize] = Value::Bool(same == (op == BinOp::Eq));
            return Ok(());
        }
        let [dst, a, b] = regs.map(|r| base + r as usize);
        let (x, y) = (self.stack[a].clone(), self.stack[b].clone());
        let holds = self.compare(op, &x, &y, span)?;
        for r in [a, b] {
            if r >= base + code.slots as usize {
                self.stack[r] = Value::Unit;
            }
        }
        self.stack[dst] = Value::Bool(holds);
        Ok(())
    }

    pub(super) fn compare(&mut self, op: BinOp, a: &Value, b: &Value, span: Span) -> R<bool> {
        let (a, b) = (self.key(a, span)?, self.key(b, span)?);
        Ok(builtins::binary(op, &a, &b) == Ok(Value::Bool(true)))
    }

    /// Sorts an arr if the program decides the order, or else says that it does not. An error
    /// leaves the arr as it was.
    pub(super) fn sort_own(&mut self, base: usize, c: &Change, span: Span) -> R<bool> {
        let by = if c.count > 0 {
            self.stack[base + c.args as usize].clone()
        } else {
            self.place(base, &c.path)?.clone()
        };
        let Value::Arr(by) = by else {
            return Ok(false);
        };
        if !by.iter().any(Value::has_own_order) {
            return Ok(false);
        }
        let keys = Value::arr(self.keys(&by, span)?);
        drop(by);
        let prog = self.prog;
        builtins::change(prog, Builtin::SortByKeys, self.place(base, &c.path)?, &mut [keys], span)?;
        Ok(true)
    }
}

/// Compares values with the functions of the program where their types implement `Eq`.
pub(super) struct Own<'v, 'm> {
    vm: &'v mut Vm<'m>,
    span: Span,
    /// What stopped it. The rest is not compared then.
    error: Option<Fail>,
}

impl Equality for Own<'_, '_> {
    const SHARED: bool = false;

    fn own(&mut self, adt: u32, a: &Value, b: &Value) -> Option<bool> {
        let equal = self.vm.prog.adts[adt as usize].equal?;
        if self.error.is_some() {
            return Some(false);
        }
        match self.vm.call_with(equal, &[a.clone(), b.clone()], self.span) {
            Ok(v) => Some(matches!(v, Value::Bool(true))),
            Err(e) => {
                self.error = Some(e);
                Some(false)
            }
        }
    }
}

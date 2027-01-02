use super::*;

impl<'m> Vm<'m> {
    // ---- operators and patterns ----

    /// Operators on other values than the usual ones. `regs` are the result and the operands.
    #[inline(never)]
    pub(super) fn operator(&mut self, op: BinOp, base: usize, code: &Code, regs: [Reg; 3], span: Span) -> R<()> {
        let [dst, a, b] = regs.map(|r| base + r as usize);
        let temps = base + code.slots as usize;
        let v = match (&self.stack[a], &self.stack[b]) {
            // Text or bytes that nobody else needs grow in place.
            (Value::Short(_) | Value::Str(_), y) if a == dst || a >= temps => {
                let y = y.clone();
                let mut v = take(&mut self.stack[a]);
                v.append(builtins::text(&y), y.is_ascii());
                v
            }
            (Value::Bin(_), Value::Bin(_)) if a == dst || a >= temps => {
                let y = self.stack[b].clone();
                let mut v = take(&mut self.stack[a]);
                if let (Value::Bin(buf), Value::Bin(more)) = (&mut v, &y) {
                    Rc::make_mut(buf).extend_from_slice(more);
                }
                v
            }
            (x, y) => builtins::binary(op, x, y).or_else(|m| panic(span, m))?,
        };
        for r in [a, b] {
            if r >= temps {
                self.stack[r] = Value::Unit;
            }
        }
        self.stack[dst] = v;
        Ok(())
    }

    /// The same in an `unchecked`.
    #[inline(never)]
    pub(super) fn wrapping(&mut self, op: BinOp, base: usize, code: &Code, regs: [Reg; 3], span: Span) -> R<()> {
        let [dst, a, b] = regs.map(|r| base + r as usize);
        let (Some((t, x)), Some((_, y))) = (self.stack[a].num(), self.stack[b].num()) else {
            return self.operator(op, base, code, regs, span);
        };
        let v = builtins::wrapping(op, t, x, y).or_else(|m| panic(span, m))?;
        for r in [a, b] {
            if r >= base + code.slots as usize {
                self.stack[r] = Value::Unit;
            }
        }
        self.stack[dst] = v;
        Ok(())
    }

    /// Sets the variables of a pattern and says whether the value fits it.
    #[inline(never)]
    pub(super) fn matches(&mut self, base: usize, p: &Pat, v: &Value) -> bool {
        let mut bound = Vec::new();
        self.matches_with(base, p, v, &mut bound)
    }

    pub(super) fn matches_with(&mut self, base: usize, p: &Pat, v: &Value, bound: &mut Vec<u32>) -> bool {
        let mark = bound.len();
        let pool = &self.prog.pool;
        let ok = match p {
            Pat::Wild => true,
            Pat::Bind(slot) => {
                self.stack[base + *slot as usize] = v.clone();
                bound.push(*slot);
                true
            }
            Pat::Lit(i) => pool[*i as usize] == *v,
            Pat::Const(i) => self.consts[*i as usize] == *v,
            Pat::Regex(i) => matches!(&pool[*i as usize], Value::Regex(re) if re.is_match(builtins::text(v))),
            Pat::ConstRegex(i) => {
                matches!(&self.consts[*i as usize], Value::Regex(re) if re.is_match(builtins::text(v)))
            }
            Pat::Range(lo, hi, inclusive) => {
                let end = |i: u32| v.compare(&pool[i as usize]);
                lo.is_none_or(|i| end(i).is_some_and(|o| o.is_ge()))
                    && hi.is_none_or(|i| end(i).is_some_and(|o| o.is_lt() || *inclusive && o.is_eq()))
            }
            Pat::Or(alts) => alts.iter().any(|a| self.matches_with(base, a, v, bound)),
            Pat::Variant(i, parts) => match v {
                Value::Enum(_, j, payload) if *i == *j as u32 => match payload {
                    Some(vals) => parts
                        .iter()
                        .zip(vals.iter())
                        .all(|(p, v)| self.matches_with(base, p, v, bound)),
                    None => true,
                },
                _ => false,
            },
            Pat::Tuple(parts) => match v {
                Value::Tuple(vals) => parts
                    .iter()
                    .zip(vals.iter())
                    .all(|(p, v)| self.matches_with(base, p, v, bound)),
                _ => unreachable!("checked: this is a tuple"),
            },
        };
        if !ok {
            for slot in bound.drain(mark..) {
                self.stack[base + slot as usize] = Value::Unit;
            }
        }
        ok
    }

    // ---- places ----

    /// What is at a place, to be changed.
    pub(super) fn place(&mut self, base: usize, path: &Path) -> R<&mut Value> {
        self.walk(base, path.root, &path.steps)
    }

    pub(super) fn walk(&mut self, base: usize, root: Reg, steps: &[Step]) -> R<&mut Value> {
        let prog = self.prog;
        let (vars, rest) = self.stack[base..].split_at_mut(root as usize + 1);
        // An index is in another register than the root, before or after it.
        let (root, vars) = vars.split_last_mut().expect("the root is in it");
        let mut v = root;
        for s in steps {
            v = match (s, v) {
                (Step::Field(i), Value::Struct(_, f) | Value::Tuple(f)) => &mut unique(f)[*i as usize],
                (Step::Index(r, span), v) => {
                    let r = *r as usize;
                    let i = if r < vars.len() {
                        &vars[r]
                    } else {
                        &rest[r - vars.len() - 1]
                    };
                    match v {
                        Value::Arr(a) => {
                            let i = index(i, a.len(), *span)?;
                            &mut unique(a)[i]
                        }
                        Value::Queue(q) => {
                            let i = index(i, q.len(), *span)?;
                            &mut Rc::make_mut(q)[i]
                        }
                        Value::Map(m) => match Rc::make_mut(m).get_mut(i) {
                            Some(v) => v,
                            None => return no_key(prog, i, *span),
                        },
                        _ => unreachable!("checked: only arr, map and queues are indexed"),
                    }
                }
                _ => unreachable!("checked: the step fits the value"),
            };
        }
        Ok(v)
    }

    #[inline(never)]
    pub(super) fn assign(&mut self, base: usize, path: &Path, v: Value) -> R<()> {
        // Assigning to a new map key adds it, so the last step is not a lookup.
        if let Some((Step::Index(r, span), steps)) = path.steps.split_last() {
            let k = self.stack[base + *r as usize].clone();
            match self.walk(base, path.root, steps)? {
                Value::Map(m) => insert(m, k, v, *span)?,
                Value::Arr(a) => {
                    let i = index(&k, a.len(), *span)?;
                    unique(a)[i] = v;
                }
                Value::Queue(q) => {
                    let i = index(&k, q.len(), *span)?;
                    Rc::make_mut(q)[i] = v;
                }
                _ => unreachable!("checked: only arr, map and queues are indexed"),
            }
        } else {
            *self.place(base, path)? = v;
        }
        Ok(())
    }

    // ---- calls ----

    /// The `seq` for a call of a function that uses `yield`, whose arguments are at `new`.
    pub(super) fn seq(&mut self, func: u32, new: usize) -> Value {
        let slots = self.module.fns[func as usize].slots as usize;
        let args = self.stack[new..new + slots].iter_mut().map(take).collect();
        Value::Seq(share(Seq::Call { func, args }))
    }

    /// The function that implements a method of a trait for this value.
    #[inline(always)]
    pub(super) fn implementation(&mut self, trait_: u32, method: u32, head: Head) -> u32 {
        let n = match head {
            Head::Adt(id) => id as usize + 16,
            Head::Int(t) => t as usize,
            _ => 10,
        };
        let place = (n + 31 * trait_ as usize) % IMPLS;
        let fns = match self.impls[place] {
            Some((t, h, fns)) if t == trait_ && h == head => fns,
            _ => {
                let fns = self.prog.impls[&(trait_, head)].as_slice();
                self.impls[place] = Some((trait_, head, fns));
                fns
            }
        };
        fns[method as usize]
    }

    /// What some functions do when they return.
    #[inline(never)]
    pub(super) fn unlink(&mut self, f: &Frame) {
        match &f.link {
            Link::None | Link::Own => {}
            Link::Closure(c) => {
                for (r, home) in &c.refs {
                    self.stack[*home] = take(&mut self.stack[f.base + *r as usize]);
                }
            }
            Link::Seq(_) => {
                // The loop goes on after its `Next`, as it does when there are no more items.
                let caller = self.frames.last().expect("a loop takes the items");
                if let Op::Next { at, .. } = caller.code.ops[caller.pc - 1] {
                    self.stack[caller.base + at as usize] = Value::Unit;
                }
            }
        }
    }

    // ---- loops ----

    /// The state of a loop over this value.
    pub(super) fn iterate(&self, mut v: Value) -> Value {
        loop {
            if let Some((lo, hi, inclusive)) = v.as_range() {
                return Value::Iter(share(RefCell::new(Range::new(lo, hi, inclusive).into())));
            }
            let Value::Seq(s) = &v else {
                return v;
            };
            let it = match &***s {
                Seq::Items(items) => {
                    v = items.clone();
                    continue;
                }
                Seq::Graphemes(s) => Iter::Graphemes(s.clone(), 0),
                Seq::Range(r) => (*r).into(),
                Seq::Call { func, args } => {
                    let mut regs = Vec::with_capacity(self.module.fns[*func as usize].regs);
                    regs.extend_from_slice(args);
                    regs.resize_with(regs.capacity(), Value::default);
                    Iter::Call {
                        func: *func,
                        at: 0,
                        regs,
                    }
                }
            };
            return Value::Iter(share(RefCell::new(it)));
        }
    }

    /// The next item of a `seq` that no function makes.
    pub(super) fn advance(&self, it: &mut Iter, span: Span) -> R<Option<Value>> {
        Ok(match it {
            Iter::Graphemes(s, at) => builtins::text(s)[*at..].graphemes(true).next().map(|g| {
                *at += g.len();
                Value::str(g)
            }),
            Iter::Range(r, state) => match *state {
                Some((i, last)) => {
                    *state = (i != last).then(|| (r.next(i), last));
                    Some(r.item(i))
                }
                None if r.open => {
                    let name = r.ty.map_or("char", IntTy::name);
                    let last = self.show(&r.item(r.hi));
                    return panic(span, format!("this range has no end, but `{name}` stops at {last}"));
                }
                None => None,
            },
            Iter::Call { .. } => unreachable!("`Next` runs the function"),
        })
    }

    // ---- outlined cold / heavy operations ----

    #[inline(never)]
    pub(super) fn format_op(
        &mut self,
        base: usize,
        code: &Code,
        dst: Reg,
        args: Reg,
        format: u32,
        span: Span,
    ) -> R<()> {
        let mut s = take(&mut self.text);
        s.clear();
        let mut r = args;
        for p in &code.formats[format as usize] {
            match p {
                Piece::Lit(l) => s.push_str(l),
                Piece::Value => {
                    self.stack[base + r as usize].show(self.prog, true, &mut s);
                    if r >= code.slots && !self.stack[base + r as usize].is_plain() {
                        self.stack[base + r as usize] = Value::Unit;
                    }
                    r += 1;
                }
            }
        }
        builtins::check_depth(span)?;
        let v = if s.len() > crate::value::Short::MAX && s.capacity() <= s.len().saturating_mul(2) + 64 {
            // Move the buffer directly into `Value::Str` instead of copying it.
            Value::str(s)
        } else {
            let v = Value::str(s.as_str());
            if s.capacity() <= 1 << 16 {
                self.text = s;
            }
            v
        };
        self.stack[base + dst as usize] = v;
        Ok(())
    }

    #[inline(never)]
    pub(super) fn map_op(&mut self, base: usize, dst: Reg, args: Reg, count: Reg, span: Span) -> R<()> {
        let mut m = OrdMap::default();
        let start = base + args as usize;
        for pair in self.stack[start..start + count as usize].chunks_exact_mut(2) {
            m.insert(take(&mut pair[0]), take(&mut pair[1]));
        }
        builtins::check_depth(span)?;
        self.stack[base + dst as usize] = Value::Map(share(m));
        Ok(())
    }

    #[inline(never)]
    pub(super) fn closure_op(&self, base: usize, c: &Closure) -> Value {
        let v = FnVal {
            func: c.func,
            captures: c
                .copies
                .iter()
                .map(|(from, to)| (*to, self.stack[base + *from as usize].clone()))
                .collect(),
            refs: c.refs.iter().map(|(from, to)| (*to, base + *from as usize)).collect(),
        };
        Value::Fn(share(v))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn overlap_op(&self, base: usize, refs: &[(Path, bool)], span: Span) -> R<()> {
        for (n, (a, m1)) in refs.iter().enumerate() {
            for (b, m2) in &refs[..n] {
                let same = |(x, y): (&Step, &Step)| match (x, y) {
                    (Step::Field(x), Step::Field(y)) => x == y,
                    (Step::Index(x, _), Step::Index(y, _)) => {
                        self.stack[base + *x as usize] == self.stack[base + *y as usize]
                    }
                    _ => false,
                };
                if (*m1 || *m2) && a.root == b.root && a.steps.iter().zip(&b.steps).all(same) {
                    return panic(span, "this call takes two references to the same value");
                }
            }
        }
        builtins::check_depth(span)
    }

    #[inline(never)]
    pub(super) fn change_op(&mut self, base: usize, code: &Code, dst: Reg, change: u32, span: Span) -> R<()> {
        let c = &code.changes[change as usize];
        if let Builtin::Sort | Builtin::SortByKeys = c.builtin {
            let sorted = self.sort_own(base, c, span)?;
            if sorted {
                for r in c.args..c.args + c.count {
                    let slot = &mut self.stack[base + r as usize];
                    if !slot.is_plain() {
                        *slot = Value::Unit;
                    }
                }
                self.stack[base + dst as usize] = Value::Unit;
                return Ok(());
            }
        }
        let mut count = c.count as usize;
        let mut args = [const { Value::Unit }; 2];
        if let Builtin::HeapPush = c.builtin {
            args[1] = self.heap_key(base + c.args as usize, span)?;
            count = 2;
        }
        for (slot, arg) in (base + c.args as usize..).zip(&mut args[..c.count as usize]) {
            *arg = take(&mut self.stack[slot]);
        }
        let prog = self.prog;
        let recv = self.place(base, &c.path)?;
        let v = builtins::change(prog, c.builtin, recv, &mut args[..count], span)?;
        self.stack[base + dst as usize] = v;
        Ok(())
    }

    #[inline(never)]
    pub(super) fn next_slow(
        &mut self,
        base: usize,
        at: Reg,
        key: Reg,
        i: usize,
        span: Span,
    ) -> R<Option<(Value, usize)>> {
        let over = &self.stack[base + at as usize];
        Ok(match over {
            Value::Map(m) => {
                let found = m.entry_from(i).map(|(i, k, v)| (k.clone(), v.clone(), i + 1));
                found.map(|(k, v, next_i)| {
                    if key != NO_REG {
                        self.stack[base + key as usize] = k;
                    }
                    (v, next_i)
                })
            }
            Value::Queue(q) => q.get(i).map(|v| (v.clone(), i + 1)),
            s @ (Value::Short(_) | Value::Str(_)) => {
                let bytes = builtins::text(s).as_bytes();
                if i < bytes.len() {
                    let b = bytes[i];
                    if b < 0x80 {
                        Some((Value::Char(b as char), i + 1))
                    } else {
                        builtins::text(s)[i..]
                            .chars()
                            .next()
                            .map(|c| (Value::Char(c), i + c.len_utf8()))
                    }
                } else {
                    None
                }
            }
            Value::Iter(it) => self.advance(&mut it.borrow_mut(), span)?.map(|v| (v, 0)),
            _ => unreachable!("checked: this can be looped over"),
        })
    }

    #[cold]
    #[inline(never)]
    pub(super) fn fail_op(&self, why: Why, base: usize, a: Reg, b: Reg, msg: Reg, span: Span) -> Fail {
        let notes = match why {
            Why::Plain => vec![],
            Why::Compare => vec![
                format!("left:  {}", self.show(&self.stack[base + a as usize])),
                format!("right: {}", self.show(&self.stack[base + b as usize])),
            ],
            Why::Is => vec![format!("found: {}", self.show(&self.stack[base + a as usize]))],
            Why::Panics => match &self.stack[base + a as usize] {
                Value::Arr(notes) => notes.iter().map(|n| builtins::text(n).to_string()).collect(),
                _ => unreachable!("`Catch` leaves notes"),
            },
        };
        let msg = match msg {
            NO_REG => "assertion failed".into(),
            r => format!("assertion failed: {}", builtins::text(&self.stack[base + r as usize])),
        };
        let mut p = Panic::new(span, msg);
        p.notes = notes;
        Box::new(p)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn catch_op(&mut self, base: usize, code: &Code, dst: Reg, keeps: bool, to: u32) {
        let text = take(&mut self.stack[base + dst as usize + 1]);
        let stack = (!keeps).then(|| self.stack[..base + code.regs].to_vec());
        self.handle(Handles::Catch { stack, dst, text }, to);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn end_catch_op(&mut self, base: usize, dst: Reg, src: Reg) {
        self.handlers.pop();
        let note = match take(&mut self.stack[base + src as usize]) {
            Value::Unit => "it did not stop with an error".into(),
            v => format!("it did not stop with an error, and gave {}", self.show(&v)),
        };
        self.stack[base + dst as usize] = Value::Bool(false);
        self.stack[base + dst as usize + 1] = Value::arr(vec![Value::str(note)]);
    }
}

#[cold]
#[inline(never)]
pub(super) fn update_slow(op: BinOp, wraps: bool, v: &mut Value, by: &Value, span: Span) -> R<()> {
    if matches!(op, BinOp::Shl | BinOp::Shr) {
        *v = builtins::binary(op, v, by).or_else(|m| panic(span, m))?;
    } else if wraps && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow) {
        *v = match (v.num(), by.num()) {
            (Some((t, x)), Some((_, y))) => builtins::wrapping(op, t, x, y),
            _ => builtins::binary(op, v, by),
        }
        .or_else(|m| panic(span, m))?;
    } else {
        *v = builtins::binary(op, v, by).or_else(|m| panic(span, m))?;
    }
    Ok(())
}

#[cold]
#[inline(never)]
pub(super) fn range_start_slow(lo: &Value, hi: &Value, inclusive: bool) -> Option<(Value, Value)> {
    let r = Range::new(lo, Some(hi), inclusive);
    r.last().map(|last| (r.item(r.lo), r.item(last)))
}

#[cold]
#[inline(never)]
pub(super) fn range_next_slow(cur: &Value, last: &Value) -> Option<Value> {
    if cur == last {
        return None;
    }
    let r = Range::new(cur, Some(last), true);
    Some(r.item(r.next(r.lo)))
}

/// Where to go on after an error of math, if it is an overflow in a `checked`. `next` is the
/// operation after the math.
#[cold]
#[inline(never)]
pub(super) fn after_overflow(error: Fail, next: &Op) -> R<u32> {
    match next {
        Op::OnOverflow { to } if error.msg != builtins::BY_ZERO && error.msg != builtins::NEG_EXP => Ok(*to),
        _ => Err(error),
    }
}

/// `a op n`, where the usual case has failed or is not this one.
#[cold]
#[inline(never)]
pub(super) fn with_int(op: BinOp, a: &Value, n: i32, span: Span) -> R<Value> {
    debug_assert!(
        matches!(a, Value::Int(_) | Value::Dur(_)),
        "only `int` and `dur` have small literals"
    );
    builtins::binary(op, a, &Value::Int(n as i64)).or_else(|m| panic(span, m))
}

/// The items of an arr or the parts of a value, to be changed. They are copied first if
/// others share them.
#[inline(always)]
pub(super) fn unique(v: &mut Shared<Vec<Value>>) -> &mut Vec<Value> {
    &mut *Rc::make_mut(v)
}

/// Gives an item back that a loop had taken.
#[inline(always)]
pub(super) fn put_item(over: &mut Value, n: usize, item: Value) {
    match over {
        Value::Arr(a) => unique(a)[n] = item,
        Value::Map(m) => *entry(m, n).expect("the item came from here") = item,
        _ => unreachable!("checked: this can be looped over"),
    }
}

/// Sets the value of a key.
#[inline(always)]
pub(super) fn insert(m: &mut Shared<OrdMap>, k: Value, v: Value, span: Span) -> R<()> {
    Rc::make_mut(m).insert(k, v);
    builtins::check_depth(span)
}

pub(super) fn entry(m: &mut Shared<OrdMap>, i: usize) -> Option<&mut Value> {
    Rc::make_mut(m).entry_mut(i)?.as_mut().map(|(_, v)| v)
}

/// The item of an arr or a map.
#[inline(always)]
pub(super) fn item<'v>(prog: &Program, v: &'v Value, i: &Value, span: Span) -> R<&'v Value> {
    match (v, i) {
        (Value::Arr(a), i) => {
            // A negative number becomes a large one, and is out of range too.
            if let Value::Int(n) = i
                && let Some(v) = a.get(*n as usize)
            {
                return Ok(v);
            }
            Ok(&a[index(i, a.len(), span)?])
        }
        (Value::Map(m), k) => match m.get(k) {
            Some(v) => Ok(v),
            None => no_key(prog, k, span),
        },
        (Value::Queue(q), i) => Ok(&q[index(i, q.len(), span)?]),
        _ => unreachable!("checked: only arr, map and queues are indexed"),
    }
}

#[cold]
pub(super) fn no_key<T>(prog: &Program, k: &Value, span: Span) -> R<T> {
    // The search may have stopped early.
    builtins::check_depth(span)?;
    panic(span, format!("the map has no key {}", shown(prog, k)))
}

/// Checks an index against a length.
#[inline]
pub fn index(i: &Value, len: usize, span: Span) -> R<usize> {
    let Value::Int(n) = i else {
        unreachable!("checked: an index is an int");
    };
    match usize::try_from(*n) {
        Ok(at) if at < len => Ok(at),
        _ => panic(span, format!("index {n} is out of range for length {len}")),
    }
}

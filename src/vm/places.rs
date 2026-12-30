use super::*;

impl<'m> Vm<'m> {
    // ---- operators and patterns ----

    /// Operators on other values than the usual ones. `regs` are the result and the operands.
    #[inline(never)]
    pub(super) fn operator(&mut self, op: BinOp, base: usize, code: &Code, regs: [Reg; 3], span: Span) -> R<()> {
        let [dst, a, b] = regs.map(|r| base + r as usize);
        let temps = base + code.slots as usize;
        let v = match (&self.stack[a], &self.stack[b]) {
            // Text that nobody else needs grows in place.
            (Value::Short(_) | Value::Str(_), y) if a == dst || a >= temps => {
                let y = y.clone();
                let mut v = take(&mut self.stack[a]);
                v.append(builtins::text(&y));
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
    pub(super) fn slot(&mut self, base: usize, path: &Path) -> R<Slot<'_>> {
        self.walk(base, path.root, &path.steps)
    }

    /// The same where it cannot be an item of an `arr<u8>`.
    pub(super) fn place(&mut self, base: usize, path: &Path) -> R<&mut Value> {
        Ok(self.slot(base, path)?.value())
    }

    pub(super) fn walk(&mut self, base: usize, root: Reg, steps: &[Step]) -> R<Slot<'_>> {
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
                        // A `u8` has no parts, so this is the last step.
                        Value::Bytes(a) => {
                            let i = index(i, a.len(), *span)?;
                            return Ok(Slot::Byte(&mut Rc::make_mut(a)[i]));
                        }
                        Value::Map(m) => match Rc::make_mut(m).get_mut(i) {
                            Some(v) => v,
                            None => return no_key(prog, i, *span),
                        },
                        _ => unreachable!("checked: only arr and map are indexed"),
                    }
                }
                _ => unreachable!("checked: the step fits the value"),
            };
        }
        Ok(Slot::Value(v))
    }

    #[inline(never)]
    pub(super) fn assign(&mut self, base: usize, path: &Path, v: Value) -> R<()> {
        // Assigning to a new map key adds it, so the last step is not a lookup.
        if let Some((Step::Index(r, span), steps)) = path.steps.split_last() {
            let k = self.stack[base + *r as usize].clone();
            match self.walk(base, path.root, steps)?.value() {
                Value::Map(m) => insert(m, k, v, *span)?,
                Value::Arr(a) => {
                    let i = index(&k, a.len(), *span)?;
                    unique(a)[i] = v;
                }
                Value::Bytes(a) => {
                    let i = index(&k, a.len(), *span)?;
                    set_byte(a, i, v);
                }
                _ => unreachable!("checked: only arr and map are indexed"),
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
    let t = match a {
        Value::Int(t, _) => *t,
        Value::Dur(_) => IntTy::I64,
        _ => unreachable!("only integers of up to 64 bits and dur have small literals"),
    };
    builtins::binary(op, a, &Value::Int(t, n as i64)).or_else(|m| panic(span, m))
}

/// A place that can be changed.
pub(super) enum Slot<'v> {
    Value(&'v mut Value),
    /// An item of an `arr<u8>`.
    Byte(&'v mut u8),
}

impl<'v> Slot<'v> {
    pub(super) fn value(self) -> &'v mut Value {
        match self {
            Slot::Value(v) => v,
            Slot::Byte(_) => unreachable!("checked: this is no u8"),
        }
    }
}

/// The items of an arr or the parts of a value, to be changed. They are copied first if
/// others share them.
#[inline(always)]
pub(super) fn unique(v: &mut Shared<Vec<Value>>) -> &mut Vec<Value> {
    &mut *Rc::make_mut(v)
}

// These two are not part of the main loop, as that is slower with more in it.

/// `op=` for an item of an `arr<u8>`.
#[inline(never)]
pub(super) fn update_byte(op: BinOp, wraps: bool, b: &mut u8, by: &Value) -> Result<(), String> {
    let v = match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow if wraps => {
            builtins::wrapping(op, IntTy::U8, *b as i128, by.as_byte() as i128)?
        }
        _ => builtins::binary(op, byte_item(*b), by)?,
    };
    *b = v.as_byte();
    Ok(())
}

#[inline(never)]
pub(super) fn set_byte(a: &mut Rc<Vec<u8>>, i: usize, v: Value) {
    Rc::make_mut(a)[i] = v.as_byte();
}

/// Gives an item back that a loop had taken.
#[inline(always)]
pub(super) fn put_item(over: &mut Value, n: usize, item: Value) {
    match over {
        Value::Arr(a) => unique(a)[n] = item,
        Value::Bytes(a) => {
            // After an error, it can be with a function that has not given it back.
            if let Value::Int(_, b) = item {
                Rc::make_mut(a)[n] = b as u8;
            }
        }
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
            if let Value::Int(_, n) = i
                && let Some(v) = a.get(*n as usize)
            {
                return Ok(v);
            }
            Ok(&a[index(i, a.len(), span)?])
        }
        (Value::Bytes(a), i) => Ok(byte_item(a[index(i, a.len(), span)?])),
        (Value::Map(m), k) => match m.get(k) {
            Some(v) => Ok(v),
            None => no_key(prog, k, span),
        },
        _ => unreachable!("checked: only arr and map are indexed"),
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
    if let Value::Int(_, n) = i
        && (*n as usize) < len
    {
        return Ok(*n as usize);
    }
    let (t, v) = i.num().expect("checked: an index is an integer");
    let (neg, mag) = t.parts(v);
    if neg || mag >= len as u128 {
        let sign = if neg { "-" } else { "" };
        return panic(span, format!("index {sign}{mag} is out of range for length {len}"));
    }
    Ok(mag as usize)
}

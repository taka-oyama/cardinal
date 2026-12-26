//! Runtime values.
//!
//! `str`, `arr`, `map` and structs share storage through reference counts and
//! copy it only when a shared one is changed.

use crate::ir::Program;
use crate::types::{Head, IntTy, SEQ};
use crate::uuid;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Unit,
    Bool(bool),
    /// An integer of up to 64 bits. A `u64` is stored as the `i64` with the same bits.
    Int(IntTy, i64),
    F32(f32),
    F64(f64),
    Char(char),
    // The values up to here are plain, see `is_plain`.
    /// An `i128` or `u128`, which is stored as the `i128` with the same bits. It is kept
    /// elsewhere, as most programs have few of them and every value would need the space.
    Wide(IntTy, Rc<i128>),
    Str(Rc<String>),
    Uuid(Rc<u128>),
    Arr(Rc<Vec<Value>>),
    Tuple(Rc<Vec<Value>>),
    Map(Rc<OrdMap>),
    Struct(u32, Rc<Vec<Value>>),
    Enum(u32, u16, Option<Rc<Vec<Value>>>),
    Seq(Rc<Seq>),
    Fn(Rc<FnVal>),
    /// The state of a loop over a `seq`. Programs never see it.
    Iter(Rc<RefCell<Iter>>),
}

// Everything a program works with is moved around as this, so its size matters.
const _: () = assert!(size_of::<Value>() == 16);

#[derive(Debug)]
pub struct FnVal {
    pub func: u32,
    /// Copied variables and the registers they go in.
    pub captures: Vec<(u16, Value)>,
    /// Variables it changes: the registers they go in, and where on the stack they are.
    pub refs: Vec<(u16, usize)>,
}

/// What a `seq` gives when it is looped over. Every loop starts it afresh.
#[derive(Debug)]
pub enum Seq {
    /// A call of a function that uses `yield`, with its variables filled in.
    Call {
        func: u32,
        args: Vec<Value>,
    },
    /// The items of an arr or a str.
    Items(Value),
    /// The letters of a str as a reader sees them.
    Graphemes(Rc<String>),
    Range(Range),
}

/// How far a loop over a `seq` has got.
#[derive(Debug)]
pub enum Iter {
    /// A function that uses `yield`, between two items: where it goes on, and its registers.
    Call { func: u32, at: usize, regs: Vec<Value> },
    /// A text and how many of its bytes are done.
    Graphemes(Rc<String>, usize),
    /// The next number and the last one, if there is another one.
    Range(Range, Option<(i128, i128)>),
}

#[derive(Clone, Copy, Debug)]
pub struct Range {
    /// `None` for a range of `char`.
    pub ty: Option<IntTy>,
    pub lo: i128,
    /// The largest number of the type if the range is `open`.
    pub hi: i128,
    pub inclusive: bool,
    /// Written without an end, as in `0...`.
    pub open: bool,
}

impl Range {
    pub fn item(&self, i: i128) -> Value {
        match self.ty {
            Some(t) => Value::int(t, i),
            None => Value::Char(char::from_u32(i as u32).expect("the range has only valid characters")),
        }
    }

    pub fn next(&self, i: i128) -> i128 {
        // The numbers between these two are not characters.
        if self.ty.is_none() && i == 0xd7ff {
            0xe000
        } else {
            i.wrapping_add(1)
        }
    }

    /// Whether `i`, which is not below the start, is in the range.
    pub fn holds(&self, i: i128) -> bool {
        let less = if self.ty == Some(IntTy::U128) {
            (i as u128) < self.hi as u128
        } else {
            i < self.hi
        };
        less || self.inclusive && i == self.hi
    }

    /// The last item, if there is one.
    pub fn last(&self) -> Option<i128> {
        self.holds(self.lo).then_some(match self.hi {
            hi if self.inclusive => hi,
            0xe000 if self.ty.is_none() => 0xd7ff,
            hi => hi.wrapping_sub(1),
        })
    }
}

impl Value {
    /// Whether the value is all there is to it, so that copying or dropping it takes nothing more.
    #[inline(always)]
    pub fn is_plain(&self) -> bool {
        use Value::*;
        matches!(self, Unit | Bool(_) | Int(..) | F32(_) | F64(_) | Char(_))
    }

    pub fn str(s: impl Into<String>) -> Value {
        Value::Str(Rc::new(s.into()))
    }

    /// An integer, given as `num` gives it.
    #[inline]
    pub fn int(t: IntTy, v: i128) -> Value {
        if t.bits() == 128 {
            Value::Wide(t, Rc::new(v))
        } else {
            Value::Int(t, v as i64)
        }
    }

    /// The type and value of an integer. Only a `u128` may not fit, and gives the same bits.
    #[inline]
    pub fn num(&self) -> Option<(IntTy, i128)> {
        match self {
            Value::Int(IntTy::U64, v) => Some((IntTy::U64, *v as u64 as i128)),
            Value::Int(t, v) => Some((*t, *v as i128)),
            Value::Wide(t, v) => Some((*t, **v)),
            _ => None,
        }
    }

    pub fn arr(v: Vec<Value>) -> Value {
        Value::Arr(Rc::new(v))
    }

    pub fn head(&self) -> Option<Head> {
        Some(match self {
            Value::Unit | Value::Tuple(_) | Value::Fn(_) | Value::Iter(_) => return None,
            Value::Bool(_) => Head::Bool,
            Value::Char(_) => Head::Char,
            Value::Int(t, _) | Value::Wide(t, _) => Head::Int(*t),
            Value::F32(_) => Head::F32,
            Value::F64(_) => Head::F64,
            Value::Str(_) => Head::Str,
            Value::Uuid(_) => Head::Uuid,
            Value::Arr(_) => Head::Arr,
            Value::Map(_) => Head::Map,
            Value::Struct(id, _) | Value::Enum(id, ..) => Head::Adt(*id),
            Value::Seq(_) => Head::Adt(SEQ),
        })
    }

    pub fn compare(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Int(IntTy::U64, a), Value::Int(_, b)) => Some((*a as u64).cmp(&(*b as u64))),
            (Value::Wide(IntTy::U128, a), Value::Wide(_, b)) => Some((**a as u128).cmp(&(**b as u128))),
            (Value::Wide(_, a), Value::Wide(_, b)) => Some(a.cmp(b)),
            (Value::Int(_, a), Value::Int(_, b)) => Some(a.cmp(b)),
            (Value::F32(a), Value::F32(b)) => a.partial_cmp(b),
            (Value::F64(a), Value::F64(b)) => a.partial_cmp(b),
            (Value::Str(a), Value::Str(b)) => Some(a.cmp(b)),
            (Value::Uuid(a), Value::Uuid(b)) => Some(a.cmp(b)),
            (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
            (Value::Char(a), Value::Char(b)) => Some(a.cmp(b)),
            (Value::Arr(a), Value::Arr(b)) | (Value::Tuple(a), Value::Tuple(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    match x.compare(y)? {
                        Ordering::Equal => {}
                        o => return Some(o),
                    }
                }
                Some(a.len().cmp(&b.len()))
            }
            _ => unreachable!("checked: values are ordered"),
        }
    }

    /// Whether an `impl` of `Sortable` decides the order of this value, or of something in it.
    pub fn has_own_order(&self) -> bool {
        match self {
            Value::Struct(..) | Value::Enum(..) | Value::Map(_) | Value::Seq(_) => true,
            Value::Arr(a) | Value::Tuple(a) => a.iter().any(Value::has_own_order),
            _ => false,
        }
    }

    /// A total order for sorting. NaN sorts last.
    pub fn sort_order(&self, other: &Value) -> Ordering {
        match (self, other) {
            (Value::F32(a), Value::F32(b)) => a.partial_cmp(b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan())),
            (Value::F64(a), Value::F64(b)) => a.partial_cmp(b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan())),
            (Value::Arr(a), Value::Arr(b)) | (Value::Tuple(a), Value::Tuple(b)) => a
                .iter()
                .zip(b.iter())
                .map(|(x, y)| x.sort_order(y))
                .find(|o| o.is_ne())
                .unwrap_or_else(|| a.len().cmp(&b.len())),
            _ => self.compare(other).unwrap_or(Ordering::Equal),
        }
    }

    /// Writes the value as `print` shows it. Text inside another value is quoted.
    pub fn show(&self, prog: &Program, top: bool, out: &mut String) {
        let list = |items: &[Value], out: &mut String| {
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                v.show(prog, false, out);
            }
        };
        match self {
            Value::Unit => out.push_str("nothing"),
            Value::Bool(b) => write!(out, "{b}").unwrap(),
            Value::Int(IntTy::U64, v) => write!(out, "{}", *v as u64).unwrap(),
            Value::Wide(IntTy::U128, v) => write!(out, "{}", **v as u128).unwrap(),
            Value::Wide(_, v) => write!(out, "{v}").unwrap(),
            Value::Int(_, v) => show_int(*v, out),
            Value::F32(f) => write!(out, "{f:?}").unwrap(),
            Value::F64(f) => write!(out, "{f:?}").unwrap(),
            Value::Char(c) if top => out.push(*c),
            Value::Char(c) => write!(out, "{c:?}").unwrap(),
            Value::Str(s) if top => out.push_str(s),
            Value::Str(s) => write!(out, "{s:?}").unwrap(),
            Value::Uuid(u) => out.push_str(&uuid::show(**u)),
            Value::Arr(items) => {
                out.push('[');
                list(items, out);
                out.push(']');
            }
            Value::Tuple(parts) => {
                out.push('(');
                list(parts, out);
                out.push(')');
            }
            Value::Map(m) if m.len() == 0 => out.push_str("[:]"),
            Value::Map(m) => {
                out.push('[');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    k.show(prog, false, out);
                    out.push_str(": ");
                    v.show(prog, false, out);
                }
                out.push(']');
            }
            Value::Struct(id, fields) => {
                let info = &prog.adts[*id as usize];
                write!(out, "{} {{", info.name).unwrap();
                for (i, (name, v)) in info.names.iter().zip(fields.iter()).enumerate() {
                    write!(out, "{}{name}: ", if i > 0 { ", " } else { " " }).unwrap();
                    v.show(prog, false, out);
                }
                out.push_str(if fields.is_empty() { "}" } else { " }" });
            }
            Value::Seq(s) => match &**s {
                Seq::Range(r) => {
                    r.item(r.lo).show(prog, false, out);
                    out.push_str(if r.inclusive { "..." } else { "..<" });
                    if !r.open {
                        r.item(r.hi).show(prog, false, out);
                    }
                }
                // The items may be endless, so they are not shown.
                _ => out.push_str("seq(..)"),
            },
            Value::Fn(_) => out.push_str("fn(..)"),
            Value::Iter(_) => unreachable!("only loops have these"),
            Value::Enum(id, variant, payload) => {
                out.push_str(&prog.adts[*id as usize].names[*variant as usize]);
                if let Some(p) = payload {
                    out.push('(');
                    list(p, out);
                    out.push(')');
                }
            }
        }
    }
}

/// Like `write!`, but several times as fast.
fn show_int(v: i64, out: &mut String) {
    // The longest number is -9223372036854775808.
    let mut digits = [0; 20];
    let mut at = digits.len();
    let mut rest = v.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if v < 0 {
        at -= 1;
        digits[at] = b'-';
    }
    out.push_str(str::from_utf8(&digits[at..]).expect("digits are text"));
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Unit, Value::Unit) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Char(a), Value::Char(b)) => a == b,
            (Value::Int(_, a), Value::Int(_, b)) => a == b,
            (Value::Wide(_, a), Value::Wide(_, b)) => a == b,
            (Value::F32(a), Value::F32(b)) => a == b,
            (Value::F64(a), Value::F64(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Uuid(a), Value::Uuid(b)) => a == b,
            (Value::Arr(a), Value::Arr(b)) | (Value::Tuple(a), Value::Tuple(b)) => a == b,
            (Value::Map(a), Value::Map(b)) => a.len() == b.len() && a.iter().all(|(k, v)| b.get(k) == Some(v)),
            (Value::Struct(_, a), Value::Struct(_, b)) => a == b,
            (Value::Enum(_, i, a), Value::Enum(_, j, b)) => i == j && a == b,
            _ => false,
        }
    }
}

// The checker keeps floats out of map keys, so equality on keys is reflexive.
impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, h: &mut H) {
        match self {
            Value::Unit => {}
            Value::Bool(b) => b.hash(h),
            Value::Char(c) => c.hash(h),
            Value::Int(_, v) => v.hash(h),
            Value::Wide(_, v) => v.hash(h),
            Value::Str(s) => s.hash(h),
            Value::Uuid(u) => u.hash(h),
            Value::Arr(v) | Value::Tuple(v) | Value::Struct(_, v) => v.hash(h),
            Value::Enum(_, i, v) => {
                i.hash(h);
                v.hash(h);
            }
            Value::F32(_) | Value::F64(_) | Value::Map(_) | Value::Seq(_) | Value::Fn(_) | Value::Iter(_) => {
                unreachable!("checked: this type is not a key")
            }
        }
    }
}

/// A hash map that keeps insertion order. A removed entry leaves a gap that is
/// closed once gaps outnumber entries, so removal takes constant time on average.
#[derive(Clone, Debug, Default)]
pub struct OrdMap {
    index: HashMap<Value, usize>,
    entries: Vec<Option<(Value, Value)>>,
}

impl OrdMap {
    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn get(&self, k: &Value) -> Option<&Value> {
        self.entries[*self.index.get(k)?].as_ref().map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, k: &Value) -> Option<&mut Value> {
        self.entries[*self.index.get(k)?].as_mut().map(|(_, v)| v)
    }

    pub fn insert(&mut self, k: Value, v: Value) {
        if let Some(slot) = self.get_mut(&k) {
            *slot = v;
        } else {
            self.index.insert(k.clone(), self.entries.len());
            self.entries.push(Some((k, v)));
        }
    }

    pub fn remove(&mut self, k: &Value) -> Option<Value> {
        let i = self.index.remove(k)?;
        let (_, v) = self.entries[i].take()?;
        if self.entries.len() > 2 * self.index.len() + 8 {
            self.entries.retain(Option::is_some);
            for (i, e) in self.entries.iter().enumerate() {
                let (k, _) = e.as_ref().expect("only entries are left");
                *self.index.get_mut(k).expect("every entry is indexed") = i;
            }
        }
        Some(v)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries.iter().flatten().map(|(k, v)| (k, v))
    }

    /// The first entry from a position on, with its position.
    pub fn entry_from(&self, i: usize) -> Option<(usize, &Value, &Value)> {
        let mut rest = self.entries.iter().enumerate().skip(i);
        rest.find_map(|(i, e)| e.as_ref().map(|(k, v)| (i, k, v)))
    }

    /// The entry at a position, which may be a gap.
    pub fn entry_mut(&mut self, i: usize) -> Option<&mut Option<(Value, Value)>> {
        self.entries.get_mut(i)
    }
}

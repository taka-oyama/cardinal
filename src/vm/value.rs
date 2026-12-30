//! Runtime values.
//!
//! `str`, `arr`, `map` and structs share storage through reference counts and
//! copy it only when a shared one is changed.

use crate::client::Session;
use crate::deep::{self, Holds, Shared, share};
use crate::hash::Keyed;
use crate::http;
use crate::ir::{Look, Program};
use crate::time;
use crate::types::{FIELD, Head, IntTy, ONCE, RANGE, SEQ, TASK, TYPE};
use crate::uri::{self, Uri};
use crate::uuid;
use crate::zone;
use aws_lc_rs::constant_time::verify_slices_are_equal;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::mem::{forget, replace, take};
use std::rc::Rc;

#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Unit,
    /// An omitted optional argument, so `nothing` can still be passed explicitly.
    Missing,
    Bool(bool),
    /// An integer of up to 64 bits. A `u64` is stored as the `i64` with the same bits.
    Int(IntTy, i64),
    F32(f32),
    F64(f64),
    Char(char),
    /// A `str` that is short enough to be kept in place.
    Short(Short),
    // The values up to here are plain, see `is_plain`.
    /// An `i128` or `u128`, which is stored as the `i128` with the same bits. It is kept
    /// elsewhere, as most programs have few of them and every value would need the space.
    Wide(IntTy, Rc<i128>),
    /// Any other `str`. A text is never both, so the two need not be compared.
    Str(Rc<String>),
    Uuid(Rc<u128>),
    Dur(Rc<i128>),
    Instant(Rc<i128>),
    /// The text of a `secret`, which `print` hides.
    Secret(Rc<String>),
    /// A compiled regular expression.
    Regex(Rc<crate::regex::Regex>),
    /// Any `arr` but an `arr<u8>` with items.
    Arr(Shared<Vec<Value>>),
    /// An `arr<u8>`. An empty one can also be an `Arr`, as nothing in `[]` tells the type.
    Bytes(Rc<Vec<u8>>),
    Tuple(Shared<Vec<Value>>),
    Map(Shared<OrdMap>),
    Struct(u32, Shared<Vec<Value>>),
    Enum(u32, u16, Option<Shared<Vec<Value>>>),
    Seq(Shared<Seq>),
    Fn(Shared<FnVal>),
    Task(Shared<RefCell<Task>>),
    /// A write-once cache slot (`Once<T>`).
    Once(Shared<RefCell<OnceCell>>),
    /// What an `http.Session` holds. Programs never see it.
    Session(Rc<Session>),
    /// The state of a loop over a `seq`. Programs never see it.
    Iter(Shared<RefCell<Iter>>),
}

// Everything a program works with is moved around as this, so its size matters.
const _: () = assert!(size_of::<Value>() == 16);

/// How `print` and JSON show every `secret`.
pub const HIDDEN: &str = "***";

/// The items that an `arr<u8>` can have, for those who want a reference to one.
const BYTES: &[Value; 256] = &{
    let mut all = [const { Value::Int(IntTy::U8, 0) }; 256];
    let mut i = 0;
    while i < all.len() {
        // `Value` cannot be dropped in a constant.
        forget(replace(&mut all[i], Value::Int(IntTy::U8, i as i64)));
        i += 1;
    }
    all
};

/// An item of an `arr<u8>`.
#[inline(always)]
pub fn byte_item(b: u8) -> &'static Value {
    &BYTES[b as usize]
}

/// A text of a few bytes. The ones after its end are zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Short {
    len: u8,
    bytes: [u8; Short::MAX],
}

impl Short {
    /// What fits in a `Value`, next to its tag and the length.
    const MAX: usize = 14;

    #[inline]
    fn new(s: &str) -> Option<Short> {
        let mut short = Short {
            len: 0,
            bytes: [0; Short::MAX],
        };
        short.append(s).then_some(short)
    }

    #[inline]
    fn text(&self) -> &str {
        // SAFETY: only `append` writes the bytes, and it adds whole texts.
        unsafe { str::from_utf8_unchecked(&self.bytes[..self.len as usize]) }
    }

    /// Adds the text if there is room for all of it.
    #[inline]
    fn append(&mut self, more: &str) -> bool {
        let start = self.len as usize;
        let Some(room) = self.bytes.get_mut(start..start + more.len()) else {
            return false;
        };
        room.copy_from_slice(more.as_bytes());
        self.len += more.len() as u8;
        true
    }
}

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
    Graphemes(Value),
    Range(Range),
}

/// What others can know of a task.
#[derive(Debug, Default)]
pub struct Task {
    /// Its number, as long as it has not ended.
    pub place: usize,
    pub cancelled: bool,
    /// Set once it has ended.
    pub result: Option<Value>,
    /// Those that wait for it.
    pub waiting: Vec<Waiter>,
}

/// A task that waits for something. It only does so as long as `turn` is its current one.
#[derive(Clone, Copy, Debug)]
pub struct Waiter {
    pub task: usize,
    pub turn: u64,
}

/// How far a loop over a `seq` has got.
#[derive(Debug)]
pub enum Iter {
    /// A function that uses `yield`, between two items: where it goes on, and its registers.
    Call { func: u32, at: usize, regs: Vec<Value> },
    /// A text and how many of its bytes are done.
    Graphemes(Value, usize),
    /// The next number and the last one, if there is another one.
    Range(Range, Option<(i128, i128)>),
}

impl From<Range> for Iter {
    fn from(r: Range) -> Iter {
        Iter::Range(r, r.last().map(|last| (r.lo, last)))
    }
}

impl Holds for FnVal {
    fn empty(&mut self, out: &mut Vec<Value>) {
        out.extend(self.captures.drain(..).map(|(_, v)| v));
    }
}

impl Holds for Seq {
    fn empty(&mut self, out: &mut Vec<Value>) {
        match self {
            Seq::Call { args, .. } => args.empty(out),
            Seq::Items(v) | Seq::Graphemes(v) => out.push(take(v)),
            Seq::Range(_) => {}
        }
    }
}

/// State of a `Once<T>` cache slot.
#[derive(Debug, Default)]
pub enum OnceCell {
    #[default]
    Empty,
    Running {
        owner: usize,
        waiting: Vec<Waiter>,
    },
    Ready(Value),
}

impl Holds for OnceCell {
    fn empty(&mut self, out: &mut Vec<Value>) {
        if let OnceCell::Ready(v) = take(self) {
            out.push(v);
        }
    }
}

impl Holds for Task {
    fn empty(&mut self, out: &mut Vec<Value>) {
        out.extend(self.result.take());
    }
}

impl Holds for Iter {
    fn empty(&mut self, out: &mut Vec<Value>) {
        match self {
            Iter::Call { regs, .. } => regs.empty(out),
            Iter::Graphemes(v, _) => out.push(take(v)),
            Iter::Range(..) => {}
        }
    }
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
    /// `None` for `hi` is an open end.
    pub fn new(lo: &Value, hi: Option<&Value>, inclusive: bool) -> Range {
        let end = |v: &Value| match v {
            Value::Char(c) => (None, *c as i128),
            v => v
                .num()
                .map(|(t, n)| (Some(t), n))
                .expect("checked: a range has integers or chars"),
        };
        let (ty, lo) = end(lo);
        Range {
            ty,
            lo,
            hi: hi.map_or(ty.map_or(char::MAX as i128, IntTy::max), |hi| end(hi).1),
            inclusive: inclusive || hi.is_none(),
            open: hi.is_none(),
        }
    }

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
    /// The start of a `range`, its end if it has one, and whether that belongs to it.
    pub fn as_range(&self) -> Option<(&Value, Option<&Value>, bool)> {
        let Value::Struct(RANGE, parts) = self else {
            return None;
        };
        let [start, Value::Enum(_, _, end), Value::Bool(inclusive)] = &parts[..] else {
            unreachable!("these are its fields")
        };
        Some((start, end.as_ref().map(|end| &end[0]), *inclusive))
    }

    /// Whether the value is all there is to it, so that copying or dropping it takes nothing more.
    #[inline(always)]
    pub fn is_plain(&self) -> bool {
        use Value::*;
        matches!(
            self,
            Unit | Missing | Bool(_) | Int(..) | F32(_) | F64(_) | Char(_) | Short(_)
        )
    }

    #[inline]
    pub fn str(s: impl AsRef<str> + Into<String>) -> Value {
        match Short::new(s.as_ref()) {
            Some(short) => Value::Short(short),
            None => Value::Str(Rc::new(s.into())),
        }
    }

    /// The text of a `str`.
    #[inline]
    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Short(s) => Some(s.text()),
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Adds text at the end of a `str`.
    pub fn append(&mut self, more: &str) {
        match self {
            Value::Str(s) => Rc::make_mut(s).push_str(more),
            Value::Short(s) => {
                if !s.append(more) {
                    // It may well go on growing.
                    let mut long = String::with_capacity(2 * (s.text().len() + more.len()));
                    long.push_str(s.text());
                    long.push_str(more);
                    *self = Value::Str(Rc::new(long));
                }
            }
            _ => unreachable!("checked: this is a str"),
        }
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
        // All items have one type.
        match v.first() {
            Some(Value::Int(IntTy::U8, _)) => Value::bytes(v.iter().map(Value::as_byte).collect()),
            _ => Value::Arr(share(v)),
        }
    }

    /// An `arr<u8>`.
    pub fn bytes(v: Vec<u8>) -> Value {
        Value::Bytes(Rc::new(v))
    }

    /// The items of an `arr<u8>`.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Value::Bytes(b) => b,
            Value::Arr(a) if a.is_empty() => &[],
            _ => unreachable!("checked: this is an arr<u8>"),
        }
    }

    /// The number in a `u8`.
    #[inline(always)]
    pub fn as_byte(&self) -> u8 {
        match self {
            Value::Int(_, n) => *n as u8,
            _ => unreachable!("checked: this is a u8"),
        }
    }

    /// Adds an item at the end of an arr.
    #[inline(never)]
    pub fn push(&mut self, item: Value) {
        match (&mut *self, item) {
            (Value::Bytes(b), item) => Rc::make_mut(b).push(item.as_byte()),
            // This was empty.
            (Value::Arr(_), Value::Int(IntTy::U8, n)) => *self = Value::bytes(vec![n as u8]),
            (Value::Arr(a), item) => Rc::make_mut(a).push(item),
            _ => unreachable!("checked: this is an arr"),
        }
    }

    pub fn head(&self) -> Option<Head> {
        Some(match self {
            Value::Unit | Value::Missing | Value::Tuple(_) | Value::Fn(_) | Value::Session(_) | Value::Iter(_) => {
                return None;
            }
            Value::Bool(_) => Head::Bool,
            Value::Char(_) => Head::Char,
            Value::Int(t, _) | Value::Wide(t, _) => Head::Int(*t),
            Value::F32(_) => Head::F32,
            Value::F64(_) => Head::F64,
            Value::Short(_) | Value::Str(_) => Head::Str,
            Value::Uuid(_) => Head::Uuid,
            Value::Dur(_) => Head::Dur,
            Value::Instant(_) => Head::Instant,
            Value::Secret(_) => Head::Secret,
            Value::Regex(_) => Head::Regex,
            Value::Arr(_) | Value::Bytes(_) => Head::Arr,
            Value::Map(_) => Head::Map,
            Value::Struct(id, _) | Value::Enum(id, ..) => Head::Adt(*id),
            Value::Seq(_) => Head::Adt(SEQ),
            Value::Task(_) => Head::Adt(TASK),
            Value::Once(_) => Head::Adt(ONCE),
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
            (Value::Short(_) | Value::Str(_), _) => Some(self.text().cmp(&other.text())),
            (Value::Uuid(a), Value::Uuid(b)) => Some(a.cmp(b)),
            (Value::Dur(a), Value::Dur(b)) => Some(a.cmp(b)),
            (Value::Instant(a), Value::Instant(b)) => Some(a.cmp(b)),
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
            (Value::Bytes(_), _) | (_, Value::Bytes(_)) => Some(self.as_bytes().cmp(other.as_bytes())),
            _ => unreachable!("checked: values are ordered"),
        }
    }

    /// Whether the `order` of a type decides the order of this value, or of something in it.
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

    /// Writes the value as `print` shows it. Text inside another value is quoted. This may stop early,
    /// see `deep`.
    pub fn show(&self, prog: &Program, top: bool, out: &mut String) {
        if deep::stop() {
            return;
        }
        let list = |items: &[Value], out: &mut String| {
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                v.show(prog, false, out);
            }
        };
        match self {
            Value::Unit | Value::Missing => out.push_str("nothing"),
            Value::Bool(b) => write!(out, "{b}").unwrap(),
            Value::Int(IntTy::U64, v) => write!(out, "{}", *v as u64).unwrap(),
            Value::Wide(IntTy::U128, v) => write!(out, "{}", **v as u128).unwrap(),
            Value::Wide(_, v) => write!(out, "{v}").unwrap(),
            Value::Int(_, v) => show_int(*v, out),
            Value::F32(f) => write!(out, "{f:?}").unwrap(),
            Value::F64(f) => write!(out, "{f:?}").unwrap(),
            Value::Char(c) if top => out.push(*c),
            Value::Char(c) => write!(out, "{c:?}").unwrap(),
            Value::Short(_) | Value::Str(_) => match self.text().expect("this is a str") {
                s if top => out.push_str(s),
                s => write!(out, "{s:?}").unwrap(),
            },
            Value::Uuid(u) => out.push_str(&uuid::show(**u)),
            Value::Dur(n) => time::show_duration(**n, out),
            Value::Instant(n) => time::show_instant(**n, out),
            Value::Secret(_) => out.push_str(HIDDEN),
            Value::Regex(re) => out.push_str(&re.show()),
            Value::Arr(items) => {
                out.push('[');
                list(items, out);
                out.push(']');
            }
            Value::Bytes(b) => show_bytes(b, ", ", out),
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
                match (info.look, &fields[..]) {
                    (Look::Date, [Value::Int(_, days)]) => return time::show_date(*days, out),
                    (Look::DateTime, [Value::Wide(_, nanos), Value::Int(_, offset), Value::Struct(_, zone)]) => {
                        return zone::show(**nanos, *offset, zone[0].text().unwrap_or(""), out);
                    }
                    (Look::Range, [start, Value::Enum(_, _, end), Value::Bool(inclusive)]) => {
                        start.show(prog, false, out);
                        out.push_str(if *inclusive || end.is_none() { "..." } else { "..<" });
                        return end.iter().for_each(|end| end[0].show(prog, false, out));
                    }
                    (Look::Uri, [scheme, host, port, path, search, fragment]) => {
                        return uri::show(
                            &Uri {
                                scheme: inside(scheme).and_then(Value::text),
                                host: inside(host).and_then(Value::text),
                                port: inside(port).and_then(Value::num).map(|(_, n)| n as u16),
                                path: path.text().unwrap_or(""),
                                search: search.text().unwrap_or(""),
                                fragment: inside(fragment).and_then(Value::text),
                            },
                            out,
                        );
                    }
                    // Nobody but the interpreter can look into it.
                    (_, [Value::Session(_)]) => return write!(out, "{}(..)", info.name).unwrap(),
                    (Look::TimeZone, [name]) => return out.push_str(name.text().unwrap_or("")),
                    _ => {}
                }
                write!(out, "{} {{", info.name).unwrap();
                // `place`, their last field, only means something to the interpreter.
                let hidden = matches!(*id, TYPE | FIELD) as usize;
                let shown = &fields[..fields.len() - hidden];
                let (of_http, hides) = (info.look == Look::Http, info.look == Look::Hiding);
                let extra_secrets = (of_http || hides)
                    .then(|| {
                        info.names
                            .iter()
                            .position(|n| n == "secret_headers")
                            .map(|i| &fields[i])
                    })
                    .flatten();
                for (i, (name, v)) in info.names.iter().zip(shown).enumerate() {
                    if (of_http || hides) && name == "secret_headers" {
                        continue;
                    }
                    if of_http && http::is_left_out(info, i, fields) {
                        continue;
                    }
                    // The first field is always shown.
                    write!(out, "{}{name}: ", if i > 0 { ", " } else { " " }).unwrap();
                    match name.as_str() {
                        "headers" if of_http || hides => http::without_secrets(v, extra_secrets).show(prog, false, out),
                        "http_proxy" | "https_proxy" if hides => http::without_password(v).show(prog, false, out),
                        "value" if hides => Value::str(HIDDEN).show(prog, false, out),
                        _ => v.show(prog, false, out),
                    }
                }
                out.push_str(if fields.is_empty() { "}" } else { " }" });
            }
            Value::Seq(s) => match &***s {
                Seq::Range(r) => {
                    r.item(r.lo).show(prog, false, out);
                    out.push_str(if r.inclusive || r.open { "..." } else { "..<" });
                    if !r.open {
                        r.item(r.hi).show(prog, false, out);
                    }
                }
                // The items may be endless, so they are not shown.
                _ => out.push_str("seq(..)"),
            },
            Value::Fn(_) => out.push_str("fn(..)"),
            Value::Task(_) => out.push_str("task(..)"),
            Value::Once(cell) => match &*cell.borrow() {
                OnceCell::Ready(v) => {
                    out.push_str("once(");
                    v.show(prog, false, out);
                    out.push(')');
                }
                _ => out.push_str("once"),
            },
            Value::Session(_) => unreachable!("only a struct has these, which is shown without it"),
            Value::Iter(_) => unreachable!("only loops have these"),
            Value::Enum(id, variant, payload) => {
                let adt = &prog.adts[*id as usize];
                out.push_str(&adt.names[*variant as usize]);
                if let Some(p) = payload {
                    let names = &adt.fields[*variant as usize].names;
                    out.push('(');
                    if names.is_empty() {
                        list(p, out);
                    }
                    for (i, (name, v)) in names.iter().zip(p.iter()).enumerate() {
                        write!(out, "{}{name}: ", if i > 0 { ", " } else { "" }).unwrap();
                        v.show(prog, false, out);
                    }
                    out.push(')');
                }
            }
        }
    }
}

/// What an `option` holds.
fn inside(v: &Value) -> Option<&Value> {
    match v {
        Value::Enum(_, _, Some(x)) => x.first(),
        _ => None,
    }
}

/// Writes an `arr<u8>`.
pub fn show_bytes(bytes: &[u8], between: &str, out: &mut String) {
    out.push('[');
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push_str(between);
        }
        show_int(*b as i64, out);
    }
    out.push(']');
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

/// The ways to compare two values.
pub trait Equality {
    /// Whether values that share their data are equal without a look at it.
    const SHARED: bool;

    /// What the type's own `==` says, if it has one.
    #[inline(always)]
    fn own(&mut self, _adt: u32, _a: &Value, _b: &Value) -> Option<bool> {
        None
    }
}

/// For values that hold no decimal and no type with an `==` of its own. So they equal themselves.
struct Quick;

impl Equality for Quick {
    const SHARED: bool = true;
}

/// For values that may hold a NaN, which equals nothing.
pub struct InFull;

impl Equality for InFull {
    const SHARED: bool = false;
}

/// This may stop early, see `deep`.
impl PartialEq for Value {
    #[inline]
    fn eq(&self, other: &Value) -> bool {
        self.equals(other, &mut Quick)
    }
}

impl Value {
    /// The same, but quicker for the usual numbers.
    #[inline(always)]
    fn same_item<E: Equality>(&self, other: &Value, how: &mut E) -> bool {
        match (self, other) {
            (Value::Int(_, a), Value::Int(_, b)) => a == b,
            (Value::F64(a), Value::F64(b)) => a == b,
            _ => self.equals(other, how),
        }
    }

    /// This may stop early, see `deep`.
    pub fn equals<E: Equality>(&self, other: &Value, how: &mut E) -> bool {
        let (mut this, mut other) = (self, other);
        // The last part is compared by going round again, so that a linked list takes no stack.
        loop {
            let (a, b) = match (this, other) {
                (Value::Unit, Value::Unit) | (Value::Missing, Value::Missing) => return true,
                (Value::Bool(a), Value::Bool(b)) => return a == b,
                (Value::Char(a), Value::Char(b)) => return a == b,
                (Value::Int(_, a), Value::Int(_, b)) => return a == b,
                (Value::Wide(_, a), Value::Wide(_, b)) => return a == b,
                (Value::F32(a), Value::F32(b)) => return a == b,
                (Value::F64(a), Value::F64(b)) => return a == b,
                (Value::Short(a), Value::Short(b)) => return a == b,
                (Value::Str(a), Value::Str(b)) => return a == b,
                (Value::Uuid(a), Value::Uuid(b)) => return a == b,
                (Value::Dur(a), Value::Dur(b)) => return a == b,
                (Value::Instant(a), Value::Instant(b)) => return a == b,
                // This takes equally long wherever the two differ, so that nobody can guess one letter by letter.
                // Only their lengths may show.
                (Value::Secret(a), Value::Secret(b)) => {
                    return verify_slices_are_equal(a.as_bytes(), b.as_bytes()).is_ok();
                }
                (Value::Regex(a), Value::Regex(b)) => return a == b,
                (Value::Session(a), Value::Session(b)) => return Rc::ptr_eq(a, b),
                (Value::Bytes(_), _) | (_, Value::Bytes(_)) => return this.as_bytes() == other.as_bytes(),
                _ if deep::stop() => return false,
                (Value::Map(a), Value::Map(b)) => {
                    if E::SHARED && Rc::ptr_eq(a, b) {
                        return true;
                    }
                    return a.len() == b.len()
                        && (a.iter()).all(|(k, v)| b.get(k).is_some_and(|other| v.equals(other, how)));
                }
                (Value::Arr(a), Value::Arr(b)) | (Value::Tuple(a), Value::Tuple(b)) => (a, b),
                (Value::Struct(id, _) | Value::Enum(id, ..), _) if let Some(same) = how.own(*id, this, other) => {
                    return same;
                }
                (Value::Struct(_, a), Value::Struct(_, b)) => (a, b),
                (Value::Enum(_, i, Some(a)), Value::Enum(_, j, Some(b))) if i == j => (a, b),
                (Value::Enum(_, i, None), Value::Enum(_, j, None)) => return i == j,
                _ => return false,
            };
            if E::SHARED && Rc::ptr_eq(a, b) {
                return true;
            }
            if a.len() != b.len() {
                return false;
            }
            let (Some((last_a, a)), Some((last_b, b))) = (a.split_last(), b.split_last()) else {
                return true;
            };
            if !a.iter().zip(b).all(|(a, b)| a.same_item(b, how)) {
                return false;
            }
            (this, other) = (last_a, last_b);
        }
    }
}

// The checker keeps floats and types with an `==` of their own out of map keys, so equality on keys is
// reflexive.
impl Eq for Value {}

/// This may stop early, see `deep`.
impl Hash for Value {
    fn hash<H: Hasher>(&self, h: &mut H) {
        let mut this = self;
        // As in `eq`.
        loop {
            let parts = match this {
                Value::Unit | Value::Missing => return,
                Value::Bool(b) => return b.hash(h),
                Value::Char(c) => return c.hash(h),
                Value::Int(_, v) => return v.hash(h),
                Value::Wide(_, v) => return v.hash(h),
                // 16 bytes at once are hashed faster than a text of any length.
                Value::Short(s) => {
                    let mut all = [0; 16];
                    all[..Short::MAX].copy_from_slice(&s.bytes);
                    all[15] = s.len;
                    return h.write_u128(u128::from_le_bytes(all));
                }
                Value::Str(s) => return s.hash(h),
                Value::Uuid(u) => return u.hash(h),
                Value::Dur(n) => return n.hash(h),
                Value::Instant(n) => return n.hash(h),
                Value::Regex(re) => return re.hash(h),
                Value::Session(s) => return Rc::as_ptr(s).hash(h),
                // An empty one may also be an `Arr`.
                Value::Bytes(b) if b.is_empty() => return h.write_usize(0),
                Value::Bytes(b) => return b.hash(h),
                _ if deep::stop() => return,
                Value::Arr(v) | Value::Tuple(v) | Value::Struct(_, v) => v,
                Value::Enum(_, i, v) => {
                    i.hash(h);
                    let Some(v) = v else { return };
                    v
                }
                Value::F32(_)
                | Value::F64(_)
                | Value::Secret(_)
                | Value::Map(_)
                | Value::Seq(_)
                | Value::Fn(_)
                | Value::Task(_)
                | Value::Once(_)
                | Value::Iter(_) => {
                    unreachable!("checked: this type is not a key")
                }
            };
            h.write_usize(parts.len());
            let Some((last, parts)) = parts.split_last() else {
                return;
            };
            parts.iter().for_each(|v| v.hash(h));
            this = last;
        }
    }
}

/// A hash map that keeps insertion order. A removed entry leaves a gap that is
/// closed once gaps outnumber entries, so removal takes constant time on average.
#[derive(Clone, Debug, Default)]
pub struct OrdMap {
    entries: Vec<Option<(Value, Value)>>,
    /// How many entries are not gaps.
    len: usize,
    /// Where each key is. Empty while there are at most `SMALL` entries and gaps, which are
    /// searched one by one, as that is faster.
    index: HashMap<Value, usize, Keyed>,
    /// The entry that was found last. Programs often look for a key and then change its value.
    last: Cell<usize>,
}

const SMALL: usize = 8;

impl Holds for OrdMap {
    fn empty(&mut self, out: &mut Vec<Value>) {
        // The keys in here are shared with the entries.
        self.index.clear();
        out.extend(self.entries.drain(..).flatten().flat_map(|(k, v)| [k, v]));
        self.len = 0;
    }
}

impl OrdMap {
    pub fn len(&self) -> usize {
        self.len
    }

    fn find(&self, k: &Value) -> Option<usize> {
        if self.entries.len() > SMALL && !self.index.is_empty() {
            let last = self.last.get();
            if matches!(self.entries.get(last), Some(Some((key, _))) if key == k) {
                return Some(last);
            }
            let i = *self.index.get(k)?;
            self.last.set(i);
            return Some(i);
        }
        self.entries
            .iter()
            .position(|e| matches!(e, Some((key, _)) if key == k))
    }

    /// There is none if the search stops early, see `deep`.
    pub fn get(&self, k: &Value) -> Option<&Value> {
        self.entries[self.find(k)?].as_ref().map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, k: &Value) -> Option<&mut Value> {
        let i = self.find(k)?;
        self.entries[i].as_mut().map(|(_, v)| v)
    }

    /// Sets the value of a key. If looking for the key stops early, see `deep`, this changes nothing.
    pub fn insert(&mut self, k: Value, v: Value) {
        if let Some(old) = self.get_mut(&k) {
            *old = v;
            return;
        }
        if deep::has_stopped() {
            return;
        }
        self.len += 1;
        if self.entries.len() > SMALL && !self.index.is_empty() {
            self.index.insert(k.clone(), self.entries.len());
            if deep::has_stopped() {
                self.index.clear();
                self.len -= 1;
                return;
            }
        }
        self.entries.push(Some((k, v)));
        if self.entries.len() == SMALL + 1 {
            self.make_index();
            if deep::has_stopped() {
                self.index.clear();
                self.entries.pop();
                self.len -= 1;
            }
        }
    }

    pub fn remove(&mut self, k: &Value) -> Option<Value> {
        let i = self.find(k)?;
        let (_, v) = self.entries[i].take()?;
        self.len -= 1;
        self.index.remove(k);
        if self.entries.len() > 2 * self.len + SMALL {
            self.entries.retain(Option::is_some);
            self.make_index();
            if deep::has_stopped() {
                self.index.clear();
            }
        }
        Some(v)
    }

    fn make_index(&mut self) {
        self.index.clear();
        if self.entries.len() > SMALL {
            let entries = self.entries.iter().enumerate();
            let keys = entries.filter_map(|(i, e)| e.as_ref().map(|(k, _)| (k.clone(), i)));
            self.index.extend(keys);
        }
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

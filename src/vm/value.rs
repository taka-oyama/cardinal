//! Runtime values.
//!
//! `str`, `arr`, `map` and structs share storage through reference counts and
//! copy it only when a shared one is changed.

use crate::client::Session;
use crate::deep::{self, Holds, Shared, share};
use crate::hash::Keyed;
use crate::heap;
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
use std::collections::{HashMap, VecDeque};
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::mem::take;
use std::rc::Rc;

#[derive(Debug, Default)]
pub enum Value {
    #[default]
    Unit,
    /// An omitted optional argument, so `nothing` can still be passed explicitly.
    Missing,
    Bool(bool),
    /// An `int`.
    Int(i64),
    F64(f64),
    Char(char),
    /// A `str` that is short enough to be kept in place.
    Short(Short),
    // The values up to here are plain, see `is_plain`.
    /// Nanoseconds in the files that come with the interpreter, which programs never see. They are kept elsewhere,
    /// as every value would need the space.
    Wide(Rc<i128>),
    /// Any other `str`. A text is never both, so the two need not be compared.
    Str(Rc<Text>),
    /// A byte buffer (`bin`).
    Bin(Rc<Vec<u8>>),
    Uuid(Rc<u128>),
    Dur(Rc<i128>),
    Instant(Rc<i128>),
    /// The text of a `secret`, which `print` hides.
    Secret(Rc<String>),
    /// A compiled regular expression.
    Regex(Rc<crate::regex::Regex>),
    /// A canonicalized file system path.
    Path(Rc<String>),
    Arr(Shared<Vec<Value>>),
    Tuple(Shared<Vec<Value>>),
    Map(Shared<OrdMap>),
    /// The items of a `ds.Queue`, whose field has the type `arr`. Programs only see the `Queue` around it.
    Queue(Shared<VecDeque<Value>>),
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

/// A text of a few bytes. The ones after its end are zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Short {
    /// Length in the low 7 bits (`0..=Short::MAX`); top bit is set when every byte is ASCII.
    len_ascii: u8,
    bytes: [u8; Short::MAX],
}

impl Short {
    /// What fits in a `Value`, next to its tag and the length.
    pub(crate) const MAX: usize = 14;
    const ASCII_BIT: u8 = 0x80;
    const LEN_MASK: u8 = 0x7f;

    #[inline]
    fn new_known(s: &str, ascii: bool) -> Option<Short> {
        debug_assert_eq!(ascii, s.is_ascii());
        if s.len() > Self::MAX {
            return None;
        }
        let mut bytes = [0; Self::MAX];
        bytes[..s.len()].copy_from_slice(s.as_bytes());
        let len_ascii = s.len() as u8 | if ascii { Self::ASCII_BIT } else { 0 };
        Some(Short { len_ascii, bytes })
    }

    #[inline]
    fn from_ascii_byte(b: u8) -> Short {
        debug_assert!(b < 0x80);
        let mut bytes = [0; Self::MAX];
        bytes[0] = b;
        Short {
            len_ascii: 1 | Self::ASCII_BIT,
            bytes,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        (self.len_ascii & Self::LEN_MASK) as usize
    }

    #[inline]
    fn is_ascii(&self) -> bool {
        self.len_ascii & Self::ASCII_BIT != 0
    }

    #[inline]
    fn text(&self) -> &str {
        // SAFETY: only `new_known`, `from_ascii_byte`, and `append` write valid UTF-8 bytes.
        unsafe { str::from_utf8_unchecked(&self.bytes[..self.len()]) }
    }

    /// Adds the text if there is room for all of it.
    #[inline]
    fn append(&mut self, more: &str, more_ascii: bool) -> bool {
        debug_assert_eq!(more_ascii, more.is_ascii());
        let start = self.len();
        let Some(room) = self.bytes.get_mut(start..start + more.len()) else {
            return false;
        };
        room.copy_from_slice(more.as_bytes());
        let ascii = self.is_ascii() && more_ascii;
        self.len_ascii = (start + more.len()) as u8 | if ascii { Self::ASCII_BIT } else { 0 };
        true
    }
}

/// A heap-allocated `str` with a cached ASCII flag so `len`, `slice`, and case ops stay fast.
#[derive(Clone, Debug)]
pub struct Text {
    text: String,
    ascii: bool,
}

impl Text {
    #[inline]
    fn new(text: String, ascii: bool) -> Text {
        debug_assert_eq!(ascii, text.is_ascii());
        Text { text, ascii }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    #[inline]
    pub fn is_ascii(&self) -> bool {
        self.ascii
    }

    #[inline]
    fn push_str(&mut self, more: &str, more_ascii: bool) {
        debug_assert_eq!(more_ascii, more.is_ascii());
        self.text.push_str(more);
        self.ascii &= more_ascii;
    }
}

impl PartialEq for Text {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.ascii == other.ascii && self.text == other.text
    }
}

impl Eq for Text {}

impl Hash for Text {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text.hash(state);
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
        i < self.hi || self.inclusive && i == self.hi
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

impl Clone for Value {
    #[inline(always)]
    fn clone(&self) -> Value {
        if self.is_plain() {
            // SAFETY: a plain value owns nothing, so there can be two of it.
            unsafe { std::ptr::read(self) }
        } else {
            self.clone_heap()
        }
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
        matches!(self, Unit | Missing | Bool(_) | Int(..) | F64(_) | Char(_) | Short(_))
    }

    /// Clones a heap-backed value by bumping its reference count.
    #[inline(never)]
    fn clone_heap(&self) -> Value {
        use Value::*;
        match self {
            Wide(v) => Wide(Rc::clone(v)),
            Str(v) => Str(Rc::clone(v)),
            Bin(v) => Bin(Rc::clone(v)),
            Uuid(v) => Uuid(Rc::clone(v)),
            Dur(v) => Dur(Rc::clone(v)),
            Instant(v) => Instant(Rc::clone(v)),
            Secret(v) => Secret(Rc::clone(v)),
            Regex(v) => Regex(Rc::clone(v)),
            Path(v) => Path(Rc::clone(v)),
            Arr(v) => Arr(Rc::clone(v)),
            Tuple(v) => Tuple(Rc::clone(v)),
            Map(v) => Map(Rc::clone(v)),
            Queue(v) => Queue(Rc::clone(v)),
            Struct(id, v) => Struct(*id, Rc::clone(v)),
            Enum(id, var, v) => Enum(*id, *var, v.as_ref().map(Rc::clone)),
            Seq(v) => Seq(Rc::clone(v)),
            Fn(v) => Fn(Rc::clone(v)),
            Task(v) => Task(Rc::clone(v)),
            Once(v) => Once(Rc::clone(v)),
            Session(v) => Session(Rc::clone(v)),
            Iter(v) => Iter(Rc::clone(v)),
            Unit | Missing | Bool(_) | Int(_) | F64(_) | Char(_) | Short(_) => {
                unreachable!("plain values are copied inline in `Clone::clone`")
            }
        }
    }

    #[inline]
    pub fn str(s: impl AsRef<str> + Into<String>) -> Value {
        let ascii = s.as_ref().is_ascii();
        Self::str_known(s, ascii)
    }

    /// Makes a `str` when whether all of its bytes are ASCII is already known.
    #[inline]
    pub fn str_known(s: impl AsRef<str> + Into<String>, ascii: bool) -> Value {
        match Short::new_known(s.as_ref(), ascii) {
            Some(short) => Value::Short(short),
            None => Value::Str(Rc::new(Text::new(s.into(), ascii))),
        }
    }

    /// Makes a 1-byte ASCII `str` without scanning or heap allocation.
    #[inline]
    pub fn ascii_byte(b: u8) -> Value {
        Value::Short(Short::from_ascii_byte(b))
    }

    /// The text of a `str`.
    #[inline]
    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Short(s) => Some(s.text()),
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Whether every byte of a `str` is ASCII.
    #[inline]
    pub fn is_ascii(&self) -> bool {
        match self {
            Value::Short(s) => s.is_ascii(),
            Value::Str(s) => s.is_ascii(),
            _ => unreachable!("checked: this is a str"),
        }
    }

    /// The number of `char`s in a `str` (`O(1)` when ASCII).
    #[inline]
    pub fn char_len(&self) -> usize {
        match self {
            Value::Short(s) if s.is_ascii() => s.len(),
            Value::Short(s) => s.text().chars().count(),
            Value::Str(s) if s.is_ascii() => s.as_str().len(),
            Value::Str(s) => s.as_str().chars().count(),
            _ => unreachable!("checked: this is a str"),
        }
    }

    /// Adds text at the end of a `str`.
    pub fn append(&mut self, more: &str, more_ascii: bool) {
        match self {
            Value::Str(s) => Rc::make_mut(s).push_str(more, more_ascii),
            Value::Short(s) => {
                if !s.append(more, more_ascii) {
                    // It may well go on growing.
                    let ascii = s.is_ascii() && more_ascii;
                    let mut long = String::with_capacity(2 * (s.text().len() + more.len()));
                    long.push_str(s.text());
                    long.push_str(more);
                    *self = Value::Str(Rc::new(Text::new(long, ascii)));
                }
            }
            _ => unreachable!("checked: this is a str"),
        }
    }

    /// An integer of a type that it fits.
    #[inline]
    pub fn int(t: IntTy, v: i128) -> Value {
        match t {
            IntTy::Int => Value::Int(v as i64),
            IntTy::Wide => Value::Wide(Rc::new(v)),
        }
    }

    /// The type and value of an integer.
    #[inline]
    pub fn num(&self) -> Option<(IntTy, i128)> {
        match self {
            Value::Int(v) => Some((IntTy::Int, *v as i128)),
            Value::Wide(v) => Some((IntTy::Wide, **v)),
            _ => None,
        }
    }

    pub fn arr(v: Vec<Value>) -> Value {
        Value::Arr(share(v))
    }

    /// A `bin`.
    pub fn bin(v: Vec<u8>) -> Value {
        Value::Bin(Rc::new(v))
    }

    /// The bytes of a `bin`.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Value::Bin(b) => b,
            _ => unreachable!("checked: this is a bin"),
        }
    }

    /// The number as a byte, or an error if it is none.
    #[inline]
    pub fn as_byte(&self) -> Result<u8, String> {
        match self {
            Value::Int(n) => u8::try_from(*n).map_err(|_| format!("{n} is not a byte, which is from 0 to 255")),
            _ => unreachable!("checked: this is an int"),
        }
    }

    /// Adds an item at the end of an arr.
    #[inline(never)]
    pub fn push(&mut self, item: Value) {
        match self {
            Value::Arr(a) => Rc::make_mut(a).push(item),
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
            Value::Int(_) => Head::Int(IntTy::Int),
            Value::Wide(_) => Head::Int(IntTy::Wide),
            Value::F64(_) => Head::F64,
            Value::Short(_) | Value::Str(_) => Head::Str,
            Value::Bin(_) => Head::Bin,
            Value::Uuid(_) => Head::Uuid,
            Value::Dur(_) => Head::Dur,
            Value::Instant(_) => Head::Instant,
            Value::Secret(_) => Head::Secret,
            Value::Regex(_) => Head::Regex,
            Value::Path(_) => Head::Path,
            Value::Arr(_) | Value::Queue(_) => Head::Arr,
            Value::Map(_) => Head::Map,
            Value::Struct(id, _) | Value::Enum(id, ..) => Head::Adt(*id),
            Value::Seq(_) => Head::Adt(SEQ),
            Value::Task(_) => Head::Adt(TASK),
            Value::Once(_) => Head::Adt(ONCE),
        })
    }

    pub fn compare(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Wide(a), Value::Wide(b)) => Some(a.cmp(b)),
            (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
            (Value::F64(a), Value::F64(b)) => a.partial_cmp(b),
            (Value::Short(_) | Value::Str(_), _) => Some(self.text().cmp(&other.text())),
            (Value::Bin(a), Value::Bin(b)) => Some(a.cmp(b)),
            (Value::Uuid(a), Value::Uuid(b)) => Some(a.cmp(b)),
            (Value::Dur(a), Value::Dur(b)) => Some(a.cmp(b)),
            (Value::Instant(a), Value::Instant(b)) => Some(a.cmp(b)),
            (Value::Path(a), Value::Path(b)) => Some(crate::path::cmp(a, b)),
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
        fn list<'v>(items: impl IntoIterator<Item = &'v Value>, prog: &Program, out: &mut String) {
            for (i, v) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                v.show(prog, false, out);
            }
        }
        match self {
            Value::Unit | Value::Missing => out.push_str("nothing"),
            Value::Bool(b) => write!(out, "{b}").unwrap(),
            Value::Wide(v) => write!(out, "{v}").unwrap(),
            Value::Int(v) => show_int(*v, out),
            Value::F64(f) => write!(out, "{f:?}").unwrap(),
            Value::Char(c) if top => out.push(*c),
            Value::Char(c) => write!(out, "{c:?}").unwrap(),
            Value::Short(_) | Value::Str(_) => match self.text().expect("this is a str") {
                s if top => out.push_str(s),
                s => write!(out, "{s:?}").unwrap(),
            },
            Value::Bin(b) => show_bin(b, out),
            Value::Uuid(u) => out.push_str(&uuid::show(**u)),
            Value::Dur(n) => time::show_duration(**n, out),
            Value::Instant(n) => time::show_instant(**n, out),
            Value::Secret(_) => out.push_str(HIDDEN),
            Value::Regex(re) => out.push_str(&re.show()),
            Value::Path(p) => out.push_str(p),
            Value::Arr(items) => {
                out.push('[');
                list(items.iter(), prog, out);
                out.push(']');
            }
            Value::Queue(items) => {
                out.push('[');
                list(items.iter(), prog, out);
                out.push(']');
            }
            Value::Tuple(parts) => {
                out.push('(');
                list(parts.iter(), prog, out);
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
                    (Look::Date, [Value::Int(days)]) => return time::show_date(*days, out),
                    (Look::DateTime, [Value::Instant(nanos), Value::Int(offset), Value::Struct(_, zone)]) => {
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
                                port: inside(port).and_then(Value::num).map(|(_, n)| n as i64),
                                path: path.text().unwrap_or(""),
                                search: search.text().unwrap_or(""),
                                fragment: inside(fragment).and_then(Value::text),
                            },
                            out,
                        );
                    }
                    // Nobody but the interpreter can look into it.
                    (_, [Value::Session(_)]) => return write!(out, "{}(..)", info.name).unwrap(),
                    (Look::Set | Look::Queue, [items]) => {
                        write!(out, "{}[", info.name).unwrap();
                        match items {
                            Value::Map(m) => list(m.iter().map(|(k, _)| k), prog, out),
                            Value::Queue(q) => list(q.iter(), prog, out),
                            _ => unreachable!("these hold nothing else"),
                        }
                        return out.push(']');
                    }
                    (Look::Heap, [Value::Arr(entries), _, Value::Bool(highest_first)]) => {
                        write!(out, "{}[", info.name).unwrap();
                        list(heap::sorted(entries, *highest_first), prog, out);
                        return out.push(']');
                    }
                    (Look::TimeZone, [text]) => return out.push_str(text.text().unwrap_or("")),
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
                        list(p.iter(), prog, out);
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

/// Up to this many bytes, `print` shows all of a `bin` in hex. Longer ones show a short prefix.
const MAX_SHOWN_BIN: usize = 32;
const TRUNCATED_BIN_PREFIX: usize = 8;

/// Writes bytes as lowercase hex.
pub fn write_hex(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
}

/// Writes a `bin` as `bin(hex)` or `bin(hex... (N bytes))` when longer than 32 bytes.
fn show_bin(bytes: &[u8], out: &mut String) {
    out.push_str("bin(");
    if bytes.len() <= MAX_SHOWN_BIN {
        write_hex(bytes, out);
    } else {
        write_hex(&bytes[..TRUNCATED_BIN_PREFIX], out);
        write!(out, "... ({} bytes)", bytes.len()).unwrap();
    }
    out.push(')');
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
            (Value::Int(a), Value::Int(b)) => a == b,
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
                (Value::Int(a), Value::Int(b)) => return a == b,
                (Value::Wide(a), Value::Wide(b)) => return a == b,
                (Value::F64(a), Value::F64(b)) => return a == b,
                (Value::Short(a), Value::Short(b)) => return a == b,
                (Value::Str(a), Value::Str(b)) => return Rc::ptr_eq(a, b) || a == b,
                (Value::Bin(a), Value::Bin(b)) => return Rc::ptr_eq(a, b) || a == b,
                (Value::Uuid(a), Value::Uuid(b)) => return a == b,
                (Value::Dur(a), Value::Dur(b)) => return a == b,
                (Value::Instant(a), Value::Instant(b)) => return a == b,
                // This takes equally long wherever the two differ, so that nobody can guess one letter by letter.
                // Only their lengths may show.
                (Value::Secret(a), Value::Secret(b)) => {
                    return verify_slices_are_equal(a.as_bytes(), b.as_bytes()).is_ok();
                }
                (Value::Regex(a), Value::Regex(b)) => return a == b,
                (Value::Path(a), Value::Path(b)) => return Rc::ptr_eq(a, b) || a == b,
                (Value::Session(a), Value::Session(b)) => return Rc::ptr_eq(a, b),
                _ if deep::stop() => return false,
                (Value::Map(a), Value::Map(b)) => {
                    if E::SHARED && Rc::ptr_eq(a, b) {
                        return true;
                    }
                    return a.len() == b.len()
                        && (a.iter()).all(|(k, v)| b.get(k).is_some_and(|other| v.equals(other, how)));
                }
                (Value::Queue(a), Value::Queue(b)) => {
                    if E::SHARED && Rc::ptr_eq(a, b) {
                        return true;
                    }
                    return a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| a.same_item(b, how));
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
                Value::Int(v) => return v.hash(h),
                Value::Wide(v) => return v.hash(h),
                // 16 bytes at once are hashed faster than a text of any length.
                Value::Short(s) => {
                    let mut all = [0; 16];
                    all[..Short::MAX].copy_from_slice(&s.bytes);
                    all[15] = s.len_ascii;
                    return h.write_u128(u128::from_le_bytes(all));
                }
                Value::Str(s) => return s.hash(h),
                Value::Bin(b) => return b.hash(h),
                Value::Uuid(u) => return u.hash(h),
                Value::Dur(n) => return n.hash(h),
                Value::Instant(n) => return n.hash(h),
                Value::Regex(re) => return re.hash(h),
                Value::Path(p) => return p.hash(h),
                Value::Session(s) => return Rc::as_ptr(s).hash(h),
                _ if deep::stop() => return,
                Value::Arr(v) | Value::Tuple(v) | Value::Struct(_, v) => v,
                Value::Enum(_, i, v) => {
                    i.hash(h);
                    let Some(v) = v else { return };
                    v
                }
                Value::Queue(q) => {
                    h.write_usize(q.len());
                    return q.iter().for_each(|v| v.hash(h));
                }
                Value::F64(_)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn str_ascii_flag_across_short_and_heap_transitions() {
        let mut s = Value::str("hi");
        assert!(matches!(s, Value::Short(_)));
        assert!(s.is_ascii());
        assert_eq!(s.char_len(), 2);

        s.append(" there, world!", true);
        assert!(matches!(s, Value::Str(_)));
        assert!(s.is_ascii());
        assert_eq!(s.char_len(), 16);

        s.append(" café", false);
        assert!(!s.is_ascii());
        assert_eq!(s.char_len(), 21);

        let mut short_uni = Value::str("a");
        short_uni.append("é", false);
        assert!(matches!(short_uni, Value::Short(_)));
        assert!(!short_uni.is_ascii());
        assert_eq!(short_uni.char_len(), 2);
        assert_eq!(short_uni, Value::str("aé"));
    }
}

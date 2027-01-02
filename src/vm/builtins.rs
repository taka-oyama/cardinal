//! Operators and built-in functions at run time.

use crate::ast::BinOp;
use crate::bytecode::Size;
use crate::deep::{self, share};
use crate::digest;
use crate::heap;
use crate::http;
use crate::ir::{Builtin, CharKind, Program};
use crate::json;
use crate::natural;
use crate::rand;
use crate::regex;
use crate::source::Span;
use crate::time;
use crate::types::*;
use crate::uri::{self, Uri};
use crate::uuid;
use crate::value::{self, OnceCell, OrdMap, Seq, Value};
use crate::vm::{Fail, Vm, index, panic, shown};
use crate::zone;
use base64::Engine;
use base64::prelude::BASE64_STANDARD as STANDARD;
use std::cell::RefCell;
use std::ffi::OsString;
use std::io::Write;
use std::mem::take;
use std::ops::Range;
use std::rc::Rc;

macro_rules! float_op {
    ($op:expr, $a:expr, $b:expr) => {
        match $op {
            BinOp::Add => $a + $b,
            BinOp::Sub => $a - $b,
            BinOp::Mul => $a * $b,
            BinOp::Div => $a / $b,
            BinOp::Pow => $a.powf(*$b),
            _ => $a % $b,
        }
    };
}

#[inline]
pub fn binary(op: BinOp, a: &Value, b: &Value) -> Result<Value, String> {
    // The machine handles 64 bits at once, unlike the 128 that `arith` works with.
    macro_rules! quick {
        ($x:expr, $y:expr) => {
            match op {
                BinOp::Add => $x.checked_add($y),
                BinOp::Sub => $x.checked_sub($y),
                BinOp::Mul => $x.checked_mul($y),
                BinOp::BitAnd => Some($x & $y),
                BinOp::BitOr => Some($x | $y),
                BinOp::BitXor => Some($x ^ $y),
                BinOp::Shl if ($y as u64) < 64 => Some($x.wrapping_shl($y as u32)),
                BinOp::Shr if ($y as u64) < 64 => Some($x.wrapping_shr($y as u32)),
                BinOp::Eq => return Ok(Value::Bool($x == $y)),
                BinOp::Ne => return Ok(Value::Bool($x != $y)),
                BinOp::Lt => return Ok(Value::Bool($x < $y)),
                BinOp::Le => return Ok(Value::Bool($x <= $y)),
                BinOp::Gt => return Ok(Value::Bool($x > $y)),
                BinOp::Ge => return Ok(Value::Bool($x >= $y)),
                _ => None,
            }
        };
    }
    if let (Value::Int(x), Value::Int(y)) = (a, b)
        && let Some(r) = quick!(*x, *y)
    {
        return Ok(Value::Int(r));
    }
    compare_or_arith(op, a, b)
}

fn compare_or_arith(op: BinOp, a: &Value, b: &Value) -> Result<Value, String> {
    Ok(Value::Bool(match op {
        BinOp::Eq | BinOp::Ne => {
            let same = a == b;
            if deep::stopped() {
                return Err(TOO_DEEP.into());
            }
            same == (op == BinOp::Eq)
        }
        BinOp::Lt => a.compare(b).is_some_and(|o| o.is_lt()),
        BinOp::Le => a.compare(b).is_some_and(|o| o.is_le()),
        BinOp::Gt => a.compare(b).is_some_and(|o| o.is_gt()),
        BinOp::Ge => a.compare(b).is_some_and(|o| o.is_ge()),
        _ => return arith(op, a, b),
    }))
}

/// The error for a value that there is not enough stack to go through.
pub const TOO_DEEP: &str = "stack overflow: this value is nested too deeply";

/// Errors of integer math that are not about a result that does not fit.
pub const BY_ZERO: &str = "division by zero";
pub const NEG_EXP: &str = "exponent cannot be negative";

fn int_pow(t: IntTy, x: i128, mut n: u128) -> Result<i128, String> {
    let (mut result, mut base) = (Some(1i128), Some(x));
    while n > 0 {
        if n & 1 == 1 {
            result = result.zip(base).and_then(|(r, b)| int_op(BinOp::Mul, t, r, b));
            if result.is_none() {
                break;
            }
        }
        n >>= 1;
        if n > 0 {
            base = base.and_then(|b| int_op(BinOp::Mul, t, b, b));
        }
    }
    result.ok_or_else(|| format!("the result does not fit in `{}`", t.name()))
}

fn wrapping_int_pow(t: IntTy, x: i128, mut n: u128) -> i128 {
    let (mut result, mut base) = (1i128, x);
    while n > 0 {
        if n & 1 == 1 {
            result = result.wrapping_mul(base);
        }
        base = base.wrapping_mul(base);
        n >>= 1;
    }
    t.wrap(result)
}

/// The exact result of an integer operation, or `None` if it does not fit.
fn int_op(op: BinOp, t: IntTy, a: i128, b: i128) -> Option<i128> {
    let r = match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div => a.checked_div(b),
        // The smallest number divided by -1 leaves no rest, even if the result does not fit.
        _ => (b != 0).then(|| a.wrapping_rem(b)),
    }?;
    (t.wrap(r) == r).then_some(r)
}

pub fn arith(op: BinOp, a: &Value, b: &Value) -> Result<Value, String> {
    if let (Some((t, x)), Some((_, y))) = (a.num(), b.num()) {
        let v = match op {
            BinOp::BitAnd => x & y,
            BinOp::BitOr => x | y,
            BinOp::BitXor => x ^ y,
            BinOp::Shl | BinOp::Shr => {
                if !(0..t.bits() as i128).contains(&y) {
                    return Err(format!("cannot shift an `{}` by {y}", t.name()));
                }
                match op {
                    BinOp::Shl => t.wrap(x << y),
                    _ => x >> y,
                }
            }
            BinOp::Div | BinOp::Rem if y == 0 => return Err(BY_ZERO.into()),
            BinOp::Pow if y < 0 => return Err(NEG_EXP.into()),
            BinOp::Pow => int_pow(t, x, y as u128)?,
            _ => match int_op(op, t, x, y) {
                Some(v) => v,
                None => return Err(format!("the result does not fit in `{}`", t.name())),
            },
        };
        return Ok(Value::int(t, v));
    }
    match (a, b) {
        (Value::F64(x), Value::F64(y)) => Ok(Value::F64(float_op!(op, x, y))),
        (Value::Short(_) | Value::Str(_), y) => {
            let (x, y_text) = (text(a), text(y));
            let mut s = String::with_capacity(x.len() + y_text.len());
            s.push_str(x);
            s.push_str(y_text);
            Ok(Value::str_known(s, a.is_ascii() && y.is_ascii()))
        }
        (Value::Bin(x), Value::Bin(y)) => {
            let mut out = Vec::with_capacity(x.len() + y.len());
            out.extend_from_slice(x);
            out.extend_from_slice(y);
            Ok(Value::bin(out))
        }
        (Value::Dur(x), Value::Dur(y)) => {
            let r = match op {
                BinOp::Add => x.checked_add(**y),
                BinOp::Sub => x.checked_sub(**y),
                _ => unreachable!("checked: only + and - take two durs"),
            };
            match r {
                Some(v) => Ok(Value::Dur(Rc::new(v))),
                None => Err("the result does not fit in `dur`".into()),
            }
        }
        (Value::Dur(x), Value::Int(y)) => {
            let y = *y as i128;
            if op == BinOp::Div && y == 0 {
                return Err(BY_ZERO.into());
            }
            let r = match op {
                BinOp::Mul => x.checked_mul(y),
                BinOp::Div => x.checked_div(y),
                _ => unreachable!("checked: only * and / take a dur and an int"),
            };
            match r {
                Some(v) => Ok(Value::Dur(Rc::new(v))),
                None => Err("the result does not fit in `dur`".into()),
            }
        }
        (Value::Instant(x), Value::Dur(y)) => {
            debug_assert_eq!(op, BinOp::Add);
            time::add_instant(**x, **y).map(|v| Value::Instant(Rc::new(v)))
        }
        (Value::Instant(x), Value::Instant(y)) => {
            debug_assert_eq!(op, BinOp::Sub);
            Ok(Value::Dur(Rc::new(**x - **y)))
        }
        (Value::Path(x), Value::Path(y)) => {
            debug_assert_eq!(op, BinOp::Add);
            Ok(Value::Path(Rc::new(crate::path::join(x, y))))
        }
        (Value::Path(x), Value::Short(_) | Value::Str(_)) => {
            debug_assert_eq!(op, BinOp::Div);
            Ok(Value::Path(Rc::new(crate::path::join(x, text(b)))))
        }
        _ => unreachable!("checked: operands fit the operator"),
    }
}

/// `+`, `-`, `*` or `/` on two integers in an `unchecked`. Wrapping on the 128 stored bits and then
/// cutting down is exact for every width.
pub fn wrapping(op: BinOp, t: IntTy, x: i128, y: i128) -> Result<Value, String> {
    let r = match op {
        BinOp::Add => x.wrapping_add(y),
        BinOp::Sub => x.wrapping_sub(y),
        BinOp::Mul => x.wrapping_mul(y),
        BinOp::Pow if y < 0 => return Err(NEG_EXP.into()),
        BinOp::Pow => return Ok(Value::int(t, wrapping_int_pow(t, x, y as u128))),
        _ if y == 0 => return Err(BY_ZERO.into()),
        _ => x.wrapping_div(y),
    };
    Ok(Value::int(t, t.wrap(r)))
}

pub fn wrapping_negate(v: &Value) -> Result<Value, String> {
    match v.num() {
        Some((t, x)) => Ok(Value::int(t, t.wrap(x.wrapping_neg()))),
        None => negate(v),
    }
}

pub fn negate(v: &Value) -> Result<Value, String> {
    if let Some((t, v)) = v.num() {
        return match v.checked_neg().filter(|r| t.wrap(*r) == *r) {
            Some(r) => Ok(Value::int(t, r)),
            None => Err(format!("the result does not fit in `{}`", t.name())),
        };
    }
    match v {
        Value::F64(f) => Ok(Value::F64(-f)),
        _ => unreachable!("checked: only numbers are negated"),
    }
}

pub fn cast(v: &Value, to: &Value) -> Result<Value, String> {
    if let Some((_, v)) = v.num() {
        if let Some((to, _)) = to.num() {
            if to.wrap(v) != v {
                return Err(format!("{v} does not fit in `{}`", to.name()));
            }
            return Ok(Value::int(to, v));
        }
        return match to {
            Value::Char(_) => {
                let c = u32::try_from(v).ok().and_then(char::from_u32);
                c.map(Value::Char)
                    .ok_or_else(|| format!("{v} is not the number of a `char`"))
            }
            Value::F64(_) => Ok(Value::F64(v as f64)),
            _ => unreachable!("checked: an integer can become this"),
        };
    }
    if let Some((to, _)) = to.num() {
        return match v {
            Value::Char(c) => Ok(Value::int(to, *c as i128)),
            Value::F64(f) => float_to_int(*f, to),
            _ => unreachable!("checked: this can become an integer"),
        };
    }
    Ok(v.clone())
}

/// Drops the fraction, then requires the whole part to fit.
fn float_to_int(f: f64, to: IntTy) -> Result<Value, String> {
    let whole = f.trunc();
    let max = 2f64.powi(to.bits() as i32 - 1);
    if !(whole >= -max && whole < max) {
        return Err(format!("{f:?} does not fit in `{}`", to.name()));
    }
    Ok(Value::int(to, whole as i128))
}

fn int(n: i64) -> Value {
    Value::Int(n)
}

fn wide(n: i128) -> Value {
    Value::Wide(Rc::new(n))
}

fn zoned((nanos, offset, zone): zone::Zoned) -> Value {
    Value::Tuple(share(vec![wide(nanos), int(offset), Value::str(zone)]))
}

/// The fields of an `http.Uri`, in a tuple.
fn uri_parts(u: Uri<String>) -> Value {
    let maybe = |s: Option<String>| option(s.map(Value::str));
    let port = option(u.port.map(|n| Value::int(IntTy::Int, n as i128)));
    let (path, search) = (Value::str(u.path), Value::str(u.search));
    Value::Tuple(share(vec![
        maybe(u.scheme),
        maybe(u.host),
        port,
        path,
        search,
        maybe(u.fragment),
    ]))
}

/// An `ok` or an `err`.
pub fn result(r: Result<Value, Value>) -> Value {
    let (variant, v) = match r {
        Ok(v) => (OK, v),
        Err(e) => (ERR, e),
    };
    Value::Enum(RESULT, variant as u16, Some(share(vec![v])))
}

fn some(v: Value) -> Value {
    Value::Enum(OPTION, SOME as u16, Some(share(vec![v])))
}

pub fn option(v: Option<Value>) -> Value {
    v.map_or(Value::Enum(OPTION, NONE as u16, None), some)
}

fn env_var(name: &str) -> Result<Value, String> {
    let value = std::env::var_os(name).map(OsString::into_string).transpose();
    // It may be a secret, so the error leaves out the value.
    let value = value.map_err(|_| format!("the environment variable `{name}` is not valid UTF-8"))?;
    Ok(option(value.map(Value::str)))
}

fn arguments(args: &[OsString]) -> Result<Value, String> {
    let text = |a: &OsString| match a.to_str() {
        Some(a) => Ok(Value::str(a)),
        None => Err(format!("the argument {a:?} is not valid UTF-8")),
    };
    Ok(Value::arr(args.iter().map(text).collect::<Result<_, _>>()?))
}

/// The standard library has this too, but not yet in stable Rust.
#[cfg(unix)]
fn hostname() -> Result<Value, String> {
    // No system allows more than 255 bytes. The last one stays 0, as a name that is cut off may not end in one.
    let mut name = [0u8; 256];
    // SAFETY: it writes at most the given number of bytes, all of them inside `name`.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) } != 0 {
        let e = std::io::Error::last_os_error();
        return Err(format!("cannot read the name of the computer: {e}"));
    }
    let name = name.split(|&b| b == 0).next().unwrap_or_default();
    match str::from_utf8(name) {
        Ok(name) => Ok(Value::str(name)),
        Err(_) => Err(format!(
            "the name of the computer, \"{}\", is not valid UTF-8",
            name.escape_ascii()
        )),
    }
}

#[cfg(not(unix))]
fn hostname() -> Result<Value, String> {
    Err("cannot read the name of the computer on this system".into())
}

pub fn text(v: &Value) -> &str {
    v.text().expect("checked: this is a str")
}

/// The items of an arr.
pub fn items(v: &Value) -> &[Value] {
    match v {
        Value::Arr(items) => items,
        _ => unreachable!("checked: this is an arr"),
    }
}

fn seq_len(v: &Value) -> usize {
    match v {
        Value::Bin(b) => b.len(),
        Value::Queue(q) => q.len(),
        v => items(v).len(),
    }
}

/// Some of the items of an arr or a queue, as an arr, or bytes of a bin.
fn part(v: &Value, places: Range<usize>) -> Value {
    if let Value::Queue(q) = v {
        return Value::arr(q.range(places).cloned().collect());
    }
    if places == (0..seq_len(v)) {
        return v.clone();
    }
    match v {
        Value::Bin(b) => Value::bin(b[places].to_vec()),
        v => Value::arr(items(v)[places].to_vec()),
    }
}

/// `len`, `empty?` and `byte_len`, which have an operation of their own.
#[inline]
pub fn size(what: Size, v: &Value) -> Value {
    let n = match (what, v) {
        (_, Value::Arr(a)) => a.len(),
        (_, Value::Bin(b)) => b.len(),
        (_, Value::Map(m)) => m.len(),
        (_, Value::Queue(q)) => q.len(),
        (Size::Len, Value::Secret(s)) => {
            if s.is_ascii() {
                s.len()
            } else {
                s.chars().count()
            }
        }
        (_, Value::Secret(s)) => s.len(),
        (Size::Len, v) => v.char_len(),
        (_, v) => text(v).len(),
    };
    match what {
        Size::IsEmpty => Value::Bool(n == 0),
        _ => number(n),
    }
}

fn number(v: usize) -> Value {
    int(v as i64)
}

fn parse(s: &str, to: &Value) -> Value {
    if let Value::Dur(_) = to {
        return result(
            time::parse_iso_duration(s)
                .map(|n| Value::Dur(Rc::new(n)))
                .map_err(Value::str),
        );
    }
    if let Value::Instant(_) = to {
        return result(
            time::parse_instant(s)
                .map(|n| Value::Instant(Rc::new(n)))
                .map_err(Value::str),
        );
    }
    let v = match to {
        // Rust also accepts a leading `+`; both signs are fine here.
        Value::Int(_) => s.parse().ok().map(Value::Int),
        Value::F64(_) => s.parse().ok().map(Value::F64),
        Value::Char(_) => s.parse().ok().map(Value::Char),
        Value::Uuid(_) => uuid::parse(s).map(|u| Value::Uuid(Rc::new(u))),
        _ => s.parse().ok().map(Value::Bool),
    };
    let name = match to {
        Value::Int(_) => IntTy::Int.name(),
        Value::F64(_) => "float",
        Value::Char(_) => "char",
        Value::Uuid(_) => "uuid",
        _ => "bool",
    };
    result(v.ok_or_else(|| Value::str(format!("{s:?} is not a valid {name}"))))
}

/// The only item, if there is one alone. `ß` has two capital letters, for example.
fn one(mut chars: impl Iterator<Item = char>) -> Option<char> {
    chars.next().filter(|_| chars.next().is_none())
}

/// Runs a method on a regular 64-bit `int` without widening to `i128`.
#[inline]
fn int64_method(b: Builtin, x: i64, arg1: Option<&Value>) -> Option<Result<Value, String>> {
    use Builtin::*;
    let y = || match arg1 {
        Some(Value::Int(y)) => *y,
        _ => unreachable!("checked: second argument is an int"),
    };
    Some(Ok(match b {
        Abs => {
            return Some(
                x.checked_abs()
                    .map(Value::Int)
                    .ok_or_else(|| "the result does not fit in `int`".into()),
            );
        }
        WrappingAbs => Value::Int(x.wrapping_abs()),
        Signum => Value::Int(x.signum()),
        IsZero => Value::Bool(x == 0),
        IsPositive => Value::Bool(x > 0),
        IsNegative => Value::Bool(x < 0),
        Min => Value::Int(x.min(y())),
        Max => Value::Int(x.max(y())),
        WrappingAdd => Value::Int(x.wrapping_add(y())),
        WrappingSub => Value::Int(x.wrapping_sub(y())),
        WrappingMul => Value::Int(x.wrapping_mul(y())),
        CheckedAdd => option(x.checked_add(y()).map(Value::Int)),
        CheckedSub => option(x.checked_sub(y()).map(Value::Int)),
        CheckedMul => option(x.checked_mul(y()).map(Value::Int)),
        ToHex => Value::str(format!("{x:x}")),
        ToBinary => Value::str(format!("{x:b}")),
        _ => return None,
    }))
}

/// Runs a method that only integers have, or that works differently for them.
fn integer(b: Builtin, t: IntTy, x: i128, y: i128) -> Option<Result<Value, String>> {
    use Builtin::*;
    let checked = |op| option(int_op(op, t, x, y).map(|v| Value::int(t, v)));
    Some(Ok(match b {
        Abs if x < 0 => return Some(negate(&Value::int(t, x))),
        Abs => Value::int(t, x),
        Signum => Value::int(t, x.signum()),
        IsZero => Value::Bool(x == 0),
        IsPositive => Value::Bool(x > 0),
        IsNegative => Value::Bool(x < 0),
        Pow | WrappingPow if y < 0 => return Some(Err(NEG_EXP.into())),
        Pow => return Some(int_pow(t, x, y as u128).map(|v| Value::int(t, v))),
        WrappingAbs if x < 0 => return Some(wrapping_negate(&Value::int(t, x))),
        WrappingAbs => Value::int(t, x),
        WrappingPow => Value::int(t, wrapping_int_pow(t, x, y as u128)),
        WrappingAdd => return Some(wrapping(BinOp::Add, t, x, y)),
        WrappingSub => return Some(wrapping(BinOp::Sub, t, x, y)),
        WrappingMul => return Some(wrapping(BinOp::Mul, t, x, y)),
        CheckedAdd => checked(BinOp::Add),
        CheckedSub => checked(BinOp::Sub),
        CheckedMul => checked(BinOp::Mul),
        ToHex => Value::str(format!("{:x}", x as i64)),
        ToBinary => Value::str(format!("{:b}", x as i64)),
        _ => return None,
    }))
}

/// An empty text with room for this many bytes. It is `None` if they were too many to count.
fn with_room(bytes: Option<usize>, span: Span) -> Result<String, Fail> {
    let mut s = String::new();
    match bytes {
        Some(n) if s.try_reserve_exact(n).is_ok() => Ok(s),
        _ => panic(span, "there is not enough memory for a text of this length"),
    }
}

/// Checks the ends of a slice.
fn range(a: &Value, b: &Value, len: usize, span: Span) -> Result<(usize, usize), Fail> {
    let end = |v: &Value| match v {
        // One past the last index is a valid end.
        Value::Int(i) if *i == len as i64 => Ok(len),
        _ => index(v, len, span),
    };
    let (a, b) = (end(a)?, end(b)?);
    if a > b {
        return panic(span, format!("the slice starts at {a}, after its end at {b}"));
    }
    Ok((a, b))
}

/// The start of a `range`, its end if it has one, and whether that belongs to it.
type Ends<'v> = (&'v Value, Option<&'v Value>, bool);

fn ends(r: &Value) -> Ends<'_> {
    r.as_range().expect("checked: this is a range")
}

/// Whether a number is in a range. NaN never is.
fn within(v: &Value, (lo, hi, inclusive): Ends) -> bool {
    v.compare(lo).is_some_and(|o| o.is_ge())
        && hi.is_none_or(|hi| v.compare(hi).is_some_and(|o| o.is_lt() || inclusive && o.is_eq()))
}

macro_rules! float_fn {
    ($v:expr, $f:ident) => {
        match $v {
            Value::F64(x) => Value::F64(x.$f()),
            _ => unreachable!("checked: this is a float"),
        }
    };
}

macro_rules! float_fn2 {
    ($a:expr, $b:expr, $f:ident) => {
        match ($a, $b) {
            (Value::F64(x), Value::F64(y)) => Value::F64(x.$f(*y)),
            _ => unreachable!("checked: these are floats"),
        }
    };
}

impl Vm<'_> {
    /// The items at the positions in a range, all of which must be there.
    fn slice(&self, arr: &Value, (lo, hi, inclusive): Ends, span: Span) -> Result<Value, Fail> {
        let len = seq_len(arr);
        let within = |v: &Value| index(v, len, span).ok();
        let r = value::Range::new(lo, hi, inclusive);
        let found = match (hi, r.last()) {
            // One past the last item there is nothing left, which is no mistake.
            (None, _) if r.lo == len as i128 => Some(len..len),
            (None, _) => within(lo).map(|a| a..len),
            (Some(_), None) => Some(0..0),
            (Some(_), Some(last)) => within(lo).zip(within(&r.item(last))).map(|(a, b)| a..b + 1),
        };
        match found {
            Some(places) => Ok(part(arr, places)),
            None => {
                let dots = if inclusive || hi.is_none() { "..." } else { "..<" };
                let hi = hi.map_or(String::new(), |hi| self.show(hi));
                let range = format!("{}{dots}{hi}", self.show(lo));
                panic(span, format!("the slice {range} is out of range for length {len}"))
            }
        }
    }

    #[inline(never)]
    pub fn builtin(&mut self, b: Builtin, start: usize, count: usize, span: Span) -> Result<Value, Fail> {
        use Builtin::*;
        let args = &self.stack[start..start + count];
        if let Some(Value::Int(x)) = args.first()
            && let Some(v) = int64_method(b, *x, args.get(1))
        {
            return v.or_else(|m| panic(span, m));
        }
        if let Some((t, x)) = args.first().and_then(Value::num)
            && let Some(v) = integer(b, t, x, args.get(1).and_then(Value::num).map_or(0, |(_, y)| y))
        {
            return v.or_else(|m| panic(span, m));
        }
        let v = match (b, args) {
            (Print | EPrint, [v, newline @ ..]) => {
                let mut s = take(&mut self.text);
                s.clear();
                v.show(self.prog, true, &mut s);
                let stopped = deep::stopped();
                if stopped {
                    if s.capacity() <= 1 << 16 {
                        self.text = s;
                    }
                    return panic(span, TOO_DEEP);
                }
                if !matches!(newline, [Value::Bool(false)]) {
                    s.push('\n');
                }
                let err = if b == Print {
                    let mut written = self.out.write_all(s.as_bytes());
                    if self.in_terminal {
                        written = written.and_then(|()| self.out.flush());
                    }
                    written.is_err().then_some("cannot write to standard output")
                } else {
                    // What was printed before comes first, if both go to the same place.
                    let _ = self.out.flush();
                    std::io::stderr()
                        .write_all(s.as_bytes())
                        .is_err()
                        .then_some("cannot write to standard error")
                };
                if s.capacity() <= 1 << 16 {
                    self.text = s;
                }
                if let Some(msg) = err {
                    return panic(span, msg);
                }
                Value::Unit
            }
            (Panic, [m]) => return panic(span, text(m)),
            (EnvVar, [name]) => env_var(text(name)).or_else(|m| panic(span, m))?,
            (Args, _) => arguments(self.launch.args.unwrap_or_default()).or_else(|m| panic(span, m))?,
            (Pid, _) => int(i64::from(std::process::id())),
            (ProgramPath, _) => match self.launch.path.to_str() {
                Some(p) => Value::Path(Rc::new(crate::path::canonicalize(p))),
                None => return panic(span, format!("the path {:?} is not valid UTF-8", self.launch.path)),
            },
            (StartTime, _) => wide(self.launch.start.time),
            // It always runs on one, also if the system does not tell.
            (Cores, _) => int(std::thread::available_parallelism().map_or(1, |n| n.get() as i64)),
            (Hostname, _) => hostname().or_else(|m| panic(span, m))?,

            (Now, _) => wide(time::now()),
            (NewTasks, _) => self.new_tasks(),
            (Spawn, [tasks, code]) => {
                let (tasks, code) = (tasks.clone(), code.clone());
                self.spawn(&tasks, &code, span)?
            }
            (Clock, _) => int(self.launch.start.clock.elapsed().as_nanos() as i64),
            (OnceNew, _) => Value::Once(share(RefCell::new(OnceCell::Empty))),
            (OnceGet, [Value::Once(cell)]) => match &*cell.borrow() {
                OnceCell::Ready(v) => option(Some(v.clone())),
                _ => option(None),
            },
            (OnceSet, [Value::Once(cell), v]) => {
                let (cell, v) = (Rc::clone(cell), v.clone());
                self.once_set(&cell, v);
                Value::Unit
            }
            (OnceAbort, [Value::Once(cell)]) => {
                let cell = Rc::clone(cell);
                self.once_abort(&cell);
                Value::Unit
            }
            (ParseInstant, [s]) => result(time::parse_instant(text(s)).map(wide).map_err(Value::str)),
            (ParseDate, [s]) => result(time::parse_date(text(s)).map(int).map_err(Value::str)),
            (ParseLocal, [s]) => result(time::parse_local(text(s)).map(wide).map_err(Value::str)),
            (ParseZoned, [s]) => result(zone::parse(text(s)).map(zoned).map_err(Value::str)),
            (DateParts, [Value::Int(days)]) => {
                let (year, month, day) = time::date(*days);
                Value::Tuple(share(vec![int(year), int(month), int(day)]))
            }
            (DayOf, [Value::Int(y), Value::Int(m), Value::Int(d)]) => {
                result(time::day(*y, *m, *d).map(int).map_err(Value::str))
            }
            (TimeOfDay, [Value::Int(h), Value::Int(m), Value::Int(s), Value::Int(n)]) => {
                result(time::time_of_day(*h, *m, *s, *n).map(int).map_err(Value::str))
            }
            (AddMonths, [Value::Int(days), Value::Int(n)]) => int(time::add_months(*days, *n)),
            (FindZone, [s]) => result(zone::find(text(s)).map(Value::str).map_err(Value::str)),
            (LocalZone, _) => zone::local().map(Value::str).or_else(|m| panic(span, m))?,
            (ZonedAt, [z, Value::Wide(n)]) => result(zone::at(text(z), **n).map(zoned).map_err(Value::str)),
            (ZonedShown, [z, Value::Wide(n)]) => result(zone::shown(text(z), **n).map(zoned).map_err(Value::str)),

            (HttpListen, [host, rest @ ..]) => {
                let (host, rest) = (text(host).to_owned(), rest.to_vec());
                self.http_listen(&host, &rest, span)?
            }
            (HttpDone, _) => {
                self.http_done();
                Value::Unit
            }
            (HttpShare, [state]) => {
                let state = state.clone();
                self.share_state(&state);
                Value::Unit
            }
            (HttpUnshare, _) => self.unshare_state(),
            (HttpUnlock, [state]) => {
                let state = state.clone();
                self.unlock_state(&state);
                Value::Unit
            }
            (HttpRespond, [r]) => {
                let r = r.clone();
                self.http_respond(&r);
                Value::Unit
            }
            (HttpReport, [r]) => {
                let r = r.clone();
                self.http_report(&r);
                Value::Unit
            }
            (HttpSession, [max, keep_alive, Value::Bool(cookies), cache]) => {
                http::session(max, keep_alive, *cookies, cache)
            }
            (HttpCloseConnections, [Value::Session(s)]) => {
                s.close_connections();
                Value::Unit
            }
            (HttpCookies, [Value::Session(s)]) => http::cookies(s),
            (HttpClearCookies, [Value::Session(s)]) => {
                s.clear_cookies();
                Value::Unit
            }
            (HttpCheckClient, [base, headers, secrets, ca]) => {
                http::check_client(text(base), headers, secrets, text(ca))
            }
            (HttpContent, [v]) => Value::Tuple(share(http::content(v).into())),
            (HttpJoined, [parts]) => http::joined(parts),
            (HttpCheckProxy, [proxy]) => http::check_proxy(text(proxy)),
            (HttpQuery, [all, name]) => http::query_values(text(all), text(name)),
            (UriParse, [s]) => result(uri::parse(text(s)).map(uri_parts).map_err(Value::str)),
            (UriPart, [part, s]) => result(uri::part(text(part), text(s)).map(Value::str).map_err(Value::str)),
            (UriQuery, [all, name, value, Value::Bool(add)]) => {
                Value::str(uri::with_query(text(all), text(name), text(value), *add))
            }
            (Unquoted, [s]) => Value::str(json::unquoted(text(s))),

            (UuidV4, _) => Value::Uuid(Rc::new(uuid::v4().or_else(|m| panic(span, m))?)),
            (UuidV7, _) => Value::Uuid(Rc::new(self.uuids.make().or_else(|m| panic(span, m))?)),
            (UuidParse, [s]) => {
                let s = text(s);
                result(
                    uuid::parse(s)
                        .map(|u| Value::Uuid(Rc::new(u)))
                        .ok_or_else(|| Value::str(format!("{s:?} is not a valid uuid"))),
                )
            }
            (UuidFromBin, [b]) => result(
                uuid::from_bytes(b.as_bytes())
                    .map(|u| Value::Uuid(Rc::new(u)))
                    .map_err(Value::str),
            ),
            (UuidIsNil, [Value::Uuid(u)]) => Value::Bool(**u == 0),
            (UuidToBin, [Value::Uuid(u)]) => Value::bin(uuid::to_bytes(**u)),
            (UuidVersion, [Value::Uuid(u)]) => option(uuid::version(**u).map(|v| Value::Int(v as i64))),
            (UuidTimestamp, [Value::Uuid(u)]) => option(uuid::timestamp_nanos(**u).map(|n| Value::Instant(Rc::new(n)))),
            (DurNanos, [Value::Dur(n)]) => Value::Wide(Rc::clone(n)),
            (DurFromNanos, [Value::Wide(n)]) => Value::Dur(Rc::clone(n)),
            (DurParse, [s]) => result(
                time::parse_iso_duration(text(s))
                    .map(|n| Value::Dur(Rc::new(n)))
                    .map_err(Value::str),
            ),
            (InstantNanos, [Value::Instant(n)]) => Value::Wide(Rc::clone(n)),
            (InstantFromNanos, [Value::Wide(n)]) => Value::Instant(Rc::clone(n)),

            (SecretNew, [s]) => Value::Secret(Rc::new(text(s).into())),
            (Reveal, [Value::Secret(s)]) => Value::str(s.as_str()),
            (SecretPrepend, [Value::Secret(s), prefix]) => {
                let p = text(prefix);
                if p.is_empty() {
                    Value::Secret(Rc::clone(s))
                } else {
                    let mut out = String::with_capacity(p.len() + s.len());
                    out.push_str(p);
                    out.push_str(s);
                    Value::Secret(Rc::new(out))
                }
            }
            (SecretAppend, [Value::Secret(s), suffix]) => {
                let p = text(suffix);
                if p.is_empty() {
                    Value::Secret(Rc::clone(s))
                } else {
                    let mut out = String::with_capacity(s.len() + p.len());
                    out.push_str(s);
                    out.push_str(p);
                    Value::Secret(Rc::new(out))
                }
            }

            (RegexNew, [pattern, Value::Bool(i), Value::Bool(m), Value::Bool(s), Value::Bool(x)]) => {
                let mut flags = 0u8;
                if *i {
                    flags |= regex::FLAG_I;
                }
                if *m {
                    flags |= regex::FLAG_M;
                }
                if *s {
                    flags |= regex::FLAG_S;
                }
                if *x {
                    flags |= regex::FLAG_X;
                }
                result(
                    self.regexes
                        .get_or_compile(text(pattern), flags)
                        .map(Value::Regex)
                        .map_err(Value::str),
                )
            }
            (RegexEscape, [s]) => Value::str(regex::escape(text(s))),
            (RegexPattern, [Value::Regex(re)]) => Value::str(re.pattern()),
            (RegexIsMatch, [Value::Regex(re), s]) | (RegexIsMatch, [s, Value::Regex(re)]) => {
                Value::Bool(re.is_match(text(s)))
            }
            (RegexIsFullMatch, [Value::Regex(re), s]) => Value::Bool(re.is_full_match(text(s))),
            (RegexFind, [Value::Regex(re), s]) => {
                let ascii = s.is_ascii();
                option(re.find(text(s), ascii).map(|m| regex_match(self.prog, m, ascii)))
            }
            (RegexFindAll, [Value::Regex(re), s]) => {
                let ascii = s.is_ascii();
                Value::arr(
                    re.find_all(text(s), ascii)
                        .into_iter()
                        .map(|m| regex_match(self.prog, m, ascii))
                        .collect(),
                )
            }
            (RegexSplit, [Value::Regex(re), s]) => {
                let ascii = s.is_ascii();
                Value::arr(
                    re.split(text(s))
                        .into_iter()
                        .map(|part| {
                            if ascii {
                                Value::str_known(part, true)
                            } else {
                                Value::str(part)
                            }
                        })
                        .collect(),
                )
            }
            (RegexReplaceAll, [Value::Regex(re), s, with]) => {
                let replaced = re.replace_all(text(s), text(with));
                if s.is_ascii() && with.is_ascii() {
                    Value::str_known(replaced, true)
                } else {
                    Value::str(replaced)
                }
            }
            (RegexReplaceFirst, [Value::Regex(re), s, with]) => {
                let replaced = re.replace_first(text(s), text(with));
                if s.is_ascii() && with.is_ascii() {
                    Value::str_known(replaced, true)
                } else {
                    Value::str(replaced)
                }
            }
            (PathNew, [s]) => Value::Path(Rc::new(crate::path::canonicalize(text(s)))),
            (PathRaw, [s]) => Value::Path(Rc::new(text(s).into())),
            (PathText, [Value::Path(p)]) => Value::str(p.as_str()),
            (PathUrl, [Value::Path(p)]) => Value::str_known(uri::file(p), true),

            (Pick, [r]) => picked(self.prog, rand::pick(&mut rand::System, r), r, span)?,
            (PickFrom, [r, numbers]) => {
                let mut bits = rand::Given::new(items(numbers));
                let v = rand::pick(&mut bits, r);
                if bits.needs_more {
                    option(None)
                } else {
                    some(picked(self.prog, v, r, span)?)
                }
            }
            (Seeded, [Value::Int(seed)]) => Value::arr(rand::Seeded::new(*seed as u64).store().into()),
            (Token, [Value::Int(n)]) => Value::str(rand::token(*n).or_else(|m| panic(span, m))?),

            (Sha256, [data]) => Value::bin(digest::sha256(data.as_bytes())),
            (Sha512, [data]) => Value::bin(digest::sha512(data.as_bytes())),
            (Crc32, [data]) => Value::Int(digest::crc32(data.as_bytes()) as i64),
            (Xxh3, [data, Value::Int(seed)]) => Value::Int(digest::xxh3(data.as_bytes(), *seed as u64) as i64),
            (Xxh3Wide, [data]) => Value::bin(digest::xxh3_128(data.as_bytes()).to_be_bytes().into()),
            (HmacSha256, [data, key]) => Value::bin(digest::hmac_sha256(data.as_bytes(), key.as_bytes())),
            (VerifyHmacSha256, [data, Value::Bin(signature), key]) => {
                Value::Bool(digest::verify_hmac_sha256(data.as_bytes(), signature, key.as_bytes()))
            }

            (ToBin, [s]) => Value::bin(text(s).as_bytes().to_vec()),
            (BinNew, _) => Value::bin(Vec::new()),
            (BinFromArr, [Value::Arr(a)]) => {
                let bytes: Result<Vec<u8>, String> = a.iter().map(Value::as_byte).collect();
                Value::bin(bytes.or_else(|m| panic(span, m))?)
            }
            (BinFromHex, [s]) => result(from_hex(text(s)).map(Value::bin).map_err(Value::str)),
            (BinFromBase64, [s]) => result(
                STANDARD
                    .decode(text(s))
                    .map(Value::bin)
                    .map_err(|_| Value::str("not valid base64")),
            ),
            (BinGet, [Value::Bin(b), i]) => option(index(i, b.len(), span).ok().map(|i| Value::Int(b[i] as i64))),
            (BinSlice, [v @ Value::Bin(b), a, end]) => {
                let (a, end) = range(a, end, b.len(), span)?;
                part(v, a..end)
            }
            (BinContains, [Value::Bin(a), Value::Bin(b)]) => {
                Value::Bool(b.is_empty() || a.windows(b.len()).any(|w| w == b.as_slice()))
            }
            (BinStartsWith, [Value::Bin(a), Value::Bin(b)]) => Value::Bool(a.starts_with(b)),
            (BinEndsWith, [Value::Bin(a), Value::Bin(b)]) => Value::Bool(a.ends_with(b)),
            (BinToStr, [Value::Bin(b)]) => result(
                str::from_utf8(b)
                    .map(Value::str)
                    .map_err(|_| Value::str("not valid UTF-8")),
            ),
            (BinToArr, [Value::Bin(b)]) => Value::arr(b.iter().map(|&x| Value::Int(x as i64)).collect()),
            (ToHex, [Value::Bin(b)]) => {
                let mut s = String::new();
                value::write_hex(b, &mut s);
                Value::str_known(s, true)
            }
            (BinToBase64, [Value::Bin(b)]) => Value::str_known(STANDARD.encode(b.as_slice()), true),
            (IsAscii, [Value::Char(c)]) => Value::Bool(c.is_ascii()),
            (IsAscii, [s]) => Value::Bool(s.is_ascii()),
            (StrContains, [s, t]) => Value::Bool(text(s).contains(text(t))),
            (StartsWith, [s, t]) => Value::Bool(text(s).starts_with(text(t))),
            (EndsWith, [s, t]) => Value::Bool(text(s).ends_with(text(t))),
            (CharIs(kind), [Value::Char(c)]) => Value::Bool(if c.is_ascii() {
                match kind {
                    CharKind::Alphabetic => c.is_ascii_alphabetic(),
                    CharKind::Alphanumeric => c.is_ascii_alphanumeric(),
                    CharKind::Digit => c.is_ascii_digit(),
                    // Unicode White_Space in ASCII includes `\x0b` (VT), unlike `is_ascii_whitespace`.
                    CharKind::Whitespace => matches!(*c as u8, b' ' | b'\t'..=b'\r'),
                    CharKind::Uppercase => c.is_ascii_uppercase(),
                    CharKind::Lowercase => c.is_ascii_lowercase(),
                }
            } else {
                match kind {
                    CharKind::Alphabetic => c.is_alphabetic(),
                    CharKind::Alphanumeric => c.is_alphanumeric(),
                    CharKind::Digit => false,
                    CharKind::Whitespace => c.is_whitespace(),
                    CharKind::Uppercase => c.is_uppercase(),
                    CharKind::Lowercase => c.is_lowercase(),
                }
            }),
            (ToUpper, [Value::Char(c)]) => Value::Char(if c.is_ascii() {
                c.to_ascii_uppercase()
            } else {
                one(c.to_uppercase()).unwrap_or(*c)
            }),
            (ToLower, [Value::Char(c)]) => Value::Char(if c.is_ascii() {
                c.to_ascii_lowercase()
            } else {
                one(c.to_lowercase()).unwrap_or(*c)
            }),
            (ToUpper, [s]) => {
                if s.is_ascii() {
                    Value::str_known(text(s).to_ascii_uppercase(), true)
                } else {
                    Value::str(text(s).to_uppercase())
                }
            }
            (ToLower, [s]) => {
                if s.is_ascii() {
                    Value::str_known(text(s).to_ascii_lowercase(), true)
                } else {
                    Value::str(text(s).to_lowercase())
                }
            }
            (Trim, [Value::Secret(s)]) => {
                let trimmed = s.trim();
                if trimmed.len() == s.len() {
                    Value::Secret(Rc::clone(s))
                } else {
                    Value::Secret(Rc::new(trimmed.into()))
                }
            }
            (Trim, [v]) => {
                let raw = text(v);
                if v.is_ascii() {
                    let trimmed = trim_ascii_unicode_ws(raw);
                    if trimmed.len() == raw.len() {
                        v.clone()
                    } else {
                        Value::str_known(trimmed, true)
                    }
                } else {
                    let trimmed = raw.trim();
                    if trimmed.len() == raw.len() {
                        v.clone()
                    } else {
                        Value::str(trimmed)
                    }
                }
            }
            (Split, [s, t]) if text(t).is_empty() => {
                if s.is_ascii() {
                    Value::arr(text(s).bytes().map(Value::ascii_byte).collect())
                } else {
                    Value::arr(
                        text(s)
                            .chars()
                            .map(|c| Value::str_known(&*c.encode_utf8(&mut [0; 4]), c.is_ascii()))
                            .collect(),
                    )
                }
            }
            (Split, [s, t]) => {
                let ascii = s.is_ascii();
                let make = |part: &str| {
                    if ascii {
                        Value::str_known(part, true)
                    } else {
                        Value::str(part)
                    }
                };
                Value::arr(match one(text(t).chars()) {
                    // To look for a single letter is faster.
                    Some(c) => text(s).split(c).map(make).collect(),
                    None => text(s).split(text(t)).map(make).collect(),
                })
            }
            (Replace, [s, a, b]) => {
                let replaced = text(s).replace(text(a), text(b));
                if s.is_ascii() && b.is_ascii() {
                    Value::str_known(replaced, true)
                } else {
                    Value::str(replaced)
                }
            }
            (Graphemes, [s]) => Value::Seq(share(Seq::Graphemes(s.clone()))),
            (StrSlice, [v, a, b]) => {
                let s = text(v);
                if v.is_ascii() {
                    let (a, b) = range(a, b, s.len(), span)?;
                    if a == 0 && b == s.len() {
                        v.clone()
                    } else {
                        Value::str_known(&s[a..b], true)
                    }
                } else {
                    let len = s.chars().count();
                    let (a, b) = range(a, b, len, span)?;
                    if a == 0 && b == len {
                        v.clone()
                    } else {
                        let byte = |s: &str, chars| s.char_indices().nth(chars).map_or(s.len(), |(i, _)| i);
                        let rest = &s[byte(s, a)..];
                        Value::str(&rest[..byte(rest, b - a)])
                    }
                }
            }
            (Repeat, [v, Value::Int(n)]) => {
                let (s, n) = (text(v), *n);
                if n < 0 {
                    return panic(span, format!("cannot repeat a text {n} times"));
                }
                if s.is_empty() || n == 1 {
                    return Ok(v.clone());
                }
                let mut out = with_room((n as usize).checked_mul(s.len()), span)?;
                for _ in 0..n {
                    out.push_str(s);
                }
                Value::str_known(out, v.is_ascii())
            }
            (PadStart | PadEnd, [v, Value::Int(len), fill @ ..]) => {
                let s = text(v);
                let own = if v.is_ascii() { s.len() } else { s.chars().count() };
                // It is negative if there is nothing to add.
                let missing = len.saturating_sub(own as i64);
                if missing <= 0 {
                    return Ok(v.clone());
                }
                let fill = match fill {
                    [Value::Char(c)] => *c,
                    _ => ' ',
                };
                let room = (missing as usize).checked_mul(fill.len_utf8());
                let mut out = with_room(room.and_then(|n| n.checked_add(s.len())), span)?;
                if b == PadEnd {
                    out.push_str(s);
                }
                for _ in 0..missing {
                    out.push(fill);
                }
                if b == PadStart {
                    out.push_str(s);
                }
                Value::str_known(out, v.is_ascii() && fill.is_ascii())
            }
            (NaturalKeys, [s]) => {
                let (key, zeros) = natural::keys(text(s));
                Value::Tuple(share(vec![Value::bin(key), Value::bin(zeros)]))
            }
            (Parse(to), [s]) => parse(text(s), &self.prog.pool[to as usize]),

            (ArrGet, [Value::Arr(a), i]) => option(index(i, a.len(), span).ok().map(|i| a[i].clone())),
            (QueueFrom, [v]) => Value::Queue(share(items(v).iter().cloned().collect())),
            (HeapNew, []) => Value::arr(vec![]),
            (HeapLen, [v]) => Value::Int(heap::len(items(v)) as i64),
            (HeapFirst, [v]) => option(heap::first(items(v)).cloned()),
            (HeapToArr, [v, Value::Bool(highest_first)]) => {
                Value::arr(heap::sorted(items(v), *highest_first).into_iter().cloned().collect())
            }
            (QueueToArr, [v]) => part(v, 0..seq_len(v)),
            (ArrContains(_), [Value::Arr(a), v]) => {
                let found = a.contains(v);
                check_depth(span)?;
                Value::Bool(found)
            }
            (ArrSlice, [v, a, b]) => {
                let (a, b) = range(a, b, seq_len(v), span)?;
                part(v, a..b)
            }
            (SliceRange, [v, r]) => self.slice(v, ends(r), span)?,
            (SliceEnds(inclusive), [v, lo, hi @ ..]) => self.slice(v, (lo, hi.first(), inclusive), span)?,
            (Between, [v, r]) | (InRange, [r, v]) => Value::Bool(within(v, ends(r))),
            (ToSeq, [v]) => Value::Seq(share(match v.as_range() {
                Some((lo, hi, inclusive)) => Seq::Range(value::Range::new(lo, hi, inclusive)),
                None => Seq::Items(v.clone()),
            })),
            (TypeOf(place), [v]) => {
                let v = v.clone();
                self.type_of(place, &v)
            }
            (Attribute(adt), [v]) => option(self.attribute(v, adt)),
            (Attributes(adt), [v]) => self.all_attributes(v, adt),
            (FieldGet(asked), [f, v, module]) => option(self.field_get(f, v, asked, text(module), span)?),
            (FieldUnwrap(asked, at), [f, v, module]) => match self.field_get(f, v, asked, text(module), span)? {
                Some(v) => v,
                None => return panic(at, "unwrap on none"),
            },
            (FieldType, [f]) => {
                let f = f.clone();
                self.field_type(&f)
            }
            (TypeArgs, [t]) => {
                let t = t.clone();
                self.type_args(&t)
            }
            (TypeKind, [t]) => {
                let t = t.clone();
                self.type_kind(&t)
            }
            (ValueOf(id), [Value::Enum(_, i, _)]) => self.prog.adts[id as usize].values[*i as usize].clone(),
            (FromValue(id), [v]) => {
                let found = self.prog.adts[id as usize].by_value.get(v).cloned();
                check_depth(span)?;
                option(found)
            }
            (VariantOf, [t, v]) => self.variant_of(t, v, span)?,

            (Merge, arrs) => {
                let mut out = Vec::with_capacity(arrs.iter().map(|a| items(a).len()).sum());
                arrs.iter().for_each(|a| out.extend_from_slice(items(a)));
                Value::arr(out)
            }
            (Join, [Value::Arr(a), sep, ends @ ..]) => {
                let sep_text = text(sep);
                let (prefix, prefix_ascii) = ends.first().map_or(("", true), |p| (text(p), p.is_ascii()));
                let (suffix, suffix_ascii) = match ends {
                    [_, s] => (text(s), s.is_ascii()),
                    _ => ("", true),
                };
                let mut total = prefix.len() + suffix.len() + sep_text.len() * a.len().saturating_sub(1);
                let mut ascii = prefix_ascii && suffix_ascii && (a.len() <= 1 || sep.is_ascii());
                for v in a.iter() {
                    match v {
                        Value::Char(c) => {
                            total += c.len_utf8();
                            ascii &= c.is_ascii();
                        }
                        v => {
                            total += text(v).len();
                            ascii &= v.is_ascii();
                        }
                    }
                }
                let mut s = String::with_capacity(total);
                s.push_str(prefix);
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        s.push_str(sep_text);
                    }
                    match v {
                        Value::Char(c) => s.push(*c),
                        v => s.push_str(text(v)),
                    }
                }
                s.push_str(suffix);
                Value::str_known(s, ascii)
            }

            (MapGet, [Value::Map(m), k]) => {
                let found = m.get(k).cloned();
                check_depth(span)?;
                option(found)
            }
            (ContainsKey, [Value::Map(m), k]) => {
                let found = m.get(k).is_some();
                check_depth(span)?;
                Value::Bool(found)
            }
            (Keys, [Value::Map(m)]) => Value::arr(m.iter().map(|(k, _)| k.clone()).collect()),
            (Values, [Value::Map(m)]) => Value::arr(m.iter().map(|(_, v)| v.clone()).collect()),

            (Abs | WrappingAbs, [v]) => float_fn!(v, abs),
            // A zero and NaN stay as they are. Rust gives 1.0 or -1.0 for a zero.
            (Signum, [Value::F64(x)]) => Value::F64(if *x == 0.0 { *x } else { x.signum() }),
            (Min, [Value::F64(a), Value::F64(b)]) => Value::F64(a.min(*b)),
            (Max, [Value::F64(a), Value::F64(b)]) => Value::F64(a.max(*b)),
            (Min | Max, [a, c]) => {
                let less = a.compare(c).is_some_and(|o| o.is_lt());
                if less == (b == Min) { a.clone() } else { c.clone() }
            }
            (Clamp, [Value::F64(x), Value::F64(lo), Value::F64(hi)]) => {
                if lo.is_nan() || hi.is_nan() {
                    return panic(span, "cannot clamp with NaN bounds");
                }
                if lo > hi {
                    return panic(span, format!("cannot clamp from {lo} to {hi}, which is smaller"));
                }
                Value::F64(x.clamp(*lo, *hi))
            }
            (Clamp, [x, lo, hi]) => {
                if lo.compare(hi).is_none_or(|o| o.is_gt()) {
                    return panic(
                        span,
                        format!(
                            "cannot clamp from {} to {}, which is smaller",
                            shown(self.prog, lo),
                            shown(self.prog, hi)
                        ),
                    );
                }
                if x.compare(lo).is_some_and(|o| o.is_lt()) {
                    lo.clone()
                } else if x.compare(hi).is_some_and(|o| o.is_gt()) {
                    hi.clone()
                } else {
                    x.clone()
                }
            }
            (Pow | WrappingPow, [Value::F64(a), Value::F64(b)]) => Value::F64(a.powf(*b)),
            (Sqrt, [v]) => float_fn!(v, sqrt),
            (Cbrt, [v]) => float_fn!(v, cbrt),
            (Floor, [v]) => float_fn!(v, floor),
            (Ceil, [v]) => float_fn!(v, ceil),
            (Round, [v]) => float_fn!(v, round),
            (Trunc, [v]) => float_fn!(v, trunc),
            (Fract, [v]) => float_fn!(v, fract),
            (IsNan, [Value::F64(f)]) => Value::Bool(f.is_nan()),
            (IsInf, [Value::F64(f)]) => Value::Bool(f.is_infinite()),
            (IsFinite, [Value::F64(f)]) => Value::Bool(f.is_finite()),
            (IsZero, [Value::F64(f)]) => Value::Bool(*f == 0.0),
            (IsPositive, [Value::F64(f)]) => Value::Bool(*f > 0.0),
            (IsNegative, [Value::F64(f)]) => Value::Bool(*f < 0.0),
            (Exp, [v]) => float_fn!(v, exp),
            (Exp2, [v]) => float_fn!(v, exp2),
            (Ln, [v]) => float_fn!(v, ln),
            (Log, [a, b]) => float_fn2!(a, b, log),
            (Log2, [v]) => float_fn!(v, log2),
            (Log10, [v]) => float_fn!(v, log10),
            (Sin, [v]) => float_fn!(v, sin),
            (Cos, [v]) => float_fn!(v, cos),
            (Tan, [v]) => float_fn!(v, tan),
            (Asin, [v]) => float_fn!(v, asin),
            (Acos, [v]) => float_fn!(v, acos),
            (Atan, [v]) => float_fn!(v, atan),
            (Atan2, [a, b]) => float_fn2!(a, b, atan2),
            (Sinh, [v]) => float_fn!(v, sinh),
            (Cosh, [v]) => float_fn!(v, cosh),
            (Tanh, [v]) => float_fn!(v, tanh),
            (Hypot, [a, b]) => float_fn2!(a, b, hypot),
            (CopySign, [a, b]) => float_fn2!(a, b, copysign),
            (ToRadians, [v]) => float_fn!(v, to_radians),
            (ToDegrees, [v]) => float_fn!(v, to_degrees),
            _ => unreachable!("checked: arguments fit {b:?}"),
        };
        Ok(v)
    }
}

/// An error if what went through a value has stopped early.
#[inline(always)]
pub fn check_depth(span: Span) -> Result<(), Fail> {
    if deep::stopped() {
        return panic(span, TOO_DEEP);
    }
    Ok(())
}

fn sort(a: &mut [Value]) {
    // The items have one type, and the usual ones are sorted without generic dispatch.
    match a.first() {
        Some(Value::Int(..)) => a.sort_by_key(|v| match v {
            Value::Int(n) => *n,
            _ => unreachable!("checked: all items are integers"),
        }),
        Some(Value::F64(..)) => a.sort_by(|x, y| match (x, y) {
            (Value::F64(x), Value::F64(y)) => x.partial_cmp(y).unwrap_or_else(|| x.is_nan().cmp(&y.is_nan())),
            _ => unreachable!("checked: all items are floats"),
        }),
        Some(Value::Short(_) | Value::Str(_)) => a.sort_by(|x, y| text(x).cmp(text(y))),
        _ => a.sort_by(Value::sort_order),
    }
}

/// What was picked from a range, or an error that shows the range.
fn picked(prog: &Program, r: Result<Value, String>, range: &Value, span: Span) -> Result<Value, Fail> {
    r.or_else(|why| panic(span, format!("cannot pick from {}, as {why}", shown(prog, range))))
}

fn regex_match(prog: &Program, m: regex::MatchData, ascii: bool) -> Value {
    debug_assert_eq!(
        prog.adts[REGEX_MATCH as usize].names,
        ["text", "start", "end", "all_groups", "named_groups"]
    );
    let make = |s: String| {
        if ascii {
            Value::str_known(s, true)
        } else {
            Value::str(s)
        }
    };
    let groups = Value::arr(m.groups.into_iter().map(|g| option(g.map(&make))).collect());
    let mut named = OrdMap::default();
    for (k, v) in m.named {
        named.insert(Value::str(k), make(v));
    }
    Value::Struct(
        REGEX_MATCH,
        share(vec![
            make(m.text),
            int(m.start as i64),
            int(m.end as i64),
            groups,
            Value::Map(share(named)),
        ]),
    )
}

/// Trims Unicode `White_Space` bytes (`0x09..=0x0d`, `0x20`) from an ASCII string.
#[inline]
fn trim_ascii_unicode_ws(s: &str) -> &str {
    let bytes = s.as_bytes();
    let is_ws = |b: u8| matches!(b, b' ' | b'\t'..=b'\r');
    let mut start = 0;
    while start < bytes.len() && is_ws(bytes[start]) {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && is_ws(bytes[end - 1]) {
        end -= 1;
    }
    &s[start..end]
}

/// Parses an even-length hex string into bytes.
fn from_hex(s: &str) -> Result<Vec<u8>, String> {
    let (pairs, rest) = s.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return Err(format!("hex text must have an even length, found {}", s.len()));
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        match (nibble(hi), nibble(lo)) {
            (Some(hi), Some(lo)) => out.push((hi << 4) | lo),
            _ => return Err("not valid hex".into()),
        }
    }
    Ok(out)
}

/// Runs a built-in method that changes its receiver. It may move the arguments out.
pub fn change(prog: &Program, b: Builtin, recv: &mut Value, args: &mut [Value], span: Span) -> Result<Value, Fail> {
    use Builtin::*;
    match recv {
        Value::Short(_) | Value::Str(_) => match args.first() {
            Some(Value::Char(c)) => recv.append(c.encode_utf8(&mut [0; 4]), c.is_ascii()),
            _ => unreachable!("checked: only `push!` changes a str"),
        },
        Value::Bin(buf) => match b {
            Push => Rc::make_mut(buf).push(args[0].as_byte().or_else(|m| panic(span, m))?),
            BinAppend => {
                let more = args[0].as_bytes();
                if !more.is_empty() {
                    Rc::make_mut(buf).extend_from_slice(more);
                }
            }
            BinSet => {
                let i = index(&args[0], buf.len(), span)?;
                Rc::make_mut(buf)[i] = args[1].as_byte().or_else(|m| panic(span, m))?;
            }
            Clear => Rc::make_mut(buf).clear(),
            _ => unreachable!("checked: {b:?} belongs to bin"),
        },
        Value::Secret(s) => {
            let p = text(&args[0]);
            if !p.is_empty() {
                let s = Rc::make_mut(s);
                match b {
                    SecretPrepend => s.insert_str(0, p),
                    SecretAppend => s.push_str(p),
                    _ => unreachable!("checked: {b:?} belongs to secret"),
                }
            }
        }
        Value::Arr(a) => {
            let a = &mut **Rc::make_mut(a);
            match b {
                Push => a.push(take(&mut args[0])),
                ArrAppend => a.extend_from_slice(items(&args[0])),
                Pop => return Ok(option(a.pop())),
                Insert => {
                    let i = index(&args[0], a.len() + 1, span)?;
                    a.insert(i, take(&mut args[1]));
                }
                RemoveAt => return Ok(a.remove(index(&args[0], a.len(), span)?)),
                Sort => sort(a),
                SortByKeys => {
                    let keys = items(&args[0]);
                    let mut pairs: Vec<(&Value, Value)> = keys.iter().zip(a.drain(..)).collect();
                    pairs.sort_by(|x, y| x.0.sort_order(y.0));
                    a.extend(pairs.into_iter().map(|(_, v)| v));
                }
                Reverse => a.reverse(),
                PickBy => {
                    let mut bits = rand::Seeded::load(a);
                    let v = rand::pick(&mut bits, &args[0]);
                    a.clone_from_slice(&bits.store());
                    return picked(prog, v, &args[0], span);
                }
                Shuffle => rand::shuffle(&mut rand::System, a).or_else(|m| panic(span, m))?,
                ShuffleBy => {
                    let mut bits = rand::Seeded::load(items(&args[0]));
                    rand::shuffle(&mut bits, a).or_else(|m| panic(span, m))?;
                    return Ok(Value::arr(bits.store().into()));
                }
                Clear => a.clear(),
                _ => unreachable!("checked: {b:?} belongs to arr"),
            }
        }
        Value::Map(m) => {
            let m = &mut **Rc::make_mut(m);
            match b {
                RemoveKey => {
                    let v = m.remove(&args[0]);
                    check_depth(span)?;
                    return Ok(option(v));
                }
                Clear => *m = OrdMap::default(),
                _ => unreachable!("checked: {b:?} belongs to map"),
            }
        }
        // A `ds.Heap`.
        Value::Struct(_, heap) => {
            let [Value::Arr(all), Value::Int(added), Value::Bool(highest_first)] = &mut Rc::make_mut(heap)[..] else {
                unreachable!("these are its fields");
            };
            let all = &mut **Rc::make_mut(all);
            match b {
                HeapPush => {
                    let [item, key] = args else {
                        unreachable!("the item comes with its key");
                    };
                    let key = match take(key) {
                        Value::Missing => None,
                        key => Some(key),
                    };
                    heap::push(all, take(item), key, *added, *highest_first);
                    *added += 1;
                }
                HeapPop => return Ok(option(heap::pop(all, *highest_first))),
                _ => unreachable!("checked: {b:?} belongs to `ds.Heap`"),
            }
        }
        Value::Queue(q) => {
            let q = &mut **Rc::make_mut(q);
            match b {
                Push => q.push_back(take(&mut args[0])),
                PushFirst => q.push_front(take(&mut args[0])),
                Pop => return Ok(option(q.pop_back())),
                PopFirst => return Ok(option(q.pop_front())),
                Clear => q.clear(),
                _ => unreachable!("checked: `ds.card` uses no others"),
            }
        }
        _ => unreachable!("checked: only arr, map and queues have such methods"),
    }
    Ok(Value::Unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_fast_paths_match_unicode_for_all_ascii_bytes() {
        for b in 0u8..=127 {
            let c = b as char;
            assert_eq!(c.is_ascii_alphabetic(), c.is_alphabetic(), "byte {b:#x}");
            assert_eq!(c.is_ascii_alphanumeric(), c.is_alphanumeric(), "byte {b:#x}");
            assert_eq!(matches!(b, b' ' | b'\t'..=b'\r'), c.is_whitespace(), "byte {b:#x}");
            assert_eq!(c.is_ascii_uppercase(), c.is_uppercase(), "byte {b:#x}");
            assert_eq!(c.is_ascii_lowercase(), c.is_lowercase(), "byte {b:#x}");
            assert_eq!(c.to_ascii_uppercase(), one(c.to_uppercase()).unwrap(), "byte {b:#x}");
            assert_eq!(c.to_ascii_lowercase(), one(c.to_lowercase()).unwrap(), "byte {b:#x}");

            let wrapped = format!("{c}x{c}");
            assert_eq!(trim_ascii_unicode_ws(&wrapped), wrapped.trim(), "byte {b:#x}");
        }
    }
}

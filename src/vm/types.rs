//! Types shared by the checker and the interpreter.

use crate::ast::Mode;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntTy {
    /// The usual one, with 64 bits and a sign.
    Int,
    I128,
    U64,
    U128,
}

use IntTy::*;

impl IntTy {
    pub const ALL: [IntTy; 4] = [Int, I128, U64, U128];

    pub fn name(self) -> &'static str {
        match self {
            Int => "int",
            I128 => "i128",
            U64 => "u64",
            U128 => "u128",
        }
    }

    pub fn bits(self) -> u32 {
        match self {
            Int | U64 => 64,
            I128 | U128 => 128,
        }
    }

    /// The largest number, as it is stored.
    pub fn max(self) -> i128 {
        if self.signed() {
            i128::MAX >> (128 - self.bits())
        } else {
            (u128::MAX >> (128 - self.bits())) as i128
        }
    }

    pub fn signed(self) -> bool {
        matches!(self, Int | I128)
    }

    /// Cuts `v` down to this type's bits. A `u128` is kept as the `i128` with the same bits.
    pub fn wrap(self, v: i128) -> i128 {
        match self {
            Int => v as i64 as i128,
            U64 => v as u64 as i128,
            I128 | U128 => v,
        }
    }

    /// The bits of a stored value, without the ones that only extend its sign.
    pub fn bit_pattern(self, v: i128) -> u128 {
        v as u128 & (u128::MAX >> (128 - self.bits()))
    }

    /// The stored form of a number given as sign and magnitude, if it fits.
    pub fn join_parts(self, neg: bool, mag: u128) -> Option<i128> {
        if self == U128 {
            return (!neg || mag == 0).then_some(mag as i128);
        }
        let v = if neg {
            0i128.checked_sub_unsigned(mag)?
        } else {
            i128::try_from(mag).ok()?
        };
        (self.wrap(v) == v).then_some(v)
    }

    /// Sign and magnitude of a stored value.
    pub fn parts(self, v: i128) -> (bool, u128) {
        if self == U128 {
            (false, v as u128)
        } else {
            (v < 0, v.unsigned_abs())
        }
    }
}

/// What to write instead of a number type that other languages have.
pub fn other_number_type(name: &str) -> Option<&'static str> {
    Some(match name {
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "usize" | "integer" => "int",
        "f64" | "double" => "float",
        _ => return None,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Ty {
    Int(IntTy),
    F32,
    F64,
    Bool,
    Char,
    Str,
    Bin,
    Uuid,
    Dur,
    Instant,
    /// A text that `print` hides.
    Secret,
    Regex,
    #[default]
    Unit,
    /// The type of an expression that never finishes, such as `return`.
    Never,
    Arr(Rc<Ty>),
    Map(Rc<Ty>, Rc<Ty>),
    /// Two or more types.
    Tuple(Rc<[Ty]>),
    /// A struct or enum with its type arguments.
    Adt(u32, Rc<[Ty]>),
    /// A function. Whether a parameter passed by value is mutable does not matter to callers.
    Fn(Rc<[(Mode, Ty)]>, Rc<Ty>),
    /// `any Trait`, a runtime-erased value implementing the trait.
    Any(u32),
    /// A type parameter.
    Param(u32),
    /// A type still being inferred.
    Var(u32),
}

/// A type without its arguments. Trait methods are looked up by this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Head {
    Int(IntTy),
    F32,
    F64,
    Bool,
    Char,
    Str,
    Bin,
    Uuid,
    Dur,
    Instant,
    Secret,
    Regex,
    Arr,
    Map,
    Adt(u32),
}

impl Ty {
    pub fn head(&self) -> Option<Head> {
        Some(match self {
            Ty::Int(t) => Head::Int(*t),
            Ty::F32 => Head::F32,
            Ty::F64 => Head::F64,
            Ty::Bool => Head::Bool,
            Ty::Char => Head::Char,
            Ty::Str => Head::Str,
            Ty::Bin => Head::Bin,
            Ty::Uuid => Head::Uuid,
            Ty::Dur => Head::Dur,
            Ty::Instant => Head::Instant,
            Ty::Secret => Head::Secret,
            Ty::Regex => Head::Regex,
            Ty::Arr(_) => Head::Arr,
            Ty::Map(..) => Head::Map,
            Ty::Adt(id, _) => Head::Adt(*id),
            Ty::Unit | Ty::Never | Ty::Tuple(_) | Ty::Fn(..) | Ty::Any(_) | Ty::Param(_) | Ty::Var(_) => return None,
        })
    }
}

/// `option`, `result`, `seq` and `range` come first in the prelude, so their ids are fixed.
pub const OPTION: u32 = 0;
pub const RESULT: u32 = 1;
pub const SEQ: u32 = 2;
pub const RANGE: u32 = 3;
/// What `Type.of` gives, `task`, the attributes for JSON, and dynamic JSON values.
pub const TYPE: u32 = 4;
pub const FIELD: u32 = 5;
pub const VARIANT: u32 = 6;
pub const TASK: u32 = 7;
pub const JSON: u32 = 8;
pub const JSON_VALUE: u32 = 9;
pub const JSON_CASE: u32 = 10;
pub const REGEX_MATCH: u32 = 11;
pub const TYPE_KIND: u32 = 12;
pub const ONCE: u32 = 13;
pub const LAZY: u32 = 14;
/// Variants of `option`, `result`, and `Json.Value`.
pub const SOME: u32 = 0;
pub const NONE: u32 = 1;
pub const OK: u32 = 0;
pub const ERR: u32 = 1;
pub const JSON_NULL: u16 = 0;
pub const JSON_BOOL: u16 = 1;
pub const JSON_INT: u16 = 2;
pub const JSON_FLOAT: u16 = 3;
pub const JSON_STR: u16 = 4;
pub const JSON_ARR: u16 = 5;
pub const JSON_OBJ: u16 = 6;
/// The traits `Ord`, `Codec`, `Integer`, `Floating` and `Num`, which come first too, and then
/// those for operators.
pub const ORD: u32 = 0;
pub const CODEC: u32 = 1;
pub const INT: u32 = 2;
pub const FLOAT: u32 = 3;
pub const NUM: u32 = 4;
pub const EQ: u32 = 5;
pub const ADD: u32 = 6;
pub const SUB: u32 = 7;
pub const MUL: u32 = 8;
pub const DIV: u32 = 9;
pub const REM: u32 = 10;
pub const POW: u32 = 11;
pub const NEG: u32 = 12;
/// What a `for` can go through.
pub const ITER: u32 = 13;
/// `int` and `i128`. Only the prelude names it, for its `native` methods.
pub const SIGNED: u32 = 14;

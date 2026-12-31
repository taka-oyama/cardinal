//! The names of what is built in, and its types.

use super::*;

pub(super) fn is_function(name: &str) -> bool {
    !name.contains('.') && !name.starts_with("__") && natives::part(name).is_some()
}

/// Built-in functions, `nothing`, `self`, and the variants of `option` and `result`, which are used without
/// their type.
pub(super) fn is_reserved(name: &str) -> bool {
    is_function(name) || matches!(name, "some" | "none" | "ok" | "err" | "nothing" | "self")
}

/// Points out the lowercase form of a built-in name written as in Rust.
pub(super) fn rust_name(d: Diag, name: &str) -> Diag {
    match name {
        "Some" | "None" | "Ok" | "Err" | "Option" | "Result" | "Self" => {
            d.help(format!("write `{}`", name.to_lowercase()))
        }
        "JSON" | "json" => d.help("write `Json`"),
        "JsonValue" => d.help("write `Json.Value`"),
        "Duration" | "duration" => d.help("write `dur`"),
        "Instant" => d.help("write `instant`"),
        "Regex" | "RegExp" => d.help("write `regex`"),
        "Int" => d.help("write `Integer`"),
        "Float" | "Floating" => d.help("write `float`, which is the only type with decimals"),
        "Number" => d.help("write `Num`"),
        "Sortable" | "PartialOrd" | "Comparable" => d.help("write `Ord`"),
        "Codable" | "Serialize" | "Deserialize" => d.help("write `Codec`"),
        "Iterable" | "Iterator" | "IntoIterator" => d.help("write `Iter`"),
        "spawn" => d.help("write `spawn load($id)` or `spawn { .. }`"),
        _ => match other_number_type(name) {
            Some(now) => d.help(format!("write `{now}`")),
            None => d,
        },
    }
}

pub(super) fn option(t: Ty) -> Ty {
    Ty::Adt(OPTION, [t].into())
}

pub(super) fn seq(t: Ty) -> Ty {
    Ty::Adt(SEQ, [t].into())
}

pub(super) fn range(t: Ty) -> Ty {
    Ty::Adt(RANGE, [t].into())
}

pub(super) fn task(t: Ty) -> Ty {
    Ty::Adt(TASK, [t].into())
}

pub(super) fn result(t: Ty, e: Ty) -> Ty {
    Ty::Adt(RESULT, [t, e].into())
}

/// The error for a function that a built-in type does not have, which says how to make a value of it.
pub(super) fn no_type_fn(type_: &str, name: &ast::Ident) -> Option<Diag> {
    let help = match type_ {
        "uuid" => {
            "make one with `uuid.v4()`, `uuid.v7()`, `uuid.parse(..)`, `uuid.from_bin(..)` or `uuid.from_u128(..)`"
        }
        "bin" => {
            "make one with `b\"..\"`, `bin.new()`, `bin.from_arr(..)`, `bin.from_str(..)`, `bin.from_hex(..)` or `bin.from_base64(..)`"
        }
        "dur" => "make one with `5s`, `dur.from_secs($n)` or `dur.parse($text)`",
        "instant" => "make one with `#2026-12-27T12:00:00Z#`, `instant.now()` or `instant.parse($text)`",
        "secret" => "make one with `secret.new($text)`",
        "regex" => "make one with `/pattern/` or `regex.new($pattern)`",
        _ => return None,
    };
    let msg = format!("`{type_}` has no function `{}`", name.name);
    Some(Diag::new(name.span, msg).help(help))
}

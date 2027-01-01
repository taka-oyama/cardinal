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

/// Points out the built-in name for one that other languages have.
pub(super) fn foreign_name(d: Diag, name: &str) -> Diag {
    match name {
        "JSON" | "json" => d.help("write `Json`"),
        "JsonValue" => d.help("write `Json.Value`"),
        "Regex" | "RegExp" => d.help("write `regex`"),
        "Path" | "PathBuf" => d.help("write `path`"),
        "isize" | "usize" | "integer" => d.help("write `int`"),
        "double" => d.help("write `float`"),
        "PartialOrd" | "Comparable" => d.help("write `Ord`"),
        "Serialize" | "Deserialize" => d.help("write `Codec`"),
        "Iterator" | "IntoIterator" => d.help("write `Iter`"),
        "spawn" => d.help("write `spawn load($id)` or `spawn { .. }`"),
        "defer" => d.help("write `defer close($x)` or `defer { .. }`"),
        _ => d,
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
        "instant" => "make one with `i\"2026-12-27T12:00:00Z\"`, `instant.now()` or `instant.parse($text)`",
        "secret" => "make one with `secret.new($text)`",
        "regex" => "make one with `/pattern/` or `regex.new($pattern)`",
        "path" => "make one with `p\"..\"` or `path.new($text)`",
        _ => return None,
    };
    let msg = format!("`{type_}` has no function `{}`", name.name);
    Some(Diag::new(name.span, msg).help(help))
}

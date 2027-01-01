//! Canonicalization, joining, and ordering of `path` values.

use std::cmp::Ordering;

/// Non-empty path components other than `.`.
pub fn parts_of(text: &str) -> impl Iterator<Item = &str> {
    text.split('/').filter(|p| !p.is_empty() && *p != ".")
}

/// All components from the first folder on, with `/` first for an absolute path.
pub fn parts(text: &str) -> impl Iterator<Item = &str> {
    text.starts_with('/').then_some("/").into_iter().chain(parts_of(text))
}

/// Canonical form of a path: no `//`, no trailing `/`, no `.` between others.
pub fn canonicalize(text: &str) -> String {
    let mut joined = String::new();
    for (i, part) in parts_of(text).enumerate() {
        if i > 0 {
            joined.push('/');
        }
        joined.push_str(part);
    }
    if text.starts_with('/') {
        let mut out = String::with_capacity(joined.len() + 1);
        out.push('/');
        out.push_str(&joined);
        out
    } else if joined.is_empty() && !text.is_empty() {
        ".".into()
    } else {
        joined
    }
}

/// Joins `more` onto canonical `base`. A leading `/` in `more` never replaces `base`.
pub fn join(base: &str, more: &str) -> String {
    let own = if base == "." { "" } else { base };
    let mut more_joined = String::new();
    for (i, part) in parts_of(more).enumerate() {
        if i > 0 {
            more_joined.push('/');
        }
        more_joined.push_str(part);
    }
    if more_joined.is_empty() {
        return base.to_string();
    }
    if own.is_empty() || own == "/" {
        let mut out = String::with_capacity(own.len() + more_joined.len());
        out.push_str(own);
        out.push_str(&more_joined);
        out
    } else {
        let mut out = String::with_capacity(own.len() + 1 + more_joined.len());
        out.push_str(own);
        out.push('/');
        out.push_str(&more_joined);
        out
    }
}

/// Compares two paths component by component, so what is in a folder comes right after it.
pub fn cmp(a: &str, b: &str) -> Ordering {
    parts(a).cmp(parts(b))
}

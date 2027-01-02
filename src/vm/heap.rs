//! The items of a `ds.Heap`, lowest first or highest first. Equal ones come in the order in which they were added.
//!
//! They are in one arr as entries of two or three values. The first is what the entry is ordered by, its key, and the
//! second its number. For types without an `order` of their own, the key is the item itself. Others have the item as
//! a third value, and then all entries do. An entry at `i` comes before the ones at `2 * i + 1` and `2 * i + 2`.

use crate::value::Value;
use std::cmp::Ordering;
use std::mem::{forget, replace, take};

/// The number is twice how many items were added before, and 1 more in an entry of three values.
type Entry<const N: usize> = [Value; N];

/// Whether the entries have three values.
fn is_keyed(all: &[Value]) -> bool {
    matches!(all.get(1), Some(Value::Int(n)) if n & 1 == 1)
}

fn number<const N: usize>(e: &Entry<N>) -> i64 {
    match e[1] {
        Value::Int(n) => n,
        _ => unreachable!("an entry has its number here"),
    }
}

fn item<const N: usize>(e: &Entry<N>) -> &Value {
    &e[if N == 3 { 2 } else { 0 }]
}

#[inline(never)]
fn order<const N: usize>(a: &Entry<N>, b: &Entry<N>, highest_first: bool) -> Ordering {
    let by = a[0].sort_order(&b[0]);
    let by = if highest_first { by.reverse() } else { by };
    by.then_with(|| number(a).cmp(&number(b)))
}

/// Whether `a` comes before `b`.
#[inline(always)]
fn before<const N: usize>(a: &Entry<N>, b: &Entry<N>, highest_first: bool) -> bool {
    match (&a[0], &b[0]) {
        // The usual case.
        (Value::Int(x), Value::Int(y)) if x != y => (x < y) != highest_first,
        _ => order(a, b, highest_first).is_lt(),
    }
}

pub fn len(all: &[Value]) -> usize {
    all.len() / if is_keyed(all) { 3 } else { 2 }
}

pub fn first(all: &[Value]) -> Option<&Value> {
    all.get(if is_keyed(all) { 2 } else { 0 })
}

/// All items in their order.
pub fn sorted(all: &[Value], highest_first: bool) -> Vec<&Value> {
    fn sorted<const N: usize>(all: &[Value], highest_first: bool) -> Vec<&Value> {
        let mut all: Vec<&Entry<N>> = all.as_chunks().0.iter().collect();
        all.sort_unstable_by(|a, b| order(a, b, highest_first));
        all.into_iter().map(item).collect()
    }
    if is_keyed(all) {
        sorted::<3>(all, highest_first)
    } else {
        sorted::<2>(all, highest_first)
    }
}

/// Adds an item, with its key if that is not the item itself. `added` is how many were added before.
pub fn push(all: &mut Vec<Value>, item: Value, key: Option<Value>, added: i64, highest_first: bool) {
    let keyed = is_keyed(all);
    if key.is_none() && !keyed {
        return push_entry(all, [item, Value::Int(2 * added)], highest_first);
    }
    // Only some values of a type may have a key. An empty `arr` has none, for example.
    if !keyed {
        let old = take(all);
        for [item, number] in old.as_chunks().0 {
            let Value::Int(n) = number else {
                unreachable!("an entry has its number here")
            };
            all.extend([item.clone(), Value::Int(n + 1), item.clone()]);
        }
    }
    let key = key.unwrap_or_else(|| item.clone());
    push_entry(all, [key, Value::Int(2 * added + 1), item], highest_first);
}

fn push_entry<const N: usize>(all: &mut Vec<Value>, new: Entry<N>, highest_first: bool) {
    all.extend([const { Value::Unit }; N]);
    let all = all.as_chunks_mut().0;
    rise(all, new, all.len() - 1, highest_first);
}

/// Puts an entry in the free place `i`, or further up if it comes before the ones there.
fn rise<const N: usize>(all: &mut [Entry<N>], new: Entry<N>, mut i: usize, highest_first: bool) {
    while i > 0 {
        let above = (i - 1) / 2;
        if !before(&new, &all[above], highest_first) {
            break;
        }
        shift(all, above, i);
        i = above;
    }
    forget(replace(&mut all[i], new));
}

/// Moves an entry to a free place, so that its own gets free.
#[inline(always)]
fn shift<const N: usize>(all: &mut [Entry<N>], from: usize, to: usize) {
    let e = take_entry(&mut all[from]);
    // A free place holds nothing that must be freed.
    forget(replace(&mut all[to], e));
}

#[inline(always)]
fn take_entry<const N: usize>(e: &mut Entry<N>) -> Entry<N> {
    replace(e, [const { Value::Unit }; N])
}

pub fn pop(all: &mut Vec<Value>, highest_first: bool) -> Option<Value> {
    if is_keyed(all) {
        pop_entry::<3>(all, highest_first).map(|[_, _, item]| item)
    } else {
        pop_entry::<2>(all, highest_first).map(|[item, _]| item)
    }
}

fn pop_entry<const N: usize>(all: &mut Vec<Value>, highest_first: bool) -> Option<Entry<N>> {
    let entries = all.as_chunks_mut::<N>().0;
    let left = entries.len().checked_sub(1)?;
    let last = take_entry(&mut entries[left]);
    all.truncate(N * left);
    if left == 0 {
        return Some(last);
    }
    let entries = all.as_chunks_mut::<N>().0;
    let top = take_entry(&mut entries[0]);
    // The last entry mostly belongs far down. So the free place goes all the way to the bottom first, which
    // takes one comparison for each level instead of two.
    let mut i = 0;
    while 2 * i + 1 < left {
        let mut below = 2 * i + 1;
        if below + 1 < left && before(&entries[below + 1], &entries[below], highest_first) {
            below += 1;
        }
        shift(entries, below, i);
        i = below;
    }
    rise(entries, last, i, highest_first);
    Some(top)
}

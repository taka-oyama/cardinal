//! The items of a `ds.Heap`, lowest first or highest first. Equal ones come in the order in which they were added.
//!
//! They are in one arr with three values for each: its key, its number and the item itself. An entry at `i` comes
//! before the ones at `2 * i + 1` and `2 * i + 2`.

use crate::value::Value;
use std::cmp::Ordering;
use std::mem::take;

/// What the item is ordered by, or `Missing` if that is the item itself. Then how many were added before it, and
/// the item.
type Entry = [Value; 3];

fn entries(all: &[Value]) -> &[Entry] {
    all.as_chunks().0
}

fn key(e: &Entry) -> &Value {
    if let Value::Missing = e[0] { &e[2] } else { &e[0] }
}

fn order(a: &Entry, b: &Entry, highest_first: bool) -> Ordering {
    let by = key(a).sort_order(key(b));
    let by = if highest_first { by.reverse() } else { by };
    by.then_with(|| a[1].sort_order(&b[1]))
}

pub fn len(all: &[Value]) -> usize {
    entries(all).len()
}

pub fn first(all: &[Value]) -> Option<&Value> {
    entries(all).first().map(|e| &e[2])
}

/// All items in their order.
pub fn sorted(all: &[Value], highest_first: bool) -> Vec<&Value> {
    let mut all: Vec<&Entry> = entries(all).iter().collect();
    all.sort_unstable_by(|a, b| order(a, b, highest_first));
    all.into_iter().map(|e| &e[2]).collect()
}

pub fn push(all: &mut Vec<Value>, new: Entry, highest_first: bool) {
    all.extend(new);
    let all: &mut [Entry] = all.as_chunks_mut().0;
    let mut i = all.len() - 1;
    while i > 0 {
        let above = (i - 1) / 2;
        if order(&all[i], &all[above], highest_first).is_gt() {
            break;
        }
        all.swap(i, above);
        i = above;
    }
}

pub fn pop(all: &mut Vec<Value>, highest_first: bool) -> Option<Value> {
    let left: &mut [Entry] = all.as_chunks_mut().0;
    let last = left.len().checked_sub(1)?;
    left.swap(0, last);
    let item = take(&mut left[last][2]);
    all.truncate(3 * last);
    let all: &mut [Entry] = all.as_chunks_mut().0;
    let mut i = 0;
    loop {
        let mut below = 2 * i + 1;
        if below >= last {
            break;
        }
        if below + 1 < last && order(&all[below + 1], &all[below], highest_first).is_lt() {
            below += 1;
        }
        if order(&all[i], &all[below], highest_first).is_lt() {
            break;
        }
        all.swap(i, below);
        i = below;
    }
    Some(item)
}

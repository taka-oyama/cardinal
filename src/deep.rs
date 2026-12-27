//! Frees values that are nested very deeply.
//!
//! A value frees what it holds, which frees what that holds, and so on. For a list of millions of
//! linked nodes this would take more stack than there is. So everything that holds values is kept in
//! a `Deep`, which goes only `MAX_DEPTH` levels down and puts off the rest.

use crate::value::Value;
use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};

/// How many levels are freed by calls within calls. More would take more stack, but be no faster.
const MAX_DEPTH: u32 = 1000;

thread_local! {
    /// How many levels are being freed.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// What was put off, while something frees it.
    static REST: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) };
}

/// Something that holds values.
pub trait Holds {
    /// Moves all values out that could hold others. What stays must be cheap to free.
    fn empty(&mut self, out: &mut Vec<Value>);
}

impl Holds for Vec<Value> {
    fn empty(&mut self, out: &mut Vec<Value>) {
        out.extend(self.drain(..).filter(|v| !v.is_plain()));
    }
}

impl<T: Holds> Holds for RefCell<T> {
    fn empty(&mut self, out: &mut Vec<Value>) {
        self.get_mut().empty(out);
    }
}

#[derive(Debug)]
pub struct Deep<T: Holds>(ManuallyDrop<T>);

impl<T: Holds> Deep<T> {
    #[inline]
    pub fn new(inner: T) -> Deep<T> {
        Deep(ManuallyDrop::new(inner))
    }
}

impl<T: Holds> Drop for Deep<T> {
    #[inline]
    fn drop(&mut self) {
        let depth = DEPTH.get();
        if depth >= MAX_DEPTH {
            put_off(&mut *self.0);
        }
        DEPTH.set(depth + 1);
        // SAFETY: nothing uses it after this.
        unsafe { ManuallyDrop::drop(&mut self.0) };
        DEPTH.set(depth);
    }
}

/// Takes the values out of `inner`, to be freed later. The first one to do this sees to it: it frees
/// all that is put off until nothing is left.
#[cold]
#[inline(never)]
fn put_off(inner: &mut dyn Holds) {
    let first = REST.with_borrow_mut(|rest| {
        let first = rest.is_none();
        inner.empty(rest.get_or_insert_default());
        first
    });
    if !first {
        return;
    }
    let depth = DEPTH.replace(0);
    // Freeing a value may put off more, so the list cannot stay borrowed.
    while let Some(v) = REST.with_borrow_mut(|rest| rest.as_mut().and_then(Vec::pop)) {
        drop(v);
    }
    REST.set(None);
    DEPTH.set(depth);
}

impl<T: Holds> Deref for Deep<T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Holds> DerefMut for Deep<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Holds + Clone> Clone for Deep<T> {
    fn clone(&self) -> Deep<T> {
        Deep::new(T::clone(self))
    }
}

impl<T: Holds + PartialEq> PartialEq for Deep<T> {
    #[inline]
    fn eq(&self, other: &Deep<T>) -> bool {
        **self == **other
    }
}

impl<T: Holds + Hash> Hash for Deep<T> {
    fn hash<H: Hasher>(&self, h: &mut H) {
        T::hash(self, h);
    }
}

/// What a value shares with its copies.
pub type Shared<T> = std::rc::Rc<Deep<T>>;

#[inline]
pub fn share<T: Holds>(inner: T) -> Shared<T> {
    std::rc::Rc::new(Deep::new(inner))
}

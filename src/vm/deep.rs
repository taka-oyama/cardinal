//! Keeps values that are nested very deeply from running out of stack.
//!
//! A value frees what it holds, which frees what that holds, and so on. For a list of millions of
//! linked nodes this would take more stack than there is. So everything that holds values is kept in
//! a `Deep`, which goes only `MAX_DEPTH` levels down and puts off the rest.
//!
//! What else goes through a value, to show, compare or hash it, asks `stop` at each level. Once that
//! says so, it must return at once, with any result. Whoever started it then finds out with `stopped`
//! and drops the result.

use crate::value::Value;
use crate::vm::STACK_SIZE;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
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

/// How much of the thread's stack a program may use.
const STACK_LIMIT: usize = STACK_SIZE - (32 << 20);

thread_local! {
    /// The lowest address that the stack may reach. `STOPPED` once something went below it.
    static LOWEST: Cell<usize> = const { Cell::new(0) };
    /// What it was before.
    static LIMIT: Cell<usize> = const { Cell::new(0) };
}

const STOPPED: usize = usize::MAX;

/// Where the stack is.
#[inline(always)]
fn here() -> usize {
    let x = 0u8;
    &x as *const u8 as usize
}

/// Starts to count how much stack is used from here on.
pub fn start() {
    LIMIT.set(here().saturating_sub(STACK_LIMIT));
    LOWEST.set(LIMIT.get());
}

/// Whether there is too little stack left to go on.
#[inline]
pub fn is_low() -> bool {
    here() < LOWEST.get()
}

/// Whether to stop going through a value. After the first time, all of them stop.
#[inline(always)]
pub fn stop() -> bool {
    let low = is_low();
    if low {
        LOWEST.set(STOPPED);
    }
    low
}

/// Whether something has stopped since this was last asked, so that its result is wrong.
#[inline(always)]
pub fn stopped() -> bool {
    let stopped = has_stopped();
    if stopped {
        LOWEST.set(LIMIT.get());
    }
    stopped
}

/// The same, but it stays that way.
#[inline(always)]
pub fn has_stopped() -> bool {
    LOWEST.get() == STOPPED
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

impl Holds for VecDeque<Value> {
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

/// What a value shares with its copies.
pub type Shared<T> = std::rc::Rc<Deep<T>>;

#[inline]
pub fn share<T: Holds>(inner: T) -> Shared<T> {
    std::rc::Rc::new(Deep::new(inner))
}

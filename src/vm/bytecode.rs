//! What the compiler makes from a checked program, and the virtual machine runs.
//!
//! A running function has a row of registers. Its variables come first, one for
//! each slot, and after them the temporaries for values that are being worked out.

use crate::ast::BinOp;
use crate::ir::{Builtin, Pat, Program};
use crate::source::Span;

pub type Reg = u16;

/// Stands for a register that is not there.
pub const NO_REG: Reg = Reg::MAX;

pub struct Module<'p> {
    pub prog: &'p Program,
    /// In the order of `Program::fns`.
    pub fns: Vec<Code<'p>>,
    pub consts: Vec<Code<'p>>,
    /// Code that calls `main`, and where that call is.
    pub main: Option<(Code<'p>, Span)>,
    /// Code that calls each test.
    pub tests: Vec<Code<'p>>,
}

/// The code of one function. The virtual machine trusts that its registers are
/// below `regs`, that its jumps stay inside, and that it ends with a return.
#[derive(Default)]
pub struct Code<'p> {
    /// Shown in stack traces, or none for synthetic wrappers.
    pub name: Option<&'p str>,
    pub ops: Vec<Op>,
    /// The place in the source of each operation, for errors.
    pub spans: Vec<Span>,
    pub generator: bool,
    /// How many registers are variables. The rest are temporaries.
    pub slots: Reg,
    pub regs: usize,
    // What is too large for an operation, which refers to it by index.
    pub paths: Vec<Path>,
    pub formats: Vec<Vec<Piece>>,
    pub closures: Vec<Closure>,
    pub builtins: Vec<Builtin>,
    pub changes: Vec<Change>,
    pub traits: Vec<TraitMethod>,
    pub overlaps: Vec<Vec<(Path, bool)>>,
    pub pats: Vec<&'p Pat>,
    /// What the calls that change something have taken from where, by the number of the operation
    /// after the call. If the function stops with an error, this is put back.
    pub lent: Vec<(usize, Vec<(Reg, Path)>)>,
}

/// What to tell about how large a value is.
#[derive(Clone, Copy, Debug)]
pub enum Size {
    Len,
    IsEmpty,
    ByteLen,
}

/// Somewhere a value lives: a variable and the way into it.
#[derive(Clone, Debug)]
pub struct Path {
    pub root: Reg,
    pub steps: Vec<Step>,
}

#[derive(Clone, Copy, Debug)]
pub enum Step {
    Field(u32),
    /// The register that has the index.
    Index(Reg, Span),
}

pub enum Piece {
    Lit(String),
    /// The next register.
    Value,
}

pub struct Closure {
    pub func: u32,
    /// Registers outside and inside the closure.
    pub copies: Vec<(Reg, Reg)>,
    pub refs: Vec<(Reg, Reg)>,
}

/// A call of a built-in method that changes its receiver.
pub struct Change {
    pub builtin: Builtin,
    pub path: Path,
    pub args: Reg,
    pub count: Reg,
}

pub struct TraitMethod {
    pub trait_: u32,
    pub method: u32,
}

/// One operation. `to` is where a jump goes. Arguments and parts stand in
/// registers next to each other, of which `args` is the first.
///
/// An operation that uses up a temporary empties it, so that no copy of a
/// value is left behind that would keep the value shared.
#[derive(Clone, Copy, Debug)]
pub enum Op {
    /// Copies the value, which strings, arrs and the like then share.
    Copy {
        dst: Reg,
        src: Reg,
    },
    /// Moves the value and leaves nothing behind.
    Take {
        dst: Reg,
        src: Reg,
    },
    Clear {
        reg: Reg,
    },
    Unit {
        dst: Reg,
    },
    Missing {
        dst: Reg,
    },
    Bool {
        dst: Reg,
        value: bool,
    },
    /// A small integer literal, kept right in the operation.
    Int {
        dst: Reg,
        n: i32,
    },
    Lit {
        dst: Reg,
        lit: u32,
    },
    Const {
        dst: Reg,
        id: u32,
    },

    // Operators. Those ending in `Int` have a small literal on the right.
    Add {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Sub {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Mul {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Div {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Rem {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Pow {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    AddInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    SubInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    MulInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    /// The number is above zero, also for `RemInt`.
    DivInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    RemInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    // The same in an `unchecked`. The others never overflow.
    WrapAdd {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    WrapSub {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    WrapMul {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    WrapDiv {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    WrapPow {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    WrapAddInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    WrapSubInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    WrapMulInt {
        dst: Reg,
        a: Reg,
        n: i32,
    },
    Binary {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// `<`, `<=`, `>` or `>=` on values that may have an order of their own.
    Compare {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Neg {
        dst: Reg,
        a: Reg,
    },
    WrapNeg {
        dst: Reg,
        a: Reg,
    },
    /// The literal is a zero of the target type.
    Cast {
        dst: Reg,
        a: Reg,
        to: u32,
    },

    // Jumps. Those with `when` jump if the condition has that value.
    Jump {
        to: u32,
    },
    JumpIf {
        reg: Reg,
        when: bool,
        to: u32,
    },
    /// Jumps unless the call left out the parameter in `reg`.
    JumpGiven {
        reg: Reg,
        to: u32,
    },
    /// The same as `JumpEq` for values that `==` has to go through in full, see `Program::in_full`.
    JumpSame {
        when: bool,
        a: Reg,
        b: Reg,
        to: u32,
    },
    JumpEq {
        when: bool,
        a: Reg,
        b: Reg,
        to: u32,
    },
    JumpNe {
        when: bool,
        a: Reg,
        b: Reg,
        to: u32,
    },
    JumpLt {
        when: bool,
        a: Reg,
        b: Reg,
        to: u32,
    },
    JumpLe {
        when: bool,
        a: Reg,
        b: Reg,
        to: u32,
    },
    JumpGt {
        when: bool,
        a: Reg,
        b: Reg,
        to: u32,
    },
    JumpGe {
        when: bool,
        a: Reg,
        b: Reg,
        to: u32,
    },
    JumpEqInt {
        when: bool,
        a: Reg,
        n: i32,
        to: u32,
    },
    JumpNeInt {
        when: bool,
        a: Reg,
        n: i32,
        to: u32,
    },
    JumpLtInt {
        when: bool,
        a: Reg,
        n: i32,
        to: u32,
    },
    JumpLeInt {
        when: bool,
        a: Reg,
        n: i32,
        to: u32,
    },
    JumpGtInt {
        when: bool,
        a: Reg,
        n: i32,
        to: u32,
    },
    JumpGeInt {
        when: bool,
        a: Reg,
        n: i32,
        to: u32,
    },
    /// Jumps if the value is another variant.
    JumpVariant {
        src: Reg,
        variant: u16,
        to: u32,
    },
    /// Jumps if the value does not equal the literal.
    JumpLit {
        src: Reg,
        lit: u32,
        to: u32,
    },
    /// Jumps if the value does not fit the pattern, and else sets its variables.
    JumpPat {
        src: Reg,
        pat: u32,
        to: u32,
    },

    // Parts of values
    /// A field of a struct, or a part of a tuple or a variant.
    Part {
        dst: Reg,
        src: Reg,
        i: u16,
    },
    Index {
        dst: Reg,
        src: Reg,
        i: Reg,
    },
    /// `src[i][j]`. The next operation is not run, and has the place of the second index.
    IndexTwo {
        dst: Reg,
        src: Reg,
        i: Reg,
        j: Reg,
    },
    /// `src[i].field`
    IndexPart {
        dst: Reg,
        src: Reg,
        i: Reg,
        part: u16,
    },
    Skipped,
    Load {
        dst: Reg,
        path: u32,
    },
    /// Moves the value out.
    TakeFrom {
        dst: Reg,
        path: u32,
    },
    /// Stops the program if there is nothing at this place.
    Reach {
        path: u32,
    },
    /// Remembers that a loop took what it changes from a place, until `Unlend`.
    Lend {
        at: Reg,
        var: Reg,
        path: u32,
    },
    Unlend,
    /// `root[i] = val`
    SetIndex {
        root: Reg,
        i: Reg,
        val: Reg,
    },
    Set {
        path: u32,
        val: Reg,
    },
    /// `path op= val`
    Update {
        op: BinOp,
        /// In an `unchecked`.
        wraps: bool,
        path: u32,
        val: Reg,
    },

    // New values
    Arr {
        dst: Reg,
        args: Reg,
        count: Reg,
    },
    Tuple {
        dst: Reg,
        args: Reg,
        count: Reg,
    },
    /// The arguments are keys and values in turn.
    Map {
        dst: Reg,
        args: Reg,
        count: Reg,
    },
    Insert {
        map: Reg,
        key: Reg,
        val: Reg,
    },
    Struct {
        dst: Reg,
        args: Reg,
        count: Reg,
        id: u32,
    },
    Enum {
        count: u8,
        variant: u16,
        dst: Reg,
        args: Reg,
        id: u32,
    },
    Format {
        dst: Reg,
        args: Reg,
        format: u32,
    },
    /// Without an end if `hi` is `NO_REG`.
    Range {
        inclusive: bool,
        dst: Reg,
        lo: Reg,
        hi: Reg,
    },
    Closure {
        dst: Reg,
        closure: u32,
    },

    // Calls. The registers of the arguments become the first ones of the function. If
    // it changes some of them, `keep` is their number, and they are there afterwards.
    Call {
        keep: u8,
        dst: Reg,
        args: Reg,
        func: u32,
    },
    /// A direct call of a function that uses `yield`.
    CallGen {
        dst: Reg,
        args: Reg,
        func: u32,
    },
    CallValue {
        keep: u8,
        dst: Reg,
        args: Reg,
        func: Reg,
    },
    CallTrait {
        keep: u8,
        dst: Reg,
        args: Reg,
        method: u32,
    },
    /// Stops the program if two references that are passed to a call overlap.
    Overlap {
        refs: u32,
    },
    Size {
        what: Size,
        dst: Reg,
        src: Reg,
    },
    Builtin {
        count: u8,
        dst: Reg,
        args: Reg,
        builtin: u32,
    },
    Change {
        dst: Reg,
        change: u32,
    },
    /// `arr.push!(val)` on a variable.
    Push {
        arr: Reg,
        val: Reg,
    },
    /// Returns the value and empties the registers below `top`.
    Return {
        src: Reg,
        top: Reg,
    },
    ReturnUnit {
        top: Reg,
    },
    Yield {
        src: Reg,
    },
    /// Jumps with what is inside a `some` or an `ok`.
    Try {
        dst: Reg,
        src: Reg,
        to: u32,
    },

    // Loops. Each keeps its state in `at` and the register after it.
    /// Turns the ends of a range into that state, or jumps if it is empty.
    RangeStart {
        inclusive: bool,
        at: Reg,
        var: Reg,
        to: u32,
    },
    /// Jumps if there is another number.
    RangeNext {
        at: Reg,
        var: Reg,
        to: u32,
    },
    Iter {
        at: Reg,
    },
    /// Jumps if there is another item.
    Next {
        at: Reg,
        key: Reg,
        var: Reg,
        to: u32,
    },
    /// Like `Next`, but moves the item into the variable.
    RefNext {
        at: Reg,
        key: Reg,
        var: Reg,
        to: u32,
    },
    /// Moves it back.
    RefBack {
        at: Reg,
        var: Reg,
    },

    /// Stands after math that may overflow in a `checked`, which goes on at `to` then.
    OnOverflow {
        to: u32,
    },

    // Tests
    /// Stops the program. `a` and `b` are what to show.
    Fail {
        why: Why,
        a: Reg,
        b: Reg,
        msg: Reg,
    },
    /// Until `EndCatch` or `Uncatch`, an error goes on at `to`, and `dst` tells whether its
    /// message is the text in the register after it, if there is one there. That register
    /// gets an arr of notes. What the code had changed is undone, unless it `keeps` that.
    Catch {
        dst: Reg,
        keeps: bool,
        to: u32,
    },
    /// The code gave `src` instead of an error.
    EndCatch {
        dst: Reg,
        src: Reg,
    },
    Handle {
        step: HandleStep,
        top: Reg,
        to: u32,
    },
}

/// What changes about where an error goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleStep {
    /// The code of a `Catch` is left without an error.
    Uncatch,
    /// From now on, an error goes on at `to`, where the code of a `defer` begins. It can use the registers from
    /// `top` on.
    Defer,
    /// That code begins without an error.
    RunDeferred,
    /// It has ended. An error that it ran for goes on.
    EndDeferred,
}

/// What did not hold in an `assert`.
#[derive(Clone, Copy, Debug)]
pub enum Why {
    Plain,
    Compare,
    Is,
    Panics,
}

// Programs run through many of these, so their size matters.
const _: () = assert!(size_of::<Op>() == 12);

impl Op {
    pub fn target(&mut self) -> Option<&mut u32> {
        use Op::*;
        match self {
            Jump { to }
            | OnOverflow { to }
            | JumpIf { to, .. }
            | JumpGiven { to, .. }
            | JumpSame { to, .. }
            | JumpEq { to, .. }
            | JumpNe { to, .. }
            | JumpLt { to, .. }
            | JumpLe { to, .. }
            | JumpGt { to, .. }
            | JumpGe { to, .. }
            | JumpEqInt { to, .. }
            | JumpNeInt { to, .. }
            | JumpLtInt { to, .. }
            | JumpLeInt { to, .. }
            | JumpGtInt { to, .. }
            | JumpGeInt { to, .. }
            | JumpVariant { to, .. }
            | JumpLit { to, .. }
            | JumpPat { to, .. }
            | Try { to, .. }
            | RangeStart { to, .. }
            | RangeNext { to, .. }
            | Next { to, .. }
            | RefNext { to, .. }
            | Catch { to, .. }
            | Handle {
                step: HandleStep::Defer,
                to,
                ..
            } => Some(to),
            _ => None,
        }
    }
}

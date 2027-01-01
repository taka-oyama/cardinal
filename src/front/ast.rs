//! The syntax tree the parser produces.

use crate::source::Span;
use crate::types::Ty;
use std::fmt;
use std::rc::Rc;

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

impl Ident {
    /// This path with one more name at its end.
    pub fn join(&self, next: &Ident) -> Ident {
        Ident {
            name: format!("{}.{}", self.name, next.name),
            span: self.span.to(next.span),
        }
    }
}

/// A parsed file.
#[derive(Clone, Debug, Default)]
pub struct File {
    /// Its parts are joined, as in `shop.cart`. So are those of every other path.
    pub module: Option<Ident>,
    pub uses: Vec<Use>,
    pub items: Vec<Item>,
    /// Where the names are that follow a `.` at the start of a line, other than in an arm. The
    /// checker uses them to explain what such a line belongs to.
    pub dot_lines: Vec<u32>,
    /// Where each thing with attributes is, from the first of these to its end.
    pub attributed: Vec<Span>,
}

/// `use path`, one for each name in `use path.{..}`.
#[derive(Clone, Debug)]
pub struct Use {
    pub path: Ident,
    /// What the file calls it.
    pub name: Ident,
}

#[derive(Clone, Debug)]
pub struct TypeExpr {
    /// Empty for a tuple, whose parts are in `args`.
    pub name: String,
    pub args: Vec<TypeExpr>,
    /// The parameters and return type of `fn(..): ..`.
    pub func: Option<Box<FnType>>,
    /// `any Trait`, a runtime-erased trait object.
    pub any: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FnType {
    pub params: Vec<(Mode, TypeExpr)>,
    pub ret: Option<TypeExpr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryKind {
    /// `try` leaves the function.
    Plain,
    /// `try?` gives an `option`.
    Maybe,
    /// `try!` stops the program.
    Force,
}

impl TryKind {
    pub fn word(self) -> &'static str {
        match self {
            TryKind::Plain => "try",
            TryKind::Maybe => "try?",
            TryKind::Force => "try!",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Closure {
    pub params: Vec<ClosureParam>,
    pub ret: Option<TypeExpr>,
    /// Written as `|$x| ..`, so what is left out is inferred.
    pub short: bool,
    pub body: Expr,
    pub yields: bool,
}

/// See `Param` for `name` and `pat`.
#[derive(Clone, Debug)]
pub struct ClosureParam {
    pub name: Ident,
    pub pat: Option<Pat>,
    pub mode: Mode,
    pub ty: Option<TypeExpr>,
}

#[derive(Clone, Debug)]
pub struct Generic {
    pub name: Ident,
    pub bounds: Vec<TraitName>,
}

/// How a parameter is passed: `$p`, `@p` or `&@p`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mode {
    /// Then it is `mutable` too.
    pub by_ref: bool,
    /// Whether the function can change it, which callers only see for a reference.
    pub mutable: bool,
    /// A `fn(..)` that is not marked `deferred`: it is only used until the call ends.
    pub immediate: bool,
}

/// The name is empty for `_` and for a tuple that `pat` takes apart.
#[derive(Clone, Debug)]
pub struct Param {
    pub name: Ident,
    pub pat: Option<Pat>,
    pub mode: Mode,
    pub ty: TypeExpr,
    /// What it is if a call leaves it out.
    pub default: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct Fn {
    /// From its first word after the attributes to the end of its signature, as in the other items that have
    /// this. Empty for a function that no file writes out.
    pub head: Span,
    /// As in `Item::Struct`.
    pub attributes: Vec<Expr>,
    /// Marked `pub`, as in the other items that have this.
    pub public: bool,
    /// Where it is marked `over`, as it replaces the default of a trait.
    pub over: Option<Span>,
    /// Where it is marked `native`, as its code is in Rust. Only what comes with the interpreter has some.
    pub native: Option<Span>,
    pub name: Ident,
    pub generics: Vec<Generic>,
    pub self_mode: Option<(Mode, Span)>,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub body: Option<Block>,
    /// Whether the body uses `yield`.
    pub yields: bool,
}

#[derive(Clone, Debug)]
pub enum Item {
    Struct {
        head: Span,
        /// The values in `#[..]` in front of it, as in all others that have this.
        attributes: Vec<Expr>,
        public: bool,
        name: Ident,
        generics: Vec<Generic>,
        fields: Vec<Field>,
        members: Members,
    },
    Enum {
        head: Span,
        attributes: Vec<Expr>,
        public: bool,
        name: Ident,
        generics: Vec<Generic>,
        /// The type of the values that its variants stand for, as in `enum Status: int`. Its members
        /// then hold `value` and `from`, which have no body.
        backing: Option<TypeExpr>,
        variants: Vec<Variant>,
        members: Members,
    },
    Trait {
        head: Span,
        attributes: Vec<Expr>,
        public: bool,
        name: Ident,
        /// Only the prelude has a trait with some, `Iter<T>`.
        generics: Vec<Generic>,
        fns: Vec<Fn>,
    },
    /// `extend str impl Slug { .. }`. Only the prelude has some without a trait, for the types that no
    /// file declares.
    Extend {
        head: Span,
        generics: Vec<Generic>,
        target: TypeExpr,
        members: Members,
    },
    Fn(Fn),
    /// `test("name") { .. }`, as a function whose name is the text.
    Test(Fn),
    Const(Const),
}

/// What a type has besides its fields or variants, or what an `extend` adds to it.
#[derive(Clone, Debug, Default)]
pub struct Members {
    pub traits: Vec<TraitName>,
    pub consts: Vec<Const>,
    /// Those of the traits stand among them.
    pub fns: Vec<Fn>,
}

/// A trait after `impl`, as in `struct Player impl Ord<int> { .. }`, or as a bound.
#[derive(Clone, Debug)]
pub struct TraitName {
    /// Its span covers the form too.
    pub name: Ident,
    /// The type in `Codec<str>`. Of the bounds, only `Iter<str>` has one.
    pub form: Option<TypeExpr>,
}

/// A variable as it is written. Its `$` or `@` says whether it can change.
pub fn show_var(name: &str, mutable: bool) -> String {
    format!("{}{name}", if mutable { '@' } else { '$' })
}

impl fmt::Display for TypeExpr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let list = |parts: Vec<String>| parts.join(", ");
        let args = || list(self.args.iter().map(TypeExpr::to_string).collect());
        if let Some(func) = &self.func {
            let params = func.params.iter().map(|(mode, t)| match mode.by_ref {
                true => format!("&@{t}"),
                false if t.func.is_some() && !mode.immediate => format!("deferred {t}"),
                false => t.to_string(),
            });
            write!(f, "fn({})", list(params.collect()))?;
            return func.ret.iter().try_for_each(|t| write!(f, ": {t}"));
        }
        let prefix = if self.any { "any " } else { "" };
        match (self.name.is_empty(), self.args.is_empty()) {
            (true, _) => write!(f, "({})", args()),
            (_, true) => write!(f, "{prefix}{}", self.name),
            _ => write!(f, "{prefix}{}<{}>", self.name, args()),
        }
    }
}

impl fmt::Display for TraitName {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &self.form {
            Some(form) => write!(f, "{}<{form}>", self.name.name),
            None => write!(f, "{}", self.name.name),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Field {
    pub head: Span,
    pub attributes: Vec<Expr>,
    pub public: bool,
    /// `pub(ro)`: other modules can read it, but not set or change it. Then it is `public` too.
    pub only_read: bool,
    /// `ro`: nobody can change it.
    pub fixed: bool,
    pub name: Ident,
    pub ty: TypeExpr,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub head: Span,
    pub attributes: Vec<Expr>,
    pub name: Ident,
    pub types: Vec<TypeExpr>,
    /// A function without a body that has its fields as parameters, if they have names.
    pub make: Option<Box<Fn>>,
    /// What it stands for, which every variant has if the enum has a `backing`, and no other.
    pub value: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct Const {
    /// Without the value.
    pub head: Span,
    pub attributes: Vec<Expr>,
    pub public: bool,
    pub name: Ident,
    pub ty: TypeExpr,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    /// `pat` is a variable or a tuple of patterns.
    Let {
        pat: Pat,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    /// `defer { .. }` or `defer f(..)`, which runs at the end of the block.
    Defer {
        code: Expr,
        /// That of the word.
        span: Span,
    },
    Expr(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Debug)]
pub struct Arg {
    /// The parameter it is for, in `name: value`.
    pub name: Option<Ident>,
    pub by_ref: bool,
    pub expr: Expr,
}

/// An item of `[..]`, or with `..` in front all the items of another `arr`.
#[derive(Clone, Debug)]
pub struct ArrItem {
    pub spread: bool,
    pub expr: Expr,
}

#[derive(Clone, Debug)]
pub enum Piece {
    Lit(String),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub struct Arm {
    pub pat: Pat,
    pub guard: Option<Expr>,
    pub body: Expr,
}

#[derive(Clone, Debug)]
pub struct Pat {
    pub kind: PatKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum PatKind {
    Wild,
    Var {
        name: String,
        mutable: bool,
    },
    /// `&@x`, which only a loop can have.
    Ref(String),
    Int {
        value: u128,
        neg: bool,
        ty: Option<Ty>,
    },
    /// Only as an end of a range.
    Float(f64),
    /// At least one end is given.
    Range {
        lo: Option<Box<Pat>>,
        hi: Option<Box<Pat>>,
        inclusive: bool,
    },
    Bool(bool),
    Char(char),
    Str(String),
    Bin(Vec<u8>),
    Path(String),
    Instant(i128),
    Regex(Rc<crate::regex::Regex>),
    Variant {
        enum_: Option<Ident>,
        /// Whether it is written `.name`.
        dot: bool,
        name: Ident,
        /// Each with the field it is for, in `name: pattern`. None without parentheses.
        args: Option<Vec<(Option<Ident>, Pat)>>,
    },
    Tuple(Vec<Pat>),
    Or(Vec<Pat>),
}

#[derive(Clone, Debug)]
pub enum Iter {
    Value(Expr),
    Ref(Expr),
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    /// A number, and the type it ends in, as in `5u8`.
    Int(u128, Option<Ty>),
    Float(f64),
    /// `250ms`, in nanoseconds.
    Duration(i128),
    /// `i"2026-12-27T12:00:00Z"`, in nanoseconds since 1970.
    Instant(i128),
    /// `/\d+/i`, compiled when lexed.
    Regex(Rc<crate::regex::Regex>),
    Bool(bool),
    Char(char),
    Str(Vec<Piece>),
    Bin(Vec<u8>),
    /// `p"photos/cat.png"`, already canonicalized.
    Path(String),
    Var {
        name: String,
        mutable: bool,
    },
    /// A bare name: a constant, a function or a variant such as `none`. In front of a
    /// `.`, it can also be a type or a module, which only the checker can tell.
    Name(String),
    Arr(Vec<ArrItem>),
    Tuple(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Struct(Ident, Vec<(Ident, Expr)>),
    /// `$value with { field: expr, .. }`
    With(Box<Expr>, Vec<(Ident, Expr)>),
    /// `name(..)`
    Call {
        name: Ident,
        targs: Vec<TypeExpr>,
        args: Vec<Arg>,
    },
    /// A call of a value that holds a function.
    CallValue(Box<Expr>, Vec<Arg>),
    Closure(Box<Closure>),
    /// `spawn { .. }` or `spawn f(..)`, as a closure without parameters. Its body is the block or the call.
    Spawn(Box<Closure>),
    Method {
        recv: Box<Expr>,
        name: Ident,
        targs: Vec<TypeExpr>,
        args: Vec<Arg>,
    },
    Field(Box<Expr>, Ident),
    /// `.name` or `.name(..)`, a variant of the enum that is expected here.
    Variant(Ident, Option<Vec<Arg>>),
    Index(Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    /// `value is pattern`
    Is(Box<Expr>, Pat),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `lo...hi`, `lo..<hi` without its end, or `lo...` that goes on.
    Range {
        lo: Box<Expr>,
        hi: Option<Box<Expr>>,
        inclusive: bool,
    },
    Cast(Box<Expr>, TypeExpr),
    Try(TryKind, Box<Expr>),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    Match(Box<Expr>, Vec<Arm>),
    Block(Block),
    Loop(Option<Ident>, Block),
    While(Option<Ident>, Box<Expr>, Block),
    For {
        label: Option<Ident>,
        /// For a `map`, a pair of patterns for the key and the value.
        pat: Pat,
        iter: Box<Iter>,
        body: Block,
    },
    Return(Option<Box<Expr>>),
    Yield(Box<Expr>),
    /// The label of the loop to leave, and the value a `loop` gives.
    Break(Option<Ident>, Option<Box<Expr>>),
    Continue(Option<Ident>),
    Assign {
        target: Box<Expr>,
        op: Option<BinOp>,
        value: Box<Expr>,
    },
    /// `_ = value`.
    Ignore(Box<Expr>),
}

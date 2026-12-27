//! The syntax tree the parser produces.

use crate::source::Span;
use crate::types::Ty;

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
    /// The parameters and return type of `fn(..) -> ..`.
    pub func: Option<Box<FnType>>,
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
    pub bounds: Vec<Ident>,
}

/// How a parameter is passed: `$p`, `@p`, `&$p` or `&@p`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub by_ref: bool,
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
    /// As in `Item::Struct`. Only a function at the top level of a file can have them.
    pub attributes: Vec<Expr>,
    /// Marked `pub`, as in the other items that have this.
    pub public: bool,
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
        /// The values in `#[..]` in front of it, as in the fields and variants that have this.
        attributes: Vec<Expr>,
        public: bool,
        name: Ident,
        generics: Vec<Generic>,
        fields: Vec<Field>,
        members: Members,
    },
    Enum {
        attributes: Vec<Expr>,
        public: bool,
        name: Ident,
        generics: Vec<Generic>,
        variants: Vec<Variant>,
        members: Members,
    },
    Trait {
        public: bool,
        name: Ident,
        fns: Vec<Fn>,
    },
    /// An `impl` outside of the type. `members` is the one trait it is for.
    Impl {
        generics: Vec<Generic>,
        target: TypeExpr,
        members: Members,
        /// Without a trait. Only the prelude has these, for the types that no file declares.
        plain: bool,
    },
    Fn(Fn),
    /// `test("name") { .. }`, as a function whose name is the text.
    Test(Fn),
    Const(Const),
}

/// What a type has besides its fields or variants.
#[derive(Clone, Debug, Default)]
pub struct Members {
    pub consts: Vec<Const>,
    pub fns: Vec<Fn>,
    pub impls: Vec<Impl>,
}

/// `impl Sortable<i64> { .. }` in a type, or `impl Sortable<i64> for Player { .. }` outside of it.
#[derive(Clone, Debug)]
pub struct Impl {
    pub trait_: Ident,
    /// The type in `Codable<str>`.
    pub form: Option<TypeExpr>,
    pub fns: Vec<Fn>,
    /// Where it says which type it is for, or the trait if it stands in the type.
    pub span: Span,
    pub inside: bool,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub attributes: Vec<Expr>,
    pub public: bool,
    pub name: Ident,
    pub ty: TypeExpr,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub attributes: Vec<Expr>,
    pub name: Ident,
    pub types: Vec<TypeExpr>,
}

#[derive(Clone, Debug)]
pub struct Const {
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
    Expr(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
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
    /// `&$x` or `&@x`, which only a loop can have.
    Ref {
        name: String,
        mutable: bool,
    },
    Int {
        value: u128,
        neg: bool,
        ty: Option<Ty>,
    },
    /// Only as an end of a range.
    Float(f64, Option<Ty>),
    /// At least one end is given.
    Range {
        lo: Option<Box<Pat>>,
        hi: Option<Box<Pat>>,
        inclusive: bool,
    },
    Bool(bool),
    Char(char),
    Str(String),
    Variant {
        enum_: Option<Ident>,
        /// Whether it is written `.name`.
        dot: bool,
        name: Ident,
        args: Vec<Pat>,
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
    Float(f64, Option<Ty>),
    Bool(bool),
    Char(char),
    Str(Vec<Piece>),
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
    /// `name(..)`
    Call {
        name: Ident,
        targs: Vec<TypeExpr>,
        args: Vec<Arg>,
    },
    /// A call of a value that holds a function.
    CallValue(Box<Expr>, Vec<Arg>),
    Closure(Box<Closure>),
    Method {
        recv: Box<Expr>,
        name: Ident,
        targs: Vec<TypeExpr>,
        args: Vec<Arg>,
    },
    Field(Box<Expr>, Ident),
    /// `.name` or `.name(..)`, a variant of the enum that is expected here.
    Variant(Ident, Vec<Arg>),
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

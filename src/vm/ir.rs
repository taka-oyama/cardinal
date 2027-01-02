//! The checked program: names are resolved to slots and ids, and types are gone.

use crate::ast::BinOp;
use crate::http::Http;
use crate::source::Span;
use crate::types::{Head, IntTy, Ty};
use crate::value::{OrdMap, Value};
use std::collections::HashMap;

pub struct Program {
    pub adts: Vec<AdtInfo>,
    pub fns: Vec<Func>,
    /// Functions that implement a trait for a type, in the trait's order.
    pub impls: HashMap<(u32, Head), Vec<u32>>,
    pub consts: Vec<(Expr, u32)>,
    /// Literals, referred to by index.
    pub pool: Vec<Value>,
    /// What `Json.decode` makes. They refer to each other by index.
    pub shapes: Vec<Shape>,
    /// What `Type.of` tells about.
    pub types: Vec<TypeInfo>,
    /// Where the structs and enums start in them, for a value whose type only the run can tell.
    pub first_adt_type: u32,
    /// The types that `get` of a field is called with.
    pub asked: Vec<Ty>,
    /// For each `==` on values that hold others: whether it goes through all of them, even if both
    /// sides share their data. It has to if there can be a NaN or a type with an `==` of its own.
    pub in_full: Vec<bool>,
    /// Whether a type has an `==` of its own.
    pub own_equal: bool,
    /// The routes, if the program uses the module `http`.
    pub http: Option<Http>,
    /// Whether it names `http.Client` or `http.Session`.
    pub sessions: bool,
    /// The function and a call of it.
    pub main: Option<(u32, Call)>,
    pub tests: Vec<Test>,
    /// Spans below this offset are in the prelude.
    pub user_start: u32,
}

/// How to read a value of a type that is `Codec`.
#[derive(Clone, Debug)]
pub enum Shape {
    Unit,
    Bool,
    Int(IntTy),
    F64,
    Char,
    Str,
    Bin,
    Uuid,
    Dur,
    Instant,
    Secret,
    Path,
    JsonValue,
    Option(u32),
    Arr(u32),
    Map(u32, u32),
    Tuple(Vec<u32>),
    /// The type and its fields.
    Struct(u32, Vec<u32>),
    /// The type, and for each variant its values and the function that fills in its defaults, if it
    /// has some.
    Enum(u32, Vec<(Vec<u32>, Option<u32>)>),
    /// An enum that is written as its values, and how to read one of those.
    Valued(u32, u32),
    /// Another shape, and the function that turns it into the value or an error.
    As(u32, u32),
}

pub struct Test {
    /// The place of its file in the program.
    pub file: usize,
    pub name: String,
    pub func: u32,
    pub call: Call,
}

/// How `print` writes a struct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Fields,
    /// As a day. The one field holds days since 1970.
    Date,
    /// As a day and a time. The fields are those of `zone::Zoned`.
    DateTime,
    /// As the text in the one field.
    TimeZone,
    /// As in the program, `1...5`.
    Range,
    /// As an address. The fields are those of `uri::Uri`.
    Uri,
    /// As its fields, but without what is secret in its headers, and without private fields that are not set.
    Http,
    /// As its fields, but without what is secret in an `http.Client` or `http.Cookie`.
    Hiding,
    /// As a list with its name in front. The one field is a `map` whose keys are the items.
    Set,
    /// The same, but the field holds a `Value::Queue`.
    Queue,
    /// The same, but the fields are those of `ds.Heap`.
    Heap,
}

pub struct AdtInfo {
    pub look: Look,
    /// Its own `==`, from `Eq`.
    pub equal: Option<u32>,
    pub name: String,
    pub is_enum: bool,
    /// Field names of a struct, or variant names of an enum.
    pub names: Vec<String>,
    /// What these are called in JSON, unless they are left out.
    pub keys: Vec<Option<String>>,
    /// Whether they are fields without `pub`.
    pub private: Vec<bool>,
    /// What the names of its module start with.
    pub module: String,
    /// The constants that are its attributes, and their structs or enums.
    pub attributes: Vec<(u32, u32)>,
    /// Those of each field or variant.
    pub member_attributes: Vec<Vec<(u32, u32)>>,
    /// The fields of each variant.
    pub fields: Vec<Named>,
    /// What the variants stand for, if they have values, and the variant for each of these.
    pub values: Vec<Value>,
    pub by_value: OrdMap,
}

/// The fields of a variant. All of this is empty if they have no names.
#[derive(Clone, Default)]
pub struct Named {
    pub names: Vec<String>,
    /// What these are called in JSON. None of them is left out.
    pub keys: Vec<Option<String>>,
    /// Whether they have a default.
    pub optional: Vec<bool>,
}

/// What kind of non-ADT type a `TypeInfo::Plain` represents.
#[derive(Clone)]
pub enum TypeKindInfo {
    Primitive,
    Arr(u32),
    Map(u32, u32),
    Tuple(Vec<u32>),
    Fn { params: Vec<u32>, ret: u32 },
    Trait,
}

/// What `Type.of` tells about.
pub enum TypeInfo {
    /// The type of the value that it is called with.
    OfValue,
    /// A type without fields or variants, with its type arguments and kind.
    Plain {
        name: String,
        args: Vec<u32>,
        kind: TypeKindInfo,
    },
    /// A struct or an enum with its type arguments and the `(ty, type_name, type_place)` of each variant's fields.
    /// The fields of a struct are in the first element of `fields`.
    Adt {
        id: u32,
        args: Vec<u32>,
        fields: Vec<Vec<(Ty, String, u32)>>,
    },
}

#[derive(Clone)]
pub struct Func {
    /// Shown in stack traces, or none for compiler-generated wrappers.
    pub name: Option<String>,
    /// Whether a call gives a `seq` that runs the body when looped over.
    pub generator: bool,
    /// A closure in an `unchecked`.
    pub wraps: bool,
    /// Whether it is the program's own, and not from the prelude.
    pub user: bool,
    pub slots: u32,
    /// Which variables may hold an `http.Session`. Only for programs that use `http`.
    pub held: Vec<bool>,
    pub body: Expr,
}

/// Somewhere a value lives: a variable and the way into it.
#[derive(Clone, Debug)]
pub struct Place {
    pub slot: u32,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug)]
pub enum Step {
    Field(u32),
    Index(Expr, Span),
}

#[derive(Clone, Debug)]
pub enum Arg {
    Value(Expr),
    Ref { place: Place, mutable: bool },
}

#[derive(Clone, Debug)]
pub enum Pat {
    Wild,
    Bind(u32),
    Lit(u32),
    /// A constant that is no literal.
    Const(u32),
    /// A compiled regex literal in `Program::pool`, matching a `str`.
    Regex(u32),
    /// A compiled regex constant in `consts`, matching a `str`.
    ConstRegex(u32),
    /// The literals at its ends, and whether the last one belongs to it.
    Range(Option<u32>, Option<u32>, bool),
    Variant(u32, Vec<Pat>),
    Tuple(Vec<Pat>),
    Or(Vec<Pat>),
}

/// Where the parts of a tuple go in `(@a, @b) = ..`.
#[derive(Clone, Debug)]
pub enum Dest {
    Place(Place),
    Parts(Vec<Dest>),
    Skip,
}

#[derive(Clone, Debug)]
pub enum Piece {
    Lit(String),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub struct Call {
    pub args: Vec<Arg>,
    /// The order in which they are worked out, if it is another one.
    pub order: Vec<u32>,
    /// Whether two reference arguments may overlap, which only the run can tell.
    pub check_overlap: bool,
    /// Whether only the run can tell if an argument is left out, see `Expr::Default`.
    pub maybe_left_out: bool,
    /// What the type parameters are, for `check::versions`.
    pub types: Option<u32>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Capture {
    /// The slot outside the closure, and the one inside.
    pub from: u32,
    pub to: u32,
    /// Whether the closure changes the variable itself, instead of having a copy.
    pub by_ref: bool,
}

#[derive(Clone, Debug)]
pub struct For {
    /// What is looped over.
    pub span: Span,
    pub key: Option<u32>,
    pub var: u32,
    pub body: Expr,
}

/// A call of a function whose code is put in its place, see `inline`.
#[derive(Clone, Debug)]
pub struct Inline {
    /// Its parameters, in the order in which they are worked out.
    pub lets: Vec<(u32, Expr)>,
    pub body: Expr,
    /// Variables to empty in the end, so that what they hold is not shared for longer than needed.
    pub clear: Vec<u32>,
    pub wraps: bool,
    /// Whether it has a `return` or a `try`, which only leave this code.
    pub returns: bool,
}

#[derive(Clone, Debug, Default)]
pub enum Expr {
    #[default]
    Unit,
    /// An omitted optional argument.
    Missing,
    Lit(u32),
    Const(u32),
    Load(Place),
    Interp(Vec<Piece>),
    Arr(Vec<Expr>),
    Tuple(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Struct(u32, Vec<(u32, Expr)>),
    Variant(u32, u32, Vec<Expr>),
    Field(Box<Expr>, u32),
    Index(Box<Expr>, Box<Expr>, Span),
    Call(u32, Box<Call>),
    Inline(Box<Inline>),
    /// Gives the parameter in this slot its default, if the call left it out. It is `Unit` then,
    /// which no other argument is, unless its type has no other value.
    Default(u32, Box<Expr>),
    CallValue(Box<Expr>, Box<Call>),
    /// A function and the variables outside it that it uses.
    Closure(u32, Vec<Capture>),
    /// Trait, method and arguments. The first argument's type picks the function.
    TraitCall(u32, u32, Box<Call>),
    Builtin(Builtin, Vec<Expr>, Span),
    /// A built-in method that changes its receiver.
    BuiltinMut(Builtin, Place, Vec<Expr>, Span),
    Binary(BinOp, Box<Expr>, Box<Expr>, Span),
    /// `<`, `<=`, `>` or `>=` on values that may have an order of their own, from `Ord`. Or `==` or
    /// `!=` on values that hold others, with the place in `Program::in_full`.
    Compare(BinOp, Box<Expr>, Box<Expr>, Option<u32>, Span),
    /// A `seq` of the numbers in a range. The range itself is a `Struct`.
    Range(Box<Expr>, Option<Box<Expr>>, bool),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    /// Whether the value fits the pattern, whose variables are set if it does.
    Is(Box<Expr>, Pat),
    /// A condition that must hold, and what to say if it does not.
    Assert(Box<Expr>, Option<Box<Expr>>, Span),
    /// Whether the code stops with an error, whose message must be the text.
    Panics(Box<Expr>, Option<Box<Expr>>),
    /// The same for any error. What the code had changed until then stays changed.
    Caught(Box<Expr>),
    Neg(Box<Expr>, Span),
    /// An `option` of the value, which is `none` if math in the expression overflows.
    Checked(Box<Expr>),
    /// Math in the expression wraps if it overflows.
    Unchecked(Box<Expr>),
    /// The literal is a zero of the target type.
    Cast(Box<Expr>, u32, Span),
    /// Leaves the function with a `none` or an `err`.
    Try(Box<Expr>),
    /// Code that has tasks, which only ends when they have. The variable tells which tasks these are.
    Tasks(u32, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
    Match(Box<Expr>, Vec<(Pat, Option<Expr>, Expr)>),
    /// Runs all and gives the last one's value.
    Block(Vec<Expr>),
    /// The same for one expression, and empties these variables in the end, whichever way the code is left.
    Scoped(Vec<u32>, Box<Expr>),
    /// Runs the first expression after the second one, whichever way that is left, and gives the value of
    /// the second one.
    Defer(Box<Expr>, Box<Expr>),
    /// Runs the expression and drops its value.
    Drop(Box<Expr>),
    Let(u32, Box<Expr>),
    /// Declares the variables of a pattern that fits every value.
    Unpack(Pat, Box<Expr>),
    Loop(Box<Expr>),
    While(Box<Expr>, Box<Expr>),
    For(Box<Expr>, Box<For>),
    ForRef(Place, Box<For>),
    ForRange {
        slot: u32,
        lo: Box<Expr>,
        hi: Box<Expr>,
        inclusive: bool,
        body: Box<Expr>,
    },
    Return(Box<Expr>),
    Yield(Box<Expr>),
    /// How many loops inside the one it leaves, and the value that loop gives.
    Break(u32, Option<Box<Expr>>),
    Continue(u32),
    Assign(Place, Box<Expr>),
    AssignParts(Dest, Box<Expr>),
    AssignOp(Place, BinOp, Box<Expr>, Span),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CharKind {
    Alphabetic,
    Alphanumeric,
    /// `0` to `9`.
    Digit,
    Whitespace,
    Uppercase,
    Lowercase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    // functions
    /// Its second argument tells whether to end the line. Without one, it does.
    Print,
    /// The same for standard error.
    EPrint,
    Panic,
    ReadLine,
    /// An environment variable, by its name.
    EnvVar,
    /// The arguments for the program.
    Args,
    /// The id of this process.
    Pid,
    /// The file that the program was started with.
    ProgramPath,
    /// When the interpreter started, in nanoseconds since 1970.
    StartTime,
    /// How many cores the program can use.
    Cores,
    /// The name of the computer.
    Hostname,
    /// Looks up a user, or a group, and lets others run until the system has answered. The argument is a name or
    /// a number.
    Account {
        group: bool,
    },
    /// The time since 1970, in nanoseconds.
    Now,
    /// Waits for at least that many nanoseconds.
    Sleep,
    /// Whether the program was told to stop. If not, it waits for that, but at most for that many
    /// nanoseconds.
    StopRequested,
    /// The first of some signals that has arrived. If there is none, it waits for one, but at most for
    /// that many nanoseconds.
    NextSignal,
    /// Makes the variable of an `Expr::Tasks`. Only the compiler uses it.
    NewTasks,
    /// Starts a task. The first argument is the variable of the `Expr::Tasks` around it, and the
    /// second one its code.
    Spawn,
    /// Waits for a task and gives its result.
    Wait,
    /// The same, but at most for a duration, or until the program is told to stop. Then it cancels the
    /// task and gives `none`.
    WaitFor,
    WaitOrStop,
    /// Waits for all tasks of an `Expr::Tasks`. Only the compiler uses it.
    WaitAll,
    ParseInstant,
    ParseDate,
    /// Reads a date and a time that has no time zone, in nanoseconds.
    ParseLocal,
    ParseZoned,
    /// The year, month and day of a number of days since 1970, and the other way round.
    DateParts,
    DayOf,
    TimeOfDay,
    AddMonths,
    FindZone,
    LocalZone,
    /// A point in time in a time zone, given in UTC or as the clocks there show it.
    ZonedAt,
    ZonedShown,
    /// A clock that never goes back, in nanoseconds since the interpreter started.
    Clock,
    /// `Once<T>` operations, used by `prelude.card`.
    OnceNew,
    OnceGet,
    OnceAcquire,
    OnceSet,
    OnceAbort,
    /// Finds the function for a request and its arguments, and makes a response of what it gives and the request.
    HttpRoute,
    HttpReply,
    HttpListen,
    HttpNext,
    HttpRespond,
    /// Tells the server that the program is done with its requests.
    HttpDone,
    /// Puts the state where the routes find it, and gets it back.
    HttpShare,
    HttpUnshare,
    /// Waits until the function of a route can have the state, and gives it. The argument tells whether
    /// the function can change it.
    HttpLock,
    /// Gives it back, if this task has it.
    HttpUnlock,
    /// Shows the error that a `panics?` caught last.
    HttpReport,
    HttpQuery,
    /// Sends a request to another server and waits for the answer, but at most for that many nanoseconds.
    /// The other arguments are options of an `http.Client`, and the last one is the session.
    HttpSend,
    /// The `Content-Type` of a value that is sent, and its content as `HttpContent` gives it.
    HttpBody,
    /// A `str` or a `bin` as the text it holds, or as `""` and its bytes if it is no text.
    HttpContent,
    /// The bytes of many of these, one behind the other.
    HttpJoined,
    /// What is wrong with the options of a client, or with the address of a proxy.
    HttpCheckClient,
    HttpCheckProxy,
    /// Makes what an `http.Session` holds. The others get that.
    HttpSession,
    HttpCloseConnections,
    HttpCookies,
    HttpClearCookies,
    /// Takes an address apart, and makes one of its parts fit in it.
    UriParse,
    UriPart,
    /// Adds a name and a value to what follows the `?`.
    UriQuery,
    /// The text of a value that was written as JSON.
    Unquoted,
    UuidV4,
    UuidV7,
    UuidParse,
    UuidFromBin,
    UuidIsNil,
    UuidToBin,
    UuidVersion,
    UuidTimestamp,
    DurNanos,
    DurFromNanos,
    DurParse,
    InstantNanos,
    InstantFromNanos,
    SecretNew,
    Reveal,
    SecretPrepend,
    SecretAppend,
    // regex
    RegexNew,
    RegexEscape,
    RegexPattern,
    RegexIsMatch,
    RegexIsFullMatch,
    RegexFind,
    RegexFindAll,
    RegexSplit,
    RegexReplaceAll,
    RegexReplaceFirst,
    // path
    PathNew,
    PathRaw,
    PathText,
    PathUrl,
    /// Anything in a range, from the numbers of the system.
    Pick,
    /// The same from the state of a `rand.Xoshiro`, which it changes. The state comes first.
    PickBy,
    /// The same from an arr of numbers, or `none` if it needs more of them.
    PickFrom,
    /// Mixes an arr, in the same two ways. The second gives the new state.
    Shuffle,
    ShuffleBy,
    /// The state for a seed.
    Seeded,
    Token,
    /// Works on files, and lets others run until the disk is done. The arguments are a path, and for some
    /// another path or what to write.
    Files(FileOp),
    // hash
    Sha256,
    Sha512,
    Crc32,
    /// Its second argument is the seed.
    Xxh3,
    Xxh3Wide,
    /// The key comes last.
    HmacSha256,
    /// The signature comes second.
    VerifyHmacSha256,
    JsonEncode,
    /// The shape of what it makes.
    JsonDecode(u32),
    /// The place in `types`.
    TypeOf(u32),
    // Type, Type.Field and Type.Variant
    /// The type of the attribute.
    Attribute(u32),
    Attributes(u32),
    /// The place in `asked`. Its last argument is the module that asks.
    FieldGet(u32),
    /// `get` and then `unwrap`, without making an `option` in between. The span is that of `unwrap`.
    FieldUnwrap(u32, Span),
    FieldType,
    TypeArgs,
    TypeKind,
    VariantOf,
    // The struct or enum of these is an enum with values
    /// The value of a variant.
    ValueOf(u32),
    /// The variant for a value, as an `option`.
    FromValue(u32),
    // str, arr and map
    Len,
    IsEmpty,
    // str
    ByteLen,
    IsAscii,
    ToBin,
    Graphemes,
    StrContains,
    StartsWith,
    EndsWith,
    ToUpper,
    ToLower,
    Trim,
    Split,
    Replace,
    StrSlice,
    Repeat,
    /// Without a third argument, they fill up with spaces.
    PadStart,
    PadEnd,
    /// The two keys of `natural::keys`, as a tuple.
    NaturalKeys,
    /// The literal is a zero of the target type.
    Parse(u32),
    // bin
    BinNew,
    BinFromArr,
    BinFromHex,
    BinFromBase64,
    BinGet,
    BinSet,
    BinSlice,
    BinContains,
    BinStartsWith,
    BinEndsWith,
    BinToStr,
    BinToArr,
    BinToBase64,
    BinAppend,
    // char
    CharIs(CharKind),
    // arr
    ArrGet,
    /// The place in `Program::in_full`, if the items hold others.
    ArrContains(Option<u32>),
    ArrSlice,
    ToSeq,
    /// Whether a number is in a range.
    Between,
    /// The same, with the range first.
    InRange,
    /// The items of an arr at the positions in a range.
    SliceRange,
    /// The same for a range that is written in the brackets. It gets the ends, without a second one if
    /// there is none, and this tells whether the last one belongs to it.
    SliceEnds(bool),
    /// The items of all its arguments.
    Merge,
    SortByKeys,
    Join,
    Push,
    ArrAppend,
    Pop,
    Insert,
    RemoveAt,
    // queues
    /// What holds the items of a `ds.Queue`, from an arr.
    QueueFrom,
    QueueToArr,
    PushFirst,
    PopFirst,
    // heaps
    HeapNew,
    HeapLen,
    HeapFirst,
    HeapToArr,
    HeapPush,
    HeapPop,
    Sort,
    Reverse,
    // map
    MapGet,
    ContainsKey,
    Keys,
    Values,
    RemoveKey,
    // arr and map
    Clear,
    // numbers
    Abs,
    Min,
    Max,
    Clamp,
    Signum,
    IsZero,
    IsPositive,
    IsNegative,
    Pow,
    WrappingAbs,
    WrappingPow,
    WrappingAdd,
    WrappingSub,
    WrappingMul,
    CheckedAdd,
    CheckedSub,
    CheckedMul,
    ToHex,
    ToBinary,
    Sqrt,
    Cbrt,
    Floor,
    Ceil,
    Round,
    Trunc,
    Fract,
    IsNan,
    IsInf,
    IsFinite,
    Exp,
    Exp2,
    Ln,
    Log,
    Log2,
    Log10,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Sinh,
    Cosh,
    Tanh,
    Hypot,
    CopySign,
    ToRadians,
    ToDegrees,
}

/// What `Builtin::Files` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOp {
    Read,
    ReadBin,
    /// Takes a `str` or a `bin`.
    Write,
    Append,
    List,
    Glob,
    Info,
    Exists,
    Resolve,
    Copy,
    Move,
    MakeDir,
    Chmod,
    Chown,
    Remove,
    RemoveDir,
    /// Removes what is in the folder too.
    RemoveAll,
}

impl Builtin {
    /// Whether other tasks may run before it gives its result.
    pub fn waits(self) -> bool {
        use Builtin::*;
        matches!(
            self,
            ReadLine
                | Sleep
                | StopRequested
                | NextSignal
                | Wait
                | WaitFor
                | WaitOrStop
                | WaitAll
                | OnceAcquire
                | HttpNext
                | HttpLock
                | HttpSend
                | Files(_)
                | Account { .. }
        )
    }
}

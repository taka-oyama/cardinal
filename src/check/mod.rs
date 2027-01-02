//! Checks a whole program and lowers it to `ir`.
//!
//! Declarations are collected first, then every function body is checked on its
//! own. Generic code is checked once against its bounds and runs unspecialised, except for what
//! `versions` makes.

mod attributes;
mod body;
mod builtins;
mod codable;
mod deprecated;
mod exhaustive;
mod forms;
mod found;
mod infer;
mod names;
mod natives;
mod operators;
mod reflect;
mod routes;
mod unused;
mod values;
mod versions;

use crate::ast::{self, Generic, Item, Mode, TypeExpr};
use crate::ir;
use crate::source::{Diag, Span};
use crate::types::*;
use crate::value::Value;
use attributes::{Attribute, Place};
use body::FnCx;
pub use found::{Found, Target};
use names::Names;
use natives::{Home, Native, Within};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::mem::take;
use std::rc::Rc;

type R<T> = Result<T, Diag>;
/// Places in the list of files.
const PRELUDE: usize = 0;
pub const ENTRY: usize = 1;

type Scope = HashMap<String, Ty>;
type Subst = HashMap<u32, Ty>;

fn err<T>(span: Span, msg: impl Into<String>) -> R<T> {
    Err(Diag::new(span, msg))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bound {
    Hash,
    /// Is written as text or as a number, so it can stand in an address. Only the built-in modules can
    /// ask for it, as `__Text`.
    Text,
    /// Is a `str` or a `bin`, for the same modules, as `__Bytes`.
    Bytes,
    /// Can be a body: it implements `http.Body` or is `Codec`. This is `__Body`.
    Body,
    /// Has a next value, so a range can go through it. Only the prelude can ask for it, as `__Count`.
    Count,
    /// Can be read from a text with `parse`, for the prelude, as `__Parse`.
    Parse,
    /// Is a `str` or a `char`, for `join` in the prelude, as `__Joined`.
    Joined,
    Trait(u32),
}

/// Has `==`: most types, by what they hold, or one that implements `Eq`.
const EQUAL: Bound = Bound::Trait(EQ);
/// Has an order: a built-in type, or one that implements `Ord`.
const ORDERED: Bound = Bound::Trait(ORD);
/// Is a number type. Programs cannot add others.
const ANY_NUM: Bound = Bound::Trait(NUM);

/// Something a type must turn out to support once inference is done.
#[derive(Clone, Copy, Debug)]
enum Need {
    Bound(Bound),
    /// Works with this operator.
    Arith(ast::BinOp),
    Int,
    /// Has a next value, so a range can go through it.
    Count,
    /// Can be the ends of a range.
    Range,
    /// Converts to an integer.
    Code,
    Number,
    Negate,
    Parse,
    /// Holds no task, as this would keep it for longer than the function that started it runs.
    NoTask(Holder),
}

#[derive(Clone, Copy, Debug)]
enum Holder {
    /// What a function returns.
    Function,
    /// What a closure returns that may run later.
    Closure,
    /// The result of a task.
    Task,
    /// A struct or an enum.
    Type,
    /// A trait object (`any Trait`).
    Any,
}

struct ParamInfo {
    name: String,
    bounds: Vec<Bound>,
    /// The type between the `<` and the `>`, if one of them is `Iter<..>`.
    item: Option<Ty>,
    /// Whether it stands for a trait that is written as the type of a parameter, and has its name.
    unnamed: bool,
}

enum AdtKind {
    Struct(Vec<(String, Ty)>),
    Enum(Vec<(String, Vec<Ty>)>),
}

/// A constant, which is checked once it is first needed.
struct Const<'a> {
    file: usize,
    decl: &'a ast::Const,
    /// What `self` and the type parameters around it mean.
    types: Scope,
    /// Whether it stands in an `extend`, so that only its own module sees it.
    added: bool,
    state: ConstState,
}

#[derive(Clone)]
enum ConstState {
    New,
    /// Its value is being checked, so it cannot be needed for that.
    Open,
    /// Checking it failed earlier, so return its diagnostic without re-checking.
    Failed(Diag),
    /// Where its code is, and its type.
    Done(u32, Ty),
}

struct Adt {
    name: String,
    /// Where its name is, and those of its fields or variants.
    at: u32,
    parts_at: Vec<u32>,
    /// The full name if another type has the same one, for errors.
    shown: String,
    params: Vec<u32>,
    kind: AdtKind,
    look: ir::Look,
    /// What the names of its module start with.
    module: String,
    /// The fields that are not `pub`.
    private: Vec<String>,
    /// The fields that are `pub(ro)`.
    only_read: Vec<String>,
    /// The fields that are `ro`.
    fixed: Vec<String>,
    attributes: Vec<Attribute>,
    /// Where it can stand if it is an attribute itself.
    places: Option<Vec<Place>>,
    /// Those of each field or variant.
    member_attributes: Vec<Vec<Attribute>>,
    /// What each field or variant is called in JSON, unless it is left out.
    keys: Vec<Option<String>>,
    /// The fields of each variant, and the function that makes it from them, if they have names.
    fields: Vec<ir::Named>,
    makers: Vec<Option<u32>>,
    /// The type of what the variants stand for, if they have values.
    backing: Option<Ty>,
    values: Vec<Value>,
}

#[derive(Clone)]
struct Sig {
    name: String,
    /// Where its name is.
    at: u32,
    /// Type parameters: the enclosing ones first, then the function's own, and then the unnamed ones.
    params: Vec<u32>,
    outer: usize,
    /// How many of them are unnamed, so that a call cannot give them.
    unnamed: usize,
    has_self: bool,
    /// Includes `self`.
    inputs: Vec<(Mode, Ty)>,
    ret: Ty,
    /// What the parameters after `self` are called, and whether a call can leave them out. Empty if
    /// calls cannot name them, as for most functions of the prelude without a `pub`.
    named: Vec<(String, bool)>,
}

impl Sig {
    /// The same with these types in place of type parameters.
    fn with(&self, types: &Subst) -> Sig {
        let inputs = self.inputs.iter().map(|(m, t)| (*m, infer::subst(t, types)));
        Sig {
            inputs: inputs.collect(),
            ret: infer::subst(&self.ret, types),
            ..self.clone()
        }
    }
}

struct Trait {
    name: String,
    /// Where its name is.
    at: u32,
    /// What the names of its module start with.
    module: String,
    public: bool,
    self_param: u32,
    /// The `T` of `Iter<T>`.
    item_param: Option<u32>,
    /// Each method with the function holding its default body, if any.
    methods: Vec<(Sig, Option<u32>)>,
}

impl Trait {
    fn full_name(&self) -> String {
        format!("{}{}", self.module, self.name)
    }
}

struct Impl {
    /// The parameter at each type argument of the target.
    arg_params: Vec<u32>,
    /// The type between the `<` and the `>` of `Ord<..>`, `Codec<..>` or `Iter<..>`, or the one
    /// on the right side of an operator.
    form: Option<Ty>,
    /// Whether the type itself names the trait, and not an `extend`.
    inside: bool,
}

/// A type that gets methods, constants and traits.
struct Owner<'t> {
    name: &'t str,
    ty: Ty,
    head: Head,
    params: Vec<u32>,
    /// The same ones, in the order of its type arguments.
    arg_params: Vec<u32>,
    /// Those by their names, and `self`.
    scope: &'t Scope,
    /// Whether these stand in the type, and not in an `extend`.
    inside: bool,
}

/// The functions of a type or an `extend` by their names.
type Fns<'a> = HashMap<&'a str, (u32, &'a ast::Fn)>;

struct Job<'a> {
    file: usize,
    fid: u32,
    name: Option<String>,
    func: &'a ast::Fn,
    scope: Scope,
    /// The traits it is a method of, and which one it is in each.
    methods: Vec<(u32, u32)>,
    /// Only works out the default of this parameter, from the ones before it.
    default_of: Option<usize>,
    /// Has no body and makes this variant of an enum from its parameters.
    makes: Option<(u32, u32)>,
}

pub struct Checker<'a> {
    /// The file that names are looked up for.
    file: usize,
    names: Vec<Names>,
    all_names: HashSet<String>,
    /// The full names of items that are `pub`.
    public_names: HashSet<String>,
    /// The items that are not `pub`, by name and kind, and the word each starts with.
    private: HashMap<(String, names::ItemKind), &'static str>,
    modules: HashSet<String>,
    /// See `ast::File::dot_lines`.
    dot_lines: HashSet<u32>,
    // The tables below hold items under the names that `names.rs` describes.
    adts: Vec<Adt>,
    adt_names: HashMap<String, u32>,
    traits: Vec<Trait>,
    trait_names: HashMap<String, u32>,
    params: Vec<ParamInfo>,
    fns: Vec<Sig>,
    /// Whether each of them comes with the interpreter.
    built_in_fns: Vec<bool>,
    fn_names: HashMap<String, u32>,
    /// The functions whose code is in Rust, by where they stand and their names. They are not among `fns`.
    natives: HashMap<(Home, &'a str), Native<'a>>,
    /// Those that stand in the type.
    methods: HashMap<(Head, String), u32>,
    /// Those of `Ord` and `Codec` in an `extend`, with the trait.
    added_methods: HashMap<(Head, String), (u32, u32)>,
    /// The traits that a method in a type is for, if there are any.
    serves: HashMap<u32, Vec<u32>>,
    /// The methods that are not `pub`, and what the names of their modules start with.
    private_fns: HashMap<u32, String>,
    impls: HashMap<(u32, Head), Impl>,
    impl_fns: HashMap<(u32, Head), Vec<u32>>,
    consts: Vec<Const<'a>>,
    const_names: HashMap<String, u32>,
    /// Those of a type. Each module can add one of the same name in an `extend`.
    type_consts: HashMap<(Head, String), Vec<u32>>,
    /// The code of those that are checked, and how many slots it needs.
    const_code: Vec<(ir::Expr, u32)>,
    jobs: Vec<Job<'a>>,
    /// The defaults that are being checked as constants, by the function that uses them and their place.
    fixing: Vec<(u32, usize)>,
    pool: Vec<Value>,
    /// Deduplicates compiled regex literals across files and functions.
    regex_pool: HashMap<Rc<crate::regex::Regex>, u32>,
    new_forms: Vec<forms::NewForm>,
    shapes: Vec<ir::Shape>,
    /// Where the shape of each type is, and what needs it.
    shape_ids: Vec<(Ty, u32, Span)>,
    /// The calls of `Json.decode` whose type has a type parameter, by the place of their shape.
    open_decodes: HashMap<u32, (Ty, Span)>,
    /// The literals whose type is a type parameter, by their place in `pool`.
    open_lits: HashMap<u32, (Ty, body::Lit, Span)>,
    /// The types in the calls of generic functions.
    uses: Vec<versions::Used>,
    /// The literals that are generic functions, with the place in `uses`.
    fn_values: HashMap<u32, (u32, u32)>,
    /// The types of what each `==` compares, where they hold others or may do so.
    equals: Vec<Ty>,
    types: Vec<ir::TypeInfo>,
    type_places: HashMap<Ty, u32>,
    /// The types that `get` of a field is called with.
    asked: Vec<Ty>,
    /// Bounds that written types must meet, checked once all impls are known.
    type_needs: Vec<(Ty, Bound, Span)>,
    /// Uses of `any Trait` whose object safety is checked once all traits are declared.
    any_uses: Vec<(u32, Span)>,
    /// Traits used as `any Trait` anywhere in the program.
    used_as_any: HashSet<u32>,
    /// Whether `Once<T>` is allowed at the top level of the type currently being lowered.
    allow_once_ty: bool,
    /// Whether a `pub` struct field is currently being lowered (for clearer `Once` errors).
    in_pub_field: bool,
    /// The single initialization site of each `(struct_id, field_index)` `Once` field.
    once_inits: HashMap<(u32, u32), Span>,
    /// The type parameters for each trait in the type that is being lowered, if it can have some.
    unnamed: Option<Vec<u32>>,
    routes: routes::Routes<'a>,
    cx: FnCx,
    tests: Vec<ir::Test>,
    /// Bodies of closures, numbered after `fns`.
    closures: Vec<ir::Func>,
    user_start: u32,
    diags: Vec<Diag>,
    /// What is not wrong, but has no effect.
    warnings: Vec<Diag>,
    /// The messages for what is deprecated, by where its name is and the name.
    deprecated: HashMap<(u32, String), String>,
    /// Where the code is that is deprecated itself.
    deprecated_code: Vec<Span>,
    /// Where the patterns of each `match` are, with the place of that `match`. Only noted together with `found`.
    arm_patterns: Vec<(Span, u32)>,
    /// Whether the program names `http.Client` or `http.Session`.
    sessions: Cell<bool>,
    /// Gets what each name stands for, for `cardinal find`.
    found: Option<&'a Found>,
}

/// What `cardinal check` shows for a program without errors, each in the order of the files.
pub struct Notices {
    pub warnings: Vec<Diag>,
    /// The uses of what is marked as `Deprecated`.
    pub deprecations: Vec<Diag>,
}

/// Checks the prelude, the file a program starts with and those it uses. Only a program that will
/// run needs a `main`. Gives the program and what else there is to say about it, or what is wrong with it, and
/// adds what each name stands for to `found`. Only then does it look for uses of what is deprecated.
pub fn check<'a>(
    files: &'a [Rc<ast::File>],
    user_start: u32,
    end: Span,
    needs_main: bool,
    found: Option<&'a Found>,
) -> Result<(ir::Program, Notices), Vec<Diag>> {
    let mut c = Checker::new(files, user_start);
    c.found = found;
    if let Err(d) = c.resolve_uses(files).and_then(|()| c.declare(files)) {
        c.diags.push(d);
        c.diags.sort_by_key(|d| d.span.start);
        return Err(c.diags);
    }
    #[cfg(debug_assertions)]
    c.assert_prelude_ids();
    c.check_consts();
    c.check_values(files);
    c.check_attributes(files);
    if let Err(d) = c.check_forms() {
        c.diags.push(d);
        c.diags.sort_by_key(|d| d.span.start);
        return Err(c.diags);
    }
    c.check_routes();
    let mut bodies: Vec<Option<ir::Func>> = c.fns.iter().map(|_| None).collect();
    for job in take(&mut c.jobs) {
        match c.check_fn(&job) {
            Ok(f) => bodies[job.fid as usize] = Some(f),
            Err(d) => c.diags.push(d),
        }
    }
    let main = c.find_main(&files[ENTRY].items, end, needs_main);
    if !c.diags.is_empty() {
        c.diags.sort_by_key(|d| d.span.start);
        // A constant that others need may have been tried more than once.
        c.diags.dedup_by(|a, b| a.span == b.span && a.msg == b.msg);
        return Err(c.diags);
    }
    c.check_uses(files);
    let mut warnings = take(&mut c.warnings);
    warnings.sort_by_key(|d| d.span.start);
    // The default of a field is checked again for each constant that leaves it out.
    warnings.dedup_by(|a, b| a.span == b.span && a.msg == b.msg);
    let deprecations = c.deprecations();
    let http = c.finish_routes(&mut bodies);
    let fns = bodies.into_iter().map(|b| b.expect("every function has a body"));
    let fns = fns.chain(take(&mut c.closures)).collect();
    let fns = c.make_versions(fns).map_err(|d| vec![d])?;
    let first_adt_type = c.add_all_types();
    let in_full = c.equals.iter().map(|t| c.in_full(t)).collect();
    let equal = |id| Some(c.impl_fns.get(&(EQ, Head::Adt(id)))?[0]);
    let adts: Vec<_> = (0..).zip(c.adts).map(|(id, a)| adt_info(id, a, equal(id))).collect();
    let program = ir::Program {
        own_equal: adts.iter().any(|a| a.equal.is_some()),
        adts,
        in_full,
        fns,
        impls: c.impl_fns,
        consts: c.const_code,
        pool: c.pool,
        shapes: c.shapes,
        types: c.types,
        first_adt_type,
        asked: c.asked,
        http,
        sessions: c.sessions.get(),
        main: main.map(|(f, span)| (f, call_of(span))),
        tests: c.tests,
        user_start,
    };
    let notices = Notices { warnings, deprecations };
    Ok((program, notices))
}

/// What the method is called that gives the default of a parameter of a trait's method.
fn default_method(name: &str, param: usize) -> String {
    format!("{name}.{param}")
}

fn adt_info(id: u32, a: Adt, equal: Option<u32>) -> ir::AdtInfo {
    let is_enum = matches!(a.kind, AdtKind::Enum(_));
    let names: Vec<String> = match a.kind {
        AdtKind::Struct(fields) => fields.into_iter().map(|(n, _)| n).collect(),
        AdtKind::Enum(variants) => variants.into_iter().map(|(n, _)| n).collect(),
    };
    let ids = |attributes: Vec<Attribute>| attributes.into_iter().map(|a| (a.code, a.adt)).collect();
    ir::AdtInfo {
        look: a.look,
        equal,
        name: a.name,
        is_enum,
        private: names.iter().map(|n| a.private.contains(n)).collect(),
        names,
        keys: a.keys,
        module: a.module,
        attributes: ids(a.attributes),
        member_attributes: a.member_attributes.into_iter().map(ids).collect(),
        fields: a.fields,
        by_value: values::by_value(id, &a.values),
        values: a.values,
    }
}

/// The error for an `Iter` that does not name its items.
fn no_item(span: Span) -> Diag {
    Diag::new(span, "this does not say what the items of the `Iter` are")
        .help("write their type, as in `Iter<int>`, or use a type parameter: `Iter<T>`")
}

/// A call without arguments.
fn call_of(span: Span) -> ir::Call {
    ir::Call {
        args: vec![],
        order: vec![],
        check_overlap: false,
        maybe_left_out: false,
        types: None,
        span,
    }
}

const BUILTIN_TYPES: &[&str] = &[
    "nothing", "bool", "char", "int", "float", "str", "bin", "uuid", "dur", "instant", "secret", "regex", "path",
    "arr", "map", "self",
];

fn is_builtin_type(n: &str) -> bool {
    BUILTIN_TYPES.contains(&n)
}

impl<'a> Checker<'a> {
    /// One that knows nothing yet. The text of the program itself starts at `user_start`.
    fn new(files: &[Rc<ast::File>], user_start: u32) -> Self {
        Checker {
            file: PRELUDE,
            names: vec![],
            all_names: HashSet::new(),
            public_names: HashSet::new(),
            private: HashMap::new(),
            modules: HashSet::new(),
            dot_lines: files.iter().flat_map(|f| f.dot_lines.iter().copied()).collect(),
            adts: vec![],
            adt_names: HashMap::new(),
            traits: vec![],
            trait_names: HashMap::new(),
            params: vec![],
            fns: vec![],
            built_in_fns: vec![],
            fn_names: HashMap::new(),
            natives: HashMap::new(),
            methods: HashMap::new(),
            added_methods: HashMap::new(),
            serves: HashMap::new(),
            private_fns: HashMap::new(),
            impls: HashMap::new(),
            impl_fns: HashMap::new(),
            consts: vec![],
            const_names: HashMap::new(),
            type_consts: HashMap::new(),
            const_code: vec![],
            jobs: vec![],
            fixing: vec![],
            pool: vec![],
            regex_pool: HashMap::new(),
            new_forms: vec![],
            shapes: vec![],
            shape_ids: vec![],
            open_decodes: HashMap::new(),
            open_lits: HashMap::new(),
            uses: vec![],
            fn_values: HashMap::new(),
            equals: vec![],
            types: vec![],
            type_places: HashMap::new(),
            asked: vec![],
            type_needs: vec![],
            any_uses: vec![],
            used_as_any: HashSet::new(),
            allow_once_ty: false,
            in_pub_field: false,
            once_inits: HashMap::new(),
            unnamed: None,
            routes: Default::default(),
            cx: FnCx::default(),
            tests: vec![],
            closures: vec![],
            sessions: Cell::new(false),
            found: None,
            user_start,
            diags: vec![],
            warnings: vec![],
            deprecated: HashMap::new(),
            deprecated_code: vec![],
            arm_patterns: vec![],
        }
    }

    // ---- declarations ----

    /// Ensures the hardcoded ADT and trait IDs in `types.rs` stay in sync with `prelude.card`.
    #[cfg(debug_assertions)]
    fn assert_prelude_ids(&self) {
        let expected_adts = [
            (OPTION, "option"),
            (RESULT, "result"),
            (SEQ, "seq"),
            (RANGE, "range"),
            (TYPE, "Type"),
            (FIELD, "Type.Field"),
            (VARIANT, "Type.Variant"),
            (TASK, "task"),
            (JSON, "Json"),
            (JSON_VALUE, "Json.Value"),
            (JSON_CASE, "Json.Case"),
            (REGEX_MATCH, "regex.Match"),
            (TYPE_KIND, "Type.Kind"),
            (ONCE, "once"),
            (LAZY, "lazy"),
            (ATTRIBUTE, "Attribute"),
            (DEPRECATED, "Deprecated"),
        ];
        for (id, name) in expected_adts {
            debug_assert_eq!(
                self.adts.get(id as usize).map(|a| a.name.as_str()),
                Some(name),
                "prelude ADT id {id} drifted from `{name}`"
            );
        }
        let expected_traits = [
            (ORD, "Ord"),
            (CODEC, "Codec"),
            (NUM, "Num"),
            (EQ, "Eq"),
            (ADD, "Add"),
            (SUB, "Sub"),
            (MUL, "Mul"),
            (DIV, "Div"),
            (REM, "Rem"),
            (POW, "Pow"),
            (NEG, "Neg"),
            (ITER, "Iter"),
        ];
        for (id, name) in expected_traits {
            debug_assert_eq!(
                self.traits.get(id as usize).map(|t| t.name.as_str()),
                Some(name),
                "prelude trait id {id} drifted from `{name}`"
            );
        }
    }

    fn declare(&mut self, files: &'a [Rc<ast::File>]) -> R<()> {
        let items: Vec<(usize, &'a Item)> = files
            .iter()
            .enumerate()
            .flat_map(|(i, f)| f.items.iter().map(move |item| (i, item)))
            .collect();
        // Names first, so that declarations can refer to each other in any order.
        for &(file, item) in &items {
            self.file = file;
            match item {
                Item::Struct { name, .. } | Item::Enum { name, .. } => {
                    self.new_type_name(name)?;
                    self.adt_names.insert(self.own(&name.name), self.adts.len() as u32);
                    let kind = AdtKind::Struct(vec![]);
                    let mut same = false;
                    for a in &mut self.adts {
                        if a.name == name.name {
                            same = true;
                            if !a.module.is_empty() && a.module != "." {
                                a.shown = format!("{}{}", a.module, a.name);
                            }
                        }
                    }
                    let shown = if same { self.own(&name.name) } else { name.name.clone() };
                    self.adts.push(Adt {
                        name: name.name.clone(),
                        at: name.span.start,
                        parts_at: vec![],
                        look: match name.name.as_str() {
                            "Date" if self.in_built_in() => ir::Look::Date,
                            "DateTime" if self.in_built_in() => ir::Look::DateTime,
                            "TimeZone" if self.in_built_in() => ir::Look::TimeZone,
                            "range" if self.in_built_in() => ir::Look::Range,
                            "Uri" if self.in_built_in() => ir::Look::Uri,
                            "Request" | "Response" | "Error" if self.prefix() == "http." && self.in_built_in() => {
                                ir::Look::Http
                            }
                            "Client" | "Cookie" if self.prefix() == "http." && self.in_built_in() => ir::Look::Hiding,
                            "Set" if self.prefix() == "ds." && self.in_built_in() => ir::Look::Set,
                            "Queue" if self.prefix() == "ds." && self.in_built_in() => ir::Look::Queue,
                            "Heap" if self.prefix() == "ds." && self.in_built_in() => ir::Look::Heap,
                            _ => ir::Look::Fields,
                        },
                        shown,
                        params: vec![],
                        kind,
                        module: self.prefix(),
                        private: vec![],
                        only_read: vec![],
                        fixed: vec![],
                        attributes: vec![],
                        places: None,
                        member_attributes: vec![],
                        keys: vec![],
                        fields: vec![],
                        makers: vec![],
                        backing: None,
                        values: vec![],
                    });
                }
                Item::Trait {
                    public, name, generics, ..
                } => {
                    self.new_type_name(name)?;
                    if let Some(g) = generics.first().filter(|_| file != PRELUDE) {
                        return Err(Diag::new(g.name.span, "a trait has no type parameters")
                            .help("a method in it can have some, as in `fn convert<T>($self, $to: T)`"));
                    }
                    self.trait_names.insert(self.own(&name.name), self.traits.len() as u32);
                    let self_param = self.params.len() as u32;
                    let bounds = vec![Bound::Trait(self.traits.len() as u32)];
                    let item_param = generics.first().map(|_| self_param + 1);
                    self.params.push(ParamInfo {
                        name: "self".into(),
                        bounds,
                        item: item_param.map(Ty::Param),
                        unnamed: false,
                    });
                    self.params.extend(generics.first().map(|g| ParamInfo {
                        name: g.name.name.clone(),
                        bounds: vec![],
                        item: None,
                        unnamed: false,
                    }));
                    self.traits.push(Trait {
                        name: name.name.clone(),
                        at: name.span.start,
                        module: self.prefix(),
                        public: *public || file == PRELUDE,
                        self_param,
                        item_param,
                        methods: vec![],
                    });
                }
                _ => {}
            }
        }
        // The type parameters of each type, and `self`.
        let mut scopes = HashMap::new();
        for &(file, item) in &items {
            self.file = file;
            if let Item::Struct { name, generics, .. } | Item::Enum { name, generics, .. } = item {
                let mut scope = Scope::new();
                let id = self.adt_names[&self.own(&name.name)];
                let params = self.generics(generics, &mut scope)?;
                let args = params.iter().map(|p| Ty::Param(*p)).collect();
                scope.insert("self".into(), Ty::Adt(id, args));
                self.adts[id as usize].params = params;
                scopes.insert(id, scope);
            }
        }
        for &(file, item) in &items {
            self.file = file;
            match item {
                Item::Struct { name, fields, .. } => {
                    let id = self.adt_names[&self.own(&name.name)];
                    let mut out: Vec<(String, Ty)> = Vec::new();
                    for f in fields {
                        let n = &f.name;
                        if out.iter().any(|(other, _)| *other == n.name) {
                            return err(n.span, format!("field `{}` is declared twice", n.name));
                        }
                        self.allow_once_ty = !f.public;
                        self.in_pub_field = f.public;
                        let ty = self.lower(&f.ty, &scopes[&id]);
                        (self.allow_once_ty, self.in_pub_field) = (false, false);
                        let ty = ty?;
                        self.require(&ty, Need::NoTask(Holder::Type), f.ty.span)?;
                        out.push((n.name.clone(), ty));
                    }
                    let those = |which: fn(&ast::Field) -> bool| -> Vec<String> {
                        fields
                            .iter()
                            .filter(|f| which(f))
                            .map(|f| f.name.name.clone())
                            .collect()
                    };
                    let adt = &mut self.adts[id as usize];
                    adt.parts_at = fields.iter().map(|f| f.name.span.start).collect();
                    adt.private = those(|f| !f.public);
                    adt.only_read = those(|f| f.only_read);
                    adt.fixed = those(|f| f.fixed);
                    adt.kind = AdtKind::Struct(out);
                }
                Item::Enum {
                    name,
                    backing,
                    variants,
                    ..
                } => {
                    let id = self.adt_names[&self.own(&name.name)];
                    if let Some(ty) = backing {
                        self.adts[id as usize].backing = Some(self.lower(ty, &scopes[&id])?);
                    }
                    let mut out: Vec<(String, Vec<Ty>)> = Vec::new();
                    let (mut fields, mut makers) = (vec![], vec![]);
                    for ast::Variant {
                        name: v, types, make, ..
                    } in variants
                    {
                        if out.iter().any(|(n, _)| *n == v.name) {
                            return err(v.span, format!("variant `{}` is declared twice", v.name));
                        }
                        let tys = types
                            .iter()
                            .map(|t| {
                                let ty = self.lower(t, &scopes[&id])?;
                                self.require(&ty, Need::NoTask(Holder::Type), t.span)?;
                                Ok(ty)
                            })
                            .collect::<R<Vec<_>>>()?;
                        fields.push(make.as_ref().map_or_else(Default::default, |f| ir::Named {
                            names: f.params.iter().map(|p| p.name.name.clone()).collect(),
                            keys: vec![],
                            optional: f.params.iter().map(|p| p.default.is_some()).collect(),
                        }));
                        let of = (id, out.len() as u32);
                        makers.push(make.as_ref().map(|f| self.add_maker(f, of, &tys, &scopes[&id])));
                        out.push((v.name.clone(), tys));
                    }
                    if out.len() > u16::MAX as usize {
                        return err(name.span, "an enum can have at most 65535 variants");
                    }
                    let adt = &mut self.adts[id as usize];
                    adt.parts_at = variants.iter().map(|v| v.name.span.start).collect();
                    (adt.kind, adt.fields, adt.makers) = (AdtKind::Enum(out), fields, makers);
                }
                Item::Trait { name, fns, .. } => self.declare_trait(name, fns)?,
                _ => {}
            }
        }
        for &(file, item) in &items {
            self.file = file;
            match item {
                Item::Struct { name, members, .. } | Item::Enum { name, members, .. } => {
                    let id = self.adt_names[&self.own(&name.name)];
                    let params = self.adts[id as usize].params.clone();
                    let owner = Owner {
                        name: &name.name,
                        ty: scopes[&id]["self"].clone(),
                        head: Head::Adt(id),
                        arg_params: params.clone(),
                        params,
                        scope: &scopes[&id],
                        inside: true,
                    };
                    self.declare_members(&owner, members)?
                }
                Item::Fn(f) if f.native.is_some() => self.add_native(Home::File, &Rc::default(), f)?,
                Item::Fn(f) => {
                    let full = self.own(&f.name.name);
                    if self.fn_names.contains_key(&full) || builtins::is_reserved(&f.name.name) {
                        return err(f.name.span, format!("function `{}` already exists", f.name.name));
                    }
                    if let Some((_, span)) = f.self_mode {
                        return err(span, "only functions in a type, a `trait` or an `extend` take `self`");
                    }
                    let (sig, scope) = self.sig(f, &[], &Scope::new())?;
                    let fid = self.add_fn(sig, f, scope, Some(full.clone()));
                    self.fn_names.insert(full, fid);
                }
                Item::Test(f) => {
                    let name = f.name.name.clone();
                    if self.tests.iter().any(|t| t.file == self.file && t.name == name) {
                        return err(f.name.span, "another test has this name");
                    }
                    let sig = Sig {
                        name: name.clone(),
                        at: f.name.span.start,
                        params: vec![],
                        outer: 0,
                        unnamed: 0,
                        has_self: false,
                        inputs: vec![],
                        ret: Ty::Unit,
                        named: vec![],
                    };
                    let func = self.add_fn(sig, f, Scope::new(), Some(format!("test({name:?})")));
                    let call = call_of(f.name.span);
                    let file = self.file;
                    self.tests.push(ir::Test { file, name, func, call });
                }
                Item::Const(c) => {
                    let name = &c.name;
                    let full = self.own(&name.name);
                    // In `Size.small`, the name must be either a type or a value.
                    if self.look(&self.adt_names, names::ItemKind::Type, &name.name).is_some() {
                        return err(name.span, format!("type `{}` already exists", name.name));
                    }
                    let id = self.add_const(c, Scope::new(), false);
                    if self.const_names.insert(full, id).is_some() {
                        return err(name.span, format!("constant `{}` already exists", name.name));
                    }
                }
                _ => {}
            }
        }
        // These come last, as what stands in a type goes first.
        for &(file, item) in &items {
            self.file = file;
            if let Item::Extend {
                generics,
                target,
                members,
                ..
            } = item
            {
                self.declare_extend(generics, target, members)?;
            }
        }
        self.check_any_uses()?;
        for (ty, bound, span) in take(&mut self.type_needs) {
            self.require(&ty, Need::Bound(bound), span)?;
        }
        self.link_items(None)?;
        self.declare_built_in_operators();
        Ok(())
    }

    fn new_type_name(&self, name: &ast::Ident) -> R<()> {
        let n = &name.name;
        // `Add` and the like are words that programs may well need, so their own go first.
        let hides = |tid: &u32| matches!(*tid, ADD..=NEG);
        let taken = self.look(&self.adt_names, names::ItemKind::Type, n).is_some()
            || self
                .look(&self.trait_names, names::ItemKind::Trait, n)
                .is_some_and(|tid| !hides(&tid))
            || is_builtin_type(n)
            || n == "Hash";
        if n.contains('.') && self.file != PRELUDE {
            Err(Diag::new(name.span, "the name of a new type has no `.`")
                .help("the module goes on the first line of the file, as in `mod shop`"))
        } else if taken {
            err(name.span, format!("type `{n}` already exists"))
        } else {
            Ok(())
        }
    }

    fn add_fn(&mut self, sig: Sig, func: &'a ast::Fn, scope: Scope, name: Option<String>) -> u32 {
        let fid = self.fns.len() as u32;
        self.fns.push(sig);
        self.built_in_fns.push(func.name.span.start < self.user_start);
        let file = self.file;
        let name = name.map(|n| n.strip_prefix('.').unwrap_or(&n).to_string());
        self.jobs.push(Job {
            file,
            fid,
            name,
            func,
            scope,
            methods: vec![],
            default_of: None,
            makes: None,
        });
        fid
    }

    /// Adds the function that makes a variant from its fields, which have these types.
    fn add_maker(&mut self, f: &'a ast::Fn, of: (u32, u32), tys: &[Ty], scope: &Scope) -> u32 {
        let adt = &self.adts[of.0 as usize];
        let params = adt.params.clone();
        let owner = format!("{}{}", adt.module, adt.name);
        let sig = Sig {
            name: f.name.name.clone(),
            at: f.name.span.start,
            outer: params.len(),
            params,
            unnamed: 0,
            has_self: false,
            inputs: f.params.iter().map(|p| p.mode).zip(tys.iter().cloned()).collect(),
            ret: scope["self"].clone(),
            named: f
                .params
                .iter()
                .map(|p| (p.name.name.clone(), p.default.is_some()))
                .collect(),
        };
        let fid = self.add_fn(sig, f, scope.clone(), Some(format!("{owner}.{}", f.name.name)));
        self.jobs.last_mut().expect("just added").makes = Some(of);
        fid
    }

    fn add_const(&mut self, decl: &'a ast::Const, types: Scope, added: bool) -> u32 {
        self.diags.extend(names::not_in_capitals(&decl.name));
        self.consts.push(Const {
            file: self.file,
            decl,
            types,
            added,
            state: ConstState::New,
        });
        self.consts.len() as u32 - 1
    }

    fn generics(&mut self, generics: &[Generic], scope: &mut Scope) -> R<Vec<u32>> {
        let mut out = Vec::new();
        for g in generics {
            // A parameter may reuse the name of a struct, enum or trait and hides it.
            if is_builtin_type(&g.name.name) {
                return err(g.name.span, format!("type `{}` already exists", g.name.name));
            }
            if scope.contains_key(&g.name.name) {
                return err(
                    g.name.span,
                    format!("type parameter `{}` is declared twice", g.name.name),
                );
            }
            let mut bounds = Vec::new();
            for b in &g.bounds {
                bounds.push(self.bound(&b.name)?);
            }
            let id = self.params.len() as u32;
            self.params.push(ParamInfo {
                name: g.name.name.clone(),
                bounds,
                item: None,
                unnamed: false,
            });
            scope.insert(g.name.name.clone(), Ty::Param(id));
            out.push(id);
        }
        // The items can be a type parameter that comes later.
        for (g, id) in generics.iter().zip(&out) {
            for (b, bound) in g.bounds.iter().zip(self.params[*id as usize].bounds.clone()) {
                if bound != Bound::Trait(ITER) {
                    continue;
                }
                let Some(item) = &b.form else {
                    return Err(no_item(b.name.span));
                };
                if self.params[*id as usize].item.is_some() {
                    return err(b.name.span, "a type goes through its items in one way only");
                }
                let item = self.lower(item, scope)?;
                self.params[*id as usize].item = Some(item);
            }
        }
        Ok(out)
    }

    fn bound(&self, b: &ast::Ident) -> R<Bound> {
        Ok(match b.name.as_str() {
            "Hash" => Bound::Hash,
            "__Text" if self.in_built_in() => Bound::Text,
            "__Bytes" if self.in_built_in() => Bound::Bytes,
            "__Body" if self.in_built_in() => Bound::Body,
            "__Count" if self.in_built_in() => Bound::Count,
            "__Parse" if self.in_built_in() => Bound::Parse,
            "__Joined" if self.in_built_in() => Bound::Joined,
            n => match self.look(&self.trait_names, names::ItemKind::Trait, n) {
                Some(t) => {
                    self.note_trait(t, b.span);
                    Bound::Trait(t)
                }
                None => return Err(self.no_such("trait", n, b.span)),
            },
        })
    }

    /// Turns a written type into a type and notes the bounds it must meet.
    fn lower(&mut self, t: &TypeExpr, scope: &Scope) -> R<Ty> {
        if let Some(f) = &t.func {
            // The function would have to take every type with the trait, so a trait is no type here.
            let unnamed = self.unnamed.take();
            let (allow_once, in_pub) = (take(&mut self.allow_once_ty), take(&mut self.in_pub_field));
            let params = f.params.iter().map(|(m, t)| Ok((*m, self.lower(t, scope)?)));
            let params = params.collect::<R<Vec<_>>>()?;
            let ret = match &f.ret {
                Some(t) => self.lower(t, scope)?,
                None => Ty::Unit,
            };
            (self.allow_once_ty, self.in_pub_field) = (allow_once, in_pub);
            self.unnamed = unnamed;
            return Ok(Ty::Fn(params.into(), ret.into()));
        }
        let allow_once = take(&mut self.allow_once_ty);
        let in_pub = take(&mut self.in_pub_field);
        if t.any {
            let Some(trait_) = self.look(&self.trait_names, names::ItemKind::Trait, &t.name) else {
                if self.look(&self.adt_names, names::ItemKind::Type, &t.name).is_some()
                    || is_builtin_type(&t.name)
                    || scope.contains_key(&t.name)
                {
                    return Err(Diag::new(t.span, format!("`{}` is a type, not a trait", t.name))
                        .help(format!("write `{}` without `any`", t.name)));
                }
                return Err(self.no_such("trait", &t.name, t.span));
            };
            if trait_ <= ITER {
                return Err(Diag::new(t.span, format!("`{}` cannot be used with `any`", t.name)));
            }
            if !t.args.is_empty() {
                return err(t.span, "traits do not take type arguments");
            }
            self.note_trait(trait_, t.span);
            self.any_uses.push((trait_, t.span));
            self.used_as_any.insert(trait_);
            return Ok(Ty::Any(trait_));
        }
        let args = t.args.iter().map(|a| self.lower(a, scope)).collect::<R<Vec<_>>>()?;
        if t.name.is_empty() {
            return Ok(Ty::Tuple(args.into()));
        }
        let count = |n: usize| {
            if args.len() == n {
                return Ok(());
            }
            let s = if n == 1 { "" } else { "s" };
            err(
                t.span,
                format!("`{}` takes {n} type argument{s}, found {}", t.name, args.len()),
            )
        };
        if let Some(ty) = scope.get(&t.name) {
            count(0)?;
            return Ok(ty.clone());
        }
        let simple = match t.name.as_str() {
            "int" => Some(Ty::Int(IntTy::Int)),
            // As with other names like this, only the files that come with the interpreter have it.
            "__i128" if self.in_built_in() => Some(Ty::Int(IntTy::Wide)),
            "nothing" => Some(Ty::Unit),
            "bool" => Some(Ty::Bool),
            "char" => Some(Ty::Char),
            "float" => Some(Ty::F64),
            "str" => Some(Ty::Str),
            "bin" => Some(Ty::Bin),
            "uuid" => Some(Ty::Uuid),
            "dur" => Some(Ty::Dur),
            "instant" => Some(Ty::Instant),
            "secret" => Some(Ty::Secret),
            "regex" => Some(Ty::Regex),
            "path" => Some(Ty::Path),
            // What `panic` gives.
            "never" if self.in_built_in() => Some(Ty::Never),
            _ => None,
        };
        // The arguments after the name are names of their own.
        let named = Span {
            start: t.span.start,
            end: t.span.end.min(t.span.start + t.name.len() as u32 + 1),
        };
        if simple.is_some() || t.name == "arr" || t.name == "map" {
            self.note_named(&t.name, named);
        }
        if let Some(ty) = simple {
            count(0)?;
            return Ok(ty);
        }
        if t.name == "arr" {
            count(1)?;
            return Ok(Ty::Arr(args[0].clone().into()));
        }
        if t.name == "map" {
            count(2)?;
            self.type_needs.push((args[0].clone(), Bound::Hash, t.args[0].span));
            return Ok(Ty::Map(args[0].clone().into(), args[1].clone().into()));
        }
        if let Some(id) = self.look(&self.adt_names, names::ItemKind::Type, &t.name) {
            if id == ONCE && self.file != PRELUDE && !allow_once {
                return Err(if in_pub {
                    Diag::new(t.span, "a `once` field must be private")
                        .help("remove `pub` and expose a method on the struct that reads it")
                } else {
                    Diag::new(t.span, "`once` can only be a private field of a struct")
                        .help("store `once<T>` directly as a private struct field, or use `lazy<T>`")
                });
            }
            self.note_adt(id, named);
            let params = self.adts[id as usize].params.clone();
            count(params.len())?;
            let given: Subst = params.iter().copied().zip(args.iter().cloned()).collect();
            for (i, p) in params.into_iter().enumerate() {
                for b in self.params[p as usize].bounds.clone() {
                    self.type_needs.push((args[i].clone(), b, t.args[i].span));
                }
                if let Some(item) = &self.params[p as usize].item {
                    let item = infer::subst(item, &given);
                    self.cx.items.push((args[i].clone(), item, t.args[i].span));
                }
            }
            if id == RANGE && !matches!(args[0], Ty::Param(_)) {
                self.require(&args[0], Need::Range, t.args[0].span)?;
            }
            return Ok(Ty::Adt(id, args.into()));
        }
        if let Some(trait_) = self.look(&self.trait_names, names::ItemKind::Trait, &t.name) {
            self.note_trait(trait_, named);
            let Some(unnamed) = &mut self.unnamed else {
                let d = Diag::new(t.span, format!("`{}` is a trait, not a type", t.name));
                return Err(d.help(match t.args.first().filter(|_| trait_ == ITER) {
                    Some(item) => format!("only a parameter can be one; use `arr<{item}>` or `seq<{item}>` here"),
                    None => format!("take a type parameter: `<T: {}>`", t.name),
                }));
            };
            if trait_ == EQ {
                return Err(
                    Diag::new(t.span, "`Eq` is only a bound, not a type").help("take a type parameter: `<T: Eq>`")
                );
            }
            if trait_ == ITER && args.is_empty() {
                return Err(no_item(t.span));
            }
            count((trait_ == ITER) as usize)?;
            let id = self.params.len() as u32;
            unnamed.push(id);
            self.params.push(ParamInfo {
                name: t.to_string(),
                bounds: vec![Bound::Trait(trait_)],
                item: args.into_iter().next(),
                unnamed: true,
            });
            return Ok(Ty::Param(id));
        }
        Err(self.no_such("type", &t.name, t.span))
    }

    /// Checks that all `any Trait` types seen so far use object-safe traits.
    pub(super) fn check_any_uses(&mut self) -> R<()> {
        for (tid, span) in take(&mut self.any_uses) {
            self.check_any_trait(tid, span)?;
        }
        Ok(())
    }

    fn check_any_trait(&self, tid: u32, span: Span) -> R<()> {
        let tr = &self.traits[tid as usize];
        if tid <= ITER {
            return Err(Diag::new(span, format!("`{}` cannot be used with `any`", tr.name)));
        }
        let self_ty = Ty::Param(tr.self_param);
        for (sig, _) in &tr.methods {
            if sig.name.contains('.') {
                continue;
            }
            let mentions_self = sig
                .inputs
                .iter()
                .skip(1)
                .map(|(_, t)| t)
                .chain([&sig.ret])
                .any(|t| infer::has(t, &|ty| *ty == self_ty));
            if mentions_self {
                return Err(Diag::new(
                    span,
                    format!(
                        "`{}` cannot be used with `any`, as `{}` uses `self` in its parameters or result",
                        tr.name, sig.name
                    ),
                )
                .help("only the receiver (`$self` or `&@self`) can be `self` in a trait used with `any`"));
            }
        }
        Ok(())
    }

    /// Lowers a function's signature. `scope` holds the enclosing type parameters.
    fn sig(&mut self, f: &ast::Fn, outer: &[u32], scope: &Scope) -> R<(Sig, Scope)> {
        let mut scope = scope.clone();
        let mut params = outer.to_vec();
        params.extend(self.generics(&f.generics, &mut scope)?);
        let mut inputs = Vec::new();
        if let Some((mode, _)) = f.self_mode {
            inputs.push((mode, scope["self"].clone()));
        }
        let named = params.len();
        for p in &f.params {
            self.unnamed = Some(vec![]);
            let ty = self.lower(&p.ty, &scope);
            params.extend(self.unnamed.take().unwrap_or_default());
            inputs.push((p.mode, ty?));
        }
        let unnamed = params.len() - named;
        let ret = match &f.ret {
            Some(t) => {
                let ty = self.lower(t, &scope)?;
                self.require(&ty, Need::NoTask(Holder::Function), t.span)?;
                ty
            }
            None => Ty::Unit,
        };
        let changes = inputs.iter().any(|(m, _)| m.by_ref);
        let mutates_self = f.self_mode.is_some_and(|(m, _)| m.by_ref);
        if mutates_self && !f.name.name.ends_with('!') {
            let help = if f.name.name.ends_with('?') {
                "take `$self` by value, or rename it to end in `!`".into()
            } else {
                format!("rename it to `{}!`", f.name.name)
            };
            return Err(Diag::new(
                f.name.span,
                format!("`{}` takes `&@self`, so its name must end in `!`", f.name.name),
            )
            .help(help));
        }
        if f.name.name.ends_with('!') && !changes {
            return Err(Diag::new(
                f.name.span,
                format!("`{}` changes nothing, so it cannot end in `!`", f.name.name),
            )
            .help("take `&@self` or another `&@` parameter, or drop the `!`"));
        }
        if f.name.name.ends_with('?') && ret != Ty::Bool {
            return Err(Diag::new(
                f.name.span,
                format!("`{}` must return `bool`, because it ends in `?`", f.name.name),
            )
            .help("write `: bool`, or drop the `?`"));
        }
        let has_self = f.self_mode.is_some();
        // In the prelude, a call can only name the parameters of a function without a `pub` that it can
        // leave out, as in `print($x, newline: false)`.
        let all = self.file != PRELUDE || f.public;
        let some = all || f.params.iter().any(|p| p.default.is_some());
        let named = f.params.iter().filter(|_| some).map(|p| {
            let optional = p.default.is_some();
            let name = if all || optional { p.name.name.as_str() } else { "" };
            (name.into(), optional)
        });
        let named = named.collect();
        Ok((
            Sig {
                name: f.name.name.clone(),
                at: f.name.span.start,
                params,
                outer: outer.len(),
                unnamed,
                has_self,
                inputs,
                ret,
                named,
            },
            scope,
        ))
    }

    fn declare_trait(&mut self, name: &ast::Ident, fns: &'a [ast::Fn]) -> R<()> {
        let id = self.trait_names[&self.own(&name.name)] as usize;
        let self_param = self.traits[id].self_param;
        let mut outer = vec![self_param];
        let mut scope = Scope::from([("self".to_string(), Ty::Param(self_param))]);
        if let Some(p) = self.traits[id].item_param {
            outer.push(p);
            scope.insert(self.params[p as usize].name.clone(), Ty::Param(p));
        }
        let mut defaults = Vec::new();
        let mut within = None;
        for f in fns {
            if f.native.is_some() {
                let within = within.get_or_insert_with(|| Within::new(&name.name, &outer, &scope));
                self.add_native(Home::Trait(id as u32), within, f)?;
                continue;
            }
            if f.self_mode.is_none() {
                return err(f.name.span, "a trait function must take `self`");
            }
            if self.traits[id].methods.iter().any(|(m, _)| m.name == f.name.name) {
                return err(f.name.span, format!("method `{}` is declared twice", f.name.name));
            }
            let (sig, scope) = self.sig(f, &outer, &scope)?;
            let m = self.traits[id].methods.len() as u32;
            let trait_name = self.traits[id].full_name();
            // Every type gets the defaults of the parameters from the trait, as methods of their own.
            for (i, _) in f.params.iter().enumerate().filter(|(_, p)| p.default.is_some()) {
                let value = Sig {
                    name: default_method(&sig.name, i),
                    inputs: sig.inputs[..=i].to_vec(),
                    ret: sig.inputs[i + 1].1.clone(),
                    ..sig.clone()
                };
                let label = Some(format!("{trait_name}.{}", sig.name));
                let fid = self.add_fn(value.clone(), f, scope.clone(), label);
                self.jobs.last_mut().expect("just added").default_of = Some(i);
                defaults.push((value, Some(fid)));
            }
            let default = f.body.is_some().then(|| {
                let label = Some(format!("{trait_name}.{}", sig.name));
                self.add_fn(sig.clone(), f, scope, label)
            });
            if default.is_some() {
                self.jobs.last_mut().expect("just added").methods = vec![(id as u32, m)];
            }
            self.traits[id].methods.push((sig, default));
        }
        self.traits[id].methods.extend(defaults);
        Ok(())
    }

    fn declare_extend(&mut self, generics: &[Generic], target: &TypeExpr, members: &'a ast::Members) -> R<()> {
        let mut scope = Scope::new();
        let params = self.generics(generics, &mut scope)?;
        let ty = self.lower(target, &scope).map_err(|d| {
            let names: Vec<&str> = target.args.iter().map(|a| a.name.as_str()).collect();
            let forgotten = generics.is_empty() && d.help.is_none() && target.args.iter().any(|a| a.span == d.span);
            match forgotten {
                true => d.help(format!("write `extend<{}> {target}`", names.join(", "))),
                false => d,
            }
        })?;
        let Some(head) = ty.head() else {
            return err(target.span, "an `extend` needs a struct, an enum or a built-in type");
        };
        let mut arg_params = Vec::new();
        for arg in infer::type_args(&ty) {
            match arg {
                Ty::Param(p) if !arg_params.contains(&p) => arg_params.push(p),
                _ => {
                    return Err(
                        Diag::new(target.span, "an `extend` must cover every version of a generic type")
                            .help("give each type argument its own type parameter"),
                    );
                }
            }
        }
        if arg_params.len() != params.len() {
            return err(target.span, "a type parameter of this `extend` is not used in its type");
        }
        scope.insert("self".into(), ty.clone());
        let plain = members.traits.is_empty();
        if plain && self.file != PRELUDE {
            // Its methods still count, so that using them is no error too.
            let d = self.needs_trait(head, target);
            self.diags.push(d);
        }
        let owner = Owner {
            name: &target.name,
            ty,
            head,
            params,
            arg_params,
            scope: &scope,
            inside: plain,
        };
        self.declare_members(&owner, members)
    }

    /// Checks that a type has what a trait asks for. `fns` are those that stand with the trait's name.
    fn implement(&mut self, owner: &Owner, tid: u32, trait_: &ast::TraitName, fns: &Fns<'a>) -> R<()> {
        if matches!(tid, ORD | CODEC) {
            return self.declare_form(tid, owner, trait_, fns);
        }
        if operators::is_operator(tid) {
            return self.declare_operator(tid, owner, trait_, fns);
        }
        let item = match &trait_.form {
            Some(item) if tid == ITER => Some(self.lower(item, owner.scope)?),
            Some(form) => return err(form.span, "traits do not take type arguments"),
            None if tid == ITER => {
                let gives = fns.get("to_seq").map(|(fid, _)| &self.fns[*fid as usize].ret);
                let item = match gives {
                    Some(Ty::Adt(SEQ, item)) => self.show(&item[0]),
                    _ => "int".into(),
                };
                let msg = format!("this does not say what the items of `{}` are", self.show(&owner.ty));
                return Err(Diag::new(trait_.name.span, msg).help(format!("write `impl Iter<{item}>`")));
            }
            None => None,
        };
        let (type_, head) = (owner.name, owner.head);
        let ast::Ident { name, span } = &trait_.name;
        if tid == NUM {
            return err(*span, "only `int` and `float` are a `Num`");
        }
        if self.impls.contains_key(&(tid, head)) {
            return err(*span, format!("`{type_}` already implements `{name}`"));
        }
        let new = Impl {
            arg_params: owner.arg_params.clone(),
            form: item.clone(),
            inside: owner.inside,
        };
        self.impls.insert((tid, head), new);
        let item: Subst = self.traits[tid as usize].item_param.into_iter().zip(item).collect();
        let mut fids = Vec::new();
        for m in 0..self.traits[tid as usize].methods.len() {
            let info = &self.traits[tid as usize];
            let (want, default) = &info.methods[m];
            let want = &want.with(&item);
            let Some((fid, f)) = fns.get(want.name.as_str()) else {
                let Some(default) = default else {
                    let msg = format!("`{type_}` is missing method `{}` of `{name}`", want.name);
                    return Err(Diag::new(*span, msg).help(format!("add {}", self.show_method(tid, want))));
                };
                fids.push(*default);
                continue;
            };
            if !self.sig_matches(want, &self.fns[*fid as usize], info.self_param, &owner.ty) {
                let mut help = format!("the trait declares {}", self.show_sig(want));
                if self.serves[fid].len() > 1 {
                    help = format!(
                        "`{name}` declares {}; `extend {type_} impl {name}` can have a version of its own",
                        self.show_sig(want)
                    );
                }
                return Err(Diag::new(f.name.span, format!("`{}` does not match its trait", f.name.name)).help(help));
            }
            let job = self.jobs.iter_mut().rev().find(|j| j.fid == *fid);
            job.expect("added with the function").methods.push((tid, m as u32));
            fids.push(*fid);
        }
        self.impl_fns.insert((tid, head), fids);
        Ok(())
    }

    /// Gives a method the names and defaults of its traits. If several name a parameter in different
    /// ways, the first one counts.
    fn name_as_traits(&mut self, fid: u32, f: &ast::Fn) -> R<()> {
        let sigs = self.serves[&fid].iter().flat_map(|t| {
            let t = &self.traits[*t as usize];
            let m = t.methods.iter().find(|(m, _)| m.name == f.name.name);
            m.map(|(m, _)| (&t.name, m))
        });
        let mut named: Option<Vec<(String, bool)>> = None;
        let mut givers: Vec<&str> = Vec::new();
        for (trait_, sig) in sigs {
            let Some(named) = &mut named else {
                named = Some(sig.named.clone());
                givers = sig
                    .named
                    .iter()
                    .map(|(_, opt)| if *opt { trait_.as_str() } else { "" })
                    .collect();
                continue;
            };
            for (i, ((name, optional), (_, also))) in named.iter_mut().zip(&sig.named).enumerate() {
                if *optional && *also {
                    let giver = givers[i];
                    let msg = format!("`{giver}` and `{trait_}` both give `{name}` a default");
                    return Err(Diag::new(f.params[i].name.span, msg).help(format!(
                        "write a `{}` for each, one of them in an `extend`",
                        f.name.name
                    )));
                }
                if *also {
                    *optional = true;
                    givers[i] = trait_;
                }
            }
        }
        if let Some(named) = named {
            self.fns[fid as usize].named = named;
        }
        Ok(())
    }

    /// What the methods of a trait are called.
    fn trait_methods(&self, tid: u32) -> Vec<&str> {
        match tid {
            ORD => vec!["order"],
            CODEC => vec!["encode", "decode"],
            _ if operators::is_operator(tid) => vec![operators::method(tid)],
            _ => {
                let names = self.traits[tid as usize].methods.iter().map(|(m, _)| m.name.as_str());
                names.filter(|n| !n.contains('.')).collect()
            }
        }
    }

    /// Whether a trait has a body for its method with this name.
    fn has_default(&self, tid: u32, method: &str) -> bool {
        let methods = &self.traits[tid as usize].methods;
        methods.iter().any(|(m, default)| m.name == method && default.is_some())
    }

    /// The error for a method that lacks its `over`, or has one and replaces nothing. `of` are the traits
    /// that it is for, `replaces` is the first that has a default for it, and `traits` are all that stand
    /// here.
    fn wrong_over(
        &self,
        owner: &Owner,
        f: &ast::Fn,
        of: &[u32],
        replaces: Option<u32>,
        traits: &[(u32, &ast::TraitName)],
    ) -> Diag {
        let name = &f.name.name;
        let named = |tid: u32| &self.traits[tid as usize].name;
        if let Some(tid) = replaces {
            let open = f.public || of.iter().any(|t| self.traits[*t as usize].public);
            let public = if open { "pub " } else { "" };
            let msg = format!(
                "`{name}` replaces the default of `{}`, so it needs an `over`",
                named(tid)
            );
            return Diag::new(f.name.span, msg).help(format!("write `{public}over fn {name}`"));
        }
        let span = f.over.unwrap_or(f.name.span);
        if let Some(tid) = of.first() {
            let msg = format!("`{name}` has no default in `{}`, so it replaces nothing", named(*tid));
            return Diag::new(span, msg).help("remove this");
        }
        let d = Diag::new(
            span,
            format!("no trait of `{}` has a method `{name}` to replace", owner.name),
        );
        let defaults: Vec<String> = traits
            .iter()
            .flat_map(|(tid, _)| self.trait_methods(*tid).into_iter().map(move |m| (*tid, m)))
            .filter(|(tid, m)| self.has_default(*tid, m))
            .map(|(_, m)| format!("`{m}`"))
            .collect();
        match defaults.is_empty() {
            true => d.help("remove this"),
            false => d.help(format!("there are defaults for {}", defaults.join(" and "))),
        }
    }

    /// The error for a trait that lacks a method.
    fn no_trait_method(&self, tid: u32, method: &ast::Ident) -> Diag {
        let msg = format!(
            "the trait `{}` has no method `{}`",
            self.traits[tid as usize].name, method.name
        );
        let names: Vec<String> = self.trait_methods(tid).iter().map(|n| format!("`{n}`")).collect();
        let d = Diag::new(method.span, msg);
        match names.is_empty() {
            true => d,
            false => d.help(format!("it has {}", names.join(" and "))),
        }
    }

    /// The error for an `extend` that names no trait.
    fn needs_trait(&self, head: Head, target: &TypeExpr) -> Diag {
        let d = Diag::new(target.span, "an `extend` always names a trait");
        if let Head::Adt(id) = head {
            let adt = &self.adts[id as usize];
            if self.is_inside(&adt.module) {
                let (word, parts) = match adt.kind {
                    AdtKind::Struct(_) => ("struct", "fields"),
                    AdtKind::Enum(_) => ("enum", "variants"),
                };
                return d.help(format!(
                    "write methods and constants in `{word} {} {{ .. }}`, after its {parts}",
                    adt.name
                ));
            }
        }
        d.help(format!(
            "declare a trait with these methods, and write `extend {target} impl Trait {{ .. }}`"
        ))
    }

    /// Adds the constants and methods of a type or an `extend`, and the traits it names.
    fn declare_members(&mut self, owner: &Owner, members: &'a ast::Members) -> R<()> {
        let (name, head) = (owner.name, owner.head);
        for c in &members.consts {
            let key = (head, c.name.name.clone());
            let is_variant = matches!(head, Head::Adt(id) if self.variant_named(id, &key.1).is_some());
            // An `extend` in another module does not know what is private here.
            let method = self
                .methods
                .get(&key)
                .is_some_and(|f| self.reach_fn(*f, c.name.span).is_ok());
            let others = self.type_consts.get(&key);
            if is_variant || method || others.is_some_and(|all| all.iter().any(|c| self.sees_const(*c))) {
                return err(c.name.span, format!("`{}` already exists on `{name}`", key.1));
            }
            let c = self.add_const(c, owner.scope.clone(), !owner.inside);
            self.type_consts.entry(key).or_default().push(c);
        }

        let mut traits = Vec::new();
        for t in &members.traits {
            let ast::Ident { name, span } = &t.name;
            let tid = self.look(&self.trait_names, names::ItemKind::Trait, name);
            let tid = tid.ok_or_else(|| self.no_such("trait", name, *span))?;
            self.note_trait(tid, *span);
            traits.push((tid, t));
        }
        let mut fns = Fns::new();
        let mut within = None;
        for f in &members.fns {
            if f.native.is_some() {
                let within = within.get_or_insert_with(|| Within::new(name, &owner.params, owner.scope));
                self.add_native(Home::Type(head), within, f)?;
                continue;
            }
            let n = &f.name;
            let of = traits.iter().map(|(tid, _)| *tid);
            let of: Vec<u32> = of
                .filter(|t| self.trait_methods(*t).contains(&n.name.as_str()))
                .collect();
            if !owner.inside && of.is_empty() {
                return Err(match traits[..] {
                    [(tid, _)] => self.no_trait_method(tid, n),
                    _ => Diag::new(n.span, format!("none of these traits has a method `{}`", n.name)),
                });
            }
            if let Some(tid) = of.first()
                && let Some(d) = f.params.iter().find_map(|p| p.default.as_ref())
            {
                let trait_ = &self.traits[*tid as usize].name;
                let e = Diag::new(d.span, format!("only the trait `{trait_}` can give this a default"));
                return Err(e.help(match *tid {
                    ORD | CODEC => "it gives none, so leave it out",
                    tid if operators::is_operator(tid) => "it gives none, so leave it out",
                    _ => "write it there, and leave it out here",
                }));
            }
            if fns.contains_key(n.name.as_str()) && !owner.inside {
                return err(n.span, format!("method `{}` is written twice", n.name));
            }
            let replaces = of.iter().copied().find(|t| self.has_default(*t, &n.name));
            // An enum backed by values gets methods without a body, which nobody can mark.
            if f.over.is_some() != replaces.is_some() && f.body.is_some() {
                let d = self.wrong_over(owner, f, &of, replaces, &traits);
                self.diags.push(d);
            }
            let (sig, scope) = self.sig(f, &owner.params, owner.scope)?;
            let key = (head, n.name.clone());
            // A method may share a variant's name: `$r.ok()` cannot be mistaken for `ok(..)`.
            let is_variant = matches!(head, Head::Adt(id) if self.variant_named(id, &key.1).is_some());
            let has_const = self
                .type_consts
                .get(&key)
                .is_some_and(|all| all.iter().any(|c| self.sees_const(*c)));
            let taken = owner.inside && self.methods.contains_key(&key) || has_const;
            if taken || is_variant && !sig.has_self {
                return err(n.span, format!("`{}` already exists on `{name}`", key.1));
            }
            let owner_name = match owner.head {
                Head::Adt(id) => {
                    let adt = &self.adts[id as usize];
                    format!("{}{}", adt.module, adt.name)
                }
                _ => owner.name.to_string(),
            };
            let fid = self.add_fn(sig, f, scope, Some(format!("{owner_name}.{}", n.name)));
            fns.insert(&n.name, (fid, f));
            // A method of a trait can be used wherever the trait can, and shows it.
            let open = of.iter().find(|t| self.traits[**t as usize].public);
            if let Some(tid) = open.filter(|_| !f.public) {
                let trait_ = &self.traits[*tid as usize];
                let kind = if trait_.module.is_empty() { "built-in" } else { "`pub`" };
                let msg = format!(
                    "`{}` is for the {kind} trait `{}`, so it needs a `pub`",
                    n.name, trait_.name
                );
                // The rest still counts, so that all of these show at once.
                let over = if replaces.is_some() { "over " } else { "" };
                self.diags
                    .push(Diag::new(n.span, msg).help(format!("write `pub {over}fn {}`", n.name)));
            }
            if !owner.inside && f.public && open.is_none() {
                let msg = format!("`{}` cannot have a `pub`, as its trait has none", n.name);
                return Err(Diag::new(n.span, msg).help("remove this, or write `pub trait` where the trait is"));
            }
            if owner.inside {
                // Everything in the prelude can be used.
                if !f.public && open.is_none() && self.file != PRELUDE {
                    self.private_fns.insert(fid, self.prefix());
                }
                self.methods.insert(key, fid);
            }
            self.serves.insert(fid, of);
        }
        for (tid, t) in traits {
            self.implement(owner, tid, t, &fns)?;
        }
        for (fid, f) in fns.values() {
            self.name_as_traits(*fid, f)?;
        }
        Ok(())
    }

    fn sig_matches(&self, want: &Sig, got: &Sig, self_param: u32, self_ty: &Ty) -> bool {
        let (a, b) = (&want.params[want.outer..], &got.params[got.outer..]);
        let mut sub = Subst::from([(self_param, self_ty.clone())]);
        for (x, y) in a.iter().zip(b) {
            sub.insert(*x, Ty::Param(*y));
        }
        a.len() == b.len()
            && want.unnamed == got.unnamed
            && a.iter().zip(b).all(|(x, y)| {
                let (x, y) = (&self.params[*x as usize], &self.params[*y as usize]);
                x.bounds.iter().all(|b| y.bounds.contains(b))
                    && y.bounds.iter().all(|b| x.bounds.contains(b))
                    && x.item.as_ref().map(|t| infer::subst(t, &sub)) == y.item
            })
            && want.inputs.len() == got.inputs.len()
            && want.has_self == got.has_self
            && want
                .inputs
                .iter()
                .zip(&got.inputs)
                .all(|(x, y)| body::caller_mode(x.0) == body::caller_mode(y.0) && infer::subst(&x.1, &sub) == y.1)
            && infer::subst(&want.ret, &sub) == got.ret
    }

    /// What a type writes for a method of a trait.
    fn show_method(&self, tid: u32, sig: &Sig) -> String {
        let word = if self.traits[tid as usize].public {
            "`pub fn"
        } else {
            "`fn"
        };
        self.show_sig(sig).replacen("`fn", word, 1)
    }

    fn show_sig(&self, sig: &Sig) -> String {
        let inputs: Vec<String> = sig
            .inputs
            .iter()
            .enumerate()
            .map(|(i, (m, t))| {
                let prefix = if m.by_ref { "&@" } else { "$" };
                if i == 0 && sig.has_self {
                    format!("{prefix}self")
                } else {
                    let deferred = !m.by_ref && !m.immediate && matches!(t, Ty::Fn(..));
                    let name = sig.named.get(i - usize::from(sig.has_self)).map(|(n, _)| n.as_str());
                    let name = name.filter(|n| !n.is_empty()).unwrap_or("_");
                    let deferred = if deferred { "deferred " } else { "" };
                    format!("{prefix}{name}: {deferred}{}", self.show(t))
                }
            })
            .collect();
        let ret = if sig.ret == Ty::Unit {
            String::new()
        } else {
            format!(": {}", self.show(&sig.ret))
        };
        format!("`fn {}({}){ret}`", sig.name, inputs.join(", "))
    }

    fn find_main(&mut self, items: &[Item], end: Span, needed: bool) -> Option<(u32, Span)> {
        let found = items.iter().find_map(|i| match i {
            Item::Fn(f) if f.name.name == "main" => Some(f.name.span),
            _ => None,
        });
        let Some(span) = found else {
            if needed {
                self.diags.push(
                    Diag::new(end, "there is no `main` function").help(if self.tests.is_empty() {
                        "add `fn main() { .. }`"
                    } else {
                        "add `fn main() { .. }`, or run the tests with `cardinal test`"
                    }),
                );
            }
            return None;
        };
        self.file = ENTRY;
        let fid = self.fn_names[&self.own("main")];
        let sig = &self.fns[fid as usize];
        // Any other number or value would be lost.
        let is_code = |t: &Ty| matches!(t, Ty::Unit | Ty::Int(IntTy::Int));
        let ret_ok = is_code(&sig.ret) || matches!(&sig.ret, Ty::Adt(RESULT, of) if is_code(&of[0]));
        if !sig.inputs.is_empty() || !sig.params.is_empty() || !ret_ok {
            self.diags.push(Diag::new(
                span,
                "`main` takes no parameters and returns nothing, an `int` or a `result` with one of them",
            ));
        }
        Some((fid, span))
    }
}

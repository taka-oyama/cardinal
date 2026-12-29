//! Recursive-descent parser.
//!
//! A newline ends a statement, a field and a variant. Inside parentheses and brackets newlines are
//! ignored, and a line that starts with `.` continues the one above it, unless
//! it begins the next arm of a `match` or follows a statement such as `if .. { .. }`.

use crate::ast::*;
use crate::lexer::{StrPart, Tok, Token, lex};
use crate::source::{Diag, Span};
use crate::types::IntTy;

type R<T> = Result<T, Diag>;

const MAX_DEPTH: u32 = 500;

/// The precedence of `==`, `<` and the like.
const COMPARE: u8 = 3;
/// The precedence of `...` and `..<`.
const RANGE: u8 = 4;

/// Operators of other languages, and what to write here.
const FOREIGN: [(&str, &str); 4] = [("&&", "and"), ("||", "or"), ("..", "..<"), ("..=", "...")];

pub fn parse(text: &str, base: u32) -> R<File> {
    let mut p = Parser::new(lex(text, base)?);
    let mut file = File {
        module: p.module()?,
        ..File::default()
    };
    while p.is_word("use") {
        p.uses(&mut file.uses)?;
    }
    while p.peek() != &Tok::Eof {
        file.items.push(p.item()?);
    }
    file.dot_lines = p.dot_lines;
    Ok(file)
}

/// Only reads the module of a file, so that the rest may have errors.
pub fn module(text: &str) -> R<Option<Ident>> {
    let Some(header) = crate::lexer::module_header(text)? else {
        return Ok(None);
    };
    Parser::new(header).module()
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// Inside `(..)` or `[..]`, where newlines do not end anything.
    in_parens: bool,
    /// In the head of `if`, `while`, `for` or `match`, where `Name {` is not a struct literal.
    in_head: bool,
    /// Whether the function being parsed has used `yield`.
    yields: bool,
    depth: u32,
    /// Where the statement being parsed begins.
    stmt_start: usize,
    /// See `File::dot_lines`.
    dot_lines: Vec<u32>,
}

/// Where the methods stand that are being parsed.
enum Owner<'a> {
    Type {
        /// What stands before them.
        parts: &'a str,
        /// The first line, up to its `{`.
        head: &'a str,
        has_traits: bool,
    },
    Trait,
    Extend,
}

/// Whether the `}` of a block ends this, so that as a statement it goes on no further.
fn ends_in_block(e: &Expr) -> bool {
    use ExprKind::*;
    matches!(
        e.kind,
        If(..) | Match(..) | Block(_) | Loop(..) | While(..) | For { .. }
    )
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Int(..) | Tok::Float(..) => "a number".into(),
        Tok::Duration(_) => "a duration".into(),
        Tok::Instant(_) => "an instant".into(),
        Tok::Char(_) => "a `char`".into(),
        Tok::Str(_) => "a string".into(),
        Tok::Ident(n) | Tok::Label(n) => format!("`{n}`"),
        Tok::Var { name, mutable } => format!("`{}{name}`", if *mutable { '@' } else { '$' }),
        Tok::Kw(k) | Tok::Punct(k) => format!("`{k}`"),
        Tok::Eof => "the end".into(),
    }
}

/// Takes `Sortable<i64>` apart, which stands after `impl`.
fn trait_name(mut t: TypeExpr) -> R<TraitName> {
    let takes_form = matches!(
        t.name.as_str(),
        "Sortable" | "Codable" | "Iterable" | "Add" | "Sub" | "Mul" | "Div" | "Rem"
    );
    let form = if t.args.len() == 1 && takes_form {
        t.args.pop()
    } else {
        None
    };
    if !t.args.is_empty() {
        return Err(if takes_form {
            Diag::new(t.span, format!("`{}` takes one type", t.name))
                .help(format!("put several into a tuple: `{}<(..)>`", t.name))
        } else {
            Diag::new(t.span, "traits do not take type arguments")
        });
    }
    let name = Ident {
        name: t.name,
        span: t.span,
    };
    Ok(TraitName { name, form })
}

fn no_attributes(span: Span) -> Diag {
    Diag::new(span, "a method or a constant cannot have attributes")
        .help("only a function outside of types and traits can")
}

/// The error for `$lo...$hi` as a pattern.
fn no_limit(span: Span) -> Diag {
    Diag::new(span, "the ends of a range in a pattern must be written out")
        .help("use `between?` for others, as in `$x.between?($lo...$hi)`")
}

fn no_last(op: Span) -> Diag {
    Diag::new(op, "`..<` needs a last number").help("write `...` for a range without an end")
}

/// Checks that no parameter without a default follows one that has it. `what` is what they are called.
fn defaults_last(params: &[Param], what: &str) -> R<()> {
    let first = params.iter().position(|p| p.default.is_some());
    match params
        .iter()
        .skip(first.unwrap_or(params.len()))
        .find(|p| p.default.is_none())
    {
        Some(p) => Err(Diag::new(
            p.name.span,
            format!("this {what} needs a default, because one before it has one"),
        )
        .help(format!("put the {what}s without a default first"))),
        None => Ok(()),
    }
}

impl Parser {
    fn new(toks: Vec<Token>) -> Parser {
        Parser {
            toks,
            pos: 0,
            in_parens: false,
            in_head: false,
            yields: false,
            depth: 0,
            stmt_start: usize::MAX,
            dot_lines: vec![],
        }
    }

    // ---- token helpers ----

    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)].tok
    }

    fn span(&self) -> Span {
        self.toks[self.pos].span
    }

    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }

    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn is(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(q) | Tok::Kw(q) if *q == p)
    }

    /// Like `is`, but only when the token continues the current expression.
    fn continues(&self, p: &str) -> bool {
        self.is(p) && (self.in_parens || !self.toks[self.pos].nl)
    }

    fn eat(&mut self, p: &str) -> bool {
        let yes = self.is(p);
        if yes {
            self.bump();
        }
        yes
    }

    fn expect(&mut self, p: &str) -> R<Span> {
        if self.is(p) {
            Ok(self.bump().span)
        } else {
            Err(self.unexpected(&format!("`{p}`")))
        }
    }

    fn unexpected(&self, wanted: &str) -> Diag {
        Diag::new(
            self.span(),
            format!("expected {wanted}, found {}", describe(self.peek())),
        )
    }

    fn ident(&mut self, what: &str) -> R<Ident> {
        match self.peek().clone() {
            Tok::Ident(name) => Ok(Ident {
                name,
                span: self.bump().span,
            }),
            _ => Err(self.unexpected(what)),
        }
    }

    /// A name after `.` or of a method, which may also be `and`, `or` or `not`, as in `$a.or($b)`.
    fn member(&mut self, what: &str) -> R<Ident> {
        match *self.peek() {
            Tok::Kw(k @ ("and" | "or" | "not")) => Ok(Ident {
                name: k.into(),
                span: self.bump().span,
            }),
            _ => self.ident(what),
        }
    }

    /// Parses `item, item, ..` up to `close`, which it consumes.
    fn list<T>(&mut self, close: &str, mut item: impl FnMut(&mut Self) -> R<T>) -> R<Vec<T>> {
        let mut out = Vec::new();
        while !self.is(close) {
            out.push(item(self)?);
            if !self.eat(",") && !self.is(close) {
                return Err(self.unexpected(&format!("`,` or `{close}`")));
            }
        }
        self.bump();
        Ok(out)
    }

    /// The rest of `(a, b)` after its `(`. One item alone is only in parentheses, not a tuple.
    fn parts<T>(&mut self, what: &str, item: impl FnMut(&mut Self) -> R<T>) -> R<Vec<T>> {
        let start = self.prev_span();
        let parts = self.list(")", item)?;
        let span = start.to(self.prev_span());
        if parts.is_empty() {
            return Err(Diag::new(span, format!("`()` is not {what}")).help("write `nothing`"));
        }
        if parts.len() == 1 && matches!(self.toks[self.pos - 2].tok, Tok::Punct(",")) {
            return Err(Diag::new(span, "a tuple has at least two parts").help("remove the comma"));
        }
        Ok(parts)
    }

    /// Runs `f` with the newline and struct-literal rules set for a new context.
    fn context<T>(&mut self, in_parens: bool, in_head: bool, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let saved = (self.in_parens, self.in_head);
        (self.in_parens, self.in_head) = (in_parens, in_head);
        let r = f(self);
        (self.in_parens, self.in_head) = saved;
        r
    }

    /// Whether a word that is only special at the top level is next.
    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Ident(n) if n == word)
    }

    /// A name with any modules and types in front, as in `cart.Cart`.
    fn path(&mut self, what: &str) -> R<Ident> {
        let name = self.ident(what)?;
        self.rest_of_path(name)
    }

    fn rest_of_path(&mut self, mut name: Ident) -> R<Ident> {
        while self.continues(".") {
            self.bump();
            name = name.join(&self.ident("a name")?);
        }
        Ok(name)
    }

    // ---- items ----

    fn module(&mut self) -> R<Option<Ident>> {
        if !self.is_word("mod") {
            return Ok(None);
        }
        self.bump();
        let name = self.path("a module")?;
        self.not_slash()?;
        if self.is("{") {
            return Err(
                Diag::new(self.span(), "a module covers its whole file, so it has no braces")
                    .help("give each module a file of its own"),
            );
        }
        self.end_of_stmt()?;
        Ok(Some(name))
    }

    fn not_slash(&self) -> R<()> {
        if self.is("/") {
            return Err(self
                .unexpected("`.`")
                .help("the parts of a path are joined with `.`, as in `shop.cart`"));
        }
        Ok(())
    }

    /// `use a.b`, `use a.b as c` or `use a.{b, c as d}`.
    fn uses(&mut self, out: &mut Vec<Use>) -> R<()> {
        self.bump();
        let mut path = self.ident("a module")?;
        while self.continues(".") {
            self.bump();
            if self.is("*") {
                return Err(Diag::new(self.span(), "`use` takes names, not `*`").help(format!(
                    "name them, as in `use {0}.{{a, b}}`, or write `use {0}`",
                    path.name
                )));
            }
            if self.eat("{") {
                let start = self.prev_span();
                let names = self.list("}", |p| {
                    let mut name = p.ident("a name")?;
                    p.mark(&mut name);
                    let full = Ident {
                        name: format!("{}.{}", path.name, name.name),
                        span: name.span,
                    };
                    p.used(full)
                })?;
                if names.is_empty() {
                    return Err(Diag::new(start.to(self.prev_span()), "this `use` names nothing"));
                }
                out.extend(names);
                return self.end_of_stmt();
            }
            let mut part = self.ident("a name")?;
            let marked = self.mark(&mut part);
            path = path.join(&part);
            if marked {
                break;
            }
        }
        out.push(self.used(path)?);
        self.not_slash()?;
        self.end_of_stmt()
    }

    fn used(&mut self, path: Ident) -> R<Use> {
        let name = if self.eat("as") {
            let mut name = self.ident("a new name")?;
            self.mark(&mut name);
            name
        } else {
            Ident {
                name: path.name.rsplit('.').next().unwrap_or_default().into(),
                span: path.span,
            }
        };
        Ok(Use { path, name })
    }

    /// Explains a line that cannot stand among the items.
    fn misplaced(&self) -> Option<Diag> {
        let Tok::Ident(word) = self.peek() else { return None };
        let (msg, help) = match word.as_str() {
            "mod" => ("the `mod` line goes first in the file", "move this line up"),
            "use" => ("`use` goes at the top of the file, after `mod`", "move this line up"),
            "import" => ("there is no `import`", "write `use`, as in `use shop.Cart`"),
            "namespace" => (
                "there is no `namespace`",
                "write `mod shop` at the top of a file, and `use shop.Cart` in others",
            ),
            "extension" | "ext" => (
                "a type gets a trait from outside with `extend`",
                "write `extend str impl Slug { .. }`",
            ),
            "public" => ("there is no `public`", "write `pub`, as in `pub struct Cart`"),
            "export" => ("there is no `export`", "write `pub`, as in `pub struct Cart`"),
            "private" => (
                "there is no `private`",
                "leave it out, as everything without `pub` is private",
            ),
            _ => return None,
        };
        Some(Diag::new(self.span(), msg).help(help))
    }

    fn item(&mut self) -> R<Item> {
        const ITEMS: &str = "`fn`, `struct`, `enum`, `trait`, `extend`, `const` or `test`";
        if self.is_word("test") {
            return Ok(Item::Test(self.test()?));
        }
        if let Some(d) = self.misplaced() {
            return Err(d);
        }
        let attributes = self.attributes()?;
        let public = self.public()?;
        if self.marks_over(0) && self.peek_at(1) == &Tok::Kw("fn") {
            return Err(Diag::new(self.span(), "a function outside of types replaces nothing")
                .help("remove this, as only a method can replace the default of a trait"));
        }
        if public {
            self.after_pub()?;
        }
        if let Some(first) = attributes.first()
            && !self.is("struct")
            && !self.is("enum")
            && !self.is("fn")
        {
            return Err(Diag::new(
                first.span,
                "an attribute goes on a struct, an enum, a field, a variant or a function",
            ));
        }
        if self.is_word("extend") {
            return self.extend();
        }
        let Tok::Kw(kw) = *self.peek() else {
            return Err(self.unexpected(ITEMS));
        };
        match kw {
            "fn" => {
                if let Tok::Kw(k @ ("and" | "or" | "not")) = *self.peek_at(1) {
                    return Err(Diag::new(self.toks[self.pos + 1].span, format!("`{k}` is an operator"))
                        .help("only a method can have this name"));
                }
                let func = self.func(public, false)?;
                Ok(Item::Fn(Fn { attributes, ..func }))
            }
            "struct" => {
                self.bump();
                let name = self.path("a struct name")?;
                let generics = self.generics()?;
                let head = format!("struct {}{}", name.name, show_generics(&generics));
                let (fields, members) = self.type_body("fields", head, |p, attributes| {
                    // A field can have the name `pub` too.
                    let public = p.peek_at(1) != &Tok::Punct(":") && p.public()?;
                    let name = p.ident("a field name")?;
                    p.expect(":")?;
                    let ty = p.ty()?;
                    Ok(Field {
                        attributes,
                        public,
                        name,
                        ty,
                    })
                })?;
                Ok(Item::Struct {
                    attributes,
                    public,
                    name,
                    generics,
                    fields,
                    members,
                })
            }
            "enum" => {
                self.bump();
                let name = self.path("an enum name")?;
                let generics = self.generics()?;
                let mut head = format!("enum {}{}", name.name, show_generics(&generics));
                let backing = self.backing()?;
                if let Some(ty) = &backing {
                    head += &format!(": {ty}");
                }
                let (variants, mut members) = self.type_body("variants", head, |p, attributes| {
                    if p.is_word("pub") && matches!(p.peek_at(1), Tok::Ident(_)) {
                        return Err(Diag::new(p.span(), "a variant can be used wherever its enum can")
                            .help(format!("remove this, and write `pub enum {}`", name.name)));
                    }
                    let variant = p.ident("a variant name")?;
                    let (types, make) = match &backing {
                        Some(ty) if p.is("(") => {
                            let msg = format!("`{}` stands for a value, so it cannot hold others", variant.name);
                            return Err(Diag::new(p.span(), msg)
                                .help(format!("remove this, or the `: {ty}` after `{}`", name.name)));
                        }
                        None if p.eat("(") => p.variant_fields(&variant)?,
                        _ => (vec![], None),
                    };
                    let value = p.variant_value(&name, backing.as_ref(), &variant)?;
                    Ok(Variant {
                        attributes,
                        name: variant,
                        types,
                        make,
                        value,
                    })
                })?;
                if let Some(ty) = &backing {
                    add_value_fns(&name, ty, &variants, &mut members)?;
                }
                Ok(Item::Enum {
                    attributes,
                    public,
                    name,
                    generics,
                    backing,
                    variants,
                    members,
                })
            }
            "trait" => {
                self.bump();
                let name = self.ident("a trait name")?;
                let generics = self.generics()?;
                Ok(Item::Trait {
                    public,
                    name,
                    generics,
                    fns: self.members(&Owner::Trait)?.fns,
                })
            }
            "impl" => Err(self.old_impl()?),
            "const" => Ok(Item::Const(self.constant(public)?)),
            _ => Err(self.unexpected(ITEMS)),
        }
    }

    /// `extend str impl Slug { .. }`, whose `{}` can be left out if it holds nothing.
    fn extend(&mut self) -> R<Item> {
        self.bump();
        let generics = self.generics()?;
        let target = self.ty()?;
        let traits = self.traits()?;
        let mut members = Members::default();
        if self.is("{") {
            members = self.members(&Owner::Extend)?;
        } else if self.peek() != &Tok::Eof && self.end_of_stmt().is_err() {
            return Err(self.unexpected("`{` or a new line"));
        }
        members.traits = traits;
        Ok(Item::Extend {
            generics,
            target,
            members,
        })
    }

    /// The traits in `impl Prints, Sortable<str>`, if that is next.
    fn traits(&mut self) -> R<Vec<TraitName>> {
        if self.is(":") || self.is_word("implements") {
            return Err(Diag::new(self.span(), "the traits of a type stand after `impl`")
                .help("write it as in `struct Card impl Prints, Draws { .. }`"));
        }
        let mut out = Vec::new();
        if !self.eat("impl") {
            return Ok(out);
        }
        loop {
            if !matches!(self.peek(), Tok::Ident(_)) {
                return Err(self.unexpected("a trait name"));
            }
            let t = self.ty()?;
            out.push(trait_name(t)?);
            if self.is("+") {
                return Err(Diag::new(self.span(), "there is a `,` between the traits of a type")
                    .help("`+` only joins the bounds of a type parameter"));
            }
            if !self.eat(",") {
                return Ok(out);
            }
        }
    }

    /// The error for `impl Slug for str { .. }` and `impl Player { .. }`, which shows what to write.
    fn old_impl(&mut self) -> R<Diag> {
        let start = self.bump().span;
        let generics = show_generics(&self.generics()?);
        let first = self.ty()?;
        if !self.eat("for") {
            let msg = "methods and constants go inside the type, not in an `impl`";
            return Ok(Diag::new(start.to(first.span), msg).help(format!(
                "write them in the `{{ .. }}` of `{0}`, or add a trait with `extend{generics} {0} impl Trait {{ .. }}`",
                first
            )));
        }
        let target = self.ty()?;
        let body = if self.is("{") { " { .. }" } else { "" };
        let msg = "a type gets a trait from outside with `extend`, not with `impl .. for ..`";
        Ok(Diag::new(start.to(target.span), msg).help(format!("write `extend{generics} {target} impl {first}{body}`")))
    }

    /// The error for an `impl` inside of a type whose first line is `head`.
    fn impl_inside(&mut self, head: &str, has_traits: bool) -> R<Diag> {
        let start = self.bump().span;
        self.generics()?;
        let first = self.ty()?;
        let msg = "the traits of a type stand on its first line";
        let joined = if has_traits { "," } else { " impl" };
        Ok(Diag::new(start.to(first.span), msg).help(format!(
            "write `{head}{joined} {first} {{ .. }}`, and put the methods next to the others"
        )))
    }

    /// The values in `#[..]`, if there are any. There can be several of these.
    fn attributes(&mut self) -> R<Vec<Expr>> {
        let mut out = Vec::new();
        while self.is("#[") {
            let start = self.bump().span;
            let new = self.context(true, false, |p| p.list("]", Self::expr))?;
            if new.is_empty() {
                return Err(Diag::new(start.to(self.prev_span()), "`#[]` holds no attribute"));
            }
            out.extend(new);
        }
        Ok(out)
    }

    /// Takes a `pub`, if it is next.
    fn public(&mut self) -> R<bool> {
        if !self.is_word("pub") {
            return Ok(false);
        }
        self.bump();
        if self.is("(") {
            return Err(Diag::new(self.span(), "`pub` takes no parentheses")
                .help("with `pub`, all modules can use this, and without it only its own module"));
        }
        Ok(true)
    }

    /// Checks that `pub` stands in front of something that has a name.
    fn after_pub(&self) -> R<()> {
        let (msg, help) = match self.peek() {
            // The error for the `impl` itself says more.
            Tok::Kw("fn" | "struct" | "enum" | "trait" | "const" | "impl") => return Ok(()),
            Tok::Ident(n) if n == "extend" => (
                "an `extend` has no `pub`",
                "remove it, as a trait holds in every module",
            ),
            Tok::Ident(n) if n == "mod" => ("a module has no `pub`", "remove it, as all files can use every module"),
            Tok::Ident(n) if n == "use" => ("a `use` has no `pub`", "remove it, as a `use` counts for its file only"),
            Tok::Ident(n) if n == "test" => ("a test has no `pub`", "remove it"),
            _ => return Err(self.unexpected("`fn`, `struct`, `enum`, `trait` or `const` after `pub`")),
        };
        Err(Diag::new(self.prev_span(), msg).help(help))
    }

    fn constant(&mut self, public: bool) -> R<Const> {
        self.bump();
        let name = self.ident("a constant name")?;
        if self.is("=") || self.is(":=") {
            return Err(Diag::new(name.span, "a constant needs its type").help(format!(
                "write it after the name, as in `const {}: i64 = ..`",
                name.name
            )));
        }
        self.expect(":")?;
        let ty = self.ty()?;
        self.expect("=")?;
        let value = self.expr()?;
        self.no_comma("a constant")?;
        self.end_of_stmt()?;
        Ok(Const {
            public,
            name,
            ty,
            value,
        })
    }

    /// `test("name") { .. }`. Only its place makes `test` special, so other things can have this name.
    fn test(&mut self) -> R<Fn> {
        const FORM: &str = "write `test(\"name\") { .. }`";
        self.bump();
        self.expect("(")?;
        let name = match self.peek().clone() {
            Tok::Str(parts) => Ident {
                span: self.bump().span,
                name: match parts.as_slice() {
                    [] => String::new(),
                    [StrPart::Lit(s)] => s.trim().into(),
                    _ => return Err(Diag::new(self.prev_span(), "a test's name cannot have code in it")),
                },
            },
            _ => return Err(self.unexpected("the test's name, a string").help(FORM)),
        };
        if name.name.is_empty() || name.name.contains('\n') {
            return Err(Diag::new(name.span, "a test's name is one line of text"));
        }
        if self.is(",") {
            return Err(self
                .unexpected("`)`")
                .help(format!("{FORM}, with the code after the `)`")));
        }
        self.expect(")")?;
        self.yields = false;
        let body = self.block()?;
        if self.yields {
            return Err(Diag::new(name.span, "a test cannot use `yield`"));
        }
        Ok(Fn {
            attributes: vec![],
            public: false,
            over: None,
            name,
            generics: vec![],
            self_mode: None,
            params: vec![],
            ret: None,
            body: Some(body),
            yields: false,
        })
    }

    /// The type of what the variants of an enum stand for, if a `:` is next.
    fn backing(&mut self) -> R<Option<TypeExpr>> {
        if !self.eat(":") {
            return Ok(None);
        }
        let ty = self.ty()?;
        if ty.name == "str" || IntTy::ALL.iter().any(|t| t.name() == ty.name) {
            return Ok(Some(ty));
        }
        Err(Diag::new(
            ty.span,
            format!("an enum is backed by `str` or an integer type, not by `{ty}`"),
        )
        .help("write it as in `enum Status: i64 { .. }`; traits go after `impl`"))
    }

    /// What a variant stands for, as in `not_found = 404`. All of them say it if the enum has a `backing`.
    fn variant_value(&mut self, enum_: &Ident, backing: Option<&TypeExpr>, variant: &Ident) -> R<Option<Expr>> {
        match backing {
            Some(_) if self.eat("=") => Ok(Some(self.expr()?)),
            Some(ty) => {
                let value = if ty.name == "str" { "\"..\"" } else { "1" };
                Err(Diag::new(
                    variant.span,
                    format!("`{}` needs a value, like all in this enum", variant.name),
                )
                .help(format!("write it as in `{} = {value}`", variant.name)))
            }
            None if self.is("=") => {
                let ty = match self.peek_at(1) {
                    Tok::Str(_) => "str",
                    _ => "i64",
                };
                Err(Diag::new(
                    self.span(),
                    format!("`{}` does not say what type its values have", enum_.name),
                )
                .help(format!("write it after the name, as in `enum {}: {ty}`", enum_.name)))
            }
            None => Ok(None),
        }
    }

    /// What a variant holds, after its `(`: only types, or fields with a name.
    fn variant_fields(&mut self, variant: &Ident) -> R<(Vec<TypeExpr>, Option<Box<Fn>>)> {
        let mode = Mode {
            by_ref: false,
            mutable: false,
            immediate: false,
        };
        let fields = self.list(")", |p| {
            if p.is_word("pub") && matches!(p.peek_at(1), Tok::Ident(_)) {
                return Err(
                    Diag::new(p.span(), "the fields of a variant can be used wherever its enum can")
                        .help("remove this"),
                );
            }
            if let (Tok::Var { name, .. }, Tok::Punct(":")) = (p.peek(), p.peek_at(1)) {
                return Err(Diag::new(p.span(), "a field has no `$` or `@`").help(format!("write `{name}: ..`")));
            }
            let name = p.arg_name();
            let ty = p.ty()?;
            if name.is_none() && p.is("=") {
                return Err(Diag::new(p.span(), "only a field with a name can have a default")
                    .help(format!("write `{}(name: {ty} = ..)`", variant.name)));
            }
            let default = p.default_value(&mode)?;
            Ok((name, ty, default))
        })?;
        let types = fields.iter().map(|(_, ty, _)| ty.clone()).collect();
        if fields.iter().all(|(name, ..)| name.is_none()) {
            return Ok((types, None));
        }
        let mut params: Vec<Param> = Vec::new();
        for (name, ty, default) in fields {
            let Some(name) = name else {
                return Err(Diag::new(ty.span, "a variant names all of its fields or none")
                    .help(format!("give this one a name, as in `name: {ty}`")));
            };
            if params.iter().any(|p| p.name.name == name.name) {
                return Err(Diag::new(name.span, format!("field `{}` is declared twice", name.name)));
            }
            params.push(Param {
                name,
                pat: None,
                mode,
                ty,
                default,
            });
        }
        defaults_last(&params, "field")?;
        let make = Fn {
            attributes: vec![],
            public: false,
            over: None,
            name: variant.clone(),
            generics: vec![],
            self_mode: None,
            params,
            ret: None,
            body: None,
            yields: false,
        };
        Ok((types, Some(Box::new(make))))
    }

    /// What follows the name of a struct or enum: its traits, and in the `{ .. }` its fields or variants
    /// and then its other members. A `,` or a newline ends a field or variant. `what` names them, and
    /// `part` parses one of them after its attributes. `head` is the text up to here.
    fn type_body<T>(
        &mut self,
        what: &str,
        mut head: String,
        mut part: impl FnMut(&mut Self, Vec<Expr>) -> R<T>,
    ) -> R<(Vec<T>, Members)> {
        let traits = self.traits()?;
        for (i, t) in traits.iter().enumerate() {
            head += &format!("{} {t}", if i == 0 { " impl" } else { "," });
        }
        self.expect("{")?;
        let mut parts = Vec::new();
        while !self.is("}") && !self.at_member() {
            let attributes = self.attributes()?;
            if let Some(first) = attributes.first().filter(|_| self.at_member()) {
                return Err(no_attributes(first.span));
            }
            parts.push(part(self, attributes)?);
            if !self.eat(",") && !self.toks[self.pos].nl && !self.is("}") && !self.at_member() {
                return Err(self.unexpected("`,`, a new line or `}`"));
            }
        }
        let members = self.rest_of_members(&Owner::Type {
            parts: what,
            head: &head,
            has_traits: !traits.is_empty(),
        })?;
        Ok((parts, Members { traits, ..members }))
    }

    /// Whether a method or a constant is next, or an `impl`, which has an error of its own.
    fn at_member(&self) -> bool {
        let mut n = 0;
        while let Tok::Ident(word) = self.peek_at(n) {
            let same_line = self.toks.get(self.pos + n + 1).is_some_and(|t| !t.nl);
            if same_line && word == "pub" || self.marks_over(n) {
                n += 1;
            } else {
                break;
            }
        }
        matches!(self.peek_at(n), Tok::Kw("fn" | "const" | "impl"))
    }

    /// Whether the word `n` tokens from here is `over`, or `override` in its place, and not the name of a
    /// field or variant that ends its line.
    fn marks_over(&self, n: usize) -> bool {
        let same_line = self.toks.get(self.pos + n + 1).is_some_and(|t| !t.nl);
        same_line && matches!(self.peek_at(n), Tok::Ident(w) if w == "over" || w == "override")
    }

    /// Takes the `over` of a method, if it is next. It goes after the `pub`.
    fn over(&mut self, of: &Owner) -> R<Option<Span>> {
        if !self.at_member() || !self.marks_over(0) {
            return Ok(None);
        }
        if self.is_word("override") {
            return Err(Diag::new(self.span(), "there is no `override`").help("write `over`, as in `over fn show`"));
        }
        let span = self.bump().span;
        if matches!(of, Owner::Trait) {
            return Err(Diag::new(span, "a trait replaces no defaults")
                .help("remove this, and write `over` in the types that replace this method"));
        }
        if self.is_word("pub") {
            return Err(Diag::new(self.span(), "`pub` goes in front of `over`").help("write `pub over fn`"));
        }
        if !self.is("fn") {
            return Err(Diag::new(span, "only a method can be marked `over`").help("remove this"));
        }
        Ok(Some(span))
    }

    fn members(&mut self, of: &Owner) -> R<Members> {
        self.expect("{")?;
        self.rest_of_members(of)
    }

    /// Constants and methods up to the `}`, which it consumes.
    fn rest_of_members(&mut self, of: &Owner) -> R<Members> {
        let mut out = Members::default();
        while !self.eat("}") {
            let attributes = self.attributes()?;
            if !self.at_member() && matches!(self.peek(), Tok::Ident(_)) {
                match of {
                    Owner::Type { parts, .. } => {
                        return Err(Diag::new(self.span(), format!("the {parts} of a type come first"))
                            .help("move this up, in front of all methods and constants"));
                    }
                    Owner::Extend => {
                        return Err(Diag::new(self.span(), "an `extend` cannot add fields or variants")
                            .help("it holds the methods of its traits, and constants for them"));
                    }
                    Owner::Trait => {}
                }
            }
            if let Some(first) = attributes.first() {
                return Err(no_attributes(first.span));
            }
            let public = self.public()?;
            let over = self.over(of)?;
            if self.is("impl") {
                return Err(match of {
                    Owner::Type { head, has_traits, .. } => self.impl_inside(head, *has_traits)?,
                    Owner::Trait => self.unexpected("`fn` or `}`"),
                    Owner::Extend => self.unexpected("`fn`, `const` or `}`"),
                });
            }
            if public && self.is("const") && matches!(of, Owner::Extend) {
                return Err(
                    Diag::new(self.prev_span(), "a constant in an `extend` is only for its own module")
                        .help("remove this, or put the constant outside of the `extend`"),
                );
            }
            if public && matches!(of, Owner::Trait) {
                return Err(Diag::new(
                    self.prev_span(),
                    "the methods of a trait can be used wherever the trait can",
                )
                .help("remove this, and write `pub trait` where the trait is"));
            }
            if self.is("const") {
                if let Owner::Trait = of {
                    return Err(Diag::new(self.span(), "a trait has no constants")
                        .help("declare a method that gives the value, or put this in a type"));
                }
                out.consts.push(self.constant(public)?);
                continue;
            }
            if !self.is("fn") {
                return Err(self.unexpected(match of {
                    Owner::Trait => "`fn` or `}`",
                    _ => "`fn`, `const` or `}`",
                }));
            }
            let func = self.func(public, matches!(of, Owner::Trait))?;
            out.fns.push(Fn { over, ..func });
            self.no_comma("a method")?;
        }
        Ok(out)
    }

    /// Checks that no `,` follows this member of a type.
    fn no_comma(&self, member: &str) -> R<()> {
        if self.is(",") {
            return Err(Diag::new(self.span(), format!("no `,` goes after {member}")).help("remove it"));
        }
        Ok(())
    }

    fn generics(&mut self) -> R<Vec<Generic>> {
        if !self.eat("<") {
            return Ok(vec![]);
        }
        let start = self.prev_span();
        let params = self.list(">", |p| {
            let name = p.ident("a type parameter")?;
            let mut bounds = Vec::new();
            if p.eat(":") {
                bounds.push(p.bound()?);
                while p.eat("+") {
                    bounds.push(p.bound()?);
                }
                if p.is("<") {
                    let bound = bounds.last().map_or("", |b| &b.name.name);
                    return Err(p.unexpected("`,` or `>`").help(format!("write only `{bound}` here")));
                }
            }
            Ok(Generic { name, bounds })
        })?;
        if params.is_empty() {
            return Err(Diag::new(start.to(self.prev_span()), "`<>` has no type parameters"));
        }
        Ok(params)
    }

    /// A trait that a type parameter must have. Only `Iterable<T>` names a type here.
    fn bound(&mut self) -> R<TraitName> {
        let name = self.path("a trait name")?;
        if name.name != "Iterable" || !self.is("<") {
            return Ok(TraitName { name, form: None });
        }
        self.depth += 1;
        trait_name(self.ty_after(name)?)
    }

    fn mode_and_name(&mut self) -> R<(Mode, Ident)> {
        let start = self.span();
        let by_ref = self.eat("&");
        match self.peek().clone() {
            Tok::Var { name, mutable } => {
                let span = start.to(self.bump().span);
                let mode = Mode {
                    by_ref,
                    mutable,
                    immediate: false,
                };
                Ok((mode, Ident { name, span }))
            }
            Tok::Ident(n) if n == "self" => Err(Diag::new(self.span(), "`self` alone is the type, not the value")
                .help("write `$self` or `@self`, with `&` in front to take it by reference")),
            _ => Err(self.unexpected("a variable such as `$name` or `@name`")),
        }
    }

    /// A parameter without its type. A tuple or `_` in its place leaves the name empty.
    fn param(&mut self) -> R<(Mode, Ident, Option<Pat>)> {
        if !self.is("(") && !matches!(self.peek(), Tok::Ident(n) if n == "_") {
            let (mode, name) = self.mode_and_name()?;
            return Ok((mode, name, None));
        }
        let pat = self.simple_pattern()?;
        let mode = Mode {
            by_ref: false,
            mutable: false,
            immediate: false,
        };
        let name = Ident {
            name: String::new(),
            span: pat.span,
        };
        let pat = Some(pat).filter(|p| !matches!(p.kind, PatKind::Wild));
        Ok((mode, name, pat))
    }

    /// A parameter's type, which says whether a function passed to it is `deferred`.
    fn param_ty(&mut self, mode: &mut Mode) -> R<TypeExpr> {
        let deferred = !mode.by_ref && self.deferred_fn();
        if deferred {
            self.bump();
        }
        let ty = self.ty()?;
        mode.immediate = ty.func.is_some() && !deferred && !mode.by_ref;
        Ok(ty)
    }

    /// The value after a parameter's type that a call can leave out, as in `$tries: i64 = 3`.
    fn default_value(&mut self, mode: &Mode) -> R<Option<Expr>> {
        if !self.eat("=") {
            return Ok(None);
        }
        let value = self.context(true, false, Self::expr)?;
        if mode.by_ref {
            return Err(
                Diag::new(value.span, "a parameter that takes a reference cannot have a default")
                    .help("take the value itself, without the `&`"),
            );
        }
        Ok(Some(value))
    }

    fn deferred_fn(&self) -> bool {
        let next = self.toks.get(self.pos + 1).map(|t| &t.tok);
        matches!(self.peek(), Tok::Ident(n) if n == "deferred") && matches!(next, Some(Tok::Kw("fn")))
    }

    fn func(&mut self, public: bool, body_optional: bool) -> R<Fn> {
        self.expect("fn")?;
        let mut name = self.member("a function name")?;
        self.mark(&mut name);
        let generics = self.generics()?;
        self.expect("(")?;
        let mut self_mode = None;
        let mut first = true;
        let params = self
            .list(")", |p| {
                let (mut mode, name, pat) = p.param()?;
                let is_first = std::mem::take(&mut first);
                if name.name == "self" {
                    if !is_first {
                        return Err(Diag::new(name.span, "`self` must be the first parameter"));
                    }
                    self_mode = Some((mode, name.span));
                    return Ok(None);
                }
                p.expect(":")?;
                let ty = p.param_ty(&mut mode)?;
                let default = p.default_value(&mode)?;
                Ok(Some(Param {
                    name,
                    pat,
                    mode,
                    ty,
                    default,
                }))
            })?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        defaults_last(&params, "parameter")?;
        let ret = self.result()?;
        self.yields = false;
        let body = if body_optional && !self.is("{") {
            None
        } else {
            Some(self.block()?)
        };
        if body.is_none()
            && let Some(p) = params.iter().find_map(|p| p.pat.as_ref())
        {
            return Err(Diag::new(p.span, "nothing here uses the parts of this tuple").help("give it one name"));
        }
        Ok(Fn {
            attributes: vec![],
            public,
            over: None,
            name,
            generics,
            self_mode,
            params,
            ret,
            body,
            yields: self.yields,
        })
    }

    /// The type of what a function gives, after its parameters.
    fn result(&mut self) -> R<Option<TypeExpr>> {
        if self.eat("->") {
            let at = self.prev_span();
            let form = match self.ty() {
                Ok(ty) => format!("write `: {ty}`"),
                Err(_) => "write `:` and the type, as in `fn load($id: i64): str`".into(),
            };
            return Err(Diag::new(at, "the type of a result stands after a `:`, not a `->`").help(form));
        }
        Ok(if self.eat(":") { Some(self.ty()?) } else { None })
    }

    fn ty(&mut self) -> R<TypeExpr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diag::new(self.span(), "this type is nested too deeply"));
        }
        if self.deferred_fn() {
            return Err(Diag::new(self.span(), "only a parameter can be marked `deferred`")
                .help("remove the mark; a function that is stored or returned is always deferred"));
        }
        if self.is("fn") {
            let start = self.bump().span;
            self.expect("(")?;
            let params = self.list(")", Self::fn_type_param)?;
            let ret = self.result()?;
            self.depth -= 1;
            return Ok(TypeExpr {
                name: "fn".into(),
                args: vec![],
                func: Some(Box::new(FnType { params, ret })),
                span: start.to(self.prev_span()),
            });
        }
        if self.eat("(") {
            let start = self.prev_span();
            let mut args = self.parts("a type", Self::ty)?;
            self.depth -= 1;
            if args.len() == 1 {
                return Ok(args.remove(0));
            }
            return Ok(TypeExpr {
                name: String::new(),
                args,
                func: None,
                span: start.to(self.prev_span()),
            });
        }
        let name = self.ident("a type")?;
        self.ty_after(name)
    }

    /// `T`, `&$T` or `&@T` in a function type.
    fn fn_type_param(&mut self) -> R<(Mode, TypeExpr)> {
        let mut mode = Mode {
            by_ref: self.eat("&"),
            mutable: false,
            immediate: false,
        };
        if !mode.by_ref {
            let ty = self.param_ty(&mut mode)?;
            return Ok((mode, ty));
        }
        match self.peek().clone() {
            Tok::Var { name, mutable } if name == "fn" && self.peek_at(1) == &Tok::Punct("(") => {
                mode.mutable = mutable;
                self.depth += 1;
                let start = self.bump().span;
                self.expect("(")?;
                let params = self.list(")", Self::fn_type_param)?;
                let ret = self.result()?;
                self.depth -= 1;
                Ok((
                    mode,
                    TypeExpr {
                        name: "fn".into(),
                        args: vec![],
                        func: Some(Box::new(FnType { params, ret })),
                        span: start.to(self.prev_span()),
                    },
                ))
            }
            Tok::Var { name, mutable } => {
                mode.mutable = mutable;
                self.depth += 1;
                let span = self.bump().span;
                Ok((mode, self.ty_after(Ident { name, span })?))
            }
            Tok::Punct(p @ ("$" | "@")) => {
                mode.mutable = p == "@";
                self.bump();
                Ok((mode, self.ty()?))
            }
            _ => Err(self.unexpected("`$` or `@` and a type, as in `&@Player`")),
        }
    }

    fn ty_after(&mut self, name: Ident) -> R<TypeExpr> {
        let name = self.rest_of_path(name)?;
        let args = if self.eat("<") {
            let start = self.prev_span();
            let args = self.list(">", Self::ty)?;
            if args.is_empty() {
                return Err(Diag::new(start.to(self.prev_span()), "`<>` has no type arguments"));
            }
            args
        } else {
            vec![]
        };
        self.depth -= 1;
        Ok(TypeExpr {
            name: name.name,
            args,
            func: None,
            span: name.span.to(self.prev_span()),
        })
    }

    // ---- statements ----

    fn block(&mut self) -> R<Block> {
        let start = self.expect("{")?;
        self.context(false, false, |p| {
            let mut stmts = Vec::new();
            while !p.is("}") {
                stmts.push(p.stmt()?);
                p.end_of_stmt()?;
            }
            Ok(Block {
                stmts,
                span: start.to(p.bump().span),
            })
        })
    }

    fn end_of_stmt(&mut self) -> R<()> {
        if self.eat(";") || self.toks[self.pos].nl || self.is("}") {
            return Ok(());
        }
        Err(self.unexpected("a new line"))
    }

    fn stmt(&mut self) -> R<Stmt> {
        if matches!(self.peek(), Tok::Ident(n) if n == "test")
            && self.peek_at(1) == &Tok::Punct("(")
            && matches!(self.peek_at(2), Tok::Str(_))
            && self.peek_at(3) == &Tok::Punct(")")
            && matches!(self.peek_at(4), Tok::Punct("{"))
        {
            return Err(
                Diag::new(self.span(), "a test cannot stand inside a function or another test")
                    .help("move it to the top level of the file"),
            );
        }
        if !matches!(self.peek_at(self.target_len()), Tok::Punct(":" | ":=")) {
            self.stmt_start = self.pos;
            return Ok(Stmt::Expr(self.stmt_expr()?));
        }
        let pat = self.simple_pattern()?;
        let mut ty = None;
        if self.eat(":") {
            ty = Some(self.ty()?);
            self.expect("=")?;
        } else {
            self.expect(":=")?;
        }
        Ok(Stmt::Let {
            pat,
            ty,
            value: self.expr()?,
        })
    }

    /// How many tokens the variable or the `(..)` at the cursor takes. Any other token counts as none.
    fn target_len(&self) -> usize {
        if matches!(self.peek(), Tok::Var { .. }) {
            return 1;
        }
        if !self.is("(") {
            return 0;
        }
        let mut open = 0;
        for (i, t) in self.toks[self.pos..].iter().enumerate() {
            match t.tok {
                Tok::Punct("(") => open += 1,
                Tok::Punct(")") => open -= 1,
                // Patterns have no blocks.
                Tok::Punct("{" | "}") => return 0,
                _ => {}
            }
            if open == 0 {
                return i + 1;
            }
        }
        0
    }

    /// An expression or an assignment.
    fn stmt_expr(&mut self) -> R<Expr> {
        let start = self.span();
        if matches!(self.peek(), Tok::Ident(n) if n == "_") && matches!(self.peek_at(1), Tok::Punct("=")) {
            self.bump();
            self.bump();
            let value = self.expr()?;
            let span = start.to(value.span);
            return Ok(Expr {
                kind: ExprKind::Ignore(Box::new(value)),
                span,
            });
        }
        let target = self.expr()?;
        let op = match self.peek() {
            Tok::Punct("=") => None,
            Tok::Punct("+=") => Some(BinOp::Add),
            Tok::Punct("-=") => Some(BinOp::Sub),
            Tok::Punct("*=") => Some(BinOp::Mul),
            Tok::Punct("/=") => Some(BinOp::Div),
            Tok::Punct("%=") => Some(BinOp::Rem),
            Tok::Punct("&=") => Some(BinOp::BitAnd),
            Tok::Punct("|=") => Some(BinOp::BitOr),
            Tok::Punct("^=") => Some(BinOp::BitXor),
            _ => return Ok(target),
        };
        self.bump();
        let value = self.expr()?;
        let span = start.to(value.span);
        Ok(Expr {
            kind: ExprKind::Assign {
                target: Box::new(target),
                op,
                value: Box::new(value),
            },
            span,
        })
    }

    // ---- expressions ----

    fn expr(&mut self) -> R<Expr> {
        self.binary(0)
    }

    /// The operator at the cursor, its precedence and how many tokens it takes.
    fn binary_op(&self) -> Option<(BinOp, u8, usize)> {
        // These cannot start a statement, so they may also begin the next line.
        match self.peek() {
            Tok::Kw("or") => return Some((BinOp::Or, 1, 1)),
            Tok::Kw("and") => return Some((BinOp::And, 2, 1)),
            _ => {}
        }
        if !self.in_parens && self.toks[self.pos].nl {
            return None;
        }
        let Tok::Punct(p) = *self.peek() else { return None };
        if p == ">" && self.peek_at(1) == &Tok::Punct(">") {
            let next = self.toks[self.pos + 1].span;
            if next.start == self.span().end {
                return Some((BinOp::Shr, 8, 2));
            }
        }
        let (op, prec) = match p {
            "==" => (BinOp::Eq, COMPARE),
            "!=" => (BinOp::Ne, COMPARE),
            "<" => (BinOp::Lt, COMPARE),
            "<=" => (BinOp::Le, COMPARE),
            ">" => (BinOp::Gt, COMPARE),
            ">=" => (BinOp::Ge, COMPARE),
            "|" => (BinOp::BitOr, 5),
            "^" => (BinOp::BitXor, 6),
            "&" => (BinOp::BitAnd, 7),
            "<<" => (BinOp::Shl, 8),
            "+" => (BinOp::Add, 9),
            "-" => (BinOp::Sub, 9),
            "*" => (BinOp::Mul, 10),
            "/" => (BinOp::Div, 10),
            "%" => (BinOp::Rem, 10),
            _ => return None,
        };
        Some((op, prec, 1))
    }

    fn binary(&mut self, min: u8) -> R<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diag::new(self.span(), "this expression is nested too deeply"));
        }
        let mut lhs = if self.is("not") {
            // It covers a whole comparison, so `not $a == $b` is `not ($a == $b)`.
            let start = self.bump().span;
            if min > COMPARE {
                return Err(Diag::new(start, "`not` cannot follow an operator like this")
                    .help("put it in parentheses, as in `$a == (not $b)`"));
            }
            let e = self.binary(COMPARE)?;
            Expr {
                span: start.to(e.span),
                kind: ExprKind::Not(Box::new(e)),
            }
        } else {
            self.unary()?
        };
        loop {
            if min <= RANGE && (self.continues("...") || self.continues("..<")) {
                lhs = self.range(lhs)?;
                continue;
            }
            // Like `and`, it cannot start a statement, so it may also begin the next line.
            if min <= COMPARE && self.is("is") {
                lhs = self.is_pattern(lhs)?;
                self.not_chained()?;
                continue;
            }
            let Some((op, prec, len)) = self.binary_op().filter(|(_, prec, _)| *prec >= min) else {
                break;
            };
            for _ in 0..len {
                self.bump();
            }
            let rhs = self.binary(prec + 1)?;
            if prec == COMPARE {
                self.not_chained()?;
            }
            let span = lhs.span.to(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
                span,
            };
        }
        if !self.toks[self.pos].nl || self.in_parens {
            self.not_foreign()?;
        }
        self.depth -= 1;
        Ok(lhs)
    }

    /// Checks that no other comparison follows one.
    fn not_chained(&self) -> R<()> {
        if self.is("is") || self.binary_op().is_some_and(|(_, prec, _)| prec == COMPARE) {
            return Err(Diag::new(self.span(), "comparisons cannot be chained").help("join them with `and`"));
        }
        Ok(())
    }

    /// The rest of `value is pattern` after the value.
    fn is_pattern(&mut self, value: Expr) -> R<Expr> {
        self.bump();
        if self.is("not") {
            return Err(self
                .unexpected("a pattern")
                .help("put `not` in front, as in `not $x is none`"));
        }
        let pat = self.pattern_in(false)?;
        Ok(Expr {
            span: value.span.to(pat.span),
            kind: ExprKind::Is(Box::new(value), pat),
        })
    }

    fn not_foreign(&self) -> R<()> {
        match FOREIGN.iter().find(|(symbol, _)| self.is(symbol)) {
            Some((symbol, own)) => {
                Err(Diag::new(self.span(), format!("`{symbol}` is not an operator")).help(format!("write `{own}`")))
            }
            None => Ok(()),
        }
    }

    /// The rest of `lo...hi` or `lo..<hi` after `lo`.
    fn range(&mut self, lo: Expr) -> R<Expr> {
        let inclusive = self.is("...");
        let op = self.bump().span;
        if let ExprKind::Range { .. } = lo.kind {
            return Err(Diag::new(op, "a range has only two ends"));
        }
        let ends = matches!(self.peek(), Tok::Punct("{" | "}" | ")" | "]" | "," | ";") | Tok::Eof);
        let hi = if !ends && (self.in_parens || !self.toks[self.pos].nl) {
            Some(Box::new(self.binary(RANGE + 1)?))
        } else if inclusive {
            None
        } else {
            return Err(no_last(op));
        };
        let span = lo.span.to(self.prev_span());
        Ok(Expr {
            kind: ExprKind::Range {
                lo: Box::new(lo),
                hi,
                inclusive,
            },
            span,
        })
    }

    fn unary(&mut self) -> R<Expr> {
        let start = self.span();
        if self.is("...") || self.is("..<") {
            return Err(Diag::new(start, "a range without a first number only works in `match`")
                .help("write where it starts, as in `0..<5`"));
        }
        if self.is("!") {
            return Err(Diag::new(start, "`!` is not an operator").help("write `not`"));
        }
        if self.is("-") {
            self.depth += 1;
            if self.depth > MAX_DEPTH {
                return Err(Diag::new(start, "this expression is nested too deeply"));
            }
            self.bump();
            let e = Box::new(self.unary()?);
            self.depth -= 1;
            let span = start.to(e.span);
            return Ok(Expr {
                kind: ExprKind::Neg(e),
                span,
            });
        }
        let mut e = if self.is("try") {
            self.try_expr()?
        } else {
            self.postfix()?
        };
        while self.continues("as") {
            self.bump();
            let name = self.ident("a number type or `char`")?;
            let ty = TypeExpr {
                name: name.name,
                args: vec![],
                func: None,
                span: name.span,
            };
            let span = start.to(name.span);
            e = Expr {
                kind: ExprKind::Cast(Box::new(e), ty),
                span,
            };
        }
        Ok(e)
    }

    /// `try`, `try?` or `try!` and the call after it.
    fn try_expr(&mut self) -> R<Expr> {
        let start = self.bump().span;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diag::new(start, "this expression is nested too deeply"));
        }
        let kind = match self.peek() {
            Tok::Punct("?") if self.span().start == start.end => TryKind::Maybe,
            Tok::Punct("!") if self.span().start == start.end => TryKind::Force,
            _ => TryKind::Plain,
        };
        if kind != TryKind::Plain {
            self.bump();
        }
        let e = if self.is("try") {
            self.try_expr()?
        } else {
            self.postfix()?
        };
        self.depth -= 1;
        let span = start.to(e.span);
        Ok(Expr {
            kind: ExprKind::Try(kind, Box::new(e)),
            span,
        })
    }

    fn postfix(&mut self) -> R<Expr> {
        let begins_stmt = self.pos == self.stmt_start;
        let mut e = self.primary()?;
        loop {
            let new_line = self.is(".") && self.toks[self.pos].nl;
            if new_line && self.begins_arm() {
                return Ok(e);
            }
            if new_line {
                self.dot_lines.push(self.toks[self.pos + 1].span.start);
                // In parentheses it is a value like any other.
                let bare = matches!(self.toks[self.pos - 1].tok, Tok::Punct("}"));
                if begins_stmt && bare && ends_in_block(&e) {
                    return Ok(e);
                }
            }
            let kind = if self.eat(".") {
                if let Tok::Int(n, None) = *self.peek() {
                    let name = n.to_string();
                    let span = e.span.to(self.span());
                    let part = Ident {
                        name,
                        span: self.bump().span,
                    };
                    e = Expr {
                        kind: ExprKind::Field(Box::new(e), part),
                        span,
                    };
                    continue;
                }
                let mut name = self.member("a field or method name")?;
                let targs = self.marked_type_args(&mut name, is_path(&e));
                if self.continues("(") {
                    self.bump();
                    ExprKind::Method {
                        recv: Box::new(e),
                        name,
                        targs,
                        args: self.args()?,
                    }
                } else {
                    ExprKind::Field(Box::new(e), name)
                }
            } else if self.continues("[") {
                self.bump();
                let index = self.context(true, false, Self::expr)?;
                self.expect("]")?;
                ExprKind::Index(Box::new(e), Box::new(index))
            } else if self.continues("?") {
                let next = &self.toks[self.pos + 1];
                let chooses = match &next.tok {
                    Tok::Eof => false,
                    Tok::Punct(p) => matches!(*p, "(" | "[" | "-" | "!"),
                    _ => true,
                };
                return Err(if chooses && !next.nl {
                    Diag::new(self.span(), "`?` does not choose between two values")
                        .help("write `if .. { .. } else { .. }`, which gives a value")
                } else {
                    Diag::new(self.span(), "`?` does not pass errors on")
                        .help("write `try` in front of the call, as in `try load()`")
                });
            } else if self.continues("(") {
                self.bump();
                ExprKind::CallValue(Box::new(e), self.args()?)
            } else {
                return Ok(e);
            };
            let start = match &kind {
                ExprKind::Method { recv: e, .. }
                | ExprKind::Field(e, _)
                | ExprKind::Index(e, _)
                | ExprKind::CallValue(e, _) => e.span,
                _ => unreachable!(),
            };
            e = Expr {
                kind,
                span: start.to(self.prev_span()),
            };
        }
    }

    /// Takes a `!` or `?` that directly follows a function's name into the name.
    fn mark(&mut self, name: &mut Ident) -> bool {
        let Tok::Punct(p @ ("!" | "?")) = *self.peek() else {
            return false;
        };
        if self.span().start != name.span.end {
            return false;
        }
        name.name.push_str(p);
        name.span = name.span.to(self.bump().span);
        true
    }

    /// Reads the `!` or `?` of a function's name, then its type arguments.
    /// `as_value` allows keeping `!`/`?` when referencing a function without calling it.
    fn marked_type_args(&mut self, name: &mut Ident, as_value: bool) -> Vec<TypeExpr> {
        let (pos, plain) = (self.pos, name.clone());
        let marked = self.mark(name);
        let targs = self.call_type_args();
        let ternary = name.name.ends_with('?') && {
            let next = &self.toks[self.pos];
            let chooses = match &next.tok {
                Tok::Eof => false,
                Tok::Punct(p) => matches!(*p, "(" | "[" | "-" | "!"),
                _ => true,
            };
            chooses && !next.nl
        };
        if marked && !self.continues("(") && (!as_value || ternary) {
            self.pos = pos;
            *name = plain;
        }
        targs
    }

    /// Type arguments of a call, if a `<..>` followed by `(` is next.
    fn call_type_args(&mut self) -> Vec<TypeExpr> {
        if !self.continues("<") {
            return vec![];
        }
        let (pos, depth) = (self.pos, self.depth);
        self.bump();
        if let Ok(tys) = self.list(">", Self::ty)
            && !tys.is_empty()
            && self.continues("(")
        {
            return tys;
        }
        (self.pos, self.depth) = (pos, depth);
        vec![]
    }

    fn args(&mut self) -> R<Vec<Arg>> {
        self.context(true, false, |p| {
            p.list(")", |p| {
                let name = p.arg_name();
                let by_ref = p.eat("&");
                let expr = p.expr()?;
                if name.is_none()
                    && (p.is(":") || p.is("="))
                    && let ExprKind::Var { name: n, .. } | ExprKind::Name(n) = &expr.kind
                {
                    return Err(
                        Diag::new(expr.span, "this is not how an argument is named").help(format!("write `{n}: ..`"))
                    );
                }
                Ok(Arg { name, by_ref, expr })
            })
        })
    }

    /// The name in front of an argument, as in `tries: 3`.
    fn arg_name(&mut self) -> Option<Ident> {
        let (Tok::Ident(name), Tok::Punct(":")) = (self.peek().clone(), self.peek_at(1)) else {
            return None;
        };
        let span = self.bump().span;
        self.bump();
        Some(Ident { name, span })
    }

    fn head(&mut self) -> R<Box<Expr>> {
        Ok(Box::new(self.context(false, true, Self::expr)?))
    }

    /// Whether the `.` at the cursor begins an arm of a `match`, as in `.open => 1`, and not a
    /// call or a field.
    fn begins_arm(&mut self) -> bool {
        let (pos, depth) = (self.pos, self.depth);
        let fits = self.pattern().is_ok();
        let end = self.pos;
        (self.pos, self.depth) = (pos, depth);
        // This is an error, which says more as the one of an arm.
        if !fits && self.toks[end].tok == Tok::Punct("{") {
            return true;
        }
        if !fits || self.toks[end].tok != Tok::Kw("if") {
            return fits && self.toks[end].tok == Tok::Punct("=>");
        }
        // A guard ends in `=>`, and the condition of a new statement in `{`.
        let mut open = 0;
        let mut braces = 0;
        let mut after_block = false;
        for t in &self.toks[end + 1..] {
            if after_block && t.nl && t.tok == Tok::Punct(".") {
                return false;
            }
            after_block = false;
            match t.tok {
                Tok::Punct("(" | "[") => open += 1,
                Tok::Punct(")" | "]") => open -= 1,
                Tok::Punct("{") => braces += 1,
                Tok::Punct("}") if braces > 0 => {
                    braces -= 1;
                    if braces == 0 && open == 0 {
                        after_block = true;
                    }
                }
                Tok::Punct("=>") if open == 0 && braces == 0 => return true,
                Tok::Punct("}" | ";") if open == 0 && braces == 0 => return false,
                _ => {}
            }
        }
        false
    }

    /// Whether the path that has just started ends in a `{`, as in `cart.Cart { .. }`.
    fn names_struct(&self) -> bool {
        let here = |t: &Token, p| t.tok == Tok::Punct(p) && (self.in_parens || !t.nl);
        let mut rest = &self.toks[self.pos..];
        while let [dot, name, after @ ..] = rest
            && here(dot, ".")
            && matches!(name.tok, Tok::Ident(_))
        {
            rest = after;
        }
        !self.in_head && rest.first().is_some_and(|t| here(t, "{"))
    }

    fn primary(&mut self) -> R<Expr> {
        let t = self.bump();
        let start = t.span;
        let kind = match t.tok {
            Tok::Int(n, ty) => ExprKind::Int(n, ty),
            Tok::Float(f, ty) => ExprKind::Float(f, ty),
            Tok::Duration(nanos) => ExprKind::Duration(nanos),
            Tok::Instant(nanos) => ExprKind::Instant(nanos),
            Tok::Char(c) => ExprKind::Char(c),
            Tok::Str(parts) => {
                let mut pieces = Vec::new();
                for part in parts {
                    pieces.push(match part {
                        StrPart::Lit(s) => Piece::Lit(s),
                        StrPart::Expr(toks) => {
                            let mut sub = Parser::new(toks);
                            sub.depth = self.depth;
                            sub.in_parens = true;
                            let e = sub.expr()?;
                            self.yields |= sub.yields;
                            if sub.peek() != &Tok::Eof {
                                return Err(sub.unexpected("`}`"));
                            }
                            self.dot_lines.extend(sub.dot_lines);
                            Piece::Expr(e)
                        }
                    });
                }
                ExprKind::Str(pieces)
            }
            Tok::Var { name, mutable } => ExprKind::Var { name, mutable },
            Tok::Label(name) => {
                self.expect(":")?;
                let label = Some(Ident { name, span: start });
                match *self.peek() {
                    Tok::Kw(k @ ("loop" | "while" | "for")) => {
                        self.bump();
                        self.any_loop(k, label)?
                    }
                    _ => return Err(self.unexpected("`loop`, `while` or `for` after the label")),
                }
            }
            Tok::Ident(name) if self.is(":") && matches!(self.peek_at(1), Tok::Kw("loop" | "while" | "for")) => {
                return Err(Diag::new(start, "a label starts with `'`").help(format!("write `'{name}:`")));
            }
            Tok::Ident(name) => {
                let mut name = Ident { name, span: start };
                if !self.in_head && matches!(name.name.as_str(), "checked" | "unchecked") && self.continues("{") {
                    let block = self.block()?;
                    let expr = Expr {
                        span: block.span,
                        kind: ExprKind::Block(block),
                    };
                    return Ok(Expr {
                        kind: ExprKind::Call {
                            name,
                            targs: vec![],
                            args: vec![Arg {
                                name: None,
                                by_ref: false,
                                expr,
                            }],
                        },
                        span: start.to(self.prev_span()),
                    });
                }
                if name.name == "spawn" && self.begins_task() {
                    return self.spawn(start);
                }
                if self.names_struct() {
                    let name = self.rest_of_path(name)?;
                    self.bump();
                    let fields = self.context(true, false, |p| {
                        p.list("}", |p| {
                            let field = p.ident("a field name")?;
                            p.expect(":")?;
                            Ok((field, p.expr()?))
                        })
                    })?;
                    return Ok(Expr {
                        kind: ExprKind::Struct(name, fields),
                        span: start.to(self.prev_span()),
                    });
                }
                let targs = self.marked_type_args(&mut name, true);
                if self.continues("(") {
                    self.bump();
                    ExprKind::Call {
                        name,
                        targs,
                        args: self.args()?,
                    }
                } else {
                    ExprKind::Name(name.name)
                }
            }
            Tok::Punct("(") => {
                let mut parts = self.context(true, false, |p| p.parts("a value", Self::expr))?;
                if parts.len() == 1 {
                    parts.remove(0).kind
                } else {
                    ExprKind::Tuple(parts)
                }
            }
            Tok::Punct("[") => self.context(true, false, Self::arr_or_map)?,
            Tok::Punct("{") => {
                self.pos -= 1;
                ExprKind::Block(self.block()?)
            }
            Tok::Punct(".") if matches!(self.peek(), Tok::Ident(_)) => {
                let name = self.ident("a variant name")?;
                let args = if self.continues("(") {
                    self.bump();
                    Some(self.args()?)
                } else {
                    None
                };
                ExprKind::Variant(name, args)
            }
            Tok::Kw("true") => ExprKind::Bool(true),
            Tok::Kw("false") => ExprKind::Bool(false),
            Tok::Kw("if") => {
                self.not_let()?;
                let cond = self.head()?;
                let then = self.block()?;
                let mut other = None;
                if self.eat("else") {
                    let at = self.span();
                    if !self.is("if") && !self.is("{") {
                        return Err(self.unexpected("`{` or `if`"));
                    }
                    self.depth += 1;
                    if self.depth > MAX_DEPTH {
                        return Err(Diag::new(at, "this `if` is nested too deeply"));
                    }
                    other = Some(Box::new(self.primary()?));
                    self.depth -= 1;
                }
                ExprKind::If(cond, then, other)
            }
            Tok::Kw("match") => {
                let value = self.head()?;
                self.expect("{")?;
                ExprKind::Match(value, self.context(false, false, Self::arms)?)
            }
            Tok::Kw(k @ ("loop" | "while" | "for")) => self.any_loop(k, None)?,
            Tok::Kw("return") => ExprKind::Return(self.value_after()?),
            Tok::Kw("fn") => {
                self.expect("(")?;
                self.closure(")")?
            }
            Tok::Punct("|") => self.closure("|")?,
            Tok::Punct("||") => self.closure("")?,
            Tok::Kw("yield") => {
                self.yields = true;
                ExprKind::Yield(Box::new(self.expr()?))
            }
            Tok::Kw("break") => ExprKind::Break(self.label_after(), self.value_after()?),
            Tok::Kw("continue") => ExprKind::Continue(self.label_after()),
            Tok::Punct("&") => {
                return Err(Diag::new(
                    start,
                    "`&` is only allowed on a call argument, a parameter or a loop",
                ));
            }
            tok => {
                return Err(Diag::new(
                    start,
                    format!("expected an expression, found {}", describe(&tok)),
                ));
            }
        };
        Ok(Expr {
            kind,
            span: start.to(self.prev_span()),
        })
    }

    /// The rest of `fn(..) { .. }` or `|..| ..` after its opening. `close` is empty for `||`.
    fn closure(&mut self, close: &str) -> R<ExprKind> {
        let short = close != ")";
        let mut params = Vec::new();
        if !close.is_empty() {
            params = self.list(close, |p| {
                let (mut mode, name, pat) = p.param()?;
                let typed = if short {
                    p.eat(":")
                } else {
                    p.expect(":").map(|_| true)?
                };
                let ty = if typed { Some(p.param_ty(&mut mode)?) } else { None };
                if p.is("=") {
                    return Err(Diag::new(p.span(), "a parameter of a closure cannot have a default")
                        .help("only functions with a name can have them, as in `fn load($tries: i64 = 3)`"));
                }
                Ok(ClosureParam { name, pat, mode, ty })
            })?;
        }
        let ret = self.result()?;
        let outer = std::mem::take(&mut self.yields);
        let body = if short && ret.is_none() {
            self.stmt_expr()?
        } else {
            let block = self.block()?;
            let span = block.span;
            Expr {
                kind: ExprKind::Block(block),
                span,
            }
        };
        let yields = std::mem::replace(&mut self.yields, outer);
        Ok(ExprKind::Closure(Box::new(Closure {
            params,
            ret,
            short,
            body,
            yields,
        })))
    }

    /// Whether the name `spawn` that was just read starts a task. In front of a `(` it is a function.
    fn begins_task(&self) -> bool {
        let next = &self.toks[self.pos];
        let fits = match next.tok {
            Tok::Punct(p) => p == "{" && !self.in_head,
            Tok::Kw(k) => k == "try",
            Tok::Label(_) | Tok::Eof => false,
            _ => true,
        };
        fits && (self.in_parens || !next.nl)
    }

    /// The rest of `spawn { .. }` or `spawn f(..)` after the first word.
    fn spawn(&mut self, start: Span) -> R<Expr> {
        let outer = std::mem::take(&mut self.yields);
        let body = if self.is("{") {
            let block = self.block()?;
            Expr {
                span: block.span,
                kind: ExprKind::Block(block),
            }
        } else {
            self.spawned_call(start)?
        };
        if std::mem::replace(&mut self.yields, outer) {
            return Err(Diag::new(start, "a task cannot use `yield`")
                .help("collect the items in an `arr`, and give that as its result"));
        }
        Ok(Expr {
            kind: ExprKind::Spawn(Box::new(Closure {
                params: vec![],
                ret: None,
                short: true,
                body,
                yields: false,
            })),
            span: start.to(self.prev_span()),
        })
    }

    /// The call after `spawn`, with all steps of its chain, as after `try`.
    fn spawned_call(&mut self, start: Span) -> R<Expr> {
        if self.is("try") {
            return Err(Diag::new(self.span(), "`spawn` takes a call without `try`")
                .help("write `try` where the result is used, as in `try $task.wait()`"));
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diag::new(start, "this expression is nested too deeply"));
        }
        let e = self.postfix()?;
        self.depth -= 1;
        match e.kind {
            ExprKind::Call { .. } | ExprKind::CallValue(..) | ExprKind::Method { .. } => Ok(e),
            _ => Err(Diag::new(e.span, "`spawn` needs a call, and this is none")
                .help("write `spawn load($id)`, or `spawn { .. }` for anything else")),
        }
    }

    /// The rest of `[a, b]`, `["k": v]` or `[:]` after the `[`.
    fn arr_or_map(&mut self) -> R<ExprKind> {
        if self.eat(":") {
            self.expect("]")?;
            return Ok(ExprKind::Map(vec![]));
        }
        if self.eat("]") {
            return Ok(ExprKind::Arr(vec![]));
        }
        let first = self.arr_item()?;
        if !first.spread && self.eat(":") {
            let first = first.expr;
            let mut pairs = vec![(first, self.expr()?)];
            if !self.eat(",") && !self.is("]") {
                return Err(self.unexpected("`,` or `]`"));
            }
            pairs.extend(self.list("]", |p| {
                if p.is("..") {
                    return Err(Diag::new(p.span(), "`..` only merges an `arr`, not a `map`"));
                }
                let k = p.expr()?;
                p.expect(":")?;
                Ok((k, p.expr()?))
            })?);
            return Ok(ExprKind::Map(pairs));
        }
        let mut items = vec![first];
        if !self.eat(",") && !self.is("]") {
            return Err(self.unexpected("`,` or `]`"));
        }
        items.extend(self.list("]", Self::arr_item)?);
        Ok(ExprKind::Arr(items))
    }

    fn arr_item(&mut self) -> R<ArrItem> {
        if self.is("...") {
            return Err(
                Diag::new(self.span(), "a range without a first number only works in `match`")
                    .help("two dots merge an `arr` into this one, as in `[1, ..$more]`"),
            );
        }
        let spread = self.eat("..");
        let expr = self.expr()?;
        Ok(ArrItem { spread, expr })
    }

    /// The value after `return` or `break`, if there is one.
    fn value_after(&mut self) -> R<Option<Box<Expr>>> {
        let ends = !self.in_parens && self.toks[self.pos].nl
            || matches!(self.peek(), Tok::Punct("}" | "," | ";" | ")" | "]") | Tok::Eof);
        Ok(if ends { None } else { Some(Box::new(self.expr()?)) })
    }

    /// The label after `break` or `continue`, if there is one.
    fn label_after(&mut self) -> Option<Ident> {
        let Tok::Label(name) = self.peek().clone() else {
            return None;
        };
        if !self.in_parens && self.toks[self.pos].nl {
            return None;
        }
        let span = self.bump().span;
        Some(Ident { name, span })
    }

    /// The rest of a loop after its first word.
    fn any_loop(&mut self, word: &str, label: Option<Ident>) -> R<ExprKind> {
        match word {
            "loop" => {
                let body = self.block()?;
                Ok(ExprKind::Loop(label, body))
            }
            "while" => {
                self.not_let()?;
                let cond = self.head()?;
                let body = self.block()?;
                Ok(ExprKind::While(label, cond, body))
            }
            _ => self.for_loop(label),
        }
    }

    /// Says what to write for the `if let` of Rust and Swift.
    fn not_let(&self) -> R<()> {
        match self.peek() {
            Tok::Ident(n) if n == "let" => {
                Err(Diag::new(self.span(), "there is no `let`").help("match with `is`, as in `if $x is some($y)`"))
            }
            _ => Ok(()),
        }
    }

    fn for_loop(&mut self, label: Option<Ident>) -> R<ExprKind> {
        let starts = match self.peek() {
            Tok::Var { .. } | Tok::Punct("&" | "(") => true,
            Tok::Ident(n) => n == "_",
            _ => false,
        };
        if !starts {
            return Err(self.unexpected("a variable such as `$name` or `@name`"));
        }
        let pat = self.simple_pattern()?;
        self.expect("in")?;
        let iter = self.context(false, true, |p| {
            if p.eat("&") {
                return Ok(Iter::Ref(p.expr()?));
            }
            Ok(Iter::Value(p.expr()?))
        })?;
        let body = self.block()?;
        Ok(ExprKind::For {
            label,
            pat,
            iter: Box::new(iter),
            body,
        })
    }

    // ---- match ----

    fn arms(&mut self) -> R<Vec<Arm>> {
        let mut arms = Vec::new();
        while !self.eat("}") {
            let pat = self.pattern()?;
            let guard = if self.eat("if") { Some(self.expr()?) } else { None };
            self.expect("=>")?;
            let body = self.stmt_expr()?;
            arms.push(Arm { pat, guard, body });
            if !self.eat(",") && !self.is("}") && !self.toks[self.pos].nl {
                return Err(self.unexpected("`,` or a new line"));
            }
        }
        Ok(arms)
    }

    fn pattern(&mut self) -> R<Pat> {
        self.pattern_in(true)
    }

    /// A pattern. After `is` a new line ends it, and otherwise a `|` can begin the next line.
    fn pattern_in(&mut self, over_lines: bool) -> R<Pat> {
        let first = self.simple_pattern()?;
        let more = |p: &Self| if over_lines { p.is("|") } else { p.continues("|") };
        if !more(self) {
            return Ok(first);
        }
        let start = first.span;
        let mut alts = vec![first];
        while more(self) {
            self.bump();
            alts.push(self.simple_pattern()?);
        }
        Ok(Pat {
            kind: PatKind::Or(alts),
            span: start.to(self.prev_span()),
        })
    }

    fn simple_pattern(&mut self) -> R<Pat> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diag::new(self.span(), "this pattern is nested too deeply"));
        }
        let t = self.bump();
        let kind = match t.tok {
            Tok::Ident(n) if n == "_" => PatKind::Wild,
            Tok::Var { name, mutable } => {
                self.not_a_limit(t.span)?;
                PatKind::Var { name, mutable }
            }
            Tok::Punct("&") => match self.bump().tok {
                Tok::Var { name, mutable } => PatKind::Ref { name, mutable },
                _ => return Err(Diag::new(self.prev_span(), "expected a variable after `&`")),
            },
            Tok::Punct("(") => {
                let mut parts = self.context(true, false, |p| p.parts("a pattern", Self::pattern))?;
                if parts.len() == 1 {
                    parts.remove(0).kind
                } else {
                    PatKind::Tuple(parts)
                }
            }
            Tok::Int(..) | Tok::Float(..) | Tok::Duration(_) | Tok::Char(_) | Tok::Punct("-" | "..." | "..<") => {
                self.pos -= 1;
                self.range_pattern()?
            }
            Tok::Kw("true") => PatKind::Bool(true),
            Tok::Kw("false") => PatKind::Bool(false),
            Tok::Instant(nanos) => PatKind::Instant(nanos),
            Tok::Str(parts) => match parts.as_slice() {
                [StrPart::Lit(s)] => PatKind::Str(s.clone()),
                _ => return Err(Diag::new(t.span, "a pattern cannot have code in it")),
            },
            Tok::Ident(name) => {
                let mut name = Ident { name, span: t.span };
                let mut enum_: Option<Ident> = None;
                while self.continues(".") {
                    self.bump();
                    let next = self.ident("a variant name")?;
                    let last = std::mem::replace(&mut name, next);
                    enum_ = Some(enum_.map_or(last.clone(), |path| path.join(&last)));
                }
                self.not_a_limit(t.span.to(self.prev_span()))?;
                self.variant_pattern(enum_, false, name)?
            }
            Tok::Punct(".") => {
                let name = self.ident("a variant name")?;
                self.variant_pattern(None, true, name)?
            }
            tok => {
                return Err(Diag::new(
                    t.span,
                    format!("expected a pattern, found {}", describe(&tok)),
                ));
            }
        };
        self.depth -= 1;
        Ok(Pat {
            kind,
            span: t.span.to(self.prev_span()),
        })
    }

    /// Refuses a range that starts with a variable or a constant, which was just read.
    fn not_a_limit(&self, span: Span) -> R<()> {
        if self.continues("...") || self.continues("..<") {
            return Err(no_limit(span));
        }
        Ok(())
    }

    /// The rest of a variant after its name.
    fn variant_pattern(&mut self, enum_: Option<Ident>, dot: bool, name: Ident) -> R<PatKind> {
        let args = if self.continues("(") {
            self.bump();
            let args = self.context(true, false, |p| p.list(")", |p| Ok((p.arg_name(), p.pattern()?))))?;
            let named = args.iter().filter(|(field, _)| field.is_some()).count();
            if let Some((_, p)) = args.iter().find(|(field, _)| field.is_none())
                && named > 0
            {
                return Err(
                    Diag::new(p.span, "a pattern goes by the names of the fields or by their order")
                        .help("name this one as well, as in `name: $name`"),
                );
            }
            Some(args)
        } else if !self.in_head && self.continues("{") {
            return Err(self.no_braces(&name));
        } else {
            None
        };
        Ok(PatKind::Variant { enum_, dot, name, args })
    }

    /// The error for `.move { $x, $y }`, with the cursor at the `{`.
    fn no_braces(&self, variant: &Ident) -> Diag {
        let inside = self.toks[self.pos + 1..].iter().map(|t| &t.tok);
        let inside: Vec<&Tok> = inside
            .take_while(|t| !matches!(t, Tok::Punct("}") | Tok::Eof))
            .collect();
        let mut parts = Vec::new();
        for t in inside.iter().filter(|t| ***t != Tok::Punct(",")) {
            parts.push(match t {
                Tok::Var { name, mutable } => format!("{}{name}", if *mutable { '@' } else { '$' }),
                _ => {
                    parts = vec!["..".into()];
                    break;
                }
            });
        }
        Diag::new(self.span(), "the pattern of a variant has no braces").help(format!(
            "write `.{}({})`",
            variant.name,
            parts.join(", ")
        ))
    }

    /// A number or a `char`, or a range of them with one or both ends.
    fn range_pattern(&mut self) -> R<PatKind> {
        let first = !self.is("...") && !self.is("..<");
        let lo = if first { Some(self.pattern_end()?) } else { None };
        if !self.toks[self.pos].nl || self.in_parens {
            self.not_foreign()?;
        }
        let inclusive = self.is("...");
        if inclusive || self.is("..<") {
            let op = self.bump().span;
            let ends = matches!(
                self.peek(),
                Tok::Punct("=>" | "|" | "," | ")" | "]" | "{" | "}" | ";") | Tok::Kw("if" | "and" | "or") | Tok::Eof
            );
            let more = !ends && (self.in_parens || !self.toks[self.pos].nl);
            let hi = if more || lo.is_none() {
                Some(self.pattern_end()?)
            } else if inclusive {
                None
            } else {
                return Err(no_last(op));
            };
            return Ok(PatKind::Range {
                lo: lo.map(Box::new),
                hi: hi.map(Box::new),
                inclusive,
            });
        }
        match lo.expect("without a first number there is a range") {
            Pat {
                kind: PatKind::Float(..),
                span,
            } => Err(Diag::new(span, "a decimal number cannot be a pattern")
                .help("use a range, as in `0.0..<1.0`, or a guard, as in `$x if $x == 1.5`")),
            p => Ok(p.kind),
        }
    }

    fn pattern_end(&mut self) -> R<Pat> {
        let start = self.span();
        let neg = self.eat("-");
        let kind = match self.bump().tok {
            Tok::Int(value, ty) => PatKind::Int { value, neg, ty },
            Tok::Float(f, ty) => PatKind::Float(if neg { -f } else { f }, ty),
            Tok::Char(c) if !neg => PatKind::Char(c),
            Tok::Duration(_) => {
                let d = Diag::new(start.to(self.prev_span()), "a duration cannot be a pattern");
                return Err(d.help("use a guard, as in `$x if $x < 5s`"));
            }
            Tok::Var { .. } | Tok::Ident(_) => return Err(no_limit(self.prev_span())),
            tok => {
                let found = describe(&tok);
                return Err(Diag::new(self.prev_span(), format!("expected a number, found {found}")));
            }
        };
        Ok(Pat {
            kind,
            span: start.to(self.prev_span()),
        })
    }
}

/// Adds what every enum backed by values has: `value($self)`, and `from($value)`, which gives an `option`.
fn add_value_fns(enum_: &Ident, ty: &TypeExpr, variants: &[Variant], members: &mut Members) -> R<()> {
    let names = members.fns.iter().map(|f| &f.name);
    let names = names.chain(members.consts.iter().map(|c| &c.name));
    // A method can share the name of a variant, as only the method stands after a value.
    let mut names = names.chain(variants.iter().map(|v| &v.name).filter(|n| n.name == "from"));
    if let Some(n) = names.find(|n| matches!(n.name.as_str(), "value" | "from")) {
        return Err(
            Diag::new(n.span, format!("`{}` already exists on `{}`", n.name, enum_.name))
                .help("an enum backed by values has `value()` and `from(..)`, so this needs another name"),
        );
    }
    let mode = Mode {
        by_ref: false,
        mutable: false,
        immediate: false,
    };
    let named = |name: &str| Ident {
        name: name.into(),
        span: enum_.span,
    };
    let type_ = |name: &str, args| TypeExpr {
        name: name.into(),
        args,
        func: None,
        span: enum_.span,
    };
    let add = |name, self_mode, params, ret| Fn {
        attributes: vec![],
        public: true,
        over: None,
        name: named(name),
        generics: vec![],
        self_mode,
        params,
        ret: Some(ret),
        body: None,
        yields: false,
    };
    let value = Param {
        name: named("value"),
        pat: None,
        mode,
        ty: ty.clone(),
        default: None,
    };
    let found = type_("option", vec![type_("self", vec![])]);
    members
        .fns
        .push(add("value", Some((mode, enum_.span)), vec![], ty.clone()));
    members.fns.push(add("from", None, vec![value], found));
    Ok(())
}

/// Whether an expression is a module/type path such as `proc` or `a.b`.
fn is_path(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) => true,
        ExprKind::Field(base, _) => is_path(base),
        _ => false,
    }
}

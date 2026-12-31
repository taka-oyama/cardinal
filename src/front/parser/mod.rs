//! Recursive-descent parser.
//!
//! A newline ends a statement, a field and a variant. Inside parentheses and brackets newlines are
//! ignored, and a line that starts with `.` continues the one above it, unless
//! it begins the next arm of a `match` or follows a statement such as `if .. { .. }`.

use crate::ast::*;
use crate::lexer::{StrPart, Tok, Token, lex, lex_with_comments};
use crate::source::{Diag, Span};
use crate::types::IntTy;
mod expr;
mod items;
mod patterns;
mod stmt;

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
    let mut file = p.file()?;
    file.dot_lines = p.dot_lines;
    Ok(file)
}

/// What the formatter has to know of a token that the token itself does not say. A token can have several.
pub mod mark {
    /// It begins an item, a member, a statement, an arm of a `match` or an item of a list.
    pub const START: u8 = 1;
    /// A `<` or `|` that opens a list, and compares or joins nothing.
    pub const OPEN: u8 = 2;
    /// The `>` or `|` at the end of such a list.
    pub const CLOSE: u8 = 4;
    /// It ends a list that can have a `,` after its last item.
    pub const LIST_END: u8 = 8;
    /// The `}` after fields, variants or arms, which a new line can separate in place of a `,`.
    pub const PARTS_END: u8 = 16;
    /// The `{` of a block, or of what a type or a `match` holds.
    pub const BLOCK: u8 = 32;
    /// A keyword that is used as a name, as in `$a.or($b)`.
    pub const NAME: u8 = 64;
}

/// The tokens of a file as the formatter needs them.
pub struct Marked {
    pub toks: Vec<Token>,
    /// The marks of each token, see `mark`.
    pub marks: Vec<u8>,
    pub comments: Vec<Span>,
}

/// Parses a file only to learn what its tokens are for.
pub fn parse_marked(text: &str) -> R<Marked> {
    let (toks, comments) = lex_with_comments(text, 0)?;
    let mut marks = vec![0; toks.len()];
    let mut p = Parser::new(toks.clone());
    p.file()?;
    for (pos, mark) in p.marks {
        marks[pos] |= mark;
    }
    Ok(Marked { toks, marks, comments })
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
    /// Which tokens have which `mark`, for the formatter.
    marks: Vec<(usize, u8)>,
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
        Tok::Regex(..) => "a regex".into(),
        Tok::Char(_) => "a `char`".into(),
        Tok::Str(_) => "a string".into(),
        Tok::Bin(_) => "a byte literal".into(),
        Tok::Ident(n) | Tok::Label(n) => format!("`{n}`"),
        Tok::Var(name) => format!("`${name}`"),
        Tok::Kw(k) | Tok::Punct(k) => format!("`{k}`"),
        Tok::Eof => "the end".into(),
    }
}

/// Takes `Ord<i64>` apart, which stands after `impl`.
fn trait_name(mut t: TypeExpr) -> R<TraitName> {
    if t.any {
        return Err(
            Diag::new(t.span, "`any` is for a type, not a bound").help(format!("write `{}` without `any`", t.name))
        );
    }
    let takes_form = matches!(
        t.name.as_str(),
        "Ord" | "Codec" | "Iter" | "Add" | "Sub" | "Mul" | "Div" | "Rem" | "Pow"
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
            marks: vec![],
        }
    }

    fn file(&mut self) -> R<File> {
        self.starts();
        let mut file = File {
            module: self.module()?,
            ..File::default()
        };
        while self.is_word("use") {
            self.starts();
            self.uses(&mut file.uses)?;
        }
        while self.peek() != &Tok::Eof {
            self.starts();
            file.items.push(self.item()?);
        }
        Ok(file)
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

    /// Marks the token at the cursor.
    fn note(&mut self, mark: u8) {
        self.marks.push((self.pos, mark));
    }

    /// Marks the token at the cursor as the first one of something.
    fn starts(&mut self) {
        self.note(mark::START);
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
            Tok::Kw(k @ ("and" | "or" | "not")) => {
                self.note(mark::NAME);
                Ok(Ident {
                    name: k.into(),
                    span: self.bump().span,
                })
            }
            _ => self.ident(what),
        }
    }

    /// A variant name in an enum, after `.`, or after `Enum.`, which may also be a keyword.
    fn variant_name(&mut self, what: &str) -> R<Ident> {
        match self.peek().clone() {
            Tok::Ident(name) => Ok(Ident {
                name,
                span: self.bump().span,
            }),
            Tok::Kw(k) => {
                self.note(mark::NAME);
                Ok(Ident {
                    name: k.into(),
                    span: self.bump().span,
                })
            }
            _ => Err(self.unexpected(what)),
        }
    }

    /// Parses `item, item, ..` up to `close`, which it consumes.
    fn list<T>(&mut self, close: &str, mut item: impl FnMut(&mut Self) -> R<T>) -> R<Vec<T>> {
        let mut out = Vec::new();
        while !self.is(close) {
            self.starts();
            out.push(item(self)?);
            if !self.eat(",") && !self.is(close) {
                return Err(self.unexpected(&format!("`,` or `{close}`")));
            }
        }
        self.note(mark::LIST_END | if matches!(close, ">" | "|") { mark::CLOSE } else { 0 });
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
        if parts.len() == 1 {
            // The mark of the `)`, as no comma can stand there.
            self.marks.pop();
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
}

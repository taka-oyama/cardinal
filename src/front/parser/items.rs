use super::*;
use std::mem::take;

impl Parser {
    // ---- items ----

    pub(super) fn module(&mut self) -> R<Option<Ident>> {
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

    pub(super) fn not_slash(&self) -> R<()> {
        if self.is("/") {
            return Err(self
                .unexpected("`.`")
                .help("the parts of a path are joined with `.`, as in `shop.cart`"));
        }
        Ok(())
    }

    /// `use a.b`, `use a.b as c` or `use a.{b, c as d}`.
    pub(super) fn uses(&mut self, out: &mut Vec<Use>) -> R<()> {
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

    pub(super) fn used(&mut self, path: Ident) -> R<Use> {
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
    pub(super) fn misplaced(&self) -> Option<Diag> {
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

    pub(super) fn item(&mut self) -> R<Item> {
        if self.is_word("test") {
            return Ok(Item::Test(self.test()?));
        }
        if let Some(d) = self.misplaced() {
            return Err(d);
        }
        let attributes = self.attributes()?;
        let first = attributes.first().map(|a| a.span);
        let item = self.item_with(attributes)?;
        self.covers(first);
        Ok(item)
    }

    /// An item after its attributes.
    fn item_with(&mut self, attributes: Vec<Expr>) -> R<Item> {
        const ITEMS: &str = "`fn`, `struct`, `enum`, `trait`, `extend`, `const` or `test`";
        let start = self.span();
        let public = self.public()?;
        if self.marks_over(0) && self.peek_at(1) == &Tok::Kw("fn") {
            return Err(Diag::new(self.span(), "a function outside of types replaces nothing")
                .help("remove this, as only a method can replace the default of a trait"));
        }
        let native = self.native();
        if public && native.is_none() {
            self.after_pub()?;
        }
        if let Some(first) = attributes.first()
            && !matches!(self.peek(), Tok::Kw("struct" | "enum" | "fn" | "trait" | "const"))
        {
            return Err(Diag::new(first.span, "an attribute cannot go on this")
                .help("it goes on a struct, an enum, a field, a variant, a function, a constant or a trait"));
        }
        if self.is_word("extend") {
            return self.extend(start);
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
                let func = self.func(public, native.is_some())?;
                if native.is_some() {
                    self.no_body(&func)?;
                }
                Ok(Item::Fn(Fn {
                    head: start.to(func.head),
                    attributes,
                    native,
                    ..func
                }))
            }
            "struct" => {
                self.bump();
                let name = self.path("a struct name")?;
                let generics = self.generics()?;
                let (fields, members, end) = self.type_body("fields", |p, attributes| {
                    let start = p.span();
                    let (public, only_read) = p.field_pub()?;
                    // A field can have the name `ro` too.
                    let fixed = p.is_word("ro") && p.peek_at(1) != &Tok::Punct(":");
                    if fixed {
                        p.bump();
                        if !public && p.is_word("pub") && p.peek_at(1) != &Tok::Punct(":") {
                            return Err(Diag::new(p.span(), "`pub` goes before `ro`").help("write `pub ro`"));
                        }
                    }
                    let name = p.ident("a field name")?;
                    p.expect(":")?;
                    let ty = p.ty()?;
                    Ok(Field {
                        head: start.to(p.prev_span()),
                        attributes,
                        public,
                        only_read,
                        fixed,
                        name,
                        ty,
                    })
                })?;
                Ok(Item::Struct {
                    head: start.to(end),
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
                let backing = self.backing()?;
                let (variants, mut members, end) = self.type_body("variants", |p, attributes| {
                    let start = p.span();
                    if p.is_word("pub") && matches!(p.peek_at(1), Tok::Ident(_)) {
                        return Err(Diag::new(p.span(), "a variant can be used wherever its enum can")
                            .help(format!("remove this, and write `pub enum {}`", name.name)));
                    }
                    let variant = p.variant_name("a variant name")?;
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
                        head: start.to(p.prev_span()),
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
                    head: start.to(end),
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
                    head: start.to(self.prev_span()),
                    attributes,
                    public,
                    name,
                    generics,
                    fns: self.members(&Owner::Trait)?.fns,
                })
            }
            "const" => Ok(Item::Const(self.constant(start, attributes, public)?)),
            _ => Err(self.unexpected(ITEMS)),
        }
    }

    /// `extend str impl Slug { .. }`, whose `{}` can be left out if it holds nothing.
    pub(super) fn extend(&mut self, start: Span) -> R<Item> {
        self.bump();
        let generics = self.generics()?;
        let target = self.ty()?;
        let traits = self.traits()?;
        let head = start.to(self.prev_span());
        let mut members = Members::default();
        if self.is("{") {
            members = self.members(&Owner::Extend)?;
        } else if self.peek() != &Tok::Eof && self.end_of_stmt().is_err() {
            return Err(self.unexpected("`{` or a new line"));
        }
        members.traits = traits;
        Ok(Item::Extend {
            head,
            generics,
            target,
            members,
        })
    }

    /// The traits in `impl Prints, Ord<str>`, if that is next.
    pub(super) fn traits(&mut self) -> R<Vec<TraitName>> {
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

    /// The values in `#[..]`, if there are any. There can be several of these.
    pub(super) fn attributes(&mut self) -> R<Vec<Expr>> {
        let mut out = Vec::new();
        while self.is("#[") {
            let start = self.bump().span;
            let new = self.context(true, false, |p| p.list("]", Self::expr))?;
            self.starts();
            if new.is_empty() {
                return Err(Diag::new(start.to(self.prev_span()), "`#[]` holds no attribute"));
            }
            out.extend(new);
        }
        Ok(out)
    }

    /// Notes that what has just ended belongs to the attributes that start with this one, if it has some.
    fn covers(&mut self, first: Option<Span>) {
        let end = self.prev_span();
        self.attributed.extend(first.map(|first| first.to(end)));
    }

    /// Takes a `pub`, if it is next.
    pub(super) fn public(&mut self) -> R<bool> {
        if !self.is_word("pub") {
            return Ok(false);
        }
        self.bump();
        if self.is("(") {
            if matches!(self.peek_at(1), Tok::Ident(n) if n == "ro") {
                return Err(Diag::new(self.prev_span(), "only a field can have `pub(ro)`")
                    .help("write `pub`, as nothing else can change"));
            }
            return Err(Diag::new(self.span(), "`pub` takes no parentheses")
                .help("with `pub`, all modules can use this, and without it only its own module"));
        }
        Ok(true)
    }

    /// The `pub` or `pub(ro)` of a field, as whether others can read it and whether they can only do that.
    fn field_pub(&mut self) -> R<(bool, bool)> {
        // A field can have the name `pub` too.
        if !self.is_word("pub") || self.peek_at(1) == &Tok::Punct(":") {
            return Ok((false, false));
        }
        if self.peek_at(1) != &Tok::Punct("(") || !matches!(self.peek_at(2), Tok::Ident(n) if n == "ro") {
            return Ok((self.public()?, false));
        }
        self.bump();
        self.bump();
        self.bump();
        self.expect(")")?;
        Ok((true, true))
    }

    /// Checks that `pub` stands in front of something that has a name.
    pub(super) fn after_pub(&self) -> R<()> {
        let (msg, help) = match self.peek() {
            Tok::Kw("fn" | "struct" | "enum" | "trait" | "const") => return Ok(()),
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

    pub(super) fn constant(&mut self, start: Span, attributes: Vec<Expr>, public: bool) -> R<Const> {
        self.bump();
        let name = self.ident("a constant name")?;
        if self.is("=") || self.is(":=") {
            return Err(Diag::new(name.span, "a constant needs its type").help(format!(
                "write it after the name, as in `const {}: int = ..`",
                name.name
            )));
        }
        self.expect(":")?;
        let ty = self.ty()?;
        let head = start.to(self.prev_span());
        self.expect("=")?;
        let value = self.expr()?;
        self.no_comma("a constant")?;
        self.end_of_stmt()?;
        Ok(Const {
            head,
            attributes,
            public,
            name,
            ty,
            value,
        })
    }

    /// `test("name") { .. }`. Only its place makes `test` special, so other things can have this name.
    pub(super) fn test(&mut self) -> R<Fn> {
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
            head: Span::default(),
            attributes: vec![],
            public: false,
            over: None,
            native: None,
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
    pub(super) fn backing(&mut self) -> R<Option<TypeExpr>> {
        if !self.eat(":") {
            return Ok(None);
        }
        let ty = self.ty()?;
        if matches!(ty.name.as_str(), "str" | "int") {
            return Ok(Some(ty));
        }
        Err(
            Diag::new(ty.span, format!("an enum is backed by `str` or `int`, not by `{ty}`"))
                .help("write it as in `enum Status: int { .. }`; traits go after `impl`"),
        )
    }

    /// What a variant stands for, as in `not_found = 404`. All of them say it if the enum has a `backing`.
    pub(super) fn variant_value(
        &mut self,
        enum_: &Ident,
        backing: Option<&TypeExpr>,
        variant: &Ident,
    ) -> R<Option<Expr>> {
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
                    _ => "int",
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
    pub(super) fn variant_fields(&mut self, variant: &Ident) -> R<(Vec<TypeExpr>, Option<Box<Fn>>)> {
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
            head: Span::default(),
            attributes: vec![],
            public: false,
            over: None,
            native: None,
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
    /// `part` parses one of them after its attributes. Also gives what stands right in front of the `{`.
    pub(super) fn type_body<T>(
        &mut self,
        what: &str,
        mut part: impl FnMut(&mut Self, Vec<Expr>) -> R<T>,
    ) -> R<(Vec<T>, Members, Span)> {
        let traits = self.traits()?;
        let end = self.prev_span();
        self.note(mark::BLOCK);
        self.expect("{")?;
        let mut parts = Vec::new();
        // Those of the first method or constant.
        let mut left = Vec::new();
        while !self.is("}") && !self.at_member() {
            self.starts();
            let attributes = self.attributes()?;
            if self.at_member() {
                left = attributes;
                break;
            }
            let first = attributes.first().map(|a| a.span);
            parts.push(part(self, attributes)?);
            self.covers(first);
            if !self.eat(",") && !self.toks[self.pos].nl && !self.is("}") && !self.at_member() {
                return Err(self.unexpected("`,`, a new line or `}`"));
            }
        }
        if self.is("}") {
            self.note(mark::PARTS_END);
        }
        let members = self.rest_of_members(&Owner::Type { parts: what }, left)?;
        Ok((parts, Members { traits, ..members }, end))
    }

    /// Whether a method or a constant is next.
    pub(super) fn at_member(&self) -> bool {
        let mut n = 0;
        while let Tok::Ident(word) = self.peek_at(n) {
            let same_line = self.toks.get(self.pos + n + 1).is_some_and(|t| !t.nl);
            if same_line && word == "pub" || self.marks_over(n) || self.marks_native(n) {
                n += 1;
            } else {
                break;
            }
        }
        let next_same_line = self.toks.get(self.pos + n + 1).is_some_and(|t| !t.nl);
        match self.peek_at(n) {
            Tok::Kw("fn") => {
                n > 0 || next_same_line && matches!(self.peek_at(n + 1), Tok::Ident(_) | Tok::Kw("and" | "or" | "not"))
            }
            Tok::Kw("const") => n > 0 || next_same_line && matches!(self.peek_at(n + 1), Tok::Ident(_)),
            _ => false,
        }
    }

    /// Whether the word `n` tokens from here is `over`, or `override` in its place, and not the name of a
    /// field or variant that ends its line.
    pub(super) fn marks_over(&self, n: usize) -> bool {
        let same_line = self.toks.get(self.pos + n + 1).is_some_and(|t| !t.nl);
        same_line && matches!(self.peek_at(n), Tok::Ident(w) if w == "over" || w == "override")
    }

    /// Whether the word `n` tokens from here is `native` in front of a function, and not a name.
    fn marks_native(&self, n: usize) -> bool {
        let next = self.toks.get(self.pos + n + 1);
        matches!(self.peek_at(n), Tok::Ident(w) if w == "native")
            && next.is_some_and(|t| !t.nl && t.tok == Tok::Kw("fn"))
    }

    /// Takes the `native` of a function, if it is next. It goes right in front of the `fn`.
    fn native(&mut self) -> Option<Span> {
        self.marks_native(0).then(|| self.bump().span)
    }

    /// Checks that a `native` function has no code here.
    fn no_body(&self, func: &Fn) -> R<()> {
        match &func.body {
            Some(body) => Err(Diag::new(
                body.span,
                format!("`{}` is `native`, so its code is in Rust", func.name.name),
            )
            .help("leave out the `{ .. }`, or the `native`")),
            None => Ok(()),
        }
    }

    /// Takes the `over` of a method, if it is next. It goes after the `pub`.
    pub(super) fn over(&mut self, of: &Owner) -> R<Option<Span>> {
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

    pub(super) fn members(&mut self, of: &Owner) -> R<Members> {
        self.note(mark::BLOCK);
        self.expect("{")?;
        self.rest_of_members(of, vec![])
    }

    /// Constants and methods up to the `}`, which it consumes. `left` holds the attributes of the first one,
    /// if they are read already.
    pub(super) fn rest_of_members(&mut self, of: &Owner, mut left: Vec<Expr>) -> R<Members> {
        let mut out = Members::default();
        while !self.eat("}") {
            self.starts();
            let attributes = match left.is_empty() {
                true => self.attributes()?,
                false => take(&mut left),
            };
            if !self.at_member() && matches!(self.peek(), Tok::Ident(_)) {
                match of {
                    Owner::Type { parts } => {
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
            let first = attributes.first().map(|a| a.span);
            let start = self.span();
            let public = self.public()?;
            let over = self.over(of)?;
            let native = self.native();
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
                out.consts.push(self.constant(start, attributes, public)?);
                self.covers(first);
                continue;
            }
            if !self.is("fn") {
                return Err(self.unexpected(match of {
                    Owner::Trait => "`fn` or `}`",
                    _ => "`fn`, `const` or `}`",
                }));
            }
            let func = self.func(public, native.is_some() || matches!(of, Owner::Trait))?;
            if native.is_some() {
                self.no_body(&func)?;
            }
            out.fns.push(Fn {
                head: start.to(func.head),
                attributes,
                over,
                native,
                ..func
            });
            self.covers(first);
            self.no_comma("a method")?;
        }
        Ok(out)
    }

    /// Checks that no `,` follows this member of a type.
    pub(super) fn no_comma(&self, member: &str) -> R<()> {
        if self.is(",") {
            return Err(Diag::new(self.span(), format!("no `,` goes after {member}")).help("remove it"));
        }
        Ok(())
    }

    pub(super) fn generics(&mut self) -> R<Vec<Generic>> {
        if !self.is("<") {
            return Ok(vec![]);
        }
        self.note(mark::OPEN);
        self.bump();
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

    /// A trait that a type parameter must have. Only `Iter<T>` names a type here.
    pub(super) fn bound(&mut self) -> R<TraitName> {
        if self.any_trait() {
            let start = self.bump().span;
            let name = self.path("a trait name")?;
            return Err(Diag::new(start.to(name.span), "`any` is for a type, not a bound")
                .help(format!("write `{}` without `any`", name.name)));
        }
        let name = self.path("a trait name")?;
        if name.name != "Iter" || !self.is("<") {
            return Ok(TraitName { name, form: None });
        }
        self.depth += 1;
        trait_name(self.ty_after(name)?)
    }

    pub(super) fn mode_and_name(&mut self) -> R<(Mode, Ident)> {
        let start = self.span();
        let by_ref = self.eat("&");
        match self.peek().clone() {
            Tok::Var { name, mutable } if mutable || !by_ref => {
                let span = start.to(self.bump().span);
                let mode = Mode {
                    by_ref,
                    mutable,
                    immediate: false,
                };
                Ok((mode, Ident { name, span }))
            }
            Tok::Ident(n) if n == "self" => Err(Diag::new(self.span(), "`self` alone is the type, not the value")
                .help("write `$self`, or `&@self` to change it")),
            _ if by_ref => Err(self.unexpected("a variable such as `@name` after the `&`")),
            _ => Err(self.unexpected("a variable such as `$name` or `@name`")),
        }
    }

    /// A parameter without its type. A tuple or `_` in its place leaves the name empty.
    pub(super) fn param(&mut self) -> R<(Mode, Ident, Option<Pat>)> {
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
    pub(super) fn param_ty(&mut self, mode: &mut Mode) -> R<TypeExpr> {
        let deferred = !mode.by_ref && self.deferred_fn();
        if deferred {
            self.bump();
        }
        let ty = self.ty()?;
        mode.immediate = ty.func.is_some() && !deferred && !mode.by_ref;
        Ok(ty)
    }

    /// The value after a parameter's type that a call can leave out, as in `$tries: int = 3`.
    pub(super) fn default_value(&mut self, mode: &Mode) -> R<Option<Expr>> {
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

    pub(super) fn deferred_fn(&self) -> bool {
        let next = self.toks.get(self.pos + 1).map(|t| &t.tok);
        matches!(self.peek(), Tok::Ident(n) if n == "deferred") && matches!(next, Some(Tok::Kw("fn")))
    }

    pub(super) fn any_trait(&self) -> bool {
        let next = self.toks.get(self.pos + 1).map(|t| &t.tok);
        matches!(self.peek(), Tok::Ident(n) if n == "any") && matches!(next, Some(Tok::Ident(_)))
    }

    pub(super) fn any_ty(&mut self, start: Span) -> R<TypeExpr> {
        let name = self.ident("a trait")?;
        let mut ty = self.ty_after(name)?;
        ty.any = true;
        ty.span = start.to(ty.span);
        Ok(ty)
    }

    pub(super) fn func(&mut self, public: bool, body_optional: bool) -> R<Fn> {
        let start = self.expect("fn")?;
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
        let head = start.to(self.prev_span());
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
            head,
            attributes: vec![],
            public,
            over: None,
            native: None,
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
    pub(super) fn result(&mut self) -> R<Option<TypeExpr>> {
        Ok(if self.eat(":") { Some(self.ty()?) } else { None })
    }

    pub(super) fn ty(&mut self) -> R<TypeExpr> {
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
                any: false,
                span: start.to(self.prev_span()),
            });
        }
        if self.any_trait() {
            let start = self.bump().span;
            return self.any_ty(start);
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
                any: false,
                span: start.to(self.prev_span()),
            });
        }
        let name = self.ident("a type")?;
        self.ty_after(name)
    }

    /// `T` or `&@T` in a function type.
    pub(super) fn fn_type_param(&mut self) -> R<(Mode, TypeExpr)> {
        let by_ref = self.eat("&");
        let mut mode = Mode {
            by_ref,
            mutable: by_ref,
            immediate: false,
        };
        if !mode.by_ref {
            let ty = self.param_ty(&mut mode)?;
            return Ok((mode, ty));
        }
        match self.peek().clone() {
            Tok::Var { name, mutable: true } if name == "fn" && self.peek_at(1) == &Tok::Punct("(") => {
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
                        any: false,
                        span: start.to(self.prev_span()),
                    },
                ))
            }
            Tok::Var { name, mutable: true } if name == "any" && matches!(self.peek_at(1), Tok::Ident(_)) => {
                let start = self.bump().span;
                self.depth += 1;
                Ok((mode, self.any_ty(start)?))
            }
            Tok::Var { name, mutable: true } => {
                self.depth += 1;
                let span = self.bump().span;
                Ok((mode, self.ty_after(Ident { name, span })?))
            }
            Tok::Punct("@") => {
                self.bump();
                Ok((mode, self.ty()?))
            }
            _ => Err(self.unexpected("`@` and a type, as in `&@Player`")),
        }
    }

    pub(super) fn ty_after(&mut self, name: Ident) -> R<TypeExpr> {
        let name = self.rest_of_path(name)?;
        let args = if self.is("<") {
            self.note(mark::OPEN);
            self.bump();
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
            any: false,
            span: name.span.to(self.prev_span()),
        })
    }
}

/// Adds what every enum backed by values has: `value($self)`, and `from($value)`, which gives an `option`.
pub(super) fn add_value_fns(enum_: &Ident, ty: &TypeExpr, variants: &[Variant], members: &mut Members) -> R<()> {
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
        any: false,
        span: enum_.span,
    };
    let add = |name, self_mode, params, ret| Fn {
        head: Span::default(),
        attributes: vec![],
        public: true,
        over: None,
        native: None,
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

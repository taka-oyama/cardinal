use super::*;

impl Parser {
    // ---- expressions ----

    pub(super) fn expr(&mut self) -> R<Expr> {
        self.binary(0)
    }

    /// The operator at the cursor, its precedence and how many tokens it takes.
    pub(super) fn binary_op(&self) -> Option<(BinOp, u8, usize)> {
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
            "**" => (BinOp::Pow, 11),
            _ => return None,
        };
        Some((op, prec, 1))
    }

    pub(super) fn binary(&mut self, min: u8) -> R<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Diag::new(self.span(), "this expression is nested too deeply"));
        }
        let mut neg_lhs = self.is("-");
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
                neg_lhs = false;
                lhs = self.range(lhs)?;
                continue;
            }
            // Like `and`, it cannot start a statement, so it may also begin the next line.
            if min <= COMPARE && self.is("is") {
                neg_lhs = false;
                lhs = self.is_pattern(lhs)?;
                self.not_chained()?;
                continue;
            }
            let Some((op, prec, len)) = self.binary_op().filter(|(_, prec, _)| *prec >= min) else {
                break;
            };
            let op_span = self.span();
            if op == BinOp::Pow && neg_lhs {
                return Err(Diag::new(op_span, "`-` and `**` cannot be mixed without parentheses")
                    .help("write `-($a ** $b)` or `(-$a) ** $b`"));
            }
            for _ in 0..len {
                self.bump();
            }
            let next_min = if op == BinOp::Pow { prec } else { prec + 1 };
            let rhs = self.binary(next_min)?;
            if prec == COMPARE {
                self.not_chained()?;
            }
            let span = lhs.span.to(rhs.span);
            neg_lhs = false;
            lhs = Expr {
                kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
                span,
            };
        }
        self.no_foreign_op()?;
        self.depth -= 1;
        Ok(lhs)
    }

    /// Checks that the value just read is not joined to another one as in other languages.
    fn no_foreign_op(&self) -> R<()> {
        // On a line of its own, `||` can also start a closure.
        let joins = self.in_parens || self.in_head || !self.toks[self.pos].nl;
        let (symbol, own) = match self.peek() {
            Tok::Punct("&&") => ("&&", "and"),
            Tok::Punct("||") if joins => ("||", "or"),
            _ => return Ok(()),
        };
        Err(Diag::new(self.span(), format!("`{symbol}` is not an operator")).help(format!("write `{own}`")))
    }

    /// Checks that no other comparison follows one.
    pub(super) fn not_chained(&self) -> R<()> {
        if self.is("is") || self.binary_op().is_some_and(|(_, prec, _)| prec == COMPARE) {
            return Err(Diag::new(self.span(), "comparisons cannot be chained").help("join them with `and`"));
        }
        Ok(())
    }

    /// The rest of `value is pattern` after the value.
    pub(super) fn is_pattern(&mut self, value: Expr) -> R<Expr> {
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

    /// The rest of `lo...hi` or `lo..<hi` after `lo`.
    pub(super) fn range(&mut self, lo: Expr) -> R<Expr> {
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

    pub(super) fn unary(&mut self) -> R<Expr> {
        let start = self.span();
        if self.is("...") || self.is("..<") {
            return Err(Diag::new(start, "a range without a first number only works in `match`")
                .help("write where it starts, as in `0..<5`"));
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
        loop {
            if self.continues("as") {
                self.bump();
                let ty = if self.any_trait() {
                    let start = self.bump().span;
                    self.depth += 1;
                    self.any_ty(start)?
                } else {
                    let name = self.ident("a number type, `char` or `any Trait`")?;
                    TypeExpr {
                        name: name.name,
                        args: vec![],
                        func: None,
                        any: false,
                        span: name.span,
                    }
                };
                let span = start.to(ty.span);
                e = Expr {
                    kind: ExprKind::Cast(Box::new(e), ty),
                    span,
                };
            } else if self.is_word("with")
                && (self.in_parens || !self.toks[self.pos].nl)
                && self.peek_at(1) == &Tok::Punct("{")
            {
                self.bump();
                self.bump();
                let fields = self.context(true, false, |p| {
                    p.list("}", |p| {
                        let field = p.ident("a field name")?;
                        p.expect(":")?;
                        Ok((field, p.expr()?))
                    })
                })?;
                let span = start.to(self.prev_span());
                e = Expr {
                    kind: ExprKind::With(Box::new(e), fields),
                    span,
                };
            } else {
                break;
            }
        }
        Ok(e)
    }

    /// `try`, `try?` or `try!` and the call after it.
    pub(super) fn try_expr(&mut self) -> R<Expr> {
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

    pub(super) fn postfix(&mut self) -> R<Expr> {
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
                let mut name = if is_path(&e) {
                    self.variant_name("a field, variant or method name")?
                } else {
                    self.member("a field or method name")?
                };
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
            } else if self.continues("?") && self.chooses() {
                return Err(Diag::new(self.span(), "`?` does not choose between two values")
                    .help("write `if .. { .. } else { .. }`, which gives a value"));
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
    pub(super) fn mark(&mut self, name: &mut Ident) -> bool {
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
    pub(super) fn marked_type_args(&mut self, name: &mut Ident, as_value: bool) -> Vec<TypeExpr> {
        let (pos, plain, marks) = (self.pos, name.clone(), self.marks.len());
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
            self.marks.truncate(marks);
            *name = plain;
        }
        targs
    }

    /// Type arguments of a call, if a `<..>` followed by `(` is next.
    pub(super) fn call_type_args(&mut self) -> Vec<TypeExpr> {
        if !self.continues("<") {
            return vec![];
        }
        let (pos, depth, marks) = (self.pos, self.depth, self.marks.len());
        self.note(mark::OPEN);
        self.bump();
        if let Ok(tys) = self.list(">", Self::ty)
            && !tys.is_empty()
            && self.continues("(")
        {
            return tys;
        }
        (self.pos, self.depth) = (pos, depth);
        self.marks.truncate(marks);
        vec![]
    }

    /// Whether the `?` that is next has a value after it, as the `? :` of other languages.
    fn chooses(&self) -> bool {
        let next = &self.toks[self.pos + 1];
        let value = match &next.tok {
            Tok::Eof => false,
            Tok::Punct(p) => matches!(*p, "(" | "[" | "-"),
            _ => true,
        };
        value && !next.nl
    }

    pub(super) fn args(&mut self) -> R<Vec<Arg>> {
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
    pub(super) fn arg_name(&mut self) -> Option<Ident> {
        let (Tok::Ident(name), Tok::Punct(":")) = (self.peek().clone(), self.peek_at(1)) else {
            return None;
        };
        let span = self.bump().span;
        self.bump();
        Some(Ident { name, span })
    }

    pub(super) fn head(&mut self) -> R<Box<Expr>> {
        Ok(Box::new(self.context(false, true, Self::expr)?))
    }

    /// Whether the `.` at the cursor begins an arm of a `match`, as in `.open => 1`, and not a
    /// call or a field.
    pub(super) fn begins_arm(&mut self) -> bool {
        let (pos, depth, marks) = (self.pos, self.depth, self.marks.len());
        let fits = self.pattern().is_ok();
        let end = self.pos;
        (self.pos, self.depth) = (pos, depth);
        self.marks.truncate(marks);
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
    pub(super) fn names_struct(&self) -> bool {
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

    pub(super) fn primary(&mut self) -> R<Expr> {
        let t = self.bump();
        let start = t.span;
        let kind = match t.tok {
            Tok::Int(n, ty) => ExprKind::Int(n, ty),
            Tok::Float(f) => ExprKind::Float(f),
            Tok::Duration(nanos) => ExprKind::Duration(nanos),
            Tok::Instant(nanos) => ExprKind::Instant(nanos),
            Tok::Regex(re) => ExprKind::Regex(re),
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
            Tok::Bin(bytes) => ExprKind::Bin(bytes),
            Tok::Path(text) => ExprKind::Path(text),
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
                if name.name == "defer" && self.begins_defer(self.pos) {
                    return Err(Diag::new(start, "`defer` is a statement, and no value")
                        .help("put it on a line of its own in the block at whose end it runs"));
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
            Tok::Punct(".") if matches!(self.peek(), Tok::Ident(_) | Tok::Kw(_)) => {
                let name = self.variant_name("a variant name")?;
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
                self.note(mark::BLOCK);
                self.expect("{")?;
                ExprKind::Match(value, self.context(false, false, Self::arms)?)
            }
            Tok::Kw(k @ ("loop" | "while" | "for")) => self.any_loop(k, None)?,
            Tok::Kw("return") => ExprKind::Return(self.value_after()?),
            Tok::Kw("fn") => {
                self.expect("(")?;
                self.closure(")")?
            }
            Tok::Punct("|") => {
                self.marks.push((self.pos - 1, mark::OPEN));
                self.closure("|")?
            }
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
            Tok::Punct("!") => return Err(Diag::new(start, "`!` is not an operator").help("write `not`")),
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
    pub(super) fn closure(&mut self, close: &str) -> R<ExprKind> {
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
                        .help("only functions with a name can have them, as in `fn load($tries: int = 3)`"));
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
    pub(super) fn begins_task(&self) -> bool {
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
    pub(super) fn spawn(&mut self, start: Span) -> R<Expr> {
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
    pub(super) fn spawned_call(&mut self, start: Span) -> R<Expr> {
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
    pub(super) fn arr_or_map(&mut self) -> R<ExprKind> {
        if self.eat(":") {
            self.expect("]")?;
            return Ok(ExprKind::Map(vec![]));
        }
        if self.eat("]") {
            return Ok(ExprKind::Arr(vec![]));
        }
        self.starts();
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

    pub(super) fn arr_item(&mut self) -> R<ArrItem> {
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
    pub(super) fn value_after(&mut self) -> R<Option<Box<Expr>>> {
        let ends = !self.in_parens && self.toks[self.pos].nl
            || matches!(self.peek(), Tok::Punct("}" | "," | ";" | ")" | "]") | Tok::Eof);
        Ok(if ends { None } else { Some(Box::new(self.expr()?)) })
    }

    /// The label after `break` or `continue`, if there is one.
    pub(super) fn label_after(&mut self) -> Option<Ident> {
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
    pub(super) fn any_loop(&mut self, word: &str, label: Option<Ident>) -> R<ExprKind> {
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
    pub(super) fn not_let(&self) -> R<()> {
        match self.peek() {
            Tok::Ident(n) if n == "let" => {
                Err(Diag::new(self.span(), "there is no `let`").help("match with `is`, as in `if $x is some($y)`"))
            }
            _ => Ok(()),
        }
    }

    pub(super) fn for_loop(&mut self, label: Option<Ident>) -> R<ExprKind> {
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
}

/// Whether an expression is a module/type path such as `proc` or `a.b`.
pub(super) fn is_path(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) => true,
        ExprKind::Field(base, _) => is_path(base),
        _ => false,
    }
}

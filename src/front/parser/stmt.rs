use super::*;

impl Parser {
    // ---- statements ----

    pub(super) fn block(&mut self) -> R<Block> {
        self.note(mark::BLOCK);
        let start = self.expect("{")?;
        self.context(false, false, |p| {
            let mut stmts = Vec::new();
            while !p.is("}") {
                p.starts();
                stmts.push(p.stmt()?);
                p.end_of_stmt()?;
            }
            Ok(Block {
                stmts,
                span: start.to(p.bump().span),
            })
        })
    }

    pub(super) fn end_of_stmt(&mut self) -> R<()> {
        if self.eat(";") {
            return Ok(());
        }
        if self.toks[self.pos].nl {
            return self.not_split_before_minus();
        }
        if self.is("}") {
            return Ok(());
        }
        Err(self.unexpected("a new line"))
    }

    /// Checks that the new line does not start with `- $x`. It would be a statement of its own, but
    /// the space tells that it is meant to go on with the line before. Other operators cannot start
    /// a statement, so they are errors anyway.
    fn not_split_before_minus(&self) -> R<()> {
        if self.is("-") && self.toks[self.pos + 1].span.start > self.span().end {
            return Err(Diag::new(
                self.span(),
                "a line that starts with `-` does not go on with the line before",
            )
            .help("end the line before with `-`, or put it all in parentheses; to negate, write no space after `-`"));
        }
        Ok(())
    }

    pub(super) fn stmt(&mut self) -> R<Stmt> {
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
        if matches!(self.peek(), Tok::Ident(n) if n == "defer") && self.begins_defer(self.pos + 1) {
            let span = self.bump().span;
            let code = if self.is("{") {
                let block = self.block()?;
                Expr {
                    span: block.span,
                    kind: ExprKind::Block(block),
                }
            } else {
                self.stmt_start = self.pos;
                self.stmt_expr()?
            };
            return Ok(Stmt::Defer { code, span });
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

    /// Whether the name `defer` in front of the token at `next` defers code. In front of a `(` it is a
    /// function.
    pub(super) fn begins_defer(&self, next: usize) -> bool {
        let next = &self.toks[next];
        let fits = match next.tok {
            Tok::Punct(p) => p == "{" && !self.in_head,
            Tok::Kw(k) => !matches!(k, "and" | "or" | "is" | "in" | "as" | "else"),
            Tok::Eof => false,
            _ => true,
        };
        fits && (self.in_parens || !next.nl)
    }

    /// How many tokens the variable or the `(..)` at the cursor takes. Any other token counts as none.
    pub(super) fn target_len(&self) -> usize {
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
    pub(super) fn stmt_expr(&mut self) -> R<Expr> {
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
            Tok::Punct("**=") => Some(BinOp::Pow),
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
}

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
        if self.eat(";") || self.toks[self.pos].nl || self.is("}") {
            return Ok(());
        }
        Err(self.unexpected("a new line"))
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
    pub(super) fn target_len(&self) -> usize {
        if matches!(self.peek(), Tok::Var(_)) {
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

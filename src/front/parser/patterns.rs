use super::*;

impl Parser {
    // ---- match ----

    pub(super) fn arms(&mut self) -> R<Vec<Arm>> {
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

    pub(super) fn pattern(&mut self) -> R<Pat> {
        self.pattern_in(true)
    }

    /// A pattern. After `is` a new line ends it, and otherwise a `|` can begin the next line.
    pub(super) fn pattern_in(&mut self, over_lines: bool) -> R<Pat> {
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

    pub(super) fn simple_pattern(&mut self) -> R<Pat> {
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
            Tok::Regex(pattern, flags) => PatKind::Regex(pattern, flags),
            Tok::Str(parts) => match parts.as_slice() {
                [StrPart::Lit(s)] => PatKind::Str(s.clone()),
                _ => return Err(Diag::new(t.span, "a pattern cannot have code in it")),
            },
            Tok::Bin(bytes) => PatKind::Bin(bytes),
            Tok::Ident(name) => {
                let mut name = Ident { name, span: t.span };
                let mut enum_: Option<Ident> = None;
                while self.continues(".") {
                    self.bump();
                    let next = self.variant_name("a variant name")?;
                    let last = std::mem::replace(&mut name, next);
                    enum_ = Some(enum_.map_or(last.clone(), |path| path.join(&last)));
                }
                self.not_a_limit(t.span.to(self.prev_span()))?;
                self.variant_pattern(enum_, false, name)?
            }
            Tok::Punct(".") => {
                let name = self.variant_name("a variant name")?;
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
    pub(super) fn not_a_limit(&self, span: Span) -> R<()> {
        if self.continues("...") || self.continues("..<") {
            return Err(no_limit(span));
        }
        Ok(())
    }

    /// The rest of a variant after its name.
    pub(super) fn variant_pattern(&mut self, enum_: Option<Ident>, dot: bool, name: Ident) -> R<PatKind> {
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
    pub(super) fn no_braces(&self, variant: &Ident) -> Diag {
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
    pub(super) fn range_pattern(&mut self) -> R<PatKind> {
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

    pub(super) fn pattern_end(&mut self) -> R<Pat> {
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

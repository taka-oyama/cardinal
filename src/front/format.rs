//! Lays out source text in the one style of `cardinal fmt`.
//!
//! It works on the tokens and leaves the line breaks as they are, so that a small change to a program
//! never moves the lines around it. The parser marks what each token is for, as in `<` that opens a list
//! of types or compares two values. All text in tokens and comments stays as it is written.

use crate::lexer::{StrPart, Tok, Token, lex};
use crate::parser::{Marked, mark, parse_marked};
use crate::source::{Diag, Span};

/// How far the lines in a block stand to the right of those around it.
const INDENT: usize = 2;

/// The text of a file in the style of `cardinal fmt`, or the error in its syntax.
pub fn format(text: &str) -> Result<String, Diag> {
    let source = Source::read(text)?;
    let out = Formatter::new(text, &source).run();
    // A mistake in here must never change a program.
    if Source::read(&out).is_ok_and(|new| same_program((text, &source), (&out, &new))) {
        return Ok(out);
    }
    Err(Diag::new(
        Span::default(),
        "the formatter would change what this file does, so it left it as it is",
    )
    .help("this is a mistake in `cardinal fmt`, not in the file"))
}

/// A token that stays, which leaves out a `,` or `;` that ends a line or a list.
struct Piece {
    tok: Tok,
    span: Span,
    marks: u8,
    nl: bool,
    /// Whether a `,` stood in front of it that was left out.
    comma: bool,
}

struct Source {
    pieces: Vec<Piece>,
    /// Without those in the code of strings.
    comments: Vec<Span>,
}

impl Source {
    fn read(text: &str) -> Result<Source, Diag> {
        let Marked { toks, marks, comments } = parse_marked(text)?;
        let mut pieces: Vec<Piece> = Vec::new();
        let (mut nl, mut comma) = (false, false);
        for (i, t) in toks.iter().enumerate() {
            nl |= t.nl;
            let next = toks.get(i + 1);
            let left_out = match t.tok {
                Tok::Punct(",") => marks[i + 1] & (mark::LIST_END | mark::PARTS_END) != 0,
                Tok::Punct(";") => next.is_some_and(ends_without_semicolon),
                _ => false,
            };
            if left_out {
                comma |= t.tok == Tok::Punct(",");
                continue;
            }
            pieces.push(Piece {
                tok: t.tok.clone(),
                span: t.span,
                marks: marks[i],
                nl,
                comma,
            });
            (nl, comma) = (false, false);
        }
        let mut strings = pieces.iter().filter(|p| matches!(p.tok, Tok::Str(_))).peekable();
        let comments = comments.into_iter().filter(|c| {
            while strings.next_if(|s| s.span.end <= c.start).is_some() {}
            strings.peek().is_none_or(|s| c.start < s.span.start)
        });
        Ok(Source {
            comments: comments.collect(),
            pieces,
        })
    }
}

/// Whether a statement ends in front of this token without a `;` too.
fn ends_without_semicolon(next: &Token) -> bool {
    match next.tok {
        Tok::Eof | Tok::Punct("}") => true,
        // These would go on with the statement, or be read as something else.
        Tok::Punct(".") | Tok::Kw("and" | "or" | "is") | Tok::Regex(_) => false,
        _ => next.nl,
    }
}

/// Whether two files hold the same tokens for the same purposes, on lines that break at the same places,
/// and the same comments.
fn same_program((a_text, a): (&str, &Source), (b_text, b): (&str, &Source)) -> bool {
    let words = |text: &str, c: &Span| -> Vec<String> {
        let text = &text[c.start as usize..c.end as usize];
        text.lines().map(|l| l.trim().to_string()).collect()
    };
    let joins = |p: &Piece| p.marks & mark::BLOCK != 0 || p.tok == Tok::Kw("else");
    a.pieces.len() == b.pieces.len()
        && a.pieces
            .iter()
            .zip(&b.pieces)
            .enumerate()
            .all(|(i, (a, b))| a.marks == b.marks && (a.nl == b.nl || i == 0 || joins(a)) && same_token(&a.tok, &b.tok))
        && a.comments.len() == b.comments.len()
        && a.comments
            .iter()
            .zip(&b.comments)
            .all(|(a, b)| words(a_text, a) == words(b_text, b))
}

/// Whether two tokens are the same, wherever they stand.
fn same_token(a: &Tok, b: &Tok) -> bool {
    let (Tok::Str(a), Tok::Str(b)) = (a, b) else {
        return a == b;
    };
    a.len() == b.len()
        && a.iter().zip(b).all(|parts| match parts {
            (StrPart::Lit(a), StrPart::Lit(b)) => a == b,
            (StrPart::Expr(a), StrPart::Expr(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.nl == b.nl && same_token(&a.tok, &b.tok))
            }
            _ => false,
        })
}

/// What stands between an opening bracket and its closing one, or the whole file.
#[derive(Default)]
struct Frame {
    /// The indentation of the line that closes it.
    base: usize,
    /// The indentation of the lines in it that begin something.
    inner: usize,
    /// The indentation of the line on which the current statement or item began.
    start: usize,
    /// Whether that began with an `if`, whose `else` stands below it.
    starts_with_if: bool,
    /// The indentation of the line with the `if`, `fn` or the like whose `{` is still to come.
    head: Option<usize>,
    /// Whether the last field, variant or arm that ended its line did so with a `,`.
    commas: Option<bool>,
}

struct Formatter<'a> {
    text: &'a str,
    pieces: &'a [Piece],
    comments: &'a [Span],
    out: String,
    /// The indentation of the current line.
    indent: usize,
    frames: Vec<Frame>,
    /// Where the comments at the ends of lines start in `out`.
    trailing: Vec<usize>,
}

impl<'a> Formatter<'a> {
    fn new(text: &'a str, source: &'a Source) -> Formatter<'a> {
        Formatter {
            text,
            pieces: &source.pieces,
            comments: &source.comments,
            out: String::with_capacity(text.len()),
            indent: 0,
            frames: vec![Frame::default()],
            trailing: vec![],
        }
    }

    fn run(mut self) -> String {
        // Where the last token or comment ended.
        let mut end = 0;
        // Whether the last token was the first one on its line.
        let mut began_line = false;
        for i in 0..self.pieces.len() {
            let p = &self.pieces[i];
            let start = p.span.start as usize;
            let count = self.comments.iter().take_while(|c| (c.start as usize) < start).count();
            let (comments, rest) = self.comments.split_at(count);
            self.comments = rest;
            if self.needs_comma(i) {
                self.out.push(',');
            }

            let indent = self.indent_of(i);
            let closes = self.closes(i) || p.tok == Tok::Eof;
            let after_open = i > 0 && self.opens(i - 1);
            for (n, c) in comments.iter().enumerate() {
                let (from, to) = (c.start as usize, c.end as usize);
                let line = self.text[from..].starts_with("//");
                let breaks = self.line_breaks(end, from);
                if breaks > 0 || self.out.is_empty() {
                    let inner = if closes { self.frame().inner } else { indent };
                    self.new_line(breaks > 1 && (n > 0 || !after_open), inner);
                } else if line {
                    self.out.push(' ');
                    self.trailing.push(self.out.len());
                } else if n > 0 || self.space_before_comment(i - 1) {
                    self.out.push(' ');
                }
                self.comment(from, to);
                end = to;
            }
            if p.tok == Tok::Eof {
                break;
            }

            let breaks = self.line_breaks(end, start);
            let begins = self.out.is_empty() || breaks > 0 && !(comments.is_empty() && self.joins(i, began_line));
            if begins {
                let blank = breaks > 1 && !closes && (!after_open || !comments.is_empty());
                self.new_line(blank, indent);
            } else if comments.is_empty() && self.space(i) || !comments.is_empty() && self.space_after_comment(i) {
                self.out.push(' ');
            }
            self.track(i, begins);
            self.token(i);
            end = p.span.end as usize;
            began_line = begins;
        }
        self.align();
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        self.out
    }

    fn frame(&self) -> &Frame {
        self.frames.last().expect("the frame of the file never closes")
    }

    fn is(&self, i: usize, p: &'static str) -> bool {
        self.pieces[i].tok == Tok::Punct(p)
    }

    fn opens(&self, i: usize) -> bool {
        let p = &self.pieces[i];
        matches!(p.tok, Tok::Punct("(" | "[" | "#[" | "{")) || p.marks & mark::OPEN != 0
    }

    fn closes(&self, i: usize) -> bool {
        let p = &self.pieces[i];
        matches!(p.tok, Tok::Punct(")" | "]" | "}")) || p.marks & mark::CLOSE != 0
    }

    fn line_breaks(&self, from: usize, to: usize) -> usize {
        self.text[from..to].matches('\n').count()
    }

    fn new_line(&mut self, blank: bool, indent: usize) {
        if !self.out.is_empty() {
            self.out += if blank { "\n\n" } else { "\n" };
        }
        self.out += &" ".repeat(indent * INDENT);
        self.indent = indent;
    }

    /// Whether a `,` goes after the last item of the list that the token closes.
    fn needs_comma(&self, i: usize) -> bool {
        let p = &self.pieces[i];
        if !p.nl || i == 0 || self.opens(i - 1) {
            return false;
        }
        p.marks & mark::LIST_END != 0 || p.marks & mark::PARTS_END != 0 && self.frame().commas.unwrap_or(p.comma)
    }

    /// The indentation of the token if a line begins with it.
    fn indent_of(&self, i: usize) -> usize {
        let p = &self.pieces[i];
        let frame = self.frame();
        if self.closes(i) {
            frame.base
        } else if p.marks & mark::START != 0 {
            frame.inner
        } else if p.tok == Tok::Kw("else") && frame.starts_with_if {
            frame.start
        } else if let Some(head) = frame.head.filter(|_| p.marks & mark::BLOCK != 0) {
            head
        } else {
            // It goes on with what an earlier line began.
            frame.start + 1
        }
    }

    /// Whether the token goes on the line above, as the `{` of a block and an `else` after a line with a `}`.
    fn joins(&self, i: usize, prev_began_line: bool) -> bool {
        let p = &self.pieces[i];
        if p.marks & mark::START != 0 || i == 0 {
            return false;
        }
        let prev = &self.pieces[i - 1];
        match p.tok {
            Tok::Kw("else") => prev_began_line && prev.tok == Tok::Punct("}"),
            _ if p.marks & mark::BLOCK != 0 => {
                self.ends_value(i - 1) || self.closes(i - 1) || matches!(prev.tok, Tok::Kw("loop" | "else"))
            }
            _ => false,
        }
    }

    /// Follows the brackets and statements up to the token, which is next in the current line.
    fn track(&mut self, i: usize, begins: bool) {
        let p = &self.pieces[i];
        let indent = self.indent;
        let after_comma = i > 0 && self.is(i - 1, ",");
        let after_open = i > 0 && self.opens(i - 1);
        if self.closes(i) {
            self.frames.pop();
            return;
        }
        let top = self.frames.len() == 1;
        let frame = self.frames.last_mut().expect("the frame of the file never closes");
        if p.marks & mark::START != 0 {
            if begins && !after_open {
                frame.commas = Some(after_comma);
            }
            frame.start = indent;
            frame.starts_with_if = p.tok == Tok::Kw("if");
            frame.head = None;
        }
        match &p.tok {
            Tok::Kw("if" | "else" | "while" | "for" | "loop" | "match" | "fn" | "struct" | "enum" | "trait")
                if p.marks & mark::NAME == 0 =>
            {
                frame.head = Some(indent)
            }
            Tok::Ident(word) if top && word == "extend" => frame.head = Some(indent),
            Tok::Punct("=>") => frame.head = None,
            _ => {}
        }
        if self.opens(i) {
            let block = p.marks & mark::BLOCK != 0;
            let frame = self.frames.last_mut().expect("the frame of the file never closes");
            let base = frame.head.take_if(|_| block).unwrap_or(indent);
            self.frames.push(Frame {
                base,
                inner: base + 1,
                start: base,
                ..Frame::default()
            });
        }
    }

    /// Whether a value or a name ends in this token, so that a `-` after it subtracts and a `(` calls.
    fn ends_value(&self, i: usize) -> bool {
        let p = &self.pieces[i];
        match &p.tok {
            Tok::Ident(word) => !(word == "extend" && p.marks & mark::START != 0 && self.frames.len() == 1),
            Tok::Kw(word) => matches!(*word, "true" | "false") || p.marks & mark::NAME != 0,
            Tok::Punct("!" | "?") => i == 0 || self.pieces[i - 1].tok != Tok::Kw("try"),
            Tok::Punct(")" | "]" | "}") => true,
            Tok::Punct(">") => p.marks & mark::CLOSE != 0,
            Tok::Punct(_) | Tok::Label(_) | Tok::Eof => false,
            _ => true,
        }
    }

    /// Whether a space goes between the token and the one before it.
    fn space(&self, i: usize) -> bool {
        let (prev, next) = (&self.pieces[i - 1], &self.pieces[i]);
        let after_value = self.ends_value(i - 1);
        let empty = self.opens(i - 1) && self.closes(i);
        match (&prev.tok, &next.tok) {
            // Together these would be another token.
            (Tok::Punct("|"), Tok::Punct("|")) => return true,
            (Tok::Punct("{"), _) | (_, Tok::Punct("}")) => return !empty && !self.in_use(i),
            (Tok::Punct("." | "$" | ".." | "#["), _) => return false,
            // `>>` is one operator.
            (Tok::Punct(">"), Tok::Punct(">")) => return false,
            _ => {}
        }
        if self.opens(i - 1) || self.closes(i) {
            return false;
        }
        // A `-` or `&` that belongs to what follows.
        if matches!(prev.tok, Tok::Punct("-" | "&"))
            && (i == 1 || prev.marks & mark::START != 0 || !self.ends_value(i - 2))
        {
            return false;
        }
        match next.tok {
            Tok::Punct("," | ";" | ":" | "?" | "!") => false,
            Tok::Punct("(") => !after_value && !matches!(prev.tok, Tok::Kw("fn")),
            Tok::Punct("[" | "." | "..." | "..<") if after_value => false,
            _ if next.marks & mark::OPEN != 0 && next.tok == Tok::Punct("<") => false,
            _ if matches!(prev.tok, Tok::Punct("..." | "..<")) => match next.tok {
                Tok::Kw(word) => !matches!(word, "true" | "false"),
                Tok::Punct(p) => !matches!(p, "-" | "[" | "."),
                _ => false,
            },
            _ => true,
        }
    }

    /// Whether a space goes between the token and a `/* */` after it.
    fn space_before_comment(&self, i: usize) -> bool {
        !self.is(i, ".") && (!self.opens(i) || self.is(i, "{"))
    }

    /// Whether a space goes between the token and a `/* */` before it.
    fn space_after_comment(&self, i: usize) -> bool {
        !self.is(i, ",") && !self.is(i, ";") && (!self.closes(i) || self.is(i, "}"))
    }

    /// Whether the token is next to a brace of `use a.{b, c}`.
    fn in_use(&self, i: usize) -> bool {
        let after_dot = |open: usize| open > 0 && self.is(open - 1, ".");
        if self.pieces[i - 1].tok == Tok::Punct("{") {
            return after_dot(i - 1);
        }
        // There are no braces inside of these.
        let open = self.pieces[..i]
            .iter()
            .rposition(|p| matches!(p.tok, Tok::Punct("{" | "}")));
        open.is_some_and(|o| self.pieces[o].tok == Tok::Punct("{") && after_dot(o))
    }

    /// Adds the token, whose place in the line is set.
    fn token(&mut self, i: usize) {
        let p = &self.pieces[i];
        let text = &self.text[p.span.start as usize..p.span.end as usize];
        if !text.contains('\n') {
            self.out += text;
            return;
        }
        let moved = self.moved(p.span.start as usize, text);
        // The indentation of code in the text can matter.
        let same = lex(&moved, 0).is_ok_and(|toks| same_token(&toks[0].tok, &p.tok));
        self.out += if same { &moved } else { text };
    }

    /// Adds a comment, whose place in the line is set.
    fn comment(&mut self, from: usize, to: usize) {
        let text = &self.text[from..to];
        let moved = self.moved(from, text);
        for (n, line) in moved.split('\n').enumerate() {
            if n > 0 {
                self.out.push('\n');
            }
            self.out += line.trim_end();
        }
    }

    /// The text with its later lines moved as far as the one it starts in.
    fn moved(&self, start: usize, text: &str) -> String {
        let Some((first, rest)) = text.split_once('\n') else {
            return text.into();
        };
        let line = |text: &str, at: usize| margin(&text[text[..at].rfind('\n').map_or(0, |n| n + 1)..]).1;
        let (old, new) = (line(self.text, start), line(&self.out, self.out.len()));
        let mut out = first.trim_end().to_string();
        // The text of a string keeps what stands behind the indentation of its end.
        let last = rest.rsplit('\n').next().unwrap_or(rest);
        let shared = &last[..margin(last).0];
        let comment = text.starts_with("/*");
        for line in rest.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            out.push('\n');
            let len = match line.strip_prefix(shared) {
                Some(_) if !comment => shared.len(),
                None if !comment => {
                    out += line;
                    continue;
                }
                _ if line.trim().is_empty() => continue,
                _ => margin(line).0,
            };
            let width = margin(&line[..len]).1;
            out += &" ".repeat((width + new).saturating_sub(old));
            out += &line[len..];
        }
        out
    }

    /// Lines up the comments at the ends of lines that follow each other.
    fn align(&mut self) {
        let mut out = String::with_capacity(self.out.len() + 64);
        let mut done = 0;
        let mut rest = self.trailing.as_slice();
        while !rest.is_empty() {
            let next_to = |pair: &[usize]| self.out[pair[0]..pair[1]].matches('\n').count() == 1;
            let count = 1 + rest.windows(2).take_while(|pair| next_to(pair)).count();
            let (group, others) = rest.split_at(count);
            rest = others;
            let column = |at: usize| {
                let line = self.out[..at].rfind('\n').map_or(0, |n| n + 1);
                self.out[line..at].chars().count()
            };
            let columns: Vec<usize> = group.iter().map(|at| column(*at)).collect();
            let widest = columns.iter().max().copied().unwrap_or(0);
            for (at, column) in group.iter().zip(columns) {
                out += &self.out[done..*at];
                out += &" ".repeat(widest - column);
                done = *at;
            }
        }
        out += &self.out[done..];
        self.out = out;
    }
}

/// The length of the whitespace at the start of a line, and its width, where a tab is one level.
fn margin(line: &str) -> (usize, usize) {
    let len = line.find(|c| c != ' ' && c != '\t').unwrap_or(line.len());
    let width = line[..len].chars().map(|c| if c == '\t' { INDENT } else { 1 }).sum();
    (len, width)
}

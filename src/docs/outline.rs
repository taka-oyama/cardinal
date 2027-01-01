//! `cardinal doc`: files and modules without the code in them, or what a name stands for.

use super::*;
use std::io;

/// How long the value of a constant can be to show it.
const SHORT: usize = 60;

/// A line of an outline, with its number in the file. A `}` has none.
struct Row {
    line: Option<usize>,
    depth: usize,
    text: String,
}

/// Whether what follows `cardinal doc` is a path and not a name.
pub fn is_path(word: &str) -> bool {
    word.contains('/') || word.ends_with(".card") || matches!(word, "." | "..")
}

/// Shows these files without their code. Gives whether all of them could be read. `public` leaves out what
/// is not `pub`.
pub fn show_files(files: &[String], public: bool, out: &mut dyn io::Write) -> io::Result<bool> {
    let index = Index::new(files);
    eprint!("{}", index.errors.join("\n"));
    let mut first = true;
    for t in index.texts.iter().filter(|t| !t.built_in) {
        let rows = t.rows(public);
        if rows.is_empty() {
            continue;
        }
        if !std::mem::take(&mut first) {
            writeln!(out)?;
        }
        writeln!(out, "{}", t.name)?;
        t.write(&rows, out)?;
    }
    Ok(index.errors.is_empty())
}

/// Shows what these names stand for. Gives whether all of them stand for something.
pub fn show_names(names: &[String], index: &Index, public: bool, out: &mut dyn io::Write) -> io::Result<bool> {
    let mut all = true;
    let mut first = true;
    for name in names {
        let Matches { exact, mut partly } = index.matching(name);
        let found = if exact.is_empty() {
            std::mem::take(&mut partly)
        } else {
            exact
        };
        if found.is_empty() {
            all = false;
            eprint!("{}", index.no_such(name));
            if !index.left_out.is_empty() {
                let files = counted(&index.left_out);
                eprintln!(" = it could be in {files}, left out for an error that `cardinal check` shows");
            }
        }
        for i in found {
            if !std::mem::take(&mut first) {
                writeln!(out)?;
            }
            index.show(&index.decls[i], public, out)?;
        }
        if !partly.is_empty() {
            let mut others: Vec<String> = partly.iter().map(|i| format!("`{}`", index.decls[*i].full)).collect();
            others.dedup();
            writeln!(out, "\nThere is also {}.", others.join(", "))?;
        }
    }
    Ok(all)
}

fn indented(text: &str, out: &mut dyn io::Write) -> io::Result<()> {
    match text.is_empty() {
        true => writeln!(out),
        false => writeln!(out, "  {text}"),
    }
}

impl Index {
    fn show(&self, d: &Decl, public: bool, out: &mut dyn io::Write) -> io::Result<()> {
        let t = &self.texts[d.file];
        writeln!(out, "{}: {}", self.place(d), d.full)?;
        let mut comment = self.comment(d);
        if matches!(d.kind, Kind::Module | Kind::Type | Kind::Trait) {
            for line in &comment {
                indented(line, out)?;
            }
            if self.plain(d).is_some() {
                return Ok(());
            }
            if !comment.is_empty() {
                writeln!(out)?;
            }
            if d.kind == Kind::Module {
                return t.write(&t.rows(public), out);
            }
            if d.head != Span::default() {
                t.write(&t.item(d.item, public), out)?;
            }
            return match d.kind {
                Kind::Type => self.show_rest(d, public, out),
                _ => self.show_types(d, out),
            };
        }
        match d.kind {
            Kind::Const => indented(&t.with_attributes(d.start, t.constant_at(d.head)), out)?,
            _ => indented(&t.with_attributes(d.start, self.code(d)), out)?,
        }
        let code = if d.head == Span::default() {
            ""
        } else {
            &t.text[d.head.start as usize..d.head.end as usize]
        };
        let bounds = HIDDEN_BOUNDS
            .iter()
            .filter(|(name, _)| t.built_in && code.contains(name));
        let bounds: Vec<String> = bounds.map(|(_, what)| format!("`T` is {what}.")).collect();
        if !comment.is_empty() && !bounds.is_empty() {
            comment.push("");
        }
        comment.extend(bounds.iter().map(String::as_str));
        if !comment.is_empty() {
            writeln!(out)?;
        }
        comment.iter().try_for_each(|line| indented(line, out))
    }

    /// What a type gets outside of where it is declared.
    fn show_rest(&self, d: &Decl, public: bool, out: &mut dyn io::Write) -> io::Result<()> {
        let mut blocks = Vec::new();
        for (file, t) in self.texts.iter().enumerate() {
            // What the built-in modules add is for themselves, and shows with their traits.
            if t.copy || t.built_in && !t.prefix.is_empty() && file != d.file {
                continue;
            }
            for (item, i) in t.file.items.iter().enumerate() {
                let Item::Extend { target, .. } = i else { continue };
                if t.resolve(&target.name, &self.types()) == d.full {
                    blocks.push((t, item));
                }
            }
        }
        for (t, item) in blocks {
            let rows = t.item(item, public);
            if let Some(line) = rows
                .first()
                .and_then(|r| r.line)
                .filter(|_| !t.built_in && !rows.is_empty())
            {
                writeln!(out, "\n{}:{line}", t.name)?;
            }
            t.write(&rows, out)?;
        }
        let from = match d.full.as_str() {
            "int" | "float" => "Num",
            "range" => "seq",
            _ => return Ok(()),
        };
        writeln!(out, "\n  It also has the methods of `{from}`.")
    }

    fn show_types(&self, d: &Decl, out: &mut dyn io::Write) -> io::Result<()> {
        let known = self.types();
        let types = self
            .impls
            .iter()
            .filter(|i| i.trait_ == d.full && known.contains(&i.type_));
        let mut types: Vec<String> = types.map(|i| format!("`{}`", i.type_)).collect();
        types.dedup();
        if types.is_empty() {
            return Ok(());
        }
        writeln!(out, "\n  Types that name it: {}", types.join(", "))
    }

    fn types(&self) -> HashSet<String> {
        let types = self.decls.iter().filter(|d| matches!(d.kind, Kind::Type | Kind::Trait));
        types.map(|d| d.full.clone()).collect()
    }
}

impl Text {
    /// Writes an outline, with the numbers of its lines if somebody can look them up.
    fn write(&self, rows: &[Row], out: &mut dyn io::Write) -> io::Result<()> {
        for row in rows {
            let indent = "  ".repeat(row.depth);
            match row.line {
                _ if self.built_in => writeln!(out, "  {indent}{}", row.text)?,
                Some(line) => writeln!(out, "{line:>4}  {indent}{}", row.text)?,
                None => writeln!(out, "      {indent}{}", row.text)?,
            }
        }
        Ok(())
    }

    fn rows(&self, public: bool) -> Vec<Row> {
        let mut rows: Vec<Row> = Vec::new();
        for i in 0..self.file.items.len() {
            rows.extend(self.item(i, public));
        }
        if let Some(name) = self.file.module.as_ref().filter(|_| !rows.is_empty()) {
            let text = format!("mod {}", name.name);
            rows.insert(0, self.row(name.span.start, 0, text));
        }
        rows
    }

    fn row(&self, at: u32, depth: usize, text: String) -> Row {
        let line = Some(self.line(at));
        Row { line, depth, text }
    }

    /// Code with the attributes in front of it, which begin at `start`. `code` ends at the end of its head.
    fn with_attributes(&self, start: u32, code: String) -> String {
        if self.text[start as usize..].starts_with("#[") {
            let toks = self.toks.iter().skip_while(|t| t.span.start < start);
            let mut depth = 0;
            let mut end = start;
            // Several of them can follow each other.
            for t in toks {
                match t.tok {
                    Tok::Punct("#[" | "[" | "(" | "{") => depth += 1,
                    Tok::Punct("]" | ")" | "}") => depth -= 1,
                    _ if depth == 0 => break,
                    _ => {}
                }
                end = t.span.end;
            }
            return format!("{} {code}", self.code(Span { start, end }));
        }
        code
    }

    fn constant_at(&self, head: Span) -> String {
        let code = self.code(head);
        let after = &self.text[head.end as usize..];
        let line = after.lines().next().unwrap_or_default();
        let value = line.split(" //").next().unwrap_or_default().trim_end();
        let whole = value.len() <= SHORT && !value.contains("__") && !value.ends_with(['{', '[', '(', '=']);
        format!("{code}{}", if whole { value } else { "" })
    }

    /// The rows of an item, or none if it is a test or is left out.
    fn item(&self, i: usize, public: bool) -> Vec<Row> {
        let hidden = |is_public: bool, name: &str| match self.built_in {
            true => name.starts_with("__") || !is_public && !self.prefix.is_empty(),
            false => public && !is_public,
        };
        let attributed = |attributes: &[ast::Expr], head: Span, text: String| {
            self.with_attributes(self.start(attributes, head), text)
        };
        let item = &self.file.items[i];
        let (head, attributes, members): (_, &[_], _) = match item {
            Item::Test(_) => return vec![],
            Item::Fn(f) => {
                if hidden(f.public, &f.name.name) {
                    return vec![];
                }
                let text = attributed(&f.attributes, f.head, self.code(f.head));
                return vec![self.row(f.head.start, 0, text)];
            }
            Item::Const(c) => {
                if hidden(c.public, &c.name.name) {
                    return vec![];
                }
                let text = attributed(&c.attributes, c.head, self.constant_at(c.head));
                return vec![self.row(c.head.start, 0, text)];
            }
            Item::Trait {
                head,
                attributes,
                public: is_public,
                name,
                fns,
                ..
            } => {
                if hidden(*is_public, &name.name) {
                    return vec![];
                }
                let rows = fns.iter().filter(|f| !f.name.name.starts_with("__")).map(|f| {
                    // A type only has to have those without a body.
                    let given = if f.body.is_some() { " { .. }" } else { "" };
                    let text = attributed(&f.attributes, f.head, self.code(f.head) + given);
                    self.row(f.head.start, 1, text)
                });
                return self.braced(*head, attributes, rows.collect());
            }
            Item::Struct {
                head,
                attributes,
                public: is_public,
                name,
                members,
                ..
            }
            | Item::Enum {
                head,
                attributes,
                public: is_public,
                name,
                members,
                ..
            } => {
                if hidden(*is_public, &name.name) {
                    return vec![];
                }
                (*head, attributes, members)
            }
            Item::Extend { head, members, .. } => (*head, &[], members),
        };
        let mut parts: Vec<(u32, String)> = Vec::new();
        let mut private = false;
        match item {
            Item::Struct { fields, .. } => {
                for f in fields {
                    // Also in the prelude, where the others can be used without a `pub`.
                    if (self.built_in || public) && !f.public {
                        private = true;
                        continue;
                    }
                    parts.push((f.head.start, attributed(&f.attributes, f.head, self.code(f.head))));
                }
            }
            Item::Enum { variants, .. } => {
                for v in variants {
                    if self.built_in && v.name.name.starts_with("__") {
                        private = true;
                        continue;
                    }
                    parts.push((v.head.start, attributed(&v.attributes, v.head, self.code(v.head))));
                }
            }
            _ => {}
        }
        let mut rest = Vec::new();
        for c in &members.consts {
            if !hidden(c.public, &c.name.name) {
                let text = attributed(&c.attributes, c.head, self.constant_at(c.head));
                rest.push((c.head.start, text));
            }
        }
        for f in members.fns.iter().filter(|f| f.head != Span::default()) {
            if !hidden(f.public, &f.name.name) {
                rest.push((f.head.start, attributed(&f.attributes, f.head, self.code(f.head))));
            }
        }
        rest.sort();
        // One without anything left is for what is not `pub`.
        let is_extend = matches!(item, Item::Extend { .. });
        let held = !members.fns.is_empty() || !members.consts.is_empty();
        if is_extend && rest.is_empty() && held {
            return vec![];
        }
        let line = self.line(head.start);
        if rest.is_empty() && !private && !parts.is_empty() && parts.iter().all(|(at, _)| self.line(*at) == line) {
            let parts: Vec<String> = parts.into_iter().map(|(_, text)| text).collect();
            let text = format!("{} {{ {} }}", self.code(head), parts.join(", "));
            return vec![self.row(head.start, 0, attributed(attributes, head, text))];
        }
        let mut rows: Vec<Row> = Vec::new();
        for (at, text) in parts {
            let row = self.row(at, 1, text);
            match rows.last_mut().filter(|last| last.line == row.line) {
                Some(last) => last.text += &format!(", {}", row.text),
                None => rows.push(row),
            }
        }
        if private {
            let text = "// and fields without a `pub`".into();
            rows.push(Row {
                line: None,
                depth: 1,
                text,
            });
        }
        rows.extend(rest.into_iter().map(|(at, text)| self.row(at, 1, text)));
        self.braced(head, attributes, rows)
    }

    /// Puts the rows between the head of an item and its `}`.
    fn braced(&self, head: Span, attributes: &[ast::Expr], rows: Vec<Row>) -> Vec<Row> {
        let after = self.text[head.end as usize..].trim_start();
        let open = match (after.starts_with('{'), rows.is_empty()) {
            (false, _) => "",
            (true, true) => " {}",
            (true, false) => " {",
        };
        let text = self.with_attributes(self.start(attributes, head), self.code(head) + open);
        let mut out = vec![self.row(head.start, 0, text)];
        if !rows.is_empty() {
            out.extend(rows);
            let text = "}".into();
            out.push(Row {
                line: None,
                depth: 0,
                text,
            });
        }
        out
    }
}

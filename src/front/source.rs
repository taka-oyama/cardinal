//! Source text, spans and error rendering.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start,
            end: other.end.max(self.end),
        }
    }
}

/// An error at a place in the source.
#[derive(Clone, Debug)]
pub struct Diag {
    pub span: Span,
    pub msg: String,
    /// More about what happened, a line each.
    pub notes: Vec<String>,
    pub help: Option<String>,
    /// Call frames to show when stack traces are enabled.
    pub trace: Vec<String>,
}

impl Diag {
    pub fn new(span: Span, msg: impl Into<String>) -> Diag {
        Diag {
            span,
            msg: msg.into(),
            notes: vec![],
            help: None,
            trace: vec![],
        }
    }

    pub fn help(mut self, help: impl Into<String>) -> Diag {
        self.help = Some(help.into());
        self
    }
}

#[derive(Clone)]
struct File {
    name: String,
    text: String,
    start: u32,
}

/// All loaded files. They share one offset space, so a span alone identifies a place.
#[derive(Clone, Default)]
pub struct Sources {
    files: Vec<File>,
}

impl Sources {
    /// Adds a file and returns the offset of its first byte.
    pub fn add(&mut self, name: &str, text: &str) -> u32 {
        let start = self.files.last().map_or(0, |f| f.start + f.text.len() as u32 + 1);
        self.files.push(File {
            name: name.into(),
            text: text.into(),
            start,
        });
        start
    }

    /// The name of the file that this is in, and the place in it.
    pub fn place(&self, at: u32) -> (&str, u32) {
        let file = self
            .files
            .iter()
            .rev()
            .find(|f| f.start <= at)
            .expect("a place in a file");
        (&file.name, at - file.start)
    }

    /// The text of a span, which is in one file.
    pub fn text(&self, span: Span) -> &str {
        let file = self
            .files
            .iter()
            .rev()
            .find(|f| f.start <= span.start)
            .expect("a span in a file");
        let end = (span.end - file.start) as usize;
        file.text
            .get((span.start - file.start) as usize..end)
            .unwrap_or_default()
    }

    /// Where a span starts, as a file and a line.
    pub fn line(&self, span: Span) -> String {
        let (name, at) = self.place(span.start);
        let file = self
            .files
            .iter()
            .rev()
            .find(|f| f.start <= span.start)
            .expect("a span in a file");
        let before = &file.text.as_bytes()[..(at as usize).min(file.text.len())];
        format!("{name}:{}", before.iter().filter(|b| **b == b'\n').count() + 1)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|f| f.name.as_str())
    }

    pub fn render(&self, kind: &str, d: &Diag) -> String {
        let file = self
            .files
            .iter()
            .rev()
            .find(|f| f.start <= d.span.start)
            .expect("span in a file");
        let at = ((d.span.start - file.start) as usize).min(file.text.len());
        let line_start = file.text[..at].rfind('\n').map_or(0, |i| i + 1);
        let line_end = file.text[at..].find('\n').map_or(file.text.len(), |i| at + i);
        let line_end = if line_end > line_start && file.text.as_bytes()[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        let line_no = file.text[..at].matches('\n').count() + 1;
        let col = file.text[line_start..at].chars().count() + 1;
        let line = &file.text[line_start..line_end];
        let end = (d.span.end.saturating_sub(file.start) as usize).clamp(at, line_end);
        let width = file.text[at..end].chars().count().max(1);
        let pad: String = file.text[line_start..at]
            .chars()
            .map(|c| if c == '\t' { '\t' } else { ' ' })
            .collect();
        let gutter = " ".repeat(line_no.to_string().len());
        let mut out = format!(
            "{kind}: {}\n{gutter}--> {}:{line_no}:{col}\n{gutter} |\n{line_no} | {line}\n{gutter} | {pad}{}\n",
            d.msg,
            file.name,
            "^".repeat(width)
        );
        for n in &d.notes {
            out += &format!("{gutter} = {n}\n");
        }
        if let Some(h) = &d.help {
            out += &format!("{gutter} = help: {h}\n");
        }
        if !d.trace.is_empty() {
            out += "stack trace:\n";
            for frame in &d.trace {
                out += &format!("  {frame}\n");
            }
        }
        out
    }
}

//! What is marked as `Deprecated`, and where the program still uses it.
//!
//! Each name that the checker looks up is noted for `cardinal find`, so this only has to go through these notes.

use super::*;
use crate::ir::Expr as E;

impl Checker<'_> {
    /// Notes that what has this name is deprecated. `code` is where each thing with attributes is in this file.
    pub(super) fn deprecate(&mut self, name: &ast::Ident, a: &Attribute, code: &[Span]) -> R<()> {
        let message = match self.settled(a.code) {
            E::Struct(_, fields) => fields.first().and_then(|(_, text)| self.fixed_text(text)),
            _ => None,
        };
        let message = message.ok_or_else(|| {
            Diag::new(a.span(), "this has to be known before the program runs")
                .help("write it out, as in `Deprecated { message: \"use `new_name`\" }`, or use a constant that does")
        })?;
        if message.trim().is_empty() || message.contains('\n') {
            return Err(Diag::new(a.span(), "the message is one line of text").help("say what to use instead"));
        }
        self.deprecated.insert((name.span.start, name.name.clone()), message);
        let around = code
            .iter()
            .filter(|c| c.start <= a.span().start && a.span().end <= c.end);
        // A method with attributes can be in a type that has some too.
        self.deprecated_code.extend(around.max_by_key(|c| c.start));
        Ok(())
    }

    /// The uses of what is deprecated, except for those in code that is so itself.
    pub(super) fn deprecations(&mut self) -> Vec<Diag> {
        let Some(found) = self.found.filter(|_| !self.deprecated.is_empty()) else {
            return vec![];
        };
        // A call of a trait's method is often noted as one of the version that the type has.
        for ((tid, _), fns) in &self.impl_fns {
            for ((of_trait, _), fid) in self.traits[*tid as usize].methods.iter().zip(fns) {
                let message = self.deprecated.get(&(of_trait.at, of_trait.name.clone())).cloned();
                let own = &self.fns[*fid as usize];
                if let Some(message) = message {
                    self.deprecated.entry((own.at, own.name.clone())).or_insert(message);
                }
            }
        }
        let mut out = Vec::new();
        for (span, target) in &*found.borrow() {
            let Target::Declared(at, name) = target else { continue };
            if let Some(message) = self.deprecated.get(&(*at, name.clone()))
                && !self.deprecated_code.iter().any(|code| holds(code, span))
            {
                out.push((*at, Diag::new(*span, format!("`{name}`: {message}"))));
            }
        }
        // A name can be noted more than once.
        out.sort_by_key(|(at, d)| (d.span.start, d.span.end, *at));
        out.dedup_by(|(_, a), (_, b)| a.span == b.span && a.msg == b.msg);
        // Several arms of a `match` can name the same thing, and the first one is enough to show it.
        let mut in_patterns = HashSet::new();
        out.retain(|(at, d)| {
            let arm = self.arm_patterns.iter().find(|(pat, _)| holds(pat, &d.span));
            arm.is_none_or(|(_, of_match)| in_patterns.insert((*of_match, *at, d.msg.clone())))
        });
        out.into_iter().map(|(_, d)| d).collect()
    }
}

fn holds(code: &Span, span: &Span) -> bool {
    code.start <= span.start && span.end <= code.end
}

//! What each name in a program stands for, as `cardinal find` shows it.

use super::*;
use std::cell::RefCell;

/// Where names are, each with what it stands for. A name can be there more than once.
pub type Found = RefCell<Vec<(Span, Target)>>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// What is declared with this name at this place.
    Declared(u32, String),
    /// A type that no file declares, or what a `use` names, which can be several things with one full name.
    Named(String),
}

pub(super) fn add(found: &Found, user_start: u32, span: Span, at: u32, name: &str) {
    if span.start >= user_start {
        found.borrow_mut().push((span, Target::Declared(at, name.into())));
    }
}

impl Checker<'_> {
    fn note(&self, span: Span, at: u32, name: &str) {
        if let Some(found) = self.found {
            add(found, self.user_start, span, at, name);
        }
    }

    pub(super) fn note_named(&self, name: &str, span: Span) {
        if let Some(found) = self.found.filter(|_| span.start >= self.user_start) {
            found.borrow_mut().push((span, Target::Named(name.into())));
        }
    }

    pub(super) fn note_adt(&self, id: u32, span: Span) {
        let adt = &self.adts[id as usize];
        self.note(span, adt.at, &adt.name);
    }

    /// A type that is named like this. `self` does not name it.
    pub(super) fn note_head(&self, head: Head, path: &ast::Ident) {
        match head {
            _ if path.name == "self" => {}
            Head::Adt(id) => self.note_adt(id, path.span),
            _ => self.note_named(&path.name, path.span),
        }
    }

    pub(super) fn note_trait(&self, tid: u32, span: Span) {
        let t = &self.traits[tid as usize];
        self.note(span, t.at, &t.name);
    }

    pub(super) fn note_sig(&self, sig: &Sig, span: Span) {
        self.note(span, sig.at, &sig.name);
    }

    pub(super) fn note_fn(&self, fid: u32, span: Span) {
        self.note_sig(&self.fns[fid as usize], span);
    }

    /// A field or a variant, if the type has one with this name.
    pub(super) fn note_part(&self, id: u32, name: &str, span: Span) {
        let adt = &self.adts[id as usize];
        let place = match &adt.kind {
            AdtKind::Struct(fields) => fields.iter().position(|(n, _)| n == name),
            AdtKind::Enum(variants) => variants.iter().position(|(n, _)| n == name),
        };
        if let Some(i) = place {
            self.note(span, adt.parts_at[i], name);
        }
    }

    pub(super) fn note_native(&self, home: Home, name: &str, span: Span) {
        if let Some(at) = self.native_at(home, name) {
            self.note(span, at, name);
        }
    }
}

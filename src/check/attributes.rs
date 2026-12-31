//! Attributes, as in `#[Json.key("id")]`, and what those of `Json` say about the keys in JSON.

use super::*;
use crate::ast::Expr;
use crate::ir::Expr as E;

#[derive(Clone, Copy)]
pub(super) struct Attribute {
    /// Where its code is, among that of the constants.
    pub code: u32,
    /// The struct or enum it is a value of.
    pub adt: u32,
    span: Span,
}

impl Attribute {
    pub fn span(&self) -> Span {
        self.span
    }
}

/// The variants of `Json`.
const KEY: u32 = 0;
const SKIP: u32 = 1;
const CASE: u32 = 2;

/// The variants of `Json.Case`, in their order.
#[derive(Clone, Copy)]
enum Case {
    Camel,
    Pascal,
    Snake,
    UpperSnake,
    Kebab,
}

const CASES: [Case; 5] = [Case::Camel, Case::Pascal, Case::Snake, Case::UpperSnake, Case::Kebab];

enum JsonAttr {
    Key(String),
    Skip,
    Case(Case),
}

impl<'a> Checker<'a> {
    /// Checks the attributes of all structs and enums. The constants they may use are known by now.
    pub(super) fn check_attributes(&mut self, files: &'a [Rc<ast::File>]) {
        for (file, item) in files
            .iter()
            .enumerate()
            .flat_map(|(i, f)| f.items.iter().map(move |item| (i, item)))
        {
            self.file = file;
            let (name, own, members): (_, _, Vec<_>) = match item {
                Item::Struct {
                    name,
                    attributes,
                    fields,
                    ..
                } => (
                    name,
                    attributes,
                    fields.iter().map(|f| (&f.name, &f.attributes)).collect(),
                ),
                Item::Enum {
                    name,
                    attributes,
                    variants,
                    ..
                } => (
                    name,
                    attributes,
                    variants.iter().map(|v| (&v.name, &v.attributes)).collect(),
                ),
                _ => continue,
            };
            let id = self.adt_names[&self.own(&name.name)];
            let own = self.attributes(own);
            let names: Vec<&ast::Ident> = members.iter().map(|(name, _)| *name).collect();
            let members: Vec<_> = members.iter().map(|(_, a)| self.attributes(a)).collect();
            let (keys, case) = self.json_keys(id, &own, &names, &members).unwrap_or_else(|d| {
                self.diags.push(d);
                (names.iter().map(|n| Some(n.name.clone())).collect(), None)
            });
            for (i, name) in names.iter().enumerate().take(self.adts[id as usize].fields.len()) {
                let fields = &self.adts[id as usize].fields[i].names;
                let keys: Vec<Option<String>> = fields.iter().map(|f| Some(in_json(f, case))).collect();
                if let Some(second) = (0..keys.len()).find(|n| keys[..*n].contains(&keys[*n])) {
                    let first = keys.iter().position(|k| *k == keys[second]).expect("found above");
                    self.diags
                        .push(same_key(&fields[first], &fields[second], &keys[first], name.span));
                }
                self.adts[id as usize].fields[i].keys = keys;
            }
            let adt = &mut self.adts[id as usize];
            (adt.attributes, adt.member_attributes, adt.keys) = (own, members, keys);
        }
    }

    pub(super) fn attributes(&mut self, values: &'a [Expr]) -> Vec<Attribute> {
        let mut out = Vec::new();
        for e in values {
            match self.attribute(e) {
                Ok(a) => out.push(a),
                Err(d) => self.diags.push(d),
            }
        }
        out
    }

    fn attribute(&mut self, e: &'a Expr) -> R<Attribute> {
        let (code, ty) = self.fixed(self.file, Scope::new(), "an attribute", |c| c.attribute_value(e))?;
        let span = e.span;
        match &ty {
            Ty::Adt(adt, args) if *adt > RANGE && args.is_empty() => Ok(Attribute { code, adt: *adt, span }),
            Ty::Adt(adt, _) if *adt > RANGE => {
                let msg = format!("an attribute cannot have type arguments, as in `{}`", self.show(&ty));
                err(span, msg)
            }
            _ => Err(Diag::new(
                span,
                format!("an attribute must be a struct or an enum, not `{}`", self.show(&ty)),
            )
            .help("declare one for it, as in `struct Label { text: str }`, and write `#[Label { text: \"..\" }]`")),
        }
    }

    /// The names of the fields or variants in JSON, and the case for all others in the type. One that is
    /// left out has none.
    fn json_keys(
        &self,
        id: u32,
        own: &[Attribute],
        names: &[&ast::Ident],
        members: &[Vec<Attribute>],
    ) -> R<(Vec<Option<String>>, Option<Case>)> {
        let adt = &self.adts[id as usize];
        let is_enum = matches!(adt.kind, AdtKind::Enum(_));
        let of_json = |a: &&Attribute| a.adt == JSON;
        if let Some(first) = own.iter().chain(members.iter().flatten()).find(of_json) {
            self.goes_by_fields(id, first.span)?;
        }
        let mut case = None;
        for a in own.iter().filter(of_json) {
            let JsonAttr::Case(new) = self.json_attr(a)? else {
                let place = if is_enum { "a variant" } else { "a field" };
                return err(a.span, format!("this goes on {place}, not on all of `{}`", adt.name));
            };
            if case.replace(new).is_some() {
                return err(a.span, "the keys can only have one case");
            }
        }
        let mut keys: Vec<Option<String>> = Vec::new();
        for (name, attributes) in names.iter().zip(members) {
            let mut given = None;
            for a in attributes.iter().filter(of_json) {
                let key = match self.json_attr(a)? {
                    JsonAttr::Key(key) => Some(key),
                    JsonAttr::Skip if is_enum => return err(a.span, "a variant cannot be left out"),
                    JsonAttr::Skip => None,
                    JsonAttr::Case(_) => {
                        let what = if is_enum { "enum" } else { "struct" };
                        return Err(
                            Diag::new(a.span, format!("this goes on the whole {what} `{}`", adt.name))
                                .help("for one name, write it out: `#[Json.key(\"..\")]`"),
                        );
                    }
                };
                if given.replace(key).is_some() {
                    return err(a.span, format!("`{}` has two attributes of `Json`", name.name));
                }
            }
            let key = given.unwrap_or_else(|| Some(in_json(&name.name, case)));
            if let Some(i) = keys.iter().position(|k| key.is_some() && *k == key) {
                return Err(same_key(&names[i].name, &name.name, &key, name.span));
            }
            keys.push(key);
        }
        Ok((keys, case))
    }

    /// Refuses an attribute of `Json` that would do nothing.
    fn goes_by_fields(&self, id: u32, span: Span) -> R<()> {
        let adt = &self.adts[id as usize];
        let Some(imp) = self.impls.get(&(CODEC, Head::Adt(id))) else {
            return Err(
                Diag::new(span, format!("this does nothing, as `{}` is not `Codec`", adt.name))
                    .help(format!("write {}", self.impl_for(id, "Codec", ""))),
            );
        };
        match imp.form.as_ref().or(adt.backing.as_ref()) {
            Some(form) => {
                let msg = format!(
                    "this does nothing, as `{}` is written as `{}`",
                    adt.name,
                    self.show(form)
                );
                err(span, msg)
            }
            None => Ok(()),
        }
    }

    /// Which variant of `Json` an attribute is, and what it holds.
    fn json_attr(&self, a: &Attribute) -> R<JsonAttr> {
        let mut e = &self.const_code[a.code as usize].0;
        while let E::Const(i) = e {
            e = &self.const_code[*i as usize].0;
        }
        let found = match e {
            E::Variant(_, KEY, parts) => match &parts[..] {
                [text] => self.fixed_text(text).map(JsonAttr::Key),
                _ => None,
            },
            E::Variant(_, SKIP, parts) if parts.is_empty() => Some(JsonAttr::Skip),
            E::Variant(_, CASE, parts) => match &parts[..] {
                [case] => self
                    .fixed_variant(case)
                    .and_then(|c| CASES.get(c as usize).copied())
                    .map(JsonAttr::Case),
                _ => None,
            },
            _ => None,
        };
        found.ok_or_else(|| {
            Diag::new(a.span, "this has to be known before the program runs")
                .help("write it out, as in `Json.key(\"id\")`, or use a constant that does")
        })
    }

    fn fixed_variant(&self, e: &E) -> Option<u32> {
        match e {
            E::Variant(_, v, parts) if parts.is_empty() => Some(*v),
            E::Const(i) => self.fixed_variant(&self.const_code[*i as usize].0),
            _ => None,
        }
    }

    /// The variant of an attribute that is an enum, and the text in it, if they are written out.
    pub(super) fn known_variant(&self, a: &Attribute) -> Option<(u32, String)> {
        let mut e = &self.const_code[a.code as usize].0;
        while let E::Const(i) = e {
            e = &self.const_code[*i as usize].0;
        }
        match e {
            E::Variant(_, v, parts) => match &parts[..] {
                [] => Some((*v, String::new())),
                [text] => self.fixed_text(text).map(|t| (*v, t)),
                _ => None,
            },
            _ => None,
        }
    }

    fn fixed_text(&self, e: &E) -> Option<String> {
        match e {
            E::Lit(i) => self.pool[*i as usize].text().map(str::to_string),
            E::Const(i) => self.fixed_text(&self.const_code[*i as usize].0),
            _ => None,
        }
    }
}

fn same_key(one: &str, other: &str, key: &Option<String>, span: Span) -> Diag {
    let key = key.as_deref().unwrap_or_default();
    Diag::new(
        span,
        format!("`{one}` and `{other}` have the same key in JSON, `{key}`"),
    )
}

fn in_json(name: &str, case: Option<Case>) -> String {
    case.map_or_else(|| name.into(), |case| in_case(name, case))
}

/// A name in another case. Its words start at each `_` and at capitals.
fn in_case(name: &str, case: Case) -> String {
    let words = names::in_capitals(name);
    let words = words.split('_').filter(|w| !w.is_empty());
    let first_up = |w: &str| {
        let mut letters = w.chars();
        let first: String = letters.next().into_iter().collect();
        first + &letters.as_str().to_lowercase()
    };
    let words: Vec<String> = words
        .enumerate()
        .map(|(i, w)| match case {
            Case::Camel if i > 0 => first_up(w),
            Case::Pascal => first_up(w),
            Case::UpperSnake => w.into(),
            _ => w.to_lowercase(),
        })
        .collect();
    words.join(match case {
        Case::Camel | Case::Pascal => "",
        Case::Snake | Case::UpperSnake => "_",
        Case::Kebab => "-",
    })
}

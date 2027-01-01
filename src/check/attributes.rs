//! Attributes, as in `#[Json.key("id")]`: where they can stand, and what those of `Json` say about the keys in
//! JSON.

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

/// Where an attribute can stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Struct,
    Enum,
    Field,
    Variant,
    Fn,
    Const,
    Trait,
}

/// The variants of `Attribute.Place`, in their order.
const PLACES: [Place; 7] = [
    Place::Struct,
    Place::Enum,
    Place::Field,
    Place::Variant,
    Place::Fn,
    Place::Const,
    Place::Trait,
];

impl Place {
    /// Its name in `Attribute.Place`.
    fn word(self) -> &'static str {
        match self {
            Place::Struct => "struct",
            Place::Enum => "enum",
            Place::Field => "field",
            Place::Variant => "variant",
            Place::Fn => "fn",
            Place::Const => "const",
            Place::Trait => "trait",
        }
    }

    fn shown(self) -> &'static str {
        match self {
            Place::Struct => "a struct",
            Place::Enum => "an enum",
            Place::Field => "a field",
            Place::Variant => "a variant",
            Place::Fn => "a function",
            Place::Const => "a constant",
            Place::Trait => "a trait",
        }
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
    /// Checks all attributes. The constants they may use are known by now.
    pub(super) fn check_attributes(&mut self, files: &'a [Rc<ast::File>]) {
        let items: Vec<(usize, &'a Item)> = files
            .iter()
            .enumerate()
            .flat_map(|(i, f)| f.items.iter().map(move |item| (i, item)))
            .collect();
        // Those of types first, as they say which types are attributes.
        for &(file, item) in &items {
            if let Item::Struct { name, attributes, .. } | Item::Enum { name, attributes, .. } = item {
                self.file = file;
                let id = self.adt_names[&self.own(&name.name)];
                let own = self.attributes(attributes);
                let broken = own.len() < attributes.len();
                self.adts[id as usize].places = match own.iter().find(|a| a.adt == ATTRIBUTE) {
                    // Without them, each use of this would be an error too.
                    None => broken.then(|| PLACES.to_vec()),
                    Some(a) => Some(self.named_places(id, a).unwrap_or_else(|d| {
                        self.diags.push(d);
                        PLACES.to_vec()
                    })),
                };
                self.adts[id as usize].attributes = own;
            }
        }
        for &(file, item) in &items {
            self.file = file;
            let code = &files[file].attributed;
            match item {
                Item::Struct {
                    name, fields, members, ..
                } => {
                    self.own_attributes(name, Place::Struct, code);
                    let fields = fields.iter().map(|f| (&f.name, &f.attributes)).collect();
                    self.part_attributes(name, fields, Place::Field, code);
                    self.attributes_in(&members.consts, &members.fns, code);
                }
                Item::Enum {
                    name,
                    variants,
                    members,
                    ..
                } => {
                    self.own_attributes(name, Place::Enum, code);
                    let variants = variants.iter().map(|v| (&v.name, &v.attributes)).collect();
                    self.part_attributes(name, variants, Place::Variant, code);
                    self.attributes_in(&members.consts, &members.fns, code);
                }
                Item::Trait {
                    name, attributes, fns, ..
                } => {
                    self.attributes_at(name, attributes, Place::Trait, code);
                    self.attributes_in(&[], fns, code);
                }
                Item::Extend { members, .. } => self.attributes_in(&members.consts, &members.fns, code),
                Item::Fn(f) => {
                    let errors = self.diags.len();
                    let attributes = self.attributes_at(&f.name, &f.attributes, Place::Fn, code);
                    self.note_routes(f, &attributes, self.diags.len() > errors);
                }
                Item::Const(c) => {
                    self.attributes_at(&c.name, &c.attributes, Place::Const, code);
                }
                Item::Test(_) => {}
            }
        }
    }

    /// Checks those of a struct or an enum, which are worked out already.
    fn own_attributes(&mut self, name: &ast::Ident, place: Place, code: &[Span]) {
        let id = self.adt_names[&self.own(&name.name)];
        let own = self.adts[id as usize].attributes.clone();
        self.check_places(name, &own, place, code);
    }

    /// Works out the attributes of anything else, and checks that they can stand there.
    fn attributes_at(&mut self, name: &ast::Ident, values: &'a [Expr], place: Place, code: &[Span]) -> Vec<Attribute> {
        let attributes = self.attributes(values);
        self.check_places(name, &attributes, place, code);
        attributes
    }

    /// Checks those of the constants and methods of a type or a trait.
    fn attributes_in(&mut self, consts: &'a [ast::Const], fns: &'a [ast::Fn], code: &[Span]) {
        for c in consts {
            self.attributes_at(&c.name, &c.attributes, Place::Const, code);
        }
        for f in fns {
            if f.attributes.is_empty() {
                continue;
            }
            let attributes = self.attributes_at(&f.name, &f.attributes, Place::Fn, code);
            let route = self.http_type("Route");
            if let Some(a) = attributes.iter().find(|a| Some(a.adt) == route) {
                self.diags.push(
                    Diag::new(a.span, "a method cannot answer requests")
                        .help("put the route on a function outside of types and traits, which can call this method"),
                );
            }
        }
    }

    /// Checks those of the fields or variants of a type, and works out what all of these are called in JSON.
    fn part_attributes(
        &mut self,
        name: &ast::Ident,
        parts: Vec<(&'a ast::Ident, &'a Vec<Expr>)>,
        place: Place,
        code: &[Span],
    ) {
        let id = self.adt_names[&self.own(&name.name)];
        let own = self.adts[id as usize].attributes.clone();
        let names: Vec<&ast::Ident> = parts.iter().map(|(name, _)| *name).collect();
        let members: Vec<_> = parts
            .iter()
            .map(|(name, a)| self.attributes_at(name, a, place, code))
            .collect();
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
        (adt.member_attributes, adt.keys) = (members, keys);
    }

    /// The places that an `Attribute` on a type names.
    fn named_places(&self, id: u32, a: &Attribute) -> R<Vec<Place>> {
        let adt = &self.adts[id as usize];
        if !adt.params.is_empty() {
            return err(
                a.span,
                format!("`{}` has type parameters, so it cannot be an attribute", adt.name),
            );
        }
        let places = match self.settled(a.code) {
            E::Struct(_, fields) => match fields.first().map(|(_, on)| self.behind(on)) {
                Some(E::Arr(places)) => places
                    .iter()
                    .map(|p| self.fixed_variant(p).map(|v| PLACES[v as usize]))
                    .collect(),
                _ => None,
            },
            _ => None,
        };
        let places: Vec<Place> = places.ok_or_else(|| {
            Diag::new(a.span, "this has to be known before the program runs")
                .help("write it out, as in `Attribute { on: [.field] }`, or use a constant that does")
        })?;
        if places.is_empty() {
            return Err(Diag::new(a.span, format!("`{}` could not stand anywhere", adt.name))
                .help("name at least one place, as in `on: [.field]`"));
        }
        Ok(places)
    }

    /// Checks that these attributes can stand here, and notes if they make this deprecated. `code` is where
    /// each thing with attributes is in this file.
    fn check_places(&mut self, name: &ast::Ident, attributes: &[Attribute], place: Place, code: &[Span]) {
        for (i, a) in attributes.iter().enumerate() {
            if let Err(d) = self.check_place(a, place) {
                self.diags.push(d);
            } else if matches!(a.adt, ATTRIBUTE | DEPRECATED) && attributes[..i].iter().any(|b| b.adt == a.adt) {
                let msg = format!("`{}` has two `{}`", name.name, self.adts[a.adt as usize].name);
                self.diags.push(Diag::new(a.span, msg).help("remove one of them"));
            } else if a.adt == DEPRECATED
                && let Err(d) = self.deprecate(name, a, code)
            {
                self.diags.push(d);
            }
        }
    }

    fn check_place(&self, a: &Attribute, place: Place) -> R<()> {
        let adt = &self.adts[a.adt as usize];
        let Some(places) = &adt.places else {
            let d = Diag::new(a.span, format!("`{}` is not an attribute", adt.name));
            return Err(self.how_to_declare(a.adt, place, d));
        };
        if places.contains(&place) {
            return Ok(());
        }
        let places: Vec<&str> = PLACES
            .iter()
            .filter(|p| places.contains(p))
            .map(|p| p.shown())
            .collect();
        let places = match &places[..] {
            [one] => one.to_string(),
            [all @ .., last] => format!("{} or {last}", all.join(", ")),
            [] => unreachable!("checked where the attribute is declared"),
        };
        err(
            a.span,
            format!("`{}` goes on {places}, not on {}", adt.name, place.shown()),
        )
    }

    /// Says how a type of the program becomes an attribute.
    pub(super) fn how_to_declare(&self, id: u32, place: Place, d: Diag) -> Diag {
        let adt = &self.adts[id as usize];
        if self.is_built_in(&adt.module) {
            return d;
        }
        let word = match adt.kind {
            AdtKind::Struct(_) => "struct",
            AdtKind::Enum(_) => "enum",
        };
        let on = place.word();
        d.help(format!(
            "to make it one, write `#[Attribute {{ on: [.{on}] }}]` in front of `{word} {}`",
            adt.name
        ))
    }

    fn attributes(&mut self, values: &'a [Expr]) -> Vec<Attribute> {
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
        let found = match self.settled(a.code) {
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

    /// The code of an attribute, or of the constant that it is.
    pub(super) fn settled(&self, code: u32) -> &E {
        self.behind(&self.const_code[code as usize].0)
    }

    /// The value of a constant in place of its name.
    pub(super) fn behind<'e>(&'e self, mut e: &'e E) -> &'e E {
        while let E::Const(i) = e {
            e = &self.const_code[*i as usize].0;
        }
        e
    }

    fn fixed_variant(&self, e: &E) -> Option<u32> {
        match self.behind(e) {
            E::Variant(_, v, parts) if parts.is_empty() => Some(*v),
            _ => None,
        }
    }

    /// The variant of an attribute that is an enum, and the text in it, if they are written out.
    pub(super) fn known_variant(&self, a: &Attribute) -> Option<(u32, String)> {
        match self.settled(a.code) {
            E::Variant(_, v, parts) => match &parts[..] {
                [] => Some((*v, String::new())),
                [text] => self.fixed_text(text).map(|t| (*v, t)),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn fixed_text(&self, e: &E) -> Option<String> {
        match self.behind(e) {
            E::Lit(i) => self.pool[*i as usize].text().map(str::to_string),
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

//! What `Type.of` gives: the fields, variants and attributes of a struct or an enum.

use crate::builtins::option;
use crate::deep::share;
use crate::ir::TypeInfo;
use crate::source::Span;
use crate::types::*;
use crate::value::Value;
use crate::vm::{Fail, Vm, panic};
use std::rc::Rc;

fn number(n: u32) -> Value {
    Value::int(IntTy::U32, n as i128)
}

fn to_place(v: &Value) -> usize {
    v.num().map_or(0, |(_, n)| n as usize)
}

/// The parts of a `Type`, a `Type.Field` or a `Type.Variant`.
fn parts(v: &Value) -> &[Value] {
    match v {
        Value::Struct(_, parts) => parts,
        _ => unreachable!("checked: this is a struct"),
    }
}

/// The struct or enum that a value belongs to, and its variant.
fn adt_of(v: &Value) -> Option<(u32, usize)> {
    match v {
        Value::Struct(id, _) => Some((*id, 0)),
        Value::Enum(id, variant, _) => Some((*id, *variant as usize)),
        Value::Seq(_) => Some((SEQ, 0)),
        Value::Task(_) => Some((TASK, 0)),
        _ => None,
    }
}

fn plain_name(v: &Value) -> &'static str {
    match v {
        Value::Unit | Value::Missing => "nothing",
        Value::Bool(_) => "bool",
        Value::Char(_) => "char",
        Value::Int(t, _) | Value::Wide(t, _) => t.name(),
        Value::F32(_) => "f32",
        Value::F64(_) => "f64",
        Value::Short(_) | Value::Str(_) => "str",
        Value::Uuid(_) => "uuid",
        Value::Dur(_) => "dur",
        Value::Instant(_) => "instant",
        Value::Secret(_) => "secret",
        Value::Arr(_) | Value::Bytes(_) => "arr",
        Value::Map(_) => "map",
        Value::Tuple(_) => "tuple",
        Value::Fn(_) => "fn",
        Value::Task(_) => "task",
        Value::Session(_) => "session",
        Value::Seq(_) | Value::Iter(_) => "seq",
        Value::Struct(..) | Value::Enum(..) => unreachable!("these have a type of their own"),
    }
}

/// A `Type`, from its name, attributes, fields and variants.
fn type_value(name: &str, [attributes, fields, variants]: [Vec<Value>; 3], place: u32) -> Value {
    let parts = vec![
        Value::str(name),
        Value::arr(attributes),
        Value::arr(fields),
        Value::arr(variants),
        number(place),
    ];
    Value::Struct(TYPE, share(parts))
}

/// What `get` needs to know of a field.
pub struct KnownField {
    adt: u32,
    variant: usize,
    place: usize,
    /// Its type among those that `get` is called with.
    asked: Option<u32>,
    private: bool,
}

fn field(name: &str, attributes: Vec<Value>, type_name: &str, public: bool, place: u32) -> Value {
    let parts = vec![
        Value::str(name),
        Value::arr(attributes),
        Value::str(type_name),
        Value::Bool(public),
        number(place),
    ];
    Value::Struct(FIELD, share(parts))
}

impl Vm<'_> {
    /// Tells about the type at `place`.
    pub fn type_of(&mut self, place: u32, value: &Value) -> Value {
        let prog = self.prog;
        let place = match (&prog.types[place as usize], adt_of(value)) {
            (TypeInfo::OfValue, Some((id, _))) => prog.first_adt_type + id,
            (TypeInfo::OfValue, None) => return type_value(plain_name(value), Default::default(), place),
            _ => place,
        };
        if let Some(known) = &self.known_types[place as usize] {
            return known.clone();
        }
        let t = match &prog.types[place as usize] {
            TypeInfo::Adt(id, types) => self.new_type(place, *id, types),
            TypeInfo::Plain(name) => type_value(name, Default::default(), place),
            TypeInfo::OfValue => unreachable!("the value told its type"),
        };
        self.known_types[place as usize] = Some(t.clone());
        t
    }

    /// Makes the `Type` of a struct or an enum, whose variants have these types and their names.
    fn new_type(&mut self, place: u32, id: u32, types: &[Vec<(Ty, String)>]) -> Value {
        let prog = self.prog;
        let adt = &prog.adts[id as usize];
        let values = |attributes: &[(u32, u32)]| -> Vec<Value> {
            let codes = attributes.iter().map(|(code, _)| *code as usize);
            codes.map(|i| self.consts[i].clone()).collect()
        };
        let known = &mut self.known_fields;
        let mut remember = |variant: usize, place: usize, private: bool| {
            let t = &types[variant][place].0;
            known.push(KnownField {
                adt: id,
                variant,
                place,
                asked: prog.asked.iter().position(|a| a == t).map(|i| i as u32),
                private,
            });
            known.len() as u32 - 1
        };
        let members = || adt.names.iter().zip(&adt.member_attributes).enumerate();
        let (mut fields, mut variants) = (vec![], vec![]);
        if adt.is_enum {
            for (v, (name, attributes)) in members() {
                let parts = types[v].iter().enumerate();
                let parts = parts.map(|(i, (_, t))| {
                    let name = adt.fields[v].names.get(i).cloned().unwrap_or_else(|| i.to_string());
                    field(&name, vec![], t, true, remember(v, i, false))
                });
                let parts = vec![
                    Value::str(name),
                    Value::arr(values(attributes)),
                    Value::arr(parts.collect()),
                ];
                variants.push(Value::Struct(VARIANT, share(parts)));
            }
        } else {
            for (i, (name, attributes)) in members() {
                let (attributes, type_name) = (values(attributes), &types[0][i].1);
                fields.push(field(
                    name,
                    attributes,
                    type_name,
                    !adt.private[i],
                    remember(0, i, adt.private[i]),
                ));
            }
        }
        type_value(&adt.name, [values(&adt.attributes), fields, variants], place)
    }

    /// The first attribute of `of` that is a value of this struct or enum.
    pub fn attribute(&self, of: &Value, adt: u32) -> Option<Value> {
        let Value::Arr(all) = &parts(of)[1] else {
            unreachable!("the attributes are an arr")
        };
        all.iter().find(|a| adt_of(a).is_some_and(|(id, _)| id == adt)).cloned()
    }

    /// All of them.
    pub fn all_attributes(&self, of: &Value, adt: u32) -> Value {
        let Value::Arr(all) = &parts(of)[1] else {
            unreachable!("the attributes are an arr")
        };
        let fits = |a: &&Value| adt_of(a).is_some_and(|(id, _)| id == adt);
        match all.iter().filter(fits).count() {
            0 => self.no_items.clone(),
            n if n == all.len() => Value::Arr(Rc::clone(all)),
            _ => Value::arr(all.iter().filter(fits).cloned().collect()),
        }
    }

    /// What a field holds in a value, if it is of the type at `asked`. `module` is where the call
    /// stands. If that cannot see the field, this is an error, as a wrong answer may go unnoticed.
    pub fn field_get(
        &self,
        of: &Value,
        value: &Value,
        asked: u32,
        module: &str,
        span: Span,
    ) -> Result<Option<Value>, Fail> {
        let known = &self.known_fields[to_place(&parts(of)[4])];
        let variant = self.variant_in(value, known.adt, span)?;
        let adt = &self.prog.adts[known.adt as usize];
        if known.private && adt.module != module {
            let (field, name) = (&adt.names[known.place], &adt.name);
            let msg = format!("the field `{field}` of `{name}` is private, so only its own module can read it");
            return panic(span, msg);
        }
        let fits = variant == known.variant && known.asked == Some(asked);
        Ok(fits.then(|| match value {
            Value::Struct(_, parts) | Value::Enum(_, _, Some(parts)) => parts[known.place].clone(),
            _ => unreachable!("a variant with a type in it has a value"),
        }))
    }

    /// The `Type.Variant` of a value of this type.
    pub fn variant_of(&self, of: &Value, value: &Value, span: Span) -> Result<Value, Fail> {
        let parts = parts(of);
        let (Value::Arr(variants), TypeInfo::Adt(id, _)) = (&parts[3], &self.prog.types[to_place(&parts[4])]) else {
            return Ok(option(None));
        };
        let variant = self.variant_in(value, *id, span)?;
        Ok(option(variants.get(variant).cloned()))
    }

    /// The variant of a value, which must belong to this struct or enum.
    fn variant_in(&self, value: &Value, id: u32, span: Span) -> Result<usize, Fail> {
        let name = |id: u32| self.prog.adts[id as usize].name.as_str();
        let found = match adt_of(value) {
            Some((found, variant)) if found == id => return Ok(variant),
            Some((found, _)) => name(found),
            None => plain_name(value),
        };
        panic(
            span,
            format!("expected a value of type `{}`, found `{found}`", name(id)),
        )
    }
}

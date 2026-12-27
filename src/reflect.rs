//! What `type_of` gives: the fields, variants and attributes of a struct or an enum.

use crate::builtins::option;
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
        _ => None,
    }
}

fn plain_name(v: &Value) -> &'static str {
    match v {
        Value::Unit => "nothing",
        Value::Bool(_) => "bool",
        Value::Char(_) => "char",
        Value::Int(t, _) | Value::Wide(t, _) => t.name(),
        Value::F32(_) => "f32",
        Value::F64(_) => "f64",
        Value::Short(_) | Value::Str(_) => "str",
        Value::Uuid(_) => "uuid",
        Value::Arr(_) => "arr",
        Value::Map(_) => "map",
        Value::Tuple(_) => "tuple",
        Value::Fn(_) => "fn",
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
    Value::Struct(TYPE, Rc::new(parts))
}

fn field(name: &str, attributes: Vec<Value>, type_name: &str, public: bool, place: [u32; 3]) -> Value {
    let parts = vec![
        Value::str(name),
        Value::arr(attributes),
        Value::str(type_name),
        Value::Bool(public),
        Value::Tuple(Rc::new(place.map(number).into())),
    ];
    Value::Struct(FIELD, Rc::new(parts))
}

impl Vm<'_> {
    /// Tells about the type at `place`.
    pub fn type_of(&mut self, place: u32, value: &Value) -> Value {
        let prog = self.prog;
        let place = match (&prog.types[place as usize], adt_of(value)) {
            (TypeInfo::OfValue, Some((id, _))) => prog.first_adt_type + id,
            (TypeInfo::OfValue, None) => return type_value(plain_name(value), Default::default(), place),
            (TypeInfo::Plain(name), _) => return type_value(name, Default::default(), place),
            _ => place,
        };
        let TypeInfo::Adt(id, types) = &prog.types[place as usize] else {
            unreachable!("only structs and enums are left")
        };
        let adt = &prog.adts[*id as usize];
        if let Some(known) = self.known_types.get(&place) {
            return known.clone();
        }
        let values = |attributes: &[(u32, u32)]| -> Vec<Value> {
            let codes = attributes.iter().map(|(code, _)| *code as usize);
            codes.map(|i| self.consts[i].clone()).collect()
        };
        let members = || adt.names.iter().zip(&adt.member_attributes).enumerate();
        let (mut fields, mut variants) = (vec![], vec![]);
        if adt.is_enum {
            for (v, (name, attributes)) in members() {
                let parts = types[v].iter().enumerate();
                let parts =
                    parts.map(|(i, (_, t))| field(&i.to_string(), vec![], t, true, [place, v as u32, i as u32]));
                let parts = vec![
                    Value::str(name),
                    Value::arr(values(attributes)),
                    Value::arr(parts.collect()),
                ];
                variants.push(Value::Struct(VARIANT, Rc::new(parts)));
            }
        } else {
            for (i, (name, attributes)) in members() {
                let (attributes, type_name) = (values(attributes), &types[0][i].1);
                fields.push(field(
                    name,
                    attributes,
                    type_name,
                    !adt.private[i],
                    [place, 0, i as u32],
                ));
            }
        }
        let t = type_value(&adt.name, [values(&adt.attributes), fields, variants], place);
        self.known_types.insert(place, t.clone());
        t
    }

    /// The first or all attributes of `of` that are values of this struct or enum.
    pub fn attributes(&self, of: &Value, adt: u32) -> impl Iterator<Item = Value> {
        let Value::Arr(all) = &parts(of)[1] else {
            unreachable!("the attributes are an arr")
        };
        let all = Rc::clone(all);
        (0..all.len())
            .map(move |i| all[i].clone())
            .filter(move |a| adt_of(a).is_some_and(|(id, _)| id == adt))
    }

    /// What a field holds in a value, if it is of the type at `asked`. `module` is where the call
    /// stands. If that cannot see the field, this is an error, as a wrong answer may go unnoticed.
    pub fn field_get(&self, of: &Value, value: &Value, asked: u32, module: &str, span: Span) -> Result<Value, Fail> {
        let Value::Tuple(place) = &parts(of)[4] else {
            unreachable!("the place of a field is a tuple")
        };
        let place = [0, 1, 2].map(|i| to_place(&place[i]));
        let TypeInfo::Adt(id, types) = &self.prog.types[place[0]] else {
            unreachable!("only structs and enums have fields")
        };
        let variant = self.variant_in(value, *id, span)?;
        let adt = &self.prog.adts[*id as usize];
        if !adt.is_enum && adt.private[place[2]] && adt.module != module {
            let (field, name) = (&adt.names[place[2]], &adt.name);
            let msg = format!("the field `{field}` of `{name}` is private, so only its own module can read it");
            return panic(span, msg);
        }
        let fits = variant == place[1] && types[place[1]][place[2]].0 == self.prog.asked[asked as usize];
        Ok(option(fits.then(|| match value {
            Value::Struct(_, parts) | Value::Enum(_, _, Some(parts)) => parts[place[2]].clone(),
            _ => unreachable!("a variant with a type in it has a value"),
        })))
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

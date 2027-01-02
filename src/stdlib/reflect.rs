//! What `Type.of` gives: the fields, variants and attributes of a struct or an enum.

use crate::builtins::option;
use crate::deep::share;
use crate::ir::{TypeInfo, TypeKindInfo};
use crate::source::Span;
use crate::types::*;
use crate::value::Value;
use crate::vm::{Fail, Vm, panic};
use std::rc::Rc;

fn number(n: u32) -> Value {
    Value::int(IntTy::Int, n as i128)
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
        Value::Once(_) => Some((ONCE, 0)),
        _ => None,
    }
}

fn plain_name(v: &Value) -> &'static str {
    match v {
        Value::Unit | Value::Missing => "nothing",
        Value::Bool(_) => "bool",
        Value::Char(_) => "char",
        Value::Int(_) => IntTy::Int.name(),
        Value::Wide(_) => IntTy::Wide.name(),
        Value::F64(_) => "float",
        Value::Short(_) | Value::Str(_) => "str",
        Value::Bin(_) => "bin",
        Value::Uuid(_) => "uuid",
        Value::Dur(_) => "dur",
        Value::Instant(_) => "instant",
        Value::Secret(_) => "secret",
        Value::Regex(_) => "regex",
        Value::Path(_) => "path",
        Value::Arr(_) | Value::Queue(_) => "arr",
        Value::Map(_) => "map",
        Value::Tuple(_) => "tuple",
        Value::Fn(_) => "fn",
        Value::Task(_) => "task",
        Value::Once(_) => "once",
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

/// What `get` and `type` need to know of a field.
pub struct KnownField {
    adt: u32,
    variant: usize,
    place: usize,
    /// Its type among those that `get` is called with.
    asked: Option<u32>,
    /// The place of its `Type` in `Program::types`.
    ty_place: u32,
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
        self.type_at(place)
    }

    fn type_at(&mut self, place: u32) -> Value {
        if let Some(known) = &self.known_types[place as usize] {
            return known.clone();
        }
        let t = match &self.prog.types[place as usize] {
            TypeInfo::Adt { id, fields, .. } => self.new_type(place, *id, fields),
            TypeInfo::Plain { name, .. } => type_value(name, Default::default(), place),
            TypeInfo::OfValue => unreachable!("the value told its type"),
        };
        self.known_types[place as usize] = Some(t.clone());
        t
    }

    /// The `Type` of a `Type.Field`.
    pub fn field_type(&mut self, of: &Value) -> Value {
        let ty_place = self.known_fields[to_place(&parts(of)[4])].ty_place;
        self.type_at(ty_place)
    }

    /// The type arguments of a `Type`, as in `[T]` for `arr<T>` or `[K, V]` for `map<K, V>`.
    pub fn type_args(&mut self, of: &Value) -> Value {
        let place = to_place(&parts(of)[4]);
        let arg_places: Vec<u32> = match &self.prog.types[place] {
            TypeInfo::Plain { args, .. } | TypeInfo::Adt { args, .. } => args.clone(),
            TypeInfo::OfValue => return self.no_items.clone(),
        };
        if arg_places.is_empty() {
            return self.no_items.clone();
        }
        let items = arg_places.into_iter().map(|p| self.type_at(p)).collect();
        Value::arr(items)
    }

    /// The `Type.Kind` of a `Type`.
    pub fn type_kind(&mut self, of: &Value) -> Value {
        debug_assert_eq!(
            self.prog.adts[TYPE_KIND as usize].names,
            ["primitive", "struct", "enum", "arr", "map", "tuple", "fn", "trait"]
        );
        let place = to_place(&parts(of)[4]);
        match &self.prog.types[place] {
            TypeInfo::OfValue => Value::Enum(TYPE_KIND, 0, None),
            TypeInfo::Adt { id, .. } => {
                let variant = if self.prog.adts[*id as usize].is_enum { 2 } else { 1 };
                Value::Enum(TYPE_KIND, variant, None)
            }
            TypeInfo::Plain { kind, .. } => match kind.clone() {
                TypeKindInfo::Primitive => Value::Enum(TYPE_KIND, 0, None),
                TypeKindInfo::Arr(elem) => Value::Enum(TYPE_KIND, 3, Some(share(vec![self.type_at(elem)]))),
                TypeKindInfo::Map(k, v) => {
                    let kv = vec![self.type_at(k), self.type_at(v)];
                    Value::Enum(TYPE_KIND, 4, Some(share(kv)))
                }
                TypeKindInfo::Tuple(ps) => {
                    let items = ps.into_iter().map(|p| self.type_at(p)).collect();
                    Value::Enum(TYPE_KIND, 5, Some(share(vec![Value::arr(items)])))
                }
                TypeKindInfo::Fn { params, ret } => {
                    let ps = Value::arr(params.into_iter().map(|p| self.type_at(p)).collect());
                    let r = self.type_at(ret);
                    Value::Enum(TYPE_KIND, 6, Some(share(vec![ps, r])))
                }
                TypeKindInfo::Trait => Value::Enum(TYPE_KIND, 7, None),
            },
        }
    }

    /// Makes the `Type` of a struct or an enum, whose variants have these types and their names.
    fn new_type(&mut self, place: u32, id: u32, types: &[Vec<(Ty, String, u32)>]) -> Value {
        let prog = self.prog;
        let adt = &prog.adts[id as usize];
        let values = |attributes: &[(u32, u32)]| -> Vec<Value> {
            let codes = attributes.iter().map(|(code, _)| *code as usize);
            codes.map(|i| self.consts[i].clone()).collect()
        };
        let known = &mut self.known_fields;
        let mut remember = |variant: usize, place: usize, private: bool| {
            let (t, _, ty_place) = &types[variant][place];
            known.push(KnownField {
                adt: id,
                variant,
                place,
                asked: prog.asked.iter().position(|a| a == t).map(|i| i as u32),
                ty_place: *ty_place,
                private,
            });
            known.len() as u32 - 1
        };
        let members = || adt.names.iter().zip(&adt.member_attributes).enumerate();
        let (mut fields, mut variants) = (vec![], vec![]);
        if adt.is_enum {
            for (v, (name, attributes)) in members() {
                let parts = types[v].iter().enumerate();
                let parts = parts.map(|(i, (_, t, _))| {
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
        let (Value::Arr(variants), TypeInfo::Adt { id, .. }) = (&parts[3], &self.prog.types[to_place(&parts[4])])
        else {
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

//! The `native` functions: what they take and give is declared in the `.card` files of `src/stdlib`, and
//! their code is in Rust.
//!
//! The declarations are all that the checker knows of their types, and `PARTS` says which code runs. To add
//! one, declare it with a `///` comment that has an example, and give it a line in `PARTS`. A test here fails
//! if one of the two is missing, and `tests/programs.rs` runs the examples.

use super::body::Want;
use super::infer::{VarKind, subst, type_args};
use super::*;
use crate::ast::Arg;
use crate::ir::{Builtin as B, CharKind, Expr as E, FileOp};

/// Which code runs for each of them, sorted by name. It is `None` where the checker looks at a call by
/// itself, as the signature cannot say all: the code in an `assert`, or the type that `Json.decode` needs.
const PARTS: &[(&str, Option<B>)] = &[
    ("Heap.pop!", Some(B::HeapPop)),
    ("Heap.push!", Some(B::HeapPush)),
    ("Json.decode", None),
    ("Json.encode", None),
    ("Num.abs", Some(B::Abs)),
    ("Num.between?", Some(B::Between)),
    ("Num.clamp", Some(B::Clamp)),
    ("Num.max", Some(B::Max)),
    ("Num.min", Some(B::Min)),
    ("Num.negative?", Some(B::IsNegative)),
    ("Num.positive?", Some(B::IsPositive)),
    ("Num.pow", Some(B::Pow)),
    ("Num.signum", Some(B::Signum)),
    ("Num.zero?", Some(B::IsZero)),
    ("Type.Field.attribute", None),
    ("Type.Field.attributes", None),
    ("Type.Field.get", None),
    ("Type.Field.type", Some(B::FieldType)),
    ("Type.Variant.attribute", None),
    ("Type.Variant.attributes", None),
    ("Type.args", Some(B::TypeArgs)),
    ("Type.attribute", None),
    ("Type.attributes", None),
    ("Type.kind", Some(B::TypeKind)),
    ("Type.of", None),
    ("Type.variant_of", Some(B::VariantOf)),
    ("__add_months", Some(B::AddMonths)),
    ("__args", Some(B::Args)),
    ("__body", Some(B::HttpBody)),
    ("__caught", None),
    ("__check_client", Some(B::HttpCheckClient)),
    ("__check_proxy", Some(B::HttpCheckProxy)),
    ("__clear_cookies", Some(B::HttpClearCookies)),
    ("__clock", Some(B::Clock)),
    ("__close_connections", Some(B::HttpCloseConnections)),
    ("__content", Some(B::HttpContent)),
    ("__cookies", Some(B::HttpCookies)),
    ("__cores", Some(B::Cores)),
    ("__crc32", Some(B::Crc32)),
    ("__date", Some(B::DateParts)),
    ("__day", Some(B::DayOf)),
    ("__done", Some(B::HttpDone)),
    ("__dur_from_nanos", Some(B::DurFromNanos)),
    ("__dur_nanos", Some(B::DurNanos)),
    ("__dur_parse", Some(B::DurParse)),
    ("__env", Some(B::EnvVar)),
    ("__fs_append", Some(B::Files(FileOp::Append))),
    ("__fs_chmod", Some(B::Files(FileOp::Chmod))),
    ("__fs_chown", Some(B::Files(FileOp::Chown))),
    ("__fs_copy", Some(B::Files(FileOp::Copy))),
    ("__fs_exists", Some(B::Files(FileOp::Exists))),
    ("__fs_glob", Some(B::Files(FileOp::Glob))),
    ("__fs_info", Some(B::Files(FileOp::Info))),
    ("__fs_list", Some(B::Files(FileOp::List))),
    ("__fs_make_dir", Some(B::Files(FileOp::MakeDir))),
    ("__fs_move", Some(B::Files(FileOp::Move))),
    ("__fs_read", Some(B::Files(FileOp::Read))),
    ("__fs_read_bin", Some(B::Files(FileOp::ReadBin))),
    ("__fs_remove", Some(B::Files(FileOp::Remove))),
    ("__fs_remove_all", Some(B::Files(FileOp::RemoveAll))),
    ("__fs_remove_dir", Some(B::Files(FileOp::RemoveDir))),
    ("__fs_resolve", Some(B::Files(FileOp::Resolve))),
    ("__fs_write", Some(B::Files(FileOp::Write))),
    ("__fs_write_bin", Some(B::Files(FileOp::Write))),
    ("__group_by_id", Some(B::Account { group: true })),
    ("__group_by_name", Some(B::Account { group: true })),
    ("__heap", Some(B::HeapNew)),
    ("__heap_first", Some(B::HeapFirst)),
    ("__heap_len", Some(B::HeapLen)),
    ("__heap_to_arr", Some(B::HeapToArr)),
    ("__hmac_sha256", Some(B::HmacSha256)),
    ("__hostname", Some(B::Hostname)),
    ("__instant_from_nanos", Some(B::InstantFromNanos)),
    ("__instant_nanos", Some(B::InstantNanos)),
    ("__joined", Some(B::HttpJoined)),
    ("__listen", Some(B::HttpListen)),
    ("__local_zone", Some(B::LocalZone)),
    ("__natural_keys", Some(B::NaturalKeys)),
    ("__next_request", Some(B::HttpNext)),
    ("__next_signal", Some(B::NextSignal)),
    ("__now", Some(B::Now)),
    ("__once_new", Some(B::OnceNew)),
    ("__parse_date", Some(B::ParseDate)),
    ("__parse_instant", Some(B::ParseInstant)),
    ("__parse_local", Some(B::ParseLocal)),
    ("__parse_uri", Some(B::UriParse)),
    ("__parse_zoned", Some(B::ParseZoned)),
    ("__path_new", Some(B::PathNew)),
    ("__path_raw", Some(B::PathRaw)),
    ("__path_text", Some(B::PathText)),
    ("__path_url", Some(B::PathUrl)),
    ("__pid", Some(B::Pid)),
    ("__program_path", Some(B::ProgramPath)),
    ("__query", Some(B::HttpQuery)),
    ("__queue_from", Some(B::QueueFrom)),
    ("__queue_to_arr", Some(B::QueueToArr)),
    ("__regex_escape", Some(B::RegexEscape)),
    ("__regex_find", Some(B::RegexFind)),
    ("__regex_find_all", Some(B::RegexFindAll)),
    ("__regex_is_full_match", Some(B::RegexIsFullMatch)),
    ("__regex_is_match", Some(B::RegexIsMatch)),
    ("__regex_new", Some(B::RegexNew)),
    ("__regex_pattern", Some(B::RegexPattern)),
    ("__regex_replace_all", Some(B::RegexReplaceAll)),
    ("__regex_replace_first", Some(B::RegexReplaceFirst)),
    ("__regex_split", Some(B::RegexSplit)),
    ("__report", Some(B::HttpReport)),
    ("__respond", Some(B::HttpRespond)),
    ("__seeded", Some(B::Seeded)),
    ("__send", Some(B::HttpSend)),
    ("__session", Some(B::HttpSession)),
    ("__sha256", Some(B::Sha256)),
    ("__sha512", Some(B::Sha512)),
    ("__share", None),
    ("__shown", Some(B::ZonedShown)),
    ("__sleep", Some(B::Sleep)),
    ("__start_time", Some(B::StartTime)),
    ("__stop_requested", Some(B::StopRequested)),
    ("__time", Some(B::TimeOfDay)),
    ("__token", Some(B::Token)),
    ("__unlock", Some(B::HttpUnlock)),
    ("__unquoted", Some(B::Unquoted)),
    ("__unshare", None),
    ("__uri_part", Some(B::UriPart)),
    ("__uri_query", Some(B::UriQuery)),
    ("__user_by_id", Some(B::Account { group: false })),
    ("__user_by_name", Some(B::Account { group: false })),
    ("__verify_hmac_sha256", Some(B::VerifyHmacSha256)),
    ("__xxh3", Some(B::Xxh3)),
    ("__xxh3_128", Some(B::Xxh3Wide)),
    ("__zone", Some(B::FindZone)),
    ("__zoned", Some(B::ZonedAt)),
    ("arr.__pick!", Some(B::PickBy)),
    ("arr.__pop_first!", Some(B::PopFirst)),
    ("arr.__push_first!", Some(B::PushFirst)),
    ("arr.__shuffle!", Some(B::Shuffle)),
    ("arr.__shuffle_by!", Some(B::ShuffleBy)),
    ("arr.__sort_by_keys!", Some(B::SortByKeys)),
    ("arr.append!", Some(B::ArrAppend)),
    ("arr.clear!", Some(B::Clear)),
    ("arr.contains?", Some(B::ArrContains(None))),
    ("arr.empty?", Some(B::IsEmpty)),
    ("arr.get", Some(B::ArrGet)),
    ("arr.insert!", Some(B::Insert)),
    ("arr.join", Some(B::Join)),
    ("arr.len", Some(B::Len)),
    ("arr.pop!", Some(B::Pop)),
    ("arr.push!", Some(B::Push)),
    ("arr.remove!", Some(B::RemoveAt)),
    ("arr.reverse!", Some(B::Reverse)),
    ("arr.slice", Some(B::ArrSlice)),
    ("arr.sort!", Some(B::Sort)),
    ("arr.to_seq", Some(B::ToSeq)),
    ("assert", None),
    ("bin.append!", Some(B::BinAppend)),
    ("bin.clear!", Some(B::Clear)),
    ("bin.contains?", Some(B::BinContains)),
    ("bin.empty?", Some(B::IsEmpty)),
    ("bin.ends_with?", Some(B::BinEndsWith)),
    ("bin.from_arr", Some(B::BinFromArr)),
    ("bin.from_base64", Some(B::BinFromBase64)),
    ("bin.from_hex", Some(B::BinFromHex)),
    ("bin.from_str", Some(B::ToBin)),
    ("bin.get", Some(B::BinGet)),
    ("bin.len", Some(B::Len)),
    ("bin.new", Some(B::BinNew)),
    ("bin.push!", Some(B::Push)),
    ("bin.slice", Some(B::BinSlice)),
    ("bin.starts_with?", Some(B::BinStartsWith)),
    ("bin.to_arr", Some(B::BinToArr)),
    ("bin.to_base64", Some(B::BinToBase64)),
    ("bin.to_hex", Some(B::ToHex)),
    ("bin.to_seq", Some(B::ToSeq)),
    ("bin.to_str", Some(B::BinToStr)),
    ("char.alphabetic?", Some(B::CharIs(CharKind::Alphabetic))),
    ("char.alphanumeric?", Some(B::CharIs(CharKind::Alphanumeric))),
    ("char.ascii?", Some(B::IsAscii)),
    ("char.between?", Some(B::Between)),
    ("char.digit?", Some(B::CharIs(CharKind::Digit))),
    ("char.lowercase?", Some(B::CharIs(CharKind::Lowercase))),
    ("char.to_lower", Some(B::ToLower)),
    ("char.to_upper", Some(B::ToUpper)),
    ("char.uppercase?", Some(B::CharIs(CharKind::Uppercase))),
    ("char.whitespace?", Some(B::CharIs(CharKind::Whitespace))),
    ("checked", None),
    ("eprint", Some(B::EPrint)),
    ("float.acos", Some(B::Acos)),
    ("float.asin", Some(B::Asin)),
    ("float.atan", Some(B::Atan)),
    ("float.atan2", Some(B::Atan2)),
    ("float.cbrt", Some(B::Cbrt)),
    ("float.ceil", Some(B::Ceil)),
    ("float.copy_sign", Some(B::CopySign)),
    ("float.cos", Some(B::Cos)),
    ("float.cosh", Some(B::Cosh)),
    ("float.exp", Some(B::Exp)),
    ("float.exp2", Some(B::Exp2)),
    ("float.finite?", Some(B::IsFinite)),
    ("float.floor", Some(B::Floor)),
    ("float.fract", Some(B::Fract)),
    ("float.hypot", Some(B::Hypot)),
    ("float.inf?", Some(B::IsInf)),
    ("float.ln", Some(B::Ln)),
    ("float.log", Some(B::Log)),
    ("float.log10", Some(B::Log10)),
    ("float.log2", Some(B::Log2)),
    ("float.nan?", Some(B::IsNan)),
    ("float.round", Some(B::Round)),
    ("float.sin", Some(B::Sin)),
    ("float.sinh", Some(B::Sinh)),
    ("float.sqrt", Some(B::Sqrt)),
    ("float.tan", Some(B::Tan)),
    ("float.tanh", Some(B::Tanh)),
    ("float.to_degrees", Some(B::ToDegrees)),
    ("float.to_radians", Some(B::ToRadians)),
    ("float.trunc", Some(B::Trunc)),
    ("int.checked_add", Some(B::CheckedAdd)),
    ("int.checked_mul", Some(B::CheckedMul)),
    ("int.checked_sub", Some(B::CheckedSub)),
    ("int.to_binary", Some(B::ToBinary)),
    ("int.to_hex", Some(B::ToHex)),
    ("int.wrapping_add", Some(B::WrappingAdd)),
    ("int.wrapping_mul", Some(B::WrappingMul)),
    ("int.wrapping_sub", Some(B::WrappingSub)),
    ("map.clear!", Some(B::Clear)),
    ("map.contains_key?", Some(B::ContainsKey)),
    ("map.empty?", Some(B::IsEmpty)),
    ("map.get", Some(B::MapGet)),
    ("map.keys", Some(B::Keys)),
    ("map.len", Some(B::Len)),
    ("map.remove!", Some(B::RemoveKey)),
    ("map.values", Some(B::Values)),
    ("once.__once_abort", Some(B::OnceAbort)),
    ("once.__once_acquire", Some(B::OnceAcquire)),
    ("once.__once_get", Some(B::OnceGet)),
    ("once.__once_set", Some(B::OnceSet)),
    ("panic", Some(B::Panic)),
    ("panics?", None),
    ("print", Some(B::Print)),
    ("range.__pick", Some(B::Pick)),
    ("range.__pick_from", Some(B::PickFrom)),
    ("range.contains?", Some(B::InRange)),
    ("range.to_seq", Some(B::ToSeq)),
    ("read_line", Some(B::ReadLine)),
    ("secret.append", Some(B::SecretAppend)),
    ("secret.append!", Some(B::SecretAppend)),
    ("secret.empty?", Some(B::IsEmpty)),
    ("secret.len", Some(B::Len)),
    ("secret.new", Some(B::SecretNew)),
    ("secret.prepend", Some(B::SecretPrepend)),
    ("secret.prepend!", Some(B::SecretPrepend)),
    ("secret.reveal", Some(B::Reveal)),
    ("secret.trim", Some(B::Trim)),
    ("str.ascii?", Some(B::IsAscii)),
    ("str.byte_len", Some(B::ByteLen)),
    ("str.contains?", Some(B::StrContains)),
    ("str.empty?", Some(B::IsEmpty)),
    ("str.ends_with?", Some(B::EndsWith)),
    ("str.graphemes", Some(B::Graphemes)),
    ("str.len", Some(B::Len)),
    ("str.matches?", Some(B::RegexIsMatch)),
    ("str.pad_end", Some(B::PadEnd)),
    ("str.pad_start", Some(B::PadStart)),
    ("str.parse", Some(B::Parse(0))),
    ("str.push!", Some(B::Push)),
    ("str.repeat", Some(B::Repeat)),
    ("str.replace", Some(B::Replace)),
    ("str.slice", Some(B::StrSlice)),
    ("str.split", Some(B::Split)),
    ("str.starts_with?", Some(B::StartsWith)),
    ("str.to_bin", Some(B::ToBin)),
    ("str.to_lower", Some(B::ToLower)),
    ("str.to_seq", Some(B::ToSeq)),
    ("str.to_upper", Some(B::ToUpper)),
    ("str.trim", Some(B::Trim)),
    ("task.wait", Some(B::Wait)),
    ("task.wait_for", Some(B::WaitFor)),
    ("task.wait_or_stop", Some(B::WaitOrStop)),
    ("unchecked", None),
    ("uuid.from_bin", Some(B::UuidFromBin)),
    ("uuid.nil?", Some(B::UuidIsNil)),
    ("uuid.parse", Some(B::UuidParse)),
    ("uuid.timestamp", Some(B::UuidTimestamp)),
    ("uuid.to_bin", Some(B::UuidToBin)),
    ("uuid.v4", Some(B::UuidV4)),
    ("uuid.v7", Some(B::UuidV7)),
    ("uuid.version", Some(B::UuidVersion)),
];

pub(super) fn part(name: &str) -> Option<Option<B>> {
    let i = PARTS.binary_search_by_key(&name, |(n, _)| n).ok()?;
    Some(PARTS[i].1)
}

/// Where a `native` function stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Home {
    /// Outside of types.
    File,
    Type(Head),
    /// In a trait of number types, all of which have it then.
    Trait(u32),
}

/// The type or trait around some of them.
#[derive(Default)]
pub(super) struct Within {
    name: String,
    params: Vec<u32>,
    /// Those by their names, and `self`.
    scope: Scope,
}

impl Within {
    pub fn new(name: &str, params: &[u32], scope: &Scope) -> Rc<Within> {
        Rc::new(Within {
            name: name.into(),
            params: params.to_vec(),
            scope: scope.clone(),
        })
    }
}

pub(super) struct Native<'a> {
    file: usize,
    decl: &'a ast::Fn,
    within: Rc<Within>,
    /// Known once something calls it, as a program needs few of them and starts faster this way.
    signature: Option<Rc<Signature<'a>>>,
}

pub(super) struct Signature<'a> {
    decl: &'a ast::Fn,
    sig: Sig,
    builtin: Option<B>,
}

/// A call of one, whose type parameters are known or left to inference.
pub(super) struct NativeCall<'a> {
    pub builtin: B,
    /// Whether it changes its receiver.
    pub changes: bool,
    /// The types of the parameters after `self`.
    pub inputs: Vec<Ty>,
    pub ret: Ty,
    signature: Rc<Signature<'a>>,
}

impl NativeCall<'_> {
    /// As in `Sig`.
    pub fn named(&self) -> &[(String, bool)] {
        &self.signature.sig.named
    }
}

impl<'a> Checker<'a> {
    pub(super) fn add_native(&mut self, home: Home, within: &Rc<Within>, decl: &'a ast::Fn) -> R<()> {
        if !self.in_built_in() {
            let span = decl.native.expect("only called for these");
            return Err(
                Diag::new(span, "only functions that come with the interpreter can be `native`")
                    .help("remove this, and write the code in a `{ .. }` at the end"),
            );
        }
        let new = Native {
            file: self.file,
            decl,
            within: within.clone(),
            signature: None,
        };
        let old = self.natives.insert((home, &decl.name.name), new);
        debug_assert!(old.is_none(), "`{}` is declared twice", decl.name.name);
        Ok(())
    }

    fn signature(&mut self, home: Home, name: &str) -> Option<Rc<Signature<'a>>> {
        if name.starts_with("__") && !self.in_built_in() {
            return None;
        }
        let native = self.natives.get(&(home, name))?;
        if let Some(known) = &native.signature {
            return Some(known.clone());
        }
        let (decl, within) = (native.decl, native.within.clone());
        let around = (std::mem::replace(&mut self.file, native.file), self.unnamed.take());
        let needs = self.type_needs.len();
        let sig = self.sig(decl, &within.params, &within.scope);
        // What it declares holds, so nobody has to check it.
        self.type_needs.truncate(needs);
        (self.file, self.unnamed) = around;
        let full = match within.name.as_str() {
            "" => name.into(),
            type_ => format!("{type_}.{name}"),
        };
        // The test below goes through all of them.
        let new = Rc::new(Signature {
            decl,
            sig: sig.unwrap_or_else(|d| panic!("the signature of `{full}`: {}", d.msg)).0,
            builtin: part(&full).unwrap_or_else(|| panic!("`{full}` has no line in `PARTS`")),
        });
        let native = self
            .natives
            .get_mut(&(home, decl.name.name.as_str()))
            .expect("found above");
        native.signature = Some(new.clone());
        Some(new)
    }

    /// Where the `native` methods of a type can stand.
    fn homes(&self, t: &Ty) -> [Option<Home>; 2] {
        let of = |tid| Some(Home::Trait(tid));
        match t {
            t if self.is_num(t) => [t.head().map(Home::Type), of(NUM)],
            t => [t.head().map(Home::Type), None],
        }
    }

    fn home_of_method(&self, t: &Ty, name: &str) -> Option<Home> {
        if name.starts_with("__") && !self.in_built_in() {
            return None;
        }
        let mut homes = self.homes(t).into_iter().flatten();
        homes.find(|home| {
            let native = self.natives.get(&(*home, name));
            native.is_some_and(|n| n.decl.self_mode.is_some())
        })
    }

    /// Where the name of one is.
    pub(super) fn native_at(&self, home: Home, name: &str) -> Option<u32> {
        Some(self.natives.get(&(home, name))?.decl.name.span.start)
    }

    pub(super) fn note_native_method(&self, t: &Ty, name: &ast::Ident) {
        if let Some(home) = self.home_of_method(t, &name.name) {
            self.note_native(home, &name.name, name.span);
        }
    }

    pub(super) fn has_native_method(&self, t: &Ty, name: &str) -> bool {
        self.home_of_method(t, name).is_some()
    }

    /// Whether `name` is a function of the type, called without a value of it, as in `uuid.v4()`.
    pub(super) fn has_native_type_fn(&self, head: Head, name: &str) -> bool {
        let native = self.natives.get(&(Home::Type(head), name));
        native.is_some_and(|n| n.decl.self_mode.is_none())
    }

    /// A call of the method `name` of a value of type `recv`, if a `native` one has this name.
    pub(super) fn native_method(
        &mut self,
        recv: &Ty,
        name: &str,
        targs: &[TypeExpr],
        span: Span,
    ) -> R<Option<NativeCall<'a>>> {
        let signature = self.home_of_method(recv, name).and_then(|h| self.signature(h, name));
        self.native_call(signature, Some(recv), targs, span)
    }

    /// The same for a function outside of types, or for one of the type.
    pub(super) fn native_fn(&mut self, home: Home, name: &str, span: Span) -> R<Option<NativeCall<'a>>> {
        let signature = self.signature(home, name).filter(|s| !s.sig.has_self);
        self.native_call(signature, None, &[], span)
    }

    fn native_call(
        &mut self,
        signature: Option<Rc<Signature<'a>>>,
        recv: Option<&Ty>,
        targs: &[TypeExpr],
        span: Span,
    ) -> R<Option<NativeCall<'a>>> {
        let Some(signature) = signature else { return Ok(None) };
        let (Some(builtin), sig) = (signature.builtin, &signature.sig) else {
            return Ok(None);
        };
        // A trait of the program may have a method of this name that takes some.
        if !targs.is_empty() && sig.params.len() - sig.unnamed == sig.outer {
            return Ok(None);
        }
        let mut types = Subst::new();
        // The `self` of a trait, which `recv` has.
        let mut self_param = None;
        if let Some(recv) = recv {
            match &sig.inputs[0].1 {
                Ty::Param(p) => {
                    self_param = Some(*p);
                    types.insert(*p, recv.clone());
                }
                // Each of its type arguments is a type parameter, see `declare_extend`.
                own => {
                    for (p, t) in type_args(own).into_iter().zip(type_args(recv)) {
                        if let Ty::Param(p) = p {
                            types.insert(p, t);
                        }
                    }
                }
            }
        }
        for p in &sig.params {
            let t = match types.get(p) {
                Some(t) => t.clone(),
                None => {
                    let t = self.fresh(VarKind::Any, span);
                    types.insert(*p, t.clone());
                    t
                }
            };
            if self_param == Some(*p) {
                continue;
            }
            for b in self.params[*p as usize].bounds.clone() {
                self.need(&t, Need::Bound(b), span);
            }
        }
        self.apply_targs(sig, &types, targs, span)?;
        let builtin = match builtin {
            B::Parse(_) => {
                let to = types[&sig.params[0]].clone();
                B::Parse(self.zero(&to, span))
            }
            B::ArrContains(_) => {
                let item = types[&sig.params[0]].clone();
                B::ArrContains(self.compared(&item, span))
            }
            B::Join => {
                // The items of `[]` can be of any type, so they are texts here.
                let item = types[&sig.params[0]].clone();
                if self.shallow(&item) != Ty::Char && !self.unify(&item, &Ty::Str) {
                    let found = self.show(recv.expect("it is a method"));
                    let msg = format!("`join` needs an `arr` of `str` or `char`, found `{found}`");
                    return err(span, msg);
                }
                B::Join
            }
            b => b,
        };
        let inputs = sig.inputs[sig.has_self as usize..].iter();
        Ok(Some(NativeCall {
            builtin,
            changes: sig.has_self && sig.inputs[0].0.by_ref,
            inputs: inputs.map(|(_, t)| subst(t, &types)).collect(),
            ret: subst(&sig.ret, &types),
            signature,
        }))
    }

    /// Checks the arguments that `match_args` found for the parameters. Those that are left out get the
    /// defaults of the declaration. `takes` is what the function takes by value, for the error.
    pub(super) fn native_args(&mut self, call: &NativeCall<'a>, given: Vec<Option<&'a Arg>>, takes: &str) -> R<Vec<E>> {
        let Signature { decl, sig, .. } = &*call.signature;
        let declared = sig.inputs[sig.has_self as usize..].iter().map(|(_, t)| t);
        let own = &sig.params[sig.outer..];
        let mut out = Vec::new();
        for (((arg, param), ty), declared) in given.into_iter().zip(&decl.params).zip(&call.inputs).zip(declared) {
            let Some(arg) = arg else {
                let default = param.default.as_ref().expect("only these can be left out");
                out.push(self.expr(default, &Want::Ty(ty.clone()))?.0);
                continue;
            };
            if arg.by_ref {
                let name = &decl.name.name;
                return err(arg.expr.span, format!("`{name}` takes its {takes} by value"));
            }
            let any = matches!(declared, Ty::Param(p) if own.contains(p)) && self.unknown(ty);
            if any {
                // Also the type of `return`, which decides no other.
                let (value, found) = self.expr(&arg.expr, &Want::Any)?;
                self.unify(ty, &found);
                out.push(value);
            } else {
                out.push(self.expr(&arg.expr, &Want::Ty(ty.clone()))?.0);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_are_sorted() {
        let wrong = PARTS.windows(2).find(|two| two[0].0 >= two[1].0);
        assert_eq!(wrong.map(|two| two[1].0), None, "this one is not in its place");
    }

    #[test]
    fn both_sides_match() {
        let path = std::env::temp_dir().join(format!("cardinal_natives_{}.card", std::process::id()));
        let uses: String = crate::load::built_in_names()
            .map(|name| format!("use {name}\n"))
            .collect();
        std::fs::write(&path, uses + "fn main() {}\n").unwrap();
        let mut program = crate::load::Program::open(path.to_str().unwrap())
            .ok()
            .expect("it opens");
        let loaded = program.load();
        std::fs::remove_file(&path).unwrap();
        assert!(loaded.is_ok());

        let mut c = Checker::new(&program.files, program.entry.start);
        c.resolve_uses(&program.files).unwrap();
        c.declare(&program.files).unwrap();
        c.file = PRELUDE;
        let declared: Vec<(Home, &str)> = c.natives.keys().copied().collect();
        // It stops if one has no line in `PARTS`, or a type that does not exist.
        for (home, name) in &declared {
            assert!(c.signature(*home, name).is_some());
        }
        let full = |(home, name): &(Home, &str)| match c.natives[&(*home, *name)].within.name.as_str() {
            "" => name.to_string(),
            type_ => format!("{type_}.{name}"),
        };
        let declared: HashSet<String> = declared.iter().map(full).collect();
        let missing = PARTS.iter().find(|(name, _)| !declared.contains(*name));
        assert_eq!(
            missing.map(|(name, _)| name),
            None,
            "no file in `src/stdlib` declares this one"
        );
    }
}

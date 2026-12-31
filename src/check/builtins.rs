//! Types of the built-in functions and methods.

use super::*;
use crate::ir::{Builtin as B, CharKind};
use infer::VarKind;

pub(super) fn is_function(name: &str) -> bool {
    matches!(
        name,
        "print" | "eprint" | "panic" | "assert" | "checked" | "unchecked" | "panics?" | "read_line"
    )
}

/// Built-in functions, `nothing`, `self`, and the variants of `option` and `result`, which are used without
/// their type.
pub(super) fn is_reserved(name: &str) -> bool {
    is_function(name) || matches!(name, "some" | "none" | "ok" | "err" | "nothing" | "self")
}

/// Points out the lowercase form of a built-in name written as in Rust.
pub(super) fn rust_name(d: Diag, name: &str) -> Diag {
    match name {
        "Some" | "None" | "Ok" | "Err" | "Option" | "Result" | "Self" => {
            d.help(format!("write `{}`", name.to_lowercase()))
        }
        "JSON" | "json" => d.help("write `Json`"),
        "JsonValue" => d.help("write `Json.Value`"),
        "Duration" | "duration" => d.help("write `dur`"),
        "Instant" => d.help("write `instant`"),
        "Regex" | "RegExp" => d.help("write `regex`"),
        "Integer" => d.help("write `Int`"),
        "Number" => d.help("write `Num`"),
        "Sortable" | "PartialOrd" | "Comparable" => d.help("write `Ord`"),
        "Codable" | "Serialize" | "Deserialize" => d.help("write `Codec`"),
        "Iterable" | "Iterator" | "IntoIterator" => d.help("write `Iter`"),
        "spawn" => d.help("write `spawn load($id)` or `spawn { .. }`"),
        _ => d,
    }
}

/// What the parameters of a built-in function are called, and whether a call can leave them out, as in
/// `Sig`. Those that it can leave out come last.
pub(super) fn param_names(function: &str) -> Vec<(String, bool)> {
    match function {
        "print" | "eprint" => vec![(String::new(), false), ("newline".into(), true)],
        _ => vec![],
    }
}

/// The same for the parameters of a built-in method.
pub(super) fn method_param_names(method: B) -> Vec<(String, bool)> {
    match method {
        B::Join => vec![
            ("between".into(), false),
            ("prefix".into(), true),
            ("suffix".into(), true),
        ],
        _ => vec![],
    }
}

pub(super) struct Method {
    pub builtin: B,
    /// Whether it changes its receiver.
    pub mutates: bool,
    pub args: Vec<Ty>,
    pub ret: Ty,
    /// What the method needs from a type.
    pub needs: Option<(Ty, Need)>,
}

pub(super) fn option(t: Ty) -> Ty {
    Ty::Adt(OPTION, [t].into())
}

pub(super) fn seq(t: Ty) -> Ty {
    Ty::Adt(SEQ, [t].into())
}

pub(super) fn range(t: Ty) -> Ty {
    Ty::Adt(RANGE, [t].into())
}

pub(super) fn task(t: Ty) -> Ty {
    Ty::Adt(TASK, [t].into())
}

pub(super) fn result(t: Ty, e: Ty) -> Ty {
    Ty::Adt(RESULT, [t, e].into())
}

impl Checker<'_> {
    /// Parameters and return type of a built-in function. `None` takes any type.
    pub(super) fn builtin_fn(&mut self, name: &str, span: Span) -> Option<(B, Vec<Option<Ty>>, Ty)> {
        let (int, wide) = (Ty::Int(IntTy::I64), Ty::Int(IntTy::I128));
        let zoned = Ty::Tuple(vec![wide.clone(), int.clone(), Ty::Str].into());
        Some(match name {
            "print" => (B::Print, vec![None, Some(Ty::Bool)], Ty::Unit),
            "eprint" => (B::EPrint, vec![None, Some(Ty::Bool)], Ty::Unit),
            "panic" => (B::Panic, vec![Some(Ty::Str)], Ty::Never),
            "read_line" => (B::ReadLine, vec![], option(Ty::Str)),
            // Only the built-in modules can call these.
            _ if !self.in_built_in() => return None,
            "__env" => (B::EnvVar, vec![Some(Ty::Str)], option(Ty::Str)),
            "__args" => (B::Args, vec![], Ty::Arr(Ty::Str.into())),
            "__listen" => {
                let inputs = [
                    Ty::Str,
                    Ty::Int(IntTy::U16),
                    Ty::Int(IntTy::U64),
                    wide.clone(),
                    Ty::Bool,
                ];
                (B::HttpListen, inputs.map(Some).into(), result(Ty::Unit, Ty::Str))
            }
            "__next_request" => (B::HttpNext, vec![], option(self.http_struct("Request"))),
            "__respond" => (B::HttpRespond, vec![Some(self.http_struct("Response"))], Ty::Unit),
            "__report" => (B::HttpReport, vec![Some(self.http_struct("Request"))], Ty::Unit),
            "__send" => {
                let answer = result(self.http_struct("Response"), self.http_struct("Error"));
                let headers = Ty::Arr(Ty::Tuple(vec![Ty::Str, Ty::Str].into()).into());
                let secrets = Ty::Arr(Ty::Str.into());
                let request = [self.http_struct("Request"), wide.clone(), Ty::Int(IntTy::U32)];
                let inputs = request.into_iter().chain([
                    Ty::Str,
                    Ty::Tuple(vec![headers, secrets].into()),
                    Ty::Str,
                    Ty::Tuple(vec![Ty::Secret, Ty::Secret, Ty::Str].into()),
                    self.http_struct("Kept"),
                ]);
                (B::HttpSend, inputs.map(Some).collect(), answer)
            }
            "__body" | "__content" | "__joined" => {
                let content = vec![Ty::Str, option(Ty::Bin)];
                match name {
                    "__body" => {
                        let kind = std::iter::once(Ty::Str);
                        (B::HttpBody, vec![None], Ty::Tuple(kind.chain(content).collect()))
                    }
                    "__content" => (B::HttpContent, vec![None], Ty::Tuple(content.into())),
                    _ => {
                        let parts = Ty::Arr(Ty::Tuple(content.into()).into());
                        (B::HttpJoined, vec![Some(parts)], Ty::Bin)
                    }
                }
            }
            "__check_client" => {
                let headers = Ty::Arr(Ty::Tuple(vec![Ty::Str, Ty::Str].into()).into());
                let secrets = Ty::Arr(Ty::Str.into());
                let inputs = [Ty::Str, headers, secrets, Ty::Str];
                (B::HttpCheckClient, inputs.map(Some).into(), option(Ty::Str))
            }
            "__session" => {
                let inputs = [Ty::Int(IntTy::U32), wide, Ty::Bool, Ty::Int(IntTy::U64)];
                (B::HttpSession, inputs.map(Some).into(), self.http_struct("Kept"))
            }
            "__close_connections" => (B::HttpCloseConnections, vec![Some(self.http_struct("Kept"))], Ty::Unit),
            "__cookies" => {
                let cookie = Ty::Tuple(vec![Ty::Str; 4].into());
                let kept = Some(self.http_struct("Kept"));
                (B::HttpCookies, vec![kept], Ty::Arr(cookie.into()))
            }
            "__clear_cookies" => (B::HttpClearCookies, vec![Some(self.http_struct("Kept"))], Ty::Unit),
            "__check_proxy" => (B::HttpCheckProxy, vec![Some(Ty::Str)], option(Ty::Str)),
            "__done" => (B::HttpDone, vec![], Ty::Unit),
            "__unlock" => (B::HttpUnlock, vec![None], Ty::Unit),
            "__query" => (B::HttpQuery, vec![Some(Ty::Str); 2], Ty::Arr(Ty::Str.into())),
            "__parse_uri" => {
                let port = option(Ty::Int(IntTy::U16));
                let parts = vec![
                    option(Ty::Str),
                    option(Ty::Str),
                    port,
                    Ty::Str,
                    Ty::Str,
                    option(Ty::Str),
                ];
                (
                    B::UriParse,
                    vec![Some(Ty::Str)],
                    result(Ty::Tuple(parts.into()), Ty::Str),
                )
            }
            "__uri_part" => (B::UriPart, vec![Some(Ty::Str); 2], result(Ty::Str, Ty::Str)),
            "__uri_query" => {
                let inputs = [Ty::Str, Ty::Str, Ty::Str, Ty::Bool];
                (B::UriQuery, inputs.map(Some).into(), Ty::Str)
            }
            "__unquoted" => (B::Unquoted, vec![Some(Ty::Str)], Ty::Str),
            "__seeded" => {
                let state = Ty::Arr(Ty::Int(IntTy::U64).into());
                (B::Seeded, vec![Some(Ty::Int(IntTy::U64))], state)
            }
            "__token" => (B::Token, vec![Some(Ty::Int(IntTy::U64))], Ty::Str),
            "__sha256" => (B::Sha256, vec![Some(Ty::Bin)], Ty::Bin),
            "__sha512" => (B::Sha512, vec![Some(Ty::Bin)], Ty::Bin),
            "__crc32" => (B::Crc32, vec![Some(Ty::Bin)], Ty::Int(IntTy::U32)),
            "__xxh3" => {
                let seed = Some(Ty::Int(IntTy::U64));
                (B::Xxh3, vec![Some(Ty::Bin), seed], Ty::Int(IntTy::U64))
            }
            "__xxh3_128" => (B::Xxh3Wide, vec![Some(Ty::Bin)], Ty::Int(IntTy::U128)),
            "__hmac_sha256" => (B::HmacSha256, vec![Some(Ty::Bin); 2], Ty::Bin),
            "__verify_hmac_sha256" => (B::VerifyHmacSha256, vec![Some(Ty::Bin); 3], Ty::Bool),
            "__now" => (B::Now, vec![], Ty::Int(IntTy::I128)),
            "__sleep" => (B::Sleep, vec![Some(wide)], Ty::Unit),
            "__stop_requested" => (B::StopRequested, vec![Some(wide)], Ty::Bool),
            "__next_signal" => {
                let signal = Ty::Adt(self.adt_names["proc.Signal"], [].into());
                let inputs = [Ty::Arr(signal.clone().into()), wide];
                (B::NextSignal, inputs.map(Some).into(), option(signal))
            }
            "__clock" => (B::Clock, vec![], Ty::Int(IntTy::I64)),
            "__parse_instant" => (B::ParseInstant, vec![Some(Ty::Str)], result(wide, Ty::Str)),
            "__parse_date" => (B::ParseDate, vec![Some(Ty::Str)], result(int, Ty::Str)),
            "__parse_local" => (B::ParseLocal, vec![Some(Ty::Str)], result(wide, Ty::Str)),
            "__parse_zoned" => (B::ParseZoned, vec![Some(Ty::Str)], result(zoned, Ty::Str)),
            "__date" => (
                B::DateParts,
                vec![Some(int.clone())],
                Ty::Tuple(vec![int.clone(), int.clone(), int].into()),
            ),
            "__day" => (B::DayOf, vec![Some(int.clone()); 3], result(int, Ty::Str)),
            "__time" => (B::TimeOfDay, vec![Some(int.clone()); 4], result(int, Ty::Str)),
            "__add_months" => (B::AddMonths, vec![Some(int.clone()); 2], int),
            "__zone" => (B::FindZone, vec![Some(Ty::Str)], result(Ty::Str, Ty::Str)),
            "__local_zone" => (B::LocalZone, vec![], Ty::Str),
            "__zoned" => (B::ZonedAt, vec![Some(Ty::Str), Some(wide)], result(zoned, Ty::Str)),
            "__shown" => (B::ZonedShown, vec![Some(Ty::Str), Some(wide)], result(zoned, Ty::Str)),
            "__dur_nanos" => (B::DurNanos, vec![Some(Ty::Dur)], wide),
            "__dur_from_nanos" => (B::DurFromNanos, vec![Some(wide)], Ty::Dur),
            "__dur_parse" => (B::DurParse, vec![Some(Ty::Str)], result(Ty::Dur, Ty::Str)),
            "__instant_nanos" => (B::InstantNanos, vec![Some(Ty::Instant)], wide),
            "__instant_from_nanos" => (B::InstantFromNanos, vec![Some(wide)], Ty::Instant),
            "__regex_new" => (
                B::RegexNew,
                vec![
                    Some(Ty::Str),
                    Some(Ty::Bool),
                    Some(Ty::Bool),
                    Some(Ty::Bool),
                    Some(Ty::Bool),
                ],
                result(Ty::Regex, Ty::Str),
            ),
            "__regex_escape" => (B::RegexEscape, vec![Some(Ty::Str)], Ty::Str),
            "__regex_pattern" => (B::RegexPattern, vec![Some(Ty::Regex)], Ty::Str),
            "__regex_is_match" => (B::RegexIsMatch, vec![Some(Ty::Regex), Some(Ty::Str)], Ty::Bool),
            "__regex_is_full_match" => (B::RegexIsFullMatch, vec![Some(Ty::Regex), Some(Ty::Str)], Ty::Bool),
            "__regex_find" => (
                B::RegexFind,
                vec![Some(Ty::Regex), Some(Ty::Str)],
                option(Ty::Adt(REGEX_MATCH, [].into())),
            ),
            "__regex_find_all" => (
                B::RegexFindAll,
                vec![Some(Ty::Regex), Some(Ty::Str)],
                Ty::Arr(Ty::Adt(REGEX_MATCH, [].into()).into()),
            ),
            "__regex_split" => (
                B::RegexSplit,
                vec![Some(Ty::Regex), Some(Ty::Str)],
                Ty::Arr(Ty::Str.into()),
            ),
            "__regex_replace_all" => (
                B::RegexReplaceAll,
                vec![Some(Ty::Regex), Some(Ty::Str), Some(Ty::Str)],
                Ty::Str,
            ),
            "__regex_replace_first" => (
                B::RegexReplaceFirst,
                vec![Some(Ty::Regex), Some(Ty::Str), Some(Ty::Str)],
                Ty::Str,
            ),
            "__once_new" => (
                B::OnceNew,
                vec![],
                Ty::Adt(ONCE, [self.fresh(VarKind::Any, span)].into()),
            ),
            _ => return None,
        })
    }

    /// A function of a built-in type, such as `uuid.v4`, with what it takes and gives.
    pub(super) fn type_fn(&self, type_: &ast::Ident, name: &ast::Ident) -> R<Option<(B, Vec<Ty>, Ty)>> {
        match (type_.name.as_str(), name.name.as_str()) {
            ("uuid", "v4") => Ok(Some((B::UuidV4, vec![], Ty::Uuid))),
            ("uuid", "v7") => Ok(Some((B::UuidV7, vec![], Ty::Uuid))),
            ("uuid", "parse") => Ok(Some((B::UuidParse, vec![Ty::Str], result(Ty::Uuid, Ty::Str)))),
            ("uuid", "from_bin") => Ok(Some((B::UuidFromBin, vec![Ty::Bin], result(Ty::Uuid, Ty::Str)))),
            ("uuid", "from_u128") => Ok(Some((B::UuidFromU128, vec![Ty::Int(IntTy::U128)], Ty::Uuid))),
            ("uuid", _) => Err(Diag::new(name.span, format!("`uuid` has no function `{}`", name.name)).help(
                "make one with `uuid.v4()`, `uuid.v7()`, `uuid.parse(..)`, `uuid.from_bin(..)` or `uuid.from_u128(..)`",
            )),
            ("bin", "new") => Ok(Some((B::BinNew, vec![], Ty::Bin))),
            ("bin", "from_arr") => Ok(Some((
                B::BinFromArr,
                vec![Ty::Arr(Ty::Int(IntTy::U8).into())],
                Ty::Bin,
            ))),
            ("bin", "from_str") => Ok(Some((B::ToBin, vec![Ty::Str], Ty::Bin))),
            ("bin", "from_hex") => Ok(Some((B::BinFromHex, vec![Ty::Str], result(Ty::Bin, Ty::Str)))),
            ("bin", "from_base64") => Ok(Some((B::BinFromBase64, vec![Ty::Str], result(Ty::Bin, Ty::Str)))),
            ("bin", _) => Err(Diag::new(name.span, format!("`bin` has no function `{}`", name.name)).help(
                "make one with `b\"..\"`, `bin.new()`, `bin.from_arr(..)`, `bin.from_str(..)`, `bin.from_hex(..)` or `bin.from_base64(..)`",
            )),
            ("dur", _) => Err(Diag::new(name.span, format!("`dur` has no function `{}`", name.name))
                .help("make one with `5s`, `dur.from_secs($n)` or `dur.parse($text)`")),
            ("instant", _) => Err(Diag::new(name.span, format!("`instant` has no function `{}`", name.name))
                .help("make one with `#2026-12-27T12:00:00Z#`, `instant.now()` or `instant.parse($text)`")),
            ("secret", "new") => Ok(Some((B::SecretNew, vec![Ty::Str], Ty::Secret))),
            ("secret", _) => Err(
                Diag::new(name.span, format!("`secret` has no function `{}`", name.name))
                    .help("make one with `secret.new($text)`"),
            ),
            ("regex", _) => Err(
                Diag::new(name.span, format!("`regex` has no function `{}`", name.name))
                    .help("make one with `/pattern/` or `regex.new($pattern)`"),
            ),
            _ => Ok(None),
        }
    }

    pub(super) fn builtin_method(&mut self, recv: &Ty, name: &str, targs: &[Ty], span: Span) -> R<Option<Method>> {
        let int = |c: &mut Self| {
            let t = c.fresh(VarKind::Int, span);
            c.need(&t, Need::Int, span);
            t
        };
        let get = |builtin, args, ret| Method {
            builtin,
            mutates: false,
            args,
            ret,
            needs: None,
        };
        let change = |builtin, args, ret| Method {
            builtin,
            mutates: true,
            args,
            ret,
            needs: None,
        };
        let u64_ = Ty::Int(IntTy::U64);
        if name != "parse" && !targs.is_empty() {
            return Ok(None);
        }
        let m = match (recv, name) {
            (Ty::Str | Ty::Bin | Ty::Secret | Ty::Arr(_) | Ty::Map(..), "len") => get(B::Len, vec![], u64_),
            (Ty::Str | Ty::Bin | Ty::Secret | Ty::Arr(_) | Ty::Map(..), "empty?") => get(B::IsEmpty, vec![], Ty::Bool),

            (Ty::Str, "byte_len") => get(B::ByteLen, vec![], u64_),
            (Ty::Str | Ty::Char, "ascii?") => get(B::IsAscii, vec![], Ty::Bool),
            (Ty::Str, "to_bin") => get(B::ToBin, vec![], Ty::Bin),
            (Ty::Str, "graphemes") => get(B::Graphemes, vec![], seq(Ty::Str)),
            (Ty::Str, "push!") => change(B::Push, vec![Ty::Char], Ty::Unit),
            (Ty::Str, "contains?") => get(B::StrContains, vec![Ty::Str], Ty::Bool),
            (Ty::Str, "matches?") => get(B::RegexIsMatch, vec![Ty::Regex], Ty::Bool),
            (Ty::Str, "starts_with?") => get(B::StartsWith, vec![Ty::Str], Ty::Bool),
            (Ty::Str, "ends_with?") => get(B::EndsWith, vec![Ty::Str], Ty::Bool),
            (Ty::Str, "to_upper") => get(B::ToUpper, vec![], Ty::Str),
            (Ty::Str, "to_lower") => get(B::ToLower, vec![], Ty::Str),
            (Ty::Str, "to_seq") => get(B::ToSeq, vec![], seq(Ty::Char)),
            (Ty::Str, "trim") => get(B::Trim, vec![], Ty::Str),
            (Ty::Str, "split") => get(B::Split, vec![Ty::Str], Ty::Arr(Ty::Str.into())),
            (Ty::Str, "replace") => get(B::Replace, vec![Ty::Str, Ty::Str], Ty::Str),
            (Ty::Str, "slice") => get(B::StrSlice, vec![int(self), int(self)], Ty::Str),
            (Ty::Str, "parse") => {
                let t = match targs {
                    [] => self.fresh(VarKind::Any, span),
                    [t] => t.clone(),
                    _ => return err(span, "`parse` takes one type argument"),
                };
                self.need(&t, Need::Parse, span);
                let zero = self.zero(&t, span);
                get(B::Parse(zero), vec![], result(t, Ty::Str))
            }

            (Ty::Bin, "get") => get(B::BinGet, vec![int(self)], option(Ty::Int(IntTy::U8))),
            (Ty::Bin, "slice") => get(B::BinSlice, vec![int(self), int(self)], Ty::Bin),
            (Ty::Bin, "contains?") => get(B::BinContains, vec![Ty::Bin], Ty::Bool),
            (Ty::Bin, "starts_with?") => get(B::BinStartsWith, vec![Ty::Bin], Ty::Bool),
            (Ty::Bin, "ends_with?") => get(B::BinEndsWith, vec![Ty::Bin], Ty::Bool),
            (Ty::Bin, "to_str") => get(B::BinToStr, vec![], result(Ty::Str, Ty::Str)),
            (Ty::Bin, "to_arr") => get(B::BinToArr, vec![], Ty::Arr(Ty::Int(IntTy::U8).into())),
            (Ty::Bin, "to_seq") => get(B::ToSeq, vec![], seq(Ty::Int(IntTy::U8))),
            (Ty::Bin, "to_hex") => get(B::ToHex, vec![], Ty::Str),
            (Ty::Bin, "to_base64") => get(B::BinToBase64, vec![], Ty::Str),
            (Ty::Bin, "push!") => change(B::Push, vec![Ty::Int(IntTy::U8)], Ty::Unit),
            (Ty::Bin, "append!") => change(B::BinAppend, vec![Ty::Bin], Ty::Unit),
            (Ty::Bin, "clear!") => change(B::Clear, vec![], Ty::Unit),

            (Ty::Uuid, "nil?") => get(B::UuidIsNil, vec![], Ty::Bool),
            (Ty::Uuid, "to_bin") => get(B::UuidToBin, vec![], Ty::Bin),
            (Ty::Uuid, "to_u128") => get(B::UuidToU128, vec![], Ty::Int(IntTy::U128)),
            (Ty::Uuid, "version") => get(B::UuidVersion, vec![], option(Ty::Int(IntTy::U8))),
            (Ty::Uuid, "timestamp") => get(B::UuidTimestamp, vec![], option(Ty::Instant)),

            (Ty::Secret, "reveal") => get(B::Reveal, vec![], Ty::Str),
            (Ty::Secret, "trim") => get(B::Trim, vec![], Ty::Secret),
            (Ty::Secret, "prepend") => get(B::SecretPrepend, vec![Ty::Str], Ty::Secret),
            (Ty::Secret, "append") => get(B::SecretAppend, vec![Ty::Str], Ty::Secret),
            (Ty::Secret, "prepend!") => change(B::SecretPrepend, vec![Ty::Str], Ty::Unit),
            (Ty::Secret, "append!") => change(B::SecretAppend, vec![Ty::Str], Ty::Unit),

            (Ty::Char, "to_upper") => get(B::ToUpper, vec![], Ty::Char),
            (Ty::Char, "between?") => get(B::Between, vec![range(Ty::Char)], Ty::Bool),
            (Ty::Char, "to_lower") => get(B::ToLower, vec![], Ty::Char),
            (Ty::Char, _) => {
                let kind = match name {
                    "alphabetic?" => CharKind::Alphabetic,
                    "alphanumeric?" => CharKind::Alphanumeric,
                    "digit?" => CharKind::Digit,
                    "whitespace?" => CharKind::Whitespace,
                    "uppercase?" => CharKind::Uppercase,
                    "lowercase?" => CharKind::Lowercase,
                    _ => return Ok(None),
                };
                get(B::CharIs(kind), vec![], Ty::Bool)
            }

            (Ty::Arr(e), _) => {
                let elem = (**e).clone();
                match name {
                    "get" => get(B::ArrGet, vec![int(self)], option(elem)),
                    "contains?" => {
                        let needs = Some((elem.clone(), Need::Bound(EQUAL)));
                        let place = self.compared(&elem, span);
                        Method {
                            needs,
                            ..get(B::ArrContains(place), vec![elem], Ty::Bool)
                        }
                    }
                    "to_seq" => get(B::ToSeq, vec![], seq(elem)),
                    "slice" => get(B::ArrSlice, vec![int(self), int(self)], recv.clone()),
                    "join" => {
                        if self.shallow(&elem) != Ty::Char && !self.unify(&elem, &Ty::Str) {
                            let found = self.show(recv);
                            return err(
                                span,
                                format!("`join` needs an `arr` of `str` or `char`, found `{found}`"),
                            );
                        }
                        get(B::Join, vec![Ty::Str; 3], Ty::Str)
                    }
                    "push!" => change(B::Push, vec![elem], Ty::Unit),
                    "pop!" => change(B::Pop, vec![], option(elem)),
                    "insert!" => change(B::Insert, vec![int(self), elem], Ty::Unit),
                    "remove!" => change(B::RemoveAt, vec![int(self)], elem),
                    "clear!" => change(B::Clear, vec![], Ty::Unit),
                    "reverse!" => change(B::Reverse, vec![], Ty::Unit),
                    // Only for `sort_by!` in the prelude.
                    "__sort_by_keys!" if self.in_built_in() => {
                        let k = self.fresh(VarKind::Any, span);
                        let needs = Some((k.clone(), Need::Bound(ORDERED)));
                        Method {
                            needs,
                            ..change(B::SortByKeys, vec![Ty::Arr(k.into())], Ty::Unit)
                        }
                    }
                    // Only for the module `rand`. The first is for the state of a generator.
                    "__pick!" if self.in_built_in() => {
                        let t = self.fresh(VarKind::Any, span);
                        change(B::PickBy, vec![range(t.clone())], t)
                    }
                    "__shuffle!" if self.in_built_in() => change(B::Shuffle, vec![], Ty::Unit),
                    "__shuffle_by!" if self.in_built_in() => {
                        let state = Ty::Arr(u64_.into());
                        change(B::ShuffleBy, vec![state.clone()], state)
                    }
                    "sort!" => {
                        let needs = Some((elem, Need::Bound(ORDERED)));
                        Method {
                            needs,
                            ..change(B::Sort, vec![], Ty::Unit)
                        }
                    }
                    _ => return Ok(None),
                }
            }

            (Ty::Map(k, v), _) => {
                let (k, v) = ((**k).clone(), (**v).clone());
                match name {
                    "get" => get(B::MapGet, vec![k], option(v)),
                    "contains_key?" => get(B::ContainsKey, vec![k], Ty::Bool),
                    "keys" => get(B::Keys, vec![], Ty::Arr(k.into())),
                    "values" => get(B::Values, vec![], Ty::Arr(v.into())),
                    "remove!" => change(B::RemoveKey, vec![k], option(v)),
                    "clear!" => change(B::Clear, vec![], Ty::Unit),
                    _ => return Ok(None),
                }
            }

            (Ty::Adt(RANGE, t), "contains?") => get(B::InRange, t.to_vec(), Ty::Bool),
            (Ty::Adt(RANGE, t), "__pick") if self.in_built_in() => get(B::Pick, vec![], t[0].clone()),
            (Ty::Adt(RANGE, t), "__pick_from") if self.in_built_in() => {
                get(B::PickFrom, vec![Ty::Arr(u64_.into())], option(t[0].clone()))
            }
            (Ty::Adt(RANGE, t), "to_seq") => {
                let needs = Some((t[0].clone(), Need::Count));
                Method {
                    needs,
                    ..get(B::ToSeq, vec![], seq(t[0].clone()))
                }
            }

            (Ty::Adt(TASK, t), "wait") => get(B::Wait, vec![], t[0].clone()),
            (Ty::Adt(TASK, t), "wait_for") => get(B::WaitFor, vec![Ty::Dur], option(t[0].clone())),
            (Ty::Adt(TASK, t), "wait_or_stop") => get(B::WaitOrStop, vec![], option(t[0].clone())),
            (Ty::Adt(ONCE, t), "__once_get") if self.in_built_in() => get(B::OnceGet, vec![], option(t[0].clone())),
            (Ty::Adt(ONCE, t), "__once_acquire") if self.in_built_in() => {
                get(B::OnceAcquire, vec![], option(t[0].clone()))
            }
            (Ty::Adt(ONCE, t), "__once_set") if self.in_built_in() => get(B::OnceSet, vec![t[0].clone()], Ty::Unit),
            (Ty::Adt(ONCE, _), "__once_abort") if self.in_built_in() => get(B::OnceAbort, vec![], Ty::Unit),

            (t, "between?") if self.is_num(t) => get(B::Between, vec![range(recv.clone())], Ty::Bool),
            (t, "min") if self.is_num(t) => get(B::Min, vec![recv.clone()], recv.clone()),
            (t, "max") if self.is_num(t) => get(B::Max, vec![recv.clone()], recv.clone()),
            (t, "clamp") if self.is_num(t) => get(B::Clamp, vec![recv.clone(), recv.clone()], recv.clone()),
            (t, "zero?") if self.is_num(t) => get(B::IsZero, vec![], Ty::Bool),
            (t, "positive?") if self.is_num(t) => get(B::IsPositive, vec![], Ty::Bool),
            (t, "negative?") if self.is_num(t) => get(B::IsNegative, vec![], Ty::Bool),
            (Ty::Int(i), "abs") if i.signed() => get(B::Abs, vec![], recv.clone()),
            (Ty::Int(i), "signum") if i.signed() => get(B::Signum, vec![], recv.clone()),
            (t, "pow") if self.is_int(t) => get(B::Pow, vec![Ty::Int(IntTy::U32)], recv.clone()),
            (t, "wrapping_add") if self.is_int(t) => get(B::WrappingAdd, vec![recv.clone()], recv.clone()),
            (t, "wrapping_sub") if self.is_int(t) => get(B::WrappingSub, vec![recv.clone()], recv.clone()),
            (t, "wrapping_mul") if self.is_int(t) => get(B::WrappingMul, vec![recv.clone()], recv.clone()),
            (t, "checked_add") if self.is_int(t) => get(B::CheckedAdd, vec![recv.clone()], option(recv.clone())),
            (t, "checked_sub") if self.is_int(t) => get(B::CheckedSub, vec![recv.clone()], option(recv.clone())),
            (t, "checked_mul") if self.is_int(t) => get(B::CheckedMul, vec![recv.clone()], option(recv.clone())),
            (t, "to_hex") if self.is_int(t) => get(B::ToHex, vec![], Ty::Str),
            (t, "to_binary") if self.is_int(t) => get(B::ToBinary, vec![], Ty::Str),
            (t, "abs") if self.is_float(t) => get(B::Abs, vec![], recv.clone()),
            (t, "signum") if self.is_float(t) => get(B::Signum, vec![], recv.clone()),
            (t, "pow") if self.is_float(t) => get(B::Pow, vec![recv.clone()], recv.clone()),
            (t, "sqrt") if self.is_float(t) => get(B::Sqrt, vec![], recv.clone()),
            (t, "cbrt") if self.is_float(t) => get(B::Cbrt, vec![], recv.clone()),
            (t, "floor") if self.is_float(t) => get(B::Floor, vec![], recv.clone()),
            (t, "ceil") if self.is_float(t) => get(B::Ceil, vec![], recv.clone()),
            (t, "round") if self.is_float(t) => get(B::Round, vec![], recv.clone()),
            (t, "trunc") if self.is_float(t) => get(B::Trunc, vec![], recv.clone()),
            (t, "fract") if self.is_float(t) => get(B::Fract, vec![], recv.clone()),
            (t, "nan?") if self.is_float(t) => get(B::IsNan, vec![], Ty::Bool),
            (t, "inf?") if self.is_float(t) => get(B::IsInf, vec![], Ty::Bool),
            (t, "finite?") if self.is_float(t) => get(B::IsFinite, vec![], Ty::Bool),
            (t, "exp") if self.is_float(t) => get(B::Exp, vec![], recv.clone()),
            (t, "exp2") if self.is_float(t) => get(B::Exp2, vec![], recv.clone()),
            (t, "ln") if self.is_float(t) => get(B::Ln, vec![], recv.clone()),
            (t, "log") if self.is_float(t) => get(B::Log, vec![recv.clone()], recv.clone()),
            (t, "log2") if self.is_float(t) => get(B::Log2, vec![], recv.clone()),
            (t, "log10") if self.is_float(t) => get(B::Log10, vec![], recv.clone()),
            (t, "sin") if self.is_float(t) => get(B::Sin, vec![], recv.clone()),
            (t, "cos") if self.is_float(t) => get(B::Cos, vec![], recv.clone()),
            (t, "tan") if self.is_float(t) => get(B::Tan, vec![], recv.clone()),
            (t, "asin") if self.is_float(t) => get(B::Asin, vec![], recv.clone()),
            (t, "acos") if self.is_float(t) => get(B::Acos, vec![], recv.clone()),
            (t, "atan") if self.is_float(t) => get(B::Atan, vec![], recv.clone()),
            (t, "atan2") if self.is_float(t) => get(B::Atan2, vec![recv.clone()], recv.clone()),
            (t, "sinh") if self.is_float(t) => get(B::Sinh, vec![], recv.clone()),
            (t, "cosh") if self.is_float(t) => get(B::Cosh, vec![], recv.clone()),
            (t, "tanh") if self.is_float(t) => get(B::Tanh, vec![], recv.clone()),
            (t, "hypot") if self.is_float(t) => get(B::Hypot, vec![recv.clone()], recv.clone()),
            (t, "to_radians") if self.is_float(t) => get(B::ToRadians, vec![], recv.clone()),
            (t, "to_degrees") if self.is_float(t) => get(B::ToDegrees, vec![], recv.clone()),
            _ => return Ok(None),
        };
        Ok(Some(m))
    }
}

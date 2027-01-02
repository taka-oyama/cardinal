//! Functions that answer requests, marked by attributes such as `#[Route.get("/users/{id}")]`.
//!
//! What a parameter gets depends on its type and its name: a reference is the state that the
//! program gives to `http.serve_with`, and so is a value of the same type, a `Request` is the request, a name from the path is that
//! part of it, a type that can be written as text comes from what follows the `?`, and any other
//! `Codec` type is the body. All of this is known before the program runs, so the three functions
//! in `std/http.card` that call them are written here, as `ir`.

use super::codable::TEXT_TYPES;
use super::*;
use crate::http::{From, Http, Param, Route, Segment, Shown};
use crate::ir::{Builtin as B, Expr as E, Pat, Place};

/// What the checker knows of the module `http`.
#[derive(Default)]
pub(super) struct Routes<'a> {
    all: Vec<Found>,
    /// The attributes that say so, with the function and the file they are in.
    marked: Vec<(usize, &'a ast::Fn, Attribute)>,
    /// What the functions take as the state, and the first one that does.
    state: Option<(Ty, String)>,
    /// Whether an attribute of a function has an error.
    broken: bool,
}

struct Found {
    route: Route,
    /// The function and where its name is.
    fid: u32,
    at: Span,
}

/// Where the function that calls those with a route has the state from.
#[derive(Clone, Copy, PartialEq)]
enum Lends {
    /// There is none.
    Nothing,
    /// From its own caller, for `http.handle_with`.
    Given,
    /// From what `http.serve_with` shares, once nobody else uses it in another way.
    Shared,
}

/// The variants of `http.Route`, in their order.
const METHODS: [&str; 6] = ["GET", "QUERY", "POST", "PUT", "PATCH", "DELETE"];

fn load(slot: u32) -> E {
    E::Load(Place { slot, steps: vec![] })
}

impl<'a> Checker<'a> {
    /// The id of a type in the built-in module `http`, if the program uses that.
    pub(super) fn http_type(&self, name: &str) -> Option<u32> {
        let id = *self.adt_names.get(&format!("http.{name}"))?;
        self.is_built_in(&self.adts[id as usize].module).then_some(id)
    }

    /// The trait `http.Body`.
    pub(super) fn body_trait(&self) -> Option<u32> {
        let id = *self.trait_names.get("http.Body")?;
        self.is_built_in(&self.traits[id as usize].module).then_some(id)
    }

    fn is_http(&self, t: &Ty, name: &str) -> bool {
        matches!(t, Ty::Adt(id, _) if self.http_type(name) == Some(*id))
    }

    /// Remembers the routes among the attributes of a function outside of types. `broken` tells whether some of
    /// these have an error.
    pub(super) fn note_routes(&mut self, f: &'a ast::Fn, attributes: &[Attribute], broken: bool) {
        if attributes.is_empty() && !broken {
            return;
        }
        let route = self.http_type("Route");
        let routes = attributes.iter().filter(|a| Some(a.adt) == route);
        self.routes.marked.extend(routes.map(|a| (self.file, f, *a)));
        self.routes.broken |= broken;
    }

    /// Whether a function answers requests.
    pub(super) fn has_route(&self, f: &ast::Fn) -> bool {
        self.routes.all.iter().any(|r| r.at == f.name.span)
    }

    /// Checks all functions with a route.
    pub(super) fn check_routes(&mut self) {
        let errors = self.diags.len();
        let marked = take(&mut self.routes.marked);
        // Only a reference is always the state, and tells which values are.
        for (file, f, _) in &marked {
            self.file = *file;
            let sig = &self.fns[self.fn_names[&self.own(&f.name.name)] as usize];
            if let Some((_, t)) = sig.inputs.iter().find(|(mode, _)| mode.by_ref)
                && self.routes.state.is_none()
            {
                self.routes.state = Some((t.clone(), sig.name.clone()));
            }
        }
        for (file, f, a) in marked {
            self.file = file;
            if let Err(d) = self.check_route(f, &a) {
                self.diags.push(d);
            }
        }
        self.routes.broken |= self.diags.len() > errors;
        // `/users/me` goes before `/users/{id}`, wherever it is written.
        let is_param = |s: &Segment| matches!(s, Segment::Param);
        self.routes
            .all
            .sort_by_key(|f| f.route.path.iter().map(is_param).collect::<Vec<_>>());
    }

    fn check_route(&mut self, f: &'a ast::Fn, a: &Attribute) -> R<()> {
        let Some((variant, path)) = self.known_variant(a) else {
            return Err(Diag::new(a.span(), "this has to be known before the program runs")
                .help("write it out, as in `Route.get(\"/users\")`, or use a constant that does"));
        };
        let method = METHODS[variant as usize];
        let (path, names) = parse_path(&path).map_err(|(msg, help)| Diag::new(a.span(), msg).help(help))?;
        let same = |r: &Route| r.method == method && r.path == path;
        if let Some(other) = self.routes.all.iter().find(|r| same(&r.route)) {
            let name = &self.fns[other.fid as usize].name;
            return err(a.span(), format!("`{name}` answers these requests already"));
        }

        let fid = self.fn_names[&self.own(&f.name.name)];
        let sig = self.fns[fid as usize].clone();
        if let Some(g) = f.generics.first() {
            return err(g.name.span, "a function with a route cannot have type parameters");
        }
        let unnamed = |t: &Ty| infer::a_param(t).is_some();
        if let Some((p, _)) = f.params.iter().zip(&sig.inputs).find(|(_, (_, t))| unnamed(t)) {
            return Err(
                Diag::new(p.ty.span, "a function with a route needs to know the type of this")
                    .help("write a type such as `int`, not a trait"),
            );
        }
        let mut params = Vec::new();
        for (p, (mode, t)) in f.params.iter().zip(&sig.inputs) {
            params.push(self.route_param(p, *mode, t, (method, &names), &sig.name)?);
        }
        for name in &names {
            if !params
                .iter()
                .any(|p| p.name == *name && matches!(p.from, From::Path(..)))
            {
                return Err(
                    Diag::new(a.span(), format!("`{}` has no parameter for `{{{name}}}`", sig.name))
                        .help(format!("add one, as in `${name}: str`")),
                );
            }
        }
        let mut states = f
            .params
            .iter()
            .zip(&params)
            .filter(|(_, p)| matches!(p.from, From::State));
        if let (Some((first, _)), Some((second, _))) = (states.next(), states.next()) {
            let msg = format!(
                "`{}` would be the state as well as `{}`",
                second.name.name, first.name.name
            );
            return Err(Diag::new(second.name.span, msg).help("a route can take the state only once"));
        }
        let bodies = f.params.iter().zip(&params);
        let mut bodies = bodies.filter(|(_, p)| matches!(p.from, From::Body(_)));
        if let (Some((first, _)), Some((second, _))) = (bodies.next(), bodies.next()) {
            let msg = format!(
                "`{}` would be the body as well as `{}`",
                second.name.name, first.name.name
            );
            return Err(Diag::new(second.name.span, msg).help("put both into one struct"));
        }
        let at = f.ret.as_ref().map_or(f.name.span, |t| t.span);
        self.check_answer(&sig.ret, at)?;
        self.routes.all.push(Found {
            route: Route {
                method: method.into(),
                path,
                params,
            },
            fid,
            at: f.name.span,
        });
        Ok(())
    }

    /// What a parameter gets.
    fn route_param(
        &mut self,
        p: &ast::Param,
        mode: Mode,
        t: &Ty,
        (method, names): (&str, &[String]),
        function: &str,
    ) -> R<Param> {
        let (name, span) = (&p.name.name, p.name.span);
        let param = |from| Param {
            name: name.clone(),
            optional: p.default.is_some(),
            from,
        };
        let is_state = match &self.routes.state {
            Some((state, _)) => state == t && !self.is_text(t),
            // Without a reference in any route, it is a type that a request cannot give.
            None => {
                let own = matches!(t, Ty::Adt(id, _) if !self.is_built_in(&self.adts[*id as usize].module));
                own && !self.supports(t, Bound::Trait(CODEC))
            }
        };
        if mode.by_ref || is_state {
            match &self.routes.state {
                Some((state, other)) if state != t => {
                    let msg = format!(
                        "`{function}` takes `{}` as the state, but `{other}` takes `{}`",
                        self.show(t),
                        self.show(state)
                    );
                    return Err(
                        Diag::new(p.ty.span, msg).help("all routes share one state, so put both into one struct")
                    );
                }
                Some(_) => {}
                None => self.routes.state = Some((t.clone(), function.into())),
            }
            if let Some(d) = &p.default {
                return err(d.span, "this is the state, so it is never left out");
            }
            return Ok(param(From::State));
        }
        if self.is_http(t, "Request") {
            return Ok(param(From::Request));
        }
        if name.is_empty() {
            return err(span, "a parameter of a route needs a name, which says what it gets");
        }
        if let Some(i) = names.iter().position(|n| n == name) {
            if !self.is_text(t) {
                let msg = format!("a part of the path cannot be a `{}`", self.show(t));
                return Err(Diag::new(p.ty.span, msg).help(TEXT_TYPES));
            }
            if let Some(d) = &p.default {
                return err(d.span, "this is a part of the path, so it is never left out");
            }
            return Ok(param(From::Path(i, self.shape(t, 0, p.ty.span)?)));
        }
        let one = |t: &Ty| match t {
            Ty::Adt(OPTION, args) => Some((args[0].clone(), Shown::Maybe)),
            Ty::Arr(e) => Some(((**e).clone(), Shown::Many)),
            t => Some((t.clone(), Shown::Once)),
        };
        if let Some((t, shown)) = one(t).filter(|(t, _)| self.is_text(t)) {
            return Ok(param(From::Query(self.shape(&t, 0, p.ty.span)?, shown)));
        }
        if !self.supports(t, Bound::Trait(CODEC)) {
            let msg = format!("a request cannot give a `{}`", self.show(t));
            let d = Diag::new(p.ty.span, msg);
            return Err(match self.codable_help(t) {
                Some(help) => d.help(help),
                None => d,
            });
        }
        if method == "GET" {
            let msg = format!("`{name}` would be the body, but a `get` request has none");
            return Err(Diag::new(span, msg)
                .help("use `Route.query` or `Route.post`, or take the parts one by one, which can follow a `?`"));
        }
        Ok(param(From::Body(self.shape(t, 0, p.ty.span)?)))
    }

    /// Whether a function with a route can give this type.
    fn check_answer(&self, t: &Ty, span: Span) -> R<()> {
        let mut t = t.clone();
        if let Ty::Adt(RESULT, args) = &t {
            if !self.is_http(&args[1], "Error") && !self.is_http(&args[1], "Response") {
                let msg = format!("the error of a route is an `http.Error`, not `{}`", self.show(&args[1]));
                return Err(
                    Diag::new(span, msg).help("turn others into one, as in `.map_err(|$e| Error.bad_request($e))`")
                );
            }
            t = args[0].clone();
        }
        if let Ty::Adt(OPTION, args) = &t {
            t = args[0].clone();
        }
        if t == Ty::Unit || self.is_http(&t, "Response") || self.supports(&t, Bound::Trait(CODEC)) {
            return Ok(());
        }
        let d = Diag::new(span, format!("a `{}` cannot be sent as JSON", self.show(&t)));
        Err(match self.codable_help(&t) {
            Some(help) => d.help(help),
            None => d.help("give an `http.Response`, or something that is `Codec`"),
        })
    }

    /// Whether a function takes the state as a reference.
    fn changes_state(&self) -> bool {
        let mut all = self.routes.all.iter();
        all.any(|f| self.fns[f.fid as usize].inputs.iter().any(|(mode, _)| mode.by_ref))
    }

    /// Checks a call of `serve`, `handle`, `serve_with` or `handle_with`. `s` is what the type
    /// parameters are in it.
    pub(super) fn check_http_call(&mut self, fid: u32, s: &Subst, span: Span) -> R<()> {
        let is = |name: &str| self.fn_names.get(&format!("http.{name}")) == Some(&fid);
        let with = is("serve_with") || is("handle_with");
        if !with && !is("serve") && !is("handle")
            || self.in_built_in()
            || !self.is_built_in("http.")
            || self.routes.broken
        {
            return Ok(());
        }
        let name = self.fns[fid as usize].name.clone();
        if self.routes.all.is_empty() {
            return Err(Diag::new(span, "no function has a route, so nothing would be answered")
                .help("write one in front of a function, as in `#[Route.get(\"/\")]`"));
        }
        match (self.routes.state.clone(), with) {
            (Some((state, function)), false) => {
                let shown = self.show(&state);
                let msg = format!("`{function}` takes `{shown}` as the state, which this does not give");
                let mut help = format!("call `http.{name}_with(&@state)`");
                if let Some(codec) = self.codable_help(&state).filter(|_| !self.changes_state()) {
                    help += &format!(", or, if this is the body, {codec}");
                }
                Err(Diag::new(span, msg).help(help))
            }
            (Some((state, function)), true) => {
                let given = s[&self.fns[fid as usize].params[0]].clone();
                if self.unify(&given, &state) {
                    return Ok(());
                }
                let (want, found) = (self.show(&state), self.show(&self.apply(&given)));
                err(
                    span,
                    format!("`{function}` takes `{want}` as the state, but this gives a `{found}`"),
                )
            }
            (None, _) => Ok(()),
        }
    }

    /// Writes the bodies of `route`, `route_with` and `route_shared`, and gives what the run needs to know.
    pub(super) fn finish_routes(&mut self, bodies: &mut [Option<ir::Func>]) -> Option<Http> {
        let request = self.http_type("Request")?;
        let (response, error) = (self.http_type("Response")?, self.http_type("Error")?);
        #[cfg(debug_assertions)]
        for (id, want) in [
            (request, crate::http::REQUEST_FIELDS),
            (response, crate::http::RESPONSE_FIELDS),
            (error, crate::http::ERROR_FIELDS),
        ] {
            let AdtKind::Struct(fields) = &self.adts[id as usize].kind else {
                unreachable!("http types are structs");
            };
            let got: Vec<&str> = fields.iter().map(|(n, _)| n.as_str()).collect();
            debug_assert_eq!(
                got, want,
                "http struct `{}` field layout drifted",
                self.adts[id as usize].name
            );
        }
        let found = std::mem::take(&mut self.routes.all);
        if !found.is_empty() {
            let with = self.routes.state.is_some();
            // Without a state, both work.
            if !with {
                let fid = self.fn_names["http.route"];
                bodies[fid as usize] = Some(self.dispatch(&found, Lends::Nothing));
            }
            let fid = self.fn_names["http.route_with"];
            bodies[fid as usize] = Some(self.dispatch(&found, Lends::Given));
            let fid = self.fn_names["http.route_shared"];
            bodies[fid as usize] = Some(self.dispatch(&found, Lends::Shared));
        }
        Some(Http {
            method: self.http_type("Method")?,
            request,
            response,
            error,
            raw: self.http_type("Raw")?,
            body: self.body_trait()?,
            routes: found.into_iter().map(|f| f.route).collect(),
        })
    }

    /// The function that finds the route of a request and calls what answers it.
    fn dispatch(&mut self, found: &[Found], lends: Lends) -> ir::Func {
        let request = (lends != Lends::Nothing) as u32;
        let route = request + 1;
        let part = |i: usize| {
            let values = E::Field(load(route).into(), 1);
            E::Field(values.into(), i as u32)
        };
        let mut arms = Vec::new();
        for (n, f) in found.iter().enumerate() {
            let args = f.route.params.iter().enumerate().map(|(i, p)| match p.from {
                From::State if self.fns[f.fid as usize].inputs[i].0.by_ref => ir::Arg::Ref {
                    place: Place { slot: 0, steps: vec![] },
                    mutable: true,
                },
                From::State => ir::Arg::Value(load(0)),
                _ => ir::Arg::Value(part(i)),
            });
            let call = ir::Call {
                args: args.collect(),
                maybe_left_out: f.route.params.iter().any(|p| p.optional),
                ..call_of(f.at)
            };
            let mut answer = E::Builtin(B::HttpReply, vec![E::Call(f.fid, Box::new(call)), load(request)], f.at);
            let state = f.route.params.iter().position(|p| matches!(p.from, From::State));
            if let (Lends::Shared, Some(i)) = (lends, state) {
                let changes = self.fns[f.fid as usize].inputs[i].0.by_ref;
                let lock = E::Builtin(B::HttpLock, vec![self.pooled(Value::Bool(changes))], f.at);
                let state = Place { slot: 0, steps: vec![] };
                answer = E::Block(vec![E::Assign(state, lock.into()), answer]);
            }
            self.pool.push(Value::int(IntTy::Int, n as i128));
            arms.push((Pat::Lit(self.pool.len() as u32 - 1), None, answer));
        }
        let at = found[0].at;
        let find = E::Try(E::Builtin(B::HttpRoute, vec![load(request)], at).into());
        ir::Func {
            name: None,
            generator: false,
            wraps: false,
            user: true,
            slots: route + 1,
            held: vec![],
            body: E::Block(vec![
                E::Let(route, find.into()),
                E::Match(E::Field(load(route).into(), 0).into(), arms),
            ]),
        }
    }
}

type Wrong = (String, String);

/// Takes a path apart, and gives the names in it.
fn parse_path(path: &str) -> Result<(Vec<Segment>, Vec<String>), Wrong> {
    let wrong = |msg: String, help: &str| Err((msg, help.to_string()));
    let Some(rest) = path.strip_prefix('/') else {
        return wrong(format!("the path {path:?} does not start with `/`"), "put one in front");
    };
    if path.contains(['?', '#']) {
        return wrong(
            "a path ends before the `?`".into(),
            "take what follows it as parameters of the function, as in `$page: int = 1`",
        );
    }
    let (mut segments, mut names) = (Vec::new(), Vec::new());
    for part in rest.split('/') {
        let name = part.strip_prefix('{').and_then(|p| p.strip_suffix('}'));
        let Some(name) = name else {
            if part.contains(['{', '}']) {
                return wrong(
                    format!("`{part}` mixes text and a name"),
                    "a name takes a whole part of the path, as in `/files/{name}`",
                );
            }
            segments.push(Segment::Fixed(part.into()));
            continue;
        };
        let starts = |c: char| c.is_alphabetic() || c == '_';
        if !name.starts_with(starts) || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return wrong(
                format!("`{part}` does not hold the name of a parameter"),
                "write it as in `/users/{id}`",
            );
        }
        if names.iter().any(|n| n == name) {
            return wrong(
                format!("the path has two parts with the name `{name}`"),
                "give one of them another name",
            );
        }
        segments.push(Segment::Param);
        names.push(name.to_string());
    }
    Ok((segments, names))
}

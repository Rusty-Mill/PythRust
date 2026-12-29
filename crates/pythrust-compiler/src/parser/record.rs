//! Frozen records (step 4, D129-D136): `@dataclass(frozen=True)` then
//! `class NAME:` with annotated fields and methods.
//!
//! `@dataclass` is a recognized form, not a general decorator (D132).
//! A method `m` of `P` becomes the top-level `def` named `P.m` (see
//! [`method_name`]) right after the record, its `self` annotated `P`, so
//! every later stage sees an ordinary function.

use std::collections::{BTreeSet, HashSet};

use super::closure::{expr_mut, walk_mut};
use super::{error, Parser};
use crate::ast::{
    method_name, Arg, Expr, ExprKind, Field, FuncDef, Ident, LocalModule, Module, ParamMode,
    RecordDef, RecordKind, Stmt, StmtKind, Target, TargetKind, TypeExpr,
};
use crate::diag::Result;
use crate::exc::ExcKind;
use crate::infer::scope;
use crate::span::Span;
use crate::token::TokenKind;

/// D146's message for a spelling other than `@dataclass` and
/// `@dataclass(frozen=True)`.
const SPELLING: &str =
    "write `@dataclass` or `@dataclass(frozen=True)`; other spellings are not supported yet";

/// The error for `@staticmethod` or `@property` (D267, D268) anywhere
/// but on a class's method, when `name` is one of them.
pub(super) fn decorator_outside(name: &str) -> Option<String> {
    matches!(name, "staticmethod" | "property")
        .then(|| format!("`@{name}` applies only to a method in a class body"))
}

/// The fixed decorator before a method (D267, D268).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Deco {
    Plain,
    Static,
    Property,
}

/// What a record's body holds, gathered member by member.
#[derive(Default)]
pub(super) struct Body {
    pub fields: Vec<Field>,
    pub methods: Vec<FuncDef>,
    /// The names of the methods under `@staticmethod` (D267).
    pub statics: Vec<String>,
    /// The names of the methods under `@property` (D268).
    pub props: Vec<String>,
}

impl Body {
    /// Whether `name` is a field or method already, unless it is a field
    /// and a property of one name: that is `check_clash`'s message (D268).
    /// `adding` is the decorator of the method added, `None` for a field.
    fn has(&self, name: &str, adding: Option<Deco>) -> bool {
        let field = self.fields.iter().any(|f| f.name.name == name);
        let method = self.methods.iter().any(|m| m.name.name == name);
        let prop = self.props.iter().any(|p| p == name);
        match adding {
            Some(Deco::Property) => method,
            None => field || (method && !prop),
            Some(_) => field || method,
        }
    }

    /// Records `def`, just checked, under its fixed decorator.
    pub(super) fn note(&mut self, deco: Deco, def: &FuncDef) {
        let name = def.name.name.clone();
        match deco {
            Deco::Static => self.statics.push(name),
            Deco::Property => self.props.push(name),
            Deco::Plain => {}
        }
    }
}

impl Parser<'_> {
    /// `'@' 'dataclass' ['(' 'frozen' '=' 'True' ')'] NEWLINE 'class'
    /// NAME ':' body`: the record, then its methods.
    pub(super) fn record(&mut self) -> Result<Vec<Stmt>> {
        let start = self.tok(0).span;
        let frozen = self.decorator()?;
        if !self.at(&TokenKind::Class) {
            let msg = "decorators are not supported yet, except `@dataclass(frozen=True)` \
                       on a class";
            return Err(error(start, msg));
        }
        self.bump();
        let name = self.binding_name("a class name")?;
        self.no_bases(&name, "records")?;
        self.expect(&TokenKind::Colon)?;
        let body = self.record_body(&name, frozen)?;
        check_clash(&name, &body.fields, &named(&body, &body.props))?;
        let span = self.span_from(start);
        let record = RecordDef {
            name: name.clone(),
            statics: named(&body, &body.statics),
            props: named(&body, &body.props),
            fields: body.fields,
            methods: body.methods.iter().map(|m| m.name.clone()).collect(),
            kind: match frozen {
                true => RecordKind::Frozen,
                false => RecordKind::Data,
            },
            span,
        };
        let statics = body.statics;
        let methods = body.methods.into_iter().map(|m| method(&name, &statics, m));
        let first = Stmt {
            kind: StmtKind::Record(record),
            span,
        };
        Ok(std::iter::once(first).chain(methods).collect())
    }

    /// The decorator line before a method, if any: `@staticmethod` or
    /// `@property` alone (D267, D268). Any other decorator, or two, is a
    /// named error (D131, D149); so is a setter or deleter.
    pub(super) fn method_decorator(&mut self) -> Result<Deco> {
        if !self.at(&TokenKind::At) {
            return Ok(Deco::Plain);
        }
        let at = self.tok(0).span;
        if self.cache_at() {
            return Err(error(at, super::cache::TOP_LEVEL_ONLY));
        }
        let deco = match &self.tok(1).kind {
            TokenKind::Name(n) if n == "staticmethod" => Some(Deco::Static),
            TokenKind::Name(n) if n == "property" => Some(Deco::Property),
            _ => None,
        };
        let lone = self.tok(2).kind == TokenKind::Newline
            && matches!(self.tok(3).kind, TokenKind::Def | TokenKind::Temper);
        let Some(deco) = deco.filter(|_| lone) else {
            let accessor = self.tok(2).kind == TokenKind::Dot
                && matches!(&self.tok(3).kind, TokenKind::Name(n) if n == "setter" || n == "deleter");
            let msg = match accessor {
                true => {
                    "property setters and deleters are not supported yet; a property is read-only"
                }
                false => "decorators on methods are not supported yet",
            };
            return Err(error(at, msg));
        };
        (0..3).for_each(|_| {
            self.bump();
        });
        Ok(deco)
    }

    /// The decorator line before `class`: `@dataclass(frozen=True)`, or
    /// bare `@dataclass` (D146), which makes a mutable record; whether it
    /// is frozen.
    fn decorator(&mut self) -> Result<bool> {
        let at = self.expect(&TokenKind::At)?.span;
        let name = self.expect_name("a decorator name")?;
        if let Some(msg) = decorator_outside(&name.name) {
            return Err(error(at.merge(name.span), msg));
        }
        if name.name != "dataclass" {
            let msg = "decorators are not supported yet, except `@dataclass(frozen=True)` \
                       on a class";
            return Err(error(at.merge(name.span), msg));
        }
        if !self.dataclass {
            let msg = "name `dataclass` is not defined; add `from dataclasses import dataclass`";
            return Err(error(name.span, msg));
        }
        if !self.at(&TokenKind::LParen) {
            self.expect(&TokenKind::Newline)?;
            return Ok(false);
        }
        let call = self.call(Expr {
            kind: ExprKind::Name(name.name.clone()),
            span: name.span,
        })?;
        frozen_only(&call)?;
        self.expect(&TokenKind::Newline)?;
        Ok(true)
    }

    /// No base classes and no type parameters (D132, D135); `()` is
    /// none. `what` names generic ones: records, or classes.
    pub(super) fn no_bases(&mut self, name: &Ident, what: &str) -> Result<()> {
        if self.at(&TokenKind::LBracket) {
            let msg = format!("generic {what} are not supported yet");
            return Err(error(self.tok(0).span, msg));
        }
        if !self.eat(&TokenKind::LParen) {
            return Ok(());
        }
        if self.eat(&TokenKind::RParen) {
            return Ok(());
        }
        let generic = matches!(self.peek(), TokenKind::Name(n) if n == "Generic");
        let exception =
            matches!(self.peek(), TokenKind::Name(n) if ExcKind::from_name(n).is_some());
        if exception {
            let msg = "decorators on an exception class are not supported yet";
            return Err(error(self.tok(0).span, msg));
        }
        let msg = match generic {
            true => format!("generic {what} are not supported yet"),
            false => format!(
                "base classes are not supported yet; `{}` stands alone",
                name.name
            ),
        };
        Err(error(self.tok(0).span, msg))
    }

    /// `NEWLINE INDENT member+ DEDENT`: a leading docstring, `pass`,
    /// fields and methods.
    fn record_body(&mut self, record: &Ident, frozen: bool) -> Result<Body> {
        self.ellipsis_stmt(" on its own indented line")?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;
        let mut body = Body::default();
        if matches!(self.peek(), TokenKind::Str(_)) && self.tok(1).kind == TokenKind::Newline {
            self.bump();
            self.bump();
        }
        while !self.eat(&TokenKind::Dedent) {
            self.member(record, frozen, &mut body)?;
        }
        Ok(body)
    }

    /// One member of a record's body.
    fn member(&mut self, record: &Ident, frozen: bool, body: &mut Body) -> Result<()> {
        let tok = self.tok(0);
        match &tok.kind {
            TokenKind::Pass => {
                self.bump();
                self.expect(&TokenKind::Newline)?;
                Ok(())
            }
            TokenKind::Def | TokenKind::Temper | TokenKind::At => {
                let deco = self.method_decorator()?;
                let def = self.nested(|p| p.func_head(|p| p.expect_name("a method name")))?;
                let kind = if frozen {
                    RecordKind::Frozen
                } else {
                    RecordKind::Data
                };
                check_method(record, kind, deco, &def, body)?;
                body.note(deco, &def);
                body.methods.push(def);
                Ok(())
            }
            TokenKind::Name(_) if self.tok(1).kind == TokenKind::Colon => {
                let field = self.field()?;
                check_member(&field.name, body, RecordKind::Frozen, None)?;
                body.fields.push(field);
                Ok(())
            }
            _ => {
                let msg = "class attributes are not supported yet; a record's body holds \
                           annotated fields (`x: int`) and methods";
                Err(error(tok.span, msg))
            }
        }
    }

    /// `NAME ':' type NEWLINE`; a default is not supported yet (D132).
    fn field(&mut self) -> Result<Field> {
        let name = self.expect_name("a field name")?;
        self.expect(&TokenKind::Colon)?;
        let annotation = self.type_expr()?;
        if annotation.name.name == "ClassVar" {
            let msg = "`ClassVar` is not supported yet";
            return Err(error(annotation.span, msg));
        }
        if self.at(&TokenKind::Assign) {
            let msg = "field defaults are not supported yet; pass every field when \
                       constructing the record";
            return Err(error(self.tok(0).span, msg));
        }
        self.expect(&TokenKind::Newline)?;
        Ok(Field {
            name,
            annotation: Some(annotation),
        })
    }
}

/// The decorator's arguments: `frozen=True` alone (D132, D146).
fn frozen_only(call: &Expr) -> Result<()> {
    let ExprKind::Call { args, .. } = &call.kind else {
        return Err(error(call.span, SPELLING));
    };
    let mut frozen = false;
    for arg in args {
        let Some(keyword) = &arg.name else {
            let msg = "`@dataclass` takes only `frozen=True`";
            return Err(error(arg.span, msg));
        };
        if keyword.name != "frozen" {
            let msg = format!(
                "`@dataclass({}=...)` is not supported yet; only `frozen=True` is",
                keyword.name
            );
            return Err(error(arg.span, msg));
        }
        frozen = matches!(arg.value.kind, ExprKind::Bool(true));
    }
    match frozen {
        true => Ok(()),
        false => Err(error(call.span, SPELLING)),
    }
}

/// A member's name is new to the record, and not a dunder (D132).
fn check_member(name: &Ident, body: &Body, kind: RecordKind, adding: Option<Deco>) -> Result<()> {
    let n = &name.name;
    // A plain class's dunders are checked by `class::check_dunder`.
    if kind != RecordKind::Plain && n.starts_with("__") && n.ends_with("__") {
        let msg = format!("`{n}` in a record is not supported yet");
        return Err(error(name.span, msg));
    }
    if body.has(n, adding) {
        let msg = format!("`{n}` is declared twice in this record; give each member its own name");
        return Err(error(name.span, msg));
    }
    Ok(())
}

/// A method's name is new, and it takes an unannotated `self` first,
/// which a frozen record's method only reads (D131); a mutable one's may
/// change or keep it (D149).
pub(super) fn check_method(
    record: &Ident,
    kind: RecordKind,
    deco: Deco,
    def: &FuncDef,
    body: &Body,
) -> Result<()> {
    let frozen = kind == RecordKind::Frozen;
    check_member(&def.name, body, kind, Some(deco))?;
    if deco == Deco::Static {
        return check_static(def);
    }
    if deco == Deco::Property {
        check_property(def)?;
    }
    let Some(first) = def.params.first() else {
        let msg = format!(
            "method `{}` needs `self` as its first parameter",
            def.name.name
        );
        return Err(error(def.name.span, msg));
    };
    if first.name.name != "self" {
        let msg = format!(
            "method `{}` needs `self` as its first parameter, not `{}`",
            def.name.name, first.name.name
        );
        return Err(error(first.name.span, msg));
    }
    if frozen && first.mode != ParamMode::Read {
        let msg = "a method that changes or keeps `self` is not supported yet";
        return Err(error(first.span, msg));
    }
    if first.annotation.is_some() || first.default.is_some() {
        let msg = format!(
            "`self` is the record `{}`; drop its annotation",
            record.name
        );
        return Err(error(first.span, msg));
    }
    match changes_self(&def.body).filter(|_| frozen) {
        Some(at) => {
            let msg = "a method that changes or keeps `self` is not supported yet";
            Err(error(at, msg))
        }
        None => Ok(()),
    }
}

/// Where `body` visibly changes a value reached through `self` (D131):
/// a changing method call, an item store or a `del` on it. A change
/// through a call that takes it is found by `own` once records lower
/// (step 4-2).
fn changes_self(body: &[Stmt]) -> Option<Span> {
    let call = scope::exprs(body).into_iter().find_map(|e| {
        let ExprKind::Call { func, .. } = &e.kind else {
            return None;
        };
        let ExprKind::Attr { value, attr } = &func.kind else {
            return None;
        };
        let reached = !matches!(&value.kind, ExprKind::Name(n) if n == "self");
        let changes = scope::MUTATORS.contains(&attr.name.as_str());
        (reached && changes && from_self(value)).then_some(e.span)
    });
    call.or_else(|| stores(body))
}

/// An item store, augmented or not, or a `del` on a value reached
/// through `self`, in `body` or a block inside it.
fn stores(body: &[Stmt]) -> Option<Span> {
    let mut found = None;
    scope::walk(body, &mut |s| {
        let hit = match &s.kind {
            StmtKind::Assign { target, .. } | StmtKind::AugAssign { target, .. } => {
                target_from_self(target)
            }
            StmtKind::Del { value, .. } => from_self(value),
            _ => false,
        };
        if hit && found.is_none() {
            found = Some(s.span);
        }
    });
    found
}

fn target_from_self(t: &Target) -> bool {
    match &t.kind {
        TargetKind::Name(_) => false,
        TargetKind::Subscript { value, .. } => from_self(value),
        // `self.x = v` is a field store, which inference refuses on a
        // frozen record (D158); `self.a.x = v` changes what `self` reaches.
        TargetKind::Attr { value, .. } => {
            !matches!(&value.kind, ExprKind::Name(n) if n == "self") && from_self(value)
        }
        TargetKind::Tuple(ts) => ts.iter().any(target_from_self),
    }
}

/// Whether `e` is `self`, or reached from it by fields and items.
fn from_self(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(n) => n == "self",
        ExprKind::Attr { value, .. } | ExprKind::Subscript { value, .. } => from_self(value),
        _ => false,
    }
}

/// `P.m(args)` of a static method (D267) as the call `P.m(args)` of its
/// top-level def, whose name no source can spell: after linking, names
/// are final, so every later stage sees an ordinary function call. Any
/// other use of `P.m` stays what it was (D147, D190).
pub(super) fn static_calls(module: &mut Module) {
    let names = module.statics();
    if names.is_empty() {
        return;
    }
    each_expr(module, &mut |e| lift_call(e, &names));
}

/// Calls `f` on every expression of `module`, parameter defaults included.
fn each_expr(module: &mut Module, f: &mut impl FnMut(&mut Expr)) {
    for s in &mut module.body {
        match &mut s.kind {
            StmtKind::FuncDef(def) => {
                let defaults = def.params.iter_mut().filter_map(|p| p.default.as_mut());
                defaults.for_each(|d| expr_mut(d, f));
                walk_mut(&mut def.body, f);
            }
            _ => walk_mut(std::slice::from_mut(s), f),
        }
    }
}

/// Reads of properties as calls of their getters (D268): `p.x`, where
/// `record_of` says the value's type is a record whose getter is `x`,
/// becomes the call `P.x(p)`. It needs the types, so it runs after a
/// first inference; the module is inferred again, and every later stage
/// sees an ordinary function call. `p.x(...)` is not a read.
pub fn lift_properties(module: &mut Module, record_of: &dyn Fn(Span) -> Option<String>) {
    let getters = module.props();
    if getters.is_empty() {
        return;
    }
    let mut callee = HashSet::new();
    each_expr(module, &mut |e| {
        lift_read(e, &getters, record_of, &mut callee)
    });
}

fn lift_read(
    e: &mut Expr,
    getters: &BTreeSet<String>,
    record_of: &dyn Fn(Span) -> Option<String>,
    callee: &mut HashSet<Span>,
) {
    if let ExprKind::Call { func, .. } = &e.kind {
        callee.insert(func.span);
    }
    let ExprKind::Attr { value, attr } = &e.kind else {
        return;
    };
    let Some(record) = record_of(value.span).filter(|_| !callee.contains(&e.span)) else {
        return;
    };
    let name = method_name(&record, &attr.name);
    if !getters.contains(&name) {
        return;
    }
    let ExprKind::Attr { value, attr } = std::mem::replace(&mut e.kind, ExprKind::Bool(false))
    else {
        return;
    };
    let func = Box::new(Expr {
        kind: ExprKind::Name(name),
        span: attr.span,
    });
    let arg = Arg {
        name: None,
        span: value.span,
        value: *value,
    };
    e.kind = ExprKind::Call {
        func,
        args: vec![arg],
    };
}

fn lift_call(e: &mut Expr, names: &BTreeSet<String>) {
    let ExprKind::Call { func, .. } = &mut e.kind else {
        return;
    };
    let ExprKind::Attr { value, attr } = &func.kind else {
        return;
    };
    let ExprKind::Name(class) = &value.kind else {
        return;
    };
    let name = method_name(class, &attr.name);
    if names.contains(&name) {
        func.kind = ExprKind::Name(name);
    }
}

/// The methods of `body` called `names`, as identifiers, for the
/// record's own lists of statics and properties.
pub(super) fn named(body: &Body, names: &[String]) -> Vec<Ident> {
    let listed = |m: &&FuncDef| names.contains(&m.name.name);
    body.methods
        .iter()
        .filter(listed)
        .map(|m| m.name.clone())
        .collect()
}

/// A property (D268) has a dunder's protocol nowhere and takes only
/// `self`; the `self` rules themselves are `check_method`'s.
fn check_property(def: &FuncDef) -> Result<()> {
    let n = &def.name.name;
    if n.starts_with("__") && n.ends_with("__") {
        let msg = format!("`{n}` cannot be a property");
        return Err(error(def.name.span, msg));
    }
    match def.params.get(1) {
        Some(extra) => Err(error(extra.span, "a property takes only `self`")),
        None => Ok(()),
    }
}

/// A field and a property of one name (D268): CPython's property
/// would shadow or fail the `__init__` store.
pub(super) fn check_clash(class: &Ident, fields: &[Field], props: &[Ident]) -> Result<()> {
    let clash = props
        .iter()
        .find(|p| fields.iter().any(|f| f.name.name == p.name));
    let Some(p) = clash else {
        return Ok(());
    };
    let msg = format!(
        "`{}` has both a field and a property named `{}`",
        class.name, p.name
    );
    Err(error(p.span, msg))
}

/// A static method (D267) has no `self`, so none of `self`'s rules
/// apply; a dunder is the class's own protocol, never static.
fn check_static(def: &FuncDef) -> Result<()> {
    let n = &def.name.name;
    if n.starts_with("__") && n.ends_with("__") {
        let msg = format!("`{n}` cannot be a static method");
        return Err(error(def.name.span, msg));
    }
    Ok(())
}

/// Method `def` of `record` as the top-level `def` named `P.m`, `self`
/// annotated with the record unless the method is static (D267).
pub(super) fn method(record: &Ident, statics: &[String], mut def: FuncDef) -> Stmt {
    let is_static = statics.contains(&def.name.name);
    def.name.name = method_name(&record.name, &def.name.name);
    if let Some(slf) = def.params.first_mut().filter(|_| !is_static) {
        slf.annotation = Some(record_type(record, slf.name.span));
    }
    let span = def.span;
    Stmt {
        kind: StmtKind::FuncDef(def),
        span,
    }
}

/// The annotation naming `record`, at `span`.
fn record_type(record: &Ident, span: Span) -> TypeExpr {
    TypeExpr {
        name: Ident {
            name: record.name.clone(),
            span,
        },
        args: Vec::new(),
        optional: false,
        span,
    }
}

/// The module-wide rules of a file's records (D129, D136): a record's
/// name is no other binding's, and unless the module's annotations are
/// `lazy` (D154), an annotation evaluated when its statement runs (a
/// field's, a `def`'s parameters and result) names only records defined
/// before it.
pub(super) fn check_module(body: &[Stmt], lazy: bool) -> Result<()> {
    check_exc_classes(body)?;
    let records: Vec<(usize, &RecordDef)> = body
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match &s.kind {
            StmtKind::Record(r) => Some((i, r)),
            _ => None,
        })
        .collect();
    if records.is_empty() {
        return Ok(());
    }
    for &(_, r) in &records {
        check_unbound(&r.name, r.span, &format!("a {}", noun(r.kind)), body)?;
    }
    if lazy {
        return Ok(());
    }
    let statics: BTreeSet<String> = records
        .iter()
        .flat_map(|(_, r)| r.statics.iter().map(|m| method_name(&r.name.name, &m.name)))
        .collect();
    for (at, s) in body.iter().enumerate() {
        let at = runs_at(s, at, &records);
        for t in evaluated(s, &statics) {
            check_defined(t, at, &records)?;
        }
    }
    Ok(())
}

/// Where statement `s`, at `at` in the body, evaluates its annotations:
/// a method's run in its record's body, before the record exists.
fn runs_at(s: &Stmt, at: usize, records: &[(usize, &RecordDef)]) -> usize {
    let StmtKind::FuncDef(f) = &s.kind else {
        return at;
    };
    let Some((record, _)) = f.name.name.split_once('.') else {
        return at;
    };
    let own = records.iter().find(|(_, r)| r.name.name == record);
    own.map_or(at, |(i, _)| *i)
}

/// No record of the linked `module` has a local module's name, which
/// its methods' names `P.m` would share with that module's globals.
pub(super) fn check_modules(module: &Module, locals: &[LocalModule]) -> Result<()> {
    for s in &module.body {
        let StmtKind::Record(r) = &s.kind else {
            continue;
        };
        if locals.iter().any(|m| m.name == r.name.name) {
            let (n, kind) = (&r.name.name, noun(r.kind));
            let msg = format!("`{n}` names both a {kind} and a module; rename the {kind}");
            return Err(error(r.name.span, msg));
        }
    }
    Ok(())
}

/// What a record or class is called in messages (D136, D144).
fn noun(kind: RecordKind) -> &'static str {
    match kind {
        RecordKind::Plain => "class",
        RecordKind::Frozen | RecordKind::Data => "record",
    }
}

/// No exception class is named like a builtin one, or rebound (D142).
fn check_exc_classes(body: &[Stmt]) -> Result<()> {
    for s in body {
        let StmtKind::ExcClass(c) = &s.kind else {
            continue;
        };
        if ExcKind::from_name(&c.name.name).is_some() {
            let msg = format!(
                "`{}` names a builtin exception class; choose another name",
                c.name.name
            );
            return Err(error(c.name.span, msg));
        }
        check_unbound(&c.name, c.span, "an exception class", body)?;
    }
    Ok(())
}

/// No variable, parameter, function or other class takes the name of
/// `what` (a record or an exception class) `class`, defined at `at`.
fn check_unbound(class: &Ident, at: Span, what: &str, body: &[Stmt]) -> Result<()> {
    let name = class.name.as_str();
    let mut bound = scope::assigned(body).into_iter().map(|n| source(&n));
    let mut clash = bound.any(|n| n == name);
    for s in body {
        match &s.kind {
            StmtKind::FuncDef(f) => {
                clash |= f.name.name == name;
                clash |= f.params.iter().any(|p| p.name.name == name);
                clash |= scope::assigned(&f.body).iter().any(|n| source(n) == name);
            }
            StmtKind::Record(other) => clash |= other.span != at && other.name.name == name,
            StmtKind::ExcClass(other) => clash |= other.span != at && other.name.name == name,
            _ => {}
        }
    }
    match clash {
        false => Ok(()),
        true => {
            let msg = format!("`{name}` names {what}; choose another name");
            Err(error(class.span, msg))
        }
    }
}

fn source(n: &str) -> String {
    crate::ast::source_name(n).to_string()
}

/// The annotations statement `s` evaluates when it runs.
fn evaluated<'a>(s: &'a Stmt, statics: &BTreeSet<String>) -> Vec<&'a TypeExpr> {
    match &s.kind {
        // A plain class's field annotations sit in `__init__`'s body,
        // which CPython does not evaluate (D151).
        StmtKind::Record(r) if r.kind == RecordKind::Plain => Vec::new(),
        StmtKind::Record(r) => r
            .fields
            .iter()
            .filter_map(|f| f.annotation.as_ref())
            .collect(),
        StmtKind::FuncDef(f) => {
            // A method's `self` is annotated by the parser, not the source;
            // a static method's first parameter is the source's (D267).
            let own_self = f.name.name.contains('.') && !statics.contains(&f.name.name);
            let skip = usize::from(own_self);
            let params = f.params.iter().skip(skip);
            let params = params.filter_map(|p| p.annotation.as_ref());
            params.chain(f.returns.as_ref()).collect()
        }
        _ => Vec::new(),
    }
}

/// `t` names no record that the statement at `at` runs before.
fn check_defined(t: &TypeExpr, at: usize, records: &[(usize, &RecordDef)]) -> Result<()> {
    let later = records
        .iter()
        .any(|(i, r)| *i >= at && r.name.name == t.name.name);
    if later {
        let msg = format!(
            "`{}` is not defined yet: a record is defined when its `class` runs",
            t.name.name
        );
        return Err(error(t.name.span, msg));
    }
    t.args
        .iter()
        .try_for_each(|a| check_defined(a, at, records))
}

#[cfg(test)]
mod tests {
    use crate::ast::{Module, RecordKind, StmtKind};
    use crate::{lexer, parser};

    const IMPORT: &str = "from dataclasses import dataclass\n";

    fn parse(src: &str) -> Result<Module, String> {
        let tokens = lexer::lex(src).map_err(|d| d.message)?;
        parser::parse(&tokens).map_err(|d| d.message)
    }

    /// The parser's message for `src` after the import.
    fn err(src: &str) -> String {
        match parse(&format!("{IMPORT}{src}")) {
            Ok(_) => panic!("expected an error for:\n{src}"),
            Err(msg) => msg,
        }
    }

    fn record(body: &str) -> String {
        format!("@dataclass(frozen=True)\nclass P:\n{body}")
    }

    #[test]
    fn a_record_is_followed_by_its_methods_as_defs() {
        let src = format!(
            "{IMPORT}{}",
            record("    \"Doc.\"\n    x: int\n    def m(self, k: int) -> int:\n        return k\n")
        );
        let m = parse(&src).unwrap();
        let StmtKind::Record(r) = &m.body[0].kind else {
            panic!("a record first: {:?}", m.body)
        };
        assert_eq!(r.name.name, "P");
        assert_eq!(r.fields.len(), 1);
        assert_eq!(r.methods[0].name, "m");
        let StmtKind::FuncDef(f) = &m.body[1].kind else {
            panic!("then its method")
        };
        assert_eq!(f.name.name, "P.m");
        let slf = f.params[0]
            .annotation
            .as_ref()
            .map(|t| t.name.name.as_str());
        assert_eq!(slf, Some("P"));
        assert!(parse(&format!("{IMPORT}{}", record("    pass\n"))).is_ok());
        assert!(parse(&format!(
            "{IMPORT}@dataclass(frozen=True)\nclass P():\n    pass\n"
        ))
        .is_ok());
    }

    #[test]
    fn a_record_is_frozen_or_a_bare_dataclass() {
        let spelling = "write `@dataclass` or `@dataclass(frozen=True)`";
        for (src, frozen) in [("@dataclass", false), ("@dataclass(frozen=True)", true)] {
            let m = parse(&format!("{IMPORT}{src}\nclass P:\n    x: int\n"));
            let m = m.unwrap_or_else(|e| panic!("{src}: {e}"));
            let StmtKind::Record(r) = &m.body[0].kind else {
                panic!("{src}: not a record");
            };
            assert_eq!(r.kind == RecordKind::Frozen, frozen, "{src}");
        }
        assert!(err("@dataclass(frozen=False)\nclass P:\n    x: int\n").contains(spelling));
        assert!(err("@dataclass()\nclass P:\n    x: int\n").contains(spelling));
        let eq = err("@dataclass(frozen=True, eq=True)\nclass P:\n    x: int\n");
        assert!(
            eq.contains("`@dataclass(eq=...)` is not supported yet"),
            "{eq}"
        );
        assert!(err("@dataclass(True)\nclass P:\n    x: int\n").contains("only `frozen=True`"));
        let plain = err("class P:\n    x: int\n");
        assert!(plain.contains("class-body field declarations"), "{plain}");
        assert!(err("@other\ndef f():\n    pass\n").contains("decorators are not supported yet"));
        let missing = parse("@dataclass(frozen=True)\nclass P:\n    x: int\n").unwrap_err();
        assert!(
            missing.contains("add `from dataclasses import dataclass`"),
            "{missing}"
        );
    }

    #[test]
    fn the_dataclasses_import_has_one_form() {
        let msg = parse("import dataclasses\n").unwrap_err();
        assert!(
            msg.contains("write `from dataclasses import dataclass`"),
            "{msg}"
        );
        let msg = parse("from dataclasses import dataclass as dc\n").unwrap_err();
        assert!(
            msg.contains("only `from dataclasses import dataclass`"),
            "{msg}"
        );
        let msg = parse("from dataclasses import replace\n").unwrap_err();
        assert!(
            msg.contains("`dataclasses.replace` is not supported yet"),
            "{msg}"
        );
    }

    #[test]
    fn a_records_body_holds_fields_and_methods_only() {
        let cases = [
            ("    x: int = 0\n", "field defaults are not supported yet"),
            ("    k = 3\n", "class attributes are not supported yet"),
            ("    x: ClassVar[int]\n", "`ClassVar` is not supported yet"),
            ("    x: int\n    x: str\n", "`x` is declared twice"),
            (
                "    def x(self):\n        pass\n    x: int\n",
                "`x` is declared twice",
            ),
            (
                "    __slots__: int\n",
                "`__slots__` in a record is not supported yet",
            ),
            (
                "    def __eq__(self, o):\n        return True\n",
                "`__eq__` in a record",
            ),
            (
                "    @classmethod\n    def m(self):\n        pass\n",
                "decorators on methods",
            ),
            (
                "    def m():\n        pass\n",
                "needs `self` as its first parameter",
            ),
            ("    def m(me):\n        pass\n", "not `me`"),
            (
                "    def m(self: int):\n        pass\n",
                "drop its annotation",
            ),
        ];
        for (body, want) in cases {
            let msg = err(&record(body));
            assert!(msg.contains(want), "{body}: {msg}");
        }
        assert!(err("@dataclass(frozen=True)\nclass P[T]:\n    x: T\n").contains("generic"));
        assert!(
            err("@dataclass(frozen=True)\nclass P(Generic[T]):\n    x: T\n").contains("generic")
        );
        assert!(err("@dataclass(frozen=True)\nclass P(Q):\n    x: int\n").contains("base classes"));
    }

    #[test]
    fn a_method_changing_self_is_refused() {
        let msg = "a method that changes or keeps `self` is not supported yet";
        for body in [
            "        self.xs.append(1)\n",
            "        self.xs[0] = 1\n",
            "        self.xs[0] += 1\n",
            "        del self.xs[0]\n",
            "        if True:\n            self.d.update({})\n",
        ] {
            let src = record(&format!("    xs: list[int]\n    def m(self):\n{body}"));
            assert_eq!(err(&src), msg, "{body}");
        }
        let src = record("    xs: list[int]\n    def m(mut self):\n        pass\n");
        assert_eq!(err(&src), msg);
        // Reading, or changing a copy, is fine.
        let ok = record(
            "    xs: list[int]\n    def m(self):\n        ys = list(self.xs)\n\
             \x20       ys.append(len(self.xs))\n        return ys\n",
        );
        assert!(parse(&format!("{IMPORT}{ok}")).is_ok());
    }

    #[test]
    fn a_class_is_defined_at_top_level() {
        let src = format!(
            "def f():\n    {}",
            record("    x: int\n").replace('\n', "\n    ")
        );
        let msg = err(&src);
        assert!(msg.contains("top level of a module"), "{msg}");
    }

    #[test]
    fn annotations_name_records_defined_before_them() {
        let later = "`Q` is not defined yet";
        let src = format!(
            "def f(q: Q) -> int:\n    return 1\n{}",
            "@dataclass(frozen=True)\nclass Q:\n    x: int\n"
        );
        assert!(err(&src).contains(later));
        assert!(err(&record("    nxt: P | None\n")).contains("`P` is not defined yet"));
        let own = record("    x: int\n    def m(self, o: P) -> int:\n        return 1\n");
        assert!(err(&own).contains("`P` is not defined yet"));
        let own = record("    x: int\n    def m(self) -> list[P]:\n        return []\n");
        assert!(err(&own).contains("`P` is not defined yet"));
        // A body may name a later record; an earlier one anywhere.
        let ok = format!(
            "def make():\n    return Q(1)\n{}{}",
            "@dataclass(frozen=True)\nclass Q:\n    x: int\n",
            "@dataclass(frozen=True)\nclass R:\n    q: Q\n    def m(self, o: Q) -> Q:\n        return o\n"
        );
        assert!(parse(&format!("{IMPORT}{ok}")).is_ok());
        assert!(err(&record("    x: \"P\"\n")).contains("string annotations are not supported yet"));
    }

    #[test]
    fn a_record_is_not_named_like_a_module() {
        let util = lexer::lex("def m():\n    return 1\n").unwrap();
        let other = lexer::lex("import util\nx = util.m()\n").unwrap();
        let main = format!(
            "{IMPORT}import other\n{}",
            record("    x: int\n").replace("class P", "class util")
        );
        let main = lexer::lex(&main).unwrap();
        let units = [
            parser::Unit {
                name: "util",
                tokens: &util,
            },
            parser::Unit {
                name: "other",
                tokens: &other,
            },
        ];
        let msg = parser::parse_program(&units, &[], &main, &[])
            .unwrap_err()
            .message;
        assert_eq!(
            msg,
            "`util` names both a record and a module; rename the record"
        );
    }

    #[test]
    fn a_records_name_is_no_other_binding() {
        let base = record("    x: int\n");
        for extra in [
            "P = 1\n",
            "def P():\n    pass\n",
            "def f(P):\n    pass\n",
            "def f():\n    P = 2\n",
            "for P in []:\n    pass\n",
            "print([P for P in []])\n",
            &record("    y: int\n"),
        ] {
            let msg = err(&format!("{base}{extra}"));
            assert_eq!(msg, "`P` names a record; choose another name", "{extra}");
        }
        let class = err("class P:\n    pass\nP = 1\n");
        assert_eq!(class, "`P` names a class; choose another name");
    }
}

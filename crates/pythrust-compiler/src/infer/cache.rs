//! The type checks of `@cache` (step 6-4c, D269), on the types of each
//! cached function's hidden body: parameters are D20 key types, one
//! concrete type each, and the result is immutable, so the cache never
//! aliases a value a caller could change (D3, D4). The checks on how a
//! cached name is used need no types: `parser::check_uses`.
//!
//! A function a task runs, or reaches by name, never calls a cached
//! one: its table is shared mutable state no task rule guards.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::scope;
use super::{error, Type, Types};
use crate::ast::{
    cache_body, method_name, Expr, ExprKind, FuncDef, Module, RecordKind, Stmt, StmtKind, FORMAT,
};
use crate::diag::Result;
use crate::span::Span;

/// A key of D20: `int`, `str`, `bool`, `None`, tuples and optionals of them.
fn key_type(t: &Type) -> bool {
    match t {
        Type::Int | Type::Str | Type::Bool | Type::None => true,
        Type::Tuple(items) => items.iter().all(key_type),
        Type::Optional(present) => key_type(present),
        _ => false,
    }
}

/// A result no caller could change through the cache: a scalar, a
/// tuple or an optional of them.
fn immutable(t: &Type) -> bool {
    match t {
        Type::Float => true,
        Type::Tuple(items) => items.iter().all(immutable),
        Type::Optional(present) => immutable(present),
        other => key_type(other),
    }
}

fn concrete(t: &Type) -> bool {
    match t {
        Type::Var(_) => false,
        Type::Tuple(items) => items.iter().all(concrete),
        Type::Optional(present) | Type::List(present) | Type::Set(present) => concrete(present),
        Type::Dict(k, v) => concrete(k) && concrete(v),
        _ => true,
    }
}

/// The checks of `module`'s cached functions before it is inferred as
/// written, whose wrapper would otherwise fail on the first bad key or
/// result with a message about its hidden table: inferred with each
/// wrapper a plain call of the body (its steps 3 and 5), the types the
/// checks need are those of the bodies. A cached function's own
/// mistakes surface here, in its own words.
pub(super) fn guard(module: &Module) -> Result<()> {
    let cached = module.cached();
    if cached.is_empty() {
        return Ok(());
    }
    let mut probe = module.clone();
    for s in &mut probe.body {
        let StmtKind::FuncDef(f) = &mut s.kind else {
            continue;
        };
        if cached.contains(&f.name.name) && f.body.len() == WRAPPER_STEPS {
            f.body = vec![f.body[2].clone(), f.body[4].clone()];
        }
    }
    let defs = super::top_level_defs(&probe)?;
    let types = super::infer(&probe)?;
    check(&probe, &defs, &types)
}

/// The statements of a wrapper (`parser::cache`): key, lookup, call,
/// store, return.
const WRAPPER_STEPS: usize = 5;

/// Checks every cached function of `module`, typed in `types`.
fn check(module: &Module, defs: &[&FuncDef], types: &Types) -> Result<()> {
    let cached = module.cached();
    if cached.is_empty() {
        return Ok(());
    }
    for name in &cached {
        let body = cache_body(name);
        let (Some(def), Some(sig)) = (defs.iter().find(|f| f.name.name == body), types.func(&body))
        else {
            continue;
        };
        for (p, t) in def.params.iter().zip(&sig.params) {
            if !concrete(&t.ty) {
                let msg = "a cached function needs one concrete type per parameter";
                return Err(error(p.span, msg.to_string()));
            }
            if !key_type(&t.ty) {
                let msg = format!(
                    "`@cache` arguments must be hashable key types (D20): `{}` is `{}`",
                    p.name.name, t.ty
                );
                return Err(error(p.span, msg));
            }
        }
        if !concrete(&sig.ret) || !immutable(&sig.ret) {
            let span = def.returns.as_ref().map_or(def.name.span, |r| r.span);
            let msg = format!(
                "a cached function must return an immutable value; `{}` could be changed \
                 through the cache",
                sig.ret
            );
            return Err(error(span, msg));
        }
    }
    in_tasks(
        module,
        defs,
        &cached,
        &module.methods(),
        types,
        &shown(module),
    )
}

/// The record names a value of type `t` holds, itself included.
fn records(t: &Type, out: &mut Vec<String>) {
    match t {
        Type::Record(r) => out.push(r.clone()),
        Type::Tuple(items) => items.iter().for_each(|i| records(i, out)),
        Type::Optional(i) | Type::List(i) | Type::Set(i) | Type::View(_, i) => records(i, out),
        Type::Dict(k, v) => {
            records(k, out);
            records(v, out);
        }
        _ => {}
    }
}

/// The names `f` runs besides the ones it reads (D269), by type: a
/// method call `x.m(...)` or a property read `x.m` runs `P.m` for the
/// record `P` that `x` is typed as; naming a class `P` runs its
/// `__init__`; and an argument of `print`, `str`, `repr` or an f-string
/// field that is or holds a record runs the method that shows it (`rendered`). A
/// field read, a member of another record of the same name, or a record
/// merely held is no edge.
fn implied(
    f: &FuncDef,
    methods: &BTreeSet<String>,
    types: &Types,
    own: &HashMap<&str, &FuncDef>,
    shown: &Shown,
) -> Vec<(String, Span)> {
    let mut out = Vec::new();
    for e in scope::exprs(&f.body) {
        match &e.kind {
            ExprKind::Attr { value, attr } => {
                if let Some(Type::Record(r)) = types.at(value.span) {
                    out.push((method_name(r, &attr.name), e.span));
                }
            }
            ExprKind::Call { func, args } if renders(func, own) => {
                let repr = matches!(&func.kind, ExprKind::Name(n) if n == "repr");
                for t in args.iter().filter_map(|a| types.at(a.value.span)) {
                    for m in rendered(t, repr, methods, shown) {
                        out.push((m, e.span));
                    }
                }
            }
            _ => {}
        }
    }
    out.extend(
        body_uses(f, 0, types)
            .into_iter()
            .map(|(n, span)| (format!("{n}.__init__"), span)),
    );
    out.retain(|(m, _)| methods.contains(m));
    out
}

/// The names `f`'s body reads, and those of the defaults of its parameters
/// from the `supplied`-th on: a default ran where the `def` stands, so a
/// callee in one is no task edge, but a function value in one (`h=g`) is
/// called by a task that does not pass that parameter. A function reached
/// by a call no one counts (`supplied` 0) may use any default.
fn body_uses(f: &FuncDef, supplied: usize, types: &Types) -> Vec<(String, Span)> {
    let mut bare = f.clone();
    bare.params.iter_mut().for_each(|p| p.default = None);
    let mut out: Vec<(String, Span)> = scope::name_uses(&bare)
        .into_iter()
        .map(|(n, s)| (n.to_string(), s))
        .collect();
    let omitted = f.params.iter().skip(supplied);
    let defaults = omitted.filter_map(|p| p.default.as_ref());
    out.extend(defaults.flat_map(|d| values(d, types)));
    out
}

/// Whether the call `e` returns a function value.
fn returns_function(e: &Expr, types: &Types) -> bool {
    matches!(types.at(e.span), Some(Type::Func(..)))
}

/// The names `e` reads that are not called in it: its function values. A
/// callee whose call returns a function stays: the task may call what it
/// returns.
fn values(e: &Expr, types: &Types) -> Vec<(String, Span)> {
    let mut parts = Vec::new();
    scope::subexprs(e, &mut parts);
    let callees: HashSet<Span> = parts
        .iter()
        .filter_map(|p| match &p.kind {
            ExprKind::Call { func, .. } if !returns_function(p, types) => Some(func.span),
            _ => None,
        })
        .collect();
    parts
        .into_iter()
        .filter(|p| !callees.contains(&p.span))
        .filter_map(|p| match &p.kind {
            ExprKind::Name(n) => Some((n.clone(), p.span)),
            _ => None,
        })
        .collect()
}

/// The records each record's generated `repr` shows (D133): the record
/// names its field annotations hold, which `write_record` renders in turn.
type Shown = HashMap<String, Vec<String>>;

fn shown(module: &Module) -> Shown {
    fn names(t: &crate::ast::TypeExpr, out: &mut Vec<String>) {
        out.push(t.name.name.clone());
        t.args.iter().for_each(|a| names(a, out));
    }
    let recs = module.body.iter().filter_map(|s| match &s.kind {
        StmtKind::Record(r) => Some(r),
        _ => None,
    });
    let mut out = Shown::new();
    for r in recs {
        // Only a dataclass's generated `repr` shows its fields.
        let explicit = r.methods.iter().any(|m| m.name == "__repr__");
        if r.kind == RecordKind::Plain || explicit {
            continue;
        }
        let mut held = Vec::new();
        r.fields
            .iter()
            .filter_map(|f| f.annotation.as_ref())
            .for_each(|a| names(a, &mut held));
        out.insert(r.name.name.clone(), held);
    }
    out
}

/// Whether a type a container holds is one no call site fixes here.
fn unresolved(t: &Type) -> bool {
    match t {
        Type::Var(_) | Type::Dyn => true,
        Type::Optional(i) | Type::List(i) | Type::Set(i) | Type::View(_, i) => unresolved(i),
        Type::Dict(k, v) => unresolved(k) || unresolved(v),
        Type::Tuple(items) => items.iter().any(unresolved),
        _ => false,
    }
}

/// `r` and every record its `repr` reaches through fields.
fn reached(r: &str, shown: &Shown, out: &mut BTreeSet<String>) {
    if !out.insert(r.to_string()) {
        return;
    }
    let held = shown.get(r).into_iter().flatten();
    held.for_each(|n| reached(n, shown, out));
}

/// The methods rendering a value of type `t` runs (D147): a record shown
/// directly (through an optional too) runs its `__str__`, else its
/// `__repr__`; `repr`, a record nested in another value, and a record's
/// fields run `__repr__` (generated `repr`s included).
fn rendered(t: &Type, repr: bool, methods: &BTreeSet<String>, shown: &Shown) -> Vec<String> {
    let mut reprs = BTreeSet::new();
    let mut out = Vec::new();
    match t {
        Type::Optional(i) => return rendered(i, repr, methods, shown),
        // A type no call site fixes here (a generic helper's parameter, a
        // `dyn`) may be any record: every rendering method is an edge.
        Type::Var(_) | Type::Dyn => {
            let ends = |m: &&String| m.ends_with(".__repr__") || (!repr && m.ends_with(".__str__"));
            return methods.iter().filter(ends).cloned().collect();
        }
        Type::Record(r) => {
            let text = method_name(r, "__str__");
            match !repr && methods.contains(&text) {
                true => out.push(text),
                false => reached(r, shown, &mut reprs),
            }
        }
        _ => {
            let mut held = Vec::new();
            records(t, &mut held);
            held.iter().for_each(|r| reached(r, shown, &mut reprs));
            if unresolved(t) {
                let reprs = methods.iter().filter(|m| m.ends_with(".__repr__"));
                out.extend(reprs.cloned());
            }
        }
    }
    out.extend(reprs.iter().map(|r| method_name(r, "__repr__")));
    out
}

/// Whether `func` names a builtin that renders its arguments; a function
/// the module defines under that name wins, as in `call_name`.
fn renders(func: &crate::ast::Expr, own: &HashMap<&str, &FuncDef>) -> bool {
    matches!(&func.kind, ExprKind::Name(n)
        if (matches!(n.as_str(), "print" | "str" | "repr") && !own.contains_key(n.as_str()))
            || n == FORMAT)
}

/// The names an executor's `submit` or `map` call hands to a task: every
/// name in its arguments but a callee, so a function passed on as a value (`job(g, 1)`)
/// is reached too. Only a receiver typed as an executor starts a task.
fn started(
    e: &Expr,
    types: &Types,
    defined: &HashMap<&str, &FuncDef>,
    valued: &[String],
    holders: &HashSet<String>,
) -> Vec<(String, Span, usize)> {
    let ExprKind::Call { func, args } = &e.kind else {
        return Vec::new();
    };
    let ExprKind::Attr { value, attr } = &func.kind else {
        return Vec::new();
    };
    let executor = matches!(types.at(value.span), Some(Type::Executor));
    if !executor || !matches!(attr.name.as_str(), "submit" | "map") {
        return Vec::new();
    }
    // The task's own function gets the positional arguments after it; any
    // other function value is called with arguments no one counts here.
    let supplied = args.iter().skip(1).filter(|a| a.name.is_none()).count();
    let mut out = Vec::new();
    for (i, a) in args.iter().enumerate() {
        let count = if i == 0 { supplied } else { 0 };
        let named = matches!(&a.value.kind, ExprKind::Name(n) if defined.contains_key(n.as_str()));
        for (n, _) in values(&a.value, types) {
            if defined.contains_key(n.as_str()) {
                out.push((n, e.span, count));
            }
        }
        // Any other argument that may hold a function (a local, a field, an
        // element): any function the program uses as a value may be it.
        let held = types
            .at(a.value.span)
            .is_some_and(|t| holds_function(t, holders));
        if held && !named {
            out.extend(valued.iter().map(|v| (v.clone(), e.span, 0)));
        }
    }
    out
}

/// Whether a value of type `t` may hold a function: a function type, one no
/// call site fixes here, a container of such, or a record with a function
/// field (`holders`).
fn holds_function(t: &Type, holders: &HashSet<String>) -> bool {
    match t {
        Type::Func(..) | Type::Var(_) | Type::Dyn => true,
        Type::Record(r) => holders.contains(r),
        Type::Optional(i) | Type::List(i) | Type::Set(i) | Type::View(_, i) => {
            holds_function(i, holders)
        }
        Type::Dict(k, v) => holds_function(k, holders) || holds_function(v, holders),
        Type::Tuple(items) => items.iter().any(|i| holds_function(i, holders)),
        _ => false,
    }
}

/// The records that may hold a function: a field annotated `Callable`, or
/// holding such a record, or with no annotation.
fn function_holders(module: &Module) -> HashSet<String> {
    fn names(t: &crate::ast::TypeExpr, out: &mut Vec<String>) {
        out.push(t.name.name.clone());
        t.args.iter().for_each(|a| names(a, out));
    }
    let recs: Vec<_> = module
        .body
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Record(r) => Some(r),
            _ => None,
        })
        .collect();
    let mut held: HashSet<String> = HashSet::new();
    loop {
        let before = held.len();
        for r in &recs {
            let mut used = Vec::new();
            let annotations = r.fields.iter().filter_map(|f| f.annotation.as_ref());
            annotations.for_each(|a| names(a, &mut used));
            // A field with no annotation has a type only inference knows.
            let bare = r.fields.iter().any(|f| f.annotation.is_none());
            if bare || used.iter().any(|n| n == "Callable" || held.contains(n)) {
                held.insert(r.name.name.clone());
            }
        }
        if held.len() == before {
            return held;
        }
    }
}

/// The top-level functions `body` uses as values, never called by name.
fn valued_functions(body: &[Stmt], defined: &HashMap<&str, &FuncDef>) -> Vec<String> {
    let mut parts = Vec::new();
    scope::exprs(body).into_iter().for_each(|e| parts.push(e));
    let callees: HashSet<Span> = parts
        .iter()
        .filter_map(|p| match &p.kind {
            ExprKind::Call { func, .. } => Some(func.span),
            _ => None,
        })
        .collect();
    parts
        .into_iter()
        .filter(|p| !callees.contains(&p.span))
        .filter_map(|p| match &p.kind {
            ExprKind::Name(n) if defined.contains_key(n.as_str()) => Some(n.clone()),
            _ => None,
        })
        .collect()
}

/// No function a task runs, or reaches by name, calls a cached one.
fn in_tasks(
    module: &Module,
    defs: &[&FuncDef],
    cached: &BTreeSet<String>,
    methods: &BTreeSet<String>,
    types: &Types,
    shown: &Shown,
) -> Result<()> {
    let by_name: HashMap<&str, &FuncDef> =
        defs.iter().map(|f| (f.name.name.as_str(), *f)).collect();
    let holders = function_holders(module);
    let mut valued = valued_functions(&module.body, &by_name);
    defs.iter()
        .for_each(|f| valued.extend(valued_functions(&f.body, &by_name)));
    let mut todo: Vec<(String, Span, usize)> = defs
        .iter()
        .flat_map(|f| scope::exprs(&f.body))
        .flat_map(|e| started(e, types, &by_name, &valued, &holders))
        .collect();
    let mut seen = BTreeSet::new();
    while let Some((name, at, supplied)) = todo.pop() {
        if cached.contains(&name) {
            return Err(error(at, TASK.to_string()));
        }
        let Some(f) = by_name
            .get(name.as_str())
            .filter(|_| seen.insert((name.clone(), supplied)))
        else {
            continue;
        };
        let uses = body_uses(f, supplied, types).into_iter();
        todo.extend(uses.map(|(n, s)| (n, s, 0)));
        let more = implied(f, methods, types, &by_name, shown);
        todo.extend(more.into_iter().map(|(n, s)| (n, s, 0)));
    }
    Ok(())
}

const TASK: &str = "a cached function is called inside a task; its cache is shared mutable state";

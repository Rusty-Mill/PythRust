//! Which functions a task runs (D293), for D269's rule that none calls a
//! cached function: its table is shared mutable state no task rule guards.
//!
//! The roots are the functions `submit` and `map` run on an executor. What
//! the submitter evaluates, its other arguments and the parameter defaults
//! included, is no edge. From a reached body the edges follow types:
//! a call of a def, a method call or property read on a record, naming a
//! class, the method a rendering call picks, and a call through a function
//! value, which reaches every def or closure the program uses as a value
//! with a compatible signature (two of one signature are not told apart).

use std::collections::{BTreeSet, HashMap, HashSet};

use super::scope;
use super::{error, Type, Types};
use crate::ast::{
    method_name, Expr, ExprKind, FuncDef, Module, RecordKind, StmtKind, CLOSURE, FORMAT,
};
use crate::diag::Result;
use crate::span::Span;

const TASK: &str = "a cached function is called inside a task; its cache is shared mutable state";

/// What the traversal knows of the program.
struct Program<'a> {
    types: &'a Types,
    defs: HashMap<&'a str, &'a FuncDef>,
    cached: &'a BTreeSet<String>,
    methods: &'a BTreeSet<String>,
    /// Names bound at module level: they hide builtins of the same name.
    globals: BTreeSet<String>,
    shown: HashMap<String, Vec<String>>,
    /// The defs and closures used as values, with the type of the value.
    values: Vec<(String, Type)>,
}

/// Checks that no function a task runs calls a cached one.
pub(super) fn in_tasks(
    module: &Module,
    defs: &[&FuncDef],
    cached: &BTreeSet<String>,
    types: &Types,
) -> Result<()> {
    let methods = module.methods();
    let mut p = Program {
        types,
        defs: defs.iter().map(|f| (f.name.name.as_str(), *f)).collect(),
        cached,
        methods: &methods,
        globals: scope::assigned(&module.body),
        shown: shown(module),
        values: Vec::new(),
    };
    let mut groups: Vec<(BTreeSet<String>, Vec<&Expr>)> = Vec::new();
    // Module-level code and defaults run in the module's scope.
    let tops = module
        .body
        .iter()
        .filter(|s| !matches!(s.kind, StmtKind::FuncDef(_)))
        .flat_map(|s| scope::exprs(std::slice::from_ref(s)))
        .collect();
    groups.push((BTreeSet::new(), tops));
    for f in defs {
        let defaults = f.params.iter().filter_map(|q| q.default.as_ref());
        let mut held = Vec::new();
        defaults.for_each(|d| scope::subexprs(d, &mut held));
        groups.push((BTreeSet::new(), held));
        groups.push((locals_of(f), scope::exprs(&f.body)));
    }
    p.values = values(&p, &groups);
    let mut todo: Vec<(String, Span)> = Vec::new();
    for (_, exprs) in &groups {
        for e in exprs {
            if let Some(arg) = task_arg(e, types) {
                // The compiler admits only a def's name or a lambda here.
                todo.extend(named(arg).map(|n| (n.to_string(), e.span)));
            }
        }
    }
    let mut seen = BTreeSet::new();
    while let Some((name, at)) = todo.pop() {
        if cached.contains(&name) {
            return Err(error(at, TASK.to_string()));
        }
        let Some(f) = p
            .defs
            .get(name.as_str())
            .filter(|_| seen.insert(name.clone()))
        else {
            continue;
        };
        let locals = locals_of(f);
        scope::exprs(&f.body)
            .into_iter()
            .for_each(|e| edges(&p, &locals, e, &mut todo));
    }
    Ok(())
}

/// The function an executor's `submit`/`map` call runs (D196): its first
/// argument.
fn task_arg<'a>(e: &'a Expr, types: &Types) -> Option<&'a Expr> {
    let ExprKind::Call { func, args } = &e.kind else {
        return None;
    };
    let ExprKind::Attr { value, attr } = &func.kind else {
        return None;
    };
    let executor = matches!(types.at(value.span), Some(Type::Executor));
    if !executor || !matches!(attr.name.as_str(), "submit" | "map") {
        return None;
    }
    args.first().map(|a| &a.value)
}

/// A def's own bindings: its locals and parameters.
fn locals_of(f: &FuncDef) -> BTreeSet<String> {
    let mut out = scope::assigned(&f.body);
    out.extend(f.params.iter().map(|q| q.name.name.clone()));
    out
}

/// The def a function expression names: itself, or a closure's first argument.
fn named(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Name(n) => Some(n),
        ExprKind::Call { func, args } if matches!(&func.kind, ExprKind::Name(c) if c == CLOSURE) => {
            named(&args.first()?.value)
        }
        _ => None,
    }
}

/// The defs and closures `exprs` use as values: a name outside a callee,
/// a `key=`, an executor's task function or a closure's own def, typed at
/// the use; and each closure made, typed as the closure.
fn values(p: &Program, groups: &[(BTreeSet<String>, Vec<&Expr>)]) -> Vec<(String, Type)> {
    let mut out = Vec::new();
    for (locals, exprs) in groups {
        let mut skip: HashSet<Span> = HashSet::new();
        for e in exprs {
            let ExprKind::Call { func, args } = &e.kind else {
                continue;
            };
            skip.insert(func.span);
            if sorts(p, locals, func) {
                let key = args
                    .iter()
                    .filter(|a| a.name.as_ref().is_some_and(|n| n.name == "key"));
                skip.extend(key.map(|a| a.value.span));
            }
            if task_arg(e, p.types).is_some() || named_closure(func) {
                skip.extend(args.first().map(|a| a.value.span));
            }
        }
        for e in exprs {
            match &e.kind {
                ExprKind::Name(n)
                    if !skip.contains(&e.span)
                        && p.defs.contains_key(n.as_str())
                        && !bound(p, locals, n) =>
                {
                    out.extend(p.types.at(e.span).map(|t| (n.clone(), t.clone())));
                }
                ExprKind::Call { func, args } if named_closure(func) => {
                    let made = args.first().and_then(|a| named(&a.value));
                    if let (Some(n), Some(t)) = (made, p.types.at(e.span)) {
                        out.push((n.to_string(), t.clone()));
                    }
                }
                _ => {}
            }
        }
    }
    out.retain(|(n, t)| matches!(t, Type::Func(..)) && !p.cached.contains(n));
    out
}

/// Whether `n`, called, is the builtin of that name: no local, parameter,
/// module-level binding or def hides it. `locals` is the function's own
/// bindings (the canonical order of `call_name`: bindings, then defs, then
/// builtins).
fn builtin(p: &Program, locals: &BTreeSet<String>, n: &str) -> bool {
    !bound(p, locals, n) && !p.defs.contains_key(n)
}

/// Whether a local, parameter or module-level binding named `n` hides any
/// def or builtin of that name.
fn bound(p: &Program, locals: &BTreeSet<String>, n: &str) -> bool {
    locals.contains(n) || p.globals.contains(n)
}

/// Whether `func` is an operation that calls its `key=` argument: the builtin
/// `sorted` or `list.sort`, not a user function, whose `key` is an ordinary
/// parameter. Where `locals` is the program-wide set, any binding hides it.
fn sorts(p: &Program, locals: &BTreeSet<String>, func: &Expr) -> bool {
    match &func.kind {
        ExprKind::Name(n) => n == "sorted" && builtin(p, locals, n),
        ExprKind::Attr { value, attr } => {
            attr.name == "sort" && !matches!(p.types.at(value.span), Some(Type::Record(_)))
        }
        _ => false,
    }
}

fn named_closure(func: &Expr) -> bool {
    matches!(&func.kind, ExprKind::Name(c) if c == CLOSURE)
}

/// Pushes what the reached expression `e` runs.
fn edges(p: &Program, locals: &BTreeSet<String>, e: &Expr, todo: &mut Vec<(String, Span)>) {
    let at = e.span;
    let mut push = |n: String| todo.push((n, at));
    match &e.kind {
        ExprKind::Name(n) if p.methods.contains(&method_name(n, "__init__")) => {
            push(method_name(n, "__init__"));
        }
        ExprKind::Attr { value, attr } => match p.types.at(value.span) {
            Some(Type::Record(r)) => push(method_name(r, &attr.name)),
            Some(Type::Var(_)) => {
                let tail = format!(".{}", attr.name);
                p.methods
                    .iter()
                    .filter(|m| m.ends_with(&tail))
                    .for_each(|m| push(m.clone()));
            }
            _ => {}
        },
        ExprKind::Call { func, args } => call(p, locals, e, func, args, &mut push),
        _ => {}
    }
}

/// What a call runs: a def, a closure's def, a `key=` function, the method a
/// rendering call picks, or a candidate for a call through a value.
fn call(
    p: &Program,
    locals: &BTreeSet<String>,
    e: &Expr,
    func: &Expr,
    args: &[crate::ast::Arg],
    push: &mut dyn FnMut(String),
) {
    let keys = args
        .iter()
        .filter(|a| a.name.as_ref().is_some_and(|n| n.name == "key"));
    for a in keys.filter(|_| sorts(p, locals, func)) {
        named(&a.value)
            .filter(|n| p.defs.contains_key(n))
            .into_iter()
            .for_each(|n| push(n.to_string()));
    }
    let ExprKind::Name(n) = &func.kind else {
        return value_call(p, func, args, push);
    };
    if n == CLOSURE {
        return named(e).into_iter().for_each(|d| push(d.to_string()));
    }
    // A parameter or local of the same name hides the def.
    if p.defs.contains_key(n.as_str()) && !bound(p, locals, n) {
        return push(n.clone());
    }
    // A local or module-level name like a builtin hides it: a function value.
    if renders(n) && builtin(p, locals, n) {
        return rendering(p, n == "repr", args, push);
    }
    value_call(p, func, args, push);
}

/// A call through a function value: every value of a compatible signature,
/// or, when the callee is no `Callable` (a generic helper's parameter), of
/// the same positional arity.
fn value_call(p: &Program, func: &Expr, args: &[crate::ast::Arg], push: &mut dyn FnMut(String)) {
    let positional = args.iter().filter(|a| a.name.is_none()).count();
    for (n, t) in &p.values {
        let hit = match (p.types.at(func.span), t) {
            (Some(want @ Type::Func(..)), have) => fits(want, have),
            (Some(Type::Var(_)), Type::Func(ps, _)) => ps.len() == positional,
            _ => false,
        };
        if hit {
            push(n.clone());
        }
    }
}

/// Whether two types may be the same, a type variable matching anything.
fn fits(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Var(_), _) | (_, Type::Var(_)) => true,
        (Type::Func(p, r), Type::Func(q, s)) => {
            p.len() == q.len() && p.iter().zip(q).all(|(x, y)| fits(x, y)) && fits(r, s)
        }
        (Type::List(x), Type::List(y))
        | (Type::Set(x), Type::Set(y))
        | (Type::Optional(x), Type::Optional(y)) => fits(x, y),
        (Type::Dict(k, v), Type::Dict(l, w)) => fits(k, l) && fits(v, w),
        (Type::Tuple(x), Type::Tuple(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(i, j)| fits(i, j))
        }
        _ => a == b,
    }
}

/// Whether `n` names a builtin that renders its arguments.
fn renders(n: &str) -> bool {
    matches!(n, "print" | "str" | "repr") || n == FORMAT
}

fn rendering(p: &Program, repr: bool, args: &[crate::ast::Arg], push: &mut dyn FnMut(String)) {
    for t in args.iter().filter_map(|a| p.types.at(a.value.span)) {
        rendered(t, repr, p.methods, &p.shown)
            .into_iter()
            .for_each(&mut *push);
    }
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

/// The records each dataclass's generated `repr` shows (D133): the record
/// names its field annotations hold, which `write_record` renders in turn.
fn shown(module: &Module) -> HashMap<String, Vec<String>> {
    fn names(t: &crate::ast::TypeExpr, out: &mut Vec<String>) {
        out.push(t.name.name.clone());
        t.args.iter().for_each(|a| names(a, out));
    }
    let recs = module.body.iter().filter_map(|s| match &s.kind {
        StmtKind::Record(r) => Some(r),
        _ => None,
    });
    let mut out = HashMap::new();
    for r in recs {
        // Only a dataclass's generated `repr` shows its fields.
        let explicit = r.methods.iter().any(|m| m.name == "__repr__");
        if r.kind == RecordKind::Plain || explicit {
            continue;
        }
        let mut held = Vec::new();
        let notes = r.fields.iter().filter_map(|f| f.annotation.as_ref());
        notes.for_each(|a| names(a, &mut held));
        out.insert(r.name.name.clone(), held);
    }
    out
}

/// Whether a type a container holds is one no call site fixes here.
fn unresolved(t: &Type) -> bool {
    match t {
        Type::Var(_) => true,
        Type::Optional(i) | Type::List(i) | Type::Set(i) | Type::View(_, i) => unresolved(i),
        Type::Dict(k, v) => unresolved(k) || unresolved(v),
        Type::Tuple(items) => items.iter().any(unresolved),
        _ => false,
    }
}

/// `r` and every record its `repr` reaches through fields.
fn reached(r: &str, shown: &HashMap<String, Vec<String>>, out: &mut BTreeSet<String>) {
    if !out.insert(r.to_string()) {
        return;
    }
    let held = shown.get(r).into_iter().flatten();
    held.for_each(|n| reached(n, shown, out));
}

/// The methods rendering a value of type `t` runs (D147): a record shown
/// directly (through an optional too) runs its `__str__`, else its
/// `__repr__`; `repr`, a record nested in another value, and a record's
/// fields run `__repr__` (generated `repr`s included). A value of no type
/// a call site fixes (a generic helper's parameter) may be any record.
fn rendered(
    t: &Type,
    repr: bool,
    methods: &BTreeSet<String>,
    shown: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let all = |text: bool| -> Vec<String> {
        let ends = |m: &&String| m.ends_with(".__repr__") || (text && m.ends_with(".__str__"));
        methods.iter().filter(ends).cloned().collect()
    };
    let mut reprs = BTreeSet::new();
    let mut out = Vec::new();
    match t {
        Type::Optional(i) => return rendered(i, repr, methods, shown),
        Type::Var(_) => return all(!repr),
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
                out.extend(all(false));
            }
        }
    }
    out.extend(reprs.iter().map(|r| method_name(r, "__repr__")));
    out
}

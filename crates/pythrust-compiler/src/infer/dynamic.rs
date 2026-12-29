//! Where a `dyn` may not go (D278, D280), checked after inference, which
//! already refuses the operations its constraints see: tempered code,
//! tasks, and the uses that need no constraint (a condition, `is`,
//! `str`, an exception's argument).

use crate::ast::{CmpOp, Expr, ExprKind, FuncDef, Mode, Module, Stmt, StmtKind, TypeExpr, UnaryOp};
use crate::diag::Result;

use super::solve::unsupported_dyn;
use super::{builtins, error, scope, Type, Types};

pub(super) fn check(module: &Module, defs: &[&FuncDef], types: &Types) -> Result<()> {
    uses(&module.body, types)?;
    for f in defs {
        uses(&f.body, types)?;
        if f.mode == Mode::Tempered {
            tempered(f, types)?;
        }
    }
    tasks(module, defs, types)
}

fn is_dyn(types: &Types, e: &Expr) -> bool {
    types.at(e.span) == Some(&Type::Dyn)
}

fn holds_dyn(types: &Types, e: &Expr) -> bool {
    types.at(e.span).is_some_and(Type::holds_dyn)
}

/// Refuses `what` the first of `operands` that is a `dyn`.
fn refuse<'a>(
    what: &str,
    operands: impl IntoIterator<Item = &'a Expr>,
    types: &Types,
) -> Result<()> {
    match operands.into_iter().find(|e| is_dyn(types, e)) {
        Some(e) => Err(error(e.span, unsupported_dyn(what))),
        None => Ok(()),
    }
}

/// The conditions a statement tests.
fn conditions(s: &Stmt) -> Vec<&Expr> {
    match &s.kind {
        StmtKind::While { branch, .. } => vec![&branch.test],
        StmtKind::If { branch, elifs, .. } => std::iter::once(branch)
            .chain(elifs)
            .map(|b| &b.test)
            .collect(),
        _ => Vec::new(),
    }
}

fn uses(block: &[Stmt], types: &Types) -> Result<()> {
    let mut tests = Vec::new();
    scope::walk(block, &mut |s| tests.extend(conditions(s)));
    refuse("testing", tests, types)?;
    for e in scope::exprs(block) {
        operation(e, types)?;
    }
    Ok(())
}

fn operation(e: &Expr, types: &Types) -> Result<()> {
    match &e.kind {
        ExprKind::Unary {
            op: UnaryOp::Not,
            operand,
        } => refuse("`not` on", [&**operand], types),
        ExprKind::Logical { left, right, .. } => {
            refuse("`and`/`or` on", [&**left, &**right], types)
        }
        ExprKind::IfExp { test, .. } => refuse("testing", [&**test], types),
        ExprKind::Comp { clauses, .. } => {
            refuse("testing", clauses.iter().flat_map(|c| &c.ifs), types)
        }
        ExprKind::Compare { left, rest } => {
            let identity = rest
                .iter()
                .any(|(op, _)| matches!(op, CmpOp::Is | CmpOp::IsNot));
            let operands = std::iter::once(&**left).chain(rest.iter().map(|(_, x)| x));
            match identity {
                true => refuse("`is` on", operands, types),
                false => Ok(()),
            }
        }
        ExprKind::Call { func, args } => {
            python_args(func, args.iter().map(|a| &a.value), types)?;
            call(func, args.iter().map(|a| &a.value), types)
        }
        _ => Ok(()),
    }
}

/// What a Python object's method takes crosses into Python (D244).
fn python_args<'a>(func: &Expr, args: impl Iterator<Item = &'a Expr>, types: &Types) -> Result<()> {
    let ExprKind::Attr { value, .. } = &func.kind else {
        return Ok(());
    };
    if !is_dyn(types, value) {
        return Ok(());
    }
    for arg in args {
        if let Some(t) = types.at(arg.span).filter(|t| !t.crosses_to_python()) {
            let msg = format!("`{t}` does not cross into Python");
            return Err(error(arg.span, msg));
        }
    }
    Ok(())
}

/// Builtins that would read a `dyn` without a constraint saying so.
fn call<'a>(func: &Expr, mut args: impl Iterator<Item = &'a Expr>, types: &Types) -> Result<()> {
    let ExprKind::Name(name) = &func.kind else {
        return Ok(());
    };
    if types.func(name).is_some() {
        return Ok(());
    }
    if matches!(name.as_str(), "str" | "bool") || builtins::is_exception(name) {
        return refuse(&format!("`{name}` of"), args, types);
    }
    if matches!(name.as_str(), "any" | "all") {
        if let Some(e) = args.find(|e| holds_dyn(types, e)) {
            let msg = unsupported_dyn(&format!("`{name}` over"));
            return Err(error(e.span, msg));
        }
    }
    Ok(())
}

/// Whether the annotation `t` writes `dyn` anywhere.
fn writes_dyn(t: &TypeExpr) -> bool {
    t.name.name == "dyn" || t.args.iter().any(writes_dyn)
}

/// D1: tempered code has no `dyn`.
fn tempered(f: &FuncDef, types: &Types) -> Result<()> {
    let refused = |span| {
        let msg = format!("tempered `{}` can't use `dyn`", f.name.name);
        Err(error(span, msg))
    };
    let params = f.params.iter().filter_map(|p| p.annotation.as_ref());
    let mut written: Vec<&TypeExpr> = params.chain(&f.returns).collect();
    written.extend(scope::annotated(&f.body).into_iter().map(|(_, t)| t));
    if let Some(t) = written.into_iter().find(|t| writes_dyn(t)) {
        return refused(t.span);
    }
    match scope::exprs(&f.body)
        .into_iter()
        .find(|e| holds_dyn(types, e))
    {
        Some(e) => refused(e.span),
        None => Ok(()),
    }
}

/// A `dyn` is not shared between tasks (D245, D278): none goes to a task
/// or comes back from one.
fn tasks(module: &Module, defs: &[&FuncDef], types: &Types) -> Result<()> {
    let every = defs
        .iter()
        .flat_map(|f| scope::exprs(&f.body))
        .chain(scope::exprs(&module.body));
    for e in every {
        let ExprKind::Call { func, args } = &e.kind else {
            continue;
        };
        let ExprKind::Attr { attr, .. } = &func.kind else {
            continue;
        };
        if !matches!(attr.name.as_str(), "submit" | "map") {
            continue;
        }
        let Some(ExprKind::Name(task)) = args.first().map(|a| &a.value.kind) else {
            continue;
        };
        let shared = types
            .func(task)
            .is_some_and(|sig| sig.ret.holds_dyn() || sig.params.iter().any(|p| p.ty.holds_dyn()));
        if shared {
            let msg = "a `dyn` is not shared between tasks; convert it first".to_string();
            return Err(error(e.span, msg));
        }
    }
    Ok(())
}

//! Generator defs for ownership (step 7-2, D297, D301): the suspended
//! frame is a party like a task. It holds every heap parameter the body
//! uses from the call, so each is `owned` (A8), and what the call returns
//! may alias it: what the caller then changes through another name is the
//! D4 error in tempered code, as for any kept list.
//!
//! The analysis lowers a generator as a function returning the list of
//! what it yields ([`crate::lower`]); this module adds what the frame
//! keeps beyond that list.

use std::collections::BTreeMap;

use super::{holds_list, source, strs, Mode, Summary};
use crate::ast::{ExprKind, FuncDef, Module, StmtKind};
use crate::diag::Diagnostic;
use crate::infer::scope;
use crate::ir::{Func, Program};

/// Per generator def of `module`, by name, which parameters its body uses.
pub(super) fn held(module: &Module) -> BTreeMap<String, Vec<bool>> {
    let defs = module.body.iter().filter_map(|s| match &s.kind {
        StmtKind::FuncDef(f) if f.is_generator() => Some(f),
        _ => None,
    });
    defs.map(|f| (f.name.name.clone(), used(f))).collect()
}

/// For each parameter of `f`, whether its body names it.
fn used(f: &FuncDef) -> Vec<bool> {
    let names: Vec<&str> = scope::exprs(&f.body)
        .into_iter()
        .filter_map(|e| match &e.kind {
            ExprKind::Name(n) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    let named = |p: &crate::ast::Param| names.contains(&p.name.name.as_str());
    f.params.iter().map(named).collect()
}

/// Raises `summary` of generator instance `func`: each used heap
/// parameter is kept by the frame, and may be in what the call returns.
pub(super) fn hold(program: &Program, func: &Func, used: &[bool], summary: &mut Summary) {
    let params = func.params.iter().zip(&mut summary.params).zip(used);
    for ((local, param), used) in params {
        if !used {
            continue;
        }
        let ty = func.locals[local.0];
        if holds_list(program, ty) {
            param.mode = Mode::Owned;
            param.result_aliases = true;
        }
        if strs::holds_str(&source(program, ty)) {
            param.strs.kept = true;
        }
    }
}

/// D3's message for a generator def says what it does: it yields.
pub(super) fn yielding(
    module: &Module,
    mut aliasing: BTreeMap<String, Diagnostic>,
) -> BTreeMap<String, Diagnostic> {
    let defs = module.body.iter().filter_map(|s| match &s.kind {
        StmtKind::FuncDef(f) if f.is_generator() => Some(f.name.name.as_str()),
        _ => None,
    });
    for name in defs {
        if let Some(d) = aliasing.get_mut(name) {
            d.message = d.message.replacen(" returns ", " yields ", 1);
        }
    }
    aliasing
}

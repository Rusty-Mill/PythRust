//! Nested `def` and closures that capture (step 6-3a, D200-D203): each
//! nested def is lifted to a hidden top-level def, as a lambda is (D195),
//! and each name its body or a lambda's reads from the enclosing function
//! becomes a leading parameter, passed by every call of the closure. So
//! inference, ownership, `raises`, `run` and lowering see ordinary defs.
//!
//! By reference as CPython, staged: a captured name is bound once in its
//! function, before the closure, so a closure can take its value as an
//! argument and never sees it change or unbound (D200, D204). A
//! closure is only called by name; its value escaping, which needs cells,
//! is the named error of step 6-3b-2.
//!
//! A def below the top of a body (in an `if`, loop, `try`, `with`) is the
//! assignment `g = <hidden def>` to an ordinary local (D215 (7)).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::{error, Parser};
use crate::ast::{
    comp_name, source_name, Arg, Block, Expr, ExprKind, FuncDef, Ident, Mode, Param, ParamMode,
    Stmt, StmtKind, Target, TargetKind, CELL, CLOSURE,
};
use crate::diag::Result;
use crate::infer::scope;
use crate::span::Span;

/// The names each closure takes first, by the closure's hidden name.
type Captures = BTreeMap<String, Vec<String>>;

impl Parser<'_> {
    /// Closes the function that owns `body`: lifts its nested defs, then
    /// gives the closures lifted since `start` their captures.
    pub(super) fn close_function(
        &mut self,
        mode: Mode,
        params: &[Param],
        body: &mut Block,
        start: usize,
    ) -> Result<()> {
        check_nonlocal_order(params, body)?;
        let (nested, in_blocks) = extract(body, &self.lifted[start..])?;
        reject_def_of_nonlocal(nested.iter().chain(&in_blocks), body)?;
        reject_except_of_nonlocal(body)?;
        if !self.in_func {
            reject_nonlocal(body)?;
        }
        if mode == Mode::Tempered {
            if let Some(def) = in_blocks.first() {
                return Err(error(def.span, TEMPERED));
            }
        }
        let own = declared_nonlocal(body);
        let mut bound = scope::assigned(body);
        bound.extend(params.iter().map(|p| p.name.name.clone()));
        // A name this function declares `nonlocal` is not its own variable.
        bound.retain(|n| !own.contains(n));
        let mut names = BTreeMap::new();
        let mut declared: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut forwarded: Vec<Ident> = Vec::new();
        // A def in a block is a variable `g` bound to its hidden def: it
        // is lifted but its source name is not renamed (D215 (7)).
        let all = nested
            .into_iter()
            .map(|d| (d, true))
            .chain(in_blocks.into_iter().map(|d| (d, false)));
        for (mut def, direct) in all {
            def.mode = mode;
            let hidden = comp_name(&def.name.name, def.span.start);
            let (shared, outward) = nonlocals(&def, &bound);
            declared.insert(hidden.clone(), shared);
            forwarded.extend(outward);
            if direct {
                names.insert(def.name.name.clone(), hidden.clone());
            }
            def.name.name = hidden;
            self.lifted.push(Stmt {
                span: def.span,
                kind: StmtKind::FuncDef(def),
            });
        }
        if let Some(clash) = names.keys().find(|n| bound.contains(*n)) {
            let msg = format!("`{clash}` is a nested `def` and also assigned or a parameter");
            return Err(error(span_of(body, clash), msg));
        }
        if let Some(first) = forwarded.first() {
            if !self.in_func {
                let msg = format!(
                    "no binding for nonlocal `{}` found in the enclosing function",
                    first.name
                );
                return Err(error(first.span, msg));
            }
            // A name of a function further out: this one forwards the cell.
            // Placed first, so no use or binding of it comes before.
            let at = Span { start: 0, end: 0 };
            body.insert(
                0,
                Stmt {
                    kind: StmtKind::Nonlocal(forwarded.clone()),
                    span: at,
                },
            );
        }
        let lifted = &mut self.lifted[start..];
        rename(body, lifted, &names);
        let captures = captures(lifted, &bound, &declared);
        let celled = check_captures(&captures, &declared, &own, body, params, lifted)?;
        reject_del(body, &celled, &own)?;
        add_captures(body, lifted, &captures, &celled, mode)
    }
}

/// The names `def` declares `nonlocal`, which are captured as cells, and the
/// ones of them that `bound` (the enclosing function's bindings) lacks: they
/// belong to a function further out, so the enclosing function forwards them.
fn nonlocals(def: &FuncDef, bound: &BTreeSet<String>) -> (Vec<String>, Vec<Ident>) {
    let (mut out, mut forwarded) = (Vec::new(), Vec::new());
    scope::walk(&def.body, &mut |s| {
        let StmtKind::Nonlocal(names) = &s.kind else {
            return;
        };
        for n in names {
            if !bound.contains(&n.name) {
                forwarded.push(n.clone());
            }
            out.push(n.name.clone());
        }
    });
    (out, forwarded)
}

/// Checks each `nonlocal` of a function's own source `body` (before its
/// nested defs are lifted and captures inserted): the name is no parameter,
/// and is neither read nor bound earlier in the function, as in Python.
fn check_nonlocal_order(params: &[Param], body: &Block) -> Result<()> {
    let own = declared_nonlocal(body);
    let mut clash = None;
    scope::walk(body, &mut |s| {
        // Python refuses an annotation on a nonlocal name, in either order.
        if let (StmtKind::AnnAssign { target, .. }, None) = (&s.kind, &clash) {
            if own.contains(&target.name) {
                let msg = format!("annotated name `{}` can't be nonlocal", target.name);
                clash = Some((target.span, msg));
            }
        }
    });
    scope::walk(body, &mut |s| {
        let StmtKind::Nonlocal(names) = &s.kind else {
            return;
        };
        for n in names {
            if clash.is_none() {
                clash = nonlocal_clash(params, body, n, s.span.start);
            }
        }
    });
    match clash {
        Some((span, msg)) => Err(error(span, msg)),
        None => Ok(()),
    }
}

/// Why `n`, declared `nonlocal` at `at`, is refused. A comprehension's own
/// scope does not count, but its first iterable is read here; a nested
/// def's name is bound here, its body is not read here.
fn nonlocal_clash(params: &[Param], body: &Block, n: &Ident, at: usize) -> Option<(Span, String)> {
    let name = &n.name;
    if params.iter().any(|p| &p.name.name == name) {
        return Some((n.span, format!("name `{name}` is parameter and nonlocal")));
    }
    let all = scope::exprs(body);
    let own_scope = |e: &Expr| {
        !all.iter().any(|c| {
            let ExprKind::Comp { clauses, .. } = &c.kind else {
                return false;
            };
            let inside = |outer: Span| outer.start <= e.span.start && e.span.end <= outer.end;
            inside(c.span) && !clauses.first().is_some_and(|f| inside(f.iter.span))
        })
    };
    let used = all.iter().any(|e| {
        matches!(&e.kind, ExprKind::Name(x) if x == name)
            && e.span.start < e.span.end
            && e.span.end <= at
            && own_scope(e)
    });
    if used {
        return Some((
            n.span,
            format!("name `{name}` is used prior to nonlocal declaration"),
        ));
    }
    let mut bound = false;
    scope::walk(body, &mut |s| {
        let def_name = matches!(&s.kind, StmtKind::FuncDef(d) if d.name.name == *name);
        bound |= (s.span.end <= at && (def_name || bindings(s).contains(name)))
            || header_binds(s, name, at);
    });
    bound.then(|| {
        (
            n.span,
            format!("name `{name}` is assigned to before nonlocal declaration"),
        )
    })
}

/// A nested `def` of a name the function declares `nonlocal` would replace
/// the shared variable; the lifted def makes no such store (step 6-3b-2b).
fn reject_def_of_nonlocal<'a>(
    nested: impl Iterator<Item = &'a FuncDef>,
    body: &Block,
) -> Result<()> {
    let own = declared_nonlocal(body);
    match nested.into_iter().find(|d| own.contains(&d.name.name)) {
        Some(d) => Err(error(
            d.name.span,
            format!(
                "a nested `def {}` cannot bind a `nonlocal` name yet (not supported yet)",
                d.name.name
            ),
        )),
        None => Ok(()),
    }
}

/// An `except ... as` of a `nonlocal` name would unbind the shared variable
/// when the handler ends; the cell cannot be empty yet (step 6-3b-2b).
fn reject_except_of_nonlocal(body: &Block) -> Result<()> {
    let own = declared_nonlocal(body);
    let mut bad: Option<Ident> = None;
    scope::walk(body, &mut |s| {
        let StmtKind::Try { handlers, .. } = &s.kind else {
            return;
        };
        let hit = handlers.iter().filter_map(|h| h.binding.as_ref());
        if let (Some(b), None) = (hit.into_iter().find(|b| own.contains(&b.name)), &bad) {
            bad = Some(b.clone());
        }
    });
    match bad {
        Some(b) => Err(error(
            b.span,
            format!(
                "`except ... as {}` would unbind a `nonlocal` name after the handler; that \
                 needs cells that may be unbound (not supported yet)",
                b.name
            ),
        )),
        None => Ok(()),
    }
}

/// The names `body` itself declares `nonlocal`.
fn declared_nonlocal(body: &Block) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    scope::walk(body, &mut |s| {
        if let StmtKind::Nonlocal(names) = &s.kind {
            out.extend(names.iter().map(|n| n.name.clone()));
        }
    });
    out
}

/// A `nonlocal` in a function no function encloses.
fn reject_nonlocal(body: &Block) -> Result<()> {
    let mut bad = None;
    scope::walk(body, &mut |s| {
        if let (StmtKind::Nonlocal(names), None) = (&s.kind, &bad) {
            bad = names.first().cloned();
        }
    });
    match bad {
        Some(n) => Err(error(
            n.span,
            format!(
                "no binding for nonlocal `{}` found in the enclosing function",
                n.name
            ),
        )),
        None => Ok(()),
    }
}

/// The error for a `del` of a name no closure captures (D215 (6)).
pub(super) const DEL_NAME: &str = "`del` of a name is not supported yet";

/// Refuses each `del NAME` in `body` of a name that is not a cell (`celled`):
/// only a captured name's cell can be emptied, and a `nonlocal` name of the
/// function is the enclosing function's, so it cannot be deleted here.
fn reject_del(body: &Block, celled: &BTreeSet<String>, own: &BTreeSet<String>) -> Result<()> {
    let mut bad: Option<(Span, String)> = None;
    scope::walk(body, &mut |s| {
        let StmtKind::DelName(n) = &s.kind else {
            return;
        };
        let msg = match (own.contains(&n.name), celled.contains(&n.name)) {
            (true, _) => format!(
                "`del` of the `nonlocal` name `{}` is not supported yet",
                n.name
            ),
            (false, false) => DEL_NAME.to_string(),
            (false, true) => return,
        };
        bad.get_or_insert((n.span, msg));
    });
    bad.map_or(Ok(()), |(at, msg)| Err(error(at, msg)))
}

const TEMPERED: &str =
    "a `def` in a block of a tempered function is not supported yet (step 6-3b-2c)";
const TEMPERED_VALUE: &str =
    "a tempered function cannot make a closure value yet; call the closure by name";

/// The nested defs of `body`, taken out of it: those at the top that are
/// only called, and the rest, which become the assignment `g = <hidden
/// def>` where they stood (D215 (7)), CPython's meaning: a def in a block,
/// one that names itself as a value, and one used before its `def` or by an
/// earlier sibling (D215 (8)), whose name is then a cell.
fn extract(body: &mut Block, lifted: &[Stmt]) -> Result<(Vec<FuncDef>, Vec<FuncDef>)> {
    let mut top = Vec::new();
    let mut rest = Vec::new();
    for stmt in std::mem::take(body) {
        match stmt.kind {
            StmtKind::FuncDef(def) => {
                top.push((rest.len(), def));
                rest.push(Stmt {
                    kind: StmtKind::Pass,
                    ..stmt
                });
            }
            kind => rest.push(Stmt { kind, ..stmt }),
        }
    }
    let mut block = Vec::new();
    lift_in_blocks(&mut rest, &mut block);
    let values = value_defs(&rest, &top, &block, lifted);
    let mut direct = Vec::new();
    let mut dropped = BTreeSet::new();
    for (at, def) in top {
        if values.contains(&def.name.name) {
            rest[at].kind = assign_of(&def);
            block.push(def);
        } else {
            dropped.insert(at);
            direct.push(def);
        }
    }
    *body = rest
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !dropped.contains(i))
        .map(|(_, s)| s)
        .collect();
    for def in direct.iter().chain(&block) {
        if let Some(p) = def.params.iter().find(|p| p.default.is_some()) {
            let msg = "a nested `def` with a default is not supported yet";
            return Err(error(p.span, msg));
        }
    }
    Ok((direct, block))
}

/// The top-level defs that must be variables: each reads its own name other
/// than to call it, or is read before its `def` starts, in `rest` or in
/// another def's or lambda's body (names it binds itself are not counted).
fn value_defs(
    rest: &Block,
    top: &[(usize, FuncDef)],
    block: &[FuncDef],
    lifted: &[Stmt],
) -> BTreeSet<String> {
    let starts: BTreeMap<&str, usize> = top
        .iter()
        .map(|(_, d)| (d.name.name.as_str(), d.span.start))
        .collect();
    let mut found = BTreeSet::new();
    let mut note = |uses: Vec<(String, Span, bool)>, owner: Option<&FuncDef>| {
        let shadows = owner.map(|d| {
            let mut own = scope::assigned(&d.body);
            own.extend(d.params.iter().map(|p| p.name.name.clone()));
            own
        });
        for (n, span, called) in uses {
            let Some(start) = starts.get(n.as_str()) else {
                continue;
            };
            if shadows.as_ref().is_some_and(|s| s.contains(&n)) {
                continue;
            }
            let own_name = owner.is_some_and(|d| d.span.start == *start);
            if (own_name && !called) || (!own_name && span.start < *start) {
                found.insert(n);
            }
        }
    };
    note(name_uses_in(rest), None);
    // Lambdas already lifted from `rest` read names as it does (D215 (8)).
    let lambdas = lifted.iter().filter_map(|s| match &s.kind {
        StmtKind::FuncDef(d) => Some(d),
        _ => None,
    });
    for def in top.iter().map(|(_, d)| d).chain(block).chain(lambdas) {
        note(name_uses_in(&def.body), Some(def));
    }
    found
}

/// Each name read in `block`, with its span and whether it is called.
fn name_uses_in(block: &Block) -> Vec<(String, Span, bool)> {
    let mut copy = block.clone();
    let mut callees = HashSet::new();
    let mut uses = Vec::new();
    walk_mut(&mut copy, &mut |e: &mut Expr| match &e.kind {
        ExprKind::Call { func, .. } => {
            callees.insert(func.span);
        }
        ExprKind::Name(n) => uses.push((n.clone(), e.span)),
        _ => {}
    });
    uses.into_iter()
        .map(|(n, span)| (n, span, callees.contains(&span)))
        .collect()
}

/// The assignment `name = <hidden name>` that stands for `def`.
fn assign_of(def: &FuncDef) -> StmtKind {
    let at = def.name.span;
    StmtKind::Assign {
        target: Target {
            kind: TargetKind::Name(def.name.name.clone()),
            span: at,
        },
        value: Expr {
            kind: ExprKind::Name(comp_name(&def.name.name, def.span.start)),
            span: at,
        },
    }
}

/// Replaces each `def` below the top of `block` with `name = <hidden name>`,
/// collecting the defs; the hidden name is the one the lift gives (D195).
fn lift_in_blocks(block: &mut Block, out: &mut Vec<FuncDef>) {
    for stmt in block.iter_mut() {
        for child in super::class::children_mut(&mut stmt.kind) {
            lift_in_blocks(child, out);
        }
        if !matches!(stmt.kind, StmtKind::FuncDef(_)) {
            continue;
        }
        let StmtKind::FuncDef(def) = std::mem::replace(&mut stmt.kind, StmtKind::Pass) else {
            continue;
        };
        stmt.kind = assign_of(&def);
        out.push(def);
    }
}

/// The span of the first use of `name` in `body`, else of the body.
fn span_of(body: &Block, name: &str) -> Span {
    let uses = scope::exprs(body);
    let at = uses
        .into_iter()
        .find(|e| matches!(&e.kind, ExprKind::Name(n) if n == name));
    at.map_or_else(
        || body.first().map_or(Span { start: 0, end: 0 }, |s| s.span),
        |e| e.span,
    )
}

fn lifted_span(lifted: &[Stmt], name: &str) -> Span {
    let def = lifted.iter().find_map(|s| match &s.kind {
        StmtKind::FuncDef(d) if d.name.name == name => Some(d.span),
        _ => None,
    });
    def.unwrap_or(Span { start: 0, end: 0 })
}

/// Renames each nested def's source name to its hidden one in `body` and
/// the closures, where nothing local shadows it. `extract` made a variable
/// of every def read before it starts (D215 (8)), so none is renamed early.
fn rename(body: &mut Block, lifted: &mut [Stmt], names: &BTreeMap<String, String>) {
    if names.is_empty() {
        return;
    }
    let none = BTreeSet::new();
    rename_in(body, names, &none);
    for stmt in lifted.iter_mut() {
        let StmtKind::FuncDef(def) = &mut stmt.kind else {
            continue;
        };
        let mut shadows = scope::assigned(&def.body);
        shadows.extend(def.params.iter().map(|p| p.name.name.clone()));
        rename_in(&mut def.body, names, &shadows);
    }
}

fn rename_in(block: &mut Block, names: &BTreeMap<String, String>, shadows: &BTreeSet<String>) {
    walk_mut(block, &mut |e: &mut Expr| {
        let ExprKind::Name(n) = &mut e.kind else {
            return;
        };
        match names.get(n.as_str()) {
            Some(hidden) if !shadows.contains(n.as_str()) => *n = hidden.clone(),
            _ => {}
        }
    });
}

/// What each closure of `lifted` takes: the names of `bound` it reads,
/// and those of the closures it calls, to a fixed point.
fn captures(
    lifted: &[Stmt],
    bound: &BTreeSet<String>,
    declared: &BTreeMap<String, Vec<String>>,
) -> Captures {
    let defs: Vec<&FuncDef> = lifted
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::FuncDef(d) => Some(d),
            _ => None,
        })
        .collect();
    let hidden: BTreeSet<&str> = defs.iter().map(|d| d.name.name.as_str()).collect();
    let mut direct: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut calls: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for d in &defs {
        let uses: BTreeSet<&str> = scope::name_uses(d).into_iter().map(|(n, _)| n).collect();
        let reads = uses.iter().filter(|n| bound.contains(**n));
        let nonlocal = declared.get(&d.name.name).into_iter().flatten().cloned();
        direct.insert(
            &d.name.name,
            reads.map(|n| n.to_string()).chain(nonlocal).collect(),
        );
        let callees = uses.iter().filter(|n| hidden.contains(**n));
        calls.insert(&d.name.name, callees.copied().collect());
    }
    let mut taken = direct.clone();
    let mut changed = true;
    while changed {
        changed = false;
        for (d, callees) in &calls {
            let inherited: Vec<String> = callees
                .iter()
                .flat_map(|c| taken[c].iter().cloned())
                .collect();
            let mine = taken.get_mut(d).into_iter().next();
            if let Some(mine) = mine {
                let before = mine.len();
                mine.extend(inherited);
                changed |= mine.len() > before;
            }
        }
    }
    taken
        .into_iter()
        .map(|(d, names)| (d.to_string(), names.into_iter().collect()))
        .collect()
}

/// Which captured names live in cells (D209, D215): one rebound after the
/// closure, declared `nonlocal` by some closure, or bound later or only
/// conditionally (it may be unbound when read). Any other is captured by
/// value.
fn check_captures(
    captures: &Captures,
    declared: &BTreeMap<String, Vec<String>>,
    own: &BTreeSet<String>,
    body: &Block,
    params: &[Param],
    lifted: &[Stmt],
) -> Result<BTreeSet<String>> {
    let mut count = binding_counts(body, params);
    count.retain(|n, _| !own.contains(n));
    let mut celled: BTreeSet<String> = declared.values().flatten().cloned().collect();
    for (closure, names) in captures {
        let at = lifted_span(lifted, closure);
        celled.extend(
            names
                .iter()
                .filter(|n| count.get(*n).is_some_and(|c| *c > 1))
                .cloned(),
        );
        // A name bound later or only conditionally may be unbound when the
        // closure reads it (D215): it is a cell too.
        // A comprehension's variable is rebound by each pass, and the
        // closures made in it see its last value (D216 (2)).
        celled.extend(
            names
                .iter()
                .filter(|n| source_name(n) != n.as_str())
                .cloned(),
        );
        let is_param = |n: &str| params.iter().any(|p| p.name.name == n);
        celled.extend(
            names
                .iter()
                .filter(|n| count.contains_key(*n) && !is_param(n))
                .filter(|n| !assigned_before(body, n, at.start))
                .cloned(),
        );
    }
    Ok(celled)
}

/// How many times each name of the function is bound, counting twice a
/// binding that may run again or always rebinds (D204): one in a loop's
/// body, a `for` target, a `with ... as` and an `except ... as`.
fn binding_counts(body: &Block, params: &[Param]) -> BTreeMap<String, usize> {
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for p in params {
        *count.entry(p.name.name.clone()).or_default() += 1;
    }
    scope::walk_looped(body, false, &mut |s, looped| {
        let always = matches!(
            s.kind,
            StmtKind::For { .. }
                | StmtKind::With { .. }
                | StmtKind::Try { .. }
                | StmtKind::DelName(_)
        );
        let weight = if looped || always { 2 } else { 1 };
        for name in bindings(s) {
            *count.entry(name).or_default() += weight;
        }
    });
    count
}

/// Whether a top-level assignment of `body` that ends before `start`
/// binds `name`: one holding the closure binds only after it is made.
fn assigned_before(body: &Block, name: &str, start: usize) -> bool {
    in_loop_of(body, name, start)
        || body.iter().filter(|s| s.span.end <= start).any(|s| {
            let mut out = BTreeSet::new();
            match &s.kind {
                StmtKind::Assign { target, .. } => scope::target_names(target, &mut out),
                StmtKind::AnnAssign { target, .. } => {
                    out.insert(target.name.clone());
                }
                _ => {}
            }
            out.contains(name)
        })
}

/// Whether `start` is inside the body of a `for` whose target binds `name`:
/// the target is bound by then, and rebinds each turn (a late-binding cell).
fn in_loop_of(body: &Block, name: &str, start: usize) -> bool {
    let mut found = false;
    scope::walk(body, &mut |s| {
        let StmtKind::For { target, body, .. } = &s.kind else {
            return;
        };
        let inside = body.first().is_some_and(|b| b.span.start <= start)
            && body.last().is_some_and(|b| start < b.span.end);
        let mut out = BTreeSet::new();
        scope::target_names(target, &mut out);
        found |= inside && out.contains(name);
    });
    found
}

/// Whether the header of compound statement `s`, which holds `at`, binds
/// `name` before it: a `for` target, a `with ... as` or an `except ... as`.
fn header_binds(s: &Stmt, name: &str, at: usize) -> bool {
    match &s.kind {
        StmtKind::For { target, .. } => {
            let mut out = BTreeSet::new();
            scope::target_names(target, &mut out);
            out.contains(name) && target.span.end <= at
        }
        StmtKind::With { binding, .. } => binding.name == name && binding.span.end <= at,
        StmtKind::Try { handlers, .. } => handlers
            .iter()
            .filter_map(|h| h.binding.as_ref())
            .any(|b| b.name == name && b.span.end <= at),
        _ => false,
    }
}

/// The names a statement binds, each time it does.
fn bindings(s: &Stmt) -> Vec<String> {
    let mut out = BTreeSet::new();
    match &s.kind {
        StmtKind::Assign { target, .. }
        | StmtKind::AugAssign { target, .. }
        | StmtKind::For { target, .. } => scope::target_names(target, &mut out),
        StmtKind::AnnAssign { target, .. } => {
            out.insert(target.name.clone());
        }
        StmtKind::With { binding, .. } | StmtKind::DelName(binding) => {
            out.insert(binding.name.clone());
        }
        StmtKind::Try { handlers, .. } => {
            out.extend(
                handlers
                    .iter()
                    .filter_map(|h| h.binding.as_ref())
                    .map(|b| b.name.clone()),
            );
        }
        _ => {}
    }
    out.into_iter().collect()
}

/// Gives each closure its captures as leading parameters, and passes them
/// at every call of it in `body` and the closures. A closure that takes
/// some and is used other than called is the error of step 6-3b.
/// An existing `<closure>(def, inner..)` whose def gained outer captures: splice
/// them in front of the inner ones (the hidden def's parameter order) rather
/// than wrapping the def operand again.
fn widen_closure(
    args: &mut Vec<Arg>,
    captures: &Captures,
    celled: &BTreeSet<String>,
    callees: &mut HashSet<Span>,
) {
    let Some(first) = args.first() else {
        return;
    };
    let ExprKind::Name(h) = &first.value.kind else {
        return;
    };
    let Some(names) = captures.get(h.as_str()).filter(|c| !c.is_empty()) else {
        return;
    };
    callees.insert(first.value.span);
    let at = first.value.span.start + 1 + args.len();
    let extra: Vec<Arg> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            capture_arg(
                n,
                Span {
                    start: at + i,
                    end: at + i,
                },
                celled,
            )
        })
        .collect();
    args.splice(1..1, extra);
}

fn add_captures(
    body: &mut Block,
    lifted: &mut [Stmt],
    captures: &Captures,
    celled: &BTreeSet<String>,
    mode: Mode,
) -> Result<()> {
    let mut failed = None;
    let mut callees: HashSet<Span> = HashSet::new();
    let mut go = |e: &mut Expr| match &mut e.kind {
        ExprKind::Call { func, args } => {
            if let (ExprKind::Attr { attr, .. }, Some(first)) = (&func.kind, args.first()) {
                let task = matches!(attr.name.as_str(), "submit" | "map");
                let taken = match &first.value.kind {
                    ExprKind::Name(h) => captures.get(h.as_str()).filter(|c| !c.is_empty()),
                    _ => None,
                };
                // `submit` of a closure passes its captures as the task's
                // leading arguments, so rule 4 sees them as any argument
                // (D203, step 6-3d). A cell, and `map`, stay refused.
                let by_value = attr.name == "submit"
                    && taken.is_some_and(|c| !c.iter().any(|n| celled.contains(n)));
                if by_value {
                    widen_closure(args, captures, celled, &mut callees);
                    return;
                }
                if let (true, Some(name), None) = (task, taken.and_then(|c| c.first()), &failed) {
                    let msg = format!(
                        "a task function cannot use `{name}` from the enclosing function; \
                         pass it as an argument"
                    );
                    failed = Some((first.value.span, msg));
                }
            }
            let ExprKind::Name(h) = &func.kind else {
                return;
            };
            if h == CLOSURE {
                widen_closure(args, captures, celled, &mut callees);
                return;
            }
            let Some(names) = captures.get(h.as_str()) else {
                return;
            };
            callees.insert(func.span);
            let at = func.span.start;
            let extra: Vec<Arg> = names
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    capture_arg(
                        n,
                        Span {
                            start: at + i,
                            end: at + i,
                        },
                        celled,
                    )
                })
                .collect();
            args.splice(0..0, extra);
        }
        ExprKind::Name(h) => {
            let Some(names) = captures.get(h.as_str()).filter(|c| !c.is_empty()) else {
                return;
            };
            if callees.contains(&e.span) || failed.is_some() {
                return;
            }
            if mode == Mode::Tempered {
                failed = Some((e.span, TEMPERED_VALUE.to_string()));
                return;
            }
            *e = closure_value(h, names, celled, e.span, &mut callees);
        }
        _ => {}
    };
    walk_mut(body, &mut go);
    for stmt in lifted.iter_mut() {
        if let StmtKind::FuncDef(def) = &mut stmt.kind {
            walk_mut(&mut def.body, &mut go);
        }
    }
    if let Some((span, msg)) = failed {
        return Err(error(span, msg));
    }
    for stmt in lifted.iter_mut() {
        let StmtKind::FuncDef(def) = &mut stmt.kind else {
            continue;
        };
        let names = captures.get(def.name.name.as_str()).into_iter().flatten();
        let lead: Vec<Param> = names
            .map(|n| Param {
                mode: ParamMode::Read,
                name: crate::ast::Ident {
                    name: n.clone(),
                    span: def.span,
                },
                annotation: None,
                default: None,
                span: def.span,
            })
            .collect();
        def.params.splice(0..0, lead);
    }
    Ok(())
}

/// The argument that passes captured variable `n`: its value, or its slot
/// when `n` is celled (D209).
fn capture_arg(n: &str, span: Span, celled: &BTreeSet<String>) -> Arg {
    let name = Expr {
        kind: ExprKind::Name(n.to_string()),
        span,
    };
    let value = if celled.contains(n) {
        let func = Expr {
            kind: ExprKind::Name(CELL.to_string()),
            span,
        };
        Expr {
            kind: ExprKind::Call {
                func: Box::new(func),
                args: vec![Arg {
                    name: None,
                    span,
                    value: name,
                }],
            },
            span,
        }
    } else {
        name
    };
    Arg {
        name: None,
        span,
        value,
    }
}

/// The value of closure `h`, which takes `names`, made where it was
/// written at `span` (D205): `<closure>(h, names...)`, a partial
/// application inference, `run` and `build` know by name.
fn closure_value(
    h: &str,
    names: &[String],
    celled: &BTreeSet<String>,
    span: Span,
    seen: &mut HashSet<Span>,
) -> Expr {
    let at = span.start;
    let name = |n: &str, k: usize| {
        let span = Span {
            start: at + k,
            end: at + k,
        };
        Expr {
            kind: ExprKind::Name(n.to_string()),
            span,
        }
    };
    let def = name(h, 1);
    seen.insert(def.span);
    let mut args = vec![Arg {
        name: None,
        span: def.span,
        value: def,
    }];
    args.extend(names.iter().enumerate().map(|(i, n)| {
        let span = Span {
            start: at + 2 + i,
            end: at + 2 + i,
        };
        capture_arg(n, span, celled)
    }));
    Expr {
        kind: ExprKind::Call {
            func: Box::new(name(CLOSURE, 0)),
            args,
        },
        span,
    }
}

/// Where the parser made cells (D209, D214): for each hidden def, its
/// leading parameters that receive a `<cell>` (a capture shared as a
/// box), and for each function the names it hands out as `<cell>(x)`.
/// Lowering boxes those names and parameters (step 6-3c PR 2).
#[derive(Debug, Default, Clone)]
pub struct CellUse {
    /// By def name: the capture positions passed a cell.
    pub captured: BTreeMap<String, BTreeSet<usize>>,
    /// By def name: the names the def passes on as `<cell>(x)`.
    pub owned: BTreeMap<String, BTreeSet<String>>,
}

/// The cells of `module`'s functions.
pub fn cell_use(module: &crate::ast::Module) -> CellUse {
    let mut copy = module.body.clone();
    let mut out = CellUse::default();
    cell_use_in(&mut copy, &mut out);
    out
}

/// The names `def` hands out as `<cell>(x)`, each with where.
pub fn cell_names(def: &crate::ast::FuncDef) -> Vec<(String, Span)> {
    let mut body = def.body.clone();
    let mut out = Vec::new();
    walk_mut(&mut body, &mut |e| {
        if let ExprKind::Call { args, .. } = &e.kind {
            let cells = args
                .iter()
                .filter_map(|a| Some((cell_name(&a.value)?, a.value.span)));
            out.extend(cells.map(|(n, at)| (n.to_string(), at)));
        }
    });
    out
}

fn cell_name(a: &Expr) -> Option<&str> {
    let ExprKind::Call { func, args } = &a.kind else {
        return None;
    };
    let ExprKind::Name(f) = &func.kind else {
        return None;
    };
    match (f == CELL, args.first().map(|a| &a.value.kind)) {
        (true, Some(ExprKind::Name(n))) => Some(n),
        _ => None,
    }
}

fn cell_use_in(block: &mut Block, out: &mut CellUse) {
    for s in block.iter_mut() {
        if let StmtKind::FuncDef(def) = &mut s.kind {
            let owner = def.name.name.clone();
            walk_mut(&mut def.body, &mut |e| {
                let ExprKind::Call { func, args } = &e.kind else {
                    return;
                };
                let ExprKind::Name(callee) = &func.kind else {
                    return;
                };
                let (callee, args) = match (callee.as_str() == CLOSURE, args.split_first()) {
                    (true, Some((head, caps))) => match &head.value.kind {
                        ExprKind::Name(h) => (h.clone(), caps),
                        _ => return,
                    },
                    _ => (callee.clone(), args.as_slice()),
                };
                for (k, a) in args.iter().enumerate() {
                    if let Some(n) = cell_name(&a.value) {
                        out.captured.entry(callee.clone()).or_default().insert(k);
                        out.owned
                            .entry(owner.clone())
                            .or_default()
                            .insert(n.to_string());
                    }
                }
            });
        }
        for child in super::class::children_mut(&mut s.kind) {
            cell_use_in(child, out);
        }
    }
}

/// Calls `f` on every expression of `block`, each before its parts.
pub(super) fn walk_mut(block: &mut [Stmt], f: &mut impl FnMut(&mut Expr)) {
    for s in block {
        for e in own_exprs_mut(&mut s.kind) {
            expr_mut(e, f);
        }
        for child in super::class::children_mut(&mut s.kind) {
            walk_mut(child, f);
        }
    }
}

pub(super) fn expr_mut(e: &mut Expr, f: &mut impl FnMut(&mut Expr)) {
    f(e);
    for part in parts_mut(e) {
        expr_mut(part, f);
    }
}

fn parts_mut(e: &mut Expr) -> Vec<&mut Expr> {
    match &mut e.kind {
        ExprKind::Tuple(items) | ExprKind::List(items) | ExprKind::Set(items) => {
            items.iter_mut().collect()
        }
        ExprKind::Dict(items) => items.iter_mut().flat_map(|(k, v)| [k, v]).collect(),
        ExprKind::Unary { operand, .. } => vec![operand],
        ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
            vec![left, right]
        }
        ExprKind::Compare { left, rest } => std::iter::once(&mut **left)
            .chain(rest.iter_mut().map(|(_, x)| x))
            .collect(),
        ExprKind::IfExp { test, body, orelse } => vec![test, body, orelse],
        ExprKind::Call { func, args } => std::iter::once(&mut **func)
            .chain(args.iter_mut().map(|a| &mut a.value))
            .collect(),
        ExprKind::Subscript { value, index } => vec![value, index],
        ExprKind::Slice {
            value,
            start,
            stop,
            step,
        } => std::iter::once(&mut **value)
            .chain(
                [start, stop, step]
                    .into_iter()
                    .filter_map(|x| x.as_deref_mut()),
            )
            .collect(),
        ExprKind::Attr { value, .. } => vec![value],
        ExprKind::Comp { gather, clauses } => {
            let mut out = Vec::new();
            for c in clauses {
                out.push(&mut c.iter);
                out.extend(c.ifs.iter_mut());
            }
            out.extend(gather.exprs_mut());
            out
        }
        ExprKind::Name(_)
        | ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::None => Vec::new(),
    }
}

/// The expressions a statement holds outside its nested blocks.
fn own_exprs_mut(kind: &mut StmtKind) -> Vec<&mut Expr> {
    match kind {
        StmtKind::Assign { target, value } | StmtKind::AugAssign { target, value, .. } => {
            let mut out = vec![value];
            target_exprs_mut(target, &mut out);
            out
        }
        StmtKind::AnnAssign { value, .. }
        | StmtKind::Expr(value)
        | StmtKind::Raise(value)
        | StmtKind::With { value, .. } => vec![value],
        StmtKind::Return(value) => value.iter_mut().collect(),
        StmtKind::Del { value, index } => vec![value, index],
        StmtKind::If { branch, elifs, .. } => std::iter::once(branch)
            .chain(elifs)
            .map(|b| &mut b.test)
            .collect(),
        StmtKind::While { branch, .. } => vec![&mut branch.test],
        StmtKind::For { target, iter, .. } => {
            let mut out = vec![iter];
            target_exprs_mut(target, &mut out);
            out
        }
        _ => Vec::new(),
    }
}

fn target_exprs_mut<'a>(t: &'a mut Target, out: &mut Vec<&'a mut Expr>) {
    match &mut t.kind {
        TargetKind::Name(_) => {}
        TargetKind::Subscript { value, index } => {
            out.push(value);
            out.push(index);
        }
        TargetKind::Attr { value, .. } => out.push(value),
        TargetKind::Tuple(items) => items.iter_mut().for_each(|i| target_exprs_mut(i, out)),
    }
}

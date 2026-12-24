//! `collections.defaultdict` and `collections.Counter` (card #1917,
//! D234-D236): both are desugared here, once, onto a plain `dict`, so
//! inference, `own`, `run` and `build` see ordinary dict code and
//! nothing new reaches IR.
//!
//! ```text
//! d: defaultdict[str, int] = defaultdict(int)    d: dict[str, int] = {}
//! d[k]                                           d.setdefault(k, 0)
//! d[k] += x                                      d[k] = d.setdefault(k, 0) + x
//! c = Counter(it)                                c = {}; for e in it: c[e] = c.get(e, 0) + 1
//! c[k]                                           c.get(k, 0)
//! del c[k]                                       c.pop(k, 0)
//! ```
//!
//! The dict is one fixed type to every later stage, so a `defaultdict`
//! or `Counter` that flowed anywhere as a value would lose its default.
//! A tracked name is therefore never a value (the no-escape rule,
//! D234): it is the base of a subscript or an allowed method call, an
//! iterable, an `in` operand, a truth test, or the argument of a builtin
//! that reads it and keeps nothing.

use std::collections::{BTreeMap, BTreeSet};

use super::class::children_mut;
use super::closure::expr_mut;
use super::error;
use super::key::{spans, Build};
use crate::ast::{
    comp_name, is_lambda, Arg, BinOp, Block, Branch, CmpOp, CompFor, Expr, ExprKind, FuncDef,
    Gather, Handler, Ident, Module, Param, Stmt, StmtKind, Target, TargetKind, TypeExpr, UnaryOp,
    CLOSURE, COUNT,
};
use crate::diag::Result;
use crate::span::Span;

/// The names `from collections import ...` bound (D234).
#[derive(Default)]
pub(super) struct Names {
    pub(super) default: Option<String>,
    pub(super) counter: Option<String>,
}

impl Names {
    fn is_empty(&self) -> bool {
        self.default.is_none() && self.counter.is_none()
    }

    fn class_of(&self, name: &str) -> Option<Class> {
        match Some(name) {
            n if n == self.default.as_deref() => Some(Class::Default),
            n if n == self.counter.as_deref() => Some(Class::Counter),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    Default,
    Counter,
}

impl Class {
    fn word(self) -> &'static str {
        match self {
            Class::Default => "defaultdict",
            Class::Counter => "Counter",
        }
    }
}

/// A `defaultdict` factory's value (D235).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Zero {
    Int,
    Float,
    Str,
    List,
    Set,
}

const FACTORIES: [(&str, Zero); 5] = [
    ("int", Zero::Int),
    ("float", Zero::Float),
    ("str", Zero::Str),
    ("list", Zero::List),
    ("set", Zero::Set),
];

/// What a name made by `defaultdict(F)` or `Counter(...)` is, and the
/// annotation it was made with (as written, for the rebind check).
#[derive(Clone, PartialEq, Debug)]
struct Tracked {
    class: Class,
    zero: Zero,
    ann: Option<String>,
}

/// The names one function (or the module) binds: the tracked ones, and
/// every other.
#[derive(Default)]
struct Scope {
    tracked: BTreeMap<String, Tracked>,
    first: BTreeMap<String, Span>,
    plain: BTreeSet<String>,
}

impl Scope {
    fn rebound(name: &str, class: Class, span: Span) -> crate::diag::Diagnostic {
        let msg = format!(
            "`{name}` is a `{}` and cannot be rebound to another value",
            class.word()
        );
        error(span, msg)
    }

    fn bind_tracked(&mut self, name: &str, t: Tracked, span: Span) -> Result<()> {
        if self.plain.contains(name) {
            return Err(Scope::rebound(name, t.class, span));
        }
        match self.tracked.get(name) {
            Some(old) if *old != t => Err(Scope::rebound(name, old.class, span)),
            Some(_) => Ok(()),
            None => {
                self.first.insert(name.to_string(), span);
                self.tracked.insert(name.to_string(), t);
                Ok(())
            }
        }
    }

    fn bind_plain(&mut self, name: &str, span: Span) -> Result<()> {
        if let Some(old) = self.tracked.get(name) {
            return Err(Scope::rebound(name, old.class, span));
        }
        self.plain.insert(name.to_string());
        Ok(())
    }
}

/// A scope and the module's, which a function reads unless it binds
/// the name itself.
struct Env<'a> {
    local: &'a Scope,
    global: Option<&'a Scope>,
}

impl Env<'_> {
    fn find(&self, name: &str) -> Option<&Tracked> {
        if let Some(t) = self.local.tracked.get(name) {
            return Some(t);
        }
        if self.local.plain.contains(name) {
            return None;
        }
        self.global.and_then(|g| g.tracked.get(name))
    }

    /// Whether the program binds `name` itself, so it is no builtin.
    fn shadows(&self, name: &str) -> bool {
        let bound = |s: &Scope| s.plain.contains(name) || s.tracked.contains_key(name);
        bound(self.local) || self.global.is_some_and(bound)
    }
}

/// Builtins that read an iterable and keep no reference to it.
const READERS: [&str; 10] = [
    "len",
    "sorted",
    "list",
    "set",
    "min",
    "max",
    "sum",
    "any",
    "all",
    "enumerate",
];

/// Builtins and hidden calls that show a value.
const PRINTERS: [&str; 5] = ["print", "str", "repr", "format", crate::ast::FORMAT];

/// The module's `defaultdict`/`Counter` desugared, if it imported them.
/// `exported` is a file other modules import: it cannot hold one at its
/// top level, since an importer would read it as a plain dict.
pub(super) fn desugar(module: &mut Module, names: &Names, exported: bool) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let pass = Pass { names };
    let mut global = Scope::default();
    pass.scan(&mut module.body, &mut global)?;
    if let (true, Some((name, span))) = (exported, global.first.iter().next()) {
        let msg = format!(
            "`{name}` is a `{}` at the top level of a module another file imports; \
             build it in a function",
            global.tracked[name].class.word()
        );
        return Err(error(*span, msg));
    }
    let env = Env {
        local: &global,
        global: None,
    };
    let mut out = Vec::new();
    for s in std::mem::take(&mut module.body) {
        match s.kind {
            StmtKind::FuncDef(def) => out.push(pass.def(def, s.span, &global)?),
            StmtKind::Record(r) => {
                for f in r.fields.iter().filter_map(|f| f.annotation.as_ref()) {
                    pass.forbid(f)?;
                }
                out.push(Stmt {
                    kind: StmtKind::Record(r),
                    span: s.span,
                });
            }
            kind => out.extend(pass.stmt(Stmt { kind, span: s.span }, &env)?),
        }
    }
    module.body = out;
    Ok(())
}

struct Pass<'n> {
    names: &'n Names,
}

impl Pass<'_> {
    // Binding scan.

    /// The constructor call `e` is, if it is one.
    fn made<'e>(&self, e: &'e Expr) -> Option<(Class, &'e [Arg])> {
        let ExprKind::Call { func, args } = &e.kind else {
            return None;
        };
        let ExprKind::Name(n) = &func.kind else {
            return None;
        };
        self.names.class_of(n).map(|c| (c, args.as_slice()))
    }

    /// What the constructor `call` makes, checked against `ann` (D235,
    /// D236).
    fn track(
        &self,
        call: &Expr,
        class: Class,
        args: &[Arg],
        ann: Option<&TypeExpr>,
    ) -> Result<Tracked> {
        let shown = ann.map(shape);
        let tracked = |zero| Tracked {
            class,
            zero,
            ann: shown.clone(),
        };
        if class == Class::Counter {
            self.counter_args(call, args)?;
            let wanted = ann.map_or(Ok(()), |a| self.counter_ann(a));
            return wanted.map(|()| tracked(Zero::Int));
        }
        let zero = self.factory(call, args)?;
        let Some(a) = ann else {
            let msg = format!(
                "`defaultdict({})` needs an annotation: write \
                 `d: defaultdict[str, {}] = defaultdict({})`",
                factory_name(zero),
                value_name(zero),
                factory_name(zero)
            );
            return Err(error(call.span, msg));
        };
        self.default_ann(a, zero)?;
        Ok(tracked(zero))
    }

    fn counter_args(&self, call: &Expr, args: &[Arg]) -> Result<()> {
        let msg = "`Counter` of a dict is not supported yet; build it from a list";
        if args.iter().any(|a| a.name.is_some()) {
            return Err(error(call.span, msg));
        }
        if args.len() > 1 {
            return Err(error(call.span, "`Counter` takes one iterable"));
        }
        Ok(())
    }

    fn counter_ann(&self, a: &TypeExpr) -> Result<()> {
        let ok = self.names.class_of(&a.name.name) == Some(Class::Counter)
            && a.args.len() == 1
            && !a.optional;
        if !ok {
            let msg = "`Counter` needs its key type: `Counter[str]`";
            return Err(error(a.span, msg));
        }
        a.args.iter().try_for_each(|t| self.forbid(t))
    }

    fn default_ann(&self, a: &TypeExpr, zero: Zero) -> Result<()> {
        let ok = self.names.class_of(&a.name.name) == Some(Class::Default) && !a.optional;
        if !ok || a.args.len() != 2 {
            let msg = "`defaultdict` needs its types: `defaultdict[str, int]`";
            return Err(error(a.span, msg));
        }
        let value = &a.args[1];
        if value.name.name != value_name(zero) || value.optional {
            let msg = format!(
                "`defaultdict({})` needs a `{}` value type, not `{}`",
                factory_name(zero),
                value_name(zero),
                shape(value)
            );
            return Err(error(value.span, msg));
        }
        a.args.iter().try_for_each(|t| self.forbid(t))
    }

    /// The factory of `defaultdict(F)` (D235).
    fn factory(&self, call: &Expr, args: &[Arg]) -> Result<Zero> {
        let plain = "is a plain dict in CPython; use `dict`";
        let positional: Vec<&Arg> = args.iter().filter(|a| a.name.is_none()).collect();
        let none = matches!(positional.as_slice(), [a] if a.value.kind == ExprKind::None);
        if args.is_empty() || none {
            let msg = format!("`defaultdict` without a factory {plain}");
            return Err(error(call.span, msg));
        }
        let what = match (args, positional.as_slice()) {
            ([a], [_]) => match &a.value.kind {
                ExprKind::Name(n) if is_lambda(n) => "a lambda".to_string(),
                ExprKind::Name(n) => {
                    if let Some((_, z)) = FACTORIES.iter().find(|(f, _)| f == n) {
                        return Ok(*z);
                    }
                    format!("`{n}`")
                }
                ExprKind::Call { func, .. } if matches!(&func.kind, ExprKind::Name(f) if f == CLOSURE) => {
                    "a lambda".to_string()
                }
                ExprKind::Call { .. } => "a call".to_string(),
                _ => "an expression".to_string(),
            },
            _ => "more than a factory".to_string(),
        };
        let msg = format!(
            "`defaultdict` of {what} is not supported yet; \
             the factory is `int`, `float`, `str`, `list` or `set`"
        );
        Err(error(call.span, msg))
    }

    /// `t` and what it holds name no `defaultdict` or `Counter` (D234).
    fn forbid(&self, t: &TypeExpr) -> Result<()> {
        if let Some(c) = self.names.class_of(&t.name.name) {
            let msg = format!(
                "a `{}` parameter, return, field or element is not supported yet; \
                 build and use it in one function",
                c.word()
            );
            return Err(error(t.span, msg));
        }
        t.args.iter().try_for_each(|a| self.forbid(a))
    }

    /// The bindings of `block` (not of any `def`) into `scope`.
    fn scan(&self, block: &mut Block, scope: &mut Scope) -> Result<()> {
        for s in block.iter_mut() {
            self.scan_stmt(s, scope)?;
            for child in children_mut(&mut s.kind) {
                self.scan(child, scope)?;
            }
        }
        Ok(())
    }

    fn scan_stmt(&self, s: &Stmt, scope: &mut Scope) -> Result<()> {
        match &s.kind {
            StmtKind::Assign { target, value } => {
                let made = self.made(value);
                let TargetKind::Name(n) = &target.kind else {
                    return plain_targets(target, scope);
                };
                let Some((class, args)) = made else {
                    return scope.bind_plain(n, target.span);
                };
                let t = self.track(value, class, args, None)?;
                scope.bind_tracked(n, t, target.span)
            }
            StmtKind::AnnAssign {
                target,
                annotation,
                value,
            } => self.scan_annotated(target, annotation, value, scope),
            StmtKind::AugAssign { target, .. } | StmtKind::For { target, .. } => {
                plain_targets(target, scope)
            }
            StmtKind::With { binding, .. } => scope.bind_plain(&binding.name, binding.span),
            StmtKind::FuncDef(def) => scope.bind_plain(&def.name.name, def.name.span),
            StmtKind::Try { handlers, .. } => {
                for b in handlers.iter().filter_map(|h| h.binding.as_ref()) {
                    scope.bind_plain(&b.name, b.span)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn scan_annotated(
        &self,
        target: &Ident,
        annotation: &TypeExpr,
        value: &Expr,
        scope: &mut Scope,
    ) -> Result<()> {
        let Some(class) = self.names.class_of(&annotation.name.name) else {
            self.forbid(annotation)?;
            if let Some((class, _)) = self.made(value) {
                let msg = format!(
                    "`{}(...)` needs a `{}[...]` annotation",
                    class.word(),
                    class.word()
                );
                return Err(error(value.span, msg));
            }
            return scope.bind_plain(&target.name, target.span);
        };
        let made = self.made(value).filter(|(c, _)| *c == class);
        let Some((_, args)) = made else {
            let msg = format!(
                "a `{}` annotation needs `{}(...)` as its value",
                class.word(),
                class.word()
            );
            return Err(error(value.span, msg));
        };
        let t = self.track(value, class, args, Some(annotation))?;
        scope.bind_tracked(&target.name, t, target.span)
    }

    // Functions and statements.

    fn def(&self, mut def: FuncDef, span: Span, global: &Scope) -> Result<Stmt> {
        let mut scope = Scope::default();
        for p in &def.params {
            if let Some(a) = &p.annotation {
                self.forbid(a)?;
            }
            scope.bind_plain(&p.name.name, p.span)?;
        }
        if let Some(r) = &def.returns {
            self.forbid(r)?;
        }
        self.scan(&mut def.body, &mut scope)?;
        let outer = Env {
            local: global,
            global: None,
        };
        def.params = def
            .params
            .into_iter()
            .map(|p| self.param(p, &outer))
            .collect::<Result<_>>()?;
        let env = Env {
            local: &scope,
            global: Some(global),
        };
        def.body = self.block(def.body, &env)?;
        Ok(Stmt {
            kind: StmtKind::FuncDef(def),
            span,
        })
    }

    fn param(&self, mut p: Param, env: &Env) -> Result<Param> {
        p.default = p.default.map(|d| self.expr(d, env, false)).transpose()?;
        Ok(p)
    }

    fn block(&self, block: Block, env: &Env) -> Result<Block> {
        let mut out = Vec::new();
        for s in block {
            out.extend(self.stmt(s, env)?);
        }
        Ok(out)
    }

    fn stmt(&self, s: Stmt, env: &Env) -> Result<Vec<Stmt>> {
        let span = s.span;
        let one = |kind| Ok(vec![Stmt { kind, span }]);
        match s.kind {
            StmtKind::Assign { target, value } => {
                let name = match &target.kind {
                    TargetKind::Name(n) => Some(n.clone()),
                    _ => None,
                };
                if let (Some(n), Some((class, args))) = (name, self.made(&value)) {
                    let t = self.track(&value, class, args, None)?;
                    let value = self.made_args(value, env)?;
                    return Ok(self.construct(span, (&n, target.span), None, value, t));
                }
                let target = self.target(target, env)?;
                let value = self.expr(value, env, false)?;
                one(StmtKind::Assign { target, value })
            }
            StmtKind::AnnAssign {
                target,
                annotation,
                value,
            } => {
                let Some((class, args)) = self.made(&value) else {
                    let value = self.expr(value, env, false)?;
                    return one(StmtKind::AnnAssign {
                        target,
                        annotation,
                        value,
                    });
                };
                let t = self.track(&value, class, args, Some(&annotation))?;
                let value = self.made_args(value, env)?;
                let (name, at) = (target.name.clone(), target.span);
                Ok(self.construct(span, (&name, at), Some(annotation), value, t))
            }
            StmtKind::AugAssign { target, op, value } => self.aug(s.span, target, op, value, env),
            StmtKind::Del { value, index } => self.del(span, value, index, env),
            StmtKind::Return(v) => {
                let v = v.map(|v| self.expr(v, env, false)).transpose()?;
                one(StmtKind::Return(v))
            }
            StmtKind::Expr(e) => one(StmtKind::Expr(self.expr(e, env, false)?)),
            StmtKind::Raise(e) => one(StmtKind::Raise(self.expr(e, env, false)?)),
            StmtKind::If {
                branch,
                elifs,
                orelse,
            } => {
                let branch = self.branch(branch, env)?;
                let elifs = elifs
                    .into_iter()
                    .map(|b| self.branch(b, env))
                    .collect::<Result<_>>()?;
                let orelse = self.block(orelse, env)?;
                one(StmtKind::If {
                    branch,
                    elifs,
                    orelse,
                })
            }
            StmtKind::While { branch, orelse } => {
                let branch = self.branch(branch, env)?;
                let orelse = self.block(orelse, env)?;
                one(StmtKind::While { branch, orelse })
            }
            StmtKind::For {
                target,
                iter,
                body,
                orelse,
            } => {
                let target = self.target(target, env)?;
                let iter = self.expr(iter, env, true)?;
                let body = self.block(body, env)?;
                let orelse = self.block(orelse, env)?;
                one(StmtKind::For {
                    target,
                    iter,
                    body,
                    orelse,
                })
            }
            StmtKind::Try {
                body,
                handlers,
                finally,
            } => {
                let body = self.block(body, env)?;
                let handlers = handlers
                    .into_iter()
                    .map(|h| self.handler(h, env))
                    .collect::<Result<_>>()?;
                let finally = finally.map(|f| self.block(f, env)).transpose()?;
                one(StmtKind::Try {
                    body,
                    handlers,
                    finally,
                })
            }
            StmtKind::With {
                value,
                binding,
                body,
            } => {
                let value = self.expr(value, env, false)?;
                let body = self.block(body, env)?;
                one(StmtKind::With {
                    value,
                    binding,
                    body,
                })
            }
            kind => one(kind),
        }
    }

    fn branch(&self, b: Branch, env: &Env) -> Result<Branch> {
        Ok(Branch {
            test: self.expr(b.test, env, true)?,
            body: self.block(b.body, env)?,
            span: b.span,
        })
    }

    fn handler(&self, h: Handler, env: &Env) -> Result<Handler> {
        Ok(Handler {
            body: self.block(h.body, env)?,
            ..h
        })
    }

    /// An assignment target; a tracked name may be the base of a store.
    fn target(&self, t: Target, env: &Env) -> Result<Target> {
        let span = t.span;
        let kind = match t.kind {
            TargetKind::Name(n) => TargetKind::Name(n),
            TargetKind::Subscript { value, index } => TargetKind::Subscript {
                value: Box::new(self.base(*value, env)?),
                index: Box::new(self.expr(*index, env, false)?),
            },
            TargetKind::Attr { value, attr } => TargetKind::Attr {
                value: Box::new(self.expr(*value, env, false)?),
                attr,
            },
            TargetKind::Tuple(items) => TargetKind::Tuple(
                items
                    .into_iter()
                    .map(|i| self.target(i, env))
                    .collect::<Result<_>>()?,
            ),
        };
        Ok(Target { kind, span })
    }

    /// The base of a subscript store: a tracked name stays a name.
    fn base(&self, e: Expr, env: &Env) -> Result<Expr> {
        match &e.kind {
            ExprKind::Name(n) if env.find(n).is_some() => Ok(e),
            _ => self.expr(e, env, false),
        }
    }

    // The constructors.

    /// The constructor call `call` with the expressions in its arguments
    /// rewritten: what a `Counter` counts may read a tracked name, though
    /// not hand one over whole (D236).
    fn made_args(&self, call: Expr, env: &Env) -> Result<Expr> {
        let ExprKind::Call { func, args } = call.kind else {
            return Ok(call);
        };
        let args = args
            .into_iter()
            .map(|a| {
                let whole = matches!(&a.value.kind, ExprKind::Name(n) if env.find(n).is_some());
                if whole && a.name.is_none() {
                    let msg = "`Counter` of a dict is not supported yet; build it from a list";
                    return Err(error(a.value.span, msg));
                }
                Ok(Arg {
                    value: self.expr(a.value, env, false)?,
                    ..a
                })
            })
            .collect::<Result<_>>()?;
        Ok(Expr {
            kind: ExprKind::Call { func, args },
            span: call.span,
        })
    }

    /// `name = Counter(it)` or `name: T = defaultdict(F)`: the empty dict,
    /// then for a `Counter` of an iterable the loop that counts it.
    fn construct(
        &self,
        span: Span,
        (name, name_span): (&str, Span),
        ann: Option<TypeExpr>,
        call: Expr,
        t: Tracked,
    ) -> Vec<Stmt> {
        let mut b = Build::new(&call, call.span);
        let args = match call.kind {
            ExprKind::Call { args, .. } => args,
            _ => Vec::new(),
        };
        let counted = args
            .into_iter()
            .next()
            .filter(|_| t.class == Class::Counter);
        // A rebinding may count the old value: build in a temporary.
        let temp = counted.as_ref().is_some_and(|a| mentions(&a.value, name));
        let dest = match temp {
            true => comp_name("<tmp>", call.span.start),
            false => name.to_string(),
        };
        let dest_span = if temp { b.span() } else { name_span };
        let annotation = ann.map(|a| dict_of(a, t.class));
        let empty = |b: &mut Build| Expr {
            kind: ExprKind::Dict(Vec::new()),
            span: if temp { b.span() } else { call.span },
        };
        let first = bind(&dest, dest_span, annotation.clone(), empty(&mut b));
        let mut out = vec![Stmt { kind: first, span }];
        let Some(arg) = counted else {
            return out;
        };
        out.push(Stmt {
            kind: self.count_loop(&mut b, &dest, arg.value),
            span: b.span(),
        });
        if temp {
            let done = var(&mut b, &dest);
            let last = bind(name, name_span, annotation, done);
            out.push(Stmt { kind: last, span });
        }
        out
    }

    /// `for <count> in it: c[<count>] = c.get(<count>, 0) + 1`.
    fn count_loop(&self, b: &mut Build, name: &str, it: Expr) -> StmtKind {
        let (target, e1, e2) = (b.target(COUNT), b.name(COUNT), b.name(COUNT));
        let (c1, c2, zero) = (var(b, name), var(b, name), b.int(0));
        let get = method(b, c2, "get", vec![e2, zero]);
        let one = b.int(1);
        let sum = b.binary(BinOp::Add, get, one);
        let store = Target {
            kind: TargetKind::Subscript {
                value: Box::new(c1),
                index: Box::new(e1),
            },
            span: b.span(),
        };
        let body = vec![Stmt {
            kind: StmtKind::Assign {
                target: store,
                value: sum,
            },
            span: b.span(),
        }];
        StmtKind::For {
            target,
            iter: it,
            body,
            orelse: Vec::new(),
        }
    }

    // Statements that use one.

    /// `d[k] op= x`, with the key run once.
    fn aug(
        &self,
        span: Span,
        target: Target,
        op: BinOp,
        value: Expr,
        env: &Env,
    ) -> Result<Vec<Stmt>> {
        let tracked = match &target.kind {
            TargetKind::Subscript { value: base, .. } => match &base.kind {
                ExprKind::Name(n) => env.find(n).cloned(),
                _ => None,
            },
            _ => None,
        };
        let (Some(t), TargetKind::Subscript { value: base, index }) =
            (tracked, target.kind.clone())
        else {
            let target = self.target(target, env)?;
            let value = self.expr(value, env, false)?;
            return Ok(vec![Stmt {
                kind: StmtKind::AugAssign { target, op, value },
                span,
            }]);
        };
        let index = self.expr(*index, env, false)?;
        let value = self.expr(value, env, false)?;
        let mut b = Build::new(&index, span);
        spans(&value, &mut b.used);
        spans(&base, &mut b.used);
        b.used.extend([span, target.span]);
        let mut out = Vec::new();
        let key = |b: &mut Build| fresh_copy(b, &index);
        let (k1, k2) = match simple(&index) {
            true => (key(&mut b), key(&mut b)),
            false => {
                let hoist = Stmt {
                    kind: StmtKind::Assign {
                        target: b.target("key"),
                        value: index.clone(),
                    },
                    span: b.span(),
                };
                out.push(hoist);
                (b.name("key"), b.name("key"))
            }
        };
        let recv = var_of(&mut b, &base);
        let at = b.span();
        let read = read(&mut b, at, recv, &t, k2);
        let in_place = t.class == Class::Default && t.zero == Zero::List;
        let store = Target {
            kind: TargetKind::Subscript {
                value: base,
                index: Box::new(k1),
            },
            span: target.span,
        };
        if in_place {
            // `d[k] += xs` extends the stored list, which others may hold:
            // make the default, then the plain augmented store.
            let ensure = Stmt {
                kind: StmtKind::Expr(read),
                span: b.span(),
            };
            out.push(ensure);
            out.push(Stmt {
                kind: StmtKind::AugAssign {
                    target: store,
                    op,
                    value,
                },
                span,
            });
            return Ok(out);
        }
        let sum = b.binary(op, read, value);
        out.push(Stmt {
            kind: StmtKind::Assign {
                target: store,
                value: sum,
            },
            span,
        });
        Ok(out)
    }

    /// `del c[k]` of a `Counter`: a missing key is not an error (D236).
    fn del(&self, span: Span, value: Expr, index: Expr, env: &Env) -> Result<Vec<Stmt>> {
        let tracked = match &value.kind {
            ExprKind::Name(n) => env.find(n).cloned(),
            _ => None,
        };
        let index = self.expr(index, env, false)?;
        let counter = matches!(&tracked, Some(t) if t.class == Class::Counter);
        if tracked.is_none() {
            let value = self.expr(value, env, false)?;
            return Ok(vec![Stmt {
                kind: StmtKind::Del { value, index },
                span,
            }]);
        }
        if !counter {
            return Ok(vec![Stmt {
                kind: StmtKind::Del { value, index },
                span,
            }]);
        }
        let mut b = Build::new(&index, span);
        spans(&value, &mut b.used);
        b.used.insert(span);
        let zero = b.int(0);
        let call = method(&mut b, value, "pop", vec![index, zero]);
        Ok(vec![Stmt {
            kind: StmtKind::Expr(call),
            span,
        }])
    }

    // Expressions.

    fn exprs(&self, xs: Vec<Expr>, env: &Env) -> Result<Vec<Expr>> {
        xs.into_iter().map(|x| self.expr(x, env, false)).collect()
    }

    fn boxed(&self, x: Expr, env: &Env, allow: bool) -> Result<Box<Expr>> {
        Ok(Box::new(self.expr(x, env, allow)?))
    }

    /// `e` with every `defaultdict`/`Counter` use in it rewritten.
    /// `allow` lets `e` itself be a tracked name (a position that reads
    /// it without keeping it).
    fn expr(&self, e: Expr, env: &Env, allow: bool) -> Result<Expr> {
        let span = e.span;
        let kind = match e.kind {
            ExprKind::Name(n) => return self.name(n, span, env, allow),
            ExprKind::Tuple(xs) => ExprKind::Tuple(self.exprs(xs, env)?),
            ExprKind::List(xs) => ExprKind::List(self.exprs(xs, env)?),
            ExprKind::Set(xs) => ExprKind::Set(self.exprs(xs, env)?),
            ExprKind::Dict(items) => ExprKind::Dict(
                items
                    .into_iter()
                    .map(|(k, v)| Ok((self.expr(k, env, false)?, self.expr(v, env, false)?)))
                    .collect::<Result<_>>()?,
            ),
            ExprKind::Unary { op, operand } => {
                if op != UnaryOp::Not {
                    self.counter_operand(&operand, env, "arithmetic")?;
                }
                let operand = self.boxed(*operand, env, op == UnaryOp::Not)?;
                ExprKind::Unary { op, operand }
            }
            ExprKind::Binary { op, left, right } => {
                self.counter_operand(&left, env, "arithmetic")?;
                self.counter_operand(&right, env, "arithmetic")?;
                let (left, right) = (
                    self.boxed(*left, env, false)?,
                    self.boxed(*right, env, false)?,
                );
                ExprKind::Binary { op, left, right }
            }
            ExprKind::Logical { op, left, right } => {
                let (left, right) = (
                    self.boxed(*left, env, false)?,
                    self.boxed(*right, env, false)?,
                );
                ExprKind::Logical { op, left, right }
            }
            ExprKind::Compare { left, rest } => self.compare(*left, rest, env)?,
            ExprKind::IfExp { test, body, orelse } => ExprKind::IfExp {
                test: self.boxed(*test, env, true)?,
                body: self.boxed(*body, env, false)?,
                orelse: self.boxed(*orelse, env, false)?,
            },
            ExprKind::Call { func, args } => return self.call(span, *func, args, env),
            ExprKind::Subscript { value, index } => {
                return self.subscript(span, *value, *index, env)
            }
            ExprKind::Slice {
                value,
                start,
                stop,
                step,
            } => {
                let part = |x: Option<Box<Expr>>| x.map(|x| self.boxed(*x, env, false)).transpose();
                ExprKind::Slice {
                    value: self.boxed(*value, env, false)?,
                    start: part(start)?,
                    stop: part(stop)?,
                    step: part(step)?,
                }
            }
            ExprKind::Attr { value, attr } => ExprKind::Attr {
                value: self.boxed(*value, env, false)?,
                attr,
            },
            ExprKind::Comp { gather, clauses } => self.comp(gather, clauses, env)?,
            leaf => leaf,
        };
        Ok(Expr { kind, span })
    }

    fn name(&self, n: String, span: Span, env: &Env, allow: bool) -> Result<Expr> {
        if let Some(class) = self.names.class_of(&n) {
            let msg = format!(
                "`{}(...)` must be assigned to a name: `x = {}(...)`",
                class.word(),
                class.word()
            );
            return Err(error(span, msg));
        }
        if let (Some(t), false) = (env.find(&n), allow) {
            let msg = format!(
                "`{n}` is a `{}`: it cannot be assigned, passed, returned or stored yet; \
                 use it where it is made",
                t.class.word()
            );
            return Err(error(span, msg));
        }
        Ok(Expr {
            kind: ExprKind::Name(n),
            span,
        })
    }

    /// `e` is a tracked `Counter`: `what` of it is not supported yet.
    fn counter_operand(&self, e: &Expr, env: &Env, what: &str) -> Result<()> {
        let ExprKind::Name(n) = &e.kind else {
            return Ok(());
        };
        match env.find(n) {
            Some(t) if t.class == Class::Counter => {
                let msg = format!("`Counter` {what} is not supported yet");
                Err(error(e.span, msg))
            }
            _ => Ok(()),
        }
    }

    fn compare(&self, left: Expr, rest: Vec<(CmpOp, Expr)>, env: &Env) -> Result<ExprKind> {
        let equal = rest
            .iter()
            .any(|(op, _)| matches!(op, CmpOp::Eq | CmpOp::NotEq));
        let operands = std::iter::once(&left).chain(rest.iter().map(|(_, x)| x));
        for x in operands.filter(|_| equal) {
            let ExprKind::Name(n) = &x.kind else { continue };
            if matches!(env.find(n), Some(t) if t.class == Class::Counter) {
                let msg = "`==` of a `Counter` is not supported yet; compare `sorted(c.items())`";
                return Err(error(x.span, msg));
            }
        }
        let left = self.boxed(left, env, false)?;
        let rest = rest
            .into_iter()
            .map(|(op, x)| {
                let member = matches!(op, CmpOp::In | CmpOp::NotIn);
                Ok((op, self.expr(x, env, member)?))
            })
            .collect::<Result<_>>()?;
        Ok(ExprKind::Compare { left, rest })
    }

    fn comp(&self, gather: Gather, clauses: Vec<CompFor>, env: &Env) -> Result<ExprKind> {
        let clauses = clauses
            .into_iter()
            .map(|c| {
                Ok(CompFor {
                    target: c.target,
                    iter: self.expr(c.iter, env, true)?,
                    ifs: c
                        .ifs
                        .into_iter()
                        .map(|x| self.expr(x, env, true))
                        .collect::<Result<_>>()?,
                    span: c.span,
                })
            })
            .collect::<Result<_>>()?;
        let one = |x: Box<Expr>| self.boxed(*x, env, false);
        let gather = match gather {
            Gather::List(x) => Gather::List(one(x)?),
            Gather::Set(x) => Gather::Set(one(x)?),
            Gather::Gen(x) => Gather::Gen(one(x)?),
            Gather::Dict(k, v) => Gather::Dict(one(k)?, one(v)?),
        };
        Ok(ExprKind::Comp { gather, clauses })
    }

    /// `base[index]` as a read.
    fn subscript(&self, span: Span, base: Expr, index: Expr, env: &Env) -> Result<Expr> {
        let tracked = match &base.kind {
            ExprKind::Name(n) => env.find(n).cloned(),
            _ => None,
        };
        let index = self.expr(index, env, false)?;
        let Some(t) = tracked else {
            let value = Box::new(self.expr(base, env, false)?);
            let index = Box::new(index);
            return Ok(Expr {
                kind: ExprKind::Subscript { value, index },
                span,
            });
        };
        let whole = Expr {
            kind: ExprKind::Subscript {
                value: Box::new(base.clone()),
                index: Box::new(index.clone()),
            },
            span,
        };
        let mut b = Build::new(&whole, span);
        Ok(read(&mut b, span, base, &t, index))
    }

    fn call(&self, span: Span, func: Expr, args: Vec<Arg>, env: &Env) -> Result<Expr> {
        if let ExprKind::Name(f) = &func.kind {
            if let Some(class) = self.names.class_of(f) {
                let msg = format!(
                    "`{}(...)` must be assigned to a name: `x = {}(...)`",
                    class.word(),
                    class.word()
                );
                return Err(error(span, msg));
            }
            return self.builtin_call(span, func, args, env);
        }
        let receiver = match &func.kind {
            ExprKind::Attr { value, attr } => match &value.kind {
                ExprKind::Name(n) => env.find(n).cloned().map(|t| (t, attr.clone())),
                _ => None,
            },
            _ => None,
        };
        let Some((t, attr)) = receiver else {
            let func = self.expr(func, env, false)?;
            return Ok(call_of(span, func, self.args(args, env, false)?));
        };
        self.method_call(span, func, &t, attr, args, env)
    }

    fn args(&self, args: Vec<Arg>, env: &Env, allow: bool) -> Result<Vec<Arg>> {
        args.into_iter()
            .map(|a| {
                let allow = allow && a.name.is_none();
                Ok(Arg {
                    value: self.expr(a.value, env, allow)?,
                    ..a
                })
            })
            .collect()
    }

    /// A call of a name: a builtin that reads a tracked name's keys is
    /// fine, one that shows it is the print error (D236).
    fn builtin_call(&self, span: Span, func: Expr, args: Vec<Arg>, env: &Env) -> Result<Expr> {
        let ExprKind::Name(f) = &func.kind else {
            return Ok(call_of(span, func, args));
        };
        if PRINTERS.contains(&f.as_str()) {
            for a in &args {
                let ExprKind::Name(n) = &a.value.kind else {
                    continue;
                };
                if let Some(t) = env.find(n) {
                    let msg = format!(
                        "{} of a `{}` is not supported yet; print its items: \
                         `for k in c: print(k, c[k])`",
                        shown(f),
                        t.class.word()
                    );
                    return Err(error(a.value.span, msg));
                }
            }
        }
        let allow = !env.shadows(f) && (READERS.contains(&f.as_str()) || f == "zip");
        let args = self.args(args, env, allow)?;
        Ok(call_of(span, func, args))
    }

    fn method_call(
        &self,
        span: Span,
        func: Expr,
        t: &Tracked,
        attr: Ident,
        args: Vec<Arg>,
        env: &Env,
    ) -> Result<Expr> {
        let ExprKind::Attr { value, .. } = func.kind else {
            return Ok(call_of(span, func, args));
        };
        let what = t.class.word();
        let allowed: &[&str] = match t.class {
            Class::Default => &[
                "get",
                "pop",
                "setdefault",
                "update",
                "keys",
                "values",
                "items",
            ],
            Class::Counter => &["get", "pop", "keys", "values", "items", "most_common"],
        };
        if !allowed.contains(&attr.name.as_str()) {
            let msg = format!("`{what}.{}` is not supported yet", attr.name);
            return Err(error(attr.span, msg));
        }
        let args = self.args(args, env, false)?;
        if attr.name == "most_common" {
            return most_common(span, *value, args, attr);
        }
        let func = Expr {
            kind: ExprKind::Attr { value, attr },
            span: func.span,
        };
        Ok(call_of(span, func, args))
    }
}

// Builders.

/// `name = value`, or `name: annotation = value`.
fn bind(name: &str, span: Span, annotation: Option<TypeExpr>, value: Expr) -> StmtKind {
    match annotation {
        Some(annotation) => StmtKind::AnnAssign {
            target: Ident {
                name: name.to_string(),
                span,
            },
            annotation,
            value,
        },
        None => StmtKind::Assign {
            target: Target {
                kind: TargetKind::Name(name.to_string()),
                span,
            },
            value,
        },
    }
}

/// Whether `e` reads the name `name`.
fn mentions(e: &Expr, name: &str) -> bool {
    let mut found = false;
    let mut copy = e.clone();
    expr_mut(&mut copy, &mut |x| {
        found |= matches!(&x.kind, ExprKind::Name(n) if n == name);
    });
    found
}

fn call_of(span: Span, func: Expr, args: Vec<Arg>) -> Expr {
    Expr {
        kind: ExprKind::Call {
            func: Box::new(func),
            args,
        },
        span,
    }
}

/// A fresh name expression.
fn var(b: &mut Build, name: &str) -> Expr {
    b.e(ExprKind::Name(name.to_string()))
}

/// A fresh copy of the name `base`.
fn var_of(b: &mut Build, base: &Expr) -> Expr {
    match &base.kind {
        ExprKind::Name(n) => var(b, n),
        _ => base.clone(),
    }
}

/// `recv.name(args)` as a call at `span`.
fn method_at(b: &mut Build, span: Span, recv: Expr, name: &str, args: Vec<Expr>) -> Expr {
    let attr = Ident {
        name: name.to_string(),
        span: b.span(),
    };
    let func = b.e(ExprKind::Attr {
        value: Box::new(recv),
        attr,
    });
    call_of(span, func, args.into_iter().map(Build::arg).collect())
}

fn method(b: &mut Build, recv: Expr, name: &str, args: Vec<Expr>) -> Expr {
    let span = b.span();
    method_at(b, span, recv, name, args)
}

fn zero(b: &mut Build, z: Zero) -> Expr {
    match z {
        Zero::Int => b.int(0),
        Zero::Float => b.e(ExprKind::Float(0.0)),
        Zero::Str => b.e(ExprKind::Str(String::new())),
        Zero::List => b.e(ExprKind::List(Vec::new())),
        Zero::Set => b.call("set", Vec::new()),
    }
}

/// The read `d[k]`: a `defaultdict` inserts its default, a `Counter`
/// reads 0 and inserts nothing (D235, D236).
fn read(b: &mut Build, span: Span, recv: Expr, t: &Tracked, key: Expr) -> Expr {
    match t.class {
        Class::Default => {
            let z = zero(b, t.zero);
            method_at(b, span, recv, "setdefault", vec![key, z])
        }
        Class::Counter => {
            let z = b.int(0);
            method_at(b, span, recv, "get", vec![key, z])
        }
    }
}

/// A key that runs no code and may be written twice.
fn simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_)
        | ExprKind::Int(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Float(_) => true,
        ExprKind::Tuple(xs) => xs.iter().all(simple),
        _ => false,
    }
}

/// `e`, a [`simple`] key, again at spans of its own.
fn fresh_copy(b: &mut Build, e: &Expr) -> Expr {
    let kind = match &e.kind {
        ExprKind::Tuple(xs) => ExprKind::Tuple(xs.iter().map(|x| fresh_copy(b, x)).collect()),
        other => other.clone(),
    };
    b.e(kind)
}

/// `c.most_common()` and `c.most_common(n)` (D236): the items by count,
/// largest first, ties in first-seen order, cut to `max(n, 0)`.
///
/// ```text
/// [a[p[1]] for a in [list(c.items())]
///          for p in sorted([(-1 - q[1], j) for j, q in enumerate(a)])]
/// [x for m in [N] for x in THAT[:max(m, 0)]]
/// ```
fn most_common(span: Span, recv: Expr, args: Vec<Arg>, attr: Ident) -> Result<Expr> {
    if args.len() > 1 || args.iter().any(|a| a.name.is_some()) {
        let msg = "`Counter.most_common` takes at most one count";
        return Err(error(span, msg));
    }
    let limit = args.into_iter().next().map(|a| a.value);
    let mut b = Build::new(&recv, span);
    spans(&recv, &mut b.used);
    if let Some(n) = &limit {
        spans(n, &mut b.used);
    }
    b.used.extend([span, attr.span]);
    let items = method(&mut b, recv, "items", Vec::new());
    let items = b.call("list", vec![items]);
    let own = b.list(vec![items]);
    let a_pair = b.name("a");
    let (q1, j) = (b.name("q"), b.name("j"));
    let one = b.int(1);
    let count = b.index(q1, one);
    let minus_one = b.int(1);
    let minus_one = b.neg(minus_one);
    let negated = b.binary(BinOp::Sub, minus_one, count);
    let pair = b.e(ExprKind::Tuple(vec![negated, j]));
    let (tj, tq) = (b.target("j"), b.target("q"));
    let tuple = Target {
        span: b.span(),
        kind: TargetKind::Tuple(vec![tj, tq]),
    };
    let numbered = b.call("enumerate", vec![a_pair]);
    let keys = b.comp(pair, vec![(tuple, numbered)]);
    let ordered = b.call("sorted", vec![keys]);
    let (p1, a_out) = (b.name("p"), b.name("a"));
    let one = b.int(1);
    let pick = b.index(p1, one);
    let item = b.index(a_out, pick);
    let (ta, tp) = (b.target("a"), b.target("p"));
    let all = b.comp(item, vec![(ta, own), (tp, ordered)]);
    let Some(n) = limit else {
        return Ok(Expr { span, ..all });
    };
    let (m_cap, x_out) = (b.name("m"), b.name("x"));
    let zero = b.int(0);
    let cap = b.call("max", vec![m_cap, zero]);
    let cut = b.e(ExprKind::Slice {
        value: Box::new(all),
        start: None,
        stop: Some(Box::new(cap)),
        step: None,
    });
    let (tm, tx) = (b.target("m"), b.target("x"));
    let listed = b.list(vec![n]);
    let gather = Gather::List(Box::new(x_out));
    let clauses = vec![
        CompFor {
            span: listed.span,
            target: tm,
            iter: listed,
            ifs: Vec::new(),
        },
        CompFor {
            span: cut.span,
            target: tx,
            iter: cut,
            ifs: Vec::new(),
        },
    ];
    Ok(Expr {
        kind: ExprKind::Comp { gather, clauses },
        span,
    })
}

// Annotations.

/// The annotation `T[...]` of a tracked name as the dict it becomes.
fn dict_of(a: TypeExpr, class: Class) -> TypeExpr {
    let int = TypeExpr {
        name: Ident {
            name: "int".to_string(),
            span: a.name.span,
        },
        args: Vec::new(),
        optional: false,
        span: a.span,
    };
    let mut args = a.args;
    if class == Class::Counter {
        args.push(int);
    }
    TypeExpr {
        name: Ident {
            name: "dict".to_string(),
            span: a.name.span,
        },
        args,
        optional: false,
        span: a.span,
    }
}

/// A type as written, ignoring where.
fn shape(t: &TypeExpr) -> String {
    let args: Vec<String> = t.args.iter().map(shape).collect();
    let args = if args.is_empty() {
        String::new()
    } else {
        format!("[{}]", args.join(", "))
    };
    let none = if t.optional { " | None" } else { "" };
    format!("{}{args}{none}", t.name.name)
}

fn factory_name(z: Zero) -> &'static str {
    FACTORIES
        .iter()
        .find(|(_, f)| *f == z)
        .map_or("?", |(n, _)| n)
}

/// The value type a factory makes.
fn value_name(z: Zero) -> &'static str {
    factory_name(z)
}

/// The builtin as the message names it.
fn shown(f: &str) -> &str {
    match f == crate::ast::FORMAT {
        true => "f-string",
        false => match f {
            "print" => "`print`",
            "str" => "`str`",
            "repr" => "`repr`",
            _ => "`format`",
        },
    }
}

/// The names a target binds, each plain.
fn plain_targets(t: &Target, scope: &mut Scope) -> Result<()> {
    match &t.kind {
        TargetKind::Name(n) => scope.bind_plain(n, t.span),
        TargetKind::Tuple(items) => items.iter().try_for_each(|i| plain_targets(i, scope)),
        _ => Ok(()),
    }
}

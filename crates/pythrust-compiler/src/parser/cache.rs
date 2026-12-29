//! `@functools.cache` (step 6-4c, D269): a recognized decorator, not a
//! general one. The parser turns
//!
//! ```text
//! @cache
//! def f(a, b): BODY
//! ```
//!
//! into three top-level items, so inference, `raises`, `own`, `run` and
//! `build` see nothing new: a hidden global dict `f.table'`, the original
//! def under the hidden name `f.body'`, and `f` itself as a wrapper
//! with the same signature,
//!
//! ```text
//! def f(a, b):
//!     key' = (a, b)
//!     if key' in f.table': return f.table'[key']
//!     result' = f.body'(a, b)
//!     f.table'[key'] = result'
//!     return result'
//! ```
//!
//! Recursion in `BODY` calls the wrapper, as CPython's does. The checks
//! that need types are `infer::cache`'s; those on how a cached name is
//! used, which need none, are [`check_uses`].

use std::collections::HashSet;

use super::{error, Parser};
use crate::ast::{
    cache_body, cache_table, Arg, Block, Branch, CmpOp, Expr, ExprKind, FuncDef, Mode, Module,
    Param, ParamMode, Stmt, StmtKind, Target, TargetKind,
};
use crate::diag::Result;
use crate::infer::scope;
use crate::span::Span;
use crate::token::TokenKind;

/// D269's error for `@cache` anywhere but on a top-level function.
pub(super) const TOP_LEVEL_ONLY: &str = "`@cache` applies only to a top-level function";

/// The error for `functools.name`, a name `@cache` is not (D269).
pub(super) fn unsupported(name: &str) -> String {
    match name {
        "lru_cache" => "`functools.lru_cache` is not supported yet; use `@cache`".to_string(),
        other => format!("`functools.{other}` is not supported yet"),
    }
}

impl Parser<'_> {
    /// Whether the next line is a decorator spelled with the names an
    /// import bound to `cache` or `functools`.
    pub(super) fn cache_at(&self) -> bool {
        let TokenKind::Name(n) = &self.tok(1).kind else {
            return false;
        };
        let bound = |alias: &Option<String>| alias.as_deref() == Some(n.as_str());
        self.at(&TokenKind::At) && (bound(&self.cache) || bound(&self.functools))
    }

    /// `@cache` or `@functools.cache`, then the `def`, as the three
    /// items the module doc shows.
    pub(super) fn cached_def(&mut self) -> Result<Vec<Stmt>> {
        let at = self.bump().span;
        let first = self.expect_name("a decorator name")?;
        if self.functools.as_deref() == Some(first.name.as_str()) {
            self.expect(&TokenKind::Dot)?;
            let attr = self.expect_name("`cache`")?;
            if attr.name != "cache" {
                return Err(error(attr.span, unsupported(&attr.name)));
            }
        }
        if self.at(&TokenKind::LParen) {
            return Err(error(
                self.tok(0).span,
                "write `@cache` without parentheses",
            ));
        }
        self.expect(&TokenKind::Newline)?;
        let plain_def = matches!(self.peek(), TokenKind::Def | TokenKind::Temper);
        if !plain_def {
            return Err(error(at, TOP_LEVEL_ONLY));
        }
        let Stmt {
            kind: StmtKind::FuncDef(def),
            ..
        } = self.func_def()?
        else {
            return Err(error(at, TOP_LEVEL_ONLY));
        };
        check_params(&def)?;
        let table = Stmt {
            kind: StmtKind::Assign {
                target: Target {
                    kind: TargetKind::Name(cache_table(&def.name.name)),
                    span: def.name.span,
                },
                value: Expr {
                    kind: ExprKind::Dict(Vec::new()),
                    span: def.name.span,
                },
            },
            span: def.name.span,
        };
        // Hoisted like a lambda's def: calls before the `def` line see it.
        self.lifted.push(table);
        let (body, wrapper) = split(def);
        Ok([body, wrapper]
            .into_iter()
            .map(|f| Stmt {
                span: f.span,
                kind: StmtKind::FuncDef(f),
            })
            .collect())
    }
}

/// A cached function takes plain positional parameters, read (D269):
/// CPython keys `f(1)` and `f(1, 2)` apart, so a default is refused.
fn check_params(def: &FuncDef) -> Result<()> {
    for p in &def.params {
        if p.default.is_some() {
            let msg = "a cached function takes only plain positional parameters";
            return Err(error(p.span, msg));
        }
        if p.mode != ParamMode::Read {
            let msg = "a cached function's parameters cannot be `mut` or `owned`";
            return Err(error(p.span, msg));
        }
    }
    Ok(())
}

/// Hands out spans no source node has: zero-width spans inside `range`,
/// then sub-spans of it that no expression of the def uses. Inference
/// keys its types by span, so every synthesized node needs its own.
struct Mint {
    used: HashSet<Span>,
    range: Span,
    next: (usize, usize),
}

impl Mint {
    fn new(def: &FuncDef) -> Self {
        let mut used: HashSet<Span> = scope::exprs(&def.body).iter().map(|e| e.span).collect();
        used.extend(def.params.iter().map(|p| p.span));
        let range = def.span;
        Mint {
            used,
            range,
            next: (range.start, range.start),
        }
    }

    fn span(&mut self) -> Span {
        loop {
            let (a, b) = self.next;
            self.next = match b < self.range.end {
                true => (a, b + 1),
                false => (a + 1, a + 1),
            };
            let span = Span { start: a, end: b };
            if a > self.range.end {
                // The def is too short for more; share its own span.
                return self.range;
            }
            if self.used.insert(span) {
                return span;
            }
        }
    }

    fn e(&mut self, kind: ExprKind) -> Expr {
        Expr {
            kind,
            span: self.span(),
        }
    }

    fn name(&mut self, n: &str) -> Expr {
        self.e(ExprKind::Name(n.to_string()))
    }

    fn target(&mut self, kind: TargetKind) -> Target {
        Target {
            kind,
            span: self.span(),
        }
    }

    fn stmt(&mut self, kind: StmtKind) -> Stmt {
        Stmt {
            kind,
            span: self.span(),
        }
    }
}

/// Whether the annotation names `str` anywhere in it.
fn holds_str(t: &crate::ast::TypeExpr) -> bool {
    t.name.name == "str" || t.args.iter().any(holds_str)
}

/// The def's body under its hidden name, and the wrapper under its own.
fn split(def: FuncDef) -> (FuncDef, FuncDef) {
    let mut mint = Mint::new(&def);
    let (key, result) = ("key'", "result'");
    let table = cache_table(&def.name.name);
    let tempered = def.mode == Mode::Tempered;
    let params: Vec<Param> = def
        .params
        .iter()
        .map(|p| Param {
            // The table keeps a `str` key (D2): the tempered wrapper owns it.
            mode: match tempered && p.annotation.as_ref().is_some_and(holds_str) {
                true => ParamMode::Owned,
                false => p.mode,
            },
            span: mint.span(),
            name: crate::ast::Ident {
                name: p.name.name.clone(),
                span: mint.span(),
            },
            ..p.clone()
        })
        .collect();
    let args = |mint: &mut Mint| -> Vec<Arg> {
        let names: Vec<Expr> = params.iter().map(|p| mint.name(&p.name.name)).collect();
        names
            .into_iter()
            .map(|value| Arg {
                name: None,
                span: value.span,
                value,
            })
            .collect()
    };
    let key_tuple = {
        let items = args(&mut mint).into_iter().map(|a| a.value).collect();
        mint.e(ExprKind::Tuple(items))
    };
    let lookup = {
        let (k, t) = (mint.name(key), mint.name(&table));
        let test = mint.e(ExprKind::Compare {
            left: Box::new(k),
            rest: vec![(CmpOp::In, t)],
        });
        let (t, k) = (mint.name(&table), mint.name(key));
        let hit = mint.e(ExprKind::Subscript {
            value: Box::new(t),
            index: Box::new(k),
        });
        let ret = mint.stmt(StmtKind::Return(Some(hit)));
        let branch = Branch {
            test,
            body: vec![ret],
            span: mint.span(),
        };
        StmtKind::If {
            branch,
            elifs: Vec::new(),
            orelse: Block::new(),
        }
    };
    let call = {
        let func = Box::new(mint.name(&cache_body(&def.name.name)));
        let call_args = args(&mut mint);
        mint.e(ExprKind::Call {
            func,
            args: call_args,
        })
    };
    let store = {
        let (t, k) = (mint.name(&table), mint.name(key));
        let target = mint.target(TargetKind::Subscript {
            value: Box::new(t),
            index: Box::new(k),
        });
        StmtKind::Assign {
            target,
            value: mint.name(result),
        }
    };
    let steps = [
        StmtKind::Assign {
            target: mint.target(TargetKind::Name(key.to_string())),
            value: key_tuple,
        },
        lookup,
        StmtKind::Assign {
            target: mint.target(TargetKind::Name(result.to_string())),
            value: call,
        },
        store,
        StmtKind::Return(Some(mint.name(result))),
    ];
    let body: Block = steps.into_iter().map(|k| mint.stmt(k)).collect();
    let wrapper = FuncDef {
        mode: def.mode,
        name: def.name.clone(),
        params: params.clone(),
        returns: def.returns.clone(),
        raises: def.raises.clone(),
        body,
        span: def.span,
    };
    // The body's recursive calls reach the wrapper, which owns a `str` key:
    // the body owns it too, so it may pass it on.
    let mut hidden = def;
    for (h, w) in hidden.params.iter_mut().zip(&params) {
        h.mode = w.mode;
    }
    hidden.name.name = cache_body(&hidden.name.name);
    (hidden, wrapper)
}

/// How a cached name is used (D269), once names are final: called with
/// positional arguments only, never as a value, and without attributes
/// (`cache_clear` and the rest).
pub fn check_uses(module: &Module) -> Result<()> {
    let cached = module.cached();
    if cached.is_empty() {
        return Ok(());
    }
    // Each scope's own names hide a cached one: a parameter or local `f`
    // is no use of cached `f`.
    let mut all: Vec<(&Expr, bool)> = Vec::new();
    for s in &module.body {
        let StmtKind::FuncDef(f) = &s.kind else {
            let tops = scope::exprs(std::slice::from_ref(s));
            all.extend(tops.into_iter().map(|e| (e, false)));
            continue;
        };
        let mut locals = scope::assigned(&f.body);
        locals.extend(f.params.iter().map(|p| p.name.name.clone()));
        let local = |e: &Expr| matches!(&e.kind, ExprKind::Name(n) if locals.contains(n));
        let hidden = |e: &Expr| match &e.kind {
            ExprKind::Call { func, .. } => local(func),
            ExprKind::Attr { value, .. } => local(value),
            _ => local(e),
        };
        all.extend(scope::exprs(&f.body).into_iter().map(|e| (e, hidden(e))));
        // A default runs where the `def` stands, in module scope.
        let defaults = f.params.iter().filter_map(|p| p.default.as_ref());
        for d in defaults {
            let mut parts = Vec::new();
            scope::subexprs(d, &mut parts);
            all.extend(parts.into_iter().map(|e| (e, false)));
        }
    }
    let all: Vec<&Expr> = all
        .into_iter()
        .filter(|(_, h)| !h)
        .map(|(e, _)| e)
        .collect();
    let mut callee: HashSet<Span> = HashSet::new();
    for e in &all {
        let ExprKind::Call { func, args } = &e.kind else {
            continue;
        };
        let ExprKind::Name(n) = &func.kind else {
            continue;
        };
        if !cached.contains(n) {
            continue;
        }
        callee.insert(func.span);
        if let Some(a) = args.iter().find(|a| a.name.is_some()) {
            let msg = "call a cached function with positional arguments";
            return Err(error(a.span, msg));
        }
    }
    for e in &all {
        match &e.kind {
            ExprKind::Name(n) if cached.contains(n) && !callee.contains(&e.span) => {
                let msg = "a cached function is not a function value yet";
                return Err(error(e.span, msg));
            }
            ExprKind::Attr { value, attr } if matches!(&value.kind, ExprKind::Name(n) if cached.contains(n)) =>
            {
                let msg = format!(
                    "`{}` is not supported yet; a function has no attributes",
                    attr.name
                );
                return Err(error(attr.span, msg));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::ast::StmtKind;
    use crate::{lexer, parser};

    const HEAD: &str = "from functools import cache\nimport functools as ft\n";

    fn parse(src: &str) -> Result<crate::ast::Module, String> {
        let tokens = lexer::lex(src).map_err(|d| d.message)?;
        parser::parse(&tokens).map_err(|d| d.message)
    }

    fn err(src: &str) -> String {
        parse(&format!("{HEAD}{src}")).map(drop).unwrap_err()
    }

    #[test]
    fn a_cached_def_is_a_body_a_wrapper_and_a_table() {
        let src = format!("{HEAD}@cache\ndef f(n: int) -> int:\n    return n\n\n@ft.cache\ndef g(a, b):\n    return a\n");
        let m = parse(&src).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(m.cached().into_iter().collect::<Vec<_>>(), ["f", "g"]);
        let names: Vec<&str> = m
            .body
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::FuncDef(f) => Some(f.name.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["f.body'", "f", "g.body'", "g"]);
        // The tables are assigned before any code can call a function.
        assert!(matches!(m.body[0].kind, StmtKind::Assign { .. }));
    }

    #[test]
    fn only_a_bare_cache_on_a_top_level_def_is_accepted() {
        let f = "def f(n: int) -> int:\n    return n\n";
        assert!(err(&format!("@cache()\n{f}")).contains("without parentheses"));
        assert!(err(&format!("@ft.cache(1)\n{f}")).contains("without parentheses"));
        assert!(err(&format!("@ft.lru_cache\n{f}")).contains("use `@cache`"));
        assert!(err(&format!("@ft.wraps\n{f}")).contains("`functools.wraps` is not supported"));
        assert!(err(&format!("@cache\n@cache\n{f}")).contains("only to a top-level function"));
        assert!(err("@cache\nclass P:\n    pass\n").contains("top-level function"));
        let method = "class P:\n    @cache\n    def f(self, n: int) -> int:\n        return n\n";
        assert!(err(method).contains("only to a top-level function"));
        let nested = "def g() -> None:\n    @cache\n    def f(n: int) -> int:\n        return n\n";
        assert!(err(nested).contains("only to a top-level function"));
    }

    #[test]
    fn parameters_are_plain_and_read() {
        assert!(
            err("@cache\ndef f(n: int = 1) -> int:\n    return n\n").contains("plain positional")
        );
        assert!(
            err("@cache\ndef f(mut n: int) -> int:\n    return n\n").contains("cannot be `mut`")
        );
    }

    #[test]
    fn a_cached_name_is_only_called_by_position() {
        let f = "@cache\ndef f(n: int) -> int:\n    return n\n";
        assert!(err(&format!("{f}print(f(n=1))\n")).contains("positional arguments"));
        assert!(err(&format!("{f}g = f\n")).contains("not a function value"));
        assert!(err(&format!("{f}f.cache_clear()\n")).contains("`cache_clear` is not supported"));
        assert!(parse(&format!("{HEAD}{f}print(f(1))\n")).is_ok());
        // A parameter or local of the same name is no use of it.
        let shadow = "def g(f: int) -> int:\n    h = f + 1\n    return h\n";
        assert!(parse(&format!("{HEAD}{f}{shadow}")).is_ok());
    }

    #[test]
    fn imports_bind_the_decorator_only() {
        assert!(parse("from functools import lru_cache\n").is_err());
        let e = parse("from functools import cache, reduce\n").unwrap_err();
        assert!(e.contains("`functools.reduce` is not supported yet"), "{e}");
    }
}

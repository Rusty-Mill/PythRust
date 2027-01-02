//! Generator defs (step 7-2, D297, D298): the forms the parser refuses.
//! `yield` is a statement of a def's own body; what a generator may not
//! hold is decided here, so `check`, `run` and `build` agree.

use crate::ast::{self, Stmt, StmtKind};
use crate::diag::Result;

use super::error;

/// `x = yield` and `yield` as an expression (D298).
pub(super) const YIELD_EXPR: &str = "`yield` is a statement only: `x = yield ...`, \
    `r = yield from ...` and `yield` inside an expression are not supported yet";

/// `yield` under a `try` with a `finally` (D298).
pub(super) const YIELD_FINALLY: &str = "`yield` inside `try` with `finally` is not \
    supported yet (`try`/`except` is fine)";

/// `yield` under a `with` (D298: a `with` is a `try`/`finally`).
pub(super) const YIELD_WITH: &str = "`yield` inside `with` is not supported yet";

const YIELD_NESTED: &str = "`yield` in a nested `def` is not supported yet; \
    write the generator at the top level";

const RETURN_VALUE: &str = "a generator's `return value` is not supported yet; \
    use a bare `return`";

/// An error at the first `yield` of `blocks`, if there is one.
pub(super) fn refuse_yield(blocks: &[&[Stmt]], message: &str) -> Result<()> {
    match blocks.iter().find_map(|b| ast::yields(b).into_iter().next()) {
        Some(span) => Err(error(span, message)),
        None => Ok(()),
    }
}

/// What a def with `body` may not be if it holds a `yield`: nested
/// (`nested`), or returning a value.
pub(super) fn check_def(body: &[Stmt], nested: bool) -> Result<()> {
    let Some(first) = ast::yields(body).into_iter().next() else {
        return Ok(());
    };
    if nested {
        return Err(error(first, YIELD_NESTED));
    }
    match return_value(body) {
        Some(span) => Err(error(span, RETURN_VALUE)),
        None => Ok(()),
    }
}

/// The first `return` with a value in `body`.
fn return_value(body: &[Stmt]) -> Option<crate::span::Span> {
    body.iter().find_map(|s| match &s.kind {
        StmtKind::Return(Some(_)) => Some(s.span),
        _ => ast::children(s).find_map(return_value),
    })
}

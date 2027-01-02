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
    match blocks
        .iter()
        .find_map(|b| ast::yields(b).into_iter().next())
    {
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

#[cfg(test)]
mod tests {
    use crate::ast::StmtKind;
    use crate::{lexer, parser};

    fn parsed(src: &str) -> Result<crate::ast::Module, String> {
        let tokens = lexer::lex(src).map_err(|d| d.message)?;
        parser::parse(&tokens).map_err(|d| d.message)
    }

    fn refused(src: &str) -> String {
        match parsed(src) {
            Err(message) => message,
            Ok(_) => panic!("should be refused: {src}"),
        }
    }

    fn def(src: &str) -> crate::ast::FuncDef {
        let module = parsed(src).unwrap_or_else(|m| panic!("{m}"));
        let defs = module.body.into_iter().find_map(|s| match s.kind {
            StmtKind::FuncDef(f) => Some(f),
            _ => None,
        });
        defs.unwrap_or_else(|| panic!("no def in {src}"))
    }

    #[test]
    fn a_def_with_yield_is_a_generator_and_one_without_is_not() {
        assert!(def("def g():\n    yield 1\n").is_generator());
        assert!(
            def("def g(xs):\n    for x in xs:\n        if x:\n            yield x\n")
                .is_generator()
        );
        assert!(def("def g(xs):\n    yield from xs\n").is_generator());
        assert!(!def("def f():\n    return 1\n").is_generator());
    }

    #[test]
    fn yield_inside_try_except_and_a_bare_return_are_accepted() {
        let src = "def g():\n    try:\n        yield 1\n    except ValueError:\n        return\n";
        assert!(def(src).is_generator());
    }

    #[test]
    fn each_refused_form_is_named() {
        let cases = [
            ("def g():\n    x = yield 1\n", "a statement only"),
            ("def g():\n    r = yield from [1]\n", "a statement only"),
            ("def g():\n    print((yield 1))\n", "a statement only"),
            ("def g():\n    yield\n", "bare `yield`"),
            ("def g():\n    yield 1\n    return 2\n", "`return value`"),
            ("yield 1\n", "outside function"),
            (
                "def f():\n    def g():\n        yield 1\n    return 0\n",
                "nested `def`",
            ),
            (
                "def g():\n    try:\n        yield 1\n    finally:\n        pass\n",
                "`finally`",
            ),
            (
                "def g(p):\n    with open(p) as f:\n        yield f.read()\n",
                "inside `with`",
            ),
        ];
        for (src, want) in cases {
            let message = refused(src);
            assert!(
                message.contains(want),
                "{src:?} gave {message:?}, wanted {want:?}"
            );
        }
    }

    #[test]
    fn iterator_imports_and_the_unsupported_generator_types() {
        let ok = "from collections.abc import Iterator\ndef g() -> Iterator[int]:\n    yield 1\n";
        assert!(def(ok).is_generator());
        let both = "from collections.abc import Callable, Iterator as It\ndef g() -> It[int]:\n    yield 1\n";
        assert!(def(both).is_generator());
        for word in ["Generator", "Iterable"] {
            let message = refused(&format!("from collections.abc import {word}\n"));
            assert!(message.contains("write `Iterator[T]`"), "{message}");
        }
    }
}

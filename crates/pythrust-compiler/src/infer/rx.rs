//! `re` typing (D250, D251): the module's functions, a `re.Pattern`'s
//! methods and a `re.Match`'s. The parser has already put a module
//! function's arguments in CPython's positional order, defaults filled
//! (`stdlib::re_signature`), so the arguments here are exactly the
//! parameters.

use crate::ast::{Arg, Expr, ExprKind};
use crate::diag::Result;
use crate::re::Pattern;
use crate::span::Span;
use crate::stdlib::StdFn;

use super::ty::Type;
use super::{error, Checker};

/// What one parameter takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum P {
    Text,
    Count,
    Flags,
}

/// The names a `re.Pattern` has, as methods; those a `str` lacks are
/// told from other types' by the name alone.
const PATTERN_METHODS: [&str; 6] = ["search", "match", "fullmatch", "sub", "split", "findall"];

/// The names a `re.Match` has.
const MATCH_METHODS: [&str; 4] = ["group", "start", "end", "span"];

/// Whether `name` is a method only a `re.Pattern` or `re.Match` has
/// (`split` is a `str`'s too), so a call fixes an unknown receiver.
pub(super) fn only_re(name: &str) -> Option<Type> {
    match name {
        "search" | "match" | "fullmatch" | "sub" | "findall" => Some(Type::Pattern),
        "group" | "start" | "end" | "span" => Some(Type::Match),
        _ => None,
    }
}

/// The parameters and the result of a call to `f`, by the name a
/// program writes (`pattern` first, `flags` last) or on a pattern (just
/// the rest).
fn signature(f: StdFn, method: bool) -> Option<(Vec<P>, Type)> {
    let (t, c) = (P::Text, P::Count);
    let (rest, out) = match f {
        StdFn::ReSearch | StdFn::ReMatch | StdFn::ReFullmatch => {
            (vec![t], Type::Optional(Box::new(Type::Match)))
        }
        StdFn::ReSub => (vec![t, t, c], Type::Str),
        StdFn::ReSplit => (vec![t, c], Type::List(Box::new(Type::Str))),
        StdFn::ReFindall => (vec![t], Type::List(Box::new(Type::Str))),
        StdFn::ReCompile if !method => return Some((vec![t, P::Flags], Type::Pattern)),
        _ => return None,
    };
    Some(match method {
        true => (rest, out),
        false => ([vec![t], rest, vec![P::Flags]].concat(), out),
    })
}

impl Checker {
    /// A call to a module function of `re` (`compile`, `search`, ...).
    pub(super) fn re_call(&mut self, f: StdFn, args: &[Arg], span: Span) -> Result<Type> {
        let Some((params, out)) = signature(f, false) else {
            return Err(error(
                span,
                format!("internal: `{}` is not called", f.name()),
            ));
        };
        self.re_args(f.name(), &params, params.len(), args, span)?;
        if let Some(Arg { value, .. }) = args.first() {
            self.re_literal(f, value, args.get(1).map(|a| &a.value))?;
        }
        Ok(out)
    }

    /// A method of a `re.Pattern` or `re.Match`: `None` when `name` is
    /// neither's.
    pub(super) fn re_method(
        &mut self,
        name: &str,
        owner: &Type,
        args: &[Arg],
        span: Span,
    ) -> Result<Option<Type>> {
        if let Some(kw) = args.iter().find_map(|a| a.name.as_ref()) {
            let msg = format!("keyword `{}=` of `{name}` is not supported yet", kw.name);
            return Err(error(kw.span, msg));
        }
        match owner {
            Type::Pattern if PATTERN_METHODS.contains(&name) => {
                let f = StdFn::pattern_method(name);
                let Some((params, out)) = f.and_then(|f| signature(f, true)) else {
                    return Ok(None);
                };
                let what = format!("re.Pattern.{name}");
                let min = params.iter().filter(|p| **p != P::Count).count();
                self.re_args(&what, &params, min, args, span)?;
                Ok(Some(out))
            }
            Type::Match if MATCH_METHODS.contains(&name) => {
                let what = format!("re.Match.{name}");
                self.re_args(&what, &[P::Count], 0, args, span)?;
                let whole = args.first().is_none_or(|a| is_zero(&a.value));
                Ok(Some(match (name, whole) {
                    ("group", true) => Type::Str,
                    ("group", false) => Type::Optional(Box::new(Type::Str)),
                    ("span", _) => Type::Tuple(vec![Type::Int, Type::Int]),
                    _ => Type::Int,
                }))
            }
            _ => Ok(None),
        }
    }

    /// `args` against `params`, of which at least `min` are given.
    fn re_args(
        &mut self,
        what: &str,
        params: &[P],
        min: usize,
        args: &[Arg],
        span: Span,
    ) -> Result<()> {
        if args.len() < min || args.len() > params.len() {
            let msg = format!(
                "`{what}` takes {min} to {} arguments but {} were given",
                params.len(),
                args.len()
            );
            return Err(error(span, msg));
        }
        for (arg, p) in args.iter().zip(params) {
            let t = self.expr(&arg.value)?;
            let msg = format!("argument of `{what}`");
            match p {
                P::Text if matches!(self.subst.resolve(&t), Type::Func(..)) => {
                    let msg = "a callable `repl` of `re` is not supported yet";
                    return Err(error(arg.value.span, msg.to_string()));
                }
                P::Text => self.expect(arg.value.span, &Type::Str, &t, &msg)?,
                P::Count => self.expect(arg.value.span, &Type::Int, &t, &msg)?,
                P::Flags => self.re_flags(&arg.value)?,
            }
        }
        Ok(())
    }

    /// `flags`: `re.I`, `re.IGNORECASE` or `0` (D250); every other
    /// flag, and any computed value, is a named error.
    fn re_flags(&mut self, e: &Expr) -> Result<()> {
        self.expr(e)?;
        match &e.kind {
            ExprKind::Name(n) if n == "re.I" || n == "re.IGNORECASE" => Ok(()),
            ExprKind::Int(0) => Ok(()),
            _ => {
                let msg = "`flags` other than `re.I` of `re` is not supported yet";
                Err(error(e.span, msg.to_string()))
            }
        }
    }

    /// A pattern that is a string literal is checked now (D251): a
    /// syntax error or a construct `re` lacks is a compile error with
    /// CPython's text; `findall` and `split` refuse capture groups.
    fn re_literal(&mut self, f: StdFn, pattern: &Expr, repl: Option<&Expr>) -> Result<()> {
        let ExprKind::Str(text) = &pattern.kind else {
            return Ok(());
        };
        let compiled = Pattern::new(text, false).map_err(|e| error(pattern.span, e.to_string()))?;
        let refused = match f {
            StdFn::ReFindall => compiled.check_findall(),
            StdFn::ReSplit => compiled.check_split(),
            _ => Ok(()),
        };
        refused.map_err(|e| error(pattern.span, e.to_string()))?;
        if let (
            StdFn::ReSub,
            Some(Expr {
                kind: ExprKind::Str(r),
                span,
            }),
        ) = (f, repl)
        {
            crate::re::Template::new(r, compiled.groups())
                .map_err(|e| error(*span, e.to_string()))?;
        }
        Ok(())
    }
}

/// Whether `e` is the literal `0`.
fn is_zero(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Int(0))
}

#[cfg(test)]
mod tests {
    use crate::{infer, lexer, parser};

    /// The first error's message for `src`, `None` if it checks.
    fn refused(src: &str) -> Option<String> {
        let module = lexer::lex(src)
            .and_then(|t| parser::parse(&t))
            .map_err(|d| d.message);
        match module {
            Err(m) => Some(m),
            Ok(m) => infer::infer(&m).err().map(|d| d.message),
        }
    }

    #[test]
    fn matches_and_groups_are_typed() {
        let ok = "import re\nm = re.search(\"a\", \"a\")\nif m is not None:\n    s: str = m.group()\n    g = m.group(1)\n    n: int = m.start()\n    sp: tuple[int, int] = m.span()\n";
        assert_eq!(refused(ok), None);
        let bad = "import re\nm = re.search(\"a\", \"a\")\nprint(m.group())\n";
        assert!(refused(bad).is_some(), "a `re.Match | None` is not a match");
    }

    #[test]
    fn a_literal_pattern_is_checked_at_compile_time() {
        for (pat, want) in [
            ("a(", "missing ), unterminated subpattern at position 1"),
            ("(a)\\\\1", "`backreference` of `re` is not supported yet"),
            ("(?=a)", "`lookahead` of `re` is not supported yet"),
        ] {
            let src = format!("import re\nre.compile(\"{pat}\")\n");
            assert_eq!(refused(&src).as_deref(), Some(want), "{pat}");
        }
        let src = "import re\nre.sub(\"(a)\", \"\\\\2\", \"a\")\n";
        assert_eq!(
            refused(src).as_deref(),
            Some("invalid group reference 2 at position 1")
        );
    }

    #[test]
    fn only_re_i_and_zero_are_flags() {
        assert_eq!(refused("import re\nre.compile(\"a\", re.I)\n"), None);
        assert_eq!(refused("import re\nre.compile(\"a\", 0)\n"), None);
        let msg = refused("import re\nre.compile(\"a\", 8)\n");
        assert_eq!(
            msg.as_deref(),
            Some("`flags` other than `re.I` of `re` is not supported yet")
        );
    }
}

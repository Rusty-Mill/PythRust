//! `re` module calls, put in CPython's positional order (D250): later
//! stages see every parameter, a default filled in, so `flags=re.I`
//! and `re.sub(p, r, s, 2)` reach them alike.

use super::error;
use crate::ast::{Arg, Expr, ExprKind};
use crate::diag::Result;
use crate::span::Span;

/// The parameters of the module function `name`; one with a default has
/// it, always `0`.
fn params(name: &str) -> Option<&'static [(&'static str, bool)]> {
    Some(match name {
        "re.compile" => &[("pattern", false), ("flags", true)],
        "re.search" | "re.match" | "re.fullmatch" | "re.findall" => {
            &[("pattern", false), ("string", false), ("flags", true)]
        }
        "re.sub" => &[
            ("pattern", false),
            ("repl", false),
            ("string", false),
            ("count", true),
            ("flags", true),
        ],
        "re.split" => &[
            ("pattern", false),
            ("string", false),
            ("maxsplit", true),
            ("flags", true),
        ],
        _ => return None,
    })
}

/// `args` of a call to `func`, positional and in CPython's order when
/// `func` is a `re` module function; any other call unchanged.
pub(super) fn canonical(func: &Expr, args: Vec<Arg>) -> Result<Vec<Arg>> {
    let ExprKind::Name(name) = &func.kind else {
        return Ok(args);
    };
    let Some(params) = params(name) else {
        return Ok(args);
    };
    let mut slots: Vec<Option<Arg>> = vec![None; params.len()];
    let mut next = 0;
    for arg in args {
        let at = match &arg.name {
            None => {
                next += 1;
                next - 1
            }
            Some(kw) => params
                .iter()
                .position(|(p, _)| *p == kw.name)
                .ok_or_else(|| {
                    let msg = format!("`{name}` got an unexpected keyword argument `{}`", kw.name);
                    error(kw.span, msg)
                })?,
        };
        let Some(slot) = slots.get_mut(at) else {
            let msg = format!("`{name}` takes at most {} arguments", params.len());
            return Err(error(arg.span, msg));
        };
        if slot.is_some() {
            let msg = format!("`{name}` got multiple values for `{}`", params[at].0);
            return Err(error(arg.span, msg));
        }
        *slot = Some(Arg { name: None, ..arg });
    }
    slots
        .into_iter()
        .zip(params)
        .map(|(slot, (p, default))| match (slot, default) {
            (Some(arg), _) => Ok(arg),
            (None, true) => Ok(zero(func.span)),
            (None, false) => Err(error(
                func.span,
                format!("`{name}` is missing its `{p}` argument"),
            )),
        })
        .collect()
}

/// The default `0`.
fn zero(span: Span) -> Arg {
    Arg {
        name: None,
        value: Expr {
            kind: ExprKind::Int(0),
            span,
        },
        span,
    }
}

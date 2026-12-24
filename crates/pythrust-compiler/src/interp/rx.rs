//! `re` (D250, D251) for `run`: the module's functions, a `re.Pattern`'s
//! methods and a `re.Match`'s, over the runtime's engine (`re.rs`).
//! Inference proved the arguments' types; the parser put a module
//! function's in CPython's positional order, `flags` last.

use std::rc::Rc;

use super::builtins::Args;
use super::methods::Name;
use super::value::Value;
use super::{raised, rt_err, Exec};
use crate::exc::ExcKind;
use crate::re::{Match, Mode, Pattern};
use crate::re_parse::ReError;
use crate::span::Span;
use crate::stdlib::StdFn;

/// `re.I`'s value, CPython's.
const IGNORECASE: i64 = 2;

fn re_error<'m>(e: ReError, span: Span) -> super::Unwind<'m> {
    raised(ExcKind::Re, e.to_string(), span)
}

fn internal<'m>(what: &str, span: Span) -> super::Unwind<'m> {
    rt_err(span, format!("internal: {what}")).into()
}

/// A call to a module function of `re` by name; `None` for any other.
pub(super) fn module_call<'m>(f: StdFn, args: &Args<'m>) -> Option<Exec<'m, Value<'m>>> {
    let (first, rest) = match (f, args.positional.as_slice()) {
        (StdFn::ReFlag, _) => return Some(Ok(Value::Int(IGNORECASE))),
        (
            StdFn::ReCompile
            | StdFn::ReSearch
            | StdFn::ReMatch
            | StdFn::ReFullmatch
            | StdFn::ReSub
            | StdFn::ReSplit
            | StdFn::ReFindall,
            [first, rest @ ..],
        ) => (first, rest),
        _ => return None,
    };
    Some(compiled(f, first, rest, args.span))
}

fn compiled<'m>(
    f: StdFn,
    first: &Value<'m>,
    rest: &[Value<'m>],
    span: Span,
) -> Exec<'m, Value<'m>> {
    let (Value::Str(text), Some(Value::Int(flags))) = (first, rest.last()) else {
        return Err(internal("a `re` call without its pattern and flags", span));
    };
    let p = Pattern::new(text, flags & IGNORECASE != 0).map_err(|e| re_error(e, span))?;
    if f == StdFn::ReCompile {
        return Ok(Value::Pattern(Rc::new(p)));
    }
    let name = match f {
        StdFn::ReSearch => Name::Search,
        StdFn::ReMatch => Name::Match,
        StdFn::ReFullmatch => Name::Fullmatch,
        StdFn::ReSub => Name::Sub,
        StdFn::ReSplit => Name::Split,
        _ => Name::Findall,
    };
    pattern_call(name, &p, rest[..rest.len() - 1].to_vec(), span)
}

/// Method `name` of pattern `p`.
pub(super) fn pattern_call<'m>(
    name: Name,
    p: &Pattern,
    args: Vec<Value<'m>>,
    span: Span,
) -> Exec<'m, Value<'m>> {
    let count = |v: Option<&Value<'m>>| match v {
        Some(Value::Int(n)) => *n,
        _ => 0,
    };
    let strs = |xs: Vec<String>| Value::list(xs.iter().map(|s| Value::str(s)).collect());
    let done = match (name, args.as_slice()) {
        (Name::Search | Name::Match | Name::Fullmatch, [Value::Str(s)]) => {
            let mode = match name {
                Name::Search => Mode::Search,
                Name::Match => Mode::Match,
                _ => Mode::Full,
            };
            p.find_str(s, mode)
                .map(|m| m.map_or(Value::None, |m| Value::Match(Rc::new(m))))
        }
        (Name::Sub, [Value::Str(r), Value::Str(s), rest @ ..]) => {
            p.sub_str(r, s, count(rest.first())).map(|s| Value::str(&s))
        }
        (Name::Split, [Value::Str(s), rest @ ..]) => p.split_str(s, count(rest.first())).map(strs),
        (Name::Findall, [Value::Str(s)]) => p.findall_str(s).map(strs),
        _ => return Err(internal("a `re.Pattern` method's arguments", span)),
    };
    done.map_err(|e| re_error(e, span))
}

/// `m.group(n)`, `start`, `end` or `span` of match `m`; `n` defaults to
/// the whole match.
pub(super) fn match_call<'m>(
    name: Name,
    m: &Match,
    args: Vec<Value<'m>>,
    span: Span,
) -> Exec<'m, Value<'m>> {
    let n = match args.first() {
        None => 0,
        Some(Value::Int(n)) => *n,
        Some(Value::Bool(b)) => i64::from(*b),
        Some(_) => return Err(internal("a group that is not an int", span)),
    };
    let bad = |msg: &str| raised(ExcKind::Index, msg.to_string(), span);
    if name == Name::Group {
        let text = m.group(n).map_err(bad)?;
        return Ok(text.map_or(Value::None, |t| Value::str(&t)));
    }
    let (s, e) = m
        .span(n)
        .map_err(bad)?
        .map_or((-1, -1), |(s, e)| (s as i64, e as i64));
    Ok(match name {
        Name::Start => Value::Int(s),
        Name::End => Value::Int(e),
        _ => Value::Tuple(Rc::from(vec![Value::Int(s), Value::Int(e)])),
    })
}

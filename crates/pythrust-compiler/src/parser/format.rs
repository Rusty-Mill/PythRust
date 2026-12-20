//! `"...".format(...)` on a string literal (D217, D48): the parser writes
//! it as the f-string it would be, so the checker, the interpreter and
//! the native backend reuse the f-string engine and see no `str.format`:
//!
//! ```text
//! "a{}b{n!r:>5}".format(x, n=y)   ->   "a" + <format>(x, "", "") + "b" + <format>(y, "r", ">5")
//! ```
//!
//! The template is a literal so each field's spec can be read against
//! its argument's static type, as an f-string's is. There is no temporary
//! in the AST, so an argument written twice is evaluated twice: that is
//! only allowed for a name or a literal, and when any argument has side
//! effects every use must follow the call's own order (see [`check_order`]).

use super::error;
use super::fstring::{format_expr, join_parts, str_expr};
use crate::ast::{Arg, Expr, ExprKind};
use crate::diag::Result;
use crate::span::Span;

/// The argument a field names.
#[derive(Debug, Clone, PartialEq)]
enum Slot {
    Pos(usize),
    Key(String),
}

/// A template's literal text, or a field.
#[derive(Debug, Clone, PartialEq)]
enum Piece {
    Lit(String),
    Field {
        slot: Slot,
        conv: Option<char>,
        spec: String,
    },
}

/// How fields were numbered so far: CPython refuses to mix the two.
#[derive(Clone, Copy, PartialEq)]
enum Numbering {
    Unset,
    Auto(usize),
    Manual,
}

type Chars<'t> = std::iter::Peekable<std::str::Chars<'t>>;

const NESTED: &str = "a nested format spec (`{:{width}}`) is not supported yet";

/// The pieces of `template`, or CPython's message (or a "not supported
/// yet" one) for the first fault.
fn parse_template(template: &str) -> std::result::Result<Vec<Piece>, String> {
    let mut chars = template.chars().peekable();
    let (mut pieces, mut lit, mut numbering) = (Vec::new(), String::new(), Numbering::Unset);
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('{', Some('{')) | ('}', Some('}')) => {
                chars.next();
                lit.push(c);
            }
            ('}', _) => return Err("Single '}' encountered in format string".to_string()),
            ('{', None) => return Err("Single '{' encountered in format string".to_string()),
            ('{', _) => {
                if !lit.is_empty() {
                    pieces.push(Piece::Lit(std::mem::take(&mut lit)));
                }
                pieces.push(field(&mut chars, &mut numbering)?);
            }
            _ => lit.push(c),
        }
    }
    if !lit.is_empty() {
        pieces.push(Piece::Lit(lit));
    }
    Ok(pieces)
}

/// One field, after its `{`.
fn field(chars: &mut Chars, numbering: &mut Numbering) -> std::result::Result<Piece, String> {
    let name = field_name(chars)?;
    let slot = slot(&name, numbering)?;
    let conv = match chars.peek() {
        Some('!') => {
            chars.next();
            Some(conversion(chars)?)
        }
        _ => None,
    };
    let spec = match chars.next() {
        Some(':') => spec(chars)?,
        Some('}') => String::new(),
        _ => return Err("expected '}' before end of string".to_string()),
    };
    Ok(Piece::Field { slot, conv, spec })
}

/// A field's name: the text up to its `!`, `:` or `}`, left at it.
fn field_name(chars: &mut Chars) -> std::result::Result<String, String> {
    let mut text = String::new();
    while let Some(&c) = chars.peek() {
        if matches!(c, '!' | ':' | '}') {
            return Ok(text);
        }
        if c == '{' {
            return Err("unexpected '{' in field name".to_string());
        }
        text.push(c);
        chars.next();
    }
    Err("expected '}' before end of string".to_string())
}

/// `s` or `r`, then `:` or `}` (left in `chars`).
fn conversion(chars: &mut Chars) -> std::result::Result<char, String> {
    let Some(c) = chars.next() else {
        return Err("end of string while looking for conversion specifier".to_string());
    };
    if !matches!(chars.peek(), Some(':' | '}')) {
        return Err("expected ':' after conversion specifier".to_string());
    }
    match c {
        's' | 'r' => Ok(c),
        'a' => Err("the `!a` conversion is not supported yet".to_string()),
        _ => Err(format!("Unknown conversion specifier {c}")),
    }
}

/// A spec's text up to its `}`, which is consumed.
fn spec(chars: &mut Chars) -> std::result::Result<String, String> {
    let mut text = String::new();
    for c in chars.by_ref() {
        match c {
            '}' => return Ok(text),
            '{' => return Err(NESTED.to_string()),
            _ => text.push(c),
        }
    }
    Err("expected '}' before end of string".to_string())
}

/// The argument a field name picks; an empty name takes the next one.
fn slot(name: &str, numbering: &mut Numbering) -> std::result::Result<Slot, String> {
    if name.is_empty() {
        let next = match *numbering {
            Numbering::Manual => {
                let msg =
                    "cannot switch from manual field specification to automatic field numbering";
                return Err(msg.to_string());
            }
            Numbering::Unset => 0,
            Numbering::Auto(n) => n,
        };
        *numbering = Numbering::Auto(next + 1);
        return Ok(Slot::Pos(next));
    }
    if name.chars().all(|c| c.is_ascii_digit()) {
        if matches!(numbering, Numbering::Auto(_)) {
            let msg = "cannot switch from automatic field numbering to manual field specification";
            return Err(msg.to_string());
        }
        *numbering = Numbering::Manual;
        let index = name
            .parse()
            .map_err(|_| "Too many decimal digits in format string".to_string())?;
        return Ok(Slot::Pos(index));
    }
    if name.contains(['.', '[']) {
        let msg = "an attribute or index in a field name (`{0.x}`, `{0[i]}`) is not supported yet";
        return Err(msg.to_string());
    }
    if name
        .chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
    {
        return Ok(Slot::Key(name.to_string()));
    }
    Err(format!("the field name `{name}` is not supported yet"))
}

/// `template.format(args)` as the f-string it stands for.
pub(super) fn desugar(template: &str, args: &[Arg], span: Span) -> Result<Expr> {
    let pieces = parse_template(template).map_err(|msg| error(span, msg))?;
    let mut parts = Vec::with_capacity(pieces.len());
    let mut uses = Vec::new();
    for piece in &pieces {
        match piece {
            Piece::Lit(text) => parts.push(str_expr(text, span)),
            Piece::Field { slot, conv, spec } => {
                let index = arg_index(slot, args).map_err(|msg| error(span, msg))?;
                uses.push(index);
                let conv = conv.map_or(String::new(), String::from);
                parts.push(format_expr(args[index].value.clone(), &conv, spec, span)?);
            }
        }
    }
    let impure: Vec<bool> = args.iter().map(|a| !is_plain(&a.value)).collect();
    check_order(&uses, &impure).map_err(|msg| error(span, msg))?;
    if let Some(unused) = args
        .iter()
        .enumerate()
        .find(|(i, a)| !uses.contains(i) && !is_literal(&a.value))
    {
        let msg = "str.format: an unused argument that is not a literal is not supported yet";
        return Err(error(unused.1.span, msg));
    }
    join_parts(parts, span)
}

/// Where in the call a field's argument is written.
fn arg_index(slot: &Slot, args: &[Arg]) -> std::result::Result<usize, String> {
    match slot {
        Slot::Pos(i) => {
            let positional = args.iter().take_while(|a| a.name.is_none()).count();
            if *i < positional {
                return Ok(*i);
            }
            Err(format!(
                "Replacement index {i} out of range for positional args tuple"
            ))
        }
        Slot::Key(key) => args
            .iter()
            .position(|a| a.name.as_ref().is_some_and(|n| n.name == *key))
            .ok_or_else(|| format!("KeyError: '{key}'")),
    }
}

/// A name or a literal: reading it again has no effect.
fn is_plain(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Name(_)) || is_literal(e)
}

/// A literal: nothing to resolve, so an argument that is dropped loses
/// no diagnostic (a dropped name would lose its undefined-name error).
fn is_literal(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::None
    )
}

/// CPython evaluates every argument once, left to right. Here a field's
/// argument is evaluated where the field stands, so with any argument
/// that is not plain (`impure`), the fields (`uses`: argument indexes in
/// template order) must name arguments in the call's order, each at most
/// once, and none of the impure ones may be left out. A call with only
/// plain arguments may use them in any order and any number of times.
fn check_order(uses: &[usize], impure: &[bool]) -> std::result::Result<(), &'static str> {
    if !impure.contains(&true) {
        return Ok(());
    }
    let in_order = uses.windows(2).all(|w| w[0] < w[1]);
    let all_impure_used = (0..impure.len()).all(|i| !impure[i] || uses.contains(&i));
    if in_order && all_impure_used {
        return Ok(());
    }
    Err(
        "str.format: arguments with side effects must each be used once, in order, \
         by the template (not supported yet)",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(s: &str) -> Piece {
        Piece::Lit(s.to_string())
    }

    fn pos(i: usize, conv: Option<char>, spec: &str) -> Piece {
        Piece::Field {
            slot: Slot::Pos(i),
            conv,
            spec: spec.to_string(),
        }
    }

    #[test]
    fn auto_manual_and_keyword_fields() {
        assert_eq!(
            parse_template("a{}b{}").unwrap(),
            [lit("a"), pos(0, None, ""), lit("b"), pos(1, None, "")]
        );
        assert_eq!(
            parse_template("{1!r:>5}{0}").unwrap(),
            [pos(1, Some('r'), ">5"), pos(0, None, "")]
        );
        let key = Piece::Field {
            slot: Slot::Key("é_1".to_string()),
            conv: Some('s'),
            spec: ":^7".to_string(),
        };
        assert_eq!(parse_template("{é_1!s::^7}").unwrap(), [key]);
        assert_eq!(parse_template("").unwrap(), []);
    }

    #[test]
    fn doubled_braces_are_literal() {
        assert_eq!(
            parse_template("{{x}} {{{}}}").unwrap(),
            [lit("{x} {"), pos(0, None, ""), lit("}")]
        );
    }

    #[test]
    fn faults_carry_cpythons_message() {
        let cases = [
            ("a}", "Single '}' encountered in format string"),
            ("a{", "Single '{' encountered in format string"),
            ("{0", "expected '}' before end of string"),
            ("{0:>5", "expected '}' before end of string"),
            ("{!", "end of string while looking for conversion specifier"),
            ("{!rx}", "expected ':' after conversion specifier"),
            ("{!x}", "Unknown conversion specifier x"),
            (
                "{} {0}",
                "cannot switch from automatic field numbering to manual",
            ),
            (
                "{0} {}",
                "cannot switch from manual field specification to automatic",
            ),
            ("{a{b}}", "unexpected '{' in field name"),
        ];
        for (template, want) in cases {
            let msg = parse_template(template).unwrap_err();
            assert!(msg.contains(want), "{template:?}: {msg}");
        }
    }

    #[test]
    fn what_is_not_supported_yet_is_named() {
        for template in ["{0.real}", "{0[1]}", "{!a}", "{:{}}", "{a-b}", "{1a}"] {
            let msg = parse_template(template).unwrap_err();
            assert!(msg.contains("not supported yet"), "{template:?}: {msg}");
        }
    }

    #[test]
    fn order_rules() {
        // plain arguments: any order, any number of times
        assert!(check_order(&[1, 0, 0], &[false, false]).is_ok());
        // an impure argument forces call order, each once, none left out
        assert!(check_order(&[0, 1], &[true, false]).is_ok());
        assert!(check_order(&[0, 2], &[true, false, true]).is_ok());
        assert!(check_order(&[0], &[true, false, true]).is_err());
        assert!(check_order(&[1, 0], &[true, true]).is_err());
        assert!(check_order(&[0, 0], &[true]).is_err());
        assert!(check_order(&[], &[true]).is_err());
        assert!(check_order(&[0], &[true, false]).is_ok());
    }
}

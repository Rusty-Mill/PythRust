//! Format specs (`{x:>8.2f}`): CPython 3.13's mini-language for `int`,
//! `float` and `str`, as one safe module the interpreter, the checker and
//! the native runtime share (as `text.rs` and `fsum.rs` are shared).
//!
//! The spec is always a literal and the value's type is static, so a spec
//! the type refuses is known at compile time: [`check`] reports it with
//! CPython's message, and the formatters below cannot then fail. They still
//! return the same error for a spec that was not checked.

#![forbid(unsafe_code)]

/// What is being formatted. A `bool` with a spec formats as its `int`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int,
    Float,
    Str,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Int => "int",
            Kind::Float => "float",
            Kind::Str => "str",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Right,
    Center,
    /// Padding goes between the sign (or prefix) and the digits.
    Sign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sign {
    Minus,
    Plus,
    Space,
}

/// A parsed spec: `[[fill]align][sign][z][#][0][width][grouping][.precision][type]`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Spec {
    fill: Option<char>,
    align: Option<Align>,
    sign: Option<Sign>,
    zero_neg: bool,
    alt: bool,
    zero: bool,
    width: usize,
    group: Option<char>,
    prec: Option<usize>,
    ty: Option<char>,
}

fn align_of(c: char) -> Option<Align> {
    match c {
        '<' => Some(Align::Left),
        '>' => Some(Align::Right),
        '^' => Some(Align::Center),
        '=' => Some(Align::Sign),
        _ => None,
    }
}

/// A cursor over a spec's characters.
struct Chars<'s> {
    rest: &'s [char],
}

impl Chars<'_> {
    fn peek(&self) -> Option<char> {
        self.rest.first().copied()
    }

    fn eat(&mut self, pred: impl Fn(char) -> bool) -> Option<char> {
        let c = self.peek().filter(|c| pred(*c))?;
        self.rest = &self.rest[1..];
        Some(c)
    }

    /// A run of ASCII digits as a number; `Err` when it is too large.
    fn number(&mut self) -> Result<Option<usize>, String> {
        let mut n: Option<usize> = None;
        while let Some(c) = self.eat(|c| c.is_ascii_digit()) {
            let d = c as usize - '0' as usize;
            let big = || "Too many decimal digits in format string".to_string();
            let v = n.unwrap_or(0).checked_mul(10).ok_or_else(big)?;
            n = Some(
                v.checked_add(d)
                    .filter(|v| *v <= isize::MAX as usize)
                    .ok_or_else(big)?,
            );
        }
        Ok(n)
    }
}

fn parse(text: &str, kind: Kind) -> Result<Spec, String> {
    let chars: Vec<char> = text.chars().collect();
    let invalid = || {
        format!(
            "Invalid format specifier '{text}' for object of type '{}'",
            kind.name()
        )
    };
    let mut s = Spec {
        fill: None,
        align: None,
        sign: None,
        zero_neg: false,
        alt: false,
        zero: false,
        width: 0,
        group: None,
        prec: None,
        ty: None,
    };
    let mut c = Chars { rest: &chars };
    if let Some(a) = chars.get(1).copied().and_then(align_of) {
        s.fill = chars.first().copied();
        s.align = Some(a);
        c.rest = &chars[2..];
    } else if let Some(a) = c.eat(|c| align_of(c).is_some()) {
        s.align = align_of(a);
    }
    s.sign = c.eat(|c| "+- ".contains(c)).map(|c| match c {
        '+' => Sign::Plus,
        '-' => Sign::Minus,
        _ => Sign::Space,
    });
    s.zero_neg = c.eat(|c| c == 'z').is_some();
    s.alt = c.eat(|c| c == '#').is_some();
    if s.fill.is_none() && c.eat(|c| c == '0').is_some() {
        s.zero = true;
    }
    // A fill of `0` written as `0=` or `0>` is the same as the flag, for grouping.
    s.width = c.number()?.unwrap_or(0);
    s.group = c.eat(|c| c == ',' || c == '_');
    if s.group.is_some() && c.peek().is_some_and(|g| g == ',' || g == '_') {
        return Err("Cannot specify both ',' and '_'.".to_string());
    }
    if c.eat(|c| c == '.').is_some() {
        s.prec = Some(c.number()?.ok_or("Format specifier missing precision")?);
    }
    s.ty = c.eat(|_| true);
    if !c.rest.is_empty() {
        return Err(invalid());
    }
    if s.zero {
        s.fill = Some('0');
        s.align = s.align.or(Some(if kind == Kind::Str {
            Align::Left
        } else {
            Align::Sign
        }));
    }
    Ok(s)
}

/// The type codes each kind takes.
fn allowed(kind: Kind) -> &'static str {
    match kind {
        Kind::Int => "bcdoxXneEfFgG%",
        Kind::Float => "eEfFgGn%",
        Kind::Str => "s",
    }
}

/// Whether an `int` is formatted as a float (`{3:.2f}`).
fn int_as_float(s: &Spec) -> bool {
    s.ty.is_some_and(|t| "eEfFgG%".contains(t))
}

/// CPython's checks, in its order, so the first message is its message.
fn validate(kind: Kind, s: &Spec) -> Result<(), String> {
    let shown = s.ty.or((kind == Kind::Str).then_some('s'));
    if let (Some(g), Some(t)) = (s.group, shown) {
        let ok = match g {
            ',' => "defgEG%F".contains(t),
            _ => "defgEG%FbdoxX".contains(t),
        };
        if !ok {
            return Err(format!("Cannot specify '{g}' with '{t}'."));
        }
    }
    if let Some(t) = s.ty {
        if !allowed(kind).contains(t) {
            let name = kind.name();
            return Err(format!(
                "Unknown format code '{t}' for object of type '{name}'"
            ));
        }
    }
    match kind {
        Kind::Str => validate_str(s),
        Kind::Int if !int_as_float(s) => validate_int(s),
        _ => Ok(()),
    }
}

fn validate_int(s: &Spec) -> Result<(), String> {
    if s.prec.is_some() {
        return Err("Precision not allowed in integer format specifier".to_string());
    }
    if s.zero_neg {
        return Err(
            "Negative zero coercion (z) not allowed in integer format specifier".to_string(),
        );
    }
    if s.ty == Some('c') {
        return Err("format code 'c' is not supported yet".to_string());
    }
    Ok(())
}

fn validate_str(s: &Spec) -> Result<(), String> {
    let refused = |what: &str| Err(format!("{what} not allowed in string format specifier"));
    match (s.sign, s.zero_neg, s.alt, s.align) {
        (Some(Sign::Space), ..) => refused("Space"),
        (Some(_), ..) => refused("Sign"),
        (_, true, ..) => refused("Negative zero coercion (z)"),
        (_, _, true, _) => refused("Alternate form (#)"),
        (.., Some(Align::Sign)) => refused("'=' alignment"),
        _ => Ok(()),
    }
}

/// Whether `spec` is a valid spec for a value of `kind`: `Err` is
/// CPython's `ValueError` message.
pub fn check(kind: Kind, spec: &str) -> Result<(), String> {
    validate(kind, &parse(spec, kind)?)
}

fn parsed(kind: Kind, spec: &str) -> Result<Spec, String> {
    let s = parse(spec, kind)?;
    validate(kind, &s)?;
    Ok(s)
}

// ---- Layout ----

/// `text` padded to the spec's width with `fill`, by `align`.
fn pad(text: &str, width: usize, fill: char, align: Align) -> String {
    let len = text.chars().count();
    let Some(extra) = width.checked_sub(len).filter(|n| *n > 0) else {
        return text.to_string();
    };
    let (left, right) = match align {
        Align::Right | Align::Sign => (extra, 0),
        Align::Left => (0, extra),
        Align::Center => (extra / 2, extra - extra / 2),
    };
    let mut out = String::with_capacity(text.len() + extra);
    out.extend(std::iter::repeat_n(fill, left));
    out.push_str(text);
    out.extend(std::iter::repeat_n(fill, right));
    out
}

/// `digits` with `sep` between groups of `size`, counted from the right.
fn group(digits: &str, sep: char, size: usize) -> String {
    let n = digits.len();
    let mut out = String::with_capacity(n + n / size);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (n - i).is_multiple_of(size) {
            out.push(sep);
        }
        out.push(d);
    }
    out
}

/// A number split for layout: sign and prefix, the integer digits (which
/// grouping applies to), and the rest (a fraction, an exponent, a `%`).
struct Number {
    sign: &'static str,
    prefix: &'static str,
    digits: String,
    rest: String,
}

/// Lays `n` out by `s`: grouping, zero padding between sign and digits,
/// then fill and alignment.
fn layout(n: &Number, s: &Spec, group_size: usize) -> String {
    let head = format!("{}{}", n.sign, n.prefix);
    let fill = s.fill.unwrap_or(' ');
    let zero_pad = fill == '0' && s.align == Some(Align::Sign);
    let sep = s.group.filter(|_| s.ty != Some('n'));
    let mut digits = n.digits.clone();
    let grouped = |d: &str| sep.map_or_else(|| d.to_string(), |g| group(d, g, group_size));
    if zero_pad {
        let room = s
            .width
            .saturating_sub(head.chars().count() + n.rest.chars().count());
        while grouped(&digits).chars().count() < room {
            digits.insert(0, '0');
        }
    }
    let body = format!("{head}{}{}", grouped(&digits), n.rest);
    let align = s.align.unwrap_or(Align::Right);
    if align != Align::Sign {
        return pad(&body, s.width, fill, align);
    }
    let tail = body.chars().skip(head.chars().count()).collect::<String>();
    let width = s.width.saturating_sub(head.chars().count());
    format!("{head}{}", pad(&tail, width, fill, Align::Right))
}

fn sign_of(negative: bool, s: &Spec) -> &'static str {
    match (negative, s.sign) {
        (true, _) => "-",
        (false, Some(Sign::Plus)) => "+",
        (false, Some(Sign::Space)) => " ",
        (false, _) => "",
    }
}

// ---- str ----

/// `format(text, spec)` of a `str`.
pub fn format_str(text: &str, spec: &str) -> Result<String, String> {
    let s = parsed(Kind::Str, spec)?;
    let clipped: String = match s.prec {
        Some(p) => text.chars().take(p).collect(),
        None => text.to_string(),
    };
    let fill = s.fill.unwrap_or(' ');
    Ok(pad(&clipped, s.width, fill, s.align.unwrap_or(Align::Left)))
}

// ---- int ----

/// `format(n, spec)` of an `int`; `bool` formats through its int value.
pub fn format_int(n: i64, spec: &str) -> Result<String, String> {
    let s = parsed(Kind::Int, spec)?;
    if int_as_float(&s) {
        return float_with(n as f64, &s);
    }
    let (radix, prefix, upper) = match s.ty {
        Some('b') => (2, "0b", false),
        Some('o') => (8, "0o", false),
        Some('x') => (16, "0x", false),
        Some('X') => (16, "0X", true),
        _ => (10, "", false),
    };
    let mut digits = to_radix(n.unsigned_abs(), radix);
    if upper {
        digits = digits.to_uppercase();
    }
    let num = Number {
        sign: sign_of(n < 0, &s),
        prefix: if s.alt { prefix } else { "" },
        digits,
        rest: String::new(),
    };
    let size = if radix == 10 { 3 } else { 4 };
    Ok(layout(&num, &s, size))
}

fn to_radix(mut n: u64, radix: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(char::from_digit((n % radix) as u32, radix as u32).unwrap_or('0'));
        n /= radix;
    }
    out.iter().rev().collect()
}

// ---- float ----

/// `format(x, spec)` of a `float`.
pub fn format_float(x: f64, spec: &str) -> Result<String, String> {
    float_with(x, &parsed(Kind::Float, spec)?)
}

fn float_with(x: f64, s: &Spec) -> Result<String, String> {
    let upper = s.ty.is_some_and(char::is_uppercase);
    let scaled = if s.ty == Some('%') { x * 100.0 } else { x };
    let mut num = if scaled.is_finite() {
        finite(x.abs(), s)
    } else {
        let word = if x.is_nan() { "nan" } else { "inf" };
        let word = if upper {
            word.to_uppercase()
        } else {
            word.to_string()
        };
        Number {
            sign: "",
            prefix: "",
            digits: word,
            rest: if s.ty == Some('%') {
                "%".to_string()
            } else {
                String::new()
            },
        }
    };
    let negative = x.is_sign_negative() && !x.is_nan();
    let zero = scaled.is_finite()
        && num
            .digits
            .bytes()
            .chain(num.rest.bytes())
            .all(|b| !b.is_ascii_digit() || b == b'0');
    num.sign = sign_of(negative && !(s.zero_neg && zero), s);
    Ok(layout_float(&num, s))
}

/// An `inf` or `nan` is padded but never grouped.
fn layout_float(n: &Number, s: &Spec) -> String {
    if n.digits.bytes().all(|b| b.is_ascii_digit()) {
        return layout(n, s, 3);
    }
    layout(
        n,
        &Spec {
            group: None,
            ..s.clone()
        },
        3,
    )
}

/// The digits of `x` (finite, not negative) in `s`'s notation.
fn finite(x: f64, s: &Spec) -> Number {
    let ty = s.ty.unwrap_or('\0');
    let (int, frac, exp) = match ty.to_ascii_lowercase() {
        'f' => fixed(x, s.prec.unwrap_or(6)),
        '%' => fixed(x * 100.0, s.prec.unwrap_or(6)),
        'e' => scientific(x, s.prec.unwrap_or(6) + 1),
        'g' | 'n' => general(x, s.prec.unwrap_or(6).max(1), s.alt, false),
        _ => match s.prec {
            None => shortest(x),
            Some(p) => dot_zero(general(x, p.max(1), s.alt, true)),
        },
    };
    let dot = if frac.is_empty() && !s.alt { "" } else { "." };
    let exponent = exp.map_or(String::new(), |e| {
        let letter = if ty.is_uppercase() { 'E' } else { 'e' };
        format!("{letter}{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
    });
    let percent = if ty == '%' { "%" } else { "" };
    Number {
        sign: "",
        prefix: "",
        digits: int,
        rest: format!("{dot}{frac}{exponent}{percent}"),
    }
}

/// Integer digits, fraction digits and an optional exponent.
type Parts = (String, String, Option<i32>);

fn fixed(x: f64, prec: usize) -> Parts {
    let text = format!("{x:.prec$}");
    match text.split_once('.') {
        Some((i, f)) => (i.to_string(), f.to_string(), None),
        None => (text, String::new(), None),
    }
}

/// `x` as `sig` significant digits and a decimal exponent, rounded to
/// nearest, ties to even on the exact binary value.
fn digits(x: f64, sig: Option<usize>) -> (String, i32) {
    let text = match sig {
        Some(n) => format!("{x:.p$e}", p = n - 1),
        None => format!("{x:e}"),
    };
    let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
    (mantissa.replace('.', ""), exp.parse().unwrap_or(0))
}

fn scientific(x: f64, sig: usize) -> Parts {
    let (d, e) = digits(x, Some(sig));
    (d[..1].to_string(), d[1..].to_string(), Some(e))
}

/// `d` (digits, the first of weight 10^`e`) in positional notation.
fn positional(d: &str, e: i32) -> (String, String) {
    if e < 0 {
        let zeros = "0".repeat((-e - 1) as usize);
        return ("0".to_string(), format!("{zeros}{d}"));
    }
    let cut = (e as usize + 1).min(d.len());
    let int = format!("{}{}", &d[..cut], "0".repeat(e as usize + 1 - cut));
    (int, d[cut..].to_string())
}

/// `g`: `dot_zero` is set for an omitted type, whose positional notation
/// ends one exponent sooner.
fn general(x: f64, prec: usize, keep_zeros: bool, dot_zero: bool) -> Parts {
    let (d, e) = digits(x, Some(prec));
    let limit = prec as i32 - i32::from(dot_zero);
    let (int, mut frac, exp) = if e >= -4 && e < limit {
        let (i, f) = positional(&d, e);
        (i, f, None)
    } else {
        (d[..1].to_string(), d[1..].to_string(), Some(e))
    };
    if !keep_zeros {
        frac.truncate(frac.trim_end_matches('0').len());
    }
    (int, frac, exp)
}

/// A result with no fraction and no exponent gets `.0` (type omitted).
fn dot_zero((int, frac, exp): Parts) -> Parts {
    match (frac.is_empty(), exp) {
        (true, None) => (int, "0".to_string(), None),
        _ => (int, frac, exp),
    }
}

/// `repr`'s notation: shortest digits, an exponent below 1e-4 and from 1e16.
fn shortest(x: f64) -> Parts {
    let (d, e) = digits(x, None);
    if (-4..16).contains(&e) {
        let (i, f) = positional(&d, e);
        return dot_zero((i, f.trim_end_matches('0').to_string(), None));
    }
    (d[..1].to_string(), d[1..].to_string(), Some(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected values are CPython 3.13's `format(value, spec)`.
    #[test]
    fn ints_match_cpython() {
        let cases: [(i64, &str, &str); 13] = [
            (1234567, ",d", "1,234,567"),
            (-42, "+08", "-0000042"),
            (255, "#010x", "0x000000ff"),
            (255, "_b", "1111_1111"),
            (5, "^7", "   5   "),
            (-5, "*<6", "-5****"),
            (1, "04,", "0,001"),
            (255, "#_x", "0xff"),
            (3, ".2f", "3.00"),
            (7, "%", "700.000000%"),
            (0, "b", "0"),
            (i64::MIN, "x", "-8000000000000000"),
            (65, "5", "   65"),
        ];
        for (n, spec, want) in cases {
            assert_eq!(format_int(n, spec).as_deref(), Ok(want), "{n} {spec:?}");
        }
    }

    #[test]
    fn floats_match_cpython() {
        let cases: [(f64, &str, &str); 22] = [
            (2.5, ".0f", "2"),
            (0.5, ".0f", "0"),
            (1e16, "", "1e+16"),
            (1e-5, "", "1e-05"),
            (123456.789, ".3", "1.23e+05"),
            (100.0, ".3", "1e+02"),
            (12.0, ".3", "12.0"),
            (f64::INFINITY, "010", "0000000inf"),
            (f64::NAN, "+", "+nan"),
            (-0.0, "z.1f", "0.0"),
            (-0.0, "", "-0.0"),
            (1234.5, "010,.1f", "0,001,234.5"),
            (1e22, "g", "1e+22"),
            (1.2345e-5, ".3g", "1.23e-05"),
            (1.5, "#.0f", "2."),
            (0.1, ".20f", "0.10000000000000000555"),
            (2.675, ".2f", "2.67"),
            (1.0, "%", "100.000000%"),
            (12345.6789, "e", "1.234568e+04"),
            (5e-324, ".3e", "4.941e-324"),
            (99999.5, ".0f", "100000"),
            (f64::NEG_INFINITY, ">6.1f", "  -inf"),
        ];
        for (x, spec, want) in cases {
            assert_eq!(format_float(x, spec).as_deref(), Ok(want), "{x} {spec:?}");
        }
    }

    /// Width and precision count code points, not bytes.
    #[test]
    fn strs_count_code_points() {
        let cases = [
            ("héllo", "^9", "  héllo  "),
            ("日本語", "*>5", "**日本語"),
            ("abcdef", ".3", "abc"),
            ("ab", "05", "ab000"),
            ("🙂", "<3", "🙂  "),
        ];
        for (text, spec, want) in cases {
            assert_eq!(
                format_str(text, spec).as_deref(),
                Ok(want),
                "{text} {spec:?}"
            );
        }
    }

    /// A spec the type refuses reports CPython's message.
    #[test]
    fn refused_specs_say_why() {
        let cases = [
            (
                Kind::Str,
                "d",
                "Unknown format code 'd' for object of type 'str'",
            ),
            (
                Kind::Str,
                "+",
                "Sign not allowed in string format specifier",
            ),
            (
                Kind::Str,
                "=5",
                "'=' alignment not allowed in string format specifier",
            ),
            (Kind::Str, ",", "Cannot specify ',' with 's'."),
            (
                Kind::Int,
                ".2",
                "Precision not allowed in integer format specifier",
            ),
            (Kind::Int, ",x", "Cannot specify ',' with 'x'."),
            (Kind::Int, ",_", "Cannot specify both ',' and '_'."),
            (
                Kind::Int,
                "z",
                "Negative zero coercion (z) not allowed in integer format specifier",
            ),
            (
                Kind::Int,
                "s",
                "Unknown format code 's' for object of type 'int'",
            ),
            (Kind::Int, "5.", "Format specifier missing precision"),
            (
                Kind::Float,
                "d",
                "Unknown format code 'd' for object of type 'float'",
            ),
            (
                Kind::Float,
                "5ff",
                "Invalid format specifier '5ff' for object of type 'float'",
            ),
            (
                Kind::Float,
                "99999999999999999999",
                "Too many decimal digits in format string",
            ),
        ];
        for (kind, spec, why) in cases {
            assert_eq!(check(kind, spec), Err(why.to_string()), "{kind:?} {spec:?}");
        }
    }

    #[test]
    fn accepted_neighbours() {
        for (kind, spec) in [
            (Kind::Str, "<5"),
            (Kind::Int, "5d"),
            (Kind::Int, "_x"),
            (Kind::Int, ".2f"),
            (Kind::Float, "z.2f"),
            (Kind::Float, ""),
        ] {
            assert_eq!(check(kind, spec), Ok(()), "{kind:?} {spec:?}");
        }
    }

    #[test]
    fn int_type_c_is_a_named_gap() {
        let gap = "format code 'c' is not supported yet".to_string();
        assert_eq!(check(Kind::Int, "c"), Err(gap));
    }
}

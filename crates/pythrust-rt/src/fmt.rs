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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// The most characters of a spec that [`parse`] reads without a buffer
/// of their own.
const SHORT_SPEC: usize = 24;

fn parse(text: &str, kind: Kind) -> Result<Spec, String> {
    // A spec is a few characters: they sit on the stack unless it is
    // unusually long.
    let mut short = ['\0'; SHORT_SPEC];
    let long: Vec<char>;
    let count = text.chars().count();
    let chars: &[char] = match short.get_mut(..count) {
        Some(room) => {
            room.iter_mut()
                .zip(text.chars())
                .for_each(|(at, c)| *at = c);
            room
        }
        None => {
            long = text.chars().collect();
            &long
        }
    };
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
    let mut c = Chars { rest: chars };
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
    thread_local! {
        static SEEN: [std::cell::Cell<Option<(u64, Kind, Spec)>>; SEEN_SPECS] =
            const { [const { std::cell::Cell::new(None) }; SEEN_SPECS] };
    }
    // A program formats with a few specs, many times each: one that is
    // short enough to be a word is looked up by its text, not read again.
    let Some(key) = spec_key(spec) else {
        return checked(kind, spec);
    };
    let at = (key ^ key >> 7 ^ key >> 17) as usize % SEEN_SPECS;
    let seen = SEEN.try_with(|all| all[at].get()).ok().flatten();
    if let Some((_, _, s)) = seen.filter(|(k, of, _)| *k == key && *of == kind) {
        return Ok(s);
    }
    let s = checked(kind, spec)?;
    // Without the thread's locals (it is ending), nothing is remembered.
    let _ = SEEN.try_with(|all| all[at].set(Some((key, kind, s))));
    Ok(s)
}

/// How many specs a thread remembers ([`parsed`]).
const SEEN_SPECS: usize = 8;

/// A spec of at most seven bytes as one word, its length in the eighth:
/// two specs share a word only when they are the same text.
fn spec_key(spec: &str) -> Option<u64> {
    let bytes = spec.as_bytes();
    let mut word = [0; 8];
    word.get_mut(..7)?
        .get_mut(..bytes.len())?
        .copy_from_slice(bytes);
    word[7] = bytes.len() as u8;
    Some(u64::from_le_bytes(word))
}

/// `spec` read and checked for `kind`.
fn checked(kind: Kind, spec: &str) -> Result<Spec, String> {
    let s = parse(spec, kind)?;
    validate(kind, &s)?;
    Ok(s)
}

// ---- Layout ----

/// `text` padded to the spec's width with `fill`, by `align`.
fn pad(text: &str, width: usize, fill: char, align: Align, out: &mut String) {
    let len = text.chars().count();
    let Some(extra) = width.checked_sub(len).filter(|n| *n > 0) else {
        return out.push_str(text);
    };
    let (left, right) = match align {
        Align::Right | Align::Sign => (extra, 0),
        Align::Left => (0, extra),
        Align::Center => (extra / 2, extra - extra / 2),
    };
    out.reserve(text.len() + extra);
    out.extend(std::iter::repeat_n(fill, left));
    out.push_str(text);
    out.extend(std::iter::repeat_n(fill, right));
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

/// The most bytes a [`Piece`] keeps without a buffer of its own.
const PIECE: usize = 40;

/// One part of a number's text. A short one, as nearly all are, sits in
/// the value itself, so formatting a number allocates only its result.
#[derive(Debug, PartialEq)]
enum Piece {
    Short { len: usize, bytes: [u8; PIECE] },
    Long(String),
}

impl Piece {
    fn new() -> Piece {
        Piece::Short {
            len: 0,
            bytes: [0; PIECE],
        }
    }

    /// What `args` write.
    fn written(args: std::fmt::Arguments) -> Piece {
        let mut piece = Piece::new();
        // A piece takes any text, so only a value's own `Display` could
        // fail here; it is then written the ordinary way.
        match std::fmt::write(&mut piece, args) {
            Ok(()) => piece,
            Err(_) => Piece::Long(args.to_string()),
        }
    }

    fn as_str(&self) -> &str {
        match self {
            // Only whole strings are copied in, so the bytes are UTF-8.
            Piece::Short { len, bytes } => std::str::from_utf8(&bytes[..*len]).unwrap_or(""),
            Piece::Long(text) => text,
        }
    }

    fn push_str(&mut self, more: &str) {
        match self {
            Piece::Short { len, bytes } => match bytes.get_mut(*len..*len + more.len()) {
                Some(room) => {
                    room.copy_from_slice(more.as_bytes());
                    *len += more.len();
                }
                None => *self = Piece::Long([self.as_str(), more].concat()),
            },
            Piece::Long(text) => text.push_str(more),
        }
    }

    fn push(&mut self, c: char) {
        self.push_str(c.encode_utf8(&mut [0; 4]));
    }
}

impl std::fmt::Write for Piece {
    fn write_str(&mut self, more: &str) -> std::fmt::Result {
        self.push_str(more);
        Ok(())
    }
}

impl std::ops::Deref for Piece {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for Piece {
    fn from(text: &str) -> Piece {
        let mut piece = Piece::new();
        piece.push_str(text);
        piece
    }
}

/// A number split for layout: sign and prefix, the integer digits (which
/// grouping applies to), and the rest (a fraction, an exponent, a `%`).
struct Number {
    sign: &'static str,
    prefix: &'static str,
    digits: Piece,
    rest: Piece,
}

/// Lays `n` out by `s`: grouping, zero padding between sign and digits,
/// then fill and alignment. Every width is counted first, so the result
/// is written once, into one buffer.
fn layout(n: &Number, s: &Spec, group_size: usize, out: &mut String) {
    // Each piece is read as text once: a short one is checked as it is.
    lay(n.sign, n.prefix, (&n.digits, &n.rest), s, group_size, out);
}

/// [`layout`] of a number's parts as texts: `digits` and what follows
/// them. An int's digits come straight from where they were written.
fn lay(
    sign: &str,
    prefix: &str,
    (digits, tail): (&str, &str),
    s: &Spec,
    group_size: usize,
    out: &mut String,
) {
    let fill = s.fill.unwrap_or(' ');
    let zero_pad = fill == '0' && s.align == Some(Align::Sign);
    let sep = s.group.filter(|_| s.ty != Some('n'));
    // The characters `count` digits take once grouped.
    let grouped = |count: usize| match sep {
        Some(_) => count + count.saturating_sub(1) / group_size,
        None => count,
    };
    // Sign and prefix are ASCII; the digits are, or are `inf` or `nan`.
    let head = sign.len() + prefix.len();
    let rest = tail.chars().count();
    let mut count = digits.len();
    if zero_pad {
        let room = s.width.saturating_sub(head + rest);
        while grouped(count) < room {
            count += 1;
        }
    }
    let extra = s.width.saturating_sub(head + grouped(count) + rest);
    let (left, inner, right) = match s.align.unwrap_or(Align::Right) {
        Align::Right => (extra, 0, 0),
        Align::Left => (0, 0, extra),
        Align::Center => (extra / 2, 0, extra - extra / 2),
        Align::Sign => (0, extra, 0),
    };
    let fills = |out: &mut String, times: usize| out.extend(std::iter::repeat_n(fill, times));
    out.reserve(s.width.max(head + grouped(count) + tail.len()) + 8);
    fills(out, left);
    out.push_str(sign);
    out.push_str(prefix);
    fills(out, inner);
    let zeros = count - digits.len();
    match sep {
        None => {
            out.extend(std::iter::repeat_n('0', zeros));
            out.push_str(digits);
        }
        // Grouped once, at the final count of digits.
        Some(sep) => {
            let mut padded = "0".repeat(zeros);
            padded.push_str(digits);
            out.push_str(&group(&padded, sep, group_size));
        }
    }
    out.push_str(tail);
    fills(out, right);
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
    let mut out = String::new();
    format_str_into(text, spec, &mut out)?;
    Ok(out)
}

/// [`format_str`], appended to `out`: a caller that keeps one buffer
/// formats without a buffer made and freed for each value.
pub fn format_str_into(text: &str, spec: &str, out: &mut String) -> Result<(), String> {
    let s = parsed(Kind::Str, spec)?;
    let clipped = match s.prec {
        Some(p) => text
            .char_indices()
            .nth(p)
            .map_or(text, |(at, _)| &text[..at]),
        None => text,
    };
    let fill = s.fill.unwrap_or(' ');
    pad(clipped, s.width, fill, s.align.unwrap_or(Align::Left), out);
    Ok(())
}

// ---- int ----

/// `format(n, spec)` of an `int`; `bool` formats through its int value.
pub fn format_int(n: i64, spec: &str) -> Result<String, String> {
    let mut out = String::new();
    format_int_into(n, spec, &mut out)?;
    Ok(out)
}

/// [`format_int`], appended to `out`, as [`format_str_into`].
pub fn format_int_into(n: i64, spec: &str, out: &mut String) -> Result<(), String> {
    let s = parsed(Kind::Int, spec)?;
    if int_as_float(&s) {
        return float_with(n as f64, &s, out);
    }
    let (radix, prefix, upper) = match s.ty {
        Some('b') => (2, "0b", false),
        Some('o') => (8, "0o", false),
        Some('x') => (16, "0x", false),
        Some('X') => (16, "0X", true),
        _ => (10, "", false),
    };
    // The digits are laid out from the buffer they are written to.
    let mut buffer = [b'0'; 64];
    let at = radix_into(n.unsigned_abs(), radix, &mut buffer);
    if upper {
        buffer.make_ascii_uppercase();
    }
    let digits = std::str::from_utf8(&buffer[at..]).unwrap_or("0");
    let prefix = if s.alt { prefix } else { "" };
    let size = if radix == 10 { 3 } else { 4 };
    lay(sign_of(n < 0, &s), prefix, (digits, ""), &s, size, out);
    Ok(())
}

fn to_radix(n: u64, radix: u64) -> Piece {
    let mut digits = [b'0'; 64];
    let at = radix_into(n, radix, &mut digits);
    // ASCII digits, copied in as one text.
    Piece::from(std::str::from_utf8(&digits[at..]).unwrap_or("0"))
}

/// Writes `n` in base `radix` (2, 8, 16, or else 10) at the end of
/// `digits`, a `u64` having at most 64 of them; where they start.
fn radix_into(n: u64, radix: u64, digits: &mut [u8; 64]) -> usize {
    // Each base is its own loop, so each divides by a constant: a
    // division by a base read at run time costs several times as much.
    match radix {
        2 => digits_into(n, digits, |n| (n % 2, n / 2)),
        8 => digits_into(n, digits, |n| (n % 8, n / 8)),
        16 => digits_into(n, digits, |n| (n % 16, n / 16)),
        _ => digits_into(n, digits, |n| (n % 10, n / 10)),
    }
}

/// Writes the digits of `n` at the end of `digits`, least first from
/// the back, `step` giving a digit and what is left; where they start.
#[inline]
fn digits_into(mut n: u64, digits: &mut [u8; 64], step: impl Fn(u64) -> (u64, u64)) -> usize {
    let mut at = digits.len();
    while n > 0 && at > 0 {
        at -= 1;
        let (digit, left) = step(n);
        digits[at] = b"0123456789abcdef"[digit as usize % 16];
        n = left;
    }
    // Zero has no digit of its own in the loop: its one `0`.
    at.min(digits.len() - 1)
}

// ---- float ----

/// `format(x, spec)` of a `float`.
pub fn format_float(x: f64, spec: &str) -> Result<String, String> {
    let mut out = String::new();
    format_float_into(x, spec, &mut out)?;
    Ok(out)
}

/// [`format_float`], appended to `out`, as [`format_str_into`].
pub fn format_float_into(x: f64, spec: &str, out: &mut String) -> Result<(), String> {
    float_with(x, &parsed(Kind::Float, spec)?, out)
}

fn float_with(x: f64, s: &Spec, out: &mut String) -> Result<(), String> {
    if fixed_into(x, s, out).is_some() {
        return Ok(());
    }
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
            digits: Piece::from(word.as_str()),
            rest: Piece::from(if s.ty == Some('%') { "%" } else { "" }),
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
    layout_float(&num, s, out);
    Ok(())
}

/// An `inf` or `nan` is padded but never grouped.
/// Fixed notation (`f`, `F`, `%`) of a finite `x` whose digits fit a
/// machine word, laid out from the buffers they are written to, with no
/// piece built between; `None`, having written nothing, for any other
/// value or spec, which [`float_with`] formats the general way.
fn fixed_into(x: f64, s: &Spec, out: &mut String) -> Option<()> {
    let ty = s.ty?.to_ascii_lowercase();
    let scale = match ty {
        'f' => 1.0,
        '%' => 100.0,
        _ => return None,
    };
    let prec = s.prec.unwrap_or(6);
    let whole = u64::try_from(fixed_units(x.abs() * scale, prec)?).ok()?;
    let mut buffer = [b'0'; 64];
    let at = radix_into(whole, 10, &mut buffer);
    let text = std::str::from_utf8(&buffer[at..]).ok()?;
    // What follows the integer digits: the point, the fraction padded
    // to `prec` digits with leading zeros, and a `%`.
    let mut after = [b'0'; 48];
    let (int, frac) = match text.len().checked_sub(prec).filter(|cut| *cut > 0) {
        Some(cut) => text.split_at(cut),
        // Less than one: every digit is in the fraction.
        None => ("0", text),
    };
    let mut len = 0;
    if prec > 0 || s.alt {
        *after.get_mut(len)? = b'.';
        len += 1;
    }
    if prec > 0 {
        let zeros = prec - frac.len();
        after
            .get_mut(len + zeros..len + prec)?
            .copy_from_slice(frac.as_bytes());
        len += prec;
    }
    if ty == '%' {
        *after.get_mut(len)? = b'%';
        len += 1;
    }
    let rest = std::str::from_utf8(after.get(..len)?).ok()?;
    let negative = x.is_sign_negative();
    let sign = sign_of(negative && !(s.zero_neg && whole == 0), s);
    lay(sign, "", (int, rest), s, 3, out);
    Some(())
}

fn layout_float(n: &Number, s: &Spec, out: &mut String) {
    if n.digits.bytes().all(|b| b.is_ascii_digit()) {
        return layout(n, s, 3, out);
    }
    layout(n, &Spec { group: None, ..*s }, 3, out)
}

/// The digits of `x` (finite, not negative) in `s`'s notation.
fn finite(x: f64, s: &Spec) -> Number {
    let ty = s.ty.unwrap_or('\0');
    // Fixed notation, the usual one, is split in place: its digits stay
    // in the text they were written to.
    let scale = match ty.to_ascii_lowercase() {
        'f' => Some(1.0),
        '%' => Some(100.0),
        _ => None,
    };
    if let Some(scale) = scale {
        let (digits, mut rest) = fixed(x * scale, s.prec.unwrap_or(6));
        if rest.is_empty() && s.alt {
            rest.push('.');
        }
        if ty == '%' {
            rest.push('%');
        }
        return Number {
            sign: "",
            prefix: "",
            digits,
            rest,
        };
    }
    let (int, frac, exp) = match ty.to_ascii_lowercase() {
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
        digits: Piece::from(int.as_str()),
        rest: Piece::written(format_args!("{dot}{frac}{exponent}{percent}")),
    }
}

/// Integer digits, fraction digits and an optional exponent.
type Parts = (String, String, Option<i32>);

/// `x` in fixed notation with `prec` fraction digits: its integer
/// digits, then the point and the fraction when there is one.
fn fixed(x: f64, prec: usize) -> (Piece, Piece) {
    if let Some(parts) = fixed_exact(x, prec) {
        return parts;
    }
    let text = Piece::written(format_args!("{x:.prec$}"));
    let point = text.find('.').unwrap_or(text.len());
    let (digits, rest) = text.split_at(point);
    (Piece::from(digits), Piece::from(rest))
}

/// The most fraction digits [`fixed_exact`] takes: `2^53 * 10^22` still
/// fits 128 bits.
const EXACT_PREC: usize = 22;

/// [`fixed`] by integer arithmetic, for a finite `x` that is not
/// negative, of ordinary size, to at most [`EXACT_PREC`] digits. A
/// float is a whole number `m` times a power of two, so `x * 10^prec`
/// is `m * 10^prec` shifted: exact in 128 bits, and rounded to nearest
/// with ties to even from the bits shifted out, which is the rounding
/// of the exact value that the general formatter does digit by digit.
/// `None` when the product or the shift does not fit.
fn fixed_exact(x: f64, prec: usize) -> Option<(Piece, Piece)> {
    let whole = fixed_units(x, prec)?;
    // Most results fit a machine word, which is written faster.
    let text = match u64::try_from(whole) {
        Ok(small) => to_radix(small, 10),
        Err(_) => Piece::written(format_args!("{whole}")),
    };
    if prec == 0 {
        return Some((text, Piece::new()));
    }
    let mut rest = Piece::from(".");
    let Some(cut) = text.len().checked_sub(prec).filter(|cut| *cut > 0) else {
        // Less than one: every digit is in the fraction, after zeros.
        (text.len()..prec).for_each(|_| rest.push('0'));
        rest.push_str(&text);
        return Some((Piece::from("0"), rest));
    };
    let (int, frac) = text.split_at(cut);
    rest.push_str(frac);
    Some((Piece::from(int), rest))
}

/// `x * 10^prec` rounded to a whole number, ties to even on the exact
/// value: the digits of `x` to `prec` places, as one integer. For a
/// finite `x` that is not negative; `None` past [`EXACT_PREC`] places or
/// when the product or its shift does not fit 128 bits.
pub fn fixed_units(x: f64, prec: usize) -> Option<u128> {
    if !x.is_finite() || x.is_sign_negative() && x != 0.0 || prec > EXACT_PREC {
        return None;
    }
    let bits = x.to_bits();
    let (biased, fraction) = ((bits >> 52) & 0x7ff, bits & ((1 << 52) - 1));
    // A subnormal has no hidden bit and the least exponent.
    let (m, e) = match biased {
        0 => (fraction, -1074),
        _ => (fraction | 1 << 52, i32::try_from(biased).ok()? - 1075),
    };
    let scaled = u128::from(m) * 10_u128.pow(u32::try_from(prec).ok()?);
    let whole = match u32::try_from(e) {
        Ok(up) if up < scaled.leading_zeros() => scaled << up,
        Ok(_) => return None,
        Err(_) => {
            let down = e.unsigned_abs();
            if down > 127 {
                return None;
            }
            let (kept, lost) = (scaled >> down, scaled & ((1 << down) - 1));
            let half = 1_u128 << (down - 1);
            let up = lost > half || lost == half && kept & 1 == 1;
            kept + u128::from(up)
        }
    };
    Some(whole)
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

    #[test]
    fn fixed_floats_from_buffers_match_std_and_the_general_path() {
        let values = [
            0.0,
            -0.0,
            0.5,
            1.5,
            2.5,
            0.125,
            0.0004,
            0.0005,
            0.9995,
            1.0,
            9.999,
            12.345,
            1234.5678,
            0.37,
            142857.142857,
            1e15,
            1.8446744073709552e19,
            1e22,
            -3.25159,
            -0.0001,
            5e-324,
            123456789.0,
        ];
        for x in values {
            for prec in [0, 1, 2, 3, 6, 10] {
                let want = format!("{x:.prec$}");
                assert_eq!(
                    format_float(x, &format!(".{prec}f")).unwrap(),
                    want,
                    "{x} .{prec}f"
                );
                // The same digits, however they are then laid out.
                let wide = format_float(x, &format!("012.{prec}f")).unwrap();
                let digits: String = want.trim_start_matches('-').to_string();
                assert!(
                    wide.ends_with(&digits) && wide.len() >= 12,
                    "{x} 012.{prec}f: {wide}"
                );
                assert_eq!(wide.starts_with('-'), want.starts_with('-'), "{wide}");
            }
            let percent = format_float(x, ".1%").unwrap();
            let scaled = x * 100.0;
            assert_eq!(percent, format!("{scaled:.1}%"), "{x} .1%");
        }
        // The point alone with `#`, no sign for a negative zero with `z`.
        assert_eq!(format_float(3.0, "#.0f").unwrap(), "3.");
        assert_eq!(format_float(-0.0001, "z.2f").unwrap(), "0.00");
        assert_eq!(format_float(-0.0001, ".2f").unwrap(), "-0.00");
        assert_eq!(format_float(1234567.891, ",.2f").unwrap(), "1,234,567.89");
        assert_eq!(format_float(0.5, "+08.3f").unwrap(), "+000.500");
        assert_eq!(format_float(f64::INFINITY, ".2f").unwrap(), "inf");
        assert_eq!(format_float(f64::NAN, "8.2F").unwrap(), "     NAN");
    }

    #[test]
    fn ints_in_every_base_are_laid_out_from_their_digits() {
        for n in [0_i64, 1, -1, 7, 255, -255, 1_000_000, i64::MAX, i64::MIN] {
            let abs = n.unsigned_abs();
            let sign = if n < 0 { "-" } else { "" };
            assert_eq!(format_int(n, "d").unwrap(), n.to_string());
            assert_eq!(format_int(n, "x").unwrap(), format!("{sign}{abs:x}"));
            assert_eq!(format_int(n, "#X").unwrap(), format!("{sign}0X{abs:X}"));
            assert_eq!(format_int(n, "o").unwrap(), format!("{sign}{abs:o}"));
            assert_eq!(format_int(n, "#b").unwrap(), format!("{sign}0b{abs:b}"));
            assert_eq!(format_int(n, "25").unwrap(), format!("{n:>25}"));
        }
        assert_eq!(format_int(-42, "08d").unwrap(), "-0000042");
        assert_eq!(format_int(1234567, ",").unwrap(), "1,234,567");
        assert_eq!(format_int(255, "_x").unwrap(), "ff");
        assert_eq!(format_int(65535, "_x").unwrap(), "ffff");
        assert_eq!(format_int(1048575, "_x").unwrap(), "f_ffff");
    }

    #[test]
    fn a_remembered_spec_is_its_text_and_its_kind() {
        // The same text means one thing for an int and another for a
        // str, and a refused spec is refused every time.
        for _ in 0..3 {
            assert_eq!(format_int(5, "3").unwrap(), "  5");
            assert_eq!(format_str("5", "3").unwrap(), "5  ");
            assert_eq!(format_float(5.0, "3").unwrap(), "5.0");
            assert!(format_int(5, "s").is_err());
            assert!(format_str("5", "d").is_err());
            assert_eq!(format_str("5", "s").unwrap(), "5");
            // Longer than a word: read each time.
            assert_eq!(format_int(5, "*>+12,d").unwrap(), "**********+5");
            assert_eq!(format_int(5, "").unwrap(), "5");
        }
        assert_eq!(spec_key("abcdefg").map(|k| k >> 56), Some(7));
        assert_eq!(spec_key("abcdefgh"), None);
        assert_ne!(spec_key("a"), spec_key("a\0"));
        assert_ne!(spec_key(""), spec_key("\0"));
    }

    #[test]
    fn formatting_into_a_buffer_appends_what_formatting_returns() {
        let mut out = String::from("kept|");
        format_int_into(-42, "+08,d", &mut out).unwrap();
        out.push('|');
        format_float_into(2.5, ">9.3f", &mut out).unwrap();
        out.push('|');
        format_str_into("héllo wörld", "*^9.4", &mut out).unwrap();
        let whole = [
            "kept".to_string(),
            format_int(-42, "+08,d").unwrap(),
            format_float(2.5, ">9.3f").unwrap(),
            format_str("héllo wörld", "*^9.4").unwrap(),
        ];
        assert_eq!(out, whole.join("|"));
        assert_eq!(format_str("héllo", ".2").unwrap(), "hé");
        assert_eq!(format_str("hé", ".9").unwrap(), "hé");
        // A refused spec leaves the buffer as it was.
        assert!(format_int_into(1, "q", &mut out).is_err());
        assert_eq!(out, whole.join("|"));
    }

    /// The integer path gives the general formatter's text, digit for
    /// digit, wherever it answers: ties, carries, subnormals, large values.
    #[test]
    fn fixed_by_integers_matches_the_general_formatter() {
        let general = |x: f64, prec: usize| {
            let text = format!("{x:.prec$}");
            match text.split_once('.') {
                Some((int, frac)) => (Piece::from(int), Piece::from(format!(".{frac}").as_str())),
                None => (Piece::from(text.as_str()), Piece::new()),
            }
        };
        let mut cases = vec![
            0.0, 0.5, 1.5, 2.5, 0.125, 0.375, 2.675, 1.005, 0.045, 99.995, 9.5,
        ];
        cases.extend([
            999.9995,
            0.1,
            0.2,
            0.3,
            1e15,
            1e16,
            1e22,
            1e23,
            123456789.125,
            5e-324,
        ]);
        cases.extend([
            2.2250738585072014e-308,
            1e-5,
            4.35,
            0.285,
            1e-22,
            1e-23,
            0.99999999,
            1e38,
        ]);
        cases.extend([
            9007199254740993.0,
            4503599627370496.5,
            f64::MAX,
            1.7976931348623157e300,
        ]);
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..30_000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let any = f64::from_bits(seed >> 1);
            cases.extend([any, (seed >> 20) as f64 / 1e6, (seed >> 45) as f64 / 8.0]);
            cases.push((seed >> 30) as f64 / 1024.0 / 1e3);
        }
        let mut answered = 0;
        for x in cases.into_iter().filter(|x| x.is_finite()) {
            for prec in [0, 1, 2, 3, 6, 9, 15, 17, EXACT_PREC] {
                let Some(exact) = fixed_exact(x, prec) else {
                    continue;
                };
                answered += 1;
                assert_eq!(exact, general(x, prec), "{x:?} to {prec}");
            }
        }
        // The usual sizes all take the integer path.
        assert!(answered > 500_000, "{answered}");
        assert!(fixed_exact(3.25, 2).is_some() && fixed_exact(1e15, 6).is_some());
        assert_eq!(fixed_exact(-1.0, 2), None);
        assert_eq!(fixed_exact(1.0, EXACT_PREC + 1), None);
        assert_eq!(fixed_exact(f64::NAN, 2), None);
        assert_eq!(fixed_exact(1e300, 2), None);
    }

    /// A piece holds the same text short or long, and across the switch.
    #[test]
    fn a_piece_keeps_its_text_at_any_length() {
        for n in [0, 1, PIECE - 1, PIECE, PIECE + 1, 3 * PIECE] {
            let text = "7".repeat(n);
            assert_eq!(Piece::from(text.as_str()).as_str(), text, "{n}");
            assert_eq!(Piece::written(format_args!("{text}")).as_str(), text);
        }
        let mut grown = Piece::from("é".repeat(PIECE / 2 - 1).as_str());
        "中x".chars().for_each(|c| grown.push(c));
        assert_eq!(grown.as_str(), "é".repeat(PIECE / 2 - 1) + "中x");
        assert!(matches!(grown, Piece::Long(_)));
        assert!(matches!(Piece::from("short"), Piece::Short { .. }));
        // Wide formats still come out whole.
        assert_eq!(format_float(1e300, ".2f").map(|t| t.len()), Ok(304));
        assert_eq!(format_int(-1, "b").as_deref(), Ok("-1"));
        assert_eq!(format_int(i64::MIN, "b").map(|t| t.len()), Ok(65));
        assert_eq!(format_float(0.5, ".60f").map(|t| t.len()), Ok(62));
    }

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

//! Numbers: what generated code does not inline. Python's float `repr`,
//! floor division and modulo, `**`, and parsing `int()` and `float()`
//! from strings.
//!
//! These mirror the interpreter (`pythrust-compiler/src/interp`) so that
//! `build` prints what `run` prints; the native corpus test holds them to
//! it. Functions that can fail return the value and write a status byte
//! (0: ok) through a pointer into the caller's stack frame; generated
//! code turns a nonzero status into the runtime error.

#![allow(unsafe_code)] // The status out-pointers below; the logic is safe.

use crate::str::{copied_ptr, into_ptr, PtStr};

/// Python's `repr` of a float: shortest round-trip digits, positional
/// for exponents in `-4..16`, scientific otherwise.
pub fn repr(f: f64) -> String {
    shown(f).as_str().to_string()
}

/// The longest `repr` of a float is 24 bytes (`-2.2250738585072014e-308`),
/// and its `{:e}` form no longer.
const SHOWN: usize = 32;

/// A float's text, built in place with no allocation.
pub(crate) struct Shown {
    len: usize,
    bytes: [u8; SHOWN],
}

impl Shown {
    fn new() -> Shown {
        Shown {
            len: 0,
            bytes: [0; SHOWN],
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        // Only whole ASCII strings are pushed, so this never fails.
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }

    /// Appends `text`; what would not fit, which no float's text is, is
    /// left out.
    fn push_str(&mut self, text: &str) {
        let Some(room) = self.bytes.get_mut(self.len..self.len + text.len()) else {
            return;
        };
        room.copy_from_slice(text.as_bytes());
        self.len += text.len();
    }

    fn push(&mut self, c: char) {
        self.push_str(c.encode_utf8(&mut [0; 4]));
    }
}

impl std::fmt::Write for Shown {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.push_str(text);
        Ok(())
    }
}

/// [`repr`], built in place.
pub(crate) fn shown(f: f64) -> Shown {
    use std::fmt::Write;
    let mut out = Shown::new();
    if f.is_nan() {
        out.push_str("nan");
        return out;
    }
    if f.is_infinite() {
        out.push_str(if f > 0.0 { "inf" } else { "-inf" });
        return out;
    }
    // `{:e}` always yields shortest round-trip digits and an exponent,
    // e.g. "-1.25e-7", so the fallbacks below are unreachable.
    let mut sci = Shown::new();
    // Writing to a `Shown` never fails.
    let _ = write!(sci, "{f:e}");
    let sci = sci.as_str();
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    // The mantissa is "d" or "d.ddd": its digits are the first byte and
    // what follows the point. The result is built once, in one buffer.
    let (lead, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    out.push_str(sign);
    if (-4..16).contains(&exp) {
        positional(&mut out, lead, frac, exp);
        return out;
    }
    out.push_str(lead);
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    out.push('e');
    out.push(if exp < 0 { '-' } else { '+' });
    if exp.abs() < 10 {
        out.push('0');
    }
    let _ = write!(out, "{}", exp.abs());
    out
}

/// Appends `lead` and `frac`, the digits of d.ddd times 10**exp, to
/// `out` with the decimal point in its place.
fn positional(out: &mut Shown, lead: &str, frac: &str, exp: i32) {
    let zeros = |out: &mut Shown, n: usize| (0..n).for_each(|_| out.push('0'));
    if exp < 0 {
        out.push_str("0.");
        zeros(out, (-exp - 1) as usize);
        out.push_str(lead);
        out.push_str(frac);
        return;
    }
    // How many of `frac`'s digits come before the point.
    let whole = exp as usize;
    out.push_str(lead);
    match frac.split_at_checked(whole) {
        Some((before, after)) if !after.is_empty() => {
            out.push_str(before);
            out.push('.');
            out.push_str(after);
        }
        _ => {
            out.push_str(frac);
            zeros(out, whole - frac.len());
            out.push_str(".0");
        }
    }
}

/// CPython's `float_divmod`: floor quotient and divisor-signed remainder.
/// Precondition: `b != 0`.
fn divmod(a: f64, b: f64) -> (f64, f64) {
    let mut m = a % b;
    let mut div = (a - m) / b;
    if m != 0.0 {
        if (b < 0.0) != (m < 0.0) {
            m += b;
            div -= 1.0;
        }
    } else {
        m = 0.0_f64.copysign(b);
    }
    if div == 0.0 {
        return (0.0_f64.copysign(a / b), m);
    }
    let floor = div.floor();
    let q = if div - floor > 0.5 {
        floor + 1.0
    } else {
        floor
    };
    (q, m)
}

/// Why a float `**` failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PowError {
    /// `0.0 ** negative`: `ZeroDivisionError`.
    ZeroToNegative = 1,
    /// `negative ** fractional`, complex in Python: `ValueError`.
    Fractional = 2,
    /// A finite result too large: `OverflowError`.
    Overflow = 3,
}

/// Python's float `**`, without complex results.
pub fn float_pow(a: f64, b: f64) -> Result<f64, PowError> {
    if a == 0.0 && b < 0.0 {
        return Err(PowError::ZeroToNegative);
    }
    if a < 0.0 && b.is_finite() && b.fract() != 0.0 {
        return Err(PowError::Fractional);
    }
    let r = a.powf(b);
    if r.is_infinite() && a.is_finite() && b.is_finite() {
        return Err(PowError::Overflow);
    }
    Ok(r)
}

/// Why an int `**` failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum IntPowError {
    Overflow = 1,
    /// Python gives a float; Pythrust's `int ** int` is an int.
    NegativeExponent = 2,
}

/// Checked `int ** int`.
pub fn int_pow(a: i64, b: i64) -> Result<i64, IntPowError> {
    if b < 0 {
        return Err(IntPowError::NegativeExponent);
    }
    let r = match u32::try_from(b) {
        Ok(e) => a.checked_pow(e),
        // Only 0, 1 and -1 stay in range for such exponents.
        Err(_) => match a {
            0 | 1 => Some(a),
            -1 => Some(if b % 2 == 0 { 1 } else { -1 }),
            _ => None,
        },
    };
    r.ok_or(IntPowError::Overflow)
}

/// The fix-it in a negative-exponent error: `2.0 ** -1`, `(-2.0) ** -1`.
pub fn pow_hint(a: i64, b: i64) -> String {
    match a < 0 {
        true => format!("({a}.0) ** {b}"),
        false => format!("{a}.0 ** {b}"),
    }
}

/// Removes `_` separators, each of which must sit between two digits, as
/// in Python's numeric strings. `None` if one does not. Text without
/// any, the usual case, is given back as it is, with nothing allocated.
fn strip_underscores(s: &str) -> Option<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    if !s.contains('_') {
        return Some(Cow::Borrowed(s));
    }
    let bytes = s.as_bytes();
    let valid = bytes.iter().enumerate().all(|(i, b)| {
        *b != b'_'
            || (i > 0
                && bytes[i - 1].is_ascii_digit()
                && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
    });
    valid.then(|| Cow::Owned(s.replace('_', "")))
}

/// `float(s)`; `None` if `s` is not a float literal.
pub fn parse_float(s: &str) -> Option<f64> {
    strip_underscores(s.trim()).and_then(|t| t.parse().ok())
}

/// Why `int(s)` failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ParseIntError {
    Invalid = 1,
    Overflow = 2,
}

/// `int(s)` in base 10.
pub fn parse_int(s: &str) -> Result<i64, ParseIntError> {
    if let Some(n) = plain_int(s.as_bytes()) {
        return Ok(n);
    }
    let text = strip_underscores(s.trim()).ok_or(ParseIntError::Invalid)?;
    let digits = text.strip_prefix(['+', '-']).unwrap_or(&text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseIntError::Invalid);
    }
    // Only digits and a sign remain, so the one failure left is range.
    text.parse().map_err(|_| ParseIntError::Overflow)
}

/// The int that `text` spells when it is only digits after an optional
/// `-`, few enough that no step can overflow: what most text given to
/// `int` is, read with no copy. `None` for anything else, including
/// text the full reading accepts (space, `+`, underscores, more digits).
fn plain_int(text: &[u8]) -> Option<i64> {
    /// Eighteen nines are below `i64::MAX`.
    const DIGITS: usize = 18;
    let (negative, digits) = match text {
        [b'-', rest @ ..] => (true, rest),
        _ => (false, text),
    };
    if digits.is_empty() || digits.len() > DIGITS {
        return None;
    }
    let mut n: i64 = 0;
    for b in digits {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n * 10 + i64::from(b - b'0');
    }
    Some(if negative { -n } else { n })
}

/// Writes `status` for the caller.
///
/// # Safety
///
/// `status` points to a writable byte.
unsafe fn report(status: *mut u8, code: u8) {
    // SAFETY: guaranteed by the caller.
    unsafe { *status = code };
}

/// Writes `f` as Python's `repr` does.
#[unsafe(no_mangle)]
pub extern "C" fn pt_write_float(f: f64) {
    crate::write(shown(f).as_str().as_bytes());
}

/// `str(f)`.
#[unsafe(no_mangle)]
pub extern "C" fn pt_str_from_float(f: f64) -> *mut PtStr {
    // Copied: short text sits in the string itself, with no buffer.
    copied_ptr(shown(f).as_str())
}

/// `a // b` on floats; `b` is nonzero (generated code checks).
#[unsafe(no_mangle)]
pub extern "C" fn pt_float_floordiv(a: f64, b: f64) -> f64 {
    divmod(a, b).0
}

/// `a % b` on floats; `b` is nonzero (generated code checks).
#[unsafe(no_mangle)]
pub extern "C" fn pt_float_mod(a: f64, b: f64) -> f64 {
    divmod(a, b).1
}

/// `round(x, n)` of a float; an unrepresentable result ends the program
/// as CPython's `OverflowError` does, at the site.
///
/// # Safety
///
/// The site's words as [`crate::os::site`] takes them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_round_float(
    x: f64,
    n: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> f64 {
    crate::text::round_float(x, n).unwrap_or_else(|| {
        // SAFETY: guaranteed by the caller.
        let site = unsafe { crate::os::site(head, head_len, tail, tail_len) };
        site.fail("OverflowError: rounded value too large to represent")
    })
}

/// `round(x, n)` of an int; a result past an int ends the program as an
/// integer overflow does, at the site.
///
/// # Safety
///
/// The site's words as [`crate::os::site`] takes them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_round_int(
    x: i64,
    n: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> i64 {
    crate::text::round_int(x, n).unwrap_or_else(|| {
        // SAFETY: guaranteed by the caller.
        let site = unsafe { crate::os::site(head, head_len, tail, tail_len) };
        site.fail("OverflowError: integer overflow")
    })
}

/// `a ** b` on floats; a [`PowError`] code in `*status` on failure.
///
/// # Safety
///
/// `status` points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_float_pow(a: f64, b: f64, status: *mut u8) -> f64 {
    let (r, code) = match float_pow(a, b) {
        Ok(r) => (r, 0),
        Err(e) => (0.0, e as u8),
    };
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, code) };
    r
}

/// `a ** b` on ints; an [`IntPowError`] code in `*status` on failure.
///
/// # Safety
///
/// `status` points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_int_pow(a: i64, b: i64, status: *mut u8) -> i64 {
    let (r, code) = match int_pow(a, b) {
        Ok(r) => (r, 0),
        Err(e) => (0, e as u8),
    };
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, code) };
    r
}

/// [`pow_hint`] as a new string.
#[unsafe(no_mangle)]
pub extern "C" fn pt_pow_hint(a: i64, b: i64) -> *mut PtStr {
    into_ptr(PtStr::new(pow_hint(a, b).into()))
}

/// `float(s)`; `*status` is 1 if `s` is not a float.
///
/// # Safety
///
/// `s` is a live string and `status` points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_float_parse(s: *const PtStr, status: *mut u8) -> f64 {
    // SAFETY: guaranteed by the caller.
    let parsed = parse_float(unsafe { crate::str::borrow(s) }.text());
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, u8::from(parsed.is_none())) };
    parsed.unwrap_or(0.0)
}

/// `int(s)`; a [`ParseIntError`] code in `*status` on failure.
///
/// # Safety
///
/// `s` is a live string and `status` points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_int_parse(s: *const PtStr, status: *mut u8) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { crate::str::borrow(s) };
    // Plain digits are read as bytes: a short string's text is checked
    // each time it is asked for as a `str`, which costs as much as the
    // digits take to read.
    let read = match plain_int(s.bytes()) {
        Some(n) => Ok(n),
        None => parse_int(s.text()),
    };
    let (r, code) = match read {
        Ok(r) => (r, 0),
        Err(e) => (0, e as u8),
    };
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, code) };
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_float_texts_fit_where_they_are_built() {
        // Seventeen digits with a sign and a three-digit exponent, with
        // leading zeros, and with the point at the far end.
        for (f, want) in [
            (-2.2250738585072014e-308, "-2.2250738585072014e-308"),
            (-1.7976931348623157e308, "-1.7976931348623157e+308"),
            (-0.00012345678901234567, "-0.00012345678901234567"),
            (-1234567890123456.8, "-1234567890123456.8"),
            (-9007199254740993.0, "-9007199254740992.0"),
            (5e-324, "5e-324"),
            (f64::NEG_INFINITY, "-inf"),
        ] {
            assert_eq!(shown(f).as_str(), want);
            assert_eq!(repr(f), want);
            assert!(want.len() <= SHOWN);
        }
        assert_eq!(shown(f64::NAN).as_str(), "nan");
    }

    #[test]
    fn repr_matches_python() {
        let cases = [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (-0.0, "-0.0"),
            (0.30000000000000004, "0.30000000000000004"),
            (123456789.0, "123456789.0"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e300, "1.5e+300"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (-1.25e-7, "-1.25e-07"),
            (5e-324_f64, "5e-324"),
            (1.7976931348623157e+308_f64, "1.7976931348623157e+308"),
            (100.0_f64, "100.0"),
            (123.456_f64, "123.456"),
            (0.001234_f64, "0.001234"),
            (-2.5e-05_f64, "-2.5e-05"),
            (1e+100_f64, "1e+100"),
            (1e+22_f64, "1e+22"),
            (9999000000000000.0_f64, "9999000000000000.0"),
            (1234500000000000.0_f64, "1234500000000000.0"),
            (12.5_f64, "12.5"),
            (9999999999999998.0_f64, "9999999999999998.0"),
            (0.00012345678901234567_f64, "0.00012345678901234567"),
            (1.5e-300_f64, "1.5e-300"),
            (-123456789012345.6_f64, "-123456789012345.6"),
            (2.0_f64, "2.0"),
            (0.0001_f64, "0.0001"),
            (9.5e-05_f64, "9.5e-05"),
            (4.35_f64, "4.35"),
            (1234567.875_f64, "1234567.875"),
            (f64::INFINITY, "inf"),
            (f64::NEG_INFINITY, "-inf"),
            (f64::NAN, "nan"),
        ];
        for (f, want) in cases {
            assert_eq!(repr(f), want, "repr of {f:?}");
        }
    }

    #[test]
    fn floor_division_and_modulo_floor() {
        assert_eq!(divmod(7.0, 2.0), (3.0, 1.0));
        assert_eq!(divmod(-7.0, 2.0), (-4.0, 1.0));
        assert_eq!(divmod(7.0, -2.0), (-4.0, -1.0));
        let (q, m) = divmod(-0.0, 5.0);
        assert!(q == 0.0 && q.is_sign_negative() && m == 0.0 && m.is_sign_positive());
    }

    #[test]
    fn float_pow_fails_as_python_does() {
        assert_eq!(float_pow(2.0, 0.5), Ok(2.0_f64.sqrt()));
        assert_eq!(float_pow(0.0, -1.0), Err(PowError::ZeroToNegative));
        assert_eq!(float_pow(-8.0, 0.5), Err(PowError::Fractional));
        assert_eq!(float_pow(10.0, 400.0), Err(PowError::Overflow));
        assert_eq!(float_pow(-2.0, 3.0), Ok(-8.0));
    }

    #[test]
    fn int_pow_is_checked() {
        assert_eq!(int_pow(2, 62), Ok(1 << 62));
        assert_eq!(int_pow(2, 63), Err(IntPowError::Overflow));
        assert_eq!(int_pow(-2, 63), Ok(i64::MIN));
        assert_eq!(int_pow(-1, i64::MAX), Ok(-1));
        assert_eq!(int_pow(2, -1), Err(IntPowError::NegativeExponent));
        assert_eq!(pow_hint(-2, -1), "(-2.0) ** -1");
        assert_eq!(pow_hint(2, -1), "2.0 ** -1");
    }

    #[test]
    fn parsing_matches_python() {
        assert_eq!(parse_float(" 2.25\n"), Some(2.25));
        assert_eq!(parse_float("1_000.5"), Some(1000.5));
        assert_eq!(parse_float("1__0"), None);
        assert_eq!(parse_float("x"), None);
        // Plain digits are read directly, and as the full reading has
        // them; anything else is left to it.
        for text in [
            "0",
            "-0",
            "7",
            "-42",
            "007",
            "999999999999999999",
            "-999999999999999999",
        ] {
            assert_eq!(plain_int(text.as_bytes()), text.parse().ok(), "{text}");
            assert_eq!(parse_int(text), Ok(text.parse().unwrap()), "{text}");
        }
        for text in [
            "",
            "-",
            "+1",
            " 1",
            "1 ",
            "1_0",
            "1.0",
            "--1",
            "1-",
            "٣",
            "1000000000000000000",
        ] {
            assert_eq!(plain_int(text.as_bytes()), None, "{text}");
        }
        assert_eq!(
            parse_int("1000000000000000000"),
            Ok(1_000_000_000_000_000_000)
        );
        assert_eq!(parse_int("-9223372036854775808"), Ok(i64::MIN));
        assert_eq!(parse_int(" -42 "), Ok(-42));
        assert_eq!(parse_int("1_000"), Ok(1000));
        assert_eq!(parse_int("4.5"), Err(ParseIntError::Invalid));
        assert_eq!(parse_int(""), Err(ParseIntError::Invalid));
        assert_eq!(
            parse_int("9223372036854775808"),
            Err(ParseIntError::Overflow)
        );
    }

    #[test]
    fn statuses_reach_the_caller() {
        let mut status = 9;
        // SAFETY: `status` is a live local.
        let r = unsafe { pt_int_pow(3, 4, &mut status) };
        assert_eq!((r, status), (81, 0));
        // SAFETY: as above.
        unsafe { pt_float_pow(0.0, -2.0, &mut status) };
        assert_eq!(status, PowError::ZeroToNegative as u8);
    }
}

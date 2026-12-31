//! `str` methods, `ord` and `chr` as CPython computes them, on `&str`: safe Rust with no
//! dependency, shared by the runtime's ABI (`str.rs`) and the
//! interpreter, which compiles this file too. Indices and lengths are
//! code points (D49).

#[path = "unicode.rs"]
mod unicode;

/// Which ends `strip` trims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Both,
    Left,
    Right,
}

/// CPython's `str.isspace` for one code point: Rust's whitespace plus
/// the separators U+001C to U+001F, which Rust leaves out (D49).
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// The longest text [`find_from`] is asked to look for: its scan is
/// the text's length times the needle's at worst, which this bounds.
pub const SHORT_NEEDLE: usize = 16;

/// The shortest text [`find_from`] scans eight bytes at a time.
const BY_WORDS: usize = 32;

/// Where non-empty `needle` first starts in `hay` at or after `from`:
/// candidates by its first byte, then the rest compared. The standard
/// searcher is prepared anew for every search, which costs more than a
/// short text takes to scan. Matches of whole UTF-8 texts found by
/// bytes are the ones found by characters.
pub fn find_from(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let (first, rest) = needle.split_first()?;
    let last_start = hay.len().checked_sub(needle.len())?;
    if hay.len() >= BY_WORDS {
        return find_by_words(hay, (*first, rest), from, last_start);
    }
    // A few bytes are looked at one by one sooner than words are set up.
    if rest.is_empty() {
        // One byte (a separator, a character tested with `in`): nothing
        // follows it to compare at each place.
        let found = hay.get(from..)?.iter().position(|b| b == first);
        return found.map(|at| from + at);
    }
    let mut at = from;
    while at <= last_start {
        if hay[at] == *first && hay[at + 1..at + needle.len()] == *rest {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// [`find_from`] for a longer text, among the starts up to
/// `last_start`, which leave room for the whole needle: the needle's
/// first byte is looked for eight bytes at a time. Where that byte
/// keeps turning up without the needle (more than [`MISSES`] times in
/// one search), the rest is searched by two bytes at once
/// ([`find_by_pairs`]). Kept out of line so that the short scan stays
/// small where it is called.
#[inline(never)]
fn find_by_words(
    hay: &[u8],
    (first, rest): (u8, &[u8]),
    from: usize,
    last_start: usize,
) -> Option<usize> {
    let starts = hay.get(..=last_start)?;
    let (mut at, mut misses) = (from, 0);
    while let Some(hit) = byte_from(starts, first, at) {
        if hay[hit + 1..=hit + rest.len()] == *rest {
            return Some(hit);
        }
        at = hit + 1;
        misses += 1;
        if misses > MISSES && !rest.is_empty() {
            return find_by_pairs(hay, (first, rest), at, last_start);
        }
    }
    None
}

/// How often one search may find the needle's first byte without the
/// needle before it looks for two bytes at once. A text whose first
/// bytes are mostly the needle's (a word of prose, a separator) never
/// gets there, and is searched the cheaper way.
const MISSES: usize = 4;

/// [`find_by_words`] where the needle's first byte is common: eight
/// starts are tested at a time by that byte and the needle's last at
/// once, and few places hold both. For a needle of two or more bytes:
/// one byte has no last byte apart from its first, and is not found.
fn find_by_pairs(
    hay: &[u8],
    (first, rest): (u8, &[u8]),
    from: usize,
    last_start: usize,
) -> Option<usize> {
    let (last, middle) = rest.split_last()?;
    // The last byte is `gap` after the first, so a word of last bytes
    // read `gap` on lines up with the word of first bytes.
    let gap = rest.len();
    let (firsts, lasts) = (LOW * u64::from(first), LOW * u64::from(*last));
    let mut at = from;
    // Eight starts from `at` are all starts; the word `gap` on ends
    // within the text, since the last start's needle does.
    while at + 8 <= last_start + 1 {
        let (Some(a), Some(b)) = (word(hay, at), word(hay, at + gap)) else {
            break;
        };
        let mut both = zero_bytes(a ^ firsts) & zero_bytes(b ^ lasts);
        while both != 0 {
            let hit = at + (both.trailing_zeros() / 8) as usize;
            if hay.get(hit + 1..hit + gap) == Some(middle) {
                return Some(hit);
            }
            both &= both - 1;
        }
        at += 8;
    }
    while at <= last_start {
        if hay[at] == first && hay[at + 1..=at + gap] == *rest {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// One in the low bit of every byte.
const LOW: u64 = 0x0101_0101_0101_0101;

/// The eight bytes of `hay` from `at`, the first lowest.
fn word(hay: &[u8], at: usize) -> Option<u64> {
    let bytes = hay.get(at..at + 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// The high bit of every byte of `x` that is zero, and of no other:
/// the low seven bits of a byte carry into its high bit when any is
/// set, and no carry leaves a byte, so each is judged alone.
fn zero_bytes(x: u64) -> u64 {
    const LOW7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    !(((x & LOW7) + LOW7) | x | LOW7)
}

/// Where byte `b` first is in `hay` at or after `from`. Eight bytes are
/// tested at a time: a word XORed with `b` in every byte has a zero byte
/// exactly where `hay` holds `b`, and the lowest such byte is found
/// without looking at each one.
fn byte_from(hay: &[u8], b: u8, from: usize) -> Option<usize> {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let (words, tail) = hay.get(from..)?.as_chunks::<8>();
    let every = LOW * u64::from(b);
    for (k, word) in words.iter().enumerate() {
        let x = u64::from_le_bytes(*word) ^ every;
        // The lowest set bit marks the first zero byte of `x`; a borrow
        // can only set bits above it.
        let zero = x.wrapping_sub(LOW) & !x & HIGH;
        if zero != 0 {
            return Some(from + k * 8 + (zero.trailing_zeros() / 8) as usize);
        }
    }
    let at = from + words.len() * 8;
    tail.iter().position(|c| *c == b).map(|k| at + k)
}

/// Whether non-empty `sub` is short enough for [`find_from`].
fn short(sub: &str) -> bool {
    (1..=SHORT_NEEDLE).contains(&sub.len())
}

/// `sub in s`.
pub fn contains(s: &str, sub: &str) -> bool {
    match short(sub) {
        true => find_from(s.as_bytes(), sub.as_bytes(), 0).is_some(),
        false => s.contains(sub),
    }
}

/// [`is_space`] for an ASCII byte.
fn is_space_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t'..=b'\r' | 0x1c..=0x1f)
}

/// `s.split()`: the runs of non-space, with no empty parts.
pub fn split_space(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    each_word(s, &mut |part| parts.push(part));
    parts
}

/// Gives `each` every part of `s.split()`, in order: [`split_space`]
/// without the list of them.
pub fn each_word<'s>(s: &'s str, each: &mut dyn FnMut(&'s str)) {
    if !s.is_ascii() {
        return s.split(is_space).filter(|p| !p.is_empty()).for_each(each);
    }
    // ASCII: a byte is a character, so the runs are found by bytes.
    let bytes = s.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if is_space_byte(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && !is_space_byte(bytes[at]) {
            at += 1;
        }
        each(&s[start..at]);
    }
}

/// `s.split(sep)`: every part between two `sep`s, empty ones too;
/// `None` for an empty `sep`, which CPython refuses with a `ValueError`.
pub fn split<'s>(s: &'s str, sep: &str) -> Option<Vec<&'s str>> {
    let mut parts = Vec::new();
    each_part(s, sep, &mut |part| parts.push(part)).then_some(parts)
}

/// Gives `each` every part of `s.split(sep)`, in order: [`split`]
/// without the list of them. False, and no part, for an empty `sep`.
pub fn each_part<'s>(s: &'s str, sep: &str, each: &mut dyn FnMut(&'s str)) -> bool {
    if sep.is_empty() {
        return false;
    }
    if !short(sep) {
        s.split(sep).for_each(each);
        return true;
    }
    let mut kept = 0;
    while let Some(hit) = find_from(s.as_bytes(), sep.as_bytes(), kept) {
        // A whole match starts and ends on character boundaries.
        each(&s[kept..hit]);
        kept = hit + sep.len();
    }
    each(&s[kept..]);
    true
}

/// `s.strip(chars)` at `side`: drops the code points in `chars` from
/// those ends, or the spaces when `chars` is `None`.
pub fn strip<'s>(s: &'s str, chars: Option<&str>, side: Side) -> &'s str {
    let drop = |c: char| match chars {
        Some(set) => set.contains(c),
        None => is_space(c),
    };
    match side {
        Side::Both => s.trim_matches(drop),
        Side::Left => s.trim_start_matches(drop),
        Side::Right => s.trim_end_matches(drop),
    }
}

/// `s.replace(old, new)`: every `old`, left to right without overlap,
/// becomes `new`; an empty `old` puts `new` around every code point.
pub fn replace(s: &str, old: &str, new: &str) -> String {
    s.replace(old, new)
}

/// The code-point index where byte offset `at` of `s` starts.
fn chars_before(s: &str, at: usize) -> usize {
    s[..at].chars().count()
}

/// `s.find(sub)` (`right` false) or `s.rfind(sub)`: the code-point
/// index of the first or last `sub`, or `None`. An empty `sub` is found
/// at 0, or at the end from the right, as in CPython.
pub fn find(s: &str, sub: &str, right: bool) -> Option<usize> {
    let at = match (right, short(sub)) {
        (true, _) => s.rfind(sub),
        (false, true) => find_from(s.as_bytes(), sub.as_bytes(), 0),
        (false, false) => s.find(sub),
    }?;
    Some(chars_before(s, at))
}

/// `s.count(sub)`: non-overlapping matches, left to right; an empty
/// `sub` matches between every two code points and at both ends.
pub fn count(s: &str, sub: &str) -> usize {
    if sub.is_empty() {
        return s.chars().count() + 1;
    }
    if !short(sub) {
        return s.matches(sub).count();
    }
    count_short(s.as_bytes(), sub.as_bytes())
}

/// [`count`] by bytes, for whole UTF-8 texts and a `sub` of one to
/// [`SHORT_NEEDLE`] bytes: the matches found by bytes are the ones
/// found by characters.
pub fn count_short(s: &[u8], sub: &[u8]) -> usize {
    // One ASCII character is one byte, which is no part of any longer
    // character: its matches are counted a byte at a time.
    if let &[byte] = sub {
        // Summed in short runs whose totals fit a byte, which the
        // compiler turns into wide compares.
        let run = |part: &[u8]| part.iter().map(|b| u8::from(*b == byte)).sum::<u8>();
        return s.chunks(255).map(|part| usize::from(run(part))).sum();
    }
    let mut found = 0;
    let mut at = 0;
    while let Some(hit) = find_from(s, sub, at) {
        found += 1;
        at = hit + sub.len();
    }
    found
}

/// The run of ASCII text `s` that `strip()` keeps at `side`: its start
/// and end. An ASCII text's spaces are single bytes ([`is_space`]).
pub fn strip_ascii(s: &[u8], side: Side) -> (usize, usize) {
    let (left, right) = (side != Side::Right, side != Side::Left);
    let start = match left {
        true => s.iter().position(|b| !is_space_byte(*b)).unwrap_or(s.len()),
        false => 0,
    };
    let end = match right {
        true => s
            .iter()
            .rposition(|b| !is_space_byte(*b))
            .map_or(start, |at| at + 1),
        false => s.len(),
    };
    (start, end.max(start))
}

/// `s.upper()` (`upper` true) or `s.lower()`: Rust's full Unicode case
/// mappings, special casing and final sigma included, as CPython's;
/// their Unicode version may be newer than CPython 3.13's 15.1 (D49).
pub fn case(s: &str, upper: bool) -> String {
    if upper {
        s.to_uppercase()
    } else {
        s.to_lowercase()
    }
}

/// `s.partition(sep)` (`right` false) or `s.rpartition(sep)`: the text
/// before the first or last `sep`, `sep`, and the text after; `s` and two
/// empty parts (`("", "", s)` from the right) when `sep` is absent.
/// `None` for an empty `sep`, which CPython refuses as `split` does.
pub fn partition<'s>(s: &'s str, sep: &'s str, right: bool) -> Option<[&'s str; 3]> {
    if sep.is_empty() {
        return None;
    }
    let at = if right { s.rfind(sep) } else { s.find(sep) };
    Some(match at {
        Some(i) => [&s[..i], sep, &s[i + sep.len()..]],
        None if right => ["", "", s],
        None => [s, "", ""],
    })
}

/// Whether `c` lies in the sorted, disjoint `table` of inclusive ranges.
fn in_table(table: &[(u32, u32)], c: char) -> bool {
    let c = u32::from(c);
    table
        .binary_search_by(|&(lo, hi)| match (hi < c, lo > c) {
            (true, _) => std::cmp::Ordering::Less,
            (_, true) => std::cmp::Ordering::Greater,
            _ => std::cmp::Ordering::Equal,
        })
        .is_ok()
}

/// `s.isalpha()`: non-empty, and every code point a letter (categories
/// Lm, Lt, Lu, Ll, Lo), as CPython's Unicode 15.1.
pub fn is_alpha(s: &str) -> bool {
    let letter = |c: char| match c.is_ascii() {
        // The table's ASCII rows, with no search for them.
        true => c.is_ascii_alphabetic(),
        false => in_table(&unicode::ALPHA, c),
    };
    !s.is_empty() && s.chars().all(letter)
}

/// `s.isdigit()`: non-empty, and every code point a decimal digit or
/// another Numeric_Type Digit (superscripts, circled digits).
pub fn is_digit(s: &str) -> bool {
    let digit = |c: char| match c.is_ascii() {
        true => c.is_ascii_digit(),
        false => in_table(&unicode::DIGIT, c),
    };
    !s.is_empty() && s.chars().all(digit)
}

/// `re`'s `\d` (D252): one code point of category Nd.
pub fn is_decimal_char(c: char) -> bool {
    in_table(&unicode::DECIMAL, c)
}

/// One code point `str.isalnum` accepts: `re`'s `\w` but for `_` (D252).
pub fn is_alnum_char(c: char) -> bool {
    in_table(&unicode::ALNUM, c)
}

/// What `re.I` compares for the simple lowercase `l`: CPython's extra
/// equivalences fold it to the least of its group (D252).
pub fn re_fold(l: char) -> char {
    for &(from, to) in &unicode::FOLDS {
        if from == u32::from(l) {
            return char::from_u32(to).unwrap_or(l);
        }
    }
    l
}

/// Whether `hit` holds for a character `re.I` treats as the fold `f`
/// that is neither `f` nor its simple uppercase (D252).
pub fn re_extra_hit(f: char, hit: impl Fn(char) -> bool) -> bool {
    for &(rep, c) in &unicode::CASE_EXTRAS {
        if rep == u32::from(f) && char::from_u32(c).is_some_and(&hit) {
            return true;
        }
    }
    false
}

/// Where `ljust`, `rjust` and `center` put the text in the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

/// The most fill a field takes: a wider one is CPython's `MemoryError`.
pub const MAX_FILL: usize = 1 << 30;

/// The `TypeError` for a `fillchar` that is not one code point.
pub const FILL_MESSAGE: &str = "TypeError: The fill character must be exactly one character long";

/// The fault for a field past [`MAX_FILL`].
pub const MEMORY_MESSAGE: &str = "MemoryError";

/// The fill on the left and on the right of a text of `len` code points
/// padded to `width`; `None` when it is that wide already.
pub fn margins(len: usize, width: i64, align: Align) -> Option<(usize, usize)> {
    let gap = usize::try_from(width).ok()?.checked_sub(len)?;
    let left = match align {
        Align::Left => 0,
        Align::Right => gap,
        Align::Center => gap / 2 + (gap & (width as usize) & 1),
    };
    Some((left, gap - left))
}

/// `s.ljust(width, fill)`, `s.rjust` or `s.center`: `s` in a field of
/// `width` code points, as is when it fills it. `center` puts the odd
/// fill on the left when `width` is odd, as CPython does. `None` when
/// the fill would pass [`MAX_FILL`].
pub fn pad(s: &str, width: i64, fill: char, align: Align) -> Option<String> {
    let Some((left, right)) = margins(s.chars().count(), width, align) else {
        return Some(s.to_string());
    };
    let gap = left + right;
    if gap > MAX_FILL {
        return None;
    }
    // Written once, into a buffer of the result's size.
    let mut out = String::with_capacity(s.len() + gap * fill.len_utf8());
    out.extend(std::iter::repeat_n(fill, left));
    out.push_str(s);
    out.extend(std::iter::repeat_n(fill, right));
    Some(out)
}

/// `s.zfill(width)`: zeros on the left up to `width` code points, after
/// a leading `+` or `-`. `None` when the fill would pass [`MAX_FILL`].
pub fn zfill(s: &str, width: i64) -> Option<String> {
    let len = s.chars().count();
    let Some(gap) = usize::try_from(width).ok().and_then(|w| w.checked_sub(len)) else {
        return Some(s.to_string());
    };
    if gap > MAX_FILL {
        return None;
    }
    let sign = s
        .strip_prefix(['+', '-'])
        .map_or("", |rest| &s[..s.len() - rest.len()]);
    // Written once, into a buffer of the result's size.
    let mut out = String::with_capacity(s.len() + gap);
    out.push_str(sign);
    out.extend(std::iter::repeat_n('0', gap));
    out.push_str(&s[sign.len()..]);
    Some(out)
}

/// `round(x, n)` of a float: `x` to `n` decimal digits (tens, hundreds
/// for a negative `n`), correctly rounded on its exact value with ties
/// to even, as CPython does. `None` when the result is too large for a
/// float.
/// The powers of ten a float holds exactly.
const TENS: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// `round(x, n)` for a few places, without writing digits: `x` to `n`
/// places is a whole number of units ([`crate::fmt::fixed_units`], which
/// rounds the exact value), and when both that number and `10^n` are
/// exact floats their quotient, rounded once by the division, is the
/// float nearest the decimal: what parsing its digits gives. `None`
/// when either is not exact, for the digits to settle.
fn round_places(x: f64, n: i64) -> Option<f64> {
    let places = usize::try_from(n)
        .ok()
        .filter(|p| (1..TENS.len()).contains(p))?;
    let units = crate::fmt::fixed_units(x.abs(), places)?;
    let units = u64::try_from(units).ok().filter(|u| *u <= 1 << 53)?;
    Some((units as f64 / TENS[places]).copysign(x))
}

pub fn round_float(x: f64, n: i64) -> Option<f64> {
    // CPython's NDIGITS_MAX and NDIGITS_MIN: beyond them `x` is already
    // exact, or rounds to a signed zero.
    if !x.is_finite() || x == 0.0 || n > 323 {
        return Some(x);
    }
    if n < -308 {
        return Some(0.0_f64.copysign(x));
    }
    // No places is the nearest whole number, ties to even, on the exact
    // binary value: what the digits below come to, without writing them.
    if n == 0 {
        return Some(x.round_ties_even());
    }
    if let Some(r) = round_places(x, n) {
        return Some(r);
    }
    let r = match usize::try_from(n) {
        Ok(places) => format!("{x:.places$}").parse().ok()?,
        Err(_) => round_tens(x, n.unsigned_abs() as usize)?,
    };
    f64::is_finite(r).then_some(r)
}

/// `x` rounded to a multiple of `10**k`, `k` at least 1, ties to even,
/// from the exact digits of its integer part.
fn round_tens(x: f64, k: usize) -> Option<f64> {
    let ax = x.abs();
    let digits = format!("{:.0}", ax.trunc());
    let Some(at) = digits.len().checked_sub(k) else {
        return Some(0.0_f64.copysign(x));
    };
    let (keep, rest) = digits.split_at(at);
    let (first, tail) = rest.split_at(1);
    let inexact = tail.bytes().any(|b| b != b'0') || ax.fract() != 0.0;
    let odd = keep.bytes().last().is_some_and(|b| b % 2 == 1);
    let up = first > "5" || (first == "5" && (inexact || odd));
    let mut kept: Vec<u8> = keep.bytes().collect();
    if up {
        bump(&mut kept);
    }
    let kept = String::from_utf8(kept).ok()?;
    let r: f64 = format!("{}e{k}", if kept.is_empty() { "0" } else { &kept })
        .parse()
        .ok()?;
    Some(r.copysign(x))
}

/// Adds one to the decimal digits `d` (empty is zero).
fn bump(d: &mut Vec<u8>) {
    for b in d.iter_mut().rev() {
        if *b == b'9' {
            *b = b'0';
        } else {
            *b += 1;
            return;
        }
    }
    d.insert(0, b'1');
}

/// `round(x, n)` of an int: a negative `n` rounds to tens, hundreds,
/// ties to even. `None` when the result does not fit an int.
pub fn round_int(x: i64, n: i64) -> Option<i64> {
    if n >= 0 {
        return Some(x);
    }
    // `unsigned_abs` keeps `i64::MIN`, whose negation overflows.
    let k = n.unsigned_abs();
    // 10**39 passes every int: the quotient is 0 or -1 and rounds to 0.
    let Some(p) = u32::try_from(k)
        .ok()
        .and_then(|k| 10_i128.checked_pow(k))
        .filter(|p| *p <= 10_i128.pow(38))
    else {
        return Some(0);
    };
    let x = i128::from(x);
    let (mut q, r) = (x.div_euclid(p), x.rem_euclid(p));
    if r > p - r || (r == p - r && q % 2 != 0) {
        q += 1;
    }
    i64::try_from(q * p).ok()
}

/// The message of the `ValueError` `index` and `rindex` raise.
pub const NOT_FOUND: &str = "substring not found";

/// Python's `repr` of a string: single quotes unless the text holds a
/// single quote and no double quote; `\\`, `\n`, `\r`, `\t` and the
/// quote escaped, and every `escaped` code point as `\x`, `\u` or
/// `\U` (D54).
pub fn repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if escaped(c) => out.push_str(&hex_escape(c)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Whether `repr` escapes `c`, as CPython does what `str.isprintable`
/// rejects: controls (Cc), separators other than space (Zs, Zl, Zp) and
/// private use (Co). Format characters (Cf) and unassigned code points
/// (Cn) need a category table, so they print raw, a listed deviation
/// (D54).
fn escaped(c: char) -> bool {
    let separator = c.is_whitespace() && !c.is_control() && c != ' ';
    let private = matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}');
    c.is_control() || separator || private
}

/// `\xhh` up to U+00FF, `\uhhhh` up to U+FFFF, `\Uhhhhhhhh` above.
fn hex_escape(c: char) -> String {
    let n = u32::from(c);
    match n {
        0..=0xff => format!("\\x{n:02x}"),
        0x100..=0xffff => format!("\\u{n:04x}"),
        _ => format!("\\U{n:08x}"),
    }
}

/// The message of the `ValueError` an empty separator raises.
pub const EMPTY_SEPARATOR: &str = "empty separator";

/// `ord(s)`: the code point of a one-character `s`, or `Err` with its
/// length in code points, for CPython's `TypeError` (D56).
pub fn ord(s: &str) -> Result<u32, usize> {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Ok(u32::from(c)),
        _ => Err(s.chars().count()),
    }
}

/// The message of the fault `ord` of a string of length `n` gives.
pub fn ord_message(n: usize) -> String {
    format!("TypeError: ord() expected a character, but string of length {n} found")
}

/// `chr(n)`, or `Err` with the message of the `ValueError` it raises:
/// out of range, or a surrogate, which a `str` cannot hold (D56).
pub fn chr(n: i64) -> Result<char, &'static str> {
    let code = u32::try_from(n)
        .ok()
        .filter(|&c| c < 0x11_0000)
        .ok_or(CHR_RANGE)?;
    char::from_u32(code).ok_or(CHR_SURROGATE)
}

/// The message of the `ValueError` `chr` out of range raises.
pub const CHR_RANGE: &str = "chr() arg not in range(0x110000)";

/// The message of the `ValueError` `chr` of a surrogate raises, where
/// CPython gives a lone surrogate (D56).
pub const CHR_SURROGATE: &str = "chr() arg is a surrogate, which a str cannot hold";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_strip_and_short_count_agree_with_the_str_ones() {
        let texts = [
            "",
            " ",
            "a",
            "  a b \t\n",
            "\x1c x \x1f",
            "ab",
            "\r\n",
            " \x0b\x0c z",
        ];
        for text in texts {
            for side in [Side::Both, Side::Left, Side::Right] {
                let (start, end) = strip_ascii(text.as_bytes(), side);
                assert_eq!(
                    &text[start..end],
                    strip(text, None, side),
                    "{text:?} {side:?}"
                );
            }
        }
        for (text, sub) in [
            ("aaaa", "aa"),
            ("abcabc", "bc"),
            ("héllo héllo", "é"),
            ("x", "xy"),
        ] {
            assert_eq!(
                count_short(text.as_bytes(), sub.as_bytes()),
                text.matches(sub).count()
            );
            assert_eq!(count(text, sub), text.matches(sub).count());
        }
        assert_eq!(count_short("a,b,,c".as_bytes(), b","), 3);
    }

    #[test]
    fn short_needles_are_found_as_the_standard_searcher_finds_them() {
        let hays = [
            "",
            "a",
            "aaaa",
            "abcabcabc",
            "the quick brown fox jumps over the lazy dog",
            "é中🙂é中🙂",
            "a,b,,c,",
            ",",
            "aab",
        ];
        let long = "x".repeat(SHORT_NEEDLE + 1);
        let needles = [
            "a", "aa", "ab", "abc", "the", ",", ",,", "é", "中🙂", "dog", "z", "aab", &long,
        ];
        for hay in hays {
            for needle in needles {
                let case = format!("{hay:?} {needle:?}");
                assert_eq!(contains(hay, needle), hay.contains(needle), "{case}");
                assert_eq!(count(hay, needle), hay.matches(needle).count(), "{case}");
                let parts: Vec<&str> = hay.split(needle).collect();
                assert_eq!(split(hay, needle), Some(parts), "{case}");
                let at = hay.find(needle).map(|at| hay[..at].chars().count());
                assert_eq!(find(hay, needle, false), at, "{case}");
            }
        }
        let grown = format!("{long}{long}");
        assert!(contains(&grown, &long));
        // Every position of a byte, at every start, as a plain scan
        // finds it: across word boundaries, in the tail, and with bytes
        // one bit off the wanted one next to it.
        let hay: Vec<u8> = (0..61_u8)
            .map(|i| [b'a', b'`', 0xE1, b'b', 0x80][usize::from(i) % 5])
            .collect();
        for b in [b'a', b'b', b'`', 0x80, 0xE1, 0, 0xFF] {
            for from in 0..=hay.len() + 1 {
                let plain = hay
                    .iter()
                    .enumerate()
                    .skip(from)
                    .find(|(_, c)| **c == b)
                    .map(|(k, _)| k);
                assert_eq!(byte_from(&hay, b, from), plain, "{b} from {from}");
            }
        }
        // One byte in a text too short to scan by words: from every
        // start, at the ends, absent, and past the end.
        let short = b"a,b,,c,";
        assert!(short.len() < BY_WORDS);
        for needle in [b",", b"a", b"c", b"z"] {
            for from in 0..=short.len() + 1 {
                let plain = (from..short.len()).find(|at| short[*at] == needle[0]);
                assert_eq!(find_from(short, needle, from), plain, "{needle:?} {from}");
            }
        }
        assert_eq!(find_from(b"abc", b"", 0), None);
        assert_eq!(find_from(b"abcabc", b"bc", 2), Some(4));
        assert_eq!(find_from(b"abc", b"bc", 3), None);
    }

    /// A long text is searched eight starts at a time by the needle's
    /// first and last byte: every needle of a text, from every start,
    /// is found where a plain scan finds it. The texts put the two
    /// bytes together, apart, one bit off, across words and in the tail.
    #[test]
    fn a_long_text_is_searched_as_a_plain_scan_searches_it() {
        let plain = |hay: &[u8], needle: &[u8], from: usize| {
            (from..=hay.len().saturating_sub(needle.len()))
                .find(|at| hay.len() >= needle.len() && hay[*at..*at + needle.len()] == *needle)
        };
        let texts: [Vec<u8>; 4] = [
            (0..75_u8)
                .map(|i| b"abca`b\xE1c"[usize::from(i) % 8])
                .collect(),
            (0..64_u8)
                .map(|i| if i % 9 == 8 { b'b' } else { b'a' })
                .collect(),
            b"the quick brown fox jumps over the lazy dog, then the end".to_vec(),
            [vec![b'x'; 40], b"needle".to_vec(), vec![b'x'; 3]].concat(),
        ];
        for hay in &texts {
            assert!(hay.len() >= BY_WORDS);
            let mut needles: Vec<&[u8]> = vec![b"ab", b"ba", b"aab", b"the", b"zz", b"needle"];
            for len in [2, 3, 5, 9, SHORT_NEEDLE] {
                needles.extend((0..hay.len() - len).step_by(7).map(|at| &hay[at..at + len]));
                needles.push(&hay[hay.len() - len..]);
            }
            for needle in needles {
                for from in 0..=hay.len() {
                    let want = plain(hay, needle, from);
                    assert_eq!(find_from(hay, needle, from), want, "{needle:?} from {from}");
                    // The two-byte scan itself, not only where a search
                    // hands over to it.
                    let (Some((first, rest)), Some(last_start)) =
                        (needle.split_first(), hay.len().checked_sub(needle.len()))
                    else {
                        continue;
                    };
                    if from <= last_start + 1 {
                        let got = find_by_pairs(hay, (*first, rest), from, last_start);
                        assert_eq!(got, want, "pairs: {needle:?} from {from}");
                    }
                }
            }
        }
        for x in [
            0,
            1,
            0x80,
            0xFF,
            0x0100,
            0x00FF_0000_0000_0000,
            u64::MAX,
            0x8000_0000_0000_0001,
        ] {
            let want = (0..8).filter(|k| (x >> (8 * k)) & 0xFF == 0);
            assert_eq!(
                zero_bytes(x),
                want.map(|k| 0x80_u64 << (8 * k)).sum::<u64>(),
                "{x:#x}"
            );
        }
    }

    #[test]
    fn ascii_whitespace_splits_as_the_character_path_does() {
        let texts = [
            "",
            "   ",
            "alpha beta   gamma\tdelta  epsilon",
            " lead and trail ",
            "a\x0bb\x0cc\rd\ne\x1cf\x1dg\x1eh\x1fi",
            "one",
            "a\x00b \x7fc",
        ];
        for text in texts {
            assert!(text.is_ascii());
            let slow: Vec<&str> = text.split(is_space).filter(|p| !p.is_empty()).collect();
            assert_eq!(split_space(text), slow, "{text:?}");
        }
        assert_eq!(split_space("é\u{a0}中 x"), ["é", "中", "x"]);
    }

    /// With places, the quotient of exact integers is what the written
    /// digits parse to, bit for bit, wherever it answers.
    #[test]
    fn rounding_to_places_matches_the_written_digits() {
        let mut cases = vec![
            2.675, 0.125, 1.005, 0.045, 2.5, 0.5, 1e-7, 5e-324, 1e15, 1e16, 0.285,
        ];
        cases.extend([
            123456.789,
            0.1 + 0.2,
            99.995,
            9.995,
            4503599627370496.5,
            1e22,
            0.3,
        ]);
        let mut seed = 0x1234_5678_9abc_def1_u64;
        for _ in 0..20_000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            cases.extend([f64::from_bits(seed >> 2), (seed >> 20) as f64 / 1e6]);
            cases.extend([(seed >> 40) as f64 / 1e3, -((seed >> 30) as f64) / 4096.0]);
        }
        let mut answered = 0;
        for x in cases.into_iter().filter(|x| x.is_finite()) {
            for places in [1_usize, 2, 3, 6, 10, 15, 22] {
                let Some(direct) = round_places(x, places as i64) else {
                    continue;
                };
                answered += 1;
                let written: f64 = format!("{x:.places$}").parse().expect("digits");
                assert_eq!(direct.to_bits(), written.to_bits(), "{x:?} to {places}");
            }
        }
        assert!(answered > 100_000, "{answered}");
        assert_eq!(round_places(2.675, 0), None);
        assert_eq!(round_places(2.675, -1), None);
        assert_eq!(round_places(2.675, 23), None);
    }

    /// With no places, rounding directly gives what the written digits
    /// parse to, bit for bit, signed zeros included.
    #[test]
    fn rounding_to_no_places_matches_the_written_digits() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut cases = vec![
            0.5,
            1.5,
            2.5,
            -0.5,
            -1.5,
            -0.4,
            0.49999999999999994,
            1e300,
            -1e300,
        ];
        cases.extend([
            4503599627370496.5,
            4503599627370497.5,
            9007199254740993.0,
            5e-324,
            -2.5,
        ]);
        for _ in 0..20_000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let x = f64::from_bits(seed);
            cases.extend([x, (seed >> 40) as f64 / 2.0, -((seed >> 44) as f64) / 4.0]);
        }
        for x in cases.into_iter().filter(|x| x.is_finite()) {
            let written: f64 = format!("{x:.0}").parse().expect("digits");
            let direct = round_float(x, 0).expect("finite");
            assert_eq!(direct.to_bits(), written.to_bits(), "{x:?}");
        }
    }

    #[test]
    fn is_space_is_cpythons_set() {
        // CPython 3.13: [c for c in range(0x110000) if chr(c).isspace()]
        let cpython: Vec<u32> = [
            0x9..=0xd,
            0x1c..=0x20,
            0x85..=0x85,
            0xa0..=0xa0,
            0x1680..=0x1680,
            0x2000..=0x200a,
            0x2028..=0x2029,
            0x202f..=0x202f,
            0x205f..=0x205f,
            0x3000..=0x3000,
        ]
        .into_iter()
        .flatten()
        .collect();
        let ours: Vec<u32> = (0..=0x10ffff_u32)
            .filter(|&c| char::from_u32(c).is_some_and(is_space))
            .collect();
        assert_eq!(ours, cpython);
    }

    #[test]
    fn split_space_drops_empty_parts() {
        assert_eq!(split_space("  a \u{3000}b\u{1f}c  "), ["a", "b", "c"]);
        assert!(split_space("").is_empty());
        assert!(split_space(" \t\n").is_empty());
    }

    #[test]
    fn split_keeps_empty_parts_and_refuses_an_empty_separator() {
        assert_eq!(split("a,,b,", ","), Some(vec!["a", "", "b", ""]));
        assert_eq!(split("", ","), Some(vec![""]));
        assert_eq!(split("αβγβ", "β"), Some(vec!["α", "γ", ""]));
        assert_eq!(split("a", ""), None);
    }

    #[test]
    fn strip_trims_the_given_ends() {
        assert_eq!(strip("\u{a0} a b \u{1c}", None, Side::Both), "a b");
        assert_eq!(strip("  a  ", None, Side::Left), "a  ");
        assert_eq!(strip("  a  ", None, Side::Right), "  a");
        assert_eq!(strip("xyaxy", Some("yx"), Side::Both), "a");
        assert_eq!(strip("ßaß", Some("ß"), Side::Left), "aß");
        assert_eq!(strip("aa", Some(""), Side::Both), "aa");
        assert_eq!(strip("", None, Side::Both), "");
    }

    #[test]
    fn repr_escapes_what_cpython_escapes_but_cf_and_cn() {
        assert_eq!(repr("a b"), "'a b'");
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(
            repr("\\\n\t\u{0}\u{7f}\u{85}"),
            "'\\\\\\n\\t\\x00\\x7f\\x85'"
        );
        assert_eq!(
            repr("\u{a0}\u{3000}\u{2028}\u{2029}"),
            "'\\xa0\\u3000\\u2028\\u2029'"
        );
        assert_eq!(
            repr("\u{e000}\u{f0000}\u{10fffd}"),
            "'\\ue000\\U000f0000\\U0010fffd'"
        );
        assert_eq!(repr("ßΣ中\u{200b}"), "'ßΣ中\u{200b}'");
    }

    #[test]
    fn find_and_count_count_code_points() {
        assert_eq!(find("αβγβ", "β", false), Some(1));
        assert_eq!(find("αβγβ", "β", true), Some(3));
        assert_eq!(find("αβ", "x", false), None);
        assert_eq!(find("αβ", "", false), Some(0));
        assert_eq!(find("αβ", "", true), Some(2));
        assert_eq!(count("aaaa", "aa"), 2);
        assert_eq!(count("αβ", ""), 3);
        assert_eq!(count("", ""), 1);
        assert_eq!(count("中文中", "中"), 2);
        assert_eq!(
            (
                count("a,b,,c", ","),
                count("中a文a", "a"),
                count("abc", "z")
            ),
            (3, 2, 0)
        );
        assert_eq!((count("", "a"), count("aaa", "a")), (0, 3));
        // Past one run of 255 bytes, and all of them matches.
        assert_eq!(count(&"a".repeat(1000), "a"), 1000);
        assert_eq!(count(&"ab中".repeat(300), "b"), 300);
    }

    #[test]
    fn case_maps_in_full() {
        assert_eq!(case("ΣΑΣ ΑΣ.", false), "σας ας.");
        assert_eq!(case("ß ŉ ﬁ", true), "SS ʼN FI");
        assert_eq!(case("İ", false), "i\u{307}");
        assert_eq!(case("", true), "");
    }

    #[test]
    fn ord_and_chr_round_trip_and_refuse_the_rest() {
        assert_eq!(ord("é"), Ok(0xe9));
        assert_eq!(ord("\u{10ffff}"), Ok(0x10ffff));
        assert_eq!(ord(""), Err(0));
        assert_eq!(ord("中文"), Err(2));
        assert_eq!(chr(0xe9), Ok('é'));
        assert_eq!(chr(0), Ok('\0'));
        assert_eq!(chr(0x10ffff), Ok('\u{10ffff}'));
        assert_eq!(chr(0x110000), Err(CHR_RANGE));
        assert_eq!(chr(-1), Err(CHR_RANGE));
        assert_eq!(chr(0xd800), Err(CHR_SURROGATE));
        assert_eq!(chr(0xdfff), Err(CHR_SURROGATE));
        assert!(ord_message(2).ends_with("string of length 2 found"));
    }

    #[test]
    fn replace_matches_cpython_on_edges() {
        assert_eq!(replace("ab", "", "-"), "-a-b-");
        assert_eq!(replace("aaa", "aa", "b"), "ba");
        assert_eq!(replace("ÿüÿ", "ü", "u"), "ÿuÿ");
        assert_eq!(replace("", "", "x"), "x");
    }

    #[test]
    fn partition_splits_at_the_first_or_last_separator() {
        assert_eq!(partition("a,b,c", ",", false), Some(["a", ",", "b,c"]));
        assert_eq!(partition("a,b,c", ",", true), Some(["a,b", ",", "c"]));
        assert_eq!(partition("abc", "x", false), Some(["abc", "", ""]));
        assert_eq!(partition("abc", "x", true), Some(["", "", "abc"]));
        assert_eq!(partition("aaa", "aa", true), Some(["a", "aa", ""]));
        assert_eq!(partition("αβγ", "β", false), Some(["α", "β", "γ"]));
        assert_eq!(partition("", "x", false), Some(["", "", ""]));
        assert_eq!(partition("abc", "", false), None);
        assert_eq!(partition("abc", "", true), None);
    }

    #[test]
    fn ascii_is_answered_as_the_tables_answer_it() {
        for c in (0..128u8).map(char::from) {
            let s = c.to_string();
            assert_eq!(is_alpha(&s), in_table(&unicode::ALPHA, c), "{c:?}");
            assert_eq!(is_digit(&s), in_table(&unicode::DIGIT, c), "{c:?}");
        }
        // Past ASCII the tables still answer, beside ASCII too.
        assert!(is_alpha("aé\u{aa}z") && !is_alpha("a1") && !is_alpha(""));
        assert!(is_digit("1\u{b2}9") && !is_digit("1a") && !is_digit(""));
    }

    #[test]
    fn is_alpha_and_is_digit_are_cpythons_at_the_boundaries() {
        // CPython 3.13: ª ǅ are letters; ᛮ Ⅷ (Nl) are not; ² ٣ are digits; ½ is not.
        for (s, alpha, digit) in [
            ("abc", true, false),
            ("ª", true, false),
            ("ǅ", true, false),
            ("日本", true, false),
            ("ᛮ", false, false),
            ("Ⅷ", false, false),
            ("²", false, true),
            ("٣", false, true),
            ("①", false, true),
            ("½", false, false),
            ("\u{301}", false, false),
            ("ab1", false, false),
            ("", false, false),
        ] {
            assert_eq!((is_alpha(s), is_digit(s)), (alpha, digit), "{s:?}");
        }
        assert_eq!(unicode::ALPHA.len(), 660);
        assert_eq!(unicode::DIGIT.len(), 83);
        let count = |t: &[(u32, u32)]| t.iter().map(|(lo, hi)| hi - lo + 1).sum::<u32>();
        assert_eq!(
            (count(&unicode::ALPHA), count(&unicode::DIGIT)),
            (136_726, 808)
        );
    }

    #[test]
    fn pad_centers_with_the_odd_fill_on_the_left_as_cpython() {
        assert_eq!(pad("ab", 5, '*', Align::Center).as_deref(), Some("**ab*"));
        assert_eq!(pad("a", 4, '*', Align::Center).as_deref(), Some("*a**"));
        assert_eq!(pad("abc", 6, '*', Align::Center).as_deref(), Some("*abc**"));
        assert_eq!(pad("ab", 4, '*', Align::Center).as_deref(), Some("*ab*"));
        assert_eq!(pad("é", 3, '→', Align::Left).as_deref(), Some("é→→"));
        assert_eq!(pad("é", 3, '→', Align::Right).as_deref(), Some("→→é"));
        assert_eq!(pad("abc", 2, ' ', Align::Left).as_deref(), Some("abc"));
        assert_eq!(pad("abc", -4, ' ', Align::Center).as_deref(), Some("abc"));
        assert_eq!(pad("a", i64::MAX, ' ', Align::Left), None);
    }

    #[test]
    fn zfill_keeps_the_sign_in_front() {
        assert_eq!(zfill("-12", 6).as_deref(), Some("-00012"));
        assert_eq!(zfill("+é", 5).as_deref(), Some("+000é"));
        assert_eq!(zfill("", 3).as_deref(), Some("000"));
        assert_eq!(zfill("-", 3).as_deref(), Some("-00"));
        assert_eq!(zfill("12345", 3).as_deref(), Some("12345"));
        assert_eq!(zfill("x", -1).as_deref(), Some("x"));
        assert_eq!(zfill("x", i64::MAX), None);
    }

    #[test]
    fn round_float_is_half_even_on_the_exact_value() {
        assert_eq!(round_float(2.5, 0), Some(2.0));
        assert_eq!(round_float(3.5, 0), Some(4.0));
        assert_eq!(
            round_float(-0.5, 0).map(f64::to_bits),
            Some((-0.0_f64).to_bits())
        );
        assert_eq!(round_float(2.675, 2), Some(2.67));
        assert_eq!(round_float(0.125, 2), Some(0.12));
        assert_eq!(round_float(1250.0, -2), Some(1200.0));
        assert_eq!(round_float(1350.0, -2), Some(1400.0));
        assert_eq!(round_float(25.000_000_1, -1), Some(30.0));
        assert_eq!(round_float(0.5, -1), Some(0.0));
        assert_eq!(round_float(9.9e22, -22), Some(1e23));
        assert_eq!(round_float(1e300, -400), Some(0.0));
        assert_eq!(round_float(1.7976931348623157e308, -308), None);
        assert!(round_float(f64::NAN, 2).is_some_and(f64::is_nan));
        assert_eq!(round_float(f64::INFINITY, -2), Some(f64::INFINITY));
        assert_eq!(round_float(0.1, 400), Some(0.1));
    }

    #[test]
    fn round_int_is_half_even_and_fails_past_i64() {
        assert_eq!(round_int(1250, -2), Some(1200));
        assert_eq!(round_int(1350, -2), Some(1400));
        assert_eq!(round_int(-1250, -2), Some(-1200));
        assert_eq!(round_int(-5, -1), Some(0));
        assert_eq!(round_int(15, -1), Some(20));
        assert_eq!(round_int(7, 3), Some(7));
        assert_eq!(round_int(7, -20), Some(0));
        assert_eq!(round_int(7, i64::MIN), Some(0));
        assert_eq!(round_int(-7, i64::MIN), Some(0));
        assert_eq!(round_int(i64::MIN, -40), Some(0));
        assert_eq!(round_int(i64::MAX, -1), None);
        assert_eq!(round_int(i64::MAX, 0), Some(i64::MAX));
        assert_eq!(
            round_int(9_223_372_036_854_775_800, -1),
            Some(9_223_372_036_854_775_800)
        );
    }
}

//! `re` for native programs (D250-D252): the C ABI over the engine in
//! `re.rs`, which the interpreter compiles too. A pattern and a match are
//! immutable [`PtObj`]s, owned as bytes are. A call that fails leaves a
//! `re.error` (or `IndexError`) pending at its site and returns null or 0.

#![allow(unsafe_code)] // The C ABI below.

use crate::exc::{INDEX_ERROR, RE_ERROR};
use crate::obj::{borrow, into_ptr, Obj, PtObj};
use crate::os::{site, Site};
use crate::re::{Match, Mode, Pattern};
use crate::re_parse::ReError;
use crate::seq::{new_seq, PtSeq};
use crate::str::{self as pstr, PtStr};

/// The descriptors of the lists and tuples this module makes.
const STRS: &[u8] = b"ls";
const SPAN: &[u8] = b"t\x02ii";

/// `re.I` as a flag word.
const IGNORECASE: i64 = 2;

/// A new string.
fn new_str(s: String) -> *mut PtStr {
    pstr::into_ptr(PtStr::new(s.into_boxed_str()))
}

/// The pattern `p` is, which a `re.Pattern` value always is.
///
/// # Safety
///
/// `p` is a live object.
unsafe fn pattern<'a>(p: *const PtObj) -> Option<&'a Pattern> {
    // SAFETY: guaranteed by the caller.
    match &unsafe { borrow(p) }.obj {
        Obj::Pattern(p) => Some(p),
        _ => None,
    }
}

/// The match `m` is.
///
/// # Safety
///
/// `m` is a live object.
unsafe fn matched<'a>(m: *const PtObj) -> Option<&'a Match> {
    // SAFETY: guaranteed by the caller.
    match &unsafe { borrow(m) }.obj {
        Obj::Match(m) => Some(m),
        _ => None,
    }
}

/// `done`'s value, or its error left pending at `at` and `fail`.
fn or_raise<T>(done: Result<T, ReError>, at: Site, fail: T) -> T {
    done.unwrap_or_else(|e| {
        at.raise_text(RE_ERROR, e.to_string());
        fail
    })
}

/// A list of strings.
fn str_list(items: Vec<String>) -> *mut PtSeq {
    let items = items.into_iter().map(|s| new_str(s) as u64).collect();
    new_seq(STRS, items)
}

/// `re.compile(text, flags)`: a new pattern, or null with `re.error`
/// pending.
///
/// # Safety
///
/// `text` is a live string; `head` and `tail` are as for
/// [`crate::os::site`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_compile(
    text: *const PtStr,
    flags: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtObj {
    // SAFETY: guaranteed by the caller.
    let (text, at) = unsafe {
        (
            pstr::borrow(text).text(),
            site(head, head_len, tail, tail_len),
        )
    };
    let made = Pattern::new(text, flags & IGNORECASE != 0);
    or_raise(
        made.map(|p| into_ptr(Obj::Pattern(p))),
        at,
        std::ptr::null_mut(),
    )
}

/// `p.search(s)`, `p.match(s)` or `p.fullmatch(s)` (`mode` 0, 1, 2): a new
/// match, or null for none (or with `re.error` pending).
///
/// # Safety
///
/// `p` is a live pattern and `s` a live string; the site as for
/// [`pt_re_compile`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_find(
    p: *const PtObj,
    s: *const PtStr,
    mode: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtObj {
    // SAFETY: guaranteed by the caller.
    let (p, s, at) = unsafe {
        (
            pattern(p),
            pstr::borrow(s).text(),
            site(head, head_len, tail, tail_len),
        )
    };
    let Some(p) = p else {
        return std::ptr::null_mut();
    };
    let mode = match mode {
        0 => Mode::Search,
        1 => Mode::Match,
        _ => Mode::Full,
    };
    let found = p.find_str(s, mode);
    or_raise(
        found.map(|m| m.map_or(std::ptr::null_mut(), |m| into_ptr(Obj::Match(m)))),
        at,
        std::ptr::null_mut(),
    )
}

/// `p.sub(repl, s, count)`: a new string, or null with `re.error` pending.
///
/// # Safety
///
/// As for [`pt_re_find`], with `repl` a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_sub(
    p: *const PtObj,
    repl: *const PtStr,
    s: *const PtStr,
    count: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (p, r, s, at) = unsafe {
        (
            pattern(p),
            pstr::borrow(repl).text(),
            pstr::borrow(s).text(),
            site(head, head_len, tail, tail_len),
        )
    };
    let Some(p) = p else {
        return std::ptr::null_mut();
    };
    or_raise(
        p.sub_str(r, s, count).map(new_str),
        at,
        std::ptr::null_mut(),
    )
}

/// `p.split(s, maxsplit)`: a new `list[str]`, or null with `re.error`
/// pending.
///
/// # Safety
///
/// As for [`pt_re_find`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_split(
    p: *const PtObj,
    s: *const PtStr,
    maxsplit: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let (p, s, at) = unsafe {
        (
            pattern(p),
            pstr::borrow(s).text(),
            site(head, head_len, tail, tail_len),
        )
    };
    let Some(p) = p else {
        return std::ptr::null_mut();
    };
    or_raise(
        p.split_str(s, maxsplit).map(str_list),
        at,
        std::ptr::null_mut(),
    )
}

/// `p.findall(s)`: a new `list[str]`, or null with `re.error` pending.
///
/// # Safety
///
/// As for [`pt_re_find`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_findall(
    p: *const PtObj,
    s: *const PtStr,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let (p, s, at) = unsafe {
        (
            pattern(p),
            pstr::borrow(s).text(),
            site(head, head_len, tail, tail_len),
        )
    };
    let Some(p) = p else {
        return std::ptr::null_mut();
    };
    or_raise(p.findall_str(s).map(str_list), at, std::ptr::null_mut())
}

/// `m.group(n)`: a new string, null when the group took no part or with
/// `IndexError` pending when there is none.
///
/// # Safety
///
/// `m` is a live match; the site as for [`pt_re_compile`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_group(
    m: *const PtObj,
    n: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (m, at) = unsafe { (matched(m), site(head, head_len, tail, tail_len)) };
    let Some(m) = m else {
        return std::ptr::null_mut();
    };
    match m.group(n) {
        Ok(text) => text.map_or(std::ptr::null_mut(), new_str),
        Err(msg) => {
            at.raise_text(INDEX_ERROR, msg.to_string());
            std::ptr::null_mut()
        }
    }
}

/// Where group `n` of match `m` starts (`end` 0) or ends (`end` 1), -1
/// when it took no part; 0 with `IndexError` pending when there is none.
///
/// # Safety
///
/// As for [`pt_re_group`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_bound(
    m: *const PtObj,
    n: i64,
    end: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> i64 {
    // SAFETY: guaranteed by the caller.
    let (m, at) = unsafe { (matched(m), site(head, head_len, tail, tail_len)) };
    let Some(m) = m else {
        return 0;
    };
    match m.span(n) {
        Ok(span) => {
            let (s, e) = span.map_or((-1, -1), |(s, e)| (to_i64(s), to_i64(e)));
            if end == 0 {
                s
            } else {
                e
            }
        }
        Err(msg) => {
            at.raise_text(INDEX_ERROR, msg.to_string());
            0
        }
    }
}

/// `m.span(n)`: a new `tuple[int, int]`, or null with `IndexError`
/// pending.
///
/// # Safety
///
/// As for [`pt_re_group`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_re_span(
    m: *const PtObj,
    n: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let (m, at) = unsafe { (matched(m), site(head, head_len, tail, tail_len)) };
    let Some(m) = m else {
        return std::ptr::null_mut();
    };
    match m.span(n) {
        Ok(span) => {
            let (s, e) = span.map_or((-1, -1), |(s, e)| (to_i64(s), to_i64(e)));
            new_seq(SPAN, vec![s as u64, e as u64])
        }
        Err(msg) => {
            at.raise_text(INDEX_ERROR, msg.to_string());
            std::ptr::null_mut()
        }
    }
}

fn to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

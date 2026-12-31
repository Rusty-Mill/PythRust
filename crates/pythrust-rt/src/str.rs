//! Strings: immutable, reference-counted, UTF-8.
//!
//! Generated code holds a `*mut PtStr` per string reference. Every
//! reference is owned: a new string starts at count 1, `pt_str_inc` adds
//! one, `pt_str_dec` drops one and frees the string at zero. Null means
//! "no string" (an unbound variable); inc and dec ignore it. The other
//! functions borrow their arguments, which must be live strings.
//!
//! A string object is one of a block of 256 that is allocated at once
//! and never given back to the system (D336): a freed string's object
//! goes to its thread's free objects, and an ending thread's to a list
//! any thread refills from (a string made by a thread whose locals are
//! already gone gets an object of its own, kept the same way). A
//! process keeps the most string objects it
//! had at one time, 40 bytes each, until it exits; text too long for the
//! object is its own allocation, freed with the string.
//!
//! Indexing and `len` count chars, as Python does. The char count is
//! kept, so ASCII strings index in O(1); others walk the bytes.

#![allow(unsafe_code)] // The C ABI below; the logic above it is safe.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::{AcqRel, Acquire};

use crate::text;

/// A string object. Immutable; its count is atomic once marked (see
/// `sync.rs`), when a task may reach it.
#[derive(Debug)]
pub struct PtStr {
    pub(crate) rc: crate::sync::Count,
    chars: usize,
    text: Text,
}

/// The most bytes of text a string keeps inside its own object.
const INLINE: usize = 22;

/// A string's UTF-8 text. Short text sits in the object itself, so a
/// short string is one allocation, not an object and a buffer.
#[derive(Debug)]
enum Text {
    /// The first `len` of `bytes`, always whole UTF-8 text.
    Inline {
        len: u8,
        bytes: [u8; INLINE],
    },
    Heap(Box<str>),
    /// Text that appends have grown in place ([`pt_str_append`], D320),
    /// with room for more. Behind a pointer of its own, so that the room
    /// does not widen every string: a `String` here would make the
    /// object three words wider than its inline text needs (D302, D320).
    #[allow(clippy::box_collection)]
    Grown(Box<String>),
    /// A literal's text, in the program's read-only data. Its object is
    /// the one every use of the literal shares ([`pt_static_str`]): never
    /// freed, and its references are not counted.
    Literal(&'static str),
}

impl Text {
    /// `parts` joined in order; `len` is the sum of their byte lengths.
    fn join(parts: &[&str], len: usize) -> Text {
        if len > INLINE {
            let mut text = spare(len);
            parts.iter().for_each(|part| text.push_str(part));
            return Text::Heap(text.into_boxed_str());
        }
        Text::inline(parts.iter().map(|part| part.as_bytes()))
    }

    /// The texts `parts` joined in order; `len` is the sum of their byte
    /// lengths. Short texts are joined as bytes, which stay whole UTF-8,
    /// so neither a part nor the result is checked again.
    fn joined(parts: &[&Text], len: usize) -> Text {
        if len > INLINE {
            let mut text = spare(len);
            parts.iter().for_each(|part| text.push_str(part.as_str()));
            return Text::Heap(text.into_boxed_str());
        }
        Text::inline(parts.iter().map(|part| part.as_bytes()))
    }

    /// Whole UTF-8 texts of at most `INLINE` bytes together, in order.
    fn inline<'a>(parts: impl Iterator<Item = &'a [u8]>) -> Text {
        let mut bytes = [0; INLINE];
        let mut at = 0;
        for part in parts {
            bytes[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        // `at` is `len`, at most `INLINE`, so it fits a byte.
        Text::Inline {
            len: at as u8,
            bytes,
        }
    }

    /// `text`, kept in its buffer unless it is short enough to sit inline.
    fn owned(text: String) -> Text {
        if text.len() > INLINE {
            return Text::Heap(text.into_boxed_str());
        }
        Text::join(&[&text], text.len())
    }

    fn len(&self) -> usize {
        match self {
            Text::Inline { len, .. } => usize::from(*len),
            Text::Heap(text) => text.len(),
            Text::Grown(text) => text.len(),
            Text::Literal(text) => text.len(),
        }
    }

    fn as_bytes(&self) -> &[u8] {
        match self {
            Text::Inline { len, bytes } => &bytes[..usize::from(*len)],
            Text::Heap(text) => text.as_bytes(),
            Text::Grown(text) => text.as_bytes(),
            Text::Literal(text) => text.as_bytes(),
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Text::Heap(text) => text,
            Text::Grown(text) => text,
            Text::Literal(text) => text,
            // Inline bytes are only ever copied from whole `str`s. Keep the
            // proof local, without unchecked UTF-8.
            Text::Inline { len, bytes } => match std::str::from_utf8(&bytes[..usize::from(*len)]) {
                Ok(text) => text,
                Err(_) => unreachable!("inline text is copied from `str`s"),
            },
        }
    }
}

impl PtStr {
    pub(crate) fn new(text: Box<str>) -> PtStr {
        let chars = text.chars().count();
        PtStr {
            rc: crate::sync::Count::new(),
            chars,
            text: Text::owned(text.into_string()),
        }
    }

    /// A string holding a copy of `text`: one allocation when it is short.
    pub(crate) fn copied(text: &str) -> PtStr {
        PtStr {
            rc: crate::sync::Count::new(),
            chars: text.chars().count(),
            text: Text::join(&[text], text.len()),
        }
    }

    pub(crate) fn text(&self) -> &str {
        self.text.as_str()
    }

    /// `self` in upper or lower case when it is ASCII text, whose case
    /// changes byte by byte, so it keeps its length and character count
    /// and a short one stays inline; `None` for any other.
    fn ascii_case(&self, upper: bool) -> Option<PtStr> {
        let source = self.bytes();
        if !self.is_ascii() {
            return None;
        }
        if source.len() > INLINE {
            // Into a freed text's buffer of this size, when one is kept.
            let mut text = spare(source.len());
            text.push_str(self.text());
            match upper {
                true => text.make_ascii_uppercase(),
                false => text.make_ascii_lowercase(),
            }
            return Some(PtStr {
                rc: crate::sync::Count::new(),
                chars: self.chars,
                text: Text::owned(text),
            });
        }
        let mut bytes = [0; INLINE];
        let cased = &mut bytes[..source.len()];
        cased.copy_from_slice(source);
        match upper {
            true => cased.make_ascii_uppercase(),
            false => cased.make_ascii_lowercase(),
        }
        Some(PtStr {
            rc: crate::sync::Count::new(),
            chars: self.chars,
            // At most `INLINE` bytes, so the length fits a byte.
            text: Text::Inline {
                len: source.len() as u8,
                bytes,
            },
        })
    }

    /// The text's UTF-8 bytes: what equality and hashing read, without
    /// the check [`Self::text`] makes of a short string each time.
    pub(crate) fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    /// Whether this is a literal's shared object, whose references are
    /// not counted.
    fn is_literal(&self) -> bool {
        matches!(self.text, Text::Literal(_))
    }

    fn is_ascii(&self) -> bool {
        self.chars == self.text.len()
    }
}

fn concat(a: &PtStr, b: &PtStr) -> PtStr {
    PtStr {
        rc: crate::sync::Count::new(),
        chars: a.chars + b.chars,
        text: Text::joined(&[&a.text, &b.text], a.text.len() + b.text.len()),
    }
}

/// Check both left-associated byte lengths without allocating. A failed
/// capacity uses std's same fatal capacity-overflow path as binary concat.
fn concat3_capacity(a: usize, b: usize, c: usize) -> usize {
    let size = a
        .checked_add(b)
        .filter(|n| *n <= isize::MAX as usize)
        .and_then(|n| n.checked_add(c))
        .filter(|n| *n <= isize::MAX as usize);
    size.unwrap_or(usize::MAX)
}

fn concat3(a: &PtStr, b: &PtStr, c: &PtStr) -> PtStr {
    let parts = [&a.text, &b.text, &c.text];
    let capacity = concat3_capacity(parts[0].len(), parts[1].len(), parts[2].len());
    PtStr {
        rc: crate::sync::Count::new(),
        // Each char occupies at least one byte; checked total bytes bounds
        // this sum too. Live PtStr values hold valid UTF-8 and char counts.
        chars: a.chars + b.chars + c.chars,
        text: Text::joined(&parts, capacity),
    }
}

/// `s * n`. A count below 1 gives `""`; `None` when the result could
/// not be allocated (Python's `MemoryError`).
fn repeat(s: &PtStr, n: i64) -> Option<PtStr> {
    let n = usize::try_from(n).unwrap_or(0);
    let n = if s.text().is_empty() { 0 } else { n };
    let bytes = s.text().len().checked_mul(n)?;
    // A short result is built in the string itself: no buffer for it.
    if bytes <= INLINE {
        return Some(PtStr {
            rc: crate::sync::Count::new(),
            chars: s.chars * n,
            text: Text::inline(std::iter::repeat_n(s.bytes(), n)),
        });
    }
    // A freed text's buffer of this length when one is kept (D324);
    // only a longer one may be more than can be allocated.
    let mut out = match bytes <= SPARE_LEN {
        true => spare(bytes),
        false => String::new(),
    };
    out.try_reserve_exact(bytes).ok()?;
    (0..n).for_each(|_| out.push_str(s.text()));
    Some(PtStr {
        rc: crate::sync::Count::new(),
        chars: s.chars * n,
        text: Text::owned(out),
    })
}

/// `s * n` written straight into a kept object ([`short_with`]), when
/// the result is short enough to sit in one and this thread keeps one.
fn repeated_short(s: &PtStr, n: i64) -> Option<*mut PtStr> {
    let n = usize::try_from(n).unwrap_or(0);
    let piece = s.bytes();
    let len = piece.len().checked_mul(n).filter(|len| *len <= INLINE)?;
    short_with(s.chars * n, len, |room| {
        // `len` is a whole number of pieces; none when it is 0.
        for part in room.chunks_exact_mut(piece.len().max(1)) {
            part.copy_from_slice(piece);
        }
    })
}

/// The character `s[i]` with Python's negative indices; `None` when out
/// of range.
fn index(s: &PtStr, i: i64) -> Option<&str> {
    let len = i64::try_from(s.chars).ok()?;
    let i = if i < 0 { i.checked_add(len)? } else { i };
    let i = usize::try_from(i).ok().filter(|&i| i < s.chars)?;
    match s.is_ascii() {
        true => s.text().get(i..=i),
        false => {
            let (start, c) = s.text().char_indices().nth(i)?;
            s.text().get(start..start + c.len_utf8())
        }
    }
}

fn compare(a: &PtStr, b: &PtStr) -> i64 {
    // One object is one text: a literal, and each ASCII character read
    // from a string, is shared.
    if std::ptr::eq(a, b) {
        return 0;
    }
    let (a, b) = (a.bytes(), b.bytes());
    // Most texts that differ do so at once, which settles it without a
    // call to compare the rest.
    if let (Some(x), Some(y)) = (a.first(), b.first()) {
        if x != y {
            return if x < y { -1 } else { 1 };
        }
    }
    // UTF-8 byte order is code point order, which is Python's order.
    match a.cmp(b) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// Python's `repr` of a string ([`text::repr`]).
pub(crate) fn repr(s: &str) -> String {
    text::repr(s)
}

/// How many string objects one allocation makes ([`refill`]).
const BLOCK: usize = 256;

/// A string object with no owner: one of a block, which is never freed.
type Free = &'static mut PtStr;

/// The free string objects of threads that have ended, for any thread's
/// next block's worth.
static FREE: std::sync::Mutex<Vec<Free>> = std::sync::Mutex::new(Vec::new());

/// A thread's free string objects, handed to [`FREE`] when it ends.
struct Pool(Vec<Free>);

impl Drop for Pool {
    fn drop(&mut self) {
        // A poisoned lock: the objects stay allocated and unused.
        if let Ok(mut free) = FREE.lock() {
            free.append(&mut self.0);
        }
    }
}

thread_local! {
    /// This thread's free string objects, each holding no heap text, which
    /// the next strings it makes take (D336). String objects come a
    /// [`BLOCK`] at a time and are never given back to the system: the
    /// system's own allocation of one costs several times what a short
    /// string's text does to write. A process so keeps the most string
    /// objects it ever had at once, 40 bytes each, until it exits; a
    /// string's heap text is still freed with it ([`keep`]).
    static POOL: RefCell<Pool> = const { RefCell::new(Pool(Vec::new())) };
}

/// A string object for a new string, holding no heap text.
fn free_object() -> Free {
    let kept = POOL.try_with(|pool| {
        let pool = &mut pool.borrow_mut().0;
        if pool.is_empty() {
            refill(pool);
        }
        pool.pop()
    });
    match kept {
        Ok(Some(kept)) => kept,
        // The thread's locals are gone (it is ending): one of its own.
        _ => Box::leak(Box::new(blank())),
    }
}

/// Fills an empty `pool` with a block's worth of free objects: those
/// ended threads left, or else a new block.
fn refill(pool: &mut Vec<Free>) {
    if let Ok(mut free) = FREE.try_lock() {
        let from = free.len().saturating_sub(BLOCK);
        pool.extend(free.drain(from..));
    }
    if !pool.is_empty() {
        return;
    }
    let mut block = Vec::with_capacity(BLOCK);
    block.resize_with(BLOCK, blank);
    pool.extend(Box::leak(block.into_boxed_slice()).iter_mut());
}

/// A string object that holds nothing.
fn blank() -> PtStr {
    PtStr {
        rc: crate::sync::Count::new(),
        chars: 0,
        text: Text::join(&[], 0),
    }
}

/// The longest heap text whose buffer a thread keeps when its string is
/// freed ([`keep`]).
const SPARE_LEN: usize = 256;

/// The most buffers a thread keeps of one length: with [`SPARE_LEN`],
/// at most about half a megabyte a thread, held until it ends.
const SPARE_EACH: usize = 16;

thread_local! {
    /// This thread's freed text buffers, emptied, by their size in bytes.
    /// A program that makes and drops a string of some tens of bytes in
    /// a loop then allocates nothing for it: on Windows that allocation,
    /// freed and made again at once, can cost ten times what it usually
    /// does, for the whole run of a program.
    static SPARE: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
}

/// An empty text with room for `len` bytes: a kept buffer of exactly
/// that size when this thread has one, which a text of `len` bytes then
/// fills and leaves as a boxed `str` with no allocation.
fn spare(len: usize) -> String {
    if len > SPARE_LEN {
        return String::with_capacity(len);
    }
    let kept = SPARE.try_with(|kept| kept.borrow_mut().get_mut(len).and_then(Vec::pop));
    kept.ok()
        .flatten()
        .unwrap_or_else(|| String::with_capacity(len))
}

/// Keeps the buffer of a freed string's `text` for [`spare`], when it is
/// short enough and this thread has room for its size; else drops it.
fn keep(text: Box<str>) {
    let len = text.len();
    if len > SPARE_LEN {
        return;
    }
    // A boxed `str`'s buffer is exactly its length, which `clear` keeps.
    let mut buffer = text.into_string();
    buffer.clear();
    // Without the thread's locals (it is ending), `buffer` drops here.
    let _ = SPARE.try_with(|kept| {
        let mut kept = kept.borrow_mut();
        if kept.len() <= len {
            kept.resize_with(len + 1, Vec::new);
        }
        if kept[len].len() < SPARE_EACH {
            kept[len].push(buffer);
        }
    });
}

pub(crate) fn into_ptr(s: PtStr) -> *mut PtStr {
    crate::live_inc();
    let object = free_object();
    *object = s;
    object
}

/// A new string of `chars` characters whose `len` bytes of text `fill`
/// writes, whole UTF-8, straight into a free object: `None`, having done
/// nothing, when the text is too long to sit in the object.
///
/// A string built aside and moved in ([`into_ptr`]) is copied in wider
/// pieces than its bytes were written in, which the processor waits on:
/// a short string made and freed costs a third as much this way.
fn short_with(chars: usize, len: usize, fill: impl FnOnce(&mut [u8])) -> Option<*mut PtStr> {
    if len > INLINE {
        return None;
    }
    let kept = free_object();
    // A free object's text is inline already ([`recycle`]).
    if !matches!(kept.text, Text::Inline { .. }) {
        kept.text = Text::join(&[], 0);
    }
    let Text::Inline { len: held, bytes } = &mut kept.text else {
        return None;
    };
    fill(bytes.get_mut(..len)?);
    // At most `INLINE`, so it fits a byte.
    *held = len as u8;
    kept.chars = chars;
    kept.rc = crate::sync::Count::new();
    crate::live_inc();
    Some(kept)
}

/// [`short_with`] for text that is `parts` in order, `len` bytes together.
fn short(chars: usize, len: usize, parts: &[&[u8]]) -> Option<*mut PtStr> {
    short_with(chars, len, |bytes| {
        let mut rest = bytes;
        for part in parts {
            // The parts are `len` bytes together, so each has its room.
            let Some((room, after)) = rest.split_at_mut_checked(part.len()) else {
                return;
            };
            room.copy_from_slice(part);
            rest = after;
        }
    })
}

/// A new string holding a copy of `text`.
pub(crate) fn copied_ptr(text: &str) -> *mut PtStr {
    counted_ptr(text, text.chars().count())
}

/// [`copied_ptr`] of a `text` known to be `chars` characters long, which
/// are then not counted: a piece of ASCII text is as many as its bytes.
fn counted_ptr(text: &str, chars: usize) -> *mut PtStr {
    short(chars, text.len(), &[text.as_bytes()]).unwrap_or_else(|| {
        into_ptr(PtStr {
            rc: crate::sync::Count::new(),
            chars,
            text: Text::join(&[text], text.len()),
        })
    })
}

/// `a + b` as a new string.
fn concat_ptr(a: &PtStr, b: &PtStr) -> *mut PtStr {
    let len = a.text.len().saturating_add(b.text.len());
    short(a.chars + b.chars, len, &[a.bytes(), b.bytes()]).unwrap_or_else(|| into_ptr(concat(a, b)))
}

/// Frees a string whose last reference is gone: its heap text leaves,
/// and its object is this thread's to reuse.
fn recycle(dead: Free) {
    // A heap buffer leaves now, so a free object holds only itself.
    if let Text::Heap(text) = std::mem::replace(&mut dead.text, Text::join(&[], 0)) {
        keep(text);
    }
    let mut dead = Some(dead);
    let _ = POOL.try_with(|pool| pool.borrow_mut().0.extend(dead.take()));
    // Without the thread's locals (it is ending), any thread's. The
    // lock is taken only then: it costs more than the free itself.
    let Some(dead) = dead else {
        return;
    };
    if let Ok(mut free) = FREE.lock() {
        free.push(dead);
    }
}

/// Borrows a live string.
///
/// # Safety
///
/// `p` came from `into_ptr` (an object of a block that is never freed,
/// so the pointer stays valid) and its count is at least 1 for the borrow.
pub(crate) unsafe fn borrow<'a>(p: *const PtStr) -> &'a PtStr {
    // SAFETY: guaranteed by the caller.
    unsafe { &*p }
}

/// A new string holding a copy of `bytes[..len]`, which generated code
/// points into its read-only data. Invalid UTF-8 is replaced, never
/// trusted.
///
/// # Safety
///
/// `bytes` points to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_new(bytes: *const u8, len: usize) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    copied_ptr(&String::from_utf8_lossy(bytes))
}

/// The one shared string of a literal: `cell` is that literal's zeroed
/// static word, which holds the object once made. The object is made on
/// first use by whichever thread gets there first (a compare-and-swap
/// decides, the loser frees its copy) and is never freed. Its references
/// are not counted ([`pt_str_inc`] and [`pt_str_dec`] leave it alone), so
/// once published nothing writes to it and any number of tasks may use a
/// literal at once. It is outside the debug leak count. Its text is the
/// program's own bytes; invalid UTF-8 is replaced, never trusted.
///
/// # Safety
///
/// `cell` points to a static, 8-aligned, zero-initialised word used only
/// through this function; `bytes` points to `len` readable bytes that
/// live, unchanged, as long as the program runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_static_str(
    cell: *const AtomicU64,
    bytes: *const u8,
    len: usize,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let cell = unsafe { &*cell };
    let at = cell.load(Acquire);
    if at != 0 {
        return at as *mut PtStr;
    }
    // SAFETY: guaranteed by the caller.
    let bytes: &'static [u8] = unsafe { std::slice::from_raw_parts(bytes, len) };
    let text: &'static str = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        // Kept for good, as the object holding it is.
        Err(_) => Box::leak(String::from_utf8_lossy(bytes).into_owned().into_boxed_str()),
    };
    let made = Box::into_raw(Box::new(PtStr {
        rc: crate::sync::Count::new(),
        chars: text.chars().count(),
        text: Text::Literal(text),
    }));
    match cell.compare_exchange(0, made as u64, AcqRel, Acquire) {
        Ok(_) => made,
        Err(winner) => {
            // SAFETY: lost the race, so `made` was never published: it
            // is still this call's alone, from `Box::into_raw` above.
            drop(unsafe { Box::from_raw(made) });
            winner as *mut PtStr
        }
    }
}

/// Adds a reference. Null is ignored.
///
/// # Safety
///
/// `s` is null or a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_inc(s: *const PtStr) {
    if s.is_null() {
        return;
    }
    // SAFETY: non-null, so live by the caller's guarantee.
    let s = unsafe { borrow(s) };
    if !s.is_literal() {
        s.rc.inc();
    }
}

/// Drops a reference, freeing the string at zero. Null is ignored.
///
/// # Safety
///
/// `s` is null or a live string whose reference the caller gives up.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_dec(s: *mut PtStr) {
    if s.is_null() {
        return;
    }
    // SAFETY: non-null, so live by the caller's guarantee.
    let live = unsafe { borrow(s) };
    if live.is_literal() || !live.rc.dec() {
        return;
    }
    // SAFETY: the last reference, so nothing else reads or writes the
    // object, and it is one of a block that is never freed
    // ([`free_object`]), so it stays valid in the pool.
    recycle(unsafe { &mut *s });
    crate::live_dec();
}

/// `a + b`.
///
/// # Safety
///
/// `a` and `b` are live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_concat(a: *const PtStr, b: *const PtStr) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (a, b) = unsafe { (borrow(a), borrow(b)) };
    concat_ptr(a, b)
}

/// The `n` pieces at `parts` joined in order, as their `+` chain joins
/// them, in one allocation (D332). Piece `k` is an int, shown as `str`
/// shows it, when bit `k` of `ints` is set, and a string otherwise. Too
/// long a result fails as a concat's does ([`concat3_capacity`]).
///
/// # Safety
///
/// `parts` points to `n` slots, at most 64 when `ints` is not 0: an
/// `i64` where its bit of `ints` is set, else a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_chain(parts: *const u64, n: usize, ints: u64) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let parts = unsafe { std::slice::from_raw_parts(parts, n) };
    let each = || {
        parts
            .iter()
            .enumerate()
            .map(|(k, part)| match ints >> (k % 64) & 1 {
                1 => Piece::Int(*part as i64),
                // SAFETY: a live string, by the caller's guarantee.
                _ => Piece::Text(unsafe { borrow(*part as *const PtStr) }),
            })
    };
    let chars = each().map(|piece| piece.chars()).sum();
    let len = each()
        .try_fold(0_usize, |len, piece| len.checked_add(piece.len()))
        .filter(|len| *len <= isize::MAX as usize)
        .unwrap_or(usize::MAX);
    let fill = |room: &mut [u8]| {
        let mut rest = room;
        for piece in each() {
            // The pieces are `len` bytes together, so each has its room.
            let Some((to, after)) = rest.split_at_mut_checked(piece.len()) else {
                return;
            };
            piece.write(to);
            rest = after;
        }
    };
    short_with(chars, len, fill).unwrap_or_else(|| {
        let text = match len > INLINE {
            true => {
                let mut text = spare(len);
                each().for_each(|piece| piece.push(&mut text));
                Text::Heap(text.into_boxed_str())
            }
            false => {
                let mut bytes = [0; INLINE];
                fill(&mut bytes[..len]);
                Text::Inline {
                    len: len as u8,
                    bytes,
                }
            }
        };
        let rc = crate::sync::Count::new();
        into_ptr(PtStr { rc, chars, text })
    })
}

/// One piece of a join ([`pt_str_chain`]).
#[derive(Clone, Copy)]
enum Piece<'a> {
    Text(&'a PtStr),
    Int(i64),
}

impl Piece<'_> {
    /// How many bytes the piece is: an int's sign and digits.
    fn len(self) -> usize {
        match self {
            Piece::Text(s) => s.text.len(),
            Piece::Int(n) => {
                let digits = n
                    .unsigned_abs()
                    .checked_ilog10()
                    .map_or(1, |d| d as usize + 1);
                digits + usize::from(n < 0)
            }
        }
    }

    /// How many characters: an int's are its bytes.
    fn chars(self) -> usize {
        match self {
            Piece::Text(s) => s.chars,
            Piece::Int(_) => self.len(),
        }
    }

    /// Writes the piece over `room`, which is [`Self::len`] bytes.
    fn write(self, room: &mut [u8]) {
        let n = match self {
            Piece::Text(s) => return room.copy_from_slice(s.bytes()),
            Piece::Int(n) => n,
        };
        let mut rest = n.unsigned_abs();
        for byte in room.iter_mut().rev() {
            *byte = b'0' + (rest % 10) as u8;
            rest /= 10;
        }
        // The sign's place was written as a leading zero.
        if let (true, Some(sign)) = (n < 0, room.first_mut()) {
            *sign = b'-';
        }
    }

    /// Adds the piece to the end of `text`.
    fn push(self, text: &mut String) {
        match self {
            Piece::Text(s) => text.push_str(s.text()),
            Piece::Int(n) => {
                let mut digits = [0; 20];
                let room = &mut digits[..self.len()];
                Piece::Int(n).write(room);
                // ASCII digits and a sign: the lossy path is never taken.
                text.push_str(&String::from_utf8_lossy(room));
            }
        }
    }
}

/// `a + b` where the caller drops its reference to `a` at once, as
/// `s = s + t` and `s += t` do with the old `s` (D320): the result takes
/// that reference over. When it is the only one, `a` is not shared with
/// another thread and is no literal, nobody else can read `a` again, so
/// `b` is appended to `a` itself and `a` is the result; a loop of appends
/// then copies each piece once, where a new string each time copies the
/// whole text so far. Otherwise the result is a new string, as
/// [`pt_str_concat`]'s, and `a`'s reference is dropped.
///
/// # Safety
///
/// `a` and `b` are live strings, and the caller owns a counted reference
/// to `a` that it gives up with this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_append(a: *mut PtStr, b: *const PtStr) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (left, right) = unsafe { (borrow(a), borrow(b)) };
    let alone = left.rc.get() == 1 && !left.rc.is_marked() && !left.is_literal();
    if !alone || std::ptr::eq(a, b) {
        let made = concat_ptr(left, right);
        // SAFETY: the caller's reference to `a`, given up here.
        unsafe { pt_str_dec(a) };
        return made;
    }
    // SAFETY: the one reference to `a` is the caller's, given to this
    // call, and `a` is on this thread alone, so nothing else reads or
    // writes it; `b` is another object.
    append(unsafe { &mut *a }, right);
    a
}

/// Appends `b`'s text to `a`'s, in place. Short text stays inline, and
/// the first text past that is a buffer of its own size, as a `+` makes;
/// only text appended to again moves to a buffer with room to grow, so a
/// single `+` costs what it did.
fn append(a: &mut PtStr, b: &PtStr) {
    let len = a.text.len() + b.text.len();
    a.chars += b.chars;
    if let Text::Grown(text) = &mut a.text {
        return text.push_str(b.text.as_str());
    }
    if len <= INLINE || !matches!(a.text, Text::Heap(_)) {
        a.text = Text::joined(&[&a.text, &b.text], len);
        return;
    }
    let mut text = String::with_capacity(len.saturating_mul(2));
    text.push_str(a.text.as_str());
    text.push_str(b.text.as_str());
    a.text = Text::Grown(Box::new(text));
}

/// Internal native `(a + b) + c`, with one result object and buffer.
/// The compiler proves no later operand work crosses the prefix allocation.
/// Overflow and allocation failure remain fatal through Rust std, as for `+`.
///
/// # Safety
///
/// `a`, `b` and `c` are live strings throughout this call; arguments may alias.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_concat3(
    a: *const PtStr,
    b: *const PtStr,
    c: *const PtStr,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller; only immutable borrows are taken.
    let (a, b, c) = unsafe { (borrow(a), borrow(b), borrow(c)) };
    let len = concat3_capacity(a.text.len(), b.text.len(), c.text.len());
    let chars = a.chars + b.chars + c.chars;
    short(chars, len, &[a.bytes(), b.bytes(), c.bytes()])
        .unwrap_or_else(|| into_ptr(concat3(a, b, c)))
}

/// `s * n`, or null when too large to allocate.
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_repeat(s: *const PtStr, n: i64) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s) };
    repeated_short(s, n)
        .or_else(|| repeat(s, n).map(into_ptr))
        .unwrap_or(std::ptr::null_mut())
}

/// `s[i]`, or null when out of range.
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_index(s: *const PtStr, i: i64) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s) };
    if s.is_ascii() {
        // A character of ASCII text is a byte of it, and its string the
        // one shared for that byte: the text is not read as a `str`,
        // which checks a short one whole each time.
        let byte = crate::seq::position(i, s.chars).and_then(|at| s.bytes().get(at));
        return byte
            .and_then(|byte| one_char(*byte))
            .unwrap_or(std::ptr::null_mut());
    }
    let Some(ch) = index(s, i) else {
        return std::ptr::null_mut();
    };
    let shared = match ch.as_bytes() {
        [byte] => one_char(*byte),
        _ => None,
    };
    shared.unwrap_or_else(|| copied_ptr(ch))
}

/// Every ASCII character, at its own code: the text of [`one_char`]'s
/// strings.
static ASCII: [u8; 128] = {
    let mut all = [0; 128];
    let mut code = 0;
    while code < all.len() {
        all[code] = code as u8;
        code += 1;
    }
    all
};

/// Where [`pt_static_str`] keeps each ASCII character's one string.
static ONE_CHAR: [AtomicU64; 128] = [const { AtomicU64::new(0) }; 128];

/// The one shared string of ASCII character `byte`, made on first use
/// and never freed or counted, as a literal's is: reading a string's
/// characters allocates nothing for them. `None` for any other byte.
fn one_char(byte: u8) -> Option<*mut PtStr> {
    let at = usize::from(byte);
    let (cell, text) = (ONE_CHAR.get(at)?, ASCII.get(at..=at)?);
    // SAFETY: `cell` is a static, zeroed word used only here, and `text`
    // is one static byte that never changes.
    Some(unsafe { pt_static_str(cell, text.as_ptr(), text.len()) })
}

/// `len(s)`, in chars.
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_len(s: *const PtStr) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s) };
    i64::try_from(s.chars).unwrap_or(i64::MAX)
}

/// -1, 0 or 1 as `a` sorts before, with or after `b`.
///
/// # Safety
///
/// `a` and `b` are live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_cmp(a: *const PtStr, b: *const PtStr) -> i64 {
    // SAFETY: guaranteed by the caller.
    let (a, b) = unsafe { (borrow(a), borrow(b)) };
    compare(a, b)
}

/// Whether `needle` is short enough, and not empty, to be looked for by
/// bytes ([`text::find_from`]): the matches of whole UTF-8 texts found
/// by bytes are the ones found by characters.
fn short_needle(needle: &PtStr) -> bool {
    (1..=text::SHORT_NEEDLE).contains(&needle.text.len())
}

/// `needle in hay`: 1 or 0.
///
/// # Safety
///
/// `hay` and `needle` are live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_contains(hay: *const PtStr, needle: *const PtStr) -> u8 {
    // SAFETY: guaranteed by the caller.
    let (hay, needle) = unsafe { (borrow(hay), borrow(needle)) };
    if short_needle(needle) {
        // By bytes: reading a short string as a `str` checks it whole.
        return u8::from(text::find_from(hay.bytes(), needle.bytes(), 0).is_some());
    }
    u8::from(text::contains(hay.text(), needle.text()))
}

/// The text of `p`, or `None` for null.
///
/// # Safety
///
/// `p` is null or a live string.
unsafe fn text_or_none<'a>(p: *const PtStr) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    Some(unsafe { borrow(p) }.text())
}

/// `s.split()` (`sep` null) or `s.split(sep)`: a new list of type
/// `desc` (`list[str]`), or null with CPython's `ValueError: empty
/// separator` pending.
///
/// # Safety
///
/// `s` is a live string and `sep` null or one; `desc` points to `len`
/// bytes of the compiler's descriptor of `list[str]` and `head`/`tail`
/// as for [`crate::os::site`], all living for the whole program.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // The site's four words, as `pt_os_listdir` takes them.
pub unsafe extern "C" fn pt_str_split(
    s: *const PtStr,
    sep: *const PtStr,
    desc: *const u8,
    len: usize,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut crate::seq::PtSeq {
    // SAFETY: guaranteed by the caller.
    let (whole, sep, desc, at) = unsafe {
        (
            borrow(s),
            text_or_none(sep),
            std::slice::from_raw_parts(desc, len),
            crate::os::site(head, head_len, tail, tail_len),
        )
    };
    if sep == Some("") {
        at.raise_text(crate::exc::VALUE_ERROR, text::EMPTY_SEPARATOR.to_string());
        return std::ptr::null_mut();
    }
    // Each part goes straight into the list, with no list of parts
    // between.
    let (s, ascii) = (whole.text(), whole.is_ascii());
    crate::seq::gathered(desc, |items| {
        // A part of ASCII text is as many characters as bytes.
        let mut keep = |part: &str| {
            let made = match ascii {
                true => counted_ptr(part, part.len()),
                false => copied_ptr(part),
            };
            items.push(made as u64)
        };
        match sep {
            None => text::each_word(s, &mut keep),
            Some(sep) => {
                text::each_part(s, sep, &mut keep);
            }
        }
    })
}

/// `s.strip(chars)`, `lstrip` or `rstrip` (`side` 0, 1 or 2): a new
/// string. A null `chars` strips spaces.
///
/// # Safety
///
/// `s` is a live string and `chars` null or one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_strip(
    s: *const PtStr,
    chars: *const PtStr,
    side: u8,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (whole, chars) = unsafe { (borrow(s), text_or_none(chars)) };
    let side = match side {
        1 => text::Side::Left,
        2 => text::Side::Right,
        _ => text::Side::Both,
    };
    if chars.is_none() && whole.is_ascii() {
        // ASCII text's spaces are bytes, and so is what is kept.
        let bytes = whole.bytes();
        let (start, end) = text::strip_ascii(bytes, side);
        if end - start == bytes.len() {
            // SAFETY: `s` is live; the result is one more reference to it.
            unsafe { pt_str_inc(s) };
            return s.cast_mut();
        }
        let kept = bytes.get(start..end).unwrap_or_default();
        if let Some(made) = short(kept.len(), kept.len(), &[kept]) {
            return made;
        }
    }
    let text = whole.text();
    let kept = text::strip(text, chars, side);
    // Nothing stripped: the result is the string itself, as `replace`
    // gives when it replaces nothing; a string never changes.
    if kept.len() == text.len() {
        // SAFETY: `s` is live; the result is one more reference to it.
        unsafe { pt_str_inc(s) };
        return s.cast_mut();
    }
    copied_ptr(kept)
}

/// `s.replace(old, new)`: a new string.
///
/// # Safety
///
/// `s`, `old` and `new` are live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_replace(
    s: *const PtStr,
    old: *const PtStr,
    new: *const PtStr,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (from, old, new) = unsafe { (borrow(s), borrow(old), borrow(new)) };
    match replaced(from, old, new) {
        Replaced::Unchanged => {
            // SAFETY: `s` is live; the result is one more reference to it.
            unsafe { pt_str_inc(s) };
            s.cast_mut()
        }
        Replaced::Made(made) => into_ptr(made),
        Replaced::Other => into_ptr(PtStr::new(
            text::replace(from.text(), old.text(), new.text()).into(),
        )),
    }
}

/// What [`replaced`] made of a `replace`.
enum Replaced {
    /// Nothing to replace: the result is the string itself, which never
    /// changes, as CPython gives it.
    Unchanged,
    Made(PtStr),
    /// Left to [`text::replace`]: an empty `old`, which goes around
    /// every code point, an `old` longer than [`text::SHORT_NEEDLE`],
    /// or a piece cut off a character boundary, which no match of
    /// whole text in whole text gives.
    Other,
}

/// `s.replace(old, new)` for a non-empty `old`, built in one buffer of
/// the result's size, its length in characters known from the parts'.
fn replaced(s: &PtStr, old: &PtStr, new: &PtStr) -> Replaced {
    let (hay, needle, to) = (s.bytes(), old.bytes(), new.bytes());
    if needle.is_empty() {
        return Replaced::Other;
    }
    // The scan below compares up to the whole of `old` at each place.
    if needle.len() > text::SHORT_NEEDLE {
        return Replaced::Other;
    }
    let inline = |bytes: [u8; INLINE], len: usize, found: usize| {
        Replaced::Made(PtStr {
            rc: crate::sync::Count::new(),
            chars: s.chars - found * old.chars + found * new.chars,
            // At most `INLINE` bytes, so the length fits a byte.
            text: Text::Inline {
                len: len as u8,
                bytes,
            },
        })
    };
    if hay.len() <= INLINE && to.len() <= needle.len() {
        // A short text that gets no longer: built where it will sit, in
        // the one pass that finds the matches.
        let mut bytes = [0; INLINE];
        let (len, found) = splice(hay, needle, to, &mut bytes);
        return match found {
            0 => Replaced::Unchanged,
            _ => inline(bytes, len, found),
        };
    }
    // The first matches are remembered, so that the text is searched
    // once where it has no more of them than that.
    let mut hits = [0; HITS];
    let mut found = 0;
    let mut at = 0;
    while let Some(hit) = text::find_from(hay, needle, at) {
        if let Some(slot) = hits.get_mut(found) {
            *slot = hit;
        }
        found += 1;
        at = hit + needle.len();
    }
    if found == 0 {
        return Replaced::Unchanged;
    }
    let len = hay.len() - found * needle.len() + found * to.len();
    let chars = s.chars - found * old.chars + found * new.chars;
    if len <= INLINE {
        // Short enough to sit in the string itself: built there.
        let mut bytes = [0; INLINE];
        splice(hay, needle, to, &mut bytes[..len]);
        return inline(bytes, len, found);
    }
    // Built of whole pieces of the texts, cut where whole matches start
    // and end: each piece is text, so the result is, with no pass to
    // check it and no buffer zeroed first.
    let (whole, with) = (s.text(), new.text());
    let mut out = spare(len);
    let mut kept = 0;
    for k in 0..found {
        let hit = match hits.get(k) {
            Some(hit) => Some(*hit),
            None => text::find_from(hay, needle, kept),
        };
        let Some(part) = hit.and_then(|hit| whole.get(kept..hit)) else {
            return Replaced::Other;
        };
        out.push_str(part);
        out.push_str(with);
        kept += part.len() + needle.len();
    }
    let Some(rest) = whole.get(kept..) else {
        return Replaced::Other;
    };
    out.push_str(rest);
    Replaced::Made(PtStr {
        rc: crate::sync::Count::new(),
        chars,
        text: Text::owned(out),
    })
}

/// The matches [`replaced`] remembers from the pass that counts them.
const HITS: usize = 8;

/// Writes `hay` with every `needle` replaced by `to` into `out`, which
/// has room for that text: how long it is, and how many were replaced.
fn splice(hay: &[u8], needle: &[u8], to: &[u8], out: &mut [u8]) -> (usize, usize) {
    let mut put = |part: &[u8], at: usize| {
        if let Some(room) = out.get_mut(at..at + part.len()) {
            room.copy_from_slice(part);
        }
        at + part.len()
    };
    let (mut kept, mut at, mut found) = (0, 0, 0);
    while let Some(hit) = text::find_from(hay, needle, kept) {
        at = put(&hay[kept..hit], at);
        at = put(to, at);
        kept = hit + needle.len();
        found += 1;
    }
    (put(&hay[kept..], at), found)
}

/// `s.startswith(affix)` (`end` 0) or `s.endswith(affix)`: 1 or 0.
///
/// # Safety
///
/// `s` and `affix` are live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_affix(s: *const PtStr, affix: *const PtStr, end: u8) -> u8 {
    // SAFETY: guaranteed by the caller.
    let (s, affix) = unsafe { (borrow(s).bytes(), borrow(affix).bytes()) };
    // Whole UTF-8 texts: one begins or ends with the other's code points
    // exactly when it does with its bytes.
    let found = if end == 0 {
        s.starts_with(affix)
    } else {
        s.ends_with(affix)
    };
    u8::from(found)
}

/// `s.find(sub)` (`right` 0) or `s.rfind(sub)`: the code-point index,
/// or -1. With `raise` set, `index` or `rindex`: a missing `sub` raises
/// `ValueError` at the site instead (D50).
///
/// # Safety
///
/// `s` and `sub` are live strings, and the site's words as
/// [`crate::os::site`] takes them.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // The site's four words, as `pt_str_split` takes them.
pub unsafe extern "C" fn pt_str_find(
    s: *const PtStr,
    sub: *const PtStr,
    right: u8,
    raise: u8,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> i64 {
    // SAFETY: guaranteed by the caller.
    let (s, sub) = unsafe { (borrow(s), borrow(sub)) };
    // In ASCII text a byte offset is the character's: found by bytes.
    let found = match right == 0 && s.is_ascii() && short_needle(sub) {
        true => text::find_from(s.bytes(), sub.bytes(), 0),
        false => text::find(s.text(), sub.text(), right != 0),
    };
    if let Some(at) = found {
        return as_int(at);
    }
    if raise != 0 {
        // SAFETY: guaranteed by the caller.
        let site = unsafe { crate::os::site(head, head_len, tail, tail_len) };
        site.raise_text(crate::exc::VALUE_ERROR, text::NOT_FOUND.to_string());
    }
    -1
}

/// `s.count(sub)`.
///
/// # Safety
///
/// `s` and `sub` are live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_count(s: *const PtStr, sub: *const PtStr) -> i64 {
    // SAFETY: guaranteed by the caller.
    let (s, sub) = unsafe { (borrow(s), borrow(sub)) };
    if short_needle(sub) {
        return as_int(text::count_short(s.bytes(), sub.bytes()));
    }
    as_int(text::count(s.text(), sub.text()))
}

/// A code-point index or count as an `int`: a `str` holds fewer than
/// `i64::MAX` code points, so it always fits.
fn as_int(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// `s.upper()` (`upper` 1) or `s.lower()`: a new string.
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_case(s: *const PtStr, upper: u8) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s) };
    let upper = upper != 0;
    let cased = |bytes: &mut [u8]| {
        bytes.copy_from_slice(s.bytes());
        match upper {
            true => bytes.make_ascii_uppercase(),
            false => bytes.make_ascii_lowercase(),
        }
    };
    if let Some(made) = s
        .is_ascii()
        .then(|| short_with(s.chars, s.text.len(), cased))
        .flatten()
    {
        return made;
    }
    if let Some(cased) = s.ascii_case(upper) {
        return into_ptr(cased);
    }
    into_ptr(PtStr::new(text::case(s.text(), upper).into()))
}

/// `ord(s)`: the code point of a one-character `s`, or, for any other
/// length `n`, `-(n + 1)`, for which generated code stops the program
/// with CPython's `TypeError` message (D56).
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_ord(s: *const PtStr) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s).text() };
    match text::ord(s) {
        Ok(code) => i64::from(code),
        Err(n) => -as_int(n) - 1,
    }
}

/// `chr(n)`: a new one-character string; out of range or a surrogate
/// raises `ValueError` at the site, giving null (D56).
///
/// # Safety
///
/// The site's words, as [`crate::os::site`] takes them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_chr(
    n: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtStr {
    match text::chr(n) {
        Ok(c) => into_ptr(PtStr::new(c.to_string().into())),
        Err(msg) => {
            // SAFETY: guaranteed by the caller.
            let site = unsafe { crate::os::site(head, head_len, tail, tail_len) };
            site.raise_text(crate::exc::VALUE_ERROR, msg.to_string());
            std::ptr::null_mut()
        }
    }
}

/// One piece of `s.partition(sep)` (`right` 0) or `s.rpartition(sep)`:
/// the text before, `sep`, or the text after (`piece` 0, 1 or 2), a new
/// string; null with `ValueError: empty separator` pending. Generated
/// code takes the three pieces with three calls.
///
/// # Safety
///
/// `s` and `sep` are live strings, and the site's words as
/// [`crate::os::site`] takes them.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // The site's four words, as `pt_str_find` takes them.
pub unsafe extern "C" fn pt_str_part(
    s: *const PtStr,
    sep: *const PtStr,
    piece: u8,
    right: u8,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (whole, by) = unsafe { (borrow(s), borrow(sep)) };
    if right == 0 && whole.is_ascii() && short_needle(by) {
        if let Some(made) = ascii_part(whole, by.bytes(), piece) {
            return made;
        }
    }
    let (s, sep) = (whole.text(), by.text());
    let Some(parts) = text::partition(s, sep, right != 0) else {
        // SAFETY: guaranteed by the caller.
        let site = unsafe { crate::os::site(head, head_len, tail, tail_len) };
        site.raise_text(crate::exc::VALUE_ERROR, text::EMPTY_SEPARATOR.to_string());
        return std::ptr::null_mut();
    };
    let part = parts.get(usize::from(piece)).copied().unwrap_or_default();
    copied_ptr(part)
}

/// Piece `piece` of ASCII `whole` split at its first `sep`, a short
/// needle, when the piece is short enough to sit inline; `None` leaves
/// it to the general reading. Found by bytes and copied as bytes: the
/// three pieces are asked for one at a time, and each asking otherwise
/// checks both strings whole and counts the piece's characters. A `sep`
/// that is found in ASCII text is ASCII, so every piece is.
fn ascii_part(whole: &PtStr, sep: &[u8], piece: u8) -> Option<*mut PtStr> {
    let bytes = whole.bytes();
    let part = match (text::find_from(bytes, sep, 0), piece) {
        (Some(at), 0) => bytes.get(..at)?,
        (Some(_), 1) => sep,
        (Some(at), 2) => bytes.get(at + sep.len()..)?,
        (None, 0) => bytes,
        (None | Some(_), _) => &[],
    };
    short(part.len(), part.len(), &[part])
}

/// `s.isalpha()` (`kind` 0) or `s.isdigit()` (`kind` 1): 1 or 0.
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_is(s: *const PtStr, kind: u8) -> u8 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s) };
    if s.is_ascii() {
        // ASCII text is letters or digits byte by byte, with no `str`
        // made of it (a short string's is checked whole each time).
        let bytes = s.bytes();
        let all = match kind {
            0 => bytes.iter().all(u8::is_ascii_alphabetic),
            _ => bytes.iter().all(u8::is_ascii_digit),
        };
        return u8::from(!bytes.is_empty() && all);
    }
    let s = s.text();
    u8::from(if kind == 0 {
        text::is_alpha(s)
    } else {
        text::is_digit(s)
    })
}

/// `s.ljust(width, fill)` (`align` 0), `s.rjust` (1) or `s.center` (2):
/// a new string. A null `fill` is a space; one that is not a single code
/// point, or a field past [`text::MAX_FILL`], ends the program as the
/// fault CPython's `TypeError` or `MemoryError` is.
///
/// # Safety
///
/// `s` is a live string and `fill` null or one, and the site's words as
/// [`crate::os::site`] takes them.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // The site's four words, as `pt_str_find` takes them.
pub unsafe extern "C" fn pt_str_pad(
    s: *const PtStr,
    width: i64,
    fill: *const PtStr,
    align: u8,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (whole, fill, site) = unsafe {
        (
            borrow(s),
            text_or_none(fill),
            crate::os::site(head, head_len, tail, tail_len),
        )
    };
    let s = whole.text();
    let Some(fill) = fill.map_or(Some(' '), single) else {
        site.fail(text::FILL_MESSAGE)
    };
    let align = match align {
        0 => text::Align::Left,
        1 => text::Align::Right,
        _ => text::Align::Center,
    };
    if let Some(short) = padded_inline(whole, width, fill, align) {
        return into_ptr(short);
    }
    let Some(padded) = text::pad(s, width, fill, align) else {
        site.fail(text::MEMORY_MESSAGE)
    };
    into_ptr(PtStr::new(padded.into()))
}

/// `s` padded to `width` with `fill`, when `fill` is ASCII and the
/// result is short enough to sit inline: written straight into the new
/// string, where [`text::pad`] fills a buffer that is then copied and
/// freed. `None` for every other case, [`text::pad`]'s to do.
fn padded_inline(s: &PtStr, width: i64, fill: char, align: text::Align) -> Option<PtStr> {
    let (left, right) = text::margins(s.chars, width, align)?;
    let bytes = s.bytes();
    let fits = bytes.len().saturating_add(left).saturating_add(right) <= INLINE;
    if !fits || !fill.is_ascii() {
        return None;
    }
    let fills = [fill as u8; INLINE];
    Some(PtStr {
        rc: crate::sync::Count::new(),
        chars: s.chars + left + right,
        text: Text::inline([&fills[..left], bytes, &fills[..right]].into_iter()),
    })
}

/// `s.zfill(width)` when the result is short enough to sit inline, as
/// [`padded_inline`]: the zeros go after a leading sign.
fn zfilled_inline(s: &PtStr, width: i64) -> Option<PtStr> {
    let (_, zeros) = text::margins(s.chars, width, text::Align::Left)?;
    let bytes = s.bytes();
    if bytes.len().saturating_add(zeros) > INLINE {
        return None;
    }
    let signed = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let (sign, rest) = bytes.split_at(signed);
    let fills = [b'0'; INLINE];
    Some(PtStr {
        rc: crate::sync::Count::new(),
        chars: s.chars + zeros,
        text: Text::inline([sign, &fills[..zeros], rest].into_iter()),
    })
}

/// The one code point of `s`, if it is exactly one.
fn single(s: &str) -> Option<char> {
    let mut chars = s.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// `s.zfill(width)`: a new string.
///
/// # Safety
///
/// `s` is a live string, and the site's words as [`crate::os::site`]
/// takes them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_zfill(
    s: *const PtStr,
    width: i64,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (whole, site) = unsafe { (borrow(s), crate::os::site(head, head_len, tail, tail_len)) };
    if let Some(short) = zfilled_inline(whole, width) {
        return into_ptr(short);
    }
    let Some(padded) = text::zfill(whole.text(), width) else {
        site.fail(text::MEMORY_MESSAGE)
    };
    into_ptr(PtStr::new(padded.into()))
}

/// `sep.join(xs)` of a `list[str]`: a new string.
///
/// # Safety
///
/// `sep` is a live string and `xs` a live list of live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_join(
    sep: *const PtStr,
    xs: *const crate::seq::PtSeq,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (sep, xs) = unsafe { (borrow(sep), &*xs) };
    let items = xs.items.borrow();
    // SAFETY: each item of a `list[str]` is a live string.
    let parts = || items.iter().map(|&p| unsafe { borrow(p as *const PtStr) });
    let (mut len, mut chars, mut count) = (0_usize, 0_usize, 0_usize);
    for part in parts() {
        len = len.saturating_add(part.text.len());
        chars += part.chars;
        count += 1;
    }
    let seps = count.saturating_sub(1);
    let len = len.saturating_add(seps.saturating_mul(sep.text.len()));
    let filled = |bytes: &mut [u8]| {
        let mut rest = bytes;
        for (k, part) in parts().enumerate() {
            let before: &[u8] = if k > 0 { sep.bytes() } else { &[] };
            for piece in [before, part.bytes()] {
                // The pieces are `len` bytes together.
                let Some((room, after)) = rest.split_at_mut_checked(piece.len()) else {
                    return;
                };
                room.copy_from_slice(piece);
                rest = after;
            }
        }
    };
    short_with(chars + seps * sep.chars, len, filled)
        .unwrap_or_else(|| into_ptr(join(sep, parts(), parts())))
}

/// `parts` with `sep` between them: `all` and `again` both give the
/// parts, once to measure and once to copy. The result is built once, at
/// its own size, inline when short; its length in characters is the
/// sum of the parts' and the separators'.
fn join<'a, I>(sep: &PtStr, all: I, again: I) -> PtStr
where
    I: Iterator<Item = &'a PtStr>,
{
    let (mut count, mut len, mut chars) = (0_usize, 0_usize, 0_usize);
    for part in all {
        count += 1;
        len += part.text.len();
        chars += part.chars;
    }
    let seps = count.saturating_sub(1);
    let (len, chars) = (len + seps * sep.text.len(), chars + seps * sep.chars);
    // Each part after the first follows a separator.
    let pieces = again.enumerate().flat_map(|(k, part)| {
        let before: &Text = if k > 0 { &sep.text } else { &EMPTY };
        [before, &part.text]
    });
    let text = match len > INLINE {
        true => {
            // Copied as bytes and checked once, whole: a short part's
            // bytes would each be checked on their way to being a `str`.
            let mut bytes = spare(len).into_bytes();
            pieces.for_each(|piece| bytes.extend_from_slice(piece.as_bytes()));
            match String::from_utf8(bytes) {
                Ok(text) => Text::Heap(text.into_boxed_str()),
                Err(_) => unreachable!("whole texts joined are a whole text"),
            }
        }
        false => Text::inline(pieces.map(Text::as_bytes)),
    };
    PtStr {
        rc: crate::sync::Count::new(),
        chars,
        text,
    }
}

/// No text: what comes before the first part of a [`join`].
const EMPTY: Text = Text::Literal("");

/// `str(n)` for an int.
#[unsafe(no_mangle)]
pub extern "C" fn pt_str_from_int(n: i64) -> *mut PtStr {
    let mut buffer = [b'0'; 20];
    let text = decimal_into(n, &mut buffer);
    // Only decimal_into() supplies this text: digits and a sign, so its
    // chars are its bytes, and its twenty bytes at most sit inline.
    short(text.len(), text.len(), &[text.as_bytes()]).unwrap_or_else(|| {
        into_ptr(PtStr {
            rc: crate::sync::Count::new(),
            chars: text.len(),
            text: Text::join(&[text], text.len()),
        })
    })
}

/// `n` in decimal, allocated once at its exact length, so boxing it does
/// not reallocate. `to_string` then `into` would shrink by `realloc`, which in glibc takes its arena's
/// lock where `malloc` and `free` mostly do not; tasks building strings
/// at once wait on it (M6c step 4c, `docs/benchmarks.md`).
#[cfg(test)]
fn decimal(n: i64) -> String {
    let mut buffer = [b'0'; 20];
    decimal_into(n, &mut buffer).to_owned()
}

/// `n` in decimal, written at the end of `buffer`: twenty bytes cover the
/// sign and all nineteen digits of `i64::MIN`.
fn decimal_into(n: i64, buffer: &mut [u8; 20]) -> &str {
    let mut start = buffer.len();
    let mut magnitude = n.unsigned_abs();
    loop {
        start -= 1;
        buffer[start] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 {
            break;
        }
    }
    if n < 0 {
        start -= 1;
        buffer[start] = b'-';
    }
    // All written bytes are ASCII. Keep the proof local, without unchecked UTF-8.
    match std::str::from_utf8(&buffer[start..]) {
        Ok(text) => text,
        Err(_) => unreachable!("decimal digits and sign are ASCII"),
    }
}

/// `str(b)` for a bool: any nonzero byte is true.
#[unsafe(no_mangle)]
pub extern "C" fn pt_str_from_bool(b: u8) -> *mut PtStr {
    let text = if b != 0 { "True" } else { "False" };
    copied_ptr(text)
}

/// `str(None)`.
#[unsafe(no_mangle)]
pub extern "C" fn pt_str_none() -> *mut PtStr {
    copied_ptr("None")
}

/// `repr(s)`, a new string.
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_repr(s: *const PtStr) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s) };
    into_ptr(PtStr::new(repr(s.text()).into()))
}

/// A formatted value as a new string. The spec was checked at compile
/// time for the value's type, so a refusal is a bug in generated code.
///
/// `write` appends the text to this thread's one formatting buffer, which
/// is kept from value to value: the text is copied out of it into the
/// new string, so no buffer is made and freed for each value.
fn formatted(write: impl FnOnce(&mut String) -> Result<(), String>) -> *mut PtStr {
    thread_local! {
        static BUFFER: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }
    /// A buffer that one long value grew past this is not kept.
    const KEPT: usize = 1024;
    let made = BUFFER.with(|buffer| {
        let mut buffer = buffer.borrow_mut();
        buffer.clear();
        let made = write(&mut buffer).map(|()| copied_ptr(&buffer));
        if buffer.capacity() > KEPT {
            *buffer = String::new();
        }
        made
    });
    match made {
        Ok(text) => text,
        Err(why) => crate::internal(&format!("a format spec checked at compile time: {why}")),
    }
}

/// `format(n, spec)` of an `int` (D219): a new string.
///
/// # Safety
///
/// `spec` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_fmt_int(n: i64, spec: *const PtStr) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let spec = unsafe { borrow(spec) };
    formatted(|out| crate::fmt::format_int_into(n, spec.text(), out))
}

/// `format(x, spec)` of a `float` (D219): a new string.
///
/// # Safety
///
/// `spec` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_fmt_float(x: f64, spec: *const PtStr) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let spec = unsafe { borrow(spec) };
    formatted(|out| crate::fmt::format_float_into(x, spec.text(), out))
}

/// `format(s, spec)` of a `str` (D219): a new string.
///
/// # Safety
///
/// `s` and `spec` are live strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_fmt_str(s: *const PtStr, spec: *const PtStr) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (s, spec) = unsafe { (borrow(s), borrow(spec)) };
    formatted(|out| crate::fmt::format_str_into(s.text(), spec.text(), out))
}

/// Writes `s` to stdout.
///
/// # Safety
///
/// `s` is a live string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_write_str(s: *const PtStr) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { borrow(s) };
    // The bytes as they are: asking a short string for its `str`
    // checks it whole, which printing has no use for.
    crate::write(s.bytes());
}

/// Fresh string slice by Unicode code points, without normalization.
///
/// # Safety
/// `s` is a live string; `step` is nonzero (checked at the source site).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_slice(
    s: *const PtStr,
    start: i64,
    stop: i64,
    step: i64,
    present: i64,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller, following pt_str_index.
    let s = unsafe { borrow(s) };
    let bounds = (
        (present & 1 != 0).then_some(start),
        (present & 2 != 0).then_some(stop),
    );
    if step == 1 && s.is_ascii() {
        // A short run of ASCII text: its bytes, into a kept object.
        let bytes = s.bytes();
        let (low, high) = run_bounds(bytes.len(), bounds.0, bounds.1);
        if let Some(made) = short(high - low, high - low, &[&bytes[low..high]]) {
            return made;
        }
    }
    if let Some(made) = ascii_slice(s, bounds, step) {
        return into_ptr(made);
    }
    let chars: Vec<_> = s.text().chars().collect();
    let text: String = crate::slice::indices(
        chars.len(),
        (present & 1 != 0).then_some(start),
        (present & 2 != 0).then_some(stop),
        step,
    )
    .into_iter()
    .flatten()
    .map(|k| chars[k])
    .collect();
    into_ptr(PtStr::new(text.into_boxed_str()))
}

/// A slice of `s` when it is ASCII, whose characters are its bytes: a
/// step of one copies one run of them, any other gathers them, and no
/// list of characters is built first. `None` for any other text.
fn ascii_slice(s: &PtStr, (start, stop): (Option<i64>, Option<i64>), step: i64) -> Option<PtStr> {
    if !s.is_ascii() {
        return None;
    }
    if step == 1 {
        return Some(ascii_run(s, start, stop));
    }
    let (text, bytes) = (s.text(), s.bytes());
    let all = crate::slice::indices(bytes.len(), start, stop, step)
        .into_iter()
        .flatten();
    let run = match (step, all.clone().next()) {
        (1, Some(first)) => text.get(first..first + all.clone().count()),
        _ => None,
    };
    Some(match run {
        Some(run) => PtStr::copied(run),
        None => {
            let picked: String = all.map(|k| char::from(bytes[k])).collect();
            PtStr::new(picked.into_boxed_str())
        }
    })
}

/// `s[start:stop]` of an ASCII `s`: one run of its bytes, found by the
/// two bounds alone and copied once, its length in characters being its
/// length in bytes.
fn ascii_run(s: &PtStr, start: Option<i64>, stop: Option<i64>) -> PtStr {
    let bytes = s.bytes();
    let (low, high) = run_bounds(bytes.len(), start, stop);
    let text = match high - low > INLINE {
        true => Text::join(&[&s.text()[low..high]], high - low),
        false => Text::inline([&bytes[low..high]].into_iter()),
    };
    PtStr {
        rc: crate::sync::Count::new(),
        chars: high - low,
        text,
    }
}

/// Where a slice of step one starts and ends in a text of `len`
/// characters: `low <= high <= len`.
fn run_bounds(len: usize, start: Option<i64>, stop: Option<i64>) -> (usize, usize) {
    let n = i64::try_from(len).unwrap_or(i64::MAX);
    // A negative bound counts from the end; each is kept within the text.
    let bound = |v: i64| match v < 0 {
        true => v.saturating_add(n).max(0),
        false => v.min(n),
    };
    let low = start.map_or(0, bound) as usize;
    let high = (stop.map_or(n, bound) as usize).max(low);
    (low, high)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_int_in_a_chain_is_written_as_str_shows_it() {
        let ints = [
            0,
            7,
            -7,
            10,
            -10,
            99,
            100,
            12345,
            i64::MAX,
            i64::MIN,
            i64::MIN + 1,
        ];
        for n in ints {
            for (head, tail) in [("", ""), ("a", "b"), ("0123456789012345", "é")] {
                let (first, last) = (into_ptr(s(head)), into_ptr(s(tail)));
                let parts = [first as u64, n as u64, last as u64, n as u64];
                // SAFETY: four slots, the second and fourth ints.
                let made = unsafe { pt_str_chain(parts.as_ptr(), 4, 0b1010) };
                let want = format!("{head}{n}{tail}{n}");
                // SAFETY: a live string, freed below with its parts.
                let got = unsafe { borrow(made) };
                assert_eq!(
                    (got.text(), got.chars),
                    (want.as_str(), want.chars().count())
                );
                unsafe {
                    pt_str_dec(made);
                    pt_str_dec(first);
                    pt_str_dec(last);
                }
            }
        }
    }

    #[test]
    fn a_chain_of_strings_is_their_concats() {
        let long = "0123456789".repeat(3);
        let sets: [&[&str]; 6] = [
            &["a", "", "b"],
            &["", "", ""],
            &["é", "中", "🙂", "x"],
            &["0123456789", "0123456789", "01"],
            &["0123456789", "0123456789", "012"],
            &[&long, "é", &long, "", &long],
        ];
        for texts in sets {
            for kept in [0, 1] {
                // With and without a freed object to write a short one into.
                let spare: Vec<*mut PtStr> = (0..kept).map(|_| into_ptr(s("x"))).collect();
                // SAFETY: each is this test's own live string.
                spare.iter().for_each(|k| unsafe { pt_str_dec(*k) });
                let parts: Vec<*mut PtStr> = texts.iter().map(|t| into_ptr(s(t))).collect();
                let read: Vec<u64> = parts.iter().map(|p| *p as u64).collect();
                // SAFETY: `read` holds that many live strings.
                let made = unsafe { pt_str_chain(read.as_ptr(), read.len(), 0) };
                let want = texts.concat();
                // SAFETY: a live string, freed below with its parts.
                let got = unsafe { borrow(made) };
                assert_eq!(
                    (got.text(), got.chars),
                    (want.as_str(), want.chars().count())
                );
                unsafe {
                    pt_str_dec(made);
                    parts.iter().for_each(|p| pt_str_dec(*p));
                }
            }
        }
    }

    #[test]
    fn a_repeat_into_a_kept_object_is_the_repeat_made_aside() {
        for text in ["", "a", "ab", "é", "abcdefghijk"] {
            let piece = s(text);
            for n in [-1, 0, 1, 2, 3, 11, 22, 23, 40] {
                // Kept objects for the short results to be written into.
                let kept: Vec<*mut PtStr> = (0..2).map(|_| into_ptr(s("x"))).collect();
                // SAFETY: each is this test's own live string.
                kept.iter().for_each(|k| unsafe { pt_str_dec(*k) });
                // SAFETY: `piece` is a live string, and so is the result.
                let made = unsafe { pt_str_repeat(&piece, n) };
                let want = text.repeat(usize::try_from(n).unwrap_or(0));
                let got = unsafe { borrow(made) };
                assert_eq!(
                    (got.text(), got.chars),
                    (want.as_str(), want.chars().count())
                );
                assert_eq!(got.is_ascii(), want.is_ascii());
                // SAFETY: the last reference to it.
                unsafe { pt_str_dec(made) };
            }
        }
    }

    #[test]
    fn a_counted_copy_is_the_copy_that_counts_for_itself() {
        // Short and long, empty, and not ASCII when the count is given.
        let long = "x,".repeat(INLINE);
        for (text, chars) in [
            ("", 0),
            ("alpha", 5),
            (long.as_str(), 2 * INLINE),
            ("é€", 2),
        ] {
            let (counted, copied) = (counted_ptr(text, chars), copied_ptr(text));
            // SAFETY: both were just made and are freed here.
            unsafe {
                assert_eq!(borrow(counted).text(), borrow(copied).text());
                assert_eq!(borrow(counted).chars, borrow(copied).chars);
                assert_eq!(borrow(counted).is_ascii(), text.is_ascii());
                pt_str_dec(counted);
                pt_str_dec(copied);
            }
        }
    }

    fn s(text: &str) -> PtStr {
        PtStr::new(text.into())
    }

    fn text(p: Option<PtStr>) -> Option<String> {
        p.map(|p| p.text().to_string())
    }

    #[test]
    fn text_sits_inline_up_to_the_bound_and_on_the_heap_past_it() {
        for len in [0, 1, INLINE - 1, INLINE, INLINE + 1, 3 * INLINE] {
            let want = "x".repeat(len);
            let made = s(&want);
            assert_eq!(made.text(), want);
            assert_eq!(made.chars, len);
            assert_eq!(
                matches!(made.text, Text::Inline { .. }),
                len <= INLINE,
                "{len}"
            );
            assert_eq!(PtStr::copied(&want).text(), want);
        }
    }

    #[test]
    fn concat_crosses_the_inline_bound_with_whole_code_points() {
        // Ten two-byte chars, then two more: 20 bytes inline, 24 on the heap.
        let (ten, two) = (s(&"é".repeat(10)), s("éé"));
        let short = concat(&ten, &s("é"));
        assert!(matches!(short.text, Text::Inline { len: 22, .. }));
        assert_eq!((short.text(), short.chars), ("é".repeat(11).as_str(), 11));
        let long = concat(&ten, &two);
        assert!(matches!(long.text, Text::Heap(_)));
        assert_eq!((long.text(), long.chars), ("é".repeat(12).as_str(), 12));
        let three = concat3(&two, &ten, &two);
        assert_eq!((three.text(), three.chars), ("é".repeat(14).as_str(), 14));
        assert_eq!(repeat(&two, 5).unwrap().text(), "é".repeat(10));
        assert_eq!(repeat(&two, 6).unwrap().text(), "é".repeat(12));
    }

    #[test]
    fn a_freed_string_is_reused_without_its_old_text() {
        let long = "y".repeat(4 * INLINE);
        let first = into_ptr(s(&long));
        // SAFETY: `first` is ours; after the dec only the pool holds it.
        unsafe { pt_str_dec(first) };
        let second = into_ptr(s("z"));
        assert_eq!(second, first, "the pooled object is reused");
        // SAFETY: `second` is a live string of ours.
        unsafe {
            assert_eq!((borrow(second).text(), borrow(second).chars), ("z", 1));
            assert_eq!(borrow(second).rc.get(), 1);
            pt_str_dec(second);
        }
    }

    #[test]
    fn a_freed_texts_buffer_is_the_next_text_of_its_size() {
        // On a thread of its own, so the kept buffers are this test's.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let at = |s: *mut PtStr| unsafe { borrow(s) }.text().as_ptr();
                let text = "forty bytes of text, kept when it frees.";
                let first = copied_ptr(text);
                let buffer = at(first);
                // SAFETY: each string here is ours, freed once.
                unsafe { pt_str_dec(first) };
                // Another size takes a buffer of its own; the same size,
                // made any way, takes the kept one, with the new text only.
                let other = copied_ptr("a text of some other size, also on the heap");
                assert_ne!(at(other), buffer);
                let (a, b) = (
                    copied_ptr("FORTY BYTES OF TEXT, "),
                    copied_ptr("JOINED OUT OF 2, é"),
                );
                let joined = unsafe { pt_str_concat(a, b) };
                assert_eq!(at(joined), buffer);
                let got = unsafe { borrow(joined) };
                assert_eq!(got.text(), "FORTY BYTES OF TEXT, JOINED OUT OF 2, é");
                assert_eq!((got.text().len(), got.chars), (text.len(), 39));
                [other, a, b, joined]
                    .into_iter()
                    .for_each(|s| unsafe { pt_str_dec(s) });
                // A kept buffer is empty, of its text's size, and no more
                // are kept of one size than `SPARE_EACH`.
                let many: Vec<_> = (0..SPARE_EACH + 5).map(|_| copied_ptr(text)).collect();
                many.into_iter().for_each(|s| unsafe { pt_str_dec(s) });
                SPARE.with(|kept| {
                    let kept = kept.borrow();
                    assert_eq!(kept[text.len()].len(), SPARE_EACH);
                    let all = kept.iter().enumerate();
                    all.for_each(|(len, of)| {
                        assert!(of.iter().all(|b| b.is_empty() && b.capacity() == len));
                    });
                });
                // A long text's buffer is not kept, nor asked for.
                let long = "x".repeat(SPARE_LEN + 1);
                unsafe { pt_str_dec(copied_ptr(&long)) };
                SPARE.with(|kept| assert!(kept.borrow().len() <= SPARE_LEN + 1));
                assert_eq!(spare(SPARE_LEN + 1).capacity(), SPARE_LEN + 1);
                // The longest kept size is kept.
                let edge = "y".repeat(SPARE_LEN);
                let first = copied_ptr(&edge);
                let buffer = at(first);
                unsafe { pt_str_dec(first) };
                let again = copied_ptr(&edge);
                assert_eq!(at(again), buffer);
                unsafe { pt_str_dec(again) };
            });
        });
    }

    #[test]
    fn a_short_string_is_written_into_a_kept_object() {
        // Each on a thread of its own, so the pool is this test's alone.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let first = copied_ptr("a longer text, kept");
                // SAFETY: `first` is ours; after the dec the pool holds it.
                unsafe { pt_str_dec(first) };
                // The kept object comes back with the new text and none
                // of the old, whatever it held before.
                for (text, chars) in [("héllo", 5), ("", 0), ("z", 1)] {
                    let made = copied_ptr(text);
                    assert_eq!(made, first, "the kept object, for {text:?}");
                    // SAFETY: `made` is a live string of ours.
                    unsafe {
                        let got = borrow(made);
                        assert_eq!((got.text(), got.chars, got.rc.get()), (text, chars, 1));
                        pt_str_dec(made);
                    }
                }
            });
        });
    }

    #[test]
    fn a_short_string_fills_the_object_and_no_more() {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let (fits, over) = ("x".repeat(INLINE), "x".repeat(INLINE + 1));
                let kept = copied_ptr("seed");
                // SAFETY: ours; the pool holds it after the dec.
                unsafe { pt_str_dec(kept) };
                // One byte too many leaves the kept object where it is.
                let free = free_here();
                assert!(short(INLINE + 1, INLINE + 1, &[over.as_bytes()]).is_none());
                assert_eq!(free_here(), free);
                let full = copied_ptr(&fits);
                assert_eq!(full, kept);
                // SAFETY: live strings of ours, each freed once.
                unsafe {
                    assert_eq!(borrow(full).text(), fits);
                    let (a, b) = (copied_ptr("ab"), copied_ptr("çd"));
                    pt_str_dec(full);
                    // Two and three parts, short and past the object.
                    let two = pt_str_concat(a, b);
                    assert_eq!((borrow(two).text(), borrow(two).chars), ("abçd", 4));
                    let three = pt_str_concat3(a, two, b);
                    assert_eq!((borrow(three).text(), borrow(three).chars), ("ababçdçd", 8));
                    let long = copied_ptr(&over);
                    let joined = pt_str_concat(long, b);
                    assert_eq!(borrow(joined).text(), format!("{over}çd"));
                    assert_eq!(borrow(joined).chars, INLINE + 3);
                    let number = pt_str_from_int(-1234567890123456789);
                    assert_eq!(borrow(number).text(), "-1234567890123456789");
                    for p in [a, b, two, three, long, joined, number] {
                        pt_str_dec(p);
                    }
                }
            });
        });
    }

    #[test]
    fn case_slice_and_join_write_short_results_into_kept_objects() {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // SAFETY: every pointer is a live string or list of ours,
                // each freed once.
                unsafe {
                    let (word, sep) = (copied_ptr("Mixed Case"), copied_ptr(", "));
                    let accented = copied_ptr("Çà");
                    // Seed the pool: each result below reuses a kept object.
                    for _ in 0..8 {
                        pt_str_dec(copied_ptr("stale text to overwrite"));
                    }
                    let kept = free_here();
                    let upper = pt_str_case(word, 1);
                    let lower = pt_str_case(word, 0);
                    let other = pt_str_case(accented, 0);
                    let run = pt_str_slice(word, 2, -2, 1, 3);
                    let none = pt_str_slice(word, 7, 3, 1, 3);
                    let list = crate::seq::new_seq(b"ls", vec![word as u64, accented as u64]);
                    let joined = pt_str_join(sep, list);
                    let texts = [upper, lower, other, run, none, joined].map(|p| borrow(p).text());
                    assert_eq!(
                        texts,
                        [
                            "MIXED CASE",
                            "mixed case",
                            "çà",
                            "xed Ca",
                            "",
                            "Mixed Case, Çà"
                        ]
                    );
                    assert_eq!(borrow(joined).chars, 14);
                    assert_eq!(borrow(run).chars, 6);
                    assert!(free_here() < kept, "kept objects were used");
                    for p in [upper, lower, other, run, none, joined, sep] {
                        pt_str_dec(p);
                    }
                    // The list owns `word` and `accented`.
                    crate::seq::pt_seq_dec(list);
                }
            });
        });
    }

    #[test]
    fn indexing_ascii_text_gives_each_bytes_shared_string() {
        // SAFETY: live strings of ours; a shared character is not counted.
        unsafe {
            let word = copied_ptr("index");
            for (i, want) in [(0, "i"), (4, "x"), (-1, "x"), (-5, "i"), (2, "d")] {
                let ch = pt_str_index(word, i);
                assert_eq!(borrow(ch).text(), want, "index[{i}]");
                assert_eq!(ch, pt_str_index(word, i), "one string a character");
            }
            for i in [5, -6, i64::MAX, i64::MIN] {
                assert!(pt_str_index(word, i).is_null(), "index[{i}]");
            }
            let accented = copied_ptr("añb");
            for (i, want) in [(0, "a"), (1, "ñ"), (-1, "b")] {
                let ch = pt_str_index(accented, i);
                assert_eq!(borrow(ch).text(), want);
                pt_str_dec(ch);
            }
            assert!(pt_str_index(accented, 3).is_null());
            pt_str_dec(word);
            pt_str_dec(accented);
        }
    }

    /// How many free string objects this thread holds.
    fn free_here() -> usize {
        POOL.with(|pool| pool.borrow().0.len())
    }

    #[test]
    fn string_objects_come_in_blocks_and_are_used_again() {
        let made = |n: usize| -> Vec<*mut PtStr> {
            (0..n).map(|i| copied_ptr(&format!("s{i}"))).collect()
        };
        let free = |made: Vec<*mut PtStr>| {
            for p in made {
                // SAFETY: each is a live string of ours, freed once.
                unsafe { pt_str_dec(p) };
            }
        };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // More than two blocks, each object its own.
                let first = made(2 * BLOCK + 3);
                let mut places: Vec<usize> = first.iter().map(|p| *p as usize).collect();
                places.sort_unstable();
                places.dedup();
                assert_eq!(places.len(), first.len());
                for (i, p) in first.iter().enumerate() {
                    // SAFETY: live until freed below.
                    assert_eq!(unsafe { borrow(*p) }.text(), format!("s{i}"));
                }
                let before = free_here();
                free(first);
                assert_eq!(free_here(), before + 2 * BLOCK + 3);
                // The same objects again, and no new block.
                let again = made(2 * BLOCK + 3);
                assert_eq!(free_here(), before);
                assert!(again
                    .iter()
                    .all(|p| places.binary_search(&(*p as usize)).is_ok()));
                // A long text is freed with its string; the object stays.
                let long = copied_ptr(&"x".repeat(4 * INLINE));
                // SAFETY: ours, freed once.
                unsafe { pt_str_dec(long) };
                assert_eq!(free_here(), before);
                free(again);
            });
        });
    }

    #[test]
    fn an_ending_thread_hands_its_free_objects_on() {
        // The objects a thread leaves stay reachable (`FREE`), which
        // Miri's leak check holds this test to; and a thread that began
        // after one ended takes a block's worth of them, not a new block.
        let ended = std::thread::spawn(|| {
            // SAFETY: ours, freed once.
            unsafe { pt_str_dec(copied_ptr("made and freed")) };
            free_here()
        });
        assert!(ended.join().unwrap_or(0) >= 1);
        let mut pool = Vec::new();
        refill(&mut pool);
        assert!((1..=BLOCK).contains(&pool.len()));
        // Back for any thread's use.
        drop(Pool(pool));
    }

    #[test]
    fn a_literal_is_one_shared_object_that_outlives_its_references() {
        static CELL: AtomicU64 = AtomicU64::new(0);
        const TEXT: &str = "literal é";
        // SAFETY: `CELL` is a zeroed static word used only here; `TEXT` is
        // static UTF-8.
        let (a, b) = unsafe {
            (
                pt_static_str(&CELL, TEXT.as_ptr(), TEXT.len()),
                pt_static_str(&CELL, TEXT.as_ptr(), TEXT.len()),
            )
        };
        assert_eq!(a, b);
        // SAFETY: the object is never freed, however its references go.
        unsafe {
            pt_str_inc(a);
            assert_eq!(borrow(a).rc.get(), 1, "references are not counted");
            for _ in 0..4 {
                pt_str_dec(a);
            }
            assert_eq!(borrow(a).rc.get(), 1);
            assert_eq!(borrow(a).text(), TEXT);
            assert_eq!(borrow(a).chars, 9);
            assert_eq!(borrow(a).text().as_ptr(), TEXT.as_ptr(), "not copied");
        }
    }

    #[test]
    fn case_changes_ascii_by_bytes_and_other_text_as_unicode_does() {
        let cased = |text: &str, upper: u8| {
            let source = into_ptr(s(text));
            // SAFETY: `source` and the result are live and ours.
            unsafe {
                let made = pt_str_case(source, upper);
                let out = (borrow(made).text().to_string(), borrow(made).chars);
                pt_str_dec(made);
                pt_str_dec(source);
                out
            }
        };
        assert_eq!(cased("aZ09 _é", 1), ("AZ09 _É".to_string(), 7));
        assert_eq!(cased("aZ09 _", 1), ("AZ09 _".to_string(), 6));
        assert_eq!(cased("aZ09 _", 0), ("az09 _".to_string(), 6));
        assert_eq!(cased("", 1), (String::new(), 0));
        assert_eq!(cased("ß", 1), ("SS".to_string(), 2));
        let edge = "a".repeat(INLINE);
        assert_eq!(cased(&edge, 1), ("A".repeat(INLINE), INLINE));
        let long = "b".repeat(INLINE + 1);
        assert_eq!(cased(&long, 1), ("B".repeat(INLINE + 1), INLINE + 1));
        // Long text: ASCII byte by byte, any other as Unicode has it.
        let mixed = "Word 7 and Some More Text_".repeat(2);
        assert_eq!(cased(&mixed, 0), (mixed.to_lowercase(), mixed.len()));
        assert_eq!(cased(&mixed, 1), (mixed.to_uppercase(), mixed.len()));
        let sharp = format!("{mixed}ß");
        assert_eq!(
            cased(&sharp, 1),
            (format!("{}SS", mixed.to_uppercase()), mixed.len() + 2)
        );
    }

    #[test]
    fn an_ascii_character_read_from_a_string_is_shared_and_uncounted() {
        let word = into_ptr(s("aéa\u{7f}"));
        // SAFETY: `word` is live; a wide character's string is released.
        unsafe {
            let (first, last) = (pt_str_index(word, 0), pt_str_index(word, 2));
            assert_eq!(first, last);
            assert_eq!(borrow(first).text(), "a");
            assert_eq!(borrow(first).chars, 1);
            assert!(borrow(first).is_literal());
            pt_str_dec(first);
            pt_str_dec(last);
            assert_eq!(borrow(first).text(), "a");
            assert_eq!(borrow(pt_str_index(word, 3)).text(), "\u{7f}");
            // Not ASCII: a string of its own, counted and freed.
            let wide = pt_str_index(word, 1);
            assert_eq!(borrow(wide).text(), "é");
            assert!(!borrow(wide).is_literal());
            assert_eq!(borrow(wide).rc.get(), 1);
            pt_str_dec(wide);
            assert!(pt_str_index(word, 4).is_null());
            pt_str_dec(word);
        }
        assert!(one_char(0x80).is_none());
        assert!(one_char(0).is_some());
    }

    #[test]
    fn short_padding_built_inline_is_what_the_general_path_builds() {
        let aligns = [text::Align::Left, text::Align::Right, text::Align::Center];
        for word in [
            "",
            "7",
            "-42",
            "+x",
            "héllo",
            "日本",
            "a long enough text here",
        ] {
            let whole = s(word);
            for width in [-1, 0, 1, 4, 5, 9, 22, 23, 40] {
                for (k, fill) in ['*', ' ', 'é'].into_iter().enumerate() {
                    let align = aligns[k];
                    let slow = text::pad(word, width, fill, align);
                    if let Some(fast) = padded_inline(&whole, width, fill, align) {
                        assert_eq!(Some(fast.text().to_string()), slow, "{word:?} {width}");
                        assert_eq!(fast.chars, fast.text().chars().count());
                        assert!(matches!(fast.text, Text::Inline { .. }));
                    }
                }
                if let Some(fast) = zfilled_inline(&whole, width) {
                    let slow = text::zfill(word, width);
                    assert_eq!(Some(fast.text().to_string()), slow, "{word:?} {width}");
                    assert_eq!(fast.chars, fast.text().chars().count());
                }
            }
        }
        // The short cases do take the inline path.
        assert!(padded_inline(&s("7"), 6, ' ', text::Align::Right).is_some());
        assert!(zfilled_inline(&s("-42"), 8).is_some());
        assert!(padded_inline(&s("7"), 23, ' ', text::Align::Right).is_none());
        assert!(padded_inline(&s("7"), 6, 'é', text::Align::Right).is_none());
    }

    #[test]
    fn one_formatted_value_leaves_nothing_in_the_next() {
        let text = |p: *mut PtStr| {
            // SAFETY: `formatted` returns a live string, freed here.
            let text = unsafe { borrow(p) }.text().to_string();
            unsafe { pt_str_dec(p) };
            text
        };
        let long = "x".repeat(5000);
        let wide = formatted(|out| crate::fmt::format_str_into(&long, ">5001", out));
        assert_eq!(text(wide), format!(" {long}"));
        let short = formatted(|out| crate::fmt::format_int_into(7, "03d", out));
        assert_eq!(text(short), "007");
    }

    /// A new string holding `text`, and after it `pt_str_append`'s result
    /// for it and `more`.
    fn appended(text: &str, more: &PtStr) -> (*mut PtStr, *mut PtStr) {
        let a = copied_ptr(text);
        // SAFETY: `a` is live and its one reference is given up.
        (a, unsafe { pt_str_append(a, more) })
    }

    #[test]
    fn an_append_to_a_string_held_once_grows_it_in_place() {
        // Room to grow costs a string nothing it does not use.
        assert_eq!(std::mem::size_of::<Text>(), INLINE + 2);
        let more = s("0123456789é");
        // Inline up to the bound, a buffer of its own past it, and room
        // to grow from the second append to a buffer on.
        let (first, mut at) = appended("abcdefghij", &more);
        assert_eq!(first, at);
        let mut want = String::from("abcdefghij0123456789é");
        for round in 0..40 {
            // SAFETY: `at` is live and held once.
            let made = unsafe { borrow(at) };
            assert_eq!(
                (made.text(), made.chars),
                (want.as_str(), want.chars().count())
            );
            match round {
                0 => assert!(matches!(made.text, Text::Inline { len: 22, .. })),
                1 => assert!(matches!(made.text, Text::Heap(_))),
                _ => assert!(matches!(made.text, Text::Grown(_))),
            }
            // SAFETY: as above; the reference moves to the result.
            let next = unsafe { pt_str_append(at, &more) };
            assert_eq!(next, first, "the same object every time");
            at = next;
            want.push_str("0123456789é");
        }
        // SAFETY: the one reference, dropped once.
        unsafe { pt_str_dec(at) };
    }

    #[test]
    fn an_append_to_a_string_held_elsewhere_makes_a_new_one() {
        let more = s("!");
        // A second holder keeps reading the old text.
        let shared = copied_ptr("a text long enough to have a buffer");
        // SAFETY: `shared` is live throughout; each reference dropped once.
        unsafe {
            pt_str_inc(shared);
            let made = pt_str_append(shared, &more);
            assert_ne!(made, shared);
            assert_eq!(borrow(shared).text(), "a text long enough to have a buffer");
            assert_eq!(borrow(made).text(), "a text long enough to have a buffer!");
            assert_eq!(
                borrow(shared).rc.get(),
                1,
                "the caller's reference was dropped"
            );
            pt_str_dec(made);
            // Marked, as a string another thread may read: never grown.
            borrow(shared).rc.mark();
            let made = pt_str_append(shared, &more);
            assert_ne!(made, shared);
            assert_eq!(borrow(made).text(), "a text long enough to have a buffer!");
            pt_str_dec(made);
        }
        // A literal is every use's one object.
        static CELL: AtomicU64 = AtomicU64::new(0);
        // SAFETY: the text is static and `CELL` is this literal's alone.
        unsafe {
            let literal = pt_static_str(&CELL, b"lit".as_ptr(), 3);
            let made = pt_str_append(literal, &more);
            assert_ne!(made, literal);
            assert_eq!(
                (borrow(literal).text(), borrow(made).text()),
                ("lit", "lit!")
            );
            pt_str_dec(made);
            // A string appended to itself is read whole before it changes.
            let (old, twice) = appended("abcabcabcabcabcabcabcabcabc", &s(""));
            assert_eq!(old, twice);
            let doubled = pt_str_append(twice, twice);
            assert_eq!(
                borrow(doubled).text(),
                "abcabcabcabcabcabcabcabcabc".repeat(2)
            );
            pt_str_dec(doubled);
        }
    }

    #[test]
    fn a_strip_that_strips_nothing_gives_the_string_itself() {
        let s = into_ptr(PtStr::new("no edges".into()));
        let padded = into_ptr(PtStr::new("  padded ".into()));
        // SAFETY: the strings are live and ours; a null `chars` is none.
        unsafe {
            for side in [0, 1, 2] {
                let same = pt_str_strip(s, std::ptr::null(), side);
                assert_eq!(same, s);
                pt_str_dec(same);
            }
            let cut = pt_str_strip(padded, std::ptr::null(), 0);
            assert_ne!(cut, padded);
            assert_eq!(borrow(cut).text(), "padded");
            pt_str_dec(cut);
            pt_str_dec(padded);
            pt_str_dec(s);
        }
    }

    /// A result too long to sit in the string is built here, not left
    /// to the general path: at, past and far past the matches the
    /// counting pass remembers (D360).
    #[test]
    fn a_long_replaced_text_is_built_in_place() {
        for (text, old, new) in [
            ("a,b,c,d,e,f,g,h,i", ",", " and "),
            ("a,b,c,d,e,f,g,h,i,j", ",", " and "),
            ("a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t", ",", "; "),
            (
                "é,ö,ü,é,ö,ü,é,ö,ü,é,ö,ü",
                "ö",
                "long enough to leave the string",
            ),
            ("a-b-c-d", "-", " and then "),
        ] {
            let Replaced::Made(made) = replaced(&s(text), &s(old), &s(new)) else {
                panic!("{text:?} was left to the general path");
            };
            assert_eq!(made.text(), text.replace(old, new));
            assert!(made.text().len() > INLINE, "{text:?}");
        }
        assert!(matches!(
            replaced(&s("abc"), &s(""), &s("-")),
            Replaced::Other
        ));
        let long = "x".repeat(text::SHORT_NEEDLE + 1);
        assert!(matches!(
            replaced(&s(&long), &s(&long), &s("y")),
            Replaced::Other
        ));
    }

    /// `isalpha` and `isdigit` of ASCII text, read by bytes, agree with
    /// the general reading, short strings and long, and any other text
    /// still takes that reading (D365).
    #[test]
    fn ascii_letters_and_digits_are_told_as_the_general_reading_tells_them() {
        let long_digits = "0123456789".repeat(4);
        let long_letters = "abcXYZ".repeat(6);
        for text in [
            "",
            "7",
            "42",
            "4 2",
            "-42",
            "abc",
            "aB",
            "a1",
            "a b",
            "é",
            "aé",
            "٣",
            "1٣",
            "²",
            &long_digits,
            &long_letters,
            "0123456789012345678901x",
            "abc\n",
        ] {
            let p = into_ptr(s(text));
            // SAFETY: `p` is live and released below.
            unsafe {
                assert_eq!(pt_str_is(p, 0) != 0, text::is_alpha(text), "alpha {text:?}");
                assert_eq!(pt_str_is(p, 1) != 0, text::is_digit(text), "digit {text:?}");
                pt_str_dec(p);
            }
        }
    }

    /// Each piece `partition` gives of ASCII text, split by bytes, is the
    /// piece the general reading gives: separators found, absent, at
    /// either end and repeated, texts short and long, pieces too long to
    /// sit inline, and the texts left to the general reading (D366).
    #[test]
    fn ascii_text_is_partitioned_as_the_general_reading_partitions_it() {
        let long = "k".repeat(30) + "=" + &"v".repeat(40);
        // Pieces of exactly the longest inline text and one byte more.
        let edge = "k".repeat(INLINE) + "=" + &"v".repeat(INLINE + 1);
        let texts = [
            "",
            "a",
            "=",
            "a=b",
            "=b",
            "a=",
            "a=b=c",
            "none",
            "a::b:c",
            "name=alice",
            "é=b",
            "a=é",
            &long,
            &edge,
        ];
        let null = std::ptr::null();
        for (text, sep) in texts
            .iter()
            .flat_map(|t| ["=", "::", "b=", "é"].map(|by| (*t, by)))
        {
            let (whole, by) = (into_ptr(s(text)), into_ptr(s(sep)));
            for right in [false, true] {
                let want = text::partition(text, sep, right).unwrap_or_default();
                for (piece, want) in (0_u8..).zip(want.into_iter().chain([""])) {
                    // SAFETY: both strings are live; the site is unused.
                    let got =
                        unsafe { pt_str_part(whole, by, piece, u8::from(right), null, 0, null, 0) };
                    // SAFETY: `got` is a new string, released here.
                    unsafe {
                        assert_eq!(borrow(got).text(), want, "{text:?} {sep:?} {piece} {right}");
                        assert_eq!(borrow(got).chars, want.chars().count());
                        pt_str_dec(got);
                    }
                }
            }
            // SAFETY: the one reference of each.
            unsafe {
                pt_str_dec(whole);
                pt_str_dec(by);
            }
        }
    }

    /// `int` of plain digits read from bytes is `int` of the text: the
    /// short strings that sit inline, a long one, and what is left to
    /// the full reading or refused.
    #[test]
    fn plain_digits_are_read_as_the_full_reading_reads_them() {
        for text in [
            "0",
            "7",
            "-42",
            "000123",
            "999999999999999999",
            "9223372036854775807",
            "-9223372036854775808",
            "9223372036854775808",
            " 12 ",
            "+5",
            "1_000",
            "",
            "-",
            "12a",
            "٣",
            "1.5",
        ] {
            let p = into_ptr(s(text));
            let mut status = 9_u8;
            // SAFETY: `p` is live and released below; `status` is a byte.
            let got = unsafe { crate::num::pt_int_parse(p, &mut status) };
            match crate::num::parse_int(text) {
                Ok(n) => assert_eq!((got, status), (n, 0), "{text:?}"),
                Err(e) => assert_eq!((got, status), (0, e as u8), "{text:?}"),
            }
            // SAFETY: the one reference.
            unsafe { pt_str_dec(p) };
        }
    }

    #[test]
    fn replace_and_ascii_slices_match_the_general_paths() {
        let cases: Vec<(&str, &str, &str)> = vec![
            ("the cat the", "the", "a"),
            ("aaa", "aa", "b"),
            ("héllo wörld", "ö", "oe"),
            ("héllo", "l", ""),
            ("abc", "abc", "é"),
            ("abcabc", "bc", "a much longer replacement than before"),
            ("", "x", "y"),
            ("abc", "", "-"),
            ("abc", "x", "y"),
            // Short and no longer: one pass, at and around the bound.
            ("a-b-c-17-d-e", "-", "_"),
            ("a-b-c-17-d-e", "-", ""),
            ("----------------------", "-", "+"),
            ("----------------------", "--", "é"),
            ("ééééééééééé", "é", "e"),
            ("-----------------------", "-", "+"),
            // Short text that grows, within the bound and past it.
            ("a-b", "-", "--"),
            ("a-b-c-d-e-f-g-h-i-j-k", "-", "<>"),
            // Long text that shrinks to a short one.
            ("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxab", "x", ""),
            // A long result: as many matches as are remembered, one
            // more, many more, and ones that touch and end the text.
            ("a,b,c,d,e,f,g,h,i", ",", " and "),
            ("a,b,c,d,e,f,g,h,i,j", ",", " and "),
            ("a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t", ",", "; "),
            (",,,,,,,,,,,,", ",", "<é>"),
            (
                "é,ö,ü,é,ö,ü,é,ö,ü,é,ö,ü",
                "ö",
                "long enough to leave the string",
            ),
            ("the quick brown fox jumps over the lazy dog", "the", "a"),
            (
                "ends with a match, ends with a match",
                "match",
                "long replacement",
            ),
        ];
        for (text, old, new) in cases {
            let (from, o, n) = (into_ptr(s(text)), into_ptr(s(old)), into_ptr(s(new)));
            let want = text.replace(old, new);
            // SAFETY: all three are live; the result is released.
            unsafe {
                let made = pt_str_replace(from, o, n);
                assert_eq!(borrow(made).text(), want, "{text:?} {old:?} {new:?}");
                assert_eq!(borrow(made).chars, want.chars().count());
                // Nothing replaced: the string itself, with one more reference.
                assert_eq!(made == from, !old.is_empty() && !text.contains(old));
                pt_str_dec(made);
                assert_eq!(borrow(from).rc.get(), 1);
                [from, o, n].into_iter().for_each(|p| pt_str_dec(p));
            }
        }
        let word = "abcdefghijklmnopqrstuvwxyz0123";
        let source = s(word);
        let chars: Vec<char> = word.chars().collect();
        for (start, stop, step) in [
            (None, None, 1),
            (Some(2), Some(5), 1),
            (Some(5), Some(2), 1),
            (Some(-3), None, 1),
            (Some(0), Some(99), 1),
            (Some(30), None, 1),
            (Some(31), Some(40), 1),
            (Some(3), Some(3), 1),
            (Some(-99), Some(-1), 1),
            (None, Some(-40), 1),
            (Some(i64::MIN), Some(i64::MAX), 1),
            (Some(i64::MAX), Some(i64::MIN), 1),
            (Some(4), Some(-2), 1),
            (None, None, -1),
            (None, None, 7),
            (Some(-1), Some(3), -4),
        ] {
            let want: String = crate::slice::indices(chars.len(), start, stop, step)
                .into_iter()
                .flatten()
                .map(|k| chars[k])
                .collect();
            let made = ascii_slice(&source, (start, stop), step).expect("ascii");
            assert_eq!((made.text(), made.chars), (want.as_str(), want.len()));
        }
        assert!(ascii_slice(&s("é"), (None, None), 1).is_none());
    }

    #[test]
    fn join_builds_short_and_long_texts_with_their_lengths() {
        let cases: [(&str, &[&str]); 8] = [
            ("-", &["alpha", "beta", "12345", "delta"]),
            ("-", &["alpha", "beta", "12345", "delta", "x"]),
            (", ", &[]),
            (", ", &["only"]),
            ("", &["a", "b", "c"]),
            ("é", &["ü", "", "ö"]),
            ("--", &["", ""]),
            (" ", &["a much longer part than fits inline", "é"]),
        ];
        for (sep, parts) in cases {
            let want = parts.join(sep);
            let held: Vec<PtStr> = parts.iter().map(|p| s(p)).collect();
            let made = join(&s(sep), held.iter(), held.iter());
            assert_eq!(made.text(), want, "{sep:?} {parts:?}");
            assert_eq!(made.chars, want.chars().count());
            assert_eq!(
                matches!(made.text, Text::Inline { .. }),
                want.len() <= INLINE
            );
        }
    }

    #[test]
    fn a_literal_that_is_not_utf8_is_replaced_not_trusted() {
        static CELL: AtomicU64 = AtomicU64::new(0);
        static BYTES: [u8; 3] = [b'a', 0xff, b'b'];
        // SAFETY: `CELL` is a zeroed static word used only here; `BYTES`
        // is static.
        let made = unsafe { pt_static_str(&CELL, BYTES.as_ptr(), BYTES.len()) };
        // SAFETY: never freed.
        assert_eq!(unsafe { borrow(made) }.text(), "a\u{fffd}b");
    }

    #[test]
    fn a_literal_joins_and_compares_as_any_string() {
        static CELL: AtomicU64 = AtomicU64::new(0);
        const TEXT: &str = "key:";
        // SAFETY: as above; `joined` is ours and freed here.
        unsafe {
            let lit = pt_static_str(&CELL, TEXT.as_ptr(), TEXT.len());
            let joined = pt_str_concat(lit, lit);
            assert_eq!(borrow(joined).text(), "key:key:");
            assert_eq!(borrow(joined).chars, 8);
            assert!(!borrow(joined).is_literal());
            pt_str_dec(joined);
        }
    }

    #[test]
    fn threads_racing_for_a_literal_share_one_object() {
        static CELL: AtomicU64 = AtomicU64::new(0);
        const TEXT: &str = "raced";
        let made: Vec<usize> = std::thread::scope(|scope| {
            let racers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        // SAFETY: as above; the reference is dropped at once.
                        unsafe {
                            let p = pt_static_str(&CELL, TEXT.as_ptr(), TEXT.len());
                            pt_str_dec(p);
                            p as usize
                        }
                    })
                })
                .collect();
            racers.into_iter().map(|r| r.join().unwrap()).collect()
        });
        assert!(made.iter().all(|p| *p == made[0]));
        // SAFETY: the object is never freed.
        assert_eq!(unsafe { borrow(made[0] as *const PtStr) }.text(), TEXT);
        // A literal lives as long as its program. The test frees this
        // one, which nothing uses any more, so that Miri's leak check,
        // which cannot follow the address kept in the cell, stays on for
        // the losers' copies, the ones that must be freed.
        CELL.store(0, std::sync::atomic::Ordering::Release);
        // SAFETY: made by `Box::into_raw` in `pt_static_str`; the racers
        // are joined and the cell no longer holds it.
        drop(unsafe { Box::from_raw(made[0] as *mut PtStr) });
    }

    #[test]
    fn slice_owns_code_points_after_source_destruction() {
        let source = into_ptr(s("aé🙂é"));
        // SAFETY: source is live; the helper borrows it and returns a new
        // owned string independent of that source.
        unsafe {
            let selected = pt_str_slice(source, 0, 0, -1, 0);
            pt_str_dec(source);
            assert_eq!(borrow(selected).text(), "́e🙂éa");
            pt_str_dec(selected);
        }
    }

    #[test]
    fn chain_abi_borrows_aliases_and_owns_an_independent_result() {
        let a = into_ptr(s("é🙂"));
        // SAFETY: a is live; the helper borrows all three aliasing inputs.
        let out = unsafe { pt_str_concat3(a, a, a) };
        // SAFETY: the one input reference is still ours, not consumed.
        unsafe { pt_str_dec(a) };
        // SAFETY: out owns its independent result and no longer needs a.
        assert_eq!(unsafe { borrow(out) }.text(), "é🙂é🙂é🙂");
        // SAFETY: give up the result's single owned reference.
        unsafe { pt_str_dec(out) };
    }

    #[test]
    fn chain_capacity_checks_prefix_and_final_without_allocating() {
        let max = isize::MAX as usize;
        assert_eq!(concat3_capacity(0, 0, 0), 0);
        assert_eq!(concat3_capacity(1, 2, 3), 6);
        assert_eq!(concat3_capacity(max - 2, 1, 1), max);
        assert_eq!(concat3_capacity(max, 1, 0), usize::MAX);
        assert_eq!(concat3_capacity(max - 1, 1, 1), usize::MAX);
        assert_eq!(concat3_capacity(usize::MAX, 1, 0), usize::MAX);
        assert_eq!(concat3_capacity(0, usize::MAX, 1), usize::MAX);
    }

    #[test]
    fn chain_preserves_utf8_chars_empty_and_aliases() {
        for parts in [
            ["", "", ""],
            ["", "é", ""],
            ["α", "🙂", "中"],
            ["x", "", "y"],
        ] {
            let [a, b, c] = parts.map(s);
            let fused = concat3(&a, &b, &c);
            let original = concat(&concat(&a, &b), &c);
            assert_eq!(fused.text(), original.text());
            assert_eq!(fused.chars, original.chars);
        }
        let a = s("é🙂");
        let fused = concat3(&a, &a, &a);
        assert_eq!(fused.text(), "é🙂é🙂é🙂");
        assert_eq!(fused.chars, 6);
    }

    #[test]
    fn concat_and_repeat_track_chars() {
        let c = concat(&s("hé"), &s("llo"));
        assert_eq!((c.text(), c.chars), ("héllo", 5));
        assert_eq!(text(repeat(&s("ab"), 3)).as_deref(), Some("ababab"));
        assert_eq!(repeat(&s("é"), 2).map(|r| r.chars), Some(2));
        assert_eq!(text(repeat(&s("ab"), -2)).as_deref(), Some(""));
        assert_eq!(text(repeat(&s(""), i64::MAX)).as_deref(), Some(""));
        assert!(repeat(&s("ab"), i64::MAX).is_none());
        // Either side of what a string holds inline, and no repeats.
        for n in [0, 1, 10, 11, 12, 40] {
            let made = repeat(&s("ab"), n).expect("small");
            assert_eq!(
                (made.text(), made.chars),
                ("ab".repeat(n as usize).as_str(), 2 * n as usize)
            );
        }
    }

    #[test]
    fn index_counts_chars_and_wraps_negatives() {
        let ascii = s("rust");
        assert_eq!(index(&ascii, 0), Some("r"));
        assert_eq!(index(&ascii, -1), Some("t"));
        assert!(index(&ascii, 4).is_none());
        assert!(index(&ascii, -5).is_none());
        assert!(index(&ascii, i64::MIN).is_none());
        let wide = s("héllo");
        assert_eq!(index(&wide, 1), Some("é"));
        assert_eq!(index(&wide, -1), Some("o"));
        assert!(index(&s(""), 0).is_none());
    }

    #[test]
    fn compare_is_code_point_order() {
        assert_eq!(compare(&s("apple"), &s("banana")), -1);
        assert_eq!(compare(&s("Zebra"), &s("apple")), -1);
        assert_eq!(compare(&s("é"), &s("z")), 1);
        assert_eq!(compare(&s("a"), &s("a")), 0);
        assert_eq!(compare(&s("ab"), &s("a")), 1);
    }

    #[test]
    fn repr_quotes_and_escapes_as_python_does() {
        assert_eq!(repr("x"), "'x'");
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(repr("a\n\\'\""), "'a\\n\\\\\\'\"'");
        assert_eq!(repr("\u{7}"), "'\\x07'");
    }

    #[test]
    fn str_from_int_at_the_bounds() {
        let cases = [
            (0, "0"),
            (7, "7"),
            (-7, "-7"),
            (1_000_000_000_000_000_000, "1000000000000000000"),
            (-1_000_000_000_000_000_000, "-1000000000000000000"),
            (i64::MAX, "9223372036854775807"),
            (i64::MIN, "-9223372036854775808"),
        ];
        for (n, want) in cases {
            let p = pt_str_from_int(n);
            // SAFETY: `p` is a new string, freed by the dec.
            unsafe {
                assert_eq!(borrow(p).text(), want);
                assert_eq!(borrow(p).chars, want.len());
                pt_str_dec(p);
            }
        }
    }

    #[test]
    fn decimal_is_exact_at_the_bounds() {
        let bounds = [
            0,
            9,
            10,
            99,
            100,
            999_999_999_999_999_999,
            1_000_000_000_000_000_000,
        ];
        let negated = bounds.map(|n: i64| -n);
        let extremes = [i64::MAX, i64::MIN, i64::MIN + 1];
        for n in bounds.into_iter().chain(negated).chain(extremes) {
            let text = decimal(n);
            assert_eq!(text, n.to_string(), "{n}");
            assert_eq!(text.capacity(), text.len(), "{n}");
        }
    }

    #[test]
    fn decimal_every_digit_boundary_and_utf8_stays_separate() {
        let mut values = vec![0, i64::MIN, i64::MIN + 1, i64::MAX];
        for exponent in 0..=18 {
            let boundary = 10_i64.pow(exponent);
            for n in [boundary - 1, boundary, boundary + 1] {
                values.extend([n, -n]);
            }
        }
        for n in values {
            let want = n.to_string();
            let text = decimal(n);
            assert_eq!(text.as_bytes(), want.as_bytes());
            assert_eq!(text.capacity(), text.len());
            let out = pt_str_from_int(n);
            // SAFETY: out is our new owned string; all helpers borrow it.
            unsafe {
                assert_eq!(borrow(out).text().as_bytes(), want.as_bytes());
                assert_eq!(pt_str_len(out), want.len() as i64);
                assert!(borrow(out).is_ascii());
                let wide = s("é🙂中");
                let joined = concat(borrow(out), &wide);
                assert_eq!(joined.chars, want.len() + 3);
                assert_eq!(index(&joined, -1), Some("中"));
                assert!(!joined.is_ascii());
                pt_str_inc(out);
                pt_str_dec(out);
                assert_eq!(borrow(out).text(), want);
                pt_str_dec(out);
            }
        }
    }

    #[test]
    fn counts_free_at_zero() {
        let p = pt_str_from_int(-42);
        // SAFETY: `p` is live until the last dec.
        unsafe {
            assert_eq!(borrow(p).text(), "-42");
            pt_str_inc(p);
            pt_str_dec(p);
            assert_eq!(borrow(p).rc.get(), 1);
            pt_str_dec(p);
            pt_str_inc(std::ptr::null());
            pt_str_dec(std::ptr::null_mut());
        }
    }
}

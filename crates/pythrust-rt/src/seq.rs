//! Lists and tuples: one reference-counted object, a vector of 64-bit
//! slots and a type descriptor saying what the slots hold.
//!
//! A slot holds an int, a float's bits, a bool or `None` (0 or 1), or a
//! pointer to a string or another sequence, which the sequence owns a
//! reference to. A list's slots are all its element type; a tuple's
//! follow its field types. Static types rule out a sequence containing
//! itself, so counts never form a cycle.
//!
//! Descriptors are a prefix code the compiler emits as read-only data:
//! `i` int, `f` float, `b` bool, `n` `None`, `s` str, `l` and the element
//! type for a list, `t`, a field count byte and the field types for a
//! tuple, `c` for a record ([`name_at`]), `r` for a range (see [`crate::range`]), `x` for an exception
//! (see [`crate::exc`]), `y` for bytes or a file (see [`crate::obj`]). Ownership follows strings: functions borrow
//! their arguments, and slots read out are new references.

#![allow(unsafe_code)] // Slots are pointers; the C ABI below.

use crate::sync::{Count, Ref, Slot};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed},
};
use std::sync::{PoisonError, RwLock};

use crate::obj::{self, PtObj};
use crate::range::Range;
use crate::str::{self as pstr, PtStr};
use crate::table::{self, Index};
use crate::task::{self, PtFut};

/// A list or tuple object.
#[derive(Debug)]
pub struct PtSeq {
    pub(crate) rc: Count,
    /// The descriptor of this sequence's own type (`l…` or `t…`).
    pub(crate) desc: &'static [u8],
    pub(crate) items: Slot<Vec<u64>>,
    /// A dict's or set's hash index ([`crate::table`]); `None` for
    /// every other sequence.
    pub(crate) index: Slot<Option<Box<Index>>>,
    /// Whether `desc` holds a [`CYCLIC`] back-reference: the sequence may
    /// sit on a reference cycle, so a drop that leaves it alive makes it
    /// a collector candidate (D152).
    pub(crate) cyc: bool,
    /// Whether the collector's candidate buffer holds this sequence. A
    /// buffered sequence whose count reaches zero is emptied but not
    /// freed: the collector frees it.
    pub(crate) buffered: AtomicBool,
    /// The collector's place for this sequence in the graph it walks
    /// (its index plus one), 0 outside a collection ([`crate::gc`]).
    pub(crate) place: AtomicU32,
}

/// What a descriptor describes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Int,
    Float,
    Bool,
    None,
    Str,
    List,
    Tuple,
    /// A frozen record (D129): a tuple of its fields, printed with its
    /// record's and fields' names.
    Record,
    /// A non-frozen dataclass's object (D146, D150): a record's layout, but
    /// mutable, so its slots may be unset until `__init__` fills them.
    Data,
    /// A plain class's object (D144, D147): the same, compared by identity
    /// and printed only by its own `__repr__`, which the walker cannot call.
    Plain,
    Range,
    Opt,
    Exc,
    Dict,
    Set,
    View,
    /// Bytes or a file ([`crate::obj`]).
    Obj,
    /// A task's future ([`crate::task`]): only a local list of the
    /// function that submitted the tasks holds one, so it is never
    /// marked, compared, hashed or printed.
    Fut,
    /// A function value (step 6-3c, D207): a counted tuple-like object
    /// whose slot 0 is its thunk's address and whose other slots are its
    /// captures; it describes itself in its own `desc`, so a slot of this
    /// kind says only "a function value" and is a single byte.
    Func,
    /// A `dyn` (D280): a box of a value and a tag, whose own descriptor is
    /// `a` and the value's type, so a slot of this kind is a single byte.
    /// It shows as the value.
    Dyn,
}

// Inlined across the runtime's modules even where it is built as more
// than one unit, as a program with Rust bindings builds it (D358).
#[inline]
pub(crate) fn kind(desc: &[u8]) -> Kind {
    match desc.first() {
        Some(b'f') => Kind::Float,
        Some(b'b') => Kind::Bool,
        Some(b'n') => Kind::None,
        Some(b's') => Kind::Str,
        Some(b'l') => Kind::List,
        Some(b't') => Kind::Tuple,
        Some(b'c') => Kind::Record,
        Some(b'm') => Kind::Data,
        Some(b'p') => Kind::Plain,
        Some(b'r') => Kind::Range,
        Some(b'o') => Kind::Opt,
        Some(b'x') => Kind::Exc,
        Some(b'd') => Kind::Dict,
        Some(b'e') => Kind::Set,
        Some(b'v') => Kind::View,
        Some(b'y') => Kind::Obj,
        Some(b'u') => Kind::Fut,
        Some(b'F') => Kind::Func,
        Some(b'a') => Kind::Dyn,
        _ => Kind::Int,
    }
}

/// A descriptor's back-reference to an enclosing record type (D174): `^`
/// and the record's number in two 7-bit bytes, low first. A recursive
/// record's descriptor is finite this way; [`resolve`] finds the full
/// descriptor again.
const BACKREF: u8 = b'^';

/// A back-reference to a type that can close a reference cycle (D175):
/// as [`BACKREF`], but its presence in a descriptor makes the sequence a
/// candidate for the cycle collector ([`crate::gc`]).
const CYCLIC: u8 = b'&';

/// The registered full descriptors of the records back-references name,
/// by number. Written once each, before any code runs.
static DESCS: RwLock<BTreeMap<u16, &'static [u8]>> = RwLock::new(BTreeMap::new());

/// Registers `desc[..len]` as the descriptor of record number `id`.
///
/// # Safety
/// `desc` points to `len` bytes of read-only data that stay valid for the
/// whole run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_register_desc(id: u64, desc: *const u8, len: usize) {
    // SAFETY: guaranteed by the caller.
    let desc = unsafe { std::slice::from_raw_parts(desc, len) };
    let mut descs = DESCS.write().unwrap_or_else(PoisonError::into_inner);
    descs.insert(id as u16, desc);
}

/// `desc`, or the full descriptor it back-references.
#[inline]
pub(crate) fn resolve(desc: &[u8]) -> &[u8] {
    if !matches!(desc.first(), Some(&(BACKREF | CYCLIC))) {
        return desc;
    }
    let [_, lo, hi, ..] = *desc else {
        return desc;
    };
    let id = u16::from(lo) | u16::from(hi) << 7;
    let descs = DESCS.read().unwrap_or_else(PoisonError::into_inner);
    descs.get(&id).copied().unwrap_or(desc)
}

/// The length of the one type `desc` starts with.
fn span(desc: &[u8]) -> usize {
    if matches!(desc.first(), Some(&(BACKREF | CYCLIC))) {
        return 3.min(desc.len());
    }
    match kind(desc) {
        Kind::List | Kind::Opt | Kind::Set => 1 + span(desc.get(1..).unwrap_or_default()),
        Kind::Dict => {
            let key = 1 + span(desc.get(1..).unwrap_or_default());
            (key + span(desc.get(key..).unwrap_or_default())).min(desc.len())
        }
        Kind::View => 2 + span(desc.get(2..).unwrap_or_default()),
        Kind::Tuple => fields_end(desc),
        Kind::Record | Kind::Data => names_end(desc),
        // A plain class's descriptor ends with its class's two bytes.
        Kind::Plain => (names_end(desc) + 2).min(desc.len()),
        _ => 1,
    }
}

/// Where the names of a record descriptor end: its own, then its fields'.
fn names_end(desc: &[u8]) -> usize {
    let names = usize::from(desc.get(1).copied().unwrap_or(0)) + 1;
    (0..names).fold(fields_end(desc), |at, _| name_at(desc, at).1)
}

/// Where the field types of a tuple or record descriptor end: its
/// count byte, then that many types.
fn fields_end(desc: &[u8]) -> usize {
    let n = desc.get(1).copied().unwrap_or(0);
    let fields = (0..n).fold(2, |at, _| at + span(desc.get(at..).unwrap_or_default()));
    fields.min(desc.len())
}

/// The name at `at` of a record descriptor, and where it ends. A
/// record's descriptor is `c`, its field count byte and field types as a
/// tuple's, then its own name and its fields' names last first (the
/// order [`show_record`] pushes them in), each a length byte and its
/// UTF-8 bytes.
fn name_at(desc: &[u8], at: usize) -> (&str, usize) {
    let end = (at + 1 + usize::from(desc.get(at).copied().unwrap_or(0))).min(desc.len());
    let name = desc
        .get(at + 1..end)
        .and_then(|b| std::str::from_utf8(b).ok());
    (name.unwrap_or_default(), end)
}

/// The descriptor of slot `k` of a sequence described by `desc`. An
/// exception's own descriptor is `x`, its kind's code and the type of
/// its one slot, if it has one; an `OSError` the runtime raised has `E`
/// before it ([`errno_form`]). A program's own class (D143) has its
/// base's code and its two names ([`exc_names`]) before that type.
pub(crate) fn slot(desc: &'static [u8], k: usize) -> &'static [u8] {
    resolve(slot_at(desc, k))
}

/// [`slot`], before a back-reference is followed.
fn slot_at(desc: &'static [u8], k: usize) -> &'static [u8] {
    match kind(desc) {
        Kind::List | Kind::Set => return desc.get(1..).unwrap_or_default(),
        Kind::Range => return b"i",
        Kind::Dyn if k == 0 => return desc.get(1..).unwrap_or_default(),
        Kind::Dyn => return b"i",
        Kind::Exc => {
            let arg = desc.get(exc_arg_at(desc)..).unwrap_or_default();
            return arg.strip_prefix(b"E").unwrap_or(arg);
        }
        Kind::View => return desc.get(2..).unwrap_or_default(),
        Kind::Dict if k.is_multiple_of(2) => return desc.get(1..).unwrap_or_default(),
        Kind::Dict => {
            let key = desc.get(1..).unwrap_or_default();
            return key.get(span(key)..).unwrap_or_default();
        }
        _ => {}
    }
    let first = desc.get(2..).unwrap_or_default();
    (0..k).fold(first, |rest, _| rest.get(span(rest)..).unwrap_or_default())
}

/// Borrows the sequence a slot or argument points to.
///
/// # Safety
///
/// `p` is a live sequence for the borrow.
pub(crate) unsafe fn seq<'a>(p: u64) -> &'a PtSeq {
    // SAFETY: guaranteed by the caller.
    unsafe { &*(p as *const PtSeq) }
}

/// Borrows the string a slot points to.
///
/// # Safety
///
/// `p` is a live string for the borrow.
pub(crate) unsafe fn text<'a>(p: u64) -> &'a str {
    // SAFETY: guaranteed by the caller.
    unsafe { pstr::borrow(p as *const PtStr) }.text()
}

/// For an optional slot type `desc` (`o` and the inner type): the inner
/// type and whether a present value is boxed, which an `int`, `float`
/// or `bool` is, in a one-field tuple. A string, list or tuple is held
/// directly; `None` is null.
pub(crate) fn opt(desc: &[u8]) -> (&[u8], bool) {
    let inner = resolve(desc.get(1..).unwrap_or_default());
    let boxed = matches!(kind(inner), Kind::Int | Kind::Float | Kind::Bool);
    (inner, boxed)
}

/// The inner value of a present optional slot `v` of type `desc`.
pub(crate) fn present(desc: &[u8], v: u64) -> u64 {
    let (_, boxed) = opt(desc);
    if !boxed {
        return v;
    }
    // SAFETY: a present boxed optional holds a live one-field tuple.
    let cell = unsafe { seq(v) };
    cell.items.borrow().first().copied().unwrap_or(0)
}

/// The type whose count an optional slot `v` of type `desc` holds a
/// reference by: its box (a tuple) or its inner type.
fn opt_owner(desc: &[u8]) -> &[u8] {
    match opt(desc) {
        (_, true) => b"t",
        (inner, false) => inner,
    }
}

/// Adds a reference to what slot `v` of type `desc` holds, if anything.
pub(crate) fn inc(desc: &[u8], v: u64) {
    match kind(desc) {
        Kind::Opt if v == 0 => {}
        Kind::Opt => inc(opt_owner(desc), v),
        // SAFETY: a string slot holds a live string.
        Kind::Str => unsafe { pstr::pt_str_inc(v as *const PtStr) },
        // SAFETY: an object slot holds a live object.
        Kind::Obj => unsafe { obj::pt_obj_inc(v as *const PtObj) },
        // SAFETY: a future slot holds a handle to a live future.
        Kind::Fut => unsafe { task::pt_fut_inc(v as *const PtFut) },
        // SAFETY: a sequence slot holds a live sequence.
        Kind::List
        | Kind::Tuple
        | Kind::Record
        | Kind::Data
        | Kind::Plain
        | Kind::Range
        | Kind::Exc
        | Kind::Dict
        | Kind::Set
        | Kind::View
        | Kind::Func
        | Kind::Dyn => unsafe { pt_seq_inc(v as *const PtSeq) },
        _ => {}
    }
}

/// Drops the reference slot `v` of type `desc` owns, if any.
pub(crate) fn dec(desc: &[u8], v: u64) {
    with_todo(|todo| dec_into(desc, v, todo));
}

/// The most slots of a work list a thread keeps between drops.
const TODO_KEPT: usize = 64;

/// Runs `drop` with an empty work list, then frees what it queued, as
/// [`free_all`] does. The list's buffer is this thread's, kept from one
/// drop to the next: freeing a tuple or object that holds a list queues
/// that list, and would otherwise allocate a buffer for it every time. A
/// drop that runs inside another finds the buffer taken and uses a new
/// one, as every drop did before.
fn with_todo(drop: impl FnOnce(&mut Vec<u64>)) {
    thread_local! {
        static SPARE: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mut drop = Some(drop);
    // Used where it is: taking the list out and putting it back copies
    // it in wider pieces than a push writes, which the processor waits on.
    let _ = SPARE.try_with(|spare| {
        let Ok(mut todo) = spare.try_borrow_mut() else {
            return;
        };
        if let Some(drop) = drop.take() {
            drop(&mut todo);
        }
        while let Some(p) = todo.pop() {
            drop_one(p, &mut todo);
        }
        if todo.capacity() > TODO_KEPT {
            *todo = Vec::new();
        }
    });
    // No spare (the thread's locals are gone, or this drop runs inside
    // another): a new list, as before.
    if let Some(drop) = drop {
        let mut todo = Vec::new();
        drop(&mut todo);
        free_all(todo);
    }
}

/// Drops the reference slot `v` of type `desc` owns, if any: a string's
/// now, a sequence's by pushing it on `todo` for [`free_all`].
fn dec_into(desc: &[u8], v: u64, todo: &mut Vec<u64>) {
    // An object's slot is null until `__init__` stores it.
    if v == 0 {
        return;
    }
    match kind(desc) {
        Kind::Opt if v == 0 => {}
        Kind::Opt => dec_into(opt_owner(desc), v, todo),
        // SAFETY: a string slot owns a reference to a live string.
        Kind::Str => unsafe { pstr::pt_str_dec(v as *mut PtStr) },
        // SAFETY: an object slot owns a reference to a live object.
        Kind::Obj => unsafe { obj::pt_obj_dec(v as *mut PtObj) },
        // SAFETY: a future slot owns a handle to a live future.
        Kind::Fut => unsafe { task::pt_fut_dec(v as *const PtFut) },
        Kind::List
        | Kind::Tuple
        | Kind::Record
        | Kind::Data
        | Kind::Plain
        | Kind::Range
        | Kind::Exc
        | Kind::Dict
        | Kind::Set
        | Kind::View
        | Kind::Func
        | Kind::Dyn => todo.push(v),
        _ => {}
    }
}

/// Drops one reference to each sequence in `todo`, freeing those at
/// zero and dropping what their slots own, in a loop: an exception
/// chain (`e = ValueError(e)`) can be any length, so freeing must not
/// recurse.
pub(crate) fn free_all(mut todo: Vec<u64>) {
    while let Some(p) = todo.pop() {
        drop_one(p, &mut todo);
    }
}

/// Drops one reference to sequence `p`; at zero frees it, pushing the
/// sequences its slots own on `todo`. `todo` only allocates when a slot
/// holds a sequence, so dropping a count above zero, or freeing a
/// sequence of scalars and strings, allocates nothing.
fn drop_one(p: u64, todo: &mut Vec<u64>) {
    if drop_ref(p) {
        free_one(p, todo);
    }
}

/// Drops one reference to sequence `p`, giving whether it was the last:
/// the sequence is then the caller's to free ([`free_one`]).
fn drop_ref(p: u64) -> bool {
    // SAFETY: `p` is a live sequence whose reference is given up.
    let s = unsafe { seq(p) };
    // Read before the drop: once it leaves the count above zero, another
    // thread may drop the last reference and free `s`. A marked candidate
    // is therefore buffered first; the collector frees one that then dies
    // (D175).
    let cyc = s.cyc;
    let marked = s.rc.is_marked();
    if cyc && marked {
        crate::gc::candidate(s, p);
    }
    if !s.rc.dec() {
        if cyc && !marked {
            crate::gc::candidate(s, p);
        }
        return false;
    }
    true
}

/// Frees sequence `p`, whose last reference [`drop_ref`] just dropped,
/// pushing the sequences its slots own on `todo`.
fn free_one(p: u64, todo: &mut Vec<u64>) {
    // SAFETY: live until freed below; no other reference remains.
    let s = unsafe { seq(p) };
    if s.buffered.load(Relaxed) {
        // The collector's buffer still names it: empty it, and leave
        // the freeing to the collector ([`crate::gc`]).
        let items = std::mem::take(&mut *s.items.borrow_mut());
        release(s.desc, items, todo);
        return;
    }
    // SAFETY: the last reference: `p` came from `Box::into_raw` and no
    // other reference remains.
    let mut owned = unsafe { Box::from_raw(p as *mut PtSeq) };
    crate::live_dec();
    let desc = owned.desc;
    // Emptied where they are: the buffer stays in the object, so a kept
    // one is a pointer in the pool and nothing of it is copied.
    let items = owned.items.get_mut();
    match owns_nothing(desc) {
        // Numbers, bools and `None`: nothing to release.
        true => items.clear(),
        false => release(desc, items.drain(..), todo),
    }
    recycle(owned);
}

/// Whether a sequence of type `desc` owns no reference, so that freeing
/// it walks neither its slots nor its descriptor: one of plain slots
/// ([`plain_only`]), or a set or dict whose keys, and values, are
/// numbers, bools or `None`s. A dict of a million ints is then freed as
/// its two buffers, not an entry at a time.
fn owns_nothing(desc: &[u8]) -> bool {
    let plain = |ty: &u8| matches!(ty, b'i' | b'f' | b'b' | b'n');
    match desc {
        [b'e', key] => plain(key),
        [b'd', key, value] => plain(key) && plain(value),
        _ => plain_only(desc),
    }
}

/// Whether `desc` is a list, tuple, record or object whose every slot
/// holds a number, a bool or `None`, read straight off its bytes: such a
/// sequence owns no reference, so freeing it walks neither its slots nor
/// its descriptor. Field types follow the count byte, and a plain one is
/// a single byte, so the first `n` bytes being plain makes them the `n`
/// fields.
fn plain_only(desc: &[u8]) -> bool {
    let plain = |ty: &u8| matches!(ty, b'i' | b'f' | b'b' | b'n');
    match desc {
        [b'l', item] => plain(item),
        [b't' | b'c' | b'm' | b'p', n, rest @ ..] => rest
            .get(..usize::from(*n))
            .is_some_and(|fields| fields.iter().all(plain)),
        _ => false,
    }
}

/// The most freed sequence objects a thread keeps for reuse (D318).
/// Enough for a list of tens of thousands of small tuples dropped and
/// built again, as a `key=` sort does: past the pool each one is two
/// allocations and two frees. At most about 14 MB a thread, held until
/// it ends.
const POOL_MAX: usize = 65536;
/// The most slots a kept object's buffer may have room for, so the pool
/// holds little memory.
const POOL_SLOTS: usize = 16;

/// A freed sequence object and its emptied buffer.
type Kept = Box<PtSeq>;

thread_local! {
    /// Freed sequence objects, kept for [`allocate`] to hand out again: a
    /// loop that builds and drops a small tuple or list each pass then
    /// allocates nothing. Boxed because the objects are handed out by
    /// address.
    static POOL: std::cell::RefCell<Vec<Kept>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Frees a sequence object whose last reference is gone and whose slots
/// are released and emptied, keeping it, buffer and all, for reuse when
/// this thread's pool has room. A dict or set, with its index, is not
/// kept.
fn recycle(mut dead: Box<PtSeq>) {
    let plain = !matches!(kind(dead.desc), Kind::Dict | Kind::Set);
    if !plain || dead.items.get_mut().capacity() > POOL_SLOTS {
        return;
    }
    // Without a pool (the thread is ending) or room, it drops here.
    let _ = POOL.try_with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.len() < POOL_MAX {
            pool.push(dead);
        }
    });
}

/// A freed object from this thread's pool, its empty buffer in it, if
/// the pool holds one.
fn reuse() -> Option<Kept> {
    POOL.try_with(|pool| pool.borrow_mut().pop()).ok()?
}

/// The types of the slots of a sequence described by `desc`, in order,
/// found by one walk of the descriptor: [`slot`] for each `k` walks it
/// from the start every time.
struct Slots {
    desc: &'static [u8],
    k: usize,
    /// The last field's type and all after it, for a tuple, record or
    /// object: the next one starts where that one ends, which is found
    /// only when a next one is asked for, so never for the last field.
    rest: &'static [u8],
}

impl Slots {
    fn new(desc: &'static [u8]) -> Slots {
        Slots {
            desc,
            k: 0,
            rest: desc.get(2..).unwrap_or_default(),
        }
    }
}

impl Iterator for Slots {
    type Item = &'static [u8];

    fn next(&mut self) -> Option<&'static [u8]> {
        let (desc, k) = (self.desc, self.k);
        self.k += 1;
        let ty = match kind(desc) {
            Kind::List | Kind::Set => desc.get(1..).unwrap_or_default(),
            Kind::Dict => {
                let key = desc.get(1..).unwrap_or_default();
                if k % 2 == 0 {
                    key
                } else {
                    key.get(span(key)..).unwrap_or_default()
                }
            }
            Kind::Tuple | Kind::Record | Kind::Data | Kind::Plain => {
                if k > 0 {
                    let last = self.rest;
                    self.rest = last.get(span(last)..).unwrap_or_default();
                }
                self.rest
            }
            _ => slot_at(desc, k),
        };
        Some(resolve(ty))
    }
}

/// Calls `f` with the index and target of each sequence reference
/// `items` hold, as slots of `s`: the edges the cycle collector follows
/// ([`crate::gc`]).
pub(crate) fn for_children(s: &PtSeq, items: &[u64], mut f: impl FnMut(usize, u64)) {
    for (k, (ty, &v)) in Slots::new(s.desc).zip(items).enumerate() {
        // Scalars, strings and bytes are the common slots.
        if matches!(ty.first(), Some(b'i' | b'f' | b'b' | b'n' | b's' | b'y')) {
            continue;
        }
        if let Some(c) = child(ty, v) {
            f(k, c);
        }
    }
}

/// The sequence slot `v` of type `desc` holds a reference to, if any: the
/// edge the cycle collector follows ([`crate::gc`]).
pub(crate) fn child(desc: &[u8], v: u64) -> Option<u64> {
    if v == 0 {
        return None;
    }
    match kind(desc) {
        Kind::Opt => child(opt_owner(desc), v),
        Kind::List
        | Kind::Tuple
        | Kind::Record
        | Kind::Data
        | Kind::Plain
        | Kind::Range
        | Kind::Exc
        | Kind::Dict
        | Kind::Set
        | Kind::View
        | Kind::Func
        | Kind::Dyn => Some(v),
        _ => None,
    }
}

/// Drops the references `items` (slots of a sequence described by `desc`)
/// own.
pub(crate) fn release(
    desc: &'static [u8],
    items: impl IntoIterator<Item = u64>,
    todo: &mut Vec<u64>,
) {
    // A tuple's, record's or object's fields are read off its bytes as
    // they come: a number, bool or `None` owns nothing and is one byte,
    // and a counted field's end is looked for only to reach the next.
    // The general walk asked the sequence's kind and each field's end
    // for every slot, which cost more than the drops themselves.
    let [b't' | b'c' | b'm' | b'p', _, fields @ ..] = desc else {
        for (ty, v) in Slots::new(desc).zip(items) {
            dec_into(ty, v, todo);
        }
        return;
    };
    let mut rest = fields;
    // The field before, when its end is still to be found.
    let mut counted: Option<&'static [u8]> = None;
    for v in items {
        if let Some(before) = counted.take() {
            rest = before.get(span(before)..).unwrap_or_default();
        }
        match rest.first() {
            Some(b'i' | b'f' | b'b' | b'n') => rest = rest.get(1..).unwrap_or_default(),
            _ => {
                dec_into(resolve(rest), v, todo);
                counted = Some(rest);
            }
        }
    }
}

/// [`cyclic`], remembered for the last few descriptors allocated: a
/// program allocates few types, many times.
fn cyclic_cached(desc: &'static [u8]) -> bool {
    /// A descriptor, as where it is and how long, and what was found.
    type Seen = (usize, usize, bool);
    thread_local! {
        static SEEN: [std::cell::Cell<Seen>; 8] =
            const { [const { std::cell::Cell::new((0, 0, false)) }; 8] };
    }
    // Looked up by where the descriptor is, before anything of it is
    // read: an object's descriptor carries its class's and fields'
    // names, and reading through them for every allocation cost as much
    // as a third of making the object.
    let (key, len) = (desc.as_ptr() as usize, desc.len());
    let at = (key >> 3) % 8;
    let seen = SEEN.try_with(|seen| seen[at].get());
    if let Some((_, _, found)) = seen.ok().filter(|s| (s.0, s.1) == (key, len)) {
        return found;
    }
    // Only a cyclic back-reference or a function type makes a cycle
    // possible, and each is a byte of the descriptor: without either
    // byte anywhere in it, there is no walk to make.
    let found = desc.iter().any(|b| matches!(*b, CYCLIC | b'F')) && cyclic(desc);
    // Without the thread's locals (it is ending), nothing is remembered.
    let _ = SEEN.try_with(|seen| seen[at].set((key, len, found)));
    found
}

/// Whether a sequence of type `desc` may sit on a reference cycle: a
/// [`CYCLIC`] back-reference is among its types.
fn cyclic(desc: &[u8]) -> bool {
    let rest = |at: usize| desc.get(at..).unwrap_or_default();
    match kind(desc) {
        _ if desc.first() == Some(&CYCLIC) => true,
        // A function value may capture what holds it (D203).
        Kind::Func => true,
        Kind::List | Kind::Opt | Kind::Set => cyclic(rest(1)),
        Kind::View => cyclic(rest(2)),
        Kind::Dict => cyclic(rest(1)) || cyclic(rest(1 + span(rest(1)))),
        Kind::Tuple | Kind::Record | Kind::Data | Kind::Plain => {
            let mut at = 2;
            (0..desc.get(1).copied().unwrap_or(0)).any(|_| {
                let field = rest(at);
                at += span(field);
                cyclic(field)
            })
        }
        _ => false,
    }
}

/// Marks what slot `v` of type `desc` holds, and everything it reaches,
/// as reachable from another thread ([`crate::sync`]). A value already
/// marked is skipped with what it reaches, so a walk ends on a cycle and
/// never writes a mark twice. Iterative, as nesting can be deep.
pub(crate) fn mark(desc: &'static [u8], v: u64) {
    let mut todo = vec![(desc, v)];
    let mut held = Held::new();
    while let Some((desc, v)) = todo.pop() {
        mark_one(desc, v, &mut todo, &mut held);
    }
}

/// Marks `v` (of slot type `desc`) before it is stored into `into` if
/// `into` is marked, keeping marking transitive: everything a marked
/// value reaches is marked, even what it gains after its own marking.
/// An unmarked `v` is reachable from this thread alone, so the walk does
/// not race.
pub(crate) fn mark_stored(into: &PtSeq, desc: &'static [u8], v: u64) {
    if into.items.is_marked() {
        mark(desc, v);
    }
}

/// Takes a container's new reference to `v`, marking `v` first when the
/// container is `marked`.
fn store(desc: &'static [u8], v: u64, marked: bool) {
    if marked {
        mark(desc, v);
    }
    inc(desc, v);
}

fn mark_one(desc: &'static [u8], v: u64, todo: &mut Vec<(&'static [u8], u64)>, held: &mut Held) {
    // An object's slot is null until `__init__` stores it.
    if v == 0 {
        return;
    }
    match kind(desc) {
        Kind::Opt if v == 0 => {}
        Kind::Opt => todo.push((opt_owner(desc), v)),
        // SAFETY: a string slot holds a live string.
        Kind::Str => _ = unsafe { pstr::borrow(v as *const PtStr) }.rc.mark(),
        // SAFETY: an object slot holds a live object.
        Kind::Obj => obj::mark(unsafe { obj::borrow(v as *const PtObj) }),
        Kind::List
        | Kind::Tuple
        | Kind::Record
        | Kind::Data
        | Kind::Plain
        | Kind::Range
        | Kind::Exc
        | Kind::Dict
        | Kind::Set
        | Kind::View
        | Kind::Func
        | Kind::Dyn => {
            // SAFETY: a sequence slot holds a live sequence.
            let s = unsafe { seq(v) };
            if s.rc.mark() {
                return;
            }
            s.items.mark();
            s.index.mark();
            let items = s.items.borrow();
            todo.extend(
                items
                    .iter()
                    .enumerate()
                    .map(|(k, &item)| (slot(s.desc, k), item)),
            );
            held.push(items);
        }
        _ => {}
    }
}

/// Marks the value `v` of type `desc[..len]` and everything it reaches
/// as reachable from another thread, before a task can see it (M6c).
///
/// # Safety
///
/// `desc` points to `len` bytes of the compiler's read-only descriptor
/// data; `v` is a live value of that type, or 0: a module value not yet
/// set, or a scalar, which has nothing to mark.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_mark(desc: *const u8, len: usize, v: u64) {
    if v == 0 || crate::sync::tsan::fault("unmarked") {
        return;
    }
    // SAFETY: guaranteed by the caller.
    let desc: &'static [u8] = unsafe { std::slice::from_raw_parts(desc, len) };
    mark(desc, v);
}

/// `a == b` for two slots of type `desc`. A loop with its own stack, as
/// [`repr`], so values nested to [`MAX_NESTING`] compare on any thread's
/// stack; past it, or around a cycle, the program stops (D177).
pub(crate) fn eq(desc: &[u8], a: u64, b: u64) -> bool {
    if let Some(types) = flat(desc) {
        // SAFETY: slots of a list or tuple type hold live sequences.
        return a == b || unsafe { flat_eq(types, seq(a), seq(b)) };
    }
    // What is left to compare. A pair stays reachable from its parents,
    // whose borrows `held` keeps until the walk ends.
    // Empty until a container queues the pairs inside it: two numbers or
    // strings are compared without allocating.
    let mut todo = Vec::new();
    let mut held = Held::new();
    if !eq_step(desc, a, b, 0, &mut todo, &mut held) {
        return false;
    }
    while let Some(step) = todo.pop() {
        let Cmp::Pair(desc, a, b, depth) = step else {
            return false;
        };
        if !eq_step(desc, a, b, depth, &mut todo, &mut held) {
            return false;
        }
    }
    true
}

/// What is left of an `==` in progress.
enum Cmp<'d> {
    /// Two slots of one type, with the containers open around them.
    Pair(&'d [u8], u64, u64, usize),
    /// Unequal once the steps queued before it compare equal: a dict key
    /// missing after earlier entries' values, as `run` meets it (D179).
    Differ,
}

/// Compares `a` and `b` of type `desc` as far as their own contents go,
/// queuing the pairs inside them on `todo`; false when they differ.
fn eq_step<'d>(
    desc: &'d [u8],
    a: u64,
    b: u64,
    depth: usize,
    todo: &mut Vec<Cmp<'d>>,
    held: &mut Held,
) -> bool {
    match kind(desc) {
        Kind::Float => f64::from_bits(a) == f64::from_bits(b),
        // SAFETY: string slots hold live strings.
        Kind::Str => unsafe {
            pstr::borrow(a as *const PtStr).bytes() == pstr::borrow(b as *const PtStr).bytes()
        },
        // SAFETY: object slots hold live objects.
        Kind::Obj => unsafe { obj::borrow(a as *const PtObj).same(obj::borrow(b as *const PtObj)) },
        // SAFETY: sequence slots hold live sequences.
        Kind::List | Kind::Tuple | Kind::Record | Kind::Data | Kind::View => {
            a == b || unsafe { queue_items(seq(a), seq(b), deeper(depth), todo, held) }
        }
        // SAFETY: table slots hold live tables.
        Kind::Dict | Kind::Set => {
            a == b || unsafe { queue_values(seq(a), seq(b), deeper(depth), todo, held) }
        }
        // SAFETY: range slots hold live ranges.
        Kind::Range => unsafe {
            range_fields(a as *const PtSeq).same(&range_fields(b as *const PtSeq))
        },
        Kind::Opt if a == 0 || b == 0 => a == b,
        Kind::Opt => {
            todo.push(Cmp::Pair(
                opt(desc).0,
                present(desc, a),
                present(desc, b),
                depth,
            ));
            true
        }
        _ => a == b,
    }
}

/// Queues the item pairs of two sequences of one type, first item on
/// top; false when their lengths differ.
fn queue_items(
    a: &'static PtSeq,
    b: &'static PtSeq,
    depth: usize,
    todo: &mut Vec<Cmp>,
    held: &mut Held,
) -> bool {
    let (x, y) = (a.items.borrow(), b.items.borrow());
    if x.len() != y.len() {
        return false;
    }
    let pairs = x.iter().zip(y.iter()).enumerate().rev();
    todo.extend(pairs.map(|(k, (p, q))| Cmp::Pair(slot(a.desc, k), *p, *q, depth)));
    held.push(x);
    held.push(y);
    true
}

/// Queues the value pairs of two tables of one type (none for a set),
/// first entry on top, behind which a missing key makes them differ;
/// false when that is already settled.
fn queue_values(
    a: &'static PtSeq,
    b: &'static PtSeq,
    depth: usize,
    todo: &mut Vec<Cmp>,
    held: &mut Held,
) -> bool {
    let (x, y) = (a.items.borrow(), b.items.borrow());
    let Some((pairs, all_keys)) = table::matched(a, &x, b, &y) else {
        return false;
    };
    if !all_keys && pairs.is_empty() {
        return false;
    }
    if !all_keys {
        todo.push(Cmp::Differ);
    }
    let desc = slot(a.desc, 1);
    todo.extend(
        pairs
            .into_iter()
            .rev()
            .map(|(v, w)| Cmp::Pair(desc, v, w, depth)),
    );
    held.push(x);
    held.push(y);
    true
}

/// The depth inside one more container, or the fatal recursion fault
/// (D11) once that passes [`MAX_NESTING`], as `run` stops: comparing a
/// cyclic value with another would otherwise never end (D177).
pub(crate) fn deeper(depth: usize) -> usize {
    if depth >= MAX_NESTING {
        crate::fault(TOO_DEEP_EQ);
    }
    depth + 1
}

/// The message of an `==` or hash nested deeper than `run` allows.
const TOO_DEEP_EQ: &str = "RecursionError: maximum recursion depth exceeded in comparison";

/// Orders two slots of type `desc`; `None` when unordered (a NaN).
pub(crate) fn cmp(desc: &[u8], a: u64, b: u64) -> Option<Ordering> {
    match kind(desc) {
        Kind::Int => Some((a as i64).cmp(&(b as i64))),
        Kind::Float => f64::from_bits(a).partial_cmp(&f64::from_bits(b)),
        // SAFETY: string slots hold live strings.
        Kind::Str => unsafe { Some(text(a).as_bytes().cmp(text(b).as_bytes())) },
        // SAFETY: sequence slots hold live sequences.
        Kind::List | Kind::Tuple => unsafe { seq_cmp(seq(a), seq(b)) },
        Kind::Bool | Kind::None => Some(a.cmp(&b)),
        // Python cannot order `None`, ranges, exceptions or records; the
        // compiler never asks.
        Kind::Opt
        | Kind::Record
        | Kind::Data
        | Kind::Plain
        | Kind::Range
        | Kind::Exc
        | Kind::Dict
        | Kind::Set
        | Kind::View
        | Kind::Obj
        | Kind::Fut
        | Kind::Func
        | Kind::Dyn => None,
    }
}

/// Whether [`flat`] sequences `a` and `b` of slot `types` are equal:
/// what [`eq`] finds, with no work list, since nothing in them nests.
fn flat_eq(types: &[u8], a: &PtSeq, b: &PtSeq) -> bool {
    let (x, y) = (a.items.borrow(), b.items.borrow());
    if x.len() != y.len() {
        return false;
    }
    // A list's one type is every item's; a tuple's are a field each.
    let tuple = kind(a.desc) == Kind::Tuple;
    if !tuple && !matches!(types.first(), Some(b'f' | b's')) {
        // Ints, bools and `None`s are equal exactly when their slots are.
        return *x == *y;
    }
    for (k, (p, q)) in x.iter().zip(y.iter()).enumerate() {
        if !leaf_eq(types.get(if tuple { k } else { 0 }), *p, *q) {
            return false;
        }
    }
    true
}

/// Whether slots `p` and `q` of leaf type `ty` (a number, bool, `None`
/// or string) are equal.
fn leaf_eq(ty: Option<&u8>, p: u64, q: u64) -> bool {
    match ty {
        Some(b'f') => f64::from_bits(p) == f64::from_bits(q),
        // SAFETY: string slots hold live strings.
        Some(b's') => {
            p == q
                || unsafe {
                    pstr::borrow(p as *const PtStr).bytes()
                        == pstr::borrow(q as *const PtStr).bytes()
                }
        }
        _ => p == q,
    }
}

/// Orders slots `p` and `q` of leaf type `ty`, as [`cmp`] does.
fn leaf_cmp(ty: Option<&u8>, p: u64, q: u64) -> Option<Ordering> {
    match ty {
        Some(b'f') => f64::from_bits(p).partial_cmp(&f64::from_bits(q)),
        // SAFETY: string slots hold live strings.
        Some(b's') => unsafe {
            Some(
                pstr::borrow(p as *const PtStr)
                    .bytes()
                    .cmp(pstr::borrow(q as *const PtStr).bytes()),
            )
        },
        Some(b'i') => Some((p as i64).cmp(&(q as i64))),
        _ => Some(p.cmp(&q)),
    }
}

/// Lexicographic, as Python: the first unequal pair decides, else length.
fn seq_cmp(a: &PtSeq, b: &PtSeq) -> Option<Ordering> {
    let (x, y) = (a.items.borrow(), b.items.borrow());
    if let Some(types) = flat(a.desc) {
        let tuple = kind(a.desc) == Kind::Tuple;
        for (k, (p, q)) in x.iter().zip(y.iter()).enumerate() {
            let ty = types.get(if tuple { k } else { 0 });
            if !leaf_eq(ty, *p, *q) {
                return leaf_cmp(ty, *p, *q);
            }
        }
        return Some(x.len().cmp(&y.len()));
    }
    for (k, (p, q)) in x.iter().zip(y.iter()).enumerate() {
        let desc = slot(a.desc, k);
        if !eq(desc, *p, *q) {
            return cmp(desc, *p, *q);
        }
    }
    Some(x.len().cmp(&y.len()))
}

/// How deep lists, tuples and exceptions may nest inside a `repr`
/// before it is a `RecursionError`, as `run` counts them.
pub(crate) const MAX_NESTING: usize = 10_000;

/// A `repr` nested deeper than [`MAX_NESTING`].
#[derive(Debug, PartialEq)]
pub(crate) struct TooDeep;

/// Read borrows of the containers a walk has queued children of, kept
/// until the walk ends: a queued child stays reachable from its borrowed
/// parent, so a writer rule 4 failed to keep out conflicts instead of
/// freeing the child before the walk uses it.
///
/// A walk borrows a child only after its parent, so releasing in
/// reverse order lets every guard go while its container is still kept
/// alive by the parent's guard: a parent released first could let a
/// writer free a child whose guard is still pending.
struct Held(Vec<Ref<'static, Vec<u64>>>);

impl Held {
    fn new() -> Self {
        Held(Vec::new())
    }

    fn push(&mut self, guard: Ref<'static, Vec<u64>>) {
        self.0.push(guard);
    }

    /// Releases the most recent borrow; false when none is left.
    fn release_last(&mut self) -> bool {
        self.0.pop().is_some()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        while self.release_last() {}
    }
}

/// What is left of a `repr` in progress.
enum Step {
    Show(&'static [u8], u64),
    Text(&'static str),
    /// The end of a list, tuple or exception; whether it is on the walk's
    /// `active` path of container that can close a cycle.
    Leave(bool),
}

/// Appends Python's `repr` of slot `v` of type `desc` to `out`. A loop
/// with its own stack, since exceptions nest to any depth.
pub(crate) fn repr(desc: &'static [u8], v: u64, out: &mut String) -> Result<(), TooDeep> {
    if let Some(types) = flat(desc) {
        // SAFETY: a list or tuple slot holds a live sequence.
        show_flat(unsafe { seq(v) }, types, out);
        return Ok(());
    }
    repr_holding(desc, v, out, &mut Held::new())
}

/// The slot types of a list or tuple that holds only numbers, bools,
/// `None` and strings, each one byte of `desc`: one type for a list, one
/// a field for a tuple. Showing such a sequence nests nothing, closes no
/// cycle and runs no program code, so it needs no walk.
fn flat(desc: &[u8]) -> Option<&[u8]> {
    let leaf = |ty: &u8| matches!(ty, b'i' | b'f' | b'b' | b'n' | b's');
    let types = match desc {
        [b'l', _] => desc.get(1..)?,
        [b't', n, rest @ ..] => rest.get(..usize::from(*n))?,
        _ => return None,
    };
    types.iter().all(leaf).then_some(types)
}

/// [`repr`] of a [`flat`] sequence: `[1, 2.5]`, `('a',)`, `()`.
fn show_flat(s: &PtSeq, types: &[u8], out: &mut String) {
    use std::fmt::Write;
    let tuple = kind(s.desc) == Kind::Tuple;
    let items = s.items.borrow();
    out.push(if tuple { '(' } else { '[' });
    for (k, v) in items.iter().enumerate() {
        if k > 0 {
            out.push_str(", ");
        }
        // A list's one type is every item's.
        match types.get(if tuple { k } else { 0 }) {
            // Writing to a `String` never fails.
            Some(b'i') => _ = write!(out, "{}", *v as i64),
            Some(b'f') => out.push_str(crate::num::shown(f64::from_bits(*v)).as_str()),
            Some(b'b') => out.push_str(if *v != 0 { "True" } else { "False" }),
            // SAFETY: a string slot holds a live string.
            Some(b's') => out.push_str(&pstr::repr(unsafe { text(*v) })),
            _ => out.push_str("None"),
        }
    }
    out.push_str(match (tuple, items.len()) {
        (true, 1) => ",)",
        (true, _) => ")",
        (false, _) => "]",
    });
}

/// [`repr`], leaving the borrows of the containers it read in `held`.
fn repr_holding(
    desc: &'static [u8],
    v: u64,
    out: &mut String,
    held: &mut Held,
) -> Result<(), TooDeep> {
    let mut todo = vec![Step::Show(desc, v)];
    let mut depth = 0;
    // The containers being shown that can close a cycle, outermost first:
    // meeting one again shows `...` as CPython does.
    let mut active: Vec<u64> = Vec::new();
    while let Some(step) = todo.pop() {
        let (desc, v) = match step {
            Step::Show(desc, v) => (desc, v),
            Step::Text(t) => {
                out.push_str(t);
                continue;
            }
            Step::Leave(tracked) => {
                depth -= 1;
                if tracked {
                    active.pop();
                }
                continue;
            }
        };
        let nests = matches!(
            kind(desc),
            Kind::List
                | Kind::Tuple
                | Kind::Record
                | Kind::Data
                | Kind::Plain
                | Kind::Exc
                | Kind::Dict
                | Kind::Set
                | Kind::View
        );
        let tracked = nests && closes_cycles(desc, v);
        if tracked {
            if active.contains(&v) {
                out.push_str(cycle_mark(desc));
                continue;
            }
            active.push(v);
        }
        if nests {
            if depth >= MAX_NESTING {
                return Err(TooDeep);
            }
            depth += 1;
            todo.push(Step::Leave(tracked));
        }
        show(desc, v, out, &mut todo, held)?;
    }
    Ok(())
}

/// Whether slot `v` of type `desc` holds a list, tuple, record, dict or
/// set that can sit on a reference cycle.
fn closes_cycles(desc: &[u8], v: u64) -> bool {
    let kinds = [
        Kind::List,
        Kind::Tuple,
        Kind::Record,
        Kind::Data,
        Kind::Dict,
        Kind::Set,
    ];
    // SAFETY: a sequence slot holds a live sequence.
    kinds.contains(&kind(desc)) && v != 0 && unsafe { seq(v) }.cyc
}

/// What a container already being shown is shown as, as `run` does.
fn cycle_mark(desc: &[u8]) -> &'static str {
    match kind(desc) {
        Kind::List => "[...]",
        Kind::Tuple => "(...)",
        Kind::Dict | Kind::Set => "{...}",
        _ => "...",
    }
}

/// Writes what of slot `v` of type `desc` comes first, and pushes the
/// rest on `todo`, last first.
fn show(
    desc: &'static [u8],
    v: u64,
    out: &mut String,
    todo: &mut Vec<Step>,
    held: &mut Held,
) -> Result<(), TooDeep> {
    match kind(desc) {
        Kind::Int => out.push_str(&(v as i64).to_string()),
        Kind::Float => out.push_str(crate::num::shown(f64::from_bits(v)).as_str()),
        Kind::Bool => out.push_str(if v != 0 { "True" } else { "False" }),
        Kind::None => out.push_str("None"),
        // SAFETY: a string slot holds a live string.
        Kind::Str => out.push_str(&pstr::repr(unsafe { text(v) })),
        // SAFETY: an object slot holds a live object.
        Kind::Obj => out.push_str(&unsafe { obj::borrow(v as *const PtObj) }.repr()),
        // SAFETY: a sequence slot holds a live sequence.
        Kind::List | Kind::Tuple | Kind::Dyn => show_seq(unsafe { seq(v) }, out, todo, held),
        // SAFETY: a record slot holds a live record.
        Kind::Record | Kind::Data => show_record(unsafe { seq(v) }, out, todo, held),
        Kind::Plain => out.push_str(&plain_repr(desc, v)?),
        // SAFETY: a range slot holds a live range.
        Kind::Range => out.push_str(&unsafe { range_fields(v as *const PtSeq) }.repr()),
        Kind::Opt if v == 0 => out.push_str("None"),
        Kind::Opt => todo.push(Step::Show(opt(desc).0, present(desc, v))),
        // SAFETY: an exception slot holds a live exception.
        Kind::Exc => show_exc(unsafe { seq(v) }, out, todo, held),
        // SAFETY: a table or view slot holds a live one.
        Kind::Dict | Kind::Set => show_table(unsafe { seq(v) }, out, todo, held),
        // SAFETY: as above.
        Kind::View => show_view(unsafe { seq(v) }, out, todo, held),
        // Inference never lets a future be printed.
        Kind::Fut => out.push_str("<Future>"),
        // Inference never lets a function value be printed (D193).
        Kind::Func => out.push_str("<function>"),
    }
    Ok(())
}

/// A plain class's `__repr__`, as compiled: takes the thread's context and
/// a borrowed object, gives a new string; null when it raised (the
/// exception stays pending) or the call depth ran out.
pub type ReprFn = unsafe extern "C" fn(*const crate::exc::PtCtx, *const PtSeq) -> *mut PtStr;

/// The registered `__repr__`s by class (a type's number in the program).
/// Written once each, before any code runs.
static REPRS: RwLock<BTreeMap<u16, ReprFn>> = RwLock::new(BTreeMap::new());

/// Registers `f` as the `__repr__` of class `class`.
///
/// # Safety
/// `f` is a function of the [`ReprFn`] shape that stays valid for the
/// whole run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_register_repr(class: u64, f: ReprFn) {
    let mut reprs = REPRS.write().unwrap_or_else(PoisonError::into_inner);
    reprs.insert(class as u16, f);
}

thread_local! {
    /// `__repr__` calls the walker has under way on this thread.
    static REPR_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether a `__repr__` the walker called is running on this thread: a
/// borrow conflict then is that `__repr__` changing what is printed
/// (D172, D173).
pub(crate) fn in_repr() -> bool {
    REPR_CALLS.with(|n| n.get()) > 0
}

/// The class a plain object's descriptor names: its last two bytes.
fn class_of(desc: &[u8]) -> u16 {
    let end = span(desc);
    let (lo, hi) = (end.saturating_sub(2), end.saturating_sub(1));
    let byte = |k| u16::from(desc.get(k).copied().unwrap_or(0));
    byte(lo) | byte(hi) << 7
}

/// `repr` of plain object `v` of type `desc`: what its class's
/// `__repr__` returns. An object whose class registered none (the
/// compiler refuses those) shows as `<object>`. Failing leaves the
/// exception the call raised pending.
fn plain_repr(desc: &'static [u8], v: u64) -> Result<String, TooDeep> {
    let reprs = REPRS.read().unwrap_or_else(PoisonError::into_inner);
    let Some(f) = reprs.get(&class_of(desc)).copied() else {
        return Ok("<object>".to_string());
    };
    drop(reprs);
    REPR_CALLS.with(|n| n.set(n.get() + 1));
    // SAFETY: `f` was registered as a `__repr__`, `v` is a live object.
    let s = unsafe { f(crate::exc::pt_ctx(), v as *const PtSeq) };
    REPR_CALLS.with(|n| n.set(n.get() - 1));
    if s.is_null() {
        return Err(TooDeep);
    }
    // SAFETY: a non-null result is a live string we own.
    let text = unsafe { pstr::borrow(s) }.text().to_string();
    // SAFETY: as above; its reference is ours to give up.
    unsafe { pstr::pt_str_dec(s) };
    match crate::exc::is_pending() {
        true => Err(TooDeep),
        false => Ok(text),
    }
}

/// `[1, 2]` or `(1,)`.
fn show_seq(s: &'static PtSeq, out: &mut String, todo: &mut Vec<Step>, held: &mut Held) {
    let items = s.items.borrow();
    if kind(s.desc) == Kind::Dyn {
        if let Some(v) = items.first() {
            todo.push(Step::Show(slot(s.desc, 0), *v));
        }
        held.push(items);
        return;
    }
    let tuple = kind(s.desc) == Kind::Tuple;
    out.push(if tuple { '(' } else { '[' });
    todo.push(Step::Text(match (tuple, items.len()) {
        (true, 1) => ",)",
        (true, _) => ")",
        (false, _) => "]",
    }));
    for (k, v) in items.iter().enumerate().rev() {
        todo.push(Step::Show(slot(s.desc, k), *v));
        if k > 0 {
            todo.push(Step::Text(", "));
        }
    }
    held.push(items);
}

/// `P(x=1, s='a')` (D133).
fn show_record(r: &'static PtSeq, out: &mut String, todo: &mut Vec<Step>, held: &mut Held) {
    let (name, mut at) = name_at(r.desc, fields_end(r.desc));
    out.push_str(name);
    out.push('(');
    todo.push(Step::Text(")"));
    let items = r.items.borrow();
    for (k, v) in items.iter().enumerate().rev() {
        let (field, end) = name_at(r.desc, at);
        at = end;
        todo.push(Step::Show(slot(r.desc, k), *v));
        todo.push(Step::Text("="));
        todo.push(Step::Text(field));
        if k > 0 {
            todo.push(Step::Text(", "));
        }
    }
    held.push(items);
}

/// `{1: 'a'}`, `{1, 2}`, or `set()` for an empty set.
fn show_table(t: &'static PtSeq, out: &mut String, todo: &mut Vec<Step>, held: &mut Held) {
    let items = t.items.borrow();
    let dict = kind(t.desc) == Kind::Dict;
    if !dict && items.is_empty() {
        out.push_str("set()");
        return;
    }
    out.push('{');
    todo.push(Step::Text("}"));
    let stride = if dict { 2 } else { 1 };
    for (k, v) in items.iter().enumerate().rev() {
        todo.push(Step::Show(slot(t.desc, k), *v));
        match (dict, k % 2) {
            (true, 1) => todo.push(Step::Text(": ")),
            _ if k >= stride => todo.push(Step::Text(", ")),
            _ => {}
        }
    }
    held.push(items);
}

/// `dict_keys([1, 2])`, `dict_values([...])` or `dict_items([...])`.
fn show_view(v: &'static PtSeq, out: &mut String, todo: &mut Vec<Step>, held: &mut Held) {
    let name = match v.desc.get(1) {
        Some(b'k') => "dict_keys([",
        Some(b'v') => "dict_values([",
        _ => "dict_items([",
    };
    out.push_str(name);
    todo.push(Step::Text("])"));
    let items = v.items.borrow();
    for (k, item) in items.iter().enumerate().rev() {
        todo.push(Step::Show(slot(v.desc, k), *item));
        if k > 0 {
            todo.push(Step::Text(", "));
        }
    }
    held.push(items);
}

/// `ValueError('bad')`, or `ValueError()` without an argument.
fn show_exc(e: &'static PtSeq, out: &mut String, todo: &mut Vec<Step>, held: &mut Held) {
    out.push_str(exc_names(e).1);
    out.push('(');
    if let Some(os) = errno_form(e) {
        out.push_str(&format!("{}, {})", os.errno, pstr::repr(os.strerror)));
        return;
    }
    todo.push(Step::Text(")"));
    let items = e.items.borrow();
    if let Some(v) = items.first() {
        todo.push(Step::Show(slot(e.desc, 0), *v));
    }
    held.push(items);
}

/// The arguments of an `OSError` the runtime raised: CPython's
/// `errno`, `strerror` and `filename`.
pub(crate) struct Errno<'a> {
    pub errno: i64,
    pub strerror: &'a str,
    pub filename: Option<&'a str>,
}

impl Errno<'_> {
    /// `str(e)`: `[Errno 2] No such file or directory: 'p'`.
    fn message(&self) -> String {
        let path = self.filename.map(|p| format!(": {}", pstr::repr(p)));
        let path = path.unwrap_or_default();
        format!("[Errno {}] {}{path}", self.errno, self.strerror)
    }
}

/// `e`'s [`Errno`] arguments, if the runtime raised it from an OS error:
/// its descriptor has `E` before its slot, a tuple `(int, str, str |
/// None)`, which no program can build.
pub(crate) fn errno_form(e: &PtSeq) -> Option<Errno<'_>> {
    if e.desc.get(2) != Some(&b'E') {
        return None;
    }
    let p = e.items.borrow().first().copied()?;
    // SAFETY: an errno exception's slot holds a live `(int, str, str |
    // None)` tuple, which it keeps alive while `e` is borrowed.
    let fields = unsafe { seq(p) }.items.borrow().clone();
    let [errno, strerror, filename] = fields.as_slice() else {
        return None;
    };
    // SAFETY: as above: a live string, and a live string or null.
    let (strerror, filename) = unsafe {
        let filename = (*filename != 0).then(|| text(*filename));
        (text(*strerror), filename)
    };
    Some(Errno {
        errno: *errno as i64,
        strerror,
        filename,
    })
}

/// The kind code of exception `e`, a live exception.
pub(crate) fn exc_kind(e: u64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let desc = unsafe { seq(e) }.desc;
    code_at(desc, 1)
}

/// The kind code at `at` of an exception descriptor.
fn code_at(desc: &[u8], at: usize) -> u8 {
    desc.get(at).map_or(u8::MAX, |c| c.wrapping_sub(b'0'))
}

/// Whether exception descriptor `desc` is of a program's own class,
/// whose code follows the builtins' (D143).
fn is_user_exc(desc: &[u8]) -> bool {
    let code = code_at(desc, 1);
    code != u8::MAX && usize::from(code) >= crate::exc::BUILTINS
}

/// Where an exception descriptor's argument type starts: after `x` and
/// the code, and for a program's own class after its base's code and
/// its two names.
fn exc_arg_at(desc: &[u8]) -> usize {
    if !is_user_exc(desc) {
        return 2;
    }
    let shown = name_at(desc, 3).1;
    name_at(desc, shown).1
}

/// The builtin class exception `e` is or derives from, by kind code.
fn exc_base(e: &PtSeq) -> u8 {
    match is_user_exc(e.desc) {
        true => code_at(e.desc, 2),
        false => code_at(e.desc, 1),
    }
}

/// Exception `e`'s class names: the one an uncaught exception shows,
/// module-qualified (`a.E`), and its own, which `repr` shows (D140,
/// D141). A builtin class has one name for both.
pub(crate) fn exc_names(e: &PtSeq) -> (&'static str, &'static str) {
    if !is_user_exc(e.desc) {
        let name = crate::exc::name(code_at(e.desc, 1));
        return (name, name);
    }
    let (shown, at) = name_at(e.desc, 3);
    (shown, name_at(e.desc, at).0)
}

/// `str(e)` of a live exception `e`: its argument as a string, or empty
/// without one. An exception argument, optional or not, gives its own
/// message, followed in a loop, as `run` does, so chains of any length
/// cannot exhaust the stack. A `KeyError`'s message is its argument's
/// `repr`, as in Python.
pub(crate) fn exc_message(mut e: u64) -> Result<String, TooDeep> {
    loop {
        // SAFETY: guaranteed by the caller, and exception slots hold live
        // exceptions.
        let s = unsafe { seq(e) };
        if let Some(os) = errno_form(s) {
            return Ok(os.message());
        }
        let Some(mut v) = s.items.borrow().first().copied() else {
            return Ok(String::new());
        };
        let mut desc = slot(s.desc, 0);
        if kind(desc) == Kind::Opt && v != 0 {
            (desc, v) = (opt(desc).0, present(desc, v));
        }
        let key_error = exc_base(s) == crate::exc::KEY_ERROR;
        match kind(desc) {
            Kind::Exc if !key_error => e = v,
            // SAFETY: a string slot holds a live string.
            Kind::Str if !key_error => return Ok(unsafe { text(v) }.to_string()),
            _ => {
                let mut out = String::new();
                repr(desc, v, &mut out)?;
                return Ok(out);
            }
        }
    }
}

/// How a program ends by an uncaught `SystemExit` `e` (D231): its exit
/// status, and what it writes to stderr first. No argument is 0, an
/// `int` its own value (the OS keeps what it keeps), a `str` itself
/// with status 1.
pub(crate) fn exit_of(e: u64) -> (i32, Option<String>) {
    // SAFETY: guaranteed by the caller: a live exception.
    let s = unsafe { seq(e) };
    let Some(v) = s.items.borrow().first().copied() else {
        return (0, None);
    };
    match kind(slot(s.desc, 0)) {
        // SAFETY: a string slot holds a live string.
        Kind::Str => (1, Some(unsafe { text(v) }.to_string())),
        _ => (v as i64 as i32, None),
    }
}

/// Resolves a Python index (negative counts from the end) into `0..len`.
pub(crate) fn position(i: i64, len: usize) -> Option<usize> {
    let len = i64::try_from(len).ok()?;
    let i = if i < 0 { i.checked_add(len)? } else { i };
    usize::try_from(i)
        .ok()
        .filter(|&i| i64::try_from(i).is_ok_and(|i| i < len))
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

/// A new, empty sequence described by `desc[..len]`, with room for `cap`
/// slots.
///
/// # Safety
///
/// `desc` points to `len` bytes of read-only data that live for the
/// whole program: the compiler's descriptor.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_new(desc: *const u8, len: usize, cap: i64) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let desc: &'static [u8] = unsafe { std::slice::from_raw_parts(desc, len) };
    let cap = usize::try_from(cap).unwrap_or(0);
    allocate(desc, Vec::new(), cap, 0)
}

/// A new sequence of type `desc` holding `items`, whose references it
/// takes; a dict or set gets an empty index, so `items` must be empty.
pub(crate) fn new_seq(desc: &'static [u8], items: Vec<u64>) -> *mut PtSeq {
    allocate(desc, items, 0, 0)
}

/// A new sequence of type `desc` (not a dict or set) whose slots `fill`
/// pushes, with the references they take, straight into a freed
/// sequence's buffer when this thread kept one.
pub(crate) fn gathered(desc: &'static [u8], fill: impl FnOnce(&mut Vec<u64>)) -> *mut PtSeq {
    let made = allocate(desc, Vec::new(), 0, 0);
    // SAFETY: `made` was just made and is this call's alone.
    fill(&mut unsafe { seq(made as u64) }.items.borrow_mut());
    made
}

/// [`new_seq`] with room for `cap` slots, then `nulls` null slots after
/// `items` (an object's, before its `__init__` runs). The object, and
/// for `items` without a buffer of their own the buffer too, come from
/// this thread's pool of freed ones when it holds one.
fn allocate(desc: &'static [u8], mut items: Vec<u64>, cap: usize, nulls: usize) -> *mut PtSeq {
    if crate::gc::due() {
        crate::gc::collect();
    }
    let index = matches!(kind(desc), Kind::Dict | Kind::Set).then(Box::default);
    crate::live_inc();
    if let Some(mut kept) = reuse() {
        // Written a field at a time, where the object is: its buffer is
        // already in it, and a whole object built aside is copied in
        // wider pieces than it was written, which the processor waits on.
        let own = kept.items.renew();
        if items.capacity() != 0 {
            *own = items;
        }
        // Nothing when the room is there already.
        own.reserve_exact(cap.saturating_sub(own.len()));
        own.resize(own.len() + nulls, 0);
        // A kept object was no dict or set, so it comes without an index.
        *kept.index.renew() = index;
        kept.rc = Count::new();
        kept.desc = desc;
        kept.cyc = cyclic_cached(desc);
        *kept.buffered.get_mut() = false;
        *kept.place.get_mut() = 0;
        return Box::into_raw(kept);
    }
    // Nothing when the room is there already.
    items.reserve_exact(cap.saturating_sub(items.len()));
    items.resize(items.len() + nulls, 0);
    let made = PtSeq {
        rc: Count::new(),
        desc,
        items: Slot::new(items),
        index: Slot::new(index),
        cyc: cyclic_cached(desc),
        buffered: AtomicBool::new(false),
        place: AtomicU32::new(0),
    };
    Box::into_raw(Box::new(made))
}

/// A new object described by `desc[..len]` (D150): `n` null slots, which
/// its `__init__` stores before anything reads or prints it (D145).
///
/// # Safety
///
/// `desc` points to `len` bytes of the compiler's read-only descriptor.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_obj_new(desc: *const u8, len: usize, n: i64) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let desc: &'static [u8] = unsafe { std::slice::from_raw_parts(desc, len) };
    let n = usize::try_from(n).unwrap_or(0);
    allocate(desc, Vec::new(), n, n)
}

/// [`pt_obj_set`] for a field that holds a number, a bool or `None`:
/// neither the new value nor the old has anything to count or mark, so
/// the descriptor is not read. The same `Slot::replace`
/// borrow/synchronization path is retained. An internal compiler/runtime
/// contract, as [`pt_int_list_set`].
///
/// # Safety
///
/// `s` is a live object whose field `k` has type `int`, `float`, `bool`
/// or `None`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_obj_set_plain(s: *const PtSeq, k: i64, v: u64) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    // Bounds stay checked: a compiler bug ends the program here.
    if s.items.replace(k, v, |_| {}).is_none() {
        crate::internal("an object field out of range");
    }
}

/// `s.k = v` on an object: adds a reference to `v`'s target and drops the
/// old slot's, if it was stored.
///
/// # Safety
///
/// `s` is a live object whose field `k` has `v`'s type, and `v` is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_obj_set(s: *const PtSeq, k: i64, v: u64) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, usize::try_from(k).unwrap_or(0));
    let old = s.items.replace(k, v, |marked| store(desc, v, marked));
    // Dropped after the borrow ends: freeing may reach other sequences.
    if let Some(old) = old {
        dec(desc, old);
    }
}

/// Appends `v`, adding a reference to what it points to: list literals,
/// tuple construction and `append`.
///
/// # Safety
///
/// `s` is a live sequence; `v` is a live value of its next slot's type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_push(s: *const PtSeq, v: u64) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    // On a busy `s`, `v` is marked and counted under the writer bit,
    // before it lands; the walk never borrows `s`, since it stops at
    // what is already marked.
    s.items
        .push(v, |k, marked| store(slot(s.desc, k), v, marked));
}

/// [`pt_seq_push`] for a slot that holds a number, a bool or `None`:
/// such a value has nothing to count or mark, so the descriptor is not
/// read. The same `Slot::push` borrow/synchronization path is retained.
/// An internal compiler/runtime contract, as [`pt_int_list_get`].
///
/// # Safety
///
/// `s` is a live list or tuple whose next slot's type is `int`, `float`,
/// `bool` or `None`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_push_plain(s: *const PtSeq, v: u64) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    s.items.push(v, |_, _| {});
}

/// Field `i` of tuple, record or object `s`, for a field that holds a
/// number, a bool or `None`: nothing to count, so the descriptor is not
/// read, and the compiler checked the range, so there is no status to
/// report. The same
/// `Slot::get` borrow/synchronization path is retained. An internal
/// compiler/runtime contract, as [`pt_int_list_get`].
///
/// # Safety
///
/// `s` is a live tuple, record or object whose field `i` exists and has
/// type `int`, `float`, `bool` or `None`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_get_plain(s: *const PtSeq, i: i64) -> u64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    match s.items.get(i, |_, _| {}) {
        Some((_, v)) => v,
        // Bounds stay checked: a compiler bug ends the program here.
        None => crate::internal("a tuple field out of range"),
    }
}

/// [`pt_seq_push`] for a tuple's next field, of type `ty[..len]`: the
/// compiler names the field's type, so the walk of `s`'s descriptor to
/// it is not made. The same `Slot::push` borrow/synchronization path is
/// retained, with the value marked and counted as there.
///
/// # Safety
///
/// `s` is a live tuple, `v` a live value of its next field's type, and
/// `ty` points to `len` bytes of the compiler's read-only descriptor of
/// that field's type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_field_push(s: *const PtSeq, v: u64, ty: *const u8, len: usize) {
    // SAFETY: guaranteed by the caller.
    let (s, ty): (_, &'static [u8]) =
        unsafe { (seq(s as u64), std::slice::from_raw_parts(ty, len)) };
    // A back-reference names its record's full type, as `slot` finds it.
    let ty = resolve(ty);
    s.items.push(v, |_, marked| store(ty, v, marked));
}

/// [`pt_obj_set`] for a field of type `ty[..len]`: the compiler names the
/// field's type, so the walk of `s`'s descriptor to it is not made. The
/// same `Slot::replace` borrow/synchronization path is retained, with
/// the new value marked and counted, and the old one dropped, as there.
///
/// # Safety
///
/// `s` is a live object whose field `k` exists and has `v`'s type, `v`
/// is live, and `ty` points to `len` bytes of the compiler's read-only
/// descriptor of that field's type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_field_set(s: *const PtSeq, k: i64, v: u64, ty: *const u8, len: usize) {
    // SAFETY: guaranteed by the caller.
    let (s, ty): (_, &'static [u8]) =
        unsafe { (seq(s as u64), std::slice::from_raw_parts(ty, len)) };
    // A back-reference names its record's full type, as `slot` finds it.
    let ty = resolve(ty);
    let old = s.items.replace(k, v, |marked| store(ty, v, marked));
    // Dropped after the borrow ends: freeing may reach other sequences.
    if let Some(old) = old {
        dec(ty, old);
    }
}

/// Field `i` of tuple, record or object `s`, a new reference, for a
/// field of type `ty[..len]`: the compiler names the field's type, so
/// the walk of `s`'s descriptor to it is not made. The compiler checked
/// the range, so there is no status to report. The same `Slot::get`
/// borrow/synchronization path is retained, the reference taken under
/// it as [`pt_seq_get`] takes it.
///
/// # Safety
///
/// `s` is a live tuple, record or object whose field `i` exists; `ty`
/// points to `len` bytes of the compiler's read-only descriptor of that
/// field's type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_field_get(s: *const PtSeq, i: i64, ty: *const u8, len: usize) -> u64 {
    // SAFETY: guaranteed by the caller.
    let (s, ty): (_, &'static [u8]) =
        unsafe { (seq(s as u64), std::slice::from_raw_parts(ty, len)) };
    // A back-reference names its record's full type, as `slot` finds it.
    let ty = resolve(ty);
    match s.items.get(i, |_, v| inc(ty, v)) {
        Some((_, v)) => v,
        // Bounds stay checked: a compiler bug ends the program here.
        None => crate::internal("a field out of range"),
    }
}

/// `list(s)`: a new list with `s`'s type and elements, each gaining a
/// reference (a shallow copy).
///
/// # Safety
///
/// `s` is a live list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_copy(s: *const PtSeq) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, 0);
    // Retained under the read borrow, so no writer can free one first.
    // Numbers, bools and `None`s have nothing to retain.
    let items = s.items.borrow();
    if !plain_only(s.desc) {
        items.iter().for_each(|v| inc(desc, *v));
    }
    // Into a freed list's buffer when this thread kept one.
    let copy = allocate(s.desc, Vec::new(), items.len(), 0);
    // SAFETY: `copy` was just made and is this call's alone.
    unsafe { seq(copy as u64) }
        .items
        .borrow_mut()
        .extend_from_slice(&items);
    copy
}

/// `s += t` on lists: appends `t`'s elements in order, each gaining a
/// reference. `t` may be `s`.
///
/// # Safety
///
/// `s` and `t` are live lists of one type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_extend(s: *const PtSeq, t: *const PtSeq) {
    // SAFETY: guaranteed by the caller.
    let (s, t) = unsafe { (seq(s as u64), seq(t as u64)) };
    if std::ptr::eq(s, t) {
        // A copy first, so `xs += xs` adds each element once.
        let items = t.items.borrow().clone();
        return push_all(s, &items);
    }
    // Two lists: `t` is read in place and appended whole, each element
    // marked and counted under the write borrow, as a push does it.
    let desc = slot(s.desc, 0);
    let from = t.items.borrow();
    let mut into = s.items.borrow_mut();
    let marked = into.is_marked();
    // Numbers, bools and `None`s are neither marked nor counted.
    if !plain_only(s.desc) {
        from.iter().for_each(|v| store(desc, *v, marked));
    }
    into.extend_from_slice(&from);
}

/// `s *= n` on a list: `n` copies of its elements in place, each copy
/// gaining a reference; none for `n <= 0`. 1, changing nothing, when too
/// large to allocate; else 0.
///
/// # Safety
///
/// `s` is a live list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_scale(s: *const PtSeq, n: i64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let n = usize::try_from(n).unwrap_or(0);
    if n == 0 {
        let old = std::mem::take(&mut *s.items.borrow_mut());
        // Dropped after the borrow ends: freeing may reach other sequences.
        let desc = slot(s.desc, 0);
        old.into_iter().for_each(|v| dec(desc, v));
        return 0;
    }
    // Repeated within the list itself: no snapshot to allocate, so only
    // the checked reservation can fail.
    let desc = slot(s.desc, 0);
    let mut items = s.items.borrow_mut();
    let len = items.len();
    if len == 0 || n == 1 {
        return 0;
    }
    let Some(more) = len.checked_mul(n - 1) else {
        return 1;
    };
    if items.try_reserve_exact(more).is_err() {
        return 1;
    }
    if plain_only(s.desc) {
        // Numbers, bools and `None`s are neither marked nor counted: the
        // slots are copied a stretch at a time, into the room reserved.
        scale_plain(&mut items, len, more);
        return 0;
    }
    let marked = items.is_marked();
    for k in (0..len).cycle().take(more) {
        let v = items[k];
        store(desc, v, marked);
        items.push(v);
    }
    0
}

/// Appends `more` slots to `items`, its first `len` repeated in order:
/// one slot is filled in, any more are copied from what is there
/// already, twice as many each time.
fn scale_plain(items: &mut Vec<u64>, len: usize, more: usize) {
    let end = len + more;
    if let [only] = items[..] {
        return items.resize(end, only);
    }
    while items.len() < end {
        // A whole number of repeats is there, so any stretch from the
        // start carries the pattern on.
        let take = items.len().min(end - items.len());
        items.extend_from_within(..take);
    }
}

/// Appends `items` to list `s`, each gaining a reference.
fn push_all(s: &PtSeq, items: &[u64]) {
    let desc = slot(s.desc, 0);
    items.iter().for_each(|&v| {
        s.items.push(v, |_, marked| store(desc, v, marked));
    });
}

/// `sum(s, start)` of a list, tuple or view of floats: CPython's
/// compensated sum ([`crate::fsum`], D57).
///
/// # Safety
///
/// `s` is a live list, tuple or view whose items are floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_fsum(s: *const PtSeq, start: f64) -> f64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let items = s.items.borrow();
    crate::fsum::fsum(start, items.iter().map(|&w| f64::from_bits(w)))
}

/// `sum(s, start)` of a list of ints; `*status` is 1, and the result 0,
/// when an addition overflows, as each addition of the loop it stands
/// for is checked.
///
/// # Safety
///
/// `s` is a live list whose items are ints, and `status` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_isum(s: *const PtSeq, start: i64, status: *mut u8) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let total = isum(start, &s.items.borrow());
    // SAFETY: guaranteed by the caller.
    unsafe { *status = u8::from(total.is_none()) };
    total.unwrap_or(0)
}

/// `min(s)` of a list of ints that is not empty; 0 for an empty one,
/// which generated code raises for before it asks.
///
/// # Safety
///
/// `s` is a live list whose items are ints.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_imin(s: *const PtSeq) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let items = s.items.borrow();
    items.iter().map(|v| *v as i64).min().unwrap_or(0)
}

/// `max(s)`, as [`pt_seq_imin`].
///
/// # Safety
///
/// `s` is a live list whose items are ints.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_imax(s: *const PtSeq) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let items = s.items.borrow();
    items.iter().map(|v| *v as i64).max().unwrap_or(0)
}

/// `start` and then each of `items`, added in order: `None` when an
/// addition overflows.
///
/// Small numbers are added without a check of each. When every item is
/// within 32 bits, there are fewer than 2^31 of them and `start` is
/// within 63 bits, no sum of `start` and the first few can overflow, so
/// one pass adds them and finds whether they were all small, which the
/// compiler turns into wide adds. Anything else is added an item at a
/// time, each addition checked.
fn isum(start: i64, items: &[u64]) -> Option<i64> {
    let (mut wide, mut sum) = (0_u64, 0_i64);
    for v in items {
        let x = *v as i64;
        // A negative number's bits, flipped: how wide either is.
        wide |= (x ^ (x >> 63)) as u64;
        sum = sum.wrapping_add(x);
    }
    let few = u32::try_from(items.len()).is_ok_and(|n| n < 1 << 31);
    if wide < 1 << 31 && few && start.unsigned_abs() < 1 << 62 {
        return start.checked_add(sum);
    }
    items
        .iter()
        .try_fold(start, |total, v| total.checked_add(*v as i64))
}

/// `len(s)`.
///
/// # Safety
///
/// `s` is a live sequence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_len(s: *const PtSeq) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let n = table::entries(s.desc, s.items.borrow().len());
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// `s[i]`, a new reference; `*status` is 1, and the result 0, when `i`
/// is out of range.
///
/// # Safety
///
/// `s` is a live sequence and `status` points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_get(s: *const PtSeq, i: i64, status: *mut u8) -> u64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let Some((_, v)) = s.items.get(i, |k, v| inc(slot(s.desc, k), v)) else {
        // SAFETY: guaranteed by the caller.
        unsafe { report(status, 1) };
        return 0;
    };
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, 0) };
    v
}

/// Makes the caller's reference `s` to a list a `for` loop's hold
/// (atomics cost A): it also holds a read borrow, so [`pt_seq_len_held`]
/// and [`pt_seq_get_held`] skip the borrow word. [`pt_seq_release_held`]
/// ends both. Ends the program if a writer holds `s`.
///
/// # Safety
///
/// `s` is a live list the caller holds a reference to.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_hold(s: *const PtSeq) -> *const PtSeq {
    // SAFETY: guaranteed by the caller.
    unsafe { seq(s as u64) }.items.hold();
    s
}

/// Ends a hold [`pt_seq_hold`] made: drops its borrow, then its
/// reference. Null is ignored.
///
/// # Safety
///
/// `s` is null or a hold the caller gives up.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_release_held(s: *mut PtSeq) {
    if s.is_null() {
        return;
    }
    // SAFETY: a live hold, by the caller's guarantee; the borrow is its.
    unsafe { seq(s as u64).items.unhold() };
    // SAFETY: the hold's reference, which the caller gives up.
    unsafe { pt_seq_dec(s) };
}

/// `len(s)` under a hold.
///
/// # Safety
///
/// `s` is a hold from [`pt_seq_hold`] that has not ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_len_held(s: *const PtSeq) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    // SAFETY: the caller's hold is a read borrow of `s.items`.
    let n = table::entries(s.desc, unsafe { s.items.held() }.len());
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// `s[i]` under a hold, as [`pt_seq_get`].
///
/// # Safety
///
/// `s` is a hold from [`pt_seq_hold`] that has not ended, and `status`
/// points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_get_held(s: *const PtSeq, i: i64, status: *mut u8) -> u64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    // SAFETY: the caller's hold is a read borrow of `s.items`.
    let items = unsafe { s.items.held() };
    let Some(k) = position(i, items.len()) else {
        // SAFETY: guaranteed by the caller.
        unsafe { report(status, 1) };
        return 0;
    };
    let v = items[k];
    // A number, bool or `None` owns no reference: its type is not
    // walked to for each step of a loop.
    if !plain_only(s.desc) {
        inc(slot(s.desc, k), v);
    }
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, 0) };
    v
}

/// `s[i]` under a hold, borrowed (atomics cost B): as
/// [`pt_seq_get_held`] without a reference of its own, so the element
/// is valid only while the hold lasts.
///
/// # Safety
///
/// `s` is a hold from [`pt_seq_hold`] that has not ended, and `status`
/// points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_item_held(s: *const PtSeq, i: i64, status: *mut u8) -> u64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    // SAFETY: the caller's hold is a read borrow of `s.items`.
    let items = unsafe { s.items.held() };
    let found = position(i, items.len()).map(|k| items[k]);
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, u8::from(found.is_none())) };
    found.unwrap_or(0)
}

/// `s[i]` under a hold, as [`pt_seq_get_held`], for an `i` the caller
/// found in range: at least 0 and under the length it took under this
/// hold, which no writer can change while the hold lasts. So there is
/// no status to report, and the caller's loop keeps the item in a
/// register where a status byte goes through memory at every step. The
/// index is still checked here: one out of range, which no caller
/// passes, reads as 0 and takes no reference.
///
/// # Safety
///
/// `s` is a hold from [`pt_seq_hold`] that has not ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_get_at_held(s: *const PtSeq, i: i64) -> u64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    // SAFETY: the caller's hold is a read borrow of `s.items`.
    let items = unsafe { s.items.held() };
    let Some((k, v)) = usize::try_from(i)
        .ok()
        .and_then(|k| Some((k, *items.get(k)?)))
    else {
        return 0;
    };
    if !plain_only(s.desc) {
        inc(slot(s.desc, k), v);
    }
    v
}

/// `s[i]` under a hold, borrowed, as [`pt_seq_item_held`], for an `i`
/// the caller found in range as [`pt_seq_get_at_held`]'s is; also that
/// function's read of a number, a bool or `None`, which owns no
/// reference, with no look at the list's type.
///
/// # Safety
///
/// `s` is a hold from [`pt_seq_hold`] that has not ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_item_at_held(s: *const PtSeq, i: i64) -> u64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    // SAFETY: the caller's hold is a read borrow of `s.items`.
    let items = unsafe { s.items.held() };
    let at = usize::try_from(i).ok().and_then(|k| items.get(k));
    at.copied().unwrap_or(0)
}

/// `s[i] = v` on a list: adds a reference to `v`'s target and drops the
/// old slot's. Gives 1, changing nothing, when `i` is out of range, else
/// 0.
///
/// # Safety
///
/// `s` is a live list and `v` a live value of its element type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_set(s: *const PtSeq, i: i64, v: u64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, 0);
    let Some(old) = s.items.replace(i, v, |marked| store(desc, v, marked)) else {
        return 1;
    };
    // Dropped after the borrow ends: freeing may reach other sequences.
    dec(desc, old);
    0
}

/// Ordinary integer-list read, selected by the compiler's monomorphic type.
/// Uses the same borrow and negative/bounds checks as [`pt_seq_get`].
/// Integers own no reference, so retaining a slot does no work.
///
/// # Safety
///
/// `s` is a live `list[int]` (descriptor exactly `li`) and `status` points
/// to a writable byte. This is an internal compiler/runtime contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_int_list_get(s: *const PtSeq, i: i64, status: *mut u8) -> u64 {
    // SAFETY: guaranteed by the caller, as for pt_seq_get.
    let s = unsafe { seq(s as u64) };
    let Some((_, v)) = s.items.get(i, |_, _| {}) else {
        // SAFETY: guaranteed by the caller.
        unsafe { report(status, 1) };
        return 0;
    };
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, 0) };
    v
}

/// `g[i][j + plus]` on a list of lists of numbers or bools: the
/// element, read under both lists' borrows with no reference to the
/// inner list taken, where two reads took one and dropped it (D345).
/// Each index is resolved and checked as [`pt_seq_get`] does its own,
/// in the order the two reads and the sum between them ran. `status`
/// is 0 for an element, 1 when `i` is out of range, 3 when `j + plus`
/// overflows and 2 when that sum is out of range; the result is then 0.
///
/// # Safety
///
/// `g` is a live list whose elements are lists of ints, floats or
/// bools, and `status` points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_get2(
    g: *const PtSeq,
    i: i64,
    j: i64,
    plus: i64,
    status: *mut u8,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let g = unsafe { seq(g as u64) };
    let found = item2(&g.items.borrow(), i, j, plus);
    // SAFETY: guaranteed by the caller.
    unsafe { report(status, found.err().unwrap_or(0)) };
    found.unwrap_or(0)
}

/// [`pt_seq_get2`] over the outer list's slots `rows`: the element, or
/// the status that says why there is none.
fn item2(rows: &[u64], i: i64, j: i64, plus: i64) -> Result<u64, u8> {
    let row = position(i, rows.len()).and_then(|k| rows.get(k));
    // SAFETY: an element of a live list of lists is a live list, and
    // stays one while the outer list is borrowed.
    let row = unsafe { seq(*row.ok_or(1)?) }.items.borrow();
    let j = j.checked_add(plus).ok_or(3)?;
    let at = position(j, row.len()).and_then(|k| row.get(k));
    at.copied().ok_or(2)
}

/// `g[i][j] = v` on a list `g` of lists of ints, floats or bools, by
/// one call: the row is found under `g`'s borrow and written in place,
/// with no reference to it taken. The result is 0 when the element is
/// stored, 1 when `i` is out of range and 2 when `j` is; a failed
/// store changes nothing.
///
/// # Safety
///
/// `g` is a live list whose elements are lists of ints, floats or
/// bools.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_set2(g: *const PtSeq, i: i64, j: i64, v: u64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let g = unsafe { seq(g as u64) };
    let rows = g.items.borrow();
    let Some(row) = position(i, rows.len()).and_then(|k| rows.get(k)) else {
        return 1;
    };
    // SAFETY: an element of a live list of lists is a live list, and
    // stays one while the outer list is borrowed.
    let row = unsafe { seq(*row) };
    match row.items.replace(j, v, |_| {}) {
        Some(_) => 0,
        None => 2,
    }
}

/// `g[i].append(v)` on a list `g` of lists of ints, floats or bools, by
/// one call: the row is found under `g`'s borrow and appended to, with
/// no reference to it taken. The result is 1, and nothing is appended,
/// when `i` is out of range; else 0.
///
/// # Safety
///
/// `g` is a live list whose elements are lists of ints, floats or
/// bools.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_push2(g: *const PtSeq, i: i64, v: u64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let g = unsafe { seq(g as u64) };
    let rows = g.items.borrow();
    let Some(row) = position(i, rows.len()).and_then(|k| rows.get(k)) else {
        return 1;
    };
    // SAFETY: an element of a live list of lists is a live list, and
    // stays one while the outer list is borrowed.
    unsafe { seq(*row) }.items.push(v, |_, _| {});
    0
}

/// `len(g[i])` on a list `g` of lists, by one call, with no reference
/// to the row taken: its length, or -1 when `i` is out of range.
///
/// # Safety
///
/// `g` is a live list whose elements are lists.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_len2(g: *const PtSeq, i: i64) -> i64 {
    // SAFETY: guaranteed by the caller.
    let g = unsafe { seq(g as u64) };
    let rows = g.items.borrow();
    let Some(row) = position(i, rows.len()).and_then(|k| rows.get(k)) else {
        return -1;
    };
    // SAFETY: as in `pt_seq_push2`.
    let n = unsafe { seq(*row) }.items.borrow().len();
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Ordinary integer-list store. A failed bounds check changes nothing.
/// The same `Slot::replace` borrow/synchronization path is retained;
/// integer slots need no retain, transitive marking or release.
///
/// # Safety
///
/// `s` is a live `list[int]` (descriptor exactly `li`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_int_list_set(s: *const PtSeq, i: i64, v: u64) -> u8 {
    // SAFETY: guaranteed by the caller, as for pt_list_set.
    let s = unsafe { seq(s as u64) };
    u8::from(s.items.replace(i, v, |_| {}).is_none())
}

/// [`pt_int_list_get`] for a `list[float]` or `list[bool]`: the same
/// read, under its own name so the integer entry keeps its one type.
///
/// # Safety
///
/// `s` is a live `list[float]` or `list[bool]` and `status` points to a
/// writable byte. This is an internal compiler/runtime contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_plain_list_get(s: *const PtSeq, i: i64, status: *mut u8) -> u64 {
    // SAFETY: guaranteed by the caller, as for pt_int_list_get.
    unsafe { pt_int_list_get(s, i, status) }
}

/// [`pt_int_list_set`] for a `list[float]` or `list[bool]`.
///
/// # Safety
///
/// `s` is a live `list[float]` or `list[bool]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_plain_list_set(s: *const PtSeq, i: i64, v: u64) -> u8 {
    // SAFETY: guaranteed by the caller, as for pt_int_list_set.
    unsafe { pt_int_list_set(s, i, v) }
}

/// Adds a reference. Null is ignored.
///
/// # Safety
///
/// `s` is null or a live sequence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_inc(s: *const PtSeq) {
    if s.is_null() {
        return;
    }
    // SAFETY: non-null, so live by the caller's guarantee.
    let s = unsafe { seq(s as u64) };
    s.rc.inc();
}

/// The one shared closure object of a def that captures nothing (D228):
/// `cell` is that def's zeroed static word, which holds the object once
/// made. Returns a new reference. The object is made on first use by
/// whichever thread gets there first (a compare-and-swap decides, the
/// loser frees its copy), holds one reference of its own that is never
/// released so no count reaches zero, is no collector candidate (it holds
/// nothing), and is left out of the debug leak count.
///
/// An over-release of the returned object anywhere frees the shared
/// object, a use-after-free the leak count cannot see (D271).
///
/// # Safety
/// `cell` points to a static, 8-aligned, zero-initialised word used only
/// through this function; `desc` is as for [`pt_seq_new`] and describes
/// a sequence of one int; `thunk` is the def's thunk address.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_static_closure(
    cell: *const AtomicU64,
    desc: *const u8,
    len: usize,
    thunk: u64,
) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let cell = unsafe { &*cell };
    let mut at = cell.load(Acquire);
    if at == 0 {
        // SAFETY: as for `pt_seq_new`; the object is not shared yet.
        let made = unsafe { pt_seq_new(desc, len, 1) };
        // SAFETY: `made` is live and not shared yet.
        unsafe {
            pt_seq_push(made, thunk);
            (*made).cyc = false;
        }
        // Marked before it is published, so every later count and slot
        // operation on it, from any thread, is atomic (D150). The
        // reference `pt_seq_new` gave is its own, which makes it permanent.
        // SAFETY: `desc` is `len` bytes of static data (caller).
        let desc: &'static [u8] = unsafe { std::slice::from_raw_parts(desc, len) };
        mark(desc, made as u64);
        crate::live_dec();
        match cell.compare_exchange(0, made as u64, AcqRel, Acquire) {
            Ok(_) => at = made as u64,
            Err(winner) => {
                // Lost the race: free ours, counted again so the free
                // balances, and use the winner's.
                crate::live_inc();
                // SAFETY: ours alone, holding its one reference.
                unsafe { pt_seq_dec(made) };
                at = winner;
            }
        }
    }
    // SAFETY: `at` is the live, never freed object.
    unsafe { (*(at as *const PtSeq)).rc.inc() };
    at as *mut PtSeq
}

/// Drops a reference, freeing the sequence and dropping its slots' at
/// zero. Null is ignored.
///
/// # Safety
///
/// `s` is null or a live sequence whose reference the caller gives up.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_dec(s: *mut PtSeq) {
    if s.is_null() {
        return;
    }
    // SAFETY: non-null, so live by the caller's guarantee.
    let plain = owns_nothing(unsafe { seq(s as u64) }.desc);
    // Most drops are not the last: nothing to free, no work list.
    if !drop_ref(s as u64) {
        return;
    }
    if plain {
        // Nothing it holds is counted, so nothing is queued: no work
        // list to fetch. One that is filled anyway is still freed.
        let mut none = Vec::new();
        free_one(s as u64, &mut none);
        return free_all(none);
    }
    with_todo(|todo| free_one(s as u64, todo));
}

/// Sorts list `s` in place by `<`, stably, as `sorted` does in `run`:
/// a merge sort that takes from the right only when it strictly beats
/// the left, so descending when `reverse` is set (D70), equal items
/// keeping their order either way.
///
/// # Safety
///
/// `s` is a live list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_sort(s: *const PtSeq, reverse: u8) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, 0);
    // One write borrow for the whole sort: a party rule 4 failed to keep
    // out conflicts rather than seeing the list empty mid-sort.
    let mut items = s.items.borrow_mut();
    if sort_total(desc, &mut items, reverse != 0) {
        return;
    }
    let taken = std::mem::take(&mut *items);
    *items = merge_sort(desc, taken, reverse != 0);
}

/// Sorts list `s` in place by `keys`, the key of each item at its place
/// (D335): stably by `<` of the keys, descending when `reverse` is set,
/// items of equal keys keeping their order either way. It is the order
/// a sort of `(key, place)` pairs gave, a NaN key included, with no
/// pair made. Lists of unlike lengths are left alone.
///
/// # Safety
///
/// `s` and `keys` are live lists, and no other borrow of `s` is held.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_sort_by(s: *const PtSeq, keys: *const PtSeq, reverse: u8) {
    // SAFETY: guaranteed by the caller.
    let (s, keys) = unsafe { (seq(s as u64), seq(keys as u64)) };
    let desc = slot(keys.desc, 0);
    let mut items = s.items.borrow_mut();
    let keys = keys.items.borrow();
    if items.len() != keys.len() {
        return;
    }
    let mut places: Vec<u64> = (0..items.len() as u64).collect();
    let reverse = reverse != 0;
    if !place_total(desc, &keys, &mut places, reverse) {
        let order = |a: u64, b: u64| cmp(desc, keys[a as usize], keys[b as usize]);
        places = merge_sort_by(places, reverse, &order);
    }
    for place in places.iter_mut() {
        *place = items[*place as usize];
    }
    items.copy_from_slice(&places);
}

/// [`sort_total`] for `places`, which index `keys` of type `desc`: put
/// in the order of their keys, when that type is totally ordered.
fn place_total(desc: &'static [u8], keys: &[u64], places: &mut [u64], reverse: bool) -> bool {
    if keys.len() >= BY_BYTES_MIN && place_by_one(desc, keys, places, reverse) {
        return true;
    }
    if let Some(wholes) = whole_keys(desc, keys) {
        let fields = whole_fields(desc).map_or(1, <[u8]>::len);
        match keys.len() >= BY_BYTES_MIN {
            true => sort_by_columns(&wholes, fields, places, reverse),
            false => sort_through(places, reverse, &|a, b| {
                wholes[a as usize].cmp(&wholes[b as usize])
            }),
        }
        return true;
    }
    match kind(desc) {
        // SAFETY: string slots hold live strings.
        Kind::Str => sort_through(places, reverse, &|a, b| unsafe {
            let (a, b) = (keys[a as usize], keys[b as usize]);
            text(a).as_bytes().cmp(text(b).as_bytes())
        }),
        _ if totally_ordered(desc) => sort_through(places, reverse, &|a, b| {
            cmp(desc, keys[a as usize], keys[b as usize]).unwrap_or(Ordering::Equal)
        }),
        _ => return false,
    }
    true
}

/// [`place_total`] for keys that are each one int, bool or float, with
/// no NaN among them: the column [`sort_by_columns`] would copy out of
/// a table of whole keys is made straight from the keys, a word a key
/// where the table is [`WHOLE_MAX`] words. `places` come in order, as a
/// keyed sort's do.
fn place_by_one(desc: &'static [u8], keys: &[u64], places: &mut [u64], reverse: bool) -> bool {
    let Some(ty) = desc.first().filter(|ty| matches!(ty, b'i' | b'b' | b'f')) else {
        return false;
    };
    debug_assert!(places.iter().enumerate().all(|(i, p)| *p == i as u64));
    let flip = match reverse {
        true => !(1 << 63),
        false => 1 << 63,
    };
    let mut column = Vec::with_capacity(keys.len());
    let mut rising = true;
    let mut last = 0;
    for key in keys {
        let Some(whole) = whole_slot(*ty, *key) else {
            return false;
        };
        let word = whole as u64 ^ flip;
        rising &= last <= word;
        last = word;
        column.push(word);
    }
    if !rising {
        sort_pairs(&mut column, places);
    }
    true
}

/// Each of `keys`, of type `desc`, as the ints that order as it does
/// ([`whole_key`]): for an int, a bool, a float or a tuple of those.
/// `None` for any other type, and when a key holds a NaN.
fn whole_keys(desc: &'static [u8], keys: &[u64]) -> Option<Vec<[i64; WHOLE_MAX]>> {
    let ty = *desc.first()?;
    let fields = whole_fields(desc);
    if fields.is_none() && !matches!(ty, b'i' | b'b' | b'f') {
        return None;
    }
    let mut wholes = Vec::with_capacity(keys.len());
    for key in keys {
        wholes.push(match fields {
            // SAFETY: the keys are live tuples of type `desc`.
            Some(fields) => unsafe { whole_key(fields, *key) }?,
            None => [whole_slot(ty, *key)?, 0, 0, 0],
        });
    }
    Some(wholes)
}

/// Whether every two values of type `desc` are ordered: ints, bools and
/// strings, and the lists and tuples made of those. A float's NaN is
/// unordered, so a float anywhere inside makes the type not total.
fn totally_ordered(desc: &'static [u8]) -> bool {
    match kind(desc) {
        Kind::Int | Kind::Bool | Kind::Str => true,
        Kind::List => totally_ordered(slot(desc, 0)),
        Kind::Tuple => {
            let fields = usize::from(desc.get(1).copied().unwrap_or(0));
            Slots::new(desc).take(fields).all(totally_ordered)
        }
        _ => false,
    }
}

/// The field types of tuple type `desc` when each is an int, a bool, a
/// string or `None`: one byte a field, read straight off the descriptor.
fn flat_fields(desc: &[u8]) -> Option<&[u8]> {
    let [b't', n, rest @ ..] = desc else {
        return None;
    };
    let fields = rest.get(..usize::from(*n))?;
    (fields
        .iter()
        .all(|ty| matches!(ty, b'i' | b'b' | b's' | b'n')))
    .then_some(fields)
}

/// The most fields of a tuple that [`whole_key`] copies out.
const WHOLE_MAX: usize = 4;

/// The field types of tuple type `desc` when it has at most
/// [`WHOLE_MAX`] fields, each an int, a bool, `None` or a float: its
/// order is the order of its [`whole_key`], field by field as ints.
fn whole_fields(desc: &[u8]) -> Option<&[u8]> {
    let [b't', n, rest @ ..] = desc else {
        return None;
    };
    let fields = rest.get(..usize::from(*n))?;
    let whole = fields.len() <= WHOLE_MAX
        && (fields.iter()).all(|ty| matches!(ty, b'i' | b'b' | b'n' | b'f'));
    whole.then_some(fields)
}

/// A float's bits as the int that orders as it does (a negative one's
/// magnitude bits flipped), and back: for a float that is no NaN.
fn float_key(bits: u64) -> u64 {
    match (bits as i64) < 0 {
        true => bits ^ (i64::MAX as u64),
        false => bits,
    }
}

/// The fields of a [`whole_fields`] tuple, as ints that order as the
/// fields do; `None` is 0, as is every field the tuple lacks, and `-0.0`
/// is `0.0`, which it equals. `None` for a tuple that holds a NaN, which
/// nothing orders.
///
/// # Safety
///
/// `t` is a live tuple with those `fields`.
unsafe fn whole_key(fields: &[u8], t: u64) -> Option<[i64; WHOLE_MAX]> {
    let mut key = [0; WHOLE_MAX];
    // SAFETY: guaranteed by the caller.
    let slots = unsafe { seq(t) }.items.borrow();
    for ((to, from), ty) in key.iter_mut().zip(slots.iter()).zip(fields) {
        *to = whole_slot(*ty, *from)?;
    }
    Some(key)
}

/// A slot of type byte `ty` as the int that orders as it does: `-0.0`
/// is `0.0`, which it equals, and a NaN, which nothing orders, is `None`.
fn whole_slot(ty: u8, v: u64) -> Option<i64> {
    match ty {
        b'f' if f64::from_bits(v).is_nan() => None,
        b'f' if f64::from_bits(v) == 0.0 => Some(0),
        b'f' => Some(float_key(v) as i64),
        _ => Some(v as i64),
    }
}

/// Orders tuples `a` and `b` of [`flat_fields`] `fields` as `<` does:
/// by their first unequal field; strings by code point, which their
/// UTF-8 bytes order alike.
///
/// # Safety
///
/// `a` and `b` are live tuples with those fields.
unsafe fn flat_cmp(fields: &[u8], a: u64, b: u64) -> Ordering {
    // SAFETY: guaranteed by the caller.
    let (a, b) = unsafe { (seq(a).items.borrow(), seq(b).items.borrow()) };
    // A plain loop, as in the sorts below: each adapter and closure of
    // an iterator chain is a function of its own in an unoptimized
    // runtime, and the size bound (D137) counts them.
    for (at, ty) in fields.iter().enumerate() {
        let (x, y) = (a[at], b[at]);
        let order = match ty {
            // SAFETY: a string field holds a live string.
            b's' => unsafe { text(x).as_bytes().cmp(text(y).as_bytes()) },
            b'n' => Ordering::Equal,
            _ => (x as i64).cmp(&(y as i64)),
        };
        if order.is_ne() {
            return order;
        }
    }
    Ordering::Equal
}

/// Sorts `items` in place when their type `desc` is totally ordered
/// ([`totally_ordered`]), and says whether it did. Equal items keep
/// their order, as [`merge_sort`] keeps it, also when reversed. Any
/// other type stays with [`merge_sort`], which asks no total order.
///
/// Each closure handed to the standard sort makes its own copy of that
/// sort in every program that links a sort, which is what the size bound
/// on a native binary (D137) counts, about 30 KB each with a debug
/// runtime. So every order goes through [`sort_through`], the
/// runtime's own merge sort: one copy, a call per compare.
fn sort_total(desc: &'static [u8], items: &mut [u64], reverse: bool) -> bool {
    match kind(desc) {
        // A bool slot is 0 or 1, which orders as an int does.
        Kind::Int | Kind::Bool if items.len() >= BY_BYTES_MIN => sort_ints(items, reverse),
        Kind::Int | Kind::Bool => sort_through(items, reverse, &|a, b| (a as i64).cmp(&(b as i64))),
        // A NaN is unordered with everything, so `<` is no total order
        // over a list that holds one: that list keeps the merge sort.
        Kind::Float if items.iter().any(|v| f64::from_bits(*v).is_nan()) => return false,
        Kind::Float => sort_floats(items, reverse),
        Kind::Str if items.len() >= BY_HEADS_MIN => sort_strs(items, reverse),
        // SAFETY: string slots hold live strings.
        Kind::Str => sort_through(items, reverse, &|a, b| unsafe {
            text(a).as_bytes().cmp(text(b).as_bytes())
        }),
        // A short tuple of ints, bools, floats and `None`s, as a keyed sort
        // makes of each key and its place: the fields are copied out once and
        // the places sorted by them, so no compare reads a tuple.
        Kind::Tuple if whole_fields(desc).is_some() => {
            let types = whole_fields(desc).unwrap_or_default();
            let mut keys = Vec::with_capacity(items.len());
            let mut places = Vec::with_capacity(items.len());
            for (place, t) in items.iter().enumerate() {
                // SAFETY: the items are live tuples of type `desc`.
                let Some(key) = (unsafe { whole_key(types, *t) }) else {
                    // A NaN: no total order, so the merge sort's.
                    return false;
                };
                keys.push(key);
                places.push(place as u64);
            }
            let fields = types.len();
            match items.len() >= BY_BYTES_MIN {
                true => sort_by_columns(&keys, fields, &mut places, reverse),
                false => sort_through(&mut places, reverse, &|a, b| {
                    keys[a as usize].cmp(&keys[b as usize])
                }),
            }
            for place in places.iter_mut() {
                *place = items[*place as usize];
            }
            items.copy_from_slice(&places);
        }
        // A tuple of ints, bools, strings and `None`s: field by field,
        // no walk.
        Kind::Tuple if flat_fields(desc).is_some() => {
            let fields = flat_fields(desc).unwrap_or_default();
            // SAFETY: the items are live tuples of type `desc`.
            sort_through(items, reverse, &|a, b| unsafe { flat_cmp(fields, a, b) });
        }
        // Lists and tuples of the above: `cmp` orders every pair, so
        // the equal it would stand for is never taken.
        _ if totally_ordered(desc) => {
            sort_through(items, reverse, &|a, b| {
                cmp(desc, a, b).unwrap_or(Ordering::Equal)
            });
        }
        _ => return false,
    }
    true
}

/// Sorts float slots, none a NaN, by `<`. Floats order as their bits do
/// once a negative one's magnitude bits are flipped, so a long list is
/// sorted as ints are ([`sort_ints`]), by bytes with no compare; `-0.0`
/// equals `0.0` but has other bits, so a list holding one, or a short
/// one, is sorted by comparing, which keeps equal items in their order.
fn sort_floats(items: &mut [u64], reverse: bool) {
    let by_value = |a: u64, b: u64| {
        let (a, b) = (f64::from_bits(a), f64::from_bits(b));
        a.partial_cmp(&b).unwrap_or(Ordering::Equal)
    };
    let minus_zero = (-0.0f64).to_bits();
    if items.len() < BY_BYTES_MIN || items.contains(&minus_zero) {
        return sort_through(items, reverse, &by_value);
    }
    items.iter_mut().for_each(|v| *v = float_key(*v));
    sort_ints(items, reverse);
    items.iter_mut().for_each(|v| *v = float_key(*v));
}

/// From this many ints on, a list of them is sorted by bytes
/// ([`sort_ints`]): under it the counting costs more than comparing.
const BY_BYTES_MIN: usize = 256;

/// Sorts int (or bool) slots by their bytes, the low byte first, each
/// pass keeping the order the one before left: no compare, so no
/// mispredicted branch, which is most of what sorting random ints by
/// comparing costs. An int's slot is its value, so the slots are the
/// keys: the sign bit is flipped for the sort so that negative ints come
/// first, and every bit when `reverse`, and flipped back after. Equal
/// ints are one slot value, so their order cannot show.
fn sort_ints(items: &mut [u64], reverse: bool) {
    let flip = match reverse {
        true => !(1 << 63),
        false => 1 << 63,
    };
    for v in items.iter_mut() {
        *v ^= flip;
    }
    let counts = byte_counts(items);
    let mut spare = vec![0_u64; items.len()];
    let (mut from, mut to) = (&mut *items, &mut spare[..]);
    let mut moved = false;
    for (byte, count) in counts.iter().enumerate() {
        // A byte every slot shares orders nothing.
        let Some(count) = count else {
            continue;
        };
        spread(from, to, byte, count);
        (from, to) = (to, from);
        moved = !moved;
    }
    if moved {
        to.copy_from_slice(from);
    }
    for v in items.iter_mut() {
        *v ^= flip;
    }
}

/// Sorts `places`, which index `keys`, by the first `fields` fields of
/// their keys, the last field first, each field by its bytes and each
/// pass keeping the order the one before left, so the first field
/// decides and equal keys keep their order (the other way round when
/// `reverse`, as [`sort_ints`] has it). A field already in order is
/// left alone: in a keyed sort the last field is each item's place,
/// which comes in order, so only the key itself is sorted.
fn sort_by_columns(keys: &[[i64; WHOLE_MAX]], fields: usize, places: &mut [u64], reverse: bool) {
    let flip = match reverse {
        true => !(1 << 63),
        false => 1 << 63,
    };
    let mut column = vec![0_u64; places.len()];
    for field in (0..fields).rev() {
        let mut rising = true;
        let mut last = 0;
        for (to, place) in column.iter_mut().zip(places.iter()) {
            *to = keys[*place as usize][field] as u64 ^ flip;
            rising &= last <= *to;
            last = *to;
        }
        if !rising {
            sort_pairs(&mut column, places);
        }
    }
}

/// Sorts `keys` by their bytes as [`sort_ints`] does, moving each slot
/// of `with` along with its key.
fn sort_pairs(keys: &mut [u64], with: &mut [u64]) {
    let counts = byte_counts(keys);
    // Copies, not zeroes: every pass writes all of both, and two
    // zeroed lists cost more to get than the copies do. One, for
    // [`sort_ints`], does not.
    let (mut spare_keys, mut spare_with) = (keys.to_vec(), with.to_vec());
    let (mut from, mut to) = (
        (&mut *keys, &mut *with),
        (&mut spare_keys[..], &mut spare_with[..]),
    );
    let mut moved = false;
    for (byte, count) in counts.iter().enumerate() {
        let Some(count) = count else {
            continue;
        };
        let mut next = starts(count);
        for (key, slot) in from.0.iter().zip(from.1.iter()) {
            let at = &mut next[byte_of(*key, byte)];
            to.0[*at] = *key;
            to.1[*at] = *slot;
            *at += 1;
        }
        (from, to) = (to, from);
        moved = !moved;
    }
    if moved {
        to.0.copy_from_slice(from.0);
        to.1.copy_from_slice(from.1);
    }
}

/// Where the slots with each byte value start, given how many have it.
fn starts(count: &[usize; 256]) -> [usize; 256] {
    let mut next = [0_usize; 256];
    let mut total = 0;
    for (at, n) in next.iter_mut().zip(count) {
        *at = total;
        total += n;
    }
    next
}

/// The most differing bytes [`byte_counts`] counts a pass each: past
/// it one pass over the keys counts all eight, which reads them once.
const BYTES_APART: u32 = 2;

/// For each byte of `keys` that is not the same in all of them, how
/// many keys have each value there. A byte they all share orders
/// nothing and is not counted: of the eight, a list's ints usually
/// differ in one or two, and those are counted alone.
fn byte_counts(keys: &[u64]) -> [Option<[usize; 256]>; 8] {
    let first = keys.first().copied().unwrap_or(0);
    let differs = keys.iter().fold(0, |all, v| all | (v ^ first));
    let differing = |byte: usize| byte_of(differs, byte) != 0;
    let mut counts = [None; 8];
    if (0..8).filter(|byte| differing(*byte)).count() as u32 > BYTES_APART {
        let mut seen = [[0_usize; 256]; 8];
        for v in keys {
            for (byte, seen) in seen.iter_mut().enumerate() {
                seen[byte_of(*v, byte)] += 1;
            }
        }
        for (byte, count) in counts.iter_mut().enumerate() {
            *count = differing(byte).then_some(seen[byte]);
        }
        return counts;
    }
    for (byte, count) in counts.iter_mut().enumerate() {
        if !differing(byte) {
            continue;
        }
        let mut seen = [0_usize; 256];
        for v in keys {
            seen[byte_of(*v, byte)] += 1;
        }
        *count = Some(seen);
    }
    counts
}

/// Byte `byte` of `v`, counted from the low end.
fn byte_of(v: u64, byte: usize) -> usize {
    (v >> (8 * byte)) as usize & 0xff
}

/// Copies `from` into `to` in the order of each slot's byte `byte`,
/// slots that share one keeping their order; `count` says how many
/// slots have each value there.
fn spread(from: &[u64], to: &mut [u64], byte: usize, count: &[usize; 256]) {
    let mut next = starts(count);
    for v in from {
        let at = &mut next[byte_of(*v, byte)];
        to[*at] = *v;
        *at += 1;
    }
}

/// The fewest strings sorted by their heads ([`sort_strs`]): under it
/// the two lists that takes cost more than they save.
const BY_HEADS_MIN: usize = 32;

/// Sorts the live strings `items` by their text, as [`sort_through`]
/// with a compare of the texts does. Each text's first eight bytes are
/// copied out once, as one number that orders as they do, and the places
/// are sorted by those: two texts are read only when their heads are the
/// same, where every compare would read both through their pointers.
fn sort_strs(items: &mut [u64], reverse: bool) {
    // SAFETY: string slots hold live strings.
    let texts: Vec<&[u8]> = items
        .iter()
        .map(|s| unsafe { text(*s) }.as_bytes())
        .collect();
    let heads: Vec<u64> = texts.iter().map(|t| head(t)).collect();
    let mut places: Vec<u64> = (0..items.len() as u64).collect();
    sort_through(&mut places, reverse, &|a, b| {
        let (a, b) = (a as usize, b as usize);
        heads[a].cmp(&heads[b]).then_with(|| texts[a].cmp(texts[b]))
    });
    for place in places.iter_mut() {
        *place = items[*place as usize];
    }
    items.copy_from_slice(&places);
}

/// The first eight bytes of `text` as a number that orders as they do,
/// a shorter text filled out with zeros: heads that differ order their
/// texts, since a text sorts before any it starts.
fn head(text: &[u8]) -> u64 {
    let mut bytes = [0; 8];
    let n = text.len().min(8);
    bytes[..n].copy_from_slice(&text[..n]);
    u64::from_be_bytes(bytes)
}

/// A stretch shorter than this is put in order by insertion before any
/// merge: under it, moving slots along beats merging them.
const RUN: usize = 24;

/// Sorts `items` by `order`, reversed when `reverse`, keeping equal
/// items in their order: stretches already in order are found
/// ([`next_run`]), then merged two at a time until one is left, so a
/// list already sorted, either way round, costs one pass.
fn sort_through(items: &mut [u64], reverse: bool, order: &dyn Fn(u64, u64) -> Ordering) {
    // Whether `a` may not stay before `b`.
    let after = |a: u64, b: u64| match reverse {
        true => order(a, b) == Ordering::Less,
        false => order(a, b) == Ordering::Greater,
    };
    let mut ends = Vec::new();
    let mut at = 0;
    while at < items.len() {
        at = next_run(items, at, &after);
        ends.push(at);
    }
    let mut spare = Vec::with_capacity(items.len() / 2 + 1);
    while ends.len() > 1 {
        ends = merge_pairs(items, &ends, &mut spare, &after);
    }
}

/// Puts the stretch of `items` that starts at `from` in order and gives
/// its end: as far as the slots already rise, or fall (then turned
/// round, which moves no equal slots, a fall being strict), and on to
/// [`RUN`] slots by insertion when that is shorter.
fn next_run(items: &mut [u64], from: usize, after: &impl Fn(u64, u64) -> bool) -> usize {
    let len = items.len();
    let mut end = from + 1;
    let falls = end < len && after(items[from], items[end]);
    while end < len && after(items[end - 1], items[end]) == falls {
        end += 1;
    }
    if falls {
        items[from..end].reverse();
    }
    let wanted = len.min(from + RUN);
    for next in end..wanted {
        let v = items[next];
        let mut hole = next;
        while hole > from && after(items[hole - 1], v) {
            items[hole] = items[hole - 1];
            hole -= 1;
        }
        items[hole] = v;
    }
    end.max(wanted)
}

/// Merges each two neighbouring stretches of `items`, which end at
/// `ends`, and gives the ends of the merged ones.
fn merge_pairs(
    items: &mut [u64],
    ends: &[usize],
    spare: &mut Vec<u64>,
    after: &impl Fn(u64, u64) -> bool,
) -> Vec<usize> {
    let mut merged = Vec::with_capacity(ends.len() / 2 + 1);
    let mut from = 0;
    for pair in ends.chunks(2) {
        if let [mid, end] = *pair {
            merge(&mut items[from..end], mid - from, spare, after);
        }
        from = pair[pair.len() - 1];
        merged.push(from);
    }
    merged
}

/// Merges `items[..mid]` and `items[mid..]`, each in order, in place:
/// the shorter-lived left part waits in `spare`. A right slot goes
/// first only when the left one may not stay before it, so equal slots
/// keep their order.
fn merge(items: &mut [u64], mid: usize, spare: &mut Vec<u64>, after: &impl Fn(u64, u64) -> bool) {
    if !after(items[mid - 1], items[mid]) {
        return;
    }
    spare.clear();
    spare.extend_from_slice(&items[..mid]);
    let (mut left, mut right, mut out) = (0, mid, 0);
    while left < spare.len() && right < items.len() {
        let take_right = after(spare[left], items[right]);
        items[out] = match take_right {
            true => items[right],
            false => spare[left],
        };
        right += usize::from(take_right);
        left += usize::from(!take_right);
        out += 1;
    }
    let rest = spare.len() - left;
    items[out..out + rest].copy_from_slice(&spare[left..]);
}

/// Reverses list `s` in place: `map`'s results, made in order and taken
/// from the end ([`crate::task::pt_results_next`]).
///
/// # Safety
///
/// `s` is a live list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_reverse(s: *const PtSeq) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    s.items.borrow_mut().reverse();
}

/// Removes and gives `s`'s last slot, with the reference it held.
pub(crate) fn pop(s: &PtSeq) -> Option<u64> {
    s.items.borrow_mut().pop()
}

/// Removes every slot of `s`, giving them with their references.
pub(crate) fn take_all(s: &PtSeq) -> Vec<u64> {
    std::mem::take(&mut *s.items.borrow_mut())
}

fn merge_sort(desc: &[u8], items: Vec<u64>, reverse: bool) -> Vec<u64> {
    merge_sort_by(items, reverse, &|a, b| cmp(desc, a, b))
}

/// [`merge_sort`] by `order`, which may leave two slots unordered.
fn merge_sort_by(
    mut items: Vec<u64>,
    reverse: bool,
    order: &dyn Fn(u64, u64) -> Option<Ordering>,
) -> Vec<u64> {
    if items.len() < 2 {
        return items;
    }
    let right = items.split_off(items.len() / 2);
    let left = merge_sort_by(items, reverse, order);
    let right = merge_sort_by(right, reverse, order);
    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut left, mut right) = (left.into_iter().peekable(), right.into_iter().peekable());
    while let (Some(l), Some(r)) = (left.peek(), right.peek()) {
        let (a, b) = if reverse { (*l, *r) } else { (*r, *l) };
        let next = match order(a, b) {
            Some(Ordering::Less) => right.next(),
            _ => left.next(),
        };
        out.extend(next);
    }
    out.extend(left);
    out.extend(right);
    out
}

/// `a == b`.
///
/// # Safety
///
/// `a` and `b` are live sequences (or ranges) of one type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_eq(a: *const PtSeq, b: *const PtSeq) -> u8 {
    // SAFETY: guaranteed by the caller.
    let desc = unsafe { seq(a as u64) }.desc;
    u8::from(eq(desc, a as u64, b as u64))
}

/// Orders `a` and `b`: -1, 0 or 1, or 2 when unordered (a NaN decides).
///
/// # Safety
///
/// `a` and `b` are live sequences of one type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_seq_cmp(a: *const PtSeq, b: *const PtSeq) -> i64 {
    // SAFETY: guaranteed by the caller.
    match unsafe { seq_cmp(seq(a as u64), seq(b as u64)) } {
        Some(Ordering::Less) => -1,
        Some(Ordering::Equal) => 0,
        Some(Ordering::Greater) => 1,
        None => 2,
    }
}

/// Whether a slot of type `desc` equals `v`, as `==` has it. Two ints or
/// bools are equal exactly when their slots are, so a search for one
/// compares slots and walks no type; a search for a string reads its
/// text once and compares each slot's bytes with it.
///
/// # Safety
///
/// `v`, and every slot the result is called on, is a live value of type
/// `desc`, for as long as the result is used.
unsafe fn equal_to(desc: &'static [u8], v: u64) -> impl Fn(&u64) -> bool {
    let kind = kind(desc);
    let wanted: &[u8] = match kind {
        // SAFETY: a string slot holds a live string.
        Kind::Str => unsafe { pstr::borrow(v as *const PtStr) }.bytes(),
        _ => &[],
    };
    move |x| match kind {
        Kind::Int | Kind::Bool => *x == v,
        Kind::Float => f64::from_bits(*x) == f64::from_bits(v),
        // SAFETY: as above; one object is one text.
        Kind::Str => *x == v || unsafe { pstr::borrow(*x as *const PtStr) }.bytes() == wanted,
        _ => eq(desc, *x, v),
    }
}

/// `v in s` on a list.
///
/// # Safety
///
/// `s` is a live list and `v` a live value of its element type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_contains(s: *const PtSeq, v: u64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, 0);
    // SAFETY: `v` and the items are live values of the element type.
    u8::from(s.items.borrow().iter().any(unsafe { equal_to(desc, v) }))
}

/// `s.insert(i, v)` on a list: `i` counts from the end when negative,
/// and one past either end clamps, as in CPython; `v` gains a reference.
///
/// # Safety
///
/// `s` is a live list and `v` a live value of its element type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_insert(s: *const PtSeq, i: i64, v: u64) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, 0);
    mark_stored(s, desc, v);
    inc(desc, v);
    let mut items = s.items.borrow_mut();
    let len = i64::try_from(items.len()).unwrap_or(i64::MAX);
    let at = if i < 0 { i.saturating_add(len) } else { i };
    let at = usize::try_from(at.clamp(0, len)).unwrap_or(0);
    items.insert(at, v);
}

/// Removes item `i` of list `s`, dropping its reference; lowering keeps
/// `i` in range (an `i` out of range changes nothing).
///
/// # Safety
///
/// `s` is a live list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_remove(s: *const PtSeq, i: i64) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let old = {
        let mut items = s.items.borrow_mut();
        position(i, items.len()).map(|k| items.remove(k))
    };
    // Dropped after the borrow ends: freeing may reach other sequences.
    if let Some(old) = old {
        dec(slot(s.desc, 0), old);
    }
}

/// The first position of an item of list `s` `==` to `v`, or -1. With
/// `raise` set, `s.index(v)`: a missing `v` raises CPython's `ValueError`
/// naming it at the site instead (D71).
///
/// # Safety
///
/// `s` is a live list, `v` a live value of its element type, and the
/// site's words as [`crate::os::site`] takes them.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // The site's four words, as `pt_str_find` takes them.
pub unsafe extern "C" fn pt_list_index(
    s: *const PtSeq,
    v: u64,
    raise: u8,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, 0);
    // SAFETY: `v` and the items are live values of the element type.
    let found = s
        .items
        .borrow()
        .iter()
        .position(unsafe { equal_to(desc, v) });
    if let Some(at) = found {
        return i64::try_from(at).unwrap_or(i64::MAX);
    }
    if raise != 0 {
        // SAFETY: guaranteed by the caller.
        let site = unsafe { crate::os::site(head, head_len, tail, tail_len) };
        let mut shown = String::new();
        if repr(desc, v, &mut shown).is_err() {
            site.fail(crate::exc::TOO_DEEP);
        }
        site.raise_text(crate::exc::VALUE_ERROR, format!("{shown} is not in list"));
    }
    -1
}

/// `s.count(v)` on a list: how many items are `==` to `v`.
///
/// # Safety
///
/// `s` is a live list and `v` a live value of its element type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_count(s: *const PtSeq, v: u64) -> i64 {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { seq(s as u64) };
    let desc = slot(s.desc, 0);
    // SAFETY: `v` and the items are live values of the element type.
    let same = unsafe { equal_to(desc, v) };
    let n = s.items.borrow().iter().filter(|x| same(x)).count();
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Python's `repr` of sequence (or range) `s`.
///
/// # Safety
///
/// `s` is a live sequence.
pub(crate) unsafe fn shown(s: *const PtSeq) -> Result<String, TooDeep> {
    let mut out = String::new();
    // SAFETY: guaranteed by the caller.
    repr(unsafe { seq(s as u64) }.desc, s as u64, &mut out)?;
    Ok(out)
}

/// The bounds of range `r`.
///
/// # Safety
///
/// `r` is a live range.
pub(crate) unsafe fn range_fields(r: *const PtSeq) -> Range {
    // SAFETY: guaranteed by the caller.
    let items = unsafe { seq(r as u64) }.items.borrow();
    let at = |k: usize| items.get(k).map_or(0, |v| *v as i64);
    Range {
        start: at(0),
        stop: at(1),
        step: at(2),
    }
}

/// Writes Python's `repr` of `s`, as `print` does. The compiler renders
/// a value that may hold an exception with [`pt_str_from_seq`] first,
/// so `s` never nests too deep.
///
/// # Safety
///
/// `s` is a live sequence holding no exception.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_write_seq(s: *const PtSeq) {
    // SAFETY: guaranteed by the caller.
    match unsafe { shown(s) } {
        Ok(text) => crate::write(text.as_bytes()),
        Err(TooDeep) => crate::internal("an exception printed without being rendered first"),
    }
}

/// `str(s)`, a new string; null when it nests deeper than `run` allows.
///
/// # Safety
///
/// `s` is a live sequence.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_str_from_seq(s: *const PtSeq) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    match unsafe { shown(s) } {
        Ok(text) => pstr::into_ptr(PtStr::new(text.into())),
        Err(TooDeep) => std::ptr::null_mut(),
    }
}

/// Fresh shallow list slice. Retain elements while the source is guarded.
///
/// # Safety
/// `s` is a live list; `step` is nonzero (checked at the source site).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_slice(
    s: *const PtSeq,
    start: i64,
    stop: i64,
    step: i64,
    present: i64,
) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller, following pt_list_copy.
    let s = unsafe { seq(s as u64) };
    let items = s.items.borrow();
    let indices = crate::slice::indices(
        items.len(),
        (present & 1 != 0).then_some(start),
        (present & 2 != 0).then_some(stop),
        step,
    );
    let desc = slot(s.desc, 0);
    // How many slots are selected, known without walking them.
    let count = indices.as_ref().map_or(0, ExactSizeIterator::len);
    let all = indices.into_iter().flatten();
    // A step of one selects one run of slots, copied whole; any other
    // gathers its slots one by one.
    let run = match (step, all.clone().next()) {
        (1, Some(first)) => items.get(first..first + count),
        _ => None,
    };
    // Numbers, bools and `None`s are not counted.
    let counted = !matches!(desc, [b'i' | b'f' | b'b' | b'n']);
    // Into a freed list's buffer, when this thread kept one.
    gathered(s.desc, |selected| {
        match run {
            Some(run) => selected.extend_from_slice(run),
            None => selected.extend(all.map(|k| items[k])),
        }
        if counted {
            selected.iter().for_each(|v| inc(desc, *v));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_are_summed_as_one_checked_addition_after_another() {
        let slots = |xs: &[i64]| xs.iter().map(|x| *x as u64).collect::<Vec<u64>>();
        let checked =
            |start: i64, xs: &[i64]| xs.iter().try_fold(start, |total, x| total.checked_add(*x));
        let (max, min, half) = (i64::MAX, i64::MIN, 1_i64 << 62);
        // Small and wide items, at the edges of what the quick pass
        // takes, and sums that overflow on the way though not at the end.
        let lists: [&[i64]; 9] = [
            &[],
            &[1, -2, 3],
            &[i64::from(i32::MAX), i64::from(i32::MIN), -1],
            &[1 << 31, -(1 << 31) - 1],
            &[max, 1, -1],
            &[max, -1, 1],
            &[min, 0],
            &[half, half - 1, 1],
            &[1, -1],
        ];
        for xs in lists {
            for start in [0, 1, -1, half - 1, half, -half, max, min] {
                assert_eq!(
                    isum(start, &slots(xs)),
                    checked(start, xs),
                    "{start} {xs:?}"
                );
            }
        }
        let many = vec![i64::from(i32::MIN); 5000];
        assert_eq!(isum(7, &slots(&many)), checked(7, &many));
    }

    #[test]
    fn the_least_and_greatest_int_of_a_list_are_signed() {
        let s = make(
            b"li",
            &[3, (-7_i64) as u64, i64::MAX as u64, i64::MIN as u64, 3],
        );
        let (empty, mut status) = (make(b"li", &[]), 0);
        // SAFETY: both are live lists of ints, freed here.
        unsafe {
            assert_eq!((pt_seq_imin(s), pt_seq_imax(s)), (i64::MIN, i64::MAX));
            assert_eq!((pt_seq_imin(empty), pt_seq_imax(empty)), (0, 0));
            assert_eq!((pt_seq_isum(empty, 5, &mut status), status), (5, 0));
            assert_eq!((pt_seq_isum(s, 0, &mut status), status), (-2, 0));
            // From 5 the third addition overflows: no sum.
            assert_eq!((pt_seq_isum(s, 5, &mut status), status), (0, 1));
            pt_seq_dec(s);
            pt_seq_dec(empty);
        }
    }

    /// A new sequence of type `desc` holding `items`.
    fn make(desc: &'static [u8], items: &[u64]) -> *mut PtSeq {
        // SAFETY: `desc` is static; the items match it.
        unsafe {
            let s = pt_seq_new(desc.as_ptr(), desc.len(), 0);
            items.iter().for_each(|v| pt_seq_push(s, *v));
            s
        }
    }

    fn shown(s: *const PtSeq) -> String {
        // SAFETY: `s` is live in every test.
        unsafe { super::shown(s) }.expect("shallow")
    }

    #[test]
    fn a_function_value_is_cyclic_and_releases_its_captures() {
        assert!(matches!(kind(b"F"), Kind::Func));
        assert!(cyclic(b"F"));
        let list = make(b"li", &[1, 2]);
        inc(b"li", list as u64);
        let desc: &'static [u8] = b"t\x02ili";
        let closure = make(desc, &[0xdead, list as u64]);
        dec(desc, closure as u64);
        // The closure's reference is gone; ours remains and the list lives.
        assert_eq!(shown(list), "[1, 2]");
        dec(b"li", list as u64);
    }

    #[test]
    fn a_static_closure_is_one_shared_permanent_object_across_threads() {
        static CELL: AtomicU64 = AtomicU64::new(0);
        static DESC: &[u8] = b"t\x01i";
        let threads = 8;
        let gate = std::sync::Barrier::new(threads);
        let seen: Vec<u64> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    s.spawn(|| {
                        gate.wait();
                        // SAFETY: CELL is a static zeroed word used only here.
                        let p = unsafe { pt_static_closure(&CELL, DESC.as_ptr(), DESC.len(), 7) };
                        for _ in 0..1000 {
                            inc(DESC, p as u64);
                            dec(DESC, p as u64);
                        }
                        p as u64
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap_or(0)).collect()
        });
        assert!(seen.iter().all(|p| *p == seen[0] && *p != 0));
        // SAFETY: the object is permanent.
        let obj = unsafe { &*(seen[0] as *const PtSeq) };
        assert!(obj.rc.is_marked() && obj.items.is_marked());
        // One reference of its own and one for each thread.
        assert_eq!(obj.rc.get(), threads + 1);
        seen.iter().for_each(|p| dec(DESC, *p));
        assert_eq!(obj.rc.get(), 1);
        // A program never frees it; the test does, so Miri finds no leak.
        // It was left out of the leak count, so count it back in first.
        CELL.store(0, Relaxed);
        crate::live_inc();
        dec(DESC, seen[0]);
    }

    #[test]
    fn plain_slots_are_pushed_and_read_without_their_descriptor() {
        let desc: &'static [u8] = b"t\x03ifb";
        // SAFETY: a static descriptor of plain fields; `t` is ours.
        unsafe {
            let t = pt_seq_new(desc.as_ptr(), desc.len(), 3);
            pt_seq_push_plain(t, (-7_i64) as u64);
            pt_seq_push_plain(t, 2.5_f64.to_bits());
            pt_seq_push_plain(t, 1);
            assert_eq!(shown(t), "(-7, 2.5, True)");
            assert_eq!(pt_seq_get_plain(t, 0) as i64, -7);
            assert_eq!(f64::from_bits(pt_seq_get_plain(t, 1)), 2.5);
            assert_eq!(pt_seq_get_plain(t, 2), 1);
            assert_eq!(seq(t as u64).rc.get(), 1);
            dec(desc, t as u64);
        }
    }

    #[test]
    fn a_new_object_has_null_slots_even_in_a_reused_buffer() {
        with_empty_pool(|| {
            dec(b"li", make(b"li", &[7, 8, 9]) as u64);
            let desc: &'static [u8] = b"t\x02if";
            // SAFETY: a static descriptor of plain fields; `o` is ours.
            unsafe {
                let o = pt_obj_new(desc.as_ptr(), desc.len(), 2);
                assert_eq!(*seq(o as u64).items.borrow(), [0, 0]);
                pt_obj_set_plain(o, 1, 2.5_f64.to_bits());
                pt_obj_set_plain(o, 0, 4);
                assert_eq!(*seq(o as u64).items.borrow(), [4, 2.5_f64.to_bits()]);
                assert_eq!(pt_seq_get_plain(o, 0), 4);
                dec(desc, o as u64);
            }
        });
    }

    #[test]
    fn only_sequences_of_plain_slots_skip_the_release_walk() {
        let plain: [&[u8]; 9] = [
            b"li",
            b"lf",
            b"lb",
            b"ln",
            b"t\x00",
            b"t\x03ifb",
            b"t\x01n",
            // A record and an object: names follow the field types.
            b"c\x02if\x01P\x01x\x01y",
            b"p\x01i\x01P\x01x\x00\x00",
        ];
        let owning: [&[u8]; 14] = [
            b"ls",
            b"lli",
            b"loi",
            b"t\x02is",
            b"t\x02ili",
            b"t\x01t\x01i",
            b"t\x02i",
            b"c\x02is\x01P\x01x\x01y",
            b"p\x01s\x01P\x01x\x00\x00",
            b"dii",
            b"ei",
            b"i",
            b"",
            b"l",
        ];
        assert!(plain.iter().all(|desc| plain_only(desc)));
        assert!(!owning.iter().any(|desc| plain_only(desc)));
        // Freeing also skips the walk for a set or dict of plain keys
        // and values, and for nothing else that `plain_only` refuses.
        let tables: [&[u8]; 5] = [b"dii", b"dif", b"dbn", b"ei", b"ef"];
        assert!(tables.iter().chain(&plain).all(|desc| owns_nothing(desc)));
        let held: [&[u8]; 6] = [b"dis", b"dsi", b"dili", b"es", b"et\x01i", b"d"];
        assert!(!held.iter().any(|desc| owns_nothing(desc)));
        let rest = owning.iter().filter(|desc| !tables.contains(desc));
        assert!(!rest.clone().any(|desc| owns_nothing(desc)) && rest.count() == 12);
    }

    #[test]
    fn a_field_read_by_its_own_type_takes_a_reference() {
        let desc: &'static [u8] = b"t\x03isli";
        let word = pstr::into_ptr(PtStr::new("word".into()));
        let list = make(b"li", &[5]);
        let t = make(desc, &[7, word as u64, list as u64]);
        // SAFETY: `t` and its fields are live; each read is released.
        unsafe {
            let got = pt_field_get(t, 1, b"s".as_ptr(), 1);
            assert_eq!(got, word as u64);
            assert_eq!(pstr::borrow(word).rc.get(), 3);
            pstr::pt_str_dec(word);
            // Pushed by its own type: counted once more, as `pt_seq_push` does.
            let built = pt_seq_new(desc.as_ptr(), desc.len(), 3);
            pt_seq_push_plain(built, 7);
            pt_field_push(built, word as u64, b"s".as_ptr(), 1);
            pt_field_push(built, list as u64, b"li".as_ptr(), 2);
            assert_eq!(shown(built), shown(t));
            assert_eq!(
                (pstr::borrow(word).rc.get(), seq(list as u64).rc.get()),
                (3, 3)
            );
            dec(desc, built as u64);
            // Stored by its own type: the new value counted, the old dropped.
            let other = pstr::into_ptr(PtStr::new("other".into()));
            pt_field_set(t, 1, other as u64, b"s".as_ptr(), 1);
            assert_eq!(
                (pstr::borrow(other).rc.get(), pstr::borrow(word).rc.get()),
                (2, 1)
            );
            pt_field_set(t, 1, word as u64, b"s".as_ptr(), 1);
            assert_eq!(
                (pstr::borrow(other).rc.get(), pstr::borrow(word).rc.get()),
                (1, 2)
            );
            pstr::pt_str_dec(other);
            pstr::pt_str_inc(word);
            let got = pt_field_get(t, 2, b"li".as_ptr(), 2);
            assert_eq!(got, list as u64);
            assert_eq!(seq(list as u64).rc.get(), 3);
            dec(b"li", list as u64);
            pstr::pt_str_dec(word);
            dec(b"li", list as u64);
            dec(desc, t as u64);
        }
    }

    /// `n` scrambled slots, the same on every run.
    fn scrambled(n: usize) -> Vec<u64> {
        let mut seed = 7_u64;
        let step = |_| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed ^ (seed >> 29)
        };
        (0..n).map(step).collect()
    }

    #[test]
    fn tuples_keyed_by_a_float_sort_as_the_merge_sort_orders_them() {
        let desc: &'static [u8] = b"t\x02fi";
        let keys = |n: u64, extra: &[f64]| {
            let mut ks: Vec<f64> = (0..n)
                .map(|i| ((i * 7919 % 101) as f64 - 50.0) * 0.5)
                .collect();
            ks.extend(extra);
            ks
        };
        let cases = [
            (keys(8, &[]), true),
            (
                keys(700, &[0.0, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY]),
                true,
            ),
            (keys(700, &[f64::NAN]), false),
        ];
        for (ks, total) in cases {
            for reverse in [false, true] {
                let made: Vec<u64> = (ks.iter().enumerate())
                    .map(|(place, k)| make(desc, &[k.to_bits(), place as u64]) as u64)
                    .collect();
                let (mut fast, slow) = (made.clone(), made.clone());
                assert_eq!(sort_total(desc, &mut fast, reverse), total);
                if total {
                    assert_eq!(fast, merge_sort(desc, slow, reverse), "{} keys", ks.len());
                }
                // SAFETY: made above, dropped once.
                made.iter()
                    .for_each(|t| unsafe { pt_seq_dec(*t as *mut PtSeq) });
            }
        }
    }

    #[test]
    fn flat_sequences_compare_as_the_walk_compares_them() {
        let word = |w: &str| pstr::copied_ptr(w) as u64;
        let f = |x: f64| x.to_bits();
        let (w1, w2, w3) = (word("pear"), word("pear"), word("peas"));
        // Each row: a type and sequences of it, compared every way round.
        let rows: Vec<(&'static [u8], Vec<Vec<u64>>)> = vec![
            (
                b"li",
                vec![
                    vec![],
                    vec![1],
                    vec![1, 2],
                    vec![1, 3],
                    vec![(-1i64) as u64, 9],
                    vec![1, 2],
                ],
            ),
            (
                b"lf",
                vec![
                    vec![f(0.0)],
                    vec![f(-0.0)],
                    vec![f(1.5), f(2.0)],
                    vec![f(f64::NAN)],
                    vec![f(1.5), f(f64::NAN)],
                    vec![f(-3.0)],
                ],
            ),
            (
                b"ls",
                vec![vec![w1], vec![w2], vec![w3], vec![w1, w3], vec![]],
            ),
            (b"lb", vec![vec![0], vec![1], vec![1, 0]]),
            (
                b"t\x02ii",
                vec![
                    vec![1, 2],
                    vec![1, 2],
                    vec![1, 3],
                    vec![(-5i64) as u64, 0],
                    vec![2, 0],
                ],
            ),
            (
                b"t\x03sfi",
                vec![
                    vec![w1, f(1.0), 2],
                    vec![w2, f(1.0), 2],
                    vec![w3, f(0.0), 1],
                    vec![w1, f(f64::NAN), 2],
                    vec![w1, f(-0.0), 7],
                    vec![w2, f(0.0), 7],
                ],
            ),
            (b"t\x02nb", vec![vec![0, 1], vec![0, 0]]),
        ];
        // Checked against the definition, pair by pair on the leaf types.
        for (desc, lists) in rows {
            assert!(flat(desc).is_some());
            let made: Vec<*mut PtSeq> = lists.iter().map(|items| make(desc, items)).collect();
            for a in &made {
                for b in &made {
                    // SAFETY: both are live sequences of type `desc`.
                    let (x, y) = unsafe { (seq(*a as u64), seq(*b as u64)) };
                    let types = flat(desc).unwrap();
                    let tuple = kind(desc) == Kind::Tuple;
                    let (p, q) = (x.items.borrow(), y.items.borrow());
                    // What the definition says, pair by pair.
                    let pairs = || p.iter().zip(q.iter()).enumerate();
                    let ty = |k: usize| slot(desc, if tuple { k } else { 0 });
                    let same = p.len() == q.len() && pairs().all(|(k, (v, w))| eq(ty(k), *v, *w));
                    let order = pairs()
                        .find(|(k, (v, w))| !eq(ty(*k), **v, **w))
                        .map_or(Some(p.len().cmp(&q.len())), |(k, (v, w))| {
                            cmp(ty(k), *v, *w)
                        });
                    assert_eq!(flat_eq(types, x, y), same, "{desc:?}");
                    assert_eq!(eq(desc, *a as u64, *b as u64), same || a == b, "{desc:?}");
                    assert_eq!(seq_cmp(x, y), order, "{desc:?}");
                }
            }
            // SAFETY: made above, dropped once.
            made.iter().for_each(|s| unsafe { pt_seq_dec(*s) });
        }
        // SAFETY: made above, dropped once.
        [w1, w2, w3]
            .iter()
            .for_each(|w| unsafe { pstr::pt_str_dec(*w as *mut PtStr) });
    }

    #[test]
    fn a_float_is_found_in_a_list_by_its_value() {
        let f = |x: f64| x.to_bits();
        let xs = make(b"lf", &[f(1.5), f(-0.0), f(f64::NAN), f(1.5)]);
        let none = std::ptr::null();
        // SAFETY: `xs` is live until dropped below.
        unsafe {
            assert_eq!(pt_list_contains(xs, f(1.5)), 1);
            assert_eq!(pt_list_contains(xs, f(0.0)), 1);
            assert_eq!(pt_list_contains(xs, f(f64::NAN)), 0);
            assert_eq!(pt_list_contains(xs, f(2.5)), 0);
            assert_eq!(pt_list_index(xs, f(0.0), 0, none, 0, none, 0), 1);
            assert_eq!(pt_list_count(xs, f(1.5)), 2);
            pt_seq_dec(xs);
        }
    }

    #[test]
    fn floats_sort_as_the_merge_sort_orders_them() {
        // A scrambled run of values of both signs, with repeats.
        let spread = |n: u64| {
            (0..n)
                .map(|i| ((i * 7919 % 1009) as f64 - 500.0) * 0.37)
                .collect::<Vec<f64>>()
        };
        let mut edges = vec![
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MAX,
            f64::MIN,
            f64::MIN_POSITIVE,
            -f64::MIN_POSITIVE,
            5e-324,
            -5e-324,
            0.0,
        ];
        edges.extend(spread(600));
        let mut zeros = spread(600);
        zeros.extend([0.0, -0.0, 0.0, -0.0]);
        let mut nans = spread(300);
        nans.insert(7, f64::NAN);
        for values in [
            spread(5),
            spread(3000),
            edges,
            zeros,
            nans,
            vec![],
            vec![-0.0, 0.0],
        ] {
            for reverse in [false, true] {
                let bits: Vec<u64> = values.iter().map(|x| x.to_bits()).collect();
                let (mut fast, mut slow) = (bits.clone(), bits.clone());
                let total = sort_total(b"f", &mut fast, reverse);
                // A list with a NaN is left to the merge sort, untouched.
                assert_eq!(total, !values.iter().any(|x| x.is_nan()));
                if !total {
                    assert_eq!(fast, bits);
                    continue;
                }
                let slow = merge_sort(b"f", std::mem::take(&mut slow), reverse);
                assert_eq!(fast, slow, "{} floats, reverse {reverse}", values.len());
            }
        }
    }

    #[test]
    fn flat_sequences_are_shown_as_the_walk_shows_them() {
        let word = |w: &str| pstr::copied_ptr(w) as u64;
        let f = |x: f64| x.to_bits();
        let texts = [word("a'b"), word(""), word("é\n")];
        let cases: Vec<(&'static [u8], Vec<u64>)> = vec![
            (b"li", vec![1, (-2i64) as u64, 0]),
            (b"li", vec![]),
            (b"lf", vec![f(1.5), f(-0.0), f(1e22), f(f64::NAN)]),
            (b"lb", vec![1, 0]),
            (b"ls", texts.to_vec()),
            (b"t\x00", vec![]),
            (b"t\x01i", vec![7]),
            (b"t\x01s", vec![texts[0]]),
            (b"t\x05ifbns", vec![3, f(2.0), 1, 0, texts[2]]),
        ];
        for (desc, items) in cases {
            assert!(flat(desc).is_some(), "{desc:?}");
            let xs = make(desc, &items);
            let (mut direct, mut walked) = (String::new(), String::new());
            repr(desc, xs as u64, &mut direct).unwrap();
            repr_holding(desc, xs as u64, &mut walked, &mut Held::new()).unwrap();
            assert_eq!(direct, walked, "{desc:?}");
            // SAFETY: made above, dropped once.
            unsafe { pt_seq_dec(xs) };
        }
        // A sequence that nests is left to the walk.
        assert!(flat(b"lli").is_none() && flat(b"t\x02ili").is_none() && flat(b"i").is_none());
        // SAFETY: made above, dropped once.
        texts
            .iter()
            .for_each(|w| unsafe { pstr::pt_str_dec(*w as *mut PtStr) });
    }

    #[test]
    fn a_string_is_found_in_a_list_by_its_text() {
        let word = |w: &str| pstr::copied_ptr(w) as u64;
        let held = [
            word("pear"),
            word(""),
            word("péar"),
            word("pear"),
            word("a longer text than fits inline"),
        ];
        let xs = make(b"ls", &held);
        let cases = [
            ("pear", 0, 2),
            ("", 1, 1),
            ("péar", 2, 1),
            ("pea", -1, 0),
            ("pearl", -1, 0),
        ];
        // SAFETY: all live until dropped below, each once.
        unsafe {
            for (text, at, times) in cases {
                // Another object with the same text, and the list's own.
                let probe = word(text);
                let none = std::ptr::null();
                assert_eq!(pt_list_contains(xs, probe), u8::from(at >= 0), "{text:?}");
                assert_eq!(
                    pt_list_index(xs, probe, 0, none, 0, none, 0),
                    at,
                    "{text:?}"
                );
                assert_eq!(pt_list_count(xs, probe), times, "{text:?}");
                pstr::pt_str_dec(probe as *mut PtStr);
            }
            assert_eq!(pt_list_contains(xs, held[4]), 1);
            assert_eq!(pt_list_count(xs, held[3]), 2);
            pt_seq_dec(xs);
            held.iter().for_each(|w| pstr::pt_str_dec(*w as *mut PtStr));
        }
    }

    #[test]
    fn strings_sorted_by_their_heads_come_out_as_compared() {
        let stems = [
            "",
            "a",
            "ab",
            "ab\0",
            "ab\0c",
            "abcdefgh",
            "abcdefghi",
            "abcdefgh\0",
        ];
        let more = [
            "abcdefghz",
            "é",
            "éa",
            "日本語のテキスト",
            "zz",
            "w10",
            "w9",
            "W9",
        ];
        let words: Vec<String> = scrambled(400)
            .iter()
            .map(|v| {
                let all = [stems, more].concat();
                let tail = if v % 3 == 0 {
                    (v % 7).to_string()
                } else {
                    String::new()
                };
                format!("{}{tail}", all[(v >> 8) as usize % all.len()])
            })
            .collect();
        let made: Vec<u64> = words.iter().map(|w| pstr::copied_ptr(w) as u64).collect();
        for reverse in [false, true] {
            let mut want = made.clone();
            // SAFETY: `made` holds live strings.
            want.sort_by(|a, b| {
                let order = unsafe { text(*a).as_bytes().cmp(text(*b).as_bytes()) };
                if reverse {
                    order.reverse()
                } else {
                    order
                }
            });
            let mut sorted = made.clone();
            sort_strs(&mut sorted, reverse);
            // The same objects in the same places: equal texts keep
            // their order.
            assert_eq!(sorted, want);
            let mut through = made.clone();
            assert!(sort_total(b"s", &mut through, reverse));
            assert_eq!(through, want);
        }
        assert!(head(b"ab") < head(b"ab\0c") && head(b"") == 0);
        assert_eq!(head(b"abcdefghi"), head(b"abcdefgh"));
        // SAFETY: each was made above and is dropped once.
        made.iter()
            .for_each(|s| unsafe { pstr::pt_str_dec(*s as *mut PtStr) });
    }

    #[test]
    fn the_merge_sort_orders_as_the_standard_stable_sort_does() {
        let few_keys: Vec<u64> = scrambled(700).iter().map(|v| v % 64).collect();
        let mut hill: Vec<u64> = (0..300).collect();
        hill.extend((0..300).rev());
        let shapes = [
            vec![],
            vec![3],
            scrambled(RUN - 1),
            scrambled(RUN),
            scrambled(RUN + 1),
            scrambled(1000),
            (0..500).collect(),
            (0..500).rev().collect(),
            hill,
            few_keys,
            vec![16; 90],
        ];
        // The low four bits are no part of the order, so slots of one
        // key differ, and a sort that moved them past each other shows.
        let order = |a: u64, b: u64| (a >> 4).cmp(&(b >> 4));
        for items in shapes {
            for reverse in [false, true] {
                let mut ours = items.clone();
                sort_through(&mut ours, reverse, &order);
                let mut theirs = items.clone();
                theirs.sort_by(|a, b| match reverse {
                    true => order(*a, *b).reverse(),
                    false => order(*a, *b),
                });
                assert_eq!(ours, theirs, "{} slots, reverse {reverse}", items.len());
            }
        }
    }

    #[test]
    fn ints_sorted_by_bytes_come_out_as_compared() {
        let mut wide = scrambled(BY_BYTES_MIN);
        wide.extend([i64::MIN, i64::MAX, -1, 0, 1].map(|n| n as u64));
        let near: Vec<u64> = (scrambled(900).iter())
            .map(|v| ((v % 1000) as i64 - 500) as u64)
            .collect();
        let bools: Vec<u64> = scrambled(300).iter().map(|v| v & 1).collect();
        let cases: [(&'static [u8], Vec<u64>); 4] = [
            (b"i", wide),
            (b"i", near),
            (b"i", vec![7; 400]),
            (b"b", bools),
        ];
        for (desc, items) in cases {
            for reverse in [false, true] {
                let mut theirs = items.clone();
                theirs.sort_by(|a, b| match reverse {
                    true => (*b as i64).cmp(&(*a as i64)),
                    false => (*a as i64).cmp(&(*b as i64)),
                });
                let mut ours = items.clone();
                sort_ints(&mut ours, reverse);
                assert_eq!(ours, theirs, "{desc:?} reverse {reverse}");
                // A list this long takes that way in.
                let mut sorted = items.clone();
                assert!(sort_total(desc, &mut sorted, reverse));
                assert_eq!(sorted, theirs, "{desc:?} reverse {reverse}");
            }
        }
    }

    #[test]
    fn keys_sorted_by_columns_come_out_as_compared() {
        let n = BY_BYTES_MIN * 3;
        let raw = scrambled(n * 2);
        // Few values in the first field, so the second decides often;
        // negative ones too; the last field is each key's place.
        let keys: Vec<[i64; WHOLE_MAX]> = (0..n)
            .map(|at| {
                [
                    (raw[at] % 7) as i64 - 3,
                    (raw[n + at] % 5) as i64,
                    at as i64,
                    0,
                ]
            })
            .collect();
        for fields in [1, 2, 3] {
            for reverse in [false, true] {
                let order =
                    |a: u64, b: u64| keys[a as usize][..fields].cmp(&keys[b as usize][..fields]);
                let mut theirs: Vec<u64> = (0..n as u64).collect();
                sort_through(&mut theirs, reverse, &order);
                let mut ours: Vec<u64> = (0..n as u64).collect();
                sort_by_columns(&keys, fields, &mut ours, reverse);
                assert_eq!(ours, theirs, "{fields} fields, reverse {reverse}");
            }
        }
    }

    #[test]
    fn total_orders_sort_in_place_as_the_merge_sort_does() {
        let words = ["pear", "fig", "apple", "fig", "", "é", "z"];
        let strs: Vec<u64> = (words.iter())
            .map(|w| pstr::into_ptr(PtStr::new((*w).into())) as u64)
            .collect();
        let ints: Vec<u64> = [5_i64, -3, 0, i64::MAX, i64::MIN, -3, 7]
            .iter()
            .map(|n| *n as u64)
            .collect();
        let cases: [(&[u8], &[u64]); 3] = [(b"i", &ints), (b"b", &[1, 0, 1, 0, 0]), (b"s", &strs)];
        for (desc, items) in cases {
            for reverse in [false, true] {
                let mut sorted = items.to_vec();
                assert!(sort_total(desc, &mut sorted, reverse));
                // The same slots in the same places: equal strings keep
                // their order.
                assert_eq!(
                    sorted,
                    merge_sort(desc, items.to_vec(), reverse),
                    "{desc:?}"
                );
            }
        }
        // Tuples and lists of ordered parts sort the same way; equal
        // ones keep their order.
        let word = |w: &str| pstr::into_ptr(PtStr::new(w.into())) as u64;
        let pairs: Vec<u64> = [(2, "b"), (1, "z"), (2, "a"), (1, "z"), (-5, "")]
            .iter()
            .map(|(n, w)| make(b"t\x02is", &[*n as u64, word(w)]) as u64)
            .collect();
        let rows: Vec<u64> = [&[3_u64, 1][..], &[], &[3], &[3, 1], &[2, 9, 9]]
            .iter()
            .map(|row| make(b"li", row) as u64)
            .collect();
        assert_eq!(flat_fields(b"t\x02is"), Some(&b"is"[..]));
        assert_eq!(flat_fields(b"t\x03bnili"), Some(&b"bni"[..]));
        for desc in [&b"t\x02if"[..], b"t\x01li", b"li", b"t\x02i"] {
            assert_eq!(flat_fields(desc), None, "{desc:?}");
        }
        assert!(whole_fields(b"t\x02ii").is_some() && whole_fields(b"t\x04ibni").is_some());
        assert!(whole_fields(b"t\x02fi").is_some());
        assert!(whole_fields(b"t\x02is").is_none() && whole_fields(b"t\x05iiiii").is_none());
        let places: Vec<u64> = [
            (3, 0),
            (-1, 1),
            (3, -2),
            (-1, 1),
            (i64::MIN, 4),
            (i64::MAX, 5),
        ]
        .iter()
        .map(|(k, at)| make(b"t\x02ii", &[*k as u64, *at as u64]) as u64)
        .collect();
        for reverse in [false, true] {
            let mut sorted = places.clone();
            assert!(sort_total(b"t\x02ii", &mut sorted, reverse));
            assert_eq!(sorted, merge_sort(b"t\x02ii", places.clone(), reverse));
        }
        places.iter().for_each(|pair| dec(b"t\x02ii", *pair));
        let nested: [(&'static [u8], &[u64]); 2] = [(b"t\x02is", &pairs), (b"li", &rows)];
        for (desc, items) in nested {
            assert!(totally_ordered(desc));
            for reverse in [false, true] {
                let mut sorted = items.to_vec();
                assert!(sort_total(desc, &mut sorted, reverse));
                assert_eq!(
                    sorted,
                    merge_sort(desc, items.to_vec(), reverse),
                    "{desc:?}"
                );
            }
        }
        for desc in [&b"f"[..], b"lf", b"t\x02if", b"lt\x01f", b"dii", b"n"] {
            assert!(!totally_ordered(desc), "{desc:?}");
        }
        pairs.iter().for_each(|pair| dec(b"t\x02is", *pair));
        rows.iter().for_each(|row| dec(b"li", *row));
        // A float list is left to the merge sort, untouched.
        let mut floats = vec![f64::NAN.to_bits(), 1.0_f64.to_bits()];
        assert!(!sort_total(b"f", &mut floats, false));
        assert_eq!(floats, [f64::NAN.to_bits(), 1.0_f64.to_bits()]);
        // SAFETY: the strings are live and ours.
        strs.iter()
            .for_each(|s| unsafe { pstr::pt_str_dec(*s as *mut PtStr) });
    }

    #[test]
    fn copies_and_extends_count_every_element_once() {
        let word = pstr::into_ptr(PtStr::new("word".into()));
        let a = make(b"ls", &[word as u64, word as u64]);
        let b = make(b"ls", &[word as u64]);
        // SAFETY: every list and the string are live; all are released.
        unsafe {
            let c = pt_list_copy(a);
            assert_eq!(pstr::borrow(word).rc.get(), 6);
            pt_list_extend(c, b);
            assert_eq!((pt_seq_len(c), pstr::borrow(word).rc.get()), (3, 7));
            // A list extended by itself adds each element once.
            pt_list_extend(c, c);
            assert_eq!((pt_seq_len(c), pstr::borrow(word).rc.get()), (6, 10));
            assert_eq!((pt_seq_len(a), pt_seq_len(b)), (2, 1));
            let empty = make(b"ls", &[]);
            let none = pt_list_copy(empty);
            pt_list_extend(none, empty);
            assert_eq!(pt_seq_len(none), 0);
            for list in [a, b, c, empty, none] {
                dec(b"ls", list as u64);
            }
            assert_eq!(pstr::borrow(word).rc.get(), 1);
            pstr::pt_str_dec(word);
        }
    }

    #[test]
    fn membership_and_slices_of_plain_and_counted_lists() {
        let ints = make(b"li", &[3, u64::MAX, 0, 9]);
        let word = pstr::into_ptr(PtStr::new("word".into()));
        let same = pstr::into_ptr(PtStr::new("word".into()));
        let strs = make(b"ls", &[word as u64, word as u64]);
        // SAFETY: every sequence and string is live; results are released.
        unsafe {
            assert_eq!(pt_list_contains(ints, u64::MAX), 1);
            assert_eq!(pt_list_contains(ints, 4), 0);
            // A string is found by its text, not by its address.
            assert_eq!(pt_list_contains(strs, same as u64), 1);
            let nowhere = b"".as_ptr();
            assert_eq!(pt_list_index(ints, 0, 0, nowhere, 0, nowhere, 0), 2);
            assert_eq!(pt_list_index(ints, 4, 0, nowhere, 0, nowhere, 0), -1);
            assert_eq!(
                pt_list_index(strs, same as u64, 0, nowhere, 0, nowhere, 0),
                0
            );
            assert_eq!((pt_list_count(ints, 9), pt_list_count(ints, 4)), (1, 0));
            assert_eq!(pt_list_count(strs, same as u64), 2);
            for (start, stop, step, present, want) in [
                (1, 3, 1, 3, "[-1, 0]"),
                (0, 0, 1, 0, "[3, -1, 0, 9]"),
                (9, 0, 1, 1, "[]"),
                (0, 0, -1, 0, "[9, 0, -1, 3]"),
                (0, 0, 2, 0, "[3, 0]"),
                (-3, 99, 1, 3, "[-1, 0, 9]"),
            ] {
                let part = pt_list_slice(ints, start, stop, step, present);
                assert_eq!(shown(part), want);
                dec(b"li", part as u64);
            }
            // A slice of strings counts each one it holds.
            let part = pt_list_slice(strs, 1, 0, 1, 1);
            assert_eq!(pstr::borrow(word).rc.get(), 4);
            dec(b"ls", part as u64);
            assert_eq!(pstr::borrow(word).rc.get(), 3);
            dec(b"ls", strs as u64);
            dec(b"li", ints as u64);
            pstr::pt_str_dec(word);
            pstr::pt_str_dec(same);
        }
    }

    #[test]
    fn a_descriptor_without_a_cycle_byte_is_never_cyclic() {
        let descs: [&'static [u8]; 9] = [
            b"li",
            b"ls",
            b"t\x02ili",
            b"dsli",
            b"c\x01i\x01P\x01x",
            b"c\x01i\x01F\x01x",
            b"lF",
            b"t\x46i",
            b"l&\x00\x00",
        ];
        for desc in descs {
            assert_eq!(cyclic_cached(desc), cyclic(desc), "{desc:?}");
            // Remembered or not, the answer is the same again.
            assert_eq!(cyclic_cached(desc), cyclic(desc), "{desc:?}");
        }
        // Two types that start at one place are told apart by length,
        // whichever is asked first.
        let both: &'static [u8] = b"lF";
        let (short, long) = (&both[..1], both);
        for _ in 0..2 {
            assert!(!cyclic_cached(short));
            assert!(cyclic_cached(long));
        }
        // More types than are remembered, asked in turn, stay right.
        let many: Vec<&'static [u8]> = (0..40)
            .map(|k| {
                &*Vec::leak(if k % 3 == 0 {
                    b"lF".to_vec()
                } else {
                    b"lli".to_vec()
                })
            })
            .collect();
        for _ in 0..3 {
            for (k, desc) in many.iter().enumerate() {
                assert_eq!(cyclic_cached(desc), k % 3 == 0, "{k}");
            }
        }
    }

    #[test]
    fn freeing_nested_sequences_reuses_one_work_list() {
        with_empty_pool(|| {
            let word = pstr::into_ptr(PtStr::new("word".into()));
            let shared = make(b"li", &[1, 2]);
            for round in 0..200 {
                // A tuple holding a list that lives on, and one holding
                // a chain of lists that die with it.
                let holder = make(b"t\x02ili", &[round, shared as u64]);
                let inner = make(b"ls", &[word as u64]);
                let middle = make(b"lls", &[inner as u64, inner as u64]);
                let outer = make(b"llls", &[middle as u64]);
                // SAFETY: all are live; each local reference is given up.
                unsafe {
                    dec(b"ls", inner as u64);
                    dec(b"lls", middle as u64);
                    assert_eq!(pstr::borrow(word).rc.get(), 2);
                    pt_seq_dec(outer);
                    pt_seq_dec(holder);
                    assert_eq!(pstr::borrow(word).rc.get(), 1);
                    assert_eq!(seq(shared as u64).rc.get(), 1);
                }
            }
            // SAFETY: the last references.
            unsafe {
                dec(b"li", shared as u64);
                pstr::pt_str_dec(word);
            }
        });
    }

    /// Runs `f` on a thread of its own, whose pool starts empty.
    fn with_empty_pool(f: impl FnOnce() + Send) {
        std::thread::scope(|s| {
            s.spawn(f);
        });
    }

    fn pooled() -> usize {
        POOL.with(|pool| pool.borrow().len())
    }

    #[test]
    fn a_reused_object_is_fresh_whatever_it_was() {
        with_empty_pool(|| {
            // A list another task could reach is marked, count and slots.
            let shared = make(b"li", &[1, 2]);
            // SAFETY: a static descriptor and a live list.
            unsafe { pt_mark(b"li".as_ptr(), 2, shared as u64) };
            // SAFETY: `shared` is live and ours.
            let s = unsafe { seq(shared as u64) };
            assert!(s.rc.is_marked() && s.items.is_marked());
            dec(b"li", shared as u64);
            assert_eq!(pooled(), 1);
            // Handed out as a dict, it has a dict's index and no marks.
            // SAFETY: a static descriptor; the result is ours.
            let dict = unsafe { pt_seq_new(b"dii".as_ptr(), 3, 0) };
            assert_eq!(dict, shared, "the same object");
            // SAFETY: `dict` is live and ours.
            let d = unsafe { seq(dict as u64) };
            assert!(!d.rc.is_marked() && !d.items.is_marked() && !d.index.is_marked());
            assert!(d.index.borrow().is_some() && d.items.borrow().is_empty());
            assert_eq!((d.rc.get(), d.desc), (1, &b"dii"[..]));
            dec(b"dii", dict as u64);
            // A dict is not kept, so the next object is a new one.
            assert_eq!(pooled(), 0);
        });
    }

    #[test]
    fn a_drop_inside_a_drop_frees_everything() {
        with_empty_pool(|| {
            // Freeing the outer list queues the inner ones on the
            // thread's work list, which is in use while they are freed.
            let inner: Vec<u64> = (0..3).map(|i| make(b"li", &[i]) as u64).collect();
            let outer = make(b"lli", &inner);
            // The outer list took its own references.
            inner.iter().for_each(|v| dec(b"li", *v));
            let before = pooled();
            dec(b"lli", outer as u64);
            assert_eq!(pooled(), before + 4, "the list and its three lists");
            // A reference that is not the last frees nothing.
            let kept = make(b"lli", &[]);
            inc(b"lli", kept as u64);
            // SAFETY: `kept` is live with two references, one given up.
            unsafe { pt_seq_dec(kept) };
            // SAFETY: still live: one reference is left.
            assert_eq!(unsafe { seq(kept as u64) }.rc.get(), 1);
            dec(b"lli", kept as u64);
        });
    }

    #[test]
    fn a_freed_sequence_is_reused_empty_with_its_buffer() {
        with_empty_pool(|| {
            let first = make(b"li", &[1, 2, 3]);
            dec(b"li", first as u64);
            assert_eq!(pooled(), 1);
            // SAFETY: a static descriptor; the result is ours.
            let second = unsafe { pt_seq_new(b"t\x02if".as_ptr(), 4, 2) };
            assert_eq!(second, first, "the same object");
            assert_eq!(pooled(), 0);
            // SAFETY: `second` is live and ours.
            let s = unsafe { seq(second as u64) };
            assert_eq!(
                (s.desc, s.rc.get(), s.items.borrow().len()),
                (&b"t\x02if"[..], 1, 0)
            );
            assert!(s.items.borrow().capacity() >= 3, "its buffer came along");
            dec(b"t\x02if", second as u64);
        });
    }

    #[test]
    fn a_reused_sequence_takes_the_items_it_is_given() {
        with_empty_pool(|| {
            dec(b"li", make(b"li", &[9]) as u64);
            let list = make(b"li", &[4, 5, 6, 7]);
            assert_eq!(shown(list), "[4, 5, 6, 7]");
            dec(b"li", list as u64);
        });
    }

    #[test]
    fn the_pool_is_bounded_and_keeps_only_small_plain_sequences() {
        with_empty_pool(|| {
            let big: Vec<u64> = (0..=POOL_SLOTS as u64).collect();
            dec(b"li", make(b"li", &big) as u64);
            assert_eq!(pooled(), 0, "a large buffer is freed");
            dec(b"dii", new_seq(b"dii", Vec::new()) as u64);
            assert_eq!(pooled(), 0, "a dict is freed");
            let lists: Vec<_> = (0..POOL_MAX + 5).map(|_| make(b"li", &[1])).collect();
            lists.into_iter().for_each(|l| dec(b"li", l as u64));
            assert_eq!(pooled(), POOL_MAX);
        });
    }

    #[test]
    fn a_freed_sequence_releases_its_items_before_it_is_kept() {
        with_empty_pool(|| {
            let inner = make(b"li", &[1]);
            // The push adds the list's own reference to `inner`.
            let outer = make(b"lli", &[inner as u64]);
            // SAFETY: our reference keeps `inner` alive.
            let count = || unsafe { seq(inner as u64) }.rc.get();
            assert_eq!(count(), 2);
            dec(b"lli", outer as u64);
            assert_eq!((count(), pooled()), (1, 1));
            dec(b"li", inner as u64);
            assert_eq!(pooled(), 2);
        });
    }

    #[test]
    fn descriptors_locate_tuple_fields() {
        let desc: &'static [u8] = b"t\x03lisf";
        assert_eq!(slot(desc, 0), b"lisf");
        assert_eq!(slot(desc, 1), b"sf");
        assert_eq!(slot(desc, 2), b"f");
        assert_eq!(span(b"t\x02lit\x01fs"), 7);
    }

    #[test]
    fn record_descriptors_skip_their_names() {
        // `P(x: int, at: Q(s: list[str]))`, `Q` named `Qé`.
        let q: &'static [u8] = b"c\x01ls\x03Q\xc3\xa9\x01s";
        assert_eq!(span(q), q.len());
        assert_eq!(name_at(q, 4), ("Qé", 8));
        assert_eq!(name_at(q, 8), ("s", 10));
        let p = b"c\x02ic\x01ls\x03Q\xc3\xa9\x01s\x01P\x02at\x01x";
        assert!(slot(p, 1).starts_with(q));
        assert_eq!(span(slot(p, 1)), q.len());
        assert_eq!(span(p), p.len());
        assert_eq!(span(b"c\x00\x01E"), 4);
    }

    #[test]
    fn records_print_with_their_names_and_compare_by_fields() {
        let inner = make(b"li", &[7]);
        let desc: &'static [u8] = b"c\x02ili\x01P\x02xs\x01x";
        let a = make(desc, &[1, inner as u64]);
        // SAFETY: `inner` is live; `b` takes a second reference.
        unsafe { pt_seq_inc(inner) };
        let b = make(desc, &[1, inner as u64]);
        assert_eq!(shown(a), "P(x=1, xs=[7])");
        assert!(eq(desc, a as u64, b as u64));
        let empty = make(b"c\x00\x01E", &[]);
        assert_eq!(shown(empty), "E()");
        // SAFETY: each is live and dropped once; the records own `inner`.
        unsafe {
            pt_seq_dec(a);
            pt_seq_dec(b);
            pt_seq_dec(empty);
        }
    }

    /// A new object of type `desc` with `n` null slots.
    fn object(desc: &'static [u8], n: i64) -> *mut PtSeq {
        // SAFETY: `desc` is static.
        unsafe { pt_obj_new(desc.as_ptr(), desc.len(), n) }
    }

    #[test]
    fn objects_store_fields_and_release_what_they_replace() {
        // `P(xs: list[int], n: int)` as a dataclass.
        let desc: &'static [u8] = b"m\x02lii\x01P\x01n\x02xs";
        assert_eq!(span(desc), desc.len());
        let (first, second) = (make(b"li", &[1]), make(b"li", &[2]));
        let p = object(desc, 2);
        // SAFETY: `p` and both lists are live; `p` takes its own references,
        // beside the one each list's maker holds.
        unsafe {
            pt_obj_set(p, 0, first as u64);
            pt_obj_set(p, 1, 7);
            assert_eq!(seq(first as u64).rc.get(), 2);
            pt_obj_set(p, 0, second as u64);
            assert_eq!(seq(first as u64).rc.get(), 1);
            assert_eq!(seq(second as u64).rc.get(), 2);
        }
        assert_eq!(shown(p), "P(xs=[2], n=7)");
        // SAFETY: each is live and dropped once.
        unsafe {
            [first, second, p].into_iter().for_each(|s| pt_seq_dec(s));
        }
    }

    #[test]
    fn an_object_dropped_before_its_init_ran_frees_safely() {
        // A string and a list slot, both still null: `__init__` raised.
        let desc: &'static [u8] = b"p\x02sli\x01P\x01b\x01a";
        let p = object(desc, 2);
        let keep = make(b"li", &[3]);
        // SAFETY: `p` is live and unmarked-shared; marking and dropping
        // must both skip the null slots.
        unsafe {
            pt_mark(desc.as_ptr(), desc.len(), p as u64);
            pt_seq_dec(p);
            pt_seq_dec(keep);
        }
    }

    #[test]
    fn dataclass_objects_compare_by_fields_and_plain_ones_by_identity() {
        let data: &'static [u8] = b"m\x01i\x01P\x01x";
        let plain: &'static [u8] = b"p\x01i\x01P\x01x";
        for (desc, same) in [(data, true), (plain, false)] {
            let (a, b) = (object(desc, 1), object(desc, 1));
            // SAFETY: both live and dropped once.
            unsafe {
                pt_obj_set(a, 0, 4);
                pt_obj_set(b, 0, 4);
                assert_eq!(pt_seq_eq(a, a), 1);
                assert_eq!(pt_seq_eq(a, b), u8::from(same));
                pt_seq_dec(a);
                pt_seq_dec(b);
            }
        }
    }

    unsafe extern "C" fn fake_repr(_: *const crate::exc::PtCtx, o: *const PtSeq) -> *mut PtStr {
        // SAFETY: the walker passes a live object.
        let n = unsafe { seq(o as u64) }.items.borrow()[0];
        pstr::into_ptr(PtStr::new(format!("P#{n}").into()))
    }

    unsafe extern "C" fn failing_repr(_: *const crate::exc::PtCtx, _: *const PtSeq) -> *mut PtStr {
        std::ptr::null_mut()
    }

    /// A plain object in a container shows as what its registered
    /// `__repr__` returns; one whose call fails stops the walk.
    #[test]
    fn plain_objects_show_through_their_registered_repr() {
        const OK: &[u8] = b"p\x01i\x01P\x01x\x05\x00";
        const BAD: &[u8] = b"p\x01i\x01P\x01x\x06\x00";
        // SAFETY: the functions match `ReprFn`.
        unsafe {
            pt_register_repr(5, fake_repr);
            pt_register_repr(6, failing_repr);
        }
        assert_eq!((class_of(OK), class_of(BAD)), (5, 6));
        let (ok, bad) = (object(OK, 1), object(BAD, 1));
        // SAFETY: both live; slot 0 is an int.
        unsafe {
            pt_obj_set(ok, 0, 7);
            pt_obj_set(bad, 0, 7);
        }
        let mut list_desc = b"l".to_vec();
        list_desc.extend_from_slice(OK);
        let list = make(
            Box::leak(list_desc.into_boxed_slice()),
            &[ok as u64, ok as u64],
        );
        assert_eq!(shown(list), "[P#7, P#7]");
        let mut out = String::new();
        assert_eq!(repr(BAD, bad as u64, &mut out), Err(TooDeep));
        // SAFETY: each is live and dropped once.
        unsafe {
            pt_seq_dec(list);
            pt_seq_dec(ok);
            pt_seq_dec(bad);
        }
    }

    /// A record that holds its own type through an optional: its
    /// descriptor names itself with a back-reference, which walkers follow.
    #[test]
    fn back_references_resolve_to_the_registered_descriptor() {
        const LINK: &[u8] = b"c\x02io^\x07\x00\x04Link\x03nxt\x05value";
        // SAFETY: the descriptor is static.
        unsafe { pt_register_desc(7, LINK.as_ptr(), LINK.len()) };
        assert_eq!(span(LINK), LINK.len());
        assert_eq!(span(b"^\x07\x00"), 3);
        assert_eq!(opt(slot(LINK, 1)).0, LINK);
        assert_eq!(resolve(b"^\x07\x00"), LINK);
        assert_eq!(resolve(b"i"), b"i");
        let tail = make(LINK, &[2, 0]);
        let head = make(LINK, &[1, tail as u64]);
        assert_eq!(shown(head), "Link(value=1, nxt=Link(value=2, nxt=None))");
        // SAFETY: each is live and dropped once; `head` released its field.
        unsafe { pt_seq_dec(head) };
    }

    #[test]
    fn reprs_match_python() {
        let ints = make(b"li", &[1, (-2i64) as u64]);
        assert_eq!(shown(ints), "[1, -2]");
        let one = make(b"t\x01f", &[2.5f64.to_bits()]);
        assert_eq!(shown(one), "(2.5,)");
        let nested = make(b"lli", &[ints as u64]);
        assert_eq!(shown(nested), "[[1, -2]]");
        let words = make(b"ls", &[]);
        assert_eq!(shown(words), "[]");
        let empty = make(b"t\x00", &[]);
        assert_eq!(shown(empty), "()");
        // SAFETY: each is live and dropped once.
        unsafe {
            pt_seq_dec(nested);
            pt_seq_dec(ints);
            pt_seq_dec(words);
            pt_seq_dec(one);
            pt_seq_dec(empty);
        }
    }

    #[test]
    fn equality_and_order_are_lexicographic() {
        let a = make(b"li", &[1, 2]);
        let b = make(b"li", &[1, 3]);
        let c = make(b"li", &[1]);
        // SAFETY: all live.
        unsafe {
            assert_eq!(pt_seq_eq(a, a), 1);
            assert_eq!(pt_seq_eq(a, b), 0);
            assert_eq!(pt_seq_cmp(a, b), -1);
            assert_eq!(pt_seq_cmp(c, a), -1);
            assert_eq!(pt_list_contains(b, 3), 1);
            [a, b, c].into_iter().for_each(|s| pt_seq_dec(s));
        }
        let nan = f64::NAN.to_bits();
        let x = make(b"lf", &[nan]);
        let y = make(b"lf", &[nan]);
        // SAFETY: both live.
        unsafe {
            assert_eq!(pt_seq_eq(x, y), 0);
            assert_eq!(pt_seq_cmp(x, y), 2);
            pt_seq_dec(x);
            pt_seq_dec(y);
        }
    }

    #[test]
    fn extend_appends_a_copy_even_of_itself() {
        let inner = make(b"li", &[1]);
        let xs = make(b"lli", &[inner as u64]);
        let ys = make(b"lli", &[inner as u64]);
        // SAFETY: all live until dropped below, each once.
        unsafe {
            pt_list_extend(xs, ys);
            assert_eq!(shown(xs), "[[1], [1]]");
            pt_list_extend(xs, xs);
            assert_eq!(shown(xs), "[[1], [1], [1], [1]]");
            assert_eq!(seq(inner as u64).rc.get(), 6);
            pt_seq_dec(ys);
            pt_seq_dec(xs);
            assert_eq!(seq(inner as u64).rc.get(), 1);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn insert_clamps_and_remove_drops_the_reference() {
        let inner = make(b"li", &[1]);
        let xs = make(b"lli", &[]);
        // SAFETY: all live until dropped below, each once.
        unsafe {
            pt_list_insert(xs, 0, inner as u64);
            pt_list_insert(xs, -100, inner as u64);
            pt_list_insert(xs, 100, inner as u64);
            assert_eq!(shown(xs), "[[1], [1], [1]]");
            assert_eq!(seq(inner as u64).rc.get(), 4);
            pt_list_remove(xs, 1);
            pt_list_remove(xs, 7);
            assert_eq!(shown(xs), "[[1], [1]]");
            assert_eq!(seq(inner as u64).rc.get(), 3);
            pt_seq_dec(xs);
            assert_eq!(seq(inner as u64).rc.get(), 1);
            pt_seq_dec(inner);
        }
        let ys = make(b"li", &[1, 2]);
        // SAFETY: live until dropped, once.
        unsafe {
            pt_list_insert(ys, -1, 9);
            assert_eq!(shown(ys), "[1, 9, 2]");
            pt_seq_dec(ys);
        }
    }

    #[test]
    fn index_and_count_compare_by_value() {
        let xs = make(
            b"lf",
            &[0.0f64.to_bits(), 2.0f64.to_bits(), (-0.0f64).to_bits()],
        );
        let nan = make(b"lf", &[f64::NAN.to_bits()]);
        let none = std::ptr::null();
        // SAFETY: live until dropped; no site is read without `raise`.
        unsafe {
            assert_eq!(
                pt_list_index(xs, (-0.0f64).to_bits(), 0, none, 0, none, 0),
                0
            );
            assert_eq!(pt_list_index(xs, 2.0f64.to_bits(), 0, none, 0, none, 0), 1);
            assert_eq!(pt_list_index(xs, 5.0f64.to_bits(), 0, none, 0, none, 0), -1);
            assert_eq!(pt_list_count(xs, 0.0f64.to_bits()), 2);
            assert_eq!(pt_list_count(nan, f64::NAN.to_bits()), 0);
            pt_seq_dec(xs);
            pt_seq_dec(nan);
        }
    }

    #[test]
    fn sort_reversed_keeps_equal_items_in_order() {
        let items = [0.0f64, -0.0, 1.0, 0.0].map(f64::to_bits);
        let xs = make(b"lf", &items);
        // SAFETY: live until dropped, once.
        unsafe {
            pt_list_sort(xs, 1);
            assert_eq!(shown(xs), "[1.0, 0.0, -0.0, 0.0]");
            pt_list_sort(xs, 0);
            assert_eq!(shown(xs), "[0.0, -0.0, 0.0, 1.0]");
            pt_seq_dec(xs);
        }
    }

    /// The places of `n` items sorted by `keys` of list type `desc`.
    fn sorted_by(desc: &'static [u8], keys: &[u64], reverse: bool) -> Vec<u64> {
        let places: Vec<u64> = (0..keys.len() as u64).collect();
        let (xs, ks) = (make(b"li", &places), make(desc, keys));
        // SAFETY: both live; the keys are dropped with their list, once.
        unsafe {
            pt_list_sort_by(xs, ks, u8::from(reverse));
            let got = seq(xs as u64).items.borrow().clone();
            pt_seq_dec(xs);
            pt_seq_dec(ks);
            got
        }
    }

    #[test]
    fn only_the_bytes_that_differ_are_counted() {
        assert_eq!(byte_counts(&[]), [None; 8]);
        assert_eq!(byte_counts(&[7, 7, 7]), [None; 8]);
        let counts = byte_counts(&[0x0102, 0x0103, 0xff00_0000_0000_0102]);
        let at = |byte: usize, value: usize| counts[byte].map(|seen| seen[value]);
        assert_eq!((at(0, 2), at(0, 3), at(0, 0)), (Some(2), Some(1), Some(0)));
        assert_eq!((at(7, 0), at(7, 0xff)), (Some(2), Some(1)));
        assert!((1..7).all(|byte| counts[byte].is_none()));
        // Past two differing bytes one pass counts them, to the same end.
        let wide = [
            0x0102_0304_0506_0708_u64,
            0x1112_1314_1516_1718,
            0x0102_0304_0506_0718,
        ];
        let counts = byte_counts(&wide);
        assert!(counts.iter().all(Option::is_some));
        for (byte, seen) in counts.iter().enumerate() {
            let seen = seen.unwrap();
            assert_eq!(seen.iter().sum::<usize>(), 3, "{byte}");
            assert_eq!(seen[byte_of(wide[0], byte)], if byte == 0 { 1 } else { 2 });
        }
    }

    #[test]
    fn a_long_list_keyed_by_one_number_sorts_as_by_comparing() {
        // Past the threshold the keys' column is made straight from
        // them; a NaN among float keys leaves it to the comparing sort.
        for n in [BY_BYTES_MIN as u64, 1000] {
            for reverse in [false, true] {
                let ints: Vec<u64> = (0..n).map(|i| (i * 7919 % 31).wrapping_sub(15)).collect();
                let mut want: Vec<u64> = (0..n).collect();
                want.sort_by_key(|p| ints[*p as usize] as i64);
                if reverse {
                    want.sort_by_key(|p| std::cmp::Reverse(ints[*p as usize] as i64));
                }
                assert_eq!(sorted_by(b"li", &ints, reverse), want, "{n} {reverse}");
                let same = vec![5_u64; n as usize];
                let kept: Vec<u64> = (0..n).collect();
                assert_eq!(sorted_by(b"li", &same, reverse), kept);
                let mut places = kept.clone();
                let nans = vec![f64::NAN.to_bits(); n as usize];
                assert!(!place_by_one(b"f", &nans, &mut places, reverse));
                assert_eq!(places, kept);
            }
        }
    }

    #[test]
    fn a_list_sorted_by_keys_is_a_stable_sort_of_its_places() {
        let word = |i: u64| pstr::copied_ptr(&format!("w{}", i * 7919 % 13)) as u64;
        let pair = |i: u64| make(b"t\x02if", &[i % 3, ((i % 5) as f64).to_bits()]) as u64;
        let name = |i: u64| make(b"t\x02si", &[word(i), i % 2]) as u64;
        let row = |i: u64| make(b"li", &[i % 4, i % 3]) as u64;
        type Key = (&'static [u8], fn(u64) -> u64);
        type Made<'a> = (&'static [u8], &'a dyn Fn(u64) -> u64);
        let int: Key = (b"li", |i| (i * 7919 % 31).wrapping_sub(15));
        let flag: Key = (b"lb", |i| i % 2);
        let float: Key = (b"lf", |i| ((i * 7919 % 17) as f64 - 8.0).to_bits());
        for n in [0, 1, 8, 700] {
            for reverse in [false, true] {
                for (desc, key) in [int, flag, float] {
                    let keys: Vec<u64> = (0..n).map(key).collect();
                    let mut want: Vec<u64> = (0..n).collect();
                    let by = |p: &u64| match desc[1] {
                        b'f' => float_key(keys[*p as usize]) as i64,
                        _ => keys[*p as usize] as i64,
                    };
                    want.sort_by(|a, b| match reverse {
                        true => by(b).cmp(&by(a)),
                        false => by(a).cmp(&by(b)),
                    });
                    assert_eq!(sorted_by(desc, &keys, reverse), want, "{n} {desc:?}");
                }
                // Keys the runtime owns: by the walk's order of them.
                let made: [Made; 4] = [
                    (b"ls", &word),
                    (b"lt\x02if", &pair),
                    (b"lt\x02si", &name),
                    (b"lli", &row),
                ];
                for (desc, key) in made {
                    let keys: Vec<u64> = (0..n).map(key).collect();
                    let mut want: Vec<u64> = (0..n).collect();
                    let order = |a: &u64, b: &u64| {
                        let (a, b) = (keys[*a as usize], keys[*b as usize]);
                        cmp(&desc[1..], a, b).unwrap_or(Ordering::Equal)
                    };
                    want.sort_by(|a, b| match reverse {
                        true => order(b, a),
                        false => order(a, b),
                    });
                    assert_eq!(sorted_by(desc, &keys, reverse), want, "{n} {desc:?}");
                }
            }
        }
    }

    #[test]
    fn a_nan_key_sorts_as_its_pair_with_a_place_sorted() {
        let pairs: &'static [u8] = b"t\x02fi";
        for n in [10u64, 300] {
            let keys: Vec<u64> = (0..n)
                .map(|i| match i % 4 {
                    1 => f64::NAN.to_bits(),
                    _ => ((i * 7919 % 11) as f64 - 5.0).to_bits(),
                })
                .collect();
            for reverse in [false, true] {
                // What the pairs of a key and its place, the place
                // negated for a reversed sort, came out as (D181).
                let sign = if reverse { -1i64 } else { 1 };
                let made: Vec<u64> = (keys.iter().enumerate())
                    .map(|(place, k)| make(pairs, &[*k, (sign * place as i64) as u64]) as u64)
                    .collect();
                let want: Vec<u64> = merge_sort(pairs, made.clone(), reverse)
                    .iter()
                    // SAFETY: made above.
                    .map(|t| (sign * unsafe { seq(*t) }.items.borrow()[1] as i64) as u64)
                    .collect();
                assert_eq!(sorted_by(b"lf", &keys, reverse), want, "{n} {reverse}");
                // SAFETY: made above, dropped once.
                made.iter()
                    .for_each(|t| unsafe { pt_seq_dec(*t as *mut PtSeq) });
            }
        }
    }

    #[test]
    fn a_sort_by_keys_of_another_length_leaves_the_list() {
        assert_eq!(sorted_by(b"li", &[], false), vec![]);
        let (xs, ks) = (make(b"li", &[3, 1, 2]), make(b"li", &[9, 8]));
        // SAFETY: both live until dropped, once.
        unsafe {
            pt_list_sort_by(xs, ks, 0);
            assert_eq!(shown(xs), "[3, 1, 2]");
            pt_seq_dec(xs);
            pt_seq_dec(ks);
        }
    }

    #[test]
    fn lists_of_numbers_copy_extend_and_repeat_as_counted_ones_do() {
        for (len, n) in [(1, 1), (1, 7), (2, 2), (3, 5), (5, 4), (7, 1), (4, 33)] {
            let pattern: Vec<u64> = (10..10 + len).collect();
            let xs = make(b"li", &pattern);
            // SAFETY: all live until dropped below, each once.
            unsafe {
                assert_eq!(pt_list_scale(xs, n), 0);
                let want: Vec<u64> = (0..n).flat_map(|_| pattern.clone()).collect();
                assert_eq!(*seq(xs as u64).items.borrow(), want, "{len} x {n}");
                let copy = pt_list_copy(xs);
                pt_list_extend(copy, xs);
                pt_list_extend(copy, copy);
                let twice = [want.clone(), want.clone()].concat();
                let four = [twice.clone(), twice].concat();
                assert_eq!(*seq(copy as u64).items.borrow(), four);
                assert_eq!(
                    *seq(xs as u64).items.borrow(),
                    want,
                    "the source is as it was"
                );
                pt_seq_dec(copy);
                pt_seq_dec(xs);
            }
        }
    }

    #[test]
    fn scale_repeats_in_place_or_empties() {
        let inner = make(b"li", &[1]);
        let xs = make(b"lli", &[inner as u64]);
        // SAFETY: all live until dropped below, each once.
        unsafe {
            assert_eq!(pt_list_scale(xs, 1), 0);
            assert_eq!(shown(xs), "[[1]]");
            assert_eq!(pt_list_scale(xs, 3), 0);
            assert_eq!(shown(xs), "[[1], [1], [1]]");
            assert_eq!(seq(inner as u64).rc.get(), 4);
            assert_eq!(pt_list_scale(xs, i64::MAX), 1, "too large");
            assert_eq!(shown(xs), "[[1], [1], [1]]", "unchanged");
            assert_eq!(pt_list_scale(xs, -1), 0);
            assert_eq!(shown(xs), "[]");
            assert_eq!(seq(inner as u64).rc.get(), 1);
            assert_eq!(pt_list_scale(xs, 5), 0);
            assert_eq!(shown(xs), "[]");
            pt_seq_dec(xs);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn marking_reaches_nested_values_once() {
        let inner = make(b"li", &[1, 2]);
        let outer = make(b"lli", &[inner as u64, inner as u64]);
        // SAFETY: both live until dropped below.
        unsafe {
            assert!(!seq(inner as u64).rc.is_marked());
            mark(b"lli", outer as u64);
            assert!(seq(outer as u64).rc.is_marked());
            assert!(seq(inner as u64).rc.is_marked());
            assert_eq!(seq(inner as u64).rc.get(), 3);
            pt_seq_dec(outer);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn a_marked_list_marks_what_it_gains() {
        let inner = make(b"li", &[1]);
        let outer = make(b"lli", &[inner as u64]);
        let fresh = make(b"li", &[2]);
        let ys = make(b"lli", &[fresh as u64]);
        // SAFETY: all live until dropped below, each once.
        unsafe {
            mark(b"lli", outer as u64);
            assert!(!seq(fresh as u64).rc.is_marked());
            pt_list_extend(outer, ys);
            assert!(seq(fresh as u64).rc.is_marked(), "extend marks");
            assert_eq!(pt_list_scale(outer, 2), 0);
            assert_eq!(shown(outer), "[[1], [2], [1], [2]]");
            assert_eq!(seq(inner as u64).rc.get(), 3);
            assert_eq!(seq(fresh as u64).rc.get(), 4);
            pt_seq_dec(outer);
            pt_seq_dec(ys);
            assert_eq!(seq(inner as u64).rc.get(), 1);
            assert_eq!(seq(fresh as u64).rc.get(), 1);
            pt_seq_dec(inner);
            pt_seq_dec(fresh);
        }
    }

    /// Four threads read one marked list of lists at once, as tasks
    /// reading a shared argument do: element reads take and drop
    /// references, and comparing the list with itself takes two read
    /// borrows of it on one thread. Counts must balance.
    #[test]
    fn marked_lists_survive_concurrent_readers() {
        let inner = make(b"li", &[7, 8, 9]);
        let outer = make(b"lli", &[inner as u64; 8]);
        mark(b"lli", outer as u64);
        let p = outer as usize;
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let outer = p as *const PtSeq;
                    let mut status = 0;
                    for k in 0..if cfg!(miri) { 40 } else { 10_000 } {
                        // SAFETY: `outer` stays live until every thread is
                        // joined; a read slot is a new reference.
                        unsafe {
                            let got = pt_seq_get(outer, k % 8, &mut status);
                            assert_eq!((pt_seq_cmp(outer, outer), status), (0, 0));
                            pt_seq_dec(got as *mut PtSeq);
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().is_ok());
        }
        // SAFETY: all threads are done; both still live.
        unsafe {
            assert_eq!(seq(inner as u64).rc.get(), 9);
            assert_eq!(seq(outer as u64).rc.get(), 1);
            pt_seq_dec(outer);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn a_hold_reads_without_borrowing_and_ends_free() {
        let inner = make(b"li", &[4]);
        let list = make(b"lli", &[inner as u64, inner as u64]);
        let mut status = 9;
        // SAFETY: `list` lives until the last dec; the hold ends before.
        unsafe {
            // The loop's own reference, which the hold keeps.
            seq(list as u64).rc.inc();
            let h = pt_seq_hold(list) as *mut PtSeq;
            assert_eq!(h, list);
            assert_eq!(seq(list as u64).rc.get(), 2);
            assert!(!seq(list as u64).items.is_free());
            assert_eq!(pt_seq_len_held(h), 2);
            let got = pt_seq_get_held(h, -1, &mut status);
            assert_eq!((got, status), (inner as u64, 0));
            assert_eq!(seq(inner as u64).rc.get(), 4);
            pt_seq_dec(got as *mut PtSeq);
            assert_eq!(pt_seq_get_held(h, 2, &mut status), 0);
            assert_eq!(status, 1);
            // An ordinary read nests inside the hold.
            assert_eq!(pt_seq_len(list), 2);
            pt_seq_release_held(h);
            pt_seq_release_held(std::ptr::null_mut());
            assert!(seq(list as u64).items.is_free());
            assert_eq!(seq(list as u64).rc.get(), 1);
            pt_seq_dec(list);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn two_indexes_write_an_element_and_say_which_step_failed() {
        let (a, b) = (make(b"li", &[1, 2, 3]), make(b"li", &[7]));
        let g = make(b"lli", &[a as u64, b as u64]);
        // SAFETY: `g` and its rows live until their decs below.
        let write = |i, j, v| unsafe { pt_seq_set2(g, i, j, v) };
        let row = |s: *mut PtSeq| {
            // SAFETY: as above.
            unsafe { seq(s as u64) }.items.borrow().to_vec()
        };
        // SAFETY: as above.
        let rows = unsafe { (seq(a as u64).rc.get(), seq(b as u64).rc.get()) };
        // An element, from either end of either list.
        assert_eq!(write(0, 2, 30), 0);
        assert_eq!(write(-2, -3, 10), 0);
        assert_eq!(write(-1, 0, 70), 0);
        assert_eq!((row(a), row(b)), (vec![10, 2, 30], vec![70]));
        // The outer index out of range, whatever the inner one is.
        for i in [2, -3, i64::MAX, i64::MIN] {
            assert_eq!(write(i, 0, 5), 1, "{i}");
            assert_eq!(write(i, i64::MAX, 5), 1, "{i}");
        }
        // The inner index out of range.
        for j in [3, -4, i64::MAX, i64::MIN] {
            assert_eq!(write(0, j, 5), 2, "{j}");
        }
        assert_eq!(write(1, 1, 5), 2);
        // A failed store changed nothing; none took a reference to a
        // row, and none holds a borrow.
        assert_eq!((row(a), row(b)), (vec![10, 2, 30], vec![70]));
        // SAFETY: as above.
        unsafe {
            assert_eq!((seq(a as u64).rc.get(), seq(b as u64).rc.get()), rows);
            pt_seq_push(a, 4);
            assert_eq!(write(0, 3, 40), 0);
            assert_eq!(row(a), vec![10, 2, 30, 40]);
            pt_seq_dec(g);
            pt_seq_dec(a);
            pt_seq_dec(b);
        }
    }

    #[test]
    fn two_indexes_append_to_a_row_and_take_its_length() {
        let (a, b) = (make(b"li", &[1, 2, 3]), make(b"li", &[]));
        let g = make(b"lli", &[a as u64, b as u64]);
        let row = |s: *mut PtSeq| {
            // SAFETY: `g` and its rows live until their decs below.
            unsafe { seq(s as u64) }.items.borrow().to_vec()
        };
        // SAFETY: as above.
        let rows = unsafe { (seq(a as u64).rc.get(), seq(b as u64).rc.get()) };
        // SAFETY: as above.
        unsafe {
            assert_eq!((pt_seq_len2(g, 0), pt_seq_len2(g, 1)), (3, 0));
            assert_eq!((pt_seq_len2(g, -1), pt_seq_len2(g, -2)), (0, 3));
            // A row from either end, an empty one too, growing past
            // what it was made to hold.
            assert_eq!(pt_seq_push2(g, 0, 4), 0);
            assert_eq!(pt_seq_push2(g, -1, 7), 0);
            for v in 8..40 {
                assert_eq!(pt_seq_push2(g, 1, v), 0);
            }
            assert_eq!(row(a), vec![1, 2, 3, 4]);
            assert_eq!(row(b), (7..40).collect::<Vec<u64>>());
            assert_eq!((pt_seq_len2(g, 0), pt_seq_len2(g, 1)), (4, 33));
            // The row out of range: nothing appended, no length.
            for i in [2, -3, i64::MAX, i64::MIN] {
                assert_eq!(pt_seq_push2(g, i, 9), 1, "{i}");
                assert_eq!(pt_seq_len2(g, i), -1, "{i}");
            }
            assert_eq!((row(a).len(), row(b).len()), (4, 33));
            // None took a reference to a row, and none holds a borrow.
            assert_eq!((seq(a as u64).rc.get(), seq(b as u64).rc.get()), rows);
            pt_seq_push(a, 5);
            assert_eq!(pt_seq_len2(g, 0), 5);
            pt_seq_dec(g);
            pt_seq_dec(a);
            pt_seq_dec(b);
        }
    }

    #[test]
    fn two_indexes_read_an_element_and_say_which_step_failed() {
        let (a, b) = (make(b"li", &[1, 2, 3]), make(b"li", &[7]));
        let g = make(b"lli", &[a as u64, b as u64]);
        let read = |i, j, plus| {
            let mut status = 9;
            // SAFETY: `g` and its rows live until their decs below.
            let v = unsafe { pt_seq_get2(g, i, j, plus, &mut status) };
            (v, status)
        };
        // SAFETY: as above.
        let rows = unsafe { (seq(a as u64).rc.get(), seq(b as u64).rc.get()) };
        // An element, from either end, with and without the sum.
        assert_eq!(read(0, 2, 0), (3, 0));
        assert_eq!(read(0, 1, 1), (3, 0));
        assert_eq!(read(0, 1, -1), (1, 0));
        assert_eq!(read(-1, -1, 0), (7, 0));
        assert_eq!(read(-2, -4, 1), (1, 0));
        // The outer index out of range, whatever the inner one is.
        for i in [2, -3, i64::MAX, i64::MIN] {
            assert_eq!(read(i, 0, 0), (0, 1), "{i}");
            assert_eq!(read(i, i64::MAX, 1), (0, 1), "{i}");
        }
        // The sum does not fit, then the sum out of range.
        assert_eq!(read(0, i64::MAX, 1), (0, 3));
        assert_eq!(read(0, i64::MIN, -1), (0, 3));
        for (j, plus) in [(3, 0), (2, 1), (-4, 0), (0, -4), (i64::MAX, 0)] {
            assert_eq!(read(0, j, plus), (0, 2), "{j} {plus}");
        }
        assert_eq!(read(1, 1, 0), (0, 2));
        // No read took a reference to a row, and none holds a borrow.
        // SAFETY: as above.
        unsafe {
            assert_eq!((seq(a as u64).rc.get(), seq(b as u64).rc.get()), rows);
            pt_seq_push(a, 4);
            assert_eq!(read(0, 3, 0), (4, 0));
            pt_seq_dec(g);
            pt_seq_dec(a);
            pt_seq_dec(b);
        }
    }

    #[test]
    fn a_held_item_in_range_is_read_with_no_status() {
        let inner = make(b"li", &[1]);
        let list = make(b"lli", &[inner as u64, inner as u64]);
        let ints = make(b"li", &[7, 8, 9]);
        let mut status = 9;
        // SAFETY: all live until their last dec; the holds end before.
        unsafe {
            seq(list as u64).rc.inc();
            let h = pt_seq_hold(list) as *mut PtSeq;
            let before = seq(inner as u64).rc.get();
            // Borrowed: the item, and no reference.
            assert_eq!(pt_seq_item_at_held(h, 1), inner as u64);
            assert_eq!(seq(inner as u64).rc.get(), before);
            // Counted: the same item as the read with a status, and
            // one reference, as that read takes.
            assert_eq!(pt_seq_get_at_held(h, 0), inner as u64);
            assert_eq!(seq(inner as u64).rc.get(), before + 1);
            assert_eq!(pt_seq_get_held(h, 0, &mut status), inner as u64);
            assert_eq!(seq(inner as u64).rc.get(), before + 2);
            pt_seq_dec(inner);
            pt_seq_dec(inner);
            // Out of range, which no caller passes: 0, and no reference.
            for i in [2, -1, i64::MIN, i64::MAX] {
                assert_eq!(pt_seq_item_at_held(h, i), 0, "{i}");
                assert_eq!(pt_seq_get_at_held(h, i), 0, "{i}");
            }
            assert_eq!(seq(inner as u64).rc.get(), before);
            pt_seq_release_held(h);
            pt_seq_dec(list);
            pt_seq_dec(inner);
            // A list of numbers: every place, by either read.
            seq(ints as u64).rc.inc();
            let h = pt_seq_hold(ints) as *mut PtSeq;
            for (i, want) in [7, 8, 9].into_iter().enumerate() {
                assert_eq!(pt_seq_item_at_held(h, i as i64), want);
                assert_eq!(pt_seq_get_at_held(h, i as i64), want);
            }
            assert_eq!(pt_seq_get_at_held(h, 3), 0);
            pt_seq_release_held(h);
            pt_seq_dec(ints);
        }
    }

    #[test]
    fn a_held_item_is_borrowed_and_counts_nothing() {
        let inner = make(b"li", &[1]);
        let list = make(b"lli", &[inner as u64, inner as u64]);
        let mut status = 9;
        // SAFETY: both live until their last dec; the hold ends before.
        unsafe {
            seq(list as u64).rc.inc();
            let h = pt_seq_hold(list) as *mut PtSeq;
            let before = seq(inner as u64).rc.get();
            assert_eq!(pt_seq_item_held(h, 1, &mut status), inner as u64);
            assert_eq!(status, 0);
            assert_eq!(pt_seq_item_held(h, -2, &mut status), inner as u64);
            assert_eq!(seq(inner as u64).rc.get(), before);
            assert_eq!(pt_seq_item_held(h, 2, &mut status), 0);
            assert_eq!(status, 1);
            assert_eq!(pt_seq_item_held(h, -3, &mut status), 0);
            assert_eq!(status, 1);
            pt_seq_release_held(h);
            pt_seq_dec(list);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn marked_holds_survive_concurrent_readers() {
        let inner = make(b"li", &[7, 8, 9]);
        let outer = make(b"lli", &[inner as u64; 8]);
        mark(b"lli", outer as u64);
        let p = outer as usize;
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let outer = p as *const PtSeq;
                    let mut status = 0;
                    // SAFETY: `outer` stays live until every thread is
                    // joined; each thread's hold ends before it does.
                    unsafe {
                        seq(outer as u64).rc.inc();
                        let h = pt_seq_hold(outer) as *mut PtSeq;
                        for k in 0..if cfg!(miri) { 40 } else { 10_000 } {
                            let got = pt_seq_get_held(h, k % pt_seq_len_held(h), &mut status);
                            assert_eq!(status, 0);
                            pt_seq_dec(got as *mut PtSeq);
                        }
                        pt_seq_release_held(h);
                    }
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().is_ok());
        }
        // SAFETY: all threads are done; both still live.
        unsafe {
            assert!(seq(outer as u64).items.is_free());
            assert_eq!(seq(inner as u64).rc.get(), 9);
            assert_eq!(seq(outer as u64).rc.get(), 1);
            pt_seq_dec(outer);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn marked_tuples_survive_concurrent_readers() {
        let inner = make(b"li", &[1, 2]);
        let pair = make(b"t\x02li", &[inner as u64, 5]) as usize;
        mark(b"t\x02li", pair as u64);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let pair = pair as *const PtSeq;
                    let mut status = 0;
                    for _ in 0..if cfg!(miri) { 40 } else { 10_000 } {
                        // SAFETY: `pair` stays live until every thread is
                        // joined; a read field is a new reference.
                        unsafe {
                            let list = pt_seq_get(pair, 0, &mut status);
                            assert_eq!((pt_seq_get(pair, -1, &mut status), status), (5, 0));
                            pt_seq_dec(list as *mut PtSeq);
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().is_ok());
        }
        // SAFETY: all threads are done; both still live.
        unsafe {
            assert_eq!(seq(inner as u64).rc.get(), 2);
            pt_seq_dec(pair as *mut PtSeq);
            pt_seq_dec(inner);
        }
    }

    /// A list marked, then given a fresh element, then marked again (two
    /// executor blocks) shares that element safely; and marking a new
    /// container that reaches the list while other threads read it (a
    /// submit during a running task) neither races nor loses counts.
    #[test]
    fn remarking_after_a_store_and_marking_during_reads_keep_counts() {
        let list = make(b"lli", &[]);
        mark(b"lli", list as u64);
        let fresh = make(b"li", &[1]);
        // SAFETY: both live; the push adds the list's own reference.
        unsafe { pt_seq_push(list, fresh as u64) };
        mark(b"lli", list as u64);
        let p = list as usize;
        let readers: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(move || {
                    let list = p as *const PtSeq;
                    let mut status = 0;
                    for _ in 0..if cfg!(miri) { 40 } else { 10_000 } {
                        // SAFETY: `list` stays live until every thread is
                        // joined; a read element is a new reference.
                        unsafe {
                            let got = pt_seq_get(list, -1, &mut status);
                            pt_seq_dec(got as *mut PtSeq);
                        }
                    }
                })
            })
            .collect();
        let outer = make(b"llli", &[list as u64]);
        mark(b"llli", outer as u64);
        for t in readers {
            assert!(t.join().is_ok());
        }
        // SAFETY: all threads are done; every list is live.
        unsafe {
            assert_eq!(seq(fresh as u64).rc.get(), 2);
            pt_seq_dec(outer);
            pt_seq_dec(list);
            assert_eq!(seq(fresh as u64).rc.get(), 1);
            pt_seq_dec(fresh);
        }
    }

    /// A value stored into a marked container is marked with what it
    /// reaches; one stored into an unmarked container is not.
    #[test]
    fn values_stored_into_marked_containers_are_marked() {
        let (a, b, c) = (make(b"li", &[1]), make(b"li", &[2]), make(b"li", &[3]));
        let outer = make(b"lli", &[a as u64]);
        let plain = make(b"lli", &[]);
        mark(b"lli", outer as u64);
        let marked = |p: *mut PtSeq| {
            // SAFETY: every list here is live until the end of the test.
            unsafe { seq(p as u64) }.rc.is_marked()
        };
        // SAFETY: all lists live; each store adds its own reference.
        unsafe {
            pt_seq_push(plain, b as u64);
            assert!(!marked(b));
            pt_seq_push(outer, b as u64);
            assert_eq!(pt_list_set(outer, 0, c as u64), 0);
            assert!(marked(b) && marked(c));
            [a, b, c, outer, plain]
                .into_iter()
                .for_each(|p| pt_seq_dec(p));
        }
    }

    /// A marked list goes to another thread, which changes it, and comes
    /// back: the join orders every count operation, so none is lost.
    #[test]
    fn a_marked_list_handed_between_threads_keeps_its_counts() {
        let inner = make(b"li", &[7]);
        let outer = make(b"lli", &[inner as u64, inner as u64]) as usize;
        mark(b"lli", outer as u64);
        let item = inner as u64;
        let worker = std::thread::spawn(move || {
            let outer = outer as *const PtSeq;
            let fresh = make(b"li", &[8]);
            // SAFETY: `outer` is live and this thread alone uses it until
            // the join; `fresh`'s reference moves into the list.
            unsafe {
                assert_eq!(pt_list_set(outer, 0, fresh as u64), 0);
                pt_seq_dec(fresh);
                pt_seq_push(outer, item);
            }
        });
        assert!(worker.join().is_ok());
        // SAFETY: the worker is done; every value is live.
        unsafe {
            assert_eq!(shown(outer as *const PtSeq), "[[8], [7], [7]]");
            assert_eq!(seq(inner as u64).rc.get(), 3);
            pt_seq_dec(outer as *mut PtSeq);
            assert_eq!(seq(inner as u64).rc.get(), 1);
            pt_seq_dec(inner);
        }
    }

    /// Ordinary accesses keep Python bounds and overwrite stale status on
    /// success/failure. Invalid stores leave the list untouched, even marked.
    #[test]
    fn integer_access_preserves_bounds_status_and_marked_stores() {
        integer_bounds(pt_seq_get, pt_list_set);
        integer_bounds(pt_int_list_get, pt_int_list_set);
    }

    fn integer_bounds(
        get: unsafe extern "C" fn(*const PtSeq, i64, *mut u8) -> u64,
        set: unsafe extern "C" fn(*const PtSeq, i64, u64) -> u8,
    ) {
        for marked in [false, true] {
            for values in [&[][..], &[10, 20, 30][..]] {
                let list = make(b"li", values);
                if marked {
                    mark(b"li", list as u64);
                }
                let mut status = 9;
                // SAFETY: list and status stay live; integer slots own no refs.
                unsafe {
                    for i in [i64::MIN, -4, 3, i64::MAX] {
                        assert_eq!(get(list, i, &mut status), 0);
                        assert_eq!(status, 1);
                        assert_eq!(set(list, i, 99), 1);
                    }
                    assert_eq!(&*seq(list as u64).items.borrow(), values);
                    if values.is_empty() {
                        for i in [-1, 0, 1] {
                            assert_eq!(get(list, i, &mut status), 0);
                            assert_eq!(status, 1);
                            assert_eq!(set(list, i, 99), 1);
                        }
                    } else {
                        assert_eq!(set(list, -3, u64::MAX), 0);
                        assert_eq!(set(list, -1, 7), 0);
                        assert_eq!(get(list, 0, &mut status), u64::MAX);
                        assert_eq!(status, 0);
                        seq(list as u64).rc.inc();
                        let held = pt_seq_hold(list) as *mut PtSeq;
                        // Ordinary reads still borrow under an existing hold.
                        assert_eq!(get(list, -1, &mut status), 7);
                        assert_eq!(status, 0);
                        assert_eq!(pt_seq_get_held(held, -1, &mut status), 7);
                        assert_eq!(pt_seq_item_held(held, -1, &mut status), 7);
                        pt_seq_release_held(held);
                    }
                    assert!(seq(list as u64).items.is_free());
                    pt_seq_dec(list);
                }
            }
        }
    }

    #[test]
    fn integer_access_leaves_owned_element_fallbacks_counted() {
        for marked in [false, true] {
            let a = make(b"li", &[1]);
            let b = make(b"li", &[2]);
            let outer = make(b"lli", &[a as u64]);
            if marked {
                mark(b"lli", outer as u64);
            }
            let mut status = 9;
            // SAFETY: all sequences live; each read gives its own reference.
            unsafe {
                assert_eq!(pt_seq_get(outer, -1, &mut status), a as u64);
                assert_eq!(status, 0);
                assert_eq!(seq(a as u64).rc.get(), 3);
                assert_eq!(pt_list_set(outer, 1, b as u64), 1);
                assert_eq!(seq(b as u64).rc.get(), 1);
                assert_eq!(pt_list_set(outer, 0, b as u64), 0);
                assert_eq!(seq(a as u64).rc.get(), 2);
                assert_eq!(seq(b as u64).rc.get(), 2);
                assert_eq!(seq(b as u64).rc.is_marked(), marked);
                pt_seq_dec(a); // read result
                pt_seq_dec(outer);
                assert_eq!(seq(b as u64).rc.get(), 1);
                pt_seq_dec(a);
                pt_seq_dec(b);
            }
        }
    }

    #[test]
    fn integer_access_keeps_shared_reads_synchronized() {
        integer_shared_reads(pt_seq_get);
        integer_shared_reads(pt_int_list_get);
    }

    fn integer_shared_reads(get: unsafe extern "C" fn(*const PtSeq, i64, *mut u8) -> u64) {
        let list = make(b"li", &[1, 2, 3]);
        mark(b"li", list as u64);
        let address = list as usize;
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let list = address as *const PtSeq;
                    let mut status = 9;
                    for i in 0..if cfg!(miri) { 8 } else { 10_000 } {
                        // SAFETY: owner keeps list live until every reader joins.
                        unsafe {
                            assert_eq!(get(list, i % 3, &mut status), (i % 3 + 1) as u64);
                            assert_eq!(status, 0);
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            assert!(thread.join().is_ok());
        }
        // SAFETY: all readers joined; owner now gives up its sole reference.
        unsafe {
            assert!(seq(list as u64).items.is_free());
            assert_eq!(seq(list as u64).rc.get(), 1);
            pt_seq_dec(list);
        }
    }

    #[test]
    fn indexing_wraps_negatives_and_reports_range() {
        let s = make(b"li", &[10, 20, 30]);
        let mut status = 9;
        // SAFETY: `s` and `status` are live.
        unsafe {
            assert_eq!((pt_seq_get(s, -1, &mut status), status), (30, 0));
            pt_seq_get(s, 3, &mut status);
            assert_eq!(status, 1);
            assert_eq!(pt_list_set(s, -3, 11), 0);
            assert_eq!((pt_seq_get(s, 0, &mut status), status), (11, 0));
            assert_eq!(pt_list_set(s, -4, 0), 1);
            pt_seq_dec(s);
        }
    }

    #[test]
    fn ranges_show_and_compare_as_python_inside_lists() {
        let empty = make(b"r", &[0, 0, 1]);
        let also_empty = make(b"r", &[5, 2, 3]);
        let odd = make(b"r", &[1, 9, 2]);
        let xs = make(b"lr", &[empty as u64, odd as u64]);
        let ys = make(b"lr", &[also_empty as u64, odd as u64]);
        // SAFETY: every sequence here is live until dropped below.
        unsafe {
            assert_eq!(shown(xs), "[range(0, 0), range(1, 9, 2)]");
            assert_eq!(pt_seq_eq(empty, also_empty), 1);
            assert_eq!(pt_seq_eq(xs, ys), 1);
            assert_eq!(pt_seq_eq(empty, odd), 0);
            [xs, ys, empty, also_empty, odd]
                .into_iter()
                .for_each(|s| pt_seq_dec(s));
        }
    }

    #[test]
    fn dropping_releases_what_slots_own() {
        let inner = make(b"li", &[1]);
        let outer = make(b"lli", &[inner as u64, inner as u64]);
        // SAFETY: live until the final decs.
        unsafe {
            assert_eq!(seq(inner as u64).rc.get(), 3);
            pt_seq_dec(outer);
            assert_eq!(seq(inner as u64).rc.get(), 1);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn freeing_drops_each_counted_field_and_no_plain_one() {
        let list = make(b"li", &[1]);
        let text = pstr::copied_ptr("a text too long to sit in its object");
        let (l, t) = (list as u64, text as u64);
        // A plain field holds a value no reference could be: dropping it
        // as one would fault. Counted fields stand first, last, between
        // plain ones, after a nested tuple, a dict and an optional, in a
        // record and an object (whose names follow the field types).
        let odd = 0xdead_beef_0001;
        let inner = |items: &[u64]| make(b"t\x02ili", items) as u64;
        // A type, its items (made when the case runs), and how many of
        // them are the list and the text.
        type Case<'a> = (&'static [u8], &'a dyn Fn() -> Vec<u64>, usize, usize);
        let cases: [Case; 9] = [
            (b"t\x03ilif", &|| vec![odd, l, odd], 1, 0),
            (b"t\x04liisli", &|| vec![l, odd, t, l], 2, 1),
            (b"t\x03sbs", &|| vec![t, 1, t], 0, 2),
            (b"t\x03t\x02ililis", &|| vec![inner(&[odd, l]), l, t], 2, 1),
            (
                b"t\x03diilis",
                &|| vec![make(b"dii", &[]) as u64, l, t],
                1,
                1,
            ),
            (b"t\x04olinolis", &|| vec![0, 0, l, t], 1, 1),
            (b"t\x03oliii", &|| vec![l, odd, odd], 1, 0),
            (b"c\x03lisi\x01P\x01z\x01y\x01x", &|| vec![l, t, odd], 1, 1),
            (
                b"p\x03ilis\x01P\x01z\x01y\x01x\x00\x00",
                &|| vec![odd, l, t],
                1,
                1,
            ),
        ];
        for (desc, items, lists, texts) in cases {
            // Made here, so each case holds only its own references.
            let items = items();
            let whole = make(desc, &items);
            // SAFETY: every sequence and string here is live and ours.
            unsafe {
                // The nested ones are the whole's alone from here.
                let nested = items.iter().zip(Slots::new(desc));
                nested.for_each(|(v, ty)| {
                    if matches!(kind(ty), Kind::Tuple | Kind::Dict) {
                        pt_seq_dec(*v as *mut PtSeq);
                    }
                });
                let held = |n: usize| 1 + n;
                let (lists, texts) = (held(lists), held(texts));
                assert_eq!(seq(l).rc.get(), lists, "{desc:?}");
                assert_eq!(pstr::borrow(text).rc.get(), texts, "{desc:?}");
                pt_seq_dec(whole);
                assert_eq!(
                    (seq(l).rc.get(), pstr::borrow(text).rc.get()),
                    (1, 1),
                    "{desc:?}"
                );
            }
        }
        // SAFETY: the last references.
        unsafe {
            pt_seq_dec(list);
            pstr::pt_str_dec(text);
        }
    }

    #[test]
    fn dropping_allocates_only_for_sequences_in_slots() {
        let inner = make(b"li", &[1]);
        let flat = make(b"ls", &[]);
        let outer = make(b"lli", &[inner as u64]);
        // SAFETY: live until each reference is dropped.
        unsafe {
            pt_seq_inc(inner);
            let mut todo = Vec::new();
            drop_one(inner as u64, &mut todo);
            drop_one(flat as u64, &mut todo);
            assert_eq!(todo.capacity(), 0);
            drop_one(outer as u64, &mut todo);
            assert_eq!(todo, vec![inner as u64]);
            free_all(todo);
            assert_eq!(seq(inner as u64).rc.get(), 1);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn sliced_heap_elements_survive_source_destruction() {
        let inner = make(b"li", &[7]);
        let source = make(b"lli", &[inner as u64, inner as u64]);
        // SAFETY: source and inner are live; slicing borrows source and
        // adds owned references to each selected element before returning.
        unsafe {
            let selected = pt_list_slice(source, 0, 0, -1, 0);
            pt_seq_dec(source);
            pt_seq_dec(inner);
            assert_eq!(shown(selected), "[[7], [7]]");
            let nested = seq(selected as u64).items.borrow()[0];
            pt_seq_push(nested as *const PtSeq, 9);
            assert_eq!(shown(selected), "[[7, 9], [7, 9]]");
            pt_seq_dec(selected);
        }
    }

    #[test]
    fn copies_are_shallow_and_independent() {
        let inner = make(b"li", &[1]);
        let outer = make(b"lli", &[inner as u64]);
        // SAFETY: live until the final decs.
        unsafe {
            let copy = pt_list_copy(outer);
            assert_eq!(seq(inner as u64).rc.get(), 3);
            assert_eq!(pt_seq_eq(copy, outer), 1);
            pt_seq_push(copy, inner as u64);
            assert_eq!((pt_seq_len(copy), pt_seq_len(outer)), (2, 1));
            pt_seq_dec(copy);
            assert_eq!(seq(inner as u64).rc.get(), 2);
            pt_seq_dec(outer);
            pt_seq_dec(inner);
        }
    }

    #[test]
    fn exceptions_show_their_argument_and_compare_by_identity() {
        let word = pstr::into_ptr(PtStr::new("bad".into()));
        let bad = make(b"x0s", &[word as u64]);
        let bare = make(b"x1", &[]);
        let wrapped = make(b"x2x", &[bad as u64]);
        let maybe = make(b"x3ob", &[0]);
        let pair = make(
            b"x0t\x02if",
            &[make(b"t\x02if", &[7, 0.5f64.to_bits()]) as u64],
        );
        let all = make(b"lx", &[bad as u64, bare as u64, wrapped as u64]);
        assert_eq!(
            shown(all),
            "[ValueError('bad'), IndexError(), ZeroDivisionError(ValueError('bad'))]"
        );
        let messages =
            [bad, bare, wrapped, maybe, pair].map(|e| exc_message(e as u64).expect("shallow"));
        assert_eq!(messages, ["bad", "", "bad", "None", "(7, 0.5)"]);
        assert_eq!(exc_kind(wrapped as u64), 2);
        assert!(eq(b"x", bad as u64, bad as u64));
        assert!(!eq(b"x", bad as u64, bare as u64));
        // SAFETY: each is live and dropped once; the slots keep the
        // string and the inner exception alive until their owners go.
        unsafe {
            let inner = seq(pair as u64).items.borrow()[0];
            pt_seq_dec(inner as *mut PtSeq);
            pstr::pt_str_dec(word);
            [all, bad, bare, wrapped, maybe, pair]
                .into_iter()
                .for_each(|s| pt_seq_dec(s));
        }
    }

    /// A `repr` keeps every container it queued children of borrowed
    /// until it is done, so none of those children can be replaced and
    /// freed before it is shown; a marking walk releases what it held.
    #[test]
    fn walks_hold_their_containers_until_done() {
        let inner = make(b"ls", &[]);
        let word = crate::str::into_ptr(PtStr::new("w".into()));
        // SAFETY: both live; the list takes its own reference.
        unsafe {
            pt_seq_push(inner, word as u64);
            pstr::pt_str_dec(word);
        }
        let outer = make(b"lls", &[inner as u64]);
        // SAFETY: `outer` keeps `inner` alive; the walks below see it
        // owned by its parent alone.
        unsafe { pt_seq_dec(inner) };
        let free = |p: *mut PtSeq| {
            // SAFETY: both lists are live until the end of the test.
            unsafe { seq(p as u64) }.items.is_free()
        };
        let mut held = Held::new();
        let mut out = String::new();
        assert_eq!(
            repr_holding(b"lls", outer as u64, &mut out, &mut held),
            Ok(())
        );
        assert_eq!(
            (out.as_str(), free(outer), free(inner)),
            ("[['w']]", false, false)
        );
        // Children go first: `inner` is free while `outer`, which keeps
        // it alive, is still held.
        assert!(held.release_last());
        assert_eq!((free(outer), free(inner)), (false, true));
        assert!(held.release_last() && !held.release_last());
        assert!(free(outer));
        mark(b"lls", outer as u64);
        assert!(free(outer) && free(inner));
        // SAFETY: the test's one reference, which frees both.
        unsafe { pt_seq_dec(outer) };
    }

    /// A walk that stops early still releases deepest first: each link
    /// of the chain is owned by its parent alone.
    #[test]
    #[cfg_attr(miri, ignore = "a 10,000-link chain is too slow under Miri")]
    fn a_walk_cut_short_releases_children_before_parents() {
        let mut links = vec![make(b"x0", &[])];
        for _ in 0..MAX_NESTING {
            let next = make(b"x0x", &[links[links.len() - 1] as u64]);
            // SAFETY: `next` holds its own reference.
            unsafe { pt_seq_dec(links[links.len() - 1]) };
            links.push(next);
        }
        links.reverse();
        let free = |p: *mut PtSeq| {
            // SAFETY: every link is live while the head is.
            unsafe { seq(p as u64) }.items.is_free()
        };
        let mut held = Held::new();
        let mut out = String::new();
        assert_eq!(
            repr_holding(b"x0x", links[0] as u64, &mut out, &mut held),
            Err(TooDeep)
        );
        let mut busy: Vec<usize> = (0..links.len()).filter(|&i| !free(links[i])).collect();
        assert!(busy.len() > 1, "the walk held a chain");
        while let Some(deepest) = busy.pop() {
            assert!(held.release_last());
            assert!(free(links[deepest]));
            assert!(busy.iter().all(|&i| !free(links[i])), "parents still held");
        }
        assert!(!held.release_last());
        // SAFETY: the head's one reference, which frees the chain.
        unsafe { pt_seq_dec(links[0]) };
    }

    #[test]
    fn equality_counts_each_container_toward_the_limit() {
        assert_eq!(deeper(0), 1);
        assert_eq!(deeper(MAX_NESTING - 1), MAX_NESTING);
    }

    #[test]
    fn deep_exception_chains_render_to_the_limit_and_free_in_a_loop() {
        // `e = ValueError(e)` repeatedly, as a list element: the list
        // counts toward the nesting too, as in `run`.
        let chain = |n: usize| {
            let mut e = make(b"x0", &[]);
            for _ in 1..n {
                let next = make(b"x0x", &[e as u64]);
                // SAFETY: `next` holds its own reference to `e`.
                unsafe { pt_seq_dec(e) };
                e = next;
            }
            e
        };
        for (n, fits) in [(MAX_NESTING - 1, true), (MAX_NESTING, false)] {
            let e = chain(n);
            let xs = make(b"lx", &[e as u64]);
            // SAFETY: both live until dropped here.
            unsafe {
                assert_eq!(super::shown(xs).is_ok(), fits, "{n}");
                assert!(seq(xs as u64).items.is_free(), "{n}: released");
                assert_eq!(exc_message(e as u64), Ok(String::new()));
                pt_seq_dec(e);
                pt_seq_dec(xs);
            }
        }
        // A chain far deeper than any native stack frees without recursing.
        let long = chain(1_000_000);
        // SAFETY: the last reference.
        unsafe { pt_seq_dec(long) };
    }

    #[test]
    fn optional_slots_box_scalars_and_hold_references_directly() {
        let five = make(b"t\x01i", &[5]);
        let six = make(b"t\x01i", &[6]);
        let xs = make(b"loi", &[0, five as u64]);
        let ys = make(b"loi", &[0, six as u64]);
        // SAFETY: every sequence here is live until dropped below.
        unsafe {
            assert_eq!(shown(xs), "[None, 5]");
            assert_eq!(pt_seq_eq(xs, ys), 0);
            assert_eq!(pt_seq_eq(xs, xs), 1);
            assert_eq!(pt_list_contains(xs, 0), 1);
            // The list's references keep the boxes alive.
            pt_seq_dec(five);
            pt_seq_dec(six);
            assert_eq!(shown(ys), "[None, 6]");
            pt_seq_dec(xs);
            pt_seq_dec(ys);
        }
        let inner = make(b"li", &[1]);
        let nested = make(b"loli", &[inner as u64, 0]);
        assert_eq!(shown(nested), "[[1], None]");
        // SAFETY: as above.
        unsafe {
            pt_seq_dec(inner);
            pt_seq_dec(nested);
        }
    }
}

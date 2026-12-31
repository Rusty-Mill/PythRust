//! Dicts and sets: sequences ([`crate::seq`]) whose slots keep insertion
//! order, `key, value` pairs for a dict and keys for a set, with a hash
//! index over the keys. Descriptors: `d`, the key type and the value
//! type; `e` and the element type. A view (`v`, `k`/`v`/`i` for keys,
//! values or items, and the item type) is a list-like snapshot.
//!
//! Keys are ints, strings, bools, `None`, and tuples and optionals of
//! them (inference allows no other), so hashing never meets a float, a
//! list or a table. Removing an entry (`d.pop`, `del d[k]`, D70) shifts
//! the later ones down and rebuilds the index. Where the keys are not
//! ints or bools the index keeps their hashes ([`Index::Hashed`], D357).

#![allow(unsafe_code)] // Slots are pointers; the C ABI below.

use std::hash::{DefaultHasher, Hash, Hasher};

use crate::seq::{self, kind, new_seq, slot, Kind, PtSeq};

/// The open-addressing index of a dict or set: entry numbers by hash,
/// probed as [`Probe`] walks, at most half full. A slot holds its entry
/// number plus one and a free slot zero, read as [`EMPTY`]: a new index
/// is zeroed memory as the allocator hands it over, with no pass to
/// fill it. A slot is four bytes while every entry number fits in them
/// ([`NARROW`]) and eight past that: the index is the memory a search
/// touches at random, so its size is most of what a large table costs
/// to build and to search (D340).
///
/// A table whose keys are not ints or bools (strings, tuples) keeps in
/// each slot, above the entry number, the low half of its key's hash
/// ([`Index::Hashed`]). Hashing such a key reads the memory it points
/// to, so an index that grew by hashing every key again read every key
/// the table holds, wherever it lay; with the hash in the slot the
/// entries move without their keys being read, and a search reads only
/// the keys whose hash matches. Its walk is by that half of the hash,
/// so a slot says all that placing its entry again needs. Past
/// [`NARROW`] slots such a table has plain slots like any other.
#[derive(Debug)]
pub enum Index {
    Narrow(Vec<u32>),
    Wide(Vec<usize>),
    Hashed(Vec<u64>),
}

/// Where a search that missed ended: the free slot `at`, and the hash
/// that led there, which the slot keeps when the key goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Free {
    at: usize,
    hash: usize,
}

const EMPTY: usize = usize::MAX;

/// The most slots an index of four-byte slots has. It is at most half
/// full, so its entry numbers stay under `u32::MAX` and each plus one
/// fits a slot. Tests take it small, to reach the wide form.
const NARROW: usize = if cfg!(test) { 512 } else { 1 << 31 };

/// The most slots an index that keeps hashes has while it stays half
/// free. A larger one fills to three quarters: its eight-byte slots
/// then take between the memory four-byte ones would and twice it, by
/// how full it is (twice it up to this size, 65,536 bytes more a table
/// at most). That is new memory from the system at each growth and
/// most of what building a large table costs, and a walk passes a slot
/// of another key by its hash with no key read. A native corpus
/// program crosses the real value (`large_keyed_tables`, D357), since
/// tests take it small. A small index is memory already at hand, and
/// there the shorter walks of a half-free one are worth more.
const ROOMY: usize = if cfg!(test) { 64 } else { 1 << 14 };

// The cast in `Index::set` keeps an entry number only under this.
const _: () = assert!(NARROW / 2 < u32::MAX as usize);
// And an index that keeps hashes, three quarters full, under it too.
const _: () = assert!(NARROW / 4 * 3 < u32::MAX as usize);

impl Default for Index {
    fn default() -> Index {
        Index::Narrow(Vec::new())
    }
}

impl Index {
    /// An index of `slots` free slots: zeroes. `hashed` asks for slots
    /// that keep their keys' hashes, which only a narrow index has.
    fn free(slots: usize, hashed: bool) -> Index {
        match (slots <= NARROW, hashed) {
            (true, true) => Index::Hashed(vec![0; slots]),
            (true, false) => Index::Narrow(vec![0; slots]),
            (false, _) => Index::Wide(vec![0; slots]),
        }
    }

    /// An index for `entries` entries whose slots keep hashes, where
    /// it may: the least that [`Index::holds`] them.
    fn room(entries: usize) -> Index {
        let half = (entries * 2).next_power_of_two();
        if half <= ROOMY {
            return Index::free(half, true);
        }
        let tight = (entries * 4).div_ceil(3).next_power_of_two().max(ROOMY * 2);
        if tight <= NARROW {
            return Index::free(tight, true);
        }
        Index::free(half, false)
    }

    /// Whether `entries` entries leave this index as free as it must
    /// stay: half of it, or a quarter where the slots keep hashes and
    /// there are more than [`ROOMY`] of them.
    fn holds(&self, entries: usize) -> bool {
        match self {
            Index::Hashed(slots) if slots.len() > ROOMY => entries * 4 <= slots.len() * 3,
            _ => entries * 2 <= self.len(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Index::Narrow(slots) => slots.len(),
            Index::Wide(slots) => slots.len(),
            Index::Hashed(slots) => slots.len(),
        }
    }

    /// The entry number in slot `at`, [`EMPTY`] for a free slot.
    fn entry(&self, at: usize) -> Option<usize> {
        match self {
            Index::Narrow(slots) => slots.get(at).map(|e| (*e as usize).wrapping_sub(1)),
            Index::Wide(slots) => slots.get(at).map(|e| e.wrapping_sub(1)),
            Index::Hashed(slots) => slots.get(at).map(|e| (*e as u32 as usize).wrapping_sub(1)),
        }
    }

    /// Puts `entry`, whose key hashes to `hash`, in slot `at`, as
    /// itself plus one, under the half of the hash where the slots keep
    /// one. An index of four-byte entry numbers holds only those under
    /// `u32::MAX` ([`NARROW`]), so the cast keeps it and the sum does
    /// not wrap.
    fn set(&mut self, at: usize, entry: usize, hash: usize) {
        match self {
            Index::Narrow(slots) => {
                debug_assert!(entry < u32::MAX as usize);
                if let Some(slot) = slots.get_mut(at) {
                    *slot = (entry as u32).wrapping_add(1);
                }
            }
            Index::Wide(slots) => {
                if let Some(slot) = slots.get_mut(at) {
                    *slot = entry.wrapping_add(1);
                }
            }
            Index::Hashed(slots) => {
                debug_assert!(entry < u32::MAX as usize);
                if let Some(slot) = slots.get_mut(at) {
                    *slot = tagged(hash, entry);
                }
            }
        }
    }
}

/// A slot of an [`Index::Hashed`]: `entry` plus one under the low half
/// of its key's `hash`.
fn tagged(hash: usize, entry: usize) -> u64 {
    u64::from(hash as u32) << 32 | u64::from((entry as u32).wrapping_add(1))
}

/// The entry number in a slot of an [`Index::Hashed`] that is not free.
fn entry_of(slot: u64) -> usize {
    (slot as u32 as usize).wrapping_sub(1)
}

/// The half of its key's hash a slot of an [`Index::Hashed`] keeps:
/// such an index is walked by this half alone ([`walk`]), so the slot
/// says all that placing its entry again needs.
fn half_of(slot: u64) -> usize {
    (slot >> 32) as usize
}

/// The walk of an [`Index::Hashed`] of `slots` slots for `hash`.
fn walk(hash: usize, slots: usize) -> Probe {
    Probe::new(hash as u32 as usize, slots)
}

/// The slots to try for a hash, in order: CPython's walk. It starts at
/// the hash's low bits, so keys that are consecutive ints sit side by
/// side, and each next slot mixes in higher bits of the hash, so hashes
/// alike in their low bits part ways. Once those bits are used up the
/// step `5 * at + 1` visits every slot of a power-of-two table, so a
/// walk always reaches the free slot a half-full index has.
struct Probe {
    at: usize,
    perturb: usize,
    mask: usize,
}

impl Probe {
    /// The walk for `hash` over `slots` slots, a power of two.
    fn new(hash: usize, slots: usize) -> Probe {
        let mask = slots - 1;
        Probe {
            at: hash & mask,
            perturb: hash,
            mask,
        }
    }

    fn step(&mut self) {
        self.perturb >>= 5;
        let next = self.at.wrapping_mul(5).wrapping_add(self.perturb);
        self.at = next.wrapping_add(1) & self.mask;
    }
}

/// Slots per entry: 2 for a dict, else 1.
pub(crate) fn stride(desc: &[u8]) -> usize {
    // A dict's or a set's own type says which it is in its first byte:
    // no call for the kind at each search.
    match desc.first() {
        Some(b'd') => return 2,
        Some(b'e') => return 1,
        _ => {}
    }
    match kind(desc) {
        Kind::Dict => 2,
        _ => 1,
    }
}

/// How many entries `slots` slots of a sequence of type `desc` make:
/// halved for a dict, by a shift, and never divided by a stride read at
/// run time, which every `len` and loop step would pay for.
pub(crate) fn entries(desc: &[u8], slots: usize) -> usize {
    match desc.first() {
        Some(b'd') => slots / 2,
        Some(b'l' | b't' | b'e') => slots,
        _ => slots / stride(desc),
    }
}

/// Feeds key `v` of type `desc`, inside `depth` tuples, to `h`,
/// consistently with `seq::eq`, queuing a tuple's fields on `todo`.
fn hash_step(
    desc: &'static [u8],
    v: u64,
    depth: usize,
    h: &mut DefaultHasher,
    todo: &mut Vec<(&'static [u8], u64, usize)>,
) {
    match kind(desc) {
        // As `str` hashes: its bytes, then a byte no UTF-8 holds.
        Kind::Str => {
            // SAFETY: a string key holds a live string.
            h.write(unsafe { crate::str::borrow(v as *const crate::str::PtStr) }.bytes());
            h.write_u8(0xff);
        }
        Kind::Opt if v == 0 => 0u8.hash(h),
        Kind::Opt => todo.push((seq::opt(desc).0, seq::present(desc, v), depth)),
        Kind::Tuple => {
            let depth = seq::deeper(depth);
            // SAFETY: a tuple key holds a live tuple, whose fields never
            // change, so they outlive the borrow.
            let t = unsafe { seq::seq(v) };
            let fields = t.items.borrow();
            let queued = fields.iter().enumerate().rev();
            todo.extend(queued.map(|(k, f)| (slot(t.desc, k), *f, depth)));
        }
        _ => v.hash(h),
    }
}

/// Whether `ty` starts a type that is one descriptor byte long: a
/// number, a bool, `None` or a string.
fn one_byte(ty: u8) -> bool {
    matches!(ty, b'i' | b'f' | b'b' | b'n' | b's')
}

/// The key type of table `t`. A one-byte key type is read straight off
/// the table's descriptor: no walk of it for each lookup.
fn key_desc(t: &PtSeq) -> &'static [u8] {
    match t.desc {
        [b'd' | b'e', key, ..] if one_byte(*key) => t.desc.get(1..2).unwrap_or_default(),
        _ => match flat_tuple_key(t.desc) {
            Some((key, _)) => key,
            None => slot(t.desc, 0),
        },
    }
}

/// The key type of table type `desc`, and what follows it (a dict's
/// value type), when the key is a tuple of numbers, bools, `None`s and
/// strings: such a tuple's type is its tag, its count and a byte a
/// field, so both are read off the bytes. A lookup by a pair of ints
/// otherwise walked the descriptor twice, which cost more than its hash.
fn flat_tuple_key(desc: &'static [u8]) -> Option<(&'static [u8], &'static [u8])> {
    let [b'd' | b'e', b't', n, rest @ ..] = desc else {
        return None;
    };
    let n = usize::from(*n);
    if !rest.get(..n)?.iter().all(|ty| one_byte(*ty)) {
        return None;
    }
    // The key's slice runs on to the descriptor's end, as the walk's does.
    Some((desc.get(1..)?, rest.get(n..)?))
}

/// The value type of dict `d`. After a one-byte key type, a one-byte
/// value type is read straight off the dict's descriptor.
fn value_desc(d: &PtSeq) -> &'static [u8] {
    match d.desc {
        [b'd', key, value] if one_byte(*key) && one_byte(*value) => {
            d.desc.get(2..).unwrap_or_default()
        }
        _ => match flat_tuple_key(d.desc) {
            Some((_, value)) => value,
            None => slot(d.desc, 1),
        },
    }
}

/// The bytes of string key `v`.
///
/// # Safety
///
/// `v` is a live string, which outlives the returned borrow.
unsafe fn key_bytes<'a>(v: u64) -> &'a [u8] {
    // SAFETY: guaranteed by the caller.
    unsafe { crate::str::borrow(v as *const crate::str::PtStr) }.bytes()
}

/// Both halves of the 128-bit product of `a` and `b`, folded together:
/// every bit of either reaches the low bits [`Probe`] starts from.
fn fold(a: u64, b: u64) -> u64 {
    let wide = u128::from(a) * u128::from(b);
    (wide as u64) ^ ((wide >> 64) as u64)
}

/// The hash of a string key's bytes, eight at a time. The keys of a
/// table were never secret (the hasher before this one was unkeyed
/// too), so this only has to spread them, and is a few multiplies for
/// a short key.
///
/// Every read is a whole word or half-word, never a byte at a time: the
/// last eight bytes of a key of eight or more are read as one word that
/// overlaps the one before, and a shorter key as two overlapping halves
/// or three of its bytes, so every byte is read whatever the length.
fn hash_bytes(bytes: &[u8]) -> usize {
    const A: u64 = 0x9e37_79b9_7f4a_7c15;
    const B: u64 = 0xc2b2_ae3d_27d4_eb4f;
    let mut h = bytes.len() as u64 ^ B;
    let Some((last, _)) = bytes
        .last_chunk::<8>()
        .map(|w| (u64::from_le_bytes(*w), ()))
    else {
        return fold(fold(h ^ short_word(bytes), A), B) as usize;
    };
    let (words, _) = bytes.as_chunks::<8>();
    for word in words {
        h = fold(h ^ u64::from_le_bytes(*word), A);
    }
    fold(fold(h ^ last, A), B) as usize
}

/// The bytes of a key shorter than a word, as one: its first and last
/// four, or for fewer than four its first, middle and last.
fn short_word(bytes: &[u8]) -> u64 {
    if let (Some(first), Some(last)) = (bytes.first_chunk::<4>(), bytes.last_chunk::<4>()) {
        return u64::from(u32::from_le_bytes(*first)) << 32 | u64::from(u32::from_le_bytes(*last));
    }
    match bytes {
        [] => 0,
        [first, .., last] => {
            let middle = bytes.get(bytes.len() / 2).copied().unwrap_or(0);
            u64::from(*first) << 16 | u64::from(middle) << 8 | u64::from(*last)
        }
        [only] => u64::from(*only) << 16 | u64::from(*only) << 8 | u64::from(*only),
    }
}

/// Whether key type `desc` is a tuple of only ints, bools and `None`s,
/// read straight off its bytes (each such field is one byte, after the
/// count). Two such tuples are equal exactly when their slots are, so
/// one is hashed and compared as a run of slots: no walk, no work list.
fn slots_only(desc: &[u8]) -> bool {
    let [b't', n, rest @ ..] = desc else {
        return false;
    };
    (rest.get(..usize::from(*n)))
        .is_some_and(|fields| fields.iter().all(|ty| matches!(ty, b'i' | b'b' | b'n')))
}

/// The field types of key type `desc` when it is a tuple of ints, bools,
/// `None`s and strings, a byte each: such a key is hashed and compared
/// field by field, a string by its bytes, with no walk.
fn leaf_fields(desc: &[u8]) -> Option<&[u8]> {
    let [b't', n, rest @ ..] = desc else {
        return None;
    };
    let fields = rest.get(..usize::from(*n))?;
    (fields.iter())
        .all(|ty| matches!(ty, b'i' | b'b' | b'n' | b's'))
        .then_some(fields)
}

/// The hash of a [`leaf_fields`] tuple: [`hash_slots`] over its slots,
/// with a string's slot standing for the hash of its bytes.
///
/// # Safety
///
/// `v` is a live tuple with those `fields`.
unsafe fn hash_leaves(fields: &[u8], v: u64) -> usize {
    const A: u64 = 0x9e37_79b9_7f4a_7c15;
    // SAFETY: guaranteed by the caller.
    let slots = unsafe { seq::seq(v) }.items.borrow();
    let mut h = slots.len() as u64;
    for (slot, ty) in slots.iter().zip(fields) {
        let part = match ty {
            // SAFETY: a string field holds a live string.
            b's' => hash_bytes(unsafe { key_bytes(*slot) }) as u64,
            _ => *slot,
        };
        h = fold(h ^ part, A);
    }
    fold(h, A) as usize
}

/// Whether [`leaf_fields`] tuples `a` and `b` are equal.
///
/// # Safety
///
/// `a` and `b` are live tuples with those `fields`.
unsafe fn same_leaves(fields: &[u8], a: u64, b: u64) -> bool {
    // SAFETY: guaranteed by the caller.
    let (x, y) = unsafe { (seq::seq(a).items.borrow(), seq::seq(b).items.borrow()) };
    x.len() == y.len()
        && (x.iter().zip(y.iter()).zip(fields)).all(|((p, q), ty)| match ty {
            // SAFETY: string fields hold live strings.
            b's' => p == q || unsafe { key_bytes(*p) == key_bytes(*q) },
            _ => p == q,
        })
}

/// The hash of the slots of a [`slots_only`] tuple.
fn hash_slots(slots: &[u64]) -> usize {
    const A: u64 = 0x9e37_79b9_7f4a_7c15;
    let mixed = slots
        .iter()
        .fold(slots.len() as u64, |h, v| fold(h ^ *v, A));
    fold(mixed, A) as usize
}

/// How the keys of a table are hashed and compared, decided once for a
/// search from the key's type. Only [`Keyed::Plain`] has a hash that is
/// the raw value, and it stays out of [`Index::Hashed`], whose walk is
/// by half a hash: any kind kept there must mix its hash.
#[derive(Clone, Copy)]
enum Keyed {
    /// An int or bool: its own hash, as in CPython ([`Probe`] spreads
    /// what a table's low bits would crowd, and counting keys stay in
    /// order), equal when the slots are.
    Plain,
    /// A string: by its bytes.
    Str,
    /// A [`slots_only`] tuple: by its slots.
    Slots,
    /// A [`leaf_fields`] tuple that holds a string: field by field.
    Leaves,
    /// Anything else: the general walks.
    Walked,
}

impl Keyed {
    fn of(desc: &[u8]) -> Keyed {
        match desc.first() {
            Some(b'i' | b'b') => Keyed::Plain,
            Some(b's') => Keyed::Str,
            Some(b't') if slots_only(desc) => Keyed::Slots,
            Some(b't') if leaf_fields(desc).is_some() => Keyed::Leaves,
            _ => Keyed::Walked,
        }
    }

    fn hash(self, desc: &'static [u8], v: u64) -> usize {
        match self {
            Keyed::Plain => v as usize,
            // SAFETY: a string key holds a live string.
            Keyed::Str => hash_bytes(unsafe { key_bytes(v) }),
            // SAFETY: a tuple key holds a live tuple.
            Keyed::Slots => hash_slots(&unsafe { seq::seq(v) }.items.borrow()),
            // SAFETY: as above.
            Keyed::Leaves => unsafe { hash_leaves(leaf_fields(desc).unwrap_or_default(), v) },
            Keyed::Walked => hash_walked(desc, v),
        }
    }

    /// Whether keys `a` and `b` of type `desc` are equal.
    fn same(self, desc: &'static [u8], a: u64, b: u64) -> bool {
        match self {
            Keyed::Plain => a == b,
            // SAFETY: string keys are live strings.
            Keyed::Str => a == b || unsafe { key_bytes(a) == key_bytes(b) },
            // SAFETY: tuple keys are live tuples.
            Keyed::Slots => {
                a == b || unsafe { *seq::seq(a).items.borrow() == *seq::seq(b).items.borrow() }
            }
            // SAFETY: as above.
            Keyed::Leaves => {
                a == b || unsafe { same_leaves(leaf_fields(desc).unwrap_or_default(), a, b) }
            }
            Keyed::Walked => seq::eq(desc, a, b),
        }
    }
}

fn hash_of(desc: &'static [u8], v: u64) -> usize {
    Keyed::of(desc).hash(desc, v)
}

/// The hash of a key of any type, by a walk of it.
fn hash_walked(desc: &'static [u8], v: u64) -> usize {
    // A type named through a reference still hashes as [`Keyed`] has
    // its kind, so equal keys of one type always share a hash.
    match kind(desc) {
        Kind::Int | Kind::Bool => return v as usize,
        // SAFETY: a string key holds a live string.
        Kind::Str => return hash_bytes(unsafe { key_bytes(v) }),
        _ => {}
    }
    // A loop with its own stack, as `seq::eq`, so key nesting never
    // depends on the thread's stack (D177).
    let mut h = DefaultHasher::new();
    // Empty until a tuple or optional key queues what it holds: an int
    // or string key is hashed without allocating.
    let mut todo = Vec::new();
    hash_step(desc, v, 0, &mut h, &mut todo);
    while let Some((desc, v, depth)) = todo.pop() {
        hash_step(desc, v, depth, &mut h, &mut todo);
    }
    h.finish() as usize
}

/// The entry number holding key `k`, if any.
fn find(t: &PtSeq, k: u64) -> Option<usize> {
    lookup(t, k, |_, entry| Some(entry))
}

/// `found(items, entry)` for the entry holding key `k`, under the read
/// borrows the search took, or `None` if no entry holds it.
fn lookup<R>(t: &PtSeq, k: u64, found: impl FnOnce(&[u64], usize) -> Option<R>) -> Option<R> {
    let items = t.items.borrow();
    let index = t.index.borrow();
    let entry = search(t, &items, index.as_ref()?, k).ok()?;
    found(&items, entry)
}

/// The entry of `t` holding key `k`, or else the free slot of the index
/// where the search for it ended, which is where an entry for `k` goes
/// while the index stays as it is; no slot when there is no index yet.
fn search(t: &PtSeq, items: &[u64], slots: &Index, k: u64) -> Result<usize, Option<Free>> {
    if slots.len() == 0 {
        return Err(None);
    }
    let step = stride(t.desc);
    let desc = key_desc(t);
    let keyed = Keyed::of(desc);
    if matches!(keyed, Keyed::Plain) {
        return search_plain(items, slots, step, k);
    }
    let hash = keyed.hash(desc, k);
    let same = |entry: usize| {
        let stored = items.get(entry * step).copied()?;
        Some(keyed.same(desc, stored, k))
    };
    if let Index::Hashed(slots) = slots {
        return search_hashed(slots, hash, same);
    }
    let mut probe = Probe::new(hash, slots.len());
    loop {
        let entry = slots.entry(probe.at).ok_or(None)?;
        if entry == EMPTY {
            return Err(Some(Free { at: probe.at, hash }));
        }
        if same(entry).ok_or(None)? {
            return Ok(entry);
        }
        probe.step();
    }
}

/// [`search`] for an int or bool: the key is its own hash and equal to
/// another when the slots are ([`Keyed::Plain`]), so the walk is these
/// few instructions with no call in them.
fn search_plain(items: &[u64], slots: &Index, step: usize, k: u64) -> Result<usize, Option<Free>> {
    let hash = k as usize;
    let mut probe = Probe::new(hash, slots.len());
    loop {
        let entry = slots.entry(probe.at).ok_or(None)?;
        if entry == EMPTY {
            return Err(Some(Free { at: probe.at, hash }));
        }
        if items.get(entry * step).copied().ok_or(None)? == k {
            return Ok(entry);
        }
        probe.step();
    }
}

/// [`search`] over the slots of an [`Index::Hashed`] for a key that
/// hashes to `hash`: `same(entry)` says whether an entry's key is that
/// key (`None` for an entry the table lacks), and is asked only of the
/// entries whose slot keeps this hash's half, so a key with another
/// hash is passed without being read.
fn search_hashed(
    slots: &[u64],
    hash: usize,
    same: impl Fn(usize) -> Option<bool>,
) -> Result<usize, Option<Free>> {
    let mut probe = walk(hash, slots.len());
    loop {
        let slot = slots.get(probe.at).copied().ok_or(None)?;
        if slot == 0 {
            return Err(Some(Free { at: probe.at, hash }));
        }
        if half_of(slot) == hash as u32 as usize && same(entry_of(slot)).ok_or(None)? {
            return Ok(entry_of(slot));
        }
        probe.step();
    }
}

/// [`lookup`] by the slots a key would hold, for a table whose keys are
/// [`slots_only`] tuples: such a key is hashed and compared as its
/// slots, so a search needs them and not a tuple made to hold them.
fn lookup_fields<R>(
    t: &PtSeq,
    fields: &[u64],
    found: impl FnOnce(&[u64], usize) -> Option<R>,
) -> Option<R> {
    debug_assert!(slots_only(key_desc(t)));
    let items = t.items.borrow();
    let index = t.index.borrow();
    let slots = index.as_ref()?;
    if slots.len() == 0 {
        return None;
    }
    let step = stride(t.desc);
    let hash = hash_slots(fields);
    let same = |entry: usize| {
        let stored = items.get(entry * step).copied()?;
        // SAFETY: a tuple key holds a live tuple.
        Some(*unsafe { seq::seq(stored) }.items.borrow() == *fields)
    };
    if let Index::Hashed(slots) = &**slots {
        let entry = search_hashed(slots, hash, same).ok()?;
        return found(&items, entry);
    }
    let mut probe = Probe::new(hash, slots.len());
    loop {
        let entry = slots.entry(probe.at)?;
        if entry == EMPTY {
            return None;
        }
        if same(entry)? {
            return found(&items, entry);
        }
        probe.step();
    }
}

/// [`find`], or on a miss the free slot [`search`] ended at.
fn find_or_free(t: &PtSeq, k: u64) -> Result<usize, Option<Free>> {
    let items = t.items.borrow();
    let index = t.index.borrow();
    match index.as_ref() {
        Some(index) => search(t, &items, index, k),
        None => Err(None),
    }
}

/// Records entry `entry`, whose key hashes to `hash`, in `slots`.
fn place(slots: &mut Index, hash: usize, entry: usize) {
    if let Index::Hashed(slots) = slots {
        return place_hashed(slots, hash, entry);
    }
    let mut probe = Probe::new(hash, slots.len());
    while slots.entry(probe.at).is_some_and(|e| e != EMPTY) {
        probe.step();
    }
    slots.set(probe.at, entry, hash);
}

/// [`place`] in the slots of an [`Index::Hashed`]; `hash` may be the
/// half a slot kept.
fn place_hashed(slots: &mut [u64], hash: usize, entry: usize) {
    let mut probe = walk(hash, slots.len());
    while slots.get(probe.at).is_some_and(|slot| *slot != 0) {
        probe.step();
    }
    if let Some(slot) = slots.get_mut(probe.at) {
        *slot = tagged(hash, entry);
    }
}

/// Appends key `k` (and value `v` for a dict), adding references, and
/// indexes it. The key must be absent. `free` is the index's slot where
/// the search that found it absent ended ([`find_or_free`]): the entry
/// goes there, with no second walk, unless the index must grow first.
fn append(t: &PtSeq, k: u64, v: Option<u64>, free: Option<Free>) {
    let key = key_desc(t);
    let value = v.map(|v| (value_desc(t), v));
    seq::mark_stored(t, key, k);
    if let Some((desc, v)) = value {
        seq::mark_stored(t, desc, v);
    }
    let entries = {
        let mut items = t.items.borrow_mut();
        seq::inc(key, k);
        items.push(k);
        if let Some((desc, v)) = value {
            seq::inc(desc, v);
            items.push(v);
        }
        entries(t.desc, items.len())
    };
    let mut index = t.index.borrow_mut();
    let slots = &mut **index.get_or_insert_with(Box::default);
    if !slots.holds(entries) {
        grow(t, slots, entries, None);
        return;
    }
    // Still free: nothing has touched the index since the search.
    match free.filter(|free| slots.entry(free.at) == Some(EMPTY)) {
        Some(free) => slots.set(free.at, entries - 1, free.hash),
        None => place(slots, hash_of(key, k), entries - 1),
    }
}

/// Rebuilds `slots` with room for twice `entries`, the table's count
/// now: after entries were appended, or after entry `gone` was removed
/// and the later ones shifted down. A table of ints or bools hashes
/// its keys again, which are in its items. Any other moves the entries
/// its old index held by the hashes in the slots where it kept them
/// ([`moved`]), and hashes only the rest from their keys.
fn grow(t: &PtSeq, slots: &mut Index, entries: usize, gone: Option<usize>) {
    let key = key_desc(t);
    if matches!(Keyed::of(key), Keyed::Plain) {
        *slots = Index::free((entries * 2).next_power_of_two(), false);
        return rehash(t, key, slots, 0);
    }
    let old = std::mem::replace(slots, Index::room(entries));
    let done = moved(&old, slots, entries, gone).unwrap_or_else(|| {
        // The old index did not account for the entries: start over.
        *slots = Index::room(entries);
        0
    });
    drop(old);
    rehash(t, key, slots, done);
}

/// Places the entries of `t` from number `from` on in `slots` by the
/// hashes of their keys, of type `key`.
fn rehash(t: &PtSeq, key: &'static [u8], slots: &mut Index, from: usize) {
    let items = t.items.borrow();
    let step = stride(t.desc);
    let mut entry = from;
    while let Some(k) = items.get(entry * step) {
        place(slots, hash_of(key, *k), entry);
        entry += 1;
    }
}

/// Moves the entries of `old` into `slots` by the hashes in its slots,
/// with no key read, when both keep them: every entry but `gone`, and
/// those after `gone` one lower, as removing it left the table. The
/// count moved, which are the table's first entries; `None`, with
/// `slots` then to be made anew, unless the old index accounts for the
/// table: no entry beyond `entries`, and where one was removed, that
/// one and every other.
fn moved(old: &Index, slots: &mut Index, entries: usize, gone: Option<usize>) -> Option<usize> {
    let (Index::Hashed(from), Index::Hashed(to)) = (old, slots) else {
        return Some(0);
    };
    let (mut count, mut dropped) = (0, false);
    for slot in from.iter().filter(|slot| **slot != 0) {
        let entry = entry_of(*slot);
        if Some(entry) == gone {
            dropped = true;
            continue;
        }
        let entry = entry - usize::from(gone.is_some_and(|gone| entry > gone));
        if entry >= entries {
            return None;
        }
        place_hashed(to, half_of(*slot), entry);
        count += 1;
    }
    let whole = gone.is_none() || (dropped && count == entries);
    whole.then_some(count)
}

/// Tables `a` and `b` of one type, read through their items `x` and `y`:
/// the value pairs of `a`'s entries, in order, up to the first key `b`
/// lacks (no pairs for a set), and whether `b` holds every key; `None`
/// when their sizes differ. `seq::eq` compares the pairs before the
/// missing key settles it, as `run` does (D179).
pub(crate) fn matched(
    a: &PtSeq,
    x: &[u64],
    b: &PtSeq,
    y: &[u64],
) -> Option<(Vec<(u64, u64)>, bool)> {
    if x.len() != y.len() {
        return None;
    }
    let mut pairs = Vec::new();
    for entry in x.chunks(stride(a.desc)) {
        let Some(at) = entry.first().and_then(|k| find(b, *k)) else {
            return Some((pairs, false));
        };
        if let (Some(v), Some(w)) = (entry.get(1), y.get(at * 2 + 1)) {
            pairs.push((*v, *w));
        }
    }
    Some((pairs, true))
}

/// Borrows a table argument.
///
/// # Safety
///
/// `t` is a live dict or set.
unsafe fn table<'a>(t: *const PtSeq) -> &'a PtSeq {
    // SAFETY: guaranteed by the caller.
    unsafe { seq::seq(t as u64) }
}

/// `d[k] = v`: replaces the value of an existing key, which keeps its
/// first key and its place, or appends the pair.
///
/// # Safety
///
/// `d` is a live dict, `k` and `v` live values of its key and value
/// types.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_dict_set(d: *const PtSeq, k: u64, v: u64) {
    // SAFETY: guaranteed by the caller.
    let d = unsafe { table(d) };
    let entry = match find_or_free(d, k) {
        Ok(entry) => entry,
        Err(free) => return append(d, k, Some(v), free),
    };
    let desc = value_desc(d);
    seq::mark_stored(d, desc, v);
    seq::inc(desc, v);
    let old = d
        .items
        .borrow_mut()
        .get_mut(entry * 2 + 1)
        .map(|w| std::mem::replace(w, v));
    // Dropped after the borrow ends: freeing may reach other sequences.
    if let Some(old) = old {
        seq::dec(desc, old);
    }
}

/// Removes key `k`'s entry from dict `d`, dropping the references it
/// held; lowering proved `k` present (a missing one changes nothing).
///
/// # Safety
///
/// `d` is a live dict and `k` a live value of its key type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_table_remove(d: *const PtSeq, k: u64) {
    // SAFETY: guaranteed by the caller.
    let d = unsafe { table(d) };
    let Some(entry) = find(d, k) else {
        return;
    };
    let step = stride(d.desc);
    let removed: Vec<u64> = {
        let mut items = d.items.borrow_mut();
        let at = entry * step;
        items.drain(at..at + step).collect()
    };
    {
        let mut index = d.index.borrow_mut();
        let slots = &mut **index.get_or_insert_with(Box::default);
        let entries = d.items.borrow().len() / step;
        grow(d, slots, entries, Some(entry));
    }
    // Dropped after the borrows end: freeing may reach other sequences.
    for (k, v) in removed.into_iter().enumerate() {
        seq::dec(slot(d.desc, k), v);
    }
}

/// `s.add(k)`: appends `k` unless present.
///
/// # Safety
///
/// `s` is a live set and `k` a live value of its element type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_set_add(s: *const PtSeq, k: u64) {
    // SAFETY: guaranteed by the caller.
    let s = unsafe { table(s) };
    if let Err(free) = find_or_free(s, k) {
        append(s, k, None, free);
    }
}

/// `k in t` for a dict or set.
///
/// # Safety
///
/// `t` is a live dict or set and `k` a live value of its key type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_table_contains(t: *const PtSeq, k: u64) -> u8 {
    // SAFETY: guaranteed by the caller.
    u8::from(find(unsafe { table(t) }, k).is_some())
}

/// [`pt_table_contains`] for the key that is the tuple of the `n` slots
/// at `fields`, which is not made.
///
/// # Safety
///
/// `t` is a live dict or set whose keys are tuples of ints, bools and
/// `None`s, and `fields` points to `n` slots, one for each field.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_table_contains_fields(
    t: *const PtSeq,
    fields: *const u64,
    n: usize,
) -> u8 {
    // SAFETY: guaranteed by the caller.
    let (t, fields) = unsafe { (table(t), std::slice::from_raw_parts(fields, n)) };
    u8::from(lookup_fields(t, fields, |_, entry| Some(entry)).is_some())
}

/// [`pt_dict_get`] for the key that is the tuple of the `n` slots at
/// `fields`, which is not made.
///
/// # Safety
///
/// `d` is a live dict whose keys are tuples of ints, bools and `None`s,
/// `fields` points to `n` slots, one for each field, and `status` is
/// writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_dict_get_fields(
    d: *const PtSeq,
    fields: *const u64,
    n: usize,
    status: *mut u8,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let (d, fields) = unsafe { (table(d), std::slice::from_raw_parts(fields, n)) };
    // Retained under the read borrow, so no writer can free it first.
    let v = lookup_fields(d, fields, |items, entry| {
        let v = items.get(entry * 2 + 1).copied()?;
        seq::inc(value_desc(d), v);
        Some(v)
    });
    // SAFETY: guaranteed by the caller.
    unsafe { *status = u8::from(v.is_none()) };
    v.unwrap_or(0)
}

/// `d[k]`, a new reference; `*status` is 1, and the result 0, when `k`
/// is missing.
///
/// # Safety
///
/// `d` is a live dict, `k` a live value of its key type, and `status`
/// points to a writable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_dict_get(d: *const PtSeq, k: u64, status: *mut u8) -> u64 {
    // SAFETY: guaranteed by the caller.
    let d = unsafe { table(d) };
    // Retained under the read borrow, so no writer can free it first.
    let v = lookup(d, k, |items, entry| {
        let v = items.get(entry * 2 + 1).copied()?;
        seq::inc(value_desc(d), v);
        Some(v)
    });
    // SAFETY: guaranteed by the caller.
    unsafe { *status = u8::from(v.is_none()) };
    v.unwrap_or(0)
}

/// `a op b` for the `op` of [`pt_dict_bump`], or nothing when it
/// overflows.
fn arith(op: i64, a: i64, b: i64) -> Option<i64> {
    match op {
        0 => a.checked_add(b),
        1 => a.checked_sub(b),
        _ => a.checked_mul(b),
    }
}

/// Entry `entry` of `d`, whose values are ints, becomes its value `op`
/// `v`: 0 when it was updated, 2 when that overflows and nothing is
/// stored, 1 when there is no such entry.
fn bump(d: &PtSeq, entry: usize, op: i64, v: i64) -> u8 {
    let mut items = d.items.borrow_mut();
    let Some(slot) = items.get_mut(entry * 2 + 1) else {
        return 1;
    };
    // An int's slot holds its bits.
    let Some(next) = arith(op, *slot as i64, v) else {
        return 2;
    };
    *slot = next as u64;
    0
}

/// `d[k] = d[k] op v` on a dict `d` whose values are ints, by one
/// search: `op` is 0 for `+`, 1 for `-` and 2 for `*`. The result is 0
/// when the entry was updated, 1 when `k` is missing and 2 when the
/// arithmetic overflows; nothing is stored for either.
///
/// # Safety
///
/// `d` is a live dict whose values are ints, and `k` a live value of
/// its key type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_dict_bump(d: *const PtSeq, k: u64, op: i64, v: i64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let d = unsafe { table(d) };
    match lookup(d, k, |_, entry| Some(entry)) {
        Some(entry) => bump(d, entry, op, v),
        None => 1,
    }
}

/// `d[k] = d.get(k, default) op v` on a dict `d` whose values are
/// ints, by one search, with `op` as in [`pt_dict_bump`]. The result is
/// 0 when `k`'s entry was updated, 1 when `k` was missing and was
/// added, and 2 when the arithmetic overflows and nothing is stored.
///
/// # Safety
///
/// `d` is a live dict whose values are ints, and `k` a live value of
/// its key type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_dict_tally(
    d: *const PtSeq,
    k: u64,
    op: i64,
    v: i64,
    default: i64,
) -> u8 {
    // SAFETY: guaranteed by the caller.
    let d = unsafe { table(d) };
    let free = match find_or_free(d, k) {
        Ok(entry) => return bump(d, entry, op, v),
        Err(free) => free,
    };
    let Some(first) = arith(op, default, v) else {
        return 2;
    };
    append(d, k, Some(first as u64), free);
    1
}

/// `d[k].append(v)` on a dict `d` whose values are lists of ints, floats
/// or bools, by one call: the list is found under `d`'s borrow and
/// appended to, with no reference to it taken. The result is 1 when it
/// was appended to and 0, with nothing done, when `k` is missing.
///
/// # Safety
///
/// `d` is a live dict whose values are lists of ints, floats or bools,
/// and `k` a live value of its key type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_dict_push(d: *const PtSeq, k: u64, v: u64) -> u8 {
    // SAFETY: guaranteed by the caller.
    let d = unsafe { table(d) };
    let pushed = lookup(d, k, |items, entry| {
        let list = items.get(entry * 2 + 1).copied()?;
        // SAFETY: a value of a live dict of lists is a live list, and
        // stays one while the dict is borrowed.
        unsafe { seq::seq(list) }.items.push(v, |_, _| {});
        Some(())
    });
    u8::from(pushed.is_some())
}

/// `len(d[k])` on a dict `d` whose values are lists, by one call, with
/// no reference to the list taken: its length, or -1 when `k` is
/// missing.
///
/// # Safety
///
/// `d` is a live dict whose values are lists, and `k` a live value of
/// its key type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_dict_len_of(d: *const PtSeq, k: u64) -> i64 {
    // SAFETY: guaranteed by the caller.
    let d = unsafe { table(d) };
    let n = lookup(d, k, |items, entry| {
        let list = items.get(entry * 2 + 1).copied()?;
        // SAFETY: as in `pt_dict_push`.
        Some(unsafe { seq::seq(list) }.items.borrow().len())
    });
    n.map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX))
}

/// Part `part` (0 the key, 1 a dict's value) of entry `entry` of table
/// `t`, a new reference. Lowering keeps `entry` below the length.
///
/// # Safety
///
/// `t` is a live dict or set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_table_entry(t: *const PtSeq, entry: i64, part: i64) -> u64 {
    // SAFETY: guaranteed by the caller.
    let t = unsafe { table(t) };
    let at = usize::try_from(entry).unwrap_or(usize::MAX);
    let step = stride(t.desc);
    let k = at
        .saturating_mul(step)
        .saturating_add(usize::try_from(part).unwrap_or(0));
    let items = t.items.borrow();
    let Some(v) = items.get(k).copied() else {
        crate::internal("a table entry out of range");
    };
    let desc = match part {
        0 => key_desc(t),
        1 if step == 2 => value_desc(t),
        _ => slot(t.desc, k),
    };
    // A number, bool or `None` owns no reference to take, as a loop
    // over a table asks for each entry.
    if matches!(desc.first(), Some(b'i' | b'f' | b'b' | b'n')) {
        return v;
    }
    // Retained under the read borrow, so no writer can free it first.
    seq::inc(desc, v);
    v
}

/// A new view (`desc[..len]`) of dict `d`: a snapshot of its keys,
/// values, or `(key, value)` tuples.
///
/// # Safety
///
/// `d` is a live dict and `desc` a view descriptor of its types, read-only
/// data that lives for the whole program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_view_new(d: *const PtSeq, desc: *const u8, len: usize) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let (d, desc) = unsafe { (table(d), std::slice::from_raw_parts(desc, len)) };
    let items = d.items.borrow();
    let (keys, values) = (slot(d.desc, 0), slot(d.desc, 1));
    let snapshot: Vec<u64> = match desc.get(1) {
        Some(b'k') => items.iter().step_by(2).copied().collect(),
        Some(b'v') => items.iter().skip(1).step_by(2).copied().collect(),
        _ => items
            .chunks(2)
            .map(|pair| {
                let t = new_seq(slot(desc, 0), Vec::with_capacity(2));
                // SAFETY: `t` is new and live; the pair matches its fields.
                unsafe { pair.iter().for_each(|v| seq::pt_seq_push(t, *v)) };
                t as u64
            })
            .collect(),
    };
    if matches!(desc.get(1), Some(b'k' | b'v')) {
        let item = if desc.get(1) == Some(&b'k') {
            keys
        } else {
            values
        };
        snapshot.iter().for_each(|v| seq::inc(item, *v));
    }
    new_seq(desc, snapshot)
}

/// `list(x)` of a dict (its keys), set or view: a new list of type
/// `desc[..len]`.
///
/// # Safety
///
/// `x` is a live dict, set or view and `desc` the descriptor of a list
/// of its items, read-only data that lives for the whole program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_list_of(x: *const PtSeq, desc: *const u8, len: usize) -> *mut PtSeq {
    // SAFETY: guaranteed by the caller.
    let (x, desc) = unsafe { (table(x), std::slice::from_raw_parts(desc, len)) };
    let item = slot(desc, 0);
    // Retained under the read borrow, so no writer can free one first.
    let all = x.items.borrow();
    let items: Vec<u64> = all.iter().step_by(stride(x.desc)).copied().collect();
    items.iter().for_each(|v| seq::inc(item, *v));
    new_seq(desc, items)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tuple that holds a string is keyed field by field, the string
    /// by its bytes: two objects with one text are one key.
    #[test]
    fn a_missed_search_ends_at_the_slot_the_key_then_takes() {
        let d = empty(b"dii");
        // SAFETY: `d` is a live dict of ours, with int keys and values.
        unsafe {
            let t = table(d);
            // No index yet: no slot to hand on, and the insert makes one.
            assert_eq!(find_or_free(t, 7), Err(None));
            // Keys that share their low bits walk past each other.
            for k in (0..400u64).map(|k| k * 64 + 7) {
                let Err(free) = find_or_free(t, k) else {
                    panic!("{k} is not in yet");
                };
                let before = t.index.borrow().as_ref().map_or(0, |i| i.len());
                pt_dict_set(d, k, k + 1);
                let entry = find(t, k).unwrap();
                let index = t.index.borrow();
                let slots = index.as_ref().unwrap();
                let all: Vec<usize> = (0..slots.len()).filter_map(|at| slots.entry(at)).collect();
                // Where the search ended, unless the index grew for it.
                let held = all.iter().position(|s| *s == entry).unwrap();
                let grew = slots.len() != before;
                assert!(
                    grew || free.map(|f| f.at) == Some(held),
                    "{k}: {free:?}, {held}"
                );
                assert_eq!(all.iter().filter(|s| **s != EMPTY).count(), entry + 1);
                // Four-byte slots up to NARROW of them, eight past it.
                assert_eq!(matches!(**slots, Index::Narrow(_)), slots.len() <= NARROW);
            }
            let mut status = 0;
            for k in (0..400u64).map(|k| k * 64 + 7) {
                assert_eq!((pt_dict_get(d, k, &mut status), status), (k + 1, 0));
            }
            seq::dec(b"dii", d as u64);
        }
    }

    #[test]
    fn a_key_given_as_its_slots_is_found_where_its_tuple_is() {
        let (d, e) = (empty(b"dt\x02ibi"), empty(b"et\x02ib"));
        let pair = |a: u64, b: u64| {
            // SAFETY: a new tuple of an int and a bool, pushed its slots.
            unsafe {
                let t = seq::pt_seq_new(b"t\x02ib".as_ptr(), 4, 2);
                [a, b].into_iter().for_each(|v| seq::pt_seq_push(t, v));
                t as u64
            }
        };
        let mut status = 0;
        // SAFETY: `d` and `e` are live tables of ours with such keys;
        // each set takes the reference to the key made for it.
        unsafe {
            // Nothing is found in a table with no index yet.
            assert_eq!(pt_table_contains_fields(e, [1, 1].as_ptr(), 2), 0);
            assert_eq!(
                (
                    pt_dict_get_fields(d, [1, 1].as_ptr(), 2, &mut status),
                    status
                ),
                (0, 1)
            );
            // Keys alike in their low bits, and negative ones.
            let keys = (0..300u64).map(|k| (k.wrapping_mul(64).wrapping_sub(640), k % 2));
            for (a, b) in keys.clone() {
                pt_dict_set(d, pair(a, b), a ^ b);
                pt_set_add(e, pair(a, b));
            }
            for (a, b) in keys {
                let (held, swapped) = ([a, b], [a, 1 - b]);
                let got = pt_dict_get_fields(d, held.as_ptr(), 2, &mut status);
                assert_eq!((got, status), (a ^ b, 0), "{held:?}");
                assert_eq!(got, pt_dict_get(d, pair(a, b), &mut status));
                assert_eq!(pt_table_contains_fields(e, held.as_ptr(), 2), 1);
                // The other bool with the same int is another key.
                let missed = pt_dict_get_fields(d, swapped.as_ptr(), 2, &mut status);
                assert_eq!((missed, status), (0, 1), "{swapped:?}");
                assert_eq!(pt_table_contains_fields(e, swapped.as_ptr(), 2), 0);
            }
            seq::dec(b"dt\x02ibi", d as u64);
            seq::dec(b"et\x02ib", e as u64);
        }
    }

    #[test]
    fn a_flat_tuple_keys_types_are_read_as_the_walk_reads_them() {
        let read: [&'static [u8]; 7] = [
            b"dt\x02iii",
            b"dt\x02isls",
            b"dt\x01sf",
            b"dt\x03ibnt\x02ii",
            b"dt\x00i",
            b"et\x02ss",
            b"et\x02if",
        ];
        for desc in read {
            let (key, value) = flat_tuple_key(desc).unwrap();
            assert_eq!(key, slot(desc, 0), "{desc:?}");
            if desc[0] == b'd' {
                assert_eq!(value, slot(desc, 1), "{desc:?}");
            }
        }
        // A field that is itself more than a byte, a short descriptor,
        // or another key: left to the walk.
        let walked: [&'static [u8]; 6] = [
            b"dt\x02ilii",
            b"dt\x02t\x01iii",
            b"dt\x02i",
            b"dii",
            b"dlii",
            b"lt\x02ii",
        ];
        assert!(walked.iter().all(|desc| flat_tuple_key(desc).is_none()));
    }

    #[test]
    fn a_string_keys_hash_reads_every_byte_at_every_length() {
        // Changing any one byte of a key of any length up to five words
        // changes its hash, and so does its length alone.
        let base: Vec<u8> = (0..40).map(|k| b'a' + k % 26).collect();
        for len in 0..=base.len() {
            let key = &base[..len];
            let hash = hash_bytes(key);
            for at in 0..len {
                let mut other = key.to_vec();
                other[at] ^= 0x20;
                assert_ne!(hash, hash_bytes(&other), "byte {at} of {len}");
            }
            let mut longer = key.to_vec();
            longer.push(0);
            assert_ne!(hash, hash_bytes(&longer), "length {len}");
        }
        // Keys that differ only in their digits spread over a table.
        let hashes: std::collections::HashSet<usize> = (0..10_000)
            .map(|k| hash_bytes(format!("key{k}").as_bytes()) % 16_384)
            .collect();
        assert!(hashes.len() > 6_000, "{} of 10000 slots", hashes.len());
    }

    #[test]
    fn tuples_with_a_string_field_are_keyed_by_their_fields() {
        const DESC: &[u8] = b"t\x03sib";
        assert_eq!(leaf_fields(DESC), Some(&b"sib"[..]));
        assert!(leaf_fields(b"t\x02if").is_none() && leaf_fields(b"t\x01li").is_none());
        assert!(matches!(Keyed::of(DESC), Keyed::Leaves));
        // The key type runs on into the value type in a dict's descriptor.
        assert!(matches!(Keyed::of(b"t\x02sili"), Keyed::Leaves));
        let key = |text: &str, n: i64, flag: u64| {
            let t = empty(DESC);
            let word = crate::str::copied_ptr(text) as u64;
            // SAFETY: `t` is live and takes these three; the push counts
            // the string, so this reference to it is given up.
            unsafe {
                [word, n as u64, flag]
                    .iter()
                    .for_each(|v| seq::pt_seq_push(t, *v));
                crate::str::pt_str_dec(word as *mut crate::str::PtStr);
            }
            t as u64
        };
        let long = "a text longer than a string holds in itself";
        let keys = [
            key("pear", 3, 1),
            key("pear", 3, 1),
            key("pear", 3, 0),
            key("pear", -3, 1),
            key("peas", 3, 1),
            key("", 3, 1),
            key(long, 3, 1),
            key(long, 3, 1),
        ];
        let keyed = Keyed::of(DESC);
        for (i, a) in keys.iter().enumerate() {
            for (j, b) in keys.iter().enumerate() {
                let same = i == j || (i < 2 && j < 2) || (i >= 6 && j >= 6);
                assert_eq!(keyed.same(DESC, *a, *b), same, "{i} {j}");
                // As the walk has them, and equal keys share a hash.
                assert_eq!(seq::eq(DESC, *a, *b), same, "{i} {j}");
                assert_eq!(hash_of(DESC, *a) == hash_of(DESC, *b), same, "{i} {j}");
            }
        }
        keys.into_iter().for_each(|t| seq::dec(DESC, t));
    }

    /// A tuple of ints, bools and `None`s is keyed by its slots; any
    /// other tuple is walked. Either way equal keys share a hash.
    #[test]
    fn tuples_of_plain_fields_are_keyed_by_their_slots() {
        assert!(slots_only(b"t\x02ii"));
        assert!(slots_only(b"t\x03ibn"));
        // The key type runs on into the value type in a dict's descriptor.
        assert!(slots_only(b"t\x02iis"));
        for desc in [
            &b"t\x02if"[..],
            b"t\x02is",
            b"t\x01li",
            b"t\x02i",
            b"li",
            b"i",
        ] {
            assert!(!slots_only(desc), "{desc:?}");
        }
        let pair = |a: i64, b: i64| {
            let t = empty(b"t\x02ii");
            // SAFETY: `t` is live, and takes two ints.
            unsafe { [a, b].iter().for_each(|v| seq::pt_seq_push(t, *v as u64)) };
            t as u64
        };
        let (one, same, other) = (pair(3, -4), pair(3, -4), pair(-4, 3));
        let keyed = Keyed::of(b"t\x02ii");
        assert!(matches!(keyed, Keyed::Slots));
        assert_eq!(hash_of(b"t\x02ii", one), hash_of(b"t\x02ii", same));
        assert_ne!(hash_of(b"t\x02ii", one), hash_of(b"t\x02ii", other));
        assert!(keyed.same(b"t\x02ii", one, same));
        assert!(!keyed.same(b"t\x02ii", one, other));
        assert!(matches!(Keyed::of(b"t\x02if"), Keyed::Walked));
        [one, same, other]
            .into_iter()
            .for_each(|t| seq::dec(b"t\x02ii", t));
    }

    #[test]
    fn entries_are_the_slots_over_the_stride() {
        for desc in [
            &b"dii"[..],
            b"dsli",
            b"li",
            b"lf",
            b"t\x02is",
            b"ei",
            b"es",
            b"i",
            b"",
        ] {
            for slots in [0, 1, 2, 7, 8, 1000] {
                assert_eq!(entries(desc, slots), slots / stride(desc), "{desc:?}");
            }
        }
    }

    /// String keys hash by their bytes alone, and distinct short keys
    /// land in distinct low bits often enough for a small table.
    #[test]
    fn string_hashes_follow_the_bytes() {
        let words: Vec<String> = (0..2000).map(|k| format!("key{k}")).collect();
        let hashes: Vec<usize> = words.iter().map(|w| hash_bytes(w.as_bytes())).collect();
        let again: Vec<usize> = words.iter().map(|w| hash_bytes(w.as_bytes())).collect();
        assert_eq!(hashes, again);
        let mut low: Vec<usize> = hashes.iter().map(|h| h & 4095).collect();
        low.sort_unstable();
        low.dedup();
        // 2000 keys over 4096 slots: a uniform hash leaves about 1580 distinct.
        assert!(low.len() > 1450, "{}", low.len());
        // Length and trailing zero bytes both count.
        let edge = [
            &b""[..],
            b"\0",
            b"\0\0",
            b"a",
            b"a\0",
            b"12345678",
            b"12345678\0",
            b"123456789",
        ];
        let mut seen: Vec<usize> = edge.iter().map(|e| hash_bytes(e)).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), edge.len());
    }
    use crate::seq::{pt_seq_dec, pt_seq_len, pt_seq_new};

    fn empty(desc: &'static [u8]) -> *mut PtSeq {
        // SAFETY: `desc` is static.
        unsafe { pt_seq_new(desc.as_ptr(), desc.len(), 0) }
    }

    fn shown(s: *const PtSeq) -> String {
        // SAFETY: `s` is live in every test.
        unsafe { seq::shown(s) }.expect("shallow")
    }

    #[test]
    fn key_and_value_types_read_off_the_bytes_match_the_walk() {
        let descs: [&'static [u8]; 12] = [
            b"dii",
            b"dsi",
            b"dis",
            b"dbf",
            b"dfn",
            b"dili",
            b"dt\x02isi",
            b"dt\x02ist\x01s",
            b"doii",
            b"dsoi",
            b"ei",
            b"et\x01s",
        ];
        // The walk's slice runs on to the descriptor's end; a type read
        // off the bytes is the one byte that slice starts with.
        let same = |read: &[u8], walked: &[u8]| match read {
            [ty] => one_byte(*ty) && walked.first() == Some(ty),
            _ => read == walked,
        };
        for desc in descs {
            let t = empty(desc);
            // SAFETY: `t` is live and ours.
            unsafe {
                assert!(same(key_desc(table(t)), slot(desc, 0)), "{desc:?}");
                let dict = desc.first() == Some(&b'd');
                assert!(
                    !dict || same(value_desc(table(t)), slot(desc, 1)),
                    "{desc:?}"
                );
                pt_seq_dec(t);
            }
        }
    }

    #[test]
    fn a_dicts_int_is_updated_by_one_search() {
        let d = empty(b"dii");
        let mut status = 0u8;
        // SAFETY: `d` is live and ours.
        unsafe {
            pt_dict_set(d, 7, 10);
            pt_dict_set(d, 9, (-3_i64) as u64);
            assert_eq!(pt_dict_bump(d, 7, 0, 5), 0);
            assert_eq!(pt_dict_bump(d, 7, 1, 20), 0);
            assert_eq!(pt_dict_bump(d, 9, 2, -4), 0);
            assert_eq!(pt_dict_get(d, 7, &mut status) as i64, -5);
            assert_eq!(pt_dict_get(d, 9, &mut status) as i64, 12);
            // A missing key: nothing is added.
            assert_eq!(pt_dict_bump(d, 8, 0, 1), 1);
            assert_eq!(pt_seq_len(d), 2);
            // Each operator's overflow leaves the entry as it was.
            pt_dict_set(d, 7, i64::MAX as u64);
            assert_eq!(pt_dict_bump(d, 7, 0, 1), 2);
            assert_eq!(pt_dict_bump(d, 7, 2, 2), 2);
            assert_eq!(pt_dict_get(d, 7, &mut status) as i64, i64::MAX);
            pt_dict_set(d, 7, i64::MIN as u64);
            assert_eq!(pt_dict_bump(d, 7, 1, 1), 2);
            assert_eq!(pt_dict_bump(d, 7, 2, -1), 2);
            assert_eq!(pt_dict_get(d, 7, &mut status) as i64, i64::MIN);
            assert_eq!(pt_dict_bump(d, 7, 0, 1), 0);
            assert_eq!(pt_dict_get(d, 7, &mut status) as i64, i64::MIN + 1);
            pt_seq_dec(d);
        }
        // An empty dict, which has no index yet.
        let none = empty(b"dii");
        // SAFETY: `none` is live and ours.
        unsafe {
            assert_eq!(pt_dict_bump(none, 1, 0, 1), 1);
            pt_seq_dec(none);
        }
    }

    #[test]
    fn a_dicts_int_is_updated_or_added_by_one_search() {
        let d = empty(b"dii");
        let mut status = 0u8;
        // SAFETY: `d` is live and ours.
        unsafe {
            // Added from the default, then updated; enough keys that
            // the index grows more than once.
            for k in 0..200_u64 {
                assert_eq!(pt_dict_tally(d, k, 0, 1, 10), 1);
                assert_eq!(pt_dict_tally(d, k, 0, 1, 10), 0);
                assert_eq!(pt_dict_tally(d, k, 2, 3, 0), 0);
            }
            assert_eq!(pt_seq_len(d), 200);
            for k in 0..200_u64 {
                assert_eq!(pt_dict_get(d, k, &mut status) as i64, 36);
                assert_eq!(status, 0);
            }
            assert_eq!(pt_table_entry(d, 199, 0), 199);
            // Each operator from the default.
            assert_eq!(pt_dict_tally(d, 500, 1, 4, 1), 1);
            assert_eq!(pt_dict_tally(d, 501, 2, 4, -2), 1);
            assert_eq!(pt_dict_get(d, 500, &mut status) as i64, -3);
            assert_eq!(pt_dict_get(d, 501, &mut status) as i64, -8);
            // An overflow adds nothing and changes nothing.
            assert_eq!(pt_dict_tally(d, 600, 0, 1, i64::MAX), 2);
            assert_eq!(pt_dict_tally(d, 600, 1, 1, i64::MIN), 2);
            assert_eq!(pt_seq_len(d), 202);
            pt_dict_set(d, 7, i64::MAX as u64);
            assert_eq!(pt_dict_tally(d, 7, 0, 1, 0), 2);
            assert_eq!(pt_dict_get(d, 7, &mut status) as i64, i64::MAX);
            assert_eq!(pt_seq_len(d), 202);
            pt_seq_dec(d);
        }
        // A counted key gains the dict's reference when it is added.
        let by_word = empty(b"dsi");
        let word = crate::str::into_ptr(crate::str::PtStr::new("word".into()));
        let count = |s: *mut crate::str::PtStr| unsafe { crate::str::borrow(s) }.rc.get();
        // SAFETY: `by_word` and `word` are live until their decs.
        unsafe {
            assert_eq!(pt_dict_tally(by_word, word as u64, 0, 1, 0), 1);
            assert_eq!(count(word), 2);
            assert_eq!(pt_dict_tally(by_word, word as u64, 0, 1, 0), 0);
            assert_eq!(count(word), 2);
            assert_eq!(pt_dict_get(by_word, word as u64, &mut status), 2);
            pt_seq_dec(by_word);
            assert_eq!(count(word), 1);
            crate::str::pt_str_dec(word);
        }
    }

    #[test]
    fn a_dicts_list_is_appended_to_and_measured_where_it_is() {
        let d = empty(b"dili");
        // SAFETY: `d` and both lists are live until their decs below.
        unsafe {
            let (a, b) = (
                pt_seq_new(b"li".as_ptr(), 2, 0),
                pt_seq_new(b"li".as_ptr(), 2, 0),
            );
            pt_dict_set(d, 7, a as u64);
            pt_dict_set(d, 300, b as u64);
            let counts = (seq::seq(a as u64).rc.get(), seq::seq(b as u64).rc.get());
            assert_eq!((pt_dict_len_of(d, 7), pt_dict_len_of(d, 300)), (0, 0));
            // Each list grows past what it was made to hold.
            for v in 0..40 {
                assert_eq!(pt_dict_push(d, 7, v), 1);
            }
            assert_eq!(pt_dict_push(d, 300, 9), 1);
            assert_eq!((pt_dict_len_of(d, 7), pt_dict_len_of(d, 300)), (40, 1));
            assert_eq!((pt_seq_len(a), pt_seq_len(b)), (40, 1));
            // A missing key: nothing appended, no length.
            assert_eq!((pt_dict_push(d, 8, 1), pt_dict_len_of(d, 8)), (0, -1));
            assert_eq!((pt_seq_len(a), pt_seq_len(b), pt_seq_len(d)), (40, 1, 2));
            // None took a reference to a list, and none holds a borrow.
            let after = (seq::seq(a as u64).rc.get(), seq::seq(b as u64).rc.get());
            assert_eq!(after, counts);
            seq::pt_seq_push(a, 5);
            pt_dict_set(d, 8, a as u64);
            assert_eq!(pt_dict_len_of(d, 8), 41);
            pt_seq_dec(d);
            pt_seq_dec(a);
            pt_seq_dec(b);
        }
        // An empty dict, which has no index yet.
        let none = empty(b"dili");
        // SAFETY: `none` is live and ours.
        unsafe {
            assert_eq!((pt_dict_push(none, 1, 1), pt_dict_len_of(none, 1)), (0, -1));
            pt_seq_dec(none);
        }
    }

    #[test]
    fn counted_values_under_plain_keys_keep_their_references() {
        let d = empty(b"dis");
        let word = crate::str::into_ptr(crate::str::PtStr::new("word".into()));
        let other = crate::str::into_ptr(crate::str::PtStr::new("other".into()));
        let count = |s: *mut crate::str::PtStr| unsafe { crate::str::borrow(s) }.rc.get();
        let mut status = 0u8;
        // SAFETY: `d` and both strings are live; each read is released.
        unsafe {
            pt_dict_set(d, 7, word as u64);
            assert_eq!(count(word), 2);
            assert_eq!(pt_dict_get(d, 7, &mut status), word as u64);
            assert_eq!((status, count(word)), (0, 3));
            crate::str::pt_str_dec(word);
            // Replacing drops the old value and counts the new one.
            pt_dict_set(d, 7, other as u64);
            assert_eq!((count(word), count(other)), (1, 2));
            assert_eq!(pt_dict_get(d, 8, &mut status), 0);
            assert_eq!(status, 1);
            // An entry's parts are read by position, each counted.
            assert_eq!(pt_table_entry(d, 0, 0), 7);
            assert_eq!(pt_table_entry(d, 0, 1), other as u64);
            assert_eq!(count(other), 3);
            crate::str::pt_str_dec(other);
            pt_seq_dec(d);
            assert_eq!(count(other), 1);
            crate::str::pt_str_dec(word);
            crate::str::pt_str_dec(other);
        }
    }

    #[test]
    fn a_probe_visits_every_slot_whatever_the_hash() {
        for slots in [1_usize, 2, 4, 64, 1024] {
            for hash in [0, 1, 7, slots, usize::MAX, 0x9e37_79b9_7f4a_7c15] {
                let mut probe = Probe::new(hash, slots);
                let mut seen = vec![false; slots];
                // The hash's bits are used up after 13 steps; a full
                // round of the remaining walk follows.
                for _ in 0..slots + 13 {
                    seen[probe.at] = true;
                    probe.step();
                }
                assert!(seen.iter().all(|s| *s), "{slots} slots, hash {hash:#x}");
            }
        }
    }

    /// Int keys that share their low bits, or all of them but the sign,
    /// are still found, replaced and removed one by one.
    #[test]
    fn int_keys_alike_in_their_low_bits_stay_apart() {
        let d = empty(b"dii");
        let keys: Vec<u64> = (0..300_u64)
            .map(|i| i << 20)
            .chain((1..300_u64).map(|i| (-(i as i64) << 32) as u64))
            .chain([0, 1, 2, u64::MAX, i64::MIN as u64, i64::MAX as u64])
            .collect();
        let mut status = 0_u8;
        // SAFETY: `d` is a live dict of ints throughout.
        unsafe {
            for (n, k) in keys.iter().enumerate() {
                pt_dict_set(d, *k, n as u64);
            }
            // `0` is stored twice: its second value replaced the first.
            assert_eq!(pt_seq_len(d), keys.len() as i64 - 1);
            for (n, k) in keys.iter().enumerate().skip(1) {
                assert_eq!(pt_table_contains(d, *k), 1);
                assert_eq!((pt_dict_get(d, *k, &mut status), status), (n as u64, 0));
            }
            assert_eq!(pt_table_contains(d, 3 << 19), 0);
            assert_eq!((pt_dict_get(d, 5, &mut status), status), (0, 1));
            pt_table_remove(d, 7 << 20);
            assert_eq!(pt_table_contains(d, 7 << 20), 0);
            assert_eq!(pt_table_contains(d, 8 << 20), 1);
            pt_seq_dec(d);
        }
    }

    /// Keys and values stored into a marked dict or set are marked.
    #[test]
    fn entries_stored_into_marked_tables_are_marked() {
        let list = |v: u64| {
            let l = empty(b"li");
            // SAFETY: `l` is live.
            unsafe { seq::pt_seq_push(l, v) };
            l
        };
        let (old, new) = (list(1), list(2));
        let key = crate::str::into_ptr(crate::str::PtStr::new("k".into()));
        let d = empty(b"dili");
        let s = empty(b"es");
        // SAFETY: every table and list stays live until dropped below.
        unsafe {
            pt_dict_set(d, 0, old as u64);
            seq::mark(b"dili", d as u64);
            seq::mark(b"es", s as u64);
            pt_dict_set(d, 0, new as u64);
            pt_set_add(s, key as u64);
            let marked = |p: *mut PtSeq| seq::seq(p as u64).rc.is_marked();
            assert!(marked(old) && marked(new) && crate::str::borrow(key).rc.is_marked());
            crate::str::pt_str_dec(key);
            [old, new, d, s].into_iter().for_each(|p| pt_seq_dec(p));
        }
    }

    /// A dict marked in one executor block gains a fresh string key; in
    /// the next block two tasks iterate its keys. The key was marked when
    /// stored, so its count stays exact.
    #[test]
    fn a_key_added_to_a_marked_dict_is_shared_safely() {
        let d = empty(b"dsi");
        seq::mark(b"dsi", d as u64);
        let key = crate::str::into_ptr(crate::str::PtStr::new("fresh".into()));
        // SAFETY: both live; the dict takes its own reference to the key.
        unsafe {
            pt_dict_set(d, key as u64, 1);
            assert!(crate::str::borrow(key).rc.is_marked());
            crate::str::pt_str_dec(key);
        }
        seq::mark(b"dsi", d as u64);
        let p = d as usize;
        let tasks: Vec<_> = (0..2)
            .map(|_| {
                std::thread::spawn(move || {
                    for _ in 0..if cfg!(miri) { 40 } else { 10_000 } {
                        // SAFETY: the dict stays live until both are
                        // joined; an entry's key is a new reference.
                        unsafe {
                            let k = pt_table_entry(p as *const PtSeq, 0, 0);
                            crate::str::pt_str_dec(k as *mut crate::str::PtStr);
                        }
                    }
                })
            })
            .collect();
        for t in tasks {
            assert!(t.join().is_ok());
        }
        // SAFETY: both tasks are done; the dict holds the key's one reference.
        unsafe {
            let k = pt_table_entry(d, 0, 0) as *mut crate::str::PtStr;
            assert_eq!(crate::str::borrow(k).rc.get(), 2);
            crate::str::pt_str_dec(k);
            pt_seq_dec(d);
        }
    }

    #[test]
    fn marked_dicts_survive_concurrent_readers() {
        let d = empty(b"dii");
        // SAFETY: `d` is live.
        unsafe { (0..64).for_each(|k| pt_dict_set(d, k, k * 10)) };
        seq::mark(b"dii", d as u64);
        let p = d as usize;
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let d = p as *const PtSeq;
                    let mut status = 0;
                    for k in 0..if cfg!(miri) { 40 } else { 10_000 } {
                        let k = k % 64;
                        // SAFETY: `d` stays live until every thread is joined.
                        unsafe {
                            assert_eq!((pt_dict_get(d, k, &mut status), status), (k * 10, 0));
                            assert_eq!(pt_table_contains(d, k + 64), 0);
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().is_ok());
        }
        // SAFETY: all threads are done.
        unsafe { pt_seq_dec(d) };
    }

    #[test]
    fn dicts_keep_order_and_first_keys_and_replace_values() {
        let d = empty(b"dii");
        let mut status = 9;
        // SAFETY: `d` and `status` are live.
        unsafe {
            for (k, v) in [(3, 30), (1, 10), (3, 31), (2, 20)] {
                pt_dict_set(d, k, v);
            }
            assert_eq!(shown(d), "{3: 31, 1: 10, 2: 20}");
            assert_eq!(pt_seq_len(d), 3);
            assert_eq!((pt_dict_get(d, 1, &mut status), status), (10, 0));
            pt_dict_get(d, 4, &mut status);
            assert_eq!(status, 1);
            assert_eq!(pt_table_contains(d, 2), 1);
            assert_eq!(pt_table_entry(d, 2, 0), 2);
            pt_seq_dec(d);
        }
    }

    #[test]
    fn removing_a_key_keeps_the_rest_in_order_and_findable() {
        let d = empty(b"dii");
        let mut status = 9;
        // SAFETY: `d` and `status` are live.
        unsafe {
            for k in 0..20 {
                pt_dict_set(d, k, k * 10);
            }
            for k in (0..20).step_by(2) {
                pt_table_remove(d, k);
            }
            pt_table_remove(d, 99);
            assert_eq!(pt_seq_len(d), 10);
            assert_eq!(pt_table_contains(d, 4), 0);
            assert_eq!((pt_dict_get(d, 7, &mut status), status), (70, 0));
            pt_dict_set(d, 4, 41);
            assert_eq!(pt_table_entry(d, 10, 0), 4);
            pt_seq_dec(d);
        }
        let one = empty(b"dii");
        // SAFETY: `one` is live.
        unsafe {
            pt_dict_set(one, 1, 2);
            pt_table_remove(one, 1);
            assert_eq!(shown(one), "{}");
            pt_dict_set(one, 3, 4);
            assert_eq!(shown(one), "{3: 4}");
            pt_seq_dec(one);
        }
    }

    #[test]
    fn removing_drops_the_value_reference() {
        let v = empty(b"li");
        let d = empty(b"dili");
        // SAFETY: all live until dropped below, each once.
        unsafe {
            pt_dict_set(d, 1, v as u64);
            assert_eq!(seq::seq(v as u64).rc.get(), 2);
            pt_table_remove(d, 1);
            assert_eq!(pt_seq_len(d), 0);
            assert_eq!(seq::seq(v as u64).rc.get(), 1);
            pt_seq_dec(d);
            pt_seq_dec(v);
        }
    }

    #[test]
    fn sets_dedupe_grow_and_compare_order_blind() {
        let a = empty(b"ei");
        let b = empty(b"ei");
        // SAFETY: both live until dropped.
        unsafe {
            (0..100).for_each(|k| pt_set_add(a, k));
            (0..100).rev().for_each(|k| pt_set_add(b, k));
            pt_set_add(a, 5);
            assert_eq!(pt_seq_len(a), 100);
            assert!(seq::eq(b"ei", a as u64, b as u64));
            assert_eq!(pt_table_contains(a, 99), 1);
            assert_eq!(pt_table_contains(a, 100), 0);
            pt_set_add(b, 100);
            assert!(!seq::eq(b"ei", a as u64, b as u64));
            pt_seq_dec(a);
            pt_seq_dec(b);
        }
        let none = empty(b"ei");
        assert_eq!(shown(none), "set()");
        // SAFETY: live.
        unsafe { pt_seq_dec(none) };
    }

    #[test]
    fn string_and_tuple_keys_hash_by_value() {
        let key = |text: &str| crate::str::into_ptr(crate::str::PtStr::new(text.into())) as u64;
        let d = empty(b"dsi");
        let (a, a2) = (key("a"), key("a"));
        // SAFETY: every object is live until dropped below.
        unsafe {
            pt_dict_set(d, a, 1);
            pt_dict_set(d, a2, 2);
            assert_eq!(shown(d), "{'a': 2}");
            crate::str::pt_str_dec(a as *mut _);
            crate::str::pt_str_dec(a2 as *mut _);
            pt_seq_dec(d);
        }
        let pairs = empty(b"et\x02is");
        let t = |n: u64, s: u64| {
            let t = empty(b"t\x02is");
            // SAFETY: `t` is new; the fields match.
            unsafe {
                seq::pt_seq_push(t, n);
                seq::pt_seq_push(t, s);
            }
            t
        };
        let (b, b2) = (key("b"), key("b"));
        let (x, y) = (t(1, b), t(1, b2));
        // SAFETY: as above.
        unsafe {
            pt_set_add(pairs, x as u64);
            pt_set_add(pairs, y as u64);
            assert_eq!(shown(pairs), "{(1, 'b')}");
            [x, y, pairs].into_iter().for_each(|s| pt_seq_dec(s));
            crate::str::pt_str_dec(b as *mut _);
            crate::str::pt_str_dec(b2 as *mut _);
        }
    }

    /// The kind of index a table has now.
    fn index_kind(t: &PtSeq) -> &'static str {
        match t.index.borrow().as_deref() {
            None => "none",
            Some(Index::Narrow(_)) => "narrow",
            Some(Index::Wide(_)) => "wide",
            Some(Index::Hashed(_)) => "hashed",
        }
    }

    /// A table of strings keeps each key's hash in its index, through
    /// every size the index takes: half free while small, a quarter
    /// free past `ROOMY` slots, and plain slots past `NARROW`. Every
    /// key is found after every growth, a key never added is not, and
    /// removing entries, which shifts the later ones down, leaves the
    /// rest found with their values, back down to an empty table.
    #[test]
    fn a_string_table_keeps_its_hashes_as_it_grows_and_shrinks() {
        let key =
            |n: u64| crate::str::into_ptr(crate::str::PtStr::new(format!("k{n}").into())) as u64;
        let keys: Vec<u64> = (0..700).map(key).collect();
        let absent = key(9999);
        let d = empty(b"dsi");
        let mut kinds = Vec::new();
        let mut status = 0;
        // SAFETY: `d` and the keys are live until dropped below.
        unsafe {
            let t = table(d);
            for (n, k) in keys.iter().enumerate() {
                pt_dict_set(d, *k, n as u64);
                let index = t.index.borrow();
                let slots = index.as_ref().unwrap();
                assert!(slots.holds(n + 1), "{n}");
                // A quarter free at the least, so a walk ends.
                assert!((n + 1) * 4 <= slots.len() * 3, "{n}");
                assert_eq!(
                    matches!(**slots, Index::Wide(_)),
                    slots.len() > NARROW,
                    "{n}"
                );
                if kinds.last() != Some(&(index_kind(t), slots.len())) {
                    kinds.push((index_kind(t), slots.len()));
                    drop(index);
                    for (m, k) in keys.iter().take(n + 1).enumerate() {
                        assert_eq!(pt_dict_get(d, *k, &mut status), m as u64, "{n} {m}");
                        assert_eq!(status, 0);
                    }
                    assert_eq!(find(t, absent), None);
                }
            }
            // Half free up to ROOMY slots, then three quarters full.
            assert!(kinds.contains(&("hashed", ROOMY)), "{kinds:?}");
            assert!(kinds.contains(&("hashed", NARROW)), "{kinds:?}");
            assert_eq!(kinds.last(), Some(&("wide", 2048)), "{kinds:?}");
            assert_eq!(kinds.iter().filter(|(_, slots)| *slots == ROOMY).count(), 1);
            assert_eq!(
                kinds
                    .iter()
                    .filter(|(_, slots)| *slots == ROOMY / 2)
                    .count(),
                1
            );
            // Remove from the front, the middle and the back.
            let mut left: Vec<(u64, u64)> = keys.iter().copied().zip(0..).collect();
            while !left.is_empty() {
                let at = [0, left.len() / 2, left.len() - 1][left.len() % 3];
                let (gone, _) = left.remove(at);
                pt_table_remove(d, gone);
                assert_eq!(find(t, gone), None);
                assert_eq!(pt_seq_len(d), left.len() as i64);
                if left.len().is_multiple_of(37) || left.len() < 40 {
                    for (m, (k, v)) in left.iter().enumerate() {
                        assert_eq!(find(t, *k), Some(m), "{} left", left.len());
                        assert_eq!(pt_dict_get(d, *k, &mut status), *v);
                    }
                }
            }
            assert_eq!(shown(d), "{}");
            pt_dict_set(d, absent, 7);
            assert_eq!(shown(d), "{'k9999': 7}");
            pt_seq_dec(d);
            for k in keys.into_iter().chain([absent]) {
                crate::str::pt_str_dec(k as *mut _);
            }
        }
    }

    /// An index is made with the room its own rule asks for, at every
    /// count: an insert that grows it does not grow it again.
    #[test]
    fn a_new_index_holds_the_entries_it_was_made_for() {
        for entries in 0..3000 {
            let made = Index::room(entries);
            assert!(made.holds(entries), "{entries}");
            assert!(made.len().is_power_of_two(), "{entries}");
            // And no more than twice what would do.
            let Index::Hashed(slots) = &made else {
                assert!(made.len() > NARROW, "{entries}");
                continue;
            };
            let less = Index::Hashed(vec![0; slots.len() / 2]);
            assert!(slots.len() <= 1 || !less.holds(entries), "{entries}");
        }
    }

    /// Entries move from one index to the next by the hashes in its
    /// slots: all of them, or all but the one removed with the later
    /// ones a number lower, each still under its hash. An old index
    /// that does not account for the table's entries moves nothing.
    #[test]
    fn entries_move_by_the_hashes_their_slots_keep() {
        let old = |entries: &[(usize, usize)]| {
            let mut index = Index::free(16, true);
            for (hash, entry) in entries {
                place(&mut index, *hash, *entry);
            }
            index
        };
        let held = |index: &Index| {
            let Index::Hashed(slots) = index else {
                panic!("not hashed");
            };
            let mut all: Vec<(usize, usize)> = (slots.iter().filter(|slot| **slot != 0))
                .map(|slot| (half_of(*slot), entry_of(*slot)))
                .collect();
            all.sort_by_key(|(_, entry)| *entry);
            all
        };
        // Hashes that share their low bits, and one wider than a slot's half.
        let from = old(&[(5, 0), (21, 1), (37, 2), (0x1_0000_0009, 3)]);
        let mut to = Index::free(32, true);
        assert_eq!(moved(&from, &mut to, 5, None), Some(4));
        assert_eq!(held(&to), [(5, 0), (21, 1), (37, 2), (9, 3)]);
        let mut to = Index::free(8, true);
        assert_eq!(moved(&from, &mut to, 3, Some(1)), Some(3));
        assert_eq!(held(&to), [(5, 0), (37, 1), (9, 2)]);
        // Each is found where a search by its hash walks.
        let Index::Hashed(slots) = &to else {
            panic!("not hashed");
        };
        for (hash, entry) in [(5, 0), (37, 1), (0x1_0000_0009, 2)] {
            assert_eq!(search_hashed(slots, hash, |e| Some(e == entry)), Ok(entry));
        }
        let missed = search_hashed(slots, 13, |_| Some(true));
        assert!(
            matches!(missed, Err(Some(Free { hash: 13, .. }))),
            "{missed:?}"
        );
        // More entries than the table has, or fewer after a removal.
        assert_eq!(moved(&from, &mut Index::free(32, true), 3, None), None);
        assert_eq!(moved(&from, &mut Index::free(32, true), 2, Some(1)), None);
        assert_eq!(moved(&from, &mut Index::free(32, true), 4, Some(9)), None);
        // An index without hashes moves nothing and is no fault.
        let plain = Index::free(16, false);
        assert_eq!(moved(&plain, &mut Index::free(32, true), 4, None), Some(0));
        assert_eq!(moved(&from, &mut Index::free(32, false), 4, None), Some(0));
    }

    /// A table of ints has plain slots and stays half free; its search
    /// is by the key itself.
    #[test]
    fn an_int_table_keeps_no_hashes() {
        let d = empty(b"dii");
        let mut status = 0;
        // SAFETY: `d` is a live dict of ints.
        unsafe {
            let t = table(d);
            for k in 0..300u64 {
                pt_dict_set(d, k * 64 + 7, k);
                let index = t.index.borrow();
                let slots = index.as_ref().unwrap();
                assert!(!matches!(**slots, Index::Hashed(_)));
                assert!((k as usize + 1) * 2 <= slots.len());
            }
            for k in 0..300u64 {
                assert_eq!(pt_dict_get(d, k * 64 + 7, &mut status), k);
            }
            assert_eq!(find(t, 8), None);
            pt_seq_dec(d);
        }
    }

    #[test]
    fn views_and_lists_snapshot_the_dict() {
        let d = empty(b"dib");
        let keys: &[u8] = b"vki";
        let items: &[u8] = b"vit\x02ib";
        let list: &[u8] = b"li";
        // SAFETY: every object is live until dropped below.
        unsafe {
            pt_dict_set(d, 1, 1);
            pt_dict_set(d, 2, 0);
            let k = pt_view_new(d, keys.as_ptr(), keys.len());
            let i = pt_view_new(d, items.as_ptr(), items.len());
            let l = pt_list_of(d, list.as_ptr(), list.len());
            pt_dict_set(d, 3, 1);
            assert_eq!(shown(k), "dict_keys([1, 2])");
            assert_eq!(shown(i), "dict_items([(1, True), (2, False)])");
            assert_eq!(shown(l), "[1, 2]");
            assert_eq!(shown(d), "{1: True, 2: False, 3: True}");
            [k, i, l, d].into_iter().for_each(|s| pt_seq_dec(s));
        }
    }
}

//! `build`'s side of the Python bridge (M6e-3, D289): the objects a `dyn`
//! holds, and the imports, stubbed calls, attributes and methods that
//! reach them through the helper ([`crate::bridge`]). Mirrors the
//! interpreter (`interp/python.rs`).
//!
//! Values cross by their descriptors ([`crate::seq`]). One helper serves
//! the whole program, one request at a time (D258). Only a program that
//! imports from Python refers to this module, so no other links it.

#![allow(unsafe_code)] // The C ABI below.

use std::io::Write;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::bridge::{Bridge, Reply, Request, Wire};
use crate::obj::{self, Foreign, Obj, PtObj};
use crate::seq::{self, Kind, PtSeq};
use crate::str::{self as pstr, PtStr};

/// `PythonError`'s exception code.
const PYTHON_ERROR: u8 = 19;

/// The tag of a `dyn` holding a Python object; the scalar tags before it
/// are the compiler's `DYN_TYPES`, in that order.
const OBJECT_TAG: u64 = 6;

static BRIDGE: Mutex<Option<Bridge>> = Mutex::new(None);

/// Where a failure is reported: the rendered diagnostic around its
/// message, in the compiler's read-only data.
#[derive(Clone, Copy)]
struct Site {
    head: &'static [u8],
    tail: &'static [u8],
}

impl Site {
    /// # Safety
    ///
    /// Both pointers and lengths are read-only data of the whole run.
    unsafe fn new(head: *const u8, head_len: usize, tail: *const u8, tail_len: usize) -> Site {
        // SAFETY: guaranteed by the caller.
        unsafe {
            Site {
                head: bytes(head, head_len),
                tail: bytes(tail, tail_len),
            }
        }
    }

    /// Ends the program on the fault `message`, which no `try` catches.
    fn die(self, message: &str) -> ! {
        crate::flush();
        let mut err = std::io::stderr().lock();
        // Nothing can report a failure to write the last message.
        let _ = err
            .write_all(self.head)
            .and_then(|()| err.write_all(message.as_bytes()))
            .and_then(|()| err.write_all(self.tail));
        crate::exit(1)
    }

    /// Makes a `PythonError` holding `message` pending (D284).
    fn raise(self, message: String) {
        crate::exc::raise_text(PYTHON_ERROR, message, self.head, self.tail);
    }
}

/// # Safety
///
/// `p` points to `len` bytes of read-only data of the whole run.
unsafe fn bytes(p: *const u8, len: usize) -> &'static [u8] {
    // SAFETY: guaranteed by the caller.
    unsafe { std::slice::from_raw_parts(p, len) }
}

/// # Safety
///
/// As [`bytes`], and the data is UTF-8, as the compiler's names are.
unsafe fn name(p: *const u8, len: usize) -> &'static str {
    // SAFETY: guaranteed by the caller.
    std::str::from_utf8(unsafe { bytes(p, len) }).unwrap_or_default()
}

fn helper() -> MutexGuard<'static, Option<Bridge>> {
    BRIDGE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The directory a built program finds Python modules in first: its own
/// (D288).
fn module_dir() -> String {
    let exe = std::env::current_exe().ok();
    let dir = exe.as_deref().and_then(std::path::Path::parent);
    dir.map_or_else(|| ".".to_string(), |d| d.to_string_lossy().into_owned())
}

/// The program's arguments, as its `sys.argv` holds them.
fn argv() -> Vec<String> {
    let args = std::env::args_os();
    args.map(|a| a.to_string_lossy().into_owned()).collect()
}

/// Closes the helper at exit, waiting for it, as `run` does.
fn shut_down() {
    // Held by a task mid-request: leaving it closes its pipe anyway.
    if let Ok(mut bridge) = BRIDGE.try_lock() {
        drop(bridge.take());
    }
}

/// Sends `request`, starting the helper on first use, and writes what
/// Python printed meanwhile, but by `__str__`, which `run` drops.
fn ask(request: &Request<'_>, site: Site) -> Reply {
    let asked = {
        let mut slot = helper();
        match slot.as_mut() {
            Some(bridge) => bridge.ask(request),
            None => Bridge::start(&module_dir(), &argv()).and_then(|bridge| {
                crate::at_exit(shut_down);
                slot.insert(bridge).ask(request)
            }),
        }
    };
    let (printed, reply) = asked.unwrap_or_else(|m| site.die(&m));
    if !matches!(request, Request::Show(..)) {
        crate::write(&printed);
    }
    reply
}

/// An object kept in the helper; dropping it releases it there.
#[derive(Debug)]
struct Handle {
    id: u64,
    /// Its Python type's name.
    kind: String,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // A release only frees memory in the helper, and a helper that
        // cannot be told has stopped, which the next request reports.
        if let Some(bridge) = helper().as_mut() {
            let _ = bridge.release(self.id);
        }
    }
}

impl Foreign for Handle {
    fn id(&self) -> u64 {
        self.id
    }

    fn kind(&self) -> &str {
        &self.kind
    }

    /// `repr(x)`, for an object printed inside a container.
    fn repr(&self) -> String {
        let asked = helper().as_mut().map(|b| {
            let request = Request::Show(self.id, true);
            b.ask(&request)
        });
        match asked {
            Some(Ok((_, Reply::Value(Wire::Str(s))))) => s,
            Some(Ok((_, Reply::Raised(m)))) => crate::fault(&format!("PythonError: {m}")),
            _ => crate::fault("Python gave no string"),
        }
    }
}

/// The value slot `v` of type `desc` as it crosses, or the name of a type
/// that does not.
///
/// # Safety
///
/// `v` is a live value of type `desc`.
unsafe fn wire(desc: &'static [u8], v: u64) -> Result<Wire, &'static str> {
    // SAFETY (each arm): `desc` is `v`'s type.
    Ok(match seq::kind(desc) {
        Kind::Int => Wire::Int(v as i64),
        Kind::Float => Wire::Float(f64::from_bits(v)),
        Kind::Bool => Wire::Bool(v != 0),
        Kind::None => Wire::None,
        Kind::Str => Wire::Str(unsafe { seq::text(v) }.to_string()),
        Kind::Obj => match &unsafe { obj::borrow(v as *const PtObj) }.obj {
            Obj::Bytes(data) => Wire::Bytes(data.to_vec()),
            Obj::Foreign(o) => Wire::Handle(o.id(), o.kind().to_string()),
            _ => return Err("file or pattern"),
        },
        Kind::Opt if v == 0 => Wire::None,
        Kind::Opt => unsafe { wire(seq::opt(desc).0, seq::present(desc, v))? },
        Kind::Dyn => {
            let cell = unsafe { seq::seq(v) };
            let held = cell.items.borrow().first().copied().unwrap_or(0);
            unsafe { wire(seq::slot(cell.desc, 0), held)? }
        }
        Kind::List => {
            let list = unsafe { seq::seq(v) };
            let items = list.items.borrow();
            let item = seq::slot(list.desc, 0);
            let items = items.iter().map(|x| unsafe { wire(item, *x) });
            Wire::List(items.collect::<Result<_, _>>()?)
        }
        Kind::Dict => {
            let dict = unsafe { seq::seq(v) };
            let (key, value) = (seq::slot(dict.desc, 0), seq::slot(dict.desc, 1));
            // A dict's slots alternate its keys and values.
            let items = dict.items.borrow();
            let pair = |p: &[u64; 2]| {
                // SAFETY: each pair holds a live key and value.
                Ok(unsafe { (wire(key, p[0])?, wire(value, p[1])?) })
            };
            Wire::Dict(
                items
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(pair)
                    .collect::<Result<_, _>>()?,
            )
        }
        _ => return Err("object"),
    })
}

/// The arguments a call passes, held in the tuple `args`.
///
/// # Safety
///
/// `args` is a live tuple.
unsafe fn arguments(args: *const PtSeq, site: Site) -> Vec<Wire> {
    // SAFETY: guaranteed by the caller.
    let tuple = unsafe { seq::seq(args as u64) };
    let items = tuple.items.borrow();
    let crossing = |(k, v): (usize, &u64)| {
        // SAFETY: each slot holds a value of its own type.
        unsafe { wire(seq::slot(tuple.desc, k), *v) }.unwrap_or_else(|kind| {
            site.die(&format!("TypeError: '{kind}' does not cross into Python"))
        })
    };
    items.iter().enumerate().map(crossing).collect()
}

/// A new `dyn` box described by `desc`, holding `v`, whose reference it
/// takes.
fn cell(desc: &'static [u8], v: u64, tag: u64) -> u64 {
    seq::new_seq(desc, vec![v, tag]) as u64
}

fn string(s: String) -> u64 {
    pstr::into_ptr(PtStr::new(s.into())) as u64
}

/// A new `dyn` of a value Python gave.
fn boxed(w: Wire, site: Site) -> u64 {
    match w {
        Wire::Int(i) => cell(b"ai", i as u64, 0),
        Wire::Float(f) => cell(b"af", f.to_bits(), 1),
        Wire::Bool(b) => cell(b"ab", u64::from(b), 2),
        Wire::None => cell(b"an", 0, 3),
        Wire::Str(s) => cell(b"as", string(s), 4),
        Wire::Bytes(b) => cell(b"ay", obj::new_bytes(b) as u64, 5),
        Wire::Handle(id, kind) => {
            let object = obj::into_ptr(Obj::Foreign(Box::new(Handle { id, kind })));
            cell(b"ay", object as u64, OBJECT_TAG)
        }
        Wire::List(_) | Wire::Dict(_) => site.die("Python sent a container as a `dyn`"),
    }
}

/// The one-field tuple an optional `int`, `float` or `bool` is held in.
fn optional_box(inner: &[u8]) -> &'static [u8] {
    match seq::kind(inner) {
        Kind::Float => b"t\x01f",
        Kind::Bool => b"t\x01b",
        _ => b"t\x01i",
    }
}

/// A new value of type `desc`, which the helper was asked for.
fn value(desc: &'static [u8], w: Wire, site: Site) -> u64 {
    match (seq::kind(desc), w) {
        (Kind::Dyn, w) => boxed(w, site),
        (Kind::Int, Wire::Int(i)) => i as u64,
        (Kind::Float, Wire::Float(f)) => f.to_bits(),
        (Kind::Bool, Wire::Bool(b)) => u64::from(b),
        (Kind::None | Kind::Opt, Wire::None) => 0,
        (Kind::Str, Wire::Str(s)) => string(s),
        (Kind::Obj, Wire::Bytes(b)) => obj::new_bytes(b) as u64,
        (Kind::Opt, w) => {
            let (inner, is_boxed) = seq::opt(desc);
            let v = value(inner, w, site);
            match is_boxed {
                true => seq::new_seq(optional_box(inner), vec![v]) as u64,
                false => v,
            }
        }
        (Kind::List, Wire::List(items)) => {
            let item = seq::slot(desc, 0);
            let items = items.into_iter().map(|x| value(item, x, site)).collect();
            seq::new_seq(desc, items) as u64
        }
        (Kind::Dict, Wire::Dict(pairs)) => {
            let (key, held) = (seq::slot(desc, 0), seq::slot(desc, 1));
            let dict = seq::new_seq(desc, Vec::new());
            for (k, v) in pairs {
                let (k, v) = (value(key, k, site), value(held, v, site));
                // SAFETY: a live dict of these types; it takes its own
                // references, so this one's are dropped.
                unsafe { crate::table::pt_dict_set(dict, k, v) };
                seq::dec(key, k);
                seq::dec(held, v);
            }
            dict as u64
        }
        _ => site.die("Python sent a value of another type"),
    }
}

/// How the helper is told the type a result must have.
fn want(desc: &'static [u8], out: &mut String) {
    let (tag, parts): (char, Vec<&'static [u8]>) = match seq::kind(desc) {
        Kind::Int => ('i', Vec::new()),
        Kind::Float => ('f', Vec::new()),
        Kind::Bool => ('b', Vec::new()),
        Kind::Str => ('s', Vec::new()),
        Kind::Obj => ('y', Vec::new()),
        Kind::None => ('n', Vec::new()),
        Kind::List => ('l', vec![seq::slot(desc, 0)]),
        Kind::Opt => ('o', vec![seq::opt(desc).0]),
        Kind::Dict => ('m', vec![seq::slot(desc, 0), seq::slot(desc, 1)]),
        // `dyn`; the stub parser refuses the rest.
        _ => ('v', Vec::new()),
    };
    out.push(tag);
    parts.into_iter().for_each(|p| want(p, out));
}

/// The `dyn` a request gives, or 0 with its exception pending (D284).
fn dynamic(request: &Request<'_>, site: Site) -> u64 {
    match ask(request, site) {
        Reply::Value(w) => boxed(w, site),
        Reply::Raised(m) => {
            site.raise(m);
            0
        }
        Reply::Mismatch(got) => site.die(&format!("TypeError: cannot take {got} from Python")),
    }
}

/// What the `dyn` box `b` holds: its tag, and the Python object if that
/// is what it is.
///
/// # Safety
///
/// `b` is a live `dyn` box.
unsafe fn held<'a>(b: *const PtSeq) -> (u64, Option<&'a dyn Foreign>) {
    // SAFETY: guaranteed by the caller.
    let cell = unsafe { seq::seq(b as u64) };
    let items = cell.items.borrow();
    let (v, tag) = (
        items.first().copied().unwrap_or(0),
        items.get(1).copied().unwrap_or(0),
    );
    if tag != OBJECT_TAG {
        return (tag, None);
    }
    // SAFETY: a box tagged so holds a live object.
    match &unsafe { obj::borrow(v as *const PtObj) }.obj {
        Obj::Foreign(o) => (tag, Some(o.as_ref())),
        _ => (tag, None),
    }
}

/// Python's name for what a `dyn` of tag `tag` holds.
fn type_name(tag: u64, object: Option<&dyn Foreign>) -> String {
    const SCALARS: [&str; 6] = ["int", "float", "bool", "NoneType", "str", "bytes"];
    match object {
        Some(o) => o.kind().to_string(),
        None => usize::try_from(tag)
            .ok()
            .and_then(|t| SCALARS.get(t))
            .map_or_else(|| "object".to_string(), ToString::to_string),
    }
}

/// The object in `b`, or the fault of reaching `.name` on a scalar
/// (D280).
///
/// # Safety
///
/// `b` is a live `dyn` box.
unsafe fn object<'a>(b: *const PtSeq, member: &str, site: Site) -> &'a dyn Foreign {
    // SAFETY: guaranteed by the caller.
    let (tag, object) = unsafe { held(b) };
    object.unwrap_or_else(|| {
        let kind = type_name(tag, None);
        site.die(&format!(
            "AttributeError: `.{member}` of a `dyn` holding {kind} is not supported"
        ))
    })
}

/// `import a.b` with no stub (D243).
///
/// # Safety
///
/// `module` is a live string; the rest is a site of read-only data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_py_import(
    module: *const PtStr,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let (site, module) = unsafe {
        (
            Site::new(head, head_len, tail, tail_len),
            pstr::borrow(module),
        )
    };
    dynamic(&Request::Import(module.text()), site)
}

/// `x.name` of the object in the `dyn` `target` (D285); with `bind`, kept
/// in the helper to be called, whatever it is.
///
/// # Safety
///
/// `target` is a live `dyn` box; the name and site are read-only data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_py_attr(
    target: *const PtSeq,
    member: *const u8,
    member_len: usize,
    bind: u8,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let (site, member, target) = unsafe {
        let site = Site::new(head, head_len, tail, tail_len);
        let member = name(member, member_len);
        (site, member, object(target, member, site))
    };
    let request = match bind {
        0 => Request::Attr(target.id(), member),
        _ => Request::Bind(target.id(), member),
    };
    dynamic(&request, site)
}

/// `x.name(*args)` of the object in the `dyn` `target` (D285).
///
/// # Safety
///
/// As [`pt_py_attr`], and `args` is a live tuple.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_py_method(
    target: *const PtSeq,
    member: *const u8,
    member_len: usize,
    args: *const PtSeq,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let (site, member, target, args) = unsafe {
        let site = Site::new(head, head_len, tail, tail_len);
        let member = name(member, member_len);
        let target = object(target, member, site);
        (site, member, target, arguments(args, site))
    };
    dynamic(&Request::Method(target.id(), member, &args), site)
}

/// Ends the program, or raises when the stub of `full` declares it, on what
/// Python raised for it (D286).
fn stub_raised(site: Site, full: &str, raises: u8, message: String) -> u64 {
    if raises == 0 {
        site.die(&format!(
            "PythonError: {message} (the stub for `{full}` declares no `raises PythonError`)"
        ));
    }
    site.raise(message);
    0
}

/// The function the stub `full` (`module.name`) declares, as a new `dyn`,
/// or 0 with a `PythonError` pending.
///
/// # Safety
///
/// `full` and the site are read-only data of the whole run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_py_function(
    full: *const u8,
    full_len: usize,
    raises: u8,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let (site, full) = unsafe {
        let site = Site::new(head, head_len, tail, tail_len);
        (site, name(full, full_len))
    };
    let (module, function) = full.rsplit_once('.').unwrap_or(("builtins", full));
    match ask(&Request::Function(module, function), site) {
        Reply::Value(w) => boxed(w, site),
        Reply::Raised(m) => stub_raised(site, full, raises, m),
        Reply::Mismatch(got) => site.die(&format!("TypeError: cannot take {got} from Python")),
    }
}

/// A call of `target`, the function of the stub `full`, giving a new
/// value of the type `desc` describes, or 0 with a `PythonError` pending.
/// A stub that declares no `raises` is wrong if Python raises (D286).
///
/// # Safety
///
/// `target` is a live `dyn` box; `full`, `desc` and the site are read-only
/// data of the whole run; `args` is a live tuple.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_py_call(
    target: *const PtSeq,
    full: *const u8,
    full_len: usize,
    desc: *const u8,
    desc_len: usize,
    args: *const PtSeq,
    raises: u8,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let (site, full, desc, args, target) = unsafe {
        let site = Site::new(head, head_len, tail, tail_len);
        let desc = bytes(desc, desc_len);
        let full = name(full, full_len);
        let target = object(target, full, site);
        (site, full, desc, arguments(args, site), target)
    };
    let mut wanted = String::new();
    want(desc, &mut wanted);
    match ask(&Request::Call(target.id(), &wanted, &args), site) {
        Reply::Value(w) => value(desc, w, site),
        Reply::Raised(m) => stub_raised(site, full, raises, m),
        Reply::Mismatch(got) => {
            let expected = shown(desc);
            site.die(&format!(
                "TypeError: {full}: result: expected {expected}, got {got}"
            ))
        }
    }
}

/// The type `desc` describes, as a program writes it.
fn shown(desc: &'static [u8]) -> String {
    match seq::kind(desc) {
        Kind::Int => "int".to_string(),
        Kind::Float => "float".to_string(),
        Kind::Bool => "bool".to_string(),
        Kind::Str => "str".to_string(),
        Kind::Obj => "bytes".to_string(),
        Kind::None => "None".to_string(),
        Kind::List => format!("list[{}]", shown(seq::slot(desc, 0))),
        Kind::Opt => format!("{} | None", shown(seq::opt(desc).0)),
        Kind::Dict => {
            let (k, v) = (shown(seq::slot(desc, 0)), shown(seq::slot(desc, 1)));
            format!("dict[{k}, {v}]")
        }
        _ => "dyn".to_string(),
    }
}

/// `str(x)` of the object in the `dyn` `b`, or null with the fault Python
/// raised.
///
/// # Safety
///
/// `b` is a live `dyn` box holding an object; the site is read-only data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_py_show(
    b: *const PtSeq,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) -> *mut PtStr {
    // SAFETY: guaranteed by the caller.
    let (site, target) = unsafe {
        let site = Site::new(head, head_len, tail, tail_len);
        (site, object(b, "__str__", site))
    };
    match ask(&Request::Show(target.id(), false), site) {
        Reply::Value(Wire::Str(s)) => pstr::into_ptr(PtStr::new(s.into())),
        Reply::Raised(m) => site.die(&format!("PythonError: {m}")),
        other => site.die(&format!("Python gave no string: {other:?}")),
    }
}

/// The fault of taking a Python object out of a `dyn` as `wanted` (D277).
///
/// # Safety
///
/// `b` is a live `dyn` box; `wanted` and the site are read-only data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pt_py_mismatch(
    b: *const PtSeq,
    wanted: *const u8,
    wanted_len: usize,
    head: *const u8,
    head_len: usize,
    tail: *const u8,
    tail_len: usize,
) {
    // SAFETY: guaranteed by the caller.
    let (site, wanted, (tag, object)) = unsafe {
        (
            Site::new(head, head_len, tail, tail_len),
            name(wanted, wanted_len),
            held(b),
        )
    };
    let got = type_name(tag, object);
    site.die(&format!(
        "TypeError: expected {wanted}, got {got} from a `dyn`"
    ))
}

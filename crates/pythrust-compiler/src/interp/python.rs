//! `run`'s side of the Python bridge (M6e-3): the objects a `dyn` holds,
//! and the imports, stubbed calls, attributes and methods that reach
//! them through the helper ([`crate::bridge`]).

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use crate::ast::{pinned_name, Arg, Expr, Ident, StubDef};
use crate::bridge::{Bridge, Reply, Request, Wire};
use crate::diag::Result;
use crate::exc::ExcKind;
use crate::infer::Type;
use crate::span::Span;

use super::table::{Key, Table};
use super::value::Value;
use super::{raised, rt_err, Exec, Interp};

/// The one helper a program's objects share (D258).
pub(super) type Shared = Rc<RefCell<Bridge>>;

/// An object kept in the helper. Copies of it alias one Python object;
/// the last one dropped releases it.
pub(super) struct PyObj {
    id: u64,
    /// Its Python type's name.
    pub(super) kind: String,
    bridge: Shared,
}

impl std::fmt::Debug for PyObj {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PyObj({}, {})", self.id, self.kind)
    }
}

impl Drop for PyObj {
    fn drop(&mut self) {
        // A release only frees memory in the helper, and a helper that
        // cannot be told has stopped, which the next request reports.
        if let Ok(mut bridge) = self.bridge.try_borrow_mut() {
            let _ = bridge.release(self.id);
        }
    }
}

impl PyObj {
    /// `str(x)`, or `repr(x)`, as Python gives it. What it prints
    /// meanwhile is dropped: there is nowhere in order to put it.
    pub(super) fn show(&self, repr: bool, span: Span) -> Result<String> {
        let request = Request::Show(self.id, repr);
        let reply = self.bridge.borrow_mut().ask(&request);
        match reply.map_err(|m| rt_err(span, m))?.1 {
            Reply::Value(Wire::Str(s)) => Ok(s),
            Reply::Raised(m) => Err(rt_err(span, format!("PythonError: {m}"))),
            other => Err(rt_err(span, format!("Python gave no string: {other:?}"))),
        }
    }
}

/// How the bridge describes the type a result must have.
fn description(t: &Type, out: &mut String) {
    let (tag, parts): (char, Vec<&Type>) = match t {
        Type::Int => ('i', Vec::new()),
        Type::Float => ('f', Vec::new()),
        Type::Bool => ('b', Vec::new()),
        Type::Str => ('s', Vec::new()),
        Type::Bytes => ('y', Vec::new()),
        Type::None => ('n', Vec::new()),
        Type::List(item) => ('l', vec![item]),
        Type::Optional(present) => ('o', vec![present]),
        Type::Dict(k, v) => ('m', vec![k, v]),
        // `dyn`, the rest refused by the stub parser.
        _ => ('v', Vec::new()),
    };
    out.push(tag);
    parts.into_iter().for_each(|p| description(p, out));
}

fn wire(v: &Value, span: Span) -> Result<Wire> {
    Ok(match v {
        Value::None => Wire::None,
        Value::Bool(b) => Wire::Bool(*b),
        Value::Int(i) => Wire::Int(*i),
        Value::Float(f) => Wire::Float(*f),
        Value::Str(s) => Wire::Str(s.to_string()),
        Value::Bytes(b) => Wire::Bytes(b.to_vec()),
        Value::PyObj(o) => Wire::Handle(o.id, o.kind.clone()),
        Value::List(items) => {
            let items = items.borrow();
            Wire::List(items.iter().map(|x| wire(x, span)).collect::<Result<_>>()?)
        }
        Value::Dict(table) => {
            let table = table.borrow();
            let pairs = table.entries().iter();
            let pairs = pairs.map(|(k, v)| Ok((wire(k, span)?, wire(v, span)?)));
            Wire::Dict(pairs.collect::<Result<_>>()?)
        }
        other => {
            let msg = format!(
                "TypeError: '{}' does not cross into Python",
                other.type_name()
            );
            return Err(rt_err(span, msg));
        }
    })
}

fn value<'m>(w: Wire, bridge: &Shared, span: Span) -> Result<Value<'m>> {
    Ok(match w {
        Wire::None => Value::None,
        Wire::Bool(b) => Value::Bool(b),
        Wire::Int(i) => Value::Int(i),
        Wire::Float(f) => Value::Float(f),
        Wire::Str(s) => Value::str(&s),
        Wire::Bytes(b) => Value::Bytes(b.into()),
        Wire::Handle(id, kind) => Value::PyObj(Rc::new(PyObj {
            id,
            kind,
            bridge: Rc::clone(bridge),
        })),
        Wire::List(items) => {
            let items = items.into_iter().map(|x| value(x, bridge, span));
            Value::list(items.collect::<Result<_>>()?)
        }
        Wire::Dict(pairs) => {
            let mut table = Table::keyed(false);
            for (k, v) in pairs {
                let k = value(k, bridge, span)?;
                table.insert(Key::of(&k, span)?, k, value(v, bridge, span)?);
            }
            Value::dict(table)
        }
    })
}

impl<'m> Interp<'m, '_> {
    /// The helper, started at the first use of Python.
    fn bridge(&mut self, span: Span) -> Result<Shared> {
        if let Some(bridge) = &self.python {
            return Ok(Rc::clone(bridge));
        }
        let script = self.argv.first().map_or("", String::as_str);
        let dir = match Path::new(script).parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_string_lossy().into_owned(),
            _ => ".".to_string(),
        };
        let bridge = Bridge::start(&dir, self.argv).map_err(|m| rt_err(span, m))?;
        let bridge = Rc::new(RefCell::new(bridge));
        self.python = Some(Rc::clone(&bridge));
        Ok(bridge)
    }

    /// Sends `request`, writes what Python printed, and returns how it
    /// ended.
    fn ask(&mut self, request: &Request<'_>, span: Span) -> Result<Reply> {
        let bridge = self.bridge(span)?;
        let asked = bridge.borrow_mut().ask(request);
        let (printed, reply) = asked.map_err(|m| rt_err(span, m))?;
        self.out
            .write_all(&printed)
            .map_err(|e| rt_err(span, format!("cannot write output: {e}")))?;
        Ok(reply)
    }

    /// A request whose result is a `dyn`, and whose exception a program
    /// may catch (D284).
    fn dynamic(&mut self, request: &Request<'_>, span: Span) -> Exec<'m, Value<'m>> {
        match self.ask(request, span)? {
            Reply::Value(w) => Ok(value(w, &self.bridge(span)?, span)?),
            Reply::Raised(m) => Err(raised(ExcKind::Python, m, span)),
            Reply::Mismatch(got) => {
                let msg = format!("TypeError: cannot take {got} from Python");
                Err(rt_err(span, msg).into())
            }
        }
    }

    /// `python.import("a.b")` (D243).
    pub(super) fn python_import(&mut self, args: &'m [Arg], span: Span) -> Exec<'m, Value<'m>> {
        let what = match args.first() {
            Some(a) => self.eval(&a.value)?,
            None => Value::None,
        };
        let Value::Str(what) = what else {
            return Err(rt_err(span, "a Python import of no module".to_string()).into());
        };
        self.dynamic(&Request::Import(&what), span)
    }

    /// A call of the function `stub` declares, checked at the crossing.
    pub(super) fn python_call(
        &mut self,
        stub: &'m StubDef,
        args: &'m [Arg],
        pinned: Option<usize>,
        span: Span,
    ) -> Exec<'m, Value<'m>> {
        let full = stub.name.name.as_str();
        let (module, name) = full.rsplit_once('.').unwrap_or(("builtins", full));
        let kept = pinned.map(|site| pinned_name(name, site));
        let name = kept.as_deref().unwrap_or(name);
        // Found before the arguments run, as CPython finds it.
        let found = self.ask(&Request::Function(module, name), span)?;
        let function = self.stubbed(found, stub, span)?;
        let Value::PyObj(function) = &function else {
            return Err(rt_err(span, "Python bound no function".to_string()).into());
        };
        // `held` keeps the objects passed alive until Python has them.
        let held = self.evaluated(args)?;
        let mut slots: Vec<Option<&(Value<'m>, Span)>> = vec![None; stub.params.len()];
        for (i, (a, v)) in args.iter().zip(&held).enumerate() {
            let slot = match &a.name {
                Some(kw) => stub.params.iter().position(|p| p.name.name == kw.name),
                None => Some(i),
            };
            let Some(slot) = slot.and_then(|k| slots.get_mut(k)) else {
                let msg = "an argument inference did not bind".to_string();
                return Err(rt_err(a.value.span, msg).into());
            };
            *slot = Some(v);
        }
        let args = wired(slots.into_iter().flatten())?;
        let returns = match self.types.func(full) {
            Some(sig) => sig.ret.clone(),
            None => return Err(rt_err(span, format!("`{full}` has no signature")).into()),
        };
        let mut want = String::new();
        description(&returns, &mut want);
        match self.ask(&Request::Call(function.id, &want, &args), span)? {
            Reply::Mismatch(got) => {
                let msg = format!("TypeError: {full}: result: expected {returns}, got {got}");
                Err(rt_err(span, msg).into())
            }
            reply => self.stubbed(reply, stub, span),
        }
    }

    /// How a request made for `stub`'s function ended.
    fn stubbed(&mut self, reply: Reply, stub: &StubDef, span: Span) -> Exec<'m, Value<'m>> {
        let full = &stub.name.name;
        match reply {
            Reply::Value(w) => Ok(value(w, &self.bridge(span)?, span)?),
            // Declared, it can be caught; not, the stub is wrong (D286).
            Reply::Raised(m) if !stub.raises.is_empty() => Err(raised(ExcKind::Python, m, span)),
            Reply::Raised(m) => {
                let msg = format!(
                    "PythonError: {m} (the stub for `{full}` declares no `raises PythonError`)"
                );
                Err(rt_err(span, msg).into())
            }
            Reply::Mismatch(got) => {
                let msg = format!("TypeError: cannot take {got} from Python");
                Err(rt_err(span, msg).into())
            }
        }
    }

    /// `x.name` or, with `args`, `x.name(...)`, of the object in the
    /// `dyn` `x` (D285).
    pub(super) fn python_member(
        &mut self,
        object: &'m Expr,
        name: &'m Ident,
        args: Option<&'m [Arg]>,
        span: Span,
    ) -> Exec<'m, Value<'m>> {
        let receiver = self.eval(object)?;
        let Value::PyObj(object) = receiver else {
            let msg = format!(
                "AttributeError: `.{}` of a `dyn` holding {} is not supported",
                name.name,
                receiver.type_name()
            );
            return Err(rt_err(span, msg).into());
        };
        let Some(args) = args else {
            return self.dynamic(&Request::Attr(object.id, &name.name), span);
        };
        if args.is_empty() {
            return self.dynamic(&Request::Method(object.id, &name.name, &[]), span);
        }
        // CPython looks the method up before evaluating arguments.
        let bound = self.dynamic(&Request::Bind(object.id, &name.name), span)?;
        let Value::PyObj(bound) = &bound else {
            return Err(rt_err(span, "Python bound no method".to_string()).into());
        };
        let held = self.evaluated(args)?;
        let args = wired(&held)?;
        self.dynamic(&Request::Method(bound.id, "", &args), span)
    }

    /// Every argument, evaluated in order. They are encoded after the
    /// last, which may change an earlier list.
    fn evaluated(&mut self, args: &'m [Arg]) -> Exec<'m, Vec<(Value<'m>, Span)>> {
        let mut out = Vec::new();
        for arg in args {
            out.push((self.eval(&arg.value)?, arg.value.span));
        }
        Ok(out)
    }
}

fn wired<'v, 'm: 'v>(values: impl IntoIterator<Item = &'v (Value<'m>, Span)>) -> Result<Vec<Wire>> {
    values.into_iter().map(|(v, span)| wire(v, *span)).collect()
}

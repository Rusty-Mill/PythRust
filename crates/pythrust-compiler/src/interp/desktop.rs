//! The bundled UI calls a statically linked backend. No user-supplied
//! library can be loaded by the interpreter.
use super::{raised, rt_err, Exec, Value};
use crate::{exc::ExcKind, span::Span};
use pythrust_surface as surface;

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Host {
    Plain,
    Ui,
    Workbench,
}

impl Host {
    pub(super) fn accepts(self, name: &str) -> bool {
        (self != Self::Plain && name.starts_with("_pythrust_surface."))
            || (self == Self::Workbench && name == "_studio.request")
    }
}

pub(super) fn call<'m>(name: &str, args: &[Value<'m>], span: Span) -> Exec<'m, Value<'m>> {
    use Value::{Int as I, Str as S};
    let error = |e: std::io::Error| raised(ExcKind::Os, e.to_string(), span);
    match (name, args) {
        ("_studio.request", [S(action), S(value)]) => {
            return Ok(Value::str(
                &super::studio::request(action, value).map_err(error)?,
            ))
        }
        ("_pythrust_surface.start", [S(title), I(w), I(h)]) => {
            surface::start(title, *w, *h).map_err(error)?
        }
        ("_pythrust_surface.rect", [I(x), I(y), I(w), I(h), I(c)]) => {
            surface::rect(*x, *y, *w, *h, *c)
        }
        ("_pythrust_surface.glass", [I(x), I(y), I(w), I(h), I(c), I(a), I(r)]) => {
            surface::glass(*x, *y, *w, *h, *c, *a, *r)
        }
        ("_pythrust_surface.text", [I(x), I(y), I(w), I(size), I(c), S(label)]) => {
            surface::text(*x, *y, *w, *size, *c, label)
        }
        ("_pythrust_surface.mono", [I(x), I(y), I(w), I(c), S(label)]) => {
            surface::mono(*x, *y, *w, *c, label)
        }
        ("_pythrust_surface.present", []) => {
            return Ok(Value::str(&surface::present().map_err(error)?))
        }
        ("_pythrust_surface.wait", [I(ms)]) => {
            return Ok(Value::str(&surface::wait(*ms).map_err(error)?))
        }
        ("_pythrust_surface.pointer_wait", [I(ms), Value::Bool(motion)]) => {
            return Ok(Value::str(
                &surface::pointer_wait(*ms, *motion).map_err(error)?,
            ))
        }
        ("_pythrust_surface.clipboard", [Value::Bool(write), S(text)]) => {
            return Ok(Value::str(
                &surface::clipboard(*write, text).map_err(error)?,
            ))
        }
        ("_pythrust_surface.close", []) => surface::close(),
        _ => {
            return Err(rt_err(
                span,
                format!("unknown desktop operation or invalid arguments: {name}"),
            )
            .into())
        }
    }
    Ok(Value::None)
}

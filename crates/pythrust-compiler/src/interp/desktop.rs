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
        ("_pythrust_surface.vector_shape", [S(data), I(index), S(field), S(value)]) => {
            return Ok(Value::str(
                &surface::vector_shape(data, *index, field, value).map_err(error)?,
            ))
        }
        ("_pythrust_surface.image_svg", [S(path)]) => {
            return Ok(Value::str(&surface::image_svg(path).map_err(error)?))
        }
        ("_pythrust_surface.image_png", [S(path)]) => {
            return Ok(Value::str(&surface::image_png(path).map_err(error)?))
        }
        ("_pythrust_surface.image_size", [S(data)]) => {
            return Ok(Value::str(&surface::image_size(data)))
        }
        ("_pythrust_surface.crop_png", [S(data), S(region)]) => {
            return Ok(Value::str(&surface::crop_png(data, region)))
        }
        ("_pythrust_surface.valid_image", [S(data)]) => {
            return Ok(Value::Bool(surface::valid_image(data)))
        }
        ("_pythrust_surface.image", [I(x), I(y), I(w), I(h), I(fit), S(data)]) => {
            surface::image(*x, *y, *w, *h, *fit, data)
        }
        ("_pythrust_surface.valid_snapshot", [S(data)]) => {
            return Ok(Value::Bool(surface::valid_snapshot(data)))
        }
        ("_pythrust_surface.snapshot_data", []) => {
            return Ok(Value::str(&surface::snapshot_data().map_err(error)?))
        }
        ("_pythrust_surface.restore_snapshot", [S(data)]) => {
            return Ok(Value::str(&surface::restore_snapshot(data).map_err(error)?))
        }
        ("_pythrust_surface.snapshot_png", [S(path), Value::Bool(load)]) => {
            return Ok(Value::str(
                &surface::snapshot_png(path, *load).map_err(error)?,
            ))
        }
        (
            "_pythrust_surface.export_canvas",
            [S(path), I(mode), I(amount), I(x), I(y), I(scale)],
        ) => surface::export_canvas(path, *mode, *amount, *x, *y, *scale).map_err(error)?,
        ("_pythrust_surface.snapshot", [Value::Bool(clear)]) => surface::snapshot(*clear),
        ("_pythrust_surface.compare_canvas", [I(mode), I(amount), I(x), I(y), I(scale)]) => {
            return Ok(I(surface::compare_canvas(*mode, *amount, *x, *y, *scale)))
        }
        ("_pythrust_surface.begin_canvas", [I(w), I(h)]) => surface::begin_canvas(*w, *h),
        ("_pythrust_surface.end_canvas", [I(x), I(y), I(z)]) => surface::end_canvas(*x, *y, *z),
        ("_pythrust_surface.rect", [I(x), I(y), I(w), I(h), I(c)]) => {
            surface::rect(*x, *y, *w, *h, *c)
        }
        ("_pythrust_surface.glass", [I(x), I(y), I(w), I(h), I(c), I(a), I(r)]) => {
            surface::glass(*x, *y, *w, *h, *c, *a, *r)
        }
        ("_pythrust_surface.text", [I(x), I(y), I(w), I(size), I(c), S(label)]) => {
            surface::text(*x, *y, *w, *size, *c, label)
        }
        ("_pythrust_surface.text_width", [I(size), I(face), S(label)]) => {
            return Ok(I(surface::text_width(*size, *face, label)))
        }
        ("_pythrust_surface.wrap_text", [I(w), I(size), I(face), S(label)]) => {
            return Ok(Value::str(&surface::wrap_text(*w, *size, *face, label)))
        }
        ("_pythrust_surface.styled", [I(x), I(y), I(w), I(size), I(c), S(label), I(style)]) => {
            surface::styled(*x, *y, *w, *size, *c, label, *style)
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

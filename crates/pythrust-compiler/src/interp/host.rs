//! Which bundled host services a program may call. The services
//! themselves are in `ui`, built only with the `ui` feature.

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

/// Stands in for `ui` in a build without the `ui` feature.
#[cfg(not(feature = "ui"))]
pub(super) mod no_ui {
    use super::super::{rt_err, Exec, Value};
    use crate::span::Span;

    pub(in super::super) fn call<'m>(
        name: &str,
        _args: &[Value<'m>],
        span: Span,
    ) -> Exec<'m, Value<'m>> {
        Err(rt_err(
            span,
            format!("this pythrust was built without the native UI: {name}"),
        )
        .into())
    }
}

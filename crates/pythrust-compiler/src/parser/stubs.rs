//! Rust binding stubs and the names they bring in (M6b,
//! `docs/research/rust-interop.md`).
//!
//! A stub holds only `temper def` signatures with `...` bodies, every
//! type one that crosses the boundary. `import fastfs` of a binding makes
//! `fastfs.f` one dotted name, as `os.listdir` is, which inference
//! checks against the stub.

use super::{check_params, error, Parser};
use crate::ast::{Binding, Expr, ExprKind, Ident, Param, ParamMode, StubDef, StubParam, TypeExpr};
use crate::diag::Result;
use crate::span::Span;
use crate::token::TokenKind;

/// The types a stub parameter may have; a result may also be `None`.
const PARAM_TYPES: &[&str] = &["int", "float", "bool", "str", "bytes"];

/// The classes a stub may raise: a Rust `io::Error` is an `OSError`.
const RAISES: &[&str] = &["OSError", "Exception"];

/// The classes a Python stub may raise (D284).
const PY_RAISES: &[&str] = &["PythonError", "Exception"];

const ONLY: &str = "a stub holds only `temper def` signatures whose bodies are `...`";

impl<'a> Parser<'a> {
    /// The whole stub of binding `name`, a Rust one or a Python one.
    pub(super) fn stub(&mut self, name: &str, python: bool) -> Result<Binding> {
        let mut funcs: Vec<StubDef> = Vec::new();
        while !self.at(&TokenKind::EndMarker) {
            let f = self.stub_def(name, python)?;
            if funcs.iter().any(|g| g.name.name == f.name.name) {
                let msg = format!("`{}` is defined twice", f.name.name);
                return Err(error(f.name.span, msg));
            }
            funcs.push(f);
        }
        // An import is known by its functions (`Module::stubs`), so a
        // binding without any could slip past `run` and `build`.
        if funcs.is_empty() {
            return Err(error(self.tok(0).span, no_functions(name)));
        }
        Ok(Binding {
            name: name.to_string(),
            python,
            funcs,
        })
    }

    /// `'temper' 'def' NAME '(' [params] ')' '->' type [raises] ':' '...'`,
    /// the `...` on the `def` line or the next.
    fn stub_def(&mut self, binding: &str, python: bool) -> Result<StubDef> {
        let start = self.tok(0).span;
        if !self.eat(&TokenKind::Temper) {
            return Err(error(start, ONLY));
        }
        self.expect(&TokenKind::Def)?;
        let name = self.expect_name("a function name")?;
        self.expect(&TokenKind::LParen)?;
        let params = match self.at(&TokenKind::RParen) {
            true => Vec::new(),
            false => self.comma_list(Self::param)?.0,
        };
        self.expect(&TokenKind::RParen)?;
        check_params(&params)?;
        let params = params
            .into_iter()
            .map(|p| stub_param(p, python))
            .collect::<Result<_>>()?;
        if !self.eat(&TokenKind::Arrow) {
            let msg = format!("stub `{}` must annotate its return type", name.name);
            return Err(error(name.span, msg));
        }
        let returns = self.type_expr()?;
        match python {
            true => py_crossing(&returns, "a stub result", true)?,
            false => crossing(&returns, "a stub result", true)?,
        }
        let raises = self.raises()?;
        stub_raises(&raises, python)?;
        self.expect(&TokenKind::Colon)?;
        self.stub_body()?;
        Ok(StubDef {
            name: Ident {
                name: format!("{binding}.{}", name.name),
                span: name.span,
            },
            params,
            returns,
            raises,
            span: self.span_from(start),
        })
    }

    /// `'...' NEWLINE`, or the same as an indented block.
    fn stub_body(&mut self) -> Result<()> {
        let block = self.eat(&TokenKind::Newline);
        if block {
            self.expect(&TokenKind::Indent)?;
        }
        if !self.eat(&TokenKind::Ellipsis) {
            return Err(error(self.tok(0).span, ONLY));
        }
        self.expect(&TokenKind::Newline)?;
        if block && !self.eat(&TokenKind::Dedent) {
            return Err(error(self.tok(0).span, ONLY));
        }
        Ok(())
    }

    /// Records the import of binding `name`, if one is given by that
    /// name. A binding is known to later stages by its functions
    /// (`Module::stubs`), so one with none, which only a caller building
    /// a [`Binding`] by hand can pass, is refused.
    pub(super) fn import_binding(&mut self, name: &Ident) -> Result<Option<&'a Binding>> {
        let Some(binding) = self.bindings.iter().find(|b| b.name == name.name) else {
            return Ok(None);
        };
        if binding.funcs.is_empty() && !binding.python {
            return Err(error(name.span, no_functions(&name.name)));
        }
        if !self.imported_bindings.iter().any(|b| b.name == name.name) {
            self.imported_bindings.push(binding);
            match binding.python {
                true => self.py_stubs.extend(binding.funcs.iter().cloned()),
                false => self.stubs.extend(binding.funcs.iter().cloned()),
            }
        }
        if binding.python {
            self.python = self.python.or(Some(name.span));
        }
        Ok(Some(binding))
    }

    /// After the binding name (already consumed at `first`), `.f` for one
    /// of its functions: `fastfs.f` as one name.
    pub(super) fn binding_func(&mut self, binding: &Binding, first: Span) -> Result<Expr> {
        let names = || {
            let names: Vec<&str> = binding.funcs.iter().map(|f| f.name.name.as_str()).collect();
            names.join(", ")
        };
        if !self.eat(&TokenKind::Dot) {
            let kind = match binding.python {
                true => "Python stub",
                false => "Rust binding",
            };
            let msg = format!(
                "`{}` is a {kind}, not a value; use one of its functions: {}",
                binding.name,
                names()
            );
            return Err(error(first, msg));
        }
        let attr = self.expect_name("a function name")?;
        let path = format!("{}.{}", binding.name, attr.name);
        let span = first.merge(attr.span);
        if !binding.funcs.iter().any(|f| f.name.name == path) {
            // A stubbed module inside the stubbed package.
            let mut imported = self.imported_bindings.iter().copied();
            if let Some(inner) = imported.find(|b| b.python && b.name == path) {
                return self.binding_func(inner, span);
            }
            // Or a package on the way to one.
            let prefix = format!("{path}.");
            let mut imported = self.imported_bindings.iter();
            if imported.any(|b| b.python && b.name.starts_with(&prefix)) {
                return self.package_name(path, span);
            }
            let msg = format!(
                "the stub for `{}` has no `{}`; its functions are: {}",
                binding.name,
                attr.name,
                names()
            );
            return Err(error(span, msg));
        }
        Ok(Expr {
            kind: ExprKind::Name(path),
            span,
        })
    }
}

fn no_functions(binding: &str) -> String {
    format!("the stub for `{binding}` declares no functions")
}

/// A stub parameter: annotated with a crossing type, no mode, no default.
fn stub_param(p: Param, python: bool) -> Result<StubParam> {
    let name = &p.name.name;
    if p.mode != ParamMode::Read {
        let msg =
            format!("`mut` and `owned` are not supported in stubs yet; drop it from `{name}`");
        return Err(error(p.span, msg));
    }
    if let Some(default) = &p.default {
        let msg = format!("stub parameter `{name}` cannot have a default");
        return Err(error(default.span, msg));
    }
    let Some(annotation) = p.annotation else {
        let msg = format!("stub parameter `{name}` must be annotated");
        return Err(error(p.name.span, msg));
    };
    match python {
        true => py_crossing(&annotation, "a stub parameter", false)?,
        false => crossing(&annotation, "a stub parameter", false)?,
    }
    Ok(StubParam {
        name: p.name,
        annotation,
    })
}

/// Checks that `t` is a type that crosses into Rust: a [`PARAM_TYPES`]
/// name, `list[str]`, or `None` for a result.
fn crossing(t: &TypeExpr, what: &str, result: bool) -> Result<()> {
    let name = t.name.name.as_str();
    let plain = t.args.is_empty() && (PARAM_TYPES.contains(&name) || (result && name == "None"));
    if !t.optional && (plain || is_str_list(t)) {
        return Ok(());
    }
    let none = if result { ", or None" } else { "" };
    let msg = format!(
        "{what} must be one of {}, list[str]{none}; `{name}` does not cross into Rust yet",
        PARAM_TYPES.join(", ")
    );
    Err(error(t.span, msg))
}

/// Checks that `t` is a type that crosses into Python (D244): a scalar,
/// `str`, `bytes`, `dyn`, or a `list` or `dict` of those, or `T | None`;
/// a result may also be `None`.
fn py_crossing(t: &TypeExpr, what: &str, result: bool) -> Result<()> {
    let name = t.name.name.as_str();
    let crosses = match (name, t.args.as_slice()) {
        ("None", []) => result,
        ("dyn", []) => !t.optional,
        (_, []) => PARAM_TYPES.contains(&name),
        ("list", [item]) => return py_crossing(item, what, true),
        ("dict", [key, value]) => {
            let key_name = key.name.name.as_str();
            if key.optional || !["int", "bool", "str"].contains(&key_name) {
                let msg = format!(
                    "{what}: a `dict` crossing into Python has `int`, `bool` or `str` keys"
                );
                return Err(error(key.span, msg));
            }
            return py_crossing(value, what, true);
        }
        _ => false,
    };
    if crosses {
        return Ok(());
    }
    let msg = format!("{what}: `{name}` does not cross into Python");
    Err(error(t.span, msg))
}

/// Whether `t` is `list[str]`, the one container that crosses.
fn is_str_list(t: &TypeExpr) -> bool {
    let [elem] = t.args.as_slice() else {
        return false;
    };
    t.name.name == "list" && elem.name.name == "str" && elem.args.is_empty() && !elem.optional
}

/// A stub's `raises` lists `OSError` or `Exception`, each at most once.
fn stub_raises(raises: &[Ident], python: bool) -> Result<()> {
    for (i, r) in raises.iter().enumerate() {
        if python && !PY_RAISES.contains(&r.name.as_str()) {
            let msg = format!(
                "a Python stub raises only `PythonError` or `Exception`, not `{}`",
                r.name
            );
            return Err(error(r.span, msg));
        }
        if !python && !RAISES.contains(&r.name.as_str()) {
            let msg = format!(
                "a stub raises only `OSError` or `Exception` (a Rust `io::Error`), not `{}`",
                r.name
            );
            return Err(error(r.span, msg));
        }
        if raises[..i].iter().any(|q| q.name == r.name) {
            let msg = format!("`{}` is listed twice in `raises`", r.name);
            return Err(error(r.span, msg));
        }
    }
    Ok(())
}

//! `import` and `from` statements and module names (M6a, step 3:
//! D75-D84; [`crate::stdlib`]).
//!
//! Imports come first in a module, so every later use of a name an
//! import binds is known while parsing: `sys.argv` becomes the one name
//! `sys.argv`, `a.f` the name `a.f`, and after `from os.path import join`
//! the name `join` is `os.path.join`.

use super::{error, Parser};
use crate::ast::{
    Arg, Binding, Expr, ExprKind, Ident, LocalModule, Stmt, StmtKind, Target, TargetKind, PY_IMPORT,
};
use crate::diag::{Diagnostic, Result};
use crate::span::Span;
use crate::stdlib::{self, ModuleDef, StdFn};
use crate::token::TokenKind;

/// The standard module whose `dataclass` makes records (D132).
const DATACLASSES: &str = "dataclasses";

/// The standard module whose `defaultdict` and `Counter` are supported
/// (D234).
const COLLECTIONS: &str = "collections";

/// The standard module whose `cache` is supported (D269).
const FUNCTOOLS: &str = "functools";

/// The modules `Callable` comes from (D189).
const CALLABLE_MODULES: &[&str] = &["collections.abc", "typing"];

/// The module whose `annotations` feature makes annotations lazy (D154).
const FUTURE: &str = "__future__";

/// A `from __future__` import after other statements (D164).
const LATE_FUTURE: &str = "`from __future__` imports must occur at the beginning of the file";

/// CPython's future features other than `annotations` (D164).
const FEATURES: &[&str] = &[
    "nested_scopes",
    "generators",
    "division",
    "absolute_import",
    "with_statement",
    "print_function",
    "unicode_literals",
    "barry_as_FLUFL",
    "generator_stop",
];

/// Whether `kind` is the name `__future__`.
fn is_future(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Name(n) if n == FUTURE)
}

/// `name` is `annotations`, the one future feature recognized (D164).
fn future_feature(name: &Ident) -> Result<()> {
    let n = name.name.as_str();
    if n == "annotations" {
        return Ok(());
    }
    let msg = match FEATURES.contains(&n) {
        true => format!("`from __future__ import {n}` is not supported yet"),
        false => format!("future feature `{n}` is not defined"),
    };
    Err(error(name.span, msg))
}

/// A module an import names.
#[derive(Clone)]
pub(super) enum Module<'a> {
    /// A standard module, or a part of one, by its dotted path: `os`,
    /// `os.path`.
    Std(&'static ModuleDef, String),
    Local(&'a LocalModule),
    /// A directory of local modules, by its dotted path: the `a` of
    /// `import a.b` (D78).
    Package(String),
    Binding(&'a Binding),
    /// An unstubbed Python module, by its dotted path: a `dyn` value,
    /// not a name the parser resolves (D243).
    Dyn(String),
}

/// What a name an import binds stands for. None is a value (D83).
#[derive(Clone)]
pub(super) enum Imported<'a> {
    Module(Module<'a>),
    /// A function `from` binds: its qualified name, `a.f` or
    /// `os.path.join`.
    Func(String),
    /// A Python stub's function `from` binds, and where that import
    /// starts.
    Pinned(String, usize),
    /// A name that is both a Python module, a `dyn`, and the package of
    /// stubbed modules: their functions, spelled in full, go to the stubs.
    Mixed(String),
}

/// A dotted module path as written, `a.b.c`.
struct Path {
    parts: Vec<Ident>,
}

impl Path {
    fn text(&self) -> String {
        let parts: Vec<&str> = self.parts.iter().map(|p| p.name.as_str()).collect();
        parts.join(".")
    }

    fn span(&self) -> Span {
        let first = self.parts[0].span;
        self.parts.iter().fold(first, |s, p| s.merge(p.span))
    }
}

impl<'a> Parser<'a> {
    /// `'import' path ['as' NAME] (',' ...)* NEWLINE`, or
    /// `'from' path 'import' names NEWLINE`: the statements that bind
    /// what it imports, each at the statement's span.
    pub(super) fn import_stmt(&mut self) -> Result<Vec<Stmt>> {
        let start = self.bump();
        let stmts = match start.kind {
            TokenKind::From => self.import_from()?,
            _ => self.plain_import()?,
        };
        self.expect(&TokenKind::Newline)?;
        let span = self.span_from(start.span);
        Ok(stmts.into_iter().map(|s| Stmt { span, ..s }).collect())
    }

    /// The `from __future__` imports that start a module (D154, D164):
    /// whether its annotations are lazy, as CPython makes them, so they
    /// may name a class defined later. `annotations` is the one feature
    /// recognized, so any such import makes them lazy.
    pub(super) fn future_imports(&mut self) -> Result<bool> {
        let mut lazy = false;
        while self.at(&TokenKind::From) && is_future(&self.tok(1).kind) {
            self.future_import()?;
            lazy = true;
        }
        Ok(lazy)
    }

    /// The error for an import after other statements, CPython's own
    /// for a future import (D164).
    pub(super) fn misplaced_import(&self) -> Diagnostic {
        let span = self.tok(0).span;
        match self.at(&TokenKind::From) && is_future(&self.tok(1).kind) {
            true => error(span, LATE_FUTURE),
            false => error(
                span,
                "`import` must come at module top level, before other statements",
            ),
        }
    }

    /// `'from' '__future__' 'import' names NEWLINE`, the names in
    /// parentheses or not.
    fn future_import(&mut self) -> Result<()> {
        self.bump();
        self.bump();
        self.expect(&TokenKind::Import)?;
        if self.at(&TokenKind::Star) {
            let msg = "future feature `*` is not defined";
            return Err(error(self.tok(0).span, msg));
        }
        let paren = self.eat(&TokenKind::LParen);
        loop {
            future_feature(&self.expect_name("a future feature")?)?;
            if self.at(&TokenKind::As) {
                let msg = "`as` on a `__future__` import is not supported yet";
                return Err(error(self.tok(0).span, msg));
            }
            let more = self.eat(&TokenKind::Comma);
            if !more || (paren && self.at(&TokenKind::RParen)) {
                break;
            }
        }
        if paren {
            self.expect(&TokenKind::RParen)?;
        }
        self.expect(&TokenKind::Newline)?;
        Ok(())
    }

    /// The modules after `import`, each bound by its first name, or by
    /// its `as` name to the whole path.
    fn plain_import(&mut self) -> Result<Vec<Stmt>> {
        let mut stmts = Vec::new();
        loop {
            let path = self.path()?;
            if path.text() == DATACLASSES {
                let msg = "`import dataclasses` is not supported yet; \
                           write `from dataclasses import dataclass`";
                return Err(error(path.span(), msg));
            }
            if path.text() == COLLECTIONS {
                let msg = "`import collections` is not supported yet; \
                           use `from collections import defaultdict, Counter`";
                return Err(error(path.span(), msg));
            }
            if path.text() == FUNCTOOLS {
                self.import_functools_module()?;
                if !self.eat(&TokenKind::Comma) {
                    return Ok(stmts);
                }
                continue;
            }
            let module = self.import_module(&path, &mut stmts)?;
            if self.at(&TokenKind::As) {
                self.rebound(&path.text(), 1);
            }
            if let Module::Dyn(full) = module {
                self.bind_python(&path, &full, &mut stmts)?;
            } else if self.eat(&TokenKind::As) {
                let alias = self.binding_name("a name for the module")?;
                self.bind_name(&alias.name, Imported::Module(module));
            } else {
                let top = top(&path, module)?;
                self.bind_name(&path.parts[0].name, Imported::Module(top));
            }
            self.mix();
            if !self.eat(&TokenKind::Comma) {
                return Ok(stmts);
            }
        }
    }

    /// Makes each name an unstubbed import assigned, under which stubbed
    /// modules are imported too, [`Imported::Mixed`].
    fn mix(&mut self) {
        let under = |name: &str| {
            let prefix = format!("{name}.");
            let mut stubbed = self.imported_bindings.iter().filter(|b| b.python);
            stubbed.any(|b| !b.funcs.is_empty() && (b.name == name || b.name.starts_with(&prefix)))
        };
        let mixed: Vec<String> = self.py_names.iter().filter(|n| under(n)).cloned().collect();
        for name in mixed {
            self.bind_name(&name, Imported::Mixed(name.clone()));
        }
    }

    /// `from path import name [as name], ...`, the names in parentheses
    /// or not.
    fn import_from(&mut self) -> Result<Vec<Stmt>> {
        if self.at(&TokenKind::Dot) {
            let msg = "relative imports are not supported yet";
            return Err(error(self.tok(0).span, msg));
        }
        let path = self.path()?;
        if path.text() == FUTURE {
            return Err(error(path.span(), LATE_FUTURE));
        }
        self.expect(&TokenKind::Import)?;
        if path.text() == DATACLASSES {
            return self.import_dataclass();
        }
        if path.text() == COLLECTIONS {
            return self.import_collections();
        }
        if path.text() == FUNCTOOLS {
            return self.import_functools();
        }
        if CALLABLE_MODULES.contains(&path.text().as_str()) {
            return self.import_callable(path.text().as_str());
        }
        if self.at(&TokenKind::Star) {
            let msg = "`import *` is not supported; import the names you use";
            return Err(error(self.tok(0).span, msg));
        }
        let mut stmts = Vec::new();
        let module = self.import_module(&path, &mut stmts)?;
        let paren = self.eat(&TokenKind::LParen);
        loop {
            let name = self.expect_name("a name to import")?;
            let alias = match self.eat(&TokenKind::As) {
                true => self.binding_name("a name for it")?,
                false => self.check_bindable(name.clone())?,
            };
            self.py_names.retain(|n| *n != alias.name);
            stmts.extend(self.import_name(&module, &name, &alias)?);
            let more = self.eat(&TokenKind::Comma);
            if !more || (paren && self.at(&TokenKind::RParen)) {
                break;
            }
        }
        if paren {
            self.expect(&TokenKind::RParen)?;
        }
        self.mix();
        Ok(stmts)
    }

    /// The name after the `as` `ahead` tokens on now holds what that
    /// import names, not the module an earlier one assigned it.
    fn rebound(&mut self, module: &str, ahead: usize) {
        if let TokenKind::Name(alias) = &self.tok(ahead).kind {
            if alias != module {
                self.py_names.retain(|n| n != alias);
            }
        }
    }

    /// `from dataclasses import dataclass`, the one form (D132): it
    /// binds nothing a value can name, only the decorator.
    fn import_dataclass(&mut self) -> Result<Vec<Stmt>> {
        let name = self.expect_name("`dataclass`")?;
        if name.name != "dataclass" {
            let msg = format!(
                "`dataclasses.{}` is not supported yet; only `dataclass` is",
                name.name
            );
            return Err(error(name.span, msg));
        }
        if self.at(&TokenKind::As) || self.at(&TokenKind::Comma) {
            let msg = "only `from dataclasses import dataclass` is supported yet";
            return Err(error(self.tok(0).span, msg));
        }
        self.dataclass = true;
        Ok(Vec::new())
    }

    /// `from collections import defaultdict, Counter`, `as` allowed
    /// (D234): they bind types the parser desugars, no value.
    fn import_collections(&mut self) -> Result<Vec<Stmt>> {
        let paren = self.eat(&TokenKind::LParen);
        loop {
            let name = self.expect_name("`defaultdict` or `Counter`")?;
            let alias = match self.eat(&TokenKind::As) {
                true => self.binding_name("a name for it")?.name,
                false => name.name.clone(),
            };
            match name.name.as_str() {
                "defaultdict" => self.collections.default = Some(alias),
                "Counter" => self.collections.counter = Some(alias),
                other => {
                    let msg = format!("`collections.{other}` is not supported yet");
                    return Err(error(name.span, msg));
                }
            }
            let more = self.eat(&TokenKind::Comma);
            if !more || (paren && self.at(&TokenKind::RParen)) {
                break;
            }
        }
        if paren {
            self.expect(&TokenKind::RParen)?;
        }
        Ok(Vec::new())
    }

    /// `import functools [as NAME]` (D269): binds no value, only the
    /// decorator's spelling `@functools.cache`.
    fn import_functools_module(&mut self) -> Result<()> {
        let alias = match self.eat(&TokenKind::As) {
            true => self.binding_name("a name for the module")?.name,
            false => FUNCTOOLS.to_string(),
        };
        self.functools = Some(alias);
        Ok(())
    }

    /// `from functools import cache [as NAME]` (D269): binds the
    /// decorator, no value. Any other name is a named error.
    fn import_functools(&mut self) -> Result<Vec<Stmt>> {
        let paren = self.eat(&TokenKind::LParen);
        loop {
            let name = self.expect_name("`cache`")?;
            let alias = match self.eat(&TokenKind::As) {
                true => self.binding_name("a name for it")?.name,
                false => name.name.clone(),
            };
            if name.name != "cache" {
                return Err(error(name.span, super::cache::unsupported(&name.name)));
            }
            self.cache = Some(alias);
            let more = self.eat(&TokenKind::Comma);
            if !more || (paren && self.at(&TokenKind::RParen)) {
                break;
            }
        }
        if paren {
            self.expect(&TokenKind::RParen)?;
        }
        Ok(Vec::new())
    }

    /// `from collections.abc import Callable [as NAME]`, or the same from
    /// `typing` (D189): it binds a type, no value. `Iterator` (D297) comes
    /// the same way, alone or after a comma; `Generator` and `Iterable` are
    /// named refusals.
    fn import_callable(&mut self, module: &str) -> Result<Vec<Stmt>> {
        loop {
            let name = self.expect_name("`Callable` or `Iterator`")?;
            let bound = match self.eat(&TokenKind::As) {
                true => self.binding_name("a name for it")?.name,
                false => name.name.clone(),
            };
            match name.name.as_str() {
                "Callable" => self.callable = Some(bound),
                "Iterator" => self.iterator = Some(bound),
                "Generator" | "Iterable" => {
                    let msg = format!(
                        "`{}` is not supported yet; write `Iterator[T]`",
                        name.name
                    );
                    return Err(error(name.span, msg));
                }
                other => {
                    let msg = format!(
                        "`{module}.{other}` is not supported yet; only `Callable` and `Iterator` are"
                    );
                    return Err(error(name.span, msg));
                }
            }
            if !self.eat(&TokenKind::Comma) {
                return Ok(Vec::new());
            }
        }
    }

    /// `NAME ('.' NAME)*`.
    fn path(&mut self) -> Result<Path> {
        let mut parts = vec![self.expect_name("a module name")?];
        while self.eat(&TokenKind::Dot) {
            parts.push(self.expect_name("a module name")?);
        }
        Ok(Path { parts })
    }

    /// The module `path` names, recorded as imported; a standard one's
    /// variables are bound into `stmts` from their initializers.
    fn import_module(&mut self, path: &Path, stmts: &mut Vec<Stmt>) -> Result<Module<'a>> {
        let text = path.text();
        let first = &path.parts[0];
        let whole = Ident {
            name: text.clone(),
            span: path.span(),
        };
        if let Some(binding) = self.import_binding(&whole)? {
            // Python runs a stubbed module at its `import`, as any other.
            if binding.python && !binding.funcs.is_empty() {
                stmts.push(import_only(&text, path.span()));
            }
            return Ok(match binding.funcs.is_empty() {
                true => Module::Dyn(text),
                false => Module::Binding(binding),
            });
        }
        if let Some(local) = self.local(&text) {
            return Ok(Module::Local(local));
        }
        if self.is_package(&text) {
            return Ok(Module::Package(text));
        }
        let Some(module) = stdlib::module(&first.name) else {
            return Err(error(first.span, stdlib::not_found(&first.name)));
        };
        if text != module.name && !module.continues(&text) {
            let msg = format!(
                "`{text}` is not a module; the `{}` names are: {}",
                module.name,
                module.names().join(", ")
            );
            return Err(error(path.span(), msg));
        }
        stmts.extend(self.initialize(module, path.span()));
        Ok(Module::Std(module, text))
    }

    /// What `import` of the unstubbed Python module `full` binds: its
    /// `as` name to it, or else its first name to the top package, once
    /// the whole path is imported, as CPython does.
    fn bind_python(&mut self, path: &Path, full: &str, stmts: &mut Vec<Stmt>) -> Result<()> {
        let span = path.span();
        if self.eat(&TokenKind::As) {
            let alias = self.binding_name("a name for the module")?;
            stmts.push(assign(&alias.name, python_import(full, span), span));
            return Ok(());
        }
        let top = &path.parts[0].name;
        if top != full {
            let whole = StmtKind::Expr(python_import(full, span));
            stmts.push(Stmt { kind: whole, span });
        }
        stmts.push(assign(top, python_import(top, span), span));
        self.py_names.push(top.clone());
        Ok(())
    }

    /// The assignments that initialize `module`'s variables, unless an
    /// import of it has already: every importer shares them (D83).
    fn initialize(&mut self, module: &'static ModuleDef, span: Span) -> Vec<Stmt> {
        if self.ready.contains(&module.name) {
            return Vec::new();
        }
        self.ready.push(module.name);
        let vars = module.vars.iter();
        vars.map(|(var, init)| bind(var, *init, span)).collect()
    }

    /// The local module `path`, recorded as imported here, if the
    /// program has one.
    fn local(&mut self, path: &str) -> Option<&'a LocalModule> {
        let local = self.locals.iter().find(|m| m.name == path)?;
        if !self.imported_locals.iter().any(|m| m.name == path) {
            self.imported_locals.push(local);
        }
        Some(local)
    }

    /// Whether `path` is a directory of local modules: one imported as
    /// a package, or holding some module of the program.
    fn is_package(&self, path: &str) -> bool {
        let prefix = format!("{path}.");
        let within = |name: &str| name.starts_with(&prefix);
        let imported = self.packages.iter().any(|p| p == path || within(p));
        let stubbed = self.bindings.iter().any(|b| b.python && within(&b.name));
        imported || stubbed || self.locals.iter().any(|m| within(&m.name))
    }

    /// `name as alias` from `module`: a submodule or function is bound
    /// as a name; a variable is copied into a global (D83).
    fn import_name(
        &mut self,
        module: &Module<'a>,
        name: &Ident,
        alias: &Ident,
    ) -> Result<Vec<Stmt>> {
        let path = format!("{}.{}", module_path(module), name.name);
        if let Some(stmts) = self.stubbed_submodule(module, &path, name, alias)? {
            return Ok(stmts);
        }
        let found = match module {
            Module::Std(m, _) => from_std(m, &path, name)?,
            Module::Local(m) => from_local(m, &path, name)?,
            Module::Package(p) => Some(self.package_member(p, &path, name)?),
            Module::Binding(b) => Some(from_binding(b, &path, name)?),
            Module::Dyn(full) => {
                let got = python_import(&format!("{full}:{}", name.name), name.span);
                return Ok(vec![assign(&alias.name, got, name.span)]);
            }
        };
        let Some(imported) = found else {
            return Ok(vec![assign(
                &alias.name,
                name_expr(&path, name.span),
                name.span,
            )]);
        };
        // A stubbed module found as a package's member runs here too.
        let runs = matches!(&imported, Imported::Module(Module::Binding(b)) if b.python);
        let runs = runs && matches!(module, Module::Package(_));
        let mut stmts: Vec<Stmt> = runs
            .then(|| import_only(&path, name.span))
            .into_iter()
            .collect();
        let imported = match (module, imported) {
            (Module::Binding(b), Imported::Func(f)) if b.python => {
                let site = name.span.start;
                let kept = crate::ast::pinned_name(&name.name, site);
                stmts.push(import_only(&format!("{}:{kept}", b.name), name.span));
                Imported::Pinned(f, site)
            }
            (_, imported) => imported,
        };
        self.bind_name(&alias.name, imported);
        Ok(stmts)
    }

    /// `from p import s` of the stubbed module `p.s`, `p` a Python
    /// module: `s` is bound as `import p.s` binds it, unless `p` holds
    /// another `s`, which the helper refuses (D295).
    fn stubbed_submodule(
        &mut self,
        module: &Module<'a>,
        path: &str,
        name: &Ident,
        alias: &Ident,
    ) -> Result<Option<Vec<Stmt>>> {
        let package = match module {
            Module::Dyn(p) => p,
            Module::Binding(b) if b.python && !b.funcs.iter().any(|f| f.name.name == path) => {
                &b.name
            }
            _ => return Ok(None),
        };
        let stubbed = |b: &&Binding| b.python && b.name == path && !b.funcs.is_empty();
        if !self.bindings.iter().any(|b| stubbed(&b)) {
            return Ok(None);
        }
        let whole = Ident {
            name: path.to_string(),
            span: name.span,
        };
        let Some(binding) = self.import_binding(&whole)? else {
            return Ok(None);
        };
        let check = import_only(&format!("{package}:{}?", name.name), name.span);
        self.bind_name(&alias.name, Imported::Module(Module::Binding(binding)));
        Ok(Some(vec![check, import_only(path, name.span)]))
    }

    /// `path`, a module or package in the package `p`.
    fn package_member(&mut self, p: &str, path: &str, name: &Ident) -> Result<Imported<'a>> {
        if let Some(local) = self.local(path) {
            return Ok(Imported::Module(Module::Local(local)));
        }
        if self.is_package(path) {
            return Ok(Imported::Module(Module::Package(path.to_string())));
        }
        let whole = Ident {
            name: path.to_string(),
            span: name.span,
        };
        if let Some(binding) = self.import_binding(&whole)? {
            return Ok(Imported::Module(Module::Binding(binding)));
        }
        let msg = format!("package `{p}` has no module `{}`", name.name);
        Err(error(name.span, msg))
    }

    fn bind_name(&mut self, name: &str, imported: Imported<'a>) {
        self.imports.retain(|(n, _)| n != name);
        self.imports.push((name.to_string(), imported));
    }

    /// What the imported name `name` stands for, if an import bound it.
    pub(super) fn imported(&self, name: &str) -> Option<&Imported<'a>> {
        self.imports.iter().find(|(n, _)| n == name).map(|(_, i)| i)
    }

    /// The use of an imported name (already consumed at `first`): a
    /// module's name as one dotted name, or a function's.
    pub(super) fn imported_expr(&mut self, imported: Imported<'a>, first: Span) -> Result<Expr> {
        let module = match imported {
            Imported::Func(path) => return self.func_name(&path, first),
            Imported::Pinned(path, site) => {
                self.py_pinned.insert(first.start, site);
                return Ok(name_expr(&path, first));
            }
            Imported::Module(module) => module,
            Imported::Mixed(name) => return self.mixed_expr(name, first),
        };
        match module {
            Module::Std(module, path) => self.module_name(module, path, first),
            Module::Local(local) => self.local_name(local, first),
            Module::Package(path) => self.package_name(path, first),
            Module::Binding(binding) => self.binding_func(binding, first),
            // Never bound: `bind_python` assigns a variable instead.
            Module::Dyn(path) => Ok(name_expr(&path, first)),
        }
    }

    /// After a [`Imported::Mixed`] name (already consumed at `first`): a
    /// stubbed function spelled in full, or else the `dyn` the name holds.
    fn mixed_expr(&mut self, name: String, first: Span) -> Result<Expr> {
        let mut path = name.clone();
        let mut ahead = 0;
        let mut found = None;
        while self.tok(ahead).kind == TokenKind::Dot {
            let TokenKind::Name(attr) = &self.tok(ahead + 1).kind else {
                break;
            };
            let next = format!("{path}.{attr}");
            let mut stubbed = self.imported_bindings.iter().copied().filter(|b| b.python);
            let holds =
                |b: &&Binding| b.name == path && b.funcs.iter().any(|f| f.name.name == next);
            if let Some(b) = stubbed.find(holds) {
                found = Some((ahead, b));
            }
            path = next;
            ahead += 2;
        }
        let Some((ahead, binding)) = found else {
            return Ok(name_expr(&name, first));
        };
        for _ in 0..ahead {
            self.bump();
        }
        self.binding_func(binding, first)
    }

    /// A function's qualified name; a hash function with its required
    /// method (M6a).
    fn func_name(&mut self, path: &str, span: Span) -> Result<Expr> {
        match StdFn::from_name(path).and_then(StdFn::chain) {
            Some(method) => self.chained(path, span, method),
            None => Ok(name_expr(path, span)),
        }
    }

    /// After the local module's name (already consumed at `first`), `.x`
    /// for one of its names: `a.x` as one name. A module is not a value
    /// (D83).
    fn local_name(&mut self, local: &LocalModule, first: Span) -> Result<Expr> {
        if !self.eat(&TokenKind::Dot) {
            let msg = format!(
                "`{}` is a module, not a value; use one of its names",
                local.name
            );
            return Err(error(first, msg));
        }
        let attr = self.expect_name("an attribute name")?;
        let span = first.merge(attr.span);
        if !local.names.contains(&attr.name) {
            let msg = format!("module `{}` has no `{}`", local.name, attr.name);
            return Err(error(span, msg));
        }
        Ok(name_expr(&format!("{}.{}", local.name, attr.name), span))
    }

    /// After a package's name (already consumed at `first`), the path to
    /// a module imported here, then one of its names: `a.b.f`.
    pub(super) fn package_name(&mut self, mut path: String, first: Span) -> Result<Expr> {
        let mut span = first;
        loop {
            if !self.eat(&TokenKind::Dot) {
                let msg = format!("`{path}` is a package, not a value; use one of its modules");
                return Err(error(span, msg));
            }
            let attr = self.expect_name("a module name")?;
            path = format!("{path}.{}", attr.name);
            span = span.merge(attr.span);
            let local = self
                .imported_locals
                .iter()
                .copied()
                .find(|m| m.name == path);
            if let Some(local) = local {
                return self.local_name(local, span);
            }
            let stubbed = self.imported_bindings.iter().copied();
            if let Some(stub) = stubbed.filter(|b| b.python).find(|b| b.name == path) {
                return self.binding_func(stub, span);
            }
            // A function of the stubbed package itself.
            let mut stubbed = self.imported_bindings.iter().filter(|b| b.python);
            if stubbed.any(|b| b.funcs.iter().any(|f| f.name.name == path)) {
                return Ok(name_expr(&path, span));
            }
            if !self.is_package(&path) {
                let msg = format!("module `{path}` is not imported here; write `import {path}`");
                return Err(error(span, msg));
            }
        }
    }

    /// After the standard module's name (already consumed at `first`),
    /// standing for `path`, its attributes up to an exposed name:
    /// `sys.argv` as one name.
    fn module_name(&mut self, module: &ModuleDef, mut path: String, first: Span) -> Result<Expr> {
        let mut span = first;
        loop {
            if !self.eat(&TokenKind::Dot) {
                let msg = format!(
                    "`{path}` is a module, not a value; use one of its names: {}",
                    module.names().join(", ")
                );
                return Err(error(span, msg));
            }
            let attr = self.expect_name("an attribute name")?;
            path = format!("{path}.{}", attr.name);
            span = span.merge(attr.span);
            if module.exposes(&path) {
                return self.func_name(&path, span);
            }
            if !module.continues(&path) {
                let msg = format!(
                    "`{path}` is not supported; the `{}` names are: {}",
                    module.name,
                    module.names().join(", ")
                );
                return Err(error(span, msg));
            }
        }
    }

    /// `f(args).method()`, which the call to `f` alone stands for: the
    /// object `f` returns is not a value yet.
    fn chained(&mut self, name: &str, span: Span, method: &str) -> Result<Expr> {
        let missing = || {
            format!(
                "`{name}(...)` is supported only as `{name}(...).{method}()` yet; \
                 its object is not a value"
            )
        };
        if !self.at(&TokenKind::LParen) {
            return Err(error(span, missing()));
        }
        let call = self.call(name_expr(name, span))?;
        let follows = self.eat(&TokenKind::Dot)
            && matches!(self.peek(), TokenKind::Name(n) if n == method)
            && self.tok(1).kind == TokenKind::LParen
            && self.tok(2).kind == TokenKind::RParen;
        if !follows {
            return Err(error(call.span, missing()));
        }
        for _ in 0..3 {
            self.bump();
        }
        Ok(Expr {
            span: self.span_from(call.span),
            ..call
        })
    }

    /// The type `name` (already consumed at `first`) names: a record
    /// `from` imported, or a module's `a.P`, by its qualified name
    /// (D136); any other name as written.
    pub(super) fn imported_type(&mut self, name: String, first: Span) -> Result<String> {
        let Some(imported) = self.imported(&name).cloned() else {
            return Ok(name);
        };
        let expr = self.imported_expr(imported, first)?;
        match expr.kind {
            ExprKind::Name(path) => Ok(path),
            _ => Ok(name),
        }
    }

    /// A name a statement binds: not one an import bound.
    pub(super) fn binding_name(&mut self, what: &str) -> Result<Ident> {
        let name = self.expect_name(what)?;
        self.check_bindable(name)
    }

    /// `name`, unless an import bound it: a module, package, binding or
    /// function `from` bound is not a value to rebind.
    fn check_bindable(&self, name: Ident) -> Result<Ident> {
        let kind = match self.imported(&name.name) {
            None => return Ok(name),
            Some(Imported::Func(_) | Imported::Pinned(..)) => "function",
            Some(Imported::Module(Module::Package(_))) => "package",
            Some(Imported::Module(Module::Binding(_))) => "Rust binding",
            Some(Imported::Module(_) | Imported::Mixed(_)) => "module",
        };
        let msg = format!(
            "`{}` names an imported {kind}; choose another name",
            name.name
        );
        Err(error(name.span, msg))
    }
}

/// What `import path` binds its first name to: the top module or
/// package. `concurrent` alone has no names, so it is imported as
/// `concurrent.futures` (M6c).
fn top<'a>(path: &Path, module: Module<'a>) -> Result<Module<'a>> {
    let first = &path.parts[0];
    let dotted = path.parts.len() > 1;
    match module {
        Module::Std(m, _) => {
            let (top, sub) = stdlib::DOTTED_IMPORT;
            if m.name == top && !dotted {
                let msg = format!("write `import {top}.{sub}`: `{top}` alone has no names");
                return Err(error(first.span, msg));
            }
            Ok(Module::Std(m, m.name.to_string()))
        }
        Module::Local(_) | Module::Package(_) if dotted => Ok(Module::Package(first.name.clone())),
        Module::Binding(b) if dotted && b.python => Ok(Module::Package(first.name.clone())),
        other => Ok(other),
    }
}

/// The dotted path of `module`.
fn module_path(module: &Module<'_>) -> String {
    match module {
        Module::Std(_, p) | Module::Package(p) => p.clone(),
        Module::Local(m) => m.name.clone(),
        Module::Binding(b) => b.name.clone(),
        Module::Dyn(p) => p.clone(),
    }
}

/// `path`, a name of the standard module `m`: `None` for a variable.
fn from_std<'a>(m: &'static ModuleDef, path: &str, name: &Ident) -> Result<Option<Imported<'a>>> {
    if m.vars.iter().any(|(v, _)| *v == path) {
        return Ok(None);
    }
    if m.exposes(path) {
        return Ok(Some(Imported::Func(path.to_string())));
    }
    if m.continues(path) {
        return Ok(Some(Imported::Module(Module::Std(m, path.to_string()))));
    }
    let msg = format!(
        "`{path}` is not supported; the `{}` names are: {}",
        m.name,
        m.names().join(", ")
    );
    Err(error(name.span, msg))
}

/// `path`, a name of the local module `m`: `None` for a variable.
fn from_local<'a>(m: &LocalModule, path: &str, name: &Ident) -> Result<Option<Imported<'a>>> {
    if m.defs.contains(&name.name) {
        return Ok(Some(Imported::Func(path.to_string())));
    }
    if m.names.contains(&name.name) {
        return Ok(None);
    }
    let msg = format!("module `{}` has no `{}`", m.name, name.name);
    Err(error(name.span, msg))
}

/// `path`, a function of the binding `b` (M6b).
fn from_binding<'a>(b: &Binding, path: &str, name: &Ident) -> Result<Imported<'a>> {
    if b.funcs.iter().any(|f| f.name.name == path) {
        return Ok(Imported::Func(path.to_string()));
    }
    let msg = format!("the stub for `{}` has no `{}`", b.name, name.name);
    Err(error(name.span, msg))
}

/// `var = init()`, at `span`.
fn bind(var: &str, init: StdFn, span: Span) -> Stmt {
    let call = Expr {
        kind: ExprKind::Call {
            func: Box::new(name_expr(init.name(), span)),
            args: Vec::new(),
        },
        span,
    };
    assign(var, call, span)
}

/// `var = value`: a module variable's initializer, or a variable `from`
/// copies into a global, holding the same object (D83).
fn assign(var: &str, value: Expr, span: Span) -> Stmt {
    let target = Target {
        kind: TargetKind::Name(var.to_string()),
        span,
    };
    Stmt {
        kind: StmtKind::Assign { target, value },
        span,
    }
}

/// The call an unstubbed Python import evaluates (D243).
/// The statement that imports the Python module `what`, binding nothing.
fn import_only(what: &str, span: Span) -> Stmt {
    let kind = StmtKind::Expr(python_import(what, span));
    Stmt { kind, span }
}

fn python_import(what: &str, span: Span) -> Expr {
    let expr = |kind| Expr { kind, span };
    let what = Arg {
        name: None,
        value: expr(ExprKind::Str(what.to_string())),
        span,
    };
    expr(ExprKind::Call {
        func: Box::new(name_expr(PY_IMPORT, span)),
        args: vec![what],
    })
}

fn name_expr(name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Name(name.to_string()),
        span,
    }
}

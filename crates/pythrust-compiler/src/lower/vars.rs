//! Variables: Python's local-name rule, and run-time boundness.
//!
//! A variable read before any assignment reached it is an error in
//! Python (`UnboundLocalError` in a function, `NameError` at module
//! level), so each named local that might be read unbound carries a
//! `Bool` flag, false on entry and set by every assignment, checked on
//! reads that are not known to follow an assignment.

use crate::diag::{DiagKind, Diagnostic, Result};
use crate::ir::{CmpOp, Inst, LocalId, Operand, Rvalue, Term, Ty};
use crate::span::Span;

use super::{unsupported, FnBuilder, Hint, Hints};

/// A named local. `flag` is `None` for parameters no handler unbinds,
/// which are always bound.
#[derive(Debug, Clone, Copy)]
pub(super) struct Var {
    pub(super) local: LocalId,
    pub(super) flag: Option<LocalId>,
    /// `Some` when `local` is the box the variable lives in: a list of at
    /// most one item, empty while the variable is unbound (step 6-3c,
    /// D224). `flag` is then `None`.
    pub(super) boxed: Option<Origin>,
}

/// Where a boxed variable's box came from, which decides the text of the
/// error an empty read stops with, as in `interp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    /// This function made it: its own local.
    Own,
    /// It came in as a capture: free here.
    Captured,
}

impl FnBuilder<'_, '_> {
    /// Reads variable `name`, failing at `span` if it is unbound.
    pub(super) fn read(&mut self, name: &str, span: Span) -> Result<Operand> {
        if self.defined.is_none() && !self.scope.contains(name) && self.cx.is_shared(name) {
            return self.read_global(name, span);
        }
        if !self.names.contains_key(name) && !self.scope.contains(name) {
            if let Some(def) = self.cx.defs.get(name).copied() {
                return self.func_ref(def, span);
            }
        }
        if let Some(Hint::Unbound) = self.hints.get(name) {
            // Never assigned by code that completes: the read fails.
            let message = self.unbound_message(name);
            self.jump_away(Term::Fail(runtime(span, &message)));
            return Err(self.diverge(span));
        }
        let var = self.var(name, span)?;
        if let Some(origin) = var.boxed {
            return self.cell_get(var.local, origin, name, span);
        }
        let v = Operand::Local(var.local);
        let Some(flag) = var.flag else {
            return self.narrow(v, span);
        };
        let known = self.known_bound(var.local);
        if !known {
            let unbound = Rvalue::Cmp(CmpOp::Eq, Operand::Local(flag), Operand::Bool(false));
            let message = self.unbound_message(name);
            self.fail_if(unbound, span, &message);
            self.block_bound.insert(var.local);
        }
        self.narrow(v, span)
    }

    /// Whether local `l` is bound wherever control is now, so that a
    /// read of it need not test its flag.
    fn known_bound(&self, l: LocalId) -> bool {
        self.always_bound.contains(&l)
            || self.block_bound.contains(&l)
            || self.stmt_bound.contains(&l)
            || self.body_bound.contains(&l)
    }

    /// Whether [`FnBuilder::read`] of `name` here is only the use of a
    /// local: it tests nothing and cannot stop the program. Not so for
    /// a module variable read from a function, a variable in a cell, a
    /// name never bound, or a local not known bound on every path here,
    /// each of which a read checks first.
    pub(super) fn reads_freely(&self, name: &str) -> bool {
        if self.defined.is_none() && !self.scope.contains(name) && self.cx.is_shared(name) {
            return false;
        }
        if let Some(Hint::Unbound) = self.hints.get(name) {
            return false;
        }
        let Some(var) = self.names.get(name) else {
            return false;
        };
        let known = self.known_bound(var.local);
        var.boxed.is_none() && (var.flag.is_none() || known)
    }

    /// Assigns `value` to `name` and marks it bound from here on; a
    /// string's old value is released. The
    /// value must have the variable's type: the IR is typed, and a
    /// mismatch (inference and lowering disagreeing) is refused here
    /// rather than miscompiled.
    pub(super) fn write(&mut self, name: &str, value: Operand, span: Span) -> Result<()> {
        let var = self.var_of(name, span, Some(self.ty(value)))?;
        if var.boxed.is_some() {
            return self.cell_set(var.local, value, name, span);
        }
        let value = self.fit(value, self.locals[var.local.0], span);
        if self.ty(value) != self.locals[var.local.0] {
            let what = format!("assigning `{name}` a value of another type than inferred");
            return Err(unsupported(span, &what));
        }
        if let Some(flag) = var.flag {
            self.assign(flag, Rvalue::Use(Operand::Bool(true)), span);
        }
        // A handler's name is unbound again when it ends.
        if self.cur.0 == 0 && !self.caught.contains(name) {
            self.always_bound.insert(var.local);
        }
        self.block_bound.insert(var.local);
        if !self.ty(value).is_rc() {
            self.assign(var.local, Rvalue::Use(value), span);
        } else {
            // Owned first: `value` may be this variable.
            let owned = self.own(value, span);
            self.emit(Inst::Release(var.local));
            self.move_into(var.local, owned, span);
        }
        self.mirror_write(name, Operand::Local(var.local), span)
    }

    fn unbound_message(&self, name: &str) -> String {
        match self.defined {
            Some(_) => format!("NameError: name '{name}' is not defined"),
            None => format!(
                "UnboundLocalError: cannot access local variable '{name}' where it is not associated with a value"
            ),
        }
    }

    /// The variable `name`, created on first use with the type of the
    /// node at `span`, and its flag cleared in the entry block.
    fn var(&mut self, name: &str, span: Span) -> Result<Var> {
        self.var_of(name, span, None)
    }

    /// [`var`](Self::var), for an assignment of a `value` of that type:
    /// a live value types a variable live code has not typed yet.
    fn var_of(&mut self, name: &str, span: Span, value: Option<Ty>) -> Result<Var> {
        if let Some(var) = self.names.get(name) {
            return Ok(*var);
        }
        if !self.scope.contains(name) {
            let what = format!("reading `{name}`, a global, from a function");
            return Err(unsupported(span, &what));
        }
        let node = self.node_type(span)?;
        match self.hints.get(name).copied() {
            Some(Hint::Typed(ty)) => {
                // As the assignment that gave it would have, bind what it
                // decides (an element type), for the code before it.
                super::bind(node, ty, &self.cx.seqs, &mut self.subst);
                return Ok(self.new_var(name, ty, span));
            }
            Some(Hint::Unbound) => {
                return Err(super::internal(span, "assigning a variable never assigned"))
            }
            None => {}
        }
        let ty = match (self.settled_ty_at(span)?, value) {
            (Some(ty), _) => ty,
            (None, Some(ty)) => {
                super::bind(node, ty, &self.cx.seqs, &mut self.subst);
                ty
            }
            (None, None) => {
                // Live code may type it later; typing it now from code
                // that never runs could reject that code.
                self.pending.push(name.to_string());
                self.stuck = true;
                return Err(unsupported(span, "a variable typed only by later code"));
            }
        };
        Ok(self.new_var(name, ty, span))
    }

    /// Hints for the variables first met untyped: the types live code
    /// gave them since; if it gave none and the body otherwise lowered
    /// (`lowered`), that they are never assigned. `None` if no variable
    /// was met untyped, or the body's own error stands.
    pub(super) fn pending_hints(&self, lowered: bool) -> Option<Hints> {
        if self.pending.is_empty() {
            return None;
        }
        let typed: Hints = self
            .pending
            .iter()
            .filter_map(|name| {
                let var = self.names.get(name)?;
                Some((name.clone(), Hint::Typed(self.locals[var.local.0])))
            })
            .collect();
        if !typed.is_empty() {
            return Some(typed);
        }
        if !lowered {
            return None;
        }
        let unbound = self.pending.iter().map(|n| (n.clone(), Hint::Unbound));
        Some(unbound.collect())
    }

    /// Creates variable `name` of type `ty` unless it exists: for a loop
    /// target whose type lowering knows better than generic inference.
    pub(super) fn declare(&mut self, name: &str, ty: Ty, span: Span) {
        if !self.names.contains_key(name) {
            self.new_var(name, ty, span);
        }
    }

    /// A new variable, its flag cleared in the entry block.
    fn new_var(&mut self, name: &str, ty: Ty, span: Span) -> Var {
        if let Some(origin) = self.boxed.get(name).copied() {
            return self.new_box(name, ty, origin, span);
        }
        let local = self.new_local(ty);
        let var = Var {
            local,
            flag: Some(self.flag(false, span)),
            boxed: None,
        };
        self.names.insert(name.to_string(), var);
        var
    }

    /// A new boundness flag, set to `bound` first thing in the entry
    /// block.
    pub(super) fn flag(&mut self, bound: bool, span: Span) -> LocalId {
        let flag = self.new_local(Ty::Bool);
        let set = Inst::Assign {
            dest: flag,
            value: Rvalue::Use(Operand::Bool(bound)),
            span,
        };
        self.blocks[0].insts.insert(0, set);
        flag
    }

    /// Fails with `message` at `span` when the `Bool` `test` holds.
    pub(super) fn fail_if(&mut self, test: Rvalue, span: Span, message: &str) {
        let cond = self.temp(Ty::Bool, test, span);
        let (fail, ok) = (self.new_block(), self.new_block());
        self.terminate(Term::Branch {
            cond,
            then: fail,
            orelse: ok,
        });
        self.switch_to(fail);
        self.terminate(Term::Fail(runtime(span, message)));
        self.switch_to(ok);
    }
}

pub(super) fn runtime(span: Span, message: &str) -> Diagnostic {
    Diagnostic {
        span,
        message: message.to_string(),
        kind: DiagKind::Runtime,
    }
}

impl FnBuilder<'_, '_> {
    /// Marks the names of `f` that live in cells: the captures it was
    /// handed a cell for, and the names it hands out as `<cell>(x)`.
    pub(super) fn box_names(&mut self, f: &crate::ast::FuncDef) {
        let name = &f.name.name;
        let cells = &self.cx.cells;
        let captured = cells.captured.get(name).into_iter().flatten();
        let captured: Vec<String> = captured
            .filter_map(|k| f.params.get(*k))
            .map(|p| p.name.name.clone())
            .collect();
        let owned: Vec<String> = cells
            .owned
            .get(name)
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        self.boxed
            .extend(owned.into_iter().map(|n| (n, Origin::Own)));
        self.boxed
            .extend(captured.into_iter().map(|n| (n, Origin::Captured)));
    }

    /// The box variable `name` lives in, made on first use.
    pub(super) fn cell_of(&mut self, name: &str, span: Span) -> Result<LocalId> {
        let var = self.var(name, span)?;
        match var.boxed {
            Some(_) => Ok(var.local),
            None => Err(super::internal(span, "a cell of a name that is not boxed")),
        }
    }

    /// Binds parameter `name`, in local `id`, as a boxed variable: a
    /// capture is the box already; one the function owns goes in a new
    /// box on entry.
    pub(super) fn box_param(&mut self, name: &str, id: LocalId, origin: Origin, span: Span) {
        if origin == Origin::Captured {
            let var = Var {
                local: id,
                flag: None,
                boxed: Some(origin),
            };
            self.names.insert(name.to_string(), var);
            return;
        }
        let ty = self.locals[id.0];
        let var = self.new_box(name, ty, origin, span);
        let list = Operand::Local(var.local);
        self.emit(Inst::Append {
            list,
            value: Operand::Local(id),
            span,
        });
    }

    /// A new, empty box for `name` holding a `ty`, made first thing on
    /// entry: one per activation of the function.
    fn new_box(&mut self, name: &str, ty: Ty, origin: Origin, span: Span) -> Var {
        let list = self.cx.seqs.list(ty);
        let local = self.new_local(list);
        let make = Inst::Assign {
            dest: local,
            value: Rvalue::NewSeq(Vec::new()),
            span,
        };
        self.blocks[0].insts.insert(0, make);
        let var = Var {
            local,
            flag: None,
            boxed: Some(origin),
        };
        self.names.insert(name.to_string(), var);
        var
    }

    /// The type a box holds.
    fn boxed_ty(&self, cell: LocalId, span: Span) -> Result<Ty> {
        let ty = self.locals[cell.0];
        self.cx
            .seqs
            .elem(ty)
            .ok_or_else(|| super::internal(span, "a cell that is no box"))
    }

    /// The `Bool` that is true while the box is empty.
    fn cell_empty(&mut self, cell: LocalId, span: Span) -> Operand {
        let n = self.temp(Ty::Int, Rvalue::Len(Operand::Local(cell)), span);
        self.temp(Ty::Bool, Rvalue::Cmp(CmpOp::Eq, n, Operand::Int(0)), span)
    }

    /// Reads a boxed variable, stopping if it is unbound.
    fn cell_get(
        &mut self,
        cell: LocalId,
        origin: Origin,
        name: &str,
        span: Span,
    ) -> Result<Operand> {
        let elem = self.boxed_ty(cell, span)?;
        let empty = self.cell_empty(cell, span);
        let message = match origin {
            Origin::Own => self.unbound_message(name),
            Origin::Captured => format!(
                "NameError: cannot access free variable '{name}' where it is not associated with a value in enclosing scope"
            ),
        };
        let test = Rvalue::Use(empty);
        self.fail_if(test, span, &message);
        Ok(self.temp(
            elem,
            Rvalue::Index(Operand::Local(cell), Operand::Int(0)),
            span,
        ))
    }

    /// Stores `value` in a boxed variable.
    fn cell_set(&mut self, cell: LocalId, value: Operand, name: &str, span: Span) -> Result<()> {
        let elem = self.boxed_ty(cell, span)?;
        let value = self.fit(value, elem, span);
        if self.ty(value) != elem {
            let what = format!("assigning `{name}` a value of another type than inferred");
            return Err(unsupported(span, &what));
        }
        let list = Operand::Local(cell);
        let empty = self.cell_empty(cell, span);
        self.either(
            empty,
            |b| b.emit(Inst::Append { list, value, span }),
            |b| {
                b.emit(Inst::SetItem {
                    list,
                    index: Operand::Int(0),
                    value,
                    span,
                })
            },
        );
        Ok(())
    }

    /// Empties a boxed variable: `del`, or a handler's name ending.
    pub(super) fn cell_clear(&mut self, cell: LocalId, span: Span) {
        let empty = self.cell_empty(cell, span);
        let list = Operand::Local(cell);
        self.either(
            empty,
            |_| {},
            |b| {
                b.emit(Inst::Remove {
                    list,
                    index: Operand::Int(0),
                    span,
                })
            },
        );
    }
}

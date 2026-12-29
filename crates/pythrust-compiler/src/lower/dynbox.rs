//! `dyn` (D280, D281): boxing a value that flows into one, and the check
//! a written type makes as it takes the value out again (D277).

use crate::ir::{
    dyn_mismatch, dyn_tag, BlockId, CmpOp, Operand, PyOp, Rvalue, Term, Ty, DYN_TYPES, PY_TAG,
};
use crate::span::Span;

use super::vars::runtime;
use super::FnBuilder;

impl FnBuilder<'_, '_> {
    /// `v` as a `dyn`. A `v` no `dyn` holds is returned as is, for the
    /// caller's own type check.
    pub(super) fn boxed(&mut self, v: Operand, span: Span) -> Operand {
        let ty = self.ty(v);
        if dyn_tag(ty).is_some() {
            return self.temp(Ty::Dyn, Rvalue::Box(v), span);
        }
        match self.cx.seqs.present(ty) {
            Some(present) if dyn_tag(present).is_some() => self.boxed_opt(v, span),
            _ => v,
        }
    }

    fn boxed_opt(&mut self, v: Operand, span: Span) -> Operand {
        let dest = self.pooled(Ty::Dyn);
        let absent = self.is_none(v, span);
        let (none, present, end) = (self.new_block(), self.new_block(), self.new_block());
        self.terminate(Term::Branch {
            cond: absent,
            then: none,
            orelse: present,
        });
        self.switch_to(none);
        self.assign(dest, Rvalue::Box(Operand::None), span);
        self.terminate(Term::Goto(end));
        self.switch_to(present);
        let value = self.present(v, span);
        self.assign(dest, Rvalue::Box(value), span);
        self.terminate(Term::Goto(end));
        self.switch_to(end);
        Operand::Local(dest)
    }

    /// The value of the box `v` as type `want`, or a fault at `span` when
    /// it holds another type: the match is exact, and `T | None` takes
    /// `None` or `T`. A `want` no `dyn` converts to leaves `v` as is.
    pub(super) fn unboxed(&mut self, v: Operand, want: Ty, span: Span) -> Operand {
        let present = self.cx.seqs.present(want);
        let target = present.unwrap_or(want);
        if dyn_tag(target).is_none() {
            return v;
        }
        let tag = self.temp(Ty::Int, Rvalue::Field(v, 1), span);
        let dest = self.pooled(want);
        let end = self.new_block();
        let shown = match present {
            Some(_) => format!("{} | None", type_name(target)),
            None => type_name(target).to_string(),
        };
        for (ty, name) in DYN_TYPES {
            let taken = ty == target || (present.is_some() && ty == Ty::None);
            let (hit, miss) = (self.new_block(), self.new_block());
            let at = Operand::Int(dyn_tag(ty).unwrap_or_default());
            let is = self.temp(Ty::Bool, Rvalue::Cmp(CmpOp::Eq, tag, at), span);
            self.terminate(Term::Branch {
                cond: is,
                then: hit,
                orelse: miss,
            });
            self.switch_to(hit);
            if !taken {
                let msg = dyn_mismatch(&shown, name);
                self.terminate(Term::Fail(runtime(span, &msg)));
                self.switch_to(miss);
                continue;
            }
            let held = match ty {
                Ty::None => Operand::None,
                _ => self.temp(ty, Rvalue::Field(v, 0), span),
            };
            let held = self.fit(held, want, span);
            self.move_into(dest, held, span);
            self.terminate(Term::Goto(end));
            self.switch_to(miss);
        }
        if self.cx.imports_python() {
            let (object, other) = self.tagged(tag, PY_TAG, span);
            self.switch_to(object);
            let fault = Rvalue::Python(PyOp::Mismatch(shown), vec![v]);
            self.temp(Ty::None, fault, span);
            self.terminate(Term::Goto(other));
            self.switch_to(other);
        }
        // Every box has one of the tags above.
        self.terminate(Term::Fail(runtime(span, "a `dyn` of no known type")));
        self.switch_to(end);
        Operand::Local(dest)
    }

    /// Faults unless the box `v` holds a Python object, the only kind a
    /// `dyn` has members of (D280, D285).
    pub(super) fn require_object(&mut self, v: Operand, member: &str, span: Span) {
        let tag = self.temp(Ty::Int, Rvalue::Field(v, 1), span);
        let (object, mut other) = self.tagged(tag, PY_TAG, span);
        for (ty, name) in DYN_TYPES {
            self.switch_to(other);
            let (hit, miss) = self.tagged(tag, dyn_tag(ty).unwrap_or_default(), span);
            let msg =
                format!("AttributeError: `.{member}` of a `dyn` holding {name} is not supported");
            self.switch_to(hit);
            self.terminate(Term::Fail(runtime(span, &msg)));
            other = miss;
        }
        self.switch_to(other);
        self.terminate(Term::Fail(runtime(span, "a `dyn` of no known type")));
        self.switch_to(object);
    }

    /// Branches on `tag == at`, giving the block for each outcome.
    fn tagged(&mut self, tag: Operand, at: i64, span: Span) -> (BlockId, BlockId) {
        let is = self.temp(
            Ty::Bool,
            Rvalue::Cmp(CmpOp::Eq, tag, Operand::Int(at)),
            span,
        );
        let (hit, miss) = (self.new_block(), self.new_block());
        self.terminate(Term::Branch {
            cond: is,
            then: hit,
            orelse: miss,
        });
        (hit, miss)
    }

    /// `str(v)` of a box, as `print` shows it: a `str` as it is, a Python
    /// object as Python says, any other value as its `repr`.
    pub(super) fn dyn_str(&mut self, v: Operand, span: Span) -> Operand {
        let tag = self.temp(Ty::Int, Rvalue::Field(v, 1), span);
        let text = Operand::Int(dyn_tag(Ty::Str).unwrap_or_default());
        let is = self.temp(Ty::Bool, Rvalue::Cmp(CmpOp::Eq, tag, text), span);
        let dest = self.pooled(Ty::Str);
        let (held, shown, end) = (self.new_block(), self.new_block(), self.new_block());
        self.terminate(Term::Branch {
            cond: is,
            then: held,
            orelse: shown,
        });
        self.switch_to(held);
        let s = self.temp(Ty::Str, Rvalue::Field(v, 0), span);
        self.move_into(dest, s, span);
        self.terminate(Term::Goto(end));
        self.switch_to(shown);
        if self.cx.imports_python() {
            let (object, other) = self.tagged(tag, PY_TAG, span);
            self.switch_to(object);
            let s = self.temp(Ty::Str, Rvalue::Python(PyOp::Show, vec![v]), span);
            self.move_into(dest, s, span);
            self.terminate(Term::Goto(end));
            self.switch_to(other);
        }
        self.assign(dest, Rvalue::ToStr(v), span);
        self.terminate(Term::Goto(end));
        self.switch_to(end);
        Operand::Local(dest)
    }
}

fn type_name(ty: Ty) -> &'static str {
    DYN_TYPES
        .iter()
        .find(|(t, _)| *t == ty)
        .map_or("object", |(_, name)| name)
}

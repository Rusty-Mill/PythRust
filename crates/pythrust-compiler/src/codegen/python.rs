//! Calls into the runtime's Python bridge (M6e-3, D289,
//! `pythrust-rt/src/python.rs`).

use cranelift_codegen::ir::{types, InstBuilder, Value};

use super::seq::{byte, descriptor, from_slot};
use super::{backend, FnGen, Rt};
use crate::diag::Result;
use crate::ir::{LocalId, Operand, PyOp};
use crate::span::Span;

impl FnGen<'_, '_, '_> {
    /// `op` on `args`, its result into `dest`. A call that raises leaves
    /// its exception pending, which lowering checks next.
    pub(super) fn python(
        &mut self,
        op: &PyOp,
        args: &[Operand],
        dest: LocalId,
        span: Span,
    ) -> Result<Value> {
        let want = self.func.locals[dest.0];
        match (op, args) {
            (PyOp::Import, [module]) => {
                let module = self.operand(*module);
                let site = self.site(span)?;
                self.call_rt_value(Rt::PyImport, &[[module].as_slice(), &site].concat())
            }
            (PyOp::Attr(name) | PyOp::Bind(name), [object]) => {
                let object = self.operand(*object);
                let (name, len) = self.data(name.clone())?;
                let bind = i64::from(matches!(op, PyOp::Bind(_)));
                let bind = self.b.ins().iconst(types::I8, bind);
                let site = self.site(span)?;
                let args = [[object, name, len, bind].as_slice(), &site].concat();
                self.call_rt_value(Rt::PyAttr, &args)
            }
            (PyOp::Method(name), [object, rest @ ..]) => {
                let object = self.operand(*object);
                let (name, len) = self.data(name.clone())?;
                let passed = self.argument_tuple(rest)?;
                let site = self.site(span)?;
                let args = [[object, name, len, passed].as_slice(), &site].concat();
                let out = self.call_rt_value(Rt::PyMethod, &args)?;
                self.call_rt(Rt::SeqDec, &[passed]);
                Ok(out)
            }
            (PyOp::Function { name, raises }, []) => {
                let (name, len) = self.data(name.clone())?;
                let raises = self.b.ins().iconst(types::I8, i64::from(*raises));
                let site = self.site(span)?;
                let head = [name, len, raises];
                self.call_rt_value(Rt::PyFunction, &[head.as_slice(), &site].concat())
            }
            (PyOp::Call { name, raises }, [function, rest @ ..]) => {
                let function = self.operand(*function);
                let mut desc = String::new();
                descriptor(self.types, want, &mut desc)?;
                let (name, len) = self.data(name.clone())?;
                let (desc, desc_len) = self.data(desc)?;
                let passed = self.argument_tuple(rest)?;
                let raises = self.b.ins().iconst(types::I8, i64::from(*raises));
                let site = self.site(span)?;
                let head = [function, name, len, desc, desc_len, passed, raises];
                let slot = self.call_rt_value(Rt::PyCall, &[head.as_slice(), &site].concat())?;
                self.call_rt(Rt::SeqDec, &[passed]);
                let ty = self.cg.clif_ty(want);
                Ok(from_slot(&mut self.b, slot, ty))
            }
            (PyOp::Show, [object]) => {
                let object = self.operand(*object);
                let site = self.site(span)?;
                self.call_rt_value(Rt::PyShow, &[[object].as_slice(), &site].concat())
            }
            (PyOp::Mismatch(wanted), [object]) => {
                let object = self.operand(*object);
                let (wanted, len) = self.data(wanted.clone())?;
                let site = self.site(span)?;
                let args = [[object, wanted, len].as_slice(), &site].concat();
                self.call_rt(Rt::PyMismatch, &args);
                // Unreached: the call ends the program.
                Ok(self.b.ins().iconst(types::I8, 0))
            }
            _ => Err(backend(format!("{op:?} with {} operands", args.len()))),
        }
    }

    /// A new tuple holding `args`, which describes each by its own type.
    fn argument_tuple(&mut self, args: &[Operand]) -> Result<Value> {
        let mut desc = String::from("t");
        let count = byte(args.len(), "over 255 arguments into Python")?;
        desc.push(count);
        for a in args {
            descriptor(self.types, self.func.ty(*a), &mut desc)?;
        }
        let (desc, len) = self.data(desc)?;
        let n = i64::try_from(args.len()).map_err(|_| backend("too many arguments".into()))?;
        let n = self.b.ins().iconst(types::I64, n);
        let tuple = self.call_rt_value(Rt::SeqNew, &[desc, len, n])?;
        for a in args {
            let slot = self.slot(*a);
            self.call_rt(Rt::SeqPush, &[tuple, slot]);
        }
        Ok(tuple)
    }
}

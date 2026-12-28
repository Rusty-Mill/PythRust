//! Closures (step 6-3c, D207): a function value is a counted object, a
//! tuple whose slot 0 is the address of a thunk and whose other slots
//! are the captured values. A call through a value passes the object to
//! the thunk, which reads the captures out, as new references the def
//! takes (a def taken as a value never borrows a parameter), and calls
//! the def with them first.

use std::collections::BTreeMap;

use cranelift_codegen::ir::{
    types, AbiParam, InstBuilder, Signature, StackSlotData, StackSlotKind, Value,
};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId as ClifFunc, Linkage, Module};

use super::seq::{byte, descriptor, from_slot};
use super::{backend, module_err, Codegen, FnGen, Rt};
use crate::diag::Result;
use crate::ir::{FuncId, Inst, Operand, Program, Rvalue};

/// The thunk of a def taken as a value, and how many leading parameters
/// are captures.
pub(super) type Thunk = (ClifFunc, usize);

/// The defs made into function values, each with its capture count.
fn made(program: &Program) -> BTreeMap<FuncId, usize> {
    let insts = program
        .funcs
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts);
    insts
        .filter_map(|i| match i {
            Inst::Assign {
                value: Rvalue::MakeClosure(f, caps),
                ..
            } => Some((*f, caps.len())),
            _ => None,
        })
        .collect()
}

impl Codegen<'_> {
    /// The signature of a closure's thunk and of a call through a value:
    /// the context, the object, then the visible parameters.
    pub(super) fn closure_signature(
        &self,
        params: &[types::Type],
        ret: Option<types::Type>,
    ) -> Signature {
        let mut sig = self.module.make_signature();
        sig.params
            .extend([AbiParam::new(self.ptr), AbiParam::new(self.ptr)]);
        sig.params.extend(params.iter().map(|t| AbiParam::new(*t)));
        sig.returns.extend(ret.map(AbiParam::new));
        sig
    }

    /// Declares the thunk of each def made into a function value.
    pub(super) fn declare_closure_thunks(&mut self, program: &Program) -> Result<()> {
        for (f, n) in made(program) {
            let func = &program.funcs[f.0];
            let visible: Vec<types::Type> = func.params[n.min(func.params.len())..]
                .iter()
                .map(|p| self.clif_ty(func.locals[p.0]))
                .collect();
            let ret = (func.ret != crate::ir::Ty::None).then(|| self.clif_ty(func.ret));
            let sig = self.closure_signature(&visible, ret);
            let name = format!("pt_clo{}_{}", f.0, func.name);
            let id = self
                .module
                .declare_function(&name, Linkage::Local, &sig)
                .map_err(module_err)?;
            self.closures.insert(f, (id, n));
        }
        Ok(())
    }

    /// Defines each declared thunk.
    pub(super) fn define_closure_thunks(
        &mut self,
        program: &Program,
        ids: &[ClifFunc],
    ) -> Result<()> {
        let mut all: Vec<(FuncId, Thunk)> = self.closures.iter().map(|(f, t)| (*f, *t)).collect();
        all.sort();
        for (f, (thunk, n)) in all {
            let callee = *ids
                .get(f.0)
                .ok_or_else(|| backend("a closure of an unknown function".to_string()))?;
            let func = &program.funcs[f.0];
            let mut ctx = Context::new();
            let visible: Vec<types::Type> = func.params[n.min(func.params.len())..]
                .iter()
                .map(|p| self.clif_ty(func.locals[p.0]))
                .collect();
            let ret = (func.ret != crate::ir::Ty::None).then(|| self.clif_ty(func.ret));
            ctx.func.signature = self.closure_signature(&visible, ret);
            self.thunk_of(program, f, n, callee, &mut ctx)?;
            self.define_function(thunk, &mut ctx)?;
        }
        Ok(())
    }

    fn thunk_of(
        &mut self,
        program: &Program,
        f: FuncId,
        n: usize,
        callee: ClifFunc,
        ctx: &mut Context,
    ) -> Result<()> {
        let func = &program.funcs[f.0];
        let mut fctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let params = b.block_params(entry).to_vec();
        let (cx, env, rest) = match params.as_slice() {
            [cx, env, rest @ ..] => (*cx, *env, rest),
            _ => {
                return Err(backend(
                    "a closure thunk without its context and object".to_string(),
                ))
            }
        };
        let get = self.rt[Rt::SeqGet.symbol()];
        let get = self.module.declare_func_in_func(get, b.func);
        let mut args = vec![cx];
        for k in 0..n {
            let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 1, 0);
            let status = b.create_sized_stack_slot(data);
            let addr = b.ins().stack_addr(self.ptr, status, 0);
            let at = b.ins().iconst(types::I64, (k + 1) as i64);
            let call = b.ins().call(get, &[env, at, addr]);
            let slot = b.inst_results(call)[0];
            args.push(from_slot(
                &mut b,
                slot,
                self.clif_ty(func.locals[func.params[k].0]),
            ));
        }
        args.extend_from_slice(rest);
        let target = self.module.declare_func_in_func(callee, b.func);
        let call = b.ins().call(target, &args);
        let out: Vec<Value> = b.inst_results(call).to_vec();
        b.ins().return_(&out);
        b.seal_all_blocks();
        b.finalize(self.module.target_config());
        Ok(())
    }
}

impl FnGen<'_, '_, '_> {
    /// The function value of def `f` holding `caps`: a new counted tuple,
    /// the thunk's address first. Each capture gains a reference.
    pub(super) fn make_closure(&mut self, f: FuncId, caps: &[Operand]) -> Result<Value> {
        let (thunk, _) = *self
            .cg
            .closures
            .get(&f)
            .ok_or_else(|| backend("a closure without a thunk".to_string()))?;
        if caps.is_empty() {
            return self.static_closure(f, thunk);
        }
        let mut text = String::from("t");
        text.push(byte(caps.len() + 1, "a closure of over 126 captures")?);
        text.push('i');
        for c in caps {
            descriptor(self.types, self.func.ty(*c), &mut text)?;
        }
        let (desc, len) = self.data(text)?;
        let cap = self.b.ins().iconst(types::I64, (caps.len() + 1) as i64);
        let s = self.call_rt_value(Rt::SeqNew, &[desc, len, cap])?;
        let fref = self.cg.module.declare_func_in_func(thunk, self.b.func);
        let addr = self.b.ins().func_addr(self.cg.ptr, fref);
        self.call_rt(Rt::SeqPush, &[s, addr]);
        for c in caps {
            let v = self.slot(*c);
            self.call_rt(Rt::SeqPush, &[s, v]);
        }
        Ok(s)
    }

    /// The shared object of a def that captures nothing (D228): no
    /// allocation, one new reference to it.
    fn static_closure(&mut self, f: FuncId, thunk: cranelift_module::FuncId) -> Result<Value> {
        let cell = self.cg.static_cell(f)?;
        let gv = self.cg.module.declare_data_in_func(cell, self.b.func);
        let cell = self.b.ins().symbol_value(self.cg.ptr, gv);
        let (desc, len) = self.data("t\x01i".to_string())?;
        let fref = self.cg.module.declare_func_in_func(thunk, self.b.func);
        let addr = self.b.ins().func_addr(self.cg.ptr, fref);
        self.call_rt_value(Rt::StaticClosure, &[cell, desc, len, addr])
    }
}

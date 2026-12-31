//! Bounded, backend-private scalar return/unpack specialization (#806):
//! a function that returns a tuple of two to [`MAX_FIELDS`] ints, floats
//! and bools ([`scalars`]; two ints at first, any such tuple since
//! D359).
//!
//! The IR and its boxed functions remain intact. A private clone carries
//! only a proven return construction/copy chain in one scalar variable a
//! field. Callers use it only for an unnamed, single-definition call
//! temporary read exactly once per field, with no other use except
//! cleanup.

use std::collections::BTreeSet;

use cranelift_codegen::ir::{
    types, AbiParam, InstBuilder, MemFlagsData, StackSlotData, StackSlotKind, Value,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::Variable;
use cranelift_module::{Linkage, Module};

use super::{backend, module_err, Codegen, FnGen};
use crate::diag::Result;
use crate::ir::{Compound, Func, Inst, LocalId, Operand, Program, Rvalue, Term, Ty};

#[derive(Default)]
pub(super) struct Plan {
    pub returns: BTreeSet<LocalId>,
    pub calls: BTreeSet<LocalId>,
}

/// The most fields a tuple returned as scalars has.
pub(super) const MAX_FIELDS: usize = 4;

/// Whether a clone returns `fields` as its results. Two ints are two
/// results, which every target returns in registers. Cranelift refuses
/// more results than a target has registers for (three ints on
/// x86-64), so any other tuple is written through a pointer the caller
/// passes last, to a slot in its own frame ([`FnGen::scalar_call`]).
pub(super) fn in_results(fields: &[Ty]) -> bool {
    fields == [Ty::Int, Ty::Int]
}

/// The field types of `ty` when it is a tuple a clone returns as
/// scalars: two to [`MAX_FIELDS`] fields, each an int, a float or a
/// bool, which own no reference and are a machine value each.
pub(super) fn scalars(program: &Program, ty: Ty) -> Option<&[Ty]> {
    let Some(Compound::Tuple(ts)) = program.compound(ty) else {
        return None;
    };
    let flat = ts
        .iter()
        .all(|t| matches!(t, Ty::Int | Ty::Float | Ty::Bool));
    ((2..=MAX_FIELDS).contains(&ts.len()) && flat).then_some(ts.as_slice())
}

/// Follow only copies backwards from the common return slot. Reject the
/// entire clone if any of those locals can originate elsewhere or escape.
fn returns(program: &Program, f: &Func) -> BTreeSet<LocalId> {
    let Some(fields) = scalars(program, f.ret) else {
        return BTreeSet::new();
    };
    let mut locals: BTreeSet<_> = f
        .blocks
        .iter()
        .filter_map(|b| match b.term {
            Term::Return(Operand::Local(l)) => Some(l),
            _ => None,
        })
        .collect();
    loop {
        let old = locals.len();
        for inst in f.blocks.iter().flat_map(|b| &b.insts) {
            if let Inst::Assign {
                dest,
                value: Rvalue::Use(Operand::Local(src)),
                ..
            } = inst
            {
                if locals.contains(dest) {
                    locals.insert(*src);
                }
            }
        }
        if locals.len() == old {
            break;
        }
    }
    if locals
        .iter()
        .any(|l| f.params.contains(l) || f.locals[l.0] != f.ret)
    {
        return BTreeSet::new();
    }
    let mut constructed = false;
    for inst in f.blocks.iter().flat_map(|b| &b.insts) {
        let valid = match inst {
            Inst::Assign {
                dest,
                value: Rvalue::NewSeq(items),
                ..
            } if locals.contains(dest) => {
                constructed = true;
                items.len() == fields.len()
                    && items.iter().zip(fields).all(|(v, ty)| f.ty(*v) == *ty)
            }
            Inst::Assign {
                dest,
                value: Rvalue::Use(Operand::Local(src)),
                ..
            } if locals.contains(dest) => locals.contains(src),
            Inst::Retain(l) | Inst::Release(l) | Inst::Forget(l) => locals.contains(l),
            _ => false,
        };
        if !valid && locals.iter().any(|l| inst.mentions(*l)) {
            return BTreeSet::new();
        }
    }
    if !constructed {
        locals.clear();
    }
    locals
}

/// Whether `dest`, a call's result of `count` fields, is only unpacked:
/// defined by that one call, each field read exactly once, and
/// otherwise only cleaned up.
fn unpacked(f: &Func, dest: LocalId, count: usize) -> bool {
    if f.names.contains_key(&dest) || f.params.contains(&dest) {
        return false;
    }
    let mut definitions = 0;
    let mut fields = vec![0; count];
    for b in &f.blocks {
        if match b.term {
            Term::Return(v) | Term::Branch { cond: v, .. } => v == Operand::Local(dest),
            _ => false,
        } {
            return false;
        }
        for inst in &b.insts {
            if !inst.mentions(dest) {
                continue;
            }
            match inst {
                Inst::Assign {
                    dest: d,
                    value: Rvalue::Call(_, args),
                    ..
                } if *d == dest && !args.contains(&Operand::Local(dest)) => definitions += 1,
                Inst::Assign {
                    dest: d,
                    value: Rvalue::Field(Operand::Local(l), k),
                    ..
                } if *l == dest && *d != dest && *k < count => fields[*k] += 1,
                Inst::Release(l) | Inst::Forget(l) if *l == dest => {}
                _ => return false,
            }
        }
    }
    definitions == 1 && fields.iter().all(|reads| *reads == 1)
}

pub(super) fn plans(program: &Program) -> Vec<Plan> {
    let mut plans: Vec<_> = program
        .funcs
        .iter()
        .map(|f| Plan {
            returns: returns(program, f),
            calls: BTreeSet::new(),
        })
        .collect();
    for (i, f) in program.funcs.iter().enumerate() {
        for inst in f.blocks.iter().flat_map(|b| &b.insts) {
            if let Inst::Assign {
                dest,
                value: Rvalue::Call(id, _),
                ..
            } = inst
            {
                // The caller's slot is sized by its own local's fields,
                // so that local must be of the type the clone writes.
                let ret = program.funcs[id.0].ret;
                let count = scalars(program, ret).map_or(0, <[Ty]>::len);
                let same = f.locals[dest.0] == ret;
                if same && !plans[id.0].returns.is_empty() && unpacked(f, *dest, count) {
                    plans[i].calls.insert(*dest);
                }
            }
        }
    }
    plans
}

impl Codegen<'_> {
    pub(super) fn declare_pairs(&mut self, program: &Program, plans: &[Plan]) -> Result<()> {
        let used: BTreeSet<_> = program
            .funcs
            .iter()
            .zip(plans)
            .flat_map(|(f, p)| {
                f.blocks
                    .iter()
                    .flat_map(|b| &b.insts)
                    .filter_map(|inst| match inst {
                        Inst::Assign {
                            dest,
                            value: Rvalue::Call(id, _),
                            ..
                        } if p.calls.contains(dest) => Some(*id),
                        _ => None,
                    })
            })
            .collect();
        for id in used {
            let sig = self.pair_signature(&program.types, &program.funcs[id.0]);
            let name = format!("pt_scalar_pair_{}", id.0);
            let clif = self
                .module
                .declare_function(&name, Linkage::Local, &sig)
                .map_err(module_err)?;
            self.pairs.insert(id, clif);
        }
        Ok(())
    }

    pub(super) fn pair_signature(
        &self,
        types: &[Compound],
        f: &Func,
    ) -> cranelift_codegen::ir::Signature {
        let mut sig = self.signature(f);
        // Private caller and clone share Cranelift's internal convention;
        // do not expose multiple results through a platform C ABI.
        sig.call_conv = CallConv::Fast;
        if in_results(scalar_fields(types, f.ret)) {
            sig.returns = vec![AbiParam::new(types::I64); 2];
            return sig;
        }
        sig.params.push(AbiParam::new(self.ptr));
        sig.returns.clear();
        sig
    }
}

impl FnGen<'_, '_, '_> {
    /// The fields of scalar tuple `l`, in order.
    pub(super) fn pair_values(&mut self, l: LocalId) -> Result<Vec<Value>> {
        let vars = self
            .pair_vars
            .get(&l)
            .cloned()
            .ok_or_else(|| backend("missing scalar pair".into()))?;
        Ok(vars.into_iter().map(|v| self.b.use_var(v)).collect())
    }

    /// Sets the fields of scalar tuple `l` to `vals`, one a field.
    pub(super) fn set_pair(&mut self, l: LocalId, vals: &[Value]) -> Result<()> {
        let vars = self
            .pair_vars
            .get(&l)
            .cloned()
            .ok_or_else(|| backend("missing scalar pair".into()))?;
        if vars.len() != vals.len() {
            return Err(backend("scalar tuple of another size".into()));
        }
        for (var, val) in vars.into_iter().zip(vals) {
            self.b.def_var(var, *val);
        }
        Ok(())
    }

    /// Returns scalar tuple `l` from a clone: as its results, or
    /// through the pointer its caller passed, a word a field.
    pub(super) fn scalar_return(&mut self, l: LocalId) -> Result<()> {
        let vals = self.pair_values(l)?;
        let Some(out) = self.scalar_out else {
            self.b.ins().return_(&vals);
            return Ok(());
        };
        for (k, val) in vals.into_iter().enumerate() {
            let at = i32::try_from(k * WORD).map_err(|e| backend(e.to_string()))?;
            self.b.ins().store(MemFlagsData::trusted(), val, out, at);
        }
        self.b.ins().return_(&[]);
        Ok(())
    }

    /// Calls clone `fref` of a function that returns scalar tuple
    /// `dest`, whose fields the call defines. A tuple that is not the
    /// clone's results ([`in_results`]) is read back from a slot of
    /// this frame, whose address is passed after `args`.
    pub(super) fn scalar_call(
        &mut self,
        fref: cranelift_codegen::ir::FuncRef,
        mut args: Vec<Value>,
        dest: LocalId,
    ) -> Result<()> {
        let tys: Vec<Ty> = scalar_fields(self.types, self.func.locals[dest.0]).to_vec();
        if in_results(&tys) {
            let call = self.b.ins().call(fref, &args);
            let vals = self.b.inst_results(call).to_vec();
            return self.set_pair(dest, &vals);
        }
        let size = u32::try_from(tys.len() * WORD).map_err(|e| backend(e.to_string()))?;
        let data = StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3);
        let slot = self.b.create_sized_stack_slot(data);
        args.push(self.b.ins().stack_addr(self.cg.ptr, slot, 0));
        self.b.ins().call(fref, &args);
        let mut vals = Vec::with_capacity(tys.len());
        for (k, ty) in tys.iter().enumerate() {
            let at = i32::try_from(k * WORD).map_err(|e| backend(e.to_string()))?;
            let (ptr, ty) = (self.cg.ptr, self.cg.clif_ty(*ty));
            vals.push(self.b.ins().stack_load(ptr, ty, slot, at));
        }
        self.set_pair(dest, &vals)
    }

    /// Zeroes the fields of scalar tuple `l`, as a released local is.
    fn clear_pair(&mut self, l: LocalId) -> Result<()> {
        let tys: Vec<Ty> = scalar_fields(self.types, self.func.locals[l.0]).to_vec();
        let zeros: Vec<Value> = tys
            .iter()
            .map(|ty| zero(&mut self.b, self.cg.clif_ty(*ty)))
            .collect();
        self.set_pair(l, &zeros)
    }

    /// Return true only when this instruction was fully handled here.
    pub(super) fn pair_inst(&mut self, inst: &Inst) -> Result<bool> {
        match inst {
            Inst::Assign { dest, value, .. } if self.pair_vars.contains_key(dest) => {
                let vals = match value {
                    Rvalue::NewSeq(items) => items.iter().map(|v| self.operand(*v)).collect(),
                    Rvalue::Use(Operand::Local(src)) => self.pair_values(*src)?,
                    // Calls retain the ordinary call-depth guard and are
                    // emitted by call(), which also defines both scalars.
                    Rvalue::Call(..) => return Ok(false),
                    _ => return Err(backend("unproven scalar pair assignment".into())),
                };
                self.set_pair(*dest, &vals)?;
            }
            Inst::Assign {
                dest,
                value: Rvalue::Field(Operand::Local(src), k),
                ..
            } if self.pair_vars.contains_key(src) => {
                let vals = self.pair_values(*src)?;
                let val = (vals.get(*k).copied())
                    .ok_or_else(|| backend("scalar tuple field out of range".into()))?;
                self.b.def_var(self.vars[dest.0], val);
            }
            Inst::Retain(l) if self.pair_vars.contains_key(l) => {}
            Inst::Release(l) | Inst::Forget(l) if self.pair_vars.contains_key(l) => {
                self.clear_pair(*l)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// Whether a scalar clone of `f` returns its tuple as its results.
pub(super) fn returned_in_results(types: &[Compound], f: &Func) -> bool {
    in_results(scalar_fields(types, f.ret))
}

/// Bytes a field of a tuple passed through memory takes.
const WORD: usize = 8;

/// The field types of tuple type `ty` among `types`; none for another.
fn scalar_fields(types: &[Compound], ty: Ty) -> &[Ty] {
    match ty {
        Ty::Tuple(id) => match types.get(id.0) {
            Some(Compound::Tuple(ts)) => ts,
            _ => &[],
        },
        _ => &[],
    }
}

/// Zero of machine type `ty`: what a null local holds.
fn zero(b: &mut cranelift_frontend::FunctionBuilder<'_>, ty: types::Type) -> Value {
    match ty {
        types::F64 => b.ins().f64const(0.0),
        _ => b.ins().iconst(ty, 0),
    }
}

/// A variable a field for each of `locals`, scalar tuples of `func`
/// whose field types `clif` gives as machine types, all zero.
pub(super) fn field_variables(
    b: &mut cranelift_frontend::FunctionBuilder<'_>,
    locals: BTreeSet<LocalId>,
    types: &[Compound],
    func: &Func,
    clif: impl Fn(Ty) -> types::Type,
) -> std::collections::HashMap<LocalId, Vec<Variable>> {
    locals
        .into_iter()
        .map(|l| {
            let vars = scalar_fields(types, func.locals[l.0])
                .iter()
                .map(|ty| {
                    let var = b.declare_var(clif(*ty));
                    let zero = zero(b, clif(*ty));
                    b.def_var(var, zero);
                    var
                })
                .collect();
            (l, vars)
        })
        .collect()
}

/// Two word variables for each of `locals`, both zero: what a held
/// list's local is.
pub(super) fn variables(
    b: &mut cranelift_frontend::FunctionBuilder<'_>,
    locals: BTreeSet<LocalId>,
) -> std::collections::HashMap<LocalId, [Variable; 2]> {
    locals
        .into_iter()
        .map(|l| {
            let vars = [b.declare_var(types::I64), b.declare_var(types::I64)];
            let zero = b.ins().iconst(types::I64, 0);
            for var in vars {
                b.def_var(var, zero);
            }
            (l, vars)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    fn program(src: &str) -> Program {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let p = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        super::super::emit(&p, &|d| d.message.clone()).expect("emit both entries");
        p
    }

    #[test]
    fn eligible_and_escaping_sites_share_the_original_function() {
        let p = program("def pair(a: int, b: int) -> tuple[int, int]:\n    return a, b\nx, y = pair(1, 2)\nt = pair(3, 4)\nprint(x, y, t)\n");
        let plans = plans(&p);
        assert_eq!(plans.iter().filter(|p| !p.returns.is_empty()).count(), 1);
        assert_eq!(plans.iter().map(|p| p.calls.len()).sum::<usize>(), 1);
        let calls = p
            .funcs
            .iter()
            .flat_map(|f| &f.blocks)
            .flat_map(|b| &b.insts)
            .filter(|i| {
                matches!(
                    i,
                    Inst::Assign {
                        value: Rvalue::Call(..),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(calls, 2, "boxed IR remains unchanged");
    }

    #[test]
    fn uncertain_return_origins_or_uses_fall_back() {
        for src in [
            "def f(t: tuple[int, int]) -> tuple[int, int]:\n    return t\na, b = f((1, 2))\n",
            "def f() -> tuple[int, int]:\n    t = (1, 2)\n    print(t)\n    return t\na, b = f()\n",
            "def f() -> tuple[int, str]:\n    return 1, 'a'\na, b = f()\n",
            "def f() -> tuple[int, int, int, int, int]:\n    return 1, 2, 3, 4, 5\na, b, c, d, e = f()\n",
            "def f() -> tuple[int | None, int]:\n    return None, 1\na, b = f()\n",
            "def f() -> tuple[tuple[int, int], int]:\n    return (1, 2), 3\na, b = f()\n",
            "def f() -> tuple[int, int] | None:\n    return 1, 2\nt = f()\n",
        ] {
            let p = program(src);
            assert!(plans(&p).iter().all(|p| p.calls.is_empty()), "{src}");
        }
    }

    /// A tuple of two to four ints, floats and bools is returned as
    /// scalars where the call's result is only unpacked (D359); the
    /// program builds, which emits each clone and its calls.
    #[test]
    fn tuples_of_up_to_four_scalars_are_eligible() {
        for (ret, value, names) in [
            ("tuple[int, bool]", "1, True", "a, b"),
            ("tuple[float, float]", "1.5, 2.5", "a, b"),
            ("tuple[int, int, int]", "1, 2, 3", "a, b, c"),
            ("tuple[bool, float, int]", "False, 0.5, 3", "a, b, c"),
            (
                "tuple[int, float, bool, int]",
                "1, 2.0, True, 4",
                "a, b, c, d",
            ),
        ] {
            let p = program(&format!(
                "def f() -> {ret}:\n    return {value}\n{names} = f()\nprint({names})\n"
            ));
            let ps = plans(&p);
            assert_eq!(
                ps.iter().filter(|p| !p.returns.is_empty()).count(),
                1,
                "{ret}"
            );
            assert_eq!(ps.iter().map(|p| p.calls.len()).sum::<usize>(), 1, "{ret}");
        }
        // Two ints are the clone's results; any other tuple goes
        // through the caller's slot.
        assert!(in_results(&[Ty::Int, Ty::Int]));
        assert!(!in_results(&[Ty::Int, Ty::Bool]));
        assert!(!in_results(&[Ty::Float, Ty::Float]));
        assert!(!in_results(&[Ty::Int, Ty::Int, Ty::Int]));
    }

    /// A field read twice, or not at all, keeps the tuple boxed, as
    /// does a tuple built from values of other types than its fields'.
    #[test]
    fn a_wider_tuple_not_read_once_a_field_keeps_boxing() {
        for tail in [
            "t = f()\na, b, c = t\n",
            "a = f()[2]\n",
            "print(f())\n",
            "xs = [f()]\n",
        ] {
            let p = program(&format!(
                "def f() -> tuple[int, float, bool]:\n    return 1, 2.0, True\n{tail}"
            ));
            assert!(plans(&p).iter().all(|p| p.calls.is_empty()), "{tail}");
        }
    }

    #[test]
    fn a_named_tuple_or_single_projection_keeps_boxing() {
        for tail in ["t = f()\na, b = t\n", "a = f()[0]\n", "print(f())\n"] {
            let p = program(&format!(
                "def f() -> tuple[int, int]:\n    return 1, 2\n{tail}"
            ));
            assert!(plans(&p).iter().all(|p| p.calls.is_empty()), "{tail}");
        }
    }

    #[test]
    fn workload_and_multi_return_exception_paths_are_eligible() {
        let p = program(include_str!("../../../../bench/tuples.pyr"));
        let ps = plans(&p);
        assert_eq!(ps.iter().filter(|p| !p.returns.is_empty()).count(), 2);
        assert_eq!(ps.iter().map(|p| p.calls.len()).sum::<usize>(), 2);
        let p = program("def f(n: int) -> tuple[int, int]:\n    try:\n        if n < 0:\n            return -9223372036854775808, 9223372036854775807\n        return n // n, n % n\n    except ZeroDivisionError:\n        return 0, 0\na, b = f(0)\n");
        assert_eq!(plans(&p).iter().map(|p| p.calls.len()).sum::<usize>(), 1);
    }
}

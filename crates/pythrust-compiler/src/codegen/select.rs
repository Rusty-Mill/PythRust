//! Branch-free `if`: a small conditional whose arms only compute scalars
//! is emitted as both arms followed by a `select` per assigned local, so
//! a branch the processor cannot predict (`if n % 2 == 0`) costs no
//! misprediction.
//!
//! Nothing observable changes. An arm holds only assignments of ints,
//! bools and floats computed without a call, a memory access or a
//! catchable fault, so running the arm not taken has no effect but its
//! values, which the `select` discards. Its only failure is the fatal
//! integer overflow, and each overflow test is masked by its arm's side
//! of the condition ([`FnGen::fail_if`]): it fails exactly when its arm
//! was the one taken, at the same instruction, with the same message.
//!
//! The IR is unchanged; `check` and `run` never see this.

use std::collections::{BTreeMap, BTreeSet};

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::InstBuilder;

use super::FnGen;
use crate::diag::Result;
use crate::ir::{BlockId, Func, Inst, IntOp, LocalId, Operand, Rvalue, Term, Ty};

/// The most instructions an arm may hold: past a few, running both arms
/// costs more than a mispredicted branch saves.
const MAX_ARM: usize = 4;

/// A conditional to emit without its branch: the block ending in it
/// (`head`), its arms (`orelse` is `None` for an `if` with no `else`)
/// and the block both continue to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Diamond {
    pub(super) then: BlockId,
    pub(super) orelse: Option<BlockId>,
    join: BlockId,
}

impl Diamond {
    /// The arm blocks, which are emitted with their head, not on their own.
    pub(super) fn arms(self) -> impl Iterator<Item = BlockId> {
        std::iter::once(self.then).chain(self.orelse)
    }
}

/// The conditional `head` ends in, when it can be emitted branch-free.
/// `preds[b]` is the number of branches and jumps to block `b`.
fn diamond(func: &Func, preds: &[usize], head: BlockId) -> Option<Diamond> {
    let Term::Branch { then, orelse, .. } = func.blocks.get(head.0)?.term else {
        return None;
    };
    let then_to = arm(func, preds, then)?;
    let found = match arm(func, preds, orelse) {
        // `if`/`else`: both arms continue to one block.
        Some(to) if to == then_to => Diamond {
            then,
            orelse: Some(orelse),
            join: to,
        },
        // `if` alone: the arm continues to where the branch skips to.
        _ if then_to == orelse => Diamond {
            then,
            orelse: None,
            join: orelse,
        },
        _ => return None,
    };
    // A loop back to the head or into an arm is no diamond.
    let distinct = found.join != head && found.arms().all(|a| a != head && a != found.join);
    distinct.then_some(found)
}

/// Where arm `b` continues, when the branch is its only way in and all
/// it does can run unconditionally.
fn arm(func: &Func, preds: &[usize], b: BlockId) -> Option<BlockId> {
    let block = func.blocks.get(b.0)?;
    let Term::Goto(to) = block.term else {
        return None;
    };
    // An `if` with no `else` may still have an empty block for one.
    let small = block.insts.len() <= MAX_ARM;
    // The entry block is also entered by the call.
    let alone = b.0 != 0 && preds.get(b.0) == Some(&1);
    (small && alone && block.insts.iter().all(|i| speculable(func, i))).then_some(to)
}

/// Whether `inst` only computes a scalar from scalars, failing by integer
/// overflow at most.
fn speculable(func: &Func, inst: &Inst) -> bool {
    let Inst::Assign { dest, value, .. } = inst else {
        return false;
    };
    let scalar = |op: &Operand| matches!(func.ty(*op), Ty::Int | Ty::Bool | Ty::Float);
    let int = |op: &Operand| func.ty(*op) == Ty::Int;
    let computed = match value {
        Rvalue::Use(a) => scalar(a),
        Rvalue::Int(IntOp::Add | IntOp::Sub | IntOp::Mul, a, b) => int(a) && int(b),
        // Division by the literal 2 is a shift or a mask; any other
        // divisor may be zero, a catchable fault.
        Rvalue::Int(IntOp::FloorDiv | IntOp::Mod, a, Operand::Int(2)) => int(a),
        Rvalue::Cmp(_, a, b) => scalar(a) && scalar(b),
        _ => false,
    };
    computed && matches!(func.locals[dest.0], Ty::Int | Ty::Bool | Ty::Float)
}

/// Every conditional of `func` to emit branch-free, by its head block.
/// `plain(b)` says whether block `b` is emitted as written, which a
/// head must be.
pub(super) fn diamonds(func: &Func, plain: impl Fn(BlockId) -> bool) -> BTreeMap<BlockId, Diamond> {
    let preds = predecessors(func);
    (0..func.blocks.len())
        .map(BlockId)
        .filter(|head| plain(*head))
        .filter_map(|head| Some((head, diamond(func, &preds, head)?)))
        .collect()
}

/// The number of branches and jumps to each block of `func`.
fn predecessors(func: &Func) -> Vec<usize> {
    let mut preds = vec![0; func.blocks.len()];
    for block in &func.blocks {
        match block.term {
            Term::Goto(to) => preds[to.0] += 1,
            Term::Branch { then, orelse, .. } => {
                preds[then.0] += 1;
                preds[orelse.0] += 1;
            }
            _ => {}
        }
    }
    preds
}

/// The locals the arms of `d` assign that are named outside the arms,
/// each once, in order: the ones to select. An arm's own temporaries
/// need no select.
fn assigned(func: &Func, d: Diamond) -> Vec<LocalId> {
    let mut seen = BTreeSet::new();
    d.arms()
        .flat_map(|a| &func.blocks[a.0].insts)
        .filter_map(|inst| match inst {
            Inst::Assign { dest, .. } => Some(*dest),
            _ => None,
        })
        .filter(|dest| seen.insert(*dest) && escapes(func, d, *dest))
        .collect()
}

/// Whether a block other than the arms of `d` names local `l`.
fn escapes(func: &Func, d: Diamond, l: LocalId) -> bool {
    let named = Operand::Local(l);
    let outside = |(b, _): &(usize, &crate::ir::Block)| d.arms().all(|a| a.0 != *b);
    func.blocks
        .iter()
        .enumerate()
        .filter(outside)
        .any(|(_, block)| {
            let ends_on = match block.term {
                Term::Branch { cond, .. } => cond == named,
                Term::Return(op) => op == named,
                _ => false,
            };
            ends_on || block.insts.iter().any(|inst| inst.mentions(l))
        })
}

impl FnGen<'_, '_, '_> {
    /// Ends the current block, whose branch on `cond` opens `d`, with
    /// both arms computed and each assigned local selected by `cond`.
    pub(super) fn select_arms(&mut self, cond: Operand, d: Diamond) -> Result<()> {
        let taken = self.operand(cond);
        let skipped = self.b.ins().icmp_imm_s(IntCC::Equal, taken, 0);
        let dests = assigned(self.func, d);
        let before = self.locals(&dests);
        let then = self.arm_values(d.then, taken, &dests)?;
        // The other arm starts from what the locals held at the branch.
        self.set_locals(&dests, &before);
        let orelse = match d.orelse {
            Some(arm) => self.arm_values(arm, skipped, &dests)?,
            None => before,
        };
        for ((dest, t), e) in dests.iter().zip(then).zip(orelse) {
            let v = self.b.ins().select(taken, t, e);
            self.b.def_var(self.vars[dest.0], v);
        }
        let join = self.block(d.join);
        self.b.ins().jump(join, &[]);
        Ok(())
    }

    /// Runs `arm`'s instructions, failing only if `runs` is true, and
    /// gives what `dests` hold after them.
    fn arm_values(
        &mut self,
        arm: BlockId,
        runs: cranelift_codegen::ir::Value,
        dests: &[LocalId],
    ) -> Result<Vec<cranelift_codegen::ir::Value>> {
        self.fail_mask = Some(runs);
        let func = self.func;
        let done = func.blocks[arm.0]
            .insts
            .iter()
            .try_for_each(|inst| self.inst(inst));
        self.fail_mask = None;
        done?;
        Ok(self.locals(dests))
    }

    fn locals(&mut self, locals: &[LocalId]) -> Vec<cranelift_codegen::ir::Value> {
        locals
            .iter()
            .map(|l| self.b.use_var(self.vars[l.0]))
            .collect()
    }

    fn set_locals(&mut self, locals: &[LocalId], values: &[cranelift_codegen::ir::Value]) {
        for (l, v) in locals.iter().zip(values) {
            self.b.def_var(self.vars[l.0], *v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    /// The diamonds of `f` in `src`, by their head blocks.
    fn diamonds(src: &str) -> Vec<Diamond> {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        super::diamonds(func, |_| true).into_values().collect()
    }

    fn body(lines: &str) -> String {
        format!("def f(n: int, xs: list[int]) -> int:\n{lines}    return n\nprint(f(3, [1]))\n")
    }

    #[test]
    fn scalar_arms_are_selected_with_and_without_an_else() {
        let both = diamonds(&body(
            "    if n % 2 == 0:\n        n = n // 2\n    else:\n        n = 3 * n + 1\n",
        ));
        assert_eq!(both.len(), 1, "{both:?}");
        assert!(both[0].orelse.is_some());
        let alone = diamonds(&body("    if n > 2:\n        n = n - 1\n"));
        // Lowering gives an `if` alone an empty `else` block.
        assert_eq!(alone.len(), 1, "{alone:?}");
    }

    #[test]
    fn arms_with_effects_faults_or_too_much_work_keep_their_branch() {
        let kept = [
            // A call, a list read (catchable `IndexError`), a division
            // that may be by zero, a string, and a store.
            "    if n > 2:\n        n = f(n - 1, xs)\n",
            "    if n > 2:\n        n = xs[n]\n",
            "    if n > 2:\n        n = 10 // n\n    else:\n        n = 1\n",
            "    if n > 2:\n        xs.append(n)\n",
            "    if n > 2:\n        print(n)\n",
            "    if n > 2:\n        n = n + 1\n        n = n + 1\n        n = n + 1\n        n = n + 1\n        n = n + 1\n",
        ];
        for lines in kept {
            assert_eq!(diamonds(&body(lines)), [], "{lines}");
        }
    }
}

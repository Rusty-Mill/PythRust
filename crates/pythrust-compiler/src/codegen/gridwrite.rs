//! One call for `g[i][j] = v`.
//!
//! Lowering writes an item of a row as the row's read (which raises
//! `IndexError` when it fails), the store into that row, and the
//! release of the row: three calls, and a reference taken and given
//! back. Where the row is read for nothing but that store and holds
//! numbers or bools, one call finds the row under the outer list's
//! borrow and stores into it, and says which step failed.
//!
//! Nothing observable changes. Nothing runs between the row's read and
//! the store, so both lists are the same for both; each failure raises
//! the error its own step raised, at that step's span, and goes where
//! that step's test went. The row's local is never defined, so it stays
//! null, as every local starts: the releases of it on the raising paths
//! release nothing, and the one after the store is left out.
//!
//! The IR is unchanged; `check`, `run` and the ownership passes never
//! see this.

use std::collections::BTreeMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::InstBuilder;

use super::seq::{LIST_INDEX, LIST_STORE};
use super::{dictread, FnGen, Rt};
use crate::diag::Result;
use crate::exc::ExcKind;
use crate::ir::{Block, BlockId, Compound, Func, Inst, LocalId, Operand, Rvalue, Term, Ty};
use crate::span::Span;

/// An item write to make with one call, in place of the row's read
/// that ends a block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Write {
    list: Operand,
    row: Operand,
    item: Operand,
    value: Operand,
    /// Where the row's read and the store report a failure.
    spans: [Span; 2],
    /// Where the row's read and the store go when they raise.
    raised: [BlockId; 2],
    /// The store's block, which is not emitted.
    pub(super) ok: BlockId,
    /// Where the store goes on.
    done: BlockId,
    /// `done`, when it begins with the release of the row: left out.
    pub(super) drops: Option<BlockId>,
}

/// The writes of `func` to make with one call, by the block the row's
/// read ends; `apart` says which blocks are not emitted on their own.
pub(super) fn writes(
    func: &Func,
    types: &[Compound],
    apart: impl Fn(BlockId) -> bool,
) -> BTreeMap<BlockId, Write> {
    let entries = dictread::entries(func);
    let heads = func.blocks.iter().enumerate();
    heads
        .filter_map(|(at, block)| {
            let (row, write) = write(func, block)?;
            let blocks = [BlockId(at), write.ok, write.done];
            let distinct = blocks[0] != blocks[1] && blocks[1] != blocks[2];
            let own = distinct && !blocks.iter().any(|b| apart(*b));
            let once = entries[write.ok.0] == 1;
            let fits = own && once && numbers(func, types, write.list) && only_stored(func, row);
            let drops = write.drops.filter(|d| entries[d.0] == 1);
            fits.then_some((BlockId(at), Write { drops, ..write }))
        })
        .collect()
}

/// The write `block` ends in the row's read of, and the row's local, if
/// the block that read goes on to is the store into that row and
/// nothing else.
fn write(func: &Func, block: &Block) -> Option<(LocalId, Write)> {
    let [.., Inst::Assign {
        dest: row,
        value: Rvalue::Index(list, at),
        span: row_span,
    }, Inst::Assign {
        dest: flag,
        value: Rvalue::Raised,
        ..
    }] = block.insts.as_slice()
    else {
        return None;
    };
    let (no_row, ok) = branch(&block.term, *flag)?;
    let stored = func.blocks.get(ok.0)?;
    let [Inst::SetItem {
        list: Operand::Local(into),
        index: item,
        value,
        span,
    }, Inst::Assign {
        dest: stored_flag,
        value: Rvalue::Raised,
        ..
    }] = stored.insts.as_slice()
    else {
        return None;
    };
    let (no_item, done) = branch(&stored.term, *stored_flag)?;
    let released = func.blocks.get(done.0)?.insts.first() == Some(&Inst::Release(*row));
    (into == row).then_some((
        *row,
        Write {
            list: *list,
            row: *at,
            item: *item,
            value: *value,
            spans: [*row_span, *span],
            raised: [no_row, no_item],
            ok,
            done,
            drops: released.then_some(done),
        },
    ))
}

/// Where a test of `flag` that ends a block goes when an exception is
/// pending, and when none is.
fn branch(term: &Term, flag: LocalId) -> Option<(BlockId, BlockId)> {
    match *term {
        Term::Branch {
            cond: Operand::Local(cond),
            then,
            orelse,
        } if cond == flag => Some((then, orelse)),
        _ => None,
    }
}

/// Whether `list` is a list of lists of numbers or bools that no loop
/// holds: a row's slot is then a value, with nothing to release, and
/// the list is read as any other is.
fn numbers(func: &Func, types: &[Compound], list: Operand) -> bool {
    let element = |ty: Ty| match ty {
        Ty::List(id) => match types.get(id.0) {
            Some(Compound::List(element)) => Some(*element),
            _ => None,
        },
        _ => None,
    };
    let plain = element(func.ty(list)).and_then(element);
    let held = func.blocks.iter().flat_map(|b| &b.insts).any(|inst| {
        let Inst::Assign { dest, value, .. } = inst else {
            return false;
        };
        matches!(value, Rvalue::Hold(_)) && Operand::Local(*dest) == list
    });
    matches!(plain, Some(Ty::Int | Ty::Float | Ty::Bool)) && !held
}

/// Whether the row `row` is read once, stored into once and otherwise
/// only released: nothing else then sees that it was never read.
fn only_stored(func: &Func, row: LocalId) -> bool {
    let insts = || func.blocks.iter().flat_map(|b| &b.insts);
    let named = insts().filter(|i| i.mentions(row) && **i != Inst::Release(row));
    let ended = func.blocks.iter().any(|b| match b.term {
        Term::Return(op) | Term::Branch { cond: op, .. } => op == Operand::Local(row),
        _ => false,
    });
    let given = func.params.iter().any(|p| p.0 == row.0);
    // The read and the store.
    named.count() == 2 && !ended && !given
}

impl FnGen<'_, '_, '_> {
    /// `block`, which ends in the read of `write`'s row: the write is
    /// made in the read's place, and each failure goes where its own
    /// step's did.
    pub(super) fn write_head(&mut self, block: &Block, write: &Write) -> Result<()> {
        let before = block.insts.len().saturating_sub(2);
        self.concat_insts(&block.insts[..before])?;
        let args = [
            self.operand(write.list),
            self.operand(write.row),
            self.operand(write.item),
            self.slot(write.value),
        ];
        let status = self.call_rt_value(Rt::SeqSet2, &args)?;
        let steps = [(1, LIST_INDEX), (2, LIST_STORE)];
        for (step, (code, message)) in steps.into_iter().enumerate() {
            let failed = self.b.ins().icmp_imm_s(IntCC::Equal, status, code);
            self.raise_to = Some((write.raised[step], None));
            let raised = self.raise_if(failed, ExcKind::Index, message, write.spans[step]);
            self.raise_to = None;
            raised?;
        }
        let done = self.block(write.done);
        self.b.ins().jump(done, &[]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    /// How many writes of `f` in `src` are made with one call.
    fn planned(src: &str) -> usize {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        writes(func, &program.types, |_| false).len()
    }

    fn body(element: &str, lines: &str, value: &str) -> String {
        format!("def f(g: list[list[{element}]], i: int, j: int) -> None:\n{lines}f([[{value}]], 0, 0)\n")
    }

    #[test]
    fn a_write_through_a_row_of_numbers_is_one_call() {
        let cases = [
            ("int", "    g[i][j] = 5\n", "1", 1),
            ("float", "    g[i][j] = 2.5\n", "1.5", 1),
            ("bool", "    g[i][j] = True\n", "False", 1),
            (
                "int",
                "    g[i][j] = i + j\n    g[j][i] = g[i][j]\n",
                "1",
                2,
            ),
            ("int", "    g[0][-1] = i\n", "1", 1),
            (
                "int",
                "    for a in range(i):\n        for b in range(j):\n            g[a][b] = a * b\n",
                "1",
                1,
            ),
            (
                "int",
                "    try:\n        g[i][j] = 1\n    except IndexError:\n        print(0)\n",
                "1",
                1,
            ),
            // Under a loop over the outer list, which the write reads as
            // the row's read did.
            (
                "int",
                "    for row in g:\n        g[i][j] = len(row)\n",
                "1",
                1,
            ),
        ];
        for (element, lines, value, count) in cases {
            let src = body(element, lines, value);
            assert_eq!(planned(&src), count, "{src}");
        }
    }

    #[test]
    fn any_other_write_keeps_its_own_calls() {
        let kept = [
            // A row of anything counted: its old value is released.
            ("str", "    g[i][j] = 'a'\n", "'b'"),
            ("list[int]", "    g[i][j] = [1]\n", "[1]"),
            // A row with a name: it is read for more than the store.
            (
                "int",
                "    row = g[i]\n    row[j] = 5\n    print(row)\n",
                "1",
            ),
            // One index, and a read.
            ("int", "    g[i] = [5]\n", "1"),
            ("int", "    print(g[i][j])\n", "1"),
            // A store whose index is worked out after the row's read.
            ("int", "    g[i][j + 1] = 5\n", "1"),
        ];
        for (element, lines, value) in kept {
            let src = body(element, lines, value);
            assert_eq!(planned(&src), 0, "{src}");
        }
    }
}

//! One call for `g[i][j] = v` (D349).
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
//! `g[i][j] += v` (D350) is the row's read, the item's read from that row,
//! the sum, and the store: four calls. Where only arithmetic stands
//! between the item's read and the store, it is two: the one read of
//! both indexes (`pt_seq_get2`, D345) and the one write. Arithmetic
//! changes no list, so the second call finds the row the first found.
//!
//! The IR is unchanged; `check`, `run` and the ownership passes never
//! see this.

use std::collections::BTreeMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, InstBuilder, Value};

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
    /// The item's read from the row before the store, if there is one.
    read: Option<Read>,
    /// The store's block, which is not emitted.
    pub(super) ok: BlockId,
    /// Where the store goes on.
    done: BlockId,
    /// `done`, when it begins with the release of the row: left out.
    pub(super) drops: Option<BlockId>,
}

/// The read of the item a store then replaces: `g[i][j] += v`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Read {
    /// The local the item is read into.
    old: LocalId,
    /// Where the read reports a failure, and goes when it raises.
    span: Span,
    raised: BlockId,
    /// The read's block, which is not emitted.
    at: BlockId,
}

impl Write {
    /// The blocks made in the row's read's place, and not emitted.
    pub(super) fn unemitted(&self) -> impl Iterator<Item = BlockId> {
        self.read.map(|r| r.at).into_iter().chain([self.ok])
    }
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
            let mut blocks = vec![BlockId(at), write.done];
            blocks.extend(write.unemitted());
            let distinct = (1..blocks.len()).all(|k| !blocks[..k].contains(&blocks[k]));
            let own = distinct && !blocks.iter().any(|b| apart(*b));
            let once = write.unemitted().all(|b| entries[b.0] == 1);
            let uses = 2 + usize::from(write.read.is_some());
            let fits = own
                && once
                && numbers(func, types, write.list)
                && only_stored(func, row, uses)
                && write.read.is_none_or(|r| read_once(func, r.old));
            let drops = write.drops.filter(|d| entries[d.0] == 1);
            fits.then_some((BlockId(at), Write { drops, ..write }))
        })
        .collect()
}

/// The write `block` ends in the row's read of, and the row's local, if
/// the block that read goes on to is the store into that row and
/// nothing else, or the read of the item the store then replaces.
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
    let (no_row, next) = branch(&block.term, *flag)?;
    let read = item_read(func, *row, next);
    let ok = read.map_or(next, |(_, _, ok)| ok);
    let stored = func.blocks.get(ok.0)?;
    let [between @ .., Inst::SetItem {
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
    // With no read of the item, the row's read is the store's own:
    // nothing may stand between them, since what did would run before
    // the row's error. After the item's read, arithmetic may, which
    // changes neither list nor the names the store is made with.
    let named = [*list, *at, *item];
    let apart = match read {
        None => between.is_empty(),
        Some((_, read_item, _)) => {
            read_item == *item && between.iter().all(|inst| arithmetic(inst, &named))
        }
    };
    (into == row && apart).then_some((
        *row,
        Write {
            list: *list,
            row: *at,
            item: *item,
            value: *value,
            spans: [*row_span, *span],
            raised: [no_row, no_item],
            read: read.map(|(read, _, _)| read),
            ok,
            done,
            drops: released.then_some(done),
        },
    ))
}

/// The read of an item of `row` that block `at` is and nothing else,
/// the index it reads at, and the block it goes on to.
fn item_read(func: &Func, row: LocalId, at: BlockId) -> Option<(Read, Operand, BlockId)> {
    let block = func.blocks.get(at.0)?;
    let [Inst::Assign {
        dest: old,
        value: Rvalue::Index(Operand::Local(from), item),
        span,
    }, Inst::Assign {
        dest: flag,
        value: Rvalue::Raised,
        ..
    }] = block.insts.as_slice()
    else {
        return None;
    };
    let (raised, ok) = branch(&block.term, *flag)?;
    let read = Read {
        old: *old,
        span: *span,
        raised,
        at,
    };
    (*from == row).then_some((read, *item, ok))
}

/// Whether `inst` only works a number out of others, into a local that
/// is none of `named`: it changes no list, runs no code and raises
/// nothing a handler could catch.
fn arithmetic(inst: &Inst, named: &[Operand]) -> bool {
    let Inst::Assign { dest, value, .. } = inst else {
        return false;
    };
    let plain = matches!(
        value,
        Rvalue::Use(_)
            | Rvalue::Int(..)
            | Rvalue::Neg(_)
            | Rvalue::Float(..)
            | Rvalue::ToFloat(_)
            | Rvalue::BoolToInt(_)
    );
    plain && !named.contains(&Operand::Local(*dest))
}

/// Whether `old`, the item a store replaces, is read into only there.
fn read_once(func: &Func, old: LocalId) -> bool {
    let insts = func.blocks.iter().flat_map(|b| &b.insts);
    let defined = insts.filter(|i| matches!(i, Inst::Assign { dest, .. } if *dest == old));
    defined.count() == 1 && !func.params.iter().any(|p| p.0 == old.0)
}

/// Where a test of `flag` that ends a block goes when an exception is
/// pending, and when none is.
pub(super) fn branch(term: &Term, flag: LocalId) -> Option<(BlockId, BlockId)> {
    match *term {
        Term::Branch {
            cond: Operand::Local(cond),
            then,
            orelse,
        } if cond == flag => Some((then, orelse)),
        _ => None,
    }
}

/// Whether `list` is a list of lists of numbers or bools: a row's slot
/// is then a value, with nothing to release. A loop's hold has a type
/// of its own, so a list read through one is not such a list.
fn numbers(func: &Func, types: &[Compound], list: Operand) -> bool {
    let element = |ty: Ty| match ty {
        Ty::List(id) => match types.get(id.0) {
            Some(Compound::List(element)) => Some(*element),
            _ => None,
        },
        _ => None,
    };
    let plain = element(func.ty(list)).and_then(element);
    matches!(plain, Some(Ty::Int | Ty::Float | Ty::Bool))
}

/// Whether the row `row` is named `uses` times, by its read, the store
/// and the item's read if there is one, and otherwise only released:
/// nothing else then sees that it was never read.
fn only_stored(func: &Func, row: LocalId, uses: usize) -> bool {
    let insts = || func.blocks.iter().flat_map(|b| &b.insts);
    let named = insts().filter(|i| i.mentions(row) && **i != Inst::Release(row));
    let ended = func.blocks.iter().any(|b| match b.term {
        Term::Return(op) | Term::Branch { cond: op, .. } => op == Operand::Local(row),
        _ => false,
    });
    let given = func.params.iter().any(|p| p.0 == row.0);
    named.count() == uses && !ended && !given
}

impl FnGen<'_, '_, '_> {
    /// `block`, which ends in the read of `write`'s row: the write is
    /// made in the read's place, after the item's read and the
    /// arithmetic on it if there are any, and each failure goes where
    /// its own step's did.
    pub(super) fn write_head(&mut self, block: &Block, write: &Write) -> Result<()> {
        let before = block.insts.len().saturating_sub(2);
        self.concat_insts(&block.insts[..before])?;
        if let Some(read) = write.read {
            self.item_read(write, read)?;
        }
        let args = [
            self.operand(write.list),
            self.operand(write.row),
            self.operand(write.item),
            self.slot(write.value),
        ];
        let status = self.call_rt_value(Rt::SeqSet2, &args)?;
        self.raise_to_at(status, 1, LIST_INDEX, write.spans[0], write.raised[0])?;
        self.raise_to_at(status, 2, LIST_STORE, write.spans[1], write.raised[1])?;
        let done = self.block(write.done);
        self.b.ins().jump(done, &[]);
        Ok(())
    }

    /// The item `write` replaces, read by both indexes into `read`'s
    /// local, and then the arithmetic that stood before the store.
    fn item_read(&mut self, write: &Write, read: Read) -> Result<()> {
        let none = self.b.ins().iconst(types::I64, 0);
        let args = [
            self.operand(write.list),
            self.operand(write.row),
            self.operand(write.item),
            none,
        ];
        let (v, status) = self.with_status(Rt::SeqGet2, &args)?;
        self.raise_to_at(status, 1, LIST_INDEX, write.spans[0], write.raised[0])?;
        self.raise_to_at(status, 2, LIST_INDEX, read.span, read.raised)?;
        let old = self.unslot(v, self.func.locals[read.old.0]);
        self.b.def_var(self.vars[read.old.0], old);
        let stored = &self.func.blocks[write.ok.0].insts;
        let between = stored.len().saturating_sub(2);
        self.concat_insts(&stored[..between])
    }

    /// Raises `IndexError` holding `message` at `span` when `status` is
    /// `code`, and goes to `raised`.
    fn raise_to_at(
        &mut self,
        status: Value,
        code: i64,
        message: &str,
        span: Span,
        raised: BlockId,
    ) -> Result<()> {
        let failed = self.b.ins().icmp_imm_s(IntCC::Equal, status, code);
        self.raise_to = Some((raised, None));
        let done = self.raise_if(failed, ExcKind::Index, message, span);
        self.raise_to = None;
        done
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
            // The old value changed by arithmetic alone: one read by
            // both indexes, then the one write.
            ("int", "    g[i][j] += 5\n", "1", 1),
            ("int", "    g[i][j] -= i * j\n", "1", 1),
            ("float", "    g[i][j] *= 2.0\n", "1.5", 1),
            ("float", "    g[i][j] += i\n", "1.5", 1),
            // A division by a literal that is not zero raises nothing.
            ("int", "    g[i][j] //= 2\n", "1", 1),
            ("float", "    g[i][j] /= 2.0\n", "1.5", 1),
            ("float", "    g[i][j] **= 2.0\n", "1.5", 1),
            ("int", "    g[i][j] += True\n", "1", 1),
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
    fn a_checked_name_keeps_the_stores_own_calls() {
        // A module variable read in a function and a variable in a cell
        // are checked as they are read, after the row's read: as the
        // value and as the inner index, the four calls stay.
        let module = |line: &str| {
            format!("v = 0\ndef f(g: list[list[int]], i: int) -> None:\n    {line}\nf([[1]], 0)\n")
        };
        let cell = |line: &str| {
            format!(
                "def f(g: list[list[int]], i: int) -> None:\n    v = 0\n    def h() -> int:\n        nonlocal v\n        v += 1\n        return v\n    {line}\n    print(h())\nf([[1]], 0)\n"
            )
        };
        for line in ["g[i][0] += v", "g[i][v] += 1"] {
            for src in [module(line), cell(line)] {
                assert_eq!(planned(&src), 0, "{src}");
            }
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
            // A store of the old value changed by what may run code or
            // raise: the row is read before it, and must stay the row.
            ("int", "    g[i][j] += len(g)\n", "1"),
            ("int", "    g[i][j] //= j\n", "1"),
            ("int", "    g[i][j] += g[j][i]\n", "1"),
            ("int", "    g[i][j] %= j\n", "1"),
            ("int", "    g[i][j] **= 2\n", "1"),
            // A value or an inner index whose read is checked: a local
            // that may be unbound, and a bool made an index.
            (
                "int",
                "    if i > 0:\n        v = 1\n    g[i][j] += v\n",
                "1",
            ),
            (
                "int",
                "    if i > 0:\n        k = 0\n    g[i][k] += 1\n",
                "1",
            ),
            ("int", "    g[i][j > 0] += 1\n", "1"),
            // The row read from again after the store.
            (
                "int",
                "    row = g[i]\n    row[j] += 1\n    print(row[j])\n",
                "1",
            ),
            // A store whose index is worked out after the row's read.
            ("int", "    g[i][j + 1] = 5\n", "1"),
        ];
        for (element, lines, value) in kept {
            let src = body(element, lines, value);
            assert_eq!(planned(&src), 0, "{src}");
        }
    }
}

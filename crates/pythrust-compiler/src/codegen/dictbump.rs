//! One search for `d[k] += v` on a dict of ints (D353), and for a
//! count kept through `get` (D354).
//!
//! `d[k] += v` lowers to the test for the key (which raises `KeyError`
//! when it fails), the entry's read, the arithmetic and the store: the
//! read and the store each search for the key again. Where the value
//! read is used for that one sum and the sum for that one store,
//! [`FnGen::bump_head`] makes one call in the test's place, which
//! searches once and updates the entry where it is. Its answer stands
//! in for the test, and says when the sum overflowed, which fails as
//! the sum's own check did.
//!
//! `-=` and `*=` are the same, and so is `d[k] = d[k] + v` spelled
//! out.
//!
//! `d[k] = d.get(k, n) + v` lowers to the same test, then the entry's
//! read where the key is there and `n` where it is not, and the sum
//! and the store where the two meet: a second search, or a third.
//! [`FnGen::tally_head`] makes one call in the test's place, which
//! updates the entry or adds it, and goes straight to what follows the
//! store. The IR is unchanged; `check`, `run` and the ownership passes
//! never see this.

use std::collections::BTreeMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::InstBuilder;

use super::{backend, dictread, rowuse, FnGen, Rt, OVERFLOW};
use crate::diag::Result;
use crate::ir::{Block, BlockId, Compound, Func, Inst, IntOp, LocalId, Operand, Rvalue, Term, Ty};
use crate::span::Span;

/// How many instructions of the block the test goes on to are made
/// with the test: the read, the arithmetic and the store.
pub(super) const MADE: usize = 3;

/// An update of a dict's int to make with one call, in place of the
/// test for its key that ends a block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bump {
    dict: Operand,
    key: Operand,
    op: IntOp,
    by: Operand,
    /// Where the arithmetic reports an overflow.
    span: Span,
    /// The test's flag, which the block then branches on.
    found: LocalId,
    /// The value read and the result, neither of which is defined.
    read: LocalId,
    sum: LocalId,
    /// The block the test goes on to when the key is there.
    pub(super) ok: BlockId,
}

/// The updates of `func` to make with one call, by the block the test
/// for the key ends. `apart` says which blocks are not emitted on
/// their own or end in another plan's call, and `gone` which are not
/// emitted at all: the block the test goes on to may itself end in
/// another plan's call, which is made after the store (D356).
pub(super) fn bumps(
    func: &Func,
    types: &[Compound],
    apart: impl Fn(BlockId) -> bool,
    gone: impl Fn(BlockId) -> bool,
) -> BTreeMap<BlockId, Bump> {
    let entries = dictread::entries(func);
    let heads = func.blocks.iter().enumerate();
    heads
        .filter_map(|(at, block)| {
            let bump = bump(func, block)?;
            let own = bump.ok.0 != at && !apart(BlockId(at)) && !gone(bump.ok);
            let once = entries[bump.ok.0] == 1;
            let temps = rowuse::only_used(func, bump.read) && rowuse::only_used(func, bump.sum);
            let fits = own && once && temps && ints(func, types, bump.dict);
            fits.then_some((BlockId(at), bump))
        })
        .collect()
}

/// The update `block` ends in the test for the key of, if the block
/// the test goes on to begins with that key's read, arithmetic on the
/// value read and the result's store under the same key.
fn bump(func: &Func, block: &Block) -> Option<Bump> {
    let Inst::Assign {
        dest: found,
        value: Rvalue::Contains { hay, needle },
        ..
    } = block.insts.last()?
    else {
        return None;
    };
    let Term::Branch {
        cond: Operand::Local(cond),
        then: ok,
        orelse,
    } = block.term
    else {
        return None;
    };
    let [Inst::Assign {
        dest: read,
        value: Rvalue::Index(d, k),
        ..
    }, Inst::Assign {
        dest: sum,
        value: Rvalue::Int(op, a, b),
        span,
    }, Inst::SetItem {
        list,
        index,
        value: Operand::Local(stored),
        ..
    }, ..] = func.blocks.get(ok.0)?.insts.as_slice()
    else {
        return None;
    };
    let held = Operand::Local(*read);
    // The value read is the left operand, or either one where the
    // order does not matter.
    let by = match (op, *a == held, *b == held) {
        (IntOp::Add | IntOp::Sub | IntOp::Mul, true, false) => *b,
        (IntOp::Add | IntOp::Mul, false, true) => *a,
        _ => return None,
    };
    let same = (d, k) == (hay, needle) && (list, index) == (hay, needle);
    let flag = cond == *found && ok != orelse;
    // The locals this makes without defining stand nowhere else in
    // what it reads.
    let temps = [*found, *read, *sum].map(Operand::Local);
    let apart =
        stored == sum && read != sum && ![*hay, *needle, by].iter().any(|o| temps.contains(o));
    (same && flag && apart).then_some(Bump {
        dict: *hay,
        key: *needle,
        op: *op,
        by,
        span: *span,
        found: *found,
        read: *read,
        sum: *sum,
        ok,
    })
}

/// A count kept in a dict to make with one call, in place of the test
/// for its key that ends a block: `d[k] = d.get(k, default) op by`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Tally {
    dict: Operand,
    key: Operand,
    op: IntOp,
    by: Operand,
    default: Operand,
    /// Where the arithmetic reports an overflow.
    span: Span,
    /// The test's flag.
    found: LocalId,
    /// The blocks that read the entry and that take the default, which
    /// are not emitted.
    arms: [BlockId; 2],
    /// The block both go on to, which begins with the sum and the
    /// store.
    pub(super) join: BlockId,
}

impl Tally {
    /// The blocks that are not emitted.
    pub(super) fn unemitted(&self) -> [BlockId; 2] {
        self.arms
    }
}

/// How many instructions of the block the arms meet in are made with
/// the test: the arithmetic and the store.
pub(super) const TALLIED: usize = 2;

/// The counts of `func` to make with one call, by the block the test
/// for the key ends; `apart` and `gone` are as for [`bumps`], and it is
/// the block the arms meet in that may end in another plan's call.
pub(super) fn tallies(
    func: &Func,
    types: &[Compound],
    apart: impl Fn(BlockId) -> bool,
    gone: impl Fn(BlockId) -> bool,
) -> BTreeMap<BlockId, Tally> {
    let entries = dictread::entries(func);
    let heads = func.blocks.iter().enumerate();
    heads
        .filter_map(|(at, block)| {
            let tally = tally(func, block)?;
            let blocks = [BlockId(at), tally.arms[0], tally.arms[1], tally.join];
            let distinct = (0..4).all(|i| (0..i).all(|j| blocks[i] != blocks[j]));
            let own = distinct && !blocks[..3].iter().any(|b| apart(*b)) && !gone(tally.join);
            let once =
                tally.arms.iter().all(|arm| entries[arm.0] == 1) && entries[tally.join.0] == 2;
            let fits = own && once && ints(func, types, tally.dict);
            fits.then_some((BlockId(at), tally))
        })
        .collect()
}

/// The count `block` ends in the test for the key of: one arm reads
/// the entry into a local, the other gives that local a default, and
/// the block both go on to begins with arithmetic on it and the
/// result's store under the same key.
fn tally(func: &Func, block: &Block) -> Option<Tally> {
    let Inst::Assign {
        dest: found,
        value: Rvalue::Contains { hay, needle },
        ..
    } = block.insts.last()?
    else {
        return None;
    };
    let Term::Branch {
        cond: Operand::Local(cond),
        then,
        orelse,
    } = block.term
    else {
        return None;
    };
    let (there, missing) = (func.blocks.get(then.0)?, func.blocks.get(orelse.0)?);
    let [Inst::Assign {
        dest: read,
        value: Rvalue::Index(d, k),
        ..
    }, Inst::Assign {
        dest: held,
        value: Rvalue::Use(Operand::Local(from)),
        ..
    }] = there.insts.as_slice()
    else {
        return None;
    };
    let [Inst::Assign {
        dest: other,
        value: Rvalue::Use(default),
        ..
    }] = missing.insts.as_slice()
    else {
        return None;
    };
    let (Term::Goto(join), Term::Goto(also)) = (&there.term, &missing.term) else {
        return None;
    };
    let [Inst::Assign {
        dest: sum,
        value: Rvalue::Int(op, a, b),
        span,
    }, Inst::SetItem {
        list,
        index,
        value: Operand::Local(stored),
        ..
    }, ..] = func.blocks.get(join.0)?.insts.as_slice()
    else {
        return None;
    };
    let current = Operand::Local(*held);
    let by = match (op, *a == current, *b == current) {
        (IntOp::Add | IntOp::Sub | IntOp::Mul, true, false) => *b,
        (IntOp::Add | IntOp::Mul, false, true) => *a,
        _ => return None,
    };
    let same = (d, k) == (hay, needle) && (list, index) == (hay, needle);
    let (join, also) = (*join, *also);
    let shape = cond == *found && join == also && from == read && other == held && stored == sum;
    // The locals this makes without defining stand nowhere else: the
    // value read and the sum in their two places, the local the arms
    // fill in its three.
    let temps = [*found, *read, *held, *sum];
    let named = [*hay, *needle, by, *default];
    let apart = (0..4).all(|i| (0..i).all(|j| temps[i] != temps[j]))
        && !named.iter().any(|o| temps.map(Operand::Local).contains(o));
    let unseen = rowuse::only_used(func, *read)
        && rowuse::only_used(func, *sum)
        && named_in(func, *held) == Some((3, 0))
        && named_in(func, *found) == Some((1, 1));
    (same && shape && apart && unseen).then_some(Tally {
        dict: *hay,
        key: *needle,
        op: *op,
        by,
        default: *default,
        span: *span,
        found: *found,
        arms: [then, orelse],
        join,
    })
}

/// How many instructions name `local`, and how many blocks end on it;
/// nothing for a parameter, which is named before any of them.
fn named_in(func: &Func, local: LocalId) -> Option<(usize, usize)> {
    let insts = func.blocks.iter().flat_map(|b| &b.insts);
    let ends = func.blocks.iter().filter(|b| match b.term {
        Term::Return(op) | Term::Branch { cond: op, .. } => op == Operand::Local(local),
        _ => false,
    });
    let given = func.params.iter().any(|p| p.0 == local.0);
    (!given).then(|| (insts.filter(|i| i.mentions(local)).count(), ends.count()))
}

/// Whether `dict` is a dict whose values are ints.
fn ints(func: &Func, types: &[Compound], dict: Operand) -> bool {
    let Ty::Dict(id) = func.ty(dict) else {
        return false;
    };
    matches!(types.get(id.0), Some(Compound::Dict(_, Ty::Int)))
}

impl FnGen<'_, '_, '_> {
    /// `block`, which ends in the test for `bump`'s key: the update is
    /// made in the test's place, a missing key goes where the test
    /// sent it, and an overflow fails as the arithmetic did.
    pub(super) fn bump_head(&mut self, block: &Block, bump: &Bump) -> Result<()> {
        let before = block.insts.len().saturating_sub(1);
        self.concat_insts(&block.insts[..before])?;
        let (d, k, by) = (
            self.operand(bump.dict),
            self.slot(bump.key),
            self.operand(bump.by),
        );
        let op = self.op_code(bump.op)?;
        let status = self.call_rt_value(Rt::DictBump, &[d, k, op, by])?;
        let overflow = self.b.ins().icmp_imm_s(IntCC::Equal, status, 2);
        self.fail_if(overflow, bump.span, OVERFLOW)?;
        let found = self.b.ins().icmp_imm_s(IntCC::NotEqual, status, 1);
        self.b.def_var(self.vars[bump.found.0], found);
        self.term(&block.term)
    }
}

impl FnGen<'_, '_, '_> {
    /// `block`, which ends in the test for `tally`'s key: the entry is
    /// updated or added in the test's place, an overflow fails as the
    /// arithmetic did, and what follows the store comes next.
    pub(super) fn tally_head(&mut self, block: &Block, tally: &Tally) -> Result<()> {
        let before = block.insts.len().saturating_sub(1);
        self.concat_insts(&block.insts[..before])?;
        let op = self.op_code(tally.op)?;
        let (d, k) = (self.operand(tally.dict), self.slot(tally.key));
        let (by, default) = (self.operand(tally.by), self.operand(tally.default));
        let status = self.call_rt_value(Rt::DictTally, &[d, k, op, by, default])?;
        let overflow = self.b.ins().icmp_imm_s(IntCC::Equal, status, 2);
        self.fail_if(overflow, tally.span, OVERFLOW)?;
        let found = self.b.ins().icmp_imm_s(IntCC::Equal, status, 0);
        self.b.def_var(self.vars[tally.found.0], found);
        let join = self.block(tally.join);
        self.b.ins().jump(join, &[]);
        Ok(())
    }

    /// The runtime's number for `op`.
    fn op_code(&mut self, op: IntOp) -> Result<cranelift_codegen::ir::Value> {
        let code = match op {
            IntOp::Add => 0,
            IntOp::Sub => 1,
            IntOp::Mul => 2,
            IntOp::FloorDiv | IntOp::Mod => {
                return Err(backend(
                    "a division planned as a dict's one-search update".to_string(),
                ));
            }
        };
        Ok(self.b.ins().iconst(cranelift_codegen::ir::types::I64, code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    /// How many updates in `f` in `src` are made with one call.
    fn planned(src: &str) -> usize {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        bumps(func, &program.types, |_| false, |_| false).len()
    }

    fn body(key: &str, value: &str, lines: &str, call: &str) -> String {
        format!("def f(d: dict[{key}, {value}], k: {key}, j: int) -> None:\n{lines}f({call}, 0)\n")
    }

    #[test]
    fn an_update_of_a_dicts_int_is_one_call() {
        let cases = [
            ("int", "    d[k] += 1\n", "{1: 2}, 1", 1),
            ("int", "    d[k] += j\n", "{1: 2}, 1", 1),
            ("int", "    d[k] -= j\n", "{1: 2}, 1", 1),
            ("int", "    d[k] *= 3\n", "{1: 2}, 1", 1),
            ("str", "    d[k] += 1\n", "{'a': 2}, 'a'", 1),
            // Another read of the entry, made first, is the amount.
            ("int", "    d[k] += d[k]\n", "{1: 2}, 1", 1),
            // Spelled out, with the value read on either side of what
            // commutes.
            ("int", "    d[k] = d[k] + j\n", "{1: 2}, 1", 1),
            ("int", "    d[k] = j * d[k]\n", "{1: 2}, 1", 1),
            (
                "int",
                "    for n in range(j):\n        d[n] += n\n",
                "{1: 2}, 1",
                1,
            ),
            (
                "int",
                "    try:\n        d[k] += 1\n    except KeyError:\n        d[j] -= 1\n",
                "{1: 2}, 1",
                2,
            ),
            // Two in a row, and one after the key's own test.
            ("int", "    d[k] += 1\n    d[k] *= 2\n", "{1: 2}, 1", 2),
            ("int", "    if k in d:\n        d[k] += 1\n", "{1: 2}, 1", 1),
        ];
        let nested = "def f(dd: dict[int, dict[int, int]], a: int, b: int) -> None:\n    dd[a][b] += 1\nf({1: {2: 3}}, 1, 2)\n";
        assert_eq!(planned(nested), 1, "{nested}");
        for (key, lines, call, count) in cases {
            let src = body(key, "int", lines, call);
            assert_eq!(planned(&src), count, "{src}");
        }
    }

    /// How many counts in `f` in `src` are made with one call.
    fn tallied(src: &str) -> usize {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        tallies(func, &program.types, |_| false, |_| false).len()
    }

    #[test]
    fn a_count_through_get_is_one_call() {
        let cases = [
            ("int", "    d[k] = d.get(k, 0) + 1\n", "{1: 2}, 1", 1),
            ("int", "    d[k] = d.get(k, 0) + j\n", "{1: 2}, 1", 1),
            ("int", "    d[k] = d.get(k, j) - 1\n", "{1: 2}, 1", 1),
            ("int", "    d[k] = 2 * d.get(k, 1)\n", "{1: 2}, 1", 1),
            ("str", "    d[k] = d.get(k, 0) + 1\n", "{'a': 2}, 'a'", 1),
            (
                "int",
                "    for n in range(j):\n        d[n] = d.get(n, 0) + 1\n",
                "{1: 2}, 1",
                1,
            ),
            (
                "int",
                "    d[k] = d.get(k, 0) + 1\n    d[j] = d.get(j, 0) + 1\n",
                "{1: 2}, 1",
                2,
            ),
            // A default that may be unbound is read before the test.
            (
                "int",
                "    if j > 0:\n        v = 1\n    d[k] = d.get(k, v) + 1\n",
                "{1: 2}, 1",
                1,
            ),
            // A key assigned in a loop's body is bound all through the
            // statement, and tested nowhere in it.
            (
                "int",
                "    for n in range(j):\n        m = n % 7\n        d[m] = d.get(m, 0) + 1\n",
                "{1: 2}, 1",
                1,
            ),
            // After an update, and before a plain read.
            (
                "int",
                "    d[k] += 1\n    d[k] = d.get(k, 0) + 1\n",
                "{1: 2}, 1",
                1,
            ),
            (
                "int",
                "    d[k] = d.get(k, 0) + 1\n    print(d[k])\n",
                "{1: 2}, 1",
                1,
            ),
        ];
        for (key, lines, call, count) in cases {
            let src = body(key, "int", lines, call);
            assert_eq!(tallied(&src), count, "{src}");
        }
    }

    #[test]
    fn any_other_use_of_get_keeps_its_own_calls() {
        let kept = [
            // The value read on the right of what does not commute.
            ("int", "int", "    d[k] = 1 - d.get(k, 0)\n", "{1: 2}, 1"),
            // Division, and an amount worked out after the read.
            ("int", "int", "    d[k] = d.get(k, 4) // 2\n", "{1: 2}, 1"),
            (
                "int",
                "int",
                "    d[k] = d.get(k, 0) + (j + 1)\n",
                "{1: 2}, 1",
            ),
            // An amount that may be unbound, checked after the read.
            (
                "int",
                "int",
                "    if j > 0:\n        v = 1\n    d[k] = d.get(k, 0) + v\n",
                "{1: 2}, 1",
            ),
            // A key spelled twice.
            (
                "int",
                "int",
                "    d[k % 7] = d.get(k % 7, 0) + 1\n",
                "{1: 2}, 1",
            ),
            // The value `get` gives as the amount of another read.
            ("int", "int", "    d[k] -= d.get(k, 0)\n", "{1: 2}, 1"),
            (
                "int",
                "int",
                "    d[k] = d.get(k, 0) + d.get(j, 0)\n",
                "{1: 2}, 1",
            ),
            // Another key stored under, and another read.
            ("int", "int", "    d[j] = d.get(k, 0) + 1\n", "{1: 2}, 1"),
            ("int", "int", "    d[k] = d.get(j, 0) + 1\n", "{1: 2}, 1"),
            // The value read kept, or only read.
            (
                "int",
                "int",
                "    n = d.get(k, 0)\n    d[k] = n + 1\n    print(n)\n",
                "{1: 2}, 1",
            ),
            ("int", "int", "    print(d.get(k, 0) + 1)\n", "{1: 2}, 1"),
            // Values that are not ints.
            (
                "int",
                "float",
                "    d[k] = d.get(k, 0.0) + 1.5\n",
                "{1: 2.5}, 1",
            ),
        ];
        for (key, value, lines, call) in kept {
            let src = body(key, value, lines, call);
            assert_eq!(tallied(&src), 0, "{src}");
        }
    }

    #[test]
    fn any_other_update_keeps_its_own_calls() {
        let kept = [
            // The value read on the right of what does not commute.
            ("int", "int", "    d[k] = j - d[k]\n", "{1: 2}, 1"),
            ("int", "int", "    d[k] -= d[k]\n", "{1: 2}, 1"),
            // An amount worked out, or checked as it is read, after
            // the entry's read: a sum, a local that may be unbound.
            ("int", "int", "    d[k] += j + 1\n", "{1: 2}, 1"),
            (
                "int",
                "int",
                "    if j > 0:\n        v = 1\n    d[k] += v\n",
                "{1: 2}, 1",
            ),
            // Division, which has its own failure.
            ("int", "int", "    d[k] //= 2\n", "{1: 2}, 1"),
            ("int", "int", "    d[k] %= 2\n", "{1: 2}, 1"),
            // Another key stored under, and another read.
            ("int", "int", "    d[j] = d[k] + 1\n", "{1: 2}, 1"),
            ("int", "int", "    d[k] = d[j] + 1\n", "{1: 2}, 1"),
            // The result kept.
            (
                "int",
                "int",
                "    n = d[k] + 1\n    d[k] = n\n    print(n)\n",
                "{1: 2}, 1",
            ),
            // Values that are not ints.
            ("int", "float", "    d[k] += 1.5\n", "{1: 2.5}, 1"),
            ("int", "str", "    d[k] += 'a'\n", "{1: 'b'}, 1"),
            // A plain store and a plain read.
            ("int", "int", "    d[k] = j\n", "{1: 2}, 1"),
            ("int", "int", "    print(d[k] + 1)\n", "{1: 2}, 1"),
        ];
        for (key, value, lines, call) in kept {
            let src = body(key, value, lines, call);
            assert_eq!(planned(&src), 0, "{src}");
        }
        // An amount that is a module variable read in a function, and
        // one in a cell.
        let module =
            "v = 1\ndef f(d: dict[int, int], k: int) -> None:\n    d[k] += v\nf({1: 2}, 1)\n";
        let cell = "def f(d: dict[int, int], k: int) -> None:\n    v = 0\n    def h() -> int:\n        nonlocal v\n        v += 1\n        return v\n    d[k] += v\n    print(h())\nf({1: 2}, 1)\n";
        for src in [module, cell] {
            assert_eq!(planned(src), 0, "{src}");
        }
    }
}

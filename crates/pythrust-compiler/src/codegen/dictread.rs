//! One search for `d[k]`.
//!
//! Lowering reads a dict entry as a test for the key (which raises
//! `KeyError` when it fails) and then the read, each a search of the
//! dict. Where the test ends a block and the read begins the block it
//! branches to, the read's search does for both: the runtime's read says
//! whether it found the key, and gives null when it did not.
//!
//! Nothing observable changes. Nothing runs between the test and the
//! read, so the dict is the same for both; the read's local is one that
//! only the read defines, null until then as every local is, and null
//! again on the path that raises, so that path releases nothing stale.
//!
//! The IR is unchanged; `check` and `run` never see this.

use std::collections::BTreeMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::InstBuilder;

use super::{FnGen, Rt};
use crate::diag::Result;
use crate::ir::{Block, BlockId, Func, Inst, LocalId, Operand, Rvalue, Term, Ty};

/// A dict read to make with one search: the test's operands and flag,
/// and the read's local, in the block `ok` the test branches to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Read {
    pub(super) hay: Operand,
    pub(super) needle: Operand,
    pub(super) found: LocalId,
    pub(super) dest: LocalId,
    pub(super) ok: BlockId,
}

/// How many branches and jumps of `func` go to each of its blocks.
pub(super) fn entries(func: &Func) -> Vec<usize> {
    let mut entries = vec![0_usize; func.blocks.len()];
    for block in &func.blocks {
        let targets = match block.term {
            Term::Goto(to) => vec![to],
            Term::Branch { then, orelse, .. } => vec![then, orelse],
            _ => Vec::new(),
        };
        targets.iter().for_each(|to| entries[to.0] += 1);
    }
    entries
}

/// The reads of `func` to make with one search, by the block their test
/// ends; `apart` says which blocks are not emitted on their own.
pub(super) fn reads(func: &Func, apart: impl Fn(BlockId) -> bool) -> BTreeMap<BlockId, Read> {
    let entries = entries(func);
    let mut defined = vec![0_usize; func.locals.len()];
    for block in &func.blocks {
        for inst in &block.insts {
            if let Inst::Assign { dest, .. } = inst {
                defined[dest.0] += 1;
            }
        }
    }
    let heads = func.blocks.iter().enumerate();
    heads
        .filter_map(|(at, block)| {
            let read = read(func, block)?;
            let once = entries[read.ok.0] == 1 && defined[read.dest.0] == 1;
            let own = !apart(BlockId(at)) && !apart(read.ok) && read.ok.0 != at;
            (once && own).then_some((BlockId(at), read))
        })
        .collect()
}

/// The read `block` ends in the test of, if the block it branches to
/// begins with that read.
fn read(func: &Func, block: &Block) -> Option<Read> {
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
    let Inst::Assign {
        dest,
        value: Rvalue::Index(d, k),
        ..
    } = func.blocks.get(ok.0)?.insts.first()?
    else {
        return None;
    };
    let dict = matches!(func.ty(*hay), Ty::Dict(_));
    let same = (d, k) == (hay, needle) && cond == *found && ok != orelse;
    // A parameter is defined before any block: not the read's alone.
    let fresh = dest != found && !func.params.iter().any(|p| p.0 == dest.0);
    (dict && same && fresh).then_some(Read {
        hay: *hay,
        needle: *needle,
        found: *found,
        dest: *dest,
        ok,
    })
}

impl FnGen<'_, '_, '_> {
    /// `block`, which ends in the test of `read`: the read is made in
    /// the test's place and says what the test would.
    pub(super) fn read_head(&mut self, block: &Block, read: &Read) -> Result<()> {
        let before = block.insts.len().saturating_sub(1);
        self.concat_insts(&block.insts[..before])?;
        let (d, k) = (self.operand(read.hay), self.slot(read.needle));
        let (v, status) = self.with_status(Rt::DictGet, &[d, k])?;
        let value = self.unslot(v, self.func.locals[read.dest.0]);
        self.b.def_var(self.vars[read.dest.0], value);
        let found = self.b.ins().icmp_imm_s(IntCC::Equal, status, 0);
        self.b.def_var(self.vars[read.found.0], found);
        self.term(&block.term)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    /// The one-search reads of `f` in `src`.
    fn planned(src: &str) -> Vec<Read> {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        reads(func, |_| false).into_values().collect()
    }

    fn body(params: &str, lines: &str, call: &str) -> String {
        format!("def f({params}) -> int:\n{lines}print(f({call}))\n")
    }

    #[test]
    fn a_dict_read_is_one_search_whatever_its_key_and_value() {
        let cases = [
            (
                "d: dict[int, int], k: int",
                "    return d[k]\n",
                "{1: 2}, 1",
            ),
            (
                "d: dict[str, int], k: str",
                "    return d[k] + d[k]\n",
                "{'a': 2}, 'a'",
            ),
            (
                "d: dict[int, str], k: int",
                "    return len(d[k])\n",
                "{1: 'x'}, 1",
            ),
            (
                "d: dict[int, list[int]], k: int",
                "    return len(d[k])\n",
                "{1: [2]}, 1",
            ),
            (
                "d: dict[int, float], k: int",
                "    return int(d[k])\n",
                "{1: 2.5}, 1",
            ),
            (
                "d: dict[int, dict[int, int]], k: int",
                "    return d[k][k]\n",
                "{1: {1: 2}}, 1",
            ),
            (
                "d: dict[int, int], k: int",
                "    total = 0\n    for i in range(k):\n        total += d[i]\n    return total\n",
                "{0: 2}, 1",
            ),
        ];
        let counts: Vec<usize> = cases
            .iter()
            .map(|(params, lines, call)| planned(&body(params, lines, call)).len())
            .collect();
        assert_eq!(counts, [1, 2, 1, 1, 1, 2, 1]);
    }

    #[test]
    fn a_test_that_is_not_a_reads_keeps_its_own_search() {
        let kept = [
            // A membership test of the program's own, a set, a list and
            // a store.
            (
                "d: dict[int, int], k: int",
                "    if k in d:\n        return 1\n    return 0\n",
                "{1: 2}, 1",
            ),
            (
                "d: set[int], k: int",
                "    if k in d:\n        return 1\n    return 0\n",
                "{1}, 1",
            ),
            ("d: list[int], k: int", "    return d[k]\n", "[1, 2], 1"),
            (
                "d: dict[int, int], k: int",
                "    d[k] = 3\n    return k\n",
                "{1: 2}, 1",
            ),
        ];
        for (params, lines, call) in kept {
            let src = body(params, lines, call);
            assert_eq!(planned(&src), [], "{src}");
        }
    }

    #[test]
    fn a_get_with_a_default_is_one_search_too() {
        // `d.get(k, 0)` is the same test and read, with the default
        // where the read's `KeyError` would be: on a miss the read's
        // local is null and nothing reads it.
        let src = body(
            "d: dict[int, int], k: int",
            "    return d.get(k, 0)\n",
            "{1: 2}, 1",
        );
        assert_eq!(planned(&src).len(), 1, "{src}");
    }

    #[test]
    fn a_read_after_its_own_test_is_the_reads_alone() {
        // `if k in d: return d[k]`: the program's test branches to a
        // block that begins with the read's test, not with the read.
        let src = body(
            "d: dict[int, int], k: int",
            "    if k in d:\n        return d[k]\n    return 0\n",
            "{1: 2}, 1",
        );
        assert_eq!(planned(&src).len(), 1, "{src}");
    }
}

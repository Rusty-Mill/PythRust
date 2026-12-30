//! A tuple key looked up by its fields, without the tuple.
//!
//! `d[(i, j)]` and `(i, j) in seen` make a tuple only to look it up and
//! drop it: an object and a buffer, allocated and freed, for each
//! search. A tuple of ints and bools is hashed and compared as its
//! slots, so the runtime can search by the slots alone. Where a tuple is
//! made of such fields just before the search and nothing else reads it,
//! the backend passes the fields and makes no tuple.
//!
//! Nothing observable changes. The tuple's local stays null, which every
//! release of it ignores. A read that misses raises `KeyError` holding
//! the key: the tuple is then made where the miss goes, from the same
//! fields, which nothing has changed since. The search finds exactly the
//! entry the tuple would, since the runtime hashes and compares such a
//! tuple by these slots.
//!
//! The IR is unchanged; `check` and `run` never see this.

use std::collections::BTreeMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{InstBuilder, StackSlotData, StackSlotKind, Value};

use super::dictread::{entries, Read};
use super::{FnGen, Rt};
use crate::diag::Result;
use crate::ir::{self, Block, BlockId, Compound, Func, Inst, LocalId, Operand, Rvalue, Term, Ty};

/// The searches of a function that are made by a key's fields.
#[derive(Debug, Default, PartialEq)]
pub(super) struct FieldKeys {
    /// Membership tests, by the tuple local each would have made: its
    /// fields.
    pub(super) tests: BTreeMap<LocalId, Vec<Operand>>,
    /// One-search reads ([`Read`]), by the block their test ends: the
    /// tuple local and its fields.
    pub(super) reads: BTreeMap<BlockId, (LocalId, Vec<Operand>)>,
    /// By the block a read's miss goes to, when that block reads the
    /// key: the instruction that makes the tuple, to run first there.
    pub(super) makes: BTreeMap<BlockId, Inst>,
}

/// A tuple made and then searched for: its local, its fields, and where
/// the two instructions are.
struct Site<'f> {
    tuple: LocalId,
    fields: &'f [Operand],
    block: BlockId,
    at: usize,
}

/// The searches of `func` to make by fields; `reads` are its one-search
/// reads, and `apart` says which blocks are not emitted on their own.
pub(super) fn plan(
    func: &Func,
    types: &[Compound],
    reads: &BTreeMap<BlockId, Read>,
    apart: impl Fn(BlockId) -> bool,
) -> FieldKeys {
    let entries = entries(func);
    let mut keys = FieldKeys::default();
    for site in sites(func, types) {
        let head = &func.blocks[site.block.0];
        let others = others(func, &site);
        let Some(others) = others else {
            continue;
        };
        if others.is_empty() {
            keys.tests.insert(site.tuple, site.fields.to_vec());
            continue;
        }
        // Read elsewhere: only as the key of the read this test guards,
        // and where a miss goes.
        let (Some(read), Term::Branch { orelse: miss, .. }) = (reads.get(&site.block), &head.term)
        else {
            continue;
        };
        let last = site.at + 2 == head.insts.len();
        let known = |(block, at): &(BlockId, usize)| (*block, *at) == (read.ok, 0) || block == miss;
        let alone =
            entries[miss.0] == 1 && *miss != site.block && *miss != read.ok && !apart(*miss);
        if !(last && alone && read.needle == Operand::Local(site.tuple) && others.iter().all(known))
        {
            continue;
        }
        keys.reads
            .insert(site.block, (site.tuple, site.fields.to_vec()));
        if others.iter().any(|(block, _)| block == miss) {
            keys.makes.insert(*miss, head.insts[site.at].clone());
        }
    }
    keys
}

/// Every tuple of ints and bools made once in `func` just before a
/// search of a dict or set keyed by its type.
fn sites<'f>(func: &'f Func, types: &[Compound]) -> Vec<Site<'f>> {
    let mut defined = vec![0_usize; func.locals.len()];
    let all = func.blocks.iter().flat_map(|block| &block.insts);
    for inst in all {
        if let Inst::Assign { dest, .. } = inst {
            defined[dest.0] += 1;
        }
    }
    let mut found = Vec::new();
    for (block, held) in func.blocks.iter().enumerate() {
        for (at, pair) in held.insts.windows(2).enumerate() {
            let Some((tuple, fields)) = searched(func, types, pair) else {
                continue;
            };
            if defined[tuple.0] == 1 && !func.params.contains(&tuple) {
                found.push(Site {
                    tuple,
                    fields,
                    block: BlockId(block),
                    at,
                });
            }
        }
    }
    found
}

/// The tuple local and fields of `pair`, when it makes a tuple of ints
/// and bools and then searches a table of that key type for it.
fn searched<'f>(
    func: &'f Func,
    types: &[Compound],
    pair: &'f [Inst],
) -> Option<(LocalId, &'f [Operand])> {
    let [Inst::Assign {
        dest: tuple,
        value: Rvalue::NewSeq(fields),
        ..
    }, Inst::Assign {
        value: Rvalue::Contains { hay, needle },
        ..
    }] = pair
    else {
        return None;
    };
    let key = func.locals[tuple.0];
    let Some(Compound::Tuple(parts)) = ir::compound(types, key) else {
        return None;
    };
    let plain = !parts.is_empty() && parts.iter().all(|ty| matches!(ty, Ty::Int | Ty::Bool));
    let keyed = match ir::compound(types, func.ty(*hay)) {
        Some(Compound::Dict(k, _) | Compound::Set(k)) => *k == key,
        _ => false,
    };
    (plain && keyed && *needle == Operand::Local(*tuple)).then_some((*tuple, fields.as_slice()))
}

/// Where `func` names the site's tuple besides making it, searching for
/// it and releasing it: `None` when a terminator does, which no search
/// by fields allows for.
fn others(func: &Func, site: &Site) -> Option<Vec<(BlockId, usize)>> {
    let local = Operand::Local(site.tuple);
    let mut out = Vec::new();
    for (block, held) in func.blocks.iter().enumerate() {
        let ends = match &held.term {
            Term::Branch { cond, .. } => *cond == local,
            Term::Return(value) => *value == local,
            _ => false,
        };
        if ends {
            return None;
        }
        for (at, inst) in held.insts.iter().enumerate() {
            let own = BlockId(block) == site.block && (at == site.at || at == site.at + 1);
            let dropped = matches!(inst, Inst::Release(l) | Inst::Forget(l) if *l == site.tuple);
            if !own && !dropped && inst.mentions(site.tuple) {
                out.push((BlockId(block), at));
            }
        }
    }
    Some(out)
}

impl FnGen<'_, '_, '_> {
    /// `fields` as slots on the stack: their address and count.
    fn key_fields(&mut self, fields: &[Operand]) -> (Value, Value) {
        let size = 8 * fields.len() as u32;
        let data = StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3);
        let slot = self.b.create_sized_stack_slot(data);
        for (k, field) in fields.iter().enumerate() {
            let v = self.slot(*field);
            self.b.ins().stack_store(self.cg.ptr, v, slot, 8 * k as i32);
        }
        let addr = self.b.ins().stack_addr(self.cg.ptr, slot, 0);
        let count = self.b.ins().iconst(self.cg.ptr, fields.len() as i64);
        (addr, count)
    }

    /// Leaves the tuple local null: no tuple is made, and a release of
    /// it does nothing.
    fn no_tuple(&mut self, tuple: LocalId) {
        let null = self.b.ins().iconst(self.cg.ptr, 0);
        self.b.def_var(self.vars[tuple.0], null);
    }

    /// Translates the two instructions `insts` starts with as one search
    /// by fields, if they are a planned membership test.
    pub(super) fn field_test(&mut self, insts: &[Inst]) -> Result<bool> {
        let [Inst::Assign { dest: tuple, .. }, Inst::Assign {
            dest,
            value: Rvalue::Contains { hay, needle },
            ..
        }, ..] = insts
        else {
            return Ok(false);
        };
        if *needle != Operand::Local(*tuple) {
            return Ok(false);
        }
        let Some(fields) = self.field_keys.tests.get(tuple).cloned() else {
            return Ok(false);
        };
        self.no_tuple(*tuple);
        let table = self.operand(*hay);
        let (addr, count) = self.key_fields(&fields);
        let found = self.call_rt_value(Rt::TableContainsFields, &[table, addr, count])?;
        self.b.def_var(self.vars[dest.0], found);
        Ok(true)
    }

    /// [`FnGen::read_head`] for a read whose key is `tuple` of `fields`:
    /// `block` ends in the tuple's making and the test.
    pub(super) fn field_read_head(
        &mut self,
        block: &Block,
        read: &Read,
        (tuple, fields): &(LocalId, Vec<Operand>),
    ) -> Result<()> {
        let before = block.insts.len().saturating_sub(2);
        self.concat_insts(&block.insts[..before])?;
        self.no_tuple(*tuple);
        let d = self.operand(read.hay);
        let (addr, count) = self.key_fields(fields);
        let (v, status) = self.with_status(Rt::DictGetFields, &[d, addr, count])?;
        let value = self.unslot(v, self.func.locals[read.dest.0]);
        self.b.def_var(self.vars[read.dest.0], value);
        let found = self.b.ins().icmp_imm_s(IntCC::Equal, status, 0);
        self.b.def_var(self.vars[read.found.0], found);
        self.term(&block.term)
    }
}

#[cfg(test)]
mod tests {
    use super::super::dictread;
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    /// What is planned for `f` in `src`: tests, reads, and tuples made
    /// where a miss goes.
    fn planned(src: &str) -> (usize, usize, usize) {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        let reads = dictread::reads(func, |_| false);
        let keys = plan(func, &program.types, &reads, |_| false);
        (keys.tests.len(), keys.reads.len(), keys.makes.len())
    }

    const DICT: &str = "d: dict[tuple[int, int], int], i: int, j: int";
    const CALL: &str = "{(1, 2): 3}, 1, 2";

    fn body(params: &str, lines: &str, call: &str) -> String {
        format!("def f({params}) -> int:\n{lines}print(f({call}))\n")
    }

    #[test]
    fn a_tuple_made_for_a_search_is_searched_by_its_fields() {
        // A read (whose miss needs the key), a `get` (whose miss does
        // not), and tests of a dict and a set, one with a bool field.
        let read = planned(&body(DICT, "    return d[(i, j)]\n", CALL));
        assert_eq!(read, (0, 1, 1));
        let get = planned(&body(DICT, "    return d.get((i, j), 0)\n", CALL));
        assert_eq!(get, (0, 1, 0));
        let test = "    if (i, j) in d:\n        return 1\n    return 0\n";
        assert_eq!(planned(&body(DICT, test, CALL)), (1, 0, 0));
        let set = planned(&body(
            "d: set[tuple[int, bool]], i: int",
            "    if (i, i > 0) in d and (i + 1, False) not in d:\n        return 1\n    return 0\n",
            "{(1, True)}, 1",
        ));
        assert_eq!(set, (2, 0, 0));
        let both =
            "    t = 0\n    if (i, j) in d:\n        t = d[(i, j)]\n    return t + d[(j, i)]\n";
        assert_eq!(planned(&body(DICT, both, CALL)), (1, 2, 2));
    }

    #[test]
    fn a_tuple_read_elsewhere_or_of_other_fields_is_made() {
        let kept = [
            // The key is a variable the program reads again, is stored,
            // holds a string, or is no tuple made there.
            (DICT, "    k = (i, j)\n    return d[k] + k[0]\n", CALL),
            (
                DICT,
                "    k = (i, j)\n    if k in d:\n        return k[1]\n    return 0\n",
                CALL,
            ),
            (DICT, "    d[(i, j)] = 4\n    return i\n", CALL),
            (
                "d: dict[tuple[int, str], int], i: int",
                "    return d[(i, 'a')]\n",
                "{(1, 'a'): 3}, 1",
            ),
            (
                "d: dict[tuple[int, int], int], k: tuple[int, int]",
                "    return d[k]\n",
                "{(1, 2): 3}, (1, 2)",
            ),
            (
                "d: list[tuple[int, int]], i: int",
                "    if (i, i) in d:\n        return 1\n    return 0\n",
                "[(1, 1)], 1",
            ),
        ];
        for (params, lines, call) in kept {
            let src = body(params, lines, call);
            assert_eq!(planned(&src), (0, 0, 0), "{src}");
        }
    }
}

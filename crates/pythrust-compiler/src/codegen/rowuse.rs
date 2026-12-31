//! One call for `g[i].append(v)` and for `len(g[i])` (D351), and for the
//! same through a dict's key (D352).
//!
//! Lowering uses a row as its read (which raises `IndexError` when it
//! fails), the append to it or its length, and the release of the row:
//! three calls, and a reference taken and given back. Where the row is
//! read for nothing but that one use, one call finds the row under the
//! outer list's borrow and appends to it or takes its length there.
//!
//! Nothing observable changes. Nothing that can fail or run code stands
//! between the row's read and its use, so the outer list is the same
//! for both; a row out of range raises the error the read raised, at
//! the read's span, and goes where the read's test went. The row's
//! local is never defined, so it stays null, as every local starts,
//! and its releases release nothing ([`FnGen::unread_rows`]).
//!
//! `d[k].append(v)` and `len(d[k])` on a dict of lists are the same:
//! the test for the key (which raises `KeyError` when it fails), the
//! list's read, the use and the release. One call searches for the key
//! and uses the list where it is, and says what the test would.
//!
//! The IR is unchanged; `check`, `run` and the ownership passes never
//! see this. [`super::gridwrite`] does the same for a store.

use std::collections::BTreeMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::InstBuilder;

use super::seq::LIST_INDEX;
use super::{dictread, gridwrite, FnGen, Rt};
use crate::diag::Result;
use crate::exc::ExcKind;
use crate::ir::{Block, BlockId, Compound, Func, Inst, LocalId, Operand, Rvalue, Term, Ty};
use crate::span::Span;

/// What a row is read for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// `g[i].append(value)`.
    Append(Operand),
    /// `len(g[i])`, into this local.
    Len(LocalId),
}

/// How a row is come by, and what says it is not there.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Via {
    /// By a list's index: where the row's read reports a failure, and
    /// goes when it raises.
    Index { span: Span, raised: BlockId },
    /// By a dict's key: the flag of the test for the key, which the
    /// block then branches on.
    Key { found: LocalId },
}

/// A use of a row to make with one call, in place of the row's read
/// that ends a block, or of the test for its key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Use {
    list: Operand,
    row: Operand,
    kind: Kind,
    via: Via,
    /// How many instructions of `ok` stand before the value's renames:
    /// the row's read, after a test for its key.
    lead: usize,
    /// The row's local, which is never defined.
    pub(super) local: LocalId,
    /// The block the read goes on to, and how many of its leading
    /// instructions are made with the read: the use, and before an
    /// append what only renames or converts its value.
    pub(super) ok: BlockId,
    pub(super) made: usize,
}

/// The uses of `func` to make with one call, by the block the row's
/// read ends; `apart` says which blocks are not emitted on their own.
pub(super) fn uses(
    func: &Func,
    types: &[Compound],
    apart: impl Fn(BlockId) -> bool,
) -> BTreeMap<BlockId, Use> {
    let entries = dictread::entries(func);
    let heads = func.blocks.iter().enumerate();
    heads
        .filter_map(|(at, block)| {
            let used = row_use(func, block).or_else(|| key_use(func, block))?;
            let own = used.ok.0 != at && !apart(BlockId(at)) && !apart(used.ok);
            let once = entries[used.ok.0] == 1;
            let plain = matches!(used.kind, Kind::Len(_));
            let fits =
                own && once && rows(func, types, used.list, plain) && only_used(func, used.local);
            fits.then_some((BlockId(at), used))
        })
        .collect()
}

/// The use `block` ends in the row's read of, if the block that read
/// goes on to begins with an append to that row or its length.
fn row_use(func: &Func, block: &Block) -> Option<Use> {
    let [.., Inst::Assign {
        dest: local,
        value: Rvalue::Index(list, row),
        span,
    }, Inst::Assign {
        dest: flag,
        value: Rvalue::Raised,
        ..
    }] = block.insts.as_slice()
    else {
        return None;
    };
    let (raised, ok) = gridwrite::branch(&block.term, *flag)?;
    let next = &func.blocks.get(ok.0)?.insts;
    let (kind, made) = use_of(func, next, *local, *flag, &[*list, *row])?;
    Some(Use {
        list: *list,
        row: *row,
        kind,
        via: Via::Index {
            span: *span,
            raised,
        },
        lead: 0,
        local: *local,
        ok,
        made,
    })
}

/// The use `block` ends in the test for the key of, if the block the
/// test goes on to when the key is there begins with the read of that
/// key's list, and then an append to it or its length.
fn key_use(func: &Func, block: &Block) -> Option<Use> {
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
    let next = &func.blocks.get(ok.0)?.insts;
    let Inst::Assign {
        dest: local,
        value: Rvalue::Index(d, k),
        ..
    } = next.first()?
    else {
        return None;
    };
    let dict = matches!(func.ty(*hay), Ty::Dict(_));
    let same = (d, k) == (hay, needle) && cond == *found && ok != orelse && local != found;
    let (kind, made) = use_of(func, next.get(1..)?, *local, *found, &[*hay, *needle])?;
    (dict && same).then_some(Use {
        list: *hay,
        row: *needle,
        kind,
        via: Via::Key { found: *found },
        lead: 1,
        local: *local,
        ok,
        made: made + 1,
    })
}

/// The use of the row `local` that `next` begins with, and how many
/// instructions it and what stands before it are.
///
/// What stands before an append is made before the row is read, where
/// it stood after: it may only rename or convert a value, which
/// neither fails nor is seen, into a local that is none of `named`,
/// which the read is made with, and without naming `flag`, which the
/// call that follows it defines.
fn use_of(
    func: &Func,
    next: &[Inst],
    local: LocalId,
    flag: LocalId,
    named: &[Operand],
) -> Option<(Kind, usize)> {
    let before = next.iter().take_while(|i| renames(func, i, flag, named));
    let made = before.count();
    let kind = match next.get(made)? {
        Inst::Append {
            list: Operand::Local(into),
            value,
            ..
        } if *into == local => Kind::Append(*value),
        Inst::Assign {
            dest,
            value: Rvalue::Len(Operand::Local(of)),
            ..
        } if *of == local && made == 0 => Kind::Len(*dest),
        _ => return None,
    };
    Some((kind, made + 1))
}

/// Whether `inst` only renames or converts a number or a bool, into a
/// local that is none of `named`, naming `flag` nowhere. Such a local holds nothing counted,
/// so it owes no release where the row's read raises.
fn renames(func: &Func, inst: &Inst, flag: LocalId, named: &[Operand]) -> bool {
    let Inst::Assign { dest, value, .. } = inst else {
        return false;
    };
    let number = matches!(func.locals[dest.0], Ty::Int | Ty::Float | Ty::Bool);
    let (Rvalue::Use(from) | Rvalue::ToFloat(from) | Rvalue::BoolToInt(from)) = value else {
        return false;
    };
    let flagged = *dest == flag || *from == Operand::Local(flag);
    number && !flagged && !named.contains(&Operand::Local(*dest))
}

/// Whether `list` is a list of lists, or a dict whose values are
/// lists: of anything when `any`, else of numbers or bools, whose slot
/// is a value with nothing to count.
fn rows(func: &Func, types: &[Compound], list: Operand, any: bool) -> bool {
    let element = |ty: Ty| match ty {
        Ty::List(id) => match types.get(id.0) {
            Some(Compound::List(element)) => Some(*element),
            _ => None,
        },
        _ => None,
    };
    let row = match func.ty(list) {
        Ty::Dict(id) => match types.get(id.0) {
            Some(Compound::Dict(_, value)) => Some(*value),
            _ => None,
        },
        ty => element(ty),
    };
    let Some(row) = row else {
        return false;
    };
    match element(row) {
        Some(Ty::Int | Ty::Float | Ty::Bool) => true,
        Some(_) => any,
        None => false,
    }
}

/// Whether the row `row` is named by its read and its one use and
/// otherwise only released: nothing else then sees that it was never
/// read.
pub(super) fn only_used(func: &Func, row: LocalId) -> bool {
    let insts = || func.blocks.iter().flat_map(|b| &b.insts);
    let named = insts().filter(|i| i.mentions(row) && **i != Inst::Release(row));
    let ended = func.blocks.iter().any(|b| match b.term {
        Term::Return(op) | Term::Branch { cond: op, .. } => op == Operand::Local(row),
        _ => false,
    });
    let given = func.params.iter().any(|p| p.0 == row.0);
    named.count() == 2 && !ended && !given
}

impl FnGen<'_, '_, '_> {
    /// `block`, which ends in the read of `used`'s row or the test for
    /// its key: the use is made in its place, and a row that is not
    /// there goes where it did.
    pub(super) fn use_head(&mut self, block: &Block, used: &Use) -> Result<()> {
        let (ends, push, len) = match used.via {
            Via::Index { .. } => (2, Rt::SeqPush2, Rt::SeqLen2),
            Via::Key { .. } => (1, Rt::DictPush, Rt::DictLenOf),
        };
        let before = block.insts.len().saturating_sub(ends);
        self.concat_insts(&block.insts[..before])?;
        let g = self.operand(used.list);
        let i = match used.via {
            Via::Index { .. } => self.operand(used.row),
            Via::Key { .. } => self.slot(used.row),
        };
        // Whether the row is there.
        let there = match used.kind {
            Kind::Append(value) => {
                let next = &self.func.blocks[used.ok.0].insts;
                let renames = next.get(used.lead..used.made.saturating_sub(1));
                self.concat_insts(renames.unwrap_or_default())?;
                let v = self.slot(value);
                let status = self.call_rt_value(push, &[g, i, v])?;
                // A list's append says 1 for a row out of range, a
                // dict's for a key it found.
                let found = i64::from(matches!(used.via, Via::Key { .. }));
                self.b.ins().icmp_imm_s(IntCC::Equal, status, found)
            }
            Kind::Len(dest) => {
                let n = self.call_rt_value(len, &[g, i])?;
                let there = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, n, 0);
                // The length's local keeps what it held when the row is
                // not there, as it did when the read raised first.
                let var = self.vars[dest.0];
                let held = self.b.use_var(var);
                let kept = self.b.ins().select(there, n, held);
                self.b.def_var(var, kept);
                there
            }
        };
        match used.via {
            Via::Key { found } => {
                self.b.def_var(self.vars[found.0], there);
                self.term(&block.term)
            }
            Via::Index { span, raised } => {
                let missing = self.b.ins().icmp_imm_s(IntCC::Equal, there, 0);
                self.raise_to = Some((raised, None));
                let done = self.raise_if(missing, ExcKind::Index, LIST_INDEX, span);
                self.raise_to = None;
                done?;
                let ok = self.block(used.ok);
                self.b.ins().jump(ok, &[]);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    /// How many uses of a row in `f` in `src` are made with one call.
    fn planned(src: &str) -> usize {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        uses(func, &program.types, |_| false).len()
    }

    fn body(element: &str, lines: &str, value: &str) -> String {
        format!("def f(g: list[list[{element}]], i: int, j: int) -> None:\n{lines}f([[{value}]], 0, 0)\n")
    }

    #[test]
    fn an_append_to_a_row_and_a_rows_length_are_one_call() {
        let cases = [
            ("int", "    g[i].append(j)\n", "1", 1),
            ("int", "    g[i].append(5)\n    g[-1].append(i)\n", "1", 2),
            ("float", "    g[i].append(2.5)\n", "1.5", 1),
            // A name for the value, which cannot fail.
            ("float", "    v = 2.5\n    g[i].append(v)\n", "1.5", 1),
            ("bool", "    g[i].append(True)\n", "False", 1),
            ("int", "    print(len(g[i]))\n", "1", 1),
            // Beside another read of the row, which is its own.
            ("int", "    print(len(g[i]), g[i])\n", "1", 1),
            // Under a loop over the outer list: the row's read was not
            // made through the loop's hold, and neither is this. The
            // hold is a reader, and admits another.
            ("int", "    for row in g:\n        print(len(g[i]), row)\n", "1", 1),
            ("int", "    for row in g:\n        g[i].append(j)\n        break\n", "1", 1),
            // A length whatever the row holds.
            ("str", "    print(len(g[i]))\n", "'a'", 1),
            ("list[int]", "    print(len(g[i]))\n", "[1]", 1),
            (
                "int",
                "    for k in range(len(g[i])):\n        print(k)\n",
                "1",
                1,
            ),
            (
                "int",
                "    try:\n        g[i].append(j)\n    except IndexError:\n        print(len(g[j]))\n",
                "1",
                2,
            ),
        ];
        for (element, lines, value, count) in cases {
            let src = body(element, lines, value);
            assert_eq!(planned(&src), count, "{src}");
        }
    }

    #[test]
    fn only_a_number_is_renamed_before_the_rows_read() {
        let src = "def f(g: list[list[int]], s: str, n: int) -> None:\n    t = s\n    m = n\n    print(t, m)\nf([[1]], 'a', 0)\n";
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let func = program.funcs.iter().find(|f| f.name == "f").expect("f");
        let copies = func.blocks.iter().flat_map(|b| &b.insts).filter(|i| {
            matches!(
                i,
                Inst::Assign {
                    value: Rvalue::Use(Operand::Local(_)),
                    ..
                }
            )
        });
        let kinds: Vec<(Ty, bool)> = copies
            .map(|i| match i {
                Inst::Assign { dest, .. } => (
                    func.locals[dest.0],
                    renames(func, i, LocalId(usize::MAX), &[]),
                ),
                _ => (Ty::None, false),
            })
            .collect();
        // A copy of a string is no rename, a copy of an int is one, and
        // not into a local the read is made with.
        assert!(kinds.contains(&(Ty::Str, false)), "{kinds:?}");
        assert!(kinds.contains(&(Ty::Int, true)), "{kinds:?}");
        let int_copy = func.blocks.iter().flat_map(|b| &b.insts).find(|i| {
            matches!(i, Inst::Assign { dest, value: Rvalue::Use(_), .. } if func.locals[dest.0] == Ty::Int)
        });
        let Some(Inst::Assign { dest, .. }) = int_copy else {
            panic!("no int copy");
        };
        let copy = int_copy.expect("an int copy");
        let none = LocalId(usize::MAX);
        assert!(!renames(func, copy, none, &[Operand::Local(*dest)]));
        // Nor one that writes or reads the flag the call defines.
        let Some(Inst::Assign {
            value: Rvalue::Use(Operand::Local(from)),
            ..
        }) = int_copy
        else {
            panic!("no int copy of a local");
        };
        assert!(renames(func, copy, none, &[]));
        assert!(!renames(func, copy, *dest, &[]));
        assert!(!renames(func, copy, *from, &[]));
    }

    #[test]
    fn a_checked_value_keeps_the_appends_own_calls() {
        // A local that may be unbound, a module variable read in a
        // function and a variable in a cell are checked as they are
        // read, after the row's read.
        let unbound =
            "def f(g: list[list[int]], i: int) -> None:\n    if i > 0:\n        v = 1\n    g[i].append(v)\nf([[1]], 0)\n";
        let module =
            "v = 0\ndef f(g: list[list[int]], i: int) -> None:\n    g[i].append(v)\nf([[1]], 0)\n";
        let cell = "def f(g: list[list[int]], i: int) -> None:\n    v = 0\n    def h() -> int:\n        nonlocal v\n        v += 1\n        return v\n    g[i].append(v)\n    print(h())\nf([[1]], 0)\n";
        for src in [unbound, module, cell] {
            assert_eq!(planned(src), 0, "{src}");
            // And the same through a dict's key.
            let keyed = src
                .replace("list[list[int]]", "dict[int, list[int]]")
                .replace("f([[1]], 0)", "f({0: [1]}, 0)");
            assert_ne!(keyed, src);
            assert_eq!(planned(&keyed), 0, "{keyed}");
        }
    }

    fn keyed(key: &str, value: &str, lines: &str, call: &str) -> String {
        format!("def f(d: dict[{key}, list[{value}]], k: {key}, j: int) -> None:\n{lines}f({call}, 0)\n")
    }

    #[test]
    fn an_append_to_a_dicts_list_and_its_length_are_one_call() {
        let cases = [
            ("int", "int", "    d[k].append(j)\n", "{1: [2]}, 1", 1),
            ("str", "int", "    d[k].append(5)\n", "{'a': [2]}, 'a'", 1),
            ("str", "float", "    d[k].append(2.5)\n", "{'a': [2.5]}, 'a'", 1),
            ("int", "bool", "    d[k].append(True)\n", "{1: [False]}, 1", 1),
            ("int", "int", "    print(len(d[k]))\n", "{1: [2]}, 1", 1),
            // A length whatever the list holds.
            ("str", "str", "    print(len(d[k]))\n", "{'a': ['b']}, 'a'", 1),
            (
                "int",
                "int",
                "    try:\n        d[k].append(j)\n    except KeyError:\n        print(len(d[j]))\n",
                "{1: [2]}, 1",
                2,
            ),
            (
                "int",
                "int",
                "    for n in range(j):\n        d[n].append(n)\n",
                "{1: [2]}, 1",
                1,
            ),
        ];
        for (key, value, lines, call, count) in cases {
            let src = keyed(key, value, lines, call);
            assert_eq!(planned(&src), count, "{src}");
        }
    }

    #[test]
    fn any_other_use_of_a_dicts_list_keeps_its_own_calls() {
        let kept = [
            // A value worked out after the list's read by what may fail.
            ("int", "int", "    d[k].append(j + 1)\n", "{1: [2]}, 1"),
            // A list of anything counted: the value gains a reference.
            ("int", "str", "    d[k].append('a')\n", "{1: ['b']}, 1"),
            // A list with more than the one use, and a plain read.
            (
                "int",
                "int",
                "    xs = d[k]\n    xs.append(j)\n    print(xs)\n",
                "{1: [2]}, 1",
            ),
            ("int", "int", "    print(d[k])\n", "{1: [2]}, 1"),
            // Another method, and the dict's own length.
            ("int", "int", "    d[k].sort()\n", "{1: [2]}, 1"),
            ("int", "int", "    print(len(d))\n", "{1: [2]}, 1"),
            // A default in the key's place: no `KeyError` to raise.
            (
                "int",
                "int",
                "    print(len(d.get(k, [])))\n",
                "{1: [2]}, 1",
            ),
        ];
        for (key, value, lines, call) in kept {
            let src = keyed(key, value, lines, call);
            assert_eq!(planned(&src), 0, "{src}");
        }
    }

    #[test]
    fn any_other_use_of_a_row_keeps_its_own_calls() {
        let kept = [
            // A value worked out after the row's read by what may fail
            // or run code: the row's error comes first.
            ("int", "    g[i].append(j + 1)\n", "1"),
            ("int", "    g[i].append(len(g))\n", "1"),
            ("bool", "    g[i].append(j > 0)\n", "False"),
            ("int", "    g[i].append(g[j][i])\n", "1"),
            // A row of anything counted: the value gains a reference.
            ("str", "    g[i].append('a')\n", "'b'"),
            ("list[int]", "    g[i].append([1])\n", "[1]"),
            // A row with more than the one use.
            (
                "int",
                "    row = g[i]\n    row.append(j)\n    print(row)\n",
                "1",
            ),
            ("int", "    row = g[i]\n    print(len(row), row)\n", "1"),
            // Another method, and one index.
            ("int", "    g[i].extend([j])\n", "1"),
            ("int", "    g[i].sort()\n", "1"),
            ("int", "    g.append([j])\n", "1"),
            ("int", "    print(len(g))\n", "1"),
        ];
        for (element, lines, value) in kept {
            let src = body(element, lines, value);
            assert_eq!(planned(&src), 0, "{src}");
        }
    }
}

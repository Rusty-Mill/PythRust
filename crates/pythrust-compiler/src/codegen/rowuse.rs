//! One call for `g[i].append(v)` and for `len(g[i])` (D351).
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

/// A use of a row to make with one call, in place of the row's read
/// that ends a block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Use {
    list: Operand,
    row: Operand,
    kind: Kind,
    /// Where the row's read reports a failure, and goes when it raises.
    span: Span,
    raised: BlockId,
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
            let used = row_use(func, block)?;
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
    // What stands before an append is made before the row is read,
    // where it stood after: it may only rename or convert a value,
    // which neither fails nor is seen, into a local the read is not
    // made with.
    let before = next.iter().take_while(|i| renames(func, i, &[*list, *row]));
    let made = before.count();
    let kind = match next.get(made)? {
        Inst::Append {
            list: Operand::Local(into),
            value,
            ..
        } if into == local => Kind::Append(*value),
        Inst::Assign {
            dest,
            value: Rvalue::Len(Operand::Local(of)),
            ..
        } if of == local && made == 0 => Kind::Len(*dest),
        _ => return None,
    };
    Some(Use {
        list: *list,
        row: *row,
        kind,
        span: *span,
        raised,
        local: *local,
        ok,
        made: made + 1,
    })
}

/// Whether `inst` only renames or converts a number or a bool, into a
/// local that is none of `named`. Such a local holds nothing counted,
/// so it owes no release where the row's read raises.
fn renames(func: &Func, inst: &Inst, named: &[Operand]) -> bool {
    let Inst::Assign { dest, value, .. } = inst else {
        return false;
    };
    let number = matches!(func.locals[dest.0], Ty::Int | Ty::Float | Ty::Bool);
    let plain = matches!(
        value,
        Rvalue::Use(_) | Rvalue::ToFloat(_) | Rvalue::BoolToInt(_)
    );
    plain && number && !named.contains(&Operand::Local(*dest))
}

/// Whether `list` is a list of lists: of anything when `any`, else of
/// numbers or bools, whose slot is a value with nothing to count.
fn rows(func: &Func, types: &[Compound], list: Operand, any: bool) -> bool {
    let element = |ty: Ty| match ty {
        Ty::List(id) => match types.get(id.0) {
            Some(Compound::List(element)) => Some(*element),
            _ => None,
        },
        _ => None,
    };
    let Some(row) = element(func.ty(list)) else {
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
fn only_used(func: &Func, row: LocalId) -> bool {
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
    /// `block`, which ends in the read of `used`'s row: the use is made
    /// in the read's place, and a row out of range goes where the
    /// read's did.
    pub(super) fn use_head(&mut self, block: &Block, used: &Use) -> Result<()> {
        let before = block.insts.len().saturating_sub(2);
        self.concat_insts(&block.insts[..before])?;
        let (g, i) = (self.operand(used.list), self.operand(used.row));
        let missing = match used.kind {
            Kind::Append(value) => {
                let next = &self.func.blocks[used.ok.0].insts;
                self.concat_insts(&next[..used.made.saturating_sub(1)])?;
                let v = self.slot(value);
                let status = self.call_rt_value(Rt::SeqPush2, &[g, i, v])?;
                self.b.ins().icmp_imm_s(IntCC::Equal, status, 1)
            }
            Kind::Len(dest) => {
                let n = self.call_rt_value(Rt::SeqLen2, &[g, i])?;
                self.b.def_var(self.vars[dest.0], n);
                self.b.ins().icmp_imm_s(IntCC::SignedLessThan, n, 0)
            }
        };
        self.raise_to = Some((used.raised, None));
        let raised = self.raise_if(missing, ExcKind::Index, LIST_INDEX, used.span);
        self.raise_to = None;
        raised?;
        let ok = self.block(used.ok);
        self.b.ins().jump(ok, &[]);
        Ok(())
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
                Inst::Assign { dest, .. } => (func.locals[dest.0], renames(func, i, &[])),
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
        assert!(!renames(func, copy, &[Operand::Local(*dest)]));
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

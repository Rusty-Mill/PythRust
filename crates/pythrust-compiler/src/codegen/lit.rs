//! Locals that only ever hold a string literal. A literal's object is
//! shared and its references are not counted (`pt_static_str`), so a
//! `Retain` or `Release` of such a local is a call that does nothing,
//! and one that nothing reads need not be fetched at all. An f-string
//! makes several of each: its text pieces, and the empty conversion and
//! spec of every field that has neither. IR and ownership stay as they
//! are; only the calls are left out.

use std::collections::HashSet;

use crate::ir::{Func, Inst, LocalId, Operand, Rvalue, Term};

/// What [`literals`] finds in a function.
#[derive(Default)]
pub(super) struct Literals {
    /// Locals, never parameters, whose every definition is a string
    /// literal: counting them is skipped.
    pub(super) only: HashSet<LocalId>,
    /// Those of them that are never read: they are not fetched either.
    pub(super) unread: HashSet<LocalId>,
}

/// The literal-only locals of `f`. A local any instruction but an
/// assignment or a count names is left out, since such an instruction
/// may define it.
pub(super) fn literals(f: &Func) -> Literals {
    let mut only = HashSet::new();
    let mut other = HashSet::new();
    let mut read = HashSet::new();
    let insts = || f.blocks.iter().flat_map(|b| &b.insts);
    for inst in insts() {
        let Inst::Assign { dest, value, .. } = inst else {
            continue;
        };
        match value {
            Rvalue::StrLit(_) => _ = only.insert(*dest),
            _ => _ = other.insert(*dest),
        }
        read.extend(value.operands().into_iter().filter_map(local));
    }
    only.retain(|l| !other.contains(l) && !f.params.contains(l));
    for inst in insts() {
        let counted = matches!(
            inst,
            Inst::Assign { .. } | Inst::Retain(_) | Inst::Release(_) | Inst::Forget(_)
        );
        if !counted {
            only.retain(|l| !inst.mentions(*l));
        }
    }
    for block in &f.blocks {
        if let Term::Return(v) | Term::Branch { cond: v, .. } = &block.term {
            read.extend(local(*v));
        }
    }
    let unread = only.iter().copied().filter(|l| !read.contains(l)).collect();
    Literals { only, unread }
}

fn local(op: Operand) -> Option<LocalId> {
    match op {
        Operand::Local(l) => Some(l),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    fn found(src: &str) -> Vec<(usize, usize)> {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let p = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        super::super::emit(&p, &|d| d.message.clone()).expect("emit");
        p.funcs
            .iter()
            .map(|f| {
                let l = literals(f);
                assert!(l.unread.is_subset(&l.only));
                (l.only.len(), l.unread.len())
            })
            .collect()
    }

    #[test]
    fn an_f_strings_pieces_are_literals_and_its_empty_specs_unread() {
        // `"item "`, `": "` and `"!"` are read by the join. A field shown
        // as it stands has no conversion or spec to fetch (D332); one
        // with a layout has, and its empty conversion is read by nothing.
        let src =
            "def f(i: int, s: str) -> str:\n    return f\"item {i}: {s}!\"\nprint(f(1, \"x\"))\n";
        assert_eq!(found(src)[1], (3, 0));
        let src =
            "def f(i: int, s: str) -> str:\n    return f\"item {i:>3}: {s}!\"\nprint(f(1, \"x\"))\n";
        assert_eq!(found(src)[1], (6, 2));
    }

    #[test]
    fn a_local_that_may_hold_another_string_is_counted() {
        // `s` is a literal on one path and a concat on the other; a
        // parameter is the caller's; `t` only ever holds literals.
        let src = "def f(n: int, p: str) -> str:\n    s = \"a\"\n    t = \"b\"\n    if n > 0:\n        s = p + \"c\"\n        t = \"d\"\n    return s + t\nprint(f(1, \"x\"))\n";
        let (only, unread) = found(src)[1];
        // `t`, and the temporaries of `"a"`, `"b"`, `"c"`, `"d"` as
        // lowering made them, but never `s` or `p`: checked by running
        // the corpus, here that some are found and none is unread.
        assert!(only >= 1 && unread == 0, "{only} {unread}");
    }
}

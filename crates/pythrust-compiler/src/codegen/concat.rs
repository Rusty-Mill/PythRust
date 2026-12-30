//! Adjacent, single-use string prefixes only (#807, D64).
//! IR/ownership stay unchanged. Never move operand evaluation across an
//! allocation: the tail is an unchanged borrowed parameter, already live.

use super::{FnGen, Rt};
use crate::diag::Result;
use crate::ir::{Func, Inst, LocalId, Operand, Rvalue, Term, Ty};

/// Exactly two consecutive assignments; no look-through of checks or RC.
fn candidate(f: &Func, insts: &[Inst]) -> Option<(LocalId, LocalId, [Operand; 3])> {
    let [Inst::Assign {
        dest: prefix,
        value: Rvalue::Concat(a, b),
        ..
    }, Inst::Assign {
        dest,
        value: Rvalue::Concat(Operand::Local(p), c),
        ..
    }, ..] = insts
    else {
        return None;
    };
    let Operand::Local(tail) = c else {
        return None;
    };
    if p != prefix
        || dest == prefix
        || f.names.contains_key(prefix)
        || f.params.contains(prefix)
        || !f.params.contains(tail)
        || !f.borrowed.contains(tail)
        || [*a, *b, *c].contains(&Operand::Local(*prefix))
        || [*a, *b, *c].contains(&Operand::Local(*dest))
        || [*a, *b, *c].iter().any(|v| f.ty(*v) != Ty::Str)
    {
        return None;
    }
    let mut definitions = 0;
    let mut reads = 0;
    for block in &f.blocks {
        if matches!(block.term, Term::Return(v) | Term::Branch { cond: v, .. }
            if v == Operand::Local(*prefix))
        {
            return None;
        }
        for inst in &block.insts {
            if !inst.mentions(*prefix) {
                continue;
            }
            match inst {
                Inst::Assign {
                    dest: d,
                    value: Rvalue::Concat(x, y),
                    ..
                } if d == prefix && ![*x, *y].contains(&Operand::Local(*prefix)) => {
                    definitions += 1
                }
                Inst::Assign {
                    dest: d,
                    value: Rvalue::Concat(Operand::Local(l), rhs),
                    ..
                } if d == dest && l == prefix && rhs == c => reads += 1,
                Inst::Release(l) | Inst::Forget(l) if l == prefix => {}
                _ => return None,
            }
        }
    }
    (definitions == 1 && reads == 1).then_some((*prefix, *dest, [*a, *b, *c]))
}

/// `t = s + b` whose next instruction to mention `s` is the `Release(s)`
/// of `s = s + b` or `s += b` (D320): `(t, s, b, k)`, the release being
/// `insts[k]`. The release shows that `s` holds a counted reference of
/// its own, which the runtime's append may then take over; a borrowed
/// `s` is never released. Only assignments of constants to other locals
/// may stand between, so nothing reads `s` or `t` before the release.
fn appended(f: &Func, insts: &[Inst]) -> Option<(LocalId, LocalId, Operand, usize)> {
    let [Inst::Assign {
        dest,
        value: Rvalue::Concat(Operand::Local(s), b),
        ..
    }, rest @ ..] = insts
    else {
        return None;
    };
    if dest == s || *b == Operand::Local(*s) || *b == Operand::Local(*dest) {
        return None;
    }
    if f.params.contains(s) || f.ty(Operand::Local(*s)) != Ty::Str || f.ty(*b) != Ty::Str {
        return None;
    }
    for (k, inst) in rest.iter().enumerate() {
        match inst {
            Inst::Release(l) if l == s => return Some((*dest, *s, *b, k + 1)),
            Inst::Assign {
                dest: d,
                value: Rvalue::Use(Operand::Bool(_) | Operand::Int(_)),
                ..
            } if d != s && d != dest && *b != Operand::Local(*d) => {}
            _ => return None,
        }
    }
    None
}

impl FnGen<'_, '_, '_> {
    pub(super) fn concat_insts(&mut self, insts: &[Inst]) -> Result<()> {
        let mut i = 0;
        while i < insts.len() {
            if let Some((prefix, dest, args)) = candidate(self.func, &insts[i..]) {
                let value = self.rt_on(Rt::StrConcat3, &args)?;
                self.forget(prefix);
                self.b.def_var(self.vars[dest.0], value);
                i += 2;
            } else if let Some((dest, s, b, k)) = appended(self.func, &insts[i..]) {
                // The append takes `s`'s reference, so its release is
                // not emitted; what stood between is.
                let value = self.rt_on(Rt::StrAppend, &[Operand::Local(s), b])?;
                self.b.def_var(self.vars[dest.0], value);
                self.forget(s);
                for inst in &insts[i + 1..i + k] {
                    self.inst(inst)?;
                }
                i += k + 1;
            } else {
                self.inst(&insts[i])?;
                i += 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    fn program(src: &str) -> crate::ir::Program {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let p = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        super::super::emit(&p, &|d| d.message.clone()).expect("emit");
        p
    }

    fn sites(p: &crate::ir::Program) -> usize {
        p.funcs
            .iter()
            .map(|f| {
                f.blocks
                    .iter()
                    .map(|b| {
                        let (mut i, mut count) = (0, 0);
                        while i < b.insts.len() {
                            if candidate(f, &b.insts[i..]).is_some() {
                                count += 1;
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                        count
                    })
                    .sum::<usize>()
            })
            .sum()
    }

    fn appends(p: &crate::ir::Program) -> usize {
        let per_block = |f: &Func, insts: &[Inst]| {
            (0..insts.len())
                .filter(|i| appended(f, &insts[*i..]).is_some())
                .count()
        };
        p.funcs
            .iter()
            .map(|f| {
                f.blocks
                    .iter()
                    .map(|b| per_block(f, &b.insts))
                    .sum::<usize>()
            })
            .sum()
    }

    #[test]
    fn only_a_concat_stored_back_over_its_own_left_operand_appends() {
        let call = "print(f(\"a\", \"b\"))\n";
        for (body, want) in [
            // The old `s` is released right after: appended to.
            ("    s = \"x\"\n    s += b\n    return s\n", 1),
            (
                "    s = \"x\"\n    s = s + b\n    s += a\n    return s\n",
                2,
            ),
            // A parameter, another destination, the same string twice,
            // and the other way round all build a new string.
            ("    a += b\n    return a\n", 0),
            ("    s = \"x\"\n    t = s + b\n    return t + s\n", 0),
            ("    s = \"x\"\n    s += s\n    return s\n", 0),
            ("    s = \"x\"\n    s = b + s\n    return s\n", 0),
        ] {
            let p = program(&format!("def f(a: str, b: str) -> str:\n{body}{call}"));
            assert_eq!(appends(&p), want, "{body}");
        }
    }

    #[test]
    fn only_adjacent_prefix_and_already_live_tail_are_eligible() {
        let head = "def f(a: str, b: str, c: str) -> str:\n";
        for body in [
            "    return a + b + c\n",
            "    return (a + b) + c\n",
            "    return a + b + c + a\n",
        ] {
            assert_eq!(
                sites(&program(&format!(
                    "{head}{body}print(f(\"a\", \"b\", \"c\"))\n"
                ))),
                1,
                "{body}"
            );
        }
        for body in [
            "    return a + (b + c)\n",
            "    return a + b + str(1)\n",
            "    return a + b + 'tail'\n",
            "    x = a + b\n    return x + c\n",
            "    c = 'changed'\n    return a + b + c\n",
            "    return a + b + (c if len(c) else a)\n",
        ] {
            assert_eq!(
                sites(&program(&format!(
                    "{head}{body}print(f(\"a\", \"b\", \"c\"))\n"
                ))),
                0,
                "{body}"
            );
        }
    }

    #[test]
    fn shared_prefix_or_additional_definition_cannot_be_eliminated() {
        let mut p = program("def f(a: str, b: str, c: str) -> str:\n    return a + b + c\nprint(f(\"a\", \"b\", \"c\"))\n");
        let f = p.funcs.iter_mut().find(|f| f.name == "f").expect("f");
        let (block, index, prefix) = f
            .blocks
            .iter()
            .enumerate()
            .find_map(|(bi, b)| {
                b.insts
                    .windows(2)
                    .enumerate()
                    .find_map(|(i, is)| candidate(f, is).map(|x| (bi, i, x.0)))
            })
            .expect("candidate");
        let original = f.blocks[block].insts[index].clone();
        f.blocks[block].insts.push(Inst::Retain(prefix));
        assert_eq!(sites(&p), 0);
        let f = p.funcs.iter_mut().find(|f| f.name == "f").expect("f");
        f.blocks[block].insts.pop();
        f.blocks[block].insts.push(original);
        assert_eq!(sites(&p), 0);
    }

    #[test]
    fn effectful_prefix_and_container_alias_keep_the_proven_tail_live() {
        let p = program(include_str!("../../../../examples/string_chain.pyr"));
        for name in ["effects", "overwritten"] {
            let f = p.funcs.iter().find(|f| f.name == name).expect("function");
            assert!(
                f.blocks
                    .iter()
                    .any(|b| b.insts.windows(2).any(|is| candidate(f, is).is_some())),
                "{name}"
            );
        }
        for name in ["later", "right", "last", "indexed", "branch"] {
            let f = p.funcs.iter().find(|f| f.name == name).expect("function");
            assert!(
                f.blocks
                    .iter()
                    .all(|b| b.insts.windows(2).all(|is| candidate(f, is).is_none())),
                "{name}"
            );
        }
    }

    #[test]
    fn existing_string_workload_keeps_its_operand_allocation_order() {
        let p = program(include_str!("../../../../bench/strings.pyr"));
        assert_eq!(sites(&p), 0);
    }
}

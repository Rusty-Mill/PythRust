//! Leaf functions: ones that only compute on plain values, so nothing
//! they do can run a call. A call counts itself in the thread's context
//! for the callee's calls to test against (`RecursionError`); around a
//! leaf nothing reads that count, so its call keeps the depth test and
//! skips the two stores, which otherwise chain every call in a loop
//! through one memory word.

use crate::ir::{self, Compound, Func, Inst, Program, Rvalue, Ty};

/// Whether each function of `program` is a leaf, by `ir::FuncId`.
pub(super) fn leaves(program: &Program) -> Vec<bool> {
    (program.funcs.iter())
        .map(|f| leaf(&program.types, f))
        .collect()
}

fn leaf(types: &[Compound], func: &Func) -> bool {
    let plain = func.locals.iter().all(|ty| plain(types, *ty));
    plain && func.blocks.iter().flat_map(|b| &b.insts).all(computes)
}

/// Whether a value of type `ty` is numbers, bools and `None`, or tuples
/// and optionals of them: comparing, counting and freeing one runs no
/// code of the program's.
fn plain(types: &[Compound], ty: Ty) -> bool {
    let simple = |t| {
        matches!(
            t,
            Ty::Int | Ty::Float | Ty::Bool | Ty::None | Ty::Tuple(_) | Ty::Opt(_)
        )
    };
    ir::reachable(types, ty).into_iter().all(simple)
}

/// Whether `inst` only computes or counts a value: no call, no task, no
/// printing and no container a `__repr__` could be reached through.
fn computes(inst: &Inst) -> bool {
    match inst {
        Inst::Assign { value, .. } => matches!(
            value,
            Rvalue::Use(_)
                | Rvalue::Int(..)
                | Rvalue::Cmp(..)
                | Rvalue::Neg(_)
                | Rvalue::AddOverflows(..)
                | Rvalue::Float(..)
                | Rvalue::BoolToInt(_)
                | Rvalue::ToFloat(_)
                | Rvalue::FloatToInt(_)
                | Rvalue::NewSeq(_)
                | Rvalue::Field(..)
                | Rvalue::IsNone(_)
                | Rvalue::Wrap(_)
                | Rvalue::Unwrap(_)
                // The flag test after a division that may raise.
                | Rvalue::Raised
        ),
        Inst::Retain(_) | Inst::Release(_) | Inst::Forget(_) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{infer, lexer, lower, parser, rc};

    /// Whether `f` in `src` is a leaf.
    fn is_leaf(src: &str) -> bool {
        let ast = parser::parse(&lexer::lex(src).expect("lex")).expect("parse");
        let tys = infer::infer(&ast).expect("infer");
        let program = rc::elide(lower::lower(&ast, &tys).expect("lower"));
        let at = program.funcs.iter().position(|f| f.name == "f").expect("f");
        leaves(&program)[at]
    }

    #[test]
    fn arithmetic_on_numbers_and_tuples_of_them_is_a_leaf() {
        let loops = "def f(n: int) -> int:\n    count = 0\n    while n != 1:\n        if n % 2 == 0:\n            n = n // 2\n        else:\n            n = 3 * n + 1\n        count += 1\n    return count\nprint(f(27))\n";
        let pair = "def f(a: int, b: int) -> tuple[int, int]:\n    return (a // b, a % b)\nprint(f(7, 2))\n";
        let float = "def f(x: float, n: int | None) -> float:\n    if n is None:\n        return x * 2.0\n    return x / 2.0\nprint(f(1.5, None))\n";
        for src in [loops, pair, float] {
            assert!(is_leaf(src), "{src}");
        }
    }

    #[test]
    fn a_call_or_anything_past_plain_values_is_no_leaf() {
        let g = "def g(n: int) -> int:\n    return n\n";
        let cases = [
            format!("{g}def f(n: int) -> int:\n    return g(n) + 1\nprint(f(1))\n"),
            "def f(n: int) -> int:\n    print(n)\n    return n\nprint(f(1))\n".to_string(),
            "def f(n: int) -> str:\n    return str(n)\nprint(f(1))\n".to_string(),
            "def f(xs: list[int]) -> int:\n    return xs[0]\nprint(f([1]))\n".to_string(),
            "def f(n: int) -> list[int]:\n    return [n]\nprint(f(1))\n".to_string(),
            "def f(n: int) -> int:\n    return n ** 2\nprint(f(3))\n".to_string(),
        ];
        for src in cases {
            assert!(!is_leaf(&src), "{src}");
        }
    }
}

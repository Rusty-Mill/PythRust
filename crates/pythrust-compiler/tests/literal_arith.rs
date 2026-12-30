//! Checked `+`, `-` and `*` with an int literal (`codegen/num.rs`,
//! `int_literal_op`) against `run`: the last values that fit, and the
//! first that overflow, with the same diagnostic.
use std::fs;
use std::path::Path;
use std::process::Command;

mod common;

const MAX: i128 = i64::MAX as i128;
const MIN: i128 = i64::MIN as i128;

/// `x op c` for each literal, at the highest and lowest `x` that fit.
fn fitting() -> String {
    let (mut defs, mut calls) = (String::new(), String::new());
    let literals = [1_i128, 2, 3, 5, 7, 9, 10, 1 << 40, -1, -3, -9, MAX, MIN];
    for (k, c) in literals.into_iter().enumerate() {
        let (lo, hi) = if c > 0 {
            (MIN / c, MAX / c)
        } else {
            (MAX / c, MIN / c)
        };
        // `MIN // -1` does not fit; the next value down does.
        let hi = hi.min(MAX);
        defs += &format!("def show{k}(x: int) -> None:\n    print(x * {c}, {c} * x)\n");
        calls += &format!("show{k}({lo})\nshow{k}({hi})\n");
    }
    // Floor division and remainder by known divisors, around zero, the
    // divisor's multiples and both ends of the range.
    for (k, c) in [1_i128, 3, 7, 10, 1 << 31, MAX, -2, -3, -10]
        .into_iter()
        .enumerate()
    {
        defs += &format!("def div{k}(x: int) -> None:\n    print(x // {c}, x % {c})\n");
        let a = c.abs();
        for x in [
            MIN,
            MIN + 1,
            -a - 1,
            -a,
            -a + 1,
            -1,
            0,
            1,
            a - 1,
            a,
            a + 1,
            MAX - 1,
            MAX,
        ] {
            if (MIN..=MAX).contains(&x) {
                calls += &format!("div{k}({x})\n");
            }
        }
    }
    defs += "def edge(x: int) -> None:\n    print(x + 1 - 1, 1 + x, x - -1, x + 0, x * 0, x * 1)\n";
    defs += "def low(x: int) -> None:\n    print(x - 1 + 1, -1 + x, x + -1, x - 0)\n";
    defs + &calls + &format!("edge({})\nedge(-5)\nlow({})\nlow(5)\n", MAX - 1, MIN + 1)
}

/// One program per overflow: the first `x` past the range.
fn overflowing() -> Vec<String> {
    let one = |expr: &str, x: i128| {
        format!("def f(x: int) -> int:\n    return {expr}\nprint(1)\nprint(f({x}))\n")
    };
    let mut cases = vec![
        one("x + 1", MAX),
        one("1 + x", MAX),
        one("x - -1", MAX),
        one("x - 1", MIN),
        one("x + -1", MIN),
        one("x * -1", MIN),
    ];
    for c in [2_i128, 3, 5, 9, 10, -3] {
        let (lo, hi) = if c > 0 {
            (MIN / c, MAX / c)
        } else {
            (MAX / c, MIN / c)
        };
        cases.push(one(&format!("x * {c}"), hi + 1));
        cases.push(one(&format!("{c} * x"), lo - 1));
    }
    cases
}

#[test]
fn literal_arithmetic_matches_run_at_the_overflow_boundaries() {
    let dir = common::scratch("literal_arith", "cases");
    let compiler =
        std::env::var_os("PYTHRUST_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_pythrust").into());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut cargo = Command::new(env!("CARGO"));
    cargo
        .current_dir(root)
        .args(["build", "--locked", "-p", "pythrust-rt"]);
    if Path::new(&compiler)
        .parent()
        .is_some_and(|p| p.ends_with("release"))
    {
        cargo.arg("--release");
    }
    let runtime = cargo.output().unwrap();
    assert!(runtime.status.success(), "{runtime:?}");
    let programs = std::iter::once((fitting(), 0)).chain(overflowing().into_iter().map(|p| (p, 1)));
    for (source, status) in programs {
        let path = dir.join("input.pyr");
        fs::write(&path, &source).unwrap();
        let interpreted = Command::new(&compiler)
            .args([Path::new("run"), &path])
            .output()
            .unwrap();
        assert_eq!(
            interpreted.status.code(),
            Some(status),
            "{source}\n{interpreted:?}"
        );
        let built = Command::new(&compiler)
            .args([Path::new("build"), &path])
            .output()
            .unwrap();
        assert!(built.status.success(), "{source}\n{built:?}");
        let native = Command::new(path.with_extension(std::env::consts::EXE_EXTENSION))
            .output()
            .unwrap();
        assert_eq!(native.status.code(), Some(status), "{source}");
        assert_eq!(native.stdout, interpreted.stdout, "{source}");
        assert_eq!(native.stderr, interpreted.stderr, "{source}");
    }
}

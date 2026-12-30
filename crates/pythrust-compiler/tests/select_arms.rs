//! Branch-free conditionals (`codegen/select.rs`) against `run`: values,
//! which arm's overflow is fatal, and its diagnostic.
use std::fs;
use std::path::Path;
use std::process::Command;

mod common;

const MAX: &str = "9223372036854775807";

/// Programs whose conditionals have arms small enough to be selected.
fn cases() -> Vec<String> {
    let collatz = "def steps(n: int) -> int:\n    count = 0\n    while n != 1:\n        if n % 2 == 0:\n            n = n // 2\n        else:\n            n = 3 * n + 1\n        count += 1\n    return count\nprint(steps(27), steps(1), steps(97))\n";
    let both = |flag: &str, then: &str, orelse: &str| {
        format!("def f(flag: bool, n: int) -> int:\n    if flag:\n        n = {then}\n    else:\n        n = {orelse}\n    return n\nprint(1)\nprint(f({flag}, {MAX}))\n")
    };
    let alone = |flag: &str| {
        format!("def f(flag: bool, n: int) -> int:\n    best = 0\n    if flag:\n        best = n + 1\n    return best\nprint(1)\nprint(f({flag}, {MAX}))\n")
    };
    let mixed = "def f(a: int, b: int) -> None:\n    x = 0.5\n    ok = False\n    m = a\n    if a < b:\n        x = 2.5\n        ok = a + 1 < b\n        m = b - a\n    else:\n        ok = a == b\n    print(x, ok, m)\nf(1, 5)\nf(5, 1)\nf(4, 4)\nf(4, 5)\n";
    let unbound = |flag: &str| {
        format!("def f(flag: bool) -> int:\n    if flag:\n        y = 7\n    return y\nprint(f(True))\nprint(f({flag}))\n")
    };
    vec![
        collatz.to_string(),
        // Only the arm not taken overflows: no failure.
        both("True", "n - 1", "n + 1"),
        both("False", "n * 2", "n // 2"),
        // The arm taken overflows: fatal, at its own instruction.
        both("True", "n + 1", "n - 1"),
        both("False", "n - 1", "3 * n + 1"),
        alone("False"),
        alone("True"),
        mixed.to_string(),
        unbound("True"),
        unbound("False"),
    ]
}

#[test]
fn selected_arms_match_run_in_values_and_failures() {
    let dir = common::scratch("select_arms", "cases");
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
    let mut failed = 0;
    for source in cases() {
        let path = dir.join("input.pyr");
        fs::write(&path, &source).unwrap();
        let interpreted = Command::new(&compiler)
            .args([Path::new("run"), &path])
            .output()
            .unwrap();
        let built = Command::new(&compiler)
            .args([Path::new("build"), &path])
            .output()
            .unwrap();
        assert!(built.status.success(), "{source}\n{built:?}");
        let native = Command::new(path.with_extension(std::env::consts::EXE_EXTENSION))
            .output()
            .unwrap();
        assert_eq!(native.status.code(), interpreted.status.code(), "{source}");
        assert_eq!(native.stdout, interpreted.stdout, "{source}");
        assert_eq!(native.stderr, interpreted.stderr, "{source}");
        failed += usize::from(native.status.code() == Some(1));
    }
    // Three overflows in the arm taken, and one unbound read.
    assert_eq!(failed, 4);
}

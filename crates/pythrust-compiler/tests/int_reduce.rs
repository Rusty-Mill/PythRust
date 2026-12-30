//! `sum`, `min` and `max` of a `list[int]`, which the runtime computes
//! (`pt_seq_isum`, `pt_seq_imin`, `pt_seq_imax`), against `run`: values,
//! the overflow of an addition on the way, and the error for no items.
use std::fs;
use std::path::Path;
use std::process::Command;

mod common;

const MAX: &str = "9223372036854775807";

fn cases() -> Vec<String> {
    let values = "xs = [i * 3 % 17 - 8 for i in range(1000)]\nprint(sum(xs), sum(xs, 4611686018427387904), sum(xs[:0]), sum(xs[:0], 9), min(xs), max(xs))\nys = [3, -7, 5, -7, 9, 9]\nprint(min(ys), max(ys), min(ys[1:2]), sum(ys[2:4]), max(3, 4), min((2, 1)), sum((1, 2)), sum(range(5)), sum([True, True]), max([1.5, 0.5]), sum([0.5, 1.5]))\n".to_string();
    // The widest ints, where the sum fits and each addition does.
    let wide = format!("xs = [{MAX}, -1, 1]\nprint(sum(xs), sum([-{MAX} - 1, 0], 1), max(xs), min([-{MAX} - 1, {MAX}]))\nprint(sum([4611686018427387904, 4611686018427387903]), sum([2147483648, -2147483649, 5]), sum([1, -1], {MAX} - 1))\n");
    // An addition on the way overflows, though the whole would fit.
    let over =
        |list: &str, start: &str| format!("xs = {list}\nprint(1)\nprint(sum(xs, {start}))\n");
    let empty = |name: &str| {
        format!("xs = [1]\nxs.pop()\ntry:\n    print({name}(xs))\nexcept ValueError as e:\n    print('caught', e)\nprint(max(xs))\n")
    };
    vec![
        values,
        wide,
        over(&format!("[{MAX}, 1, -1]"), "0"),
        over("[1, -1]", MAX),
        over(&format!("[-{MAX} - 1, 0]"), "-1"),
        empty("min"),
    ]
}

#[test]
fn runtime_reductions_match_run_in_values_and_failures() {
    let dir = common::scratch("int_reduce", "cases");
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
    // Three sums that overflow on the way, and one `max` of nothing.
    assert_eq!(failed, 4);
}

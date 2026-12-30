//! Searches by a tuple key's fields (`codegen/fieldkey.rs`) against
//! `run`: what is found, what is missed, and the `KeyError` a miss
//! raises with the key it never made.
use std::fs;
use std::path::Path;
use std::process::Command;

mod common;

/// Programs whose tuple keys are made only to be searched for.
fn cases() -> Vec<String> {
    let table = "d: dict[tuple[int, int], int] = {}\nseen: set[tuple[int, bool]] = set()\nfor i in range(-3, 30):\n    for j in range(4):\n        d[(i, j * 64)] = i * j - 7\n    seen.add((i, i % 3 == 0))\n";
    // Reads, tests of both tables, `get`, and keys of negative and
    // equal fields, in a loop that searches each many times.
    let found = "def f(d: dict[tuple[int, int], int], seen: set[tuple[int, bool]]) -> int:\n    total = 0\n    for i in range(-5, 32):\n        for j in range(5):\n            if (i, j * 64) in d:\n                total += d[(i, j * 64)]\n            if (j * 64, i) not in d:\n                total += 1000\n            if (i, j % 2 == 0) in seen:\n                total += 3\n            total += d.get((i + 1, j * 64), -1) + d.get((i, i), 5)\n    return total\nprint(f(d, seen))\nprint((-3, 0) in d, (29, 192) in d, (30, 0) in d, (0, True) in seen, (0, False) in seen)\n";
    // A key the program keeps is a tuple still, beside ones it does not.
    let kept = "k = (5, 64)\nprint(d[k], k in d, k, d[(5, 64)], (5, 64) in d)\nks = [(1, 0), (2, 64)]\nprint([d[k] for k in ks], [(a, b) in d for (a, b) in ks])\n";
    // A miss raises with the key, which is made only then.
    let caught = "def g(d: dict[tuple[int, int], int], i: int) -> int:\n    try:\n        return d[(i, i + 1)]\n    except KeyError as e:\n        print('missing', e)\n        return -1\nprint(g(d, 0), g(d, 40), g(d, -9))\n";
    let uncaught = "print(d[(1, 0)])\nprint(d[(1, 99)])\nprint('unreached')\n";
    // A value that is counted, and a key built from calls.
    let counted = "names: dict[tuple[int, int], str] = {(1, 2): 'ab', (3, 4): 'cd'}\ndef h(n: int) -> int:\n    return n + 1\nout = ''\nfor i in range(3):\n    out += names.get((h(i), h(i + 1)), '-') + names[(1, 2)]\nprint(out, (h(2), h(3)) in names)\n";
    [found, kept, caught, uncaught]
        .into_iter()
        .map(|rest| format!("{table}{rest}"))
        .chain([counted.to_string()])
        .collect()
}

#[test]
fn searches_by_fields_match_run_in_values_and_failures() {
    let dir = common::scratch("field_keys", "cases");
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
    // The read of a missing key that nothing catches.
    assert_eq!(failed, 1);
}

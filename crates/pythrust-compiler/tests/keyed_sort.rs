//! `sorted(xs, key=f)` and `xs.sort(key=f)` through the runtime's keyed
//! sort (`pt_list_sort_by`, D335), against `run`: the order of a NaN key,
//! pinned to what the pairs of a key and its place gave, each kind of
//! key on both sides of the runtime's long-list threshold, and the
//! ownership errors a sorted copy still gets.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

mod common;

const KEYS: &str = "def f(x: float) -> float:\n    return x\n\
def n(x: int) -> int:\n    return x % 7\n\
def w(x: int) -> str:\n    return str(x % 11)\n\
def p(x: int) -> tuple[int, float]:\n    return (x % 3, float(x % 5))\n\
def q(x: int) -> tuple[str, int]:\n    return (str(x % 4), x % 2)\n\
def r(x: int) -> list[int]:\n    return [x % 2, x % 3]\n\
def b(x: int) -> bool:\n    return x % 3 == 0\n";

/// The order a NaN key takes, as the pairs gave it (D335).
const NAN: &str = "nan = float('nan')\n\
xs = [3.0, nan, 1.0, 2.0, nan, 0.5, -1.0, nan, 7.0, 0.0]\n\
print(sorted(xs, key=f))\nprint(sorted(xs, key=f, reverse=True))\n";
const NAN_OUT: &str = "[-1.0, 0.5, 1.0, 2.0, 3.0, nan, nan, nan, 0.0, 7.0]\n\
[3.0, nan, 2.0, 1.0, nan, 0.5, -1.0, nan, 7.0, 0.0]\n";

fn cases() -> Vec<String> {
    let each = |n: usize| {
        let mut source = format!("xs = [i * 7919 % 1009 for i in range({n})]\n");
        for key in ["n", "w", "p", "q", "r", "b"] {
            source += &format!(
                "print(sorted(xs, key={key}), sorted(xs, key={key}, reverse=True))\n\
                 ys = [x for x in xs]\nys.sort(key={key}, reverse=1)\nprint(ys == sorted(xs, key={key}, reverse=True))\n"
            );
        }
        source + "zs = [float(x % 9) - 4.0 for x in xs] + [-0.0, 0.0]\nprint(sorted(zs, key=f), sorted(zs, key=f, reverse=True), xs[:5])\n"
    };
    // A key that raises leaves the list as it was.
    let raising = "def k(x: int) -> int:\n    return 10 // x\nxs = [2, 1, 0, 5]\n\
try:\n    xs.sort(key=k)\nexcept ZeroDivisionError as e:\n    print('caught', e, xs)\nprint(sorted(xs, key=k))\n";
    // A builtin key, whose loop holds the list it walks: the sort has a
    // copy of its own to change.
    let held = "def g(ws: list[str]) -> list[str]:\n    return sorted(ws, key=len)\n\
ws = ['ccc', 'a', 'bb', 'dd']\nprint(g(ws), sorted(ws, key=len, reverse=True))\n\
ws.sort(key=len)\nprint(ws)\n";
    vec![
        NAN.to_string(),
        each(9),
        each(700),
        raising.to_string(),
        held.to_string(),
    ]
}

fn run(compiler: &std::ffi::OsStr, command: &str, path: &Path) -> Output {
    Command::new(compiler)
        .args([Path::new(command), path])
        .output()
        .unwrap()
}

#[test]
fn keyed_sorts_match_run_and_keep_the_order_of_a_nan_key() {
    let dir = common::scratch("keyed_sort", "cases");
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
    for case in cases() {
        let source = format!("{KEYS}{case}");
        let path = dir.join("input.pyr");
        fs::write(&path, &source).unwrap();
        let interpreted = run(&compiler, "run", &path);
        let built = run(&compiler, "build", &path);
        assert!(built.status.success(), "{source}\n{built:?}");
        let native = Command::new(path.with_extension(std::env::consts::EXE_EXTENSION))
            .output()
            .unwrap();
        assert_eq!(native.status.code(), interpreted.status.code(), "{source}");
        assert_eq!(native.stdout, interpreted.stdout, "{source}");
        assert_eq!(native.stderr, interpreted.stderr, "{source}");
        if case == NAN {
            let shown = String::from_utf8_lossy(&native.stdout).replace('\r', "");
            assert_eq!(shown, NAN_OUT);
        }
    }
}

#[test]
fn a_keyed_sorted_copy_still_shares_its_items_with_the_list() {
    let dir = common::scratch("keyed_sort", "owned");
    let compiler =
        std::env::var_os("PYTHRUST_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_pythrust").into());
    let head = "temper def n(x: list[int]) -> int:\n    return len(x)\n";
    let returned =
        "temper def f(xs: list[list[int]]) -> list[list[int]]:\n    return sorted(xs, key=n)\n";
    let changed = "temper def f(xs: list[list[int]]) -> None:\n    ys = sorted(xs, key=n)\n    ys[0].append(1)\n";
    for (body, error) in [
        (
            returned,
            "returns a value sharing a list with its parameter `xs`",
        ),
        (changed, "changes `xs` in place; write `mut xs`"),
    ] {
        let path = dir.join("input.pyr");
        fs::write(&path, format!("{head}{body}")).unwrap();
        let checked = run(&compiler, "check", &path);
        let said = String::from_utf8_lossy(&checked.stderr).to_string()
            + &String::from_utf8_lossy(&checked.stdout);
        assert!(!checked.status.success() && said.contains(error), "{said}");
        assert!(!said.contains("sorted_by"), "{said}");
    }
}

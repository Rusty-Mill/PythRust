//! Seeded differential testing: generated programs of closures and of
//! exception cleanup, run by CPython, `run` and the native build, which
//! must agree on stdout and exit status. The corpus holds the cases
//! someone thought of; these are the combinations nobody wrote down.
//!
//! A seed names its program for one version of this generator. A failing
//! program is kept in the scratch directory; once fixed, it belongs in
//! `tests/corpus/`.
//!
//! Environment:
//! - `PYTHRUST_DIFF_SEED` the first seed (default 1).
//! - `PYTHRUST_DIFF_CASES` how many seeds to run (default 40), from 1 to
//!   [`MAX_CASES`]: a run of none would pass having tested nothing.

use std::fmt::Write as _;

use super::*;

const DEFAULT_SEED: u64 = 1;
const DEFAULT_CASES: u64 = 40;
/// At a second or two a seed, more than a day of running.
const MAX_CASES: u64 = 100_000;

/// SplitMix64: enough spread for picking program shapes, and no crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// Classes every program declares. `Guard` prints each way out of a
/// `with`, and may swallow the exception.
const PRELUDE: &str = "\
from collections.abc import Callable


class Boom(ValueError):
    pass


class Deep(Boom):
    pass


class Guard:
    def __init__(self, tag: int, swallow: bool) -> None:
        self.tag = tag
        self.swallow = swallow

    def __enter__(self) -> int:
        print(\"enter\", self.tag)
        return self.tag

    def __exit__(self, exc_type, exc, tb) -> bool:
        print(\"exit\", self.tag, exc is None, exc)
        return self.swallow


def adder(k: int) -> Callable[[int], int]:
    def add(n: int) -> int:
        return n + k

    return add
";

/// The handler class lists a `try` picks from. None of them admits every
/// raise, so some escape to an outer `try`, a caller or the top.
const HANDLERS: &[&str] = &[
    "Boom",
    "Deep",
    "KeyError",
    "ValueError",
    "ZeroDivisionError",
    "IndexError",
    "(KeyError, IndexError)",
    "(Deep, ZeroDivisionError)",
    "ArithmeticError",
    "Exception",
];

/// One function under construction.
struct Function {
    index: u64,
    /// `temper def`: no `with` (its dunders are loose), no closure values
    /// and no closure that changes a captured list (D210).
    tempered: bool,
    /// Calls only functions that are tempered too (D5).
    callees: Vec<u64>,
}

struct Program {
    rng: Rng,
    text: String,
    /// Makes each `except ... as` name, loop variable and tag unique, so
    /// no variable is asked to hold two types.
    fresh: u64,
    /// How many `finally` blocks surround the code being written, where
    /// `return` is not supported.
    finally_depth: u32,
}

impl Program {
    fn line(&mut self, depth: usize, text: &str) {
        let _ = writeln!(self.text, "{}{text}", "    ".repeat(depth));
    }

    fn fresh(&mut self) -> u64 {
        self.fresh += 1;
        self.fresh
    }

    /// The closures at the top of a function's body: `bump` writes a
    /// cell, `check` raises by what the cell holds, `down` calls itself,
    /// and in loose code `note` changes a captured list.
    fn closures(&mut self, function: &Function) {
        let raises = match function.tempered {
            true => " raises Exception",
            false => "",
        };
        self.line(1, "def bump(k: int) -> int:");
        self.line(2, "nonlocal acc");
        self.line(2, "acc = (acc * 3 + k) % 1009");
        self.line(2, "return acc");
        let modulus = 2 + self.rng.below(4);
        let class = self.pick(&["Boom", "Deep", "KeyError", "ValueError"]);
        self.line(1, &format!("def check(k: int) -> int{raises}:"));
        self.line(2, &format!("if (k + acc + n) % {modulus} == 0:"));
        self.line(3, &format!("raise {class}(k + acc)"));
        self.line(2, "return k + base");
        self.line(1, &format!("def down(k: int) -> int{raises}:"));
        self.line(2, "if k <= 0:");
        self.line(3, "return check(base)");
        self.line(2, "try:");
        self.line(3, "return down(k - 1) + 1");
        self.line(2, "finally:");
        self.line(3, "print(\"down\", k, bump(k))");
        if function.tempered {
            return;
        }
        self.line(1, "def note(k: int) -> None:");
        self.line(2, "log.append(k + base)");
    }

    fn pick(&mut self, items: &[&'static str]) -> &'static str {
        items[self.rng.below(items.len() as u64) as usize]
    }

    /// An `int` expression, which may raise.
    fn value(&mut self, function: &Function) -> String {
        let k = self.rng.below(7);
        match self.rng.below(9) {
            0 => format!("bump({k})"),
            1 => format!("check({k})"),
            2 => format!("down({})", self.rng.below(3)),
            3 => format!("acc // (bump({k}) % 3)"),
            4 => format!("log[bump({k}) % 4]"),
            5 if !function.callees.is_empty() => {
                let at = self.rng.below(function.callees.len() as u64) as usize;
                format!("f{}({k})", function.callees[at])
            }
            6 if !function.tempered => format!("adder(acc)({k})"),
            7 if !function.tempered => format!("made[{}]({k})", self.rng.below(3)),
            _ => format!("(acc + {k}) % 101"),
        }
    }

    fn statement(&mut self, function: &Function, depth: usize, nest: u32) {
        let shape = match nest {
            0 => self.rng.below(5),
            _ => self.rng.below(11),
        };
        match shape {
            0 | 1 => {
                let value = self.value(function);
                let tag = self.fresh();
                self.line(depth, &format!("print({tag}, {value})"));
            }
            2 => {
                let value = self.value(function);
                self.line(depth, &format!("acc = ({value}) % 1009"));
            }
            3 => {
                let k = self.rng.below(7);
                match function.tempered {
                    true => self.line(depth, &format!("log.append(bump({k}))")),
                    false => self.line(depth, &format!("note({k})")),
                }
            }
            4 => self.raise(function, depth),
            5..=7 => self.attempt(function, depth, nest - 1),
            8 => self.repeat(function, depth, nest - 1),
            9 if !function.tempered => self.guard(function, depth, nest - 1),
            _ => self.branch(function, depth, nest - 1),
        }
    }

    /// A `raise` the compiler cannot see is taken, so what follows it
    /// stays reachable.
    fn raise(&mut self, function: &Function, depth: usize) {
        let k = self.rng.below(5);
        let class = self.pick(&["Boom", "Deep", "KeyError", "ValueError", "IndexError"]);
        let value = self.value(function);
        self.line(depth, &format!("if acc % 5 == {k}:"));
        self.line(depth + 1, &format!("raise {class}({value})"));
    }

    fn block(&mut self, function: &Function, depth: usize, nest: u32) {
        for _ in 0..1 + self.rng.below(3) {
            self.statement(function, depth, nest);
        }
    }

    fn attempt(&mut self, function: &Function, depth: usize, nest: u32) {
        let finally = self.rng.chance(60);
        let handlers = match finally {
            true => self.rng.below(3),
            false => 1 + self.rng.below(2),
        };
        self.line(depth, "try:");
        self.block(function, depth + 1, nest);
        let mut first = String::new();
        for _ in 0..handlers {
            let classes = self.pick(HANDLERS);
            // A repeated class would make the later handler unreachable.
            if first.contains(classes) || first.contains("Exception") {
                continue;
            }
            first = format!("{first} {classes}");
            let name = self.fresh();
            self.line(depth, &format!("except {classes} as e{name}:"));
            self.line(depth + 1, &format!("print(\"caught\", {name}, e{name})"));
            match self.rng.below(4) {
                0 => self.line(depth + 1, &format!("raise e{name}")),
                1 => self.statement(function, depth + 1, nest),
                _ => {}
            }
        }
        if finally {
            let tag = self.fresh();
            self.line(depth, "finally:");
            self.line(depth + 1, &format!("print(\"finally\", {tag}, acc)"));
            if self.rng.chance(40) {
                self.finally_depth += 1;
                self.statement(function, depth + 1, nest);
                self.finally_depth -= 1;
            }
        }
    }

    /// A loop left early through `try`/`finally`.
    fn repeat(&mut self, function: &Function, depth: usize, nest: u32) {
        let name = self.fresh();
        let exit = match self.finally_depth {
            0 => self.pick(&["break", "continue", "return acc"]),
            _ => self.pick(&["break", "continue"]),
        };
        let at = self.rng.below(3);
        self.line(depth, &format!("for i{name} in range(3):"));
        self.line(depth + 1, "try:");
        self.line(depth + 2, &format!("if i{name} == {at}:"));
        self.line(depth + 3, exit);
        self.statement(function, depth + 2, nest);
        self.line(depth + 1, "finally:");
        self.line(depth + 2, &format!("print(\"loop\", {name}, i{name}, acc)"));
    }

    fn guard(&mut self, function: &Function, depth: usize, nest: u32) {
        let tag = self.fresh();
        let swallow = if self.rng.chance(30) { "True" } else { "False" };
        let guard = format!("Guard({tag}, {swallow})");
        let item = match self.rng.chance(50) {
            true => format!("{guard} as g{tag}"),
            false => guard,
        };
        self.line(depth, &format!("with {item}:"));
        self.block(function, depth + 1, nest);
    }

    fn branch(&mut self, function: &Function, depth: usize, nest: u32) {
        let k = self.rng.below(3);
        self.line(depth, &format!("if acc % 3 == {k}:"));
        self.block(function, depth + 1, nest);
        self.line(depth, "else:");
        self.block(function, depth + 1, nest);
    }

    fn function(&mut self, function: &Function) {
        let keyword = match function.tempered {
            true => "temper def",
            false => "def",
        };
        let raises = match function.tempered {
            true => " raises Exception",
            false => "",
        };
        self.text.push_str("\n\n");
        let index = function.index;
        self.line(0, &format!("{keyword} f{index}(n: int) -> int{raises}:"));
        let offset = self.rng.below(5);
        self.line(1, &format!("base = n + {offset}"));
        self.line(1, "acc = base");
        self.line(1, "log = [base, n]");
        self.closures(function);
        if !function.tempered {
            // Late binding: every lambda sees the comprehension's last `i`.
            self.line(
                1,
                "made: list[Callable[[int], int]] = [lambda x: x * 7 + i + base for i in range(3)]",
            );
        }
        for _ in 0..2 + self.rng.below(3) {
            self.statement(function, 1, 3);
        }
        self.line(1, "print(\"end\", acc, log)");
        self.line(1, "return acc");
    }
}

/// The program `seed` names: functions that may call the ones before
/// them, each run from the top, most under a handler. The last may be
/// left bare, so some programs end in an uncaught exception.
fn generate(seed: u64) -> String {
    let mut program = Program {
        rng: Rng(seed),
        text: PRELUDE.to_string(),
        fresh: 0,
        finally_depth: 0,
    };
    let count = 2 + program.rng.below(3);
    let mut tempered = Vec::new();
    let mut all = Vec::new();
    for index in 0..count {
        let is_tempered = program.rng.chance(35);
        let callees = match is_tempered {
            true => tempered.clone(),
            false => all.clone(),
        };
        program.function(&Function {
            index,
            tempered: is_tempered,
            callees,
        });
        all.push(index);
        if is_tempered {
            tempered.push(index);
        }
    }
    program.text.push_str("\n\n");
    for index in 0..count {
        let n = program.rng.below(20);
        if index + 1 == count && program.rng.chance(25) {
            program.line(0, &format!("print(f{index}({n}))"));
            continue;
        }
        program.line(0, "try:");
        program.line(1, &format!("print(f{index}({n}))"));
        program.line(0, &format!("except Exception as top{index}:"));
        program.line(1, &format!("print(\"top\", top{index})"));
    }
    program.text
}

fn setting(name: &str, default: u64) -> Res<u64> {
    match std::env::var(name) {
        Err(_) => Ok(default),
        Ok(text) => text.parse().map_err(|e| format!("{name}={text}: {e}")),
    }
}

/// The seeds `count` cases from `first` name.
fn seeds(first: u64, count: u64) -> Res<std::ops::Range<u64>> {
    if !(1..=MAX_CASES).contains(&count) {
        return Err(format!(
            "PYTHRUST_DIFF_CASES={count}: want 1 to {MAX_CASES}"
        ));
    }
    let end = first.checked_add(count).ok_or_else(|| {
        format!("PYTHRUST_DIFF_SEED={first}: {count} seeds from it pass the largest seed")
    })?;
    Ok(first..end)
}

/// Fails unless CPython can compile `source`, loosened: a program it
/// cannot parse exits 1 like one that raises, and says nothing.
fn compiles(source: &Path) -> Res<()> {
    let text = read(source)?;
    let mut cmd = Command::new(python());
    cmd.args([
        "-I",
        "-c",
        "import sys; compile(sys.argv[1], 'program', 'exec')",
    ]);
    cmd.arg(loosen(&text).unwrap_or(text));
    match run(&mut cmd, TIMEOUT)?.status {
        0 => Ok(()),
        _ => Err("CPython cannot compile the generated program".to_string()),
    }
}

/// `None` when CPython, `run` and the native program agree on `source`.
fn disagreement(source: &Path) -> Res<Option<String>> {
    compiles(source)?;
    let want = run_cpython(source)?;
    // A traceback exits 1; any other failure is a broken program, which
    // would agree with every other broken one.
    if want.status != 0 && want.status != 1 {
        return Ok(Some(format!("CPython exited {}", want.status)));
    }
    let interp = run_pythrust(source)?;
    if interp != want {
        return Ok(Some(differ("run", &want, &interp)));
    }
    let dir = source.parent().ok_or("source has no directory")?;
    let out = dir.join("native");
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let Some(exe) = build_native(source, &out)? else {
        return Ok(Some("outside the native subset".to_string()));
    };
    let native = run(&mut Command::new(exe), TIMEOUT)?;
    Ok((native != want).then(|| differ("build", &want, &native)))
}

fn differ(backend: &str, want: &Run, got: &Run) -> String {
    format!(
        "{backend} differs\n  CPython status {} stdout:\n{}\n  {backend} status {} stdout:\n{}",
        want.status, want.stdout, got.status, got.stdout
    )
}

#[test]
fn a_seed_names_one_program() {
    assert_eq!(generate(7), generate(7));
    assert_ne!(generate(7), generate(8));
}

#[test]
fn a_setting_that_would_test_nothing_or_overflow_is_refused() {
    assert_eq!(seeds(1, 40), Ok(1..41));
    assert_eq!(seeds(u64::MAX - 1, 1), Ok(u64::MAX - 1..u64::MAX));
    assert!(seeds(1, 0).is_err());
    assert!(seeds(1, MAX_CASES + 1).is_err());
    assert!(seeds(u64::MAX, 1).is_err());
}

#[test]
fn a_program_cpython_cannot_compile_is_not_agreement() -> Res<()> {
    check_oracle()?;
    let dir = scratch("differential-invalid")?;
    let source = dir.join("program.pyr");
    write(&source, "def f(:\n")?;
    assert!(disagreement(&source).is_err());
    write(&source, "raise ValueError(1)\n")?;
    assert_eq!(compiles(&source), Ok(()));
    dir.pass();
    Ok(())
}

#[test]
fn generated_programs_agree() -> Res<()> {
    check_oracle()?;
    build_runtime()?;
    let first = setting("PYTHRUST_DIFF_SEED", DEFAULT_SEED)?;
    let count = setting("PYTHRUST_DIFF_CASES", DEFAULT_CASES)?;
    let dir = scratch("differential")?;
    let mut failures = Vec::new();
    for seed in seeds(first, count)? {
        let case = dir.join(format!("seed{seed}"));
        fs::create_dir_all(&case).map_err(|e| format!("{}: {e}", case.display()))?;
        let source = case.join("program.pyr");
        write(&source, &generate(seed))?;
        // One broken seed must not hide the rest.
        let found = disagreement(&source).unwrap_or_else(Some);
        if let Some(why) = found {
            failures.push(format!("seed {seed}: {}: {why}", source.display()));
        }
    }
    report(failures);
    dir.pass();
    Ok(())
}

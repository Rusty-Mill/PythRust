# Pythrust — spec
Design chat: unknown (backfilled 2026-11-03 from repo docs + remind-me; no single chat) · remind-me tag `pythrust`
Tags: [stated] [agreed] [default] [open]. Grammar details live in `docs/grammar.md` (canonical); this file points, it does not copy.

## Intent
Nano (CDTO, Python-first) wants Python's surface with Rust's guarantees: a Python programmer reads it on day one and gets real speedups with no new mental model. Code starts *loose* (inferred) and is *tempered* (`temper def`) one function at a time. [stated]

## Scope
- In: the phase-2 subset (ints, floats, strings, lists, tuples, dicts, sets, control flow, `T | None`); `temper def` with modes `mut`/`owned`, `raises`; the builtin exception hierarchy and user exception classes; the Cranelift native backend (`pythrust build`); stdlib (`sys`, `os`, `hashlib`, `open`, `csv`, `re`, parts of `collections`); Rust bindings (M6b); tasks via `concurrent.futures` + `pause` (M6c); the package tool (M6d, `pythrust.toml`, `pythrust.lock`); f-strings, comprehensions, multi-file modules, records and classes, function values, lambdas, closures, `@staticmethod`.
- Out / later: the Python bridge's manifest and lock (M6e; `dyn` and imports built, `grammar.md#python-imports-m6e-3`), `shared[T]` and channels (parked), `@functools.cache` is built (D269); setters on `@property` stay out, inheritance between non-exception classes, native generators (7-3; `check` and `run` have them, D297-D301), generator expressions outside a reducer's argument, slice assignment/deletion and computed tuple slices, `try`/`else`, bare `raise`, type-changing rebinding, general unions, arbitrary-precision ints. Full list: `grammar.md#deliberate-omissions-phase-2`.

## Constraints
- Tempering never changes meaning: removing `temper`/modes/`raises` from an accepted program leaves output unchanged. [stated]
- CPython 3.13 is the conformance oracle; every divergence is on `grammar.md#deviations-from-python`. [stated]
- No leaked borrow-checker vocabulary in diagnostics (`tests/vocabulary.rs`). [stated]
- Engineering rules: `CLAUDE.md` § Engineering rules (zero deps unless justified, no `unsafe` outside audited surfaces, tests for non-trivial logic, ask before hard-to-reverse changes). [stated]
- Source extension `.pyr`. [stated]
- Windows must be supported (MSVC). [stated]
- CI targets x86-64 and AArch64 Linux and Windows; macOS is not a current target (2026-12-24). [stated] — D272

## Shape
```
source -> lex -> parse -> infer -> (interp | lower -> ir -> own/rc -> codegen -> object -> cc + pythrust-rt)
```
Modular monolith: `crates/pythrust-compiler` (one module per stage; stages meet only at `span diag token ast exc ir`), `crates/pythrust-rt` (runtime native programs link). Detail: `docs/design.md`, `docs/native.md`, `docs/research/`.

## State
As of main `52df9e3` (2026-12-31). The [roadmap](../roadmap.md) is the implementation inventory; [grammar.md](../grammar.md) owns the language contract and CPython differences.

**Implemented**
- M0–M5 and M6a–M6d: interpreter and checker, native backend, tempering and ownership, stdlib, Rust bindings, tasks/`pause`, manifest/lockfile and embedded binding-runtime source.
- Post-M6 steps 1 to 5: string methods and builtins, f-strings, `with open`, `try`/`finally`, comprehensions, multi-file modules, frozen records, user exceptions, mutable and plain classes, the cycle collector and user context managers.
- Step 6 (functions as values), except the roadmap's unchecked items.
- M6e so far: `dyn` (#1288) and Python imports (#1289).
- Native desktop UI: `import ui`, Workbench and Designer ([ui.md](../ui.md)).

**Not built**
- M6e: the `[python]` manifest and lock (#1290), then its exit driver (#1150).
- Step 7, generators ([research](../research/generators.md)): 7-2 built (`check` and `run`); 7-3 native, 7-4 iterators as values, and Q41 (`next`) remain.
- Parked: `shared[T]` and channels, and the other items the roadmap lists with their triggers.

**Worth knowing**
- Driver apps: `apps/fclone-lite` and `apps/logsum`. Both are tempered: `logsum.pyr` and `fclone_fast.pyr` (`apps_stay_tempered` holds it). fclone-lite's `.py` programs stay plain Python, as CPython's oracle and the benchmarks' source.
- Seeded differential testing (`tests/conformance/differential.rs`): generated programs of closures and exception cleanup must agree across CPython, `run` and `build`. `PYTHRUST_DIFF_SEED` and `PYTHRUST_DIFF_CASES` widen the search.
- Performance experiments and their verdicts are in [benchmarks.md](../benchmarks.md) and `docs/benchmarks/`. #810 was rejected for a float-list regression; only its evidence was merged.
- The original bootstrap plan is [archived](../archive/bootstrap-handoff.md).

## Acceptance — first slice (for a new thread)
- [ ] `docs/roadmap.md` item for the thread is checked only with a test that holds it.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` green.
- [ ] Any new CPython deviation is added to `grammar.md#deviations-from-python` with a fixture.

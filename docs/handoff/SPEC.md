# Pythrust — spec
Design chat: unknown (backfilled 2026-11-03 from repo docs + remind-me; no single chat) · remind-me tag `pythrust`
Tags: [stated] [agreed] [default] [open]. Grammar details live in `docs/grammar.md` (canonical); this file points, it does not copy.

## Intent
Nano (CDTO, Python-first) wants Python's surface with Rust's guarantees: a Python programmer reads it on day one and gets real speedups with no new mental model. Code starts *loose* (inferred) and is *tempered* (`temper def`) one function at a time. [stated]

## Scope
- In: the phase-2 subset (ints, floats, strings, lists, tuples, dicts, sets, control flow, `T | None`); `temper def` with modes `mut`/`owned`, `raises`; the builtin exception hierarchy and user exception classes; the Cranelift native backend (`pythrust build`); stdlib (`sys`, `os`, `hashlib`, `open`, `csv`, `re`, parts of `collections`); Rust bindings (M6b); tasks via `concurrent.futures` + `pause` (M6c); the package tool (M6d, `pythrust.toml`, `pythrust.lock`); f-strings, comprehensions, multi-file modules, records and classes, function values, lambdas, closures, `@staticmethod`.
- Out / later: the Python bridge in native `build`, and its manifest and lock (M6e; `dyn` and imports in `run` built, `grammar.md#python-imports-m6e-3`), `shared[T]` and channels (parked), `@functools.cache` (planned; `@property` read-only and `@staticmethod` are built), inheritance between non-exception classes, generators, generator expressions outside a reducer's argument, slice assignment/deletion and computed tuple slices, `try`/`else`, bare `raise`, type-changing rebinding, general unions, arbitrary-precision ints. Full list: `grammar.md#deliberate-omissions-phase-2`.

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

## State (2026-12-28, main 7a9935c)
M0–M5, M6a–M6d and post-M6 steps 1–5 are implemented; step 6 (functions as values) is done except its roadmap's unchecked items. M6e (research/python-bridge.md) is partly built: `dyn`, and Python imports in `check` and `run`; native `build` of them is allowed new runtime exports (D289) and not yet built; `shared[T]`/channels remain parked. See [current handoff](../handoff.md#state) and [roadmap](../roadmap.md). Driver apps: fclone-lite (`apps/fclone-lite/`) and logsum (`apps/logsum/`).

## Acceptance — first slice (for a new thread)
- [ ] `docs/roadmap.md` item for the thread is checked only with a test that holds it.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` green.
- [ ] Any new CPython deviation is added to `grammar.md#deviations-from-python` with a fixture.

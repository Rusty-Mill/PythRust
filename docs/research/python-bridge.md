# M6e: Python typed bridge

**Status: design note, card #1287. `dyn` (M6e-2) is implemented ([grammar.md](../grammar.md#dyn-m6e-2), D277-D281); Python imports (M6e-3) work in `check` and `run` ([grammar.md](../grammar.md#python-imports-m6e-3)); not yet in `build`.** Settled rows are D243-D246 (`[default]`, revisable) and D253-D254 (`[stated]`, Nano 2026-12-24). Q32 is answered by D284 (`PythonError`); Q39 is answered by D289 (`[stated]`): native `build` may add `unsafe` exports inside `pythrust-rt`'s audited C ABI surface, with no new dependency. The note itself adds no dependency or `unsafe`.

## Objective

[design.md](../design.md#interop) promises a typed bridge: Python modules import as a dynamic type, stubs temper the boundary, and a cheap runtime check at the crossing makes a wrong stub fail loudly. The second app, `apps/logsum` (#192), now exists, so M6e no longer waits. This note fixes the shape; the four children implement it.

## Decided

1. **Stubs (D243).** A stub is a `.pyr` file next to the program, in the form of M6b's binding stubs (`temper def` signatures, body `...`). Never inferred from Python source. No stub: the import is the `dyn` module. Reading `.pyi` files or type hints directly (design.md) is later work, not M6e. **Drift:** design.md says existing hints and `.pyi` stubs "are read directly"; M6e does not do that.
2. **Crossing (D244).** `int float bool None str bytes` cross by value; `list[T]` and `dict[K, V]` of those by copy, so the Python object is never aliased and the ownership rules (D3, D4, tasks rule 4) see no shared mutable state. Anything else is `dyn`. A value that does not match the stub at the crossing is a fatal fault (D7, amended by D257) printing CPython's `TypeError` line naming the stub, function, position and received type.
3. **Tasks and the GIL (D245).** Python calls from tasks are serialized because the one helper process (D253) handles one request at a time (D258; no GIL is held by Pythrust); Pythrust-only work in other tasks stays parallel. A `dyn` value is not shared between tasks. Free-threaded CPython is out of the first cut.
4. **Manifest and lock (D246).** M6e-4 un-reserves `[python]` (D31): package name to exact version, in the same strict TOML subset (no inline tables, D42/D43). `pythrust.lock` gains one section per package with version and artifact hash; `lock`, `lock --check` and the missing, stale and extra errors apply as for Rust bindings. `[pythrust]` stays reserved. The exact spelling is #1290's. How packages are fetched needs approval before any new dependency.
5. **CI.** `ci.yml` already pins CPython 3.13 (the oracle). M6e-3 runs bridge fixtures on the existing Linux and Windows lanes of the canonical workflow (#199); macOS is not reintroduced.

## Decided by Nano (2026-12-24)

- **How `run` and `build` reach CPython (Q31, D253): subprocess now, embed later.** Both spawn `python3` with a small fixed helper script and a line protocol; `python3` must be installed. No new `unsafe` in M6e until call cost is measured, except the native `build` exports D289 allows; D27/D176 are unchanged and `run` and `build` behave alike. D244's crossing contract holds either way. Embedding libpython is a later, separate decision that needs Nano.
- **logsum's package (Q30, D254): `python-dateutil`.** Pure Python; parses the messy timestamps logs carry and returns `datetime`, so it exercises `dyn` and a real crossing. #1290's fetch method (pip download with hashes, or a vendored wheel) still needs approval before any new dependency.

## Obligations for #1289 (Codex review of #196, non-blocking, nothing here changes a decision)

- **Line protocol is lossless or it refuses.** #1289 specifies the encoding of every crossing type: `bool` stays distinct from `int`; an `int` outside `i64` is a crossing failure; `bytes` cross in a binary-safe form; embedded newlines and non-finite floats are encoded or refused, never altered; `dict` keys not `str`, `int`, `bool` or `None` are refused; `None` and an absent result are different messages.
- **`dyn` values are remote references.** A `dyn` (a `datetime` from `python-dateutil`) is a handle to an object kept alive in the helper process. #1289 specifies the handle's lifetime and release (when Pythrust drops it), that copies of a handle alias one Python object, and that a handle is not shared between tasks (D245).
- **The crossing error is fatal (D257).** `ExcKind::ALL` has no catchable `TypeError`, so a crossing mismatch is a fatal fault printing CPython's `TypeError` line, as `ord` does; not catchable. A catchable one would reverse B4 choice 5 and is Nano's call; it is additive later. Separate from Q32.
- **Serialization is the helper's, not the GIL's.** The helper handles one request to completion at a time (D258), with request and response synchronized across concurrent Pythrust callers. #1289 states that Python module state is shared in the one helper (tasks see each other's Python side effects) and that queue order is unspecified.

## Open

**Q32 (answered, D284):** what a Python exception becomes at the crossing: one `PythonError(Exception)` carrying class name and message, listed in `raises`; same-named builtins; or both. Expert recommendation: one `PythonError`, so a caller can tell a library failure from its own. This note uses `PythonError` as the working name.

## Children

All four stay, in this order. Each cites this note and changes only where marked.

| Card | Scope | Depends on |
| --- | --- | --- |
| #1288 M6e-2 | `dyn` in the front end, interpreter and native build; tempered code still rejects it (D1). Done | none |
| #1289 M6e-3 | `import` of a Python module, stubs, crossing check, exceptions, the subprocess helper (D253), CI fixtures on the Linux and Windows lanes | none |
| #1290 M6e-4 | `[python]` table and lock sections; the fetch method | approval for the fetch method |
| #1150 M6e-5 | M6 exit driver: logsum with `python-dateutil`, matched against CPython | all above |

#1294 is parked.

## Deviations to record when built

- A Python value that is not in the crossing set is `dyn`; it never silently becomes a typed value.
- A stub is trusted at compile time and checked at run time; a wrong stub fails at the first call, not at `check`.
- Python calls from tasks are serialized (D245).

## Not decided here

Free-threaded CPython; inferred or `.pyi` stubs; views of Python lists; per-task interpreters.

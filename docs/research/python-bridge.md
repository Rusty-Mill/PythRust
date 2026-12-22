# M6e: Python typed bridge

**Status: design note, card #1287. Not implemented.** Settled rows are D243-D246 (`[default]`, revisable); three questions are open with Nano (Q30-Q32, [OPEN_QUESTIONS](../handoff/OPEN_QUESTIONS.md)) and their parts are marked **open** below. Nothing here adds code, a dependency or `unsafe`.

## Objective

[design.md](../design.md#interop) promises a typed bridge: Python modules import as a dynamic type, stubs temper the boundary, and a cheap runtime check at the crossing makes a wrong stub fail loudly. The second app, `apps/logsum` (#192), now exists, so M6e no longer waits. This note fixes the shape; the four children implement it.

## Decided

1. **Stubs (D243).** A stub is a `.pyr` file next to the program, in the form of M6b's binding stubs (`temper def` signatures, body `...`). Never inferred from Python source. No stub: the import is the `dyn` module. Reading `.pyi` files or type hints directly (design.md) is later work, not M6e. **Drift:** design.md says existing hints and `.pyi` stubs "are read directly"; M6e does not do that.
2. **Crossing (D244).** `int float bool None str bytes` cross by value; `list[T]` and `dict[K, V]` of those by copy, so the Python object is never aliased and the ownership rules (D3, D4, tasks rule 4) see no shared mutable state. Anything else is `dyn`. A value that does not match the stub at the crossing raises the builtin `TypeError` naming the stub, function, position and received type.
3. **Tasks and the GIL (D245).** A call into Python holds the GIL for its duration, so Python calls from tasks are serialized; Pythrust-only work in other tasks stays parallel. A `dyn` value is not shared between tasks. Free-threaded CPython is out of the first cut.
4. **Manifest and lock (D246).** M6e-4 un-reserves `[python]` (D31): package name to exact version, in the same strict TOML subset (no inline tables, D42/D43). `pythrust.lock` gains one section per package with version and artifact hash; `lock`, `lock --check` and the missing, stale and extra errors apply as for Rust bindings. `[pythrust]` stays reserved. The exact spelling is #1290's. How packages are fetched needs approval before any new dependency.
5. **CI.** `ci.yml` already pins CPython 3.13 (the oracle). M6e-3 extends bridge fixtures to the Linux, macOS and Windows jobs.

## Open (Nano)

| Question | Options | Expert recommendation | Until answered |
| --- | --- | --- | --- |
| **Q30:** the Python package logsum imports | `python-dateutil`; `tabulate`; `humanize` (all pure Python) | `python-dateutil`: parses the messy timestamps logs carry, returns `datetime`, so it exercises `dyn` and a real crossing | No package name appears in stubs, fixtures or manifests; #1289 and #1150 stay blocked |
| **Q31:** how `run` and `build` reach CPython | embed libpython (dlopen, hand-declared externs in `pythrust-rt`'s audited C ABI; widens D27/D176); subprocess with a fixed helper script and line protocol; subprocess first, embed later | Subprocess first: no new `unsafe`, `run` and `build` identical; D244's contract is the same either way. Revisit embedding with a measurement | No bridge code, no new `unsafe`; #1289's mechanism text is provisional |
| **Q32:** what a Python exception becomes | one `PythonError(Exception)` with class name and message; map common classes to same-named builtins; both | One `PythonError`, listed in `raises`: the caller can tell a library failure from its own | The note writes `PythonError` as the working name |

design.md's "Rejected: embed-CPython-only" concerned the language runtime, not this choice, but points away from embedding as the default.

## Children

All four stay, in this order. Each cites this note and changes only where marked.

| Card | Scope | Depends on |
| --- | --- | --- |
| #1288 M6e-2 | `dyn` in the front end and interpreter; tempered code still rejects it (D1) | none |
| #1289 M6e-3 | `import` of a Python module, stubs, crossing check, exceptions, CI fixtures on three OSes | Q30, Q31, Q32 |
| #1290 M6e-4 | `[python]` table and lock sections; the fetch method | Q30, approval for any dependency |
| #1150 M6e-5 | M6 exit driver: logsum with the Q30 package, matched against CPython | all above |

#1294 is parked.

## Deviations to record when built

- A Python value that is not in the crossing set is `dyn`; it never silently becomes a typed value.
- A stub is trusted at compile time and checked at run time; a wrong stub fails at the first call, not at `check`.
- Python calls from tasks are serialized (D245).

## Not decided here

Free-threaded CPython; inferred or `.pyi` stubs; views of Python lists; per-task interpreters.

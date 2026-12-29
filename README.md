# Pythrust

Python's surface, Rust's guarantees. Code starts loose (inferred, Python-feeling) and is *tempered* (hardened) one function at a time.

**Status** (main `7a9935c`, 2026-12-28): the interpreter, checker and syntax (M0–M3), the native backend (M4), tempering and ownership (M5), and M6a–M6d (stdlib, Rust bindings, tasks with `pause`, the manifest/lockfile tool) are implemented. So are the later steps: string methods and builtins, comprehensions and reducer generator expressions, multi-file modules, frozen records, mutable and plain classes (with a cycle collector and `with` on objects), user exceptions, `key=`, function values, lambdas, closures and `@staticmethod`.

Not built: Python imports in native `build` and their manifest and lock (M6e, [designed](docs/research/python-bridge.md); `run` imports Python), `shared[T]` and channels (parked), `@property` and `@functools.cache`, inheritance between non-exception classes, generators, and module- or project-wide tempering. The standard library is a small subset (`sys`, `os`, `hashlib`, `csv`, `re`, `concurrent.futures`, parts of `collections` and `dataclasses`).

CI targets x86-64 and AArch64 on Linux and Windows (MSVC); macOS is not a target. See the [roadmap](docs/roadmap.md) for what is left, [native.md](docs/native.md#known-gaps) for backend gaps, and the [canonical list](docs/grammar.md#deviations-from-python) of CPython differences.

`pythrust check file.pyr` checks without executing; `pythrust run file.pyr` interprets; `pythrust build file.pyr` emits a native executable. Ordinary native builds need the runtime archive beside the compiler or at `PYTHRUST_RT`; Rust-binding builds instead compile extracted embedded runtime source ([runtime setup](docs/native.md#runtime-resolution)). Exceptions use per-thread pending state and explicit branches, rather than a second return value.

**Goal:** a Python programmer can read it on day one and get real speedups without a new mental model.

- [Design sketch](docs/design.md)
- [Roadmap](docs/roadmap.md)
- [Loose syntax grammar](docs/grammar.md)
- [Claude Code handoff](docs/handoff.md)
- [Safety](docs/safety.md): what memory safety depends on, how it is checked and where the checks stop; not built: [task cancellation](docs/research/cancellation.md)
- Research (decided 2026-10-25): [backend](docs/research/backend.md), [ownership](docs/research/ownership.md), [pause and shared syntax](docs/research/concurrency-syntax.md), [IR](docs/research/ir.md); M6b (decided 2026-10-31): [Rust interop](docs/research/rust-interop.md)

Layout: `crates/pythrust-compiler` (compiler, written in Rust), `crates/pythrust-rt` (runtime linked into native programs), `docs/` (design and roadmap).

## Capabilities

- `pythrust-check`: Checks Python-like source without running it
- `pythrust-interpreter`: Interprets Pythrust programs
- `pythrust-native`: Compiles Pythrust programs to native executables

# Pythrust

Python's surface, Rust's guarantees. Code starts loose (inferred, Python-feeling) and is *tempered* (hardened) one function at a time.

**Status** (main `7a9935c`, 2026-12-28): the interpreter, checker and syntax (M0–M3), the native backend (M4), tempering and ownership (M5), and M6a–M6d (stdlib, Rust bindings, tasks with `pause`, the manifest/lockfile tool) are implemented. So are the later steps: string methods and builtins, comprehensions and reducer generator expressions, multi-file modules, frozen records, mutable and plain classes (with a cycle collector and `with` on objects), user exceptions, `key=`, function values, lambdas, closures and `@staticmethod`.

Not built: Python imports in native `build` and their manifest and lock (M6e, [designed](docs/research/python-bridge.md); `run` imports Python), `shared[T]` and channels (parked), `@property` and `@functools.cache`, inheritance between non-exception classes, generators, and module- or project-wide tempering. The standard library is a small subset (`sys`, `os`, `hashlib`, `csv`, `re`, `concurrent.futures`, parts of `collections` and `dataclasses`).

CI targets x86-64 and AArch64 on Linux and Windows (MSVC); macOS is not a target. See the [roadmap](docs/roadmap.md) for what is left, [native.md](docs/native.md#known-gaps) for backend gaps, and the [canonical list](docs/grammar.md#deviations-from-python) of CPython differences.

`pythrust check file.pyr` checks without executing; `pythrust run file.pyr` interprets; `pythrust build file.pyr` emits a native executable (`build --symbols` keeps its symbol table on Linux). Ordinary native builds need the runtime archive beside the compiler or at `PYTHRUST_RT`; Rust-binding builds instead compile extracted embedded runtime source ([runtime setup](docs/native.md#runtime-resolution)). Exceptions use per-thread pending state and explicit branches, rather than a second return value.

## Native desktop UI

Build this checkout with `cargo build --locked --workspace`. The compiler
bundles the [PythRust UI library](stdlib/ui.pyr) and a single-file workbench.
With the compiler on PATH, try these from the repository root.

```sh
pythrust workbench --design
pythrust workbench --design examples/native-ui/setup.pyr
pythrust workbench examples/native-ui/counter.pyr
pythrust run examples/native-ui/controls.pyr
pythrust run examples/native-ui/workspace.pyr
pythrust run apps/logsum_desktop.pyr
```

Use the [Design tab](docs/ui.md#design-a-native-layout) to arrange widgets,
reuse them across screens, preview a linked prototype (F9) and save runnable
PythRust source. F10 exchanges a limited subset of HTML and inline CSS.

The [workspace example](examples/native-ui/workspace.pyr) combines reusable
editors, tabs, trees, lists and resizable panes using only `import ui`.
Its sample documents stay in memory.

The workbench opens source without running it. Use F6 to check, F5 to run
and F7 to build. See [native UI](docs/ui.md) for keyboard shortcuts,
platform dependencies, mixed Rust projects and tests. The optional
[live mux terminal](docs/ui.md#two-pane-mux-prototype) shares a resizable
split with the editor and uses a sibling rusty_mill checkout.
Workbench also has [read-only service tabs](docs/ui.md#read-only-services)
for Mill Board, the decision inbox, Waiting on you and Portfolio.

**Goal:** a Python programmer can read it on day one and get real speedups without a new mental model.

- [Design sketch](docs/design.md)
- [Roadmap](docs/roadmap.md)
- [Loose syntax grammar](docs/grammar.md)
- [Spec and current state](docs/handoff/SPEC.md)
- [Safety](docs/safety.md): what memory safety depends on, how it is checked and where the checks stop; not built: [task cancellation](docs/research/cancellation.md)
- Research (decided 2026-10-25): [backend](docs/research/backend.md), [ownership](docs/research/ownership.md), [pause and shared syntax](docs/research/concurrency-syntax.md), [IR](docs/research/ir.md); M6b (decided 2026-10-31): [Rust interop](docs/research/rust-interop.md)

## Layout

- `crates/pythrust-compiler`: the compiler and interpreter, written in Rust
- `crates/pythrust-rt`: the runtime linked into native programs
- `crates/pythrust-surface`: the window, text and image backend for `import ui`
- `stdlib/`: bundled `.pyr` modules
- `apps/`: Workbench, Designer and the driver apps
- `examples/`: a few small programs, plus `native-ui/` for desktop examples
- `tests/corpus/`: the conformance corpus, one directory per language area
- `bench/`: benchmark programs and harnesses
- `ci/`: scripts CI runs, and manual UI checks in `ci/ui/`
- `tools/`: a launcher for Workbench with a live terminal
- `docs/`: design, grammar, roadmap, decisions and research

## Capabilities

- `pythrust-ui`: Runs and builds native PythRust desktop interfaces
- `pythrust-check`: Checks Python-like source without running it
- `pythrust-interpreter`: Interprets Pythrust programs
- `pythrust-native`: Compiles Pythrust programs to native executables

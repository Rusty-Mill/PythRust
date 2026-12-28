# What Pythrust's safety depends on

Pythrust aims for native programs with no use-after-free, no data race and no silent integer wrap, without the programmer writing lifetimes or `unsafe`. Nothing here is formally proved. This page lists what has to be right for that to hold, how each part is checked, and where the checks stop.

It describes memory safety and fault behaviour. It is **not a sandbox**: a Pythrust program reads and writes files with the permissions of whoever runs it.

## What a program gets

| Property | How |
| --- | --- |
| Integer overflow never wraps | Checked `i64`; overflow is a fatal fault (D2) |
| Out-of-range index, division by zero, bad unpacking | Checked at run time and catchable (D11) |
| Unbounded recursion | Fatal fault at 1000 active calls, in `run` and native code alike |
| No use-after-free | Reference counts the compiler places, plus a cycle collector (D151, D175) |
| No data race between tasks | The compiler rejects programs where two parties could conflict on a container (rule 4, D25); a conflicting borrow that slips through ends the program |
| No silently skipped check | What the native backend or the ownership analysis cannot handle is a named compile error (D28, D44) |

## What has to be right

A bug in any of these can break the properties above.

**The compiler.** A native program's memory safety rests on the whole path, not just the backend:

1. Inference (`infer`): a wrong type means wrong layout or wrong drop code.
2. Ownership analysis (`own`): a missed conflict is a data race.
3. Lowering (`lower`) and reference-count removal (`rc`): a missing or extra count is a use-after-free or a leak.
4. Code generation (`codegen`), then Cranelift.

The compiler's own crate is `forbid(unsafe_code)`. That keeps the compiler from corrupting its own memory; it says nothing about the code it generates.

**The runtime, `pythrust-rt`.** Every native program links it. It has no third-party dependencies. It is `deny(unsafe_code)`, and `grep -rn "allow(unsafe_code)" crates/pythrust-rt/src` finds every exception:

- The C ABI that generated code calls. Each caller's obligations are written as `# Safety` notes, and only the compiler's correctness meets them.
- `sync.rs`, the reference counts and borrow cell shared between tasks (D27).
- `gc.rs`, the cycle collector (D176).

One contract has no type behind it: a value must be *marked* before another thread can reach it, so that its counts become atomic. Generated code and the runtime uphold that by convention.

**Rust bindings.** The shims come from one fixed template, and a test checks that they hold exactly the expected `unsafe` items (D23). The binding crate itself and everything it depends on are ordinary Rust that Pythrust does not inspect. They can contain `unsafe`, and **building runs their build scripts and macros** on your machine. `pythrust.lock` pins crates.io versions.

**The tools and libraries around it.**

- Compiler dependencies: the `cranelift-*` crates, `target-lexicon`, and `find-msvc-tools` on Windows.
- `rustc`, the Rust standard library, the system linker (`cc` from `PATH`, or MSVC `link.exe`) and the system C library.
- `cargo`, taken from `CARGO` or `PATH`, for binding builds.
- `PYTHRUST_RT` replaces the runtime a native build links, and `PYTHRUST_RT_SRC` replaces the runtime source for binding builds. Whoever sets them chooses the code that runs.

## How it is checked

| Check | Covers | Does not cover |
| --- | --- | --- |
| Conformance corpus against CPython 3.13 | `run` and native output, exit status and fault messages; on x86-64 and AArch64, Linux and Windows | Programs nobody wrote |
| Seeded differential testing (`tests/conformance/differential.rs`) | Generated closures and exception cleanup across CPython, `run` and native | Tasks, classes beyond one context manager, most of the library |
| Leak counter in the debug runtime | A program that ends normally with objects still live | Release runtimes; programs that end in a fault |
| Valgrind memcheck | Invalid reads, writes and frees in corpus programs | Anything but x86-64 Linux |
| Miri | `sync`, `task`, `gc` and the list holds in `seq` | The rest of the C ABI modules |
| ThreadSanitizer | Runtime concurrency tests and task programs; a calibration test checks that injected races are reported | Code Cranelift generated (its own loads and stores); anything but x86-64 Linux |

macOS is not a target and nothing checks it (D272).

## Known limits

- **Very deep object chains.** In a debug build on Windows (checked 2026-12-28), freeing or building a 1,000,000-node linked list under `run` overflowed the interpreter's stack and crashed; 300,000 nodes worked. CPython handles 1,000,000. This is a crash with a message, not memory corruption.
- **Large cyclic-capable structures are slow natively.** Building the same list takes time that grows with the square of its length (about 2 s at 100,000 nodes and 22 s at 300,000, debug runtime): the cycle collector re-walks the whole live chain.
- **Running out of memory** ends the program; it is never catchable.
- **Named gaps** that `build` refuses are listed in [native.md](native.md#known-gaps).

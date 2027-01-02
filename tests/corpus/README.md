# Conformance corpus

Programs are grouped by the part of the language they test, one directory per family. Each `<name>.pyr` program has a golden `<name>.out`: the exact stdout it must print. The phase-2 subset is Python-compatible, so CPython is the oracle. The harness is `crates/pythrust-compiler/tests/conformance.rs`; it compares stdout and exit status, never stderr.

```sh
cargo test --test conformance                 # goldens agree with CPython and `pythrust run`
PYTHRUST_BLESS=1 cargo test --test conformance corpus_matches_cpython   # regenerate goldens
```

`PYTHON` picks the oracle (default `python3`; it must be CPython 3.13, which `corpus_matches_cpython` checks first and CI pins). `PYTHRUST_BIN` picks the binary (default: the one Cargo built for the test run).

Directives go in the leading comment block, which Python ignores:

- `# expect-exit: N`: expected exit status (default 0). A runtime error exits 1, as an uncaught CPython exception does.
- `# deviation: why`: a deviation listed in `docs/grammar.md`. The golden is written by hand and holds Pythrust's output. Blessing skips it, and the harness fails if CPython stops differing.

- `# expect-error: text`: the program must fail `check` (lex, parse, infer, mode checks) with a diagnostic containing `text`, and it needs `# expect-exit: 1`. Every program without it must pass `check`. `corpus_checks` asserts both in process, so diagnostics are covered while `run` is still unwired.

Blessing creates missing goldens, but it refuses to overwrite one when CPython's exit status differs from `expect-exit`. Each program is killed after 10 seconds, so a hang fails the test instead of stalling CI.

Adding a program: pick its family below, write `<family>/<name>.pyr` in the phase-2 subset, bless, read the `.out` before committing. Keep programs well-typed (homogeneous lists, one type per variable) so `pythrust check` can run over the corpus too.

`temper def`, `mut`/`owned` parameter modes and `raises` clauses are not Python, so CPython runs every program *loosened*, with each `temper ` prefix, mode and `raises` clause removed. `tempered_matches_loose` runs the loosened programs that `check` accepts under Pythrust too, checking that tempering and declaring never change meaning.

## Families

A program's name is unique across families, since tests and docs refer to it by name alone. A program that fits two families goes where its name's first word points.

| Directory | What it tests |
|---|---|
| `aliasing/` | shared mutable values, `mut`/`owned` modes, reference counts |
| `basics/` | names, scopes, calls, `def`, control flow, `print`, imports |
| `builtins/` | `round`, `divmod`, `enumerate`, `zip` and the like |
| `caches/` | `@cache` |
| `classes/` | mutable classes, properties, static methods |
| `closures/` | nested `def`, `lambda`, `nonlocal` cells, functions as values |
| `collections/` | `Counter`, `defaultdict` |
| `comprehensions/` | list, set, dict comprehensions, generator expressions |
| `csv/` | the `csv` module |
| `dicts/` | dictionaries and their keys |
| `dyn/` | the `dyn` escape hatch |
| `exceptions/` | `try`, `raise`, `raises`, user exception classes, caught faults |
| `files/` | `open`, `with`, user context managers |
| `fstrings/` | f-strings |
| `generators/` | `yield`, `Iterator[T]`, generator defs in `run` (`build` refuses them until step 7-3) |
| `generics/` | functions generic in their arguments |
| `lists/` | lists, rows and lists of lists |
| `numbers/` | `int`, `float`, `bool`, overflow |
| `optionals/` | `T \| None` and narrowing |
| `records/` | dataclasses, frozen records |
| `regex/` | the `re` module |
| `sets/` | sets |
| `slices/` | slices |
| `sorting/` | `sort`, `sorted`, keys |
| `strings/` | `str` and its methods, Unicode |
| `sys/` | `sys`, `os`, `SystemExit`, the standard streams |
| `tasks/` | executors, futures, `pause` |
| `tempering/` | `temper def` itself; other families temper their own feature |
| `tuples/` | tuples and tuple returns |

Two directories are not families: `modules/` holds programs of several files, one directory each with its main file `main.pyr`, and `data/` the files some programs read. The five programs in `examples/` are part of the corpus too; `SHOWN` in the harness lists them.

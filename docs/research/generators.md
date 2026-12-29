# Step 7-1: generators

**Status: design note, approved by project-expert as defaults (D297-D301); one question open (Q41, `next`).** Docs only: nothing here is built. Cards 7-2 (#1279), 7-3 (#1280) and 7-4 (#1281) build it. Q8 holds: iterators are never eager lists.

## Objective

A `def` containing `yield` is a generator def. Today `yield` is reserved, and `enumerate(...)`, `zip(...)` and `(e for ...)` are "not a value yet" (D51, D58, D121) because there is no value for a lazy sequence to be. This note gives that value a type, an ownership rule for the frame a `yield` leaves suspended, and a native plan, so 7-2 to 7-4 are mechanical.

## The object (D297, D301)

A call of a generator def runs no body. It returns one counted `Iterator[T]` that owns a heap **frame**: the parameters and the locals live across a `yield`. The frame is a party like a task (concurrency.md rule 4): its life runs from the call until it is exhausted or dropped. `Iterator[T]` is one fixed type (D3), storable in a variable, list, dict or field and passable; it is not comparable, hashable, printable or truthy, and has no `len` or indexing (D193's wording). A `for` over a half-used generator continues; a second `for` sees it exhausted, as CPython.

Spelling: `from collections.abc import Iterator`, the `from` form only, `as` allowed (D189's rule). `-> Iterator[T]` is required in a `temper def` and inferred in loose code. `Generator[...]`, `Iterable[T]` as a return and a bare `Iterator` are named errors ("`Generator` is not supported yet; write `Iterator[T]`").

## Ownership of a suspended frame

The gap list's rule: a suspended frame holds references across `yield`, as a pause point does, so ownership treats it like a task that lives until exhausted. Concretely, with no new mode:

- **At the call (D301, amending D297).** The body is deferred, so the frame holds every heap parameter the body uses at all, and every captured heap value, from construction: a parameter read only before the first `yield` (`n = len(xs); yield n`) is retained for that first advance just as one read after it. Each is `owned` (A8: kept past the call), so a caller that still uses the list is the aliasing question grammar.md's D3/D4 (ownership.md) already answer, at the call, not a new one, and A8 and the tempered alias checks never treat these as call-scoped reads. A value-type parameter is copied into the frame. (This widens D297's "kept across a `yield`"; the expert records it as an amendment.)
- **Changes by the consumer.** Take `for x in xs: yield x` and a consumer that appends to `xs` between steps. Loose code keeps Python's meaning: the generator iterates by index and sees the change, as CPython. Tempered code refuses it, with D4's fix-it `list(xs)` ("tempering never changes meaning": tempered only refuses). Natively the frame holds the list and an index, and each resume takes a `Slot` borrow for one read; no borrow is held across a `yield`, so nothing can be left borrowed by a suspended frame.
- **Returns.** A generator yields owned items; D3 applies to a yielded parameter alias as to a returned one.
- **`raises` (D301).** Only the body is deferred. Evaluating the arguments still happens at the call: in `g = gen(int("bad"))` the `ValueError` is raised there, no iterator is constructed, and it counts in the enclosing function's `raises`. Constructing the iterator raises nothing. The def's `raises` is what its body can raise, counted at the consumer's step (`for`, `list(g)`, a reducer) that runs it: a body that yields once and then raises reports the exception at the later advance that reaches the raise, not at construction or at the first successful advance.
- **Terminal states (D301).** Normal completion and an escaping body exception both end the frame the same way, in `run` and in `build`: every reference the frame holds (parameters, captures, locals) is released exactly once, and the exhausted iterator stays as an empty shell, so a stored exhausted generator keeps nothing alive. Later advances report exhaustion without running the body or repeating the exception. The release runs no user code (no finalizers exist) and does not touch yielded values, which the consumer owns independently.
- **Tasks and `pause` (D299).** A generator cannot be a task's argument, result or capture (D196's wording for function values). It may be called and consumed inside a task; the body's reads and changes count for rule 4 at the consuming site. `pause` and executors inside a generator body are named errors (a wait across a suspended frame). A task's `for` over a generator is no pause point.
- **Drop.** Dropping a generator that is not yet finished releases its frame as a terminal transition does, and runs no code. That is why `yield` inside `try` with `finally`, or inside `with` (a `try`/`finally`, D110), is refused (D298): CPython would run the `finally` on close. `try`/`except` around a `yield` is fine.

## Refused forms (D298)

Each is a named "not supported yet" error from the parser or infer, so `run` and `build` agree, a listed deviation, and each can be lifted later without changing an accepted program: `r = yield from ...` and `return value` (bare `return` is allowed), `send`, `throw`, `close`, `__next__`, `x = yield` and `yield` as an expression, `yield` in `try`/`finally` or `with`. `yield from <iterable>` as a statement is allowed: sugar for `for x in it: yield x`, with the same ownership. `next`, `iter` and a builtin `StopIteration` are not in 7-2 ("`next` is not supported yet; use a `for`"); `StopIteration` would be a new builtin class, which lowers D143's limit of 47 user classes to 46. Q41 asks when it ships; the recommendation is its own card after 7-4.

## Native plan (D300, D301, 7-3)

A `lower` pass per generator def over the CFG IR ([ir.md](ir.md)):

- Locals live across a `yield` move into the frame, a counted runtime sequence with its own descriptor as a closure env has (D207), so the collector traces it, and it is gc-capable when a held type is cycle-capable (D152).
- A `state` word starts at 0. `resume(frame)` is a switch on `state` into the body's blocks; `yield v` stores the next state and returns `Yielded(v)`; falling off the end or `return` sets the finished state, releases the frame's references once (the terminal rule above) and returns `Done`. The result is a tag plus a value, as exception lowering already does, so a body that raises returns the pending exception, finishes the frame and releases it the same way; a later `resume` returns `Done` at once.
- `for x in g` becomes a loop calling `resume` and branching on the tag. Reducers and `list(g)` do the same; `sum` still adds as items come.
- `rc::elide` is off for generator-typed values (D175(2)), since a frame is a counted object that a variable read borrows. A generator frame that holds itself is a cycle the collector finds, as D203's recursive closure.
- No new `unsafe` (D27). The only runtime change is a descriptor arm, as `F` was. The debug runtime's size is measured against D137's bound.

## Plan

1. **7-2, `run` (#1279):** parser (`yield`, `yield from` statement, the refusals), infer (`Iterator[T]`, the def's element type, `raises` at the consumer), `own` (owned parameters, the tempered aliasing error), `interp` (a suspended frame; a thread or a re-entrant evaluator is a 7-2 implementation choice for the expert), `for`/`list`/reducers as consumers. Corpus checked against CPython with non-ASCII text where strings are involved; diagnostics for every named error beside an accepted neighbour; SPEC.md's "generators" line leaves "Out / later".
2. **7-3, native (#1280):** the transform above; the 7-2 corpus in `NATIVE`, valgrind-clean; a benchmark table for a generator against the loop it replaces (no headline speedup).
3. **7-4, iterators as values (#1281):** `enumerate`, `zip`, `map`, `filter` and `(e for ...)` become `Iterator[T]`, lifting D51, D58, D121 and D123's computed-start limit (reducer fast paths stay, as D119's loops); `os.walk` is a generator, so roadmap's "no `os.walk` until generators" needs no eager-list deviation. Fixtures `genexp_not_value`, `genexp_computed_start` and the `enumerate`/`zip` ones become accepted programs.

## Open

- Q41: `next(g)`, `next(g, default)`, `iter(g)` and `StopIteration`: later as a card (recommended), with 7-2, or only on demand.
- The `interp` mechanism for a suspended frame (7-2).

# Task cancellation, race and timeouts

**Status: proposed, 2026-12-28. Nothing here is decided or built.** [concurrency.md](concurrency.md#not-in-this-cut) leaves cancellation, timeouts and `as_completed` out; this note says what adding them would mean.

## Recommendation

Build nothing until a real program needs it, as with `shared[T]` and channels. When one does, start with `as_completed`: it answers "handle results as they arrive" and "take the first answer" without touching how tasks end.

## What stays fixed

- **CPython's spellings, from `concurrent.futures`.** Not `asyncio`: functions are uncolored ([design.md](../design.md#concurrency)) and CPython must run the program (Decided 1).
- **A task's lifetime is its `with` block.** Every way out of the block waits for every task.
- **Running tasks are never interrupted.** CPython cannot stop a thread either. So rule 4 is unchanged: a cancelled or timed-out task may still be running, and stays a party until the block ends.
- **A new wait is a pause point** (D26), so tempered code writes `pause` before it.

The consequence to say out loud: **a timeout bounds how long the caller waits for a result, not how long the program runs.** After `result(timeout=1)` raises, leaving the block still waits for the task.

## The pieces

| Step | Surface | What it needs | Cost |
| --- | --- | --- | --- |
| 1 | `as_completed(futs)` | A completion queue per executor; a type rule that lets it consume a local list of futures | Small |
| 2 | `fut.cancel()`, `ex.shutdown(cancel_futures=True)` | Removing a job that has not started; `CancelledError` | Medium |
| 3 | `fut.result(timeout=s)` | A timed wait; `TimeoutError` | Small runtime, but a new exception class |
| 4 | `wait(futs, return_when=FIRST_COMPLETED)` | Sets of futures, which [the scope rule](concurrency.md#the-surface) forbids today | Large |

**Race** ("first answer wins") is steps 1 and 2 together: take the first of `as_completed`, then cancel the rest. Tasks already running still finish.

### Runtime notes

- A queued job (`pythrust-rt/src/task.rs`) holds raw argument slots, and only the compiled thunk knows their types and drops them. A cancelled job never runs its thunk, so step 2 needs argument descriptors on the job or a second thunk that only drops. Without one, cancelling leaks.
- The arguments were marked at `submit`, so the submitting thread can safely drop them.
- A future gains a third outcome, cancelled, beside a value and a raised exception.
- The new exports are C ABI, so no new kind of `unsafe` (D27).

### Exceptions

In CPython 3.13, `concurrent.futures.TimeoutError` is the builtin `TimeoutError`, a subclass of `OSError`, so `except OSError` catches a timeout. `CancelledError` derives from `Exception`. Each is a new class in the hierarchy, to be confirmed by the owner as `ShutDown` was to be.

## What `run` does

`run` finishes each task at `submit` (D25). So under `run`, no timeout fires, `cancel()` always returns `False`, a task a native build would cancel still has its side effects, and `as_completed` yields in submit order.

- **`as_completed`:** accept. Submit order is one legal completion order. The corpus keeps only programs whose output does not depend on it.
- **`cancel()` and `timeout=`:** recommended, refuse by name in `run`, as a channel `get` that would wait forever is refused. `cancel()` returning `False` under `run` and `True` natively sends a program down a different branch.
- The alternative is to accept them as listed deviations, which keeps `run` usable for such programs. Giving `run` a real scheduler would reverse D25.

## Left as it is

Leaving a loop over `ex.map` early runs the remaining tasks, though CPython cancels those not started (decided, 2026-11-01; fixture `tasks_map_break`). Step 2 would make matching CPython possible, but changing it is a separate decision.

## Not proposed

`asyncio`; interrupting a running task, or a cancel flag tasks poll (that needs `shared[T]`); process pools; `add_done_callback`. A Python-bridge call inside a task would occupy the one helper process and could not be stopped cheaply.

## Questions for the owner

1. Build any of this now, or wait for a program that needs it?
2. If built, cancel only tasks that have not started?
3. In `run`, refuse `cancel()` and `timeout=` by name, or accept them as listed deviations?

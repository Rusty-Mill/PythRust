//! Generator defs (step 7-2, D297, D298): a call runs no body and returns
//! a [`Generator`], which owns the def's frame and a stack of where each
//! open statement stands. Each step pushes the frame back, runs to the
//! next `yield` and pops it again, so nothing needs a thread: `yield` is a
//! statement, and a statement with none in it runs as it does anywhere.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use super::builtins::{extreme_of, float_sum, Builtin};
use super::methods::{Method, Name};
use super::ops::overflow;
use super::release::release;
use super::value::{Iter, Value};
use super::{rt_err, stdlib, tasks, writable, zip, Exec, Flow, Frame, Func, Interp, MAX_DEPTH};
use crate::ast::{Block, Expr, Handler, Ident, Stmt, StmtKind, Target};
use crate::span::Span;

/// What a call of a generator def returns: the frame, suspended between
/// steps (D297).
pub(super) struct Generator<'m> {
    state: RefCell<State<'m>>,
    /// The def's span, where a step's own errors are put.
    span: Span,
}

impl fmt::Debug for Generator<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<generator>")
    }
}

/// Dropping a generator frees its frame from the release worklist, not by
/// recursion: a chain of unstarted generators, each holding the last as a
/// parameter or a `yield from` source, is as long as a program cares to
/// make it (D301). Runs no code.
impl Drop for Generator<'_> {
    fn drop(&mut self) {
        let mut held = Vec::new();
        self.hand_over(&mut held);
        release(held);
    }
}

impl<'m> Generator<'m> {
    /// Moves what a suspended frame holds onto `held`, leaving the shell
    /// finished: [`release`](super::release) calls this as it takes a
    /// generator apart.
    pub(super) fn hand_over(&mut self, held: &mut Vec<Value<'m>>) {
        let State::Suspended(live) = std::mem::replace(self.state.get_mut(), State::Done) else {
            return;
        };
        let Live { frame, stack } = *live;
        held.extend(frame.vars.into_values());
        for cont in stack {
            match cont {
                Cont::For(ForLoop { items, .. }) | Cont::From(items) => items.release_into(held),
                _ => {}
            }
        }
    }
}

impl<'m> Items<'m> {
    /// Moves the values this source alone keeps alive onto `held`.
    fn release_into(self, held: &mut Vec<Value<'m>>) {
        match self {
            Items::Gen(g) => held.push(Value::Gen(g)),
            Items::Iter(Iter::List(l, _), _) => held.push(Value::List(l)),
            Items::Iter(Iter::Tuple(t, _), _) => held.push(Value::Tuple(t)),
            _ => {}
        }
    }
}

enum State<'m> {
    /// Not started, or stopped at a `yield`.
    Suspended(Box<Live<'m>>),
    /// Inside a step: a step of it meets this.
    Running,
    /// Finished, by its end or an exception: an empty shell (D301).
    Done,
}

struct Live<'m> {
    frame: Frame<'m>,
    stack: Vec<Cont<'m>>,
}

/// One open statement of a suspended body, innermost last.
enum Cont<'m> {
    /// The statements of a block still to run.
    Block(&'m [Stmt], usize),
    /// A `while` whose body just ended or is about to start.
    While(&'m Expr, &'m Block, &'m Block),
    For(ForLoop<'m>),
    /// `yield from it`: each step yields the next item.
    From(Items<'m>),
    /// A `try` body is running; its handlers apply to what it raises.
    Try(&'m [Handler]),
    /// A handler is running; its `as` name is unbound after it.
    Handler(Option<&'m Ident>),
}

struct ForLoop<'m> {
    target: &'m Target,
    body: &'m Block,
    orelse: &'m Block,
    items: Items<'m>,
}

/// What a `for` or `yield from` inside a generator steps, one item at a
/// time, with the state it needs to be stepped again.
enum Items<'m> {
    Iter(Iter<'m>, Span),
    Zip(zip::Zipped<'m>),
    Results(Rc<RefCell<std::collections::VecDeque<super::value::Outcome<'m>>>>),
    File(Rc<super::value::File>, Span),
    Gen(Rc<Generator<'m>>),
}

/// How one move of the machine ended.
enum Move<'m> {
    /// Nothing to report: go on.
    On,
    Yield(Value<'m>),
    Finished,
}

impl<'m> Interp<'m, '_> {
    /// The call of generator def `func`: binds its arguments now, as any
    /// call does, and runs nothing (D297, D301).
    pub(super) fn start(
        &mut self,
        func: Rc<Func<'m>>,
        vars: std::collections::HashMap<&'m str, Value<'m>>,
    ) -> Value<'m> {
        let body = &func.def.body;
        let frame = Frame {
            func: Rc::clone(&func),
            vars,
            own_cells: std::collections::HashSet::new(),
        };
        let stack = vec![Cont::Block(body, 0)];
        let live = Box::new(Live { frame, stack });
        let state = RefCell::new(State::Suspended(live));
        let span = func.def.span;
        Value::Gen(Rc::new(Generator { state, span }))
    }

    /// The generator's next item, or `None` once it is finished. An
    /// exception the body raises ends it and comes out here; later steps
    /// find it finished (D301).
    pub(super) fn resume(&mut self, g: &Rc<Generator<'m>>) -> Exec<'m, Option<Value<'m>>> {
        let state = std::mem::replace(&mut *g.state.borrow_mut(), State::Running);
        let live = match state {
            State::Suspended(live) => live,
            State::Done => {
                *g.state.borrow_mut() = State::Done;
                return Ok(None);
            }
            State::Running => {
                let msg = "generator already executing".to_string();
                return Err(super::raised(crate::exc::ExcKind::Value, msg, g.span));
            }
        };
        if self.frames.len() >= MAX_DEPTH {
            *g.state.borrow_mut() = State::Suspended(live);
            let msg = "RecursionError: maximum recursion depth exceeded".to_string();
            return Err(rt_err(g.span, msg).into());
        }
        let Live { frame, mut stack } = *live;
        self.frames.push(frame);
        let out = self.drive(&mut stack);
        let frame = self.frames.pop();
        match (out, frame) {
            (Ok(Move::Yield(v)), Some(frame)) => {
                *g.state.borrow_mut() = State::Suspended(Box::new(Live { frame, stack }));
                Ok(Some(v))
            }
            (Ok(_), _) => {
                *g.state.borrow_mut() = State::Done;
                Ok(None)
            }
            (Err(e), _) => {
                *g.state.borrow_mut() = State::Done;
                Err(e)
            }
        }
    }

    /// Every item a generator has left, as a list.
    pub(super) fn drain_gen(&mut self, g: &Rc<Generator<'m>>) -> Exec<'m, Value<'m>> {
        let mut items = Vec::new();
        while let Some(v) = self.resume(g)? {
            items.push(v);
        }
        Ok(Value::list(items))
    }

    /// Runs until a `yield` or the end; an exception goes to the nearest
    /// `try` open in the body that names it.
    fn drive(&mut self, stack: &mut Vec<Cont<'m>>) -> Exec<'m, Move<'m>> {
        loop {
            match self.advance(stack) {
                Ok(Move::On) => {}
                Ok(done) => return Ok(done),
                Err(super::Unwind::Raise(exc, span)) => self.catch(stack, exc, span)?,
                Err(fault) => return Err(fault),
            }
        }
    }

    /// One move: the open statement on top of `stack` takes a step.
    fn advance(&mut self, stack: &mut Vec<Cont<'m>>) -> Exec<'m, Move<'m>> {
        let Some(top) = stack.last_mut() else {
            return Ok(Move::Finished);
        };
        match top {
            Cont::Block(stmts, next) => {
                let Some(stmt) = stmts.get(*next) else {
                    stack.pop();
                    return Ok(Move::On);
                };
                *next += 1;
                self.statement(stmt, stack)
            }
            Cont::While(test, body, orelse) => {
                let (test, body, orelse) = (*test, *body, *orelse);
                let next = match self.eval(test)?.truthy() {
                    true => Cont::Block(body, 0),
                    false => {
                        stack.pop();
                        Cont::Block(orelse, 0)
                    }
                };
                stack.push(next);
                Ok(Move::On)
            }
            Cont::For(l) => {
                let (target, body, orelse) = (l.target, l.body, l.orelse);
                let item = self.next_item(&mut l.items)?;
                let next = match item {
                    Some(v) => {
                        self.assign(target, v)?;
                        Cont::Block(body, 0)
                    }
                    None => {
                        stack.pop();
                        Cont::Block(orelse, 0)
                    }
                };
                stack.push(next);
                Ok(Move::On)
            }
            Cont::From(items) => match self.next_item(items)? {
                Some(v) => Ok(Move::Yield(v)),
                None => {
                    stack.pop();
                    Ok(Move::On)
                }
            },
            Cont::Try(_) => {
                stack.pop();
                Ok(Move::On)
            }
            Cont::Handler(binding) => {
                let binding = *binding;
                self.unbind(binding);
                stack.pop();
                Ok(Move::On)
            }
        }
    }

    /// `stmt`, which `advance` has moved past: one with no `yield` in it
    /// runs whole; one with opens its loop or branch on the stack.
    fn statement(&mut self, stmt: &'m Stmt, stack: &mut Vec<Cont<'m>>) -> Exec<'m, Move<'m>> {
        let yields = !crate::ast::yields(std::slice::from_ref(stmt)).is_empty();
        if !yields {
            return match self.exec(stmt)? {
                Flow::Next => Ok(Move::On),
                flow => self.jump(stack, flow),
            };
        }
        match &stmt.kind {
            StmtKind::Yield(e) => return Ok(Move::Yield(self.eval(e)?)),
            StmtKind::YieldFrom(e) => {
                let items = self.items_of(e)?;
                stack.push(Cont::From(items));
            }
            StmtKind::If {
                branch,
                elifs,
                orelse,
            } => {
                let mut chosen = orelse;
                for b in std::iter::once(branch).chain(elifs) {
                    if self.eval(&b.test)?.truthy() {
                        chosen = &b.body;
                        break;
                    }
                }
                stack.push(Cont::Block(chosen, 0));
            }
            StmtKind::While { branch, orelse } => {
                stack.push(Cont::While(&branch.test, &branch.body, orelse));
            }
            StmtKind::For {
                target,
                iter,
                body,
                orelse,
            } => {
                let items = self.items_of(iter)?;
                stack.push(Cont::For(ForLoop {
                    target,
                    body,
                    orelse,
                    items,
                }));
            }
            StmtKind::Try { body, handlers, .. } => {
                stack.push(Cont::Try(handlers));
                stack.push(Cont::Block(body, 0));
            }
            _ => {
                let msg = "internal: a `yield` the generator cannot suspend at".to_string();
                return Err(rt_err(stmt.span, msg).into());
            }
        }
        Ok(Move::On)
    }

    /// A `break`, `continue` or `return` leaving the open statements.
    fn jump(&mut self, stack: &mut Vec<Cont<'m>>, flow: Flow<'m>) -> Exec<'m, Move<'m>> {
        let (span, ends, word) = match flow {
            Flow::Return(..) => {
                // Leaving a handler unbinds its `as` name, `return` too.
                while let Some(top) = stack.pop() {
                    if let Cont::Handler(binding) = top {
                        self.unbind(binding);
                    }
                }
                return Ok(Move::Finished);
            }
            Flow::Break(span) => (span, true, "'break' outside loop"),
            Flow::Continue(span) => (span, false, "'continue' not properly in loop"),
            Flow::Next => return Ok(Move::On),
        };
        while let Some(top) = stack.last() {
            match top {
                Cont::While(..) | Cont::For(_) => {
                    if ends {
                        stack.pop();
                    }
                    return Ok(Move::On);
                }
                Cont::Handler(binding) => {
                    let binding = *binding;
                    self.unbind(binding);
                    stack.pop();
                }
                _ => {
                    stack.pop();
                }
            }
        }
        Err(rt_err(span, format!("SyntaxError: {word}")).into())
    }

    /// Leaves the open statements for the nearest `try` whose handler
    /// names `exc`, running it; `Err` when none does.
    fn catch(
        &mut self,
        stack: &mut Vec<Cont<'m>>,
        exc: Rc<super::Exc<'m>>,
        span: Span,
    ) -> Exec<'m, ()> {
        while let Some(top) = stack.pop() {
            match top {
                Cont::Handler(binding) => self.unbind(binding),
                Cont::Try(handlers) => {
                    for h in handlers {
                        if !self.catches(h, &exc.kind)? {
                            continue;
                        }
                        if let Some(b) = &h.binding {
                            self.store(&b.name, Value::Exc(Rc::clone(&exc)));
                        }
                        stack.push(Cont::Handler(h.binding.as_ref()));
                        stack.push(Cont::Block(&h.body, 0));
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err(super::Unwind::Raise(exc, span))
    }

    /// Unbinds a handler's `as` name, as a handler's end does.
    fn unbind(&mut self, binding: Option<&'m Ident>) {
        let Some(binding) = binding else {
            return;
        };
        match self.frames.last_mut() {
            Some(frame) => match frame.vars.get(binding.name.as_str()) {
                Some(Value::Cell(cell)) => {
                    cell.take();
                }
                _ => {
                    frame.vars.remove(binding.name.as_str());
                }
            },
            None => {
                self.globals.remove(binding.name.as_str());
            }
        }
    }

    /// What `iter` iterates, evaluated, for a loop that may be suspended.
    fn items_of(&mut self, iter: &'m Expr) -> Exec<'m, Items<'m>> {
        if let Some(z) = self.lazy(iter)? {
            return Ok(Items::Zip(z));
        }
        if let Some(items) = self.dict_view(iter)? {
            return Ok(Items::Iter(items, iter.span));
        }
        let v = self.eval(iter)?;
        Ok(match v {
            Value::Results(r) => Items::Results(r),
            Value::File(f) => Items::File(f, iter.span),
            Value::Gen(g) => Items::Gen(g),
            v => Items::Iter(v.iter(iter.span)?, iter.span),
        })
    }

    fn next_item(&mut self, items: &mut Items<'m>) -> Exec<'m, Option<Value<'m>>> {
        match items {
            Items::Iter(it, span) => match it.next() {
                Some(v) => Ok(Some(v)),
                None => match it.changed_size() {
                    Some(msg) => Err(rt_err(*span, format!("RuntimeError: {msg}")).into()),
                    None => Ok(None),
                },
            },
            Items::Zip(z) => z.step(),
            Items::Results(r) => tasks::take(r),
            Items::File(f, span) => Ok(stdlib::next_line(f, *span)?),
            Items::Gen(g) => {
                let g = Rc::clone(g);
                self.resume(&g)
            }
        }
    }
}

impl<'m> Interp<'m, '_> {
    /// `callee` of a generator argument that reads it between resumes, not
    /// after draining it: `any`, `all`, `sum`, `min`, `max` and
    /// `list.extend` (D297). `None` when `callee` is no such consumer, so
    /// the generator is passed on as the value it is (`xs.append(g)`).
    /// `values` are the call's evaluated arguments, in source order.
    pub(super) fn consume_gen(
        &mut self,
        callee: &Value<'m>,
        args: &[crate::ast::Arg],
        values: &[Value<'m>],
        span: Span,
    ) -> Exec<'m, Option<Value<'m>>> {
        let Some((Value::Gen(g), rest)) = values.split_first() else {
            return Ok(None);
        };
        if args.first().is_some_and(|a| a.name.is_some()) {
            return Ok(None);
        }
        Ok(Some(match (callee, rest) {
            (Value::Builtin(b @ (Builtin::Any | Builtin::All)), []) => {
                self.decide_gen(g, *b == Builtin::Any)?
            }
            (Value::Builtin(Builtin::Sum), [] | [_]) => self.sum_gen(g, rest.first(), span)?,
            (Value::Builtin(b @ (Builtin::Min | Builtin::Max)), []) => {
                extreme_of(*b, || self.resume(g), span)?
            }
            (Value::Method(m), []) => match m.as_ref() {
                Method::List(Name::Extend, list) => {
                    while let Some(v) = self.resume(g)? {
                        writable(list, span)?.push(v);
                    }
                    Value::None
                }
                _ => return Ok(None),
            },
            _ => return Ok(None),
        }))
    }

    /// `sum` of a generator: an int total checked at each item, as
    /// `builtins::sum` does, so an overflow comes before the body's later
    /// steps. From the first float on, the rest is read and summed as CPython's
    /// compensated float sum (which cannot fail).
    fn sum_gen(
        &mut self,
        g: &Rc<Generator<'m>>,
        start: Option<&Value<'m>>,
        span: Span,
    ) -> Exec<'m, Value<'m>> {
        let mut total = match start {
            Some(Value::Float(f)) => return self.float_rest(g, *f, Vec::new()),
            Some(v) => v.int().unwrap_or(0),
            None => 0,
        };
        while let Some(x) = self.resume(g)? {
            if let Value::Float(_) = x {
                return self.float_rest(g, total as f64, vec![x]);
            }
            let n = x
                .int()
                .ok_or_else(|| rt_err(span, "TypeError: sum() of a non-number".to_string()))?;
            total = total.checked_add(n).ok_or_else(|| overflow(span))?;
        }
        Ok(Value::Int(total))
    }

    /// The rest of a float `sum`: each resumed item goes straight into
    /// the compensated accumulator, so no item is kept. An exception the
    /// body raises wins over the partial total.
    fn float_rest(
        &mut self,
        g: &Rc<Generator<'m>>,
        start: f64,
        first: Vec<Value<'m>>,
    ) -> Exec<'m, Value<'m>> {
        let mut failed = None;
        let rest = std::iter::from_fn(|| match self.resume(g) {
            Ok(item) => item,
            Err(e) => {
                failed = Some(e);
                None
            }
        });
        let total = float_sum(start, first.into_iter().chain(rest));
        match failed {
            Some(e) => Err(e),
            None => Ok(Value::Float(total)),
        }
    }

    /// `any` (`any` true) or `all` of a generator: takes items until one
    /// decides, as CPython's stop at it, so the rest of the body never runs.
    pub(super) fn decide_gen(&mut self, g: &Rc<Generator<'m>>, any: bool) -> Exec<'m, Value<'m>> {
        while let Some(v) = self.resume(g)? {
            if v.truthy() == any {
                return Ok(Value::Bool(any));
            }
        }
        Ok(Value::Bool(!any))
    }
}

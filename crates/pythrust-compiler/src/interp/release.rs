//! Freeing values without recursing. Rust drops a value's parts inside
//! its own drop, one stack frame per level, so a long linked structure
//! would overflow the interpreter's stack. The types that can nest without
//! bound ([`Record`](super::value::Record), [`Exc`](super::value::Exc),
//! [`Closure`](super::value::Closure),
//! [`Generator`](super::gen::Generator)) instead hand what they hold to
//! [`release`], which takes each value apart from a worklist.
//!
//! Lists, tuples and dicts need no `Drop` of their own: their types are
//! finite, so any unbounded chain passes through one of those three.

use std::rc::Rc;

use super::value::{ExcArg, Value};

/// Drops `values` and all they alone hold, in constant stack.
pub(super) fn release(mut todo: Vec<Value<'_>>) {
    while let Some(value) = todo.pop() {
        take_apart(value, &mut todo);
    }
}

/// Drops `value`, first moving what only it holds onto `todo`. What is
/// shared stays: its other holder frees it later.
fn take_apart<'m>(value: Value<'m>, todo: &mut Vec<Value<'m>>) {
    match value {
        Value::Record(r) => {
            if let Some(mut r) = Rc::into_inner(r) {
                todo.extend(std::mem::take(r.fields.get_mut()).into_vec());
            }
        }
        Value::Exc(e) => {
            if let Some(mut e) = Rc::into_inner(e) {
                if let ExcArg::One(v) = std::mem::replace(&mut e.arg, ExcArg::None) {
                    todo.push(v);
                }
            }
        }
        Value::Closure(c) => {
            if let Some(mut c) = Rc::into_inner(c) {
                todo.append(&mut c.captured);
            }
        }
        Value::List(l) => {
            if let Some(l) = Rc::into_inner(l) {
                todo.append(&mut l.into_inner());
            }
        }
        Value::Tuple(mut t) | Value::View(_, mut t) => {
            if let Some(items) = Rc::get_mut(&mut t) {
                todo.extend(items.iter_mut().map(|v| std::mem::replace(v, Value::None)));
            }
        }
        Value::Dict(t) | Value::Set(t) => {
            if let Some(t) = Rc::into_inner(t) {
                todo.extend(t.into_inner().into_values());
            }
        }
        Value::Cell(c) => {
            if let Some(c) = Rc::into_inner(c) {
                todo.extend(c.into_inner());
            }
        }
        Value::Gen(g) => {
            if let Some(mut g) = Rc::into_inner(g) {
                g.hand_over(todo);
            }
        }
        Value::Bound(b) => {
            if let Some(b) = Rc::into_inner(b) {
                todo.push(b.receiver);
            }
        }
        Value::Future(o) => {
            if let Some(o) = Rc::into_inner(o) {
                outcome(o, todo);
            }
        }
        Value::Results(q) => {
            if let Some(q) = Rc::into_inner(q) {
                q.into_inner().into_iter().for_each(|o| outcome(o, todo));
            }
        }
        _ => {}
    }
}

fn outcome<'m>(o: super::value::Outcome<'m>, todo: &mut Vec<Value<'m>>) {
    todo.push(match o {
        Ok(v) => v,
        Err((e, _)) => Value::Exc(e),
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::thread;

    use super::super::table::{Key, Table};
    use super::super::value::{Closure, Exc, Func, Record};
    use super::*;
    use crate::ast::{Block, FuncDef, Ident, Mode, RecordDef, RecordKind};
    use crate::exc::ExcKind;
    use crate::span::Span;

    const Z: Span = Span { start: 0, end: 0 };

    /// Deep enough that one frame per level cannot fit in [`STACK`].
    const DEPTH: usize = 100_000;
    const STACK: usize = 128 << 10;

    fn ident() -> Ident {
        Ident {
            name: "x".to_string(),
            span: Z,
        }
    }

    fn list(v: Value<'_>) -> Value<'_> {
        Value::List(Rc::new(RefCell::new(vec![v])))
    }

    fn dict(v: Value<'_>) -> Value<'_> {
        let mut table = Table::keyed(true);
        table.insert(Key::Int(0), Value::Int(0), v);
        Value::Dict(Table::new_ref(table))
    }

    /// `v` inside every container and every type that can nest.
    fn wrap<'m>(v: Value<'m>, def: &'m RecordDef, func: &Rc<Func<'m>>) -> Value<'m> {
        let record = Value::Record(Rc::new(Record {
            def,
            fields: RefCell::new(vec![list(v)].into_boxed_slice()),
        }));
        let exc = Value::Exc(Rc::new(Exc {
            kind: ExcKind::Value.into(),
            arg: ExcArg::One(Value::Tuple(vec![record].into())),
        }));
        let cell = Value::Cell(Rc::new(RefCell::new(Some(dict(exc)))));
        Value::Closure(Rc::new(Closure {
            func: Rc::clone(func),
            captured: vec![cell],
        }))
    }

    fn on_a_small_stack(test: fn()) {
        let thread = thread::Builder::new()
            .stack_size(STACK)
            .spawn(test)
            .expect("spawn");
        thread.join().expect("the test thread");
    }

    #[test]
    fn a_deep_chain_is_freed_on_a_small_stack_and_what_is_shared_stays() {
        on_a_small_stack(|| {
            let record = RecordDef {
                name: ident(),
                fields: Vec::new(),
                methods: Vec::new(),
                statics: Vec::new(),
                props: Vec::new(),
                kind: RecordKind::Plain,
                span: Z,
            };
            let def = FuncDef {
                mode: Mode::Loose,
                name: ident(),
                params: Vec::new(),
                returns: None,
                raises: Vec::new(),
                body: Block::default(),
                span: Z,
            };
            let func = Rc::new(Func {
                def: &def,
                defaults: Vec::new(),
                locals: HashSet::new(),
                generator: false,
            });
            let shared: Rc<str> = "kept".into();
            let tail = Rc::new(RefCell::new(vec![Value::Str(Rc::clone(&shared))]));
            let mut chain = Value::List(Rc::clone(&tail));
            for _ in 0..DEPTH {
                chain = wrap(chain, &record, &func);
            }
            drop(chain);
            // The chain's own reference is gone; ours still holds the list.
            assert_eq!((Rc::strong_count(&tail), Rc::strong_count(&shared)), (1, 2));
        });
    }
}

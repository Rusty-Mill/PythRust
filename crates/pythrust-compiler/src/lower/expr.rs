//! Expressions: each lowers to an operand, emitting what it needs first.

use crate::ast::{
    self, pinned_name, unqualified, Arg, BinOp, Expr, ExprKind, FuncDef, LogicalOp, StubDef,
    UnaryOp,
};
use crate::diag::{Diagnostic, Result};
use crate::infer::Type;
use crate::ir::{
    CmpOp, FloatOp, FuncId, Inst, IntOp, LocalId, Operand, PyOp, Rvalue, Term, Ty, View,
};
use crate::span::Span;
use crate::stdlib::StdFn;

use super::stmt::Looped;
use super::vars::runtime;
use super::{internal, unsupported, FnBuilder};

impl<'a> FnBuilder<'_, 'a> {
    /// The value of `e`, taken out of its `dyn` box where a written type
    /// converts it (D281).
    pub(super) fn expr(&mut self, e: &Expr) -> Result<Operand> {
        let value = self.expr_node(e)?;
        match self.cx.types.dyn_check(e.span) {
            Some(want) if self.ty(value) == Ty::Dyn => {
                let want = self.concrete(want, e.span)?;
                Ok(self.unboxed(value, want, e.span))
            }
            _ => Ok(value),
        }
    }

    fn expr_node(&mut self, e: &Expr) -> Result<Operand> {
        match &e.kind {
            ExprKind::Int(n) => Ok(Operand::Int(*n)),
            ExprKind::Bool(b) => Ok(Operand::Bool(*b)),
            ExprKind::None => Ok(Operand::None),
            ExprKind::Name(name) => match self.exec_local(name) {
                Some(exec) => Ok(exec),
                None => self.read(name, e.span),
            },
            ExprKind::Unary { op, operand } => self.unary(*op, operand, e.span),
            ExprKind::Binary { op, left, right } => self.binary(*op, left, right, e.span),
            ExprKind::Logical { op, left, right } => self.logical(*op, left, right, e.span),
            ExprKind::Compare { left, rest } => self.compare(left, rest, e.span),
            ExprKind::IfExp { test, body, orelse } => self.if_exp(test, body, orelse, e.span),
            ExprKind::Call { func, args } => self.call(func, args, e.span),
            ExprKind::Float(f) => Ok(Operand::Float(*f)),
            ExprKind::Str(text) => Ok(self.temp(Ty::Str, Rvalue::StrLit(text.clone()), e.span)),
            ExprKind::Tuple(items) | ExprKind::List(items) => self.display(items, e.span),
            ExprKind::Dict(items) => self.dict_display(items, e.span),
            ExprKind::Set(items) => self.set_display(items, e.span),
            ExprKind::Subscript { value, index } => self.subscript(value, index, e.span),
            ExprKind::Slice {
                value,
                start,
                stop,
                step,
            } => self.slice_read(
                value,
                [start.as_deref(), stop.as_deref(), step.as_deref()],
                e.span,
            ),
            ExprKind::Attr { value, attr } if self.cx.types.at(value.span) == Some(&Type::Dyn) => {
                self.python(PyOp::Attr(attr.name.clone()), Some(value), &[], e.span)
            }
            ExprKind::Attr { value, attr } => self.record_field(value, &attr.name, e.span),
            ExprKind::Comp { gather, clauses } => self.comp(gather, clauses, e.span),
        }
    }

    fn unary(&mut self, op: UnaryOp, operand: &Expr, span: Span) -> Result<Operand> {
        let v = self.expr(operand)?;
        match (op, self.ty(v)) {
            (UnaryOp::Not, _) => {
                let t = self.truthy(v, span);
                Ok(self.temp(
                    Ty::Bool,
                    Rvalue::Cmp(CmpOp::Eq, t, Operand::Bool(false)),
                    span,
                ))
            }
            (UnaryOp::Neg | UnaryOp::Pos, Ty::Bool) => {
                let v = self.as_int(v, span);
                self.unary_number(op, v, span)
            }
            (_, Ty::Int | Ty::Float) => self.unary_number(op, v, span),
            _ => Err(unsupported(span, "unary `-` or `+` on a non-number")),
        }
    }

    /// `-v` or `+v` of an int or float `v`.
    fn unary_number(&mut self, op: UnaryOp, v: Operand, span: Span) -> Result<Operand> {
        match (op, v) {
            // A negative literal stays a literal, so `x / -2.0` is known
            // not to divide by zero. `i64::MIN` is no literal to negate.
            (UnaryOp::Neg, Operand::Float(f)) => Ok(Operand::Float(-f)),
            (UnaryOp::Neg, Operand::Int(n)) if n != i64::MIN => Ok(Operand::Int(-n)),
            (UnaryOp::Neg, _) => Ok(self.temp(self.ty(v), Rvalue::Neg(v), span)),
            _ => Ok(v),
        }
    }

    fn binary(&mut self, op: BinOp, left: &Expr, right: &Expr, span: Span) -> Result<Operand> {
        if op == BinOp::Add {
            if let Some(joined) = self.str_chain(left, right, span)? {
                return Ok(joined);
            }
        }
        let l = self.expr(left)?;
        let r = self.expr(right)?;
        self.arith(op, l, r, span)
    }

    /// `l op r`; shared with augmented assignment. Python's numeric
    /// tower: a bool computes as an int, and `/`, or an int meeting a
    /// float, computes in floats.
    pub(super) fn arith(
        &mut self,
        op: BinOp,
        l: Operand,
        r: Operand,
        span: Span,
    ) -> Result<Operand> {
        let (l, r) = (self.as_int(l, span), self.as_int(r, span));
        if let Some(v) = self.seq_arith(op, l, r, span)? {
            return Ok(v);
        }
        let (ty, value) = match (op, self.ty(l), self.ty(r)) {
            (BinOp::Add, Ty::Str, Ty::Str) => (Ty::Str, Rvalue::Concat(l, r)),
            (BinOp::Mul, Ty::Str, Ty::Int) => (Ty::Str, Rvalue::Repeat(l, r)),
            (BinOp::Mul, Ty::Int, Ty::Str) => (Ty::Str, Rvalue::Repeat(r, l)),
            (BinOp::Pow, Ty::Int, Ty::Int) => (Ty::Int, Rvalue::IntPow(l, r)),
            (BinOp::Div, Ty::Int, Ty::Int) => self.float_arith(FloatOp::IntDiv, l, r, span),
            (_, Ty::Int, Ty::Int) => (Ty::Int, Rvalue::Int(int_op(op, span)?, l, r)),
            (_, Ty::Int | Ty::Float, Ty::Int | Ty::Float) => {
                self.float_arith(float_op(op), l, r, span)
            }
            _ => return Err(unsupported(span, "arithmetic on a non-number")),
        };
        let may_raise = divides(&value);
        let v = self.temp(ty, value, span);
        if may_raise {
            self.check_raised(span)?;
        }
        Ok(v)
    }

    /// `l + r` and `l * n` (or `n * l`) on lists, into a new list, and
    /// `l + r` on tuples; `None` for anything else.
    fn seq_arith(
        &mut self,
        op: BinOp,
        l: Operand,
        r: Operand,
        span: Span,
    ) -> Result<Option<Operand>> {
        let (base, other) = match (op, self.ty(l), self.ty(r)) {
            (BinOp::Add, Ty::List(a), Ty::List(b)) if a == b => (l, r),
            (BinOp::Mul, Ty::List(_), Ty::Int) => (l, r),
            (BinOp::Mul, Ty::Int, Ty::List(_)) => (r, l),
            (BinOp::Add, Ty::Tuple(_), Ty::Tuple(_)) => {
                return self.join_tuples(l, r, span).map(Some)
            }
            _ => return Ok(None),
        };
        let out = self.temp(self.ty(base), Rvalue::CopyList(base), span);
        self.in_place(op, out, other, span)?;
        Ok(Some(out))
    }

    /// `list += other` or `list *= n`, changing the list in place.
    pub(super) fn in_place(
        &mut self,
        op: BinOp,
        list: Operand,
        r: Operand,
        span: Span,
    ) -> Result<()> {
        let inst = match op {
            BinOp::Add => Inst::Extend {
                list,
                other: r,
                span,
            },
            BinOp::Mul => Inst::Scale {
                list,
                count: self.as_int(r, span),
                span,
            },
            _ => {
                return Err(internal(
                    span,
                    "an in-place list operation other than + or *",
                ))
            }
        };
        self.emit(inst);
        Ok(())
    }

    /// `l + r` on tuples: a new tuple of `l`'s fields, then `r`'s.
    fn join_tuples(&mut self, l: Operand, r: Operand, span: Span) -> Result<Operand> {
        let (lt, rt) = (self.ty(l), self.ty(r));
        let fields = |this: &Self, t: Ty| this.cx.seqs.fields(t).map(<[Ty]>::to_vec);
        let (Some(lf), Some(rf)) = (fields(self, lt), fields(self, rt)) else {
            return Err(internal(span, "a tuple of no fields"));
        };
        let mut items = Vec::new();
        for (t, fs) in [(l, &lf), (r, &rf)] {
            for (k, f) in fs.iter().enumerate() {
                items.push(self.temp(*f, Rvalue::Field(t, k), span));
            }
        }
        let ty = self.cx.seqs.tuple([lf, rf].concat());
        Ok(self.temp(ty, Rvalue::NewSeq(items), span))
    }

    /// `l op r` in floats, each side an int or a float.
    fn float_arith(&mut self, op: FloatOp, l: Operand, r: Operand, span: Span) -> (Ty, Rvalue) {
        let (a, b) = (self.as_float(l, span), self.as_float(r, span));
        (Ty::Float, Rvalue::Float(op, a, b))
    }

    /// `v` as an int if it is a bool (0 or 1), else as it is.
    pub(super) fn as_int(&mut self, v: Operand, span: Span) -> Operand {
        match (v, self.ty(v)) {
            (Operand::Bool(b), _) => Operand::Int(i64::from(b)),
            (_, Ty::Bool) => self.temp(Ty::Int, Rvalue::BoolToInt(v), span),
            _ => v,
        }
    }

    /// `v`, an int, bool or float, as a float.
    pub(super) fn as_float(&mut self, v: Operand, span: Span) -> Operand {
        match (v, self.ty(v)) {
            (_, Ty::Float) => v,
            (Operand::Int(n), _) => Operand::Float(n as f64),
            _ => self.temp(Ty::Float, Rvalue::ToFloat(v), span),
        }
    }

    /// `and` / `or`: the result is one of the operands, adapted to the
    /// result's type (`x or 7` on an `int | None` wraps the 7).
    fn logical(&mut self, op: LogicalOp, left: &Expr, right: &Expr, span: Span) -> Result<Operand> {
        // Until its type settles, the left operand, which always lowers
        // first, decides it.
        let open = self.settled_ty_at(span)?;
        let l = self.expr(left)?;
        let ty = match open {
            Some(ty) => ty,
            None => self.decide_open(span, l)?,
        };
        let dest = self.pooled(ty);
        let test = self.truthy(l, span);
        let (short, rhs, end) = (self.new_block(), self.new_block(), self.new_block());
        let (then, orelse) = match op {
            LogicalOp::And => (rhs, short),
            LogicalOp::Or => (short, rhs),
        };
        self.terminate(Term::Branch {
            cond: test,
            then,
            orelse,
        });
        self.switch_to(short);
        let l = self.fit(l, ty, span);
        if self.ty(l) != ty {
            return Err(unsupported(
                span,
                "`and` / `or` on operands of different types",
            ));
        }
        self.move_into(dest, l, span);
        self.terminate(Term::Goto(end));
        self.switch_to(rhs);
        let Some(r) = self.on_branch(right, true)? else {
            self.switch_to(end);
            return Ok(Operand::Local(dest));
        };
        let r = self.fit(r, ty, span);
        if self.ty(r) != ty {
            return Err(unsupported(
                span,
                "`and` / `or` on operands of different types",
            ));
        }
        self.move_into(dest, r, span);
        self.terminate(Term::Goto(end));
        self.switch_to(end);
        Ok(Operand::Local(dest))
    }

    /// `e`'s value; `None` when `e` calls an instance that never returns
    /// and `branch` (it is evaluated on one branch only): its block then
    /// ends, unreachable, and the other branches carry on. Stuck there,
    /// the statement may still return another way.
    fn on_branch(&mut self, e: &Expr, branch: bool) -> Result<Option<Operand>> {
        let lowered = match branch {
            true => self.testing(|b| b.expr(e)),
            false => self.expr(e),
        };
        match lowered {
            Err(_) if self.diverged && branch => {
                self.diverged = false;
                self.terminate(Term::Unreachable);
                Ok(None)
            }
            // The other branches may still complete the statement.
            Err(e) if self.stuck && branch => {
                self.may_return = true;
                Err(e)
            }
            r => r.map(Some),
        }
    }

    /// Lowers what runs on one side of a branch inside an expression (a
    /// conditional's arm, `and`'s or `or`'s right operand, a chained
    /// comparison's later links) with no name taken as bound for the
    /// statement's sake (D355): it tests a name's flag as it did before
    /// statements kept their names bound. An operand free of tests is
    /// one the backend runs without its branch, and which of them it
    /// does that for is not that rule's to widen.
    fn testing<R>(&mut self, lower: impl FnOnce(&mut Self) -> R) -> R {
        let bound = std::mem::take(&mut self.stmt_bound);
        let lowered = lower(self);
        self.stmt_bound = bound;
        lowered
    }

    /// `a < b < c`: each operand evaluated once, stopping at the first
    /// false comparison.
    fn compare(&mut self, left: &Expr, rest: &[(ast::CmpOp, Expr)], span: Span) -> Result<Operand> {
        let dest = self.new_local(Ty::Bool);
        let end = self.new_block();
        let mut l = self.expr(left)?;
        for (i, (op, right)) in rest.iter().enumerate() {
            // Past the first link, a path that never returns ends only
            // its own branch.
            // `x in d.keys()` looks `x` up in `d`, building no view.
            let right = match (op, self.dict_view(right)) {
                (ast::CmpOp::In | ast::CmpOp::NotIn, Some((d, View::Keys))) => d,
                _ => right,
            };
            let Some(r) = self.on_branch(right, i > 0)? else {
                break;
            };
            if let ast::CmpOp::In | ast::CmpOp::NotIn = op {
                self.reads_results(right)?;
            }
            // Only membership takes results; `None is rs` is identity.
            let c = match (self.ty(r), op) {
                (Ty::Results, ast::CmpOp::In | ast::CmpOp::NotIn) => {
                    let found = self.results_contain(l, r, right.span, span)?;
                    self.negate_if(*op, found, span)
                }
                _ => self.cmp(*op, l, r, span)?,
            };
            self.assign(dest, Rvalue::Use(c), span);
            if i + 1 == rest.len() {
                break;
            }
            let next = self.new_block();
            self.terminate(Term::Branch {
                cond: c,
                then: next,
                orelse: end,
            });
            self.switch_to(next);
            l = r;
        }
        self.terminate(Term::Goto(end));
        self.switch_to(end);
        Ok(Operand::Local(dest))
    }

    /// One comparison. `is` only meets `None` (inference ensures it).
    fn cmp(&mut self, op: ast::CmpOp, l: Operand, r: Operand, span: Span) -> Result<Operand> {
        let op = match op {
            ast::CmpOp::Is => return Ok(self.is(l, r, false, span)),
            ast::CmpOp::IsNot => return Ok(self.is(l, r, true, span)),
            ast::CmpOp::In | ast::CmpOp::NotIn => return self.contains(op, l, r, span),
            ast::CmpOp::Eq => CmpOp::Eq,
            ast::CmpOp::NotEq => CmpOp::Ne,
            ast::CmpOp::Lt => CmpOp::Lt,
            ast::CmpOp::LtEq => CmpOp::Le,
            ast::CmpOp::Gt => CmpOp::Gt,
            ast::CmpOp::GtEq => CmpOp::Ge,
        };
        if matches!(self.ty(l), Ty::Opt(_)) || matches!(self.ty(r), Ty::Opt(_)) {
            return self.opt_eq(op, l, r, span);
        }
        self.cmp_values(op, l, r, span)
    }

    /// `l op r` on values that are not optional.
    pub(super) fn cmp_values(
        &mut self,
        op: CmpOp,
        l: Operand,
        r: Operand,
        span: Span,
    ) -> Result<Operand> {
        let (lt, rt) = (self.ty(l), self.ty(r));
        if (lt == Ty::Bool) != (rt == Ty::Bool) {
            // A bool meets a number as the int it is.
            let (l, r) = (self.as_int(l, span), self.as_int(r, span));
            return self.cmp_values(op, l, r, span);
        }
        match (lt, rt) {
            (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => {
                let (a, b) = (self.as_float(l, span), self.as_float(r, span));
                Ok(self.temp(Ty::Bool, Rvalue::Cmp(op, a, b), span))
            }
            (Ty::None, Ty::None) => Ok(Operand::Bool(matches!(
                op,
                CmpOp::Eq | CmpOp::Le | CmpOp::Ge
            ))),
            (Ty::Tuple(_), Ty::Tuple(_)) if lt != rt => self.tuple_cmp(op, l, r, span),
            _ if lt != rt => Err(unsupported(span, "comparing values of different types")),
            _ => Ok(self.temp(Ty::Bool, Rvalue::Cmp(op, l, r), span)),
        }
    }

    /// `l in r` and `l not in r`: a substring of a string, or an element
    /// of a list or range.
    pub(super) fn contains(
        &mut self,
        op: ast::CmpOp,
        l: Operand,
        r: Operand,
        span: Span,
    ) -> Result<Operand> {
        let needle = match (self.ty(l), self.ty(r)) {
            (Ty::Str, Ty::Str) => l,
            // A bool meets a number element as the int it is.
            (Ty::Bool, ty @ Ty::List(_))
                if matches!(self.slot_ty(ty, 0, span)?, Ty::Int | Ty::Float) =>
            {
                let l = self.as_int(l, span);
                return self.contains(op, l, r, span);
            }
            // An int meets a float element as a float, as `==` does.
            (Ty::Int, ty @ Ty::List(_)) if self.slot_ty(ty, 0, span)? == Ty::Float => {
                self.as_float(l, span)
            }
            (_, ty @ Ty::List(_)) => {
                let elem = self.slot_ty(ty, 0, span)?;
                let needle = self.fit(l, elem, span);
                if self.ty(needle) != elem {
                    let found = self.scan(l, r, span)?;
                    return Ok(self.negate_if(op, found, span));
                }
                needle
            }
            (Ty::Int | Ty::Bool | Ty::Float, Ty::Range) => l,
            (_, Ty::Dict(_) | Ty::Set(_) | Ty::View(_)) => {
                let found = self.table_contains(l, r, span)?;
                return Ok(self.negate_if(op, found, span));
            }
            _ => {
                return Err(unsupported(
                    span,
                    "`in` on anything but strings, lists and ranges",
                ))
            }
        };
        let found = Rvalue::Contains { hay: r, needle };
        let found = self.temp(Ty::Bool, found, span);
        Ok(self.negate_if(op, found, span))
    }

    /// `found` for `in`, its negation for `not in`.
    pub(super) fn negate_if(&mut self, op: ast::CmpOp, found: Operand, span: Span) -> Operand {
        if op == ast::CmpOp::In {
            return found;
        }
        let not = Rvalue::Cmp(CmpOp::Eq, found, Operand::Bool(false));
        self.temp(Ty::Bool, not, span)
    }

    /// `needle in list` for a needle of another type than the elements
    /// (`1 in [True]`, `True in [1.0, None]`): a loop comparing each
    /// element with `==`, so the needle meets each as `==` would.
    fn scan(&mut self, needle: Operand, list: Operand, span: Span) -> Result<Operand> {
        let item = self.slot_ty(self.ty(list), 0, span)?;
        let (found, counter) = (self.pooled(Ty::Bool), self.new_local(Ty::Int));
        self.assign(found, Rvalue::Use(Operand::Bool(false)), span);
        self.assign(counter, Rvalue::Use(Operand::Int(0)), span);
        let cur = Operand::Local(counter);
        let (head, body, next, end) = (
            self.new_block(),
            self.new_block(),
            self.new_block(),
            self.new_block(),
        );
        self.terminate(Term::Goto(head));
        self.switch_to(head);
        let n = self.temp(Ty::Int, Rvalue::Len(list), span);
        let going = self.temp(Ty::Bool, Rvalue::Cmp(CmpOp::Lt, cur, n), span);
        self.terminate(Term::Branch {
            cond: going,
            then: body,
            orelse: end,
        });
        self.switch_to(body);
        self.pooled_stmt(|b| {
            let x = b.temp(item, Rvalue::Index(list, cur), span);
            let eq = b.equal(needle, x, span)?;
            b.assign(found, Rvalue::Use(eq), span);
            Ok(())
        })?;
        self.terminate(Term::Branch {
            cond: Operand::Local(found),
            then: end,
            orelse: next,
        });
        self.switch_to(next);
        self.assign(counter, Rvalue::Int(IntOp::Add, cur, Operand::Int(1)), span);
        self.terminate(Term::Goto(head));
        self.switch_to(end);
        Ok(Operand::Local(found))
    }

    /// `l == r`, either side optional or not.
    pub(super) fn equal(&mut self, l: Operand, r: Operand, span: Span) -> Result<Operand> {
        if matches!(self.ty(l), Ty::Opt(_)) || matches!(self.ty(r), Ty::Opt(_)) {
            return self.opt_eq(CmpOp::Eq, l, r, span);
        }
        self.cmp_values(CmpOp::Eq, l, r, span)
    }

    fn if_exp(&mut self, test: &Expr, body: &Expr, orelse: &Expr, span: Span) -> Result<Operand> {
        // Until its type settles, a branch decides it; see `if_branch`.
        let settled = self.settled_ty_at(span)?;
        let mut dest = settled.map(|ty| (self.pooled(ty), ty));
        let (then, other, end) = (self.new_block(), self.new_block(), self.new_block());
        let t = self.expr(test)?;
        let cond = self.truthy(t, span);
        self.terminate(Term::Branch {
            cond,
            then,
            orelse: other,
        });
        let (mut stuck, mut stuck_both, mut diverged) = (None, false, 0);
        let mut arms = [(then, body), (other, orelse)].into_iter();
        self.testing(|b| {
            arms.try_for_each(|(block, e)| {
                b.switch_to(block);
                match b.if_branch(e, &mut dest, span) {
                    Err(err) if b.stuck => {
                        stuck_both = stuck.is_some();
                        (b.stuck, stuck) = (false, Some(err));
                    }
                    Err(_) if b.diverged => {
                        (b.diverged, diverged) = (false, diverged + 1);
                        b.terminate(Term::Unreachable);
                    }
                    r => r?,
                }
                b.terminate(Term::Goto(end));
                Ok(())
            })
        })?;
        if let Some(err) = stuck {
            // The other branch may still complete the statement.
            self.may_return |= !stuck_both && diverged == 0;
            self.stuck = true;
            return Err(err);
        }
        if diverged == 2 {
            return Err(self.diverge(span));
        }
        let (dest, _) = dest.ok_or_else(|| super::internal(span, "an untyped conditional"))?;
        self.switch_to(end);
        Ok(Operand::Local(dest))
    }

    /// One branch of a conditional expression, moved into `dest`. With
    /// `dest` open (its type depends on a result still undecided), the
    /// first branch that lowers decides it, and binds the variables of
    /// its type: a branch stuck on a recursive call skips the statement,
    /// but the other may still decide the function's result type.
    fn if_branch(&mut self, e: &Expr, dest: &mut Option<(LocalId, Ty)>, span: Span) -> Result<()> {
        let v = self.expr(e)?;
        let (local, ty) = match *dest {
            Some(d) => d,
            None => {
                let ty = self.decide_open(span, v)?;
                *dest.insert((self.pooled(ty), ty))
            }
        };
        let v = self.fit(v, ty, span);
        if self.ty(v) != ty {
            return Err(unsupported(
                span,
                "a conditional expression whose branches differ in type",
            ));
        }
        self.move_into(local, v, span);
        Ok(())
    }

    /// The type of the open node at `span`, decided by `v`, one of the
    /// values it may take, in the node's shape; binds the node's variables.
    fn decide_open(&mut self, span: Span, v: Operand) -> Result<Ty> {
        let node = self.node_type(span)?;
        let have = self.ty(v);
        let ty = self.shape(node, have, span)?;
        super::bind(node, ty, &self.cx.seqs, &mut self.subst);
        Ok(ty)
    }

    /// Python truthiness as a `Bool` operand.
    pub(super) fn truthy(&mut self, v: Operand, span: Span) -> Operand {
        match self.ty(v) {
            Ty::Bool => v,
            Ty::Int => self.temp(Ty::Bool, Rvalue::Cmp(CmpOp::Ne, v, Operand::Int(0)), span),
            Ty::Float => {
                let zero = Operand::Float(0.0);
                self.temp(Ty::Bool, Rvalue::Cmp(CmpOp::Ne, v, zero), span)
            }
            Ty::None => Operand::Bool(false),
            Ty::Fn(_) => Operand::Bool(true),
            // A record or object defines no `__len__` or `__bool__`
            // (D132, D147).
            Ty::Exc
            | Ty::File(_)
            | Ty::Pattern
            | Ty::Match
            | Ty::Exec
            | Ty::Future
            | Ty::Results
            | Ty::Record(_)
            | Ty::Obj(_)
            | Ty::Dyn => Operand::Bool(true),
            Ty::Bytes
            | Ty::Str
            | Ty::List(_)
            | Ty::Held(_)
            | Ty::Tuple(_)
            | Ty::Range
            | Ty::Dict(_)
            | Ty::Set(_)
            | Ty::View(_) => {
                let n = self.temp(Ty::Int, Rvalue::Len(v), span);
                self.temp(Ty::Bool, Rvalue::Cmp(CmpOp::Ne, n, Operand::Int(0)), span)
            }
            Ty::Opt(_) => self.opt_truthy(v, span),
        }
    }

    fn call(&mut self, func: &Expr, args: &[Arg], span: Span) -> Result<Operand> {
        let name = match &func.kind {
            ExprKind::Name(name) if name == crate::ast::CLOSURE => {
                return self.closure_value(args, span);
            }
            ExprKind::Name(name) if name == crate::ast::CELL => {
                return self.cell_arg(args, span);
            }
            ExprKind::Name(name) if name == crate::ast::PY_IMPORT => {
                return self.python(PyOp::Import, None, args, span);
            }
            ExprKind::Name(name) => name,
            ExprKind::Attr { value, attr } if self.cx.types.at(value.span) == Some(&Type::Dyn) => {
                let method = PyOp::Method(attr.name.clone());
                return self.python(method, Some(value), args, span);
            }
            ExprKind::Attr { value, attr } => {
                if matches!(self.cx.types.at(func.span), Some(Type::Func(..))) {
                    return self.call_value(func, args, span);
                }
                if let Some(op) = self.task_call(value, &attr.name, args, span)? {
                    return Ok(op);
                }
                if let Some(op) = self.record_method(value, &attr.name, args, span)? {
                    return Ok(op);
                }
                return self.method(value, &attr.name, args, span);
            }
            _ => return self.call_value(func, args, span),
        };
        if self.names.contains_key(name.as_str()) || self.scope.contains(name.as_str()) {
            return self.call_value(func, args, span);
        }
        if self.cx.python.contains(name.as_str()) {
            if let Some(stub) = self.cx.stubs.get(name.as_str()).copied() {
                let site = self.cx.pinned.get(&func.span.start).copied();
                return self.stubbed(stub, args, site, span);
            }
        }
        if self.cx.seqs.declared(name).is_some() {
            return self.construct(name, args, span);
        }
        let mut name = name.as_str();
        let mut def = self.cx.defs.get(name).copied();
        // Before a shadowing `def` runs, the name still finds the builtin
        // of its own name (`print` for a module's `a.print`).
        let pending = def.is_some() && self.defined.as_ref().is_some_and(|d| !d.contains(name));
        let builtin = unqualified(name);
        if pending && crate::interp::is_builtin(builtin) {
            // Inference typed the call by the later `def`; the builtin's
            // result must agree, or the program is outside the subset.
            if builtin != "print" || self.ty_at(span)? != Ty::None {
                let what = format!("calling builtin `{builtin}` before a `def` that shadows it");
                return Err(unsupported(span, &what));
            }
            def = None;
            name = builtin;
        }
        if def.is_some() && !self.callable(name, func.span)? {
            // Python looks the callee up before evaluating arguments.
            let ty = self.ty_at(span)?;
            return Ok(Operand::Local(self.new_local(ty)));
        }
        if def.is_none() {
            if let Some(op) = self.zip_builtin(name, args, span)? {
                return Ok(op);
            }
            if let Some(op) = self.reduce_gen(name, args, span)? {
                return Ok(op);
            }
        }
        // Python evaluates arguments as written, then binds them.
        let mut ops = Vec::new();
        for a in args {
            ops.push(self.expr(&a.value)?);
        }
        let Some(def) = def else {
            if crate::infer::reads_results(name) {
                args.iter().try_for_each(|a| self.reads_results(&a.value))?;
                return self.results_builtin(name, args, ops, span);
            }
            return self.builtin(name, args, ops, span);
        };
        let slots = bind_params(def, args, ops)?;
        let node = self.node_type(span)?;
        self.call_def(def, slots, node, span)
    }

    /// Top-level `def` used as a value (D197): the address of its
    /// instance for the parameter and result types the node carries.
    pub(super) fn func_ref(&mut self, def: &'a FuncDef, span: Span) -> Result<Operand> {
        let name = def.name.name.as_str();
        if !self.callable(name, span)? {
            let ty = self.ty_at(span)?;
            return Ok(Operand::Local(self.new_local(ty)));
        }
        let ty = self.ty_at(span)?;
        let Some((params, ret)) = self.cx.seqs.signature(ty) else {
            return Err(unsupported(span, "a function value of unknown type"));
        };
        let (params, ret) = (params.to_vec(), ret);
        let id = self.cx.instance(def, params, ret, span)?;
        Ok(self.temp(ty, Rvalue::MakeClosure(id, Vec::new()), span))
    }

    /// `<cell>(x)`: the box variable `x` lives in, passed on as it is.
    fn cell_arg(&mut self, args: &[Arg], span: Span) -> Result<Operand> {
        let ExprKind::Name(name) = args
            .first()
            .map(|a| &a.value.kind)
            .ok_or_else(|| internal(span, "a cell of nothing"))?
        else {
            return Err(internal(span, "a cell of something but a name"));
        };
        self.cell_of(name, span).map(Operand::Local)
    }

    /// `<closure>(def, captures...)` (D205): a function value holding the
    /// captures, which it takes a reference to (step 6-3c, D207). A
    /// capture that is a cell waits for PR 2 (D223).
    fn closure_value(&mut self, args: &[Arg], span: Span) -> Result<Operand> {
        let Some((head, caps)) = args.split_first() else {
            return Err(internal(span, "a closure without a function"));
        };
        let ExprKind::Name(hidden) = &head.value.kind else {
            return Err(internal(span, "a closure of something but a def"));
        };
        let def = self.cx.defs.get(hidden.as_str()).copied();
        let Some(def) = def else {
            return Err(internal(span, "a closure of an unknown def"));
        };
        let ty = self.ty_at(span)?;
        if !self.callable(hidden, head.value.span)? {
            return Ok(Operand::Local(self.new_local(ty)));
        }
        let mut captured = Vec::new();
        for a in caps {
            captured.push(self.expr(&a.value)?);
        }
        let Some((params, ret)) = self.cx.seqs.signature(ty) else {
            return Err(unsupported(span, "a function value of unknown type"));
        };
        let mut all: Vec<Ty> = captured.iter().map(|op| self.ty(*op)).collect();
        all.extend_from_slice(params);
        let id = self.cx.instance(def, all, ret, span)?;
        Ok(self.temp(ty, Rvalue::MakeClosure(id, captured), span))
    }

    /// A call of the function value `func` (D197): its arguments are
    /// taken by the callee, and it may raise anything (D191).
    fn call_value(&mut self, func: &Expr, args: &[Arg], span: Span) -> Result<Operand> {
        let callee = self.expr(func)?;
        let Some((_, ret)) = self.cx.seqs.signature(self.ty(callee)) else {
            return Err(unsupported(span, "calling a value that is not a function"));
        };
        let mut ops = Vec::new();
        for a in args {
            ops.push(self.expr(&a.value)?);
        }
        let owned: Vec<Operand> = ops.into_iter().map(|op| self.own(op, span)).collect();
        let result = self.temp(ret, Rvalue::CallValue(callee, owned.clone()), span);
        for op in owned {
            if let (Operand::Local(l), true) = (op, self.ty(op).is_rc()) {
                self.emit(Inst::Forget(l));
            }
        }
        self.check_raised(span)?;
        Ok(result)
    }

    /// `list`, `sorted` or `set`: in `build`, `map`'s results are taken
    /// into a new list first, which is `list`'s result itself and which
    /// `sorted` sorts in place.
    fn results_builtin(
        &mut self,
        name: &str,
        args: &[Arg],
        mut ops: Vec<Operand>,
        span: Span,
    ) -> Result<Operand> {
        let Some(k) = ops.iter().position(|op| self.ty(*op) == Ty::Results) else {
            return self.builtin(name, args, ops, span);
        };
        let at = args.get(k).map_or(span, |a| a.value.span);
        if let "any" | "all" = name {
            return self.truth(name == "any", ops[k], at);
        }
        ops[k] = self.drain_results(ops[k], at)?;
        match name {
            "list" => Ok(ops[k]),
            "sorted" => {
                let (_, reverse) = self.sort_args(args, &ops, span)?;
                self.emit(Inst::Sort {
                    list: ops[k],
                    keys: None,
                    reverse,
                    span,
                });
                Ok(ops[k])
            }
            _ => self.builtin(name, args, ops, span),
        }
    }

    /// A call of `def` with `slots`, its arguments in parameter order
    /// (`None` where the default applies), whose result has type `node`.
    pub(super) fn call_def(
        &mut self,
        def: &'a FuncDef,
        slots: Vec<Option<Operand>>,
        node: &'a Type,
        span: Span,
    ) -> Result<Operand> {
        let (result, id) = self.emit_call(def, slots, node, span)?;
        if self.may_raise(&def.name.name) {
            self.check_raised(span)?;
        }
        if self.cx.diverges.contains(&id) {
            // Its result, of a settled type, is never there to use.
            return Err(self.diverge(span));
        }
        Ok(result)
    }

    /// As [`FnBuilder::call_def`], but what it raises, or whether it
    /// returns at all, is left to the caller: the result, and the
    /// instance called.
    pub(super) fn emit_call(
        &mut self,
        def: &'a FuncDef,
        slots: Vec<Option<Operand>>,
        node: &'a Type,
        span: Span,
    ) -> Result<(Operand, FuncId)> {
        let (ops, id, ret) = self.call_operands(def, slots, node, span)?;
        // The callee takes its arguments' references.
        let owned: Vec<Operand> = ops.into_iter().map(|op| self.own(op, span)).collect();
        let result = self.temp(ret, Rvalue::Call(id, owned.clone()), span);
        for op in owned {
            if let (Operand::Local(l), true) = (op, self.ty(op).is_rc()) {
                self.emit(Inst::Forget(l));
            }
        }
        Ok((result, id))
    }

    /// The arguments of a call of `def` with `slots`, defaults filled in
    /// and fitted to its parameters, the instance it calls and that
    /// instance's result type, `node` once settled.
    pub(super) fn call_operands(
        &mut self,
        def: &'a FuncDef,
        slots: Vec<Option<Operand>>,
        node: &'a Type,
        span: Span,
    ) -> Result<(Vec<Operand>, FuncId, Ty)> {
        let name = def.name.name.as_str();
        let mut bound = Vec::new();
        for (k, op) in slots.into_iter().enumerate() {
            bound.push(match op {
                Some(op) => op,
                None => self.default_arg(def, k, span)?,
            });
        }
        let sig = self
            .cx
            .types
            .func(name)
            .ok_or_else(|| super::internal(span, &format!("`{name}` has no signature")))?;
        let params: Vec<Type> = sig.params.iter().map(|p| p.ty.clone()).collect();
        let cells = self.cx.cells.captured.get(name).cloned();
        let mut ops = Vec::new();
        for (k, (op, param)) in bound.into_iter().zip(&params).enumerate() {
            // A cell is passed as the box it is.
            if cells.as_ref().is_some_and(|c| c.contains(&k)) {
                ops.push(op);
                continue;
            }
            ops.push(self.fit_param(op, param, span)?);
        }
        let tys: Vec<Ty> = ops.iter().map(|op| self.ty(*op)).collect();
        // In generic code a call's node type may hold variables only the
        // callee's body decides; its instance then does, and binds them
        // here for the nodes that share them.
        let (id, ret) = match super::is_closed(node, &self.subst) {
            true => {
                let ret = self.concrete(node, span)?;
                (self.cx.instance(def, tys, ret, span)?, ret)
            }
            false => self.open_call(def, tys, node, span)?,
        };
        Ok((ops, id, ret))
    }

    /// Abandons the expression being lowered: the path never gets past
    /// `span`. The statement or branch it ends catches the error.
    pub(super) fn diverge(&mut self, span: Span) -> Diagnostic {
        self.diverged = true;
        super::internal(span, "code after a call that never returns")
    }

    /// The instance of `def` for `tys` whose result type, open in
    /// `node`, its body decides. A recursive call before that is
    /// unsupported, but while this function's own result is undecided
    /// it is skipped for a second pass ([`FnBuilder::block`]).
    fn open_call(
        &mut self,
        def: &'a FuncDef,
        tys: Vec<Ty>,
        node: &Type,
        span: Span,
    ) -> Result<(FuncId, Ty)> {
        let (id, ret) = match self.cx.open_instance(def, tys, span)? {
            super::Found::Known(found) => found,
            super::Found::Unknown(returns) => {
                self.stuck = self.open_ret.is_some();
                self.may_return |= returns;
                return Err(unsupported(span, super::stmt::OPEN_RESULT));
            }
        };
        // A result that never exists decides nothing for live code.
        let subst = match self.cx.diverges.contains(&id) {
            true => &mut self.dead,
            false => &mut self.subst,
        };
        super::bind(node, ret, &self.cx.seqs, subst);
        Ok((id, ret))
    }

    /// Whether a call from here to top-level `name` finds it defined. In
    /// module code a call before its `def` raises `NameError`, emitted
    /// here (false). A call that can reach a function whose `def` has not
    /// run yet would fail midway, which is not supported. Function bodies
    /// only run once a module-level call reached them, which checked.
    fn callable(&mut self, name: &str, span: Span) -> Result<bool> {
        let Some(defined) = &self.defined else {
            return Ok(true);
        };
        if !defined.contains(name) {
            let diag = runtime(span, &format!("NameError: name '{name}' is not defined"));
            self.jump_away(Term::Fail(diag));
            return Ok(false);
        }
        let reach = super::reach(&self.cx.defs, name);
        match reach.into_iter().find(|f| !defined.contains(*f)) {
            Some(late) => Err(unsupported(
                span,
                &format!("calling `{name}` while `{late}`, which it may call, is not yet defined,"),
            )),
            None => Ok(true),
        }
    }

    /// A builtin call; `ops` are `args`' values. Inference allows
    /// keywords only for `print`.
    pub(super) fn builtin(
        &mut self,
        name: &str,
        args: &[Arg],
        ops: Vec<Operand>,
        span: Span,
    ) -> Result<Operand> {
        if name == "print" {
            return self.print(args, ops, span);
        }
        if name == "open" {
            return self.open(args, &ops, span);
        }
        if let Some(f @ (StdFn::CsvReader | StdFn::CsvWriter)) = StdFn::from_name(name) {
            return self.csv(f, args, &ops, span);
        }
        if let Some(
            f @ (StdFn::ReCompile
            | StdFn::ReSearch
            | StdFn::ReMatch
            | StdFn::ReFullmatch
            | StdFn::ReSub
            | StdFn::ReSplit
            | StdFn::ReFindall),
        ) = StdFn::from_name(name)
        {
            return self.re_call(f, ops, span);
        }
        if name == crate::ast::FORMAT {
            return self.format_field(args, &ops, span);
        }
        if name == crate::ast::SORTED_BY {
            return self.sorted_by(&ops, span);
        }
        if let Some(stub) = self.cx.stubs.get(name).copied() {
            return self.rust(stub, args, ops, span);
        }
        // A module function's one keyword parameter is its only one, so
        // its operand is already in place (`os.listdir(path=p)`).
        let positional = StdFn::from_name(name).and_then(StdFn::keyword);
        let keyword = |a: &Arg| {
            a.name.as_ref().is_some_and(|k| {
                let allowed = matches!(
                    (name, k.name.as_str()),
                    ("sum", "start") | ("sorted", "reverse")
                );
                Some(k.name.as_str()) != positional && !allowed
            })
        };
        if args.iter().any(keyword) {
            return Err(unsupported(span, "keyword arguments"));
        }
        match name {
            "len" | "list" | "str" | "int" | "float" | "bool" => {
                self.unary_builtin(name, &ops, span)
            }
            "set" => self.new_set(&ops, span),
            "sorted" => self.sorted(args, &ops, span),
            "abs" => match ops.as_slice() {
                [x] => self.abs(*x, span),
                _ => Err(unsupported(span, "`abs` of other than one argument")),
            },
            "round" => self.round(&ops, span),
            "divmod" => self.divmod(&ops, span),
            "ord" => self.std(StdFn::Ord, ops, span),
            "chr" => {
                let ops = ops.iter().map(|op| self.as_int(*op, span)).collect();
                self.std(StdFn::Chr, ops, span)
            }
            "sum" => self.sum(&ops, span),
            "min" | "max" => self.extreme(name, &ops, span),
            "any" | "all" => match ops.as_slice() {
                [xs] => self.truth(name == "any", *xs, span),
                _ => Err(unsupported(
                    span,
                    &format!("`{name}` of other than one argument"),
                )),
            },
            "range" => {
                let (start, stop, step) = self.range_bounds(args, &ops, span)?;
                let items = vec![start, stop, step];
                Ok(self.temp(Ty::Range, Rvalue::NewSeq(items), span))
            }
            other => {
                if let Some(f) = StdFn::from_name(other) {
                    return self.std(f, ops, span);
                }
                if let Some(kind) = self.cx.types.classes().get(other) {
                    return self.new_exc(kind, &ops, span);
                }
                // A frozen record constructs above; any other is a
                // mutable class, which lowers in step 5-4 (D160).
                match self.cx.types.record(other) {
                    Some(_) => Err(unsupported(span, "classes")),
                    None => Err(unsupported(span, &format!("`{other}`"))),
                }
            }
        }
    }

    /// An f-string's field `<format>(value, conv, spec)` (D219): the
    /// value as `str` or `repr` shows it, then the spec's layout; a
    /// number or string with a spec goes to the runtime's formatter.
    pub(super) fn format_field(
        &mut self,
        args: &[Arg],
        ops: &[Operand],
        span: Span,
    ) -> Result<Operand> {
        let ([value, ..], [_, conv, spec]) = (ops, args) else {
            return Err(super::internal(span, "a malformed f-string field"));
        };
        let literal = |a: &Arg| match &a.value.kind {
            ExprKind::Str(s) => s.clone(),
            _ => String::new(),
        };
        let (conv, spec) = (literal(conv), literal(spec));
        let text = match (conv.as_str(), self.ty(*value)) {
            ("r", Ty::Str) => self.std(StdFn::Repr, vec![*value], span)?,
            ("r", Ty::Int | Ty::Float | Ty::Bool | Ty::None | Ty::List(_) | Ty::Tuple(_)) => {
                self.unary_builtin("str", &[*value], span)?
            }
            ("r", _) => return Err(unsupported(span, "`!r` of this type in an f-string")),
            ("s", _) => self.unary_builtin("str", &[*value], span)?,
            (_, Ty::Bool) if !spec.is_empty() => self.as_int(*value, span),
            (_, Ty::Int | Ty::Float | Ty::Str) if !spec.is_empty() => *value,
            _ => self.unary_builtin("str", &[*value], span)?,
        };
        if spec.is_empty() {
            return Ok(text);
        }
        let spec = self.temp(Ty::Str, Rvalue::StrLit(spec), span);
        self.std(StdFn::Format, vec![text, spec], span)
    }

    /// `open(path, mode, encoding=...)`: the path, the mode literal and
    /// the encoding its `repr` shows, as written or `"utf-8"` (D91, D95).
    /// Inference proved both are literals, or absent, or `None`.
    fn open(&mut self, args: &[Arg], ops: &[Operand], span: Span) -> Result<Operand> {
        let literal = |kw: &str, k: usize| {
            args.iter().enumerate().find_map(|(i, a)| {
                let named = a.name.as_ref().map_or(i == k, |n| n.name == kw);
                match &a.value.kind {
                    ExprKind::Str(s) if named => Some(s.clone()),
                    _ => None,
                }
            })
        };
        let mode = literal("mode", 1).unwrap_or_else(|| "r".to_string());
        let encoding = literal("encoding", usize::MAX).unwrap_or_else(|| "utf-8".to_string());
        let Some(path) = ops.first().copied() else {
            return Err(super::internal(span, "`open` of no path"));
        };
        let mode = self.temp(Ty::Str, Rvalue::StrLit(mode), span);
        let encoding = self.temp(Ty::Str, Rvalue::StrLit(encoding), span);
        self.std(StdFn::Open, vec![path, mode, encoding], span)
    }

    /// `csv.reader(f, ...)` or `csv.writer(f, ...)` (D248): the file, then
    /// the delimiter and the quote character as written or by default;
    /// inference proved both are one-character literals. A reader reads
    /// its file to the end and parses the text (D255).
    fn csv(&mut self, f: StdFn, args: &[Arg], ops: &[Operand], span: Span) -> Result<Operand> {
        let literal = |kw: &str, default: &str| {
            args.iter()
                .find_map(|a| match (&a.name, &a.value.kind) {
                    (Some(n), ExprKind::Str(s)) if n.name == kw => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| default.to_string())
        };
        let Some(file) = ops.first().copied() else {
            return Err(super::internal(span, "`csv` of no file"));
        };
        let delim = self.temp(Ty::Str, Rvalue::StrLit(literal("delimiter", ",")), span);
        let quote = self.temp(Ty::Str, Rvalue::StrLit(literal("quotechar", "\"")), span);
        if f == StdFn::CsvWriter {
            let ty = Ty::File(crate::stdlib::Kind::CsvWriter);
            return self.std_typed(f, vec![file, delim, quote], ty, span);
        }
        let text = self.std_typed(StdFn::Read, vec![file], Ty::Str, span)?;
        let ty = self.ty_at(span)?;
        self.std_typed(StdFn::CsvRows, vec![text, delim, quote], ty, span)
    }

    /// A module function of `re`: the pattern's text compiled with the
    /// flags (the last operand), then the pattern's own method (D250).
    fn re_call(&mut self, f: StdFn, mut ops: Vec<Operand>, span: Span) -> Result<Operand> {
        let (Some(flags), true) = (ops.pop(), !ops.is_empty()) else {
            return Err(super::internal(span, "a `re` call without its pattern"));
        };
        let text = ops.remove(0);
        let compiled = self.std_typed(StdFn::ReCompile, vec![text, flags], Ty::Pattern, span)?;
        match f {
            StdFn::ReCompile => Ok(compiled),
            _ => self.re_method(f, compiled, ops, span),
        }
    }

    /// A pattern's method `f` on `pattern`, a count it may leave out
    /// being 0: its result is whatever inference typed the call.
    pub(super) fn re_method(
        &mut self,
        f: StdFn,
        pattern: Operand,
        mut ops: Vec<Operand>,
        span: Span,
    ) -> Result<Operand> {
        let wanted = match f {
            StdFn::ReSub => 3,
            StdFn::ReSplit => 2,
            _ => 1,
        };
        while ops.len() < wanted {
            ops.push(Operand::Int(0));
        }
        ops.insert(0, pattern);
        let ty = self.ty_at(span)?;
        self.std_typed(f, ops, ty, span)
    }

    /// A match's method `f` on `m`; the group defaults to 0.
    pub(super) fn match_method(
        &mut self,
        f: StdFn,
        m: Operand,
        ops: Vec<Operand>,
        span: Span,
    ) -> Result<Operand> {
        let group = ops
            .first()
            .map_or(Operand::Int(0), |g| self.as_int(*g, span));
        let ty = self.ty_at(span)?;
        self.std_typed(f, vec![m, group], ty, span)
    }

    /// A module function's call: `os.listdir()` lists `"."` and
    /// `os.path.join(a)` is `a`. One that may raise is followed by the
    /// test for it.
    pub(super) fn std(&mut self, f: StdFn, mut ops: Vec<Operand>, span: Span) -> Result<Operand> {
        match (f, ops.as_slice()) {
            (StdFn::Join, [a]) => return Ok(*a),
            (StdFn::Listdir, []) => {
                ops.push(self.temp(Ty::Str, Rvalue::StrLit(".".to_string()), span));
            }
            _ => {}
        }
        let ty = match f {
            // An import's variables share the import's span, so the type
            // recorded there is the last one's.
            StdFn::Argv => self.concrete(&Type::List(Box::new(Type::Str)), span)?,
            StdFn::Stdout | StdFn::Stderr => Ty::File(crate::stdlib::Kind::TextWriter),
            StdFn::Stdin => Ty::File(crate::stdlib::Kind::TextReader),
            _ => self.ty_at(span)?,
        };
        self.std_typed(f, ops, ty, span)
    }

    /// A module function's call whose result has type `ty`.
    pub(super) fn std_typed(
        &mut self,
        f: StdFn,
        ops: Vec<Operand>,
        ty: Ty,
        span: Span,
    ) -> Result<Operand> {
        let v = self.temp(ty, Rvalue::Std(f, ops), span);
        if f.may_raise() {
            self.check_raised(span)?;
        }
        Ok(v)
    }

    /// `round(x)` (an `int`) or `round(x, n)` (`x`'s type), D240.
    fn round(&mut self, ops: &[Operand], span: Span) -> Result<Operand> {
        let (Some(&x), n) = (ops.first(), ops.get(1)) else {
            return Err(unsupported(span, "`round` of no argument"));
        };
        let n = n.map(|n| self.as_int(*n, span));
        match (self.ty(x), n) {
            (Ty::Float, None) => {
                let r =
                    self.std_typed(StdFn::RoundFloat, vec![x, Operand::Int(0)], Ty::Float, span)?;
                Ok(self.temp(Ty::Int, Rvalue::FloatToInt(r), span))
            }
            (Ty::Float, Some(n)) => self.std_typed(StdFn::RoundFloat, vec![x, n], Ty::Float, span),
            (_, None) => Ok(self.as_int(x, span)),
            (_, Some(n)) => {
                let x = self.as_int(x, span);
                self.std_typed(StdFn::RoundInt, vec![x, n], Ty::Int, span)
            }
        }
    }

    /// `divmod(a, b)`: `(a // b, a % b)` (D241).
    fn divmod(&mut self, ops: &[Operand], span: Span) -> Result<Operand> {
        let &[a, b] = ops else {
            return Err(unsupported(span, "`divmod` of other than two arguments"));
        };
        let pair = [
            self.arith(BinOp::FloorDiv, a, b, span)?,
            self.arith(BinOp::Mod, a, b, span)?,
        ];
        self.bind_display(&pair, span)?;
        let ty = self.ty_at(span)?;
        let mut slots = Vec::new();
        for (k, op) in pair.into_iter().enumerate() {
            let want = self.slot_ty(ty, k, span)?;
            slots.push(self.expect(op, want, span)?);
        }
        Ok(self.temp(ty, Rvalue::NewSeq(slots), span))
    }

    /// A Rust binding function's call (M6b), its arguments put in
    /// parameter order as inference bound them. One whose stub says
    /// `raises` is followed by the test for it.
    fn rust(
        &mut self,
        stub: &StubDef,
        args: &[Arg],
        ops: Vec<Operand>,
        span: Span,
    ) -> Result<Operand> {
        let ops = in_parameter_order(stub, args, ops, span)?;
        let name = &stub.name.name;
        let ty = self.ty_at(span)?;
        let v = self.temp(ty, Rvalue::Rust(name.clone(), ops), span);
        if self.may_raise(name) {
            self.check_raised(span)?;
        }
        Ok(v)
    }

    /// A call of the Python function `stub` declares, which is found
    /// before its arguments run, as CPython finds it.
    fn stubbed(
        &mut self,
        stub: &StubDef,
        args: &[Arg],
        pinned: Option<usize>,
        span: Span,
    ) -> Result<Operand> {
        let name = &stub.name.name;
        let raises = !stub.raises.is_empty();
        let found = pinned.map(|site| pinned_name(name, site));
        let find = PyOp::Function {
            name: found.unwrap_or_else(|| name.clone()),
            raises,
        };
        let function = self.temp(Ty::Dyn, Rvalue::Python(find, Vec::new()), span);
        if raises {
            self.check_raised(span)?;
        }
        let mut ops = Vec::new();
        for a in args {
            ops.push(self.expr(&a.value)?);
        }
        let mut ops = in_parameter_order(stub, args, ops, span)?;
        ops.insert(0, function);
        let ty = self.ty_at(span)?;
        let call = PyOp::Call {
            name: name.clone(),
            raises,
        };
        let v = self.temp(ty, Rvalue::Python(call, ops), span);
        if raises {
            self.check_raised(span)?;
        }
        Ok(v)
    }

    /// A step into Python that no stub declares: the object, then
    /// arguments it only reads.
    fn python(
        &mut self,
        what: PyOp,
        object: Option<&Expr>,
        args: &[Arg],
        span: Span,
    ) -> Result<Operand> {
        let mut what = what;
        let mut ops = Vec::new();
        if let Some(object) = object {
            let mut object = self.expr(object)?;
            // CPython looks the method up before evaluating arguments.
            if let (PyOp::Method(name), false) = (&what, args.is_empty()) {
                let bind = Rvalue::Python(PyOp::Bind(name.clone()), vec![object]);
                object = self.temp(Ty::Dyn, bind, span);
                self.check_raised(span)?;
                // An empty name calls the object itself.
                what = PyOp::Method(String::new());
            }
            ops.push(object);
        }
        for a in args {
            ops.push(self.expr(&a.value)?);
        }
        let ty = self.ty_at(span)?;
        let v = self.temp(ty, Rvalue::Python(what, ops), span);
        self.check_raised(span)?;
        Ok(v)
    }

    /// `print`, its `sep` and `end` keywords split from the values.
    /// Inference may have typed the call against a later `def print`, so
    /// the builtin's own keywords are checked here, failing as `run` does.
    /// A value that may hold an exception is rendered first, with
    /// `str`, which fails at `span` before anything is printed if it
    /// nests too deep, as in `run`.
    fn print(&mut self, args: &[Arg], ops: Vec<Operand>, span: Span) -> Result<Operand> {
        let (mut values, mut sep, mut end, mut file) = (Vec::new(), None, None, None);
        for (a, op) in args.iter().zip(ops) {
            let Some(kw) = &a.name else {
                values.push(op);
                continue;
            };
            let slot = match kw.name.as_str() {
                "file" => {
                    file = Some(op);
                    continue;
                }
                "sep" => &mut sep,
                "end" => &mut end,
                other => {
                    let msg =
                        format!("TypeError: '{other}' is an invalid keyword argument for print()");
                    self.jump_away(Term::Fail(runtime(kw.span, &msg)));
                    return Ok(Operand::None);
                }
            };
            match self.ty(op) {
                Ty::Str => *slot = Some(op),
                Ty::None => {}
                Ty::Opt(_) => return Err(unsupported(kw.span, "an optional `sep` or `end`")),
                Ty::Exc => return Err(unsupported(kw.span, "an exception as `sep` or `end`")),
                ty => {
                    let msg = format!(
                        "TypeError: {} must be None or a string, not {}",
                        kw.name,
                        type_name(ty)
                    );
                    self.jump_away(Term::Fail(runtime(kw.span, &msg)));
                    return Ok(Operand::None);
                }
            }
        }
        let mut rendered = Vec::new();
        for v in values {
            let v = self.render(v, span)?;
            rendered.push(match self.holds(self.ty(v), crate::ir::is_exc) {
                true => self.temp(Ty::Str, Rvalue::ToStr(v), span),
                false => v,
            });
        }
        if let Some(file) = file {
            self.print_to(file, &rendered, sep, end, span)?;
            return Ok(Operand::None);
        }
        self.emit(Inst::Print {
            args: rendered,
            sep,
            end,
        });
        Ok(Operand::None)
    }

    /// `print(..., file=file)` (D232): each piece written to the text
    /// writer, as `print` writes its pieces, so a failing write stops
    /// the rest.
    fn print_to(
        &mut self,
        file: Operand,
        values: &[Operand],
        sep: Option<Operand>,
        end: Option<Operand>,
        span: Span,
    ) -> Result<()> {
        let lit =
            |this: &mut Self, text: &str| this.temp(Ty::Str, Rvalue::StrLit(text.into()), span);
        let sep = sep.unwrap_or_else(|| lit(self, " "));
        let end = end.unwrap_or_else(|| lit(self, "\n"));
        for (i, v) in values.iter().enumerate() {
            let text = match self.ty(*v) {
                Ty::Str => *v,
                _ => self.unary_builtin("str", &[*v], span)?,
            };
            let pieces = [(i > 0).then_some(sep), Some(text)];
            for piece in pieces.into_iter().flatten() {
                self.write_piece(file, piece, span)?;
            }
        }
        self.write_piece(file, end, span)
    }

    /// `file.write(text)`, its count dropped, followed by the test for
    /// the exception it may raise.
    fn write_piece(&mut self, file: Operand, text: Operand, span: Span) -> Result<()> {
        self.temp(Ty::Int, Rvalue::Std(StdFn::Write, vec![file, text]), span);
        self.check_raised(span)
    }

    /// `len`, `list`, `str`, `int`, `float` and `bool` of one argument.
    fn unary_builtin(&mut self, name: &str, args: &[Operand], span: Span) -> Result<Operand> {
        let [arg] = args else {
            return Err(unsupported(
                span,
                &format!("`{name}` with other than one argument"),
            ));
        };
        let arg = *arg;
        let (ty, value) = match (name, self.ty(arg)) {
            ("str", Ty::Str) | ("int", Ty::Int) | ("float", Ty::Float) => return Ok(arg),
            ("float", Ty::Int | Ty::Bool) => return Ok(self.as_float(arg, span)),
            ("int", Ty::Bool) => return Ok(self.as_int(arg, span)),
            ("bool", _) => return Ok(self.truthy(arg, span)),
            ("len", Ty::Range) => return Ok(self.range_len(arg, span)),
            (
                "len",
                Ty::Str
                | Ty::List(_)
                | Ty::Tuple(_)
                | Ty::Dict(_)
                | Ty::Set(_)
                | Ty::View(_)
                | Ty::Bytes,
            ) => (Ty::Int, Rvalue::Len(arg)),
            ("list", ty @ Ty::List(_)) => (ty, Rvalue::CopyList(arg)),
            ("list", Ty::File(_)) => return self.file_lines(arg, span),
            ("list", Ty::Dict(_) | Ty::Set(_) | Ty::View(_)) => {
                (self.ty_at(span)?, Rvalue::CopyList(arg))
            }
            ("str", _) => match self.render(arg, span)? {
                s if self.ty(s) == Ty::Str => return Ok(s),
                arg => (Ty::Str, Rvalue::ToStr(arg)),
            },
            ("int", Ty::Float) => (Ty::Int, Rvalue::FloatToInt(arg)),
            ("int" | "float", Ty::Str) => return self.parse(name, arg, span),
            (_, ty) => {
                let what = format!("`{name}` of a {ty:?}");
                return Err(unsupported(span, &what));
            }
        };
        Ok(self.temp(ty, value, span))
    }

    /// `list(f)` of a text file: its lines left, a new list (D91).
    fn file_lines(&mut self, f: Operand, span: Span) -> Result<Operand> {
        let ty = self.ty_at(span)?;
        let out = self.pooled(ty);
        self.assign(out, Rvalue::NewSeq(Vec::new()), span);
        let collect = Looped::Collect {
            out,
            first: false,
            span,
        };
        self.for_value(&collect, f, span)?;
        Ok(Operand::Local(out))
    }

    /// `int(s)` or `float(s)` of a string, which may raise `ValueError`.
    fn parse(&mut self, name: &str, s: Operand, span: Span) -> Result<Operand> {
        let (ty, value) = match name {
            "int" => (Ty::Int, Rvalue::ParseInt(s)),
            _ => (Ty::Float, Rvalue::ParseFloat(s)),
        };
        let v = self.temp(ty, value, span);
        self.check_raised(span)?;
        Ok(v)
    }
}

/// Python's name for the type of a `ty` value.
fn type_name(ty: Ty) -> &'static str {
    match ty {
        Ty::Int => "int",
        Ty::Float => "float",
        Ty::Bool => "bool",
        Ty::None => "NoneType",
        Ty::Str => "str",
        Ty::List(_) | Ty::Held(_) => "list",
        Ty::Tuple(_) => "tuple",
        // A record's own name only the IR's types know.
        Ty::Record(_) => "record",
        Ty::Obj(_) => "object",
        Ty::Opt(_) => "optional",
        Ty::Range => "range",
        Ty::Dict(_) => "dict",
        Ty::Set(_) => "set",
        Ty::View(_) => "dict view",
        Ty::Fn(_) => "function",
        Ty::Bytes => "bytes",
        Ty::Dyn => "dyn",
        Ty::Pattern => "re.Pattern",
        Ty::Match => "re.Match",
        Ty::File(kind) => kind.qualified(),
        Ty::Exec => "ThreadPoolExecutor",
        Ty::Future => "Future",
        // CPython's `Executor.map` gives a generator.
        Ty::Results => "generator",
        // Exceptions print by kind, which only the run time knows.
        Ty::Exc => "exception",
    }
}

/// `ops`, the values of `args`, in `def`'s parameter order: positional
/// first, then keywords by name; `None` where the default applies.
/// Inference rejected every other shape.
pub(super) fn bind_params(
    def: &FuncDef,
    args: &[Arg],
    ops: Vec<Operand>,
) -> Result<Vec<Option<Operand>>> {
    let params: Vec<&str> = def.params.iter().map(|p| p.name.name.as_str()).collect();
    bind_slots(&params, 0, args, ops)
}

/// `ops`, the values of `args`, in the order of `params`: positional
/// from slot `first`, then keywords by name; `None` where no argument
/// binds. Inference rejected every other shape.
pub(super) fn bind_slots(
    params: &[&str],
    first: usize,
    args: &[Arg],
    ops: Vec<Operand>,
) -> Result<Vec<Option<Operand>>> {
    let mut slots: Vec<Option<Operand>> = vec![None; params.len()];
    for (next, (a, op)) in args.iter().zip(ops).enumerate() {
        let k = match &a.name {
            Some(kw) => params.iter().position(|p| *p == kw.name),
            None => Some(first + next),
        };
        let slot = k.and_then(|k| slots.get_mut(k));
        let Some(slot) = slot.filter(|s| s.is_none()) else {
            return Err(super::internal(
                a.span,
                "an argument inference did not bind",
            ));
        };
        *slot = Some(op);
    }
    Ok(slots)
}

/// Whether `value` divides by what may be zero, which raises.
fn divides(value: &Rvalue) -> bool {
    let divisor = match value {
        Rvalue::Int(IntOp::FloorDiv | IntOp::Mod, _, b) => b,
        Rvalue::Float(FloatOp::Div | FloatOp::IntDiv | FloatOp::FloorDiv | FloatOp::Mod, _, b) => b,
        _ => return false,
    };
    !matches!(*divisor, Operand::Int(n) if n != 0)
        && !matches!(*divisor, Operand::Float(f) if f != 0.0)
}

/// The float operation for `op`.
fn float_op(op: BinOp) -> FloatOp {
    match op {
        BinOp::Add => FloatOp::Add,
        BinOp::Sub => FloatOp::Sub,
        BinOp::Mul => FloatOp::Mul,
        BinOp::Div => FloatOp::Div,
        BinOp::FloorDiv => FloatOp::FloorDiv,
        BinOp::Mod => FloatOp::Mod,
        BinOp::Pow => FloatOp::Pow,
    }
}

/// The int operation for `op`; `/` and `**` are not one.
fn int_op(op: BinOp, span: Span) -> Result<IntOp> {
    match op {
        BinOp::Add => Ok(IntOp::Add),
        BinOp::Sub => Ok(IntOp::Sub),
        BinOp::Mul => Ok(IntOp::Mul),
        BinOp::FloorDiv => Ok(IntOp::FloorDiv),
        BinOp::Mod => Ok(IntOp::Mod),
        BinOp::Div | BinOp::Pow => Err(super::internal(span, "`/` or `**` as an int operation")),
    }
}

/// `ops`, the values of `args`, in the order of `stub`'s parameters, as
/// inference bound them.
fn in_parameter_order(
    stub: &StubDef,
    args: &[Arg],
    ops: Vec<Operand>,
    span: Span,
) -> Result<Vec<Operand>> {
    let mut slots: Vec<Option<Operand>> = vec![None; stub.params.len()];
    for (i, (a, op)) in args.iter().zip(ops).enumerate() {
        let slot = match &a.name {
            Some(kw) => stub.params.iter().position(|p| p.name.name == kw.name),
            None => Some(i),
        };
        let Some(slot) = slot.and_then(|k| slots.get_mut(k)) else {
            return Err(super::internal(
                a.span,
                "an argument inference did not bind",
            ));
        };
        *slot = Some(op);
    }
    let ops: Option<Vec<Operand>> = slots.into_iter().collect();
    ops.ok_or_else(|| super::internal(span, "a parameter inference left unbound"))
}

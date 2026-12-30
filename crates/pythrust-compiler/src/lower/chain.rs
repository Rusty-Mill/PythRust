//! A run of string `+`, as an f-string is rewritten into, joined in one
//! allocation (D332): `a + b + c + d` is `Chain(a, b, c, d)`, where a
//! concat for each `+` made and dropped a string between every two. An
//! int a field shows as it stands joins as the int: the join writes its
//! digits, and no string is made for them (D333).
//!
//! The operands are evaluated left to right, as before. What moves is
//! the allocation, to after the last operand of the run, so a third or
//! later operand joins a run only if evaluating it is *quiet*: it runs
//! no program code, cannot fail and shows nothing, so a program that
//! dies for want of memory has done nothing the concats would not have
//! (D64). An operand that is not quiet ends the run before it: what the
//! run joins is made first, as the concats made it, and starts the next
//! run with that operand second.

use crate::ast::{Arg, BinOp, Expr, ExprKind, FORMAT};
use crate::diag::Result;
use crate::ir::{BlockId, Inst, Operand, Rvalue, Ty};
use crate::span::Span;
use crate::stdlib::StdFn;

use super::FnBuilder;

/// Where lowering stood before an operand: its block, how many blocks
/// there were, and how many instructions the block held.
#[derive(Clone, Copy)]
struct Mark {
    block: BlockId,
    blocks: usize,
    insts: usize,
}

/// Adds the strings `e` joins to `out`, in order, each with the span of
/// the `+` that adds it. A left operand that is a `+` is its operands,
/// as a chain written by hand is. A right operand is, too, when it has
/// its `+`'s own span: only the parser's tree for one f-string has, and
/// that tree adds its first two pieces before any other is evaluated,
/// which is what the rule for a third operand rests on. A sum in
/// brackets, written by hand, stays one operand.
fn leaves<'e>(e: &'e Expr, plus: Span, out: &mut Vec<(&'e Expr, Span)>) {
    let ExprKind::Binary {
        op: BinOp::Add,
        left,
        right,
    } = &e.kind
    else {
        return out.push((e, plus));
    };
    leaves(left, e.span, out);
    match &right.kind {
        ExprKind::Binary { op: BinOp::Add, .. } if right.span == e.span => {
            leaves(right, e.span, out)
        }
        _ => out.push((right, e.span)),
    }
}

/// The value of an f-string's field that shows it as it stands, with
/// no conversion and no layout.
fn shown(e: &Expr) -> Option<&Expr> {
    let ExprKind::Call { func, args } = &e.kind else {
        return None;
    };
    let empty = |a: &Arg| matches!(&a.value.kind, ExprKind::Str(s) if s.is_empty());
    match args.as_slice() {
        [value, conv, spec] if empty(conv) && empty(spec) => {
            matches!(&func.kind, ExprKind::Name(n) if n == FORMAT).then_some(&value.value)
        }
        _ => None,
    }
}

/// The most operands of one join: its ints are marked in a word.
const RUN_MAX: usize = 64;

impl FnBuilder<'_, '_> {
    /// `left + right`, the last `+` of three or more strings, or of two
    /// with an f-string's field among them, joined a run at a time;
    /// `None`, having lowered nothing, for any other `+` of two
    /// operands, or when the first is a variable, which keeps its
    /// concats: the first may append to that variable's own text (D320).
    /// Anything but strings is added a `+` at a time.
    pub(super) fn str_chain(
        &mut self,
        left: &Expr,
        right: &Expr,
        span: Span,
    ) -> Result<Option<Operand>> {
        let mut all = Vec::new();
        leaves(left, span, &mut all);
        match &right.kind {
            ExprKind::Binary { op: BinOp::Add, .. } if right.span == span => {
                leaves(right, span, &mut all)
            }
            _ => all.push((right, span)),
        }
        let Some(((first, _), rest)) = all.split_first() else {
            return Ok(None);
        };
        // Two operands are a concat, unless a field may join as an int.
        let mut fields = all.iter().any(|(e, _)| shown(e).is_some());
        for (e, _) in &all {
            fields |= self.str_of_int(e)?.is_some();
        }
        if (rest.len() < 2 && !fields) || matches!(first.kind, ExprKind::Name(_)) {
            return Ok(None);
        }
        let start = self.mark();
        let (head, text) = self.piece(first)?;
        let mut run = vec![head];
        // A string variable, shown as it is: the first `+` may append
        // to its own text (D320), so each `+` stays a concat.
        let names = shown(first).is_some_and(|v| matches!(v.kind, ExprKind::Name(_)));
        let appends = names && self.ty(head) == Ty::Str && !self.made_text_since(start);
        // Numbers, or lists: each `+` as it always was. A string plus a
        // string is a string, so a chain is strings throughout.
        let plain = appends || !text;
        let mut made = span;
        for (operand, plus) in rest {
            let mark = self.mark();
            if plain {
                let v = self.expr(operand)?;
                run = vec![self.arith(BinOp::Add, run[0], v, *plus)?];
                continue;
            }
            let (v, _) = self.piece(operand)?;
            let quiet = self.quiet_since(mark);
            // The second of a run is evaluated before its first `+`
            // allocates, as it always was. An int in first place has no
            // string yet, where its field made one before the second
            // was evaluated: it is made there unless the second is
            // quiet (D333).
            if let (false, [first]) = (quiet, run.as_slice()) {
                if self.ty(*first) == Ty::Int {
                    run = vec![self.text_at(mark, *first, made)];
                }
            }
            if run.len() >= 2 && (run.len() == RUN_MAX || !quiet) {
                run = vec![self.joined_at(mark, &run, made)];
            }
            run.push(v);
            made = *plus;
        }
        match run.as_slice() {
            [whole] => Ok(Some(*whole)),
            _ => {
                let whole = self.joined(&run);
                Ok(Some(self.temp(Ty::Str, whole, span)))
            }
        }
    }

    /// Operand `e` of a chain, and whether it is text: a string, or the
    /// int of a field that shows one as it stands, whose digits the
    /// join writes itself, with no string made for them between.
    fn piece(&mut self, e: &Expr) -> Result<(Operand, bool)> {
        let ExprKind::Call { args, .. } = &e.kind else {
            let v = self.expr(e)?;
            return Ok((v, self.ty(v) == Ty::Str));
        };
        // `str(n)` of an int shows it as a field does (D339).
        if let Some(n) = self.str_of_int(e)? {
            return Ok((self.expr(n)?, true));
        }
        let Some(value) = shown(e) else {
            let v = self.expr(e)?;
            return Ok((v, self.ty(v) == Ty::Str));
        };
        let v = self.expr(value)?;
        if self.ty(v) == Ty::Int {
            return Ok((v, true));
        }
        Ok((self.format_field(args, &[v], e.span)?, true))
    }

    /// The argument of `e` when it is the builtin `str` called on one
    /// int.
    fn str_of_int<'e>(&mut self, e: &'e Expr) -> Result<Option<&'e Expr>> {
        let ExprKind::Call { func, args } = &e.kind else {
            return Ok(None);
        };
        let ([arg], ExprKind::Name(name)) = (args.as_slice(), &func.kind) else {
            return Ok(None);
        };
        let hidden = self.names.contains_key("str")
            || self.scope.contains("str")
            || self.cx.python.contains("str")
            || self.cx.seqs.declared("str").is_some()
            || self.cx.defs.contains_key("str");
        if name != "str" || arg.name.is_some() || hidden {
            return Ok(None);
        }
        Ok((self.ty_at(arg.value.span)? == Ty::Int).then_some(&arg.value))
    }

    /// `run`, two or more pieces, as one string: a concat of two
    /// strings, a join of anything else.
    fn joined(&self, run: &[Operand]) -> Rvalue {
        match run {
            [a, b] if self.ty(*a) == Ty::Str && self.ty(*b) == Ty::Str => Rvalue::Concat(*a, *b),
            _ => Rvalue::Std(StdFn::Chain, run.to_vec()),
        }
    }

    fn mark(&self) -> Mark {
        Mark {
            block: self.cur,
            blocks: self.blocks.len(),
            insts: self.blocks[self.cur.0].insts.len(),
        }
    }

    /// Whether a new string was made since `mark`, in its block: the
    /// text of a value, where a string shown as it is makes none.
    fn made_text_since(&self, mark: Mark) -> bool {
        self.blocks[mark.block.0].insts[mark.insts..]
            .iter()
            .any(|inst| {
                matches!(
                    inst,
                    Inst::Assign {
                        value: Rvalue::ToStr(_) | Rvalue::Std(..) | Rvalue::Call(..),
                        ..
                    }
                )
            })
    }

    /// Whether everything lowered since `mark` is quiet: no branch, and
    /// only a literal, a copy of a value, or the text of a number, bool,
    /// `None` or string, with or without a layout or as its `repr`
    /// (D219: the formatter has no error path).
    fn quiet_since(&self, mark: Mark) -> bool {
        if self.cur != mark.block || self.blocks.len() != mark.blocks {
            return false;
        }
        let plain = |v: &Operand| {
            matches!(
                self.ty(*v),
                Ty::Int | Ty::Float | Ty::Bool | Ty::None | Ty::Str
            )
        };
        self.blocks[mark.block.0].insts[mark.insts..]
            .iter()
            .all(|inst| match inst {
                Inst::Assign { value, .. } => match value {
                    Rvalue::StrLit(_) => true,
                    Rvalue::Use(v) | Rvalue::BoolToInt(v) | Rvalue::ToStr(v) => plain(v),
                    Rvalue::Std(StdFn::Format | StdFn::Repr, args) => args.iter().all(plain),
                    _ => false,
                },
                _ => false,
            })
    }

    /// The strings `run` joined into a new temporary, made where `mark`
    /// stood: before the operand lowered since.
    fn joined_at(&mut self, mark: Mark, run: &[Operand], span: Span) -> Operand {
        let whole = self.joined(run);
        self.made_at(mark, whole, span)
    }

    /// The text of int `v` in a new temporary, made where `mark` stood.
    fn text_at(&mut self, mark: Mark, v: Operand, span: Span) -> Operand {
        self.made_at(mark, Rvalue::ToStr(v), span)
    }

    /// A new string temporary holding `value`, made where `mark` stood:
    /// before the operand lowered since.
    fn made_at(&mut self, mark: Mark, value: Rvalue, span: Span) -> Operand {
        let dest = self.pooled(Ty::Str);
        let made = Inst::Assign { dest, value, span };
        self.blocks[mark.block.0].insts.insert(mark.insts, made);
        Operand::Local(dest)
    }
}

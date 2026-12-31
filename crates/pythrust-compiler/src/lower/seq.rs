//! Lists, tuples and ranges: displays, indexing, `append`, item
//! assignment and unpacking.

use crate::ast::{Arg, BinOp, Expr, ExprKind, Target, TargetKind, UnaryOp};
use crate::diag::Result;
use crate::exc::ExcKind;
use crate::infer::Type;
use crate::ir::{CmpOp, Inst, Operand, Rvalue, Ty};
use crate::span::Span;
use crate::stdlib::StdFn;

use super::{internal, unsupported, FnBuilder};

impl FnBuilder<'_, '_> {
    /// A list or tuple display: a new sequence holding the items.
    pub(super) fn display(&mut self, items: &[Expr], span: Span) -> Result<Operand> {
        let mut ops = Vec::new();
        for item in items {
            ops.push(self.expr(item)?);
        }
        self.bind_display(&ops, span)?;
        let ty = self.ty_at(span)?;
        let mut slots = Vec::new();
        for (k, (op, item)) in ops.into_iter().zip(items).enumerate() {
            let want = self.slot_ty(ty, k, span)?;
            slots.push(self.expect(op, want, item.span)?);
        }
        Ok(self.temp(ty, Rvalue::NewSeq(slots), span))
    }

    /// In generic code, binds the variables a display's type leaves open
    /// from its items' types, as `[n * n]` in `def squares(n)` needs.
    pub(super) fn bind_display(&mut self, ops: &[Operand], span: Span) -> Result<()> {
        let node = self.node_type(span)?;
        if super::is_closed(node, &self.subst) {
            return Ok(());
        }
        let slots: Vec<&Type> = match node {
            Type::List(elem) | Type::Set(elem) => vec![elem.as_ref(); ops.len()],
            Type::Tuple(fields) => fields.iter().collect(),
            // Keys and values alternate.
            Type::Dict(k, v) => [k.as_ref(), v.as_ref()]
                .into_iter()
                .cycle()
                .take(ops.len())
                .collect(),
            _ => Vec::new(),
        };
        for (t, op) in slots.into_iter().zip(ops) {
            super::bind(t, self.ty(*op), &self.cx.seqs, &mut self.subst);
        }
        Ok(())
    }

    /// `len(r)` of range `r`, failing as `run` does when it does not fit
    /// in an int.
    pub(super) fn range_len(&mut self, r: Operand, span: Span) -> Operand {
        let n = self.temp(Ty::Int, Rvalue::Len(r), span);
        let message = "OverflowError: length does not fit in an int";
        self.fail_if(Rvalue::Cmp(CmpOp::Lt, n, Operand::Int(0)), span, message);
        n
    }

    /// The type of slot `k` of sequence type `ty`.
    pub(super) fn slot_ty(&self, ty: Ty, k: usize, span: Span) -> Result<Ty> {
        let slot = match ty {
            Ty::List(_) => self.cx.seqs.elem(ty),
            Ty::Tuple(_) | Ty::Record(_) | Ty::Obj(_) => {
                self.cx.seqs.fields(ty).and_then(|f| f.get(k).copied())
            }
            _ => None,
        };
        slot.ok_or_else(|| internal(span, "a sequence slot of no type"))
    }

    /// The item type of a string, list or range `ty`, as indexing reads.
    fn item_ty(&self, ty: Ty, span: Span) -> Result<Ty> {
        match ty {
            Ty::Str => Ok(Ty::Str),
            Ty::Range => Ok(Ty::Int),
            Ty::List(_) => self.slot_ty(ty, 0, span),
            Ty::View(_) => self
                .cx
                .seqs
                .elem(ty)
                .ok_or_else(|| internal(span, "a view of no item type")),
            _ => Err(unsupported(span, "indexing this type")),
        }
    }

    /// `v`, which must have type `want`: inference gives every slot its
    /// value's exact type, with no widening, but for wrapping into an
    /// optional.
    pub(super) fn expect(&mut self, v: Operand, want: Ty, span: Span) -> Result<Operand> {
        let v = self.fit(v, want, span);
        if self.ty(v) != want {
            return Err(unsupported(
                span,
                "a value of another type than its list or tuple holds",
            ));
        }
        Ok(v)
    }

    /// `value[index]` on a string, list, tuple or range.
    pub(super) fn subscript(&mut self, value: &Expr, index: &Expr, span: Span) -> Result<Operand> {
        if let Some(item) = self.subscript2(value, index, span)? {
            return Ok(item);
        }
        let s = self.expr(value)?;
        let ty = self.ty(s);
        if let Ty::Tuple(_) = ty {
            let k = self.field_index(ty, index, span)?;
            return self.field(s, k, span);
        }
        let i = self.expr(index)?;
        if let Ty::Dict(_) = ty {
            return self.dict_read(s, i, span);
        }
        let i = self.as_int(i, span);
        let item = self.item_ty(ty, span)?;
        if self.ty(i) != Ty::Int {
            return Err(unsupported(span, "an index that is not an int"));
        }
        let item = self.temp(item, Rvalue::Index(s, i), span);
        self.check_raised(span)?;
        Ok(item)
    }

    /// `g[i][j]` read by one [`Rvalue::Index2`] (D345), when `g` is a
    /// list of lists of numbers or bools and `j` is a name, an int
    /// literal, or a name plus or minus a literal, and that name's read
    /// is only a local's use ([`FnBuilder::reads_freely`]): it cannot
    /// fail or change anything, so reading `g[i]` after it, not before,
    /// is the same program; the sum is made after `g[i]` is found, as
    /// it was. `None` for any other read.
    fn subscript2(&mut self, value: &Expr, index: &Expr, span: Span) -> Result<Option<Operand>> {
        let ExprKind::Subscript { value: g, index: i } = &value.kind else {
            return Ok(None);
        };
        let Some((j, plus)) = name_plus(index) else {
            return Ok(None);
        };
        let types = self.cx.types;
        let Some(item) = types.at(g.span).and_then(grid_item) else {
            return Ok(None);
        };
        let ints = [i.span, j.span]
            .iter()
            .all(|s| types.at(*s) == Some(&Type::Int));
        let boxed = [g.span, i.span, j.span, value.span, index.span];
        if !ints || boxed.iter().any(|s| types.dyn_check(*s).is_some()) {
            return Ok(None);
        }
        // A name whose read checks that it is bound would be checked
        // before the row is read, where it was checked after.
        match &j.kind {
            ExprKind::Name(name) if !self.reads_freely(name) => return Ok(None),
            _ => {}
        }
        let (list, row, at) = (self.expr(g)?, self.expr(i)?, self.expr(j)?);
        let read = Rvalue::Index2 {
            list,
            row,
            item: at,
            plus,
            spans: [value.span, index.span],
        };
        let read = self.temp(item, read, span);
        self.check_raised(span)?;
        Ok(Some(read))
    }

    /// The field a tuple index names: a literal, as inference requires,
    /// counted from the end when negative.
    fn field_index(&self, ty: Ty, index: &Expr, span: Span) -> Result<usize> {
        let n = self.cx.seqs.fields(ty).map_or(0, <[Ty]>::len);
        let k = match &index.kind {
            ExprKind::Int(k) => Some(*k),
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
            } => match operand.kind {
                ExprKind::Int(k) => k.checked_neg(),
                _ => None,
            },
            _ => None,
        };
        let Some(k) = k else {
            return Err(unsupported(span, "a tuple index that is not a literal"));
        };
        let k = if k < 0 { k + n as i64 } else { k };
        usize::try_from(k)
            .ok()
            .filter(|k| *k < n)
            .ok_or_else(|| internal(span, "a tuple index out of range"))
    }

    /// Field `k` of tuple `t`, a new temporary.
    pub(super) fn field(&mut self, t: Operand, k: usize, span: Span) -> Result<Operand> {
        let ty = self.slot_ty(self.ty(t), k, span)?;
        Ok(self.temp(ty, Rvalue::Field(t, k), span))
    }

    /// A list's method (`append` here), a dict's or set's, a file's
    /// (D91), or a `str` method.
    pub(super) fn method(
        &mut self,
        value: &Expr,
        attr: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<Operand> {
        let list = self.expr(value)?;
        let ty = self.ty(list);
        if let Ty::Dict(_) | Ty::Set(_) = ty {
            return self.table_method(list, attr, args, span);
        }
        if let (Ty::File(_), Some(f)) = (ty, StdFn::file_method(attr)) {
            let mut ops = vec![list];
            for arg in args {
                ops.push(self.expr(&arg.value)?);
            }
            return self.std(f, ops, span);
        }
        if let (Ty::Pattern, Some(f)) = (ty, StdFn::pattern_method(attr)) {
            let ops = self.args(args)?;
            return self.re_method(f, list, ops, span);
        }
        if let (Ty::Match, Some(f)) = (ty, StdFn::match_method(attr)) {
            let ops = self.args(args)?;
            return self.match_method(f, list, ops, span);
        }
        if let (Ty::Str, Some(f)) = (ty, StdFn::str_method(attr)) {
            return self.str_method(f, list, args, span);
        }
        let Ty::List(_) = ty else {
            return Err(unsupported(span, &format!("the method `{attr}` here")));
        };
        let ([arg], "append") = (args, attr) else {
            return self.list_method(list, attr, args, span);
        };
        if arg.name.is_some() {
            return Err(unsupported(span, "keyword arguments"));
        }
        let v = self.expr(&arg.value)?;
        let elem = self.slot_ty(ty, 0, span)?;
        let value = self.expect(v, elem, arg.span)?;
        self.emit(Inst::Append { list, value, span });
        Ok(Operand::None)
    }

    /// The values of positional `args`.
    fn args(&mut self, args: &[Arg]) -> Result<Vec<Operand>> {
        args.iter().map(|a| self.expr(&a.value)).collect()
    }

    /// A `str` method (D53): the receiver, then its positional
    /// arguments, which inference checked.
    fn str_method(&mut self, f: StdFn, s: Operand, args: &[Arg], span: Span) -> Result<Operand> {
        let mut ops = vec![s];
        for arg in args {
            ops.push(self.expr(&arg.value)?);
        }
        if matches!(
            f,
            StdFn::Ljust | StdFn::Rjust | StdFn::Center | StdFn::Zfill
        ) {
            ops[1] = self.as_int(ops[1], span);
        }
        match (f, ops.as_slice()) {
            (StdFn::Partition | StdFn::Rpartition, [s, sep]) => {
                self.partition(f == StdFn::Rpartition, *s, *sep, span)
            }
            _ => self.std(f, ops, span),
        }
    }

    /// `s.partition(sep)` or `s.rpartition(sep)`: a tuple of its three
    /// pieces, each taken by a call of its own (D239).
    fn partition(&mut self, right: bool, s: Operand, sep: Operand, span: Span) -> Result<Operand> {
        let mut pieces = Vec::new();
        for piece in 0..3 {
            let ops = vec![s, sep, Operand::Int(piece), Operand::Int(i64::from(right))];
            pieces.push(self.std_typed(StdFn::PartPiece, ops, Ty::Str, span)?);
        }
        self.bind_display(&pieces, span)?;
        let ty = self.ty_at(span)?;
        let tuple = self.temp(ty, Rvalue::NewSeq(pieces), span);
        if let Operand::Local(dest) = tuple {
            self.parted = Some((dest, self.cur));
        }
        Ok(tuple)
    }

    /// `list[index] = v`, the list and index evaluated now.
    pub(super) fn set_item(
        &mut self,
        list: &Expr,
        index: &Expr,
        v: Operand,
        span: Span,
    ) -> Result<()> {
        let list = self.expr(list)?;
        let index = self.expr(index)?;
        self.store_item(list, index, v, span)
    }

    /// `list[index] = v` on evaluated operands.
    pub(super) fn store_item(
        &mut self,
        list: Operand,
        index: Operand,
        v: Operand,
        span: Span,
    ) -> Result<()> {
        let ty = self.ty(list);
        if let Ty::Dict(_) = ty {
            return self.dict_store(list, index, v, span);
        }
        let index = self.as_int(index, span);
        if !matches!(ty, Ty::List(_)) || self.ty(index) != Ty::Int {
            return Err(unsupported(
                span,
                "assigning to an item of anything but a list",
            ));
        }
        let elem = self.slot_ty(ty, 0, span)?;
        let value = self.expect(v, elem, span)?;
        self.emit(Inst::SetItem {
            list,
            index,
            value,
            span,
        });
        self.check_raised(span)
    }

    /// Binds `v` to `target` as unpacking and `for` do: a name takes the
    /// value's type if it has none yet, which generic inference may not
    /// know.
    pub(super) fn bind(&mut self, target: &Target, v: Operand) -> Result<()> {
        match &target.kind {
            TargetKind::Name(name) => {
                self.declare(name, self.ty(v), target.span);
                self.write(name, v, target.span)
            }
            TargetKind::Subscript { value, index } => self.set_item(value, index, v, target.span),
            TargetKind::Attr { value, attr } => {
                let obj = self.expr(value)?;
                self.store_field(obj, &attr.name, v, target.span)
            }
            TargetKind::Tuple(targets) => self.unpack(targets, v, target.span),
        }
    }

    /// `a, b = s` for a tuple `s` of as many fields, or a list, string
    /// or range of as many items (checked at run time): all items are
    /// read before any target is bound.
    fn unpack(&mut self, targets: &[Target], s: Operand, span: Span) -> Result<()> {
        let ty = self.ty(s);
        let mut items = Vec::new();
        if let Some(pieces) = self.take_pieces(s, targets.len()) {
            items = pieces;
        } else if let Ty::Dict(_) | Ty::Set(_) = ty {
            self.check_unpack_len(s, targets.len(), span)?;
            for k in 0..targets.len() {
                let i = Operand::Int(i64::try_from(k).unwrap_or(i64::MAX));
                items.push(self.entry_key(s, i, span)?);
            }
        } else if let Ty::List(_) | Ty::Str | Ty::Range | Ty::View(_) = ty {
            self.check_unpack_len(s, targets.len(), span)?;
            let elem = self.item_ty(ty, span)?;
            for k in 0..targets.len() {
                let i = Operand::Int(i64::try_from(k).unwrap_or(i64::MAX));
                items.push(self.temp(elem, Rvalue::Index(s, i), span));
            }
        } else {
            let n = self.cx.seqs.fields(ty).map(<[Ty]>::len);
            if n != Some(targets.len()) {
                return Err(unsupported(
                    span,
                    "unpacking anything but a tuple of as many fields, a list, a string or a range",
                ));
            }
            for k in 0..targets.len() {
                items.push(self.field(s, k, span)?);
            }
        }
        targets
            .iter()
            .zip(items)
            .try_for_each(|(target, v)| self.bind(target, v))
    }

    /// The pieces of `s.partition(sep)` when `s` is the tuple just built
    /// of them and `want` is their count, with that tuple unbuilt: a
    /// statement that unpacks the call at once binds the pieces and
    /// never makes the tuple (D367). Only the last instruction of the
    /// current block is looked at, so nothing can have read the tuple.
    fn take_pieces(&mut self, s: Operand, want: usize) -> Option<Vec<Operand>> {
        let (tuple, block) = self.parted.take()?;
        if block != self.cur {
            return None;
        }
        let insts = &mut self.blocks[self.cur.0].insts;
        let built = matches!(
            insts.last(),
            Some(Inst::Assign { dest, value: Rvalue::NewSeq(pieces), .. })
                if Operand::Local(*dest) == s && *dest == tuple && pieces.len() == want
        );
        if !built {
            return None;
        }
        match insts.pop() {
            Some(Inst::Assign {
                value: Rvalue::NewSeq(pieces),
                ..
            }) => Some(pieces),
            _ => None,
        }
    }

    /// Raises Python's `ValueError` unless list, string or range `s` has
    /// exactly `want` items. The shortfall is in the message, so each
    /// possible length below `want` gets its own check. A range too long
    /// for an int has length -1 here: too many.
    fn check_unpack_len(&mut self, s: Operand, want: usize, span: Span) -> Result<()> {
        let n = self.temp(Ty::Int, Rvalue::Len(s), span);
        let want_i = i64::try_from(want).unwrap_or(i64::MAX);
        let message = format!("too many values to unpack (expected {want})");
        let value = ExcKind::Value;
        let long = Rvalue::Cmp(CmpOp::Gt, n, Operand::Int(want_i));
        self.raise_if(long, value, &message, span)?;
        if self.ty(s) == Ty::Range {
            let huge = Rvalue::Cmp(CmpOp::Lt, n, Operand::Int(0));
            self.raise_if(huge, value, &message, span)?;
        }
        for got in 0..want {
            let got_i = i64::try_from(got).unwrap_or(i64::MAX);
            let short = Rvalue::Cmp(CmpOp::Eq, n, Operand::Int(got_i));
            let message = format!("not enough values to unpack (expected {want}, got {got})");
            self.raise_if(short, value, &message, span)?;
        }
        Ok(())
    }
}

/// The element type of a list of lists of numbers or bools, which own
/// no reference: what [`Rvalue::Index2`] reads.
fn grid_item(ty: &Type) -> Option<Ty> {
    let Type::List(row) = ty else {
        return None;
    };
    let Type::List(item) = &**row else {
        return None;
    };
    match **item {
        Type::Int => Some(Ty::Int),
        Type::Float => Some(Ty::Float),
        Type::Bool => Some(Ty::Bool),
        _ => None,
    }
}

/// `index` as a name or int literal and a constant added to it: `j`,
/// `3`, `j + 1`, `j - 1`. `None` for any other expression.
fn name_plus(index: &Expr) -> Option<(&Expr, i64)> {
    let simple = |e: &Expr| matches!(e.kind, ExprKind::Name(_) | ExprKind::Int(_));
    if simple(index) {
        return Some((index, 0));
    }
    let ExprKind::Binary { op, left, right } = &index.kind else {
        return None;
    };
    let ExprKind::Int(k) = right.kind else {
        return None;
    };
    let plus = match op {
        BinOp::Add => k,
        BinOp::Sub => k.checked_neg()?,
        _ => return None,
    };
    matches!(left.kind, ExprKind::Name(_)).then_some((&**left, plus))
}

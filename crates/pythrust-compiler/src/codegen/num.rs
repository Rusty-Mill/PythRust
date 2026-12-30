//! Numbers: float arithmetic, int `**`, and conversions between ints,
//! floats and strings. What is not a single instruction is a runtime
//! call (`pythrust-rt/src/num.rs`); one that can fail reports a status
//! byte through a stack slot, which picks the runtime error.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, InstBuilder, StackSlotData, StackSlotKind, TrapCode, Value};

use super::{backend, runtime, FnGen, Rt, OVERFLOW};
use crate::diag::Result;
use crate::exc::ExcKind;
use crate::ir::{CmpOp, FloatOp, IntOp, Operand, Ty};
use crate::span::Span;

/// Marks where a message's run-time part goes.
pub(super) const MID: char = '\0';
/// `2**63`, the first float above the `i64` range.
const I64_END: f64 = 9_223_372_036_854_775_808.0;

impl FnGen<'_, '_, '_> {
    pub(super) fn float_op(
        &mut self,
        op: FloatOp,
        a: Operand,
        b: Operand,
        span: Span,
    ) -> Result<Value> {
        let (x, y) = (self.operand(a), self.operand(b));
        let by_zero = match op {
            FloatOp::Add => return Ok(self.b.ins().fadd(x, y)),
            FloatOp::Sub => return Ok(self.b.ins().fsub(x, y)),
            FloatOp::Mul => return Ok(self.b.ins().fmul(x, y)),
            FloatOp::Pow => return self.float_pow(x, y, span),
            FloatOp::Div => "float division by zero",
            FloatOp::IntDiv => "division by zero",
            FloatOp::FloorDiv => "float floor division by zero",
            FloatOp::Mod => "float modulo by zero",
        };
        let zero = self.b.ins().f64const(0.0);
        let is_zero = self.b.ins().fcmp(FloatCC::Equal, y, zero);
        self.raise_if(is_zero, ExcKind::ZeroDivision, by_zero, span)?;
        // Should the raise rejoin, the code after divides by 1.
        let one = self.b.ins().f64const(1.0);
        let y = self.go_on_with(is_zero, one, y);
        match op {
            FloatOp::Div | FloatOp::IntDiv => Ok(self.b.ins().fdiv(x, y)),
            FloatOp::FloorDiv => self.call_rt_value(Rt::FloatFloorDiv, &[x, y]),
            _ => self.call_rt_value(Rt::FloatMod, &[x, y]),
        }
    }

    fn float_pow(&mut self, x: Value, y: Value, span: Span) -> Result<Value> {
        let (r, status) = self.with_status(Rt::FloatPow, &[x, y])?;
        let failures = [
            "ZeroDivisionError: 0.0 cannot be raised to a negative power",
            "ValueError: negative number cannot be raised to a fractional power",
            "OverflowError: numerical result out of range",
        ];
        for (code, message) in (1..).zip(failures) {
            self.fail_on(status, code, span, message)?;
        }
        Ok(r)
    }

    pub(super) fn int_pow(&mut self, a: Operand, b: Operand, span: Span) -> Result<Value> {
        let (x, y) = (self.operand(a), self.operand(b));
        let (r, status) = self.with_status(Rt::IntPow, &[x, y])?;
        self.fail_on(status, 1, span, OVERFLOW)?;
        let negative = self.b.ins().icmp_imm_s(IntCC::Equal, status, 2);
        let message = "ValueError: negative exponent in int ** int; use a float base, e.g. \0";
        self.fail_mid_if(negative, span, message, |g| {
            g.call_rt_value(Rt::PowHint, &[x, y])
        })?;
        Ok(r)
    }

    /// An `Int` or `Bool` as a float.
    pub(super) fn int_as_float(&mut self, a: Operand) -> Value {
        let v = self.operand(a);
        let v = match self.func.ty(a) {
            Ty::Bool => self.b.ins().uextend(types::I64, v),
            _ => v,
        };
        self.b.ins().fcvt_from_sint(types::F64, v)
    }

    pub(super) fn float_to_int(&mut self, a: Operand, span: Span) -> Result<Value> {
        let f = self.operand(a);
        let nan = self.b.ins().fcmp(FloatCC::Unordered, f, f);
        self.fail_if(nan, span, "ValueError: cannot convert float NaN to integer")?;
        let (lo, hi) = (
            self.b.ins().f64const(-I64_END),
            self.b.ins().f64const(I64_END),
        );
        let below = self.b.ins().fcmp(FloatCC::LessThan, f, lo);
        let above = self.b.ins().fcmp(FloatCC::GreaterThanOrEqual, f, hi);
        let out = self.b.ins().bor(below, above);
        self.fail_if(
            out,
            span,
            "OverflowError: float too large to convert to int",
        )?;
        Ok(self.b.ins().fcvt_to_sint(types::I64, f))
    }

    pub(super) fn parse_float(&mut self, s: Operand, span: Span) -> Result<Value> {
        let text = self.operand(s);
        let (r, status) = self.with_status(Rt::FloatParse, &[text])?;
        let bad = self.b.ins().icmp_imm_s(IntCC::Equal, status, 1);
        self.raise_value_if(bad, text, "could not convert string to float: ", span)?;
        Ok(r)
    }

    pub(super) fn parse_int(&mut self, s: Operand, span: Span) -> Result<Value> {
        let text = self.operand(s);
        let (r, status) = self.with_status(Rt::IntParse, &[text])?;
        let bad = self.b.ins().icmp_imm_s(IntCC::Equal, status, 1);
        let prefix = "invalid literal for int() with base 10: ";
        self.raise_value_if(bad, text, prefix, span)?;
        self.fail_on(status, 2, span, "OverflowError: int too large for i64")?;
        Ok(r)
    }

    /// Calls `rt` with `args` and a pointer to a fresh status byte, giving
    /// the result and the status.
    pub(super) fn with_status(&mut self, rt: Rt, args: &[Value]) -> Result<(Value, Value)> {
        let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 1, 0);
        let slot = self.b.create_sized_stack_slot(data);
        let addr = self.b.ins().stack_addr(self.cg.ptr, slot, 0);
        let args: Vec<Value> = args.iter().copied().chain([addr]).collect();
        let r = self.call_rt_value(rt, &args)?;
        let status = self.b.ins().stack_load(self.cg.ptr, types::I8, slot, 0);
        Ok((r, status))
    }

    pub(super) fn fail_on(
        &mut self,
        status: Value,
        code: i64,
        span: Span,
        message: &str,
    ) -> Result<()> {
        let hit = self.b.ins().icmp_imm_s(IntCC::Equal, status, code);
        self.fail_if(hit, span, message)
    }

    /// Like `fail_if`, for a `message` with a [`MID`] that `mid` fills at
    /// run time with a new string. The rest is rendered now.
    pub(super) fn fail_mid_if(
        &mut self,
        cond: Value,
        span: Span,
        message: &str,
        mid: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<()> {
        let text = (self.cg.render)(&runtime(span, message));
        let Some((head, tail)) = text.split_once(MID) else {
            return Err(backend(format!("no run-time part in `{message}`")));
        };
        let (head, tail) = (head.to_string(), tail.to_string());
        let (fail, ok) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(fail);
        self.b.ins().brif(cond, fail, &[], ok, &[]);
        self.b.switch_to_block(fail);
        let mid = mid(self)?;
        let (head, head_len) = self.data(head)?;
        let (tail, tail_len) = self.data(tail)?;
        self.call_rt(Rt::FailMid, &[head, head_len, mid, tail, tail_len]);
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.b.switch_to_block(ok);
        Ok(())
    }
}

/// The other operand and the literal of a checked `+`, `-` or `*` with
/// one int literal: `x + c`, `c + x`, `x - c`, `x * c` or `c * x`.
pub(super) fn literal(op: IntOp, a: Operand, b: Operand) -> Option<(Operand, i64)> {
    match (op, a, b) {
        (_, Operand::Int(_), Operand::Int(_)) => None,
        (IntOp::Add | IntOp::Sub | IntOp::Mul, x, Operand::Int(c))
        | (IntOp::Add | IntOp::Mul, Operand::Int(c), x) => Some((x, c)),
        _ => None,
    }
}

/// The values of `x`, lowest and highest, for which `x op c` does not
/// overflow an `i64`; `op` is `+`, `-` or `*`.
fn in_range(op: IntOp, c: i64) -> (i64, i64) {
    let (min, max) = (i64::MIN, i64::MAX);
    match (op, c) {
        (IntOp::Add, 0..) => (min, max - c),
        (IntOp::Add, _) => (min - c, max),
        // `max + c` is -1 for `c == min`: only a negative `x` fits.
        (IntOp::Sub, 0..) => (min + c, max),
        (IntOp::Sub, _) => (min, max + c),
        (_, 0) => (min, max),
        // `min / -1` overflows; only `min` itself does not negate.
        (_, -1) => (min + 1, max),
        // Truncating division rounds each bound toward the range.
        (_, 1..) => (min / c, max / c),
        _ => (max / c, min / c),
    }
}

impl FnGen<'_, '_, '_> {
    /// `x op c` for `+`, `-` or `*` and an int literal `c`, checked as
    /// [`FnGen::int_op`] checks it: overflow is fatal. Which `x`
    /// overflow is known now, so the test is a comparison of `x` with
    /// constants and the operation itself is the plain wrapping one,
    /// instead of a flag read back from the operation.
    pub(super) fn int_literal_op(
        &mut self,
        op: IntOp,
        x: Operand,
        c: i64,
        span: Span,
    ) -> Result<Value> {
        let x = self.operand(x);
        let (lo, hi) = in_range(op, c);
        let overflow = match (lo, hi) {
            (i64::MIN, i64::MAX) => None,
            (i64::MIN, _) => Some(self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, x, hi)),
            (_, i64::MAX) => Some(self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, lo)),
            _ => {
                // `lo <= x <= hi` as one unsigned test of `x - lo`.
                let width = self.b.ins().iconst(types::I64, hi.wrapping_sub(lo));
                let from_lo = self.b.ins().iadd_imm_s(x, lo.wrapping_neg());
                let out = self
                    .b
                    .ins()
                    .icmp(IntCC::UnsignedGreaterThan, from_lo, width);
                Some(out)
            }
        };
        if let Some(overflow) = overflow {
            self.fail_if(overflow, span, OVERFLOW)?;
        }
        // `x * 3`, `* 5` and `* 9` as `x + (x << k)`: one address
        // computation where a multiply takes three cycles.
        if let (IntOp::Mul, 3 | 5 | 9) = (op, c) {
            let scaled = self
                .b
                .ins()
                .ishl_imm_s(x, i64::from((c - 1).trailing_zeros()));
            return Ok(self.b.ins().iadd(x, scaled));
        }
        let c = match op {
            IntOp::Sub => c.wrapping_neg(),
            _ => c,
        };
        let c = self.b.ins().iconst(types::I64, c);
        Ok(match op {
            IntOp::Mul => self.b.ins().imul(x, c),
            _ => self.b.ins().iadd(x, c),
        })
    }
}

/// Python's float comparisons: false with a NaN, but for `!=`.
pub(super) fn float_cc(op: CmpOp) -> FloatCC {
    match op {
        CmpOp::Eq => FloatCC::Equal,
        CmpOp::Ne => FloatCC::NotEqual,
        CmpOp::Lt => FloatCC::LessThan,
        CmpOp::Le => FloatCC::LessThanOrEqual,
        CmpOp::Gt => FloatCC::GreaterThan,
        CmpOp::Ge => FloatCC::GreaterThanOrEqual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The range test agrees with checked arithmetic at every boundary.
    #[test]
    fn the_literal_range_is_exactly_where_checked_arithmetic_succeeds() {
        let edges = [
            i64::MIN,
            i64::MIN + 1,
            -3,
            -2,
            -1,
            0,
            1,
            2,
            3,
            i64::MAX - 1,
            i64::MAX,
        ];
        let near = |v: i64| [v.wrapping_sub(1), v, v.wrapping_add(1)];
        let ops = [IntOp::Add, IntOp::Sub, IntOp::Mul];
        for (op, c) in ops.into_iter().flat_map(|op| edges.map(|c| (op, c))) {
            let (lo, hi) = in_range(op, c);
            let quotients = [i64::MAX.checked_div(c), i64::MIN.checked_div(c)];
            let xs = edges
                .into_iter()
                .chain(near(lo))
                .chain(near(hi))
                .chain(quotients.into_iter().flatten().flat_map(near));
            for x in xs {
                let checked = match op {
                    IntOp::Add => x.checked_add(c),
                    IntOp::Sub => x.checked_sub(c),
                    _ => x.checked_mul(c),
                };
                assert_eq!((lo..=hi).contains(&x), checked.is_some(), "{x} {op:?} {c}");
            }
        }
    }

    #[test]
    fn a_literal_is_taken_from_either_side_but_not_subtracted_from() {
        let (x, c) = (Operand::Local(crate::ir::LocalId(0)), Operand::Int(7));
        assert_eq!(literal(IntOp::Add, c, x), Some((x, 7)));
        assert_eq!(literal(IntOp::Mul, x, c), Some((x, 7)));
        assert_eq!(literal(IntOp::Sub, x, c), Some((x, 7)));
        assert_eq!(literal(IntOp::Sub, c, x), None);
        assert_eq!(literal(IntOp::FloorDiv, x, c), None);
        assert_eq!(literal(IntOp::Add, c, c), None);
    }
}

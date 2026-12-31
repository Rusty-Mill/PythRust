//! Lists and tuples: runtime objects (`pythrust-rt/src/seq.rs`) whose
//! 64-bit slots a descriptor types. Values cross into slots here: a
//! float as its bits, a bool or `None` widened, a pointer as is.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, InstBuilder, MemFlagsData, Value};
use cranelift_frontend::FunctionBuilder;

use super::{backend, FnGen, Rt};
use crate::diag::Result;
use crate::exc::ExcKind;
use crate::ir::{self, CmpOp, Compound, LocalId, Operand, Rvalue, Ty, TypeId, View};
use crate::span::Span;

pub(super) const LIST_INDEX: &str = "list index out of range";
pub(super) const LIST_STORE: &str = "list assignment index out of range";
const RANGE_INDEX: &str = "range object index out of range";
const STR_INDEX: &str = "string index out of range";

impl FnGen<'_, '_, '_> {
    /// A new sequence of type `ty` holding `items`.
    pub(super) fn new_seq(&mut self, ty: Ty, items: &[Operand]) -> Result<Value> {
        let (desc, len) = self.descriptor(ty)?;
        let cap = self.b.ins().iconst(types::I64, items.len() as i64);
        let s = self.call_rt_value(Rt::SeqNew, &[desc, len, cap])?;
        if let Ty::Dict(_) = ty {
            for pair in items.chunks(2) {
                let slots: Vec<Value> = pair.iter().map(|op| self.slot(*op)).collect();
                self.call_rt(Rt::DictSet, &[&[s], &slots[..]].concat());
            }
            return Ok(s);
        }
        let fields = match ty {
            Ty::Tuple(_) => ir::parts(self.types, ty),
            _ => Vec::new(),
        };
        for (k, item) in items.iter().enumerate() {
            let push = match ty {
                Ty::Set(_) => Rt::SetAdd,
                _ => self.push_of(ty, k),
            };
            let v = self.slot(*item);
            // A tuple's counted field is pushed by its own type.
            match fields.get(k) {
                Some(field) if matches!(push, Rt::SeqPush) => {
                    let (desc, len) = self.descriptor(*field)?;
                    self.call_rt(Rt::FieldPush, &[s, v, desc, len]);
                }
                _ => _ = self.call_rt(push, &[s, v]),
            }
        }
        Ok(s)
    }

    /// The runtime's push for slot `k` of a sequence of type `ty`: the
    /// plain one where the slot holds a number, a bool or `None`, which
    /// the runtime neither counts nor marks.
    pub(super) fn push_of(&self, ty: Ty, k: usize) -> Rt {
        match self.plain_slot(ty, k) {
            true => Rt::SeqPushPlain,
            false => Rt::SeqPush,
        }
    }

    /// Whether slot `k` of a list, tuple, record or object of type `ty`
    /// holds a number, a bool or `None`.
    pub(super) fn plain_slot(&self, ty: Ty, k: usize) -> bool {
        let parts = ir::parts(self.types, ty);
        let slot = match ty {
            Ty::List(_) => parts.first(),
            Ty::Tuple(_) | Ty::Record(_) | Ty::Obj(_) => parts.get(k),
            _ => None,
        };
        matches!(slot, Some(Ty::Int | Ty::Float | Ty::Bool | Ty::None))
    }

    /// A new object of type `ty`: its slots null until `__init__` stores
    /// them (D145, D150).
    pub(super) fn new_obj(&mut self, ty: Ty) -> Result<Value> {
        let (desc, len) = self.descriptor(ty)?;
        let n = ir::parts(self.types, ty).len();
        let n = self.b.ins().iconst(types::I64, n as i64);
        self.call_rt_value(Rt::ObjNew, &[desc, len, n])
    }

    /// The descriptor of `ty` as read-only data: its address and length.
    pub(super) fn descriptor(&mut self, ty: Ty) -> Result<(Value, Value)> {
        let mut text = String::new();
        descriptor(self.types, ty, &mut text)?;
        self.data(text)
    }

    /// `d[k]` of a dict holding `k`, into `dest`.
    pub(super) fn dict_get(&mut self, d: Operand, k: Operand, dest: LocalId) -> Result<Value> {
        let (d, k) = (self.operand(d), self.slot(k));
        let (v, _) = self.with_status(Rt::DictGet, &[d, k])?;
        Ok(self.unslot(v, self.func.locals[dest.0]))
    }

    /// Part `part` of entry `i` of dict or set `t`, into `dest`.
    pub(super) fn entry(
        &mut self,
        t: Operand,
        i: Operand,
        part: usize,
        dest: LocalId,
    ) -> Result<Value> {
        let (t, i) = (self.operand(t), self.operand(i));
        let part = self.b.ins().iconst(types::I64, part as i64);
        let v = self.call_rt_value(Rt::TableEntry, &[t, i, part])?;
        Ok(self.unslot(v, self.func.locals[dest.0]))
    }

    /// A new view of type `ty` of dict `d`.
    pub(super) fn view(&mut self, d: Operand, ty: Ty) -> Result<Value> {
        let d = self.operand(d);
        let (desc, len) = self.descriptor(ty)?;
        self.call_rt_value(Rt::ViewNew, &[d, desc, len])
    }

    /// `list(x)` of a dict, set or view: a new list of type `ty`.
    pub(super) fn list_of(&mut self, x: Operand, ty: Ty) -> Result<Value> {
        let x = self.operand(x);
        let (desc, len) = self.descriptor(ty)?;
        self.call_rt_value(Rt::ListOf, &[x, desc, len])
    }

    /// `op` as a slot.
    pub(super) fn slot(&mut self, op: Operand) -> Value {
        let v = self.operand(op);
        to_slot(&mut self.b, v)
    }

    /// A slot as a value of `ty`.
    pub(super) fn unslot(&mut self, v: Value, ty: Ty) -> Value {
        let want = self.cg.clif_ty(ty);
        from_slot(&mut self.b, v, want)
    }

    /// `s[i]` on a list, into `dest`, by `get`: [`Rt::SeqGet`], or
    /// [`Rt::SeqGetHeld`] under a loop's hold.
    pub(super) fn item(
        &mut self,
        get: Rt,
        s: Operand,
        i: Operand,
        dest: LocalId,
        span: Span,
    ) -> Result<Value> {
        // Only ordinary accesses to the monomorphic list[int] type select
        // the typed entry. Holds and every other descriptor keep their path.
        let get = match self.typed_list(s) {
            Some((typed, _)) if matches!(get, Rt::SeqGet) => typed,
            _ => get,
        };
        let (s, i) = (self.operand(s), self.operand(i));
        let (v, status) = self.with_status(get, &[s, i])?;
        self.raise_on(status, ExcKind::Index, LIST_INDEX, span)?;
        Ok(self.unslot(v, self.func.locals[dest.0]))
    }

    /// `list[row][item + plus]` ([`Rvalue::Index2`]) into `dest`, by one
    /// call. Its status says which of the three steps failed, each
    /// reported where the step it stands for reported it.
    pub(super) fn item2(&mut self, read: &Rvalue, dest: LocalId, span: Span) -> Result<Value> {
        let Rvalue::Index2 {
            list,
            row,
            item,
            plus,
            spans: [row_span, sum_span],
        } = read
        else {
            return Err(backend("a two-index read of another form".to_string()));
        };
        let plus = self.b.ins().iconst(types::I64, *plus);
        let args = [
            self.operand(*list),
            self.operand(*row),
            self.operand(*item),
            plus,
        ];
        let (v, status) = self.with_status(Rt::SeqGet2, &args)?;
        let overflow = self.b.ins().icmp_imm_s(IntCC::Equal, status, 3);
        self.fail_if(overflow, *sum_span, super::OVERFLOW)?;
        self.raise_on(status, ExcKind::Index, LIST_INDEX, *row_span)?;
        let past = self.b.ins().icmp_imm_s(IntCC::Equal, status, 2);
        self.raise_if(past, ExcKind::Index, LIST_INDEX, span)?;
        Ok(self.unslot(v, self.func.locals[dest.0]))
    }

    /// `s[i]` under a loop's hold `s`, into `dest`, where `get` reads it
    /// with a status ([`Rt::SeqGetHeld`], counted, or
    /// [`Rt::SeqItemHeld`], borrowed). The loop takes its hold's length
    /// once, and it cannot change under the hold, so an `i` from 0 up to it is in
    /// range and is read by the call that reports no status: the loop's
    /// own read at every step. Any other `i`, negative or past the end,
    /// takes `get`, which resolves or raises as it always did. The
    /// runtime checks the index either way.
    pub(super) fn held_item(
        &mut self,
        get: Rt,
        s: Operand,
        i: Operand,
        dest: LocalId,
        span: Span,
    ) -> Result<Value> {
        let vars = match s {
            Operand::Local(l) => self.held_vars.get(&l).copied(),
            _ => None,
        };
        let Some([len, met]) = vars else {
            return self.item(get, s, i, dest, span);
        };
        // A number, bool or `None` owns no reference to count.
        let plain = matches!(self.func.ty(s), Ty::Held(id) if self.plain_list(id));
        let at = match get {
            Rt::SeqGetHeld if !plain => Rt::SeqGetAtHeld,
            _ => Rt::SeqItemAtHeld,
        };
        let (s, i) = (self.operand(s), self.operand(i));
        let len = self.b.use_var(len);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
        let (near, far, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(far);
        self.b.ins().brif(inside, near, &[], far, &[]);
        self.b.switch_to_block(near);
        let v = self.call_rt_value(at, &[s, i])?;
        self.b.def_var(met, v);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(far);
        let (v, status) = self.with_status(get, &[s, i])?;
        self.raise_on(status, ExcKind::Index, LIST_INDEX, span)?;
        self.b.def_var(met, v);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        let v = self.b.use_var(met);
        Ok(self.unslot(v, self.func.locals[dest.0]))
    }

    /// Whether `types[id]` is a list of numbers, bools or `None`.
    fn plain_list(&self, id: TypeId) -> bool {
        matches!(
            self.types.get(id.0),
            Some(Compound::List(Ty::Int | Ty::Float | Ty::Bool | Ty::None))
        )
    }

    /// Field `k` of tuple `t`, into `dest`. Lowering checked the range.
    pub(super) fn field(&mut self, t: Operand, k: usize, dest: LocalId) -> Result<Value> {
        let owner = self.func.ty(t);
        let plain = self.plain_slot(owner, k);
        // A tuple's, record's or object's field has a type of its own to
        // name; a range's or a box's slot is read by its owner's.
        let own = match owner {
            Ty::Tuple(_) | Ty::Record(_) | Ty::Obj(_) => {
                ir::parts(self.types, owner).get(k).copied()
            }
            _ => None,
        };
        let t = self.operand(t);
        let at = self.b.ins().iconst(types::I64, k as i64);
        let v = match (plain, own) {
            (true, _) => self.call_rt_value(Rt::SeqGetPlain, &[t, at])?,
            (false, Some(field)) => {
                let (desc, len) = self.descriptor(field)?;
                self.call_rt_value(Rt::FieldGet, &[t, at, desc, len])?
            }
            (false, None) => self.with_status(Rt::SeqGet, &[t, at])?.0,
        };
        Ok(self.unslot(v, self.func.locals[dest.0]))
    }

    /// `r[i]` of range `r`.
    pub(super) fn range_item(&mut self, r: Operand, i: Operand, span: Span) -> Result<Value> {
        let (r, i) = (self.operand(r), self.operand(i));
        let (v, status) = self.with_status(Rt::RangeGet, &[r, i])?;
        self.raise_on(status, ExcKind::Index, RANGE_INDEX, span)?;
        Ok(v)
    }

    /// `s[i]` of string `s`: a new one-char string, or null when it
    /// raises.
    pub(super) fn str_item(&mut self, s: Operand, i: Operand, span: Span) -> Result<Value> {
        let (s, i) = (self.operand(s), self.operand(i));
        let c = self.call_rt_value(Rt::StrIndex, &[s, i])?;
        let null = self.b.ins().icmp_imm_s(IntCC::Equal, c, 0);
        self.raise_if(null, ExcKind::Index, STR_INDEX, span)?;
        Ok(c)
    }

    /// `x in r` of range `r` and a number `x`.
    pub(super) fn range_contains(&mut self, r: Operand, x: Operand) -> Result<Value> {
        let r = self.operand(r);
        let (rt, x) = match self.func.ty(x) {
            Ty::Float => (Rt::RangeContainsFloat, self.operand(x)),
            _ => (Rt::RangeContains, self.slot(x)),
        };
        self.call_rt_value(rt, &[r, x])
    }

    pub(super) fn set_item(
        &mut self,
        list: Operand,
        index: Operand,
        value: Operand,
        span: Span,
    ) -> Result<()> {
        let (s, i, v) = (self.operand(list), self.operand(index), self.slot(value));
        let set = self.typed_list(list).map_or(Rt::ListSet, |(_, set)| set);
        let status = self.call_rt_value(set, &[s, i, v])?;
        self.raise_on(status, ExcKind::Index, LIST_STORE, span)
    }

    /// The typed read and write of list `op`, when the lowered type,
    /// never an annotation or result-type guess, proves that every slot
    /// is a number or a bool with no owned/reachable heap value: the
    /// integer entries for `list[int]`, the plain ones for `list[float]`
    /// and `list[bool]`.
    fn typed_list(&self, op: Operand) -> Option<(Rt, Rt)> {
        let Ty::List(id) = self.func.ty(op) else {
            return None;
        };
        match self.types.get(id.0) {
            Some(Compound::List(Ty::Int)) => Some((Rt::IntListGet, Rt::IntListSet)),
            Some(Compound::List(Ty::Float | Ty::Bool)) => {
                Some((Rt::PlainListGet, Rt::PlainListSet))
            }
            _ => None,
        }
    }

    /// Raises `kind` holding `message` when a runtime call's status is 1.
    fn raise_on(&mut self, status: Value, kind: ExcKind, message: &str, span: Span) -> Result<()> {
        let hit = self.b.ins().icmp_imm_s(IntCC::Equal, status, 1);
        self.raise_if(hit, kind, message, span)
    }

    /// Lexicographic `a op b`; an unordered pair (a NaN decides) is false
    /// but for `!=`.
    pub(super) fn seq_cmp(&mut self, op: CmpOp, a: Operand, b: Operand) -> Result<Value> {
        let (a, b) = (self.operand(a), self.operand(b));
        if let CmpOp::Eq | CmpOp::Ne = op {
            let eq = self.call_rt_value(Rt::SeqEq, &[a, b])?;
            let cc = match op {
                CmpOp::Eq => IntCC::NotEqual,
                _ => IntCC::Equal,
            };
            return Ok(self.b.ins().icmp_imm_s(cc, eq, 0));
        }
        // -1, 0 or 1 ordered, 2 unordered.
        let order = self.call_rt_value(Rt::SeqCmp, &[a, b])?;
        let (cc, k) = match op {
            CmpOp::Lt => (IntCC::Equal, -1),
            CmpOp::Le => (IntCC::SignedLessThanOrEqual, 0),
            CmpOp::Gt => (IntCC::Equal, 1),
            _ => (IntCC::UnsignedLessThanOrEqual, 1),
        };
        Ok(self.b.ins().icmp_imm_s(cc, order, k))
    }
}

/// `v` as a 64-bit slot: a float as its bits, a narrower int widened.
pub(super) fn to_slot(b: &mut FunctionBuilder, v: Value) -> Value {
    match b.func.dfg.value_type(v) {
        types::I64 => v,
        types::F64 => b.ins().bitcast(types::I64, MemFlagsData::new(), v),
        _ => b.ins().uextend(types::I64, v),
    }
}

/// Slot `v` as a value of Cranelift type `want`.
pub(super) fn from_slot(b: &mut FunctionBuilder, v: Value, want: types::Type) -> Value {
    match want {
        types::I64 => v,
        types::F64 => b.ins().bitcast(types::F64, MemFlagsData::new(), v),
        _ => b.ins().ireduce(want, v),
    }
}

/// Appends the runtime descriptor of `ty`: see `pythrust-rt/src/seq.rs`.
pub(super) fn descriptor(types: &[Compound], ty: Ty, out: &mut String) -> Result<()> {
    descriptor_in(types, ty, &mut Vec::new(), out)
}

/// [`descriptor`] inside the records `path` is already describing: one
/// of them met again is a back-reference to it (D174), so a recursive
/// record's descriptor is finite.
fn descriptor_in(
    types: &[Compound],
    ty: Ty,
    path: &mut Vec<TypeId>,
    out: &mut String,
) -> Result<()> {
    let code = match ty {
        Ty::Int => 'i',
        Ty::Float => 'f',
        Ty::Bool => 'b',
        Ty::None => 'n',
        Ty::Str => 's',
        Ty::Range => 'r',
        Ty::Exc => 'x',
        Ty::Bytes | Ty::File(_) | Ty::Pattern | Ty::Match => 'y',
        Ty::Future => 'u',
        Ty::Exec => return Err(backend("an executor in a value".to_string())),
        // A function value describes itself (D207).
        Ty::Fn(_) => 'F',
        // A box describes itself too ([`FnGen::boxed`]).
        Ty::Dyn => 'a',
        // A list of futures ([`Ty::Results`]).
        Ty::Results => {
            out.push_str("lu");
            return Ok(());
        }
        Ty::List(id)
        | Ty::Held(id)
        | Ty::Tuple(id)
        | Ty::Record(id)
        | Ty::Obj(id)
        | Ty::Opt(id)
        | Ty::Dict(id)
        | Ty::Set(id)
        | Ty::View(id) => {
            let compound = types
                .get(id.0)
                .ok_or_else(|| backend("an unknown sequence type".to_string()))?;
            if let (Ty::Record(n) | Ty::Obj(n), true) = (ty, path.contains(&id)) {
                // `&` where the type can close a reference cycle, which
                // makes its sequences collector candidates (D175).
                out.push(if ir::self_reaching(types, ty).is_some() {
                    '&'
                } else {
                    '^'
                });
                out.push(byte(n.0 & 127, "a record number")?);
                out.push(byte(n.0 >> 7, "over 16384 types")?);
                return Ok(());
            }
            let on_path = matches!(ty, Ty::Record(_) | Ty::Obj(_));
            if on_path {
                path.push(id);
            }
            compound_descriptor(types, compound, path, out)?;
            if on_path {
                path.pop();
            }
            // A plain class's descriptor ends with its number, which finds
            // its registered `__repr__` (two 7-bit bytes).
            if let (Ty::Obj(id), Compound::Object { plain: true, .. }) = (ty, compound) {
                out.push(byte(id.0 & 127, "a class number")?);
                out.push(byte(id.0 >> 7, "over 16384 types")?);
            }
            return Ok(());
        }
    };
    out.push(code);
    Ok(())
}

/// The full descriptor of each record or class that can hold its own type, by its
/// number: what a back-reference to it resolves to (D174).
pub(super) fn recursive_descriptors(types: &[Compound]) -> Result<Vec<(u16, String)>> {
    let mut out = Vec::new();
    for (i, c) in types.iter().enumerate() {
        let ty = match c {
            Compound::Record { .. } => Ty::Record(TypeId(i)),
            Compound::Object { .. } => Ty::Obj(TypeId(i)),
            _ => continue,
        };
        let reaches = ir::parts(types, ty).into_iter();
        if !reaches
            .flat_map(|p| ir::reachable(types, p))
            .any(|t| t == ty)
        {
            continue;
        }
        let id = u16::try_from(i)
            .ok()
            .filter(|n| *n < 1 << 14)
            .ok_or_else(|| backend("over 16384 types".to_string()))?;
        let mut text = String::new();
        descriptor(types, ty, &mut text)?;
        out.push((id, text));
    }
    Ok(out)
}

/// `n` as one ASCII byte, so a descriptor stays a `String`; else the
/// backend error `what`.
pub(super) fn byte(n: usize, what: &str) -> Result<char> {
    let n = u8::try_from(n)
        .ok()
        .filter(u8::is_ascii)
        .ok_or_else(|| backend(what.to_string()))?;
    Ok(char::from(n))
}

/// `name` as a runtime descriptor holds one: its length in bytes as one
/// byte, then its UTF-8 bytes; the backend error `what` past 127 bytes.
pub(super) fn push_name(name: &str, what: &str, out: &mut String) -> Result<()> {
    out.push(byte(name.len(), what)?);
    out.push_str(name);
    Ok(())
}

fn compound_descriptor(
    types: &[Compound],
    c: &Compound,
    path: &mut Vec<TypeId>,
    out: &mut String,
) -> Result<()> {
    match c {
        Compound::Fn(..) => Err(super::unsupported("a function value in a container yet")),
        Compound::List(elem) => {
            out.push('l');
            descriptor_in(types, *elem, path, out)
        }
        Compound::Tuple(fields) => {
            out.push('t');
            out.push(byte(fields.len(), "a tuple of over 127 fields")?);
            fields
                .iter()
                .try_for_each(|f| descriptor_in(types, *f, path, out))
        }
        Compound::Record {
            shown,
            names,
            fields,
            ..
        }
        | Compound::Object {
            shown,
            names,
            fields,
            ..
        } => {
            out.push(match c {
                Compound::Object { plain: true, .. } => 'p',
                Compound::Object { .. } => 'm',
                _ => 'c',
            });
            out.push(byte(fields.len(), "a record of over 127 fields")?);
            fields
                .iter()
                .try_for_each(|f| descriptor_in(types, *f, path, out))?;
            // Field names last first, the order the runtime prints them in.
            let what = "a record or field name of over 127 bytes";
            std::iter::once(shown)
                .chain(names.iter().rev())
                .try_for_each(|name| push_name(name, what, out))
        }
        Compound::Opt(present) => {
            out.push('o');
            descriptor_in(types, *present, path, out)
        }
        Compound::Dict(key, value) => {
            out.push('d');
            descriptor_in(types, *key, path, out)?;
            descriptor_in(types, *value, path, out)
        }
        Compound::Set(elem) => {
            out.push('e');
            descriptor_in(types, *elem, path, out)
        }
        Compound::View(view, item) => {
            out.push('v');
            out.push(match view {
                View::Keys => 'k',
                View::Values => 'v',
                View::Items => 'i',
            });
            descriptor_in(types, *item, path, out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::TypeId;

    #[test]
    fn descriptors_nest_lists_and_tuples() {
        let types = vec![
            Compound::List(Ty::Float),
            Compound::Tuple(vec![Ty::Str, Ty::List(TypeId(0)), Ty::Bool]),
            Compound::List(Ty::Tuple(TypeId(1))),
        ];
        let mut out = String::new();
        descriptor(&types, Ty::List(TypeId(2)), &mut out).expect("descriptor");
        assert_eq!(out, "lt\u{3}slfb");
    }

    /// `pythrust_rt::abi` builds the `list[str]` a Rust binding returns
    /// with this descriptor, fixed there (`LIST_STR`).
    #[test]
    fn a_str_list_is_ls_as_the_runtime_assumes() {
        let mut out = String::new();
        descriptor(&[Compound::List(Ty::Str)], Ty::List(TypeId(0)), &mut out).expect("descriptor");
        assert_eq!(out, "ls");
    }

    #[test]
    fn optional_descriptors_name_their_present_type() {
        let types = vec![Compound::Opt(Ty::Int), Compound::List(Ty::Opt(TypeId(0)))];
        let mut out = String::new();
        descriptor(&types, Ty::List(TypeId(1)), &mut out).expect("descriptor");
        assert_eq!(out, "loi");
    }

    #[test]
    fn record_descriptors_name_the_record_and_its_fields() {
        let record = |shown: &str| Compound::Record {
            name: "geo.P".to_string(),
            shown: shown.to_string(),
            names: vec!["x".to_string(), "tags".to_string()],
            fields: vec![Ty::Int, Ty::List(TypeId(0))],
        };
        let types = vec![Compound::List(Ty::Str), record("Pé")];
        let mut out = String::new();
        descriptor(&types, Ty::Record(TypeId(1)), &mut out).expect("descriptor");
        assert_eq!(out, "c\u{2}ils\u{3}Pé\u{4}tags\u{1}x");
        let long = vec![Compound::List(Ty::Str), record(&"P".repeat(128))];
        assert!(descriptor(&long, Ty::Record(TypeId(1)), &mut String::new()).is_err());
    }

    #[test]
    fn object_descriptors_tell_dataclasses_from_plain_classes() {
        let object = |plain: bool| Compound::Object {
            name: "geo.P".to_string(),
            shown: "P".to_string(),
            plain,
            names: vec!["x".to_string()],
            fields: vec![Ty::Int],
        };
        for (plain, code) in [(false, "m"), (true, "p")] {
            let mut out = String::new();
            descriptor(&[object(plain)], Ty::Obj(TypeId(0)), &mut out).expect("descriptor");
            let class = if plain { "\0\0" } else { "" };
            assert_eq!(out, format!("{code}\u{1}i\u{1}P\u{1}x{class}"));
        }
    }

    #[test]
    fn a_record_that_holds_its_own_type_has_a_finite_descriptor() {
        // type 0: Link(value: str, nxt: Link | None); type 1: the optional.
        let types = vec![
            Compound::Record {
                name: "m.Link".to_string(),
                shown: "Link".to_string(),
                names: vec!["value".to_string(), "nxt".to_string()],
                fields: vec![Ty::Str, Ty::Opt(TypeId(1))],
            },
            Compound::Opt(Ty::Record(TypeId(0))),
        ];
        let mut out = String::new();
        descriptor(&types, Ty::Record(TypeId(0)), &mut out).expect("descriptor");
        assert_eq!(out, "c\u{2}so^\0\0\u{4}Link\u{3}nxt\u{5}value");
        let found = recursive_descriptors(&types).expect("recursive");
        assert_eq!(found, vec![(0, out)]);
    }

    #[test]
    fn a_class_that_can_reach_itself_has_a_cyclic_back_reference() {
        // type 0: Node(next: Node | None), an object; type 1: the optional.
        let types = vec![
            Compound::Object {
                name: "m.Node".to_string(),
                shown: "Node".to_string(),
                names: vec!["next".to_string()],
                fields: vec![Ty::Opt(TypeId(1))],
                plain: false,
            },
            Compound::Opt(Ty::Obj(TypeId(0))),
        ];
        let mut out = String::new();
        descriptor(&types, Ty::Obj(TypeId(0)), &mut out).expect("descriptor");
        assert_eq!(out, "m\u{1}o&\0\0\u{4}Node\u{4}next");
        let found = recursive_descriptors(&types).expect("recursive");
        assert_eq!(found, vec![(0, out)]);
    }

    #[test]
    fn tuples_past_a_byte_of_fields_are_refused() {
        let types = vec![Compound::Tuple(vec![Ty::Int; 128])];
        let mut out = String::new();
        assert!(descriptor(&types, Ty::Tuple(TypeId(0)), &mut out).is_err());
    }
}

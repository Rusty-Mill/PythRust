//! Types as inference produces them.

use std::fmt;

use crate::stdlib::Kind;

/// An inference variable. Unresolved ones left in the output are generic
/// (or unconstrained, such as the element type of a never-filled `[]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypeVar(pub usize);

/// A phase-2 value type. Spelled as in Python annotations.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    Int,
    Float,
    Str,
    Bool,
    None,
    /// What `range(...)` returns: iterates, indexes and sizes as ints.
    Range,
    List(Box<Type>),
    /// `dict[K, V]`: insertion-ordered, keyed by a hashable `K`.
    Dict(Box<Type>, Box<Type>),
    /// `set[T]`: insertion-ordered, of a hashable `T`.
    Set(Box<Type>),
    /// What `d.keys()`, `d.values()` or `d.items()` returns, with the
    /// type its iteration yields: the key, the value, or a `(key,
    /// value)` tuple for `items`.
    View(View, Box<Type>),
    /// Fixed length, positionally typed.
    Tuple(Vec<Type>),
    /// `T | None`. `T` is never `None` or itself optional.
    Optional(Box<Type>),
    /// A builtin exception value (`ValueError("bad")`), whichever its
    /// name: one type, so `except ValueError as e` and `except IndexError
    /// as e` can share `e`.
    Exception,
    /// Immutable bytes, as `f.read()` returns (M6a).
    Bytes,
    /// `re.Pattern` (D251): a compiled pattern.
    Pattern,
    /// `re.Match` (D251): one match of a pattern in a text.
    Match,
    /// What `open(p, mode)` returns (D91, D99): whether it is written,
    /// and what it reads or writes, `str` or `bytes`, which together are
    /// its [`Kind`]. The methods it has depend on it (D92). The data is a
    /// type, so a generic function's `f.read()` is typed by its caller.
    File(bool, Box<Type>),
    /// `concurrent.futures.ThreadPoolExecutor()` (M6c).
    Executor,
    /// What `ex.submit(f, ...)` returns: `f`'s result, once it ends.
    Future(Box<Type>),
    /// What `ex.map(f, xs)` returns: `f`'s results, in order, for `for`.
    Results(Box<Type>),
    /// What a generator def returns (step 7, D297): `Iterator[T]`, one
    /// counted value owning the suspended frame; consumed by `for`, `list`
    /// and the reducers.
    Iterator(Box<Type>),
    /// A frozen record (step 4, D129), by its qualified name: nominal,
    /// so two records with the same fields are different types.
    Record(String),
    /// `Callable[[A, B], R]` (step 6-2, D189): a top-level def used as a
    /// value. It reads its arguments and keeps none (D191).
    Func(Vec<Type>, Box<Type>),
    /// `dyn` (D5, D280): a box holding an `int`, `float`, `bool`, `None`,
    /// `str` or `bytes`, known only while the program runs. Only written
    /// annotations make one (D278).
    Dyn,
    Var(TypeVar),
}

/// Which view of a dict a [`Type::View`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Keys,
    Values,
    Items,
}

impl View {
    /// Python's type name: `dict_keys`, `dict_values`, `dict_items`.
    pub fn name(self) -> &'static str {
        match self {
            View::Keys => "dict_keys",
            View::Values => "dict_values",
            View::Items => "dict_items",
        }
    }
}

/// One parameter of a function signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamType {
    pub name: String,
    pub ty: Type,
    pub has_default: bool,
    /// Whether the program spells the type, which is what lets a `dyn`
    /// argument convert to it (D281).
    pub written: bool,
}

/// A top-level function's signature. Free `Var`s are generic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<ParamType>,
    pub ret: Type,
}

impl Type {
    /// Whether values of this type are heap values (D2): a `str`, list,
    /// dict, set or exception, or a tuple or optional holding one. The rest are
    /// copied. Defined on the language-level type, so no backend's
    /// representation changes which modes a program may write. `None`
    /// while it depends on a generic type.
    pub fn holds_heap(&self) -> Option<bool> {
        match self {
            Type::Str
            | Type::List(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::View(..)
            | Type::Exception
            | Type::Bytes
            | Type::Pattern
            | Type::Match
            | Type::File(..)
            | Type::Executor
            | Type::Future(_)
            | Type::Results(_)
            | Type::Iterator(_)
            | Type::Record(_)
            | Type::Dyn => Some(true),
            _ => self.any_part(Type::holds_heap),
        }
    }

    /// The file of `kind`.
    pub fn file(kind: Kind) -> Type {
        let data = match (kind, kind.is_text()) {
            (Kind::CsvWriter, _) => Type::List(Box::new(Type::Str)),
            (_, true) => Type::Str,
            (_, false) => Type::Bytes,
        };
        Type::File(kind.writes(), Box::new(data))
    }

    /// A file's kind, once what it holds is known.
    pub fn file_kind(&self) -> Option<Kind> {
        let Type::File(writes, data) = self else {
            return None;
        };
        if *writes && **data == Type::List(Box::new(Type::Str)) {
            return Some(Kind::CsvWriter);
        }
        match (**data == Type::Str, **data == Type::Bytes, writes) {
            (true, _, false) => Some(Kind::TextReader),
            (true, _, true) => Some(Kind::TextWriter),
            (_, true, false) => Some(Kind::BytesReader),
            (_, true, true) => Some(Kind::BytesWriter),
            _ => None,
        }
    }

    /// Whether the type's own operations reach a mutable heap value, so
    /// a value of it can change in place (D2 `mut`): a list, dict or
    /// set, or a tuple, optional or dict view holding one (a view itself
    /// cannot change), or a file, which reading moves and `close` closes.
    /// Not an exception: no operation reaches its argument. `None` while
    /// it depends on a generic type.
    pub fn reaches_mutable(&self) -> Option<bool> {
        match self {
            Type::List(_) | Type::Dict(..) | Type::Set(_) | Type::File(..) | Type::Executor => {
                Some(true)
            }
            // Whether a field reaches one is the record's, not known here.
            Type::Record(_) => None,
            _ => self.any_part(Type::reaches_mutable),
        }
    }

    /// Whether `pred` holds of a tuple field, an optional's value, a
    /// view's items or a task's result; false for any other type.
    fn any_part(&self, pred: fn(&Type) -> Option<bool>) -> Option<bool> {
        let parts: Vec<Option<bool>> = match self {
            Type::Tuple(fields) => fields.iter().map(pred).collect(),
            Type::Optional(present)
            | Type::View(_, present)
            | Type::Future(present)
            | Type::Results(present)
            | Type::Iterator(present) => vec![pred(present)],
            Type::Var(_) => vec![None],
            _ => Vec::new(),
        };
        if parts.contains(&Some(true)) {
            return Some(true);
        }
        match parts.contains(&None) {
            true => None,
            false => Some(false),
        }
    }

    /// `int`, `float` and `bool` mix in arithmetic and comparison.
    pub(super) fn is_numeric(&self) -> bool {
        matches!(self, Type::Int | Type::Float | Type::Bool)
    }

    /// Whether a `dyn` can hold a value of this type (D280): a scalar,
    /// `str` or `bytes`.
    pub(crate) fn is_boxable(&self) -> bool {
        matches!(
            self,
            Type::Int | Type::Float | Type::Bool | Type::None | Type::Str | Type::Bytes
        )
    }

    /// Whether a written type can take a `dyn`'s value (D281): a boxable
    /// type, or one with `| None`.
    pub(crate) fn takes_dyn(&self) -> bool {
        match self {
            Type::Optional(present) => present.is_boxable(),
            other => other.is_boxable(),
        }
    }

    /// Whether a value of this type crosses into Python (D244).
    pub(crate) fn crosses_to_python(&self) -> bool {
        match self {
            Type::Int | Type::Float | Type::Bool | Type::None | Type::Str => true,
            Type::Bytes | Type::Dyn => true,
            Type::List(item) | Type::Optional(item) => item.crosses_to_python(),
            Type::Dict(k, v) => k.crosses_to_python() && v.crosses_to_python(),
            _ => false,
        }
    }

    /// Whether a `dyn` is this type or a part of it.
    pub(crate) fn holds_dyn(&self) -> bool {
        match self {
            Type::Dyn => true,
            Type::List(t)
            | Type::Set(t)
            | Type::Optional(t)
            | Type::View(_, t)
            | Type::File(_, t)
            | Type::Future(t)
            | Type::Results(t)
            | Type::Iterator(t) => t.holds_dyn(),
            Type::Dict(k, v) => k.holds_dyn() || v.holds_dyn(),
            Type::Tuple(ts) => ts.iter().any(Type::holds_dyn),
            Type::Func(ps, r) => r.holds_dyn() || ps.iter().any(Type::holds_dyn),
            _ => false,
        }
    }

    /// `int` or `bool`: valid as an index or repeat count.
    pub(super) fn is_intlike(&self) -> bool {
        matches!(self, Type::Int | Type::Bool)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Int => f.write_str("int"),
            Type::Float => f.write_str("float"),
            Type::Str => f.write_str("str"),
            Type::Bool => f.write_str("bool"),
            Type::None => f.write_str("None"),
            Type::Range => f.write_str("range"),
            Type::Exception => f.write_str("Exception"),
            Type::Bytes => f.write_str("bytes"),
            Type::Pattern => f.write_str("re.Pattern"),
            Type::Match => f.write_str("re.Match"),
            Type::File(..) => f.write_str(match self.file_kind() {
                Some(Kind::TextReader) => "TextIOWrapper (reading)",
                Some(Kind::TextWriter) => "TextIOWrapper (writing)",
                Some(Kind::CsvWriter) => "csv writer",
                Some(other) => other.class(),
                None => "file",
            }),
            Type::Executor => f.write_str("ThreadPoolExecutor"),
            Type::Future(result) => write!(f, "Future[{result}]"),
            Type::Results(result) | Type::Iterator(result) => write!(f, "Iterator[{result}]"),
            Type::List(elem) => write!(f, "list[{elem}]"),
            Type::Dict(key, value) => write!(f, "dict[{key}, {value}]"),
            Type::Set(elem) => write!(f, "set[{elem}]"),
            Type::View(view, item) => match (view, &**item) {
                (View::Items, Type::Tuple(pair)) => write!(f, "dict_items[{}]", join(pair)),
                _ => write!(f, "{}[{item}]", view.name()),
            },
            Type::Tuple(elems) if elems.is_empty() => f.write_str("tuple[()]"),
            Type::Tuple(elems) => write!(f, "tuple[{}]", join(elems)),
            Type::Optional(inner) => write!(f, "{inner} | None"),
            Type::Record(name) => f.write_str(name),
            Type::Dyn => f.write_str("dyn"),
            Type::Func(params, ret) => write!(f, "Callable[[{}], {ret}]", join(params)),
            Type::Var(TypeVar(n)) => write!(f, "T{n}"),
        }
    }
}

impl fmt::Display for FuncType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, p.ty))
            .collect();
        write!(f, "({}) -> {}", params.join(", "), self.ret)
    }
}

fn join(types: &[Type]) -> String {
    let parts: Vec<String> = types.iter().map(Type::to_string).collect();
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_matches_python_annotations() {
        let t = Type::Tuple(vec![Type::List(Box::new(Type::Int)), Type::Str]);
        assert_eq!(t.to_string(), "tuple[list[int], str]");
        assert_eq!(Type::Tuple(vec![]).to_string(), "tuple[()]");
        assert_eq!(Type::Var(TypeVar(3)).to_string(), "T3");
        let opt = Type::Optional(Box::new(Type::Int));
        assert_eq!(Type::List(Box::new(opt)).to_string(), "list[int | None]");
    }

    #[test]
    fn display_func_type() {
        let ft = FuncType {
            params: vec![ParamType {
                name: "n".to_string(),
                ty: Type::Int,
                has_default: false,
                written: true,
            }],
            ret: Type::None,
        };
        assert_eq!(ft.to_string(), "(n: int) -> None");
    }
}

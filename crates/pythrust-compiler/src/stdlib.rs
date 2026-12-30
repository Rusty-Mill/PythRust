//! The standard library (M6a): the modules a program may `import` and
//! the names each exposes, and the builtin `open` with its file's
//! methods. A Python-compatible surface over the Rust
//! runtime (`docs/roadmap.md#phase-5-m6-plan`): each name behaves as in
//! CPython or is on grammar.md's deviations list.
//!
//! Stages see no modules. The parser resolves `module.attr` after
//! `import module` to one name with a dot in it (`sys.argv`), which no
//! user name can be, so a module variable is an ordinary global and a
//! module function a builtin. `import m` assigns each of `m`'s variables
//! from its initializer, a call to a [`StdFn`] only the parser can write.

use crate::exc::ExcKind;
pub use crate::textio::{Kind, Mode};

/// A module and the dotted names it exposes.
pub struct ModuleDef {
    pub name: &'static str,
    /// Variables, each with the function that makes its value.
    pub vars: &'static [(&'static str, StdFn)],
    /// Functions, called by their [`StdFn::name`].
    pub funcs: &'static [StdFn],
    /// Other names a program may write: types for annotations and
    /// exception classes (`re.Match`, `re.error`).
    pub extra: &'static [&'static str],
}

/// Why `run` refuses a program that imports a Rust binding (M6b): the
/// interpreter cannot call Rust.
pub const RUST_RUN_GAP: &str = "run cannot call Rust bindings yet; use build";

/// The importable modules.
pub const MODULES: &[ModuleDef] = &[
    ModuleDef {
        name: "sys",
        vars: &[
            ("sys.argv", StdFn::Argv),
            ("sys.stdout", StdFn::Stdout),
            ("sys.stderr", StdFn::Stderr),
            ("sys.stdin", StdFn::Stdin),
        ],
        funcs: &[StdFn::Exit],
        extra: &[],
    },
    ModuleDef {
        name: "os",
        vars: &[],
        funcs: &[
            StdFn::Listdir,
            StdFn::Join,
            StdFn::Isdir,
            StdFn::Isfile,
            StdFn::Islink,
            StdFn::Getsize,
        ],
        extra: &[],
    },
    ModuleDef {
        name: "hashlib",
        vars: &[],
        funcs: &[StdFn::Sha256],
        extra: &[],
    },
    ModuleDef {
        name: "csv",
        vars: &[],
        funcs: &[StdFn::CsvReader, StdFn::CsvWriter],
        extra: &[],
    },
    ModuleDef {
        name: "re",
        vars: &[("re.I", StdFn::ReFlag), ("re.IGNORECASE", StdFn::ReFlag)],
        funcs: &[
            StdFn::ReCompile,
            StdFn::ReSearch,
            StdFn::ReMatch,
            StdFn::ReFullmatch,
            StdFn::ReSub,
            StdFn::ReSplit,
            StdFn::ReFindall,
        ],
        extra: &["re.Pattern", "re.Match", "re.error", "re.PatternError"],
    },
    // Imported as `import concurrent.futures` only (M6c).
    ModuleDef {
        name: "concurrent",
        vars: &[],
        funcs: &[StdFn::Executor],
        extra: &[],
    },
];

/// The one module a program imports by a dotted name: `concurrent`,
/// whose names all sit under `concurrent.futures`.
pub const DOTTED_IMPORT: (&str, &str) = ("concurrent", "futures");

/// A runtime function behind a module name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StdFn {
    /// `sys.argv`'s value: a new `list[str]` of the program's arguments.
    Argv,
    /// `sys.stdout`'s value (D232): the text writer over standard output.
    Stdout,
    /// `sys.stderr`'s value (D232): the text writer over standard error.
    Stderr,
    /// `sys.stdin`'s value (D233): the text reader over standard input.
    Stdin,
    /// `sys.exit(code)` (D231): only as a statement, which the parser
    /// rewrites to `raise SystemExit(code)`.
    Exit,
    /// `os.listdir(path='.')`: a new `list[str]` of the entry names.
    Listdir,
    /// `os.path.join(a, *p)`: POSIX rules (a listed deviation on Windows).
    Join,
    /// `os.path.isdir(p)`, following links; `False` on any error.
    Isdir,
    /// `os.path.isfile(p)`, following links; `False` on any error.
    Isfile,
    /// `os.path.islink(p)`; `False` on any error.
    Islink,
    /// `os.path.getsize(p)`, following links.
    Getsize,
    /// The builtin `open(p, mode, encoding=...)` (D91): its operands
    /// are the path, the mode literal and the encoding to show.
    Open,
    /// `f.read()` of a file: the rest of it, `str` or `bytes`.
    Read,
    /// `f.readline()` of a text file, `""` at the end; also each step
    /// of `for line in f`.
    Readline,
    /// `f.write(s)` of a writer: how many code points or bytes.
    Write,
    /// `f.flush()` of a file.
    Flush,
    /// `f.close()` of a file; closing it again does nothing.
    Close,
    /// `hashlib.sha256(data).hexdigest()` of `bytes`, one call: the hash
    /// object is not a value yet ([`StdFn::chain`]).
    Sha256,
    /// `concurrent.futures.ThreadPoolExecutor()`: an executor, used only
    /// as a `with` block's value (M6c).
    Executor,
    /// `s.split()` or `s.split(sep)` (D53): a new `list[str]`. An empty
    /// `sep` raises a `ValueError`, untracked.
    Split,
    /// `sep.join(xs)` of a `list[str]` (D53).
    StrJoin,
    /// `s.strip()` or `s.strip(chars)`.
    Strip,
    /// `s.lstrip()` or `s.lstrip(chars)`.
    Lstrip,
    /// `s.rstrip()` or `s.rstrip(chars)`.
    Rstrip,
    /// `s.replace(old, new)`.
    Replace,
    /// `s.startswith(prefix)`.
    Startswith,
    /// `s.endswith(suffix)`.
    Endswith,
    /// `s.find(sub)`: a code-point index, or -1.
    Find,
    /// `s.rfind(sub)`: a code-point index, or -1.
    Rfind,
    /// `s.index(sub)`: as `find`, raising a tracked `ValueError` when absent (D50).
    Index,
    /// `s.rindex(sub)`: as `rfind`, raising a tracked `ValueError` when absent.
    Rindex,
    /// `s.count(sub)`: non-overlapping matches.
    Count,
    /// `s.upper()`: full Unicode case mapping (D49).
    Upper,
    /// `s.lower()`: full Unicode case mapping (D49).
    Lower,
    /// `s.partition(sep)`: a `tuple[str, str, str]`; lowering takes it
    /// as three [`StdFn::PartPiece`]. An empty `sep` raises an untracked
    /// `ValueError`, as `split`'s.
    Partition,
    /// `s.rpartition(sep)`.
    Rpartition,
    /// One of the three `str`s of a partition: the receiver, the
    /// separator, the piece (0 to 2) and 1 from the right. Only
    /// lowering writes it.
    PartPiece,
    /// `s.isalpha()`: CPython's Unicode 15.1 letters.
    Isalpha,
    /// `s.isdigit()`: CPython's Unicode 15.1 digits.
    Isdigit,
    /// `s.ljust(width[, fill])`.
    Ljust,
    /// `s.rjust(width[, fill])`.
    Rjust,
    /// `s.center(width[, fill])`.
    Center,
    /// `s.zfill(width)`.
    Zfill,
    /// `round(x, n)` of a float: a float. Only lowering writes it, for
    /// `round(x)` too.
    RoundFloat,
    /// `round(x, n)` of an int.
    RoundInt,
    /// A `str`, `int` or `float` formatted by a spec literal (D219): the
    /// value and the spec. Only an f-string's lowering writes it.
    Format,
    /// `repr(s)` of a `str` (D219), for `{s!r}`; only lowering writes it.
    Repr,
    /// The builtin `ord(c)` (D56): a fault unless `c` is one character.
    Ord,
    /// The builtin `chr(n)` (D56): raises `ValueError` out of range or
    /// for a surrogate.
    Chr,
    /// The builtin `sum` of floats in a list, tuple or view, from
    /// `start`: CPython's compensated sum (D57).
    FloatSum,
    /// The builtin `sum` of a `list[int]`, from `start`: each addition
    /// checked, as the loop it stands for checks them.
    IntSum,
    /// Three or more strings joined in order, as their `+` chain joins
    /// them, in one allocation (D332).
    Chain,
    /// The builtins `min` and `max` of a `list[int]` that is not empty.
    IntMin,
    IntMax,
    /// `csv.reader(f, delimiter=..., quotechar=...)` (D248, D255): the
    /// rows of text file `f` read to its end, a `list[list[str]]`.
    /// Lowering takes it as [`StdFn::Read`] then [`StdFn::CsvRows`].
    CsvReader,
    /// `csv.writer(f, delimiter=..., quotechar=...)` (D248): a writer
    /// of rows to text file `f`, a `Type::File` of kind
    /// [`Kind::CsvWriter`].
    CsvWriter,
    /// The rows a text holds, the delimiter and the quote character, as
    /// strings. Only lowering writes it.
    CsvRows,
    /// `w.writerow(row)` of a csv writer: a `list[str]`.
    Writerow,
    /// `w.writerows(rows)` of a csv writer: a `list[list[str]]`.
    Writerows,
    /// `re.I` and `re.IGNORECASE`'s value (D250): 2, as CPython's.
    ReFlag,
    /// `re.compile(pattern, flags)` (D250): a `re.Pattern`.
    ReCompile,
    /// `re.search`, `match`, `fullmatch`, `sub`, `split` and `findall`
    /// and the methods of a `re.Pattern` by those names (D250). Called
    /// by name, the first operand is the pattern's text and the last
    /// the flags; lowering compiles it and calls them on the pattern.
    ReSearch,
    ReMatch,
    ReFullmatch,
    ReSub,
    ReSplit,
    ReFindall,
    /// `m.group(n)` of a `re.Match`: the group's text, `None` when it
    /// took no part.
    MatchGroup,
    /// `m.start(n)` and `m.end(n)`.
    MatchStart,
    MatchEnd,
    /// `m.span(n)`: a `tuple[int, int]`.
    MatchSpan,
    /// `xs.index(x)` (D70): the first position of an item `==` to `x`,
    /// raising a tracked `ValueError` naming `x` when there is none (D71).
    ListIndex,
    /// The first position of an item of a list `==` to `x`, or -1: what
    /// `xs.remove(x)` removes. Only lowering calls it.
    ListFind,
    /// `xs.count(x)` (D70): how many items are `==` to `x`.
    ListCount,
}

impl StdFn {
    pub const ALL: [StdFn; 74] = [
        StdFn::Argv,
        StdFn::Stdout,
        StdFn::Stderr,
        StdFn::Stdin,
        StdFn::Exit,
        StdFn::Listdir,
        StdFn::Join,
        StdFn::Isdir,
        StdFn::Isfile,
        StdFn::Islink,
        StdFn::Getsize,
        StdFn::Open,
        StdFn::Read,
        StdFn::Readline,
        StdFn::Write,
        StdFn::Flush,
        StdFn::Close,
        StdFn::Sha256,
        StdFn::Executor,
        StdFn::Split,
        StdFn::StrJoin,
        StdFn::Strip,
        StdFn::Lstrip,
        StdFn::Rstrip,
        StdFn::Replace,
        StdFn::Startswith,
        StdFn::Endswith,
        StdFn::Find,
        StdFn::Rfind,
        StdFn::Index,
        StdFn::Rindex,
        StdFn::Count,
        StdFn::Upper,
        StdFn::Lower,
        StdFn::Partition,
        StdFn::Rpartition,
        StdFn::PartPiece,
        StdFn::Isalpha,
        StdFn::Isdigit,
        StdFn::Ljust,
        StdFn::Rjust,
        StdFn::Center,
        StdFn::Zfill,
        StdFn::RoundFloat,
        StdFn::RoundInt,
        StdFn::Format,
        StdFn::Repr,
        StdFn::Ord,
        StdFn::Chr,
        StdFn::FloatSum,
        StdFn::IntSum,
        StdFn::Chain,
        StdFn::IntMin,
        StdFn::IntMax,
        StdFn::ListIndex,
        StdFn::ListFind,
        StdFn::ListCount,
        StdFn::CsvReader,
        StdFn::CsvWriter,
        StdFn::CsvRows,
        StdFn::Writerow,
        StdFn::Writerows,
        StdFn::ReFlag,
        StdFn::ReCompile,
        StdFn::ReSearch,
        StdFn::ReMatch,
        StdFn::ReFullmatch,
        StdFn::ReSub,
        StdFn::ReSplit,
        StdFn::ReFindall,
        StdFn::MatchGroup,
        StdFn::MatchStart,
        StdFn::MatchEnd,
        StdFn::MatchSpan,
    ];

    /// The builtin name stages call it by: the dotted name a program
    /// writes. An initializer's name has a `__` part, so no program can
    /// write it.
    pub fn name(self) -> &'static str {
        match self {
            StdFn::Argv => "sys.__argv__",
            StdFn::Stdout => "sys.__stdout__",
            StdFn::Stderr => "sys.__stderr__",
            StdFn::Stdin => "sys.__stdin__",
            StdFn::Exit => "sys.exit",
            StdFn::Listdir => "os.listdir",
            StdFn::Join => "os.path.join",
            StdFn::Isdir => "os.path.isdir",
            StdFn::Isfile => "os.path.isfile",
            StdFn::Islink => "os.path.islink",
            StdFn::Getsize => "os.path.getsize",
            StdFn::Open => "open",
            StdFn::Read => "file.read",
            StdFn::Readline => "file.readline",
            StdFn::Write => "file.write",
            StdFn::Flush => "file.flush",
            StdFn::Close => "file.close",
            StdFn::Sha256 => "hashlib.sha256",
            StdFn::Executor => "concurrent.futures.ThreadPoolExecutor",
            StdFn::Split => "str.split",
            StdFn::StrJoin => "str.join",
            StdFn::Strip => "str.strip",
            StdFn::Lstrip => "str.lstrip",
            StdFn::Rstrip => "str.rstrip",
            StdFn::Replace => "str.replace",
            StdFn::Startswith => "str.startswith",
            StdFn::Endswith => "str.endswith",
            StdFn::Find => "str.find",
            StdFn::Rfind => "str.rfind",
            StdFn::Index => "str.index",
            StdFn::Rindex => "str.rindex",
            StdFn::Count => "str.count",
            StdFn::Upper => "str.upper",
            StdFn::Lower => "str.lower",
            StdFn::Partition => "str.partition",
            StdFn::Rpartition => "str.rpartition",
            StdFn::PartPiece => "str.__partition__",
            StdFn::Isalpha => "str.isalpha",
            StdFn::Isdigit => "str.isdigit",
            StdFn::Ljust => "str.ljust",
            StdFn::Rjust => "str.rjust",
            StdFn::Center => "str.center",
            StdFn::Zfill => "str.zfill",
            StdFn::RoundFloat => "builtins.round",
            StdFn::RoundInt => "builtins.round_int",
            StdFn::Format => "str.__format__",
            StdFn::Repr => "str.__repr__",
            StdFn::Ord => "builtins.ord",
            StdFn::Chr => "builtins.chr",
            StdFn::FloatSum => "builtins.sum",
            StdFn::IntSum => "builtins.sum_int",
            StdFn::Chain => "str.__chain__",
            StdFn::IntMin => "builtins.min_int",
            StdFn::IntMax => "builtins.max_int",
            StdFn::ListIndex => "list.index",
            StdFn::ListFind => "list.__find__",
            StdFn::ListCount => "list.count",
            StdFn::CsvReader => "csv.reader",
            StdFn::CsvWriter => "csv.writer",
            StdFn::CsvRows => "csv.__rows__",
            StdFn::Writerow => "csv.writer.writerow",
            StdFn::Writerows => "csv.writer.writerows",
            StdFn::ReFlag => "re.__flag__",
            StdFn::ReCompile => "re.compile",
            StdFn::ReSearch => "re.search",
            StdFn::ReMatch => "re.match",
            StdFn::ReFullmatch => "re.fullmatch",
            StdFn::ReSub => "re.sub",
            StdFn::ReSplit => "re.split",
            StdFn::ReFindall => "re.findall",
            StdFn::MatchGroup => "re.Match.group",
            StdFn::MatchStart => "re.Match.start",
            StdFn::MatchEnd => "re.Match.end",
            StdFn::MatchSpan => "re.Match.span",
        }
    }

    /// The method a call to this function must be followed by, which
    /// the call stands for with it: `hexdigest` after `hashlib.sha256`.
    pub fn chain(self) -> Option<&'static str> {
        match self {
            StdFn::Sha256 => Some("hexdigest"),
            _ => None,
        }
    }

    /// A file's method called `attr` (D91).
    pub fn file_method(attr: &str) -> Option<StdFn> {
        match attr {
            "read" => Some(StdFn::Read),
            "readline" => Some(StdFn::Readline),
            "write" => Some(StdFn::Write),
            "flush" => Some(StdFn::Flush),
            "close" => Some(StdFn::Close),
            "writerow" => Some(StdFn::Writerow),
            "writerows" => Some(StdFn::Writerows),
            _ => None,
        }
    }

    /// A `re.Pattern`'s method called `attr` (D250).
    pub fn pattern_method(attr: &str) -> Option<StdFn> {
        Some(match attr {
            "search" => StdFn::ReSearch,
            "match" => StdFn::ReMatch,
            "fullmatch" => StdFn::ReFullmatch,
            "sub" => StdFn::ReSub,
            "split" => StdFn::ReSplit,
            "findall" => StdFn::ReFindall,
            _ => return None,
        })
    }

    /// A `re.Match`'s method called `attr` (D250).
    pub fn match_method(attr: &str) -> Option<StdFn> {
        Some(match attr {
            "group" => StdFn::MatchGroup,
            "start" => StdFn::MatchStart,
            "end" => StdFn::MatchEnd,
            "span" => StdFn::MatchSpan,
            _ => return None,
        })
    }

    /// What file method `self` of a file of `kind` raises, tracked
    /// (D93, D96): an `OSError`, and a `UnicodeDecodeError` reading
    /// text. Closing a reader raises nothing; using a closed file raises
    /// an untracked `ValueError` (D21).
    pub fn file_raises(self, kind: Kind) -> &'static [ExcKind] {
        match (self, kind.is_text(), kind.writes()) {
            (StdFn::Read | StdFn::Readline, true, false) => &[ExcKind::Os, ExcKind::UnicodeDecode],
            (StdFn::Close, _, false) => &[],
            _ => &[ExcKind::Os],
        }
    }

    /// A `str`'s method called `attr` (D53).
    pub fn str_method(attr: &str) -> Option<StdFn> {
        match attr {
            "split" => Some(StdFn::Split),
            "join" => Some(StdFn::StrJoin),
            "strip" => Some(StdFn::Strip),
            "lstrip" => Some(StdFn::Lstrip),
            "rstrip" => Some(StdFn::Rstrip),
            "replace" => Some(StdFn::Replace),
            "startswith" => Some(StdFn::Startswith),
            "endswith" => Some(StdFn::Endswith),
            "find" => Some(StdFn::Find),
            "rfind" => Some(StdFn::Rfind),
            "index" => Some(StdFn::Index),
            "rindex" => Some(StdFn::Rindex),
            "count" => Some(StdFn::Count),
            "upper" => Some(StdFn::Upper),
            "lower" => Some(StdFn::Lower),
            "partition" => Some(StdFn::Partition),
            "rpartition" => Some(StdFn::Rpartition),
            "isalpha" => Some(StdFn::Isalpha),
            "isdigit" => Some(StdFn::Isdigit),
            "ljust" => Some(StdFn::Ljust),
            "rjust" => Some(StdFn::Rjust),
            "center" => Some(StdFn::Center),
            "zfill" => Some(StdFn::Zfill),
            _ => None,
        }
    }

    /// Whether a call may leave an exception pending, tracked or not:
    /// what [`StdFn::raises`] names, `split`'s untracked `ValueError`
    /// for an empty separator (D53), and a file method's (D96).
    pub fn may_raise(self) -> bool {
        self.raises().is_some()
            || matches!(
                self,
                StdFn::Split
                    | StdFn::Partition
                    | StdFn::Rpartition
                    | StdFn::PartPiece
                    | StdFn::Readline
                    | StdFn::Write
                    | StdFn::Flush
                    | StdFn::Close
                    | StdFn::CsvReader
                    | StdFn::Writerow
                    | StdFn::Writerows
                    | StdFn::MatchGroup
                    | StdFn::MatchStart
                    | StdFn::MatchEnd
                    | StdFn::MatchSpan
            )
    }

    /// The class of what it may raise, tracked in `raises` (D8). An
    /// `OSError` is raised as the subclass the error's kind names. A
    /// file method's depends on the file's mode
    /// ([`StdFn::file_raises`]); `Read` here is a binary file's.
    pub fn raises(self) -> Option<ExcKind> {
        match self {
            StdFn::Listdir | StdFn::Getsize | StdFn::Open | StdFn::Read => Some(ExcKind::Os),
            StdFn::Index | StdFn::Rindex | StdFn::Chr | StdFn::ListIndex => Some(ExcKind::Value),
            StdFn::ReCompile
            | StdFn::ReSearch
            | StdFn::ReMatch
            | StdFn::ReFullmatch
            | StdFn::ReSub
            | StdFn::ReSplit
            | StdFn::ReFindall => Some(ExcKind::Re),
            StdFn::Argv
            | StdFn::Stdout
            | StdFn::Stderr
            | StdFn::Stdin
            | StdFn::Exit
            | StdFn::Join
            | StdFn::Isdir
            | StdFn::Isfile
            | StdFn::Islink
            | StdFn::Readline
            | StdFn::Write
            | StdFn::Flush
            | StdFn::Close
            | StdFn::Sha256
            | StdFn::Executor
            | StdFn::Split
            | StdFn::StrJoin
            | StdFn::Strip
            | StdFn::Lstrip
            | StdFn::Rstrip
            | StdFn::Replace
            | StdFn::Startswith
            | StdFn::Endswith
            | StdFn::Find
            | StdFn::Rfind
            | StdFn::Count
            | StdFn::Upper
            | StdFn::Lower
            | StdFn::Partition
            | StdFn::Rpartition
            | StdFn::PartPiece
            | StdFn::Isalpha
            | StdFn::Isdigit
            | StdFn::Ljust
            | StdFn::Rjust
            | StdFn::Center
            | StdFn::Zfill
            | StdFn::RoundFloat
            | StdFn::RoundInt
            | StdFn::Format
            | StdFn::Repr
            | StdFn::Ord
            | StdFn::FloatSum
            | StdFn::IntSum
            | StdFn::Chain
            | StdFn::IntMin
            | StdFn::IntMax
            | StdFn::ListFind
            | StdFn::ListCount
            | StdFn::CsvReader
            | StdFn::CsvWriter
            | StdFn::CsvRows
            | StdFn::Writerow
            | StdFn::Writerows
            | StdFn::ReFlag
            | StdFn::MatchGroup
            | StdFn::MatchStart
            | StdFn::MatchEnd
            | StdFn::MatchSpan => None,
        }
    }

    /// The one parameter a call may pass by keyword, as CPython's
    /// signature names it: `os.listdir(path='.')`. The others take
    /// positional arguments only (grammar.md, omissions).
    pub fn keyword(self) -> Option<&'static str> {
        match self {
            StdFn::Listdir => Some("path"),
            _ => None,
        }
    }

    pub fn from_name(name: &str) -> Option<StdFn> {
        StdFn::ALL.into_iter().find(|f| f.name() == name)
    }
}

/// The module named `name`.
pub fn module(name: &str) -> Option<&'static ModuleDef> {
    MODULES.iter().find(|m| m.name == name)
}

impl ModuleDef {
    /// Every dotted name a program may write, sorted, for messages.
    pub fn names(&self) -> Vec<&'static str> {
        let vars = self.vars.iter().map(|(n, _)| *n);
        let funcs = self.funcs.iter().map(|f| f.name());
        let mut names: Vec<&str> = vars
            .chain(funcs)
            .chain(self.extra.iter().copied())
            .collect();
        names.sort_unstable();
        names
    }

    /// Whether `path` is a name a program may write.
    pub fn exposes(&self, path: &str) -> bool {
        self.names().contains(&path)
    }

    /// Whether some exposed name continues `path` (`os.path` for
    /// `os.path.join`).
    pub fn continues(&self, path: &str) -> bool {
        let prefix = format!("{path}.");
        self.names().iter().any(|n| n.starts_with(&prefix))
    }
}

/// The importable module names, sorted, for messages.
pub fn module_names() -> String {
    let (top, sub) = DOTTED_IMPORT;
    let dotted = format!("{top}.{sub}");
    let shown = |m: &ModuleDef| {
        if m.name == top {
            dotted.as_str()
        } else {
            m.name
        }
    };
    let mut names: Vec<&str> = MODULES.iter().map(shown).collect();
    names.sort_unstable();
    names.join(", ")
}

/// The error for `import name` of a module that is neither standard
/// nor a binding the project's `pythrust.toml` names (M6d); `why` says
/// what was found instead, as "no pythrust.toml names it".
pub fn not_standard(name: &str, why: &str) -> String {
    format!(
        "`{name}` is not a standard module, and {why}; the standard modules are: {}",
        module_names()
    )
}

/// CPython 3.13's `sys.stdlib_module_names`: every top-level standard
/// module name, implemented here or not (D81). A local module may not
/// take one, and importing one Pythrust lacks is "not supported yet".
const PYTHON_MODULES: &str = "\
__future__ _abc _aix_support _android_support _apple_support _ast _asyncio _bisect _blake2
_bz2 _codecs _codecs_cn _codecs_hk _codecs_iso2022 _codecs_jp _codecs_kr _codecs_tw
_collections _collections_abc _colorize _compat_pickle _compression _contextvars _csv
_ctypes _curses _curses_panel _datetime _dbm _decimal _elementtree _frozen_importlib
_frozen_importlib_external _functools _gdbm _hashlib _heapq _imp _interpchannels
_interpqueues _interpreters _io _ios_support _json _locale _lsprof _lzma _markupbase _md5
_multibytecodec _multiprocessing _opcode _opcode_metadata _operator _osx_support
_overlapped _pickle _posixshmem _posixsubprocess _py_abc _pydatetime _pydecimal _pyio
_pylong _pyrepl _queue _random _scproxy _sha1 _sha2 _sha3 _signal _sitebuiltins _socket
_sqlite3 _sre _ssl _stat _statistics _string _strptime _struct _suggestions _symtable
_sysconfig _thread _threading_local _tkinter _tokenize _tracemalloc _typing _uuid
_warnings _weakref _weakrefset _winapi _wmi _zoneinfo abc antigravity argparse array ast
asyncio atexit base64 bdb binascii bisect builtins bz2 cProfile calendar cmath cmd code
codecs codeop collections colorsys compileall concurrent configparser contextlib
contextvars copy copyreg csv ctypes curses dataclasses datetime dbm decimal difflib dis
doctest email encodings ensurepip enum errno faulthandler fcntl filecmp fileinput fnmatch
fractions ftplib functools gc genericpath getopt getpass gettext glob graphlib grp gzip
hashlib heapq hmac html http idlelib imaplib importlib inspect io ipaddress itertools json
keyword linecache locale logging lzma mailbox marshal math mimetypes mmap modulefinder
msvcrt multiprocessing netrc nt ntpath nturl2path numbers opcode operator optparse os
pathlib pdb pickle pickletools pkgutil platform plistlib poplib posix posixpath pprint
profile pstats pty pwd py_compile pyclbr pydoc pydoc_data pyexpat queue quopri random re
readline reprlib resource rlcompleter runpy sched secrets select selectors shelve shlex
shutil signal site smtplib socket socketserver sqlite3 sre_compile sre_constants sre_parse
ssl stat statistics string stringprep struct subprocess symtable sys sysconfig syslog
tabnanny tarfile tempfile termios textwrap this threading time timeit tkinter token
tokenize tomllib trace traceback tracemalloc tty turtle turtledemo types typing
unicodedata unittest urllib uuid venv warnings wave weakref webbrowser winreg winsound
wsgiref xml xmlrpc zipapp zipfile zipimport zlib zoneinfo";

/// Whether `name` is a top-level module of CPython's standard library.
pub fn is_python_module(name: &str) -> bool {
    PYTHON_MODULES.split_ascii_whitespace().any(|n| n == name)
}

/// The error for `import name` that names no module the program can
/// import: a standard one Pythrust lacks is "not supported yet" (D81).
pub fn not_found(name: &str) -> String {
    if is_python_module(name) {
        return format!(
            "the standard module `{name}` is not supported yet; the standard modules are: {}",
            module_names()
        );
    }
    not_standard(name, "no pythrust.toml names it")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_modules_are_known_whether_implemented_or_not() {
        for name in ["sys", "json", "__future__", "zoneinfo", "concurrent"] {
            assert!(is_python_module(name), "{name}");
        }
        for name in ["fastfs", "concurrent.futures", "", "Json"] {
            assert!(!is_python_module(name), "{name}");
        }
        assert!(not_found("json").contains("`json` is not supported yet"));
        assert!(not_found("mymod").contains("no pythrust.toml names it"));
    }

    #[test]
    fn re_exposes_its_functions_flags_and_types() {
        let Some(re) = MODULES.iter().find(|m| m.name == "re") else {
            panic!("no `re` module");
        };
        let names: Vec<&str> = re.funcs.iter().map(|f| f.name()).collect();
        assert_eq!(
            names,
            [
                "re.compile",
                "re.search",
                "re.match",
                "re.fullmatch",
                "re.sub",
                "re.split",
                "re.findall"
            ]
        );
        for n in [
            "re.I",
            "re.IGNORECASE",
            "re.Pattern",
            "re.Match",
            "re.error",
            "re.PatternError",
        ] {
            assert!(re.exposes(n), "{n}");
        }
        assert!(!re.exposes("re.finditer"));
    }

    #[test]
    fn every_initializer_is_unwritable_and_found_by_name() {
        for f in StdFn::ALL {
            assert_eq!(StdFn::from_name(f.name()), Some(f));
        }
        for m in MODULES {
            for (var, init) in m.vars {
                assert!(var.starts_with(&format!("{}.", m.name)), "{var}");
                assert!(init.name().contains("__"), "{}", init.name());
                assert!(!m.exposes(init.name()));
            }
        }
    }

    #[test]
    fn functions_belong_to_their_module() {
        for m in MODULES {
            for f in m.funcs {
                assert!(f.name().starts_with(&format!("{}.", m.name)), "{f:?}");
                assert!(m.exposes(f.name()));
            }
        }
        let Some(os) = module("os") else {
            panic!("os is importable")
        };
        assert!(os.continues("os.path"));
        assert!(!os.exposes("os.path"));
        assert!(os.exposes("os.path.getsize"));
    }

    #[test]
    fn csv_exposes_a_reader_and_a_writer_only() {
        let Some(csv) = module("csv") else {
            panic!("csv is importable")
        };
        assert_eq!(csv.names(), ["csv.reader", "csv.writer"]);
        assert_eq!(StdFn::file_method("writerow"), Some(StdFn::Writerow));
        assert_eq!(StdFn::file_method("writerows"), Some(StdFn::Writerows));
        assert!(StdFn::CsvReader.may_raise() && !StdFn::CsvWriter.may_raise());
    }

    #[test]
    fn file_and_str_methods_are_unwritable_names() {
        for attr in ["read", "readline", "write", "flush", "close"] {
            let Some(f) = StdFn::file_method(attr) else {
                panic!("{attr} is a file method")
            };
            assert!(f.name().ends_with(&format!(".{attr}")));
            assert!(MODULES.iter().all(|m| !m.exposes(f.name())));
        }
        assert_eq!(StdFn::file_method("seek"), None);
        let str_methods = [
            "split",
            "join",
            "strip",
            "lstrip",
            "rstrip",
            "replace",
            "startswith",
            "endswith",
            "find",
            "rfind",
            "index",
            "rindex",
            "count",
            "upper",
            "lower",
            "partition",
            "rpartition",
            "isalpha",
            "isdigit",
            "ljust",
            "rjust",
            "center",
            "zfill",
        ];
        for attr in str_methods {
            let Some(f) = StdFn::str_method(attr) else {
                panic!("{attr} is a str method")
            };
            assert_eq!(f.name(), format!("str.{attr}"));
            assert!(MODULES.iter().all(|m| !m.exposes(f.name())));
        }
        assert_eq!(StdFn::str_method("read"), None);
        assert_eq!(StdFn::from_name("open"), Some(StdFn::Open));
    }

    #[test]
    fn sys_exposes_argv_and_streams() {
        let sys = module("sys").map(ModuleDef::names);
        assert_eq!(
            sys,
            Some(vec![
                "sys.argv",
                "sys.exit",
                "sys.stderr",
                "sys.stdin",
                "sys.stdout"
            ])
        );
        assert!(module("os.path").is_none());
        let Some(sys) = module("sys") else {
            panic!("sys is importable")
        };
        assert!(!sys.continues("sys.argv"));
        assert!(!sys.exposes("sys.path"));
    }
}

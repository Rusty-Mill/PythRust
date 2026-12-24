//! `re` (D250-D252): a backtracking matcher with an explicit heap stack,
//! over code points. Safe Rust, no dependency, no global state; the
//! runtime and the interpreter compile this file, so both run one
//! engine. The pattern grammar is `re_parse.rs`.

use crate::re_parse::{self, Assert, Item, Node, ReError, Set};
use crate::text;
use std::rc::Rc;

/// A match attempt past this many steps is `re.error` (D252).
const MAX_STEPS: u64 = 10_000_000;
/// So is one whose backtrack stack passes this many frames.
const MAX_FRAMES: usize = 1_000_000;
/// A pattern that unrolls past this many instructions is refused.
const MAX_INSTS: usize = 100_000;
/// The most nodes one compile visits.
const MAX_WORK: usize = 1_000_000;

/// The group spans of one match, in code points; `0` is the whole match.
pub type Caps = Vec<Option<(usize, usize)>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Anywhere from the start position on.
    Search,
    /// At the start position.
    Match,
    /// At the start position, to the end of the text.
    Full,
}

#[derive(Debug, Clone)]
enum Inst {
    Char(char),
    Any,
    Set(Rc<Set>),
    Assert(Assert),
    Save(usize),
    Split(usize, usize),
    Jmp(usize),
    /// Ends an iteration: loops back unless it matched nothing.
    Loop {
        mark: usize,
        head: usize,
        exit: usize,
    },
    Done,
}

/// A compiled pattern: immutable, and owns its program.
#[derive(Debug, Clone)]
pub struct Pattern {
    insts: Vec<Inst>,
    groups: usize,
    slots: usize,
    icase: bool,
    /// The code point every match starts with, when it is known.
    first: Option<char>,
    source: String,
}

impl Pattern {
    /// Compiles `pattern`; `icase` is `re.I`.
    pub fn new(pattern: &str, icase: bool) -> Result<Pattern, ReError> {
        let parsed = re_parse::parse(pattern)?;
        let mut c = Compiler {
            insts: Vec::new(),
            slots: 2 * (parsed.groups + 1),
            icase,
            work: 0,
        };
        c.node(&parsed.node)?;
        c.push(Inst::Done)?;
        let first = match (c.insts.first(), icase) {
            (Some(Inst::Char(ch)), false) => Some(*ch),
            _ => None,
        };
        Ok(Pattern {
            insts: c.insts,
            groups: parsed.groups,
            slots: c.slots,
            icase,
            first,
            source: pattern.to_string(),
        })
    }

    /// CPython's `repr`: `re.compile('a+', re.IGNORECASE)`; `quote` is
    /// the host's `repr` of a `str`.
    pub fn repr(&self, quote: impl Fn(&str) -> String) -> String {
        let flag = if self.icase { ", re.IGNORECASE" } else { "" };
        format!("re.compile({}{flag})", quote(&self.source))
    }

    /// [`Pattern::find`] on a `str`: the match with its text kept.
    pub fn find_str(&self, text: &str, mode: Mode) -> Result<Option<Match>, ReError> {
        let text: Vec<char> = text.chars().collect();
        let found = self.find(&text, 0, mode, false)?;
        Ok(found.map(|caps| Match { text, caps }))
    }

    /// [`Pattern::findall`] on a `str`.
    pub fn findall_str(&self, text: &str) -> Result<Vec<String>, ReError> {
        self.findall(&text.chars().collect::<Vec<_>>())
    }

    /// [`Pattern::split`] on a `str`; a negative `maxsplit` splits
    /// nowhere, as CPython's.
    pub fn split_str(&self, text: &str, maxsplit: i64) -> Result<Vec<String>, ReError> {
        self.check_split()?;
        match usize::try_from(maxsplit) {
            Ok(n) => self.split(&text.chars().collect::<Vec<_>>(), n),
            Err(_) => Ok(vec![text.to_string()]),
        }
    }

    /// [`Pattern::sub`] on a `str`, the replacement parsed first; a
    /// negative `count` replaces nothing.
    pub fn sub_str(&self, repl: &str, text: &str, count: i64) -> Result<String, ReError> {
        let template = Template::new(repl, self.groups)?;
        match usize::try_from(count) {
            Ok(n) => self.sub(&template, &text.chars().collect::<Vec<_>>(), n),
            Err(_) => Ok(text.to_string()),
        }
    }

    /// How many groups capture.
    pub fn groups(&self) -> usize {
        self.groups
    }

    /// `findall` of this pattern: more than one group would give tuples,
    /// which are not supported (D251).
    pub fn check_findall(&self) -> Result<(), ReError> {
        match self.groups {
            0 | 1 => Ok(()),
            _ => Err(ReError::unsupported("findall with two or more groups")),
        }
    }

    /// `split` of this pattern: a group would put `None` in the list.
    pub fn check_split(&self) -> Result<(), ReError> {
        match self.groups {
            0 => Ok(()),
            _ => Err(ReError::unsupported("split with capture groups")),
        }
    }

    /// The first match at or after `from` (`Search`) or at `from`.
    /// `advance` rejects an empty match at `from`: what follows a match
    /// that was itself empty (CPython 3.7).
    pub fn find(
        &self,
        text: &[char],
        from: usize,
        mode: Mode,
        advance: bool,
    ) -> Result<Option<Caps>, ReError> {
        self.find_within(text, from, mode, advance, &mut 0)
    }

    /// [`Pattern::find`], charging its steps to `steps`, so the limit
    /// bounds a whole search (and a whole `sub`), not each start.
    fn find_within(
        &self,
        text: &[char],
        from: usize,
        mode: Mode,
        advance: bool,
        steps: &mut u64,
    ) -> Result<Option<Caps>, ReError> {
        let last = match mode {
            Mode::Search => text.len(),
            _ => from,
        };
        for at in from..=last.min(text.len()) {
            if let Some(f) = self.first {
                if text.get(at) != Some(&f) {
                    continue;
                }
            }
            let end = (mode == Mode::Full).then_some(text.len());
            let skip = advance.then_some(from);
            if let Some(caps) = self.run(text, at, end, skip, steps)? {
                return Ok(Some(caps));
            }
        }
        Ok(None)
    }

    /// Every non-overlapping match, as `re.finditer` walks them.
    fn all(&self, text: &[char], limit: usize) -> Result<Vec<Caps>, ReError> {
        let mut out = Vec::new();
        let (mut from, mut advance, mut steps) = (0, false, 0);
        while limit == 0 || out.len() < limit {
            let Some(caps) = self.find_within(text, from, Mode::Search, advance, &mut steps)?
            else {
                break;
            };
            let (s, e) = caps[0].unwrap_or((0, 0));
            (from, advance) = (e, s == e);
            out.push(caps);
        }
        Ok(out)
    }

    /// `re.findall` for a pattern of at most one group: the group's text,
    /// `""` when it did not take part, or the whole match.
    pub fn findall(&self, text: &[char]) -> Result<Vec<String>, ReError> {
        self.check_findall()?;
        let take = usize::from(self.groups == 1);
        Ok(self
            .all(text, 0)?
            .iter()
            .map(|c| span_text(text, c[take]))
            .collect())
    }

    /// `re.split` for a pattern with no group.
    pub fn split(&self, text: &[char], maxsplit: usize) -> Result<Vec<String>, ReError> {
        self.check_split()?;
        let (mut out, mut last) = (Vec::new(), 0);
        for caps in self.all(text, maxsplit)? {
            let (s, e) = caps[0].unwrap_or((0, 0));
            out.push(text[last..s].iter().collect());
            last = e;
        }
        out.push(text[last..].iter().collect());
        Ok(out)
    }

    /// `re.sub` with `count` replacements (0 for all).
    pub fn sub(&self, repl: &Template, text: &[char], count: usize) -> Result<String, ReError> {
        let (mut out, mut last) = (String::new(), 0);
        for caps in self.all(text, count)? {
            let (s, e) = caps[0].unwrap_or((0, 0));
            out.extend(&text[last..s]);
            repl.expand(text, &caps, &mut out);
            last = e;
        }
        out.extend(&text[last..]);
        Ok(out)
    }

    /// One attempt at `at`. `end` demands the match end there; `skip`
    /// rejects an empty match ending at that position.
    fn run(
        &self,
        text: &[char],
        at: usize,
        end: Option<usize>,
        skip: Option<usize>,
        steps: &mut u64,
    ) -> Result<Option<Caps>, ReError> {
        let mut slots = vec![usize::MAX; self.slots];
        let mut stack: Vec<Frame> = Vec::new();
        let (mut pc, mut pos) = (0, at);
        loop {
            *steps += 1;
            if *steps > MAX_STEPS || stack.len() > MAX_FRAMES {
                return Err(ReError::plain("match limit exceeded"));
            }
            let ok = match &self.insts[pc] {
                Inst::Char(c) => {
                    text.get(pos).is_some_and(|&t| self.same(t, *c)) && step(&mut pc, &mut pos)
                }
                Inst::Any => text.get(pos).is_some_and(|&t| t != '\n') && step(&mut pc, &mut pos),
                Inst::Set(set) => {
                    text.get(pos).is_some_and(|&t| self.in_set(set, t)) && step(&mut pc, &mut pos)
                }
                Inst::Assert(a) => holds(*a, text, pos) && next(&mut pc),
                Inst::Save(n) => {
                    stack.push(Frame::Restore(*n, slots[*n]));
                    slots[*n] = pos;
                    next(&mut pc)
                }
                Inst::Split(a, b) => {
                    stack.push(Frame::Branch(*b, pos));
                    pc = *a;
                    true
                }
                Inst::Jmp(a) => {
                    pc = *a;
                    true
                }
                Inst::Loop { mark, head, exit } => {
                    pc = if slots[*mark] == pos { *exit } else { *head };
                    true
                }
                Inst::Done => {
                    if end.is_none_or(|e| e == pos) && skip != Some(pos) {
                        slots[0] = at;
                        slots[1] = pos;
                        return Ok(Some(self.caps(&slots)));
                    }
                    false
                }
            };
            if ok {
                continue;
            }
            match unwind(&mut stack, &mut slots) {
                Some((p, q)) => (pc, pos) = (p, q),
                None => return Ok(None),
            }
        }
    }

    fn caps(&self, slots: &[usize]) -> Caps {
        (0..=self.groups)
            .map(|g| {
                let (s, e) = (slots[2 * g], slots[2 * g + 1]);
                (s != usize::MAX && e != usize::MAX).then_some((s, e))
            })
            .collect()
    }

    fn same(&self, t: char, c: char) -> bool {
        t == c || (self.icase && fold(t) == c)
    }

    fn in_set(&self, set: &Set, t: char) -> bool {
        let hit = |c| set.items.iter().any(|i| item_has(i, c));
        let found = hit(t) || (self.icase && same_case(t, hit));
        found != set.negate
    }
}

/// One match: its text and where each group matched.
#[derive(Debug, Clone)]
pub struct Match {
    text: Vec<char>,
    caps: Caps,
}

impl Match {
    /// Group `n`'s span, or why there is no such group (`IndexError`).
    pub fn span(&self, n: i64) -> Result<Option<(usize, usize)>, &'static str> {
        usize::try_from(n)
            .ok()
            .and_then(|n| self.caps.get(n))
            .copied()
            .ok_or("no such group")
    }

    /// Group `n`'s text; `None` when it took no part.
    pub fn group(&self, n: i64) -> Result<Option<String>, &'static str> {
        Ok(self.span(n)?.map(|(s, e)| self.text[s..e].iter().collect()))
    }

    /// CPython's `repr`: `<re.Match object; span=(0, 1), match='a'>`.
    pub fn repr(&self, quote: impl Fn(&str) -> String) -> String {
        let (s, e) = self.caps[0].unwrap_or((0, 0));
        let whole: String = self.text[s..e].iter().collect();
        format!(
            "<re.Match object; span=({s}, {e}), match={}>",
            quote(&whole)
        )
    }
}

enum Frame {
    Branch(usize, usize),
    Restore(usize, usize),
}

fn next(pc: &mut usize) -> bool {
    *pc += 1;
    true
}

fn step(pc: &mut usize, pos: &mut usize) -> bool {
    *pos += 1;
    next(pc)
}

/// Pops to the latest branch, undoing slot writes on the way.
fn unwind(stack: &mut Vec<Frame>, slots: &mut [usize]) -> Option<(usize, usize)> {
    while let Some(f) = stack.pop() {
        match f {
            Frame::Restore(n, old) => slots[n] = old,
            Frame::Branch(pc, pos) => return Some((pc, pos)),
        }
    }
    None
}

fn holds(a: Assert, text: &[char], pos: usize) -> bool {
    let word = |i: Option<usize>| i.and_then(|i| text.get(i)).is_some_and(|&c| is_word(c));
    let edge = word(pos.checked_sub(1)) != word(Some(pos));
    match a {
        Assert::Start | Assert::AbsStart => pos == 0,
        Assert::End => pos == text.len() || (pos + 1 == text.len() && text[pos] == '\n'),
        Assert::AbsEnd => pos == text.len(),
        Assert::Word => edge,
        Assert::NotWord => !edge,
    }
}

fn item_has(item: &Item, c: char) -> bool {
    match *item {
        Item::Range(lo, hi) => lo <= c && c <= hi,
        Item::Digit(neg) => text::is_decimal_char(c) != neg,
        Item::Word(neg) => is_word(c) != neg,
        Item::Space(neg) => text::is_space(c) != neg,
    }
}

/// `\w`: `str.isalnum` or `_`.
fn is_word(c: char) -> bool {
    c == '_' || text::is_alnum_char(c)
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// What `re.I` compares: the simple lowercase, with CPython's extra
/// equivalences (`ı` with `i`, `ſ` with `s`) folded to one.
fn fold(c: char) -> char {
    text::re_fold(lower(c))
}

/// The simple uppercase: `c` itself when its mapping is several
/// characters (`ß`), as in CPython.
fn upper(c: char) -> char {
    let mut u = c.to_uppercase();
    match (u.next(), u.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// Whether `hit` holds for a character `re.I` treats as the same as
/// `t`: its fold, that one's uppercase, or one of the irregular rest.
fn same_case(t: char, hit: impl Fn(char) -> bool) -> bool {
    let f = fold(t);
    hit(f) || hit(upper(f)) || text::re_extra_hit(f, hit)
}

fn span_text(text: &[char], span: Option<(usize, usize)>) -> String {
    span.map_or_else(String::new, |(s, e)| text[s..e].iter().collect())
}

struct Compiler {
    insts: Vec<Inst>,
    slots: usize,
    icase: bool,
    /// Nodes compiled so far, which nested counts like `(a{0}){65535}`
    /// grow without emitting an instruction.
    work: usize,
}

impl Compiler {
    fn push(&mut self, i: Inst) -> Result<usize, ReError> {
        if self.insts.len() >= MAX_INSTS {
            return Err(ReError::plain("pattern is too large"));
        }
        self.insts.push(i);
        Ok(self.insts.len() - 1)
    }

    fn here(&self) -> usize {
        self.insts.len()
    }

    fn node(&mut self, n: &Node) -> Result<(), ReError> {
        self.work += 1;
        if self.work > MAX_WORK {
            return Err(ReError::plain("pattern is too large"));
        }
        match n {
            Node::Empty => {}
            Node::Char(c) => {
                let c = if self.icase { fold(*c) } else { *c };
                self.push(Inst::Char(c))?;
            }
            Node::Any => {
                self.push(Inst::Any)?;
            }
            Node::Set(s) => {
                self.push(Inst::Set(Rc::clone(s)))?;
            }
            Node::Assert(a) => {
                self.push(Inst::Assert(*a))?;
            }
            Node::Group(inner, None) => self.node(inner)?,
            Node::Group(inner, Some(k)) => {
                self.push(Inst::Save(2 * k))?;
                self.node(inner)?;
                self.push(Inst::Save(2 * k + 1))?;
            }
            Node::Cat(parts) => parts.iter().try_for_each(|p| self.node(p))?,
            Node::Alt(arms) => self.alt(arms)?,
            Node::Repeat {
                node,
                min,
                max,
                greedy,
            } => self.repeat(node, *min, *max, *greedy)?,
        }
        Ok(())
    }

    fn alt(&mut self, arms: &[Node]) -> Result<(), ReError> {
        let mut jumps = Vec::new();
        for (k, arm) in arms.iter().enumerate() {
            if k + 1 == arms.len() {
                self.node(arm)?;
                break;
            }
            let split = self.push(Inst::Split(0, 0))?;
            self.node(arm)?;
            jumps.push(self.push(Inst::Jmp(0))?);
            self.insts[split] = Inst::Split(split + 1, self.here());
        }
        for j in jumps {
            self.insts[j] = Inst::Jmp(self.here());
        }
        Ok(())
    }

    /// `min` copies of `node`, then a loop or `max - min` optional ones.
    fn repeat(
        &mut self,
        node: &Node,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    ) -> Result<(), ReError> {
        for _ in 0..min {
            self.node(node)?;
        }
        let Some(max) = max else {
            return self.star(node, greedy);
        };
        // A copy that matched nothing ends the repeat, as CPython's
        // `(a*?){0,2}` does; one mark serves every copy, which run in turn.
        let mark = nullable(node).then(|| {
            self.slots += 1;
            self.slots - 1
        });
        let (mut splits, mut loops) = (Vec::new(), Vec::new());
        for _ in min..max {
            splits.push(self.push(Inst::Split(0, 0))?);
            if let Some(mark) = mark {
                self.push(Inst::Save(mark))?;
            }
            self.node(node)?;
            if let Some(mark) = mark {
                let head = self.here() + 1;
                loops.push(self.push(Inst::Loop {
                    mark,
                    head,
                    exit: 0,
                })?);
            }
        }
        let exit = self.here();
        for s in splits {
            self.insts[s] = if greedy {
                Inst::Split(s + 1, exit)
            } else {
                Inst::Split(exit, s + 1)
            };
        }
        for l in loops {
            if let Inst::Loop { mark, head, .. } = self.insts[l] {
                self.insts[l] = Inst::Loop { mark, head, exit };
            }
        }
        Ok(())
    }

    fn star(&mut self, node: &Node, greedy: bool) -> Result<(), ReError> {
        let head = self.push(Inst::Split(0, 0))?;
        let mark = self.slots;
        self.slots += 1;
        self.push(Inst::Save(mark))?;
        self.node(node)?;
        let exit = self.here() + 1;
        self.push(Inst::Loop { mark, head, exit })?;
        self.insts[head] = if greedy {
            Inst::Split(head + 1, exit)
        } else {
            Inst::Split(exit, head + 1)
        };
        Ok(())
    }
}

/// Whether `node` can match the empty string.
fn nullable(node: &Node) -> bool {
    match node {
        Node::Empty | Node::Assert(_) => true,
        Node::Char(_) | Node::Any | Node::Set(_) => false,
        Node::Group(inner, _) => nullable(inner),
        Node::Cat(parts) => parts.iter().all(nullable),
        Node::Alt(arms) => arms.iter().any(nullable),
        Node::Repeat { node, min, .. } => *min == 0 || nullable(node),
    }
}

/// A `sub` replacement, parsed once: literal text and group references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template(Vec<Piece>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Lit(String),
    Group(usize),
}

impl Template {
    /// Parses `repl` as CPython does for a pattern of `groups` groups.
    pub fn new(repl: &str, groups: usize) -> Result<Template, ReError> {
        let s: Vec<char> = repl.chars().collect();
        let (mut out, mut lit, mut i) = (Vec::new(), String::new(), 0);
        while i < s.len() {
            let c = s[i];
            i += 1;
            if c != '\\' {
                lit.push(c);
                continue;
            }
            let (piece, used) = escape(&s[i..], groups, i - 1)?;
            i += used;
            match piece {
                Piece::Lit(t) => lit.push_str(&t),
                g => {
                    out.push(Piece::Lit(std::mem::take(&mut lit)));
                    out.push(g);
                }
            }
        }
        out.push(Piece::Lit(lit));
        Ok(Template(out))
    }

    fn expand(&self, text: &[char], caps: &Caps, out: &mut String) {
        for p in &self.0 {
            match p {
                Piece::Lit(t) => out.push_str(t),
                Piece::Group(g) => out.push_str(&span_text(text, caps.get(*g).copied().flatten())),
            }
        }
    }
}

/// One escape of a replacement, after its `\`: what it stands for and
/// how many characters it used.
fn escape(s: &[char], groups: usize, at: usize) -> Result<(Piece, usize), ReError> {
    let Some(&c) = s.first() else {
        return Err(ReError::at("bad escape (end of pattern)", at));
    };
    let lit = |t: &str, n| Ok((Piece::Lit(t.to_string()), n));
    match c {
        'g' => group_ref(s, groups, at + 1),
        '0' => octal(s),
        '1'..='9' => digits(s, groups, at + 1),
        'n' => lit("\n", 1),
        't' => lit("\t", 1),
        'r' => lit("\r", 1),
        'f' => lit("\x0c", 1),
        'v' => lit("\x0b", 1),
        'a' => lit("\x07", 1),
        'b' => lit("\x08", 1),
        '\\' => lit("\\", 1),
        c if c.is_ascii_alphabetic() => Err(ReError::at(&format!("bad escape \\{c}"), at)),
        c => lit(&format!("\\{c}"), 1),
    }
}

/// `\g<n>`; `at` is the position after the backslash. A name is a
/// named group, which `re` does not ship (D250).
fn group_ref(s: &[char], groups: usize, at: usize) -> Result<(Piece, usize), ReError> {
    if s.get(1) != Some(&'<') {
        return Err(ReError::at("missing <", at + 1));
    }
    let close = s.iter().position(|&c| c == '>');
    if close.is_none_or(|c| c == 2) && s.len() <= 2 + usize::from(close.is_some()) {
        return Err(ReError::at("missing group name", at + 2));
    }
    let Some(close) = close else {
        return Err(ReError::at("missing >, unterminated name", at + 2));
    };
    let name: String = s[2..close].iter().collect();
    let used = close + 1;
    match name.parse::<usize>() {
        Ok(g) if g <= groups => Ok((Piece::Group(g), used)),
        Ok(g) => Err(ReError::at(&format!("invalid group reference {g}"), at + 2)),
        Err(_)
            if name.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit()) =>
        {
            Err(ReError::unsupported("\\g<name>"))
        }
        Err(_) => Err(ReError::at(
            &format!("bad character in group name '{name}'"),
            at + 2,
        )),
    }
}

/// `\0` and up to two more octal digits.
fn octal(s: &[char]) -> Result<(Piece, usize), ReError> {
    let n = 1 + s[1..].iter().take(2).take_while(|c| c.is_digit(8)).count();
    let code = s[..n]
        .iter()
        .fold(0, |a, c| a * 8 + c.to_digit(8).unwrap_or(0));
    Ok((
        Piece::Lit(char::from_u32(code).unwrap_or('\0').to_string()),
        n,
    ))
}

/// `\1`..`\99`, or a three-digit octal escape.
fn digits(s: &[char], groups: usize, at: usize) -> Result<(Piece, usize), ReError> {
    if s.len() >= 3 && s[..3].iter().all(|c| c.is_digit(8)) && s[0] <= '3' {
        return octal3(s);
    }
    let n = 1 + usize::from(s.get(1).is_some_and(char::is_ascii_digit));
    let g: usize = s[..n]
        .iter()
        .collect::<String>()
        .parse()
        .unwrap_or(usize::MAX);
    if g > groups {
        return Err(ReError::at(&format!("invalid group reference {g}"), at));
    }
    Ok((Piece::Group(g), n))
}

fn octal3(s: &[char]) -> Result<(Piece, usize), ReError> {
    let code = s[..3]
        .iter()
        .fold(0, |a, c| a * 8 + c.to_digit(8).unwrap_or(0));
    Ok((
        Piece::Lit(char::from_u32(code).unwrap_or('\0').to_string()),
        3,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    enum Op {
        Find(Mode),
        Sub(&'static str, usize),
        Split(usize),
        Findall,
    }

    enum Out {
        Caps(Option<Caps>),
        Str(&'static str),
        List(&'static [&'static str]),
    }

    /// Generated from CPython 3.13: (pattern, `re.I`, text, call, result).
    #[rustfmt::skip]
    fn cases() -> Vec<(&'static str, bool, &'static str, Op, Out)> {
        vec![
        ("a+b", false, "xaaab", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((1, 5))]))),
        ("a+b", false, "xaaab", Op::Find(Mode::Match), Out::Caps(None)),
        ("a+b", false, "xaaab", Op::Find(Mode::Full), Out::Caps(None)),
        ("(a)|(b)", false, "b", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1)), None, Some((0, 1))]))),
        ("(a)|(b)", false, "b", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1)), None, Some((0, 1))]))),
        ("(a)|(b)", false, "b", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 1)), None, Some((0, 1))]))),
        ("(a*)*", false, "b", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 0)), Some((0, 0))]))),
        ("(a*)*", false, "b", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 0)), Some((0, 0))]))),
        ("(a*)*", false, "b", Op::Find(Mode::Full), Out::Caps(None)),
        ("(a*)+", false, "aab", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 2)), Some((2, 2))]))),
        ("(a*)+", false, "aab", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 2)), Some((2, 2))]))),
        ("(a*)+", false, "aab", Op::Find(Mode::Full), Out::Caps(None)),
        ("x*", false, "axb", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 0))]))),
        ("x*", false, "axb", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 0))]))),
        ("x*", false, "axb", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\d+", false, "ab\u{661}\u{662}\u{663}4", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 6))]))),
        ("\\d+", false, "ab\u{661}\u{662}\u{663}4", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\d+", false, "ab\u{661}\u{662}\u{663}4", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\w+", false, "h\u{e9}llo_w\u{f6}rld 9", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 11))]))),
        ("\\w+", false, "h\u{e9}llo_w\u{f6}rld 9", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 11))]))),
        ("\\w+", false, "h\u{e9}llo_w\u{f6}rld 9", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\s+", false, "a \u{2003}\u{a} b", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((1, 5))]))),
        ("\\s+", false, "a \u{2003}\u{a} b", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\s+", false, "a \u{2003}\u{a} b", Op::Find(Mode::Full), Out::Caps(None)),
        ("^\\d{3}-\\d{4}$", false, "555-1234\u{a}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 8))]))),
        ("^\\d{3}-\\d{4}$", false, "555-1234\u{a}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 8))]))),
        ("^\\d{3}-\\d{4}$", false, "555-1234\u{a}", Op::Find(Mode::Full), Out::Caps(None)),
        ("^a", false, "ba", Op::Find(Mode::Search), Out::Caps(None)),
        ("^a", false, "ba", Op::Find(Mode::Match), Out::Caps(None)),
        ("^a", false, "ba", Op::Find(Mode::Full), Out::Caps(None)),
        ("a$", false, "a\u{a}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("a$", false, "a\u{a}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("a$", false, "a\u{a}", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\Aab\\Z", false, "ab", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 2))]))),
        ("\\Aab\\Z", false, "ab", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 2))]))),
        ("\\Aab\\Z", false, "ab", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 2))]))),
        ("\\bfoo\\b", false, "a foo b", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 5))]))),
        ("\\bfoo\\b", false, "a foo b", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\bfoo\\b", false, "a foo b", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\Boo", false, "foo", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((1, 3))]))),
        ("\\Boo", false, "foo", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\Boo", false, "foo", Op::Find(Mode::Full), Out::Caps(None)),
        ("a.c", false, "a\u{a}c abc", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((4, 7))]))),
        ("a.c", false, "a\u{a}c abc", Op::Find(Mode::Match), Out::Caps(None)),
        ("a.c", false, "a\u{a}c abc", Op::Find(Mode::Full), Out::Caps(None)),
        ("[a-c]+", false, "xxabcabcd", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 8))]))),
        ("[a-c]+", false, "xxabcabcd", Op::Find(Mode::Match), Out::Caps(None)),
        ("[a-c]+", false, "xxabcabcd", Op::Find(Mode::Full), Out::Caps(None)),
        ("[^a-c]+", false, "abxyzc", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 5))]))),
        ("[^a-c]+", false, "abxyzc", Op::Find(Mode::Match), Out::Caps(None)),
        ("[^a-c]+", false, "abxyzc", Op::Find(Mode::Full), Out::Caps(None)),
        ("[\\d_]+", false, "ab12_3", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 6))]))),
        ("[\\d_]+", false, "ab12_3", Op::Find(Mode::Match), Out::Caps(None)),
        ("[\\d_]+", false, "ab12_3", Op::Find(Mode::Full), Out::Caps(None)),
        ("[]a]+", false, "x]a]", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((1, 4))]))),
        ("[]a]+", false, "x]a]", Op::Find(Mode::Match), Out::Caps(None)),
        ("[]a]+", false, "x]a]", Op::Find(Mode::Full), Out::Caps(None)),
        ("[a\\-z]+", false, "a-z", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 3))]))),
        ("[a\\-z]+", false, "a-z", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 3))]))),
        ("[a\\-z]+", false, "a-z", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 3))]))),
        ("a{2}", false, "aaaa", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 2))]))),
        ("a{2}", false, "aaaa", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 2))]))),
        ("a{2}", false, "aaaa", Op::Find(Mode::Full), Out::Caps(None)),
        ("a{2,}", false, "aaaa", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 4))]))),
        ("a{2,}", false, "aaaa", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 4))]))),
        ("a{2,}", false, "aaaa", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 4))]))),
        ("a{,2}", false, "aaaa", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 2))]))),
        ("a{,2}", false, "aaaa", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 2))]))),
        ("a{,2}", false, "aaaa", Op::Find(Mode::Full), Out::Caps(None)),
        ("a{1,3}?", false, "aaaa", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("a{1,3}?", false, "aaaa", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("a{1,3}?", false, "aaaa", Op::Find(Mode::Full), Out::Caps(None)),
        ("a{", false, "a{", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 2))]))),
        ("a{", false, "a{", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 2))]))),
        ("a{", false, "a{", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 2))]))),
        ("a|ab", false, "ab", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("a|ab", false, "ab", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("a|ab", false, "ab", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 2))]))),
        ("(a|ab)(c|bcd)", false, "abcd", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 4)), Some((0, 1)), Some((1, 4))]))),
        ("(a|ab)(c|bcd)", false, "abcd", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 4)), Some((0, 1)), Some((1, 4))]))),
        ("(a|ab)(c|bcd)", false, "abcd", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 4)), Some((0, 1)), Some((1, 4))]))),
        ("a*?b", false, "aaab", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 4))]))),
        ("a*?b", false, "aaab", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 4))]))),
        ("a*?b", false, "aaab", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 4))]))),
        ("(\\w+)@(\\w+)\\.com", false, "x joe@site.com y", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 14)), Some((2, 5)), Some((6, 10))]))),
        ("(\\w+)@(\\w+)\\.com", false, "x joe@site.com y", Op::Find(Mode::Match), Out::Caps(None)),
        ("(\\w+)@(\\w+)\\.com", false, "x joe@site.com y", Op::Find(Mode::Full), Out::Caps(None)),
        ("(?:ab)+", false, "ababab", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 6))]))),
        ("(?:ab)+", false, "ababab", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 6))]))),
        ("(?:ab)+", false, "ababab", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 6))]))),
        ("hello", true, "Say HeLLo", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((4, 9))]))),
        ("hello", true, "Say HeLLo", Op::Find(Mode::Match), Out::Caps(None)),
        ("hello", true, "Say HeLLo", Op::Find(Mode::Full), Out::Caps(None)),
        ("[a-z]+", true, "ABC", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 3))]))),
        ("[a-z]+", true, "ABC", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 3))]))),
        ("[a-z]+", true, "ABC", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 3))]))),
        ("stra\u{df}e", true, "STRASSE", Op::Find(Mode::Search), Out::Caps(None)),
        ("stra\u{df}e", true, "STRASSE", Op::Find(Mode::Match), Out::Caps(None)),
        ("stra\u{df}e", true, "STRASSE", Op::Find(Mode::Full), Out::Caps(None)),
        ("k", true, "\u{212a}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("k", true, "\u{212a}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("k", true, "\u{212a}", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\u{131}", true, "I", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\u{131}", true, "I", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\u{131}", true, "I", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\u{3c3}", true, "\u{3c2}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\u{3c3}", true, "\u{3c2}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\u{3c3}", true, "\u{3c2}", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 1))]))),
        ("", false, "abc", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 0))]))),
        ("", false, "abc", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 0))]))),
        ("", false, "abc", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\x41\\u00e9\\n", false, "A\u{e9}\u{a}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 3))]))),
        ("\\x41\\u00e9\\n", false, "A\u{e9}\u{a}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 3))]))),
        ("\\x41\\u00e9\\n", false, "A\u{e9}\u{a}", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 3))]))),
        ("\\.", false, "a.b", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((1, 2))]))),
        ("\\.", false, "a.b", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\.", false, "a.b", Op::Find(Mode::Full), Out::Caps(None)),
        ("(a)(b)?", false, "a", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1)), Some((0, 1)), None]))),
        ("(a)(b)?", false, "a", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1)), Some((0, 1)), None]))),
        ("(a)(b)?", false, "a", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 1)), Some((0, 1)), None]))),
        ("\u{e9}+", false, "\u{e9}\u{e9}\u{e9}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 3))]))),
        ("\u{e9}+", false, "\u{e9}\u{e9}\u{e9}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 3))]))),
        ("\u{e9}+", false, "\u{e9}\u{e9}\u{e9}", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 3))]))),
        ("\\W+", false, "ab-+cd", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 4))]))),
        ("\\W+", false, "ab-+cd", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\W+", false, "ab-+cd", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\S+", false, "  ab  ", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 4))]))),
        ("\\S+", false, "  ab  ", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\S+", false, "  ab  ", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\D+", false, "12ab34", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((2, 4))]))),
        ("\\D+", false, "12ab34", Op::Find(Mode::Match), Out::Caps(None)),
        ("\\D+", false, "12ab34", Op::Find(Mode::Full), Out::Caps(None)),
        ("(a+)(b+)", false, "aabbb", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 5)), Some((0, 2)), Some((2, 5))]))),
        ("(a+)(b+)", false, "aabbb", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 5)), Some((0, 2)), Some((2, 5))]))),
        ("(a+)(b+)", false, "aabbb", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 5)), Some((0, 2)), Some((2, 5))]))),
        ("((a)|(b))+", false, "ab", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 2)), Some((1, 2)), Some((0, 1)), Some((1, 2))]))),
        ("((a)|(b))+", false, "ab", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 2)), Some((1, 2)), Some((0, 1)), Some((1, 2))]))),
        ("((a)|(b))+", false, "ab", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 2)), Some((1, 2)), Some((0, 1)), Some((1, 2))]))),
        ("(?:a|b)*c", false, "ababc", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 5))]))),
        ("(?:a|b)*c", false, "ababc", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 5))]))),
        ("(?:a|b)*c", false, "ababc", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 5))]))),
        ("[\\w.]+", false, "a.b c", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 3))]))),
        ("[\\w.]+", false, "a.b c", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 3))]))),
        ("[\\w.]+", false, "a.b c", Op::Find(Mode::Full), Out::Caps(None)),
        ("\\0", false, "\u{0}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\\0", false, "\u{0}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\\0", false, "\u{0}", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\\x00", false, "\u{0}", Op::Find(Mode::Search), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\\x00", false, "\u{0}", Op::Find(Mode::Match), Out::Caps(Some(vec![Some((0, 1))]))),
        ("\\x00", false, "\u{0}", Op::Find(Mode::Full), Out::Caps(Some(vec![Some((0, 1))]))),
        ("x*", false, "abxd", Op::Sub("-", 0), Out::Str("-a-b--d-")),
        ("(a)(b)?", false, "ab a", Op::Sub("[\\1|\\2]", 0), Out::Str("[a|b] [a|]")),
        ("\\d", false, "a1b22", Op::Sub("<\\g<0>>", 0), Out::Str("a<1>b<2><2>")),
        ("(\\w+) (\\w+)", false, "hello world", Op::Sub("\\2 \\1", 0), Out::Str("world hello")),
        ("a", false, "a", Op::Sub("\\n\\t\\\\", 0), Out::Str("\u{a}\u{9}\\")),
        ("a", false, "a", Op::Sub("\\.", 0), Out::Str("\\.")),
        ("b*", false, "abc", Op::Sub("-", 0), Out::Str("-a--c-")),
        ("", false, "abc", Op::Sub("-", 0), Out::Str("-a-b-c-")),
        ("a", false, "aaa", Op::Sub("x", 0), Out::Str("xxx")),
        ("a", false, "aaa", Op::Sub("x", 2), Out::Str("xxa")),
        ("x*", false, "abc", Op::Sub("-", 2), Out::Str("-a-bc")),
        ("x*", false, "axb", Op::Split(0), Out::List(&["", "a", "", "b", ""])),
        (",", false, "a,b,,c", Op::Split(0), Out::List(&["a", "b", "", "c"])),
        (",", false, "a,b,,c", Op::Split(2), Out::List(&["a", "b", ",c"])),
        ("\\s+", false, " a  b ", Op::Split(0), Out::List(&["", "a", "b", ""])),
        ("", false, "abc", Op::Split(0), Out::List(&["", "a", "b", "c", ""])),
        ("b*", false, "abc", Op::Split(0), Out::List(&["", "a", "", "c", ""])),
        ("[,;]", false, "a;b,c", Op::Split(0), Out::List(&["a", "b", "c"])),
        ("\\d+", false, "a1b22c333", Op::Findall, Out::List(&["1", "22", "333"])),
        ("(\\d)", false, "1a2", Op::Findall, Out::List(&["1", "2"])),
        ("x*", false, "axb", Op::Findall, Out::List(&["", "x", "", ""])),
        ("(a)|b", false, "ab", Op::Findall, Out::List(&["a", ""])),
        ("\\b", false, "ab cd", Op::Findall, Out::List(&["", "", "", ""])),
        ("^", false, "ab", Op::Findall, Out::List(&[""])),
        ("$", false, "ab\u{a}", Op::Findall, Out::List(&["", ""]))
        ]
    }

    #[test]
    fn engine_agrees_with_cpython() {
        for (pat, icase, text, op, want) in cases() {
            let p = Pattern::new(pat, icase).unwrap_or_else(|e| panic!("{pat:?}: {e}"));
            let t: Vec<char> = text.chars().collect();
            let who = format!("{pat:?} on {text:?}");
            match (op, want) {
                (Op::Find(m), Out::Caps(w)) => {
                    assert_eq!(p.find(&t, 0, m, false).ok(), Some(w), "{who}")
                }
                (Op::Sub(r, n), Out::Str(w)) => {
                    let tpl = Template::new(r, p.groups()).unwrap_or_else(|e| panic!("{r:?}: {e}"));
                    assert_eq!(p.sub(&tpl, &t, n).as_deref(), Ok(w), "{who}");
                }
                (Op::Split(n), Out::List(w)) => assert_eq!(
                    p.split(&t, n).ok().as_deref(),
                    Some(
                        w.iter()
                            .map(|s| s.to_string())
                            .collect::<Vec<_>>()
                            .as_slice()
                    ),
                    "{who}"
                ),
                (Op::Findall, Out::List(w)) => assert_eq!(
                    p.findall(&t).ok().as_deref(),
                    Some(
                        w.iter()
                            .map(|s| s.to_string())
                            .collect::<Vec<_>>()
                            .as_slice()
                    ),
                    "{who}"
                ),
                _ => panic!("bad case {who}"),
            }
        }
    }

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn catastrophic_backtracking_hits_the_step_limit() {
        let p = Pattern::new("(a+)+b", false).unwrap();
        let t = chars(&"a".repeat(40));
        let e = p.find(&t, 0, Mode::Search, false).unwrap_err();
        assert_eq!(e.to_string(), "match limit exceeded");
    }

    #[test]
    fn icase_sets_use_cpythons_case_classes() {
        // Each row was checked against CPython 3.13 for every code point.
        let hit = |pat: &str, t: &str| {
            let p = Pattern::new(pat, true).unwrap();
            p.find(&chars(t), 0, Mode::Full, false).unwrap().is_some()
        };
        for (pat, t, want) in [
            ("[i]", "\u{131}", true),
            ("[\u{212a}]", "k", true),
            ("[a-z]", "\u{212a}", true),
            ("[\u{1000}-\u{212a}]", "k", true),
            ("[\u{1000}-\u{212a}]", "K", true),
            ("[^\u{1000}-\u{212a}]", "k", false),
            ("[^\u{1000}-\u{212a}]", "a", true),
            ("[S]", "\u{df}", false),
            ("[^S]", "\u{df}", true),
            ("[\u{432}]", "\u{1c80}", true),
            ("[\u{1c80}]", "\u{412}", true),
            ("[\u{1c5}]", "\u{1c6}", true),
            ("\u{1c80}", "\u{412}", true),
            ("[\u{3c3}]", "\u{3c2}", true),
        ] {
            assert_eq!(hit(pat, t), want, "{pat:?} on {t:?}");
        }
    }

    #[test]
    fn an_empty_optional_iteration_ends_a_bounded_repeat() {
        // Captured text of group 1, from CPython 3.13.
        for (pat, text, want) in [
            ("(a*?){0,2}", "a", ""),
            ("(a*){0,2}", "a", ""),
            ("(a*?){0,3}", "aa", ""),
            ("(a?){2,4}", "a", ""),
            ("(a*?){1,2}", "a", "a"),
        ] {
            let p = Pattern::new(pat, false).unwrap();
            let t = chars(text);
            let caps = p.find(&t, 0, Mode::Full, false).unwrap().unwrap();
            assert_eq!(span_text(&t, caps[1]), want, "{pat:?} on {text:?}");
        }
    }

    #[test]
    fn repeat_bounds_are_kept_or_refused() {
        for p in ["a{70000}", "a{70000,66000}", "a{99999999999}", "a{1,70000}"] {
            assert!(Pattern::new(p, false).is_err(), "{p}");
        }
        assert_eq!(
            Pattern::new("a{70000,66000}", false)
                .unwrap_err()
                .to_string(),
            "min repeat greater than max repeat at position 2"
        );
        assert!(Pattern::new("a{65535}", false).is_ok());
    }

    #[test]
    fn nested_empty_repeats_are_bounded_at_compile_time() {
        let p = "(?:(?:(?:(?:a{0}){65535}){65535}){65535}){65535}";
        assert_eq!(
            Pattern::new(p, false).unwrap_err().to_string(),
            "pattern is too large"
        );
    }

    #[test]
    fn the_step_limit_spans_every_start_of_a_search() {
        let p = Pattern::new("a+b", false).unwrap();
        let t = chars(&"a".repeat(6000));
        let e = p.find(&t, 0, Mode::Search, false).unwrap_err();
        assert_eq!(e.to_string(), "match limit exceeded");
    }

    #[test]
    fn a_huge_repeat_is_refused_not_unrolled_forever() {
        assert!(Pattern::new("(a{1000}){1000}", false).is_err());
    }

    #[test]
    fn replacement_errors_read_as_cpythons() {
        for (r, msg) in [
            ("\\2", "invalid group reference 2 at position 1"),
            ("\\g<x>", "`\\g<name>` of `re` is not supported yet"),
            ("\\g<1", "missing >, unterminated name at position 3"),
            ("\\g<", "missing group name at position 3"),
            ("\\g", "missing < at position 2"),
            ("\\g<>", "missing group name at position 3"),
            ("\\g<9>", "invalid group reference 9 at position 3"),
            ("\\g<-1>", "bad character in group name '-1' at position 3"),
            ("\\q", "bad escape \\q at position 0"),
            ("a\\", "bad escape (end of pattern) at position 1"),
        ] {
            assert_eq!(Template::new(r, 1).unwrap_err().to_string(), msg, "{r:?}");
        }
    }

    #[test]
    fn a_search_start_is_where_matching_resumes() {
        let p = Pattern::new("a", false).unwrap();
        let t = chars("aba");
        let caps = p.find(&t, 1, Mode::Search, false).unwrap();
        assert_eq!(caps, Some(vec![Some((2, 3))]));
    }
}

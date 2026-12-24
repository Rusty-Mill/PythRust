//! `re` pattern parser (D250): pattern text to a [`Node`] tree, with
//! CPython's messages and positions for the syntax errors Pythrust
//! shares. Safe, I/O-free; the runtime and the interpreter compile this
//! file. Positions count code points (D49).

use std::fmt;
use std::rc::Rc;

/// An invalid or unsupported pattern: CPython's `re.error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReError {
    pub msg: String,
    pub pos: Option<usize>,
}

impl ReError {
    pub(crate) fn at(msg: &str, pos: usize) -> ReError {
        ReError {
            msg: msg.to_string(),
            pos: Some(pos),
        }
    }

    pub(crate) fn plain(msg: impl Into<String>) -> ReError {
        ReError {
            msg: msg.into(),
            pos: None,
        }
    }

    /// The named error for a construct `re` does not ship (D250).
    pub(crate) fn unsupported(what: &str) -> ReError {
        ReError::plain(format!("`{what}` of `re` is not supported yet"))
    }
}

impl fmt::Display for ReError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pos {
            Some(p) => write!(f, "{} at position {p}", self.msg),
            None => f.write_str(&self.msg),
        }
    }
}

/// One member of a character set. The flag is "negated" (`\D`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

/// `[...]`, or the one class a `\d` stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    pub negate: bool,
    pub items: Vec<Item>,
}

/// A zero-width test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assert {
    Start,
    End,
    AbsStart,
    AbsEnd,
    Word,
    NotWord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Empty,
    Char(char),
    Any,
    Set(Rc<Set>),
    Assert(Assert),
    /// A group, with its capture number when it captures.
    Group(Box<Node>, Option<usize>),
    Cat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
}

/// A parsed pattern and how many groups capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub node: Node,
    pub groups: usize,
}

/// Groups nested deeper than this are an error (D252).
const MAX_DEPTH: usize = 200;
/// The largest repeat count; CPython allows more, the engine unrolls.
const MAX_REPEAT: u32 = 65_535;

/// Parses `pattern`.
pub fn parse(pattern: &str) -> Result<Parsed, ReError> {
    let mut p = Parser {
        s: pattern.chars().collect(),
        i: 0,
        groups: 0,
    };
    let node = p.alt(0)?;
    if p.i < p.s.len() {
        return Err(ReError::at("unbalanced parenthesis", p.i));
    }
    Ok(Parsed {
        node,
        groups: p.groups,
    })
}

struct Parser {
    s: Vec<char>,
    i: usize,
    groups: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn peek_at(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let hit = self.peek() == Some(c);
        self.i += usize::from(hit);
        hit
    }

    fn alt(&mut self, depth: usize) -> Result<Node, ReError> {
        let mut arms = vec![self.cat(depth)?];
        while self.eat('|') {
            arms.push(self.cat(depth)?);
        }
        Ok(match arms.len() {
            1 => arms.remove(0),
            _ => Node::Alt(arms),
        })
    }

    fn cat(&mut self, depth: usize) -> Result<Node, ReError> {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || (c == ')' && depth > 0) {
                break;
            }
            let atom = self.atom(depth)?;
            parts.push(self.quantified(atom)?);
        }
        Ok(match parts.len() {
            0 => Node::Empty,
            1 => parts.remove(0),
            _ => Node::Cat(parts),
        })
    }

    fn atom(&mut self, depth: usize) -> Result<Node, ReError> {
        let at = self.i;
        let Some(c) = self.peek() else {
            return Ok(Node::Empty);
        };
        self.i += 1;
        match c {
            '(' => self.group(at, depth),
            ')' => Err(ReError::at("unbalanced parenthesis", at)),
            '[' => self.set(at).map(|s| Node::Set(Rc::new(s))),
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Assert(Assert::Start)),
            '$' => Ok(Node::Assert(Assert::End)),
            '\\' => self.escape(at),
            '*' | '+' | '?' => Err(ReError::at("nothing to repeat", at)),
            '{' if self.braces(at).is_some() => Err(ReError::at("nothing to repeat", at)),
            c => Ok(Node::Char(c)),
        }
    }

    fn group(&mut self, at: usize, depth: usize) -> Result<Node, ReError> {
        if depth >= MAX_DEPTH {
            return Err(ReError::plain("pattern nests groups too deeply"));
        }
        let mut capture = None;
        if self.eat('?') {
            self.extension()?;
        } else {
            self.groups += 1;
            capture = Some(self.groups);
        }
        let inner = self.alt(depth + 1)?;
        if !self.eat(')') {
            return Err(ReError::at("missing ), unterminated subpattern", at));
        }
        Ok(Node::Group(Box::new(inner), capture))
    }

    /// After `(?`: only `:` is supported.
    fn extension(&mut self) -> Result<(), ReError> {
        let at = self.i;
        let Some(c) = self.peek() else {
            return Err(ReError::at("unexpected end of pattern", at));
        };
        self.i += 1;
        let named = match (c, self.peek()) {
            (':', _) => return Ok(()),
            ('P', _) => "(?P<name>...)",
            ('=' | '!', _) => "lookahead",
            ('<', Some('=' | '!')) => "lookbehind",
            ('<', _) => "(?<name>...)",
            ('(', _) => "conditional group",
            ('>', _) => "atomic group",
            ('#', _) => "comment group",
            ('a' | 'i' | 'L' | 'm' | 's' | 'u' | 'x' | '-', _) => "inline flags",
            _ => return Err(ReError::at(&format!("unknown extension ?{c}"), at)),
        };
        Err(ReError::unsupported(named))
    }

    /// After an atom: its quantifier, if any.
    fn quantified(&mut self, atom: Node) -> Result<Node, ReError> {
        let at = self.i;
        let (min, max) = match self.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => match self.braces(at) {
                Some(((lo, hi), end)) => {
                    self.i = end - 1;
                    (lo, hi)
                }
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        self.i += 1;
        if matches!(atom, Node::Assert(_) | Node::Empty) {
            return Err(ReError::at("nothing to repeat", at));
        }
        if max.is_some_and(|m| m < min) {
            return Err(ReError::at("min repeat greater than max repeat", at + 1));
        }
        if min.max(max.unwrap_or(0)) > MAX_REPEAT {
            return Err(ReError::plain("pattern is too large"));
        }
        let greedy = !self.eat('?');
        if self.peek() == Some('+') {
            return Err(ReError::unsupported("possessive quantifier"));
        }
        let more = self.peek().is_some_and(|c| matches!(c, '*' | '+' | '?'))
            || (self.peek() == Some('{') && self.braces(self.i).is_some());
        if more {
            return Err(ReError::at("multiple repeat", self.i));
        }
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    /// `{m}`, `{m,}`, `{,n}` or `{m,n}` at `at`: the bounds and the
    /// index after the `}`; `None` when it is not a quantifier (the `{`
    /// is then a literal).
    #[allow(clippy::type_complexity)]
    fn braces(&self, at: usize) -> Option<((u32, Option<u32>), usize)> {
        let mut k = at + 1;
        let num = |k: &mut usize| -> Option<u32> {
            let from = *k;
            while self.s.get(*k).is_some_and(char::is_ascii_digit) {
                *k += 1;
            }
            let digits: String = self.s[from..*k].iter().collect();
            (!digits.is_empty()).then(|| digits.parse::<u32>().unwrap_or(u32::MAX))
        };
        let lo = num(&mut k);
        let (lo, hi) = if self.s.get(k) == Some(&',') {
            k += 1;
            (lo.unwrap_or(0), num(&mut k))
        } else {
            (lo?, lo)
        };
        (self.s.get(k) == Some(&'}')).then_some(())?;
        Some(((lo, hi), k + 1))
    }

    /// After `\` outside a set.
    fn escape(&mut self, at: usize) -> Result<Node, ReError> {
        let Some(c) = self.peek() else {
            return Err(ReError::at("bad escape (end of pattern)", at));
        };
        self.i += 1;
        let class = |item| {
            Node::Set(Rc::new(Set {
                negate: false,
                items: vec![item],
            }))
        };
        Ok(match c {
            'd' | 'D' => class(Item::Digit(c == 'D')),
            'w' | 'W' => class(Item::Word(c == 'W')),
            's' | 'S' => class(Item::Space(c == 'S')),
            'b' => Node::Assert(Assert::Word),
            'B' => Node::Assert(Assert::NotWord),
            'A' => Node::Assert(Assert::AbsStart),
            'Z' => Node::Assert(Assert::AbsEnd),
            '1'..='9' => return Err(ReError::unsupported("backreference")),
            'N' => return Err(ReError::unsupported("\\N{name}")),
            c => Node::Char(self.char_escape(c, at)?),
        })
    }

    /// The code point of an escape that names one (`\n`, `\x41`, `\.`).
    fn char_escape(&mut self, c: char, at: usize) -> Result<char, ReError> {
        let hex = |p: &mut Parser, n: usize| -> Result<char, ReError> {
            let digits: String = (0..n).filter_map(|k| p.peek_at(k)).collect();
            let code = (digits.len() == n && digits.chars().all(|d| d.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(&digits, 16).ok())
                .flatten()
                .and_then(char::from_u32);
            p.i += n;
            code.ok_or_else(|| ReError::at(&format!("incomplete escape \\{c}{digits}"), at))
        };
        Ok(match c {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'f' => '\x0c',
            'v' => '\x0b',
            'a' => '\x07',
            '0' => self.octal(0),
            'x' => hex(self, 2)?,
            'u' => hex(self, 4)?,
            'U' => hex(self, 8)?,
            c if c.is_ascii_alphanumeric() => {
                return Err(ReError::at(&format!("bad escape \\{c}"), at));
            }
            c => c,
        })
    }

    /// Up to two more octal digits after a `\0`, folded into `first`.
    fn octal(&mut self, first: u32) -> char {
        let mut code = first;
        for _ in 0..2 {
            let Some(d) = self.peek().and_then(|c| c.to_digit(8)) else {
                break;
            };
            code = code * 8 + d;
            self.i += 1;
        }
        char::from_u32(code).unwrap_or('\0')
    }

    /// After `[` at `at`.
    fn set(&mut self, at: usize) -> Result<Set, ReError> {
        let negate = self.eat('^');
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let Some(c) = self.peek() else {
                return Err(ReError::at("unterminated character set", at));
            };
            if c == ']' && !first {
                self.i += 1;
                return Ok(Set { negate, items });
            }
            first = false;
            let start = self.i;
            match self.set_atom(at)? {
                Atom::Class(item) => {
                    self.reject_range(start)?;
                    items.push(item);
                }
                Atom::Char(lo) => items.push(self.range_from(lo, start)?),
            }
        }
    }

    /// `lo`, or `lo-hi` when a `-` and a character follow.
    fn range_from(&mut self, lo: char, start: usize) -> Result<Item, ReError> {
        if self.peek() != Some('-') || matches!(self.peek_at(1), None | Some(']')) {
            return Ok(Item::Range(lo, lo));
        }
        self.i += 1;
        let Atom::Char(hi) = self.set_atom(start)? else {
            return Err(self.bad_range(start));
        };
        if hi < lo {
            return Err(self.bad_range(start));
        }
        Ok(Item::Range(lo, hi))
    }

    /// A class like `\d` cannot start a range.
    fn reject_range(&self, start: usize) -> Result<(), ReError> {
        if self.peek() == Some('-') && !matches!(self.peek_at(1), None | Some(']')) {
            return Err(self.bad_range(start));
        }
        Ok(())
    }

    fn bad_range(&self, start: usize) -> ReError {
        let text: String = self.s[start..self.i.min(self.s.len())].iter().collect();
        ReError::at(&format!("bad character range {text}"), start)
    }

    fn set_atom(&mut self, set_at: usize) -> Result<Atom, ReError> {
        let at = self.i;
        let Some(c) = self.peek() else {
            return Err(ReError::at("unterminated character set", set_at));
        };
        self.i += 1;
        if c != '\\' {
            return Ok(Atom::Char(c));
        }
        let Some(e) = self.peek() else {
            return Err(ReError::at("bad escape (end of pattern)", at));
        };
        self.i += 1;
        Ok(match e {
            'd' | 'D' => Atom::Class(Item::Digit(e == 'D')),
            'w' | 'W' => Atom::Class(Item::Word(e == 'W')),
            's' | 'S' => Atom::Class(Item::Space(e == 'S')),
            'b' => Atom::Char('\x08'),
            'N' => return Err(ReError::unsupported("\\N{name}")),
            '1'..='7' => Atom::Char(self.octal(e.to_digit(8).unwrap_or(0))),
            '8' | '9' => return Err(ReError::at(&format!("bad escape \\{e}"), at)),
            e => Atom::Char(self.char_escape(e, at)?),
        })
    }
}

enum Atom {
    Char(char),
    Class(Item),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(p: &str) -> String {
        parse(p).map_or_else(|e| e.to_string(), |n| format!("ok {n:?}"))
    }

    #[test]
    fn syntax_errors_read_as_cpythons() {
        assert_eq!(err("["), "unterminated character set at position 0");
        assert_eq!(
            err("a(b"),
            "missing ), unterminated subpattern at position 1"
        );
        assert_eq!(err("a)"), "unbalanced parenthesis at position 1");
        assert_eq!(err("*a"), "nothing to repeat at position 0");
        assert_eq!(err("a**"), "multiple repeat at position 2");
        assert_eq!(err("^*"), "nothing to repeat at position 1");
        assert_eq!(err("\\q"), "bad escape \\q at position 0");
        assert_eq!(err("a\\"), "bad escape (end of pattern) at position 1");
        assert_eq!(err("[z-a]"), "bad character range z-a at position 1");
        assert_eq!(
            err("a{3,2}"),
            "min repeat greater than max repeat at position 2"
        );
        assert_eq!(err("\\x4"), "incomplete escape \\x4 at position 0");
    }

    #[test]
    fn unshipped_constructs_are_named() {
        for (p, what) in [
            ("(?=a)", "lookahead"),
            ("(?<!a)", "lookbehind"),
            ("(?P<n>a)", "(?P<name>...)"),
            ("(?i)a", "inline flags"),
            ("(a)\\1", "backreference"),
            ("a*+", "possessive quantifier"),
        ] {
            assert_eq!(
                err(p),
                format!("`{what}` of `re` is not supported yet"),
                "{p}"
            );
        }
    }

    #[test]
    fn a_brace_that_is_not_a_quantifier_is_a_literal() {
        assert_eq!(parse("a{").map(|p| p.node), parse("a\\{").map(|p| p.node));
        assert!(parse("a{,3}").is_ok());
        assert_eq!(err("{2}"), "nothing to repeat at position 0");
        assert!(parse("{x}").is_ok());
    }

    #[test]
    fn groups_are_numbered_by_their_open_paren() {
        assert_eq!(parse("(a(b))(?:c)(d)").map(|p| p.groups), Ok(3));
    }

    #[test]
    fn nesting_is_bounded() {
        let deep = format!("{}a{}", "(".repeat(201), ")".repeat(201));
        assert_eq!(err(&deep), "pattern nests groups too deeply");
        let ok = format!("{}a{}", "(".repeat(200), ")".repeat(200));
        assert!(parse(&ok).is_ok());
    }
}

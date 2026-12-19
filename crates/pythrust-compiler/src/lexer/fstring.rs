//! f-strings (D217): `f"text {expr!r:spec} text"`, one token whose pieces
//! are literal text and fields. A field's expression is lexed on its own,
//! with spans moved to where it stands, so the parser reads it like any
//! other expression.
//!
//! Refused by name: `=` (debug), `!a`, a `{}` inside a spec, the `rf` and
//! `fr` prefixes (the caller), and triple quotes.

use super::{error, Lexer};
use crate::diag::{Diagnostic, Result};
use crate::span::Span;
use crate::token::{FField, FPiece, Token, TokenKind};

/// Fields inside fields (`f"{f'{x}'}"`) this deep are refused: each
/// level lexes recursively.
const MAX_NESTING: usize = 20;

impl Lexer<'_> {
    /// An f-string whose prefix starts at `start`; `self.pos` is at its
    /// opening quote.
    pub(super) fn fstring(&mut self, start: usize) -> Result<()> {
        let quote = self.src.as_bytes()[self.pos];
        if self.peek_at(1) == Some(quote) && self.peek_at(2) == Some(quote) {
            let span = Span {
                start,
                end: self.pos + 3,
            };
            return Err(error(span, "triple-quoted strings are not supported yet"));
        }
        self.pos += 1;
        let mut pieces = Vec::new();
        let mut lit = String::new();
        loop {
            let so_far = Span {
                start,
                end: self.pos,
            };
            match self.peek_char() {
                None | Some('\n' | '\r') => return Err(error(so_far, "unterminated string")),
                Some(c) if c == quote as char => break,
                Some('\\') => self.escape(&mut lit, start)?,
                Some('{') if self.peek_at(1) == Some(b'{') => self.literal('{', &mut lit),
                Some('}') if self.peek_at(1) == Some(b'}') => self.literal('}', &mut lit),
                Some('}') => return Err(error(so_far, "f-string: single '}' is not allowed")),
                Some('{') => {
                    flush(&mut pieces, &mut lit);
                    pieces.push(FPiece::Field(self.field(start, quote)?));
                }
                Some(c) => {
                    lit.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
        self.pos += 1;
        flush(&mut pieces, &mut lit);
        let span = Span {
            start,
            end: self.pos,
        };
        self.push(TokenKind::FStr(pieces), span);
        Ok(())
    }

    /// A doubled brace: one literal brace.
    fn literal(&mut self, c: char, lit: &mut String) {
        lit.push(c);
        self.pos += 2;
    }

    /// `{expr[!conv][:spec]}`, at its `{`.
    fn field(&mut self, start: usize, quote: u8) -> Result<FField> {
        let open = self.pos;
        self.pos += 1;
        let expr = self.pos;
        let stop = self.scan_expr(start)?;
        let tokens = self.field_tokens(expr, self.pos, open)?;
        let conv = match stop {
            b'!' => Some(self.conversion(open)?),
            _ => None,
        };
        let spec = match self.peek() {
            Some(b':') => self.spec(start, quote)?,
            _ => String::new(),
        };
        if self.peek() != Some(b'}') {
            let span = Span {
                start: open,
                end: self.pos,
            };
            return Err(error(span, "f-string: expecting '}'"));
        }
        self.pos += 1;
        let span = Span {
            start: open,
            end: self.pos,
        };
        Ok(FField {
            tokens,
            span,
            conv,
            spec,
        })
    }

    /// Moves to the end of a field's expression and returns the byte
    /// that ended it: `}`, `!` or `:`, at bracket depth 0.
    fn scan_expr(&mut self, start: usize) -> Result<u8> {
        let mut depth = 0usize;
        loop {
            let Some(b) = self.peek() else {
                return Err(error(self.rest_of(start), "unterminated string"));
            };
            match b {
                b'\n' | b'\r' => return Err(error(self.rest_of(start), "unterminated string")),
                b'\'' | b'"' => self.skip_quoted(start)?,
                b'(' | b'[' | b'{' => {
                    depth += 1;
                    self.pos += 1;
                }
                b')' | b']' | b'}' if depth > 0 => {
                    depth -= 1;
                    self.pos += 1;
                }
                b'}' => return Ok(b),
                b':' if depth == 0 => return Ok(b),
                b'!' if depth == 0 && self.peek_at(1) != Some(b'=') => return Ok(b),
                b'#' => return Err(self.hash_error()),
                b'=' if depth == 0 && self.is_debug() => return Err(self.debug_error()),
                _ => self.pos += 1,
            }
        }
    }

    fn rest_of(&self, start: usize) -> Span {
        Span {
            start,
            end: self.pos,
        }
    }

    /// Skips a string literal inside a field, which may reuse the
    /// f-string's own quote (3.12).
    fn skip_quoted(&mut self, start: usize) -> Result<()> {
        let quote = self.src.as_bytes()[self.pos];
        self.pos += 1;
        loop {
            match self.peek() {
                None | Some(b'\n' | b'\r') => {
                    return Err(error(self.rest_of(start), "unterminated string"))
                }
                Some(b'\\') => self.pos += 2,
                Some(b) => {
                    self.pos += 1;
                    if b == quote {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Whether the `=` at `self.pos` is the debug form `{x=}`: the
    /// last character before it is not an operator's and the next
    /// non-space one ends the field.
    fn is_debug(&self) -> bool {
        let bytes = self.src.as_bytes();
        let before = bytes[..self.pos].iter().rev().find(|b| **b != b' ');
        if before.is_some_and(|b| b"=!<>".contains(b)) {
            return false;
        }
        let after = bytes[self.pos + 1..].iter().find(|b| **b != b' ');
        after.is_some_and(|b| b"}!:".contains(b))
    }

    fn debug_error(&self) -> Diagnostic {
        let span = Span {
            start: self.pos,
            end: self.pos + 1,
        };
        error(
            span,
            "the `=` debug form of an f-string is not supported yet",
        )
    }

    fn hash_error(&self) -> Diagnostic {
        let span = Span {
            start: self.pos,
            end: self.pos + 1,
        };
        error(span, "f-string expression part cannot include '#'")
    }

    /// The expression's tokens, from `src[start..end]`.
    fn field_tokens(&self, start: usize, end: usize, open: usize) -> Result<Vec<Token>> {
        let text = &self.src[start..end];
        let body = text.trim();
        let at = Span {
            start: open,
            end: end + 1,
        };
        if body.is_empty() {
            return Err(error(at, "f-string: empty expression not allowed"));
        }
        if self.depth >= MAX_NESTING {
            return Err(error(at, "too deeply nested"));
        }
        let base = start + (text.len() - text.trim_start().len());
        let mut inner = Lexer::new(body);
        inner.depth = self.depth + 1;
        let tokens = inner.run().map_err(|d| Diagnostic {
            span: shift(d.span, base),
            ..d
        })?;
        Ok(tokens
            .into_iter()
            .map(|t| Token {
                span: shift(t.span, base),
                ..t
            })
            .collect())
    }

    /// `!s` or `!r`, at the `!`.
    fn conversion(&mut self, open: usize) -> Result<char> {
        self.pos += 1;
        let at = Span {
            start: self.pos - 1,
            end: self.pos,
        };
        let Some(c) = self.peek_char() else {
            return Err(error(at, "f-string: expecting '}'"));
        };
        self.pos += c.len_utf8();
        let span = Span {
            start: open,
            end: self.pos,
        };
        match c {
            's' | 'r' => Ok(c),
            'a' => Err(error(span, "the `!a` conversion is not supported yet")),
            _ => Err(error(
                span,
                format!("f-string: invalid conversion character '{c}': expected 's', 'r', or 'a'"),
            )),
        }
    }

    /// `:spec`, at the `:`: literal text up to the field's `}`.
    fn spec(&mut self, start: usize, quote: u8) -> Result<String> {
        self.pos += 1;
        let mut spec = String::new();
        loop {
            match self.peek_char() {
                None | Some('\n' | '\r') => {
                    return Err(error(self.rest_of(start), "unterminated string"))
                }
                Some('}') => return Ok(spec),
                Some('{') => {
                    let span = Span {
                        start: self.pos,
                        end: self.pos + 1,
                    };
                    let msg = "a nested format spec (`{x:{width}}`) is not supported yet";
                    return Err(error(span, msg));
                }
                Some(c) if c == quote as char => {
                    return Err(error(self.rest_of(start), "f-string: expecting '}'"))
                }
                Some('\\') => self.escape(&mut spec, start)?,
                Some(c) => {
                    spec.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
    }
}

/// Ends the literal text before a field or the string.
fn flush(pieces: &mut Vec<FPiece>, lit: &mut String) {
    if !lit.is_empty() {
        pieces.push(FPiece::Lit(std::mem::take(lit)));
    }
}

fn shift(span: Span, by: usize) -> Span {
    Span {
        start: span.start + by,
        end: span.end + by,
    }
}

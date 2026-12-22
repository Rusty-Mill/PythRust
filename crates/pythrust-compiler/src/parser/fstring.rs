//! f-strings (D219): the parser writes `f"a{x!r:>5}b"` as plain AST, so
//! no later stage knows f-strings exist:
//!
//! ```text
//! "a" + <format>(x, "r", ">5") + "b"
//! ```
//!
//! `<format>` is a builtin only the parser can write ([`FORMAT`]); the
//! pieces are joined as a balanced tree of `+`, left to right, so a
//! string of many fields stays within the expression height bound.

use super::depth::bounded;
use super::{error, Parser};
use crate::ast::{Arg, BinOp, Expr, ExprKind, FORMAT};
use crate::diag::Result;
use crate::span::Span;
use crate::token::{FField, FPiece, Token, TokenKind};

impl<'a> Parser<'a> {
    /// The expression for an f-string token's `pieces`.
    pub(super) fn fstring(&mut self, pieces: &'a [FPiece], span: Span) -> Result<Expr> {
        let mut parts = Vec::with_capacity(pieces.len());
        for piece in pieces {
            parts.push(match piece {
                FPiece::Lit(text) => str_expr(text, span),
                FPiece::Field(field) => self.format_call(field)?,
            });
        }
        join_parts(parts, span)
    }

    /// A run of adjacent string literals, which CPython concatenates at
    /// compile time (card #1918): one `str` literal, or with an f-string among
    /// them, the literal runs and the f-strings' expressions joined as
    /// one f-string is. One literal is itself.
    pub(super) fn adjacent(&mut self) -> Result<Expr> {
        let start = self.tok(0).span;
        let (mut run, mut parts) = (String::new(), Vec::new());
        loop {
            let tok = self.tok(0);
            match &tok.kind {
                TokenKind::Str(text) => run.push_str(text),
                TokenKind::FStr(pieces) => {
                    if !run.is_empty() {
                        parts.push(str_expr(&std::mem::take(&mut run), tok.span));
                    }
                    self.bump();
                    parts.push(self.fstring(pieces, tok.span)?);
                    continue;
                }
                _ => break,
            }
            self.bump();
        }
        let span = self.span_from(start);
        if parts.is_empty() {
            return bounded(str_expr(&run, span));
        }
        if !run.is_empty() {
            parts.push(str_expr(&run, span));
        }
        join_parts(parts, span)
    }

    /// `<format>(value, conv, spec)` for a field.
    fn format_call(&mut self, field: &'a FField) -> Result<Expr> {
        let value = self.field_value(field)?;
        let conv = field.conv.map_or(String::new(), String::from);
        format_expr(value, &conv, &field.spec, field.span)
    }

    /// The field's expression: its own tokens parsed in place, so imports
    /// and the other names the parser has seen apply.
    fn field_value(&mut self, field: &'a FField) -> Result<Expr> {
        let tokens: &'a [Token] = &field.tokens;
        let Some(eof) = tokens.last() else {
            return Err(error(field.span, "f-string: empty expression not allowed"));
        };
        let saved = (self.tokens, self.eof, self.pos, self.last);
        (self.tokens, self.eof, self.pos) = (tokens, eof, 0);
        let value = self
            .expr_list()
            .and_then(|e| self.field_end(field).map(|()| e));
        (self.tokens, self.eof, self.pos, self.last) = saved;
        value
    }

    /// Nothing may follow the expression in its field.
    fn field_end(&mut self, field: &FField) -> Result<()> {
        self.eat(&TokenKind::Newline);
        if self.at(&TokenKind::EndMarker) {
            return Ok(());
        }
        let _ = field;
        Err(self.unexpected("`}` or the end of the f-string's expression"))
    }
}

/// `<format>(value, conv, spec)`: one field, shared with `str.format`.
pub(super) fn format_expr(value: Expr, conv: &str, spec: &str, span: Span) -> Result<Expr> {
    let args = vec![value, str_expr(conv, span), str_expr(spec, span)];
    let func = Box::new(Expr {
        kind: ExprKind::Name(FORMAT.to_string()),
        span,
    });
    bounded(Expr {
        kind: ExprKind::Call {
            func,
            args: args.into_iter().map(positional).collect(),
        },
        span,
    })
}

/// The parts added left to right as a balanced tree; none is `""`.
pub(super) fn join_parts(mut parts: Vec<Expr>, span: Span) -> Result<Expr> {
    if parts.is_empty() {
        return Ok(str_expr("", span));
    }
    while parts.len() > 1 {
        parts = join_pairs(parts, span)?;
    }
    Ok(parts.remove(0))
}

fn positional(value: Expr) -> Arg {
    Arg {
        name: None,
        span: value.span,
        value,
    }
}

pub(super) fn str_expr(text: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Str(text.to_string()),
        span,
    }
}

/// Neighbours added together: one level of the balanced tree.
fn join_pairs(parts: Vec<Expr>, span: Span) -> Result<Vec<Expr>> {
    let mut out = Vec::with_capacity(parts.len().div_ceil(2));
    let mut it = parts.into_iter();
    while let Some(left) = it.next() {
        let Some(right) = it.next() else {
            out.push(left);
            break;
        };
        out.push(bounded(Expr {
            kind: ExprKind::Binary {
                op: BinOp::Add,
                left: Box::new(left),
                right: Box::new(right),
            },
            span,
        })?);
    }
    Ok(out)
}

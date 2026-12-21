//! `lambda` (step 6-2b, D194, D195): each lambda is lifted to a hidden
//! top-level def, so inference, ownership, `raises`, `run` and lowering
//! see an ordinary def. A lambda is its own name where it was written.
//!
//! A lambda reads its parameters, names bound in its body and
//! module-level names, and names of its enclosing function, which
//! `closure` turns into leading parameters (step 6-3a). A lambda inside a
//! lambda is closed as a one-statement function (D216 (2)), and one inside
//! a comprehension reads its names as the comprehension's cells.

use std::collections::BTreeSet;

use super::closure::walk_mut;
use super::{error, Parser};
use crate::ast::{
    comp_name, Expr, ExprKind, FuncDef, Ident, Mode, Param, ParamMode, Stmt, StmtKind,
};
use crate::diag::Result;
use crate::infer::scope;
use crate::token::TokenKind;

const PLAIN: &str = "lambda parameters are plain names";

impl Parser<'_> {
    /// `'lambda' [NAME (',' NAME)*] ':' expr`
    pub(super) fn lambda(&mut self) -> Result<Expr> {
        let keyword = self.bump().span;
        let mut params = Vec::new();
        while !self.at(&TokenKind::Colon) {
            let name = self.binding_name("a lambda parameter")?;
            if self.at(&TokenKind::Assign) {
                return Err(error(self.tok(0).span, PLAIN));
            }
            params.push(Param {
                mode: ParamMode::Read,
                span: name.span,
                name,
                annotation: None,
                default: None,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        if self.at(&TokenKind::Star) || self.at(&TokenKind::DoubleStar) {
            return Err(error(self.tok(0).span, PLAIN));
        }
        let colon = self.expect(&TokenKind::Colon)?.span;
        let inner = self.lifted.len();
        let value = self.expr()?;
        let mut body = vec![Stmt {
            kind: StmtKind::Return(Some(value)),
            span: colon,
        }];
        self.close_function(Mode::Loose, &params, &mut body, inner)?;
        let span = self.span_from(keyword);
        let name = Ident {
            name: comp_name("lambda", keyword.start),
            span: keyword,
        };
        self.lifted.push(Stmt {
            kind: StmtKind::FuncDef(FuncDef {
                mode: Mode::Loose,
                name: name.clone(),
                params,
                returns: None,
                raises: Vec::new(),
                body,
                span: keyword.merge(colon),
            }),
            span: keyword.merge(colon),
        });
        Ok(Expr {
            kind: ExprKind::Name(name.name),
            span,
        })
    }
}

/// Renames each read of a name of `names`, which the comprehension
/// starting at `offset` binds, in the lambdas `lifted`, unless the lambda
/// binds it itself: it is now the comprehension's variable (D216 (2)).
pub(super) fn capture_comp<'a>(
    lifted: impl IntoIterator<Item = &'a mut Stmt>,
    names: &BTreeSet<String>,
    offset: usize,
) {
    for stmt in lifted {
        let StmtKind::FuncDef(def) = &mut stmt.kind else {
            continue;
        };
        let mut own = scope::assigned(&def.body);
        own.extend(def.params.iter().map(|p| p.name.name.clone()));
        walk_mut(&mut def.body, &mut |e: &mut Expr| {
            let ExprKind::Name(n) = &mut e.kind else {
                return;
            };
            if names.contains(n.as_str()) && !own.contains(n.as_str()) {
                *n = comp_name(n, offset);
            }
        });
    }
}

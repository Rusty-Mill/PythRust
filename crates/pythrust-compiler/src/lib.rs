//! Pythrust compiler.
//!
//! Contract types shared by every stage: [`span`], [`diag`], [`token`],
//! [`ast`], [`exc`] (the builtin exception classes), [`stdlib`] (the
//! importable modules), and [`ir`] for the backend. Stages: [`lexer`], [`parser`],
//! [`infer`], [`interp`]; and for native code [`lower`], [`rc`] (refcount
//! elision), [`codegen`].
//! [`interop`] holds the pure parts of Rust binding builds (M6b).
//! [`manifest`] reads a project's `pythrust.toml` (M6d).
//! [`own`] summarizes how functions use their parameters, on the IR.
//! See `docs/grammar.md` for the language these types describe.

#![forbid(unsafe_code)]

pub mod ast;
#[path = "../../pythrust-rt/src/bridge.rs"]
pub mod bridge;
#[path = "../../pythrust-rt/src/csv.rs"]
pub mod csv;
pub mod diag;
pub mod exc;
#[path = "../../pythrust-rt/src/fmt.rs"]
pub mod fmt;
pub mod ir;
#[path = "../../pythrust-rt/src/re.rs"]
pub mod re;
#[path = "../../pythrust-rt/src/re_parse.rs"]
pub mod re_parse;
#[path = "../../pythrust-rt/src/slice.rs"]
mod slice;
pub mod span;
pub mod stdlib;
#[path = "../../pythrust-rt/src/text.rs"]
pub mod text;
#[path = "../../pythrust-rt/src/textio.rs"]
pub mod textio;
pub mod token;

pub mod codegen;
pub mod infer;
pub mod interop;
pub mod interp;
pub mod lexer;
pub mod lower;
pub mod manifest;
pub mod own;
pub mod parser;
pub mod rc;

pub use diag::{DiagKind, Diagnostic, Result, Warning};
pub use span::Span;
pub use token::{Token, TokenKind};

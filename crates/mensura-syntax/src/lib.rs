//! Syntax layer for the Mensura language: lexer, AST, and the hand-written
//! recursive-descent, LL(1) parser (`docs/language/04-grammar.md`).
//!
//! The parser covers the top-level items (`unit`, `store`, `registry`,
//! `shape`, `enum`, `view`, `let`, `import`) through [`parse`], and the
//! expression sublanguage through [`parse_expr`].

pub mod ast;
pub mod diagnostic;
pub mod expr;
pub mod formatting;
pub mod lexer;
pub mod parser;
pub mod scalar;
pub mod temporal;
pub mod token;
pub mod unicode;

pub use ast::{
    Attr, DomainEntry, EnumDecl, ExportDecl, Exported, Field, FlowEdge, Ident, ImportDecl, Item,
    LatenessEntry, LetDecl, LetKind, NameSeg, NameTemplate, PartDecl, PartRef, PartitionDecl,
    Program, ShapeArg, ShapeDecl, ShapeParam, ShapeRef, StoreDecl, StoreKind, StrLit, TypeExpr,
    TypeKind, UnitDecl, ViewDecl,
};
pub use expr::{
    BinOp, Block, Expr, ExprKind, Marker, Presence, RecordField, RecordItem, Stmt, TypeArg, UnOp,
    flatten_app,
};
pub use lexer::{LexError, Lexed, is_identifier, is_reserved, lex, tokenize, tokenize_bundled};
pub use parser::{
    Meeting, ParseError, Parsed, Reading, Recovered, in_meeting, parse, parse_expr,
    parse_recovering, parse_with_meta,
};
pub use token::{Span, Token, TokenKind, Trivia, TriviaKind};

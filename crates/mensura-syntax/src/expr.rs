//! The abstract syntax tree for the expression sublanguage.
//!
//! Mensura has one expression language, used at every site that evaluates an
//! expression (`when:`, `where:`, `@auto(...)`, and the pipeline operations);
//! see `docs/language/06-expressions.md` and its grammar in
//! `docs/language/04-grammar.md`.  This module is the parsed shape only; the
//! meaning (context, result type, cardinality) is a later, per-site concern.
//!
//! Every node carries a [`Span`] so later passes can locate diagnostics.

use crate::ast::{Ident, TypeExpr};
use crate::token::Span;

/// An expression: a [`ExprKind`] tagged with its source span.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

/// Decompose a curried application `f a b c` into the head `f` and the
/// argument list `[a, b, c]`.  A non-application returns `(expr, [])`.
///
/// One spine walk for every layer that reads an application: the checkers'
/// application routines stay separate per layer
/// (`docs/toolkit/01-application-checking.md`), and this is only the shared
/// syntax under them.
pub fn flatten_app(expr: &Expr) -> (&Expr, Vec<&Expr>) {
    let mut args = Vec::new();
    let mut cur = expr;
    while let ExprKind::App(func, arg) = &cur.kind {
        args.push(arg.as_ref());
        cur = func;
    }
    args.reverse();
    (cur, args)
}

/// One element of a type application's bracket: a type or a mode name, or,
/// when `field` is set, a field entry `.f: T` (ADR 0057 decision 3).  A
/// leading `.` decides which, so the bracket stays LL(1).
#[derive(Clone, Debug, PartialEq)]
pub struct TypeArg {
    /// The field of a field entry, `None` for a plain type or mode name.
    pub field: Option<Ident>,
    pub ty: TypeExpr,
    /// The whole element, a field entry's `.` included.
    pub span: Span,
}

impl TypeArg {
    /// A plain bracket element: a type or a mode name.
    pub fn plain(ty: TypeExpr) -> TypeArg {
        TypeArg {
            field: None,
            span: ty.span,
            ty,
        }
    }
}

/// The shape of an expression node.
#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    /// An integer literal: `42`.
    Int(i64),
    /// A real literal: `3.14`.
    Float(f64),
    /// A string literal, already unescaped: `"text"`.
    Str(String),
    /// A boolean literal: `true` / `false`.
    Bool(bool),
    /// The literal `missing` or `invalid "reason"` (ADR 0056 decision 9).
    /// The reason is the string literal an `invalid` requires (ADR 0079
    /// decision 1), already unescaped; `missing` takes none.
    Marker(Marker, Option<String>),
    /// A bare name resolved against the site's context: `machine`.
    Name(String),
    /// A backtick-quoted combiner: `` `+` ``, `` `<<` ``, `` `:>` `` (ADR 0031,
    /// Decision 6).  It carries the raw inner text; resolution against the
    /// closed combiner table (and the table's per-operation admissibility
    /// rules) is the checker's job, so the parser stays purely syntactic and
    /// an unknown combiner gets a *typing* diagnostic naming the table rather
    /// than a parse error.
    Combiner(String),
    /// A type application `name[T, ...]` (ADR 0053): a name followed by a
    /// bracketed, `,`-separated list of compile-time arguments, each parsed
    /// with the type grammar.  A bare identifier argument may be a type or a
    /// mode name (`cast[int, round]`); which it is, and which heads accept
    /// brackets at all, is the checker's decision, so the parser never
    /// learns the word `cast`.  It is applied to its operand by ordinary
    /// juxtaposition: `cast[real] x` is `App(TypeApp, x)`.  An element may
    /// also be a field entry `.f: T` (ADR 0057 decision 3), which only
    /// `parse` accepts.
    TypeApp { head: Ident, args: Vec<TypeArg> },
    /// Member access `a.b`, the tightest-binding postfix.
    Member(Box<Expr>, Ident),
    /// Function application by juxtaposition: `f x`, left-associative.
    App(Box<Expr>, Box<Expr>),
    /// A prefix operator: `not e`, unary `-e`.
    Unary(UnOp, Box<Expr>),
    /// An infix operator, including the `|>` pipe and the comparisons.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// A state test on a value: `e is missing` / `e is invalid`.
    Presence(Box<Expr>, Presence),
    /// An anonymous function: `|x| e`, `|x, y| e`, `|x| : T e`.
    Lambda {
        params: Vec<Ident>,
        ret: Option<TypeExpr>,
        body: Box<Expr>,
    },
    /// A positional tuple `(a, b, ...)` of two or more elements.  `()` is
    /// the empty record, and a single parenthesized expression `(e)` is
    /// grouping (it reduces to `e`), so neither is a tuple.
    Tuple(Vec<Expr>),
    /// A labeled record `(.a = x, .b : T = y, ...r)`, whose items are
    /// labeled fields and spreads (ADR 0043).  `()` is the record with no
    /// items (ADR 0082).
    Record(Vec<RecordItem>),
    /// A statement block `{ let ...; assert ...; result }`.
    Block(Block),
    /// A conditional `if c then a else b` (ADR 0015).
    If {
        cond: Box<Expr>,
        then: Box<Expr>,
        els: Box<Expr>,
    },
}

/// A prefix operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    /// `not`
    Not,
    /// unary `-`
    Neg,
    /// `#`, cardinality (ADR 0031, Decision 9).  Its operand is a member
    /// access, so `#b.x` is `#(b.x)`; it binds tighter than the comparisons,
    /// so `#b > 3` reads as expected.
    Card,
}

/// An infix operator.  Listed loosest-binding first; precedence is fixed by
/// the parser, not by this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    /// `|>`
    Pipe,
    /// `or`
    Or,
    /// `and`
    And,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `in`, bag membership
    In,
    /// `??`, the coalescing discharge (ADR 0039, Decision 2): the left
    /// operand's value when present, the default otherwise.
    /// Right-associative self-chains; unranked (ADR 0040), so meeting a
    /// comparison, another glue operator, or a logic word takes
    /// parentheses: `(a ?? d) < c`, `(a < b) ?? false`.
    Coalesce,
    /// `!!`, the failure discharge (ADR 0056 decision 3): the left
    /// operand's value unless it failed, the default then.  It chains and
    /// ranks exactly as `??` does, and the two meeting take parentheses.
    Recover,
    /// `<<`, binary minimum (ADR 0031, Decision 6).  Looser than `+ -`;
    /// unranked against everything else (ADR 0040).
    Min,
    /// `>>`, binary maximum.
    Max,
    /// `<:`, keep-left: `a <: b` is `a`.  Trivial as a scalar operator by
    /// design; its habitat is the backticked combiner slot, where it and
    /// `:>` are what make the ordered reductions scan-derivable.
    KeepLeft,
    /// `:>`, keep-right: `a :> b` is `b`.
    KeepRight,
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `^`, right-associative
    Pow,
}

/// The two state tests, one per marker: `is missing` for `?` (ADR 0039)
/// and `is invalid` for `!` (ADR 0056 decision 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Missing,
    Invalid,
}

/// A value with no scalar type of its own (ADR 0056 decision 9): it takes
/// one from where it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// `missing`, the absent value.
    Missing,
    /// `invalid`, the failed value.
    Invalid,
}

/// One item of a record body: a labeled field or a spread.
#[derive(Clone, Debug, PartialEq)]
pub enum RecordItem {
    /// `.name [: Type] = value`.
    Field(RecordField),
    /// `...value`, expanding to the fields of the record `value`
    /// (ADR 0043).  Which fields those are is the checker's business; the
    /// parse is only the operand.  `span` covers the `...` and the operand.
    Spread { value: Expr, span: Span },
}

impl RecordItem {
    /// The item's expression: a field's value or a spread's operand.
    pub fn value(&self) -> &Expr {
        match self {
            RecordItem::Field(f) => &f.value,
            RecordItem::Spread { value, .. } => value,
        }
    }

    /// Mutable access to the item's expression.
    pub fn value_mut(&mut self) -> &mut Expr {
        match self {
            RecordItem::Field(f) => &mut f.value,
            RecordItem::Spread { value, .. } => value,
        }
    }
}

/// One labeled field of a record: `.name [: Type] = value`.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordField {
    pub name: Ident,
    pub ty: Option<TypeExpr>,
    pub value: Expr,
    pub span: Span,
}

/// A statement block: zero or more statements separated by `;`, where a final
/// bare expression is the block's result.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
    /// When the block ends in a `let` whose value runs on across a line
    /// break into an argument (a forgotten `;` before the result): the
    /// token before that line break.  The grammar allows the block; the
    /// checker that rejects it for lacking a result reports this instead.
    pub run_on: Option<Span>,
}

/// One statement inside a [`Block`].
#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    /// `let name [: Type] = value`.
    Let {
        name: Ident,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    /// `let (left, right) = value`: destructure a pair (ADR 0047).  Only a
    /// `split` yields a pair, so only a view body admits it; `_` discards a
    /// side.  `span` covers the parenthesized pattern.
    LetPair {
        left: Ident,
        right: Ident,
        value: Expr,
        span: Span,
    },
    /// `assert expr`.
    Assert(Expr),
    /// A bare expression; as the last statement it is the block's result.
    Expr(Expr),
}

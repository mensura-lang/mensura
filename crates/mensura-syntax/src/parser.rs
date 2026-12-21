//! A hand-written, recursive-descent parser for the unit and store subset.
//!
//! It consumes the token slice produced by the lexer and builds the AST in
//! `ast.rs`, following the LL(1) grammar in `docs/language/04-grammar.md`:
//! one token of lookahead, no backtracking.  Keywords are contextual, matched
//! on the `Ident` text in the position where they are expected.

use crate::ast::{
    Attr, DomainEntry, EnumDecl, ExportDecl, Exported, Field, FlowEdge, Ident, ImportDecl, Item,
    LatenessEntry, LetDecl, LetKind, NameSeg, NameTemplate, PartDecl, PartRef, PartitionDecl,
    Program, ShapeArg, ShapeDecl, ShapeParam, ShapeRef, StoreDecl, StoreKind, StrLit, TypeExpr,
    TypeKind, UnitDecl, ViewDecl,
};
use crate::expr::{
    BinOp, Block, Expr, ExprKind, Marker, Presence, RecordField, RecordItem, Stmt, TypeArg, UnOp,
};
use crate::token::{Span, Token, TokenKind};

/// A parse failure, located by a source span.
#[derive(Clone, Debug, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
    /// Set on an operator meeting, the one error the parser recovers from
    /// (`docs/toolkit/10-diagnostics.md`).  Show it with
    /// [`ParseError::message_in`].
    pub meeting: Option<Box<Meeting>>,
}

/// Two operators with no relative rank met without parentheses
/// (`docs/decisions/0040-partial-operator-precedence.md`).  The parser
/// sees only tokens, so the fix is recorded as byte offsets and rendered
/// against the source by [`ParseError::message_in`].
#[derive(Clone, Debug, PartialEq)]
pub struct Meeting {
    /// The expression holding the meeting, as written.  The recovered
    /// program groups it one way only to keep checking, so diagnostics
    /// inside it are not to be shown ([`in_meeting`]).
    pub region: Span,
    /// The two parenthesizations offered as the fix.
    pub readings: [Reading; 2],
}

/// One parenthesization: where `(` and `)` go, as byte offsets into the
/// source.  A `)` goes before a `(` at the same offset.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub open: Vec<usize>,
    pub close: Vec<usize>,
}

impl Reading {
    /// The text of `region` in `src` with this reading's parentheses in.
    pub fn apply(&self, src: &str, region: Span) -> String {
        let mut out = String::new();
        let put = |at: usize, out: &mut String| {
            for _ in self.close.iter().filter(|&&c| c == at) {
                out.push(')');
            }
            for _ in self.open.iter().filter(|&&o| o == at) {
                out.push('(');
            }
        };
        for (i, c) in src[region.start..region.end].char_indices() {
            put(region.start + i, &mut out);
            out.push(c);
        }
        put(region.end, &mut out);
        out
    }
}

impl ParseError {
    /// The message as shown to a reader of `src`: for an operator meeting,
    /// followed by the two readings in the author's own text (a line break
    /// shows as one space).
    pub fn message_in(&self, src: &str) -> String {
        let Some(meeting) = &self.meeting else {
            return self.message.clone();
        };
        let show = |r: &Reading| {
            let text = r.apply(src, meeting.region);
            let mut out = String::new();
            for (i, line) in text.lines().enumerate() {
                if i > 0 {
                    out = out.trim_end().to_string();
                    out.push(' ');
                    out.push_str(line.trim_start());
                } else {
                    out.push_str(line);
                }
            }
            out
        };
        let [a, b] = &meeting.readings;
        format!("{}: write `{}` or `{}`", self.message, show(a), show(b))
    }
}

/// Whether `span` lies inside the expression of a recovered operator
/// meeting in `errors`.  A later diagnostic there is about the grouping
/// the parser chose, not about the program, and is dropped.
pub fn in_meeting(errors: &[ParseError], span: Span) -> bool {
    errors.iter().any(|e| {
        e.meeting
            .as_ref()
            .is_some_and(|m| m.region.start <= span.start && span.end <= m.region.end)
    })
}

/// A program parsed past its operator meetings: the program, grouped one
/// way at each meeting only so that checking can go on, and the meeting
/// errors.  A program with any error here is rejected.
#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub parsed: Parsed,
    pub errors: Vec<ParseError>,
}

/// A parsed program together with the side information later passes want but
/// the AST does not carry.  Currently the spans of every contextual keyword
/// the parser recognized: since the lexer is keyword-free, the parser is the
/// only place that knows an `Ident` was acting as a keyword in context, so it
/// records that here for tooling (highlighting, formatting) to reuse.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub program: Program,
    /// Spans of the contextual keywords, in source order: the declaration
    /// headers (`unit`, `store`, `shape`, `attr`, `domain`, `enum`,
    /// `view`), the conditional (`if`, `then`, `else`), the predicate operators
    /// (`or`, `and`, `not`, `is`, `known`, `missing`), and the statement
    /// keywords (`let`, `assert`).
    pub keyword_spans: Vec<Span>,
    /// Spans of pipeline operation heads: the leftmost identifier of each `|>`
    /// right-hand side, in source order.  Recognized by position, so any
    /// identifier in operation position is recorded (a mistyped operation is
    /// still colored; `resolve` reports the unknown-operation error).
    pub op_spans: Vec<Span>,
}

/// Parse a token slice (lexer output, ending in [`TokenKind::Eof`]) into a
/// [`Program`].
pub fn parse(tokens: &[Token]) -> Result<Program, ParseError> {
    parse_with_meta(tokens).map(|parsed| parsed.program)
}

/// Parse a token slice into a [`Parsed`]: the [`Program`] plus the
/// classified-span table (keyword spans).  Strict: an operator meeting is
/// an error here, as every other parse error is.
pub fn parse_with_meta(tokens: &[Token]) -> Result<Parsed, ParseError> {
    match parse_recovering(tokens) {
        Ok(recovered) => match recovered.errors.into_iter().next() {
            Some(first) => Err(first),
            None => Ok(recovered.parsed),
        },
        Err(errors) => Err(errors
            .into_iter()
            .next()
            .expect("a failed parse has an error")),
    }
}

/// Parse a token slice, going on past operator meetings
/// (`docs/toolkit/10-diagnostics.md`).  Any other error stops the parse:
/// it comes back after the meetings found before it.
pub fn parse_recovering(tokens: &[Token]) -> Result<Recovered, Vec<ParseError>> {
    let mut parser = Parser::new(tokens);
    match parser.parse_program() {
        Ok(program) => Ok(Recovered {
            parsed: Parsed {
                program,
                keyword_spans: parser.keyword_spans,
                op_spans: parser.op_spans,
            },
            errors: parser.recovered,
        }),
        Err(e) => {
            let mut errors = parser.recovered;
            errors.push(e);
            Err(errors)
        }
    }
}

/// Parse a token slice (lexer output, ending in [`TokenKind::Eof`]) as a single
/// expression, per the expression grammar in `docs/language/04-grammar.md`.
///
/// The whole input must be one expression: trailing tokens are an error.  This
/// is the entry the future expression-hosting sites (`when:`, `where:`,
/// `@auto`, pipeline operations) and the test corpus exercise.
pub fn parse_expr(tokens: &[Token]) -> Result<Expr, ParseError> {
    let mut parser = Parser::new(tokens);
    let parsed = parser.parse_expr_inner();
    if let Some(first) = parser.recovered.first() {
        return Err(first.clone());
    }
    let expr = parsed?;
    if !parser.at_eof() {
        return Err(parser.error("unexpected token after expression"));
    }
    Ok(expr)
}

/// The words reserved inside an expression: they can never name a value.
/// See the "Reserved words in expressions" note in
/// `docs/language/04-grammar.md`.  The statement keywords `let` and
/// `assert` are reserved throughout expressions, not merely in statement
/// position: otherwise a missing `;` lets the application spine swallow
/// the next statement's keyword (`{ let t = a let u = b }`) and the error
/// surfaces far from the mistake, or not at all.
fn is_expr_reserved(word: &str) -> bool {
    matches!(
        word,
        "or" | "and" | "not" | "in" | "is" | "if" | "then" | "else" | "let" | "assert"
    )
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    keyword_spans: Vec<Span>,
    op_spans: Vec<Span>,
    /// Operator meetings parsed past, in source order.
    recovered: Vec<ParseError>,
}

/// An unparenthesized glue chain at the top of an operand, reported up so
/// that the comparison and logic levels can refuse to meet it.  The
/// offsets are where its first operand ends and its last one starts.
#[derive(Clone, Copy)]
struct Glue {
    spelling: &'static str,
    first_end: usize,
    last_start: usize,
}

/// An operand of a chain, with the token extent it was parsed from (a
/// parenthesized operand's own span leaves its parentheses out).
struct Operand<T> {
    expr: Expr,
    start: usize,
    end: usize,
    extra: T,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Parser {
            tokens,
            pos: 0,
            keyword_spans: Vec::new(),
            op_spans: Vec::new(),
            recovered: Vec::new(),
        }
    }

    /// Where the last consumed token ends.
    fn prev_end(&self) -> usize {
        self.tokens[self.pos - 1].span.end
    }

    // --- cursor helpers -----------------------------------------------------

    fn cur_kind(&self) -> &TokenKind {
        &self.tokens[self.pos].kind
    }

    fn cur_span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn at_eof(&self) -> bool {
        matches!(self.cur_kind(), TokenKind::Eof)
    }

    fn check(&self, kind: &TokenKind) -> bool {
        self.cur_kind() == kind
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Consume the expected punctuation token or fail with `what`.
    fn expect(&mut self, kind: &TokenKind, what: &str) -> Result<Span, ParseError> {
        if self.check(kind) {
            let span = self.cur_span();
            self.pos += 1;
            Ok(span)
        } else {
            Err(self.error(format!("expected {what}")))
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<Ident, ParseError> {
        match self.cur_kind() {
            TokenKind::Ident(name) => {
                let id = Ident {
                    name: name.clone(),
                    span: self.cur_span(),
                };
                self.pos += 1;
                Ok(id)
            }
            _ => Err(self.error(format!("expected {what}"))),
        }
    }

    /// An identifier that names a `let` binding: like [`Parser::expect_ident`],
    /// but a reserved word is rejected (a value named `let` or `missing`
    /// could never be referenced; `docs/language/04-grammar.md`, "Reserved
    /// words in expressions").
    fn expect_binder(&mut self, what: &str) -> Result<Ident, ParseError> {
        if let TokenKind::Ident(name) = self.cur_kind()
            && (is_expr_reserved(name) || matches!(name.as_str(), "missing" | "invalid"))
        {
            return Err(self.error(format!(
                "`{name}` is a reserved word and cannot name a binding"
            )));
        }
        self.expect_ident(what)
    }

    fn expect_str(&mut self, what: &str) -> Result<StrLit, ParseError> {
        match self.cur_kind() {
            TokenKind::Str(value) => {
                let lit = StrLit {
                    value: value.clone(),
                    span: self.cur_span(),
                };
                self.pos += 1;
                Ok(lit)
            }
            _ => Err(self.error(format!("expected {what}"))),
        }
    }

    fn at_keyword(&self, word: &str) -> bool {
        matches!(self.cur_kind(), TokenKind::Ident(s) if s == word)
    }

    /// Consume the current token, which the caller has confirmed is a
    /// contextual keyword, recording its span for the classified-span table.
    fn bump_keyword(&mut self) {
        self.keyword_spans.push(self.cur_span());
        self.pos += 1;
    }

    fn error(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            span: self.cur_span(),
            meeting: None,
        }
    }

    // --- grammar ------------------------------------------------------------

    fn parse_program(&mut self) -> Result<Program, ParseError> {
        let mut items = Vec::new();
        while !self.at_eof() {
            items.push(self.parse_item()?);
        }
        Ok(Program { items })
    }

    fn parse_item(&mut self) -> Result<Item, ParseError> {
        if self.at_keyword("unit") {
            Ok(Item::Unit(self.parse_unit_decl()?))
        } else if self.at_keyword("store") {
            Ok(Item::Store(self.parse_store_decl(StoreKind::Store)?))
        } else if self.at_keyword("registry") {
            Ok(Item::Registry(self.parse_store_decl(StoreKind::Registry)?))
        } else if self.at_keyword("shape") {
            Ok(Item::Shape(self.parse_shape_decl()?))
        } else if self.at_keyword("enum") {
            Ok(Item::Enum(self.parse_enum_decl()?))
        } else if self.at_keyword("view") {
            Ok(Item::View(self.parse_view_decl()?))
        } else if self.at_keyword("partition") {
            Ok(Item::Partition(self.parse_partition_decl()?))
        } else if self.at_keyword("let") {
            Ok(Item::Let(self.parse_let_decl()?))
        } else if self.at_keyword("import") {
            Ok(Item::Import(self.parse_import_decl()?))
        } else if self.at_keyword("export") {
            Ok(Item::Export(self.parse_export_decl()?))
        } else {
            Err(self.error(
                "expected a `unit`, `store`, `registry`, `shape`, `enum`, `view`, `partition`, \
                 `let`, `import`, or `export` declaration",
            ))
        }
    }

    /// `export_decl = "export" ( let_decl | ident )`.  After `export`, the
    /// word `let` selects the binding form and any other identifier the
    /// re-export, so one token decides.
    fn parse_export_decl(&mut self) -> Result<ExportDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `export`
        let exported = if self.at_keyword("let") {
            Exported::Let(self.parse_let_decl()?)
        } else {
            Exported::Name(self.expect_ident("`let` or the name to re-export after `export`")?)
        };
        let end = match &exported {
            Exported::Let(l) => l.span.end,
            Exported::Name(n) => n.span.end,
        };
        Ok(ExportDecl {
            exported,
            span: Span::new(start, end),
        })
    }

    /// `partition_decl = "partition" ident "{" source_block parts_block
    /// flow_block "}"` (ADR 0050), with `part = ident "{" ( lambda |
    /// "otherwise" ) "}"`.  Each block opens with its own word, so one
    /// token selects each production, and a part's own braces end its
    /// predicate.
    fn parse_partition_decl(&mut self) -> Result<PartitionDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `partition`
        let name = self.expect_ident("a partition name")?;
        self.expect(&TokenKind::LBrace, "`{` to open the partition body")?;

        if !self.at_keyword("source") {
            return Err(self.error("expected `source { ... }`, the table the partition divides"));
        }
        self.bump_keyword();
        self.expect(&TokenKind::LBrace, "`{` after `source`")?;
        let source = self.expect_ident("the name of the table to partition")?;
        self.expect(&TokenKind::RBrace, "`}` to close `source`")?;

        if !self.at_keyword("parts") {
            return Err(self.error("expected `parts { ... }` after the source"));
        }
        self.bump_keyword();
        self.expect(&TokenKind::LBrace, "`{` after `parts`")?;
        let mut parts = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            let part = self.expect_ident("a part name")?;
            self.expect(&TokenKind::LBrace, "`{` after the part name")?;
            let (predicate, body_span) = if self.at_keyword("otherwise") {
                let span = self.cur_span();
                self.bump_keyword();
                (None, span)
            } else if self.check(&TokenKind::Pipe) {
                let lambda = self.parse_lambda()?;
                let span = lambda.span;
                (Some(lambda), span)
            } else {
                return Err(self.error("expected a predicate `|k| ...` or `otherwise`"));
            };
            self.expect(&TokenKind::RBrace, "`}` to close the part")?;
            parts.push(PartDecl {
                name: part,
                predicate,
                body_span,
            });
        }
        self.expect(&TokenKind::RBrace, "`}` to close `parts`")?;
        if parts.is_empty() {
            return Err(self.error("a partition needs at least one part"));
        }

        if !self.at_keyword("flow") {
            return Err(self.error(
                "expected `flow { ... }` after the parts (write `flow { }` to isolate every part)",
            ));
        }
        self.bump_keyword();
        self.expect(&TokenKind::LBrace, "`{` after `flow`")?;
        let mut flow = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            let from = self.expect_ident("a part name")?;
            self.expect(&TokenKind::Arrow, "`->` between two part names")?;
            let to = self.expect_ident("a part name")?;
            let span = Span::new(from.span.start, to.span.end);
            flow.push(FlowEdge { from, to, span });
        }
        self.expect(&TokenKind::RBrace, "`}` to close `flow`")?;
        let end = self
            .expect(&TokenKind::RBrace, "`}` to close the partition body")?
            .end;
        Ok(PartitionDecl {
            name,
            source,
            parts,
            flow,
            span: Span::new(start, end),
        })
    }

    /// `import_decl = "import" ident`
    /// (`docs/language/12-modules-and-imports.md`, ADR 0027).
    fn parse_import_decl(&mut self) -> Result<ImportDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `import`
        let name = self.expect_ident("a module name")?;
        let span = Span::new(start, name.span.end);
        Ok(ImportDecl { name, span })
    }

    /// `let_decl = "let" ident ( value_let | alias_let )`.  After the name,
    /// `[` opens a dimension alias's parameter list and a braced body parsed
    /// with the type grammar follows (ADR 0026, Decision 8); `:` or `{`
    /// continues the value form, whose body is the ordinary statement block
    /// (ADR 0027, Decision 1 as revised).  Like every other item body, both
    /// forms are brace-closed, so item boundaries stay independent of the
    /// expression grammar.  One token decides.
    fn parse_let_decl(&mut self) -> Result<LetDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `let`
        let name = self.expect_binder("a name after `let`")?;
        if self.eat(&TokenKind::LBracket) {
            let mut params = vec![self.expect_ident("an alias parameter")?];
            while self.eat(&TokenKind::Comma) {
                params.push(self.expect_ident("an alias parameter")?);
            }
            self.expect(&TokenKind::RBracket, "`]` to close the alias parameters")?;
            self.expect(&TokenKind::LBrace, "`{` to open the alias body")?;
            let body = self.parse_tl_expr()?;
            let end = self
                .expect(&TokenKind::RBrace, "`}` to close the alias body")?
                .end;
            Ok(LetDecl {
                name,
                kind: LetKind::DimAlias { params, body },
                span: Span::new(start, end),
            })
        } else {
            let ty = if self.eat(&TokenKind::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            if !self.check(&TokenKind::LBrace) {
                return Err(self.error(
                    "`{` to open the `let` body (a top-level `let` is brace-closed: \
                     `let name { ... }`)",
                ));
            }
            let value = self.parse_block()?;
            let span = Span::new(start, value.span.end);
            Ok(LetDecl {
                name,
                kind: LetKind::Value { ty, value },
                span,
            })
        }
    }

    /// `view_decl = "view" ident [ "in" part_ref ] [ conforms ] block`
    /// (`docs/language/10-views.md`).  After the name the next token is
    /// `in`, `:`, or `{`; `in` is contextual at this position only.
    fn parse_view_decl(&mut self) -> Result<ViewDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `view`
        let name = self.expect_ident("a view name")?;
        let part = if self.at_keyword("in") {
            self.bump_keyword();
            let partition = self.expect_ident("a partition name after `in`")?;
            self.expect(
                &TokenKind::Dot,
                "`.` and a part name: a view is in a part, as `P.p`",
            )?;
            let part = self.expect_ident("a part name")?;
            let span = Span::new(partition.span.start, part.span.end);
            Some(PartRef {
                partition,
                part,
                span,
            })
        } else {
            None
        };
        let conforms = self.parse_conforms_clause()?;
        let body = self.parse_block()?;
        let end = body.span.end;
        Ok(ViewDecl {
            name,
            part,
            conforms,
            body,
            span: Span::new(start, end),
        })
    }

    fn parse_enum_decl(&mut self) -> Result<EnumDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `enum`
        let name = self.expect_ident("an enum name")?;
        // `ordered` is contextual at this position only: after the enum
        // name the next token is either `{` or the word `ordered`.
        let ordered = self.at_keyword("ordered");
        if ordered {
            self.bump_keyword();
        }
        self.expect(&TokenKind::LBrace, "`{` to open the enum body")?;
        let mut variants = vec![self.expect_str("an enum variant string")?];
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            variants.push(self.expect_str("an enum variant string")?);
        }
        let end = self.expect(&TokenKind::RBrace, "`}` to close the enum")?;
        Ok(EnumDecl {
            name,
            ordered,
            variants,
            span: Span::new(start, end.end),
        })
    }

    fn parse_unit_decl(&mut self) -> Result<UnitDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `unit`
        let name = self.expect_ident("a unit name")?;
        self.expect(&TokenKind::LBrace, "`{` to open the unit body")?;
        let mut fields = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            fields.push(self.parse_field()?);
        }
        let end = self.expect(&TokenKind::RBrace, "`}` to close the unit body")?;
        Ok(UnitDecl {
            name,
            fields,
            span: Span::new(start, end.end),
        })
    }

    /// `store_decl` and the identical `registry_decl` (ADR 0033): the two
    /// share a production, so they share a parser, and `kind` supplies the
    /// noun for each diagnostic.
    fn parse_store_decl(&mut self, kind: StoreKind) -> Result<StoreDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `store` or `registry`
        let name = self.expect_ident(&format!("a {} name", kind.keyword()))?;
        let conforms = self.parse_conforms_clause()?;
        self.expect(
            &TokenKind::LBrace,
            &format!("`{{` to open the {} body", kind.keyword()),
        )?;
        let unit = self.parse_unit_clause()?;

        let mut attrs = Vec::new();
        let mut domain = Vec::new();
        let mut lateness = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            if self.at_keyword("attr") {
                self.parse_attr_block(&mut attrs)?;
            } else if self.at_keyword("domain") {
                self.parse_domain_block(&mut domain)?;
            } else if self.at_keyword("lateness") {
                self.parse_lateness_block(&mut lateness)?;
            } else if self.at_keyword("unit") {
                return Err(
                    self.error("the `unit` clause may appear only once, at the start of the body")
                );
            } else {
                return Err(self.error("expected `attr`, `domain`, `lateness`, or `}`"));
            }
        }
        let end = self.expect(
            &TokenKind::RBrace,
            &format!("`}}` to close the {} body", kind.keyword()),
        )?;
        Ok(StoreDecl {
            kind,
            name,
            unit,
            conforms,
            attrs,
            domain,
            lateness,
            span: Span::new(start, end.end),
        })
    }

    fn parse_shape_decl(&mut self) -> Result<ShapeDecl, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `shape`
        let name = self.expect_ident("a shape name")?;
        let params = self.parse_param_list()?;
        self.expect(&TokenKind::LBrace, "`{` to open the shape body")?;
        // The unit clause is optional: a shape with none is unit-agnostic.
        let unit = if self.at_keyword("unit") {
            Some(self.parse_unit_clause()?)
        } else {
            None
        };

        let mut attrs = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            if self.at_keyword("attr") {
                self.parse_attr_block(&mut attrs)?;
            } else if self.at_keyword("domain") {
                return Err(self.error("a shape cannot contain a `domain` block"));
            } else if self.at_keyword("lateness") {
                return Err(self.error(
                    "a shape cannot contain a `lateness` block: the contract \
                     belongs to the intake, so it is declared on the registry",
                ));
            } else if self.at_keyword("unit") {
                return Err(
                    self.error("the `unit` clause may appear only once, at the start of the body")
                );
            } else {
                return Err(self.error("expected `attr` or `}`"));
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}` to close the shape body")?;
        Ok(ShapeDecl {
            name,
            params,
            unit,
            attrs,
            span: Span::new(start, end.end),
        })
    }

    /// Parse the optional `: ShapeRef, ShapeRef, ...` conformance clause that
    /// may follow a store name.  Returns an empty vector when absent.
    fn parse_conforms_clause(&mut self) -> Result<Vec<ShapeRef>, ParseError> {
        let mut shapes = Vec::new();
        if self.eat(&TokenKind::Colon) {
            shapes.push(self.parse_shape_ref("a shape name after `:`")?);
            while self.eat(&TokenKind::Comma) {
                shapes.push(self.parse_shape_ref("a shape name after `,`")?);
            }
        }
        Ok(shapes)
    }

    /// Parse one conformance entry: a shape name with an optional positional
    /// argument list, e.g. `Tabular[Person]` or `PersonRecord`.
    fn parse_shape_ref(&mut self, what: &str) -> Result<ShapeRef, ParseError> {
        let name = self.expect_ident(what)?;
        let mut args = Vec::new();
        let mut end = name.span.end;
        if self.check(&TokenKind::LBracket) {
            self.pos += 1; // `[`
            args.push(self.parse_shape_arg()?);
            while self.eat(&TokenKind::Comma) {
                args.push(self.parse_shape_arg()?);
            }
            end = self
                .expect(&TokenKind::RBracket, "`]` to close the argument list")?
                .end;
        }
        Ok(ShapeRef {
            span: Span::new(name.span.start, end),
            name,
            args,
        })
    }

    /// Parse one conformance argument: a bare identifier (for a `Unit`
    /// parameter) or a string literal (for a `text` parameter).
    fn parse_shape_arg(&mut self) -> Result<ShapeArg, ParseError> {
        match self.cur_kind() {
            TokenKind::Ident(name) => {
                let id = Ident {
                    name: name.clone(),
                    span: self.cur_span(),
                };
                self.pos += 1;
                Ok(ShapeArg::Unit(id))
            }
            TokenKind::Str(value) => {
                let lit = StrLit {
                    value: value.clone(),
                    span: self.cur_span(),
                };
                self.pos += 1;
                Ok(ShapeArg::Str(lit))
            }
            _ => Err(self.error("expected a shape argument (a unit name or a string)")),
        }
    }

    /// Parse an optional `[name: Kind, ...]` shape parameter list.  Returns an
    /// empty vector when absent.  An empty `[]` is rejected.
    fn parse_param_list(&mut self) -> Result<Vec<ShapeParam>, ParseError> {
        let mut params = Vec::new();
        if self.check(&TokenKind::LBracket) {
            self.pos += 1; // `[`
            if self.check(&TokenKind::RBracket) {
                return Err(self.error("empty parameter list; omit the `[]`"));
            }
            params.push(self.parse_param()?);
            while self.eat(&TokenKind::Comma) {
                params.push(self.parse_param()?);
            }
            self.expect(&TokenKind::RBracket, "`]` to close the parameter list")?;
        }
        Ok(params)
    }

    /// Parse one shape parameter `name : Kind`.
    fn parse_param(&mut self) -> Result<ShapeParam, ParseError> {
        let name = self.expect_ident("a parameter name")?;
        self.expect(&TokenKind::Colon, "`:` after the parameter name")?;
        let kind = self.expect_ident("a parameter kind (e.g. `Unit`)")?;
        Ok(ShapeParam {
            span: Span::new(name.span.start, kind.span.end),
            name,
            kind,
        })
    }

    /// Parse the `unit { U }` clause that opens a store or shape body.
    fn parse_unit_clause(&mut self) -> Result<Ident, ParseError> {
        if !self.at_keyword("unit") {
            return Err(self.error("the body must begin with a `unit { ... }` clause"));
        }
        self.bump_keyword(); // `unit`
        self.expect(&TokenKind::LBrace, "`{` after `unit`")?;
        let unit = self.expect_ident("the tabulated unit name")?;
        // A field list here (`unit { id: int }`) is the common slip: the
        // clause names a unit declared on its own.
        if self.check(&TokenKind::Colon) {
            return Err(self.error(format!(
                "the `unit` clause names a declared unit, not its fields: \
                 declare the unit on its own (`unit Name {{ {}: ... }}`) and \
                 write `unit {{ Name }}` here",
                unit.name
            )));
        }
        self.expect(&TokenKind::RBrace, "`}` to close the `unit` clause")?;
        Ok(unit)
    }

    /// Parse an `attr { ... }` or `attr* { ... }` block, appending its
    /// attributes.  Shared by stores and shapes; repeated blocks merge into
    /// one attribute list.  The optional `*` (the `attr` identifier followed
    /// by the `Star` operator, ADR 0022) marks every attribute in the block
    /// bag-valued; one token after `attr` decides, so the form stays LL(1).
    fn parse_attr_block(&mut self, out: &mut Vec<Attr>) -> Result<(), ParseError> {
        self.bump_keyword(); // `attr`
        let many = if self.check(&TokenKind::Star) {
            let span = self.cur_span();
            self.pos += 1;
            Some(span)
        } else {
            None
        };
        self.expect(&TokenKind::LBrace, "`{` to open the block")?;
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            out.push(Attr {
                field: self.parse_field()?,
                many,
            });
        }
        self.expect(&TokenKind::RBrace, "`}` to close the block")?;
        Ok(())
    }

    /// Parse an attribute or field name: a plain identifier (one literal
    /// segment) or a backtick template split into literal and `{param}`
    /// segments.  Interpolating templates only resolve in a shape, but the
    /// surface syntax is uniform across units, stores, and shapes.
    fn parse_name_template(&mut self) -> Result<NameTemplate, ParseError> {
        match self.cur_kind() {
            TokenKind::Ident(name) => {
                let span = self.cur_span();
                let segments = vec![NameSeg::Lit(name.clone())];
                self.pos += 1;
                Ok(NameTemplate { segments, span })
            }
            TokenKind::Template(raw) => {
                let raw = raw.clone();
                let span = self.cur_span();
                self.pos += 1;
                split_template(&raw, span)
            }
            _ => Err(self.error("expected an attribute name")),
        }
    }

    fn parse_domain_block(&mut self, out: &mut Vec<DomainEntry>) -> Result<(), ParseError> {
        self.bump_keyword(); // `domain`
        self.expect(&TokenKind::LBrace, "`{` to open the domain block")?;
        while !self.check(&TokenKind::RBrace) && !self.at_eof() {
            let field = self.expect_ident("a field name")?;
            self.expect(&TokenKind::Colon, "`:` after the field name")?;
            let store = self.expect_ident("a store name")?;
            let span = Span::new(field.span.start, store.span.end);
            out.push(DomainEntry { field, store, span });
        }
        self.expect(&TokenKind::RBrace, "`}` to close the domain block")?;
        Ok(())
    }

    /// `lateness { column: expression }` (ADR 0037 decision 4): the intake
    /// contract of a registry.  The bound is an ordinary expression; the
    /// resolver evaluates it as a const of the column's difference type.
    ///
    /// **One entry per block.**  The expression grammar applies by
    /// juxtaposition, so a second `column:` after a bound would parse as an
    /// application argument of the bound, which no LL(1) lookahead can
    /// prevent.  Several contracts are therefore several blocks, merged in
    /// source order exactly as repeated `attr` blocks are.
    fn parse_lateness_block(&mut self, out: &mut Vec<LatenessEntry>) -> Result<(), ParseError> {
        self.bump_keyword(); // `lateness`
        self.expect(&TokenKind::LBrace, "`{` to open the lateness block")?;
        let column = self.expect_ident("a column name")?;
        self.expect(&TokenKind::Colon, "`:` after the column name")?;
        let bound = self.parse_expr_inner()?;
        let span = Span::new(column.span.start, bound.span.end);
        out.push(LatenessEntry {
            column,
            bound,
            span,
        });
        self.expect(
            &TokenKind::RBrace,
            "`}` to close the lateness block (one entry per block; write a \
             second `lateness { ... }` block for a second column)",
        )?;
        Ok(())
    }

    /// `name : type`, shared by unit fields and store/shape attributes.  The
    /// name may be a backtick template.
    fn parse_field(&mut self) -> Result<Field, ParseError> {
        let name = self.parse_name_template()?;
        self.expect(&TokenKind::Colon, "`:` after the field name")?;
        let ty = self.parse_type()?;
        let span = Span::new(name.span.start, ty.span().end);
        Ok(Field { name, ty, span })
    }

    /// Parse a type: a type-level expression (`tl_expr`,
    /// `docs/language/04-grammar.md`), optionally followed by a `?` optional
    /// marker.  The common case is still a single identifier (a primitive, a
    /// unit reference, or a named `enum`); the dimension forms of
    /// `11-physical-units.md` continue from it with `[`, `*`, `/`, or `^`.
    /// Which the base type is, is the resolver's decision; the `?` makes the
    /// value optional (ADR 0010).  One token of lookahead takes a single `?`
    /// if present, so the marker preserves LL(1).
    fn parse_type(&mut self) -> Result<TypeExpr, ParseError> {
        let mut ty = self.parse_tl_expr()?;
        if self.check(&TokenKind::Question) {
            let q = self.cur_span();
            self.pos += 1;
            ty.optional = Some(q);
            ty.span = Span::new(ty.span.start, q.end);
        }
        // The failure marker (ADR 0056 decision 1), after the `?`: `T?!`.
        if self.check(&TokenKind::Bang) {
            let bang = self.cur_span();
            self.pos += 1;
            ty.failing = Some(bang);
            ty.span = Span::new(ty.span.start, bang.end);
            if self.check(&TokenKind::Question) {
                return Err(self.error("the markers are written `?!`, not `!?`"));
            }
        }
        Ok(ty)
    }

    /// `tl_expr = tl_term { ("*" | "/") tl_term }`, left-associative.
    fn parse_tl_expr(&mut self) -> Result<TypeExpr, ParseError> {
        let mut lhs = self.parse_tl_term()?;
        loop {
            let mul = self.check(&TokenKind::Star);
            if !mul && !self.check(&TokenKind::Slash) {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_tl_term()?;
            let span = Span::new(lhs.span.start, rhs.span.end);
            let kind = if mul {
                TypeKind::Mul(Box::new(lhs), Box::new(rhs))
            } else {
                TypeKind::Div(Box::new(lhs), Box::new(rhs))
            };
            lhs = TypeExpr {
                kind,
                optional: None,
                failing: None,
                span,
            };
        }
        Ok(lhs)
    }

    /// `tl_term = tl_factor [ "^" [ "-" ] int ]`.  The exponent is an
    /// integer literal (the result dimension is computed at compile time),
    /// optionally negated; the lexer has no signed-int token, so the `-` is
    /// the ordinary `Minus`.
    fn parse_tl_term(&mut self) -> Result<TypeExpr, ParseError> {
        let base = self.parse_tl_factor()?;
        if !self.eat(&TokenKind::Caret) {
            return Ok(base);
        }
        let negated = self.eat(&TokenKind::Minus);
        let TokenKind::Int(n) = *self.cur_kind() else {
            return Err(self.error("expected an integer exponent after `^` in a type"));
        };
        let end = self.cur_span().end;
        self.pos += 1;
        let signed = if negated { -n } else { n };
        let exp = i32::try_from(signed)
            .map_err(|_| self.error("the type-level exponent is out of range"))?;
        let span = Span::new(base.span.start, end);
        Ok(TypeExpr {
            kind: TypeKind::Pow(Box::new(base), exp),
            optional: None,
            failing: None,
            span,
        })
    }

    /// `tl_factor = ident [ "[" ident "]" ] | "(" tl_expr ")" "[" ident "]"`.
    /// The bracket argument is a single identifier (a backing such as `real`,
    /// or an alias parameter); after a parenthesized group the bracket is
    /// mandatory, since a bare parenthesized dimension is not a type.
    fn parse_tl_factor(&mut self) -> Result<TypeExpr, ParseError> {
        if self.check(&TokenKind::LParen) {
            let start = self.cur_span().start;
            self.pos += 1;
            let inner = self.parse_tl_expr()?;
            self.expect(&TokenKind::RParen, "`)` to close the dimension group")?;
            self.expect(
                &TokenKind::LBracket,
                "`[` to apply the dimension to a backing (write `(...)[real]`)",
            )?;
            let backing = self.expect_ident("a backing type such as `real`")?;
            let end = self
                .expect(&TokenKind::RBracket, "`]` to close the type application")?
                .end;
            return Ok(TypeExpr {
                kind: TypeKind::Apply {
                    base: Box::new(inner),
                    backing,
                },
                optional: None,
                failing: None,
                span: Span::new(start, end),
            });
        }
        let name = self.expect_ident("a type")?;
        let start = name.span.start;
        let named = TypeExpr {
            span: name.span,
            kind: TypeKind::Named(name),
            optional: None,
            failing: None,
        };
        if !self.eat(&TokenKind::LBracket) {
            return Ok(named);
        }
        let backing = self.expect_ident("a backing type such as `real`")?;
        let end = self
            .expect(&TokenKind::RBracket, "`]` to close the type application")?
            .end;
        Ok(TypeExpr {
            kind: TypeKind::Apply {
                base: Box::new(named),
                backing,
            },
            optional: None,
            failing: None,
            span: Span::new(start, end),
        })
    }

    // --- expression sublanguage ---------------------------------------------
    //
    // One method per grammar production in `docs/language/04-grammar.md`,
    // layered loosest-binding to tightest.  Each level is a left-recursion-free
    // loop or a single optional over the next-tighter level, so one token of
    // lookahead decides whether to continue.

    /// `expr = pipe_expr`.
    fn parse_expr_inner(&mut self) -> Result<Expr, ParseError> {
        self.parse_pipe()
    }

    /// `pipe_expr = logic_expr { "|>" logic_expr }`, left-associative.  The
    /// pipe is structural and loosest, so it accepts an unparenthesized glue
    /// result (ADR 0040): a stage ending in a discharge needs no parens.
    fn parse_pipe(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_logic()?;
        while self.check(&TokenKind::PipeArrow) {
            self.pos += 1;
            let rhs = self.parse_logic()?;
            self.record_pipe_op(&rhs);
            lhs = self.binary(BinOp::Pipe, lhs, rhs);
        }
        Ok(lhs)
    }

    /// Record the operation head of a `|>` right-hand side.  The side is a
    /// curried application; its leftmost atom is the operation.  When that atom
    /// is a name (it always is for a real operation), its span is recorded for
    /// highlighting.
    fn record_pipe_op(&mut self, rhs: &Expr) {
        let mut head = rhs;
        while let ExprKind::App(callee, _) = &head.kind {
            head = callee;
        }
        if matches!(head.kind, ExprKind::Name(_)) {
            self.op_spans.push(head.span);
        }
    }

    /// `logic_expr = not_expr { logic_word not_expr }`: `and` and `or` share
    /// one homogeneous level (ADR 0040, Decision 2).  A chain of one word
    /// folds left; `a and b or c` is an operator meeting, as is an operand
    /// carrying an unparenthesized glue operator (Decision 3): `a ?? b and
    /// c` must be written `(a ?? b) and c`.  A meeting is recorded and the
    /// parse goes on, grouping `and` tighter than `or` and glue tighter
    /// than both.
    fn parse_logic(&mut self) -> Result<Expr, ParseError> {
        let start = self.cur_span().start;
        let (expr, glue) = self.parse_not()?;
        let mut operands = vec![Operand {
            expr,
            start,
            end: self.prev_end(),
            extra: glue,
        }];
        let mut words: Vec<(BinOp, &'static str, Span)> = Vec::new();
        loop {
            let (op, word) = if self.at_keyword("and") {
                (BinOp::And, "and")
            } else if self.at_keyword("or") {
                (BinOp::Or, "or")
            } else {
                break;
            };
            words.push((op, word, self.cur_span()));
            self.bump_keyword();
            let start = self.cur_span().start;
            let (expr, glue) = self.parse_not()?;
            operands.push(Operand {
                expr,
                start,
                end: self.prev_end(),
                extra: glue,
            });
        }
        if words.is_empty() {
            return Ok(operands.pop().expect("one operand").expr);
        }
        let region = Span::new(start, self.prev_end());
        let mut found = Vec::new();
        for (i, operand) in operands.iter().enumerate() {
            let Some(glue) = operand.extra else { continue };
            let (word, b) = match words.get(i) {
                Some(&(_, word, at)) => (
                    (word, at),
                    Reading {
                        open: vec![glue.last_start],
                        close: vec![region.end],
                    },
                ),
                None => (
                    (words[i - 1].1, words[i - 1].2),
                    Reading {
                        open: vec![region.start],
                        close: vec![glue.first_end],
                    },
                ),
            };
            let a = Reading {
                open: vec![operand.start],
                close: vec![operand.end],
            };
            found.push(self.meeting(glue.spelling, word.0, word.1, region, [a, b]));
        }
        let first = words[0].0;
        if let Some(&(_, word, at)) = words.iter().find(|w| w.0 != first) {
            // Wrap each run of `and`, then each run of `or`: either removes
            // the meeting.
            let runs = |op: BinOp| {
                let mut reading = Reading::default();
                let mut i = 0;
                while i < words.len() {
                    if words[i].0 != op {
                        i += 1;
                        continue;
                    }
                    let mut j = i;
                    while j + 1 < words.len() && words[j + 1].0 == op {
                        j += 1;
                    }
                    reading.open.push(operands[i].start);
                    reading.close.push(operands[j + 1].end);
                    i = j + 1;
                }
                reading
            };
            let readings = [runs(BinOp::And), runs(BinOp::Or)];
            found.push(self.meeting(words[0].1, word, at, region, readings));
        }
        found.sort_by_key(|e| e.span.start);
        self.recovered.extend(found);
        // `and` tighter than `or`: fold each `and` run, then the `or`s.
        let mut ops = words.iter().map(|w| w.0);
        let mut operands = operands.into_iter().map(|o| o.expr);
        let mut disjuncts = Vec::new();
        let mut acc = operands.next().expect("one operand");
        for rhs in operands {
            if ops.next() == Some(BinOp::And) {
                acc = self.binary(BinOp::And, acc, rhs);
            } else {
                disjuncts.push(acc);
                acc = rhs;
            }
        }
        let mut disjuncts = disjuncts.into_iter().chain(std::iter::once(acc));
        let mut acc = disjuncts.next().expect("one operand");
        for rhs in disjuncts {
            acc = self.binary(BinOp::Or, acc, rhs);
        }
        Ok(acc)
    }

    /// `not_expr = "not" not_expr | cmp_expr`.  Alongside the expression it
    /// reports an unparenthesized glue operator at its top (through any
    /// `not` prefixes), so `parse_logic` can enforce the ADR 0040 meeting
    /// rule on its operands.
    fn parse_not(&mut self) -> Result<(Expr, Option<Glue>), ParseError> {
        if self.at_keyword("not") {
            let start = self.cur_span().start;
            self.bump_keyword();
            let (inner, glue) = self.parse_not()?;
            let span = Span::new(start, inner.span.end);
            Ok((
                Expr {
                    kind: ExprKind::Unary(UnOp::Not, Box::new(inner)),
                    span,
                },
                glue,
            ))
        } else {
            self.parse_cmp()
        }
    }

    /// `cmp_expr = glue_expr [ cmp_op glue_expr | "is" presence ]`.
    /// Non-associative: at most one comparison or presence test.  The glue
    /// operators have no rank against the comparisons (ADR 0040,
    /// Decision 3), so an unparenthesized glue chain on either side of a
    /// consumed comparison or `is` is an operator meeting, recorded and
    /// then grouped glue first; when no comparison is consumed the flag
    /// propagates for `parse_logic` to check.
    fn parse_cmp(&mut self) -> Result<(Expr, Option<Glue>), ParseError> {
        let lstart = self.cur_span().start;
        let (lhs, lhs_glue) = self.parse_glue()?;
        let lend = self.prev_end();
        if self.at_keyword("is") {
            let at = self.cur_span();
            self.bump_keyword();
            let pres = if self.at_keyword("missing") {
                self.bump_keyword();
                Presence::Missing
            } else if self.at_keyword("invalid") {
                self.bump_keyword();
                Presence::Invalid
            } else if self.at_keyword("known") {
                // Removed with ADR 0056: with three states, "known" no
                // longer names one test.
                return Err(self.error(
                    "`is known` was removed: write `not (x is missing)`, and \
                     `not (x is invalid)` for a value that may have failed",
                ));
            } else {
                return Err(self.error("expected `missing` or `invalid` after `is`"));
            };
            let end = self.prev_end();
            if let Some(glue) = lhs_glue {
                let readings = [
                    Reading {
                        open: vec![lstart],
                        close: vec![lend],
                    },
                    Reading {
                        open: vec![glue.last_start],
                        close: vec![end],
                    },
                ];
                let region = Span::new(lstart, end);
                let e = self.meeting(glue.spelling, "is", at, region, readings);
                self.recovered.push(e);
            }
            let span = Span::new(lhs.span.start, end);
            return Ok((
                Expr {
                    kind: ExprKind::Presence(Box::new(lhs), pres),
                    span,
                },
                None,
            ));
        }
        let op = match self.cur_kind() {
            TokenKind::EqEq => Some((BinOp::Eq, "==")),
            TokenKind::BangEq => Some((BinOp::Ne, "!=")),
            TokenKind::Lt => Some((BinOp::Lt, "<")),
            TokenKind::LtEq => Some((BinOp::Le, "<=")),
            TokenKind::Gt => Some((BinOp::Gt, ">")),
            TokenKind::GtEq => Some((BinOp::Ge, ">=")),
            TokenKind::Ident(s) if s == "in" => Some((BinOp::In, "in")),
            _ => None,
        };
        match op {
            Some((op, spelling)) => {
                let at = self.cur_span();
                self.pos += 1;
                let rstart = self.cur_span().start;
                let (rhs, rhs_glue) = self.parse_glue()?;
                let rend = self.prev_end();
                if let Some(glue) = lhs_glue.or(rhs_glue) {
                    // Wrap each glue side, or the comparison between them.
                    let mut a = Reading::default();
                    for (side, start, end) in [(lhs_glue, lstart, lend), (rhs_glue, rstart, rend)] {
                        if side.is_some() {
                            a.open.push(start);
                            a.close.push(end);
                        }
                    }
                    let b = Reading {
                        open: vec![lhs_glue.map_or(lstart, |g| g.last_start)],
                        close: vec![rhs_glue.map_or(rend, |g| g.first_end)],
                    };
                    let region = Span::new(lstart, rend);
                    let e = self.meeting(glue.spelling, spelling, at, region, [a, b]);
                    self.recovered.push(e);
                }
                Ok((self.binary(op, lhs, rhs), None))
            }
            None => Ok((lhs, lhs_glue)),
        }
    }

    /// `glue_expr = add_expr [ glue_op add_expr { glue_op add_expr } ]`: the
    /// unranked level (ADR 0040, Decision 3).  `??` and the four tacks share
    /// it, and a chain is one operator, committed at the first glue token:
    /// `??` is right-associative (a chain discharges at its first present
    /// value, ADR 0039) and each tack folds left (ADR 0031).  A different
    /// glue operator mid-chain is an operator meeting, recorded and then
    /// grouped left to right, and the returned flag lets the comparison and
    /// logic levels refuse an unparenthesized meeting on their side.
    fn parse_glue(&mut self) -> Result<(Expr, Option<Glue>), ParseError> {
        let start = self.cur_span().start;
        let lhs = self.parse_add()?;
        let first_end = self.prev_end();
        let Some((_, spelling)) = self.glue_op() else {
            return Ok((lhs, None));
        };
        // Each run of one operator, with its operands.
        let mut runs: Vec<(BinOp, &'static str, Span, Vec<Operand<()>>)> = Vec::new();
        let mut first = Some(lhs);
        while let Some((op, spelling)) = self.glue_op() {
            let at = self.cur_span();
            self.pos += 1;
            let operand_start = self.cur_span().start;
            let expr = self.parse_add()?;
            let operand = Operand {
                expr,
                start: operand_start,
                end: self.prev_end(),
                extra: (),
            };
            match runs.last_mut() {
                Some(run) if run.0 == op => run.3.push(operand),
                _ => runs.push((op, spelling, at, vec![operand])),
            }
            if let Some(lhs) = first.take() {
                let run = runs.last_mut().expect("just pushed");
                let operand = Operand {
                    expr: lhs,
                    start,
                    end: first_end,
                    extra: (),
                };
                run.3.insert(0, operand);
            }
        }
        let end = self.prev_end();
        let last_start = runs
            .last()
            .and_then(|run| run.3.last())
            .map_or(start, |o| o.start);
        if runs.len() > 1 {
            // Close each run but the last from the start, or open each one
            // after the first at its predecessor's last operand.
            let mut a = Reading::default();
            let mut b = Reading::default();
            for run in &runs[..runs.len() - 1] {
                let last = run.3.last().expect("a run has an operand");
                a.open.push(start);
                a.close.push(last.end);
                b.open.push(last.start);
                b.close.push(end);
            }
            let (_, other, at, _) = runs[1];
            let e = self.meeting(spelling, other, at, Span::new(start, end), [a, b]);
            self.recovered.push(e);
        }
        let mut acc: Option<Expr> = None;
        for (op, _, _, operands) in runs {
            let operands = acc
                .take()
                .into_iter()
                .chain(operands.into_iter().map(|o| o.expr));
            acc = Some(self.fold_glue(op, operands.collect()));
        }
        let glue = Glue {
            spelling,
            first_end,
            last_start,
        };
        Ok((acc.expect("one run"), Some(glue)))
    }

    /// One glue chain: `??` and `!!` discharge right, the tacks fold left.
    fn fold_glue(&self, op: BinOp, operands: Vec<Expr>) -> Expr {
        if matches!(op, BinOp::Coalesce | BinOp::Recover) {
            let mut rev = operands.into_iter().rev();
            let mut acc = rev.next().expect("the chain holds at least the lhs");
            for operand in rev {
                acc = self.binary(op, operand, acc);
            }
            acc
        } else {
            let mut fwd = operands.into_iter();
            let mut acc = fwd.next().expect("the chain holds at least the lhs");
            for operand in fwd {
                acc = self.binary(op, acc, operand);
            }
            acc
        }
    }

    /// The glue tokens: `??` (ADR 0039) and the four tacks (ADR 0031).
    fn glue_op(&self) -> Option<(BinOp, &'static str)> {
        match self.cur_kind() {
            TokenKind::QuestionQuestion => Some((BinOp::Coalesce, "??")),
            TokenKind::BangBang => Some((BinOp::Recover, "!!")),
            TokenKind::LtLt => Some((BinOp::Min, "<<")),
            TokenKind::GtGt => Some((BinOp::Max, ">>")),
            TokenKind::LtColon => Some((BinOp::KeepLeft, "<:")),
            TokenKind::ColonGt => Some((BinOp::KeepRight, ":>")),
            _ => None,
        }
    }

    /// The ADR 0040 meeting diagnostic: two operators with no relative rank
    /// met without parentheses at `at`, in the expression `region`, with
    /// the two parenthesizations that fix it.
    fn meeting(
        &self,
        left: &str,
        right: &str,
        at: Span,
        region: Span,
        readings: [Reading; 2],
    ) -> ParseError {
        ParseError {
            // ADR 0040.
            message: format!("mixing `{left}` with `{right}` needs parentheses"),
            span: at,
            meeting: Some(Box::new(Meeting { region, readings })),
        }
    }

    /// `add_expr = mul_expr { ("+" | "-") mul_expr }`.
    fn parse_add(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.cur_kind() {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_mul()?;
            lhs = self.binary(op, lhs, rhs);
        }
        Ok(lhs)
    }

    /// `mul_expr = unary_expr { ("*" | "/") unary_expr }`.
    fn parse_mul(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.cur_kind() {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_unary()?;
            lhs = self.binary(op, lhs, rhs);
        }
        Ok(lhs)
    }

    /// `unary_expr = "-" unary_expr | pow_expr`.
    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        if self.check(&TokenKind::Minus) {
            let start = self.cur_span().start;
            self.pos += 1;
            let inner = self.parse_unary()?;
            let span = Span::new(start, inner.span.end);
            Ok(Expr {
                kind: ExprKind::Unary(UnOp::Neg, Box::new(inner)),
                span,
            })
        } else {
            self.parse_pow()
        }
    }

    /// `pow_expr = app_expr [ "^" unary_expr ]`, right-associative through the
    /// `unary_expr` right operand.
    fn parse_pow(&mut self) -> Result<Expr, ParseError> {
        let base = self.parse_app()?;
        if self.check(&TokenKind::Caret) {
            self.pos += 1;
            let rhs = self.parse_unary()?;
            Ok(self.binary(BinOp::Pow, base, rhs))
        } else {
            Ok(base)
        }
    }

    /// `app_expr = card_expr { card_expr }`, application by juxtaposition,
    /// left-associative.
    fn parse_app(&mut self) -> Result<Expr, ParseError> {
        let mut e = self.parse_card()?;
        while self.at_postfix_start() {
            let arg = self.parse_card()?;
            let span = Span::new(e.span.start, arg.span.end);
            e = Expr {
                kind: ExprKind::App(Box::new(e), Box::new(arg)),
                span,
            };
        }
        Ok(e)
    }

    /// `card_expr = "#" card_expr | postfix` (ADR 0031, Decision 9).
    ///
    /// The operand is a `card_expr`, not a whole `unary_expr`, which is what
    /// makes `#` bind *looser than member access* (`#b.x` is `#(b.x)`, since
    /// `postfix` consumes the `.x`) and *tighter than the comparisons*
    /// (`#b > 3` is `(#b) > 3`, since the comparison level sits above).
    /// Sitting inside the application spine also keeps `#b` usable as an
    /// argument: `f #b` is `f (#b)`, one token of lookahead, no ambiguity.
    fn parse_card(&mut self) -> Result<Expr, ParseError> {
        if self.check(&TokenKind::Hash) {
            let start = self.cur_span().start;
            self.pos += 1;
            let inner = self.parse_card()?;
            let span = Span::new(start, inner.span.end);
            Ok(Expr {
                kind: ExprKind::Unary(UnOp::Card, Box::new(inner)),
                span,
            })
        } else {
            self.parse_postfix()
        }
    }

    /// True when the current token can begin a `card_expr` (a `#` prefix or a
    /// primary), so the application spine should consume another argument.  A
    /// `|` opens a lambda argument; `|>` (a distinct token) never does, so a
    /// pipe ends the spine.  A `Template` is a backticked combiner
    /// (`` fold `+` (|v| v) b ``, ADR 0031 Decision 6) and a `Hash` a
    /// cardinality operand (`f #b`).
    fn at_postfix_start(&self) -> bool {
        match self.cur_kind() {
            TokenKind::Int(_)
            | TokenKind::Float(_)
            | TokenKind::Str(_)
            | TokenKind::Template(_)
            | TokenKind::LParen
            | TokenKind::LBrace
            | TokenKind::Hash
            | TokenKind::Pipe => true,
            TokenKind::Ident(s) => !is_expr_reserved(s),
            _ => false,
        }
    }

    /// `postfix = primary { "." ident }`, member access, the tightest binding.
    fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        let mut e = self.parse_primary()?;
        while self.check(&TokenKind::Dot) {
            self.pos += 1;
            let field = self.expect_ident("a field name after `.`")?;
            let span = Span::new(e.span.start, field.span.end);
            e = Expr {
                kind: ExprKind::Member(Box::new(e), field),
                span,
            };
        }
        Ok(e)
    }

    /// `primary = number | string | ident [ "[" type_args "]" ] | lambda |
    /// paren | block`.
    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        let span = self.cur_span();
        let kind = self.cur_kind().clone();
        match kind {
            TokenKind::Int(n) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Int(n),
                    span,
                })
            }
            TokenKind::Float(f) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Float(f),
                    span,
                })
            }
            TokenKind::Str(s) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Str(s),
                    span,
                })
            }
            TokenKind::Ident(s) => {
                if s == "if" {
                    return self.parse_if();
                }
                // Bindings inside an expression live in a block (ADR 0072).
                if s == "let" {
                    return Err(self.error(
                        "a `let` inside an expression needs a block: write \
                         `{ let x = ...; result }`",
                    ));
                }
                if is_expr_reserved(&s) {
                    return Err(self.error(format!("`{s}` is a reserved operator, not a value")));
                }
                // In value position `invalid` takes its reason, a string
                // literal (ADR 0079 decision 1); `is invalid` is parsed
                // elsewhere, so the position decides.
                if s == "invalid" {
                    self.pos += 1;
                    let TokenKind::Str(reason) = self.cur_kind().clone() else {
                        return Err(ParseError {
                            message: "`invalid` needs a reason: write `invalid \"...\"`, \
                                      saying which rule the value breaks"
                                .to_string(),
                            span,
                            meeting: None,
                        });
                    };
                    let end = self.cur_span().end;
                    self.pos += 1;
                    return Ok(Expr {
                        kind: ExprKind::Marker(Marker::Invalid, Some(reason)),
                        span: Span::new(span.start, end),
                    });
                }
                let kind = match s.as_str() {
                    "true" => ExprKind::Bool(true),
                    "false" => ExprKind::Bool(false),
                    // ADR 0056 decision 9: reserved in value position, as
                    // `true` and `false` are.
                    "missing" => ExprKind::Marker(Marker::Missing, None),
                    _ => ExprKind::Name(s),
                };
                self.pos += 1;
                if let ExprKind::Name(name) = &kind
                    && self.check(&TokenKind::LBracket)
                {
                    let head = Ident {
                        name: name.clone(),
                        span,
                    };
                    return self.parse_type_app(head);
                }
                Ok(Expr { kind, span })
            }
            // A backticked combiner (ADR 0031, Decision 6).  The token already
            // lexes as a `Template`; because `` `or` `` and `` `and` `` are
            // templates rather than words, the reserved-operator collision that
            // makes bare combiner names impossible never arises.
            TokenKind::Template(raw) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Combiner(raw),
                    span,
                })
            }
            TokenKind::Pipe => self.parse_lambda(),
            TokenKind::LParen => self.parse_paren(),
            TokenKind::LBrace => self.parse_block_expr(),
            _ => Err(self.error("expected an expression")),
        }
    }

    /// `type_app = ident "[" type { "," type } "]"`, the generic type
    /// application in expression position (ADR 0053, Decision 7).  The
    /// cursor is on the `[`.  `[` never followed an identifier in an
    /// expression before, so the choice is one token.  Each element reuses
    /// the type grammar, which also reads a mode name such as `round` (a
    /// bare identifier); the checker decides which heads take brackets and
    /// what each element means.  An element may also be a field entry
    /// `.f: T` (ADR 0057 decision 3), decided by its leading `.`.
    fn parse_type_app(&mut self, head: Ident) -> Result<Expr, ParseError> {
        self.pos += 1; // `[`
        if self.check(&TokenKind::RBracket) {
            return Err(self.error(format!(
                "expected a type inside `{}[...]`; the brackets cannot be empty",
                head.name
            )));
        }
        let mut args = vec![self.parse_type_arg()?];
        while self.eat(&TokenKind::Comma) {
            args.push(self.parse_type_arg()?);
        }
        let end = self
            .expect(&TokenKind::RBracket, "`]` to close the type arguments")?
            .end;
        let span = Span::new(head.span.start, end);
        Ok(Expr {
            kind: ExprKind::TypeApp { head, args },
            span,
        })
    }

    /// `type_arg = "." ident ":" type | type`.
    fn parse_type_arg(&mut self) -> Result<TypeArg, ParseError> {
        let start = self.cur_span().start;
        if !self.eat(&TokenKind::Dot) {
            return Ok(TypeArg::plain(self.parse_type()?));
        }
        let field = self.expect_ident("a field name after `.` in a bracket")?;
        self.expect(&TokenKind::Colon, "`:` and the field's type")?;
        let ty = self.parse_type()?;
        let span = Span::new(start, ty.span.end);
        Ok(TypeArg {
            field: Some(field),
            ty,
            span,
        })
    }

    /// `if_expr = "if" logic_expr "then" logic_expr "else" logic_expr`
    /// (ADR 0015).
    fn parse_if(&mut self) -> Result<Expr, ParseError> {
        let start = self.cur_span().start;
        self.bump_keyword(); // `if`
        let cond = self.parse_logic()?;
        if !self.at_keyword("then") {
            return Err(self.error("expected `then` after the `if` condition"));
        }
        self.bump_keyword(); // `then`
        let then = self.parse_logic()?;
        if !self.at_keyword("else") {
            return Err(self.error("expected `else` after the `then` branch"));
        }
        self.bump_keyword(); // `else`
        let els = self.parse_logic()?;
        let end = els.span.end;
        Ok(Expr {
            kind: ExprKind::If {
                cond: Box::new(cond),
                then: Box::new(then),
                els: Box::new(els),
            },
            span: Span::new(start, end),
        })
    }

    /// `lambda = "|" [ ident { "," ident } ] "|" [ ":" type ] logic_expr`.
    /// The body is a `logic_expr`, so a top-level `|>` inside a lambda must
    /// be parenthesized.
    fn parse_lambda(&mut self) -> Result<Expr, ParseError> {
        let start = self.cur_span().start;
        self.pos += 1; // opening `|`
        let mut params = Vec::new();
        if !self.check(&TokenKind::Pipe) {
            params.push(self.expect_ident("a lambda parameter")?);
            while self.eat(&TokenKind::Comma) {
                params.push(self.expect_ident("a lambda parameter")?);
            }
        }
        self.expect(&TokenKind::Pipe, "`|` to close the lambda parameters")?;
        let ret = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_logic()?;
        let span = Span::new(start, body.span.end);
        Ok(Expr {
            kind: ExprKind::Lambda {
                params,
                ret,
                body: Box::new(body),
            },
            span,
        })
    }

    /// `paren = "(" ( record_body | tuple_body ) ")"`.  A leading `.` selects a
    /// record; otherwise a tuple body, whose single-element form `(e)` is plain
    /// grouping and reduces to `e`.  `()` is the record with no fields
    /// (ADR 0082 decision 1), so a tuple always has two or more elements.
    fn parse_paren(&mut self) -> Result<Expr, ParseError> {
        let start = self.cur_span().start;
        self.pos += 1; // `(`
        if self.check(&TokenKind::RParen) {
            let end = self.cur_span().end;
            self.pos += 1;
            return Ok(Expr {
                kind: ExprKind::Record(Vec::new()),
                span: Span::new(start, end),
            });
        }
        if self.check(&TokenKind::Dot) || self.check(&TokenKind::Ellipsis) {
            let mut fields = vec![self.parse_record_item()?];
            while self.eat(&TokenKind::Comma) {
                fields.push(self.parse_record_item()?);
            }
            let end = self
                .expect(&TokenKind::RParen, "`)` to close the record")?
                .end;
            return Ok(Expr {
                kind: ExprKind::Record(fields),
                span: Span::new(start, end),
            });
        }
        let mut elems = vec![self.parse_expr_inner()?];
        while self.eat(&TokenKind::Comma) {
            elems.push(self.parse_expr_inner()?);
        }
        let end = self
            .expect(&TokenKind::RParen, "`)` to close the group")?
            .end;
        if elems.len() == 1 {
            // Grouping: `(e)` is `e`.
            Ok(elems.pop().unwrap())
        } else {
            Ok(Expr {
                kind: ExprKind::Tuple(elems),
                span: Span::new(start, end),
            })
        }
    }

    /// `field = "." ident [ ":" type ] "=" expr | "..." expr`, one record
    /// item: the first token picks a labeled field or a spread (ADR 0043).
    fn parse_record_item(&mut self) -> Result<RecordItem, ParseError> {
        if self.check(&TokenKind::Ellipsis) {
            let start = self.cur_span().start;
            self.pos += 1; // `...`
            let value = self.parse_expr_inner()?;
            let span = Span::new(start, value.span.end);
            return Ok(RecordItem::Spread { value, span });
        }
        Ok(RecordItem::Field(self.parse_record_field()?))
    }

    /// One labeled record field, `.name [: Type] = value`.
    fn parse_record_field(&mut self) -> Result<RecordField, ParseError> {
        let start = self.expect(&TokenKind::Dot, "`.` to start a record field")?;
        let name = self.expect_ident("a field name")?;
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq, "`=` after the field name")?;
        let value = self.parse_expr_inner()?;
        let span = Span::new(start.start, value.span.end);
        Ok(RecordField {
            name,
            ty,
            value,
            span,
        })
    }

    /// A `block` in expression position.
    fn parse_block_expr(&mut self) -> Result<Expr, ParseError> {
        let block = self.parse_block()?;
        let span = block.span;
        Ok(Expr {
            kind: ExprKind::Block(block),
            span,
        })
    }

    /// `block = "{" [ stmt { ";" stmt } [ ";" ] ] "}"`.
    fn parse_block(&mut self) -> Result<Block, ParseError> {
        let start = self.expect(&TokenKind::LBrace, "`{` to open the block")?;
        let mut stmts = Vec::new();
        let mut last_start = self.pos;
        if !self.check(&TokenKind::RBrace) {
            stmts.push(self.parse_stmt()?);
            while self.eat(&TokenKind::Semi) {
                if self.check(&TokenKind::RBrace) {
                    break; // an optional trailing `;`
                }
                last_start = self.pos;
                stmts.push(self.parse_stmt()?);
            }
        }
        // `let`/`assert` are reserved in expressions, so a statement keyword
        // here means the separator was forgotten; say so instead of the
        // generic close-brace error.  The span is the statement's last
        // token, so the reported line is the one that needs the `;`.
        for kw in ["let", "assert"] {
            if self.at_keyword(kw) {
                return Err(ParseError {
                    message: format!(
                        "expected `;` after this, to end the statement before the next `{kw}`"
                    ),
                    span: self.tokens[self.pos - 1].span,
                    meeting: None,
                });
            }
        }
        // A block that ends in a `let` has no result.  Usually a forgotten
        // `;` let the `let`'s value run on and swallow the next line, the
        // intended result, as an argument (`let n = #b` then `(.n = n)`);
        // record where, so the checker that rejects the block can point at
        // the `;` instead of the missing result.
        let run_on = (self.check(&TokenKind::RBrace)
            && matches!(stmts.last(), Some(Stmt::Let { .. } | Stmt::LetPair { .. })))
        .then(|| self.swallowed_line(last_start))
        .flatten()
        .map(|before| self.tokens[before].span);
        let end = self
            .expect(&TokenKind::RBrace, "`}` to close the block")?
            .end;
        Ok(Block {
            stmts,
            span: Span::new(start.start, end),
            run_on,
        })
    }

    /// In the statement from token `from` up to the current token, the
    /// first line that is an application argument of the line before: a
    /// token that starts a line, outside any bracket the statement opened,
    /// juxtaposed with the token before it (one ends a value, the next
    /// starts one).  Returns the index of the token before the line break.
    /// A line that starts with an operator, such as `|>`, continues the
    /// expression and is not one.
    fn swallowed_line(&self, from: usize) -> Option<usize> {
        let ends_value = |k: &TokenKind| {
            matches!(
                k,
                TokenKind::Ident(_)
                    | TokenKind::Int(_)
                    | TokenKind::Float(_)
                    | TokenKind::Str(_)
                    | TokenKind::Template(_)
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
            )
        };
        let starts_value = |k: &TokenKind| match k {
            TokenKind::Ident(word) => !is_expr_reserved(word),
            _ => matches!(
                k,
                TokenKind::Int(_)
                    | TokenKind::Float(_)
                    | TokenKind::Str(_)
                    | TokenKind::Template(_)
                    | TokenKind::LParen
                    | TokenKind::LBrace
                    | TokenKind::Hash
            ),
        };
        let mut depth = 0usize;
        for i in from + 1..self.pos {
            let token = &self.tokens[i];
            if depth == 0
                && token.line_start
                && starts_value(&token.kind)
                && ends_value(&self.tokens[i - 1].kind)
            {
                return Some(i - 1);
            }
            match token.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    depth = depth.saturating_sub(1)
                }
                _ => {}
            }
        }
        None
    }

    /// `stmt = let_stmt | assert_stmt | expr`.  `let` and `assert` are reserved
    /// only here, in statement position.  After `let`, `(` opens a pair
    /// pattern (ADR 0047) and an identifier the single-name form.
    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        if self.at_keyword("let") {
            self.bump_keyword();
            if self.check(&TokenKind::LParen) {
                let start = self.cur_span().start;
                self.pos += 1;
                let left = self.expect_binder("a name in a `let (a, b)` pattern")?;
                self.expect(&TokenKind::Comma, "`,` between the two names of a pair")?;
                let right = self.expect_binder("a second name in a `let (a, b)` pattern")?;
                let end = self
                    .expect(&TokenKind::RParen, "`)` to close a `let (a, b)` pattern")?
                    .end;
                self.expect(&TokenKind::Eq, "`=` in a `let` binding")?;
                let value = self.parse_expr_inner()?;
                return Ok(Stmt::LetPair {
                    left,
                    right,
                    value,
                    span: Span::new(start, end),
                });
            }
            let name = self.expect_binder("a name after `let`")?;
            let ty = if self.eat(&TokenKind::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            self.expect(&TokenKind::Eq, "`=` in a `let` binding")?;
            let value = self.parse_expr_inner()?;
            Ok(Stmt::Let { name, ty, value })
        } else if self.at_keyword("assert") {
            self.bump_keyword();
            let e = self.parse_expr_inner()?;
            Ok(Stmt::Assert(e))
        } else {
            Ok(Stmt::Expr(self.parse_expr_inner()?))
        }
    }

    /// Build a binary node spanning from its left to its right operand.
    fn binary(&self, op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
        let span = Span::new(lhs.span.start, rhs.span.end);
        Expr {
            kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
            span,
        }
    }
}

/// Split the raw inner text of a backtick template into literal and `{param}`
/// segments.  `span` covers the whole token (including the backticks), so a
/// parameter's span is measured from `span.start + 1`, the first inner byte.
fn split_template(raw: &str, span: Span) -> Result<NameTemplate, ParseError> {
    let base = span.start + 1;
    let mut segments = Vec::new();
    let mut lit = String::new();
    let mut chars = raw.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '{' => {
                if !lit.is_empty() {
                    segments.push(NameSeg::Lit(std::mem::take(&mut lit)));
                }
                let name_start = base + i + 1; // first byte after `{`
                let mut name = String::new();
                let mut closed = false;
                while let Some(&(_, d)) = chars.peek() {
                    chars.next();
                    if d == '}' {
                        closed = true;
                        break;
                    }
                    name.push(d);
                }
                if !closed {
                    return Err(ParseError {
                        message: "unterminated `{` in template name".into(),
                        span,
                        meeting: None,
                    });
                }
                if name.is_empty() {
                    return Err(ParseError {
                        message: "empty `{}` in template name".into(),
                        span,
                        meeting: None,
                    });
                }
                let name_span = Span::new(name_start, name_start + name.len());
                if !crate::lexer::is_identifier(&name) {
                    return Err(ParseError {
                        message: format!("`{name}` is not a valid name parameter"),
                        span: name_span,
                        meeting: None,
                    });
                }
                segments.push(NameSeg::Param(Ident {
                    name: crate::unicode::to_nfc(&name),
                    span: name_span,
                }));
            }
            '}' => {
                return Err(ParseError {
                    message: "unmatched `}` in template name".into(),
                    span,
                    meeting: None,
                });
            }
            _ => lit.push(c),
        }
    }
    if !lit.is_empty() {
        segments.push(NameSeg::Lit(lit));
    }
    if segments.is_empty() {
        return Err(ParseError {
            message: "empty template name".into(),
            span,
            meeting: None,
        });
    }
    Ok(NameTemplate { segments, span })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenize;

    fn parse_str(src: &str) -> Result<Program, ParseError> {
        let tokens = tokenize(src).expect("should lex");
        parse(&tokens)
    }

    #[test]
    fn parses_worked_example() {
        let src = r#"
            unit Person {
              id: text
            }

            unit Department {
              code: text
            }

            store Departments {
              unit { Department }
              attr { name: text }
            }

            store Persons {
              unit { Person }
              attr { birthdate: date }
              attr { last_name: text }
            }
        "#;
        let program = parse_str(src).expect("should parse");
        assert_eq!(program.items.len(), 4);

        let Item::Unit(person) = &program.items[0] else {
            panic!("expected a unit");
        };
        assert_eq!(person.name.name, "Person");
        assert_eq!(person.fields.len(), 1);
        assert_eq!(person.fields[0].name.as_literal(), Some("id"));

        let Item::Store(persons) = &program.items[3] else {
            panic!("expected a store");
        };
        assert_eq!(persons.name.name, "Persons");
        assert_eq!(persons.unit.name, "Person");
        // Repeated `attr` blocks merge into one attribute list.
        assert_eq!(persons.attrs.len(), 2);
        assert_eq!(persons.attrs[0].field.name.as_literal(), Some("birthdate"));
        assert_eq!(persons.attrs[1].field.name.as_literal(), Some("last_name"));
    }

    #[test]
    fn parses_view_declaration() {
        let program = parse_str("view machine_temperature { readings }").expect("should parse");
        let Item::View(v) = &program.items[0] else {
            panic!("expected a view");
        };
        assert_eq!(v.name.name, "machine_temperature");
        assert!(v.conforms.is_empty());
        assert_eq!(v.body.stmts.len(), 1);
    }

    #[test]
    fn parses_conditional() {
        let toks = tokenize("if a then b else c").expect("lex");
        let expr = crate::parse_expr(&toks).expect("parse");
        assert!(matches!(expr.kind, ExprKind::If { .. }));
    }

    #[test]
    fn conditional_requires_then_and_else() {
        let toks = tokenize("if a then b").expect("lex");
        assert!(crate::parse_expr(&toks).is_err());
    }

    #[test]
    fn parses_view_with_conformance() {
        let program =
            parse_str("view feature : Tabular[Machine] { readings }").expect("should parse");
        let Item::View(v) = &program.items[0] else {
            panic!("expected a view");
        };
        assert_eq!(v.conforms.len(), 1);
        assert_eq!(v.conforms[0].name.name, "Tabular");
    }

    #[test]
    fn parses_a_views_part_before_its_conformance() {
        let program =
            parse_str("view f in by_patient.train : Named { by_patient.train }").expect("parse");
        let Item::View(v) = &program.items[0] else {
            panic!("expected a view");
        };
        let part = v.part.as_ref().expect("an `in` clause");
        assert_eq!(part.partition.name, "by_patient");
        assert_eq!(part.part.name, "train");
        assert_eq!(v.conforms[0].name.name, "Named");
        // A partition alone names no part.
        assert!(parse_str("view f in by_patient { by_patient.train }").is_err());
        // `in` is a keyword only after the view name.
        let program = parse_str("view in { readings }").expect("a view named `in`");
        let Item::View(v) = &program.items[0] else {
            panic!("expected a view");
        };
        assert!(v.part.is_none());
    }

    #[test]
    fn parses_enum_declaration_and_reference() {
        let src = r#"
            enum Status {
              "active"
              "inactive"
            }
            store S { unit { U } attr { status: Status } }
        "#;
        let program = parse_str(src).unwrap();

        let Item::Enum(e) = &program.items[0] else {
            panic!("expected an enum declaration");
        };
        assert_eq!(e.name.name, "Status");
        let values: Vec<&str> = e.variants.iter().map(|v| v.value.as_str()).collect();
        assert_eq!(values, ["active", "inactive"]);
        assert!(!e.ordered);

        let Item::Store(s) = &program.items[1] else {
            panic!("expected a store");
        };
        assert_eq!(s.attrs[0].field.ty.named().unwrap().name, "Status");
        assert!(!s.attrs[0].field.ty.is_optional());
    }

    #[test]
    fn parses_ordered_enum_declaration() {
        let program = parse_str(r#"enum Severity ordered { "low" "medium" "high" }"#).unwrap();
        let Item::Enum(e) = &program.items[0] else {
            panic!("expected an enum declaration");
        };
        assert!(e.ordered);
        let values: Vec<&str> = e.variants.iter().map(|v| v.value.as_str()).collect();
        assert_eq!(values, ["low", "medium", "high"]);
    }

    #[test]
    fn ordered_is_contextual_only_after_the_enum_name() {
        // Elsewhere `ordered` is an ordinary identifier.
        let src = r#"
            enum Status { "ordered" "shipped" }
            store S { unit { U } attr { ordered: Status } }
        "#;
        let program = parse_str(src).unwrap();
        let Item::Enum(e) = &program.items[0] else {
            panic!("expected an enum declaration");
        };
        assert!(!e.ordered);
        // A stray word where `ordered` or `{` is expected is a parse error.
        assert!(parse_str(r#"enum Severity sorted { "low" }"#).is_err());
    }

    #[test]
    fn parses_optional_type_marker() {
        let src = r#"
            store S {
              unit { U }
              attr { last_service: date? }
              attr { vibration: number }
            }
        "#;
        let program = parse_str(src).unwrap();
        let Item::Store(s) = &program.items[0] else {
            panic!("expected a store");
        };
        // `date?` is optional and its span covers the `?`.
        let opt = &s.attrs[0].field.ty;
        assert_eq!(opt.named().unwrap().name, "date");
        assert!(opt.is_optional());
        assert_eq!(opt.span().slice(src), "date?");
        // A bare type stays total.
        assert!(!s.attrs[1].field.ty.is_optional());
    }

    #[test]
    fn parses_attr_star_block() {
        // `attr*` is the `attr` identifier followed by the `*` operator
        // (ADR 0022): every attribute in the block is marked bag-valued.
        let src = r#"
            store readings {
              unit { Machine }
              attr* {
                kelvin: real
                rpm:    int
              }
            }
            shape SensorLog {
              attr* { kelvin: real }
            }
        "#;
        let program = parse_str(src).unwrap();

        let Item::Store(s) = &program.items[0] else {
            panic!("expected a store");
        };
        assert_eq!(s.attrs.len(), 2);
        assert!(s.attrs.iter().all(|a| a.many.is_some()));
        assert_eq!(s.attrs[0].field.name.as_literal(), Some("kelvin"));
        // The recorded `*` span points at the marker itself.
        assert_eq!(s.attrs[0].many.unwrap().slice(src), "*");

        let Item::Shape(sh) = &program.items[1] else {
            panic!("expected a shape");
        };
        assert!(sh.attrs[0].many.is_some());
    }

    #[test]
    fn attr_and_attr_star_blocks_carry_their_own_markers() {
        // Mixing blocks parses (the resolver rejects it, ADR 0022's deferred
        // refinement); each attribute keeps the marker of its own block.
        let src = "store s { unit { U } attr { a: int } attr* { b: int } }";
        let program = parse_str(src).unwrap();
        let Item::Store(s) = &program.items[0] else {
            panic!("expected a store");
        };
        assert!(s.attrs[0].many.is_none());
        assert!(s.attrs[1].many.is_some());
    }

    #[test]
    fn parses_domain_block() {
        let src = r#"
            store StudentGrades {
              unit { Enrollment }
              domain {
                student: Students
                course:  Courses
              }
              attr { class_id: text }
            }
        "#;
        let program = parse_str(src).unwrap();
        let Item::Store(s) = &program.items[0] else {
            panic!("expected a store");
        };
        assert_eq!(s.domain.len(), 2);
        assert_eq!(s.domain[0].field.name, "student");
        assert_eq!(s.domain[0].store.name, "Students");
    }

    #[test]
    fn parses_shape_and_conformance() {
        let src = r#"
            shape PersonRecord {
              unit { Person }
              attr { admission: date }
            }

            store Students : PersonRecord {
              unit { Person }
              attr { admission: date }
            }
        "#;
        let program = parse_str(src).unwrap();

        let Item::Shape(shape) = &program.items[0] else {
            panic!("expected a shape");
        };
        assert_eq!(shape.name.name, "PersonRecord");
        assert_eq!(shape.unit.as_ref().unwrap().name, "Person");
        assert_eq!(shape.attrs[0].field.name.as_literal(), Some("admission"));

        let Item::Store(store) = &program.items[1] else {
            panic!("expected a store");
        };
        let claimed: Vec<&str> = store
            .conforms
            .iter()
            .map(|s| s.name.name.as_str())
            .collect();
        assert_eq!(claimed, ["PersonRecord"]);
    }

    #[test]
    fn parses_multiple_conformance_entries() {
        let src = "store S : A, B, C { unit { U } }";
        let program = parse_str(src).unwrap();
        let Item::Store(store) = &program.items[0] else {
            panic!("expected a store");
        };
        let claimed: Vec<&str> = store
            .conforms
            .iter()
            .map(|s| s.name.name.as_str())
            .collect();
        assert_eq!(claimed, ["A", "B", "C"]);
    }

    // --- `registry` declarations (`13-registries.md`, ADR 0033) -----------

    #[test]
    fn parses_registry_declaration() {
        let program = parse_str("registry readings { unit { Reading } }").unwrap();
        let Item::Registry(registry) = &program.items[0] else {
            panic!("expected a registry");
        };
        assert_eq!(registry.kind, StoreKind::Registry);
        assert_eq!(registry.name.name, "readings");
        assert_eq!(registry.unit.name, "Reading");
        // The same production under `store` carries the store kind.
        let program = parse_str("store machines { unit { Machine } }").unwrap();
        let Item::Store(store) = &program.items[0] else {
            panic!("expected a store");
        };
        assert_eq!(store.kind, StoreKind::Store);
    }

    #[test]
    fn registry_body_is_a_stores_verbatim() {
        // Conformance, `attr*`, and `domain` all parse in a registry exactly
        // as they do in a store: the two share one production.
        let src = r#"
            registry events : Logged {
              unit { Event }
              domain { machine: machines }
              attr* { kind: EventKind }
            }
        "#;
        let program = parse_str(src).unwrap();
        let Item::Registry(registry) = &program.items[0] else {
            panic!("expected a registry");
        };
        assert_eq!(registry.conforms.len(), 1);
        assert_eq!(registry.domain.len(), 1);
        assert_eq!(registry.attrs.len(), 1);
        assert!(registry.attrs[0].many.is_some());
    }

    #[test]
    fn parses_unit_parameter_shape() {
        let program = parse_str("shape Tabular[U: Unit] { unit { U } }").unwrap();
        let Item::Shape(shape) = &program.items[0] else {
            panic!("expected a shape");
        };
        assert_eq!(shape.params.len(), 1);
        assert_eq!(shape.params[0].name.name, "U");
        assert_eq!(shape.params[0].kind.name, "Unit");
        assert_eq!(shape.unit.as_ref().unwrap().name, "U");
    }

    #[test]
    fn parses_unit_agnostic_shape() {
        let program = parse_str("shape Named { attr { name: text } }").unwrap();
        let Item::Shape(shape) = &program.items[0] else {
            panic!("expected a shape");
        };
        assert!(shape.params.is_empty());
        assert!(shape.unit.is_none());
        assert_eq!(shape.attrs[0].field.name.as_literal(), Some("name"));
    }

    #[test]
    fn parses_parametric_conformance() {
        let program = parse_str("store S : Tabular[Person] { unit { Person } }").unwrap();
        let Item::Store(store) = &program.items[0] else {
            panic!("expected a store");
        };
        assert_eq!(store.conforms[0].name.name, "Tabular");
        let ShapeArg::Unit(arg) = &store.conforms[0].args[0] else {
            panic!("expected a unit argument");
        };
        assert_eq!(arg.name, "Person");
    }

    #[test]
    fn parses_string_argument_and_template() {
        let src = r#"
            shape Ageable[date_field: text] {
              attr { `{date_field}`: date }
            }
            store Persons : Ageable["birthdate"] {
              unit { Person }
              attr { birthdate: date }
            }
        "#;
        let program = parse_str(src).unwrap();

        let Item::Shape(shape) = &program.items[0] else {
            panic!("expected a shape");
        };
        assert_eq!(shape.params[0].kind.name, "text");
        // The attribute name is a single interpolated parameter.
        assert_eq!(shape.attrs[0].field.name.segments.len(), 1);
        let NameSeg::Param(p) = &shape.attrs[0].field.name.segments[0] else {
            panic!("expected an interpolated segment");
        };
        assert_eq!(p.name, "date_field");

        let Item::Store(store) = &program.items[1] else {
            panic!("expected a store");
        };
        let ShapeArg::Str(arg) = &store.conforms[0].args[0] else {
            panic!("expected a string argument");
        };
        assert_eq!(arg.value, "birthdate");
    }

    #[test]
    fn parses_mixed_template_segments() {
        let program = parse_str("shape S[col: text] { attr { `{col}_z`: number } }").unwrap();
        let Item::Shape(shape) = &program.items[0] else {
            panic!("expected a shape");
        };
        let segs = &shape.attrs[0].field.name.segments;
        assert_eq!(segs.len(), 2);
        assert!(matches!(&segs[0], NameSeg::Param(p) if p.name == "col"));
        assert!(matches!(&segs[1], NameSeg::Lit(s) if s == "_z"));
    }

    #[test]
    fn empty_program_is_ok() {
        assert_eq!(parse_str("").unwrap().items.len(), 0);
    }

    /// Declaration-level parse errors: each case names the source and a
    /// substring the diagnostic must carry.
    #[test]
    fn malformed_declarations_are_pointed() {
        for (case, src, needle) in [
            (
                "empty interpolation",
                "shape S { attr { `{}`: number } }",
                "empty `{}`",
            ),
            (
                "empty parameter list",
                "shape Bad[] { unit { U } }",
                "empty parameter list",
            ),
            (
                "shape with a domain block",
                "shape Sh { unit { U } domain { x: Y } }",
                "`domain`",
            ),
            (
                "shape with a lateness block",
                "shape S { attr { x: int } lateness { x: 1 } }",
                "belongs to the intake",
            ),
            (
                "store without a unit clause",
                "store S { attr { a: text } }",
                "unit",
            ),
            (
                "second unit clause",
                "store S { unit { U } unit { V } }",
                "only once",
            ),
            (
                "fields in the unit clause",
                "store S { unit { id: int } attr { a: text } }",
                "`unit { Name }`",
            ),
            ("missing colon", "unit U { id text }", "`:`"),
            ("missing closing brace", "unit U { id: text", "`}`"),
            (
                "unknown store block",
                "store S { unit { U } bogus { } }",
                "expected `attr`",
            ),
            ("empty enum", "enum Status { }", "enum variant"),
            (
                "comma between enum variants",
                r#"enum Status { "active", "inactive" }"#,
                "enum variant",
            ),
            ("junk at top level", "wat X { }", "`unit`, `store`"),
            (
                "unbraced top-level let",
                "let km = 1000.0 * meter",
                "brace-closed",
            ),
            (
                "reserved word as a let name",
                "let let { 1 }",
                "reserved word",
            ),
            (
                "reserved word as a local name",
                "view v { let missing = 1; missing }",
                "reserved word",
            ),
            // With `let`/`assert` reserved in expressions, a forgotten `;`
            // stops at the next statement keyword.
            (
                "missing `;` before let",
                "view v { let t = a let u = b; u }",
                "expected `;`",
            ),
            (
                "missing `;` before assert",
                "view v { let t = a assert b; t }",
                "expected `;`",
            ),
            (
                "bare parenthesized dimension",
                "unit U { x: (length / time) }",
                "backing",
            ),
            (
                "non-integer type-level exponent",
                "unit U { x: (length / time^2.0)[real] }",
                "integer exponent",
            ),
            // ADR 0079 decision 1: a value-position `invalid` takes a
            // string-literal reason.
            (
                "bare invalid",
                "view v { if a then b else invalid }",
                "needs a reason",
            ),
            (
                "invalid with a computed reason",
                "view v { if a then b else invalid msg }",
                "needs a reason",
            ),
        ] {
            let err = parse_str(src)
                .err()
                .unwrap_or_else(|| panic!("{case}: should not parse"));
            assert!(
                err.message.contains(needle),
                "{case}: expected `{needle}` in: {}",
                err.message
            );
        }
    }

    /// A forgotten `;` is reported on the statement that lacks it, not on
    /// the next statement's keyword.
    #[test]
    fn a_missing_semicolon_points_at_the_statement_before() {
        for (src, last) in [
            ("view v {\n  let t = a.b\n  let u = t; u }", "b"),
            (
                "view v {\n  s |> map_bags |_, b| {\n    let n = #b\n    assert n > 0; (.n = n) }\n}",
                "b",
            ),
            ("view v {\n  let t = f (x)\n  assert t; t }", ")"),
        ] {
            let err = parse_str(src).expect_err("should not parse");
            assert!(err.message.contains("expected `;`"), "{src}");
            assert_eq!(&src[err.span.start..err.span.end], last, "{src}");
            assert!(src[err.span.end..].starts_with('\n'), "{src}");
        }
    }

    /// A block that ends in a `let` whose value runs on across a line break
    /// into an argument records the token before the break, for the checker
    /// that rejects the block; a line that starts with an operator continues
    /// the expression and records nothing.
    #[test]
    fn a_let_that_runs_on_into_the_next_line_is_recorded() {
        for (src, last) in [
            ("{\n  let n = #b\n  (.n = n) }", Some("b")),
            ("{\n  let t = s |> union\n  t |> union }", Some("union")),
            ("{\n  let n = { let m = #b; m }\n  (.n = n) }", Some("}")),
            ("{\n  let t = s\n    |> union }", None),
            ("{ let n = #b (.n = n) }", None),
            ("{\n  let n = #b;\n  (.n = n) }", None),
        ] {
            let ExprKind::Block(block) = expr(src).kind else {
                panic!("a block: {src}");
            };
            assert_eq!(block.run_on.map(|s| s.slice(src)), last, "{src}");
        }
    }

    /// `lateness { column: expression }` is a third store block (ADR 0037
    /// decision 4): contextual word, entries like `domain`'s but with an
    /// expression bound, merged across repeated blocks in source order.
    #[test]
    fn lateness_block_parses_on_stores_and_registries() {
        let p = parse_str(
            "registry readings {
               unit { Reading }
               attr { temperature: real }
               lateness { taken_at: 10 * si.minute }
             }",
        )
        .expect("parses");
        let Item::Registry(s) = &p.items[0] else {
            panic!("expected a registry");
        };
        assert_eq!(s.lateness.len(), 1);
        assert_eq!(s.lateness[0].column.name, "taken_at");
        assert!(matches!(s.lateness[0].bound.kind, ExprKind::Binary(..)));
        // The word is contextual, not reserved: it still names things.
        let p = parse_str("store lateness { unit { U } attr { lateness: int } }").expect("parses");
        let Item::Store(s) = &p.items[0] else {
            panic!("expected a store");
        };
        assert_eq!(s.name.name, "lateness");
    }

    // --- top-level `let` and `import` (`12-modules-and-imports.md`) ---------

    #[test]
    fn parses_import_and_top_level_let() {
        let src = "import si\nlet km { 1000.0 * meter }\nlet g: real { 9.8 }";
        let program = parse_str(src).unwrap();
        let Item::Import(import) = &program.items[0] else {
            panic!("expected an import");
        };
        assert_eq!(import.name.name, "si");
        let Item::Let(km) = &program.items[1] else {
            panic!("expected a let");
        };
        assert_eq!(km.name.name, "km");
        assert!(matches!(km.kind, LetKind::Value { ty: None, .. }));
        assert_eq!(km.span.slice(src), "let km { 1000.0 * meter }");
        let Item::Let(g) = &program.items[2] else {
            panic!("expected a let");
        };
        let LetKind::Value { ty: Some(ty), .. } = &g.kind else {
            panic!("expected an ascribed value let");
        };
        assert_eq!(ty.named().unwrap().name, "real");
    }

    #[test]
    fn export_selects_a_binding_or_a_re_export() {
        let src = "export let km { 1000.0 * meter }\nexport second";
        let program = parse_str(src).unwrap();
        let Item::Export(km) = &program.items[0] else {
            panic!("expected an export");
        };
        assert!(matches!(&km.exported, Exported::Let(l) if l.name.name == "km"));
        let Item::Export(second) = &program.items[1] else {
            panic!("expected an export");
        };
        assert!(matches!(&second.exported, Exported::Name(n) if n.name == "second"));
        assert_eq!(second.span.slice(src), "export second");
    }

    #[test]
    fn top_level_let_body_is_a_statement_block() {
        // The value body is the ordinary statement block (ADR 0027,
        // Decision 1 as revised): local `let`s and a trailing result.
        let src = "let overheat { let base = 300.0; base + 50.0 }";
        let program = parse_str(src).unwrap();
        let Item::Let(decl) = &program.items[0] else {
            panic!("expected a let");
        };
        let LetKind::Value { value, .. } = &decl.kind else {
            panic!("expected a value let");
        };
        assert_eq!(value.stmts.len(), 2);
        assert!(matches!(value.stmts[0], Stmt::Let { .. }));
        assert!(matches!(value.stmts[1], Stmt::Expr(_)));
    }

    #[test]
    fn let_destructures_a_pair() {
        // ADR 0047: `(` after `let` opens a two-name pattern.
        let src = "view v { let (train, _) = t |> split |k| k.id == 1; train }";
        let program = parse_str(src).unwrap();
        let Item::View(view) = &program.items[0] else {
            panic!("expected a view");
        };
        let Stmt::LetPair {
            left, right, span, ..
        } = &view.body.stmts[0]
        else {
            panic!("expected a pair let");
        };
        assert_eq!(left.name, "train");
        assert_eq!(right.name, "_");
        assert_eq!(span.slice(src), "(train, _)");
    }

    #[test]
    fn let_pair_pattern_has_exactly_two_names() {
        for src in [
            "view v { let (a) = t; a }",
            "view v { let (a, b, c) = t; a }",
            "view v { let (a, b): T = t; a }",
        ] {
            assert!(parse_str(src).is_err(), "should not parse: {src}");
        }
    }

    #[test]
    fn parses_dimension_alias_let() {
        // `let speed[T] { (length / time)[T] }`: the `[` after the name
        // selects the type-level alias form (ADR 0026, Decision 8), with a
        // braced body like every other item.
        let src = "let speed[T] { (length / time)[T] }\nlet accel[T] { speed[T] / time[T] }";
        let program = parse_str(src).unwrap();
        let Item::Let(speed) = &program.items[0] else {
            panic!("expected a let");
        };
        let LetKind::DimAlias { params, body } = &speed.kind else {
            panic!("expected a dimension alias");
        };
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "T");
        let TypeKind::Apply { base, backing } = &body.kind else {
            panic!("expected an application body");
        };
        assert!(matches!(base.kind, TypeKind::Div(..)));
        assert_eq!(backing.name, "T");
        // The second alias divides two applied types.
        let Item::Let(accel) = &program.items[1] else {
            panic!("expected a let");
        };
        let LetKind::DimAlias { body, .. } = &accel.kind else {
            panic!("expected a dimension alias");
        };
        let TypeKind::Div(lhs, rhs) = &body.kind else {
            panic!("expected a quotient body");
        };
        assert!(matches!(lhs.kind, TypeKind::Apply { .. }));
        assert!(matches!(rhs.kind, TypeKind::Apply { .. }));
    }

    // --- dimensioned types (`11-physical-units.md`) --------------------------

    #[test]
    fn parses_dimensioned_column_types() {
        let src = r#"
            store readings {
              unit { Machine }
              attr* {
                temperature: temperature[real]
                vibration:   (length / time^2)[real]
                speed:       speed[real]?
              }
            }
        "#;
        let program = parse_str(src).unwrap();
        let Item::Store(s) = &program.items[0] else {
            panic!("expected a store");
        };
        let temp = &s.attrs[0].field.ty;
        let TypeKind::Apply { base, backing } = &temp.kind else {
            panic!("expected an applied type");
        };
        assert_eq!(base.named().unwrap().name, "temperature");
        assert_eq!(backing.name, "real");
        // The grouped dimension expression keeps its precedence shape:
        // `length / (time^2)`.
        let vib = &s.attrs[1].field.ty;
        let TypeKind::Apply { base, .. } = &vib.kind else {
            panic!("expected an applied type");
        };
        let TypeKind::Div(num, den) = &base.kind else {
            panic!("expected a quotient");
        };
        assert_eq!(num.named().unwrap().name, "length");
        let TypeKind::Pow(t, 2) = &den.kind else {
            panic!("expected time^2");
        };
        assert_eq!(t.named().unwrap().name, "time");
        // A trailing `?` rides on the whole applied type.
        let sp = &s.attrs[2].field.ty;
        assert!(sp.is_optional());
        assert_eq!(sp.span().slice(src), "speed[real]?");
    }

    #[test]
    fn parses_negative_type_level_exponents() {
        // The lexer has no signed ints, so `^-1` is `Caret Minus Int`.
        let src = "let hz[T] { time^-1[T] }";
        // A `^-1` binds to the factor, so the bracket applies to the whole
        // `time^-1` only when grouped; ungrouped, `[T]` after the exponent is
        // a parse error (the factor is complete).  Write it grouped.
        let err = parse_str(src).unwrap_err();
        assert!(err.message.contains("expected"));
        let src = "let hz[T] { (time^-1)[T] }";
        let program = parse_str(src).unwrap();
        let Item::Let(decl) = &program.items[0] else {
            panic!("expected a let");
        };
        let LetKind::DimAlias { body, .. } = &decl.kind else {
            panic!("expected an alias");
        };
        let TypeKind::Apply { base, .. } = &body.kind else {
            panic!("expected an application");
        };
        assert!(matches!(base.kind, TypeKind::Pow(_, -1)));
    }

    /// The highlighter colors every recorded keyword span, so each
    /// contextual keyword must be recorded, in source order.
    #[test]
    fn keyword_spans_cover_every_contextual_keyword() {
        for (src, want) in [
            (
                r#"enum E { "a" } shape Sh { attr { t: text } } unit U { x: text } store S { unit { U } attr { a: text } attr { b: number } }"#,
                &[
                    "enum", "shape", "attr", "unit", "store", "unit", "attr", "attr",
                ][..],
            ),
            ("registry r { unit { U } }", &["registry", "unit"]),
            (r#"enum Severity ordered { "low" }"#, &["enum", "ordered"]),
            ("import si\nlet km { 1000.0 * meter }", &["import", "let"]),
            (
                "export let n { 1 }\nexport second",
                &["export", "let", "export"],
            ),
        ] {
            let tokens = tokenize(src).expect("should lex");
            let parsed = parse_with_meta(&tokens).expect("should parse");
            let words: Vec<&str> = parsed.keyword_spans.iter().map(|s| s.slice(src)).collect();
            assert_eq!(words, want, "{src}");
        }
    }

    #[test]
    fn keyword_spans_cover_predicate_and_statement_keywords() {
        // The expression operators (`or`, `and`, `not`, `is`, `known`,
        // `missing`) and the statement keywords (`let`, `assert`) are recorded
        // like the declaration keywords, so a highlighter colors them.
        let src = "view v { let t = (a and b) or not c; assert t is invalid; assert c is missing }";
        let tokens = tokenize(src).expect("should lex");
        let parsed = parse_with_meta(&tokens).expect("should parse");
        let words: Vec<&str> = parsed.keyword_spans.iter().map(|s| s.slice(src)).collect();
        for kw in [
            "let", "and", "or", "not", "assert", "is", "invalid", "missing",
        ] {
            assert!(
                words.contains(&kw),
                "missing keyword span for `{kw}`: {words:?}"
            );
        }
    }

    #[test]
    fn op_spans_capture_pipeline_operation_heads() {
        // Each `|>` right-hand side is a curried application; its leftmost
        // identifier is the operation, recorded for highlighting.
        let src = "view v { readings |> promote machine |> map_bags |k, b| (.m = #b.x) }";
        let tokens = tokenize(src).expect("should lex");
        let parsed = parse_with_meta(&tokens).expect("should parse");
        let ops: Vec<&str> = parsed.op_spans.iter().map(|s| s.slice(src)).collect();
        assert_eq!(ops, ["promote", "map_bags"]);
    }

    // --- expression sublanguage ---------------------------------------------

    use crate::expr::{BinOp, Expr, ExprKind, Presence, Stmt, UnOp};

    fn expr(src: &str) -> Expr {
        let tokens = tokenize(src).expect("should lex");
        parse_expr(&tokens).unwrap_or_else(|e| panic!("should parse `{src}`: {}", e.message))
    }

    fn expr_err(src: &str) -> ParseError {
        let tokens = tokenize(src).expect("should lex");
        parse_expr(&tokens).expect_err("should not parse")
    }

    /// A compact s-expression rendering so precedence and associativity are
    /// asserted by shape rather than by deep pattern matches.
    fn sexpr(e: &Expr) -> String {
        match &e.kind {
            ExprKind::Int(n) => n.to_string(),
            ExprKind::Float(f) => f.to_string(),
            ExprKind::Str(s) => format!("{s:?}"),
            ExprKind::Bool(b) => b.to_string(),
            ExprKind::Marker(Marker::Missing, _) => "missing".to_string(),
            ExprKind::Marker(Marker::Invalid, reason) => {
                format!("(invalid {:?})", reason.as_deref().unwrap_or_default())
            }
            ExprKind::Name(s) => s.clone(),
            ExprKind::Combiner(s) => format!("`{s}`"),
            ExprKind::TypeApp { head, args } => {
                let args: Vec<String> = args
                    .iter()
                    .map(|a| {
                        let t = &a.ty;
                        let ty = match &t.kind {
                            crate::ast::TypeKind::Named(n) => {
                                let optional = if t.is_optional() { "?" } else { "" };
                                let failing = if t.is_failing() { "!" } else { "" };
                                format!("{}{optional}{failing}", n.name)
                            }
                            _ => "<type>".to_string(),
                        };
                        match &a.field {
                            Some(f) => format!(".{}:{ty}", f.name),
                            None => ty,
                        }
                    })
                    .collect();
                format!("{}[{}]", head.name, args.join(" "))
            }
            ExprKind::Member(b, f) => format!("(. {} {})", sexpr(b), f.name),
            ExprKind::App(f, x) => format!("(app {} {})", sexpr(f), sexpr(x)),
            ExprKind::Unary(op, x) => {
                let op = match op {
                    UnOp::Not => "not",
                    UnOp::Neg => "neg",
                    UnOp::Card => "#",
                };
                format!("({op} {})", sexpr(x))
            }
            ExprKind::Binary(op, a, b) => {
                let op = match op {
                    BinOp::Pipe => "|>",
                    BinOp::Or => "or",
                    BinOp::And => "and",
                    BinOp::Eq => "==",
                    BinOp::Ne => "!=",
                    BinOp::Lt => "<",
                    BinOp::Le => "<=",
                    BinOp::Gt => ">",
                    BinOp::Ge => ">=",
                    BinOp::In => "in",
                    BinOp::Coalesce => "??",
                    BinOp::Recover => "!!",
                    BinOp::Min => "<<",
                    BinOp::Max => ">>",
                    BinOp::KeepLeft => "<:",
                    BinOp::KeepRight => ":>",
                    BinOp::Add => "+",
                    BinOp::Sub => "-",
                    BinOp::Mul => "*",
                    BinOp::Div => "/",
                    BinOp::Pow => "^",
                };
                format!("({op} {} {})", sexpr(a), sexpr(b))
            }
            ExprKind::Presence(x, p) => {
                let p = match p {
                    Presence::Missing => "missing",
                    Presence::Invalid => "invalid",
                };
                format!("(is-{p} {})", sexpr(x))
            }
            ExprKind::Lambda { params, body, .. } => {
                let ps: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
                format!("(lam [{}] {})", ps.join(" "), sexpr(body))
            }
            ExprKind::Tuple(es) => {
                let es: Vec<String> = es.iter().map(sexpr).collect();
                format!("(tuple {})", es.join(" "))
            }
            ExprKind::Record(fs) => {
                let fs: Vec<String> = fs
                    .iter()
                    .map(|f| match f {
                        RecordItem::Field(f) => format!("{}={}", f.name.name, sexpr(&f.value)),
                        RecordItem::Spread { value, .. } => format!("...{}", sexpr(value)),
                    })
                    .collect();
                format!("(record {})", fs.join(" "))
            }
            ExprKind::Block(b) => {
                let ss: Vec<String> = b
                    .stmts
                    .iter()
                    .map(|s| match s {
                        Stmt::Let { name, value, .. } => {
                            format!("let {}={}", name.name, sexpr(value))
                        }
                        Stmt::LetPair {
                            left, right, value, ..
                        } => {
                            format!("let ({},{})={}", left.name, right.name, sexpr(value))
                        }
                        Stmt::Assert(e) => format!("assert {}", sexpr(e)),
                        Stmt::Expr(e) => sexpr(e),
                    })
                    .collect();
                format!("(block {})", ss.join("; "))
            }
            ExprKind::If { cond, then, els } => {
                format!("(if {} {} {})", sexpr(cond), sexpr(then), sexpr(els))
            }
        }
    }

    #[test]
    fn atoms_and_names() {
        assert_eq!(sexpr(&expr("42")), "42");
        assert_eq!(sexpr(&expr("3.14")), "3.14");
        assert_eq!(sexpr(&expr(r#""text""#)), "\"text\"");
        assert_eq!(sexpr(&expr("true")), "true");
        assert_eq!(sexpr(&expr("false")), "false");
        assert_eq!(sexpr(&expr("machine")), "machine");
    }

    #[test]
    fn arithmetic_precedence_and_associativity() {
        // `*` binds tighter than `+`; both are left-associative.
        assert_eq!(sexpr(&expr("1 + 2 * 3")), "(+ 1 (* 2 3))");
        assert_eq!(sexpr(&expr("1 - 2 - 3")), "(- (- 1 2) 3)");
        assert_eq!(sexpr(&expr("a / b / c")), "(/ (/ a b) c)");
    }

    #[test]
    fn glue_operators_bind_looser_than_arithmetic() {
        // ADR 0040, Decision 3: a glue operand is arithmetic-or-tighter, so
        // a computed bound or default needs no parens on either side.
        assert_eq!(sexpr(&expr("a + b << c")), "(<< (+ a b) c)");
        assert_eq!(sexpr(&expr("a << b + c")), "(<< a (+ b c))");
        assert_eq!(sexpr(&expr("a ?? b + c")), "(?? a (+ b c))");
        assert_eq!(sexpr(&expr("a + b ?? c")), "(?? (+ a b) c)");
    }

    #[test]
    fn glue_self_chains_keep_their_associativity() {
        // ADR 0040, Decision 3: a chain is one operator.  `??` discharges
        // right (its first present value wins, ADR 0039); a tack folds left
        // (ADR 0031).
        assert_eq!(sexpr(&expr("a ?? b ?? c")), "(?? a (?? b c))");
        assert_eq!(sexpr(&expr("a << b << c")), "(<< (<< a b) c)");
        assert_eq!(sexpr(&expr("a :> b :> c")), "(:> (:> a b) c)");
    }

    #[test]
    fn mixed_glue_operators_need_parens() {
        // ADR 0040, Decision 3: the glue operators have no rank against
        // each other, so any mixed meeting is an error naming both.
        for src in ["a << b >> c", "a ?? b << c", "a <: b :> c"] {
            let err = expr_err(src);
            assert!(err.message.contains("mixing"), "{src}: {}", err.message);
            assert!(!err.message.contains("ADR"), "{src}: {}", err.message);
        }
        let err = expr_err("a << b >> c");
        assert!(err.message.contains("`<<`"), "{}", err.message);
        assert!(err.message.contains("`>>`"), "{}", err.message);
        // Parenthesized, the clamp idiom parses.
        assert_eq!(sexpr(&expr("(a << b) >> c")), "(>> (<< a b) c)");
    }

    #[test]
    fn glue_meeting_a_comparison_needs_parens() {
        // ADR 0040, Decision 3: no rank against the comparisons or `is`,
        // on either side.
        for src in [
            "a ?? b < c",
            "a < b ?? c",
            "a << b < c",
            "a ?? b is missing",
        ] {
            let err = expr_err(src);
            assert!(err.message.contains("mixing"), "{src}: {}", err.message);
        }
        let err = expr_err("a ?? b < c");
        assert!(err.message.contains("`??`"), "{}", err.message);
        assert!(err.message.contains("`<`"), "{}", err.message);
        // Parenthesized, both readings are available.
        assert_eq!(sexpr(&expr("(a ?? b) < c")), "(< (?? a b) c)");
        assert_eq!(sexpr(&expr("(a < b) ?? false")), "(?? (< a b) false)");
        assert_eq!(sexpr(&expr("(a ?? b) is missing")), "(is-missing (?? a b))");
    }

    #[test]
    fn glue_meeting_a_logic_word_needs_parens() {
        // ADR 0040, Decisions 2 and 3: a logic word takes no
        // unparenthesized glue operand, on either side, and the flag rides
        // through a `not` prefix.
        for src in ["a ?? b and c", "a and b ?? c", "not a ?? b and c"] {
            let err = expr_err(src);
            assert!(err.message.contains("mixing"), "{src}: {}", err.message);
        }
        let err = expr_err("a ?? b and c");
        assert!(err.message.contains("`??`"), "{}", err.message);
        assert!(err.message.contains("`and`"), "{}", err.message);
        assert_eq!(sexpr(&expr("(a ?? b) and c")), "(and (?? a b) c)");
        // The pipe is structural and accepts a glue result bare.
        assert_eq!(sexpr(&expr("a ?? b |> f")), "(|> (?? a b) f)");
    }

    #[test]
    fn cardinality_binds_looser_than_member_access() {
        // ADR 0031, Decision 9: `#b.x` is `#(b.x)`, and `#b > 3` reads as
        // expected because `#` is tighter than the comparisons.
        assert_eq!(sexpr(&expr("#b.x")), "(# (. b x))");
        assert_eq!(sexpr(&expr("#b > 3")), "(> (# b) 3)");
        assert_eq!(sexpr(&expr("#b + 1")), "(+ (# b) 1)");
        // Inside an application spine, so `#b` is usable as an argument.
        assert_eq!(sexpr(&expr("f #b")), "(app f (# b))");
        // Nested, and over a parenthesized operand.
        assert_eq!(sexpr(&expr("#(a)")), "(# a)");
    }

    #[test]
    fn a_backticked_combiner_parses_in_expression_position() {
        // The `fold` call shape of ADR 0031: a combiner, a mapper lambda, and
        // the trailing bag, all one application spine.
        assert_eq!(
            sexpr(&expr("fold `+` (|v| v) b")),
            "(app (app (app fold `+`) (lam [v] v)) b)"
        );
        // The reserved words `or` and `and` are fine inside backticks.
        assert_eq!(
            sexpr(&expr("fold `or` p b")),
            "(app (app (app fold `or`) p) b)"
        );
    }

    #[test]
    fn power_is_right_associative_and_below_unary_minus() {
        // `^` binds tighter than unary minus: `-2^2` is `-(2^2)`.
        assert_eq!(sexpr(&expr("-2^2")), "(neg (^ 2 2))");
        // `^` is right-associative; its right operand may be a unary `-`.
        assert_eq!(sexpr(&expr("2^3^2")), "(^ 2 (^ 3 2))");
        assert_eq!(sexpr(&expr("2^-3")), "(^ 2 (neg 3))");
    }

    #[test]
    fn application_binds_tighter_than_operators() {
        // `f x + g y` is `(f x) + (g y)`.
        assert_eq!(sexpr(&expr("f x + g y")), "(+ (app f x) (app g y))");
        // Application is left-associative: `f x y` is `(f x) y`.
        assert_eq!(sexpr(&expr("f x y")), "(app (app f x) y)");
    }

    #[test]
    fn a_bracketed_type_application_is_a_primary() {
        // ADR 0053, Decision 7: `ident [` is a generic type application,
        // applied to its operand by juxtaposition like any head.
        assert_eq!(sexpr(&expr("cast[real] x")), "(app cast[real] x)");
        assert_eq!(
            sexpr(&expr("cast[int, round] r.x + 1")),
            "(+ (app cast[int round] (. r x)) 1)"
        );
        assert_eq!(
            sexpr(&expr("cast[int?, exact] x")),
            "(app cast[int? exact] x)"
        );
        assert_eq!(sexpr(&expr("x |> cast[real]")), "(|> x cast[real])");
        assert_eq!(sexpr(&expr("cast[real] #b")), "(app cast[real] (# b))");
        // The parser never learns the word: any name takes brackets here,
        // and the checker decides which heads accept them.
        assert_eq!(sexpr(&expr("f[int] x")), "(app f[int] x)");
        // A dimensioned type argument reuses the type grammar.
        let ExprKind::App(head, _) = expr("cast[temperature[real]] x").kind else {
            panic!("an application");
        };
        assert!(matches!(head.kind, ExprKind::TypeApp { ref args, .. } if args.len() == 1));
        // ADR 0057 decision 3: a leading `.` makes an element a field
        // entry; which heads accept them is the checker's decision too.
        assert_eq!(
            sexpr(&expr("parse[.a: int!, .b: text!] \"{.a} {.b}\" s")),
            "(app (app parse[.a:int! .b:text!] \"{.a} {.b}\") s)"
        );
        assert_eq!(sexpr(&expr("f[int, .a: real] x")), "(app f[int .a:real] x)");
    }

    #[test]
    fn a_let_in_an_expression_needs_a_block() {
        // ADR 0072: the braces delimit the bindings.
        for (src, needle) in [
            ("|r| let c = r.x; c", "needs a block"),
            ("1 + let", "needs a block"),
        ] {
            assert!(expr_err(src).message.contains(needle), "{src}");
        }
        assert!(parse_expr(&tokenize("|r| { let c = r.x; c }").unwrap()).is_ok());
    }

    #[test]
    fn a_type_application_needs_a_closed_nonempty_bracket() {
        for (src, needle) in [
            ("cast[] x", "cannot be empty"),
            ("cast[real x", "`]`"),
            ("parse[.: int!] s", "a field name"),
            ("parse[.a int!] s", "`:`"),
            ("parse[.a:] s", "type"),
        ] {
            assert!(expr_err(src).message.contains(needle), "{src}");
        }
    }

    #[test]
    fn member_access_binds_tightest() {
        // `f a.b` is `f (a.b)`.
        assert_eq!(sexpr(&expr("f a.b")), "(app f (. a b))");
        assert_eq!(sexpr(&expr("a.b.c")), "(. (. a b) c)");
    }

    #[test]
    fn subtraction_versus_negated_argument() {
        // `f - x` is subtraction; a negated argument must be parenthesized.
        assert_eq!(sexpr(&expr("f - x")), "(- f x)");
        assert_eq!(sexpr(&expr("f (-x)")), "(app f (neg x))");
    }

    #[test]
    fn boolean_and_comparison_layering() {
        // `not` sits below the comparisons: `not a == b` is `not (a == b)`.
        assert_eq!(sexpr(&expr("not a == b")), "(not (== a b))");
        // A conjunction of comparisons needs no parens.
        assert_eq!(sexpr(&expr("a < b and c < d")), "(and (< a b) (< c d))");
        // ADR 0040, Decision 2: the logic level is homogeneous.  One word
        // chains; mixing the two words is an error naming both.
        assert_eq!(sexpr(&expr("a and b and c")), "(and (and a b) c)");
        assert_eq!(sexpr(&expr("a or b or c")), "(or (or a b) c)");
        for src in ["a or b and c", "a and b or c"] {
            let err = expr_err(src);
            assert!(err.message.contains("mixing"), "{src}: {}", err.message);
            assert!(!err.message.contains("ADR"), "{src}: {}", err.message);
        }
        let err = expr_err("a and b or c");
        assert!(err.message.contains("`and`"), "{}", err.message);
        assert!(err.message.contains("`or`"), "{}", err.message);
        assert_eq!(sexpr(&expr("(a and b) or c")), "(or (and a b) c)");
    }

    #[test]
    fn comparisons_do_not_chain() {
        let err = expr_err("a < b < c");
        assert!(err.message.contains("after expression"), "{}", err.message);
    }

    #[test]
    fn presence_tests() {
        assert_eq!(sexpr(&expr("r.rul is invalid")), "(is-invalid (. r rul))");
        assert_eq!(sexpr(&expr("x is missing")), "(is-missing x)");
        let err = expr_err("x is whatever");
        assert!(err.message.contains("`missing` or `invalid`"));
        // ADR 0056 removed the third test.
        assert!(expr_err("x is known").message.contains("was removed"));
    }

    // ADR 0056: the failure discharge, the two literals, and the marker.
    #[test]
    fn failure_discharge_and_literals() {
        // `!!` chains to the right, as `??` does.
        assert_eq!(sexpr(&expr("a !! b !! c")), "(!! a (!! b c))");
        assert_eq!(sexpr(&expr("a / b !! missing")), "(!! (/ a b) missing)");
        assert_eq!(sexpr(&expr("(x ?? 0.0) !! 1.0")), "(!! (?? x 0) 1)");
        assert_eq!(
            sexpr(&expr("if a then b else invalid \"why\"")),
            "(if a b (invalid \"why\"))"
        );
        // The two discharges have no rank against each other.
        for src in ["x ?? 0.0 !! 1.0", "x !! 1.0 ?? 0.0", "a !! b < c"] {
            assert!(expr_err(src).message.contains("needs parentheses"), "{src}");
        }
        // The markers on a type are written in one order.
        assert_eq!(
            sexpr(&expr("cast[int!, exact] x")),
            "(app cast[int! exact] x)"
        );
        assert!(expr_err("cast[int!?, exact] x").message.contains("`?!`"));
    }

    /// Parse `src` as one expression past its operator meetings.
    fn expr_recovering(src: &str) -> (Expr, Vec<ParseError>) {
        let tokens = tokenize(src).expect("should lex");
        let mut parser = Parser::new(&tokens);
        let e = parser
            .parse_expr_inner()
            .unwrap_or_else(|e| panic!("`{src}` should recover: {}", e.message));
        assert!(parser.at_eof(), "{src}");
        (e, parser.recovered)
    }

    /// An operator meeting is still an error, but the parse goes on past
    /// it, and each reading the message offers parses with no error.
    #[test]
    fn a_meeting_is_recovered_with_two_readings_that_parse() {
        for src in [
            "a and b or c",
            "a or b and c",
            "a and b and c or d",
            "a or b and c or d",
            "a and b or c and d",
            "(a) and b or (c)",
            "f (a and b or c) d",
            "x ?? 0.0 !! 1.0",
            "x !! 1.0 ?? 0.0",
            "a << b >> c",
            "a ?? b ?? c << d << e",
            "a ?? b !! c << d",
            "a !! b < c",
            "r.y !! 0.0 > 1.0",
            "a > x ?? y",
            "x ?? y > a ?? b",
            "x ?? y is missing",
            "a ?? b and c",
            "a and x ?? y",
            "not x ?? y and c",
            "a and b ?? c ?? d",
        ] {
            assert!(expr_err(src).message.contains("needs parentheses"), "{src}");
            let (_, errors) = expr_recovering(src);
            assert_eq!(errors.len(), 1, "{src}");
            let meeting = errors[0].meeting.as_ref().expect("a meeting");
            for reading in &meeting.readings {
                let fixed = format!(
                    "{}{}{}",
                    &src[..meeting.region.start],
                    reading.apply(src, meeting.region),
                    &src[meeting.region.end..]
                );
                let tokens = tokenize(&fixed).expect("should lex");
                if let Err(e) = parse_expr(&tokens) {
                    panic!("`{src}` offers `{fixed}`: {}", e.message);
                }
            }
        }
    }

    /// The strict entries refuse a program with a meeting; the recovering
    /// one returns it with every meeting, and stops at any other error.
    #[test]
    fn only_the_recovering_entry_parses_past_a_meeting() {
        let src = "view v { ps |> filter |_, r| a and b or c }\n\
                   view w { ps |> filter |_, r| a ?? b < c }";
        let err = parse_str(src).expect_err("strict");
        assert!(err.message.contains("needs parentheses"), "{}", err.message);
        let tokens = tokenize(src).expect("should lex");
        let recovered = parse_recovering(&tokens).expect("recovers");
        assert_eq!(recovered.errors.len(), 2);
        assert_eq!(recovered.parsed.program.items.len(), 2);
        let tokens = tokenize(&format!("{src}\nview x {{ ps |> }}")).expect("should lex");
        let errors = parse_recovering(&tokens).expect_err("a hard error");
        assert_eq!(errors.len(), 3);
        assert!(errors[1].meeting.is_some() && errors[2].meeting.is_none());
    }

    /// The grouping kept to go on checking: `and` tighter than `or`, glue
    /// tighter than comparisons and logic, two glue operators left to right.
    #[test]
    fn a_recovered_meeting_groups_one_way() {
        for (src, shape) in [
            ("a and b or c and d", "(or (and a b) (and c d))"),
            ("a or b and c", "(or a (and b c))"),
            ("a !! b < c", "(< (!! a b) c)"),
            ("a ?? b and c", "(and (?? a b) c)"),
            ("a ?? b !! c !! d", "(!! (?? a b) (!! c d))"),
            ("a << b >> c", "(>> (<< a b) c)"),
        ] {
            assert_eq!(sexpr(&expr_recovering(src).0), shape, "{src}");
        }
    }

    /// The message shows both readings in the author's own text.
    #[test]
    fn a_meeting_message_shows_both_readings() {
        for (src, needles) in [
            (
                "r.x > 1 and r.x < 5 or r.x == 0",
                &[
                    "`(r.x > 1 and r.x < 5) or r.x == 0`",
                    "`r.x > 1 and (r.x < 5 or r.x == 0)`",
                ][..],
            ),
            (
                "r.y !! 0.0 > 1.0",
                &["`(r.y !! 0.0) > 1.0`", "`r.y !! (0.0 > 1.0)`"],
            ),
            (
                "a  ??\n   b and c",
                &["`(a  ?? b) and c`", "`a  ?? (b and c)`"],
            ),
        ] {
            let (_, errors) = expr_recovering(src);
            let message = errors[0].message_in(src);
            for needle in needles {
                assert!(message.contains(needle), "{src}: {message}");
            }
        }
    }

    #[test]
    fn membership_uses_in() {
        assert_eq!(
            sexpr(&expr(r#""staff" in r.roles"#)),
            "(in \"staff\" (. r roles))"
        );
    }

    #[test]
    fn pipe_is_loosest_and_left_associative() {
        assert_eq!(sexpr(&expr("a |> b |> c")), "(|> (|> a b) c)");
        // The pipe is looser than application: `data |> filter p`.
        assert_eq!(sexpr(&expr("data |> filter p")), "(|> data (app filter p))");
    }

    #[test]
    fn lambda_body_extends_maximally_and_excludes_pipe() {
        // `flat_map |r| r.x` applies `flat_map` to the lambda; the body grabs `r.x`.
        assert_eq!(
            sexpr(&expr("flat_map |r| r.x")),
            "(app flat_map (lam [r] (. r x)))"
        );
        // A top-level `|>` ends the lambda body rather than entering it.
        assert_eq!(
            sexpr(&expr("data |> flat_map |r| r.x |> g")),
            "(|> (|> data (app flat_map (lam [r] (. r x)))) g)"
        );
    }

    #[test]
    fn multi_parameter_lambda_and_return_type() {
        assert_eq!(sexpr(&expr("|a, b| a + b")), "(lam [a b] (+ a b))");
        // A return ascription parses and does not swallow the body.
        let e = expr("|x| : number x + 1");
        assert_eq!(sexpr(&e), "(lam [x] (+ x 1))");
    }

    #[test]
    fn glued_closing_bar_and_gt_is_a_parse_error() {
        // `|x|>0` lexes the second bar glued to `>`; the lambda has no closing
        // bar, so it is rejected (write `|x| > 0` in a comparison instead).
        let err = expr_err("|x|>0");
        assert!(err.message.contains("close the lambda"), "{}", err.message);
    }

    #[test]
    fn grouping_tuples_and_empty_tuple() {
        // `(e)` is grouping and reduces to `e`.
        assert_eq!(sexpr(&expr("(1 + 2)")), "(+ 1 2)");
        // Grouping overrides precedence.
        assert_eq!(sexpr(&expr("(1 + 2) * 3")), "(* (+ 1 2) 3)");
        assert_eq!(sexpr(&expr("(a, b)")), "(tuple a b)");
        // `()` is the record with no fields, not an empty collection.
        assert_eq!(sexpr(&expr("()")), "(record )");
    }

    #[test]
    fn records_with_optional_ascription() {
        assert_eq!(sexpr(&expr("(.a = x, .b = y)")), "(record a=x b=y)");
        assert_eq!(sexpr(&expr("(.a : number = 1)")), "(record a=1)");
    }

    #[test]
    fn records_with_spreads() {
        // `...` opens a record body as `.` does, and an item may be either.
        assert_eq!(sexpr(&expr("(...r)")), "(record ...r)");
        assert_eq!(
            sexpr(&expr("(.c = r.k - 1, ...r)")),
            "(record c=(- (. r k) 1) ...r)"
        );
        assert_eq!(sexpr(&expr("(...k, ...r)")), "(record ...k ...r)");
        // A record never mixes with positional items.
        assert!(expr_err("(...r, x)").message.contains("`.`"));
    }

    #[test]
    fn record_field_role_marker_is_rejected() {
        // The `const`/`var` role marker ADR 0015 reserved is dropped by ADR
        // 0019; a record field is `.name [: Type] = value`.
        assert!(expr_err("(.b var = 1)").message.contains("`=`"));
        assert!(expr_err("(.c const = 1)").message.contains("`=`"));
    }

    #[test]
    fn blocks_with_let_and_assert() {
        assert_eq!(
            sexpr(&expr("{ let x = 1; assert x > 0; x }")),
            "(block let x=1; assert (> x 0); x)"
        );
        // A `{ }` in expression position is always a block, and applying a name
        // to it is ordinary juxtaposition: `assume { complete }`.
        assert_eq!(
            sexpr(&expr("assume { complete }")),
            "(app assume (block complete))"
        );
        // Trailing `;` is allowed.
        assert_eq!(sexpr(&expr("{ let x = 1; }")), "(block let x=1)");
    }

    #[test]
    fn reserved_words_cannot_name_values() {
        assert!(expr_err("and").message.contains("reserved operator"));
    }

    #[test]
    fn worked_examples_from_the_spec() {
        // The authorization predicate from `06-expressions.md`.
        assert_eq!(
            sexpr(&expr(
                r#"principal.kind == "device" and "temperature-sensor" in principal.roles"#
            )),
            "(and (== (. principal kind) \"device\") (in \"temperature-sensor\" (. principal roles)))"
        );
        // A derived value over a single row.
        assert_eq!(
            sexpr(&expr("|r| r.mass / r.height ^ 2")),
            "(lam [r] (/ (. r mass) (^ (. r height) 2)))"
        );
        // A bag reduced before comparison.
        assert_eq!(
            sexpr(&expr("|r| mean r.readings > 30")),
            "(lam [r] (> (app mean (. r readings)) 30))"
        );
    }
}

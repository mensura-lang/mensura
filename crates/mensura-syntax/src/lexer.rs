//! A hand-written, dependency-free lexer for Mensura.
//!
//! It scans a `&str` into a [`Lexed`]: a `Vec<Token>` terminated by
//! [`TokenKind::Eof`], plus a side channel of comment [`Trivia`].  Whitespace
//! is skipped outright; comments are kept out of the token stream but recorded
//! on the trivia channel (see ADR 0011) so tooling can highlight them without
//! the parser ever stepping over them.  On the first malformed token it
//! returns a [`LexError`] with the offending [`Span`]; error recovery
//! (reporting many errors at once) is a later concern.

use crate::token::{Span, Token, TokenKind, Trivia, TriviaKind};
use unicode_xid::UnicodeXID;

/// A lexing failure, located by a source span.
#[derive(Clone, Debug, PartialEq)]
pub struct LexError {
    pub message: String,
    pub span: Span,
}

impl LexError {
    fn new(message: impl Into<String>, span: Span) -> Self {
        LexError {
            message: message.into(),
            span,
        }
    }
}

/// The full lexer output: the token stream and the comment trivia channel.
#[derive(Clone, Debug, PartialEq)]
pub struct Lexed {
    /// The tokens, ending in [`TokenKind::Eof`].  Comments never appear here.
    pub tokens: Vec<Token>,
    /// Comments, in source order.  See ADR 0011.
    pub trivia: Vec<Trivia>,
}

/// Lex `src` into its [`Lexed`] token stream and trivia channel.
pub fn lex(src: &str) -> Result<Lexed, LexError> {
    Lexer::new(src, false).run()
}

/// Tokenize the source of a module bundled with the toolchain, which alone
/// may spell a reserved identifier ([`is_reserved`]): the primitives it
/// binds, such as `__sqrt`.
pub fn tokenize_bundled(src: &str) -> Result<Vec<Token>, LexError> {
    Lexer::new(src, true).run().map(|lexed| lexed.tokens)
}

/// Whether `name` is reserved for the toolchain: it starts with `__`.  A
/// program cannot spell one, so a built-in or a name the compiler
/// generates can never collide with a program's own.
pub fn is_reserved(name: &str) -> bool {
    name.starts_with("__")
}

/// Tokenize `src` into a vector of tokens ending in [`TokenKind::Eof`],
/// discarding trivia.  A convenience over [`lex`] for callers that only need
/// the token stream.
pub fn tokenize(src: &str) -> Result<Vec<Token>, LexError> {
    lex(src).map(|lexed| lexed.tokens)
}

/// True if `s` is a valid Mensura identifier: a UAX#31 identifier, augmented
/// with a leading `_` (the same profile the lexer accepts), and not
/// reserved.  Shared so the resolver can validate names produced by
/// template interpolation.
pub fn is_identifier(s: &str) -> bool {
    if is_reserved(s) {
        return false;
    }
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_xid_start() => {}
        _ => return false,
    }
    chars.all(|c| c.is_xid_continue())
}

struct Lexer<'a> {
    src: &'a str,
    /// Current byte offset into `src`.
    pos: usize,
    /// Comments collected so far, in source order.
    trivia: Vec<Trivia>,
    /// Whether this is a bundled module's source, which may spell a
    /// reserved identifier.
    bundled: bool,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str, bundled: bool) -> Self {
        Lexer {
            src,
            pos: 0,
            trivia: Vec::new(),
            bundled,
        }
    }

    /// The current character without consuming it.
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    /// The character after the current one without consuming anything.
    fn peek2(&self) -> Option<char> {
        let mut it = self.src[self.pos..].chars();
        it.next();
        it.next()
    }

    /// Consume and return the current character, advancing `pos` by its
    /// UTF-8 length.
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn run(mut self) -> Result<Lexed, LexError> {
        let mut tokens = Vec::new();
        loop {
            self.skip_trivia();
            let start = self.pos;
            let Some(c) = self.peek() else {
                tokens.push(Token::new(TokenKind::Eof, Span::new(start, start)));
                return Ok(Lexed {
                    tokens,
                    trivia: self.trivia,
                });
            };
            // Identifiers follow UAX#31, augmented with a leading `_` (the
            // common language profile, as in Rust).  XID_Continue excludes
            // the `No` category, so superscripts like `²` are not identifier
            // characters and never glue onto `time` in `time^2`.
            let kind = if c == '_' || c.is_xid_start() {
                let ident = self.lex_ident();
                if let TokenKind::Ident(name) = &ident
                    && is_reserved(name)
                    && !self.bundled
                {
                    return Err(LexError::new(
                        format!(
                            "`{name}`: names starting with `__` are reserved for \
                             the toolchain"
                        ),
                        Span::new(start, self.pos),
                    ));
                }
                ident
            } else if c.is_ascii_digit() {
                self.lex_number()?
            } else if c == '.' && self.peek2().is_some_and(|d| d.is_ascii_digit()) {
                self.lex_leading_dot_number()?
            } else if c == '"' {
                self.lex_string()?
            } else if c == '`' {
                self.lex_template()?
            } else {
                self.lex_symbol()?
            };
            let before = tokens.last().map_or(0, |t: &Token| t.span.end);
            tokens.push(Token {
                line_start: tokens.is_empty() || self.src[before..start].contains('\n'),
                ..Token::new(kind, Span::new(start, self.pos))
            });
        }
    }

    /// Skip whitespace, and record `//` line comments on the trivia channel.
    ///
    /// Comments stay out of the token stream but are kept (ADR 0011); a
    /// comment span runs from the `//` up to, but not including, the newline.
    fn skip_trivia(&mut self) {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek2() == Some('/') => {
                    let start = self.pos;
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                    self.trivia.push(Trivia::new(
                        TriviaKind::LineComment,
                        Span::new(start, self.pos),
                    ));
                }
                _ => return,
            }
        }
    }

    fn lex_ident(&mut self) -> TokenKind {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_xid_continue() {
                self.bump();
            } else {
                break;
            }
        }
        // Identifiers are NFC like text, so names equal by canonical
        // equivalence are one name (ADR 0054, amendment 2).
        TokenKind::Ident(crate::unicode::to_nfc(&self.src[start..self.pos]))
    }

    fn lex_number(&mut self) -> Result<TokenKind, LexError> {
        use crate::scalar::{self, NumberKind};

        // The shared number grammar, unsigned: a program writes the sign as
        // negation (ADR 0057 decision 4).  A dot or an exponent makes a
        // float: `1.0`, `1.`, `.5`, and `1e5`.  An `e` counts only when its
        // digits follow, so `1em` is `1` and a name.
        let start = self.pos;
        let (mut len, mut kind) = scalar::scan_number(&self.src[start..])
            .expect("lex_number is entered on a digit, or a dot and a digit");
        // A trailing dot followed by a name or another dot is given back
        // (ADR 0068 decision 1), so `5.field` stays member access and `5...`
        // a spread, as before dot-edge reals.
        if self.src[start..start + len].ends_with('.')
            && self.src[start + len..]
                .chars()
                .next()
                .is_some_and(|c| c == '.' || c == '_' || c.is_xid_start())
        {
            len -= 1;
            kind = NumberKind::Int;
        }
        self.pos += len;
        if self.peek().is_some_and(|c| c.is_ascii_digit()) {
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
            return Err(LexError::new(
                "a number literal has no leading zero",
                Span::new(start, self.pos),
            ));
        }
        let text = &self.src[start..self.pos];
        let span = Span::new(start, self.pos);
        match kind {
            // A `real` is always finite (issue #134).
            NumberKind::Real => scalar::parse_real(text)
                .map(TokenKind::Float)
                .map_err(|_| LexError::new("float literal is too large for a `real`", span)),
            NumberKind::Int => scalar::parse_int(text)
                .map(TokenKind::Int)
                .map_err(|_| LexError::new("integer literal is too large for an `int`", span)),
        }
    }

    /// A number written with a leading dot, `.5` (ADR 0068 decision 1).  It
    /// must not touch what precedes it: `r.5` would otherwise read as `r`
    /// applied to `0.5`, where a field name was surely meant.
    fn lex_leading_dot_number(&mut self) -> Result<TokenKind, LexError> {
        let start = self.pos;
        let touches = self.src[..start]
            .chars()
            .next_back()
            .is_some_and(|p| p.is_xid_continue() || matches!(p, ')' | ']' | '}' | '"' | '`'));
        if touches {
            let end = start
                + 1
                + self.src[start + 1..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .count();
            return Err(LexError::new(
                "a field name starts with a letter or `_`; a number that \
                 starts with `.` must not touch what comes before it (write \
                 `0.5`, or leave a space)",
                Span::new(start, end),
            ));
        }
        self.lex_number()
    }

    fn lex_string(&mut self) -> Result<TokenKind, LexError> {
        let start = self.pos;
        self.bump(); // opening quote
        let mut value = String::new();
        loop {
            match self.bump() {
                None => {
                    return Err(LexError::new(
                        "unterminated string literal",
                        Span::new(start, self.pos),
                    ));
                }
                // A literal is normalized to NFC, not rejected for being
                // decomposed: the author cannot see the difference (ADR 0054).
                Some('"') => return Ok(TokenKind::Str(crate::unicode::to_nfc(&value))),
                Some('\\') => {
                    let esc_start = self.pos - 1;
                    match self.bump() {
                        Some('"') => value.push('"'),
                        Some('\\') => value.push('\\'),
                        Some('n') => value.push('\n'),
                        Some('t') => value.push('\t'),
                        Some('r') => value.push('\r'),
                        Some(other) => {
                            return Err(LexError::new(
                                format!("unknown escape sequence: \\{other}"),
                                Span::new(esc_start, self.pos),
                            ));
                        }
                        None => {
                            return Err(LexError::new(
                                "unterminated string literal",
                                Span::new(start, self.pos),
                            ));
                        }
                    }
                }
                // A code point unassigned in the pinned Unicode version may
                // normalize differently once assigned, so it is rejected
                // (ADR 0054, decision 6).
                Some(c) if crate::unicode::is_unassigned(c) => {
                    return Err(LexError::new(
                        format!(
                            "string literal contains {}, a code point unassigned in Unicode {}.{}",
                            crate::unicode::code_point(c),
                            crate::unicode::UNICODE_VERSION.0,
                            crate::unicode::UNICODE_VERSION.1,
                        ),
                        Span::new(self.pos - c.len_utf8(), self.pos),
                    ));
                }
                Some(c) => value.push(c),
            }
        }
    }

    /// Lex a backtick template name, returning its raw inner text (without
    /// the backticks).  The content is left unparsed; the parser splits it
    /// into literal and `{param}` segments.
    fn lex_template(&mut self) -> Result<TokenKind, LexError> {
        let start = self.pos;
        self.bump(); // opening backtick
        let content_start = self.pos;
        loop {
            match self.peek() {
                None | Some('\n') => {
                    return Err(LexError::new(
                        "unterminated template name (missing closing backtick)",
                        Span::new(start, self.pos),
                    ));
                }
                Some('`') => {
                    let content = self.src[content_start..self.pos].to_string();
                    self.bump(); // closing backtick
                    return Ok(TokenKind::Template(content));
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
    }

    fn lex_symbol(&mut self) -> Result<TokenKind, LexError> {
        let start = self.pos;
        let c = self.bump().expect("lex_symbol called at EOF");
        let kind = match c {
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            ':' => {
                if self.peek() == Some('>') {
                    self.bump();
                    TokenKind::ColonGt
                } else {
                    TokenKind::Colon
                }
            }
            ',' => TokenKind::Comma,
            ';' => TokenKind::Semi,
            // `...` is the record spread (ADR 0043), by maximal munch.  No
            // `..` operator exists, so two dots are an error rather than two
            // member accesses.
            '.' => match (self.peek(), self.peek2()) {
                (Some('.'), Some('.')) => {
                    self.bump();
                    self.bump();
                    TokenKind::Ellipsis
                }
                (Some('.'), _) => {
                    self.bump();
                    return Err(LexError::new(
                        "unexpected '..' (a record spread is '...')",
                        Span::new(start, self.pos),
                    ));
                }
                _ => TokenKind::Dot,
            },
            '?' => {
                if self.peek() == Some('?') {
                    self.bump();
                    TokenKind::QuestionQuestion
                } else {
                    TokenKind::Question
                }
            }
            '@' => TokenKind::At,
            '#' => TokenKind::Hash,
            '|' => {
                if self.peek() == Some('>') {
                    self.bump();
                    TokenKind::PipeArrow
                } else {
                    TokenKind::Pipe
                }
            }
            '+' => TokenKind::Plus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '^' => TokenKind::Caret,
            '=' => match self.peek() {
                Some('=') => {
                    self.bump();
                    TokenKind::EqEq
                }
                Some('>') => {
                    self.bump();
                    TokenKind::FatArrow
                }
                _ => TokenKind::Eq,
            },
            '-' => {
                if self.peek() == Some('>') {
                    self.bump();
                    TokenKind::Arrow
                } else {
                    TokenKind::Minus
                }
            }
            '<' => match self.peek() {
                Some('=') => {
                    self.bump();
                    TokenKind::LtEq
                }
                Some('<') => {
                    self.bump();
                    TokenKind::LtLt
                }
                Some(':') => {
                    self.bump();
                    TokenKind::LtColon
                }
                _ => TokenKind::Lt,
            },
            '>' => match self.peek() {
                Some('=') => {
                    self.bump();
                    TokenKind::GtEq
                }
                Some('>') => {
                    self.bump();
                    TokenKind::GtGt
                }
                _ => TokenKind::Gt,
            },
            '!' => {
                if self.peek() == Some('=') {
                    self.bump();
                    TokenKind::BangEq
                } else if self.peek() == Some('!') {
                    self.bump();
                    TokenKind::BangBang
                } else {
                    TokenKind::Bang
                }
            }
            other => {
                return Err(LexError::new(
                    format!("unexpected character {other:?}"),
                    Span::new(start, self.pos),
                ));
            }
        };
        Ok(kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collect just the token kinds, dropping the trailing Eof and all spans.
    fn kinds(src: &str) -> Vec<TokenKind> {
        let mut toks = tokenize(src).expect("should lex");
        assert_eq!(toks.pop().map(|t| t.kind), Some(TokenKind::Eof));
        toks.into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn whitespace_and_comments_are_skipped_from_the_token_stream() {
        for src in ["", "  // a comment\n\t  // another\n"] {
            let toks = tokenize(src).unwrap();
            assert_eq!(toks.len(), 1, "{src:?}");
            assert_eq!(toks[0].kind, TokenKind::Eof);
        }
    }

    #[test]
    fn comments_are_recorded_on_the_trivia_channel() {
        let src = "unit U {} // trailing\n// leading\n";
        let lexed = lex(src).unwrap();
        // The token stream is unaffected by the comments: `unit U { }` plus Eof.
        let kinds: Vec<&TokenKind> = lexed.tokens.iter().map(|t| &t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                &TokenKind::Ident("unit".into()),
                &TokenKind::Ident("U".into()),
                &TokenKind::LBrace,
                &TokenKind::RBrace,
                &TokenKind::Eof,
            ]
        );
        // Both comments are on the trivia channel, in source order, spanning
        // the `//` up to (not including) the newline.
        assert_eq!(lexed.trivia.len(), 2);
        assert!(
            lexed
                .trivia
                .iter()
                .all(|t| t.kind == TriviaKind::LineComment)
        );
        assert_eq!(lexed.trivia[0].span.slice(src), "// trailing");
        assert_eq!(lexed.trivia[1].span.slice(src), "// leading");
    }

    #[test]
    fn a_fraction_or_an_exponent_makes_a_float() {
        for (src, expected) in [
            ("1e5", vec![TokenKind::Float(100_000.0)]),
            ("1.5e-3", vec![TokenKind::Float(0.0015)]),
            ("2E+2", vec![TokenKind::Float(200.0)]),
            ("0", vec![TokenKind::Int(0)]),
            ("0.5", vec![TokenKind::Float(0.5)]),
            // An `e` with no digits after it is not an exponent.
            (
                "1em",
                vec![TokenKind::Int(1), TokenKind::Ident("em".into())],
            ),
            // A dot may start or end a real.
            (".5", vec![TokenKind::Float(0.5)]),
            ("5.", vec![TokenKind::Float(5.0)]),
            ("5.e3", vec![TokenKind::Float(5000.0)]),
            (".5e-1", vec![TokenKind::Float(0.05)]),
            ("-.5", vec![TokenKind::Minus, TokenKind::Float(0.5)]),
            (
                "(.5)",
                vec![TokenKind::LParen, TokenKind::Float(0.5), TokenKind::RParen],
            ),
            ("5.)", vec![TokenKind::Float(5.0), TokenKind::RParen]),
            (
                "f .5",
                vec![TokenKind::Ident("f".into()), TokenKind::Float(0.5)],
            ),
            (
                "1 +.5",
                vec![TokenKind::Int(1), TokenKind::Plus, TokenKind::Float(0.5)],
            ),
            // A trailing dot followed by a name or a dot is not the number's.
            (
                "5.em",
                vec![
                    TokenKind::Int(5),
                    TokenKind::Dot,
                    TokenKind::Ident("em".into()),
                ],
            ),
            (
                "5._x",
                vec![
                    TokenKind::Int(5),
                    TokenKind::Dot,
                    TokenKind::Ident("_x".into()),
                ],
            ),
            (
                "5...r",
                vec![
                    TokenKind::Int(5),
                    TokenKind::Ellipsis,
                    TokenKind::Ident("r".into()),
                ],
            ),
            (
                "(...r)",
                vec![
                    TokenKind::LParen,
                    TokenKind::Ellipsis,
                    TokenKind::Ident("r".into()),
                    TokenKind::RParen,
                ],
            ),
        ] {
            assert_eq!(kinds(src), expected, "{src}");
        }
    }

    #[test]
    fn a_number_outside_the_grammar_or_its_type_is_an_error() {
        for (src, needle) in [
            ("007", "no leading zero"),
            ("01.5", "no leading zero"),
            ("9223372036854775808", "too large for an `int`"),
            ("1e400", "too large for a `real`"),
            ("00.5", "no leading zero"),
            // A leading-dot number touching what precedes it.
            ("r.5", "must not touch"),
            ("x.0", "must not touch"),
            ("1.5.5", "must not touch"),
            ("(a).5", "must not touch"),
            ("\"a\".5", "must not touch"),
            // Reserved for the toolchain's own names.
            ("let __sqrt { 1 }", "reserved for the toolchain"),
            ("__", "reserved for the toolchain"),
        ] {
            let err = tokenize(src).unwrap_err();
            assert!(err.message.contains(needle), "{src}: {}", err.message);
        }
        // A name a template builds is held to the same reservation, and a
        // bundled module's source alone may spell one.
        assert!(!is_identifier("__sqrt") && is_identifier("_private"));
        assert!(tokenize_bundled("let sqrt { __sqrt }").is_ok());
    }

    #[test]
    fn float_versus_member_access() {
        // `75.0` is a float; `input.id` keeps the dot as its own token.
        assert_eq!(kinds("75.0"), vec![TokenKind::Float(75.0)]);
        assert_eq!(
            kinds("input.id"),
            vec![
                TokenKind::Ident("input".into()),
                TokenKind::Dot,
                TokenKind::Ident("id".into()),
            ]
        );
    }

    #[test]
    fn ellipsis_is_one_token_and_two_dots_are_an_error() {
        assert_eq!(
            kinds("(...r)"),
            vec![
                TokenKind::LParen,
                TokenKind::Ellipsis,
                TokenKind::Ident("r".into()),
                TokenKind::RParen,
            ]
        );
        let err = lex("a..b").expect_err("`..` is not a token");
        assert!(err.message.contains("'...'"), "{}", err.message);
    }

    /// Each operator wins over the shorter one it extends, and a spaced
    /// sequence splits back into the shorter tokens.
    #[test]
    fn operators_munch_maximally() {
        use TokenKind::*;
        for (src, want) in [
            (
                "== = => -> != / ^",
                vec![EqEq, Eq, FatArrow, Arrow, BangEq, Slash, Caret],
            ),
            // The ADR 0031 tokens: `#` is free (comments are `//`), and the
            // others collide with no existing production.
            (
                "< <= << <: > >= >> : :> #",
                vec![
                    Lt, LtEq, LtLt, LtColon, Gt, GtEq, GtGt, Colon, ColonGt, Hash,
                ],
            ),
            // `??` is one token (ADR 0039), never two optional markers.
            ("? ?? ?", vec![Question, QuestionQuestion, Question]),
            ("! !! != !", vec![Bang, BangBang, BangEq, Bang]),
            // `date?` is a type followed by the optional marker.
            ("date?", vec![Ident("date".into()), Question]),
        ] {
            assert_eq!(kinds(src), want, "{src}");
        }
    }

    #[test]
    fn pipe_arrow_munches_maximally() {
        // `|>` is one token; a lone `|` stays a Pipe (a lambda bar).
        assert_eq!(kinds("a |> b"), {
            vec![
                TokenKind::Ident("a".into()),
                TokenKind::PipeArrow,
                TokenKind::Ident("b".into()),
            ]
        });
        // The closing-bar caveat: `|x|>0` glues the second bar to `>`.
        assert_eq!(
            kinds("|x|>0"),
            vec![
                TokenKind::Pipe,
                TokenKind::Ident("x".into()),
                TokenKind::PipeArrow,
                TokenKind::Int(0),
            ]
        );
        // A space splits them back into a closing bar and a `>`.
        assert_eq!(
            kinds("|x| > 0"),
            vec![
                TokenKind::Pipe,
                TokenKind::Ident("x".into()),
                TokenKind::Pipe,
                TokenKind::Gt,
                TokenKind::Int(0),
            ]
        );
    }

    #[test]
    fn string_literal_with_escapes() {
        assert_eq!(
            kinds(r#""machine_1" "a\"b\n""#),
            vec![
                TokenKind::Str("machine_1".into()),
                TokenKind::Str("a\"b\n".into()),
            ]
        );
    }

    #[test]
    fn a_string_literal_is_normalized_to_nfc() {
        // A decomposed `e` plus combining acute lexes to the composed
        // `é`, exactly as the composed spelling does.
        let src = "\"caf\u{65}\u{301}\" \"caf\u{e9}\"";
        assert_eq!(
            kinds(src),
            vec![
                TokenKind::Str("caf\u{e9}".into()),
                TokenKind::Str("caf\u{e9}".into()),
            ]
        );
    }

    #[test]
    fn an_identifier_is_normalized_to_nfc() {
        let src = "caf\u{65}\u{301} caf\u{e9}";
        assert_eq!(
            kinds(src),
            vec![
                TokenKind::Ident("caf\u{e9}".into()),
                TokenKind::Ident("caf\u{e9}".into()),
            ]
        );
    }

    #[test]
    fn a_string_literal_with_an_unassigned_code_point_is_an_error() {
        let src = "x \"a\u{378}b\"";
        let err = tokenize(src).unwrap_err();
        assert!(err.message.contains("U+0378"), "{}", err.message);
        assert!(err.message.contains("unassigned"), "{}", err.message);
        assert_eq!(err.span.slice(src), "\u{378}");
        // A noncharacter is unassigned too.
        assert!(tokenize("\"\u{FDD0}\"").is_err());
        // Private use is assigned, and accepted.
        assert_eq!(
            kinds("\"\u{E000}\""),
            vec![TokenKind::Str("\u{E000}".into())]
        );
    }

    #[test]
    fn unicode_identifiers_uax31() {
        // Non-ASCII XID identifiers are accepted as single Ident tokens.
        assert_eq!(kinds("máquina"), vec![TokenKind::Ident("máquina".into())]);
        assert_eq!(kinds("温度"), vec![TokenKind::Ident("温度".into())]);
        assert_eq!(
            kinds("_private leading_underscore"),
            vec![
                TokenKind::Ident("_private".into()),
                TokenKind::Ident("leading_underscore".into()),
            ]
        );
    }

    #[test]
    fn superscript_does_not_glue_onto_identifiers() {
        // `²` (category No) is not XID_Continue, so `time²` is not one ident;
        // the stray superscript can't start a token either, so it errors.
        let err = tokenize("time²").unwrap_err();
        assert!(err.message.contains("unexpected character"));
        // And the canonical unit syntax stays three tokens.
        assert_eq!(
            kinds("time^2"),
            vec![
                TokenKind::Ident("time".into()),
                TokenKind::Caret,
                TokenKind::Int(2),
            ]
        );
    }

    #[test]
    fn unterminated_string_is_an_error() {
        let err = tokenize("\"oops").unwrap_err();
        assert!(err.message.contains("unterminated"));
    }

    #[test]
    fn template_name_is_one_token() {
        assert_eq!(
            kinds("`{col}_z`"),
            vec![TokenKind::Template("{col}_z".into())]
        );
        // Whitespace inside is preserved verbatim (the parser validates it).
        assert_eq!(kinds("`a b`"), vec![TokenKind::Template("a b".into())]);
    }

    #[test]
    fn unterminated_template_is_an_error() {
        let err = tokenize("`{col}").unwrap_err();
        assert!(err.message.contains("unterminated template"));
        let err = tokenize("`oops\n`").unwrap_err();
        assert!(err.message.contains("unterminated template"));
    }

    #[test]
    fn unexpected_character_is_an_error() {
        // `#` used to be the witness here; it is the cardinality operator now
        // (ADR 0031, Decision 9), so the witness is a character no production
        // claims.
        let err = tokenize("a $ b").unwrap_err();
        assert!(err.message.contains("unexpected character"));
    }

    #[test]
    fn a_backticked_combiner_is_a_template() {
        // ADR 0031 Decision 6 rests on this: `+` and the reserved words `or`
        // and `and` all lex as templates, so quoting an operator needs no new
        // token and bypasses the reserved-word set entirely.
        assert_eq!(
            kinds("`+` `<<` `:>` `or` `and`"),
            vec![
                TokenKind::Template("+".to_string()),
                TokenKind::Template("<<".to_string()),
                TokenKind::Template(":>".to_string()),
                TokenKind::Template("or".to_string()),
                TokenKind::Template("and".to_string()),
            ]
        );
    }
}

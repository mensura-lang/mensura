//! The templates of `format` and `parse`: their grammar, their specs, the
//! text each spec writes, and the texts each spec reads (ADR 0057
//! decisions 1, 5, and 7; ADR 0068).
//!
//! A template is checked once, when the program is, and read again by the
//! evaluator; both use [`Template::parse`] and [`Spec::parse`], and `parse`
//! adds [`Template::check_parse`].  A template has one anonymous
//! placeholder, `{}` or `{:spec}`, or only named ones, `{.f}` or
//! `{.f:spec}`.  The canonical text of `{}` is [`crate::scalar`]'s.
//!
//! Nothing here reads a locale.  Month names are English and fixed.

use crate::scalar::{
    format_real, normalize_datetime, normalize_instant, parse_int, parse_real, validate_date,
};

/// A template: its placeholders and the literal text around them, one
/// more piece of literal text than placeholders.  `literals[i]` comes
/// before `holes[i]` and `literals[i + 1]` after it; only the first and
/// the last piece may be empty, since two placeholders are never adjacent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub literals: Vec<String>,
    pub holes: Vec<Placeholder>,
}

/// One placeholder: its field (`None` for the anonymous one) and its spec
/// as written (`None` for no spec).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placeholder {
    pub field: Option<String>,
    pub spec: Option<String>,
}

impl Template {
    /// Read a template.  `{{` and `}}` are literal braces; any other brace
    /// opens or closes a placeholder.
    pub fn parse(src: &str) -> Result<Template, String> {
        let mut pieces: Vec<String> = vec![String::new()];
        let mut specs: Vec<Placeholder> = Vec::new();
        let mut chars = src.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '{' if chars.peek() == Some(&'{') => {
                    chars.next();
                    pieces.last_mut().expect("never empty").push('{');
                }
                '}' if chars.peek() == Some(&'}') => {
                    chars.next();
                    pieces.last_mut().expect("never empty").push('}');
                }
                '}' => {
                    return Err("a lone `}` in the template; write `}}` for a literal brace".into());
                }
                '{' => {
                    let mut inner = String::new();
                    loop {
                        match chars.next() {
                            Some('}') => break,
                            Some('{') | None => {
                                return Err("an unclosed `{` in the template; write `{{` \
                                            for a literal brace"
                                    .into());
                            }
                            Some(c) => inner.push(c),
                        }
                    }
                    specs.push(placeholder_spec(&inner)?);
                    pieces.push(String::new());
                }
                c => pieces.last_mut().expect("never empty").push(c),
            }
        }
        if specs.is_empty() {
            return Err("the template has no placeholder; a text with none is a \
                        string literal, written without `format`"
                .into());
        }
        let named = specs.iter().filter(|p| p.field.is_some()).count();
        if named > 0 && named < specs.len() {
            return Err("the template mixes `{}` with named placeholders; a \
                        template has one anonymous placeholder or only named \
                        ones, as in `{.a} and {.b}`"
                .into());
        }
        if named == 0 && specs.len() > 1 {
            return Err(format!(
                "the template has {} placeholders; an anonymous placeholder \
                 `{{}}` stands alone, so name each of several, as in \
                 `{{.a}} and {{.b}}`",
                specs.len()
            ));
        }
        // ADR 0057 decision 1.  This also covers a `text` or enum
        // placeholder followed by another placeholder: every placeholder is
        // followed by literal text or the end.
        if pieces[1..pieces.len() - 1].iter().any(String::is_empty) {
            return Err("two placeholders are adjacent; put literal text \
                        between them, so that a reader can tell where one \
                        value ends"
                .into());
        }
        for (i, p) in specs.iter().enumerate() {
            if let Some(f) = &p.field
                && specs[..i].iter().any(|q| q.field.as_ref() == Some(f))
            {
                return Err(format!(
                    "the field `.{f}` occurs twice in the template; write \
                     each field once"
                ));
            }
        }
        Ok(Template {
            literals: pieces,
            holes: specs,
        })
    }

    /// Whether the placeholders are named rather than one anonymous `{}`.
    pub fn is_named(&self) -> bool {
        self.holes[0].field.is_some()
    }

    /// The text of the template with `values[i]` in its `i`th placeholder.
    /// Each piece is NFC, but a joint may not be, so the whole is
    /// renormalized.
    pub fn fill(&self, values: &[String]) -> String {
        let mut out = self.literals[0].clone();
        for (value, literal) in values.iter().zip(&self.literals[1..]) {
            out.push_str(value);
            out.push_str(literal);
        }
        crate::unicode::to_nfc(&out)
    }

    /// The one-pass match of ADR 0057 decision 1 over `s`: the text of
    /// each placeholder the pass confirmed, in template order.  The pass
    /// stops at its first mismatch, and a placeholder is confirmed when the
    /// pass got through the literal text after it, and through the end of
    /// `s` for the last one; so all are confirmed exactly when `s` is in
    /// the template's language.
    ///
    /// A placeholder `i` whose `text_like(i)` holds (`text` or an enum)
    /// takes the text up to the first occurrence of the literal after it,
    /// or to the end; any other takes the longest prefix for which
    /// `member(i, _)` holds.  `member` also decides a text-like placeholder
    /// (an enum's text must be a variant).
    pub fn scan<'s>(
        &self,
        s: &'s str,
        text_like: impl Fn(usize) -> bool,
        member: impl Fn(usize, &str) -> bool,
    ) -> Vec<&'s str> {
        let mut out = Vec::new();
        let Some(mut rest) = s.strip_prefix(self.literals[0].as_str()) else {
            return out;
        };
        let n = self.holes.len();
        for i in 0..n {
            let literal = self.literals[i + 1].as_str();
            let last = i + 1 == n;
            let x = if text_like(i) {
                let x = if literal.is_empty() {
                    rest
                } else {
                    match rest.find(literal) {
                        Some(j) => &rest[..j],
                        None => return out,
                    }
                };
                rest = &rest[x.len() + literal.len()..];
                if !member(i, x) {
                    return out;
                }
                x
            } else if last {
                // The last value ends where the final literal begins, so
                // only the prefixes reaching into that literal can be
                // longer: the cost is the literal's length, not the text's.
                let Some(x) = rest.strip_suffix(literal) else {
                    return out;
                };
                let mut longer = rest
                    .char_indices()
                    .map(|(k, _)| k)
                    .chain([rest.len()])
                    .filter(|&k| k > x.len());
                if !member(i, x) || longer.any(|k| member(i, &rest[..k])) {
                    return out;
                }
                rest = "";
                x
            } else {
                let longest = rest
                    .char_indices()
                    .map(|(k, _)| k)
                    .chain([rest.len()])
                    .rev()
                    .find(|&k| member(i, &rest[..k]));
                let Some(k) = longest else {
                    return out;
                };
                let Some(after) = rest[k..].strip_prefix(literal) else {
                    return out;
                };
                let x = &rest[..k];
                rest = after;
                x
            };
            if last && !rest.is_empty() {
                return out;
            }
            out.push(x);
        }
        out
    }

    /// The rules `parse` adds to a template that `format` accepts (ADR 0068
    /// decision 3), for placeholder `i`: no literal after it that its value
    /// could take as its own, and an `instant` pattern that says which
    /// instant it is.
    pub fn check_parse(&self, i: usize, spec: &Spec, kind: Kind) -> Result<(), String> {
        let after = self.literals[i + 1].as_str();
        let next = after.chars().next();
        let second = after.chars().nth(1);
        let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
        // A one-character literal before another placeholder is followed
        // by that placeholder's value, which may start with a digit or a
        // sign: `{.a}e{.b}` reads `1e5` whole into `a`.
        let open = second.is_none() && i + 1 < self.holes.len();
        let digit_second = digit(second) || open;
        let continues = match (kind, spec) {
            (Kind::Int, Spec::Group) => digit(next) || (next == Some(',') && digit_second),
            (Kind::Int, _) => digit(next),
            (Kind::Real, Spec::Canonical | Spec::Sign | Spec::Width(_)) => {
                digit(next)
                    || next == Some('.')
                    || (matches!(next, Some('e' | 'E'))
                        && (digit_second || matches!(second, Some('+' | '-'))))
            }
            (Kind::Real, Spec::Group) => {
                digit(next) || next == Some('.') || (next == Some(',') && digit_second)
            }
            (Kind::Real, _) => digit(next),
            (Kind::Date | Kind::DateTime | Kind::Instant, Spec::Pattern(pattern)) => {
                if let Some(d) = pattern.windows(2).find_map(|w| {
                    let starts_digit = match &w[1] {
                        Directive::Literal(s) => digit(s.chars().next()),
                        d => d.is_numeric(),
                    };
                    (w[0].is_unpadded() && starts_digit).then_some(&w[0])
                }) {
                    return Err(format!(
                        "`parse` cannot tell where `{}` ends when a digit follows \
                         it; put other text between them, or use the padded \
                         directive",
                        spelling(d)
                    ));
                }
                pattern.last().is_some_and(Directive::is_unpadded) && digit(next)
            }
            _ => false,
        };
        if continues {
            return Err(format!(
                "`parse` cannot read this template back: the text after the \
                 placeholder starts with `{}`, which the value would take as \
                 its own; put other text, such as a space, between them",
                after.chars().take(2).collect::<String>()
            ));
        }
        // A pattern for `parse` names the whole value; one for `format` may
        // write part of it (ADR 0073).
        if let Spec::Pattern(pattern) = spec {
            let has = |p: fn(&Directive) -> bool| pattern.iter().any(p);
            let date = has(Directive::is_year)
                && has(Directive::is_month)
                && has(|d| matches!(d, Directive::Day { .. }));
            let clock =
                has(|d| matches!(d, Directive::Hour { .. })) && has(|d| *d == Directive::Minute);
            let whole = match kind {
                Kind::Date => date,
                _ => date && clock,
            };
            if !whole {
                return Err(match kind {
                    Kind::Date => "a `date` pattern for `parse` needs a year (`%Y` or \
                                   `%y`), a month, and a day, so that it says which \
                                   date it is"
                        .into(),
                    _ => format!(
                        "{} pattern for `parse` needs a year (`%Y` or `%y`), a \
                         month, a day, an hour, and `%M`, so that it says which \
                         one it is; seconds and milliseconds read as zero when \
                         absent",
                        kind.article()
                    ),
                });
            }
        }
        Ok(())
    }
}

/// A placeholder from its contents: empty for `{}`, `:spec`, `.f`, or
/// `.f:spec`.
fn placeholder_spec(inner: &str) -> Result<Placeholder, String> {
    let (field, spec) = match inner.strip_prefix('.') {
        Some(named) => {
            let (name, spec) = match named.split_once(':') {
                Some((name, spec)) => (name, Some(spec)),
                None => (named, None),
            };
            if !crate::lexer::is_identifier(name) {
                return Err(format!(
                    "`{{{inner}}}` does not name a field: write `{{.f}}` or \
                     `{{.f:spec}}`, with `f` a field name"
                ));
            }
            (Some(name.to_string()), spec)
        }
        None if inner.is_empty() => (None, None),
        None => match inner.strip_prefix(':') {
            Some(spec) => (None, Some(spec)),
            None => {
                return Err(format!(
                    "`{{{inner}}}` is not a placeholder: write `{{}}`, \
                     `{{:spec}}`, or `{{.field}}`, and `{{{{` for a literal \
                     brace"
                ));
            }
        },
    };
    if spec == Some("") {
        return Err("an empty spec; write the placeholder without `:` for the \
                    canonical text"
            .into());
    }
    Ok(Placeholder {
        field,
        spec: spec.map(str::to_string),
    })
}

/// The type a placeholder takes, as far as its spec cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Real,
    Bool,
    Date,
    DateTime,
    Instant,
    Text,
    Enum,
}

impl Kind {
    fn article(self) -> &'static str {
        match self {
            Kind::Int => "an `int`",
            Kind::Real => "a `real`",
            Kind::Bool => "a `bool`",
            Kind::Date => "a `date`",
            Kind::DateTime => "a `datetime`",
            Kind::Instant => "an `instant`",
            Kind::Text => "a `text`",
            Kind::Enum => "an enum",
        }
    }
}

/// A placeholder's spec, read against its type (ADR 0057 decision 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spec {
    /// `{}`: the canonical text.
    Canonical,
    /// `{:+}`: the canonical text, its sign always written.
    Sign,
    /// `{:N}`: the canonical text, padded with spaces on the left.
    Width(usize),
    /// `{:0N}`: an `int`'s digits zero-padded to `N`, after the sign.
    ZeroPad(usize),
    /// `{:.Nf}`: a `real` in fixed notation with `N` decimals.
    Fixed(usize),
    /// `{:.Ne}`: a `real` in scientific notation with `N` decimals.
    Sci(usize),
    /// `{:,}`: the integer digits in comma groups of three (ADR 0068).
    Group,
    /// A `date`, `datetime`, or `instant` pattern.
    Pattern(Vec<Directive>),
}

/// One piece of a `date`, `datetime`, or `instant` pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Directive {
    Literal(String),
    /// `%Y`
    Year,
    /// `%y`: two digits, `00`-`68` read as 2000-2068 and `69`-`99` as
    /// 1969-1999, the POSIX pivot (ADR 0073).
    ShortYear,
    /// `%m`, or `%-m` unpadded.
    Month {
        padded: bool,
    },
    /// `%d`, or `%-d` unpadded.
    Day {
        padded: bool,
    },
    /// `%H`, or `%-H` unpadded.
    Hour {
        padded: bool,
    },
    /// `%M`
    Minute,
    /// `%S`
    Second,
    /// `%L`
    Millis,
    /// `%z`
    Offset,
    /// `%b`
    MonthAbbr,
    /// `%B`
    MonthName,
}

impl Directive {
    fn is_year(&self) -> bool {
        matches!(self, Directive::Year | Directive::ShortYear)
    }

    fn is_month(&self) -> bool {
        matches!(
            self,
            Directive::Month { .. } | Directive::MonthAbbr | Directive::MonthName
        )
    }

    /// `%-m`, `%-d`, `%-H`: one digit or two.
    fn is_unpadded(&self) -> bool {
        matches!(
            self,
            Directive::Month { padded: false }
                | Directive::Day { padded: false }
                | Directive::Hour { padded: false }
        )
    }

    /// A directive whose text starts with a digit.
    fn is_numeric(&self) -> bool {
        !matches!(
            self,
            Directive::Literal(_) | Directive::Offset | Directive::MonthAbbr | Directive::MonthName
        )
    }

    fn is_time(&self) -> bool {
        matches!(
            self,
            Directive::Hour { .. }
                | Directive::Minute
                | Directive::Second
                | Directive::Millis
                | Directive::Offset
        )
    }
}

impl Spec {
    /// Read `raw` (the text after `:`, `None` for `{}`) as a spec for a
    /// placeholder of `kind`, or say why it does not fit.
    pub fn parse(raw: Option<&str>, kind: Kind) -> Result<Spec, String> {
        let Some(raw) = raw else {
            return Ok(Spec::Canonical);
        };
        let what = kind.article();
        match kind {
            Kind::Text | Kind::Enum | Kind::Bool => {
                Err(format!("{what} takes no spec; write `{{}}` for its text"))
            }
            Kind::Int => match number_spec(raw) {
                Some(spec @ (Spec::Sign | Spec::Width(_) | Spec::ZeroPad(_) | Spec::Group)) => {
                    Ok(spec)
                }
                Some(Spec::Fixed(_) | Spec::Sci(_)) => Err(format!(
                    "`{{:{raw}}}` formats a `real`, not {what}; convert it with \
                     `cast[real]` first"
                )),
                _ => Err(format!(
                    "`{{:{raw}}}` does not fit {what}; its specs are `{{:+}}`, \
                     `{{:N}}`, `{{:0N}}`, and `{{:,}}`"
                )),
            },
            Kind::Real => match number_spec(raw) {
                Some(Spec::ZeroPad(_)) => Err(format!(
                    "`{{:{raw}}}` pads an `int` with zeros; {what} takes `{{:N}}` \
                     for a width"
                )),
                Some(spec) => Ok(spec),
                None => Err(format!(
                    "`{{:{raw}}}` does not fit {what}; its specs are `{{:+}}`, \
                     `{{:N}}`, `{{:.Nf}}`, `{{:.Ne}}`, and `{{:,}}`"
                )),
            },
            Kind::Date => {
                let pattern = pattern(raw)?;
                if let Some(d) = pattern.iter().find(|d| d.is_time()) {
                    // ADR 0073: dropping the time is written, not implied.
                    return Err(format!(
                        "a `date` has no time of day or offset, so `{}` does not \
                         fit its pattern; to read a date and time, read a \
                         `datetime` and take its day with `calendar.date_of`",
                        spelling(d)
                    ));
                }
                Ok(Spec::Pattern(pattern))
            }
            Kind::DateTime => {
                let pattern = pattern(raw)?;
                if pattern.contains(&Directive::Offset) {
                    // ADR 0073.
                    return Err("a `datetime` has no offset, so `%z` does not fit \
                                its pattern: a time with an offset names a moment, \
                                so read an `instant`"
                        .into());
                }
                Ok(Spec::Pattern(pattern))
            }
            Kind::Instant => {
                let pattern = pattern(raw)?;
                if !pattern.contains(&Directive::Offset) {
                    return Err("an `instant` pattern needs `%z`: a time without \
                                an offset does not say which moment it is; read \
                                a wall-clock text as a `datetime` and give its \
                                zone with `calendar.instant_in`"
                        .into());
                }
                Ok(Spec::Pattern(pattern))
            }
        }
    }

    /// The text of an `int` under this spec.
    pub fn write_int(&self, n: i64) -> String {
        match self {
            Spec::Sign if n >= 0 => format!("+{n}"),
            Spec::Width(w) => format!("{n:>w$}"),
            Spec::ZeroPad(w) => {
                let sign = if n < 0 { "-" } else { "" };
                format!("{sign}{:0>w$}", n.unsigned_abs())
            }
            Spec::Group => {
                let sign = if n < 0 { "-" } else { "" };
                format!("{sign}{}", group(&n.unsigned_abs().to_string()))
            }
            _ => n.to_string(),
        }
    }

    /// The text of a `real` under this spec.  `.Nf` and `.Ne` round the
    /// exact binary value correctly, ties to even, as the standard library
    /// does.  A result whose digits are all zero has no sign, as the
    /// canonical text of negative zero has none.
    pub fn write_real(&self, x: f64) -> String {
        match self {
            Spec::Sign if !x.is_sign_negative() || x == 0.0 => format!("+{}", format_real(x)),
            Spec::Width(w) => format!("{:>w$}", format_real(x)),
            Spec::Fixed(n) => unsigned_zero(format!("{x:.n$}")),
            Spec::Sci(n) => {
                let text = unsigned_zero(format!("{x:.n$e}"));
                match text.split_once('e') {
                    Some((mantissa, exp)) if !exp.starts_with('-') => {
                        format!("{mantissa}e+{exp}")
                    }
                    _ => text,
                }
            }
            // Plain notation, the shortest digits that read back, grouped;
            // the standard library never writes an exponent here.
            Spec::Group => {
                let sign = if x < 0.0 { "-" } else { "" };
                let plain = format!("{}", x.abs());
                match plain.split_once('.') {
                    Some((int, frac)) => format!("{sign}{}.{frac}", group(int)),
                    None => format!("{sign}{}", group(&plain)),
                }
            }
            _ => format_real(x),
        }
    }

    /// The text of a canonical `date` (`YYYY-MM-DD`) under a pattern.
    pub fn write_date(&self, date: &str) -> String {
        self.write_temporal(date)
    }

    /// The text of a canonical `instant` (`YYYY-MM-DDTHH:MM:SS.sssZ`)
    /// under a pattern.  `%z` writes `Z`: the instant is held in UTC.
    pub fn write_instant(&self, instant: &str) -> String {
        self.write_temporal(instant)
    }

    /// The text of a canonical `datetime` (`YYYY-MM-DDTHH:MM:SS.sss`)
    /// under a pattern.
    pub fn write_datetime(&self, datetime: &str) -> String {
        self.write_temporal(datetime)
    }

    fn write_temporal(&self, canonical: &str) -> String {
        let Spec::Pattern(pattern) = self else {
            return canonical.to_string();
        };
        let field = |from: usize, to: usize| canonical.get(from..to).unwrap_or("");
        let unpadded = |s: &str| {
            s.strip_prefix('0')
                .filter(|r| !r.is_empty())
                .unwrap_or(s)
                .to_string()
        };
        let month = || field(5, 7).parse::<usize>().unwrap_or(1).clamp(1, 12) - 1;
        let mut out = String::new();
        for d in pattern {
            match d {
                Directive::Literal(s) => out.push_str(s),
                Directive::Year => out.push_str(field(0, 4)),
                Directive::ShortYear => out.push_str(field(2, 4)),
                Directive::Month { padded: true } => out.push_str(field(5, 7)),
                Directive::Month { padded: false } => out.push_str(&unpadded(field(5, 7))),
                Directive::Day { padded: true } => out.push_str(field(8, 10)),
                Directive::Day { padded: false } => out.push_str(&unpadded(field(8, 10))),
                Directive::Hour { padded: true } => out.push_str(field(11, 13)),
                Directive::Hour { padded: false } => out.push_str(&unpadded(field(11, 13))),
                Directive::Minute => out.push_str(field(14, 16)),
                Directive::Second => out.push_str(field(17, 19)),
                Directive::Millis => out.push_str(field(20, 23)),
                Directive::Offset => out.push('Z'),
                Directive::MonthAbbr => out.push_str(&MONTHS[month()][..3]),
                Directive::MonthName => out.push_str(MONTHS[month()]),
            }
        }
        out
    }

    /// The `int` a whole text is under this spec (ADR 0068 decision 2):
    /// exactly the texts [`Spec::write_int`] writes, one per value.
    pub fn read_int(&self, s: &str) -> Option<i64> {
        match self {
            Spec::Canonical => parse_int(s).ok(),
            Spec::Sign => match s.strip_prefix('+') {
                Some(rest) if !rest.starts_with(['+', '-']) => parse_int(rest).ok(),
                Some(_) => None,
                None => s.starts_with('-').then(|| parse_int(s).ok())?,
            },
            Spec::Width(w) => padded(s, *w).and_then(|t| parse_int(t).ok()),
            Spec::ZeroPad(w) => {
                let (neg, digits) = signed(s);
                let ok = digits.len() >= *w
                    && digits.bytes().all(|b| b.is_ascii_digit())
                    && (digits.len() == *w || !digits.starts_with('0'))
                    && !(neg && digits.bytes().all(|b| b == b'0'));
                ok.then(|| s.parse().ok())?
            }
            Spec::Group => {
                grouped(signed(s).1)?;
                parse_int(&s.replace(',', "")).ok()
            }
            _ => None,
        }
    }

    /// The `real` a whole text is under this spec: the texts
    /// [`Spec::write_real`] writes, and the other spellings of the `{}`
    /// grammar that the spec's shape allows (`1.50`, `.5`).
    pub fn read_real(&self, s: &str) -> Option<f64> {
        let (_, body) = signed(s);
        let ok = match self {
            Spec::Canonical => true,
            Spec::Sign => match s.strip_prefix('+') {
                Some(rest) => !rest.starts_with(['+', '-']),
                None => s.starts_with('-'),
            },
            Spec::Width(w) => return padded(s, *w).and_then(|t| parse_real(t).ok()),
            Spec::Fixed(n) => {
                !body.contains(['e', 'E'])
                    && match body.split_once('.') {
                        Some((_, frac)) => *n > 0 && frac.len() == *n,
                        None => *n == 0,
                    }
            }
            Spec::Sci(n) => body.split_once('e').is_some_and(|(mantissa, exp)| {
                let m = mantissa.as_bytes();
                let shape = if *n == 0 {
                    m.len() == 1
                } else {
                    m.len() == n + 2 && m[1] == b'.'
                };
                let e = exp.as_bytes();
                shape
                    && m[0].is_ascii_digit()
                    && matches!(e.first(), Some(b'+' | b'-'))
                    && e.len() > 1
            }),
            Spec::Group => {
                let (int, frac) = match body.split_once('.') {
                    Some((int, frac)) => (int, Some(frac)),
                    None => (body, None),
                };
                let int_ok = if int.is_empty() {
                    frac.is_some_and(|f| !f.is_empty())
                } else {
                    grouped(int).is_some()
                };
                let frac_ok = frac.is_none_or(|f| f.bytes().all(|b| b.is_ascii_digit()));
                if !(int_ok && frac_ok) {
                    return None;
                }
                return parse_real(&s.replace(',', "")).ok();
            }
            _ => false,
        };
        // Only `{:+}` writes a `+`, and the scalar grammar has none.
        let text = match self {
            Spec::Sign => s.strip_prefix('+').unwrap_or(s),
            _ => s,
        };
        ok.then(|| parse_real(text).ok())?
    }

    /// The canonical `date` (`YYYY-MM-DD`) a whole text is under this
    /// spec: the scalar grammar's for `{}`, the pattern's otherwise.
    pub fn read_date(&self, s: &str) -> Option<String> {
        match self {
            Spec::Canonical => validate_date(s).ok().map(|()| s.to_string()),
            Spec::Pattern(p) => {
                let f = read_fields(p, s)?;
                let date = format!("{:04}-{:02}-{:02}", f.year()?, f.month?, f.day?);
                validate_date(&date).ok().map(|()| date)
            }
            _ => None,
        }
    }

    /// The canonical `datetime` a whole text is under this spec.  Absent
    /// seconds and milliseconds read as zero.
    pub fn read_datetime(&self, s: &str) -> Option<String> {
        match self {
            Spec::Canonical => normalize_datetime(s).ok(),
            Spec::Pattern(p) => {
                let f = read_fields(p, s)?;
                let text = format!(
                    "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
                    f.year()?,
                    f.month?,
                    f.day?,
                    f.hour?,
                    f.minute?,
                    f.second.unwrap_or(0),
                    f.millis.unwrap_or(0),
                );
                normalize_datetime(&text).ok()
            }
            _ => None,
        }
    }

    /// The canonical `instant` a whole text is under this spec.  Absent
    /// seconds and milliseconds read as zero.
    pub fn read_instant(&self, s: &str) -> Option<String> {
        match self {
            Spec::Canonical => normalize_instant(s).ok(),
            Spec::Pattern(p) => {
                let f = read_fields(p, s)?;
                let text = format!(
                    "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}",
                    f.year()?,
                    f.month?,
                    f.day?,
                    f.hour?,
                    f.minute?,
                    f.second.unwrap_or(0),
                    f.millis.unwrap_or(0),
                    f.offset?
                );
                normalize_instant(&text).ok()
            }
            _ => None,
        }
    }
}

/// The fields a pattern reads, each at most once or twice in agreement.
#[derive(Default)]
struct Fields {
    year: Option<u32>,
    /// The two digits of `%y`.
    short_year: Option<u32>,
    month: Option<u32>,
    day: Option<u32>,
    hour: Option<u32>,
    minute: Option<u32>,
    second: Option<u32>,
    millis: Option<u32>,
    offset: Option<String>,
}

impl Fields {
    /// The year: `%Y`'s, which `%y` must agree with in its last two digits,
    /// or `%y`'s by the POSIX pivot (ADR 0073), `00`-`68` in 2000-2068 and
    /// `69`-`99` in 1969-1999.
    fn year(&self) -> Option<u32> {
        match (self.year, self.short_year) {
            (Some(y), Some(yy)) => (y % 100 == yy).then_some(y),
            (Some(y), None) => Some(y),
            (None, Some(yy)) => Some(if yy <= 68 { 2000 + yy } else { 1900 + yy }),
            (None, None) => None,
        }
    }
}

/// Set a field, or check it agrees with what an earlier directive read.
fn set<T: PartialEq>(slot: &mut Option<T>, value: T) -> Option<()> {
    match slot {
        Some(old) if *old != value => None,
        _ => {
            *slot = Some(value);
            Some(())
        }
    }
}

/// Read a whole text against a pattern's directives, left to right.  The
/// range of each field is left to the date and instant validators.
fn read_fields(pattern: &[Directive], s: &str) -> Option<Fields> {
    let mut f = Fields::default();
    let mut rest = s;
    // Exactly `n` digits.
    let fixed = |rest: &mut &str, n: usize| -> Option<u32> {
        let head = rest
            .get(..n)
            .filter(|h| h.bytes().all(|b| b.is_ascii_digit()))?;
        *rest = &rest[n..];
        head.parse().ok()
    };
    // One digit, or two with no leading zero.
    let unpadded = |rest: &mut &str| -> Option<u32> {
        let b = rest.as_bytes();
        let n = match (b.first(), b.get(1)) {
            (Some(c1), Some(c2)) if *c1 != b'0' && c1.is_ascii_digit() && c2.is_ascii_digit() => 2,
            (Some(c1), _) if c1.is_ascii_digit() => 1,
            _ => return None,
        };
        let v = rest[..n].parse().ok();
        *rest = &rest[n..];
        v
    };
    for d in pattern {
        match d {
            Directive::Literal(lit) => rest = rest.strip_prefix(lit.as_str())?,
            Directive::Year => set(&mut f.year, fixed(&mut rest, 4)?)?,
            Directive::ShortYear => set(&mut f.short_year, fixed(&mut rest, 2)?)?,
            Directive::Month { padded: true } => set(&mut f.month, fixed(&mut rest, 2)?)?,
            Directive::Month { padded: false } => set(&mut f.month, unpadded(&mut rest)?)?,
            Directive::Day { padded: true } => set(&mut f.day, fixed(&mut rest, 2)?)?,
            Directive::Day { padded: false } => set(&mut f.day, unpadded(&mut rest)?)?,
            Directive::Hour { padded: true } => set(&mut f.hour, fixed(&mut rest, 2)?)?,
            Directive::Hour { padded: false } => set(&mut f.hour, unpadded(&mut rest)?)?,
            Directive::Minute => set(&mut f.minute, fixed(&mut rest, 2)?)?,
            Directive::Second => set(&mut f.second, fixed(&mut rest, 2)?)?,
            Directive::Millis => set(&mut f.millis, fixed(&mut rest, 3)?)?,
            Directive::Offset => {
                let n = if rest.starts_with('Z') { 1 } else { 6 };
                let off = rest.get(..n)?;
                let b = off.as_bytes();
                let ok = n == 1
                    || (matches!(b[0], b'+' | b'-')
                        && b[1..3].iter().all(u8::is_ascii_digit)
                        && b[3] == b':'
                        && b[4..6].iter().all(u8::is_ascii_digit));
                if !ok {
                    return None;
                }
                set(&mut f.offset, off.to_string())?;
                rest = &rest[n..];
            }
            Directive::MonthAbbr | Directive::MonthName => {
                let (i, name) = MONTHS.iter().enumerate().find_map(|(i, m)| {
                    let name = if *d == Directive::MonthAbbr {
                        &m[..3]
                    } else {
                        m
                    };
                    rest.starts_with(name).then_some((i, name))
                })?;
                set(&mut f.month, i as u32 + 1)?;
                rest = &rest[name.len()..];
            }
        }
    }
    rest.is_empty().then_some(f)
}

/// The optional `-` of a number, and what follows it.
fn signed(s: &str) -> (bool, &str) {
    match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    }
}

/// The text after exactly the spaces `{:N}` writes before it: as many as
/// bring the whole to `w` characters, or none when it is already wider.
fn padded(s: &str, w: usize) -> Option<&str> {
    let t = s.trim_start_matches(' ');
    (s.len() - t.len() == w.saturating_sub(t.chars().count())).then_some(t)
}

/// The integer digits `{:,}` reads: digits with no comma at all, as `{}`
/// spells them, or comma groups of three after a first group of one to
/// three digits with no leading zero.  The digits, or `None` when `s` is
/// neither.
fn grouped(s: &str) -> Option<String> {
    // Reading is lenient about whether a number is grouped, never about
    // how: `1234` is read, `1,23` is not.
    if !s.contains(',') {
        let ok = !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_digit())
            && (s == "0" || !s.starts_with('0'));
        return ok.then(|| s.to_string());
    }
    let mut groups = s.split(',');
    let first = groups.next()?;
    let ok_first = (1..=3).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_digit())
        && (first == "0" || !first.starts_with('0'));
    if !ok_first {
        return None;
    }
    let mut digits = first.to_string();
    for g in groups {
        if first == "0" || g.len() != 3 || !g.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.push_str(g);
    }
    Some(digits)
}

/// Write digits in comma groups of three, from the right.
fn group(digits: &str) -> String {
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// English month names, fixed: never a locale's.
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// `-0.00` and `-0.00e+0` lose their sign.
fn unsigned_zero(text: String) -> String {
    match text.strip_prefix('-') {
        Some(rest)
            if rest
                .split('e')
                .next()
                .is_some_and(|m| m.chars().all(|c| c == '0' || c == '.')) =>
        {
            rest.to_string()
        }
        _ => text,
    }
}

/// A number spec, without regard to type: `+`, `N`, `0N`, `.Nf`, `.Ne`,
/// `,`.
fn number_spec(raw: &str) -> Option<Spec> {
    match raw {
        "+" => return Some(Spec::Sign),
        "," => return Some(Spec::Group),
        _ => {}
    }
    if let Some(rest) = raw.strip_prefix('.') {
        let (digits, last) = rest.split_at(rest.len().checked_sub(1)?);
        let n = count(digits)?;
        return match last {
            "f" => Some(Spec::Fixed(n)),
            "e" => Some(Spec::Sci(n)),
            _ => None,
        };
    }
    if let Some(digits) = raw.strip_prefix('0') {
        return count(digits).filter(|&n| n > 0).map(Spec::ZeroPad);
    }
    count(raw).filter(|&n| n > 0).map(Spec::Width)
}

/// A count written in decimal digits with no leading zero, at most 3 digits
/// so that no spec asks for an absurd text.
fn count(s: &str) -> Option<usize> {
    let ok = !s.is_empty()
        && s.len() <= 3
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'));
    ok.then(|| s.parse().expect("digits"))
}

/// A `date` or `instant` pattern: directives and literal text.
fn pattern(raw: &str) -> Result<Vec<Directive>, String> {
    let mut out: Vec<Directive> = Vec::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            match out.last_mut() {
                Some(Directive::Literal(s)) => s.push(c),
                _ => out.push(Directive::Literal(c.to_string())),
            }
            continue;
        }
        let d = match (chars.next(), chars.clone().next()) {
            (Some('Y'), _) => Directive::Year,
            (Some('y'), _) => Directive::ShortYear,
            (Some('m'), _) => Directive::Month { padded: true },
            (Some('d'), _) => Directive::Day { padded: true },
            (Some('H'), _) => Directive::Hour { padded: true },
            (Some('M'), _) => Directive::Minute,
            (Some('S'), _) => Directive::Second,
            (Some('L'), _) => Directive::Millis,
            (Some('z'), _) => Directive::Offset,
            (Some('b'), _) => Directive::MonthAbbr,
            (Some('B'), _) => Directive::MonthName,
            (Some('-'), Some(next @ ('m' | 'd' | 'H'))) => {
                chars.next();
                match next {
                    'm' => Directive::Month { padded: false },
                    'd' => Directive::Day { padded: false },
                    _ => Directive::Hour { padded: false },
                }
            }
            (Some(other), _) => {
                return Err(format!(
                    "`%{other}` is not a pattern directive; the directives are \
                     `%Y`, `%y`, `%m`, `%d`, `%H`, `%M`, `%S`, `%-m`, `%-d`, `%-H`, \
                     `%L`, `%z`, `%b`, and `%B`"
                ));
            }
            (None, _) => return Err("a pattern ends with a lone `%`".into()),
        };
        out.push(d);
    }
    Ok(out)
}

/// How a directive is written, for a diagnostic.
fn spelling(d: &Directive) -> &'static str {
    match d {
        Directive::Hour { padded: true } => "%H",
        Directive::Hour { padded: false } => "%-H",
        Directive::Month { padded: false } => "%-m",
        Directive::Day { padded: false } => "%-d",
        Directive::Minute => "%M",
        Directive::Second => "%S",
        Directive::Millis => "%L",
        Directive::Offset => "%z",
        _ => "the directive",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(raw: &str, kind: Kind) -> Spec {
        Spec::parse(Some(raw), kind).unwrap_or_else(|e| panic!("{raw}: {e}"))
    }

    #[test]
    fn a_template_has_placeholders_between_literal_text() {
        for (src, literals, holes) in [
            ("{}", vec!["", ""], vec![(None, None)]),
            (
                "fare: {:.2f} USD",
                vec!["fare: ", " USD"],
                vec![(None, Some(".2f"))],
            ),
            ("{{{}}}", vec!["{", "}"], vec![(None, None)]),
            ("{{x}} {:%Y}", vec!["{x} ", ""], vec![(None, Some("%Y"))]),
            (
                "{.city}, {.temp:.1f} C",
                vec!["", ", ", " C"],
                vec![(Some("city"), None), (Some("temp"), Some(".1f"))],
            ),
            (
                "at {.t:%H:%M%z}",
                vec!["at ", ""],
                vec![(Some("t"), Some("%H:%M%z"))],
            ),
        ] {
            let t = Template::parse(src).unwrap_or_else(|e| panic!("{src}: {e}"));
            assert_eq!(t.literals, literals, "{src}");
            let got: Vec<_> = t
                .holes
                .iter()
                .map(|p| (p.field.as_deref(), p.spec.as_deref()))
                .collect();
            assert_eq!(got, holes, "{src}");
        }
    }

    #[test]
    fn a_template_outside_the_grammar_is_rejected() {
        for (src, needle) in [
            ("no placeholder", "no placeholder"),
            ("{}{}", "2 placeholders"),
            ("{} and {}", "2 placeholders"),
            ("{.a} and {}", "mixes"),
            ("{:+} and {.a}", "mixes"),
            ("{.a}{.b}", "adjacent"),
            ("{.a:+}{.b} x", "adjacent"),
            ("{.a} and {.a:+}", "occurs twice"),
            ("{.}", "does not name a field"),
            ("{.a.b}", "does not name a field"),
            ("{.1a}", "does not name a field"),
            ("{.a:}", "empty spec"),
            ("{x}", "not a placeholder"),
            ("{:}", "empty spec"),
            ("{", "unclosed"),
            ("{:{}", "unclosed"),
            ("a } b {}", "lone `}`"),
        ] {
            let e = Template::parse(src).expect_err(src);
            assert!(e.contains(needle), "{src}: {e}");
        }
    }

    #[test]
    fn a_spec_that_does_not_fit_its_type_is_rejected() {
        for (raw, kind, needle) in [
            (".2f", Kind::Int, "`cast[real]`"),
            (".2e", Kind::Int, "`cast[real]`"),
            ("03", Kind::Real, "pads an `int`"),
            ("x", Kind::Int, "does not fit"),
            (".f", Kind::Real, "does not fit"),
            (".2g", Kind::Real, "does not fit"),
            ("0", Kind::Int, "does not fit"),
            ("-5", Kind::Int, "does not fit"),
            ("+5", Kind::Int, "does not fit"),
            (".02f", Kind::Real, "does not fit"),
            ("1000", Kind::Real, "does not fit"),
            ("+", Kind::Text, "takes no spec"),
            ("5", Kind::Enum, "takes no spec"),
            ("+", Kind::Bool, "takes no spec"),
            ("%Y-%m-%d %H", Kind::Date, "calendar.date_of"),
            ("%Y-%m-%d %H:%M%z", Kind::DateTime, "read an `instant`"),
            ("%Y-%m-%d %z", Kind::Date, "no time of day"),
            ("%Y-%m-%dT%H:%M", Kind::Instant, "needs `%z`"),
            ("%Y-%q", Kind::Date, "not a pattern directive"),
            ("%-Y", Kind::Date, "not a pattern directive"),
            ("%Y%", Kind::Instant, "lone `%`"),
        ] {
            let e = Spec::parse(Some(raw), kind).expect_err(raw);
            assert!(e.contains(needle), "{raw}: {e}");
        }
    }

    #[test]
    fn an_int_spec_writes_its_text() {
        for (raw, n, expected) in [
            ("+", 5, "+5"),
            ("+", 0, "+0"),
            ("+", -5, "-5"),
            ("4", 42, "  42"),
            ("4", -42, " -42"),
            ("1", 12345, "12345"),
            ("03", 7, "007"),
            ("03", -7, "-007"),
            // Wider than the padding, every digit is kept.
            ("02", 12345, "12345"),
            ("03", i64::MIN, "-9223372036854775808"),
        ] {
            assert_eq!(spec(raw, Kind::Int).write_int(n), expected, "{raw} {n}");
        }
        assert_eq!(Spec::Canonical.write_int(-3), "-3");
    }

    #[test]
    fn a_real_spec_writes_its_text() {
        for (raw, x, expected) in [
            ("+", 1.5, "+1.5"),
            ("+", -1.5, "-1.5"),
            ("+", 0.0, "+0"),
            ("+", -0.0, "+0"),
            ("+", 1e-7, "+1e-7"),
            ("6", 1.5, "   1.5"),
            ("2", 100.25, "100.25"),
            (".2f", 1.23456, "1.23"),
            (".2f", 12.0, "12.00"),
            (".0f", 2.5, "2"),
            (".0f", 3.5, "4"),
            // Correctly rounded from the binary value, ties to even: 0.125
            // is a tie, 2.675 is just below one.
            (".2f", 0.125, "0.12"),
            (".2f", 0.375, "0.38"),
            (".2f", 2.675, "2.67"),
            (".2f", -1.005, "-1.00"),
            (".2f", -0.001, "0.00"),
            (".2f", -0.0, "0.00"),
            (".1f", 1e21, "1000000000000000000000.0"),
            (".2e", 12345.678, "1.23e+4"),
            (".2e", 0.000123, "1.23e-4"),
            (".0e", 5.0, "5e+0"),
            (".3e", -2.5e30, "-2.500e+30"),
            (".2e", 0.0, "0.00e+0"),
            (".2e", -0.0, "0.00e+0"),
        ] {
            assert_eq!(spec(raw, Kind::Real).write_real(x), expected, "{raw} {x}");
        }
        assert_eq!(Spec::Canonical.write_real(-0.0), "0");
    }

    #[test]
    fn a_pattern_writes_its_text() {
        for (raw, date, expected) in [
            ("%Y-%m-%d", "2026-03-07", "2026-03-07"),
            ("%d/%m/%Y", "2026-03-07", "07/03/2026"),
            ("%-d/%-m/%Y", "2026-03-07", "7/3/2026"),
            ("%-d/%-m/%Y", "2026-12-17", "17/12/2026"),
            ("%b %-d, %Y", "2026-09-04", "Sep 4, 2026"),
            ("%-d %B %Y", "2026-01-31", "31 January 2026"),
            ("%B %d %Y", "2026-05-01", "May 01 2026"),
            // Part of a date, and the last two digits of any year.
            ("%Y-%m", "2026-03-07", "2026-03"),
            ("%b %Y", "2026-03-07", "Mar 2026"),
            ("%d/%m/%y", "1905-03-07", "07/03/05"),
            ("%d/%m/%y", "2005-03-07", "07/03/05"),
        ] {
            assert_eq!(spec(raw, Kind::Date).write_date(date), expected, "{raw}");
        }
        let dt = "2026-03-14T09:06:53.021";
        for (raw, expected) in [
            ("%H:%M", "09:06"),
            ("%-H:%M:%S.%L", "9:06:53.021"),
            ("%d.%m.%y %H:%M", "14.03.26 09:06"),
        ] {
            assert_eq!(
                spec(raw, Kind::DateTime).write_datetime(dt),
                expected,
                "{raw}"
            );
        }
        let t = "2026-07-31T08:07:31.221Z";
        for (raw, expected) in [
            ("%Y-%m-%d %H:%M:%S%z", "2026-07-31 08:07:31Z"),
            ("%Y-%m-%dT%H:%M:%S.%L%z", "2026-07-31T08:07:31.221Z"),
            ("%-H:%M %z", "8:07 Z"),
            ("%d %b %Y %H:%M%z", "31 Jul 2026 08:07Z"),
        ] {
            assert_eq!(spec(raw, Kind::Instant).write_instant(t), expected, "{raw}");
        }
        // `%-H` keeps the hour zero.
        let midnight = "2026-07-31T00:00:00.000Z";
        assert_eq!(spec("%-H%z", Kind::Instant).write_instant(midnight), "0Z");
    }

    #[test]
    fn grouping_writes_comma_groups_of_three() {
        for (n, expected) in [
            (0, "0"),
            (999, "999"),
            (1000, "1,000"),
            (-5_350_380, "-5,350,380"),
            (i64::MIN, "-9,223,372,036,854,775,808"),
        ] {
            assert_eq!(spec(",", Kind::Int).write_int(n), expected, "{n}");
        }
        for (x, expected) in [
            (1234.5, "1,234.5"),
            (-0.25, "-0.25"),
            (-0.0, "0"),
            (1e-7, "0.0000001"),
            (1e21, "1,000,000,000,000,000,000,000"),
        ] {
            assert_eq!(spec(",", Kind::Real).write_real(x), expected, "{x}");
        }
    }

    #[test]
    fn an_int_spec_reads_exactly_what_it_writes() {
        for (raw, text, expected) in [
            ("+", "+5", Some(5)),
            ("+", "+0", Some(0)),
            ("+", "-5", Some(-5)),
            ("+", "5", None),
            ("+", "-0", None),
            ("+", "+-5", None),
            ("4", "  42", Some(42)),
            ("4", " -42", Some(-42)),
            ("1", "12345", Some(12345)),
            ("4", "42", None),
            ("4", "   42", None),
            ("03", "007", Some(7)),
            ("03", "-007", Some(-7)),
            ("03", "12345", Some(12345)),
            ("03", "000", Some(0)),
            ("03", "07", None),
            ("03", "0123", None),
            ("03", "-000", None),
            (",", "5,350,380", Some(5_350_380)),
            (",", "-1,000", Some(-1000)),
            (",", "999", Some(999)),
            (",", "0", Some(0)),
            // Ungrouped digits are read; commas must group by three.
            (",", "1000", Some(1000)),
            (",", "5350380", Some(5_350_380)),
            (",", "-1234", Some(-1234)),
            (",", "01234", None),
            (",", "1,00", None),
            (",", "1,23", None),
            (",", "12,3456", None),
            (",", "1234,567", None),
            (",", "1,,000", None),
            (",", "1,000,", None),
            (",", "01,000", None),
            (",", "1,000.0", None),
            (",", "-0", None),
        ] {
            assert_eq!(
                spec(raw, Kind::Int).read_int(text),
                expected,
                "{raw} {text:?}"
            );
        }
        assert_eq!(Spec::Canonical.read_int("-3"), Some(-3));
        assert_eq!(Spec::Canonical.read_int("+3"), None);
    }

    #[test]
    fn a_real_spec_reads_its_language() {
        for (raw, text, expected) in [
            ("+", "+1.5", Some(1.5)),
            ("+", "+.5", Some(0.5)),
            ("+", "-5.", Some(-5.0)),
            ("+", "1.5", None),
            ("6", "   1.5", Some(1.5)),
            ("6", "  1.50", Some(1.5)),
            ("2", "100.25", Some(100.25)),
            ("6", "1.5", None),
            (".2f", "1.23", Some(1.23)),
            (".2f", ".50", Some(0.5)),
            (".2f", "-0.00", Some(0.0)),
            (".2f", "1.2", None),
            (".2f", "1.234", None),
            (".2f", "1.23e0", None),
            (".0f", "2", Some(2.0)),
            (".0f", "2.", None),
            (".2e", "1.23e+4", Some(12300.0)),
            (".2e", "1.23e-4", Some(0.000123)),
            (".0e", "5e+0", Some(5.0)),
            (".2e", "1.23e4", None),
            (".2e", "12.3e+4", None),
            (".2e", "1.23E+4", None),
            (",", "1,234.5", Some(1234.5)),
            (",", "-1,234.", Some(-1234.0)),
            (",", ".5", Some(0.5)),
            (",", "12", Some(12.0)),
            (",", "1234.5", Some(1234.5)),
            (",", "-12.5", Some(-12.5)),
            (",", "12,3456.5", None),
            (",", "1,23.5", None),
            (",", "1,234e5", None),
            (",", "1234e5", None),
            (",", ",5", None),
        ] {
            assert_eq!(
                spec(raw, Kind::Real).read_real(text),
                expected,
                "{raw} {text:?}"
            );
        }
        for (text, expected) in [(".5", Some(0.5)), ("5.", Some(5.0)), ("+5", None)] {
            assert_eq!(Spec::Canonical.read_real(text), expected, "{text:?}");
        }
    }

    #[test]
    fn a_pattern_reads_its_language() {
        for (raw, text, expected) in [
            ("%d/%m/%Y", "07/03/2026", Some("2026-03-07")),
            ("%-d/%-m/%Y", "7/3/2026", Some("2026-03-07")),
            ("%-d/%-m/%Y", "17/12/2026", Some("2026-12-17")),
            ("%b %-d, %Y", "Sep 4, 2026", Some("2026-09-04")),
            ("%-d %B %Y", "31 January 2026", Some("2026-01-31")),
            ("%B (%m) %d %Y", "May (05) 01 2026", Some("2026-05-01")),
            ("%B (%m) %d %Y", "May (06) 01 2026", None),
            ("%-d/%-m/%Y", "07/3/2026", None),
            ("%d/%m/%Y", "7/3/2026", None),
            ("%d/%m/%Y", "30/02/2026", None),
            ("%b %d %Y", "sep 04 2026", None),
            ("%Y-%m-%d", "2026-03-07 ", None),
            // `%y`: the POSIX pivot, 00-68 in the 2000s and 69-99 in the
            // 1900s.
            ("%d-%b-%y", "14-Mar-26", Some("2026-03-14")),
            ("%d-%b-%y", "14-Mar-68", Some("2068-03-14")),
            ("%d-%b-%y", "14-Mar-69", Some("1969-03-14")),
            ("%d-%b-%y", "14-Mar-00", Some("2000-03-14")),
            ("%d-%b-%y", "14-Mar-99", Some("1999-03-14")),
            ("%m/%d/%y", "02/29/00", Some("2000-02-29")),
            ("%m/%d/%y", "02/29/01", None),
            ("%d-%b-%y", "14-Mar-2026", None),
            ("%d-%b-%y", "14-Mar-6", None),
            // With `%Y` beside it, the two must agree.
            ("%Y (%y) %m %d", "1905 (05) 03 14", Some("1905-03-14")),
            ("%Y (%y) %m %d", "1905 (06) 03 14", None),
        ] {
            assert_eq!(
                spec(raw, Kind::Date).read_date(text).as_deref(),
                expected,
                "{raw} {text:?}"
            );
        }
        for (raw, text, expected) in [
            (
                "%Y-%m-%d %H:%M:%S",
                "2026-03-14 09:26:53",
                Some("2026-03-14T09:26:53.000"),
            ),
            (
                "%d/%m/%y %-H:%M",
                "14/03/26 9:26",
                Some("2026-03-14T09:26:00.000"),
            ),
            ("%Y-%m-%d %H:%M", "2026-03-14 24:00", None),
            ("%Y-%m-%d %H:%M", "2026-03-14 09:26Z", None),
        ] {
            assert_eq!(
                spec(raw, Kind::DateTime).read_datetime(text).as_deref(),
                expected,
                "{raw} {text:?}"
            );
        }
        assert_eq!(
            Spec::Canonical
                .read_datetime("2026-03-14 09:26:53")
                .as_deref(),
            Some("2026-03-14T09:26:53.000")
        );
        assert_eq!(Spec::Canonical.read_datetime("2026-03-14T09:26:53Z"), None);
        for (raw, text, expected) in [
            (
                "%Y-%m-%d %H:%M:%S%z",
                "2026-07-31 10:07:31+02:00",
                Some("2026-07-31T08:07:31.000Z"),
            ),
            (
                "%d/%m/%Y %-H:%M%z",
                "31/07/2026 8:07Z",
                Some("2026-07-31T08:07:00.000Z"),
            ),
            (
                "%Y-%m-%dT%H:%M:%S.%L%z",
                "2026-07-31T08:07:31.221Z",
                Some("2026-07-31T08:07:31.221Z"),
            ),
            ("%Y-%m-%d %H:%M%z", "2026-07-31 24:00Z", None),
            ("%Y-%m-%d %H:%M%z", "2026-07-31 08:07+0200", None),
        ] {
            assert_eq!(
                spec(raw, Kind::Instant).read_instant(text).as_deref(),
                expected,
                "{raw} {text:?}"
            );
        }
    }

    #[test]
    fn the_pass_takes_the_longest_prefix_or_the_text_up_to_the_literal() {
        let int = |s: &str| parse_int(s).is_ok();
        let real = |s: &str| parse_real(s).is_ok();
        for (template, text, kind, expected) in [
            ("{} km", "12 km", Kind::Int, Some("12")),
            ("#{}", "#7", Kind::Int, Some("7")),
            ("{} km", "12  km", Kind::Int, None),
            ("{}e5", "1e5", Kind::Real, None),
            ("{} USD", "12.5 USD", Kind::Real, Some("12.5")),
            ("({})", "(5.)", Kind::Real, Some("5.")),
            ("{} km", "a km", Kind::Text, Some("a")),
            ("{} km", "a km km", Kind::Text, None),
            ("{}", "", Kind::Text, Some("")),
            ("[{}]", "[ok]", Kind::Enum, Some("ok")),
        ] {
            let t = Template::parse(template).expect("valid");
            let member = if kind == Kind::Real { real } else { int };
            let text_like = matches!(kind, Kind::Text | Kind::Enum);
            let got = t.scan(text, |_| text_like, |_, x| text_like || member(x));
            assert_eq!(got.first().copied(), expected, "{template} {text:?}");
        }
    }

    #[test]
    fn the_pass_confirms_a_prefix_of_the_fields() {
        // Each field is read by its own kind; the pass stops at its first
        // mismatch, and a field counts once the literal after it matched.
        let int = |s: &str| parse_int(s).is_ok();
        let real = |s: &str| parse_real(s).is_ok();
        for (template, kinds, text, expected) in [
            ("{.a} {.b}", [Kind::Int, Kind::Int], "1 2", vec!["1", "2"]),
            (
                "{.a} {.b}",
                [Kind::Int, Kind::Int],
                "1 2 and more",
                vec!["1"],
            ),
            (
                "{.p} USD x {.q}",
                [Kind::Real, Kind::Int],
                "12 EUR x 3",
                vec![],
            ),
            (
                "{.p} USD x {.q}",
                [Kind::Real, Kind::Int],
                "12.5 USD x 3",
                vec!["12.5", "3"],
            ),
            (
                "{.p} USD x {.q}",
                [Kind::Real, Kind::Int],
                "12.5 USD x ",
                vec!["12.5"],
            ),
            // A `text` field ends at the first occurrence of its literal.
            (
                "{.name}: {.n}",
                [Kind::Text, Kind::Int],
                "a: b: 3",
                vec!["a"],
            ),
            (
                "{.name}: {.n}",
                [Kind::Text, Kind::Int],
                "pump: 3",
                vec!["pump", "3"],
            ),
            // The longest prefix in the language, then the literal.
            (
                "<{.a}|{.b}>",
                [Kind::Real, Kind::Text],
                "<1e5|x>",
                vec!["1e5", "x"],
            ),
            ("<{.a}|{.b}>", [Kind::Real, Kind::Text], "<1e|x>", vec![]),
            (
                "[{.a}] [{.b}]",
                [Kind::Text, Kind::Text],
                "[] []",
                vec!["", ""],
            ),
        ] {
            let t = Template::parse(template).expect("valid");
            let text_like = |i: usize| matches!(kinds[i], Kind::Text | Kind::Enum);
            let member = |i: usize, x: &str| match kinds[i] {
                Kind::Int => int(x),
                Kind::Real => real(x),
                _ => true,
            };
            assert_eq!(
                t.scan(text, text_like, member),
                expected,
                "{template} {text:?}"
            );
        }
    }

    #[test]
    fn parse_rejects_a_template_it_could_not_read_back() {
        for (template, kind, needle) in [
            ("{}5", Kind::Int, "starts with `5`"),
            ("{:03}1", Kind::Int, "starts with `1`"),
            ("{:,},5", Kind::Int, "starts with `,5`"),
            ("{}.", Kind::Real, "starts with `.`"),
            ("{:+}e5", Kind::Real, "starts with `e5`"),
            ("{:6}E-", Kind::Real, "starts with `E-`"),
            ("{:.2f}0", Kind::Real, "starts with `0`"),
            ("{:,}.x", Kind::Real, "starts with `.x`"),
            ("{:%Y-%m-%-d}1", Kind::Date, "starts with `1`"),
            ("{:%-d%m%Y}", Kind::Date, "where `%-d` ends"),
            ("{:%-d1%m%Y}", Kind::Date, "where `%-d` ends"),
            ("{:%H:%M%z}", Kind::Instant, "which one it is"),
            ("{:%Y-%m-%d %H%z}", Kind::Instant, "which one it is"),
            // A pattern for `parse` names the whole value; `format` may
            // write part of it.
            ("{:%Y-%m}", Kind::Date, "which date it is"),
            ("{:%b %y}", Kind::Date, "which date it is"),
            ("{:%Y-%m-%d %H}", Kind::DateTime, "which one it is"),
            ("{:%H:%M}", Kind::DateTime, "which one it is"),
            ("{:%m%-d%y}", Kind::Date, "where `%-d` ends"),
            // Each named placeholder is checked against the literal after it.
            ("{.a}5 and {.b}", Kind::Int, "starts with `5 `"),
            ("{.a} and {.b}.", Kind::Real, "starts with `.`"),
            ("{.a}.{.b}", Kind::Real, "starts with `.`"),
            ("{.a}e{.b}", Kind::Real, "starts with `e`"),
            ("{.a:,},{.b}", Kind::Int, "starts with `,`"),
            ("{.a} - {.b:%H:%M%z}", Kind::Instant, "which one it is"),
        ] {
            let e = check_all(template, kind).expect_err(template);
            assert!(e.contains(needle), "{template}: {e}");
        }
        for (template, kind) in [
            ("{}.", Kind::Int),
            ("{} km.", Kind::Real),
            ("{:.2f}.", Kind::Real),
            ("{}EUR", Kind::Real),
            ("{}5", Kind::Text),
            ("{:%-d %B %Y}", Kind::Date),
            ("{:%Y-%m-%d %H:%M%z}", Kind::Instant),
            ("{.a}/{.b}", Kind::Int),
            ("{.a},{.b}", Kind::Int),
            ("{.a:,}, {.b}", Kind::Int),
            ("{.a} x {.b} USD", Kind::Real),
        ] {
            assert_eq!(check_all(template, kind), Ok(()), "{template}");
        }
    }

    /// `parse`'s rules for every placeholder of `template`, each of `kind`.
    fn check_all(template: &str, kind: Kind) -> Result<(), String> {
        let t = Template::parse(template).expect("valid");
        for (i, p) in t.holes.iter().enumerate() {
            let s = Spec::parse(p.spec.as_deref(), kind).expect("fits");
            t.check_parse(i, &s, kind)?;
        }
        Ok(())
    }

    #[test]
    fn a_filled_template_is_nfc() {
        let t = Template::parse("cafe{}").expect("valid");
        // A combining acute after the literal `e` composes into `é`.
        assert_eq!(t.fill(&["\u{301}".to_string()]), "caf\u{e9}");
    }
}

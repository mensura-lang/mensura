//! The templates of `format`: their grammar, their specs, and the text
//! each spec writes (ADR 0057 decisions 1, 5, and 7).
//!
//! A template is checked once, when the program is, and read again by the
//! evaluator; both use [`Template::parse`] and [`Spec::parse`].  Only the
//! anonymous form is here: one `{}` or `{:spec}`.  The canonical text that
//! `{}` writes is [`crate::scalar`]'s, and the runtime supplies it.
//!
//! Nothing here reads a locale.  Month names are English and fixed.

use crate::scalar::format_real;

/// A template with one anonymous placeholder: the literal text before it,
/// its spec as written (`None` for `{}`), and the literal text after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub before: String,
    pub spec: Option<String>,
    pub after: String,
}

impl Template {
    /// Read a template.  `{{` and `}}` are literal braces; any other brace
    /// opens or closes the one placeholder.
    pub fn parse(src: &str) -> Result<Template, String> {
        let mut pieces: Vec<String> = vec![String::new()];
        let mut specs: Vec<Option<String>> = Vec::new();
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
        match specs.len() {
            0 => Err("the template has no placeholder; a text with none is a \
                      string literal, written without `format`"
                .into()),
            1 => {
                let after = pieces.pop().expect("two pieces");
                let before = pieces.pop().expect("two pieces");
                Ok(Template {
                    before,
                    spec: specs.pop().expect("one spec"),
                    after,
                })
            }
            n => Err(format!(
                "the template has {n} placeholders; an anonymous placeholder \
                 `{{}}` stands alone, and naming several is not yet supported"
            )),
        }
    }

    /// The text of the template with `value` in its placeholder.  Each
    /// piece is NFC, but a joint may not be, so the whole is renormalized.
    pub fn fill(&self, value: &str) -> String {
        crate::unicode::to_nfc(&format!("{}{value}{}", self.before, self.after))
    }
}

/// The spec of one placeholder's contents: `None` for `{}`.
fn placeholder_spec(inner: &str) -> Result<Option<String>, String> {
    if inner.is_empty() {
        return Ok(None);
    }
    if let Some(spec) = inner.strip_prefix(':') {
        if spec.is_empty() {
            return Err("an empty spec; write `{}` for the canonical text".into());
        }
        return Ok(Some(spec.to_string()));
    }
    if inner.starts_with('.') {
        return Err(format!(
            "named placeholders such as `{{{inner}}}` are not yet supported; \
             write one `{{}}` or `{{:spec}}`"
        ));
    }
    Err(format!(
        "`{{{inner}}}` is not a placeholder: write `{{}}` or `{{:spec}}`, and \
         `{{{{` for a literal brace"
    ))
}

/// The type a placeholder takes, as far as its spec cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Real,
    Bool,
    Date,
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
    /// A `date` or `instant` pattern.
    Pattern(Vec<Directive>),
}

/// One piece of a `date` or `instant` pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Directive {
    Literal(String),
    /// `%Y`
    Year,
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
    fn is_month(&self) -> bool {
        matches!(
            self,
            Directive::Month { .. } | Directive::MonthAbbr | Directive::MonthName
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
                Some(spec @ (Spec::Sign | Spec::Width(_) | Spec::ZeroPad(_))) => Ok(spec),
                Some(Spec::Fixed(_) | Spec::Sci(_)) => Err(format!(
                    "`{{:{raw}}}` formats a `real`, not {what}; convert it with \
                     `cast[real]` first"
                )),
                _ => Err(format!(
                    "`{{:{raw}}}` does not fit {what}; its specs are `{{:+}}`, \
                     `{{:N}}`, and `{{:0N}}`"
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
                     `{{:N}}`, `{{:.Nf}}`, and `{{:.Ne}}`"
                )),
            },
            Kind::Date => {
                let pattern = pattern(raw)?;
                if let Some(d) = pattern.iter().find(|d| d.is_time()) {
                    return Err(format!(
                        "a `date` has no time of day or offset, so `{}` does not \
                         fit its pattern",
                        spelling(d)
                    ));
                }
                let has = |p: fn(&Directive) -> bool| pattern.iter().any(p);
                if !(has(|d| *d == Directive::Year)
                    && has(Directive::is_month)
                    && has(|d| matches!(d, Directive::Day { .. })))
                {
                    return Err("a `date` pattern needs a year `%Y`, a month, and \
                                a day, so that it says which date it is"
                        .into());
                }
                Ok(Spec::Pattern(pattern))
            }
            Kind::Instant => {
                let pattern = pattern(raw)?;
                if !pattern.contains(&Directive::Offset) {
                    return Err("an `instant` pattern needs `%z`: a time without \
                                an offset does not say which moment it is"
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

/// A number spec, without regard to type: `+`, `N`, `0N`, `.Nf`, `.Ne`.
fn number_spec(raw: &str) -> Option<Spec> {
    if raw == "+" {
        return Some(Spec::Sign);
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
                     `%Y`, `%m`, `%d`, `%H`, `%M`, `%S`, `%-m`, `%-d`, `%-H`, \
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
    fn a_template_has_one_placeholder_between_literal_text() {
        for (src, before, raw, after) in [
            ("{}", "", None, ""),
            ("fare: {:.2f} USD", "fare: ", Some(".2f"), " USD"),
            ("{{{}}}", "{", None, "}"),
            ("{{x}} {:%Y}", "{x} ", Some("%Y"), ""),
        ] {
            let t = Template::parse(src).unwrap_or_else(|e| panic!("{src}: {e}"));
            assert_eq!(t.before, before, "{src}");
            assert_eq!(t.spec.as_deref(), raw, "{src}");
            assert_eq!(t.after, after, "{src}");
        }
    }

    #[test]
    fn a_template_outside_the_grammar_is_rejected() {
        for (src, needle) in [
            ("no placeholder", "no placeholder"),
            ("{}{}", "2 placeholders"),
            ("{} and {}", "2 placeholders"),
            ("{.city}", "not yet supported"),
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
            ("%Y-%m", Kind::Date, "a day"),
            ("%Y-%m-%d %H", Kind::Date, "no time of day"),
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
        ] {
            assert_eq!(spec(raw, Kind::Date).write_date(date), expected, "{raw}");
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
    fn a_filled_template_is_nfc() {
        let t = Template::parse("cafe{}").expect("valid");
        // A combining acute after the literal `e` composes into `é`.
        assert_eq!(t.fill("\u{301}"), "caf\u{e9}");
    }
}

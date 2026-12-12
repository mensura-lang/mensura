//! The semantics of the `unicode` module's primitives on `text`
//! (ADR 0061 decision 9), shared by the const folder and the runtime.
//!
//! Every `text` is NFC (ADR 0054), and every text produced here is
//! renormalized, since case mapping can denormalize.  The case mapping and
//! `White_Space` come from the standard library, whose Unicode version a
//! test in `mensura-syntax` holds equal to the pinned one.  Nothing reads a
//! locale.

use mensura_syntax::unicode::to_nfc;

/// The default full lower-case mapping, locale-free.
pub fn lower(s: &str) -> String {
    to_nfc(&s.to_lowercase())
}

/// The default full upper-case mapping, locale-free (`ß` becomes `SS`).
pub fn upper(s: &str) -> String {
    to_nfc(&s.to_uppercase())
}

/// `s` without `White_Space` at either end.  Removing whole code points
/// from the ends of NFC text leaves NFC text.
pub fn trim(s: &str) -> String {
    s.trim_matches(char::is_whitespace).to_string()
}

/// Whether `needle` occurs in `s`, comparing NFC code points.
pub fn contains(needle: &str, s: &str) -> bool {
    s.contains(needle)
}

pub fn starts_with(prefix: &str, s: &str) -> bool {
    s.starts_with(prefix)
}

pub fn ends_with(suffix: &str, s: &str) -> bool {
    s.ends_with(suffix)
}

/// The length in UTF-8 bytes.
pub fn byte_length(s: &str) -> i64 {
    s.len() as i64
}

/// The number of code points of the NFC text.
pub fn code_points(s: &str) -> i64 {
    s.chars().count() as i64
}

/// `a`, then `sep`, then `b` (ADR 0069).  Renormalized, since a piece that
/// begins with a combining mark can compose with the end of the one before.
pub fn join(sep: &str, a: &str, b: &str) -> String {
    let mut out = String::with_capacity(a.len() + sep.len() + b.len());
    out.push_str(a);
    out.push_str(sep);
    out.push_str(b);
    to_nfc(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_mapping_is_full_locale_free_and_nfc() {
        assert_eq!(upper("straße"), "STRASSE");
        assert_eq!(lower("ÅNGSTRÖM"), "ångström");
        // Final sigma is the one context the default mapping honours.
        assert_eq!(lower("ΟΔΟΣ"), "οδος");
        // `İ` lowers to `i` plus a combining dot, which NFC keeps apart.
        assert_eq!(lower("İ"), "i\u{307}");
        assert_eq!(trim("\u{a0} x y\u{2003}\n"), "x y");
        assert_eq!(byte_length("é"), 2);
        assert_eq!(code_points("é"), 1);
        assert!(contains("ab", "cabd") && starts_with("ca", "cab") && ends_with("ab", "cab"));
        assert!(contains("", "x"));
    }

    #[test]
    fn join_puts_the_separator_between_and_renormalizes() {
        assert_eq!(join(", ", "a", "b"), "a, b");
        assert_eq!(join("", "", ""), "");
        // A separator that is a combining acute composes with the `e`
        // before it, so the joined text is NFC again.
        assert_eq!(join("\u{301}", "e", "x"), "\u{e9}x");
        // Associative, separator included.
        let (s, a, b, c) = ("-", "x", "y", "z");
        assert_eq!(join(s, &join(s, a, b), c), join(s, a, &join(s, b, c)));
    }
}

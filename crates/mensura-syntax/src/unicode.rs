//! The text invariant of ADR 0054: every string inside Mensura is NFC, and
//! holds no code point unassigned in the pinned Unicode version.
//!
//! Both the lexer (string literals, so enum variant spellings) and the
//! ingestion decoder (`mensura-runtime`'s `ingest`) go through this module,
//! so the normalization tables and the general-category table are fixed in
//! one place, at one Unicode version.

use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

/// The Unicode version the toolchain pins (ADR 0054, decision 4): the
/// version of both the normalization tables (`unicode-normalization`
/// 0.1.26) and the general-category table (`unicode-properties` 0.1.5).
/// The workspace `Cargo.toml` pins both crates exactly; a test below
/// fails if either drifts from this constant.
pub const UNICODE_VERSION: (u8, u8, u8) = (18, 0, 0);

/// `s` in Normalization Form C.  Cheap on the common path: text the
/// quick check proves NFC (all of ASCII, for one) is copied as is.
pub fn to_nfc(s: &str) -> String {
    if is_nfc_quick(s.chars()) == IsNormalized::Yes {
        s.to_string()
    } else {
        s.nfc().collect()
    }
}

/// True if `c` is unassigned in the pinned Unicode version: general
/// category `Cn`, which includes the noncharacters.  Private-use code
/// points are assigned (`Co`) and so are not unassigned.
pub fn is_unassigned(c: char) -> bool {
    c.general_category() == GeneralCategory::Unassigned
}

/// The first code point of `s` unassigned in the pinned Unicode version.
pub fn first_unassigned(s: &str) -> Option<char> {
    s.chars().find(|&c| is_unassigned(c))
}

/// `c` written as `U+XXXX` (at least four hex digits), the form the
/// diagnostics name a code point by.
pub fn code_point(c: char) -> String {
    format!("U+{:04X}", u32::from(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_tables_implement_the_pinned_unicode_version() {
        assert_eq!(unicode_normalization::UNICODE_VERSION, UNICODE_VERSION);
        let (ma, mi, pa) = unicode_properties::UNICODE_VERSION;
        let (pma, pmi, ppa) = UNICODE_VERSION;
        assert_eq!((ma, mi, pa), (pma.into(), pmi.into(), ppa.into()));
    }

    #[test]
    fn the_standard_library_implements_the_pinned_unicode_version() {
        // The `unicode` module's case mapping and `White_Space` come from
        // the standard library (ADR 0061 decision 6), so a toolchain whose
        // tables differ must not build a release.
        let (ma, mi, pa) = char::UNICODE_VERSION;
        assert_eq!((ma, mi, pa), UNICODE_VERSION);
    }

    #[test]
    fn composed_and_decomposed_normalize_to_the_composed_form() {
        assert_eq!(to_nfc("e\u{301}"), "\u{e9}");
        assert_eq!(to_nfc("\u{e9}"), "\u{e9}");
        assert_eq!(to_nfc("plain ascii"), "plain ascii");
    }

    #[test]
    fn unassigned_and_noncharacters_are_cn_but_private_use_is_not() {
        assert!(is_unassigned('\u{378}'));
        assert!(is_unassigned('\u{FDD0}'));
        assert!(is_unassigned('\u{FFFF}'));
        assert!(!is_unassigned('\u{E000}'));
        assert!(!is_unassigned('\u{F0000}'));
        assert!(!is_unassigned('a'));
        assert_eq!(first_unassigned("ok\u{378}x"), Some('\u{378}'));
        assert_eq!(code_point('\u{378}'), "U+0378");
        assert_eq!(code_point('\u{10FFFF}'), "U+10FFFF");
    }
}

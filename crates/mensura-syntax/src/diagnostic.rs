//! The text form of a span-located diagnostic, shared by every command
//! line front end: the message, the `file:line:col` location, and an
//! excerpt of the source line with the span underlined.

use std::fmt::Write;
use std::path::Path;

use crate::token::Span;

/// Render a diagnostic for a person to read:
///
/// ```text
/// error: <message>
///   --> file:line:col
///    |
///  6 |     let c = 2
///    |             ^
/// ```
///
/// Only the first line of a multi-line span is shown and underlined.
pub fn render(path: &Path, src: &str, message: &str, span: Span) -> String {
    render_as("error", path, src, message, span)
}

/// Render a note that adds context to the diagnostic before it, in the
/// same form under `note:`.
pub fn render_note(path: &Path, src: &str, message: &str, span: Span) -> String {
    render_as("note", path, src, message, span)
}

fn render_as(kind: &str, path: &Path, src: &str, message: &str, span: Span) -> String {
    let (line, col) = line_col(src, span.start);
    let mut out = format!("{kind}: {message}\n  --> {}:{line}:{col}", path.display());
    let start = floor_char_boundary(src, span.start);
    let line_start = src[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = src[start..].find('\n').map_or(src.len(), |i| start + i);
    let text = src[line_start..line_end].trim_end_matches('\r');
    let end = floor_char_boundary(src, span.end.min(line_start + text.len()).max(start));
    // The marker line copies the tabs before the span, so that the carets
    // sit under it however wide a terminal draws a tab; every other
    // character counts one column, as the reported column does.
    let pad: String = src[line_start..start]
        .chars()
        .map(|c| if c == '\t' { '\t' } else { ' ' })
        .collect();
    let carets = "^".repeat(src[start..end].chars().count().max(1));
    let gutter = " ".repeat(line.to_string().len());
    let _ = write!(
        out,
        "\n{gutter} |\n{line} | {text}\n{gutter} | {pad}{carets}"
    );
    out
}

/// Translate a byte offset into a 1-based (line, column) pair.  The column
/// is counted in Unicode scalar values, not bytes, so multi-byte characters
/// advance the column by one.
pub fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let mut line = 1;
    let mut col = 1;
    for (idx, ch) in src.char_indices() {
        if idx >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// The largest char boundary of `src` at or before `offset`.
fn floor_char_boundary(src: &str, offset: usize) -> usize {
    let mut i = offset.min(src.len());
    while !src.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The excerpt shows the span's line and underlines the span on it,
    /// past tabs and multi-byte characters.
    #[test]
    fn the_excerpt_underlines_the_span() {
        for (src, at, word) in [
            ("a\n  let c = 2\nb", "c", "c"),
            ("x\n\tlet é = 2\n", "2", "2"),
            ("é é wat", "wat", "wat"),
            ("a b\n", "b", "b"),
        ] {
            let start = src.find(at).unwrap();
            let span = Span::new(start, start + word.len());
            let out = render(Path::new("f.mensura"), src, "msg", span);
            let (line, _) = line_col(src, start);
            let text = src.lines().nth(line - 1).unwrap();
            let lines: Vec<&str> = out.lines().collect();
            assert!(lines[3].ends_with(text), "{out}");
            let carets = lines[4].split(" | ").nth(1).unwrap();
            let pad: String = text[..text.find(at).unwrap()]
                .chars()
                .map(|c| if c == '\t' { '\t' } else { ' ' })
                .collect();
            assert_eq!(carets, format!("{pad}{}", "^".repeat(word.chars().count())));
        }
    }

    /// A note is told apart from an error by its kind, with the same
    /// location and excerpt.
    #[test]
    fn a_note_renders_as_a_note() {
        let (src, span) = ("a b", Span::new(2, 3));
        let note = render_note(Path::new("f"), src, "msg", span);
        let error = render(Path::new("f"), src, "msg", span);
        assert!(note.starts_with("note:") && error.starts_with("error:"));
        assert_eq!(
            note.lines().skip(1).collect::<Vec<_>>(),
            error.lines().skip(1).collect::<Vec<_>>()
        );
    }

    /// A span at the end of the text, or one that runs onto later lines,
    /// still gets one line and at least one caret.
    #[test]
    fn edge_spans_still_render() {
        let src = "ab\ncd";
        for span in [Span::new(5, 5), Span::new(1, 4), Span::new(2, 2)] {
            let out = render(Path::new("f"), src, "msg", span);
            assert_eq!(out.lines().count(), 5, "{out}");
            assert!(out.lines().last().unwrap().contains('^'), "{out}");
        }
    }
}

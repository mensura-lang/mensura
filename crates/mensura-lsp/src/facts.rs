//! Hover and inlay hints, from the facts layer (`docs/toolkit/09-mcp.md`):
//! the same facts `mensura describe` prints and the MCP server's `inspect`
//! returns, translated onto the wire.

use lsp_types::{
    Hover, HoverContents, InlayHint, InlayHintKind, InlayHintLabel, MarkupContent, MarkupKind,
    Position,
};
use mensura_types::facts::{Target, analyze, inspect, stage_hints};

use crate::line_index::{LineIndex, PositionEncoding};

/// What the checker knows at `position`, as Markdown.
pub fn hover(src: &str, position: Position, encoding: PositionEncoding) -> Option<Hover> {
    let index = LineIndex::new(src);
    let offset = index.offset(src, position.line, position.character, encoding)?;
    let found = inspect(&analyze(src), src, &Target::Offset(offset)).ok()?;
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: format!("```text\n{}\n```", found.text),
        }),
        range: None,
    })
}

/// Beside each stage of each view, what it did to the table.
pub fn inlay_hints(src: &str, encoding: PositionEncoding) -> Vec<InlayHint> {
    let index = LineIndex::new(src);
    stage_hints(&analyze(src))
        .into_iter()
        .map(|(at, label)| {
            let (line, character) = index.position(src, at, encoding);
            InlayHint {
                position: Position::new(line, character),
                label: InlayHintLabel::String(label),
                kind: Some(InlayHintKind::TYPE),
                text_edits: None,
                tooltip: None,
                padding_left: Some(true),
                padding_right: None,
                data: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "unit M { id: int }\n\
                       store s { unit { M } attr* { x: real } }\n\
                       view v { s |> map_bags |_, b| (.n = #b) }\n";

    #[test]
    fn hover_shows_the_stage_and_its_tables() {
        let hover = hover(SRC, Position::new(2, 16), PositionEncoding::Utf8).expect("a stage");
        let HoverContents::Markup(m) = hover.contents else {
            panic!("markdown")
        };
        assert!(m.value.contains("lacks completeness"), "{}", m.value);
        assert!(m.value.contains("receives"), "{}", m.value);
    }

    #[test]
    fn each_stage_gets_a_hint() {
        let hints = inlay_hints(SRC, PositionEncoding::Utf8);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].position.line, 2);
        let InlayHintLabel::String(label) = &hints[0].label else {
            panic!("a string")
        };
        assert!(label.contains("+n: int"), "{label}");
    }
}

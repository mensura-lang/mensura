//! Loading the program at startup: lex, parse, and resolve, refusing to
//! start on any diagnostic exactly as `mensura check` does (ADR 0045
//! decision 1).

use std::path::Path;

use mensura_syntax::{ParseError, Span, diagnostic, in_meeting, parse_recovering, tokenize};
use mensura_types::ResolvedProgram;

/// Resolve the program at `path`, or return every diagnostic in the
/// form the CLI prints: message, `file:line:col`, and source excerpt.
pub fn load_program(path: &Path) -> Result<ResolvedProgram, Vec<String>> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| vec![format!("error: cannot read {}: {e}", path.display())])?;
    resolve_source(path, &src)
}

/// Resolve program text, attributing diagnostics to `path`.
pub fn resolve_source(path: &Path, src: &str) -> Result<ResolvedProgram, Vec<String>> {
    let report = |message: &str, span: Span| diagnostic::render(path, src, message, span);
    let tokens = tokenize(src).map_err(|e| vec![report(&e.message, e.span)])?;
    // An operator meeting does not stop the parse: it is reported, with
    // the diagnostics checking finds elsewhere, and the program is still
    // refused (docs/toolkit/10-diagnostics.md).
    let parse_report = |errors: &[ParseError]| -> Vec<String> {
        errors
            .iter()
            .map(|e| report(&e.message_in(src), e.span))
            .collect()
    };
    let recovered = parse_recovering(&tokens).map_err(|errors| parse_report(&errors))?;
    let (program, parse_errors) = (recovered.parsed.program, recovered.errors);
    let mut diagnostics = parse_report(&parse_errors);
    // Each diagnostic is one string: the error, then its notes.
    let resolved = mensura_types::resolve(&program).map_err(|errors| {
        errors
            .iter()
            .filter(|e| !in_meeting(&parse_errors, e.span))
            .map(|e| {
                let mut out = report(&e.message, e.span);
                for note in &e.notes {
                    out.push('\n');
                    out.push_str(&diagnostic::render_note(
                        path,
                        src,
                        &note.message,
                        note.span,
                    ));
                }
                out
            })
            .collect::<Vec<_>>()
    });
    match resolved {
        Ok(program) if diagnostics.is_empty() => Ok(program),
        Ok(_) => Err(diagnostics),
        Err(more) => {
            diagnostics.extend(more);
            Err(diagnostics)
        }
    }
}

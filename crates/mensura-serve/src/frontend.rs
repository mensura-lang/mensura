//! Loading the program at startup: lex, parse, and resolve, refusing to
//! start on any diagnostic exactly as `mensura check` does (ADR 0045
//! decision 1).

use std::path::Path;

use mensura_syntax::{Span, diagnostic, parse, tokenize};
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
    let program = parse(&tokens).map_err(|e| vec![report(&e.message, e.span)])?;
    // Each diagnostic is one string: the error, then its notes.
    mensura_types::resolve(&program).map_err(|errors| {
        errors
            .iter()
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
            .collect()
    })
}

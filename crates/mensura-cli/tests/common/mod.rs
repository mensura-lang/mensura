//! Shared by the corpus and examples gates: the frontend they both run and
//! the `.mensura` files they both collect.

use std::path::{Path, PathBuf};

use mensura_syntax::{parse, tokenize};

/// Run the frontend (lex -> parse -> resolve) and report whether it accepts.
pub fn accepts(src: &str) -> bool {
    let Ok(tokens) = tokenize(src) else {
        return false;
    };
    let Ok(program) = parse(&tokens) else {
        return false;
    };
    mensura_types::resolve(&program).is_ok()
}

/// Collect the `.mensura` files directly under `dir`, sorted for a stable
/// order.  An empty directory is an error, so a moved folder cannot pass
/// vacuously.
pub fn mensura_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|entry| entry.expect("a readable dir entry").path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "mensura"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no .mensura files in {}", dir.display());
    files
}

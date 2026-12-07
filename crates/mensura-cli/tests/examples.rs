//! Worked examples gate: every `.mensura` file under `docs/examples/` must lex,
//! parse, and resolve cleanly (the same frontend `mensura check` runs).  These
//! are the documentation's living examples, so a language change that breaks one
//! fails CI here rather than silently rotting the docs.

mod common;

use std::path::Path;

use common::{accepts, mensura_files};

#[test]
fn all_examples_type_check() {
    // `docs/examples/` at the repo root, two levels up from this crate.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples");
    for path in mensura_files(&dir) {
        let src = std::fs::read_to_string(&path).expect("readable example");
        assert!(
            accepts(&src),
            "docs/examples/{} no longer type-checks",
            path.file_name().unwrap().to_string_lossy()
        );
    }
}

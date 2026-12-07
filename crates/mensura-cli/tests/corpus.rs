//! The must-accept / must-reject corpus (`ROADMAP.md` M0).
//!
//! Every `.mensura` file under `tests/corpus/accept/` must lex, parse, and
//! resolve cleanly; every file under `tests/corpus/reject/` must fail at one of
//! those stages.  This is the same frontend `mensura check` runs, so the corpus
//! is the language's classification gate: it grows feature by feature, and a
//! change that misclassifies any case fails CI.
//!
//! Each case carries a top-of-file comment saying why it is accepted or, for a
//! rejection, which stage rejects it and on what grounds.

mod common;

use std::path::{Path, PathBuf};

use common::{accepts, mensura_files};

/// The `.mensura` cases under `tests/corpus/<kind>`.
fn cases(kind: &str) -> Vec<PathBuf> {
    mensura_files(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus")
            .join(kind),
    )
}

#[test]
fn accept_corpus_all_pass() {
    for path in cases("accept") {
        let src = std::fs::read_to_string(&path).expect("readable case");
        assert!(
            accepts(&src),
            "expected ACCEPT but the frontend rejected {}",
            path.display()
        );
    }
}

#[test]
fn reject_corpus_all_fail() {
    for path in cases("reject") {
        let src = std::fs::read_to_string(&path).expect("readable case");
        assert!(
            !accepts(&src),
            "expected REJECT but the frontend accepted {}",
            path.display()
        );
    }
}

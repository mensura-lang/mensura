//! Embed the book (`docs/toolkit/09-mcp.md`, "Embedding the documentation"):
//! every page `book/src/SUMMARY.md` lists, with each `{{#include ...}}`
//! inlined, and every worked example, so the server describes the language
//! of the binary that serves it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let book = manifest.join("../../book/src");
    println!("cargo::rerun-if-changed={}", book.display());

    let summary = read(&book.join("SUMMARY.md"));
    let mut out = String::from("pub static PAGES: &[Page] = &[\n");
    for path in page_paths(&summary) {
        let text = inline_includes(&book, &path, &read(&book.join(&path)));
        let title = text
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .unwrap_or(&path)
            .trim()
            .to_string();
        writeln!(
            out,
            "    Page {{ path: {path:?}, title: {title:?}, text: {text:?} }},"
        )
        .expect("a string takes writes");
    }
    out.push_str("];\n\npub static EXAMPLES: &[(&str, &str)] = &[\n");
    let mut examples: Vec<PathBuf> = std::fs::read_dir(book.join("examples"))
        .expect("the book has examples")
        .map(|e| e.expect("a readable entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "mensura"))
        .collect();
    examples.sort();
    for path in examples {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("a UTF-8 name");
        writeln!(out, "    ({name:?}, {:?}),", read(&path)).expect("a string takes writes");
    }
    out.push_str("];\n");
    let dest = PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo")).join("book.rs");
    std::fs::write(dest, out).expect("the build directory is writable");
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// The page paths of `SUMMARY.md`, in its order: the targets of its links.
fn page_paths(summary: &str) -> Vec<String> {
    summary
        .lines()
        .filter_map(|line| {
            let start = line.find("](")? + 2;
            let end = start + line[start..].find(')')?;
            let target = &line[start..end];
            target.ends_with(".md").then(|| target.to_string())
        })
        .collect()
}

/// Replace each `{{#include path}}` with the file it names, relative to
/// the page's directory.
fn inline_includes(book: &Path, page: &str, text: &str) -> String {
    let dir = book
        .join(page)
        .parent()
        .expect("a page has a directory")
        .to_path_buf();
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{#include ") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "{{#include ".len()..];
        let end = after.find("}}").expect("an include directive closes");
        let included = read(&dir.join(after[..end].trim()));
        out.push_str(included.trim_end_matches('\n'));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

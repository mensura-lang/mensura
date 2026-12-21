//! The book, embedded at build time, a page and a section at a time.

/// One book page, its includes inlined.
#[derive(Debug)]
pub struct Page {
    /// The path under `book/src`, such as `transforming/statistics.md`.
    pub path: &'static str,
    pub title: &'static str,
    pub text: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/book.rs"));

/// The page the server points an agent at first.
pub const REFERENCE: &str = "reference/syntax.md";

/// The headings of the sections that list a page's errors.
const ERROR_SECTIONS: [&str; 2] = ["Errors you may see", "Reading the errors"];

/// A section of a page: a heading and the text up to the next heading of
/// the same or a higher level.
#[derive(Debug)]
pub struct Section<'a> {
    pub page: &'static Page,
    pub heading: &'a str,
    pub anchor: String,
    pub text: &'a str,
}

/// A page by its path, with or without `.md`.
pub fn page(path: &str) -> Option<&'static Page> {
    let path = path.trim_start_matches('/');
    PAGES
        .iter()
        .find(|p| p.path == path || p.path.strip_suffix(".md") == Some(path))
}

pub fn example(name: &str) -> Option<&'static str> {
    let name = name.strip_suffix(".mensura").unwrap_or(name);
    EXAMPLES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// The anchor mdBook gives a heading.
pub fn anchor(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// The sections of a page, outside its code blocks, in order.
pub fn sections(page: &'static Page) -> Vec<Section<'static>> {
    let text = page.text;
    // (byte offset, level, heading)
    let mut heads = Vec::new();
    let mut offset = 0;
    let mut fenced = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced && line.starts_with('#') {
            let level = line.chars().take_while(|c| *c == '#').count();
            let heading = line[level..].trim();
            if !heading.is_empty() {
                heads.push((offset, level, heading));
            }
        }
        offset += line.len();
    }
    heads
        .iter()
        .enumerate()
        .map(|(i, &(start, level, heading))| {
            let end = heads[i + 1..]
                .iter()
                .find(|(_, l, _)| *l <= level)
                .map_or(text.len(), |(o, ..)| *o);
            Section {
                page,
                heading,
                anchor: anchor(heading),
                text: &text[start..end],
            }
        })
        .collect()
}

/// A page, or one section of it by anchor.
pub fn read(path: &str, section: Option<&str>) -> Option<&'static str> {
    let page = page(path)?;
    match section {
        None => Some(page.text),
        Some(a) => {
            let a = a.trim_start_matches('#');
            sections(page)
                .into_iter()
                .find(|s| s.anchor == a)
                .map(|s| s.text)
        }
    }
}

/// Every section that lists errors, collected into one page.
pub fn errors() -> String {
    let mut out = String::from(
        "# Errors and what they mean\n\nThe sections of the book that \
         explain the errors a check reports, collected from their pages.\n",
    );
    for page in PAGES {
        for s in sections(page) {
            if ERROR_SECTIONS.contains(&s.heading) {
                out.push_str(&format!("\n## {} ({})\n", page.title, page.path));
                let body = s.text.split_once('\n').map_or("", |(_, b)| b);
                out.push_str(body.trim_end());
                out.push('\n');
            }
        }
    }
    out
}

/// A search hit: a section and the lines that matched.
#[derive(Debug)]
pub struct Hit {
    pub path: &'static str,
    pub title: &'static str,
    pub heading: &'static str,
    pub anchor: String,
    pub lines: Vec<&'static str>,
    score: usize,
}

/// The sections matching every word of `query`, case ignored: those whose
/// heading matches first, then by how many lines match.
pub fn search(query: &str, limit: usize) -> Vec<Hit> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for page in PAGES {
        for s in sections(page) {
            let lower = s.text.to_lowercase();
            if !words.iter().all(|w| lower.contains(w.as_str())) {
                continue;
            }
            let heading = s.heading.to_lowercase();
            let in_heading = words
                .iter()
                .filter(|w| heading.contains(w.as_str()))
                .count();
            let lines: Vec<&'static str> = s
                .text
                .lines()
                .skip(1)
                .filter(|l| {
                    let l = l.to_lowercase();
                    words.iter().any(|w| l.contains(w.as_str()))
                })
                .collect();
            hits.push(Hit {
                path: page.path,
                title: page.title,
                heading: s.heading,
                anchor: s.anchor,
                score: in_heading * 100 + lines.len(),
                lines: lines.into_iter().take(3).collect(),
            });
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    hits.truncate(limit);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_is_embedded_with_its_includes() {
        assert!(PAGES.len() > 20);
        for page in PAGES {
            assert!(!page.text.contains("{{#include"), "{}", page.path);
        }
        assert!(page(REFERENCE).is_some());
        assert!(page("transforming/statistics").is_some());
        assert!(example("mode-by-count").is_some());
    }

    #[test]
    fn a_section_is_read_by_its_anchor() {
        let text = read(
            "getting-started/checking-and-running.md",
            Some("errors-in-a-pipeline"),
        )
        .expect("the section");
        assert!(text.starts_with("### Errors in a pipeline"));
        assert!(!text.contains("## `mensura run`"));
    }

    #[test]
    fn the_errors_page_collects_every_error_section() {
        let errors = errors();
        for path in [
            "splitting/lookup.md",
            "splitting/partitions.md",
            "transforming/missing-and-invalid.md",
            "windows/finality.md",
        ] {
            assert!(errors.contains(path), "{path}");
        }
    }

    #[test]
    fn search_ranks_a_heading_first() {
        let hits = search("lookup", 5);
        assert!(
            hits[0].heading.to_lowercase().contains("lookup"),
            "{hits:?}"
        );
        assert!(search("no-such-word-anywhere", 5).is_empty());
    }
}

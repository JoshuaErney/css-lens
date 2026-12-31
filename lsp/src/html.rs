// ---------------------------------------------------------------------------
// HTML attribute scanning and per-document CSS scoping
// ---------------------------------------------------------------------------

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use lsp_types::{Position, Range, Url};
use regex::Regex;

use crate::css::{is_network_url, is_too_large, parse_css_content, walk_imports, SourceName};
use crate::cursor::utf16_col;
use crate::model::CssIndex;
use crate::regexes::{
    class_attr_re, href_val_re, id_attr_re, link_tag_re, rel_stylesheet_re, style_block_re,
};

pub fn is_html_uri(uri: &Url) -> bool {
    let p = uri.path();
    p.ends_with(".html") || p.ends_with(".htm")
}

/// One class or ID token inside an HTML `class=""` / `id=""` attribute value.
/// Columns are UTF-16 code units, as LSP positions require.
pub struct SelectorRef {
    pub line: u32,
    pub col_start: u32,
    pub col_end: u32,
    pub name: String,
    pub is_id: bool,
}

impl SelectorRef {
    /// The selector key for this token: bare for classes, `#`-prefixed for IDs.
    pub fn key(&self) -> String {
        if self.is_id {
            format!("#{}", self.name)
        } else {
            self.name.clone()
        }
    }

    /// The token's range in the document.
    pub fn range(&self) -> Range {
        Range {
            start: Position {
                line: self.line,
                character: self.col_start,
            },
            end: Position {
                line: self.line,
                character: self.col_end,
            },
        }
    }
}

pub fn html_selector_refs(text: &str) -> Vec<SelectorRef> {
    let mut refs = Vec::new();
    let mut open_attr: Option<(char, bool)> = None;
    for (line_num, line) in text.lines().enumerate() {
        if let Some((quote, is_id)) = open_attr.take() {
            open_attr = collect_continuation(line, line_num as u32, quote, is_id, &mut refs);
            if open_attr.is_some() {
                continue;
            }
        }
        let class_open =
            collect_attr_refs(line, line_num as u32, class_attr_re(), false, &mut refs);
        let id_open = collect_attr_refs(line, line_num as u32, id_attr_re(), true, &mut refs);
        open_attr = class_open.or(id_open);
    }
    refs
}

fn collect_value_tokens(
    line: &str,
    line_num: u32,
    value_start: usize,
    end: usize,
    is_id: bool,
    refs: &mut Vec<SelectorRef>,
) {
    let value = &line[value_start..end];
    let mut tok_start = 0usize;
    for (i, &b) in value.as_bytes().iter().enumerate() {
        if b == b' ' || b == b'\t' {
            if tok_start < i {
                refs.push(SelectorRef {
                    line: line_num,
                    col_start: utf16_col(line, value_start + tok_start),
                    col_end: utf16_col(line, value_start + i),
                    name: value[tok_start..i].to_string(),
                    is_id,
                });
            }
            tok_start = i + 1;
        }
    }
    if tok_start < value.len() {
        refs.push(SelectorRef {
            line: line_num,
            col_start: utf16_col(line, value_start + tok_start),
            col_end: utf16_col(line, value_start + value.len()),
            name: value[tok_start..].to_string(),
            is_id,
        });
    }
}

/// Locates the value of the attribute whose opening quote ends at `value_start`.
/// Returns `(value_end, still_open)`; a raw `<` before the closing quote means
/// the attribute is malformed, so the value is cut there rather than continued.
pub fn attr_value_extent(line: &str, value_start: usize, quote: char) -> (usize, bool) {
    let rest = &line[value_start..];
    let tag_start = rest.find('<');
    match rest.find(quote) {
        Some(len) if tag_start.is_none_or(|t| len < t) => (value_start + len, false),
        _ => match tag_start {
            Some(t) => (value_start + t, false), // terminate at '<', don't continue
            None => (value_start + rest.len(), true),
        },
    }
}

fn collect_attr_refs(
    line: &str,
    line_num: u32,
    attr_re: &Regex,
    is_id: bool,
    refs: &mut Vec<SelectorRef>,
) -> Option<(char, bool)> {
    let mut last_open = None;
    for cap in attr_re.captures_iter(line) {
        let Some(whole) = cap.get(0) else { continue };
        let quote = cap[1].chars().next().unwrap_or('"');
        let value_start = whole.end();
        let (value_end, open) = attr_value_extent(line, value_start, quote);
        collect_value_tokens(line, line_num, value_start, value_end, is_id, refs);
        last_open = if open { Some((quote, is_id)) } else { None };
    }
    last_open
}

/// Processes the leading portion of a line that continues an open attribute from
/// the previous line. Returns `Some((quote, is_id))` if still unclosed at line end.
/// A raw `<` before the closing quote is treated as a tag boundary — the
/// attribute is terminated there rather than spilling into adjacent markup.
fn collect_continuation(
    line: &str,
    line_num: u32,
    quote: char,
    is_id: bool,
    refs: &mut Vec<SelectorRef>,
) -> Option<(char, bool)> {
    let tag_boundary = line.find('<').unwrap_or(line.len());
    let search = &line[..tag_boundary];
    match search.find(quote) {
        Some(close) => {
            collect_value_tokens(line, line_num, 0, close, is_id, refs);
            None
        }
        None if tag_boundary < line.len() => {
            // '<' found before closing quote — malformed attribute, terminate here.
            collect_value_tokens(line, line_num, 0, tag_boundary, is_id, refs);
            None
        }
        None => {
            collect_value_tokens(line, line_num, 0, line.len(), is_id, refs);
            Some((quote, is_id))
        }
    }
}

// ---------------------------------------------------------------------------
// Per-document CSS scoping
// ---------------------------------------------------------------------------

/// Extracts hrefs from `<link rel="stylesheet" href="...">` tags, with any
/// query string or fragment removed.
pub fn extract_linked_css(html_text: &str) -> Vec<String> {
    let mut links = Vec::new();
    for m in link_tag_re().find_iter(html_text) {
        let tag = m.as_str();
        if !rel_stylesheet_re().is_match(tag) {
            continue;
        }
        let Some(cap) = href_val_re().captures(tag) else {
            continue;
        };
        let href = &cap[1];
        let href = href.split(['?', '#']).next().unwrap_or(href);
        if !href.is_empty() {
            links.push(href.to_string());
        }
    }
    links
}

/// The stylesheets a page links with `<link rel="stylesheet">`.
#[derive(Debug, Default)]
pub struct LinkedStylesheets {
    /// Canonical paths of every local stylesheet the links reach, following
    /// `@import` chains.
    pub reachable: HashSet<PathBuf>,
    /// Linked stylesheets whose selectors css-lens cannot see: network URLs,
    /// missing files, and files over the size limit. Classes on the page may
    /// come from these, so unknown-selector diagnostics are softened.
    pub unresolved: Vec<String>,
}

/// Resolves a page's stylesheet links. Relative hrefs resolve against the
/// page's directory and root-relative ones (`/css/site.css`) against the
/// workspace root.
fn resolve_links(html_path: &Path, hrefs: &[String], root: Option<&Path>) -> LinkedStylesheets {
    let mut linked = LinkedStylesheets::default();
    let Some(html_dir) = html_path.parent() else {
        return linked;
    };
    for href in hrefs {
        let local = if is_network_url(href) {
            None
        } else if let Some(rest) = href.strip_prefix('/') {
            root.map(|root| root.join(rest))
        } else {
            Some(html_dir.join(href))
        };
        // The walk skips large files, as the CSS index does, so the reachable
        // set never holds a file whose selectors were left out of the index.
        match local.filter(|path| path.is_file() && !is_too_large(path)) {
            Some(path) => walk_imports(&path, &mut linked.reachable, &mut |_, _| {}),
            None => linked.unresolved.push(href.clone()),
        }
    }
    linked
}

fn is_reachable(source_path: &str, reachable: &HashSet<PathBuf>) -> bool {
    Path::new(source_path)
        .canonicalize()
        .map(|c| reachable.contains(&c))
        .unwrap_or(false)
}

/// Returns the index filtered to definitions whose source file is in `reachable`.
/// Returns `None` when `reachable` is empty — callers fall back to the global index.
pub fn build_scoped_index(index: &CssIndex, reachable: &HashSet<PathBuf>) -> Option<CssIndex> {
    if reachable.is_empty() {
        return None;
    }
    Some(index.filtered(|source_path| is_reachable(source_path, reachable)))
}

/// Byte ranges of the contents of every `<style>...</style>` block.
pub fn style_block_ranges(html_text: &str) -> Vec<std::ops::Range<usize>> {
    style_block_re()
        .captures_iter(html_text)
        .filter_map(|cap| cap.get(1).map(|m| m.range()))
        .collect()
}

/// Returns `(base_line, content)` for every `<style>...</style>` block in the
/// HTML, where `base_line` is the 0-indexed line number of the first content
/// character so selector `definition_line`s point into the HTML file.
pub fn extract_style_blocks(html_text: &str) -> Vec<(u32, String)> {
    style_block_re()
        .captures_iter(html_text)
        .filter_map(|cap| {
            let m = cap.get(1)?;
            let base_line = html_text[..m.start()]
                .bytes()
                .filter(|&b| b == b'\n')
                .count() as u32;
            Some((base_line, m.as_str().to_string()))
        })
        .collect()
}

/// The stylesheets an open HTML page sees, resolved once and kept until its
/// `<link>` tags or the workspace CSS change, so hovers and keystrokes do not
/// re-read stylesheets from disk.
pub struct PageScope {
    /// The `<link>` hrefs `linked` was resolved from.
    hrefs: Vec<String>,
    pub linked: LinkedStylesheets,
    /// The global index narrowed to the linked stylesheets, or `None` when no
    /// link resolves (the page then sees every stylesheet).
    pub linked_index: Option<CssIndex>,
    /// `linked_index` (or the global index) plus the page's inline `<style>`
    /// blocks, whose `definition_line`s point into the page. `None` when the
    /// page has no `<style>` block.
    with_inline: Option<CssIndex>,
}

impl PageScope {
    /// Resolves the scope of the page at `uri`. When `previous` was resolved
    /// from the same links and the global index has not changed since, its
    /// resolution is reused and only inline styles are re-parsed. A page with
    /// no file path (an unsaved buffer) has no links to resolve.
    pub fn resolve(
        global: &CssIndex,
        uri: &Url,
        html_text: &str,
        root: Option<&Path>,
        previous: Option<PageScope>,
    ) -> PageScope {
        let hrefs = extract_linked_css(html_text);
        let (linked, linked_index) = match previous {
            Some(previous) if previous.hrefs == hrefs => (previous.linked, previous.linked_index),
            _ => {
                let linked = match uri.to_file_path() {
                    Ok(html_path) => resolve_links(&html_path, &hrefs, root),
                    Err(_) => LinkedStylesheets::default(),
                };
                let linked_index = build_scoped_index(global, &linked.reachable);
                (linked, linked_index)
            }
        };

        let style_blocks = extract_style_blocks(html_text);
        let with_inline = if style_blocks.is_empty() {
            None
        } else {
            let mut index = linked_index.clone().unwrap_or_else(|| global.clone());
            let name = SourceName::of_uri(uri);
            for (base_line, content) in style_blocks {
                parse_css_content(&content, base_line, name.source(), &mut index);
            }
            Some(index)
        };

        PageScope {
            hrefs,
            linked,
            linked_index,
            with_inline,
        }
    }

    /// Everything the page sees, or `None` for the global index.
    pub fn index(&self) -> Option<&CssIndex> {
        self.with_inline.as_ref().or(self.linked_index.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn names(refs: &[SelectorRef]) -> Vec<&str> {
        refs.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn single_line_class_attr() {
        let html = r#"<div class="foo bar baz"></div>"#;
        let refs = html_selector_refs(html);
        assert_eq!(names(&refs), ["foo", "bar", "baz"]);
    }

    #[test]
    fn multi_line_class_attr() {
        let html = "<div class=\"foo\n  bar baz\">";
        let refs = html_selector_refs(html);
        assert_eq!(names(&refs), ["foo", "bar", "baz"]);
    }

    #[test]
    fn multi_line_class_attr_three_lines() {
        let html = "<div class=\"foo\n  bar\n  baz\">";
        let refs = html_selector_refs(html);
        assert_eq!(names(&refs), ["foo", "bar", "baz"]);
    }

    #[test]
    fn multi_line_then_new_attr_on_same_line() {
        let html = "<div class=\"foo\n  bar\"> <span class=\"qux\">";
        let refs = html_selector_refs(html);
        assert_eq!(names(&refs), ["foo", "bar", "qux"]);
    }

    #[test]
    fn continuation_line_numbers() {
        let html = "<div class=\"foo\n  bar\">";
        let refs = html_selector_refs(html);
        assert_eq!(refs[0].line, 0); // foo on line 0
        assert_eq!(refs[1].line, 1); // bar on line 1
    }

    #[test]
    fn extract_linked_css_basic() {
        let html = r#"<link rel="stylesheet" href="styles.css">"#;
        assert_eq!(extract_linked_css(html), vec!["styles.css"]);
    }

    #[test]
    fn extract_linked_css_href_before_rel() {
        let html = r#"<link href="main.css" rel="stylesheet">"#;
        assert_eq!(extract_linked_css(html), vec!["main.css"]);
    }

    #[test]
    fn links_resolve_local_and_report_the_rest() {
        let dir = std::env::temp_dir().join(format!("css-lens-links-{}", std::process::id()));
        fs::create_dir_all(dir.join("pages")).unwrap();
        fs::create_dir_all(dir.join("css")).unwrap();
        fs::write(dir.join("css/site.css"), ".a {}").unwrap();
        fs::write(dir.join("pages/local.css"), ".b {}").unwrap();
        let html = r#"
            <link rel="stylesheet" href="https://cdn.example.com/bootstrap.css">
            <link rel="stylesheet" href="/css/site.css">
            <link rel="stylesheet" href="local.css?v=2">
            <link rel="stylesheet" href="missing.css">
        "#;
        let page = dir.join("pages/index.html");

        let linked = resolve_links(&page, &extract_linked_css(html), Some(&dir));
        assert_eq!(linked.reachable.len(), 2);
        assert_eq!(
            linked.unresolved,
            ["https://cdn.example.com/bootstrap.css", "missing.css"]
        );

        // Without a workspace root, a root-relative link cannot be resolved.
        let linked = resolve_links(&page, &extract_linked_css(html), None);
        assert_eq!(linked.reachable.len(), 1);
        assert!(linked.unresolved.contains(&"/css/site.css".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_linked_css_strips_query_string() {
        let html = r#"<link rel="stylesheet" href="styles.css?v=123">"#;
        assert_eq!(extract_linked_css(html), vec!["styles.css"]);
    }

    #[test]
    fn extract_linked_css_ignores_non_stylesheet() {
        let html = r#"<link rel="icon" href="favicon.ico">"#;
        assert!(extract_linked_css(html).is_empty());
    }

    #[test]
    fn extract_linked_css_multiple() {
        let html = r#"
            <link rel="stylesheet" href="base.css">
            <link rel="stylesheet" href="theme.css">
            <link rel="icon" href="favicon.ico">
        "#;
        let links = extract_linked_css(html);
        assert_eq!(links.len(), 2);
        assert!(links.contains(&"base.css".to_string()));
        assert!(links.contains(&"theme.css".to_string()));
    }

    // ── Inline <style> blocks ──────────────────────────────────────────────

    #[test]
    fn extract_style_blocks_basic() {
        let html = "<style>.btn { color: red; }</style>";
        let blocks = extract_style_blocks(html);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].0, 0); // base_line = 0
        assert!(blocks[0].1.contains(".btn"));
    }

    #[test]
    fn extract_style_blocks_line_offset() {
        let html = "<html>\n<head>\n<style>\n.btn { color: red; }\n</style>";
        let blocks = extract_style_blocks(html);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].0, 2); // <style> opens on line 2, content starts on line 2/3
    }

    #[test]
    fn extract_style_blocks_multiple() {
        let html = "<style>.a{}</style>\n<style>.b{}</style>";
        let blocks = extract_style_blocks(html);
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn extract_style_blocks_none() {
        let html = "<div class=\"foo\"></div>";
        assert!(extract_style_blocks(html).is_empty());
    }

    // ── Unclosed attribute fix ─────────────────────────────────────────────

    #[test]
    fn unclosed_attr_does_not_bleed_into_next_tag() {
        // The class attribute on line 0 has no closing quote.
        // Line 1 is a completely separate element — its class should not be
        // contaminated by the continuation of line 0's attribute.
        let html = "<div class=\"btn\n<p class=\"card\">";
        let refs = html_selector_refs(html);
        // 'btn' is valid; 'card' must be found independently on line 1.
        // '<p class=' must NOT appear as a class name token.
        assert!(refs.iter().all(|r| !r.name.contains('<')));
        assert!(refs.iter().all(|r| !r.name.contains('=')));
        assert!(refs.iter().any(|r| r.name == "card" && r.line == 1));
    }

    #[test]
    fn unclosed_attr_same_line_stops_at_tag_boundary() {
        // If a quote appears inside a following attribute on the same line,
        // e.g. class="foo onclick="handler", only 'foo' should be collected.
        let html = r#"<div class="foo <span class="bar">"#;
        let refs = html_selector_refs(html);
        let names: Vec<&str> = refs.iter().map(|r| r.name.as_str()).collect();
        // 'foo' is in the class attribute up to '<'; '<span' should not be a class
        assert!(!names.iter().any(|n| n.contains('<')));
    }

    #[test]
    fn multi_line_attr_still_works_without_intervening_tag() {
        // Genuine multi-line class attribute (no '<' between open and close).
        let html = "<div class=\"foo\n  bar baz\">";
        let refs = html_selector_refs(html);
        assert_eq!(names(&refs), ["foo", "bar", "baz"]);
    }
}

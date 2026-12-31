// ---------------------------------------------------------------------------
// CSS parsing
// ---------------------------------------------------------------------------

use std::collections::HashSet;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use lsp_types::{FileChangeType, Url};

use crate::model::{ClassInfo, ClassMap, CssIndex, KeyframeInfo, VarInfo, VarMap};
use crate::regexes::{import_re, keyframes_re};
use crate::selector::{
    occurrences_in_selector, selector_names, skip_comment, skip_string, split_selector_list,
};
use crate::workspace::workspace_files;

/// Skips CSS files larger than 500 KB to avoid stalling on minified files.
const MAX_CSS_BYTES: u64 = 500 * 1024;

pub fn is_too_large(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_CSS_BYTES
}

pub fn is_css_path(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "css")
}

/// True for `http://`, `https://` and protocol-relative `//` URLs, which
/// css-lens never reads.
pub fn is_network_url(href: &str) -> bool {
    href.starts_with("http://") || href.starts_with("https://") || href.starts_with("//")
}

/// The file a parsed rule came from.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub file: &'a str,
    pub path: &'a str,
}

/// The owned file name and path that a `Source` borrows.
pub struct SourceName {
    file: String,
    path: String,
}

impl SourceName {
    pub fn of_path(path: &Path) -> Self {
        SourceName {
            file: path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
            path: path.to_string_lossy().into_owned(),
        }
    }

    /// The source for a document: its file path, or for a URI with none (an
    /// unsaved `untitled:` buffer) the last path segment and the URI itself.
    pub fn of_uri(uri: &Url) -> Self {
        match uri.to_file_path() {
            Ok(path) => Self::of_path(&path),
            Err(_) => SourceName {
                file: uri.path().rsplit('/').next().unwrap_or("").to_string(),
                path: uri.to_string(),
            },
        }
    }

    pub fn source(&self) -> Source<'_> {
        Source {
            file: &self.file,
            path: &self.path,
        }
    }
}

/// The context a rule is nested inside: enclosing at-rules and, for CSS
/// nesting, the resolved selector of the enclosing style rule.
#[derive(Clone, Copy, Default)]
struct Scope<'a> {
    media_query: Option<&'a str>,
    layer: Option<&'a str>,
    parent: Option<&'a str>,
}

pub fn scan_directory(root: &Path, index: &mut CssIndex) {
    // A single shared visited set across all files prevents parsing the same
    // file twice when it appears directly in the workspace AND is @import-ed by
    // another file — which would otherwise produce false-positive duplicate-selector
    // warnings for every class in the imported file.
    let mut visited: HashSet<PathBuf> = HashSet::new();
    for path in workspace_files(root, &["css"]) {
        parse_css_file(&path, index, &mut visited);
    }
}

/// Re-indexes one CSS file after it is created, changed, or deleted.
///
/// Every other already-indexed file is pre-seeded into the visited set so the
/// changed file's `@import`s are not parsed again — otherwise each save would
/// add a second copy of every definition in the imported files.
pub fn reload_css_file(path: &Path, typ: FileChangeType, index: &mut CssIndex) {
    index.remove_source(&path.to_string_lossy());

    if typ != FileChangeType::CREATED && typ != FileChangeType::CHANGED {
        return;
    }
    let mut visited: HashSet<PathBuf> = index
        .source_paths()
        .into_iter()
        .filter_map(|p| Path::new(p).canonicalize().ok())
        .collect();
    parse_css_file(path, index, &mut visited);
}

/// Indexes `path` and every stylesheet it `@import`s.
fn parse_css_file(path: &Path, index: &mut CssIndex, visited: &mut HashSet<PathBuf>) {
    walk_imports(path, visited, &mut |path, content| {
        parse_css_content(content, 0, SourceName::of_path(path).source(), index);
    });
}

/// Visits `path` and, depth first, every local stylesheet it `@import`s,
/// passing each file's path and contents to `visit`.
///
/// Files over the size limit (e.g. minified bundles) and missing files are
/// skipped. Each file's canonical path is added to `visited` before it is read,
/// and files already there are skipped, so a set shared across several calls
/// visits every file once.
pub fn walk_imports(
    path: &Path,
    visited: &mut HashSet<PathBuf>,
    visit: &mut impl FnMut(&Path, &str),
) {
    if is_too_large(path) {
        return;
    }
    let Ok(canonical) = path.canonicalize() else {
        return;
    };
    if !visited.insert(canonical) {
        return;
    }
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    visit(path, &content);

    let parent = path.parent().unwrap_or(Path::new("."));
    for import_path in extract_imports(&content) {
        walk_imports(&parent.join(&import_path), visited, visit);
    }
}

pub fn parse_css_content(content: &str, base_line: u32, source: Source, index: &mut CssIndex) {
    // Comments are blanked (keeping line breaks) so commented-out rules and
    // `@keyframes` are not indexed and line numbers stay correct.
    let stripped = strip_comments(content);
    parse_rules_at_level(&stripped, base_line, Scope::default(), source, index);
    parse_keyframes(&stripped, base_line, source, index);
}

fn parse_keyframes(stripped: &str, base_line: u32, source: Source, index: &mut CssIndex) {
    for cap in keyframes_re().captures_iter(stripped) {
        let Some(whole) = cap.get(0) else { continue };
        index
            .keyframes
            .entry(cap[1].to_string())
            .or_default()
            .push(KeyframeInfo {
                source_file: source.file.to_string(),
                source_path: source.path.to_string(),
                definition_line: base_line + byte_offset_to_line(stripped, whole.start()),
            });
    }
}

fn parse_rules_at_level<'a>(
    content: &'a str,
    base_line: u32,
    scope: Scope<'a>,
    source: Source,
    index: &mut CssIndex,
) {
    let bytes = content.as_bytes();
    let mut i = 0usize;
    let mut chunk_start = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 1;
                    } else if bytes[i] == quote {
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b';' => {
                i += 1;
                chunk_start = i;
            }
            b'{' => {
                let raw_chunk = &content[chunk_start..i];
                let pending = raw_chunk.trim();

                if pending.starts_with('@') {
                    let is_conditional =
                        pending.starts_with("@media") || pending.starts_with("@supports");
                    let media_query = if is_conditional {
                        Some(pending)
                    } else {
                        scope.media_query
                    };

                    // Track @layer name for selectors nested inside named layers.
                    let layer = match pending.strip_prefix("@layer").map(str::trim) {
                        Some(name) if !name.is_empty() => Some(name),
                        _ => scope.layer,
                    };

                    let block_start = i + 1;
                    i = advance_past_block(bytes, i + 1);
                    let block = &content[block_start..i];
                    let block_base = base_line + byte_offset_to_line(content, block_start);
                    parse_rules_at_level(
                        block,
                        block_base,
                        Scope {
                            media_query,
                            layer,
                            ..scope
                        },
                        source,
                        index,
                    );
                    i += 1;
                } else if !pending.is_empty() {
                    let trim_offset = raw_chunk.len() - raw_chunk.trim_start().len();
                    let definition_line =
                        base_line + byte_offset_to_line(content, chunk_start + trim_offset);

                    let props_start = i + 1;
                    i = advance_past_block(bytes, i + 1);
                    let body = &content[props_start..i];
                    let properties = body.trim();

                    if !properties.is_empty() {
                        let selector = resolve_nested(pending, scope.parent);
                        process_selector(
                            pending,
                            &selector,
                            properties,
                            definition_line,
                            scope,
                            source,
                            &mut index.classes,
                        );
                        // Custom properties are indexed from every rule, including
                        // ones with no class or ID selector such as `:root`.
                        let body_line = base_line + byte_offset_to_line(content, props_start);
                        collect_custom_properties(
                            &selector,
                            body,
                            body_line,
                            source,
                            &mut index.vars,
                        );
                        // CSS nesting: rules inside this one's body.
                        let nested = Scope {
                            parent: Some(&selector),
                            ..scope
                        };
                        parse_rules_at_level(body, body_line, nested, source, index);
                    }
                    i += 1;
                } else {
                    i += 1;
                }
                chunk_start = i;
            }
            b'}' => {
                i += 1;
                chunk_start = i;
            }
            _ => {
                i += 1;
            }
        }
    }
}

fn advance_past_block(bytes: &[u8], mut i: usize) -> usize {
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 1;
                    } else if bytes[i] == q {
                        break;
                    }
                    i += 1;
                }
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    i
}

/// The selector a nested rule matches: `&` stands for the parent, and a
/// selector without `&` is a descendant of it (`.title` in `.card` →
/// `.card .title`). A parent selector list is wrapped in `:is()`.
fn resolve_nested(selector: &str, parent: Option<&str>) -> String {
    let selector = selector.trim();
    let Some(parent) = parent else {
        return selector.to_string();
    };
    let parent = if split_selector_list(parent).len() > 1 {
        format!(":is({parent})")
    } else {
        parent.to_string()
    };
    split_selector_list(selector)
        .into_iter()
        .map(|part| {
            if part.contains('&') {
                part.replace('&', &parent)
            } else {
                format!("{parent} {part}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Records each class and ID named in `selector_raw` as defined by this rule.
/// `selector_display` is the selector shown in hover: for a nested rule, the
/// resolved one. Names come from the rule's own selector only, so a nested rule
/// is not counted as another definition of its parent's classes.
fn process_selector(
    selector_raw: &str,
    selector_display: &str,
    properties: &str,
    definition_line: u32,
    scope: Scope,
    source: Source,
    class_map: &mut ClassMap,
) {
    // A name listed twice in one rule (`.btn, .btn:hover`) is still one definition.
    let mut added: HashSet<String> = HashSet::new();
    let mut add = |name: String| {
        if !added.insert(name.clone()) {
            return;
        }
        class_map.entry(name).or_default().push(ClassInfo {
            properties: properties.to_string(),
            selector: selector_display.to_string(),
            media_query: scope.media_query.map(str::to_string),
            layer: scope.layer.map(str::to_string),
            source_file: source.file.to_string(),
            source_path: source.path.to_string(),
            definition_line,
        });
    };

    // Names inside :is(), :has(), :where(), :not() count too; attribute
    // values such as `[href$=".pdf"]` do not.
    for name in selector_names(selector_raw) {
        add(name);
    }
}

/// Records every `--name: value` declaration directly inside a rule body.
/// `body_line` is the line the body starts on.
fn collect_custom_properties(
    selector: &str,
    body: &str,
    body_line: u32,
    source: Source,
    vars: &mut VarMap,
) {
    for (offset, decl) in split_declarations(body) {
        let lead = decl.len() - decl.trim_start().len();
        let Some(rest) = decl.trim().strip_prefix("--") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || value.is_empty() {
            continue;
        }
        vars.entry(format!("--{name}")).or_default().push(VarInfo {
            value: value.to_string(),
            selector: selector.to_string(),
            source_file: source.file.to_string(),
            source_path: source.path.to_string(),
            definition_line: body_line + byte_offset_to_line(body, offset + lead),
        });
    }
}

/// Splits a rule body into `(offset, declaration)` pieces on `;` outside of
/// strings and parentheses. Nested rule blocks are skipped.
fn split_declarations(body: &str) -> Vec<(usize, &str)> {
    let bytes = body.as_bytes();
    let mut decls = Vec::new();
    let (mut start, mut parens, mut braces) = (0usize, 0usize, 0usize);
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' => parens += 1,
            b')' => parens = parens.saturating_sub(1),
            b'{' => braces += 1,
            b'}' => {
                braces = braces.saturating_sub(1);
                if braces == 0 {
                    start = i + 1;
                }
            }
            b';' if parens == 0 && braces == 0 => {
                decls.push((start, &body[start..i]));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if braces == 0 && start < bytes.len() {
        decls.push((start, &body[start..]));
    }
    decls
}

/// Local `@import` targets, skipping commented-out imports.
pub fn extract_imports(content: &str) -> Vec<String> {
    import_re()
        .captures_iter(&strip_comments(content))
        .filter_map(|cap| cap.get(1))
        .map(|m| m.as_str().to_string())
        .filter(|p| {
            // Reject network URLs and absolute paths to prevent reading files
            // outside the project tree via @import.
            !is_network_url(p) && !Path::new(p).is_absolute()
        })
        .map(|mut p| {
            if !p.contains('.') {
                p.push_str(".css");
            }
            p
        })
        .collect()
}

fn strip_comments(content: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut chars = content.chars().peekable();
    let mut in_comment = false;

    while let Some(c) = chars.next() {
        if in_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                result.push(' ');
                result.push(' ');
                in_comment = false;
            } else if c == '\n' {
                result.push('\n');
            } else {
                result.push(' ');
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            result.push(' ');
            result.push(' ');
            in_comment = true;
        } else {
            result.push(c);
        }
    }

    result
}

fn byte_offset_to_line(content: &str, offset: usize) -> u32 {
    content[..offset.min(content.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count() as u32
}

// ---------------------------------------------------------------------------
// Selector occurrences (rename)
// ---------------------------------------------------------------------------

/// Byte ranges of every occurrence of `key` (a selector key: bare class name
/// or `#`-prefixed ID) in the rule selectors of a stylesheet. Each range covers
/// the name only, without its `.`/`#`.
///
/// Every rule is visited, including nested rules and rules inside `@media` and
/// friends; at-rule preludes, declarations, strings, and comments are skipped.
pub fn selector_occurrences(css: &str, key: &str) -> Vec<Range<usize>> {
    let bytes = css.as_bytes();
    let mut out = Vec::new();
    let (mut seg_start, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_comment(css, i);
                continue;
            }
            b'"' | b'\'' => i = skip_string(bytes, i),
            b';' | b'}' => seg_start = i + 1,
            b'{' => {
                let prelude = &css[seg_start..i];
                if !prelude.trim_start().starts_with('@') {
                    out.extend(
                        occurrences_in_selector(prelude, key)
                            .into_iter()
                            .map(|r| r.start + seg_start..r.end + seg_start),
                    );
                }
                seg_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Rule extents
// ---------------------------------------------------------------------------

/// Scans `content` from `definition_line` to find the full rule block extent,
/// handling comments and string literals that may contain braces.
/// Returns `(definition_line, closing_brace_line)` as 0-indexed line numbers.
pub fn find_rule_extent(content: &str, definition_line: u32) -> Option<(u32, u32)> {
    let bytes = content.as_bytes();
    let mut i = 0usize;
    let mut cur_line = 0u32;

    // Advance to definition_line.
    while i < bytes.len() && cur_line < definition_line {
        if bytes[i] == b'\n' {
            cur_line += 1;
        }
        i += 1;
    }
    if cur_line < definition_line {
        return None;
    }

    let mut depth = 0usize;
    let mut found_open = false;

    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == b'\n' {
                        cur_line += 1;
                    }
                    if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\n' {
                        cur_line += 1;
                    } else if bytes[i] == b'\\' {
                        i += 1;
                    } else if bytes[i] == q {
                        break;
                    }
                    i += 1;
                }
            }
            b'\n' => {
                cur_line += 1;
            }
            b'{' => {
                depth += 1;
                found_open = true;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                if found_open && depth == 0 {
                    return Some((definition_line, cur_line));
                }
            }
            _ => {}
        }
        i += 1;
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_extent_single_line() {
        let css = ".btn { color: red; }\n.other { }";
        assert_eq!(find_rule_extent(css, 0), Some((0, 0)));
    }

    #[test]
    fn rule_extent_multi_line() {
        let css = ".btn {\n  color: red;\n  font-size: 1rem;\n}\n.other { }";
        // .btn opens on line 0, closes on line 3
        assert_eq!(find_rule_extent(css, 0), Some((0, 3)));
    }

    #[test]
    fn rule_extent_skips_to_definition_line() {
        let css = ".first { color: red; }\n\n.second {\n  display: flex;\n}\n";
        // .second is at line 2, closes at line 4
        assert_eq!(find_rule_extent(css, 2), Some((2, 4)));
    }

    #[test]
    fn rule_extent_nested_media_query() {
        let css = "@media (max-width: 768px) {\n  .btn {\n    color: blue;\n  }\n}\n";
        // .btn is at line 1, its closing brace is line 3
        assert_eq!(find_rule_extent(css, 1), Some((1, 3)));
    }

    #[test]
    fn rule_extent_comment_with_braces() {
        let css = ".btn {\n  /* } this brace is a comment */\n  color: red;\n}\n";
        assert_eq!(find_rule_extent(css, 0), Some((0, 3)));
    }

    #[test]
    fn rule_extent_missing_line_returns_none() {
        let css = ".btn { color: red; }";
        assert_eq!(find_rule_extent(css, 5), None);
    }

    fn occurrences<'a>(css: &'a str, key: &str) -> Vec<&'a str> {
        selector_occurrences(css, key)
            .into_iter()
            .map(|r| &css[r.start - 1..r.end])
            .collect()
    }

    #[test]
    fn selector_occurrences_cover_every_rule_form() {
        let css = ".btn-x .btn { color: red; }\n.a,\n.btn { }\n.btn, .btn:hover { }\n\
                   @media (min-width: 1px) { .card .btn { } }\n.card { color: red; .btn { } &.btn { } }";
        assert_eq!(selector_occurrences(css, "btn").len(), 7);
        assert!(occurrences(css, "btn").iter().all(|o| *o == ".btn"));
    }

    #[test]
    fn selector_occurrences_skip_non_selector_text() {
        let css = "a[href$=\".btn\"] { content: \".btn\"; }\n/* .btn */ .x { }\n\
                   @supports selector(.btn) { }\n.x { background: url(a.btn); }\n.b\\.btn { }";
        assert!(selector_occurrences(css, "btn").is_empty());
    }

    #[test]
    fn selector_occurrences_distinguish_classes_and_ids() {
        let css = "#hero .hero { }";
        assert_eq!(occurrences(css, "#hero"), ["#hero"]);
        assert_eq!(occurrences(css, "hero"), [".hero"]);
    }

    fn parse_index(css: &str) -> CssIndex {
        let mut index = CssIndex::default();
        parse_css_content(
            css,
            0,
            Source {
                file: "t.css",
                path: "/t.css",
            },
            &mut index,
        );
        index
    }

    fn parse(css: &str) -> ClassMap {
        parse_index(css).classes
    }

    #[test]
    fn parses_media_and_layer_context() {
        let map =
            parse("@layer base {\n  @media (min-width: 1px) {\n    .btn { color: red; }\n  }\n}\n");
        let info = &map["btn"][0];
        assert_eq!(info.definition_line, 2);
        assert_eq!(info.layer.as_deref(), Some("base"));
        assert_eq!(info.media_query.as_deref(), Some("@media (min-width: 1px)"));
    }

    #[test]
    fn parses_classes_inside_functional_pseudo_classes() {
        let map = parse(".btn:is(.active, #main) { color: red; }");
        assert!(map.contains_key("btn"));
        assert!(map.contains_key("active"));
        assert!(map.contains_key("#main"));
    }

    #[test]
    fn comments_do_not_shift_line_numbers() {
        let map = parse("/* one\n two */\n.btn { color: red; }");
        assert_eq!(map["btn"][0].definition_line, 2);
    }

    #[test]
    fn custom_properties_are_indexed_from_any_selector() {
        let vars = parse_index(":root {\n  --brand: #f00;\n  --space: 4px; --font: \"a;b\", serif;\n}\nbody { --gap: 1rem }").vars;
        let brand = &vars["--brand"][0];
        assert_eq!(
            (
                brand.value.as_str(),
                brand.selector.as_str(),
                brand.definition_line
            ),
            ("#f00", ":root", 1)
        );
        assert_eq!(vars["--space"][0].definition_line, 2);
        assert_eq!(vars["--font"][0].value, "\"a;b\", serif");
        assert_eq!(vars["--gap"][0].selector, "body");
    }

    #[test]
    fn custom_properties_keep_every_definition() {
        let vars = parse_index(":root { --bg: white; }\n[data-theme=dark] { --bg: black; }").vars;
        let values: Vec<&str> = vars["--bg"].iter().map(|v| v.value.as_str()).collect();
        assert_eq!(values, ["white", "black"]);
    }

    #[test]
    fn nested_rules_are_indexed_with_resolved_selectors() {
        let map = parse(".card {\n  color: red;\n  .title { font-weight: bold; }\n  &.active, &:hover { color: blue; }\n  @media (min-width: 1px) { > .icon { width: 1px; } }\n}");
        assert_eq!(map["title"][0].selector, ".card .title");
        assert_eq!(map["title"][0].definition_line, 2);
        assert_eq!(map["active"][0].selector, ".card.active, .card:hover");
        assert_eq!(map["icon"][0].selector, ".card > .icon");
        assert_eq!(
            map["icon"][0].media_query.as_deref(),
            Some("@media (min-width: 1px)")
        );
        // The nested rules are not extra definitions of `.card`.
        assert_eq!(map["card"].len(), 1);
    }

    #[test]
    fn nesting_inside_a_selector_list_uses_is() {
        let map = parse(".a, .b { .c { color: red; } }");
        assert_eq!(map["c"][0].selector, ":is(.a, .b) .c");
    }

    #[test]
    fn commented_imports_are_not_followed() {
        assert_eq!(
            extract_imports("/* @import \"old.css\"; */\n@import \"new.css\";"),
            ["new.css"]
        );
    }

    #[test]
    fn nested_rules_are_not_read_as_declarations() {
        let vars = parse_index(".a { .b { color: red } --x: 1; }").vars;
        assert_eq!(vars["--x"][0].value, "1");
        assert_eq!(vars.len(), 1);
    }
}

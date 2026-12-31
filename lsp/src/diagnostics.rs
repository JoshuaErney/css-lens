// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

use std::collections::{HashMap, HashSet};

use lsp_types::{
    Diagnostic, DiagnosticSeverity, NumberOrString, Position, PublishDiagnosticsParams, Range, Url,
};
use serde_json::json;

use crate::css::{parse_css_content, Source};
use crate::cursor::utf16_col;
use crate::html::{attr_value_extent, extract_style_blocks, html_selector_refs};
use crate::model::{display_key, line_start, ClassMap, CssIndex};
use crate::regexes::class_attr_re;

// Stable diagnostic codes. Code actions match on these rather than on
// message text or severity, which may change.
pub const UNKNOWN_CLASS: &str = "unknown-class";
pub const UNKNOWN_ID: &str = "unknown-id";
pub const DUPLICATE_CLASS: &str = "duplicate-class";
pub const DUPLICATE_SELECTOR: &str = "duplicate-selector";
pub const UNUSED_SELECTOR: &str = "unused-selector";

/// A css-lens diagnostic with the given code.
fn diagnostic(
    range: Range,
    severity: DiagnosticSeverity,
    code: &str,
    message: String,
) -> Diagnostic {
    Diagnostic {
        range,
        severity: Some(severity),
        code: Some(NumberOrString::String(code.to_string())),
        source: Some("css-lens".to_string()),
        message,
        ..Default::default()
    }
}

/// True when `diag` is a css-lens diagnostic with the given code.
pub fn has_code(diag: &Diagnostic, code: &str) -> bool {
    diag.source.as_deref() == Some("css-lens")
        && matches!(&diag.code, Some(NumberOrString::String(c)) if c == code)
}

pub fn publish_diagnostics(uri: Url, diagnostics: Vec<Diagnostic>) -> lsp_server::Notification {
    lsp_server::Notification {
        method: "textDocument/publishDiagnostics".to_string(),
        params: serde_json::to_value(PublishDiagnosticsParams {
            uri,
            diagnostics,
            version: None,
        })
        .unwrap_or(json!({})),
    }
}

/// Diagnostics for an HTML page. `unresolved` lists the page's linked
/// stylesheets css-lens cannot read (see `LinkedStylesheets`); when there are
/// any, unknown classes and IDs may be defined there, so they are reported as
/// hints rather than errors.
pub fn all_html_diagnostics(
    text: &str,
    html_uri: &Url,
    class_map: &ClassMap,
    unresolved: &[String],
) -> Vec<Diagnostic> {
    let mut diags = diagnostics_for_html(text, html_uri, class_map, unresolved);
    diags.extend(diagnostics_for_duplicate_classes(text));
    diags
}

fn diagnostics_for_html(
    text: &str,
    html_uri: &Url,
    class_map: &ClassMap,
    unresolved: &[String],
) -> Vec<Diagnostic> {
    // Parse inline <style> blocks for any URI scheme (file://, untitled:, etc.).
    let mut inline = CssIndex::default();
    let (source_file, source_path) = match html_uri.to_file_path() {
        Ok(p) => (
            p.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
            p.to_string_lossy().into_owned(),
        ),
        Err(_) => {
            let path_str = html_uri.path();
            let file = path_str.rsplit('/').next().unwrap_or("").to_string();
            (file, html_uri.to_string())
        }
    };
    let source = Source {
        file: &source_file,
        path: &source_path,
    };
    for (base_line, content) in extract_style_blocks(text) {
        parse_css_content(&content, base_line, source, &mut inline);
    }

    let (severity, maybe_from) = match unresolved {
        [] => (DiagnosticSeverity::ERROR, String::new()),
        [one] => (
            DiagnosticSeverity::HINT,
            format!(" (it may come from {one})"),
        ),
        [first, rest @ ..] => (
            DiagnosticSeverity::HINT,
            format!(
                " (it may come from {first} or {} other stylesheet{})",
                rest.len(),
                if rest.len() == 1 { "" } else { "s" }
            ),
        ),
    };

    html_selector_refs(text)
        .into_iter()
        .filter_map(|r| {
            let lookup = r.key();
            if class_map.contains_key(&lookup) || inline.classes.contains_key(&lookup) {
                return None;
            }
            let (kind, code) = if r.is_id {
                ("id", UNKNOWN_ID)
            } else {
                ("class", UNKNOWN_CLASS)
            };
            let range = Range {
                start: Position {
                    line: r.line,
                    character: r.col_start,
                },
                end: Position {
                    line: r.line,
                    character: r.col_end,
                },
            };
            Some(diagnostic(
                range,
                severity,
                code,
                format!("Unknown CSS {kind} '{}'{maybe_from}", r.name),
            ))
        })
        .collect()
}

fn diagnostics_for_duplicate_classes(text: &str) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    // (quote char, seen names in current attr)
    let mut continuation: Option<(char, HashSet<String>)> = None;

    for (line_num, line) in text.lines().enumerate() {
        let line_num = line_num as u32;
        let mut scan_from = 0usize;

        // Handle continuation of an open multi-line attribute.
        if let Some((quote, ref mut seen)) = continuation {
            let tag_boundary = line.find('<').unwrap_or(line.len());
            let search = &line[..tag_boundary];
            match search.find(quote) {
                Some(close) => {
                    check_dup_tokens(line, line_num, 0, close, seen, &mut diags);
                    scan_from = close + quote.len_utf8();
                    continuation = None;
                }
                None if tag_boundary < line.len() => {
                    check_dup_tokens(line, line_num, 0, tag_boundary, seen, &mut diags);
                    // The '<' terminates the attr; scan the rest of this line for new attrs.
                    scan_from = tag_boundary;
                    continuation = None;
                }
                None => {
                    check_dup_tokens(line, line_num, 0, line.len(), seen, &mut diags);
                    continue; // still open
                }
            }
        }

        // Scan for new class attributes starting at scan_from.
        let shifted = &line[scan_from..];
        for cap in class_attr_re().captures_iter(shifted) {
            let Some(whole) = cap.get(0) else { continue };
            let mut seen: HashSet<String> = HashSet::new();
            let quote = cap[1].chars().next().unwrap_or('"');
            let value_start = scan_from + whole.end();
            let (value_end, open) = attr_value_extent(line, value_start, quote);
            check_dup_tokens(
                line,
                line_num,
                value_start,
                value_end,
                &mut seen,
                &mut diags,
            );
            if open {
                continuation = Some((quote, seen));
            }
        }
    }

    diags
}

fn check_dup_tokens(
    line: &str,
    line_num: u32,
    from: usize,
    to: usize,
    seen: &mut HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    if from >= to {
        return;
    }
    let value = &line[from..to];
    let mut tok_start = 0usize;
    let bytes = value.as_bytes();
    for i in 0..=bytes.len() {
        let is_sep = i == bytes.len() || bytes[i] == b' ' || bytes[i] == b'\t';
        if is_sep {
            if tok_start < i {
                let tok = &value[tok_start..i];
                if !tok.is_empty() && !seen.insert(tok.to_string()) {
                    let range = Range {
                        start: Position {
                            line: line_num,
                            character: utf16_col(line, from + tok_start),
                        },
                        end: Position {
                            line: line_num,
                            character: utf16_col(line, from + i),
                        },
                    };
                    let message = format!("class '{tok}' is already listed in this attribute");
                    diags.push(diagnostic(
                        range,
                        DiagnosticSeverity::WARNING,
                        DUPLICATE_CLASS,
                        message,
                    ));
                }
            }
            tok_start = i + 1;
        }
    }
}

/// Duplicate-selector warnings for every CSS file, keyed by source path.
///
/// A rule is a duplicate when an earlier rule in the same file has the same
/// selector (ignoring whitespace) inside the same `@media`/`@supports` and
/// `@layer` context. Rules that merely mention the same class — `.btn` and
/// `.btn:hover`, or `.card .btn` — are distinct and never flagged.
pub fn diagnostics_for_css_duplicates(class_map: &ClassMap) -> HashMap<String, Vec<Diagnostic>> {
    // A rule with several classes/IDs appears under each of their keys, so
    // collect each rule once, identified by its file and line.
    type RuleId<'a> = (&'a str, u32);
    type RuleShape<'a> = (&'a str, String, Option<&'a str>, Option<&'a str>);
    let mut rules: HashMap<RuleId, RuleShape> = HashMap::new();
    for info in class_map.values().flatten() {
        rules
            .entry((info.source_path.as_str(), info.definition_line))
            .or_insert_with(|| {
                (
                    info.source_path.as_str(),
                    normalize_selector(&info.selector),
                    info.media_query.as_deref(),
                    info.layer.as_deref(),
                )
            });
    }

    let mut by_shape: HashMap<RuleShape, Vec<u32>> = HashMap::new();
    for ((_, line), shape) in rules {
        by_shape.entry(shape).or_default().push(line);
    }

    let mut out: HashMap<String, Vec<Diagnostic>> = HashMap::new();
    for ((source_path, selector, _, _), mut lines) in by_shape {
        lines.sort_unstable();
        for line in lines.into_iter().skip(1) {
            let message = format!("'{selector}' is already defined earlier in this file");
            out.entry(source_path.to_string())
                .or_default()
                .push(diagnostic(
                    line_start(line),
                    DiagnosticSeverity::WARNING,
                    DUPLICATE_SELECTOR,
                    message,
                ));
        }
    }

    out
}

/// Collapses runs of whitespace so `.a  >\n.b` and `.a > .b` compare equal.
fn normalize_selector(selector: &str) -> String {
    selector.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns hint-level diagnostics, keyed by CSS source path, for selectors
/// that `is_used` reports as unreferenced. They are intentionally soft —
/// classes added by other means (templates, frameworks) will appear unused.
pub fn diagnostics_for_unused(
    class_map: &ClassMap,
    is_used: impl Fn(&str) -> bool,
) -> HashMap<String, Vec<Diagnostic>> {
    let mut out: HashMap<String, Vec<Diagnostic>> = HashMap::new();

    for (name, infos) in class_map {
        if is_used(name) {
            continue;
        }
        let display = display_key(name);

        for info in infos {
            out.entry(info.source_path.clone())
                .or_default()
                .push(diagnostic(
                    line_start(info.definition_line),
                    DiagnosticSeverity::HINT,
                    UNUSED_SELECTOR,
                    format!("'{display}' is not used in any HTML file"),
                ));
        }
    }

    out
}

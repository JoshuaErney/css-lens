use std::collections::HashSet;

use lsp_server::{RequestId, Response};
use lsp_types::{Hover, HoverContents, HoverParams, MarkupContent, MarkupKind};
use serde_json::json;

use crate::css::is_css_path;
use crate::cursor::{cursor_context, in_attr_before, style_context, word_at_ctx, StyleContext};
use crate::model::{ClassInfo, CssIndex, VarInfo};
use crate::regexes::{class_attr_re, color_re, id_attr_re, style_attr_re};
use crate::selector::{occurrences_in_selector, specificity, split_selector_list, Specificity};
use crate::server::ServerState;

pub fn hover(
    id: RequestId,
    params: HoverParams,
    state: &ServerState,
    scope: &CssIndex,
) -> Response {
    let uri = &params.text_document_position_params.text_document.uri;
    let pos = params.text_document_position_params.position;

    let text = match state.documents.get(uri) {
        Some(t) => t,
        None => return Response::new_ok(id, json!(null)),
    };

    let (before, line, col) = match cursor_context(text, pos) {
        Some(ctx) => ctx,
        None => return Response::new_ok(id, json!(null)),
    };

    // CSS file hover: show declared value when cursor is on a --custom-property.
    if uri.to_file_path().is_ok_and(|p| is_css_path(&p)) {
        if let Some(w) = word_at_ctx(line, col) {
            if w.starts_with("--") {
                if let Some(defs) = state.css.vars.get(w.as_str()) {
                    return markdown(id, var_markdown(&w, defs));
                }
            }
        }
        return Response::new_ok(id, json!(null));
    }

    // style="..." — hover over CSS variables or animation-name keyframe names
    if in_attr_before(&before, style_attr_re()) {
        let word = word_at_ctx(line, col);
        // CSS variable hover (--foo) takes priority
        if let Some(ref w) = word {
            if w.starts_with("--") {
                // Only declarations the page can see: its linked stylesheets and
                // inline <style> blocks, or every stylesheet when it links none.
                return match scope.vars.get(w.as_str()) {
                    Some(defs) => markdown(id, var_markdown(w, defs)),
                    None => Response::new_ok(id, json!(null)),
                };
            }
        }
        // animation-name value hover
        if let (Some(name), StyleContext::PropertyValue { property, .. }) =
            (word.as_deref(), style_context(text, pos))
        {
            if property == "animation-name" {
                if let Some(info) = scope.keyframes.get(name).and_then(|defs| defs.last()) {
                    return markdown(
                        id,
                        format!(
                            "**@keyframes {name}** — {}:{}",
                            info.source_file,
                            info.definition_line + 1
                        ),
                    );
                }
            }
        }
        return Response::new_ok(id, json!(null));
    }

    let lookup_key = if in_attr_before(&before, class_attr_re()) {
        match word_at_ctx(line, col) {
            Some(w) => w,
            None => return Response::new_ok(id, json!(null)),
        }
    } else if in_attr_before(&before, id_attr_re()) {
        match word_at_ctx(line, col) {
            Some(w) => format!("#{w}"),
            None => return Response::new_ok(id, json!(null)),
        }
    } else {
        return Response::new_ok(id, json!(null));
    };

    let infos = match scope.classes.get(&lookup_key) {
        Some(v) if !v.is_empty() => v,
        _ => return Response::new_ok(id, json!(null)),
    };

    markdown(id, class_markdown(&lookup_key, infos))
}

/// Hover text for a class or ID: each rule that defines it, with its
/// location, enclosing `@media`/`@layer`, specificity, and body.
fn class_markdown(key: &str, infos: &[ClassInfo]) -> String {
    if let [info] = infos {
        let mq = info
            .media_query
            .as_deref()
            .map(|mq| format!("\n_inside_ `{mq}`"))
            .unwrap_or_default();
        let layer = info
            .layer
            .as_deref()
            .map(|l| format!("\n_in `@layer {l}`_"))
            .unwrap_or_default();
        let colors = color_summary(&info.properties);
        let colors = if colors.is_empty() {
            String::new()
        } else {
            format!("\n\nColors: {colors}")
        };
        return format!(
            "**{key}** — {}{mq}{layer}\n\nSpecificity: {}{colors}\n\n{}",
            location(info),
            specificity_label(info, key),
            rule_block(info),
        );
    }
    let mut parts = vec![format!("**{key}** — {} definitions\n", infos.len())];
    for (i, info) in infos.iter().enumerate() {
        let mq = info
            .media_query
            .as_deref()
            .map(|mq| format!(" _(inside `{mq}`)_"))
            .unwrap_or_default();
        let layer = info
            .layer
            .as_deref()
            .map(|l| format!(" _(@layer {l})_"))
            .unwrap_or_default();
        parts.push(format!(
            "**{}.** {}{mq}{layer} — Specificity: {}\n{}",
            i + 1,
            location(info),
            specificity_label(info, key),
            rule_block(info),
        ));
    }
    parts.join("\n\n")
}

/// `file.css:12`, with a 1-based line.
fn location(info: &ClassInfo) -> String {
    format!("{}:{}", info.source_file, info.definition_line + 1)
}

/// The rule as a CSS code block.
fn rule_block(info: &ClassInfo) -> String {
    format!("```css\n{} {{\n{}\n}}\n```", info.selector, info.properties)
}

fn specificity_label(info: &ClassInfo, key: &str) -> String {
    let (a, b, c) = specificity_for(&info.selector, key);
    format!("`({a},{b},{c})`")
}

/// Hover text for a custom property, listing every declaration with the rule
/// it sits in, so theme overrides like `[data-theme="dark"]` are visible.
fn var_markdown(name: &str, defs: &[VarInfo]) -> String {
    if let [def] = defs {
        return format!(
            "**{name}** — {}:{} in `{}`\n\n```css\n{name}: {};\n```",
            def.source_file,
            def.definition_line + 1,
            def.selector,
            def.value,
        );
    }
    let mut parts = vec![format!("**{name}** — {} definitions", defs.len())];
    for (i, def) in defs.iter().enumerate() {
        parts.push(format!(
            "**{}.** {}:{} in `{}`\n```css\n{name}: {};\n```",
            i + 1,
            def.source_file,
            def.definition_line + 1,
            def.selector,
            def.value,
        ));
    }
    parts.join("\n\n")
}

fn markdown(id: RequestId, value: String) -> Response {
    let hover = Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: None,
    };
    Response::new_ok(id, serde_json::to_value(hover).unwrap_or(json!(null)))
}

// ---------------------------------------------------------------------------
// Hover helpers
// ---------------------------------------------------------------------------

/// Specificity of the selector in a list that mentions `key` (the hovered
/// class or ID), or of the first one: `.a, #b .btn` on `btn` → `(1,1,0)`.
fn specificity_for(selector: &str, key: &str) -> Specificity {
    let parts = split_selector_list(selector);
    let part = parts
        .iter()
        .find(|p| !occurrences_in_selector(p, key).is_empty())
        .or(parts.first())
        .copied()
        .unwrap_or(selector);
    specificity(part)
}

/// Returns a formatted string of unique color values found in `properties`.
fn color_summary(properties: &str) -> String {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut order: Vec<&str> = Vec::new();
    for m in color_re().find_iter(properties) {
        let v = m.as_str();
        if seen.insert(v) {
            order.push(v);
        }
    }
    order
        .into_iter()
        .map(|c| format!("`{c}`"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_summary_dedupes_in_order() {
        let props = "color: #fff;\nbackground: rgb(0, 0, 0);\nborder-color: #fff;";
        assert_eq!(color_summary(props), "`#fff` `rgb(0, 0, 0)`");
    }
}

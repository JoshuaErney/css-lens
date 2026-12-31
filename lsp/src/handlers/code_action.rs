use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use lsp_server::{RequestId, Response};
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams, Diagnostic, Position, Range,
    TextEdit, Url, WorkspaceEdit,
};
use serde_json::json;

use crate::css::find_rule_extent;
use crate::cursor::is_valid_css_ident;
use crate::diagnostics::{diagnostic_key, has_code, UNKNOWN_CLASS, UNKNOWN_ID, UNUSED_SELECTOR};
use crate::model::{display_key, ClassMap, CssIndex};
use crate::server::ServerState;
use crate::workspace::document_text;

pub fn code_action(id: RequestId, params: CodeActionParams, state: &ServerState) -> Response {
    let class_map = &state.css.classes;
    let documents = &state.documents;
    let doc_uri = &params.text_document.uri;
    let mut actions: Vec<CodeActionOrCommand> = Vec::new();

    for diag in &params.context.diagnostics {
        // Unknown class/ID, whether reported as an error or (on pages linking
        // stylesheets css-lens cannot read) as a hint.
        let is_id = has_code(diag, UNKNOWN_ID);
        if !is_id && !has_code(diag, UNKNOWN_CLASS) {
            continue;
        }

        // Guard against CSS injection — only proceed if the name is a safe identifier.
        let name = match selector_key(diag) {
            Some(key) => key.trim_start_matches('#').to_string(),
            None => continue,
        };
        if !is_valid_css_ident(&name) {
            continue;
        }

        let linked = state
            .page_scope(doc_uri)
            .and_then(|s| s.linked_index.as_ref());
        let Some(target_css) = find_target_css_file(doc_uri, class_map, linked) else {
            continue;
        };
        let Ok(css_uri) = Url::from_file_path(&target_css) else {
            continue;
        };

        // The open buffer, when there is one, so the rule lands at its real end.
        let css_content = document_text(documents, &css_uri, &target_css).unwrap_or_default();
        let last_line = css_content.lines().count() as u32;
        let needs_newline = !css_content.ends_with('\n');
        let prefix = if is_id { "#" } else { "." };
        let new_rule = format!(
            "{}{prefix}{name} {{\n  \n}}\n",
            if needs_newline { "\n" } else { "" }
        );
        let file_name = target_css
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("CSS file");

        let action = CodeAction {
            title: format!(
                "Create CSS {}{}{name} in {file_name}",
                if is_id { "id " } else { "class " },
                prefix
            ),
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(vec![diag.clone()]),
            is_preferred: Some(true),
            edit: Some(WorkspaceEdit {
                changes: Some(HashMap::from([(
                    css_uri,
                    vec![TextEdit {
                        range: Range {
                            start: Position {
                                line: last_line,
                                character: 0,
                            },
                            end: Position {
                                line: last_line,
                                character: 0,
                            },
                        },
                        new_text: new_rule,
                    }],
                )])),
                ..Default::default()
            }),
            ..Default::default()
        };
        actions.push(CodeActionOrCommand::CodeAction(action));
    }

    // ── Remove unused rule (HINT diagnostics, triggered from a CSS file) ───
    //
    // The diagnostics passed here are only those overlapping the cursor range,
    // so `hinted_lines` is naturally scoped to the lines the user is acting on.
    let mut hinted_lines: HashSet<u32> = HashSet::new();
    let mut hint_keys: HashSet<String> = HashSet::new();
    for d in params
        .context
        .diagnostics
        .iter()
        .filter(|d| has_code(d, UNUSED_SELECTOR))
    {
        hinted_lines.insert(d.range.start.line);
        if let Some(key) = selector_key(d) {
            hint_keys.insert(key);
        }
    }

    if !hint_keys.is_empty() {
        // Group hinted keys by (source_path, definition_line), restricted to
        // lines that actually have a HINT diagnostic in this request.
        // Only rules in the requesting file: the same name may be defined on
        // the same line number of another stylesheet.
        let request_path = doc_uri
            .to_file_path()
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let mut rule_blocks: HashMap<(String, u32), HashSet<String>> = HashMap::new();
        for key in &hint_keys {
            if let Some(infos) = class_map.get(key.as_str()) {
                for info in infos {
                    let in_request_file =
                        request_path.as_deref() == Some(info.source_path.as_str());
                    if in_request_file && hinted_lines.contains(&info.definition_line) {
                        rule_blocks
                            .entry((info.source_path.clone(), info.definition_line))
                            .or_default()
                            .insert(key.clone());
                    }
                }
            }
        }

        for ((source_path, def_line), hinted_at_block) in &rule_blocks {
            // Guard: if any co-selector at this (source_path, def_line) is still
            // in use (no HINT for it), we must not delete the shared rule block.
            let all_unused = class_map.iter().all(|(key, infos)| {
                let at_block = infos
                    .iter()
                    .any(|i| i.source_path == *source_path && i.definition_line == *def_line);
                !at_block || hint_keys.contains(key.as_str())
            });
            if !all_unused {
                continue;
            }

            let css_path = Path::new(source_path);
            let css_uri = match Url::from_file_path(css_path) {
                Ok(u) => u,
                Err(_) => continue,
            };
            // Prefer the editor's live buffer so def_line stays in sync with
            // the WorkspaceEdit target even when the CSS file has unsaved edits.
            let Some(content) = document_text(documents, &css_uri, css_path) else {
                continue;
            };
            let (start_line, end_line) = match find_rule_extent(&content, *def_line) {
                Some(e) => e,
                None => continue,
            };

            // Clamp to a valid end position so the edit range is never out of bounds.
            let total_lines = content.lines().count() as u32;
            let (end_edit_line, end_edit_char) = if end_line + 1 < total_lines {
                (end_line + 1, 0)
            } else {
                let last_len = content.lines().last().map(|l| l.len() as u32).unwrap_or(0);
                (end_line, last_len)
            };

            let file_name = css_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("CSS file");

            let mut selectors: Vec<String> =
                hinted_at_block.iter().map(|k| display_key(k)).collect();
            selectors.sort();
            let display = selectors.join(", ");

            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Remove unused rule '{display}' from {file_name}"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: None,
                is_preferred: Some(false),
                edit: Some(WorkspaceEdit {
                    changes: Some(HashMap::from([(
                        css_uri,
                        vec![TextEdit {
                            range: Range {
                                start: Position {
                                    line: start_line,
                                    character: 0,
                                },
                                end: Position {
                                    line: end_edit_line,
                                    character: end_edit_char,
                                },
                            },
                            new_text: String::new(),
                        }],
                    )])),
                    ..Default::default()
                }),
                ..Default::default()
            }));
        }
    }

    Response::new_ok(id, serde_json::to_value(actions).unwrap_or(json!([])))
}

/// The selector key (bare class name or `#`-prefixed ID) a diagnostic is
/// about. It comes from the diagnostic's `data`; for clients that do not send
/// `data` back, it is read from the message instead.
fn selector_key(diag: &Diagnostic) -> Option<String> {
    if let Some(key) = diagnostic_key(diag) {
        return Some(key.to_string());
    }
    let quoted = extract_quoted(&diag.message)?;
    if has_code(diag, UNKNOWN_ID) {
        Some(format!("#{quoted}"))
    } else if has_code(diag, UNUSED_SELECTOR) {
        // Shown as `.btn` or `#hero`; class keys have no `.`.
        Some(
            quoted
                .strip_prefix('.')
                .map_or(quoted.clone(), str::to_string),
        )
    } else {
        Some(quoted)
    }
}

/// Extracts the first single-quoted token from a message like `"Unknown CSS class 'btn'"`.
/// Using find twice (not rfind) ensures we always get the FIRST quoted span,
/// so messages with multiple quoted tokens don't produce garbage extractions.
fn extract_quoted(msg: &str) -> Option<String> {
    let start = msg.find('\'')? + 1;
    let end = start + msg[start..].find('\'')?;
    if end <= start {
        return None;
    }
    Some(msg[start..end].to_string())
}

/// Returns the CSS file path that is most likely the right target for a new
/// rule. Preference order:
///   1. A stylesheet the page links (`linked`) in the page's directory
///   2. Any stylesheet the page links
///   3. Any stylesheet in the page's directory
///   4. Any known stylesheet
///
/// Ties are broken by path, so the choice is stable between requests.
fn find_target_css_file(
    doc_uri: &Url,
    class_map: &ClassMap,
    linked: Option<&CssIndex>,
) -> Option<PathBuf> {
    let html_path = doc_uri.to_file_path().ok()?;
    let html_dir = html_path.parent()?;
    let paths = |classes: &ClassMap| -> BTreeSet<PathBuf> {
        classes
            .values()
            .flatten()
            .map(|i| PathBuf::from(&i.source_path))
            .collect()
    };
    let in_dir = |p: &&PathBuf| p.parent() == Some(html_dir);

    if let Some(linked) = linked {
        let linked = paths(&linked.classes);
        if let Some(p) = linked.iter().find(in_dir).or(linked.iter().next()) {
            return Some(p.clone());
        }
    }
    let all = paths(class_map);
    all.iter().find(in_dir).or(all.iter().next()).cloned()
}

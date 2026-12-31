use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::PathBuf;

use lsp_server::{ErrorCode, RequestId, Response};
use lsp_types::{Position, RenameParams, TextEdit, Url, WorkspaceEdit};
use serde_json::json;

use super::attr_key_at;
use crate::css::{is_css_path, selector_occurrences};
use crate::cursor::{
    byte_offset_to_position, is_valid_css_ident, position_to_byte_offset, word_at,
};
use crate::html::{html_selector_refs, style_block_ranges};
use crate::js::js_rename_ranges;
use crate::server::ServerState;
use crate::workspace::{walk_files, HTML_EXTENSIONS, JS_EXTENSIONS};

/// When the cursor is on a class or ID name in a selector of a CSS file,
/// returns its class_map key (bare name for classes, `#name` for IDs). Works
/// anywhere in a selector, including later lines of a multi-line selector list.
fn css_selector_at_cursor(uri: &Url, text: &str, pos: Position) -> Option<String> {
    let path = uri.to_file_path().ok()?;
    if !is_css_path(&path) {
        return None;
    }
    let offset = position_to_byte_offset(text, pos)?;
    let bare = word_at(text, pos)?;
    let id_key = format!("#{bare}");
    [bare, id_key].into_iter().find(|key| {
        selector_occurrences(text, key)
            .iter()
            .any(|r| r.start <= offset && offset <= r.end)
    })
}

/// Collects the edits of one rename, one file at a time.
struct RenameEdits<'a> {
    new_name: &'a str,
    changes: HashMap<Url, Vec<TextEdit>>,
}

impl RenameEdits<'_> {
    /// Replaces each byte range of `text` (the contents of `uri`) with the new name.
    fn add_ranges(
        &mut self,
        uri: &Url,
        text: &str,
        ranges: impl IntoIterator<Item = Range<usize>>,
    ) {
        for r in ranges {
            let range = lsp_types::Range {
                start: byte_offset_to_position(text, r.start),
                end: byte_offset_to_position(text, r.end),
            };
            self.changes.entry(uri.clone()).or_default().push(TextEdit {
                range,
                new_text: self.new_name.to_string(),
            });
        }
    }
}

pub fn rename(id: RequestId, params: RenameParams, state: &ServerState) -> Response {
    let uri = &params.text_document_position.text_document.uri;
    let pos = params.text_document_position.position;
    let new_name = &params.new_name;

    if !is_valid_css_ident(new_name) {
        return Response::new_err(
            id,
            ErrorCode::InvalidParams as i32,
            format!("'{new_name}' is not a valid CSS identifier"),
        );
    }

    let text = match state.documents.get(uri) {
        Some(t) => t,
        None => return Response::new_ok(id, json!(null)),
    };

    let lookup_key = match attr_key_at(text, pos).or_else(|| css_selector_at_cursor(uri, text, pos))
    {
        Some(k) => k,
        None => return Response::new_ok(id, json!(null)),
    };
    let bare = lookup_key.strip_prefix('#').unwrap_or(&lookup_key);

    let mut edits = RenameEdits {
        new_name,
        changes: HashMap::new(),
    };

    // Stylesheets: every file that uses the name in a selector, plus the
    // requesting file when it is one. Open buffers win over the file on disk.
    let mut css_paths: HashSet<PathBuf> = state
        .css
        .classes
        .get(&lookup_key)
        .into_iter()
        .flatten()
        .map(|info| PathBuf::from(&info.source_path))
        .collect();
    if let Ok(path) = uri.to_file_path() {
        if is_css_path(&path) {
            css_paths.insert(path);
        }
    }
    for path in css_paths {
        let Ok(css_uri) = Url::from_file_path(&path) else {
            continue;
        };
        let content = match state.documents.get(&css_uri) {
            Some(t) => t.clone(),
            None => match fs::read_to_string(&path) {
                Ok(c) => c,
                Err(_) => continue,
            },
        };
        edits.add_ranges(
            &css_uri,
            &content,
            selector_occurrences(&content, &lookup_key),
        );
    }

    // HTML: class/id attribute tokens and selectors in inline <style> blocks.
    let root = state.root.as_deref();
    walk_files(root, HTML_EXTENSIONS, &state.documents, |html_uri, html| {
        for r in html_selector_refs(html) {
            if r.key() == lookup_key {
                let range = lsp_types::Range {
                    start: Position {
                        line: r.line,
                        character: r.col_start,
                    },
                    end: Position {
                        line: r.line,
                        character: r.col_end,
                    },
                };
                edits
                    .changes
                    .entry(html_uri.clone())
                    .or_default()
                    .push(TextEdit {
                        range,
                        new_text: new_name.clone(),
                    });
            }
        }
        for block in style_block_ranges(html) {
            let in_block = selector_occurrences(&html[block.clone()], &lookup_key);
            edits.add_ranges(
                html_uri,
                html,
                in_block
                    .into_iter()
                    .map(|r| r.start + block.start..r.end + block.start),
            );
        }
    });

    // JavaScript: the DOM calls css-lens recognizes (classList, querySelector, ...).
    walk_files(root, JS_EXTENSIONS, &state.documents, |js_uri, js| {
        edits.add_ranges(js_uri, js, js_rename_ranges(js, &lookup_key));
    });

    // Nothing to do when the name already is the new name.
    if bare == new_name {
        edits.changes.clear();
    }

    let edit = WorkspaceEdit {
        changes: Some(edits.changes),
        ..Default::default()
    };
    Response::new_ok(id, serde_json::to_value(edit).unwrap_or(json!(null)))
}

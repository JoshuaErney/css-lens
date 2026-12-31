// ---------------------------------------------------------------------------
// Server state and request / notification routing
// ---------------------------------------------------------------------------

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lsp_server::{ErrorCode, Notification, Request, RequestId, Response};
use lsp_types::{
    CodeActionParams, CodeLensParams, CompletionParams, Diagnostic, DidChangeTextDocumentParams,
    DidChangeWatchedFilesParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams, DocumentSymbolParams,
    FileChangeType, GotoDefinitionParams, HoverParams, ReferenceParams, RenameParams, Url, WorkspaceSymbolParams,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::css::{is_css_path, reload_css_file, reload_keyframes_file, scan_directory, scan_keyframes};
use crate::diagnostics::{all_html_diagnostics, diagnostics_for_css_duplicates, diagnostics_for_unused, publish_diagnostics};
use crate::handlers::{code_action, completion, hover, navigation, rename, symbols};
use crate::html::{build_document_index, build_scoped_index, html_selector_refs, is_html_uri, linked_stylesheets};
use crate::model::{CssIndex, DocumentMap, KeyframesMap};
use crate::workspace::{has_extension, is_workspace_file, WorkspaceIndex, HTML_EXTENSIONS, JS_EXTENSIONS};

#[cfg(test)]
mod tests;

pub struct ServerState {
    pub root: Option<PathBuf>,
    /// Selectors and custom properties from every workspace stylesheet.
    pub css: CssIndex,
    pub keyframes_map: KeyframesMap,
    pub documents: DocumentMap,
    pub index: WorkspaceIndex,
    /// The CSS diagnostics last published for each file, so HTML edits only
    /// re-publish the files whose duplicate warnings or unused hints changed.
    published_css: HashMap<String, Vec<Diagnostic>>,
}

/// Selectors and custom properties visible from the requesting document. For
/// an HTML file these are scoped to its linked stylesheets plus inline
/// `<style>` blocks; otherwise they are the global index.
pub type DocMaps<'a> = Cow<'a, CssIndex>;

fn with_params<P: DeserializeOwned>(
    id: RequestId,
    params: Value,
    handler: impl FnOnce(RequestId, P) -> Response,
) -> Response {
    match serde_json::from_value::<P>(params) {
        Ok(p) => handler(id, p),
        Err(e) => Response::new_err(id, ErrorCode::InvalidParams as i32, e.to_string()),
    }
}

impl ServerState {
    pub fn new(root: Option<PathBuf>) -> Self {
        let mut css = CssIndex::default();
        let mut keyframes_map = KeyframesMap::new();
        let mut index = WorkspaceIndex::default();
        if let Some(ref root) = root {
            scan_directory(root, &mut css);
            keyframes_map = scan_keyframes(root);
            index = WorkspaceIndex::build(root);
        }
        ServerState { root, css, keyframes_map, documents: DocumentMap::new(), index, published_css: HashMap::new() }
    }

    /// Notifications to send once the client is initialized: the duplicate
    /// warnings and unused hints for every indexed stylesheet.
    pub fn initial_notifications(&mut self) -> Vec<Notification> {
        self.css_diagnostics(true, &[])
    }

    pub fn handle_request(&self, req: Request) -> Response {
        let Request { id, method, params } = req;
        match method.as_str() {
            "textDocument/completion" => with_params(id, params, |id, p: CompletionParams| {
                let maps = self.doc_maps(&p.text_document_position.text_document.uri);
                completion::completion(id, p, self, &maps)
            }),
            "textDocument/hover" => with_params(id, params, |id, p: HoverParams| {
                let maps = self.doc_maps(&p.text_document_position_params.text_document.uri);
                hover::hover(id, p, self, &maps)
            }),
            "textDocument/definition" => with_params(id, params, |id, p: GotoDefinitionParams| {
                let maps = self.doc_maps(&p.text_document_position_params.text_document.uri);
                navigation::definition(id, p, self, &maps)
            }),
            "textDocument/references" => with_params(id, params, |id, p: ReferenceParams| {
                navigation::references(id, p, self)
            }),
            "textDocument/rename" => with_params(id, params, |id, p: RenameParams| rename::rename(id, p, self)),
            "textDocument/codeAction" => with_params(id, params, |id, p: CodeActionParams| {
                code_action::code_action(id, p, self)
            }),
            "textDocument/documentSymbol" => with_params(id, params, |id, p: DocumentSymbolParams| {
                symbols::document_symbol(id, p, self)
            }),
            "textDocument/codeLens" => with_params(id, params, |id, p: CodeLensParams| {
                symbols::code_lens(id, p, self)
            }),
            "workspace/symbol" => with_params(id, params, |id, p: WorkspaceSymbolParams| {
                symbols::workspace_symbol(id, p, self)
            }),
            _ => Response::new_err(id, ErrorCode::MethodNotFound as i32, format!("method not found: {method}")),
        }
    }

    pub fn handle_notification(&mut self, method: &str, params: Value) -> Vec<Notification> {
        let mut out: Vec<Notification> = Vec::new();

        match method {
            "textDocument/didOpen" => {
                if let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(params) {
                    self.document_changed(p.text_document.uri, p.text_document.text, &mut out);
                }
            }
            "textDocument/didChange" => {
                if let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(params) {
                    if let Some(last) = p.content_changes.into_iter().last() {
                        self.document_changed(p.text_document.uri, last.text, &mut out);
                    }
                }
            }
            "textDocument/didClose" => {
                if let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(params) {
                    let uri = p.text_document.uri;
                    self.documents.remove(&uri);
                    // Without a buffer, the file's usage falls back to its contents on disk.
                    if let Some(path) = self.indexed_html_path(&uri) {
                        self.index.reload_html(&path);
                    }
                    // An HTML page's diagnostics belong to its buffer, so they go
                    // with it. A stylesheet keeps its duplicate and unused-selector
                    // diagnostics, which describe the workspace, not the buffer.
                    if is_html_uri(&uri) {
                        out.extend(self.css_diagnostics(false, &[]));
                        out.push(publish_diagnostics(uri, vec![]));
                    }
                }
            }
            "workspace/didChangeWatchedFiles" => {
                if let Ok(p) = serde_json::from_value::<DidChangeWatchedFilesParams>(params) {
                    self.files_changed(p, &mut out);
                }
            }
            _ => {}
        }

        out
    }

    fn doc_maps(&self, uri: &Url) -> DocMaps<'_> {
        let scoped = if is_html_uri(uri) {
            uri.to_file_path().ok().and_then(|path| {
                let text = self.documents.get(uri)?;
                build_document_index(&self.css, &path, text, self.root.as_deref())
            })
        } else {
            None
        };
        scoped.map_or(Cow::Borrowed(&self.css), Cow::Owned)
    }

    /// The path of an HTML document that belongs in the usage index.
    fn indexed_html_path(&self, uri: &Url) -> Option<PathBuf> {
        let root = self.root.as_deref()?;
        if !is_html_uri(uri) {
            return None;
        }
        let path = uri.to_file_path().ok()?;
        is_workspace_file(root, &path).then_some(path)
    }

    fn document_changed(&mut self, uri: Url, text: String, out: &mut Vec<Notification>) {
        let is_html = is_html_uri(&uri);
        if is_html {
            out.push(self.html_diagnostics(&uri, &text));
            if let Some(path) = self.indexed_html_path(&uri) {
                self.index.set_html(path, &text);
            }
        }
        self.documents.insert(uri, text);
        // Selector usage changed, so unused hints in the stylesheets may have too.
        if is_html {
            out.extend(self.css_diagnostics(false, &[]));
        }
    }

    fn html_diagnostics(&self, uri: &Url, text: &str) -> Notification {
        let linked = uri.to_file_path().ok().map(|path| linked_stylesheets(&path, text, self.root.as_deref()));
        let scoped = linked.as_ref().and_then(|l| build_scoped_index(&self.css, &l.reachable));
        let effective = scoped.as_ref().map_or(&self.css.classes, |scoped| &scoped.classes);
        let unresolved = linked.as_ref().map_or(&[][..], |l| &l.unresolved[..]);
        publish_diagnostics(uri.clone(), all_html_diagnostics(text, uri, effective, unresolved))
    }

    fn files_changed(&mut self, params: DidChangeWatchedFilesParams, out: &mut Vec<Notification>) {
        let mut css_changes: Vec<(PathBuf, FileChangeType)> = Vec::new();
        let mut js_changed = false;
        let mut html_changed = false;

        for change in params.changes {
            let Ok(path) = change.uri.to_file_path() else { continue };
            if is_css_path(&path) {
                css_changes.push((path, change.typ));
                continue;
            }
            if !self.root.as_deref().is_some_and(|root| is_workspace_file(root, &path)) {
                continue;
            }
            if has_extension(&path, HTML_EXTENSIONS) {
                // An open buffer is authoritative over the file on disk.
                if !self.documents.contains_key(&change.uri) {
                    self.index.reload_html(&path);
                    html_changed = true;
                }
            } else if has_extension(&path, JS_EXTENSIONS) {
                self.index.reload_js(&path);
                js_changed = true;
            }
        }

        if !css_changes.is_empty() {
            for (path, typ) in &css_changes {
                reload_css_file(path, *typ, &mut self.css);
                reload_keyframes_file(path, *typ, &mut self.keyframes_map);
            }

            // Refresh HTML diagnostics since the class map changed.
            for (uri, text) in &self.documents {
                if is_html_uri(uri) {
                    out.push(self.html_diagnostics(uri, text));
                }
            }
        }

        if !css_changes.is_empty() || js_changed {
            let changed: Vec<PathBuf> = css_changes.into_iter().map(|(path, _)| path).collect();
            out.extend(self.css_diagnostics(true, &changed));
        } else if html_changed {
            out.extend(self.css_diagnostics(false, &[]));
        }
    }

    /// Publishes duplicate-selector warnings and unused-selector hints for every
    /// indexed CSS file, plus each path in `also` (so a deleted file is cleared).
    /// A publish replaces a file's whole diagnostic set, so both kinds must be
    /// sent together or one would overwrite the other.
    ///
    /// With `force` every file is published; otherwise only files whose
    /// diagnostics differ from the last publish, so typing in HTML stays quiet.
    fn css_diagnostics(&mut self, force: bool, also: &[PathBuf]) -> Vec<Notification> {
        let mut by_file: HashMap<String, Vec<Diagnostic>> = HashMap::new();
        for info in self.css.classes.values().flatten() {
            by_file.entry(info.source_path.clone()).or_default();
        }
        for path in also {
            by_file.entry(path.to_string_lossy().into_owned()).or_default();
        }
        // Files that had diagnostics before must be cleared if they have none now.
        for path in self.published_css.keys() {
            by_file.entry(path.clone()).or_default();
        }
        for (source_path, diags) in diagnostics_for_css_duplicates(&self.css.classes) {
            by_file.entry(source_path).or_default().extend(diags);
        }
        for (source_path, hints) in self.unused_hints() {
            by_file.entry(source_path).or_default().extend(hints);
        }

        let mut out = Vec::new();
        for (source_path, mut diags) in by_file {
            // A stable order makes the comparison with the last publish meaningful.
            diags.sort_by(|a, b| (a.range.start.line, &a.message).cmp(&(b.range.start.line, &b.message)));
            let unchanged = self.published_css.get(&source_path).map_or(diags.is_empty(), |last| *last == diags);
            if unchanged && !force {
                continue;
            }
            let Ok(uri) = Url::from_file_path(Path::new(&source_path)) else { continue };
            out.push(publish_diagnostics(uri, diags.clone()));
            if diags.is_empty() {
                self.published_css.remove(&source_path);
            } else {
                self.published_css.insert(source_path, diags);
            }
        }
        out
    }

    /// Unused-selector hints, judged against every workspace HTML file (via the
    /// usage index), open HTML buffers outside the workspace, and JS references.
    /// No hints are produced when there is no HTML at all to judge against.
    fn unused_hints(&self) -> HashMap<String, Vec<Diagnostic>> {
        let mut has_html = self.index.has_html();
        let mut unindexed: HashSet<String> = HashSet::new();
        for (uri, text) in &self.documents {
            if !is_html_uri(uri) {
                continue;
            }
            has_html = true;
            if self.indexed_html_path(uri).is_none() {
                unindexed.extend(html_selector_refs(text).iter().map(|r| r.key()));
            }
        }
        if !has_html {
            return HashMap::new();
        }

        let js_refs: HashSet<&str> = self.index.js_refs().map(String::as_str).collect();
        diagnostics_for_unused(&self.css.classes, |key| {
            self.index.usage_count(key) > 0 || unindexed.contains(key) || js_refs.contains(key)
        })
    }
}

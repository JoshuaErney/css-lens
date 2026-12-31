// ---------------------------------------------------------------------------
// Server state and request / notification routing
// ---------------------------------------------------------------------------

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lsp_server::{ErrorCode, Notification, Request, RequestId, Response};
use lsp_types::{
    CodeActionParams, CodeLensParams, CompletionParams, Diagnostic, DidChangeTextDocumentParams,
    DidChangeWatchedFilesParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DocumentSymbolParams, FileChangeType, GotoDefinitionParams, HoverParams, ReferenceParams,
    RenameParams, Url, WorkspaceSymbolParams,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::css::{is_css_path, reload_css_file, scan_directory};
use crate::diagnostics::{
    all_html_diagnostics, diagnostics_for_css_duplicates, diagnostics_for_unused,
    publish_diagnostics,
};
use crate::handlers::{code_action, completion, hover, navigation, rename, symbols};
use crate::html::{html_selector_refs, is_html_uri, PageScope};
use crate::model::{CssIndex, DocumentMap};
use crate::workspace::{
    has_extension, is_workspace_file, WorkspaceIndex, HTML_EXTENSIONS, JS_EXTENSIONS,
};

#[cfg(test)]
mod tests;

pub struct ServerState {
    pub root: Option<PathBuf>,
    /// Selectors, custom properties and `@keyframes` from every workspace
    /// stylesheet.
    pub css: CssIndex,
    pub documents: DocumentMap,
    /// The stylesheet scope of each open HTML page.
    scopes: HashMap<Url, PageScope>,
    pub index: WorkspaceIndex,
    /// The CSS diagnostics last published for each file, so HTML edits only
    /// re-publish the files whose duplicate warnings or unused hints changed.
    published_css: HashMap<String, Vec<Diagnostic>>,
}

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
        let mut index = WorkspaceIndex::default();
        if let Some(ref root) = root {
            scan_directory(root, &mut css);
            index = WorkspaceIndex::build(root);
        }
        ServerState {
            root,
            css,
            documents: DocumentMap::new(),
            scopes: HashMap::new(),
            index,
            published_css: HashMap::new(),
        }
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
                let scope = self.doc_scope(&p.text_document_position.text_document.uri);
                completion::completion(id, p, self, scope)
            }),
            "textDocument/hover" => with_params(id, params, |id, p: HoverParams| {
                let scope = self.doc_scope(&p.text_document_position_params.text_document.uri);
                hover::hover(id, p, self, scope)
            }),
            "textDocument/definition" => with_params(id, params, |id, p: GotoDefinitionParams| {
                let scope = self.doc_scope(&p.text_document_position_params.text_document.uri);
                navigation::definition(id, p, self, scope)
            }),
            "textDocument/references" => with_params(id, params, |id, p: ReferenceParams| {
                navigation::references(id, p, self)
            }),
            "textDocument/rename" => with_params(id, params, |id, p: RenameParams| {
                rename::rename(id, p, self)
            }),
            "textDocument/codeAction" => with_params(id, params, |id, p: CodeActionParams| {
                code_action::code_action(id, p, self)
            }),
            "textDocument/documentSymbol" => {
                with_params(id, params, |id, p: DocumentSymbolParams| {
                    symbols::document_symbol(id, p, self)
                })
            }
            "textDocument/codeLens" => with_params(id, params, |id, p: CodeLensParams| {
                symbols::code_lens(id, p, self)
            }),
            "workspace/symbol" => with_params(id, params, |id, p: WorkspaceSymbolParams| {
                symbols::workspace_symbol(id, p, self)
            }),
            _ => Response::new_err(
                id,
                ErrorCode::MethodNotFound as i32,
                format!("method not found: {method}"),
            ),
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
                    self.scopes.remove(&uri);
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

    /// Selectors, custom properties and keyframes visible from `uri`: for an
    /// open HTML page, its linked stylesheets plus inline `<style>` blocks;
    /// otherwise the global index.
    fn doc_scope(&self, uri: &Url) -> &CssIndex {
        self.scopes
            .get(uri)
            .and_then(PageScope::index)
            .unwrap_or(&self.css)
    }

    /// Re-resolves the stylesheet scope of the open HTML page at `uri`. With
    /// `reuse_links`, the previous resolution is kept when the page's links
    /// are unchanged; pass false when the workspace CSS has changed.
    fn update_scope(&mut self, uri: &Url, reuse_links: bool) {
        let previous = self.scopes.remove(uri).filter(|_| reuse_links);
        let Some(text) = self.documents.get(uri) else {
            return;
        };
        let scope = PageScope::resolve(&self.css, uri, text, self.root.as_deref(), previous);
        self.scopes.insert(uri.clone(), scope);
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
        if !is_html_uri(&uri) {
            self.documents.insert(uri, text);
            return;
        }
        if let Some(path) = self.indexed_html_path(&uri) {
            self.index.set_html(path, &text);
        }
        self.documents.insert(uri.clone(), text);
        self.update_scope(&uri, true);
        out.extend(self.html_diagnostics(&uri));
        // Selector usage changed, so unused hints in the stylesheets may have too.
        out.extend(self.css_diagnostics(false, &[]));
    }

    /// Diagnostics for the open HTML page at `uri`, judged against its scope.
    fn html_diagnostics(&self, uri: &Url) -> Option<Notification> {
        let text = self.documents.get(uri)?;
        let unresolved = self
            .scopes
            .get(uri)
            .map_or(&[][..], |s| &s.linked.unresolved[..]);
        let diags = all_html_diagnostics(text, &self.doc_scope(uri).classes, unresolved);
        Some(publish_diagnostics(uri.clone(), diags))
    }

    /// The stylesheet scope of the open HTML page at `uri`.
    pub fn page_scope(&self, uri: &Url) -> Option<&PageScope> {
        self.scopes.get(uri)
    }

    fn files_changed(&mut self, params: DidChangeWatchedFilesParams, out: &mut Vec<Notification>) {
        let mut css_changes: Vec<(PathBuf, FileChangeType)> = Vec::new();
        let mut js_changed = false;
        let mut html_changed = false;

        for change in params.changes {
            let Ok(path) = change.uri.to_file_path() else {
                continue;
            };
            if is_css_path(&path) {
                css_changes.push((path, change.typ));
                continue;
            }
            if !self
                .root
                .as_deref()
                .is_some_and(|root| is_workspace_file(root, &path))
            {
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
            }

            // Every open page's scope was filtered from the old index, and its
            // links may now resolve differently, so each is resolved again and
            // its diagnostics refreshed.
            let pages: Vec<Url> = self
                .documents
                .keys()
                .filter(|uri| is_html_uri(uri))
                .cloned()
                .collect();
            for uri in &pages {
                self.update_scope(uri, false);
                out.extend(self.html_diagnostics(uri));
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
            by_file
                .entry(path.to_string_lossy().into_owned())
                .or_default();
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
            diags.sort_by(|a, b| {
                (a.range.start.line, &a.message).cmp(&(b.range.start.line, &b.message))
            });
            let unchanged = self
                .published_css
                .get(&source_path)
                .map_or(diags.is_empty(), |last| *last == diags);
            if unchanged && !force {
                continue;
            }
            let Ok(uri) = Url::from_file_path(Path::new(&source_path)) else {
                continue;
            };
            out.push(publish_diagnostics(uri, diags.clone()));
            if diags.is_empty() {
                self.published_css.remove(&source_path);
            } else {
                self.published_css.insert(source_path, diags);
            }
        }
        out
    }

    /// Unused-selector hints, judged by `usage`. No hints are produced when
    /// there is no HTML at all to judge against.
    fn unused_hints(&self) -> HashMap<String, Vec<Diagnostic>> {
        let usage = self.usage();
        if !usage.has_html {
            return HashMap::new();
        }
        diagnostics_for_unused(&self.css.classes, |key| usage.is_used(key))
    }

    /// Where each selector is used: every workspace HTML file (via the usage
    /// index), open HTML buffers outside the workspace, and JS references.
    /// The unused hints and the usage code lens both read this, so they agree.
    pub fn usage(&self) -> Usage<'_> {
        let mut has_html = self.index.has_html();
        let mut unindexed: HashMap<String, usize> = HashMap::new();
        for (uri, text) in &self.documents {
            if !is_html_uri(uri) {
                continue;
            }
            has_html = true;
            if self.indexed_html_path(uri).is_none() {
                for r in html_selector_refs(text) {
                    *unindexed.entry(r.key()).or_insert(0) += 1;
                }
            }
        }
        Usage {
            has_html,
            index: &self.index,
            unindexed,
            js_refs: self.index.js_refs().map(String::as_str).collect(),
        }
    }
}

/// Selector usage across the workspace; see `ServerState::usage`.
pub struct Usage<'a> {
    /// Whether there is any HTML at all to judge usage against.
    pub has_html: bool,
    index: &'a WorkspaceIndex,
    /// Counts from open HTML buffers outside the workspace.
    unindexed: HashMap<String, usize>,
    js_refs: HashSet<&'a str>,
}

impl Usage<'_> {
    /// Times `key` appears in HTML `class`/`id` attributes.
    pub fn html_count(&self, key: &str) -> usize {
        self.index.usage_count(key) + self.unindexed.get(key).copied().unwrap_or(0)
    }

    /// Whether workspace JavaScript references `key`.
    pub fn in_js(&self, key: &str) -> bool {
        self.js_refs.contains(key)
    }

    pub fn is_used(&self, key: &str) -> bool {
        self.html_count(key) > 0 || self.in_js(key)
    }
}

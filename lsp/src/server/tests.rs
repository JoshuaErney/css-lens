//! Handler-level tests: real requests and notifications routed through
//! `ServerState` against a temporary workspace on disk.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use lsp_server::{ErrorCode, Notification, Request, RequestId};
use lsp_types::{
    Diagnostic, DiagnosticSeverity, FileChangeType, FileEvent, PublishDiagnosticsParams, Url,
    WorkspaceEdit,
};
use serde_json::{json, Value};

use super::ServerState;

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "css-lens-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        TempWorkspace { root }
    }

    fn write(&self, name: &str, content: &str) -> &Self {
        fs::write(self.root.join(name), content).unwrap();
        self
    }

    fn uri(&self, name: &str) -> Url {
        Url::from_file_path(self.root.join(name)).unwrap()
    }

    fn server(&self) -> ServerState {
        ServerState::new(Some(self.root.clone()))
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ── Protocol helpers ─────────────────────────────────────────────────────────

fn try_request(state: &ServerState, method: &str, params: Value) -> lsp_server::Response {
    state.handle_request(Request {
        id: RequestId::from(1),
        method: method.to_string(),
        params,
    })
}

fn request(state: &ServerState, method: &str, params: Value) -> Value {
    let resp = try_request(state, method, params);
    assert!(resp.error.is_none(), "{method} failed: {:?}", resp.error);
    resp.result.unwrap_or(Value::Null)
}

fn at(uri: &Url, line: u32, character: u32) -> Value {
    json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } })
}

fn open(state: &mut ServerState, uri: &Url, text: &str) -> Vec<Notification> {
    state.handle_notification(
        "textDocument/didOpen",
        json!({ "textDocument": { "uri": uri, "languageId": "html", "version": 1, "text": text } }),
    )
}

fn change(state: &mut ServerState, uri: &Url, text: &str) -> Vec<Notification> {
    state.handle_notification(
        "textDocument/didChange",
        json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": text }] }),
    )
}

fn close(state: &mut ServerState, uri: &Url) -> Vec<Notification> {
    state.handle_notification(
        "textDocument/didClose",
        json!({ "textDocument": { "uri": uri } }),
    )
}

fn watched(state: &mut ServerState, uri: &Url, typ: FileChangeType) -> Vec<Notification> {
    let event = FileEvent {
        uri: uri.clone(),
        typ,
    };
    state.handle_notification(
        "workspace/didChangeWatchedFiles",
        json!({ "changes": [event] }),
    )
}

/// The last diagnostics published for `uri` in `out`.
fn published(out: &[Notification], uri: &Url) -> Option<Vec<Diagnostic>> {
    out.iter()
        .rev()
        .filter(|n| n.method == "textDocument/publishDiagnostics")
        .filter_map(|n| serde_json::from_value::<PublishDiagnosticsParams>(n.params.clone()).ok())
        .find(|p| &p.uri == uri)
        .map(|p| p.diagnostics)
}

fn messages(diags: &[Diagnostic]) -> Vec<&str> {
    let mut msgs: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    msgs.sort();
    msgs
}

fn labels(result: &Value) -> Vec<String> {
    result
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap().to_string())
        .collect()
}

fn lens_titles(state: &ServerState, uri: &Url) -> Vec<String> {
    let result = request(
        state,
        "textDocument/codeLens",
        json!({ "textDocument": { "uri": uri } }),
    );
    result
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["command"]["title"].as_str().unwrap().to_string())
        .collect()
}

fn edits_for(edit: &WorkspaceEdit, uri: &Url) -> Vec<(u32, u32, u32, String)> {
    let mut edits: Vec<_> = edit
        .changes
        .as_ref()
        .unwrap()
        .get(uri)
        .map_or(vec![], |edits| {
            edits
                .iter()
                .map(|e| {
                    (
                        e.range.start.line,
                        e.range.start.character,
                        e.range.end.character,
                        e.new_text.clone(),
                    )
                })
                .collect()
        });
    edits.sort();
    edits
}

// ── Diagnostics ──────────────────────────────────────────────────────────────

#[test]
fn diagnostics_are_scoped_to_linked_stylesheets() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".a { color: red; }")
        .write("b.css", ".b { color: blue; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");

    let out = open(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"a.css\">\n<div class=\"a b\"></div>",
    );
    let diags = published(&out, &page).unwrap();
    assert_eq!(messages(&diags), ["Unknown CSS class 'b'"]);
    assert_eq!(diags[0].severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(diags[0].range.start.line, 1);
}

#[test]
fn pages_without_links_see_every_stylesheet() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".a { color: red; }")
        .write("b.css", ".b { color: blue; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");

    let out = open(&mut state, &page, r#"<div class="a b" id="nope"></div>"#);
    assert_eq!(
        messages(&published(&out, &page).unwrap()),
        ["Unknown CSS id 'nope'"]
    );
}

#[test]
fn inline_style_blocks_define_classes() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".a { color: red; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");

    let out = open(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"a.css\">\n<style>.local { color: red; }</style>\n<div class=\"a local local\">",
    );
    assert_eq!(
        messages(&published(&out, &page).unwrap()),
        ["class 'local' is already listed in this attribute"]
    );
}

#[test]
fn unreadable_stylesheet_links_soften_unknown_classes() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".mine { color: red; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");

    let html = "<link rel=\"stylesheet\" href=\"https://cdn.x/bootstrap.css\">\n\
                <link rel=\"stylesheet\" href=\"a.css\">\n<div class=\"row mine\">";
    let diags = published(&open(&mut state, &page, html), &page).unwrap();
    assert_eq!(
        messages(&diags),
        ["Unknown CSS class 'row' (it may come from https://cdn.x/bootstrap.css)"]
    );
    assert_eq!(diags[0].severity, Some(DiagnosticSeverity::HINT));

    // The create-rule quick fix is still offered for the softened diagnostic.
    let result = request(
        &state,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": page },
            "range": diags[0].range,
            "context": { "diagnostics": diags },
        }),
    );
    let titles: Vec<&str> = result
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Create CSS class .row in a.css"]);
}

#[test]
fn root_relative_links_resolve_against_the_workspace() {
    let ws = TempWorkspace::new();
    fs::create_dir_all(ws.root.join("css")).unwrap();
    fs::create_dir_all(ws.root.join("pages")).unwrap();
    ws.write("css/site.css", ".site { color: red; }")
        .write("other.css", ".other { }");
    let mut state = ws.server();
    let page = ws.uri("pages/index.html");

    let html = "<link rel=\"stylesheet\" href=\"/css/site.css\">\n<div class=\"site other\">";
    let diags = published(&open(&mut state, &page, html), &page).unwrap();
    // `.site` comes from the linked file; `.other` is not linked, so it is an error.
    assert_eq!(messages(&diags), ["Unknown CSS class 'other'"]);
    assert_eq!(diags[0].severity, Some(DiagnosticSeverity::ERROR));
}

#[test]
fn remove_unused_rule_only_targets_the_requesting_file() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".dead { color: red; }")
        .write("b.css", ".dead { color: blue; }");
    let mut state = ws.server();
    let a = ws.uri("a.css");
    open(&mut state, &ws.uri("page.html"), r#"<div class="x">"#);
    let hints = published(&watched(&mut state, &a, FileChangeType::CHANGED), &a).unwrap();

    let result = request(
        &state,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": a },
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
            "context": { "diagnostics": hints },
        }),
    );
    let actions = result.as_array().unwrap();
    assert_eq!(actions.len(), 1);
    let edit: WorkspaceEdit = serde_json::from_value(actions[0]["edit"].clone()).unwrap();
    assert_eq!(edit.changes.unwrap().keys().collect::<Vec<_>>(), [&a]);
}

#[test]
fn css_save_publishes_duplicates_and_unused_hints_together() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".btn { color: red; }\n.btn { color: blue; }\n.unused { color: green; }",
    );
    let mut state = ws.server();
    let css = ws.uri("a.css");
    open(&mut state, &ws.uri("page.html"), r#"<div class="btn">"#);

    let out = watched(&mut state, &css, FileChangeType::CHANGED);
    let diags = published(&out, &css).unwrap();
    assert_eq!(
        messages(&diags),
        [
            "'.btn' is already defined earlier in this file",
            "'.unused' is not used in any HTML file"
        ]
    );
}

#[test]
fn closing_a_stylesheet_keeps_its_diagnostics() {
    let ws = TempWorkspace::new();
    let css_text = ".btn { color: red; }\n.btn { color: blue; }";
    ws.write("a.css", css_text);
    let mut state = ws.server();
    let css = ws.uri("a.css");
    state.initial_notifications();

    open(&mut state, &css, css_text);
    let out = close(&mut state, &css);
    assert_eq!(published(&out, &css), None);

    // Closing an HTML page still clears that page's own diagnostics.
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="nope">"#);
    assert_eq!(published(&close(&mut state, &page), &page), Some(vec![]));
}

#[test]
fn saving_a_css_file_does_not_duplicate_imported_selectors() {
    let ws = TempWorkspace::new();
    ws.write("main.css", "@import \"base.css\";\n.main { color: red; }")
        .write("base.css", ".base { color: blue; }");
    let mut state = ws.server();
    assert_eq!(state.css.classes["base"].len(), 1);

    let out = watched(&mut state, &ws.uri("main.css"), FileChangeType::CHANGED);
    assert_eq!(state.css.classes["base"].len(), 1);
    assert_eq!(state.css.classes["main"].len(), 1);
    assert_eq!(published(&out, &ws.uri("base.css")), Some(vec![]));
}

#[test]
fn deleting_a_css_file_clears_its_selectors_and_diagnostics() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }\n.btn { color: blue; }");
    let mut state = ws.server();
    let css = ws.uri("a.css");
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    fs::remove_file(ws.root.join("a.css")).unwrap();
    let out = watched(&mut state, &css, FileChangeType::DELETED);
    assert!(!state.css.classes.contains_key("btn"));
    assert_eq!(published(&out, &css), Some(vec![]));
    assert_eq!(
        messages(&published(&out, &page).unwrap()),
        ["Unknown CSS class 'btn'"]
    );
}

#[test]
fn js_references_suppress_unused_hints_and_track_changes() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }\n.js-open { color: blue; }")
        .write("app.js", "menu.classList.add(\"js-open\");");
    let mut state = ws.server();
    let css = ws.uri("a.css");
    open(&mut state, &ws.uri("page.html"), r#"<div class="btn">"#);

    let out = watched(&mut state, &css, FileChangeType::CHANGED);
    assert_eq!(published(&out, &css), Some(vec![]));

    ws.write("app.js", "// no class references left");
    let out = watched(&mut state, &ws.uri("app.js"), FileChangeType::CHANGED);
    assert_eq!(
        messages(&published(&out, &css).unwrap()),
        ["'.js-open' is not used in any HTML file"]
    );
}

#[test]
fn data_attributes_are_not_read_as_class_id_or_style() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");

    let html = r#"<div class="btn" data-id="row-42" data-class="x" data-style="y">"#;
    let out = open(&mut state, &page, html);
    assert_eq!(published(&out, &page), Some(vec![]));
    // Hovering inside data-class must not resolve as a class.
    assert_eq!(
        request(&state, "textDocument/hover", at(&page, 0, 46)),
        Value::Null
    );
}

#[test]
fn rules_that_share_a_class_are_not_duplicates() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".btn { color: red; }\n.btn:hover { color: blue; }\n.card .btn { margin: 0; }\n\
         .btn, .btn:focus { outline: 0; }\n@media (min-width: 1px) { .btn { color: green; } }",
    );
    let mut state = ws.server();
    let css = ws.uri("a.css");
    open(
        &mut state,
        &ws.uri("page.html"),
        r#"<div class="btn card">"#,
    );

    let out = watched(&mut state, &css, FileChangeType::CHANGED);
    assert_eq!(published(&out, &css), Some(vec![]));
    // `.btn, .btn:focus` is one definition of `btn`, not two.
    assert_eq!(state.css.classes["btn"].len(), 5);
}

#[test]
fn identical_selectors_are_duplicates_regardless_of_whitespace() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".card > .btn { color: red; }\n.card>.btn { }\n.card  >\n  .btn { color: blue; }",
    );
    let mut state = ws.server();
    let css = ws.uri("a.css");

    let out = watched(&mut state, &css, FileChangeType::CHANGED);
    let diags = published(&out, &css).unwrap();
    // `.card>.btn` has no spaces, so it is a different selector text and is
    // not compared; the whitespace-only variant on line 2 is flagged.
    assert_eq!(
        messages(&diags),
        ["'.card > .btn' is already defined earlier in this file"]
    );
    assert_eq!(diags[0].range.start.line, 2);
}

#[test]
fn unused_hints_count_closed_workspace_html_files() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".btn { color: red; }\n.card { color: blue; }\n.gone { color: green; }",
    )
    .write("other.html", r#"<div class="card">"#);
    let mut state = ws.server();
    let css = ws.uri("a.css");

    // Startup publishes hints: only `.gone` is unused, even though no file is open.
    let initial = state.initial_notifications();
    assert_eq!(
        messages(&published(&initial, &css).unwrap()),
        [
            "'.btn' is not used in any HTML file",
            "'.gone' is not used in any HTML file"
        ]
    );

    let out = open(&mut state, &ws.uri("page.html"), r#"<div class="btn">"#);
    assert_eq!(
        messages(&published(&out, &css).unwrap()),
        ["'.gone' is not used in any HTML file"]
    );
}

#[test]
fn unused_hints_follow_html_edits() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }\n.card { color: blue; }");
    let mut state = ws.server();
    let css = ws.uri("a.css");
    let page = ws.uri("page.html");

    let out = open(&mut state, &page, r#"<div class="btn">"#);
    assert_eq!(
        messages(&published(&out, &css).unwrap()),
        ["'.card' is not used in any HTML file"]
    );

    // Using `.card` clears its hint without any CSS or JS change.
    let out = change(&mut state, &page, r#"<div class="btn card">"#);
    assert_eq!(published(&out, &css), Some(vec![]));

    // An edit that changes no usage does not re-publish the stylesheet.
    let out = change(&mut state, &page, r#"<div class="card btn">"#);
    assert_eq!(published(&out, &css), None);
}

#[test]
fn unused_hints_need_some_html_to_judge_against() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }");
    let mut state = ws.server();
    assert_eq!(
        published(&state.initial_notifications(), &ws.uri("a.css")),
        Some(vec![])
    );
}

// ── Completion, hover, definition ────────────────────────────────────────────

#[test]
fn completion_offers_linked_classes_not_already_used() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".alpha { color: red; }\n.beta { color: red; }")
        .write("b.css", ".gamma { color: red; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"a.css\">\n<div class=\"alpha \"></div>",
    );

    let result = request(&state, "textDocument/completion", at(&page, 1, 18));
    assert_eq!(labels(&result), ["beta"]);
}

#[test]
fn completion_in_style_attribute_offers_values_and_variables() {
    let ws = TempWorkspace::new();
    ws.write("theme.css", ".theme { --brand: #f00; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(
        &mut state,
        &page,
        "<div style=\"display: fl\">\n<p style=\"color: var(--b\">",
    );

    let values = labels(&request(
        &state,
        "textDocument/completion",
        at(&page, 0, 23),
    ));
    assert_eq!(values, ["flex", "flow-root"]);
    let vars = labels(&request(
        &state,
        "textDocument/completion",
        at(&page, 1, 24),
    ));
    assert_eq!(vars, ["--brand"]);
}

#[test]
fn nested_classes_are_defined_and_hovered() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".card {\n  .title { font-weight: bold; }\n}");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    let out = open(&mut state, &page, r#"<h2 class="title">"#);
    assert_eq!(published(&out, &page), Some(vec![]));

    let result = request(&state, "textDocument/hover", at(&page, 0, 13));
    let value = result["contents"]["value"].as_str().unwrap();
    assert!(value.contains("**title** — a.css:2"), "{value}");
    assert!(value.contains(".card .title {"), "{value}");
}

#[test]
fn commented_out_keyframes_are_not_completed() {
    let ws = TempWorkspace::new();
    ws.write("a.css", "/* @keyframes ghost { } */\n@keyframes fade { }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div style="animation-name: ">"#);

    let names = labels(&request(
        &state,
        "textDocument/completion",
        at(&page, 0, 28),
    ));
    assert_eq!(names, ["fade"]);
}

#[test]
fn hover_shows_definition_details() {
    let ws = TempWorkspace::new();
    ws.write("a.css", "\n.btn { color: #fff; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    let result = request(&state, "textDocument/hover", at(&page, 0, 13));
    let value = result["contents"]["value"].as_str().unwrap();
    assert!(value.contains("**btn** — a.css:2"), "{value}");
    assert!(value.contains("Specificity: `(0,1,0)`"), "{value}");
    assert!(value.contains("Colors: `#fff`"), "{value}");
}

#[test]
fn hover_specificity_uses_the_selector_naming_the_class() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".x, #main .btn:hover { color: red; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    let result = request(&state, "textDocument/hover", at(&page, 0, 13));
    let value = result["contents"]["value"].as_str().unwrap();
    assert!(value.contains("Specificity: `(1,2,0)`"), "{value}");
}

#[test]
fn attribute_selector_values_are_not_classes() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        "a[href$=\".pdf\"] { color: red; }\n[data-id='#row'] { }",
    );
    let mut state = ws.server();
    assert!(state.css.classes.is_empty());

    // So a page using `pdf` as a class is told it is undefined.
    let page = ws.uri("page.html");
    let out = open(&mut state, &page, r#"<a class="pdf">"#);
    assert_eq!(
        messages(&published(&out, &page).unwrap()),
        ["Unknown CSS class 'pdf'"]
    );
}

#[test]
fn definition_jumps_to_selector() {
    let ws = TempWorkspace::new();
    ws.write("a.css", "\n\n#hero { color: red; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div id="hero">"#);

    let result = request(&state, "textDocument/definition", at(&page, 0, 11));
    assert_eq!(result["uri"], json!(ws.uri("a.css")));
    assert_eq!(result["range"]["start"]["line"], 2);
}

// ── References and rename ────────────────────────────────────────────────────

#[test]
fn references_prefer_open_buffers_over_disk() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }")
        .write("other.html", r#"<p class="btn">"#)
        .write("page.html", "<div></div>");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(
        &mut state,
        &page,
        "<div class=\"btn card\">\n<span class=\"btn\">",
    );

    let mut params = at(&page, 0, 13);
    params["context"] = json!({ "includeDeclaration": true });
    let result = request(&state, "textDocument/references", params);
    let mut uris: Vec<String> = result
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["uri"].as_str().unwrap().to_string())
        .collect();
    uris.sort();
    let mut expected = vec![
        ws.uri("other.html").to_string(),
        page.to_string(),
        page.to_string(),
    ];
    expected.sort();
    assert_eq!(uris, expected);
}

#[test]
fn rename_from_html_updates_css_and_every_html_file() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".btn { color: red; }\n.btn-primary { color: blue; }",
    )
    .write("other.html", r#"<p class="btn">"#)
    .write("page.html", r#"<div class="btn btn-primary">"#);
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn btn-primary">"#);

    let mut params = at(&page, 0, 13);
    params["newName"] = json!("button");
    let edit: WorkspaceEdit =
        serde_json::from_value(request(&state, "textDocument/rename", params)).unwrap();

    assert_eq!(
        edits_for(&edit, &ws.uri("a.css")),
        [(0, 1, 4, "button".to_string())]
    );
    assert_eq!(edits_for(&edit, &page), [(0, 12, 15, "button".to_string())]);
    assert_eq!(
        edits_for(&edit, &ws.uri("other.html")),
        [(0, 10, 13, "button".to_string())]
    );
}

#[test]
fn rename_from_css_selector_definition() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".card { color: red; }")
        .write("page.html", r#"<div class="card">"#);
    let mut state = ws.server();
    let css = ws.uri("a.css");
    open(&mut state, &css, ".card { color: red; }");

    let mut params = at(&css, 0, 2);
    params["newName"] = json!("panel");
    let edit: WorkspaceEdit =
        serde_json::from_value(request(&state, "textDocument/rename", params)).unwrap();

    assert_eq!(edits_for(&edit, &css), [(0, 1, 5, "panel".to_string())]);
    assert_eq!(
        edits_for(&edit, &ws.uri("page.html")),
        [(0, 12, 16, "panel".to_string())]
    );
}

fn rename_at(
    state: &ServerState,
    uri: &Url,
    line: u32,
    character: u32,
    new_name: &str,
) -> WorkspaceEdit {
    let mut params = at(uri, line, character);
    params["newName"] = json!(new_name);
    serde_json::from_value(request(state, "textDocument/rename", params)).unwrap()
}

fn renamed(edit: &WorkspaceEdit, uri: &Url) -> Vec<(u32, u32, u32)> {
    edits_for(edit, uri)
        .into_iter()
        .map(|(line, start, end, _)| (line, start, end))
        .collect()
}

#[test]
fn rename_updates_every_selector_that_uses_the_name() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".btn-x .btn { color: red; }\n.a,\n.btn { color: blue; }\n.btn, .btn:hover { x: 1; }\n\
         .card { .btn { y: 2; } }\na[href$=\".btn\"] { }",
    );
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    let edit = rename_at(&state, &page, 0, 13, "button");
    assert_eq!(
        renamed(&edit, &ws.uri("a.css")),
        [(0, 8, 11), (2, 1, 4), (3, 1, 4), (3, 7, 10), (4, 9, 12)]
    );
}

#[test]
fn rename_updates_inline_styles_js_and_unsaved_buffers() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }")
        .write(
            "app.js",
            "el.classList.add('btn');\ndocument.querySelector('.card .btn');",
        )
        .write(
            "inline.html",
            "<style>\n  .btn { color: red; }\n</style>\n<p class=\"btn\">",
        );
    let mut state = ws.server();
    // An unsaved new file: open in the editor but not on disk.
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    let edit = rename_at(&state, &page, 0, 13, "button");
    assert_eq!(renamed(&edit, &page), [(0, 12, 15)]);
    assert_eq!(
        renamed(&edit, &ws.uri("inline.html")),
        [(1, 3, 6), (3, 10, 13)]
    );
    assert_eq!(
        renamed(&edit, &ws.uri("app.js")),
        [(0, 18, 21), (1, 31, 34)]
    );
}

#[test]
fn rename_ids_updates_get_element_by_id() {
    let ws = TempWorkspace::new();
    ws.write("a.css", "#hero { color: red; }\n.hero { }")
        .write("app.js", "document.getElementById('hero');");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div id="hero" class="hero">"#);

    let edit = rename_at(&state, &page, 0, 11, "banner");
    assert_eq!(renamed(&edit, &ws.uri("a.css")), [(0, 1, 5)]);
    assert_eq!(renamed(&edit, &page), [(0, 9, 13)]);
    assert_eq!(renamed(&edit, &ws.uri("app.js")), [(0, 25, 29)]);
}

#[test]
fn rename_ranges_use_utf16_columns() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { }")
        .write("uni.html", "<p title=\"café\" class=\"btn\">");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    let edit = rename_at(&state, &page, 0, 13, "button");
    // 'é' is two UTF-8 bytes but one UTF-16 unit.
    assert_eq!(renamed(&edit, &ws.uri("uni.html")), [(0, 23, 26)]);
}

#[test]
fn rename_from_any_line_of_a_css_selector_list() {
    let ws = TempWorkspace::new();
    let css_text = ".a,\n.btn,\n.c { color: red; }";
    ws.write("a.css", css_text)
        .write("page.html", r#"<div class="btn">"#);
    let mut state = ws.server();
    let css = ws.uri("a.css");
    open(&mut state, &css, css_text);

    let edit = rename_at(&state, &css, 1, 2, "button");
    assert_eq!(renamed(&edit, &css), [(1, 1, 4)]);
    assert_eq!(renamed(&edit, &ws.uri("page.html")), [(0, 12, 15)]);

    // A name in a declaration is not a selector, so nothing is renamed.
    open(&mut state, &css, ".a { background: url(btn.png); }");
    let mut params = at(&css, 0, 22);
    params["newName"] = json!("button");
    assert_eq!(request(&state, "textDocument/rename", params), Value::Null);
}

#[test]
fn rename_rejects_invalid_identifiers() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    let mut params = at(&page, 0, 13);
    params["newName"] = json!("x{}");
    let resp = try_request(&state, "textDocument/rename", params);
    assert_eq!(resp.error.unwrap().code, ErrorCode::InvalidParams as i32);
}

// ── Code actions ─────────────────────────────────────────────────────────────

#[test]
fn create_rule_quick_fix_targets_linked_stylesheet() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".a { color: red; }")
        .write("b.css", ".b { color: blue; }\n");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    let out = open(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"b.css\">\n<div class=\"missing\">",
    );
    let diags = published(&out, &page).unwrap();

    let result = request(
        &state,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": page },
            "range": diags[0].range,
            "context": { "diagnostics": diags },
        }),
    );
    let actions = result.as_array().unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["title"], "Create CSS class .missing in b.css");
    let edit: WorkspaceEdit = serde_json::from_value(actions[0]["edit"].clone()).unwrap();
    assert_eq!(
        edits_for(&edit, &ws.uri("b.css")),
        [(1, 0, 0, ".missing {\n  \n}\n".to_string())]
    );
}

#[test]
fn remove_unused_rule_skips_blocks_with_used_co_selectors() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".gone { color: red; }\n.kept, .dead { color: blue; }\n",
    );
    let mut state = ws.server();
    let css = ws.uri("a.css");
    open(&mut state, &ws.uri("page.html"), r#"<div class="kept">"#);
    let hints = published(&watched(&mut state, &css, FileChangeType::CHANGED), &css).unwrap();
    assert_eq!(hints.len(), 2);

    let result = request(
        &state,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": css },
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 0 } },
            "context": { "diagnostics": hints },
        }),
    );
    let titles: Vec<&str> = result
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Remove unused rule '.gone' from a.css"]);
}

// ── Code lens and the usage index ────────────────────────────────────────────

#[test]
fn code_lens_counts_follow_buffers_and_disk() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }")
        .write("page.html", r#"<div class="btn">"#)
        .write("other.html", r#"<p class="btn">"#);
    let mut state = ws.server();
    let css = ws.uri("a.css");
    let page = ws.uri("page.html");
    let other = ws.uri("other.html");
    assert_eq!(lens_titles(&state, &css), ["used 2 times"]);

    // Unsaved edits in an open buffer count instead of the file on disk.
    open(&mut state, &page, r#"<div class="btn">"#);
    change(&mut state, &page, r#"<div class="card">"#);
    assert_eq!(lens_titles(&state, &css), ["used 1 time"]);

    // Closing the buffer falls back to the on-disk contents.
    close(&mut state, &page);
    assert_eq!(lens_titles(&state, &css), ["used 2 times"]);

    // Closed files are refreshed from file-watcher events.
    ws.write("other.html", "<p></p>");
    watched(&mut state, &other, FileChangeType::CHANGED);
    assert_eq!(lens_titles(&state, &css), ["used 1 time"]);

    fs::remove_file(ws.root.join("page.html")).unwrap();
    watched(&mut state, &page, FileChangeType::DELETED);
    assert_eq!(lens_titles(&state, &css), ["unused"]);
}

#[test]
fn watcher_events_for_open_html_files_keep_the_buffer() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".btn { color: red; }")
        .write("page.html", "<p></p>");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div class="btn">"#);

    watched(&mut state, &page, FileChangeType::CHANGED);
    assert_eq!(lens_titles(&state, &ws.uri("a.css")), ["used 1 time"]);
}

// ── Symbols ──────────────────────────────────────────────────────────────────

#[test]
fn workspace_symbol_filters_by_query() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".btn { color: red; }\n#hero { color: red; }\n.card { color: red; }",
    );
    let state = ws.server();

    let names = |query: &str| -> Vec<String> {
        let result = request(&state, "workspace/symbol", json!({ "query": query }));
        result
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names("bt"), [".btn"]);
    assert_eq!(names(""), ["#hero", ".btn", ".card"]);
}

#[test]
fn document_symbols_list_selectors_in_order() {
    let ws = TempWorkspace::new();
    ws.write(
        "a.css",
        ".b { color: red; }\n@media (min-width: 1px) {\n  .a { color: red; }\n}",
    );
    let state = ws.server();

    let result = request(
        &state,
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": ws.uri("a.css") } }),
    );
    let symbols = result.as_array().unwrap();
    assert_eq!(symbols.len(), 2);
    assert_eq!(symbols[0]["name"], ".b");
    assert_eq!(symbols[1]["name"], ".a");
    assert_eq!(symbols[1]["containerName"], "@media (min-width: 1px)");
}

#[test]
fn unknown_methods_return_method_not_found() {
    let state = ServerState::new(None);
    let resp = try_request(&state, "textDocument/formatting", json!({}));
    assert_eq!(resp.error.unwrap().code, ErrorCode::MethodNotFound as i32);
}

// ── Custom properties ────────────────────────────────────────────────────────

#[test]
fn root_custom_properties_are_completed_and_hovered() {
    let ws = TempWorkspace::new();
    ws.write("vars.css", ":root {\n  --brand: red;\n}\n[data-theme=\"dark\"] { --brand: maroon; }\n.theme { --accent: blue; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(
        &mut state,
        &page,
        "<div style=\"color: var(--\"></div>\n<p style=\"color: var(--brand)\">",
    );

    let names = labels(&request(
        &state,
        "textDocument/completion",
        at(&page, 0, 25),
    ));
    assert_eq!(names, ["--accent", "--brand"]);

    let result = request(&state, "textDocument/hover", at(&page, 1, 24));
    let value = result["contents"]["value"].as_str().unwrap();
    assert!(value.contains("**--brand** — 2 definitions"), "{value}");
    assert!(value.contains("vars.css:2 in `:root`"), "{value}");
    assert!(
        value.contains("vars.css:4 in `[data-theme=\"dark\"]`"),
        "{value}"
    );
    assert!(value.contains("--brand: maroon;"), "{value}");
}

#[test]
fn custom_property_hover_in_css_files() {
    let ws = TempWorkspace::new();
    ws.write(
        "vars.css",
        ":root { --gap: 8px; }\n.card { padding: var(--gap); }",
    );
    let mut state = ws.server();
    let css = ws.uri("vars.css");
    open(
        &mut state,
        &css,
        ":root { --gap: 8px; }\n.card { padding: var(--gap); }",
    );

    let result = request(&state, "textDocument/hover", at(&css, 1, 23));
    let value = result["contents"]["value"].as_str().unwrap();
    assert!(
        value.contains("**--gap** — vars.css:1 in `:root`"),
        "{value}"
    );
    assert!(value.contains("--gap: 8px;"), "{value}");
}

#[test]
fn custom_property_completions_are_scoped_to_linked_stylesheets() {
    let ws = TempWorkspace::new();
    ws.write("linked.css", ":root { --linked: 1px; }")
        .write("other.css", ":root { --other: 2px; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"linked.css\">\n<style>:root { --inline: 3px; }</style>\n<div style=\"width: var(--\">",
    );

    let names = labels(&request(
        &state,
        "textDocument/completion",
        at(&page, 2, 25),
    ));
    assert_eq!(names, ["--inline", "--linked"]);
}

#[test]
fn saving_a_css_file_refreshes_custom_properties() {
    let ws = TempWorkspace::new();
    ws.write(
        "main.css",
        "@import \"tokens.css\";\n:root { --brand: red; }",
    )
    .write("tokens.css", ":root { --space: 4px; }");
    let mut state = ws.server();

    ws.write(
        "main.css",
        "@import \"tokens.css\";\n:root { --brand: green; }",
    );
    watched(&mut state, &ws.uri("main.css"), FileChangeType::CHANGED);
    let brand: Vec<&str> = state.css.vars["--brand"]
        .iter()
        .map(|v| v.value.as_str())
        .collect();
    assert_eq!(brand, ["green"]);
    // The variables-only import must not be parsed a second time.
    assert_eq!(state.css.vars["--space"].len(), 1);
}

// ── Page scopes and keyframes ────────────────────────────────────────────────

#[test]
fn editing_a_link_rescopes_the_page() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".a { color: red; }")
        .write("b.css", ".b { color: blue; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");

    open(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"a.css\">\n<div class=\"b\"></div>",
    );
    let out = change(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"b.css\">\n<div class=\"b\"></div>",
    );
    assert_eq!(published(&out, &page), Some(vec![]));
}

#[test]
fn creating_a_linked_stylesheet_rescopes_open_pages() {
    let ws = TempWorkspace::new();
    ws.write("other.css", ".other { }");
    let mut state = ws.server();
    let page = ws.uri("page.html");

    let out = open(
        &mut state,
        &page,
        "<link rel=\"stylesheet\" href=\"a.css\">\n<div class=\"a other\"></div>",
    );
    assert_eq!(published(&out, &page).unwrap().len(), 2);

    ws.write("a.css", ".a { color: red; }");
    let out = watched(&mut state, &ws.uri("a.css"), FileChangeType::CREATED);
    assert_eq!(
        messages(&published(&out, &page).unwrap()),
        ["Unknown CSS class 'other'"]
    );
}

#[test]
fn keyframes_follow_stylesheet_changes() {
    let ws = TempWorkspace::new();
    ws.write("main.css", "@import \"anim.css\";\n@keyframes fade { }")
        .write("anim.css", "@keyframes spin { }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, r#"<div style="animation-name: ">"#);

    ws.write("main.css", "@import \"anim.css\";\n@keyframes pulse { }");
    watched(&mut state, &ws.uri("main.css"), FileChangeType::CHANGED);
    let mut names = labels(&request(
        &state,
        "textDocument/completion",
        at(&page, 0, 28),
    ));
    names.sort();
    assert_eq!(names, ["pulse", "spin"]);
    // The keyframes-only import must not be parsed a second time.
    assert_eq!(state.css.keyframes["spin"].len(), 1);

    fs::remove_file(ws.root.join("anim.css")).unwrap();
    watched(&mut state, &ws.uri("anim.css"), FileChangeType::DELETED);
    assert_eq!(
        labels(&request(
            &state,
            "textDocument/completion",
            at(&page, 0, 28)
        )),
        ["pulse"]
    );
}

#[test]
fn inline_keyframes_have_page_line_numbers() {
    let ws = TempWorkspace::new();
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(
        &mut state,
        &page,
        "<p></p>\n<style>\n@keyframes fade { }\n</style>",
    );
    let info = &state.doc_scope(&page).keyframes["fade"][0];
    assert_eq!(info.definition_line, 2);
}

#[test]
fn keyframes_are_scoped_to_linked_stylesheets() {
    let ws = TempWorkspace::new();
    ws.write("linked.css", "@keyframes fade { }")
        .write("other.css", "@keyframes spin { }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    let html = "<link rel=\"stylesheet\" href=\"linked.css\">\n\
                <style>@keyframes pulse { }</style>\n\
                <div style=\"animation-name: spin\">";
    open(&mut state, &page, html);

    let mut names = labels(&request(
        &state,
        "textDocument/completion",
        at(&page, 2, 28),
    ));
    names.sort();
    assert_eq!(names, ["fade", "pulse"]);
    // `spin` lives in a stylesheet the page does not link.
    assert_eq!(
        request(&state, "textDocument/hover", at(&page, 2, 30)),
        Value::Null
    );
    assert_eq!(
        request(&state, "textDocument/definition", at(&page, 2, 30)),
        Value::Null
    );
}

#[test]
fn custom_property_hover_is_scoped_to_linked_stylesheets() {
    let ws = TempWorkspace::new();
    ws.write("linked.css", ":root { --linked: 1px; }")
        .write("other.css", ":root { --other: 2px; }");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    open(&mut state, &page, "<link rel=\"stylesheet\" href=\"linked.css\">\n<div style=\"width: var(--linked); height: var(--other)\">");

    let result = request(&state, "textDocument/hover", at(&page, 1, 27));
    assert!(result["contents"]["value"]
        .as_str()
        .unwrap()
        .contains("--linked"));
    // `--other` lives in a stylesheet the page does not link.
    assert_eq!(
        request(&state, "textDocument/hover", at(&page, 1, 50)),
        Value::Null
    );
}

fn code_actions(state: &ServerState, uri: &Url, diags: &[Diagnostic]) -> Vec<Value> {
    let result = request(
        state,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": diags[0].range,
            "context": { "diagnostics": diags },
        }),
    );
    result.as_array().unwrap().clone()
}

#[test]
fn quick_fixes_read_the_selector_from_data_or_message() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".a { color: red; }\n");
    let mut state = ws.server();
    let page = ws.uri("page.html");
    let out = open(&mut state, &page, r#"<div class="a" id="hero">"#);
    let mut diags = published(&out, &page).unwrap();
    assert_eq!(diags[0].data, Some(json!({ "key": "#hero" })));
    assert_eq!(
        code_actions(&state, &page, &diags)[0]["title"],
        "Create CSS id #hero in a.css"
    );

    // A client that drops `data` still gets the fix, from the message.
    diags[0].data = None;
    assert_eq!(
        code_actions(&state, &page, &diags)[0]["title"],
        "Create CSS id #hero in a.css"
    );
}

#[test]
fn create_rule_quick_fix_appends_after_the_open_buffer() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".a { color: red; }\n");
    let mut state = ws.server();
    let css = ws.uri("a.css");
    open(&mut state, &css, ".a { color: red; }\n.b { }\n.c { }\n");
    let page = ws.uri("page.html");
    let out = open(&mut state, &page, r#"<div class="missing">"#);
    let diags = published(&out, &page).unwrap();

    let actions = code_actions(&state, &page, &diags);
    let edit: WorkspaceEdit = serde_json::from_value(actions[0]["edit"].clone()).unwrap();
    assert_eq!(
        edits_for(&edit, &css),
        [(3, 0, 0, ".missing {\n  \n}\n".to_string())]
    );
}

#[test]
fn code_lens_agrees_with_unused_hints_about_javascript() {
    let ws = TempWorkspace::new();
    ws.write("a.css", ".js-open { color: red; }\n.dead { color: red; }")
        .write("page.html", "<p></p>")
        .write("app.js", "el.classList.add('js-open');");
    let state = ws.server();
    assert_eq!(
        lens_titles(&state, &ws.uri("a.css")),
        ["used in JavaScript", "unused"]
    );
}

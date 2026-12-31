// ---------------------------------------------------------------------------
// JavaScript class references
// ---------------------------------------------------------------------------

use std::collections::HashSet;
use std::ops::Range;

use crate::css::occurrences_in_selector;
use crate::regexes::{class_re, id_re, js_classlist_re, js_gebc_re, js_get_by_id_re, js_query_re};

/// Collects class names (bare) and IDs (`#`-prefixed) that vanilla DOM code
/// references, so the unused-selector hint can skip them.
pub fn collect_js_class_refs(content: &str, used: &mut HashSet<String>) {
    // classList.add/remove/toggle/contains/replace("foo bar") — extract token(s) directly
    for cap in js_classlist_re().captures_iter(content) {
        for token in cap[1].split_whitespace() {
            used.insert(token.to_string());
        }
    }
    // getElementsByClassName("foo bar") — space-separated class names
    for cap in js_gebc_re().captures_iter(content) {
        for token in cap[1].split_whitespace() {
            used.insert(token.to_string());
        }
    }
    // querySelector/querySelectorAll(".foo #bar") — extract .class and #id tokens
    for cap in js_query_re().captures_iter(content) {
        let selector = &cap[1];
        for m in class_re().find_iter(selector) {
            used.insert(m.as_str()[1..].to_string()); // strip leading '.'
        }
        for m in id_re().find_iter(selector) {
            used.insert(m.as_str().to_string()); // keep '#' prefix to match class_map key
        }
    }
}

/// Byte ranges of every reference to `key` (bare class name or `#`-prefixed
/// ID) in the DOM calls css-lens understands, for rename. Each range covers the
/// name only. Classes: `classList.*`, `getElementsByClassName`, and selectors
/// in `querySelector(All)`. IDs: `getElementById` and `querySelector(All)`.
pub fn js_rename_ranges(content: &str, key: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let exact_tokens = |re: &regex::Regex, name: &str, out: &mut Vec<Range<usize>>| {
        for cap in re.captures_iter(content) {
            let Some(arg) = cap.get(1) else { continue };
            let mut offset = arg.start();
            for token in arg.as_str().split(char::is_whitespace) {
                if token == name {
                    out.push(offset..offset + token.len());
                }
                offset += token.len() + 1;
            }
        }
    };
    match key.strip_prefix('#') {
        Some(id) => exact_tokens(js_get_by_id_re(), id, &mut out),
        None => {
            exact_tokens(js_classlist_re(), key, &mut out);
            exact_tokens(js_gebc_re(), key, &mut out);
        }
    }
    for cap in js_query_re().captures_iter(content) {
        let Some(sel) = cap.get(1) else { continue };
        out.extend(occurrences_in_selector(sel.as_str(), key).into_iter().map(|r| r.start + sel.start()..r.end + sel.start()));
    }
    out.sort_by_key(|r| r.start);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'a>(js: &'a str, key: &str) -> Vec<&'a str> {
        js_rename_ranges(js, key).into_iter().map(|r| &js[r]).collect()
    }

    #[test]
    fn rename_ranges_cover_supported_dom_calls() {
        let js = "el.classList.toggle('btn'); document.getElementsByClassName(\"card btn\");\n\
                  document.querySelectorAll('.card > .btn, .btn-x'); el.classList.add('btn-x');";
        assert_eq!(js_rename_ranges(js, "btn").len(), 3);
        assert!(found(js, "btn").iter().all(|s| *s == "btn"));
    }

    #[test]
    fn rename_ranges_for_ids() {
        let js = "document.getElementById('hero'); document.querySelector('#hero .hero');";
        assert_eq!(js_rename_ranges(js, "#hero").len(), 2);
        assert_eq!(js_rename_ranges(js, "hero").len(), 1);
    }
}

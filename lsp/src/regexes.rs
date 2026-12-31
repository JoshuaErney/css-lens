// ---------------------------------------------------------------------------
// Static regexes — compiled once, reused across every request and file parse.
// ---------------------------------------------------------------------------

use std::sync::OnceLock;

use regex::Regex;

/// Defines `pub fn $name() -> &'static Regex`, compiled on first use.
macro_rules! regex {
    ($(#[$doc:meta])* $name:ident = $pattern:expr) => {
        $(#[$doc])*
        pub fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new($pattern).unwrap())
        }
    };
}

// The attribute regexes require whitespace (or the start of the text) before
// the name: `\b` alone would also match the tail of `data-id`, `data-class`,
// or `data-style`, since `-` is a word boundary. Group 1 is the opening quote;
// the match ends where the value begins.

regex!(class_attr_re = r#"(?i)(?:^|\s)class\s*=\s*(["'])"#);
regex!(id_attr_re = r#"(?i)(?:^|\s)id\s*=\s*(["'])"#);
regex!(style_attr_re = r#"(?i)(?:^|\s)style\s*=\s*(["'])"#);
regex!(import_re = r#"@import\s+(?:url\()?["']([^"']+)["']"#);
regex!(
    /// Common CSS color values, for display in hover tooltips.
    color_re = r"(?i)#[0-9a-f]{3,8}\b|rgba?\s*\([^)]+\)|hsla?\s*\([^)]+\)"
);
regex!(
    /// A full `<link ...>` or `<link .../>` tag, including multi-line tags.
    link_tag_re = r"(?i)<link\b[^>]*/?>"
);
regex!(rel_stylesheet_re = r#"(?i)\brel\s*=\s*["']stylesheet["']"#);
regex!(href_val_re = r#"(?i)\bhref\s*=\s*["']([^"']+)["']"#);
regex!(
    /// The contents of `<style>...</style>` blocks (case-insensitive, DOTALL).
    style_block_re = r"(?is)<style\b[^>]*>(.*?)</style>"
);
regex!(keyframes_re = r"(?i)@keyframes\s+([a-zA-Z_-][a-zA-Z0-9_-]*)");
regex!(
    js_classlist_re =
        r#"classList\s*\.\s*(?:add|remove|toggle|contains|replace)\s*\(\s*["']([^"']+)["']"#
);
regex!(js_gebc_re = r#"getElementsByClassName\s*\(\s*["']([^"']+)["']"#);
regex!(js_get_by_id_re = r#"getElementById\s*\(\s*["']([^"']+)["']"#);
regex!(js_query_re = r#"querySelector(?:All)?\s*\(\s*["']([^"']+)["']"#);

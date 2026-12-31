// ---------------------------------------------------------------------------
// Selector analysis: names, occurrences, and specificity
// ---------------------------------------------------------------------------
//
// A small hand-written scanner rather than regexes, so attribute selectors,
// strings, comments, escapes, and functional pseudo-classes are understood.

use std::ops::Range;

use crate::cursor::is_ident_byte;

/// `(ids, classes, types)` specificity; tuples compare in cascade order.
pub type Specificity = (u32, u32, u32);

/// True for a byte that can continue a CSS identifier (non-ASCII included).
fn is_name_byte(b: u8) -> bool {
    b >= 0x80 || is_ident_byte(b)
}

/// True for a byte that can start a class, ID, or type name after its marker.
fn starts_name(bytes: &[u8], i: usize) -> bool {
    match bytes.get(i) {
        Some(&b) if b.is_ascii_alphabetic() || b == b'_' || b == b'\\' || b >= 0x80 => true,
        Some(b'-') => bytes.get(i + 1).is_some_and(|&n| !n.is_ascii_digit()),
        _ => false,
    }
}

/// Returns the index just past the identifier starting at `i`, including
/// backslash escapes such as `sm\:flex`.
fn read_ident(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
        } else if is_name_byte(bytes[i]) {
            i += 1;
        } else {
            break;
        }
    }
    i.min(bytes.len())
}

/// Removes CSS backslash escapes: `sm\:flex` → `sm:flex`.
fn unescape(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len());
    let mut chars = ident.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    out
}

/// Returns the index of the `]` closing the attribute selector opening at `i`.
fn skip_attribute(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b']' {
        if matches!(bytes[i], b'"' | b'\'') {
            i = skip_string(bytes, i);
        }
        i += 1;
    }
    i
}

/// Returns the index of the `)` matching the `(` at `open`.
fn matching_paren(bytes: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// The class_map keys a selector mentions: bare class names and `#`-prefixed
/// IDs, unescaped, in order, including those inside `:is()`, `:not()`, etc.
/// Attribute values (`[href$=".pdf"]`), strings, and comments are ignored.
pub fn selector_names(selector: &str) -> Vec<String> {
    let bytes = selector.as_bytes();
    let mut names = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_comment(selector, i);
                continue;
            }
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'[' => i = skip_attribute(bytes, i),
            b'\\' => i += 1,
            marker @ (b'.' | b'#') if starts_name(bytes, i + 1) => {
                let end = read_ident(bytes, i + 1);
                let name = unescape(&selector[i + 1..end]);
                names.push(if marker == b'#' {
                    format!("#{name}")
                } else {
                    name
                });
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    names
}

/// Splits a selector list on its top-level commas: `.a, :is(.b, .c)` →
/// `[".a", ":is(.b, .c)"]`.
pub fn split_selector_list(selector: &str) -> Vec<&str> {
    let bytes = selector.as_bytes();
    let mut parts = Vec::new();
    let (mut start, mut depth, mut i) = (0usize, 0usize, 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_comment(selector, i);
                continue;
            }
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'[' => i = skip_attribute(bytes, i),
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(selector[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(selector[start..].trim());
    parts.retain(|p| !p.is_empty());
    parts
}

/// Pseudo-elements that may still be written with a single colon.
const LEGACY_PSEUDO_ELEMENTS: &[&str] = &["before", "after", "first-line", "first-letter"];

/// Specificity of one complex selector, per Selectors Level 4: IDs; classes,
/// attributes, and pseudo-classes; types and pseudo-elements. `:where()` adds
/// nothing, `:is()`/`:not()`/`:has()` add their most specific argument, and
/// `:nth-child(An+B of S)` adds a pseudo-class plus the most specific `S`.
pub fn specificity(selector: &str) -> Specificity {
    let bytes = selector.as_bytes();
    let (mut a, mut b, mut c) = (0u32, 0u32, 0u32);
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_comment(selector, i);
                continue;
            }
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'[' => {
                i = skip_attribute(bytes, i);
                b += 1;
            }
            b'#' if starts_name(bytes, i + 1) => {
                a += 1;
                i = read_ident(bytes, i + 1);
                continue;
            }
            b'.' if starts_name(bytes, i + 1) => {
                b += 1;
                i = read_ident(bytes, i + 1);
                continue;
            }
            b':' => {
                let element = bytes.get(i + 1) == Some(&b':');
                let start = i + if element { 2 } else { 1 };
                let end = read_ident(bytes, start);
                let name = selector[start..end].to_ascii_lowercase();
                let (args, after) = if bytes.get(end) == Some(&b'(') {
                    let close = matching_paren(bytes, end);
                    (
                        Some(&selector[end + 1..close.min(selector.len())]),
                        close + 1,
                    )
                } else {
                    (None, end)
                };
                if element || LEGACY_PSEUDO_ELEMENTS.contains(&name.as_str()) {
                    c += 1;
                } else {
                    match (name.as_str(), args) {
                        ("where", _) => {}
                        (
                            "is" | "not" | "has" | "matches" | "-webkit-any" | "-moz-any",
                            Some(args),
                        ) => {
                            let (x, y, z) = max_specificity(args);
                            (a, b, c) = (a + x, b + y, c + z);
                        }
                        ("nth-child" | "nth-last-child", Some(args)) => {
                            b += 1;
                            if let Some(of) = args.find(" of ") {
                                let (x, y, z) = max_specificity(&args[of + 4..]);
                                (a, b, c) = (a + x, b + y, c + z);
                            }
                        }
                        _ => b += 1,
                    }
                }
                i = after;
                continue;
            }
            _ if starts_name(bytes, i) => {
                // A type selector such as `div` (`*` and `&` add nothing).
                c += 1;
                i = read_ident(bytes, i);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    (a, b, c)
}

/// The highest specificity in a selector list (zero for an empty list).
pub fn max_specificity(list: &str) -> Specificity {
    split_selector_list(list)
        .into_iter()
        .map(specificity)
        .max()
        .unwrap_or((0, 0, 0))
}

/// Byte ranges of every occurrence of `key` in one selector (or selector list),
/// skipping attribute selectors, strings, and comments. A name followed by more
/// identifier characters (`.btn-primary` when renaming `.btn`) does not match.
pub fn occurrences_in_selector(selector: &str, key: &str) -> Vec<Range<usize>> {
    let (marker, name) = match key.strip_prefix('#') {
        Some(bare) => (b'#', bare),
        None => (b'.', key),
    };
    let bytes = selector.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_comment(selector, i);
                continue;
            }
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'[' => {
                // Attribute selector: values like `[href$=".pdf"]` are not classes.
                while i < bytes.len() && bytes[i] != b']' {
                    if matches!(bytes[i], b'"' | b'\'') {
                        i = skip_string(bytes, i);
                    }
                    i += 1;
                }
            }
            b'\\' => i += 1, // escaped character: never a selector marker
            b if b == marker && selector[i + 1..].starts_with(name) => {
                let end = i + 1 + name.len();
                let continues = bytes
                    .get(end)
                    .is_some_and(|&b| b >= 0x80 || b == b'\\' || is_ident_byte(b));
                if !continues {
                    out.push(i + 1..end);
                    i = end;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Returns the index just past the `*/` closing the comment that opens at `i`.
pub fn skip_comment(text: &str, i: usize) -> usize {
    text[i + 2..]
        .find("*/")
        .map_or(text.len(), |end| i + 2 + end + 2)
}

/// Returns the index of the quote closing the string that opens at `i`.
pub fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    let quote = bytes[i];
    i += 1;
    while i < bytes.len() && bytes[i] != quote {
        if bytes[i] == b'\\' {
            i += 1;
        }
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_skip_attribute_values_and_unescape() {
        assert_eq!(selector_names("a[href$=\".pdf\"].link"), ["link"]);
        assert_eq!(
            selector_names(".btn:is(.active, #main) > p"),
            ["btn", "active", "#main"]
        );
        assert_eq!(selector_names(".sm\\:flex .w-1\\/2"), ["sm:flex", "w-1/2"]);
        assert!(selector_names("li:nth-child(2n+1) a[data-x='#y']").is_empty());
        assert!(selector_names("50%, 12.5%").is_empty());
    }

    #[test]
    fn splits_top_level_commas_only() {
        assert_eq!(
            split_selector_list(".a, :is(.b, .c) p,[x=\",\"]"),
            [".a", ":is(.b, .c) p", "[x=\",\"]"]
        );
    }

    #[test]
    fn specificity_follows_selectors_level_4() {
        assert_eq!(specificity("#nav .btn:hover"), (1, 2, 0));
        assert_eq!(specificity("div.btn"), (0, 1, 1));
        assert_eq!(specificity("ul li a[href].link"), (0, 2, 3));
        assert_eq!(specificity("* .btn"), (0, 1, 0));
        assert_eq!(specificity("a::before"), (0, 0, 2));
        assert_eq!(specificity("p:first-line"), (0, 0, 2));
        assert_eq!(specificity(":where(#a .b) .c"), (0, 1, 0));
        assert_eq!(specificity(":is(#a, .b) p"), (1, 0, 1));
        assert_eq!(specificity(".a:not(.b.c, p)"), (0, 3, 0));
        assert_eq!(specificity("li:nth-child(2n+1 of .x)"), (0, 2, 1));
        assert_eq!(specificity("li:nth-child(2n+1)"), (0, 1, 1));
        assert_eq!(specificity("h1 + h2 ~ .x"), (0, 1, 2));
    }
}

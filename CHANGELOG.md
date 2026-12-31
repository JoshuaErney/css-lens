# Changelog

All notable changes to `css-lens` are documented here.

Format: [Semantic Versioning](https://semver.org) — `MAJOR.MINOR.PATCH`
- `MINOR` bump — new features
- `PATCH` bump — bug fixes

---

## [0.12.0] — 2026-12-31

### Added
- **CSS files** — the extension now attaches the language server to CSS
  buffers as well as HTML, so the CSS-side features (custom property hover,
  rename from a selector, document symbols, usage code lenses, and the "Remove
  unused rule" quick fix) are reachable in Zed
- **Offline start** — if GitHub can't be reached or the download fails, the
  newest already-installed version of the server is used instead of failing to
  start; within a session the resolved binary is reused without another GitHub
  request, and older versions are removed after an update
- **Diagnostic codes** — every diagnostic carries a stable code
  (`unknown-class`, `unknown-id`, `duplicate-class`, `duplicate-selector`,
  `unused-selector`), and quick fixes match on the code instead of the message
  text or severity
- **CSS nesting** — rules nested inside style rules (`.card { .title { } }`,
  `&.active`, `> .icon`, and nested `@media`) are indexed, so their classes get
  completions, hover, go-to-definition, and diagnostics; hover shows the
  resolved selector, such as `.card .title`

### Changed
- **Page-scoped keyframes and custom-property hover** — on a page that links
  stylesheets, `animation-name` completions, hover, and go-to-definition, and
  hover on `var(--name)` in `style=""`, now use only the linked stylesheets and
  the page's own `<style>` blocks, as class completions and diagnostics already
  did; pages with no `<link>` tags still see every stylesheet
- **Faster hover and typing in HTML** — each open page's stylesheet scope is
  resolved once and kept until its `<link>` tags or a stylesheet change, so
  hover, completion, go-to-definition, and diagnostics no longer re-read CSS
  from disk on every request or keystroke

### Fixed
- **Duplicate-selector false positives** — the warning compared class names, so
  `.btn:hover`, `.card .btn`, or `.btn, .btn:focus` were flagged as redefining
  `.btn`; it now compares the whole selector (ignoring whitespace) within the
  same `@media`/`@supports`/`@layer` context
- **`data-id`, `data-class`, and `data-style` misread** — their values were
  treated as IDs, classes, and inline styles, producing "Unknown CSS id" errors
  and stray completions and hovers
- **Unused-selector hints judged only open files** — hints (and the "Remove
  unused rule" quick fix) now use the workspace usage index, so a selector used
  in a closed HTML file is no longer reported unused or offered for deletion,
  and the hints agree with the "used N times" code lens
- **Stale unused-selector hints** — hints are now published at startup and
  refreshed when HTML is opened, edited, closed, or changed on disk, instead of
  only when a CSS or JS file is saved; only stylesheets whose diagnostics
  actually changed are re-published
- **Rename missed most CSS occurrences** — only the first match on a rule's
  first line was renamed, and a longer name earlier on the line (`.btn-x .btn`)
  caused the rule to be skipped; rename now updates every selector that uses
  the name, including later occurrences on a line, multi-line selector lists,
  and nested rules, while skipping attribute values, strings, and comments
- **Rename from CSS** — works from any line of a selector, not only the line a
  rule starts on, and reads unsaved stylesheet buffers instead of the disk copy
- **Rename skipped inline styles, JavaScript, and unsaved files** — selectors in
  `<style>` blocks, JS references (`classList`, `getElementsByClassName`,
  `getElementById`, `querySelector(All)`), and open HTML buffers not yet saved
  to disk are now renamed; find-references also includes unsaved buffers
- **UTF-16 columns** — HTML attribute ranges for rename, references, and
  diagnostics were byte offsets, so they landed in the wrong place on lines with
  non-ASCII text before the attribute
- **`querySelector` was not recognized** — the pattern only matched
  `querySelectorAll`, so classes used via `querySelector` got unused-selector
  hints
- **Attribute selector values indexed as classes** — `a[href$=".pdf"]` defined
  a class `pdf` (and `[data-x="#y"]` an ID `y`); selector names are now read by
  a scanner that skips attribute selectors, strings, and comments
- **Escaped class names** — `.sm\:flex` and `.w-1\/2` are indexed as `sm:flex`
  and `w-1/2`, matching how they are written in `class=""`, instead of `sm` and
  `w-1`
- **Specificity in hover** — pseudo-classes and attribute selectors now count
  as classes and pseudo-elements as types; `:where()` adds nothing,
  `:is()`/`:not()`/`:has()` add their most specific argument, and
  `:nth-child(… of S)` counts `S`. For a selector list, the selector that names
  the hovered class is scored instead of the first one
- **Commented-out `@keyframes` and `@import`** — they were indexed and followed
  as if live; comments are now ignored for both
- **Pages linking stylesheets css-lens cannot read** — with a CDN stylesheet
  (or a missing or oversized local one) linked alongside local CSS, every class
  from that stylesheet was an error; unknown classes and IDs on such pages are
  now hints that name the stylesheet they may come from, and the "Create CSS
  class" quick fix is still offered
- **Root-relative stylesheet links** — `href="/css/site.css"` now resolves
  against the workspace root instead of being ignored
- **Fallback release tag** — the tag tried when the latest-release lookup fails
  is now taken from the extension's own version instead of a hardcoded
  `v0.11.0` that had to be bumped by hand
- **Closing a stylesheet cleared its diagnostics** — duplicate and
  unused-selector diagnostics now stay when a CSS buffer is closed
- **"Remove unused rule" could edit another file** — a rule with the same name
  on the same line number of another stylesheet could be targeted; only rules in
  the requesting file are removed now
- **Code lens disagreed with unused hints** — a class used only from
  JavaScript, or only in an open HTML file outside the workspace, showed
  "unused" in the code lens without a hint; the lens now counts the same usage
  the hints do and shows "used in JavaScript" for JS-only classes
- **Quick fixes depended on message wording** — unknown-selector and
  unused-selector diagnostics now carry the selector in their `data`, and
  quick fixes read it from there (falling back to the message for clients that
  do not send `data` back)
- **"Create CSS class" used the saved copy of the stylesheet** — the new rule
  is now appended after the end of the open buffer, and the target stylesheet
  is chosen the same way every time

---

## [0.11.0] — 2026-10-23

### Added
- **Linux ARM64 and Windows builds** — releases now include binaries for
  `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, and
  `aarch64-pc-windows-msvc`; the extension downloads the matching asset and
  runs `css-lens.exe` on Windows
- **Every definition of a custom property in hover** — hovering a
  `--variable-name` lists each declaration with its rule and location, so theme
  overrides such as `[data-theme="dark"]` appear alongside the `:root` value
- **CI workflow** — tests and clippy run for the LSP on Linux, macOS, and
  Windows, and the extension is built and linted for `wasm32-wasip2`, on every
  push to `main` and every pull request

### Changed
- **Incremental usage index** — HTML class/ID usage counts and JS class
  references are indexed once at startup and then updated one file at a time
  from buffer edits and file-watcher events (now registered for `.html`, `.htm`,
  and `.js` as well as `.css`); typing no longer rescans every HTML file and
  unused-selector hints no longer re-read every `.js` file
- **LSP split into modules** — the single `main.rs` is now organised into
  `css`, `html`, `js`, `cursor`, `diagnostics`, `workspace`, `server`, and
  per-request `handlers` modules

### Fixed
- **Custom properties outside class/ID rules** — variables declared in `:root`,
  `html`, `body`, or attribute selectors were never indexed, so they were
  missing from completions and hover; every `--name: value` declaration is now
  recorded
- **Several declarations on one line** — `--a: 1; --b: 2` was read as a single
  declaration giving `--a` the value `1; --b: 2`; declarations are now split on
  unquoted semicolons
- **Duplicated imported selectors after save** — saving a CSS file re-parsed
  its `@import`s and added every imported selector again, causing false
  duplicate-selector warnings and repeated hover entries
- **Lost duplicate-selector warnings** — unused-selector hints overwrote
  duplicate-selector warnings for the same CSS file, and stale hints were never
  cleared; both are now published together
- **Hang on exit** — the server no longer hangs when Zed shuts it down
- **Dot-prefixed workspace root ignored** — a workspace whose root folder name
  starts with `.` was skipped entirely

---

## [0.10.0] — 2026-06-29

### Added
- **`@layer` context in hover and outline** — when a selector is nested inside a
  named `@layer` block, the hover tooltip shows the layer name alongside any
  `@media`/`@supports` context (e.g. _in `@layer base`_); the CSS document
  outline panel also shows the layer name in the container column
- **CSS custom-property hover in CSS files** — hovering `--variable-name`
  directly inside a `.css` file now shows its declared value; previously this
  only worked inside HTML `style=""` attributes
- **Workspace symbol search** — `workspace/symbol` is now implemented; the Zed
  symbol palette lists every CSS class (`.btn`) and ID (`#hero`) selector across
  the entire workspace, filterable by query string, with the source filename shown
  as context
- **Rename from CSS selector definition** — `F2` now works when the cursor is on
  a selector name inside a `.css` file; the rename updates the CSS selector and
  all HTML attribute references atomically; previously rename only triggered from
  HTML attributes
- **JS `classList` false-positive suppression** — the unused-selector hint now
  scans plain JavaScript files for `classList.add/remove/toggle/contains`,
  `getElementsByClassName`, and `querySelector`/`querySelectorAll` calls; class
  and ID names found in those calls are excluded from unused-selector hints so
  vanilla DOM manipulation in `.js` files never produces false positives
- **New HTML snippets** — `link` (stylesheet `<link>`), `meta` (name/content
  meta tag), `template` (template element for `cloneNode` patterns), `slot`
  (named slot for web components); total bundled snippet count is now 51

### Fixed
- **Scoped "unknown class" diagnostics** — HTML error diagnostics now check only
  CSS files reachable from that document's `<link rel="stylesheet">` tags and
  their `@import` chains; a class defined in an unlinked CSS file no longer
  suppresses the error in a page that never loads it
- **`:is()` / `:has()` / `:where()` / `:not()` class extraction** — class and
  ID names inside functional pseudo-class arguments (e.g.
  `.btn:is(.active, .focused)`) were previously stripped before extraction and
  never added to the class map, causing false "unknown class" errors and missing
  completions; they are now correctly indexed
- **Specificity `c` component always zero** — element-type selectors (`div`,
  `span`, `h1`, etc.) now contribute to the `c` component of the specificity
  score shown in hover tooltips; e.g. `div.btn` now correctly displays `(0,1,1)`
  instead of `(0,1,0)`
- **Snippet language identifier case** — renamed `snippets/html.json` →
  `snippets/HTML.json` to match Zed's `"HTML"` language identifier; on
  case-sensitive filesystems the bundled snippets were silently ignored by Zed

---

## [0.9.0] — 2026-06-15

### Added
- **Duplicate class detection** — a `class="btn btn"` attribute with the same
  token listed more than once now produces a WARNING diagnostic at the duplicate
  occurrence; multi-line and whitespace-padded cases are handled correctly
- **CSS document symbols** — Zed's outline panel now lists all selectors defined
  in a CSS file (`.btn`, `#hero`, etc.), sorted by line; selectors inside
  `@media` blocks show the query in the container-name column; the panel
  supports keyboard navigation and jump-to-selector
- **`@keyframes` name tracking** — animation names defined with `@keyframes`
  are indexed at startup and kept up to date on CSS saves; hover over a keyframe
  name in `style="animation-name: …"` shows file and line; go-to-definition
  jumps to the `@keyframes` rule; completions are offered when the cursor is in
  an `animation-name:` value
- **`style=""` property and value completions** — typing in a `style=""` attribute
  now offers property-name completions (75+ properties, kind: Property) and
  keyword-value completions for ~30 properties with discrete valid values (kind:
  Value); CSS custom properties (`--foo`) are still offered when the prefix
  starts with `--`; animation-name values are sourced from the `@keyframes` map
- **Code lens** — each CSS selector displays an inline "used N times" / "unused"
  count; usage is counted across all workspace HTML files; lenses update when any
  HTML file opens, changes, or closes

### Fixed
- `style=""` context detection now correctly skips semicolons inside quoted
  property values (`content: "a;b"`) when identifying the active declaration,
  preventing completion and hover from misidentifying the property context
- `scan_keyframes` now follows `@import` chains with a visited-set guard,
  matching `scan_directory`'s behaviour; keyframes defined in import-only files
  are no longer invisible to completions and go-to-definition
- `diagnostics_for_duplicate_classes` no longer skips the remainder of a line
  when a malformed multi-line attribute is terminated by a `<` tag boundary;
  `class=""` attributes appearing after the boundary on the same line are now
  correctly duplicate-checked
- Inline `<style>` block diagnostics now work for non-`file://` document URIs
  (untitled and virtual-filesystem documents); previously such documents always
  returned an empty inline map, producing false "Unknown CSS class" errors for
  classes defined in the document's own `<style>` blocks
- CSS variable hover now falls back to the global `var_map` when the
  per-document scoped map does not contain the variable; hovering over a custom
  property defined in an unlinked CSS file no longer silently returns nothing
- "Remove unused rule" code action now reads CSS content from the editor's
  in-memory buffer (when the file is open) rather than always reading from disk;
  previously, unsaved edits to the CSS file caused the deletion range to target
  the wrong lines

### Changed
- Scoped class-map computation (per-document `<link>` resolution + inline
  `<style>` parsing) is now performed once per LSP request in `route_request`
  and passed to handlers, rather than being independently computed inside each
  of `completion_handler`, `hover_handler`, and `definition_handler`
- Usage counts for code lens are pre-built whenever HTML files change and cached
  in server state; `code_lens_handler` no longer walks the workspace on every
  scroll event
- Workspace HTML walk logic is now shared between `workspace_html_refs` and
  `build_usage_counts` via a common `walk_html_files` helper; previously the
  WalkDir setup was duplicated verbatim in both functions
- `parse_css_content_at` merged into `parse_css_content` (new `base_line: u32`
  parameter); callers passing `0` are unchanged
- `collect_reachable` now applies the same `MAX_CSS_BYTES` size guard as
  `parse_css_file_inner`, preventing oversized/minified files from appearing in
  the scoped reachable set when they were excluded from the global class map
- Hint collection in the "Remove unused rule" code action is now a single pass
  over the diagnostics slice (previously two separate filtered iterators)

---

## [0.8.0] — 2026-06-14

### Added
- **Remove unused rule** — an unused CSS selector hint now offers a Quick Fix
  to delete the entire rule block; a multi-selector guard (`a, b { }`) ensures
  the action is only offered when every co-selector in the block is also unused,
  so no live rules are accidentally removed
- **Scope to linked CSS** — completions, hover, and go-to-definition are now
  filtered to CSS files reachable from the current HTML document via
  `<link rel="stylesheet">` tags and their `@import` chains; when no resolvable
  links are found the full workspace map is used as a fallback; diagnostics
  remain lenient (a class defined anywhere in the workspace never triggers an
  error); the "Create class/ID" code action also prefers a linked CSS file as
  its insertion target
- **Inline `<style>` block support** — classes and IDs defined inside `<style>`
  blocks are included in completions, hover, go-to-definition, and diagnostics
  for that HTML document; selector `definition_line` values are offset to the
  correct line in the HTML file so navigation lands in the right place; CSS
  variables declared in inline styles surface in `style=""` completions

### Fixed
- **Unclosed attribute bleeds into adjacent markup** — a `class="` or `id="`
  without a closing quote previously swallowed the remainder of the line and
  leaked into following lines, causing false "Unknown CSS class" errors for
  tokens that were never part of the attribute value; `<` is now treated as a
  hard boundary in both the same-line and continuation-line scanners so
  malformed attributes terminate cleanly; genuine multi-line class attributes
  (no `<` between the opening quote and its closing quote) are unaffected

---

## [0.7.2] — 2026-06-09

### Changed
- **Binary renamed to `css-lens`** — the LSP binary, release asset filenames, and
  all internal identifiers are now `css-lens` to match the extension rebrand;
  release assets are now named `css-lens-{version}-{target}.tar.gz`

---

## [0.7.1] — 2026-06-09

### Fixed
- **Stale "Unknown CSS class" after save** — the LSP server now registers a
  `workspace/didChangeWatchedFiles` file watcher for `**/*.css` during
  initialization; previously no watcher was registered so the editor never
  notified the server when a CSS file was saved, leaving the class map and HTML
  diagnostics permanently stale until the LSP was restarted

---

## [0.7.0] — 2026-06-09

### Fixed
- **Rename word-boundary bug** — renaming `.btn` no longer corrupts sibling
  classes like `.btn-primary` that appear on the same CSS selector line; the
  rename edit now checks that the match is a complete token before applying
- **UTF-16 column crash** — `pos.character` (a UTF-16 code-unit offset as
  required by the LSP spec) was previously used directly as a UTF-8 byte
  offset, causing a panic on any document line containing non-ASCII characters
  (accented letters, em-dashes, etc.); a proper `utf16_offset_to_byte`
  conversion is now applied throughout all position-dependent helpers
- **Duplicate-parse via `@import`** — `scan_directory` now shares a single
  `visited` set across all files; previously a file that appeared both directly
  in the workspace and in an `@import` chain was parsed twice, generating
  false-positive "already defined" duplicate-selector warnings
- **Digit-start identifiers** — `is_valid_css_ident` now rejects names that
  start with a digit (e.g. `2col`), which the CSS Syntax Level 3 spec
  disallows as class/ID selectors; renaming to such a name previously wrote
  invalid CSS silently
- **`extract_quoted` multi-token messages** — the code-action name extractor
  used `find` + `rfind`, which would return a garbage span if a diagnostic
  message ever contained two quoted tokens; it now uses `find` twice to always
  extract the first quoted span
- **Extension fallback tag** — the hard-coded fallback release tag in the Zed
  extension was still pointing to `v0.6.0` after the previous release; updated
  to `v0.7.0`

### Improved
- **Completion performance** — `build_insert_text` no longer calls
  `cursor_context` once per completion candidate; the cursor line and column
  are computed once before the candidate map, reducing work from
  O(candidates × document\_lines) to O(document\_lines) per request
- **Shared cursor context** — all position-dependent helpers (`in_attr`,
  `style_prefix`, `completion_context`, `id_completion_context`, `word_at`,
  `build_insert_text`) now share a single `cursor_context` helper that builds
  the before-cursor string in one pass, eliminating redundant line iteration
- **Color deduplication** — `color_summary` now uses a `HashSet` for O(1)
  membership checks instead of `Vec::contains` (O(n) per check)

---

## [0.6.0] — 2026-06-09

### Added
- **Find all references** — from a class or ID in an HTML `class=""` / `id=""`
  attribute, finds every other HTML file in the workspace that uses the same
  name (`textDocument/references`)
- **Rename** — renaming a class or ID updates its CSS selector definition and
  every HTML attribute reference across the workspace (`textDocument/rename`)
- **Code action: Create class/ID** — when a class or ID is flagged as undefined
  in HTML, a Quick Fix offer appears to append the rule to the nearest CSS file
  (`textDocument/codeAction`)
- **CSS variable completions** — CSS custom properties (`--name`) are extracted
  from parsed CSS and offered as completions when typing `--` inside a
  `style="..."` attribute
- **CSS variable hover** — hovering over a `--variable-name` inside `style=""`
  shows its declared value
- **Color values in hover** — hex, `rgb()`, and `hsl()` values found in a
  rule's properties are highlighted inline in the tooltip
- **Unused-selector hint** — CSS selectors not referenced in any currently-open
  HTML file are flagged with a soft hint; suppressed when no HTML files are open
  so JS-driven classes are never falsely flagged
- **File size cap** — CSS files over 500 KB are skipped during scanning to
  prevent stalling on minified bundles

---

## [0.5.0] — 2026-06-09

### Added
- **Diagnostics: undefined classes/IDs** — class and ID names in HTML that don't
  exist in any scanned CSS file are now underlined as errors; the squiggle
  clears as soon as the definition is added to CSS and the file is saved
- **Diagnostics: duplicate selectors** — if the same class or ID is defined more
  than once in the same CSS file, every definition after the first is flagged as
  a warning
- **Specificity score in hover** — each hover tooltip now shows the computed
  CSS specificity as `(a,b,c)` (IDs, classes, type selectors)

---

## [0.4.0] — 2026-06-09

### Added
- **`@media` / `@supports` context in hover** — when a rule is nested inside a
  media query, the hover tooltip shows which query it belongs to
  (e.g. _inside `@media (max-width: 768px)`_)
- **ID selector support** — `#id` selectors in CSS are now parsed alongside
  class selectors; completions, hover, and go-to-definition all work inside
  `id="..."` attributes
- **Single-value guard for `id="..."`** — completions stop being offered once
  the attribute already has a value, since IDs are single-value
- **GitHub Actions release workflow** — pushing a `v*` tag now automatically
  builds for all three targets and publishes the release assets

### Changed
- CSS parser rewritten from a flat regex to a proper brace-depth-aware walker.
  This correctly handles `@media` blocks, `@supports`, `@layer`, nested rules,
  and string literals containing `{` or `}` characters.
- `@layer` and other block @-rules are now traversed so selectors inside them
  are found; they inherit the enclosing media query context if any.

---

## [0.3.0] — 2026-06-09

### Added
- **Full selector in hover** — hover tooltips now show the complete selector
  (e.g. `.btn.btn--primary`) instead of just the bare class name
- **Line numbers in hover** — hover tooltips now include the source line number
  (e.g. `styles.css:42`)
- **All definitions in hover** — when a class is defined in more than one file,
  hover lists every definition numbered with its file, line, and CSS block
- **Multi-location go-to-definition** — when a class has multiple definitions,
  go-to-definition returns all locations so the editor presents a picker

### Fixed
- **Last-write-wins bug** — if the same class name appeared in multiple CSS
  files, only the last parsed definition was kept; all definitions are now
  preserved and surfaced in hover and go-to-definition

---

## [0.2.0] — 2026-06-08

### Added
- **Multi-class completions** — completions now trigger correctly when a `class`
  attribute already contains one or more class names (e.g. `class="btn |"`)
- **Class filtering** — classes already present in the attribute are excluded
  from suggestions so you only see what you can still add
- **Case-insensitive matching** — typing `BTN` or `Btn` will match `btn`
- **Smart spacing** — inserted class names include a leading or trailing space
  automatically when the cursor is flush against another class name
- **`@import` following** — the CSS scanner now follows `@import` statements
  recursively, so classes defined in imported files appear in completions
- **Cycle detection** — circular `@import` chains are detected and skipped
- **Go to definition** — `Cmd+Click` on a class name inside a `class="..."`
  attribute jumps to its definition in the source CSS file

### Changed
- Completions are now sorted alphabetically for a stable, predictable list
- CSS comment stripping now preserves newlines, keeping definition line numbers
  accurate even in files with multi-line block comments

### Fixed
- Regexes are now compiled once at startup via `OnceLock` instead of on every
  keystroke, improving responsiveness in large files

---

## [0.1.0] — 2026-06-08

### Added
- Initial release
- Scans workspace `.css` files for class selectors on startup
- Autocomplete inside `class="..."` attributes in HTML files
- Hover tooltips showing CSS property declarations for a class
- Incremental file watching — only the changed `.css` file is re-parsed on save
- `node_modules` and hidden directories excluded from the initial scan
- Symlink following disabled to prevent scanning outside the workspace
- Same-filename collision fix — files in different directories with the same
  name are tracked independently

//! Source budget (OpenSpec change `restructure-gpui-large-modules`, design D12).
//!
//! Clippy has no file-length lint, so this test walks `src/` and fails when:
//!
//! * a production file is over [`BUDGET`] lines and is not in [`EXCEPTIONS`];
//! * a file in [`EXCEPTIONS`] is over its ceiling, or more than [`HEADROOM`]
//!   lines below it (ceilings only go down: lower the ceiling, and remove the
//!   entry once the file is under the budget);
//! * `impl AgentsStore` appears outside `src/store.rs` and `src/store/`;
//! * `too_many_lines`, `cognitive_complexity` or `type_complexity` appears
//!   inside an `allow(..)` or `expect(..)` attribute (OpenSpec change
//!   `finish-gpui-restructure`, design D7): split the function instead of
//!   suppressing the lint;
//! * a file has more `too_many_arguments` suppressions than its entry in
//!   [`ARGUMENT_DEBT`] (the table only shrinks);
//! * a struct has more than [`MAX_STRUCT_FIELDS`] fields and is not in
//!   [`FIELD_EXCEPTIONS`], or is over its ceiling there;
//! * a size is written in plain pixels and not in the interface's unit
//!   (`kit::rpx`, `kit::ui_px`), so it would not follow the interface size,
//!   and is not in [`PLAIN_PIXELS`].
//!
//! *Production lines* are a file's lines minus test code: whole test files
//! (`tests.rs`, `*_tests.rs`, `test_support.rs`, anything under a `tests/`
//! directory) and the bodies of inline `#[cfg(test)] mod name { .. }` blocks.
//! A `#[cfg(test)] mod name;` declaration is one line and starts no region.

use std::path::{Path, PathBuf};

/// Production lines a file may have.
const BUDGET: usize = 2_000;

/// How far below its ceiling an excepted file may sit before the ceiling has
/// to be lowered. It is also the headroom the ceilings were given when the
/// test landed, so in-flight branches keep passing until their file is split.
const HEADROOM: usize = 500;

/// Files over [`BUDGET`], with the ceiling of their production lines.
/// Entries are removed as the files are split.
///
/// Each ceiling is the file's production size when the test landed plus
/// [`HEADROOM`].
const EXCEPTIONS: &[(&str, usize)] = &[
    ("src/quick/panel.rs", 4_213),
    ("src/ui/automations.rs", 2_684),
    ("src/ui/kit.rs", 2_598),
    ("src/ui/session_view/tool_cards.rs", 3_151),
];

/// Lints that are never suppressed: a function that trips one is split.
const NEVER_SUPPRESSED: &[&str] = &["too_many_lines", "cognitive_complexity", "type_complexity"];

/// `#[expect(clippy::too_many_arguments)]` per file. Each is a parameter list
/// that should become a view struct. The table only shrinks: a new function
/// takes at most 7 parameters, and a fixed one drops its attribute (clippy
/// fails the unfulfilled `expect`) and lowers its entry here.
const ARGUMENT_DEBT: &[(&str, usize)] = &[
    ("src/film/mod.rs", 1),
    ("src/quick/panel.rs", 1),
    ("src/store/fork.rs", 2),
    ("src/store/updates.rs", 1),
    ("src/ui/automations.rs", 1),
    ("src/ui/code.rs", 2),
    ("src/ui/inbox.rs", 2),
    ("src/ui/log_view.rs", 1),
    ("src/ui/mesh_sharing/providers.rs", 4),
    ("src/ui/mesh_sharing/quota.rs", 3),
    ("src/ui/sessions.rs", 1),
    ("src/ui/sidebar.rs", 1),
    ("src/update/install/macos.rs", 1),
];

/// Fields a struct may have without an entry in [`FIELD_EXCEPTIONS`].
const MAX_STRUCT_FIELDS: usize = 35;

/// How far below its ceiling a struct may sit before the ceiling is lowered.
const FIELD_HEADROOM: usize = 5;

/// Structs over [`MAX_STRUCT_FIELDS`]: file, struct and the ceiling of its
/// fields. Regroup the fields into sub-structs, as `QmtApp` was, instead of
/// raising a ceiling.
const FIELD_EXCEPTIONS: &[(&str, &str, usize)] = &[
    ("src/quick/panel.rs", "QuickPanel", 49),
    ("src/session.rs", "SessionView", 41),
    ("src/store/prefs.rs", "Prefs", 41),
];

/// Fixed sizes in plain pixels that stay the same at every interface size, by
/// file: how many, and why. Anything else a user sees is written with
/// `kit::rpx`, or `kit::ui_px` where a `Pixels` is needed. `px(0.)`, `px(1.)`
/// (a hairline) and values measured at run time need no entry.
const PLAIN_PIXELS: &[(&str, usize, &str)] = &[
    ("src/quick/chrome/linux.rs", 1, "the window's frame"),
    ("src/quick/chrome/mod.rs", 3, "the window's corners"),
    ("src/theme/fonts.rs", 1, "measures a font, shows nothing"),
    ("src/theme/mod.rs", 1, "the window's corners"),
    (
        "src/ui/chrome.rs",
        1,
        "room for the system's window buttons",
    ),
    ("src/ui/diff_view.rs", 1, "two hairlines"),
    ("src/ui/log_view.rs", 1, "rows drawn beyond the view"),
    ("src/ui/mod.rs", 6, "the window's own size and buttons"),
    ("src/ui/preview.rs", 1, "a soft shadow, like gpui's own"),
    ("src/ui/selectable.rs", 2, "tolerance of a text selection"),
    (
        "src/ui/session_view/tools.rs",
        1,
        "a step of the mouse wheel",
    ),
    (
        "src/ui/session_view/transcript.rs",
        1,
        "rows drawn beyond the view",
    ),
    ("src/ui/sessions.rs", 1, "rows drawn beyond the view"),
    (
        "src/ui/sidebar.rs",
        2,
        "rows drawn beyond the view; half a hairline",
    ),
    ("src/ui/text_settings.rs", 2, "the system's window buttons"),
];

/// Replace the contents of comments, string literals and char literals with
/// spaces, keeping newlines, delimiters and everything else in place. What is
/// left can be searched for braces and keywords without being fooled.
fn blank_literals(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    out.extend([' ', ' ']);
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    out.extend([' ', ' ']);
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(blank(chars[i]));
                    i += 1;
                }
            }
        } else if c == 'r' && is_raw_string_start(&chars, i) {
            // r"..", r#".."#, br"..": count the hashes, find the closing quote.
            out.push('r');
            i += 1;
            let mut hashes = 0;
            while chars[i] == '#' {
                hashes += 1;
                out.push('#');
                i += 1;
            }
            out.push('"');
            i += 1;
            while i < chars.len() {
                if chars[i] == '"' && (0..hashes).all(|k| chars.get(i + 1 + k) == Some(&'#')) {
                    out.push('"');
                    out.extend(std::iter::repeat_n('#', hashes));
                    i += 1 + hashes;
                    break;
                }
                out.push(blank(chars[i]));
                i += 1;
            }
        } else if c == '"' {
            out.push('"');
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(' ');
                    out.push(blank(chars[i + 1]));
                    i += 2;
                } else {
                    out.push(blank(chars[i]));
                    i += 1;
                }
            }
            if i < chars.len() {
                out.push('"');
                i += 1;
            }
        } else if c == '\'' {
            // A char literal ('x', '\n', '\u{..}') or a lifetime ('a).
            let is_char = match next {
                Some('\\') => true,
                Some(_) => chars.get(i + 2) == Some(&'\''),
                None => false,
            };
            if is_char {
                out.push('\'');
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        out.extend([' ', ' ']);
                        i += 2;
                    } else {
                        out.push(' ');
                        i += 1;
                    }
                }
                if i < chars.len() {
                    out.push('\'');
                    i += 1;
                }
            } else {
                out.push('\'');
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out.into_iter().collect()
}

/// `true` when the `r` at `i` starts a raw string (`r"`, `r#"`, not an
/// identifier ending in `r`).
fn is_raw_string_start(chars: &[char], i: usize) -> bool {
    if i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
        // `br"` is a raw byte string; any other identifier character is not.
        if !(chars[i - 1] == 'b'
            && (i < 2 || !(chars[i - 2].is_alphanumeric() || chars[i - 2] == '_')))
        {
            return false;
        }
    }
    let mut j = i + 1;
    while chars.get(j) == Some(&'#') {
        j += 1;
    }
    chars.get(j) == Some(&'"')
}

/// Lines (zero-based, inclusive) of inline `#[cfg(test)] mod name { .. }`
/// blocks, from the attribute to the closing brace.
fn inline_test_regions(src: &str) -> Vec<(usize, usize)> {
    let blanked: Vec<char> = blank_literals(src).chars().collect();
    let mut regions = Vec::new();
    let mut line_of = Vec::with_capacity(blanked.len());
    let mut line = 0;
    for &c in &blanked {
        line_of.push(line);
        if c == '\n' {
            line += 1;
        }
    }
    let mut i = 0;
    while i < blanked.len() {
        if blanked[i] == '#' && blanked.get(i + 1) == Some(&'[') {
            let attr_start = i;
            let Some(end) = attr_end(&blanked, i) else {
                break;
            };
            let text: String = blanked[i..=end]
                .iter()
                .filter(|c| !c.is_whitespace())
                .collect();
            i = end + 1;
            if text != "#[cfg(test)]" {
                continue;
            }
            // Skip further attributes, then expect `[pub ..] mod name` and `{` or `;`.
            let mut j = i;
            loop {
                j = skip_ws(&blanked, j);
                if blanked.get(j) == Some(&'#') && blanked.get(j + 1) == Some(&'[') {
                    match attr_end(&blanked, j) {
                        Some(e) => j = e + 1,
                        None => return regions,
                    }
                } else {
                    break;
                }
            }
            let rest: String = blanked[j..].iter().take(80).collect();
            let header = rest.split(['{', ';']).next().unwrap_or("");
            let is_mod = header.split_whitespace().any(|w| w == "mod")
                && header.split_whitespace().all(|w| {
                    w == "mod"
                        || w == "pub"
                        || w.starts_with("pub(")
                        || w.ends_with(')')
                        || is_ident(w)
                });
            let opens = rest.find(['{', ';']).map(|k| rest.as_bytes()[k] == b'{');
            if is_mod && opens == Some(true) {
                let open = j + rest.find('{').expect("checked");
                if let Some(close) = matching_brace(&blanked, open) {
                    regions.push((line_of[attr_start], line_of[close]));
                    i = close + 1;
                }
            }
        } else {
            i += 1;
        }
    }
    regions
}

fn is_ident(w: &str) -> bool {
    !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn skip_ws(chars: &[char], mut i: usize) -> usize {
    while chars.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    i
}

/// Index of the `]` closing the attribute that starts at `i` (`#[`).
fn attr_end(chars: &[char], i: usize) -> Option<usize> {
    let mut depth = 0;
    // Start after the opening `[` of `#[`.
    for (k, &c) in chars.iter().enumerate().skip(i + 2) {
        match c {
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    return Some(k);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn matching_brace(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (k, &c) in chars.iter().enumerate().skip(open) {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_test_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == "tests.rs"
        || name == "test_support.rs"
        || name.ends_with("_tests.rs")
        || rel.split('/').any(|seg| seg == "tests")
}

/// Production lines of a file: all of them minus whole test files and inline
/// test module bodies.
fn production_lines(rel: &str, src: &str) -> usize {
    if is_test_file(rel) {
        return 0;
    }
    let total = src.lines().count();
    let test: usize = inline_test_regions(src)
        .iter()
        .map(|(s, e)| e - s + 1)
        .sum();
    total.saturating_sub(test)
}

/// `true` when the source has an `impl AgentsStore { .. }` block.
fn impls_agents_store(src: &str) -> bool {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let blanked = blank_literals(src);
    let mut rest = blanked.as_str();
    while let Some(at) = rest.find("impl") {
        let before_ok = rest[..at].chars().next_back().is_none_or(|c| !is_ident(c));
        let after = &rest[at + 4..];
        let trimmed = after.trim_start();
        let spaced = trimmed.len() < after.len();
        let named = trimmed.strip_prefix("AgentsStore");
        if before_ok
            && spaced
            && named.is_some_and(|tail| tail.chars().next().is_none_or(|c| !is_ident(c)))
        {
            return true;
        }
        rest = &rest[at + 4..];
    }
    false
}

/// The lints of `lints` named inside an `allow(..)` or `expect(..)`, one entry
/// per mention, whether on its own attribute or inside a `cfg_attr`. Strings
/// and comments are blanked first, so a `reason = ".."` or a doc mention does
/// not count.
fn suppressed(src: &str, lints: &[&str]) -> Vec<String> {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let blanked: Vec<char> = blank_literals(src).chars().collect();
    let mut found = Vec::new();
    for keyword in ["allow", "expect"] {
        let word: Vec<char> = keyword.chars().collect();
        let mut i = 0;
        while i + word.len() <= blanked.len() {
            let at_word = blanked[i..i + word.len()] == word[..]
                && (i == 0 || !is_ident(blanked[i - 1]))
                && !blanked.get(i + word.len()).is_some_and(|c| is_ident(*c));
            if at_word {
                let open = skip_ws(&blanked, i + word.len());
                if blanked.get(open) == Some(&'(')
                    && let Some(close) = matching_paren(&blanked, open)
                {
                    let inner: Vec<char> = blanked[open + 1..close].to_vec();
                    for lint in lints {
                        found.extend(mentions(&inner, lint).iter().map(|_| (*lint).to_string()));
                    }
                }
            }
            i += 1;
        }
    }
    found
}

/// Positions where `lint` appears in `chars` as a whole identifier.
fn mentions(chars: &[char], lint: &str) -> Vec<usize> {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let word: Vec<char> = lint.chars().collect();
    (0..chars.len().saturating_sub(word.len() - 1))
        .filter(|&i| {
            chars[i..i + word.len()] == word[..]
                && (i == 0 || !is_ident(chars[i - 1]))
                && !chars.get(i + word.len()).is_some_and(|c| is_ident(*c))
        })
        .collect()
}

/// Every `struct Name { .. }` of the source with its number of fields. Tuple
/// and unit structs have no names to count and are skipped.
fn struct_field_counts(src: &str) -> Vec<(String, usize)> {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let blanked: Vec<char> = blank_literals(src).chars().collect();
    let mut out = Vec::new();
    for at in mentions(&blanked, "struct") {
        let name_start = skip_ws(&blanked, at + "struct".len());
        let name: String = blanked[name_start..]
            .iter()
            .take_while(|c| is_ident(**c))
            .collect();
        if name.is_empty() || name_start == at + "struct".len() {
            continue;
        }
        let mut i = name_start + name.len();
        while i < blanked.len() && !matches!(blanked[i], '{' | ';' | '(') {
            i += 1;
        }
        if blanked.get(i) != Some(&'{') {
            continue;
        }
        let Some(close) = matching_brace(&blanked, i) else {
            continue;
        };
        out.push((name, top_level_entries(&blanked[i + 1..close])));
    }
    out
}

/// Comma separated entries of a struct body, ignoring commas inside brackets,
/// parentheses, braces and generics (`->` is not a closing angle bracket).
fn top_level_entries(body: &[char]) -> usize {
    let mut depth = 0usize;
    let mut entries = 0usize;
    let mut has_text = false;
    for (i, c) in body.iter().enumerate() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '>' if i == 0 || body[i - 1] != '-' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                entries += usize::from(has_text);
                has_text = false;
                continue;
            }
            _ => {}
        }
        has_text |= !c.is_whitespace();
    }
    entries + usize::from(has_text)
}

fn matching_paren(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, c) in chars[open..].iter().enumerate() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()))
        .map(|e| e.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            source_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn is_store_file(rel: &str) -> bool {
    rel == "store.rs" || rel.starts_with("store/")
}

#[test]
fn source_budget() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    source_files(&src, &mut files);
    let mut failures = Vec::new();
    let mut seen_exceptions = Vec::new();
    let mut seen_field_exceptions: Vec<(String, String)> = Vec::new();
    for path in &files {
        let rel = path
            .strip_prefix(&src)
            .expect("under src")
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let lines = production_lines(&rel, &text);
        match EXCEPTIONS.iter().find(|(p, _)| *p == format!("src/{rel}")) {
            Some((p, ceiling)) => {
                seen_exceptions.push(*p);
                if lines > *ceiling {
                    failures.push(format!(
                        "{p}: {lines} production lines is over its ceiling of {ceiling}; split the file, do not raise the ceiling"
                    ));
                } else if lines + HEADROOM < *ceiling {
                    failures.push(format!(
                        "{p}: {lines} production lines is more than {HEADROOM} below its ceiling of {ceiling}; lower the ceiling to {}{}",
                        lines + HEADROOM,
                        if lines <= BUDGET { " (the file fits the budget: remove the exception)" } else { "" }
                    ));
                }
            }
            None if lines > BUDGET => failures.push(format!(
                "src/{rel}: {lines} production lines is over the budget of {BUDGET}; split it into modules"
            )),
            None => {}
        }
        for lint in suppressed(&text, NEVER_SUPPRESSED)
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
        {
            failures.push(format!(
                "src/{rel}: `{lint}` in an allow or expect attribute; split the function instead of suppressing the lint"
            ));
        }
        let debt = suppressed(&text, &["too_many_arguments"]).len();
        let ceiling = ARGUMENT_DEBT
            .iter()
            .find(|(p, _)| *p == format!("src/{rel}"))
            .map_or(0, |(_, n)| *n);
        if debt > ceiling {
            failures.push(format!(
                "src/{rel}: {debt} `too_many_arguments` suppressions, the table allows {ceiling}; group the parameters into a view struct instead of suppressing the lint"
            ));
        } else if debt < ceiling {
            failures.push(format!(
                "src/{rel}: {debt} `too_many_arguments` suppressions, ARGUMENT_DEBT says {ceiling}; lower the entry{}",
                if debt == 0 { " (remove it)" } else { "" }
            ));
        }
        for (name, fields) in struct_field_counts(&text) {
            let exception = FIELD_EXCEPTIONS
                .iter()
                .find(|(p, n, _)| *p == format!("src/{rel}") && *n == name);
            match exception {
                Some((_, _, max)) => {
                    seen_field_exceptions.push((format!("src/{rel}"), name.clone()));
                    if fields > *max {
                        failures.push(format!(
                            "src/{rel}: struct {name} has {fields} fields, over its ceiling of {max}; regroup the fields into sub-structs"
                        ));
                    } else if fields + FIELD_HEADROOM < *max {
                        failures.push(format!(
                            "src/{rel}: struct {name} has {fields} fields, more than {FIELD_HEADROOM} below its ceiling of {max}; lower the ceiling to {}{}",
                            fields + FIELD_HEADROOM,
                            if fields <= MAX_STRUCT_FIELDS { " (it fits the limit: remove the exception)" } else { "" }
                        ));
                    }
                }
                None if fields > MAX_STRUCT_FIELDS => failures.push(format!(
                    "src/{rel}: struct {name} has {fields} fields, over the limit of {MAX_STRUCT_FIELDS}; regroup them into sub-structs"
                )),
                None => {}
            }
        }
        if !is_store_file(&rel) && impls_agents_store(&text) {
            failures.push(format!(
                "src/{rel}: `impl AgentsStore` outside src/store.rs and src/store/; add the method to a store module"
            ));
        }
    }
    for (p, _) in EXCEPTIONS {
        if !seen_exceptions.contains(p) {
            failures.push(format!(
                "{p}: listed in EXCEPTIONS but the file does not exist; remove the entry"
            ));
        }
    }
    for (p, name, _) in FIELD_EXCEPTIONS {
        if !seen_field_exceptions.contains(&((*p).to_string(), (*name).to_string())) {
            failures.push(format!(
                "{p}: struct {name} is listed in FIELD_EXCEPTIONS but does not exist; remove the entry"
            ));
        }
    }
    for (p, _) in ARGUMENT_DEBT {
        if !files
            .iter()
            .any(|f| f.ends_with(p.trim_start_matches("src/")))
        {
            failures.push(format!(
                "{p}: listed in ARGUMENT_DEBT but the file does not exist; remove the entry"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "source budget:\n{}",
        failures.join("\n")
    );
}

/// Lines (from 1) of `src` that write a fixed size in plain pixels:
/// `px(<numbers and constants>)`, or one of gpui's pixel borders over 1 px.
fn plain_pixels(src: &str) -> Vec<usize> {
    let blanked: Vec<char> = blank_literals(src).chars().collect();
    let tests = inline_test_regions(src);
    let line = |at: usize| blanked[..at].iter().filter(|c| **c == '\n').count();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut found = Vec::new();
    for at in mentions(&blanked, "px") {
        let open = skip_ws(&blanked, at + 2);
        // `.px(..)` is horizontal padding.
        if blanked.get(open) != Some(&'(') || (at > 0 && blanked[at - 1] == '.') {
            continue;
        }
        let Some(close) = matching_paren(&blanked, open) else {
            continue;
        };
        let inner: String = blanked[open + 1..close].iter().collect();
        let words: Vec<&str> = (inner.split(|c: char| !word(c) && c != '.'))
            .filter(|w| !w.is_empty())
            .collect();
        let constant = |w: &&str| !w.chars().any(char::is_lowercase);
        let hairline = |w: &&str| w.parse::<f32>().is_ok_and(|n| n == 0. || n == 1.);
        // A choice of two sizes is as fixed as one.
        let fixed = words.first() == Some(&"if") && inner.contains('{')
            || words
                .iter()
                .all(|w| constant(w) || ["Self", "kit", "super"].contains(w));
        if fixed && !words.iter().all(hairline) {
            found.push(line(at));
        }
    }
    let code: String = blanked.iter().collect();
    for (n, text) in code.lines().enumerate() {
        let thick = |w: &&str| {
            w.strip_prefix("border")
                .and_then(|w| w.rsplit_once('_'))
                .is_some_and(|(_, width)| width.parse::<u32>().is_ok_and(|n| n > 1))
        };
        let words = text.split(|c: char| !word(c));
        found.extend(words.filter(thick).map(|_| n));
    }
    found.retain(|n| !tests.iter().any(|(s, e)| (s..=e).contains(&n)));
    found.sort_unstable();
    found.iter().map(|n| n + 1).collect()
}

#[test]
fn sizes_follow_the_interface_size() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    source_files(&src, &mut files);
    let mut failures = Vec::new();
    let mut seen = Vec::new();
    for path in &files {
        let rel = path.strip_prefix(&src).expect("under src");
        let rel = format!("src/{}", rel.to_string_lossy().replace('\\', "/"));
        if is_test_file(&rel) || rel.starts_with("src/film/") {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let lines = plain_pixels(&text);
        let entry = PLAIN_PIXELS.iter().find(|(p, ..)| *p == rel);
        seen.extend(entry.map(|(p, ..)| *p));
        let allowed = entry.map_or(0, |(_, n, _)| *n);
        if lines.len() > allowed {
            failures.push(format!(
                "{rel}: {} plain pixel sizes (lines {lines:?}), {allowed} allowed; write a size with `kit::rpx` or `kit::ui_px`, so that it follows the interface size",
                lines.len()
            ));
        } else if lines.len() < allowed {
            failures.push(format!(
                "{rel}: {} plain pixel sizes, PLAIN_PIXELS says {allowed}; lower the entry",
                lines.len()
            ));
        }
    }
    for (p, ..) in PLAIN_PIXELS {
        if !seen.contains(p) {
            failures.push(format!(
                "{p}: listed in PLAIN_PIXELS but the file does not exist; remove the entry"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "plain pixels:\n{}",
        failures.join("\n")
    );
}

/// Modules the browser build leaves out.
const NATIVE_ONLY: &[&str] = &[
    "agent_lifetime.rs",
    "film/",
    "quick/",
    "store/updates.rs",
    "ui/updates.rs",
];

/// `std::time`'s clocks compile for the browser and panic there when read:
/// outside [`NATIVE_ONLY`], a line that names one is under a `cfg` for the
/// native build. `crate::session::Instant` works on both.
#[test]
fn the_browser_build_reads_no_std_clock() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    source_files(&src, &mut files);
    let mut found = Vec::new();
    for path in &files {
        let rel = path.strip_prefix(&src).expect("under src");
        let rel = rel.to_string_lossy().replace('\\', "/");
        if is_test_file(&rel) || NATIVE_ONLY.iter().any(|m| rel.starts_with(m)) {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let tests = inline_test_regions(&text);
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in blank_literals(&text).lines().enumerate() {
            let clock = line.contains("std::time::")
                && ["Instant", "SystemTime"]
                    .iter()
                    .any(|c| !mentions(&line.chars().collect::<Vec<_>>(), c).is_empty());
            // The attribute is on the line above, or above the block's brace.
            let native = lines[n.saturating_sub(2)..n]
                .iter()
                .any(|l| l.contains("#[cfg(not(target_family = \"wasm\"))]"));
            if clock && !native && !tests.iter().any(|(s, e)| (*s..=*e).contains(&n)) {
                found.push(format!("src/{rel}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "std clocks:\n{}", found.join("\n"));
}

mod counter {
    use super::*;

    #[test]
    fn cfg_test_mod_declaration_is_not_a_test_region() {
        let src = "#[cfg(test)]\nmod open_tests;\nfn a() {}\nfn b() {}\n";
        assert!(inline_test_regions(src).is_empty());
        assert_eq!(production_lines("store.rs", src), 4);
    }

    #[test]
    fn inline_test_mod_body_is_excluded() {
        let src = "fn a() {}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() {}\n}\nfn b() {}\n";
        assert_eq!(inline_test_regions(src), vec![(1, 6)]);
        assert_eq!(production_lines("x.rs", src), 2);
        // Whole test files count as no production lines at all.
        assert_eq!(production_lines("store/tests.rs", src), 0);
        assert_eq!(production_lines("ui/session_view/test_support.rs", src), 0);
        assert_eq!(production_lines("quick/tests/a.rs", src), 0);
    }

    #[test]
    fn braces_in_strings_and_comments_are_ignored() {
        let src = concat!(
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    // an unbalanced } in a comment\n",
            "    /* and { in a block /* nested } */ comment */\n",
            "    const S: &str = \"}}} {\";\n",
            "    const R: &str = r#\"} \" }\"#;\n",
            "    const C: char = '}';\n",
            "    fn f<'a>(x: &'a str) {}\n",
            "}\n",
            "fn prod() {}\n",
        );
        assert_eq!(inline_test_regions(src), vec![(0, 8)]);
        assert_eq!(production_lines("x.rs", src), 1);
    }

    #[test]
    fn a_fixed_pixel_size_is_found() {
        let src = "fn a() {\n    el.w(px(30.))\n        .h(gpui_kit::px(Self::SIZE + 2.))\n        .p(px(if c { 4. } else { 8. }))\n        .border_l_2()\n}\n";
        assert_eq!(plain_pixels(src), [2, 3, 4, 5]);
        let fine = "fn a() {\n    // px(30.)\n    el.px(8.).h(px(1.)).w(px(0.)).w(px(measured + 4.)).w(rpx(30.)).border_1()\n}\n#[cfg(test)]\nmod tests {\n    fn t() { px(30.); }\n}\n";
        assert!(plain_pixels(fine).is_empty());
    }

    #[test]
    fn impl_agents_store_is_found_in_code_only() {
        assert!(impls_agents_store("impl AgentsStore {\n}\n"));
        assert!(!impls_agents_store(
            "// impl AgentsStore\nconst S: &str = \"impl AgentsStore\";\n"
        ));
        assert!(!impls_agents_store("impl AgentsStoreExt for X {}\n"));
    }

    #[test]
    fn a_structural_suppression_is_found() {
        let one = |src: &str, lint: &str| suppressed(src, &[lint]).len();
        assert_eq!(
            one(
                "#[expect(clippy::too_many_lines, reason = \"long\")]\nfn f() {}\n",
                "too_many_lines"
            ),
            1
        );
        assert_eq!(
            one(
                "#[allow(clippy::too_many_lines)]\nfn f() {}\n",
                "too_many_lines"
            ),
            1
        );
        assert_eq!(
            one(
                "#![allow(clippy::needless_return, clippy::too_many_lines)]\n",
                "too_many_lines"
            ),
            1
        );
        assert_eq!(
            one(
                "#[cfg_attr(test, expect(\n    clippy::cognitive_complexity,\n))]\nfn f() {}\n",
                "cognitive_complexity"
            ),
            1
        );
        assert_eq!(
            one(
                "#[expect(clippy::too_many_arguments, reason = \"a\")]\nfn f() {}\n#[expect(clippy::too_many_arguments, reason = \"b\")]\nfn g() {}\n",
                "too_many_arguments"
            ),
            2
        );
        assert_eq!(
            one(
                "#[expect(clippy::needless_return)]\nfn f() {}\n",
                "too_many_lines"
            ),
            0
        );
    }

    #[test]
    fn a_suppression_in_a_comment_or_string_is_ignored() {
        let lints = &["too_many_lines", "too_many_arguments"];
        assert!(
            suppressed(
                "// #[expect(clippy::too_many_lines)]\n/* allow(too_many_lines) */\nfn f() {}\n",
                lints
            )
            .is_empty()
        );
        assert!(
            suppressed(
                "const S: &str = \"#[allow(clippy::too_many_lines)]\";\n",
                lints
            )
            .is_empty()
        );
        assert!(
            suppressed(
                "#[expect(clippy::needless_return, reason = \"not too_many_lines\")]\nfn f() {}\n",
                lints
            )
            .is_empty()
        );
        assert!(suppressed("fn allowed() { let expected = 1; }\n", lints).is_empty());
        // Only the whole lint name counts.
        assert!(suppressed("#[allow(clippy::too_many_lines_x)]\n", lints).is_empty());
    }

    #[test]
    fn struct_fields_are_counted_in_code_only() {
        let src = concat!(
            "/// doc, with a comma\n",
            "pub struct A {\n",
            "    /// a field, documented\n",
            "    pub a: HashMap<String, Vec<u8>>,\n",
            "    #[serde(default, skip)]\n",
            "    b: Box<dyn Fn(u32, u32) -> u32>,\n",
            "    c: (u8, u8),\n",
            "    d: [u8; 4], // trailing, comment\n",
            "}\n",
            "struct Tuple(u8, u8);\n",
            "struct Unit;\n",
            "struct Generic<T: Clone> where T: Default { x: T }\n",
            "const S: &str = \"struct Fake { a, b, c }\";\n",
        );
        assert_eq!(
            struct_field_counts(src),
            vec![("A".to_string(), 4), ("Generic".to_string(), 1)]
        );
    }
}

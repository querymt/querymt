//! Source budget (OpenSpec change `restructure-gpui-large-modules`, design D12).
//!
//! Clippy has no file-length lint, so this test walks `src/` and fails when:
//!
//! * a production file is over [`BUDGET`] lines and is not in [`EXCEPTIONS`];
//! * a file in [`EXCEPTIONS`] is over its ceiling, or more than [`HEADROOM`]
//!   lines below it (ceilings only go down: lower the ceiling, and remove the
//!   entry once the file is under the budget);
//! * `impl AgentsStore` appears outside `src/store.rs` and `src/store/`;
//! * `too_many_lines` appears inside an `allow(..)` or `expect(..)` attribute
//!   (OpenSpec change `finish-gpui-restructure`, design D7): split the
//!   function instead of suppressing the lint.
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
    ("src/quick/panel.rs", 4_214),
    ("src/ui/automations.rs", 2_684),
    ("src/ui/kit.rs", 2_598),
    ("src/ui/session_view/tool_cards.rs", 3_151),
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

/// `true` when the source has `too_many_lines` inside an `allow(..)` or
/// `expect(..)`, whether on its own attribute or inside a `cfg_attr`. Strings
/// and comments are blanked first, so a `reason = ".."` or a doc mention does
/// not count.
fn suppresses_too_many_lines(src: &str) -> bool {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let blanked: Vec<char> = blank_literals(src).chars().collect();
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
                    let inner: String = blanked[open..close].iter().collect();
                    if inner.contains("too_many_lines") {
                        return true;
                    }
                }
            }
            i += 1;
        }
    }
    false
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
        if suppresses_too_many_lines(&text) {
            failures.push(format!(
                "src/{rel}: `too_many_lines` in an allow or expect attribute; split the function instead of suppressing the lint"
            ));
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
    assert!(
        failures.is_empty(),
        "source budget:\n{}",
        failures.join("\n")
    );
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
    fn impl_agents_store_is_found_in_code_only() {
        assert!(impls_agents_store("impl AgentsStore {\n}\n"));
        assert!(!impls_agents_store(
            "// impl AgentsStore\nconst S: &str = \"impl AgentsStore\";\n"
        ));
        assert!(!impls_agents_store("impl AgentsStoreExt for X {}\n"));
    }

    #[test]
    fn a_too_many_lines_expect_is_found() {
        assert!(suppresses_too_many_lines(
            "#[expect(clippy::too_many_lines, reason = \"long\")]\nfn f() {}\n"
        ));
        assert!(suppresses_too_many_lines(
            "#[allow(clippy::too_many_lines)]\nfn f() {}\n"
        ));
        assert!(suppresses_too_many_lines(
            "#![allow(clippy::needless_return, clippy::too_many_lines)]\n"
        ));
        assert!(suppresses_too_many_lines(
            "#[cfg_attr(test, expect(\n    clippy::too_many_lines,\n))]\nfn f() {}\n"
        ));
        assert!(!suppresses_too_many_lines(
            "#[expect(clippy::needless_return)]\nfn f() {}\n"
        ));
    }

    #[test]
    fn too_many_lines_in_a_comment_or_string_is_ignored() {
        assert!(!suppresses_too_many_lines(
            "// #[expect(clippy::too_many_lines)]\n/* allow(too_many_lines) */\nfn f() {}\n"
        ));
        assert!(!suppresses_too_many_lines(
            "const S: &str = \"#[allow(clippy::too_many_lines)]\";\n"
        ));
        assert!(!suppresses_too_many_lines(
            "#[expect(clippy::needless_return, reason = \"not too_many_lines\")]\nfn f() {}\n"
        ));
        assert!(!suppresses_too_many_lines(
            "fn allowed() { let expected = 1; }\n"
        ));
    }
}

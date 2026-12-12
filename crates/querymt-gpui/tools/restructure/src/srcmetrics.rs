//! Production vs test line counts per source file, from the rust-analyzer
//! syntax tree (so strings and comments cannot confuse brace matching).

use std::path::Path;

use anyhow::Result;
use ra_ap_syntax::ast::{self, HasAttrs};
use ra_ap_syntax::{AstNode, Edition, SourceFile};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLines {
    pub path: String,
    pub production: usize,
    pub test: usize,
}

/// Files that hold only test code (design D12).
pub fn is_test_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == "tests.rs"
        || name == "test_support.rs"
        || name.ends_with("_tests.rs")
        || rel.split('/').any(|seg| seg == "tests")
}

fn line_count(text: &str) -> usize {
    text.lines().count()
}

fn is_cfg_test(attr: &ast::Attr) -> bool {
    let text: String = attr.syntax().text().to_string().split_whitespace().collect();
    text == "#[cfg(test)]"
}

/// Lines of `source` inside inline `#[cfg(test)] mod name { .. }` bodies.
/// `mod name;` declarations are one line and do not count.
pub fn inline_test_lines(source: &str) -> usize {
    let file = SourceFile::parse(source, Edition::CURRENT).tree();
    let mut total = 0;
    let mut skip_until = 0usize;
    for module in file.syntax().descendants().filter_map(ast::Module::cast) {
        let range = module.syntax().text_range();
        let start = usize::from(range.start());
        if start < skip_until {
            continue; // nested inside a test module already counted
        }
        if module.item_list().is_none() || !module.attrs().any(|a| is_cfg_test(&a)) {
            continue;
        }
        let end = usize::from(range.end());
        skip_until = end;
        total += line_count(&source[start..end]);
    }
    total
}

pub fn count(rel: &str, source: &str) -> FileLines {
    let total = line_count(source);
    if is_test_file(rel) {
        return FileLines { path: rel.to_string(), production: 0, test: total };
    }
    let test = inline_test_lines(source).min(total);
    FileLines { path: rel.to_string(), production: total - test, test }
}

/// Count every `.rs` file under `src_dir`; paths are relative to `src_dir`.
pub fn count_tree(src_dir: &Path) -> Result<Vec<FileLines>> {
    let mut out = Vec::new();
    walk(src_dir, src_dir, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<FileLines>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(base, &path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            let source = std::fs::read_to_string(&path)?;
            out.push(count(&rel, &source));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_test_module_body_is_test_code() {
        let src = "fn a() {}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { let _ = \"}\"; }\n}\nfn b() {}\n";
        let c = count("x.rs", src);
        assert_eq!(c.test, 5);
        assert_eq!(c.production, 2);
    }

    #[test]
    fn mod_declaration_is_not_a_test_region() {
        let src = "#[cfg(test)]\nmod open_tests;\nfn a() {}\n";
        assert_eq!(count("x.rs", src).test, 0);
    }

    #[test]
    fn test_files_are_all_test() {
        assert_eq!(count("store/tests.rs", "fn a() {}\n").production, 0);
        assert!(is_test_file("ui/session_view/test_support.rs"));
        assert!(!is_test_file("ui/session_view.rs"));
    }
}

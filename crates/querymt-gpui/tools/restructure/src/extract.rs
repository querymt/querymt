//! `extract-tests`: turn the inline `#[cfg(test)] mod tests { .. }` of a source
//! file into a child file (`src/store/requests.rs` -> `src/store/requests/tests.rs`),
//! so the tests are the children of the code they test (task 5.6).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use ra_ap_syntax::ast::{self, HasModuleItem, HasName};
use ra_ap_syntax::{AstNode, Edition, SourceFile, SyntaxKind};

/// The new file and the rewritten text of `source` (the module replaced by a
/// declaration), for the inline module `name` of the file at `path`.
pub fn extract(path: &Path, source: &str, name: &str) -> Result<(PathBuf, String, String)> {
    let tree = SourceFile::parse(source, Edition::CURRENT).tree();
    let module = tree
        .syntax()
        .children()
        .filter_map(ast::Module::cast)
        .find(|m| m.name().is_some_and(|n| n.text() == name) && m.item_list().is_some())
        .with_context(|| format!("{}: no inline `mod {name}`", path.display()))?;
    let list = module.item_list().context("module body")?;
    let (open, close) = (
        usize::from(list.l_curly_token().context("`{`")?.text_range().end()),
        usize::from(list.r_curly_token().context("`}`")?.text_range().start()),
    );
    // The attributes of the module (`#[cfg(test)]`) stay on the declaration.
    let attrs: Vec<String> = module
        .syntax()
        .children()
        .filter(|c| c.kind() == SyntaxKind::ATTR)
        .map(|c| c.text().to_string())
        .collect();
    let range = module.syntax().text_range();
    let (start, end) = (usize::from(range.start()), usize::from(range.end()));

    let body: Vec<&str> = source[open..close].trim_matches('\n').lines().collect();
    let dedented: Vec<String> = body
        .iter()
        .map(|l| l.strip_prefix("    ").unwrap_or(l.trim_start_matches(' ')).to_string())
        .collect();
    let child_text = format!("{}\n", dedented.join("\n").trim_matches('\n'));

    let stem = path.file_stem().and_then(|s| s.to_str()).context("file name")?;
    if stem == "mod" {
        bail!("{}: a mod.rs would need a different layout", path.display());
    }
    let child = path.with_file_name(stem).join(format!("{name}.rs"));

    let mut declaration = attrs.join("\n");
    if !declaration.is_empty() {
        declaration.push('\n');
    }
    declaration.push_str(&format!("mod {name};"));
    let mut rewritten = source.to_string();
    rewritten.replace_range(start..end, &declaration);
    Ok((child, child_text, rewritten))
}

/// The items of the inline module `name`: (item name, start, end) byte ranges, the
/// start including the attributes and doc comments above the item.
pub fn list_items(source: &str, name: &str) -> Result<Vec<(String, usize, usize)>> {
    let tree = SourceFile::parse(source, Edition::CURRENT).tree();
    let module = tree
        .syntax()
        .children()
        .filter_map(ast::Module::cast)
        .find(|m| m.name().is_some_and(|n| n.text() == name) && m.item_list().is_some())
        .with_context(|| format!("no inline `mod {name}`"))?;
    let list = module.item_list().context("module body")?;
    let mut out = Vec::new();
    for item in list.items() {
        let label = match &item {
            ast::Item::Fn(f) => f.name().map(|n| n.text().to_string()),
            ast::Item::Const(c) => c.name().map(|n| n.text().to_string()),
            ast::Item::Static(c) => c.name().map(|n| n.text().to_string()),
            ast::Item::Struct(c) => c.name().map(|n| n.text().to_string()),
            ast::Item::Enum(c) => c.name().map(|n| n.text().to_string()),
            ast::Item::Use(_) => Some("use".to_string()),
            _ => None,
        }
        .unwrap_or_else(|| "?".to_string());
        let range = item.syntax().text_range();
        out.push((label, usize::from(range.start()), usize::from(range.end())));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inline_tests_module_becomes_a_child_file() {
        let source = "fn f() {}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn t() {\n        assert_eq!(\"}\", \"}\");\n    }\n}\n";
        let (child, text, rewritten) = extract(Path::new("src/a/b.rs"), source, "tests").unwrap();
        assert_eq!(child, Path::new("src/a/b/tests.rs"));
        assert_eq!(text, "use super::*;\n\n#[test]\nfn t() {\n    assert_eq!(\"}\", \"}\");\n}\n");
        assert_eq!(rewritten, "fn f() {}\n\n#[cfg(test)]\nmod tests;\n");
    }

    #[test]
    fn a_module_without_a_body_or_a_name_is_refused() {
        assert!(extract(Path::new("src/a.rs"), "#[cfg(test)]\nmod tests;\n", "tests").is_err());
        assert!(extract(Path::new("src/a.rs"), "mod other {}\n", "tests").is_err());
    }
}

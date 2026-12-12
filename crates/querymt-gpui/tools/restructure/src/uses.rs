//! Source ranges that `check` leaves out: `use` items and visibility
//! qualifiers, per source file.
//!
//! rust-analyzer's SCIP output has no import role, so `check` leaves out
//! occurrences inside `use` items (design D3). A visibility bump such as
//! `pub(super)` is a reference to the parent module, and the compiler asks for
//! it after a move (design D6), so occurrences inside visibility qualifiers
//! are left out too. The ranges come from the syntax tree of the sources that
//! were indexed, so they are saved next to the index (`<index>.uses.json`) at
//! index time: after a move the old sources are gone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use ra_ap_syntax::ast;
use ra_ap_syntax::{AstNode, Edition, SourceFile};

/// What to leave out of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skips {
    /// Zero-based inclusive line ranges of `use` items.
    pub lines: Vec<(u32, u32)>,
    /// `(line, start column, end column)` of visibility qualifiers.
    pub spans: Vec<(u32, u32, u32)>,
}

/// File path (relative to the crate dir, e.g. `src/store.rs`) to its skips.
pub type UseLines = BTreeMap<String, Skips>;

pub fn skips(source: &str) -> Skips {
    let mut lines = use_lines(source);
    lines.extend(impl_header_lines(source));
    Skips { lines, spans: visibility_spans(source) }
}

/// Zero-based inclusive line ranges of `impl .. {` headers. Splitting an
/// `impl` block into two adds a header that names the type again, which is
/// not behaviour.
pub fn impl_header_lines(source: &str) -> Vec<(u32, u32)> {
    let file = SourceFile::parse(source, Edition::CURRENT).tree();
    let mut out = Vec::new();
    for item in file.syntax().descendants().filter_map(ast::Impl::cast) {
        let Some(list) = item.assoc_item_list() else { continue };
        let start = usize::from(item.syntax().text_range().start());
        let open = usize::from(list.syntax().text_range().start());
        let first = source[..start].matches('\n').count();
        let last = first + source[start..open].matches('\n').count();
        out.push((first as u32, last as u32));
    }
    out
}

pub fn visibility_spans(source: &str) -> Vec<(u32, u32, u32)> {
    let file = SourceFile::parse(source, Edition::CURRENT).tree();
    let mut out = Vec::new();
    for vis in file.syntax().descendants().filter_map(ast::Visibility::cast) {
        let range = vis.syntax().text_range();
        let (start, end) = (usize::from(range.start()), usize::from(range.end()));
        let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
        let line = source[..start].matches('\n').count();
        if !source[start..end].contains('\n') {
            out.push((line as u32, (start - line_start) as u32, (end - line_start) as u32));
        }
    }
    out
}

pub fn use_lines(source: &str) -> Vec<(u32, u32)> {
    let file = SourceFile::parse(source, Edition::CURRENT).tree();
    let mut out = Vec::new();
    for item in file.syntax().descendants().filter_map(ast::Use::cast) {
        let range = item.syntax().text_range();
        let start = usize::from(range.start());
        let end = usize::from(range.end());
        // Skip attributes and docs: the item proper starts at the `use` keyword
        // (or `pub`), which is where occurrences can be.
        let first_line = source[..start].matches('\n').count();
        let last_line = first_line + source[start..end].matches('\n').count();
        out.push((first_line as u32, last_line as u32));
    }
    out
}

pub fn collect(crate_dir: &Path) -> Result<UseLines> {
    let mut out = UseLines::new();
    walk(crate_dir, &crate_dir.join("src"), &mut out)?;
    Ok(out)
}

fn walk(base: &Path, dir: &Path, out: &mut UseLines) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(base, &path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            let source = std::fs::read_to_string(&path)?;
            out.insert(rel, skips(&source));
        }
    }
    Ok(())
}

pub fn sidecar_path(index: &Path) -> PathBuf {
    let mut name = index.as_os_str().to_owned();
    name.push(".uses.json");
    PathBuf::from(name)
}

pub fn write_sidecar(crate_dir: &Path, index: &Path) -> Result<PathBuf> {
    let path = sidecar_path(index);
    std::fs::write(&path, serde_json::to_vec(&collect(crate_dir)?)?)?;
    Ok(path)
}

pub fn read_sidecar(index: &Path) -> Result<UseLines> {
    let path = sidecar_path(index);
    let bytes = std::fs::read(&path).with_context(|| {
        format!("reading {} (run `gpui-restructure uses` right after indexing)", path.display())
    })?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// `true` when the occurrence at `line`, `col` is inside a skipped range.
pub fn inside(skips: &Skips, line: i32, col: i32) -> bool {
    let (Ok(l), Ok(c)) = (u32::try_from(line), u32::try_from(col)) else { return false };
    skips.lines.iter().any(|(s, e)| *s <= l && l <= *e)
        || skips.spans.iter().any(|(sl, sc, ec)| *sl == l && *sc <= c && c < *ec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_single_and_multi_line_use_items() {
        let src = "use a::b;\nfn f() {}\npub(crate) use c::{\n    d,\n    e,\n};\n";
        assert_eq!(use_lines(src), vec![(0, 0), (2, 5)]);
        let skips = Skips { lines: vec![(2, 5)], spans: vec![] };
        let impls = "struct S;\nimpl S {\n    fn a() {}\n}\nimpl\n    Foo for S\n{\n}\n";
        assert_eq!(impl_header_lines(impls), vec![(1, 1), (4, 6)]);
        assert!(inside(&skips, 4, 0));
        assert!(!inside(&skips, 6, 0));
    }

    #[test]
    fn finds_visibility_qualifiers() {
        let src = "pub(super) fn a() {}\nstruct S {\n    pub(crate) n: u32,\n}\n";
        assert_eq!(visibility_spans(src), vec![(0, 0, 10), (2, 4, 14)]);
        let skips = skips(src);
        assert!(inside(&skips, 0, 4));
        assert!(!inside(&skips, 0, 12));
    }
}

//! `move --plan`, the text half (design D3): cut the planned items out of
//! their source file by `ra_ap_syntax` node range and write them into the
//! planned modules.
//!
//! Items are found through the SCIP index (descriptor -> definition
//! occurrence -> the smallest item node at the name), so the node range
//! includes doc comments, attributes and `#[cfg]`. Methods of one `impl`
//! header go into one `impl` block; tests that sit in an inline
//! `#[cfg(test)] mod tests` keep a `mod tests` wrapper in the new module.
//!
//! This step only edits text. Private-access errors are fixed afterwards by
//! `fixup` (rust-analyzer's `fix_visibility` assist over LSP).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use ra_ap_syntax::ast;
use ra_ap_syntax::{AstNode, Edition, SourceFile, SyntaxKind, SyntaxNode, TextSize};
use scip::types::Index;

use crate::plan::{Module, Plan, is_self_extraction};
use crate::scipdata::{descriptor, is_definition, span};

/// How a planned item sits in its source file.
enum Place {
    /// A top-level item.
    Free,
    /// A method or associated item of an `impl`.
    Method(SyntaxNode),
    /// An item of an inline module (the `tests` of a store).
    InModule(SyntaxNode),
}

struct Resolved {
    module: usize,
    desc: String,
    node: SyntaxNode,
    place: Place,
}

/// A piece of the new module, in source order.
enum Block {
    Text(String),
    Impl { header: String, items: Vec<String> },
    InModule { header: String, uses: Vec<String>, items: Vec<String> },
}

impl Block {
    fn render(&self) -> String {
        match self {
            Block::Text(t) => t.clone(),
            Block::Impl { header, items } => {
                let body: Vec<String> = items.iter().map(|i| format!("    {i}")).collect();
                format!("{header} {{\n{}\n}}", body.join("\n\n"))
            }
            Block::InModule { header, uses, items } => {
                let mut body = vec!["    use super::*;".to_string()];
                body.extend(uses.iter().map(|u| format!("    {u}")));
                let mut text = format!("{header} {{\n{}\n", body.join("\n"));
                for item in items {
                    text.push_str(&format!("\n    {item}\n"));
                }
                text.push('}');
                text
            }
        }
    }
}

/// A text change at `start..end` (byte offsets) of the source file.
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

fn offset(line_starts: &[usize], line: i32, col: i32) -> Option<usize> {
    let base = *line_starts.get(usize::try_from(line).ok()?)?;
    Some(base + usize::try_from(col).ok()?)
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut out = vec![0];
    out.extend(source.match_indices('\n').map(|(i, _)| i + 1));
    out
}

/// The definition of `desc` in any index: document path and name offset
/// inside `sources`.
fn find_definition(indexes: &[&Index], desc: &str) -> Option<(String, i32, i32)> {
    for index in indexes {
        for doc in &index.documents {
            for occ in &doc.occurrences {
                if is_definition(occ) && descriptor(&occ.symbol) == Some(desc) {
                    if let Some(s) = span(occ) {
                        return Some((doc.relative_path.clone(), s.start.0, s.start.1));
                    }
                }
            }
        }
    }
    None
}

fn name_text(node: &SyntaxNode) -> Option<String> {
    node.children().find_map(ast::Name::cast).map(|n| n.text().to_string())
}

fn module_path_of_file(rel: &str) -> Result<String> {
    let stem = rel
        .strip_prefix("src/")
        .and_then(|r| r.strip_suffix(".rs"))
        .with_context(|| format!("{rel} is not a file under src/"))?;
    Ok(match stem {
        "main" | "lib" => String::new(),
        s => s.strip_suffix("/mod").unwrap_or(s).to_string(),
    })
}

fn is_self_module(plan_module: &Module, desc: &str) -> bool {
    is_self_extraction(plan_module, desc)
}

/// The start of the first token of `node` that is not an attribute, comment
/// or whitespace: where the visibility goes.
fn keyword_start(node: &SyntaxNode) -> usize {
    for el in node.children_with_tokens() {
        match el.kind() {
            SyntaxKind::ATTR | SyntaxKind::COMMENT | SyntaxKind::DOC_COMMENT | SyntaxKind::WHITESPACE => continue,
            _ => return usize::from(el.text_range().start()),
        }
    }
    usize::from(node.text_range().start())
}

fn visibility_of(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.children().find(|c| c.kind() == SyntaxKind::VISIBILITY)
}

/// The visibility a moved top-level item needs so that its old users still
/// see it (design D6). `depth` is how many modules deeper it now lives.
fn bumped_visibility(original: &str, depth: usize) -> Option<String> {
    let supers = |n: usize| vec!["super"; n].join("::");
    let level = match original.split_whitespace().collect::<String>().as_str() {
        "" | "pub(self)" => depth,
        "pub(super)" => depth + 1,
        _ => return None, // pub, pub(crate), pub(in ..): already wide enough
    };
    Some(if level == 1 { "pub(super)".to_string() } else { format!("pub(in {})", supers(level)) })
}

fn re_exportable(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::FN
            | SyntaxKind::STRUCT
            | SyntaxKind::ENUM
            | SyntaxKind::UNION
            | SyntaxKind::TRAIT
            | SyntaxKind::TYPE_ALIAS
            | SyntaxKind::CONST
            | SyntaxKind::STATIC
    )
}

/// Apply the plan to the source file that holds its items. Returns the files
/// written, relative to `crate_dir`.
pub fn apply(crate_dir: &Path, plan: &Plan, indexes: &[&Index]) -> Result<Vec<PathBuf>> {
    // 1. Where is every planned item?
    let mut located: Vec<(usize, String, i32, i32)> = Vec::new();
    let mut file: Option<String> = None;
    for (mi, module) in plan.module.iter().enumerate() {
        for desc in &module.items {
            let (path, line, col) = find_definition(indexes, desc)
                .ok_or_else(|| anyhow!("planned item {desc} has no definition in the index"))?;
            match &file {
                None => file = Some(path),
                Some(f) if *f != path => {
                    bail!("plan items must come from one file: {desc} is in {path}, others in {f}")
                }
                _ => {}
            }
            located.push((mi, desc.clone(), line, col));
        }
    }
    let file = file.ok_or_else(|| anyhow!("the plan has no items"))?;
    let abs = crate_dir.join(&file);
    let source = std::fs::read_to_string(&abs).with_context(|| abs.display().to_string())?;
    let parent_module = module_path_of_file(&file)?;
    let starts = line_starts(&source);
    let tree = SourceFile::parse(&source, Edition::CURRENT).tree();

    // 2. Resolve to item nodes.
    let mut items: Vec<Resolved> = Vec::new();
    for (mi, desc, line, col) in located {
        let at = offset(&starts, line, col).context("definition outside the file")?;
        let token = tree
            .syntax()
            .token_at_offset(TextSize::try_from(at)?)
            .right_biased()
            .ok_or_else(|| anyhow!("no token for {desc}"))?;
        let node = token
            .parent_ancestors()
            .find(|n| ast::Item::can_cast(n.kind()))
            .ok_or_else(|| anyhow!("no item at the definition of {desc}"))?;
        let want = desc
            .rsplit(['/', '#', ']'])
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .trim_end_matches(['.', '(', ')', '!'])
            .to_string();
        if name_text(&node).is_some_and(|n| n != want) {
            bail!("{desc}: the source defines `{}` at that position; the index is stale", name_text(&node).unwrap_or_default());
        }
        let parent = node.parent().context("item without a parent")?;
        let place = match parent.kind() {
            SyntaxKind::SOURCE_FILE => Place::Free,
            SyntaxKind::ASSOC_ITEM_LIST => {
                Place::Method(parent.parent().context("assoc list without impl")?)
            }
            SyntaxKind::ITEM_LIST => {
                let module = parent.parent().context("item list without module")?;
                if module.parent().map(|p| p.kind()) != Some(SyntaxKind::SOURCE_FILE) {
                    bail!("{desc}: items of nested inline modules are not supported");
                }
                Place::InModule(module)
            }
            other => bail!("{desc}: unsupported position ({other:?})"),
        };
        items.push(Resolved { module: mi, desc, node, place });
    }
    items.sort_by_key(|r| usize::from(r.node.text_range().start()));

    // Which impls lose all their items? They are removed whole.
    let mut impl_planned: BTreeMap<usize, usize> = BTreeMap::new();
    for r in &items {
        if let Place::Method(i) = &r.place {
            *impl_planned.entry(usize::from(i.text_range().start())).or_default() += 1;
        }
    }

    let text_of = |n: &SyntaxNode| source[n.text_range()].to_string();
    let mut edits: Vec<Edit> = Vec::new();
    let mut removed_impls: Vec<usize> = Vec::new();
    // module index -> blocks, and (module index, impl header) -> block position
    let mut blocks: Vec<Vec<Block>> = plan.module.iter().map(|_| Vec::new()).collect();
    let mut impl_slot: BTreeMap<(usize, String), usize> = BTreeMap::new();
    let mut mod_slot: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    // (module, visibility, `#[cfg(..)]` lines) -> names: a gated item is re-exported under its gate
    let mut exports: BTreeMap<(usize, String, String), Vec<String>> = BTreeMap::new();
    let mut self_decls: Vec<(usize, String)> = Vec::new();
    let mut self_bodies: BTreeMap<usize, String> = BTreeMap::new();

    for r in &items {
        let module = &plan.module[r.module];
        let rel = module
            .path
            .strip_prefix(&format!("{parent_module}/"))
            .or_else(|| parent_module.is_empty().then_some(module.path.as_str()))
            .ok_or_else(|| anyhow!("module {} is not below {parent_module}", module.path))?;
        let depth = rel.split('/').count();
        if depth > 2 {
            bail!("module {}: nesting deeper than two levels is not supported", module.path);
        }
        match &r.place {
            Place::Free if is_self_module(module, &r.desc) => {
                let list = r.node.children().find(|c| c.kind() == SyntaxKind::ITEM_LIST).context("module without a body")?;
                let list = ast::ItemList::cast(list).context("item list")?;
                let open = list.l_curly_token().context("no `{`")?.text_range().end();
                let close = list.r_curly_token().context("no `}`")?.text_range().start();
                self_bodies.insert(r.module, source[usize::from(open)..usize::from(close)].to_string());
                let attrs: Vec<String> = r.node.children().filter(|c| c.kind() == SyntaxKind::ATTR).map(|c| text_of(&c)).collect();
                let name = name_text(&r.node).context("module name")?;
                self_decls.push((r.module, format!("{}\nmod {name};", attrs.join("\n"))));
                edits.push(removal(&source, &r.node));
            }
            Place::Free => {
                let mut text = text_of(&r.node);
                let kind = r.node.kind();
                if re_exportable(kind) {
                    let base = usize::from(r.node.text_range().start());
                    let vis_text = visibility_of(&r.node).map(|v| text_of(&v)).unwrap_or_default();
                    if let Some(new_vis) = bumped_visibility(&vis_text, depth) {
                        match visibility_of(&r.node) {
                            Some(v) => {
                                let range = v.text_range();
                                text.replace_range(
                                    usize::from(range.start()) - base..usize::from(range.end()) - base,
                                    &new_vis,
                                );
                            }
                            None => {
                                let at = keyword_start(&r.node) - base;
                                text.insert_str(at, &format!("{new_vis} "));
                            }
                        }
                    }
                    let name = name_text(&r.node).context("item without a name")?;
                    let gates: Vec<String> = r
                        .node
                        .children()
                        .filter(|c| c.kind() == SyntaxKind::ATTR)
                        .map(|c| text_of(&c))
                        .filter(|a| a.split_whitespace().collect::<String>().starts_with("#[cfg("))
                        .collect();
                    exports.entry((r.module, vis_text.split_whitespace().collect(), gates.join("\n"))).or_default().push(name);
                }
                blocks[r.module].push(Block::Text(text));
                edits.push(removal(&source, &r.node));
            }
            Place::Method(imp) => {
                let imp_ast = ast::Impl::cast(imp.clone()).context("impl")?;
                let list = imp_ast.assoc_item_list().context("impl without a body")?;
                let header = source[usize::from(imp.text_range().start())..usize::from(list.syntax().text_range().start())]
                    .trim_end()
                    .to_string();
                let slot = *impl_slot.entry((r.module, header.clone())).or_insert_with(|| {
                    blocks[r.module].push(Block::Impl { header: header.clone(), items: Vec::new() });
                    blocks[r.module].len() - 1
                });
                if let Block::Impl { items, .. } = &mut blocks[r.module][slot] {
                    items.push(text_of(&r.node));
                }
                let impl_start = usize::from(imp.text_range().start());
                if list.assoc_items().count() == impl_planned[&impl_start] {
                    if !removed_impls.contains(&impl_start) {
                        removed_impls.push(impl_start);
                        edits.push(removal(&source, imp));
                    }
                } else {
                    edits.push(removal(&source, &r.node));
                }
            }
            Place::InModule(m) => {
                let key = (r.module, usize::from(m.text_range().start()));
                let slot = *mod_slot.entry(key).or_insert_with(|| {
                    let list = m.children().find(|c| c.kind() == SyntaxKind::ITEM_LIST);
                    let header_end = list.as_ref().map_or(m.text_range().end(), |l| l.text_range().start());
                    let header = source[usize::from(m.text_range().start())..usize::from(header_end)].trim_end().to_string();
                    let uses = list
                        .iter()
                        .flat_map(|l| l.children())
                        .filter(|c| c.kind() == SyntaxKind::USE)
                        .map(|c| text_of(&c))
                        // the wrapper already has its own `use super::*;`
                        .filter(|u| u.split_whitespace().collect::<String>() != "usesuper::*;")
                        .collect();
                    blocks[r.module].push(Block::InModule { header, uses, items: Vec::new() });
                    blocks[r.module].len() - 1
                });
                if let Block::InModule { items, .. } = &mut blocks[r.module][slot] {
                    items.push(text_of(&r.node));
                }
                edits.push(removal(&source, &r.node));
            }
        }
    }

    // 3. Parent file: module declarations and re-exports.
    let mut decls: Vec<String> = Vec::new();
    let existing_mods: Vec<String> = tree
        .syntax()
        .children()
        .filter(|c| c.kind() == SyntaxKind::MODULE)
        .filter_map(|c| name_text(&c))
        .collect();
    let mut first_level: Vec<String> = Vec::new();
    // module path -> (first segment, second segment)
    let mut nested: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for module in &plan.module {
        let rel = module.path.strip_prefix(&format!("{parent_module}/")).unwrap_or(&module.path);
        let mut parts = rel.split('/');
        let first = parts.next().unwrap_or_default().to_string();
        if let Some(second) = parts.next() {
            nested.entry(first.clone()).or_default().push(second.to_string());
        }
        if !first_level.contains(&first) && !existing_mods.contains(&first) {
            first_level.push(first);
        }
    }
    let self_names: Vec<String> = plan
        .module
        .iter()
        .enumerate()
        .filter(|(i, _)| self_bodies.contains_key(i))
        .map(|(_, m)| m.path.rsplit('/').next().unwrap_or_default().to_string())
        .collect();
    for name in &first_level {
        if !self_names.contains(name) {
            decls.push(format!("mod {name};"));
        }
    }
    for (_, decl) in &self_decls {
        decls.push(decl.trim_start().to_string());
    }
    let mut reexports: Vec<String> = Vec::new();
    for ((mi, vis, gates), names) in &exports {
        let module = &plan.module[*mi];
        let rel = module.path.strip_prefix(&format!("{parent_module}/")).unwrap_or(&module.path);
        let path = rel.replace('/', "::");
        let vis = if vis.is_empty() { String::new() } else { format!("{vis} ") };
        let list = if names.len() == 1 { names[0].clone() } else { format!("{{{}}}", names.join(", ")) };
        let gates = if gates.is_empty() { String::new() } else { format!("{gates}\n") };
        reexports.push(format!("{gates}{vis}use {path}::{list};"));
    }
    let insert_at = parent_insertion_point(&source, &tree);
    if !decls.is_empty() || !reexports.is_empty() {
        let mut text = String::new();
        for d in decls.iter().chain(reexports.iter()) {
            text.push_str(d);
            text.push('\n');
        }
        edits.push(Edit { start: insert_at, end: insert_at, text });
    }

    // 4. Write everything.
    let mut new_source = source.clone();
    edits.sort_by_key(|e| std::cmp::Reverse((e.start, e.end)));
    for e in &edits {
        new_source.replace_range(e.start..e.end, &e.text);
    }
    let mut written = vec![PathBuf::from(&file)];
    std::fs::write(&abs, new_source)?;

    let src_root = crate_dir.join("src");
    for (mi, module) in plan.module.iter().enumerate() {
        let target = src_root.join(format!("{}.rs", module.path));
        std::fs::create_dir_all(target.parent().context("module path has no parent")?)?;
        let body = match self_bodies.get(&mi) {
            Some(body) => format!("{}\n", body.trim_matches('\n')),
            None => {
                let rendered: Vec<String> = blocks[mi].iter().map(Block::render).collect();
                rendered.join("\n\n") + "\n"
            }
        };
        // One `super::` per level below the split file, so that a module
        // `store/types/agent` sees `store` and not just `store::types`.
        let depth = module
            .path
            .strip_prefix(&format!("{parent_module}/"))
            .unwrap_or(&module.path)
            .split('/')
            .count();
        let glob = format!("use {}*;", "super::".repeat(depth));
        let content = if target.exists() {
            let old = std::fs::read_to_string(&target)?;
            let mut out = old.clone();
            // (a top-level line: an inner module's own `use super::*;` is not it)
            if !old.lines().any(|l| l == glob) {
                out = insert_glob_import(&old, &glob);
            }
            // Items of an inline module (`tests`) join the module of the same
            // name that the file already has, instead of declaring it twice.
            let mut rest: Vec<String> = Vec::new();
            for block in &blocks[mi] {
                match block {
                    Block::InModule { header, uses, items } if !self_bodies.contains_key(&mi) => {
                        match merge_in_module(&out, header, uses, items) {
                            Some(merged) => out = merged,
                            None => rest.push(block.render()),
                        }
                    }
                    _ if self_bodies.contains_key(&mi) => {}
                    _ => rest.push(block.render()),
                }
            }
            let body = if self_bodies.contains_key(&mi) { body } else if rest.is_empty() { String::new() } else { rest.join("\n\n") + "\n" };
            if body.is_empty() {
                format!("{}\n", out.trim_end())
            } else {
                format!("{}\n\n{body}", out.trim_end())
            }
        } else if self_bodies.contains_key(&mi) {
            body
        } else {
            format!("{glob}\n\n{body}")
        };
        std::fs::write(&target, content)?;
        written.push(target.strip_prefix(crate_dir)?.to_path_buf());
    }

    // Intermediate modules (`store/types.rs` for `store/types/agent`).
    for (first, seconds) in &nested {
        let inter = src_root.join(&parent_module).join(format!("{first}.rs"));
        let mut text = if inter.exists() { std::fs::read_to_string(&inter)? } else { String::new() };
        let mut seen: Vec<&String> = Vec::new();
        for second in seconds {
            if seen.contains(&second) || text.contains(&format!("mod {second};")) {
                continue;
            }
            seen.push(second);
            text.push_str(&format!("pub(super) mod {second};\n"));
        }
        std::fs::create_dir_all(inter.parent().context("no parent")?)?;
        std::fs::write(&inter, text)?;
        written.push(inter.strip_prefix(crate_dir)?.to_path_buf());
    }
    Ok(written)
}

/// Add `items` (and the `uses` it lacks) to the inline module `header` of
/// `text` declares, when the file has one. `header` is the module's attributes
/// and `mod name`.
fn merge_in_module(text: &str, header: &str, uses: &[String], items: &[String]) -> Option<String> {
    let name = header.rsplit("mod ").next()?.trim();
    let tree = SourceFile::parse(text, Edition::CURRENT).tree();
    let module = tree
        .syntax()
        .children()
        .filter(|c| c.kind() == SyntaxKind::MODULE)
        .find(|m| name_text(m).as_deref() == Some(name))?;
    let list = ast::ItemList::cast(module.children().find(|c| c.kind() == SyntaxKind::ITEM_LIST)?)?;
    let open = usize::from(list.l_curly_token()?.text_range().end());
    let close = usize::from(list.r_curly_token()?.text_range().start());
    let existing = &text[open..close];
    let new_uses: Vec<String> = uses
        .iter()
        .filter(|u| !existing.contains(u.as_str()))
        .map(|u| format!("\n    {u}"))
        .collect();
    let mut out = text.to_string();
    let mut added = String::new();
    for item in items {
        added.push_str(&format!("\n    {item}\n"));
    }
    out.insert_str(close, &added);
    out.insert_str(open, &new_uses.concat());
    Some(out)
}

fn insert_glob_import(old: &str, glob: &str) -> String {
    let mut head = 0;
    for line in old.split_inclusive('\n') {
        if line.starts_with("//!") || line.starts_with("#![") {
            head += line.len();
        } else {
            break;
        }
    }
    format!("{}{glob}\n{}", &old[..head], &old[head..])
}

/// Removal of a node with its indentation and line break.
fn removal(source: &str, node: &SyntaxNode) -> Edit {
    let range = node.text_range();
    let mut start = usize::from(range.start());
    let mut end = usize::from(range.end());
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    if source[line_start..start].trim().is_empty() {
        start = line_start;
    }
    let rest = &source[end..];
    let skip = rest.find('\n').filter(|i| rest[..*i].trim().is_empty()).map_or(0, |i| i + 1);
    end += skip;
    Edit { start, end, text: String::new() }
}

/// After the last top-level `mod x;`, else after the last `use`, else the top.
fn parent_insertion_point(source: &str, tree: &SourceFile) -> usize {
    let mut after_mod = None;
    let mut after_use = None;
    let mut first_item = None;
    for child in tree.syntax().children() {
        let end = usize::from(child.text_range().end());
        let end = end + source[end..].find('\n').map_or(0, |i| i + 1);
        match child.kind() {
            SyntaxKind::MODULE if child.children().all(|c| c.kind() != SyntaxKind::ITEM_LIST) => after_mod = Some(end),
            SyntaxKind::USE => after_use = Some(end),
            _ => {
                if first_item.is_none() {
                    first_item = Some(line_start_of(source, usize::from(child.text_range().start())));
                }
            }
        }
    }
    after_mod.or(after_use).or(first_item).unwrap_or(0)
}

fn line_start_of(source: &str, at: usize) -> usize {
    source[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// Apply `plan`, fix the visibility errors it causes on `targets` (`None` is
/// the host) and tidy up imports and formatting. Returns the files written.
pub fn run_move(
    env: &crate::fixup::Env,
    plan: &Plan,
    indexes: &[&Index],
    targets: &[Option<&str>],
) -> Result<Vec<PathBuf>> {
    let written = apply(&env.crate_dir, plan, indexes)?;
    crate::fixup::fix_visibility(env, targets, 8)?;
    crate::fixup::finish(env)?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixup::Env;
    use crate::index;
    use crate::uses;

    struct Fixture {
        dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str, main_rs: &str) -> Fixture {
            let dir = std::env::temp_dir().join(format!("gpui-restructure-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(
                dir.join("Cargo.toml"),
                "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
            )
            .unwrap();
            std::fs::write(dir.join("src/main.rs"), main_rs).unwrap();
            Fixture { dir }
        }

        fn env(&self) -> Env {
            Env {
                cwd: self.dir.clone(),
                crate_dir: self.dir.clone(),
                cargo_args: vec!["--manifest-path".into(), self.dir.join("Cargo.toml").display().to_string()],
            }
        }

        /// Index the fixture; the index and its `use` sidecar are named `tag`.
        fn index(&self, tag: &str) -> (PathBuf, Index) {
            let out = self.dir.join(format!("{tag}.scip"));
            index::generate(&self.dir, ".", &out, None).unwrap();
            uses::write_sidecar(&self.dir, &out).unwrap();
            let idx = index::load(&out).unwrap();
            (out, idx)
        }

        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.dir.join(rel)).unwrap()
        }

        fn cargo_check_ok(&self) {
            let outcome = crate::fixup::cargo_check(&self.env(), None).unwrap();
            assert!(outcome.private.is_empty() && outcome.other.is_empty(), "{outcome:?}");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn plan(version: &str, modules: &[(&str, &[&str])]) -> Plan {
        Plan {
            rust_analyzer: version.to_string(),
            module: modules
                .iter()
                .map(|(path, items)| Module {
                    path: (*path).to_string(),
                    items: items.iter().map(|s| (*s).to_string()).collect(),
                })
                .collect(),
            ..Plan::default()
        }
    }

    #[test]
    fn moves_an_impl_block_into_a_child_module() {
        let fx = Fixture::new(
            "impl",
            "struct S {\n    n: u32,\n}\n\nimpl S {\n    pub fn a(&self) -> u32 {\n        self.n\n    }\n\n    fn b(&self) -> u32 {\n        self.n + 1\n    }\n\n    fn c(&self) -> u32 {\n        self.n + 2\n    }\n}\n\nfn main() {\n    let s = S { n: 1 };\n    let x = s.b();\n    println!(\"{} {} {}\", s.a(), x, s.c());\n}\n",
        );
        let (before, before_idx) = fx.index("before");
        let version = index::tool_version(&before_idx).unwrap();
        let plan = plan(&version, &[("m", &["impl#[S]a().", "impl#[S]b().", "impl#[S]c()."])]);
        run_move(&fx.env(), &plan, &[&before_idx], &[None]).unwrap();

        let m = fx.read("src/m.rs");
        assert!(m.contains("impl S {"), "{m}");
        assert!(m.contains("pub fn a(&self)"), "{m}");
        // `b` is called from the parent module, so the compiler asked for a bump.
        assert!(m.contains("pub(super) fn b(&self)"), "{m}");
        // `c` is called inside `println!`, where rust-analyzer has no assist:
        // the rustc definition note is the fallback.
        assert!(m.contains("pub(super) fn c(&self)"), "{m}");
        let main = fx.read("src/main.rs");
        assert!(main.contains("mod m;"), "{main}");
        assert!(!main.contains("fn a(") && !main.contains("impl S"), "{main}");
        fx.cargo_check_ok();

        // The move is proven equivalent by the SCIP check.
        let (after, after_idx) = fx.index("after");
        let (bu, au) = (uses::read_sidecar(&before).unwrap(), uses::read_sidecar(&after).unwrap());
        let problems = crate::check::check(
            &crate::check::Side { index: &before_idx, uses: &bu },
            &crate::check::Side { index: &after_idx, uses: &au },
            &plan,
        )
        .unwrap();
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn moved_tests_join_the_tests_module_the_target_already_has() {
        let fx = Fixture::new(
            "merge",
            "mod m;\n\nfn helper() -> u8 {\n    1\n}\n\nfn main() {\n    println!(\"{} {}\", helper(), m::other());\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn moved() {\n        assert_eq!(helper(), 1);\n    }\n}\n",
        );
        std::fs::write(
            fx.dir.join("src/m.rs"),
            "pub fn other() -> u8 {\n    2\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn already_here() {\n        assert_eq!(other(), 2);\n    }\n}\n",
        )
        .unwrap();
        let (_, idx) = fx.index("before");
        let version = index::tool_version(&idx).unwrap();
        let plan = plan(&version, &[("m", &["tests/moved()."])]);
        run_move(&fx.env(), &plan, &[&idx], &[None]).unwrap();

        let m = fx.read("src/m.rs");
        assert_eq!(m.matches("mod tests").count(), 1, "{m}");
        assert!(m.contains("fn already_here") && m.contains("fn moved"), "{m}");
        assert!(!fx.read("src/main.rs").contains("fn moved"));
        fx.cargo_check_ok();
    }

    #[test]
    fn a_nested_module_sees_the_split_file_not_its_parent() {
        let fx = Fixture::new(
            "nested",
            "const BASE: u8 = 1;\n\n#[derive(Debug)]\nstruct Item;\n\nfn double() -> u8 {\n    BASE * 2\n}\n\nfn main() {\n    println!(\"{} {:?}\", double(), Item);\n}\n",
        );
        let (_, idx) = fx.index("before");
        let version = index::tool_version(&idx).unwrap();
        let plan = plan(&version, &[("a/b", &["double()."]), ("a/c", &["Item#"])]);
        run_move(&fx.env(), &plan, &[&idx], &[None]).unwrap();

        // `a/b` is two levels below `main.rs`: one `super::` per level.
        assert!(fx.read("src/a/b.rs").starts_with("use super::super::*;"));
        // `a/c` uses nothing of `main.rs`, so the unused glob is dropped again.
        assert!(!fx.read("src/a/c.rs").contains("use super::"));
        assert!(fx.read("src/a.rs").contains("mod b;"));
        fx.cargo_check_ok();
    }

    #[test]
    fn moves_non_contiguous_items_with_docs_and_cfg() {
        let fx = Fixture::new(
            "docs",
            "/// Doc of first.\n#[cfg(not(target_family = \"wasm\"))]\n#[derive(Debug)]\npub(crate) struct First;\n\nfn keep_one() {}\n\n/// Doc of second.\n#[inline]\nfn second() -> u8 {\n    2\n}\n\nfn keep_two() {}\n\n#[cfg(not(target_family = \"wasm\"))]\nconst THIRD: u8 = 3;\n\nfn main() {\n    keep_one();\n    keep_two();\n    println!(\"{:?} {} {}\", First, second(), THIRD);\n}\n",
        );
        let (_, idx) = fx.index("before");
        let version = index::tool_version(&idx).unwrap();
        let plan = plan(&version, &[("m", &["First#", "second().", "THIRD."])]);
        run_move(&fx.env(), &plan, &[&idx], &[None]).unwrap();

        let m = fx.read("src/m.rs");
        for needle in ["/// Doc of first.", "#[cfg(not(target_family = \"wasm\"))]", "#[derive(Debug)]", "/// Doc of second.", "#[inline]", "const THIRD"] {
            assert!(m.contains(needle), "missing {needle} in\n{m}");
        }
        // Order of the source is kept, and the cfg pair moved with both items.
        assert!(m.find("struct First").unwrap() < m.find("fn second").unwrap());
        assert_eq!(m.matches("#[cfg(not(target_family = \"wasm\"))]").count(), 2, "{m}");
        let main = fx.read("src/main.rs");
        for gone in ["Doc of", "#[inline]", "#[derive", "const THIRD", "struct First"] {
            assert!(!main.contains(gone), "{gone} was left behind in\n{main}");
        }
        // A gated item is re-exported under its gate, so that the other target
        // still compiles: the gate stays, on a `use` line only.
        let lines: Vec<&str> = main.lines().collect();
        for (i, l) in lines.iter().enumerate().filter(|(_, l)| l.contains("cfg(not")) {
            assert!(lines[i + 1].starts_with("use ") || lines[i + 1].starts_with("pub"), "{l}\n{main}");
            assert!(lines[i + 1].contains("use "), "{l}\n{main}");
        }
        assert!(main.contains("cfg(not"), "the gate of the re-export is gone:\n{main}");
        assert!(main.contains("fn keep_one") && main.contains("fn keep_two"), "{main}");
        fx.cargo_check_ok();
    }

    #[test]
    fn moved_type_private_fields_become_pub_super() {
        let fx = Fixture::new(
            "fields",
            "struct Counter {\n    count: u32,\n    label: String,\n}\n\nimpl Counter {\n    fn new() -> Self {\n        Counter { count: 0, label: String::new() }\n    }\n}\n\nfn main() {\n    let c = Counter::new();\n    println!(\"{} {}\", c.count, c.label);\n}\n",
        );
        let (_, idx) = fx.index("before");
        let version = index::tool_version(&idx).unwrap();
        let plan = plan(&version, &[("m", &["Counter#"])]);
        run_move(&fx.env(), &plan, &[&idx], &[None]).unwrap();

        let m = fx.read("src/m.rs");
        assert!(m.contains("pub(super) struct Counter"), "{m}");
        assert!(m.contains("pub(super) count: u32"), "{m}");
        assert!(m.contains("pub(super) label: String"), "{m}");
        fx.cargo_check_ok();
    }
}

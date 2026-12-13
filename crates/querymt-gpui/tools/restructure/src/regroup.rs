//! `regroup`: move fields of a struct into sub-structs (design D8). Every field
//! access that the SCIP index resolves to a moved field gets the path of its
//! group in front (`rt.sessions` -> `rt.catalog.sessions`), then the struct
//! definitions are rewritten. What the index does not show as a field access
//! (struct literals, patterns) is listed for the compiler to find.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, Edition, SourceFile};
use scip::types::Index;
use serde::Deserialize;

use crate::scipdata::{descriptor, is_definition, span};

#[derive(Debug, Deserialize)]
pub struct Groups {
    /// Descriptor of the struct, e.g. `store/runtime/AgentRuntime#`.
    pub owner: String,
    /// File that defines it, relative to the crate directory.
    pub file: String,
    #[serde(rename = "group")]
    pub groups: Vec<Group>,
}

#[derive(Debug, Deserialize)]
pub struct Group {
    /// Name of the new struct.
    pub name: String,
    /// Name of the field of the owner that holds it.
    pub field: String,
    /// Doc comment line of the new struct.
    pub doc: String,
    pub fields: Vec<String>,
    /// Old field name -> its name inside the group (`settings_tab = "tab"`).
    #[serde(default)]
    pub rename: BTreeMap<String, String>,
}

impl Group {
    /// The name a member has inside the group.
    fn member<'a>(&'a self, field: &'a str) -> &'a str {
        self.rename.get(field).map_or(field, String::as_str)
    }
}

impl Groups {
    pub fn load(path: &Path) -> Result<Groups> {
        let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        Ok(toml::from_str(&text)?)
    }

    fn group_of(&self, field: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.fields.iter().any(|f| f == field))
    }
}

/// Edits for the field accesses of `indexes`: file -> offset -> (length of the
/// name to replace, text). A plain move inserts the group's field in front of
/// the name (length 0); a renamed member replaces the name by `group.member`.
/// The second result lists occurrences that are not plain accesses.
pub fn reference_edits(
    crate_dir: &Path,
    groups: &Groups,
    indexes: &[&Index],
) -> Result<(BTreeMap<String, BTreeMap<usize, (usize, String)>>, Vec<String>)> {
    let prefix = format!("{}", groups.owner);
    let mut edits: BTreeMap<String, BTreeMap<usize, (usize, String)>> = BTreeMap::new();
    let mut left: BTreeSet<String> = BTreeSet::new();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for index in indexes {
        for doc in &index.documents {
            for occ in &doc.occurrences {
                if is_definition(occ) {
                    continue;
                }
                let Some(desc) = descriptor(&occ.symbol) else { continue };
                let Some(field) = desc.strip_prefix(&prefix).and_then(|f| f.strip_suffix('.')) else { continue };
                let Some(group) = groups.group_of(field) else { continue };
                let Some(at) = span(occ) else { continue };
                if !texts.contains_key(&doc.relative_path) {
                    let text = std::fs::read_to_string(crate_dir.join(&doc.relative_path))
                        .with_context(|| doc.relative_path.clone())?;
                    texts.insert(doc.relative_path.clone(), text);
                }
                let text = &texts[&doc.relative_path];
                let line_start = text
                    .split_inclusive('\n')
                    .take(at.start.0 as usize)
                    .map(str::len)
                    .sum::<usize>();
                let offset = line_start + at.start.1 as usize;
                let name_ok = text.get(offset..offset + field.len()) == Some(field);
                let dotted = name_ok && text[..offset].trim_end().ends_with('.') && !text[..offset].trim_end().ends_with("..");
                if dotted {
                    let edit = match group.member(field) {
                        member if member == field => (0, format!("{}.", group.field)),
                        member => (field.len(), format!("{}.{member}", group.field)),
                    };
                    edits.entry(doc.relative_path.clone()).or_default().insert(offset, edit);
                } else {
                    left.insert(format!("{}:{}:{} {field}", doc.relative_path, at.start.0 + 1, at.start.1 + 1));
                }
            }
        }
    }
    Ok((edits, left.into_iter().collect()))
}

/// Accesses of fields of `owner` outside `skip_prefix`, to be replaced by a
/// getter call: file -> offset -> (length of the field name, replacement).
pub fn accessor_edits(
    crate_dir: &Path,
    owner: &str,
    map: &[(String, String)],
    skip_prefix: &str,
    indexes: &[&Index],
) -> Result<(BTreeMap<String, BTreeMap<usize, (usize, String)>>, Vec<String>)> {
    let mut edits: BTreeMap<String, BTreeMap<usize, (usize, String)>> = BTreeMap::new();
    let mut left: BTreeSet<String> = BTreeSet::new();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for index in indexes {
        for doc in &index.documents {
            if doc.relative_path.starts_with(skip_prefix) {
                continue;
            }
            for occ in &doc.occurrences {
                if is_definition(occ) {
                    continue;
                }
                let Some(desc) = descriptor(&occ.symbol) else { continue };
                let Some(field) = desc.strip_prefix(owner).and_then(|f| f.strip_suffix('.')) else { continue };
                let Some((_, replacement)) = map.iter().find(|(f, _)| f == field) else { continue };
                let Some(at) = span(occ) else { continue };
                if !texts.contains_key(&doc.relative_path) {
                    let text = std::fs::read_to_string(crate_dir.join(&doc.relative_path))
                        .with_context(|| doc.relative_path.clone())?;
                    texts.insert(doc.relative_path.clone(), text);
                }
                let text = &texts[&doc.relative_path];
                let line_start = text.split_inclusive('\n').take(at.start.0 as usize).map(str::len).sum::<usize>();
                let offset = line_start + at.start.1 as usize;
                let name_ok = text.get(offset..offset + field.len()) == Some(field);
                let before = text[..offset].trim_end();
                if name_ok && before.ends_with('.') && !before.ends_with("..") {
                    edits
                        .entry(doc.relative_path.clone())
                        .or_default()
                        .insert(offset, (field.len(), replacement.clone()));
                } else {
                    left.insert(format!("{}:{}:{} {field}", doc.relative_path, at.start.0 + 1, at.start.1 + 1));
                }
            }
        }
    }
    Ok((edits, left.into_iter().collect()))
}

/// Apply replacements (offset -> (length, text)), last first.
pub fn apply_replacements(text: &str, edits: &BTreeMap<usize, (usize, String)>) -> String {
    let mut out = text.to_string();
    for (offset, (len, replacement)) in edits.iter().rev() {
        out.replace_range(*offset..*offset + *len, replacement);
    }
    out
}

/// Where the compiler says a shared getter is written through, swap it for
/// its `_mut` variant (`getters`: `prefs` for `.prefs()`). Returns the number
/// of swaps; stops when a round finds none to make.
pub fn fix_mutable(root: &Path, getters: &[&str], max_rounds: usize) -> Result<usize> {
    use std::process::{Command, Stdio};
    let mut swaps = 0;
    for _ in 0..max_rounds {
        let out = Command::new("cargo")
            .args(["check", "-p", "querymt-gpui", "--all-targets", "--message-format=json"])
            .current_dir(root)
            .stderr(Stdio::null())
            .output()?;
        let mut by_file: BTreeMap<String, BTreeMap<usize, (usize, String)>> = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let msg = &v["message"];
            if v["reason"] != "compiler-message" || !matches!(msg["code"]["code"].as_str(), Some("E0594" | "E0596")) {
                continue;
            }
            let Some(span) = msg["spans"].as_array().and_then(|s| s.iter().find(|s| s["is_primary"] == true)) else {
                continue;
            };
            let file = span["file_name"].as_str().unwrap_or_default().to_string();
            let (start, end) = (span["byte_start"].as_u64().unwrap_or(0) as usize, span["byte_end"].as_u64().unwrap_or(0) as usize);
            let text = std::fs::read_to_string(root.join(&file)).with_context(|| file.clone())?;
            let Some(snippet) = text.get(start..end) else { continue };
            for getter in getters {
                let call = format!(".{getter}()");
                for (i, _) in snippet.match_indices(&call) {
                    by_file
                        .entry(file.clone())
                        .or_default()
                        .insert(start + i + 1, (getter.len(), format!("{getter}_mut")));
                }
            }
        }
        if by_file.is_empty() {
            return Ok(swaps);
        }
        for (file, edits) in &by_file {
            let path = root.join(file);
            let text = std::fs::read_to_string(&path)?;
            std::fs::write(&path, apply_replacements(&text, edits))?;
            swaps += edits.len();
        }
    }
    bail!("write errors remain after {max_rounds} rounds")
}

/// Rewrite the struct: the grouped fields move into one struct per group,
/// defined before it, and the struct holds the groups.
pub fn rewrite_struct(source: &str, groups: &Groups) -> Result<String> {
    let owner = groups.owner.trim_end_matches('#').rsplit('/').next().context("owner")?;
    let tree = SourceFile::parse(source, Edition::CURRENT).tree();
    let strukt = tree
        .syntax()
        .descendants()
        .filter_map(ast::Struct::cast)
        .find(|s| s.name().is_some_and(|n| n.text() == owner))
        .with_context(|| format!("struct {owner} not found"))?;
    let Some(ast::FieldList::RecordFieldList(list)) = strukt.field_list() else {
        bail!("{owner} has no record fields");
    };
    let mut remaining: Vec<String> = Vec::new();
    let mut grouped: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut placed: BTreeSet<usize> = BTreeSet::new();
    let mut holders: Vec<(usize, String)> = Vec::new();
    for field in list.fields() {
        let name_node = field.name().context("field name")?;
        let name = name_node.text().to_string();
        // (the node does not hold the comma that follows it)
        let mut text = field.syntax().text().to_string();
        match groups.groups.iter().position(|g| g.fields.contains(&name)) {
            Some(gi) => {
                // The node range holds the field's docs and attributes (`#[cfg(..)]`),
                // so they move into the group with it. A renamed member changes name here.
                let member = groups.groups[gi].member(&name);
                if member != name {
                    let at = name_node.syntax().text_range() - field.syntax().text_range().start();
                    text.replace_range(usize::from(at.start())..usize::from(at.end()), member);
                }
                text.push(',');
                grouped.entry(gi).or_default().push(text);
                if placed.insert(gi) {
                    // the group sits where its first field was
                    let g = &groups.groups[gi];
                    holders.push((remaining.len(), format!("    /// {}\n    pub {}: {},", g.doc, g.field, g.name)));
                    remaining.push(String::new());
                }
            }
            None => {
                text.push(',');
                remaining.push(text)
            }
        }
    }
    for g in &groups.groups {
        for f in &g.fields {
            if !list.fields().any(|x| x.name().is_some_and(|n| n.text() == f.as_str())) {
                bail!("{owner} has no field {f}");
            }
        }
    }
    for (slot, text) in holders {
        remaining[slot] = text;
    }

    let range = strukt.syntax().text_range();
    let (start, end) = (usize::from(range.start()), usize::from(range.end()));
    // The struct as written, up to its field list, keeps its docs, attributes and header.
    let list_start = usize::from(list.syntax().text_range().start());
    let head = &source[start..list_start];
    let mut out = String::new();
    for (gi, g) in groups.groups.iter().enumerate() {
        out.push_str(&format!("/// {}\n#[derive(Default)]\npub struct {} {{\n", g.doc, g.name));
        for f in &grouped[&gi] {
            out.push_str(&format!("    {}\n", f.trim_start()));
        }
        out.push_str("}\n\n");
    }
    out.push_str(head);
    out.push_str("{\n");
    for f in &remaining {
        out.push_str(&format!("    {}\n", f.trim_start()));
    }
    out.push('}');
    let mut result = source.to_string();
    result.replace_range(start..end, &out);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups() -> Groups {
        toml::from_str(
            "owner = \"m/Rt#\"\nfile = \"src/m.rs\"\n[[group]]\nname = \"Net\"\nfield = \"net\"\ndoc = \"The wire.\"\nfields = [\"rpc\", \"epoch\"]\n",
        )
        .unwrap()
    }

    #[test]
    fn grouped_fields_move_into_a_struct_and_leave_a_holder() {
        let source = "/// The runtime.\n#[derive(Default)]\npub struct Rt {\n    pub name: String,\n    /// The client.\n    pub(crate) rpc: Option<u8>,\n    pub busy: bool,\n    pub(super) epoch: u64,\n}\n";
        let out = rewrite_struct(source, &groups()).unwrap();
        assert!(out.contains("pub struct Net {\n    /// The client.\n    pub(crate) rpc: Option<u8>,\n    pub(super) epoch: u64,\n}"), "{out}");
        assert!(out.contains("pub struct Rt {\n    pub name: String,\n    /// The wire.\n    pub net: Net,\n    pub busy: bool,\n}"), "{out}");
        assert!(out.starts_with("/// The wire.\n#[derive(Default)]\npub struct Net"), "{out}");
        assert!(out.contains("/// The runtime.\n#[derive(Default)]\npub struct Rt"), "{out}");
    }

    #[test]
    fn a_cfg_field_keeps_its_attribute_in_the_group() {
        let source = "pub struct Rt {\n    pub name: String,\n    /// The client.\n    #[cfg(not(target_family = \"wasm\"))]\n    pub(crate) rpc: Option<u8>,\n    #[cfg(not(target_family = \"wasm\"))]\n    #[allow(dead_code)]\n    pub(super) epoch: u64,\n}\n";
        let out = rewrite_struct(source, &groups()).unwrap();
        assert!(
            out.contains("pub struct Net {\n    /// The client.\n    #[cfg(not(target_family = \"wasm\"))]\n    pub(crate) rpc: Option<u8>,\n    #[cfg(not(target_family = \"wasm\"))]\n    #[allow(dead_code)]\n    pub(super) epoch: u64,\n}"),
            "{out}"
        );
        // the holder in the owner carries no attribute of its own
        assert!(out.contains("pub struct Rt {\n    pub name: String,\n    /// The wire.\n    pub net: Net,\n}"), "{out}");
    }

    #[test]
    fn a_missing_field_is_refused() {
        let source = "pub struct Rt {\n    pub rpc: u8,\n}\n";
        assert!(rewrite_struct(source, &groups()).is_err());
    }

    #[test]
    fn replacements_apply_back_to_front() {
        let mut edits = BTreeMap::new();
        edits.insert(2, (5, "prefs()".to_string()));
        edits.insert(16, (6, "launch_state()".to_string()));
        assert_eq!(
            apply_replacements("s.prefs.cwd = s.launch.x", &edits),
            "s.prefs().cwd = s.launch_state().x"
        );
    }

    fn renaming() -> Groups {
        toml::from_str(
            "owner = \"m/App#\"\nfile = \"src/m.rs\"\n[[group]]\nname = \"SettingsUi\"\nfield = \"settings\"\ndoc = \"Settings.\"\nfields = [\"settings_tab\", \"key_input\"]\nrename = { settings_tab = \"tab\" }\n",
        )
        .unwrap()
    }

    #[test]
    fn a_renamed_member_is_rewritten_at_every_access() {
        use crate::scipdata::fixture::{doc, index, sym};
        use scip::types::Occurrence;

        let dir = std::env::temp_dir().join(format!("regroup-rename-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let text = "fn f(a: &App) {\n    a.settings_tab = 1;\n    let x = a.settings_tab;\n    a.key_input = 2;\n    a.other = 3;\n}\n";
        std::fs::write(dir.join("src/m.rs"), text).unwrap();
        let access = |desc: &str, line: i32, len: i32| {
            let mut o = Occurrence::new();
            o.symbol = sym(desc);
            o.range = vec![line, 6 + if line == 2 { 8 } else { 0 }, 6 + if line == 2 { 8 } else { 0 } + len];
            o
        };
        let idx = index(
            "1",
            vec![doc(
                "src/m.rs",
                vec![
                    access("m/App#settings_tab.", 1, 12),
                    access("m/App#settings_tab.", 2, 12),
                    access("m/App#key_input.", 3, 9),
                    access("m/App#other.", 4, 5),
                ],
            )],
        );
        let groups = renaming();
        let (edits, left) = reference_edits(&dir, &groups, &[&idx, &idx]).unwrap();
        assert!(left.is_empty(), "{left:?}");
        let out = apply_replacements(text, &edits["src/m.rs"]);
        assert_eq!(
            out,
            "fn f(a: &App) {\n    a.settings.tab = 1;\n    let x = a.settings.tab;\n    a.settings.key_input = 2;\n    a.other = 3;\n}\n"
        );

        let source = "pub struct App {\n    /// The tab.\n    pub settings_tab: u8,\n    pub key_input: String,\n    pub other: bool,\n}\n";
        let rewritten = rewrite_struct(source, &groups).unwrap();
        assert!(rewritten.contains("pub struct SettingsUi {\n    /// The tab.\n    pub tab: u8,\n    pub key_input: String,\n}"), "{rewritten}");
        assert!(!rewritten.contains("settings_tab"), "{rewritten}");
        std::fs::remove_dir_all(&dir).ok();
    }
}

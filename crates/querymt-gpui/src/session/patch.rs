//! Patch text of a turn's file changes, for the diff viewer (design D3, D4).
//!
//! Pure and UI-free: the turn's tool calls go in, one unified patch per file
//! section comes out, ready for `DiffFile::parse`. Built once per change of
//! the turn's tool calls, never per frame.

use std::borrow::Cow;

use super::{Diff, ToolCall};

/// Marker appended to the hunk header of an edit whose position in the file
/// is not known; the hunk's lines are numbered from 1.
pub const UNANCHORED: &str = "unanchored";

/// Context lines of a patch of `old` and `new`: every line. The patch carries
/// the whole text, so the viewer can fold unchanged runs and a click on the
/// fold row shows the lines it hides; it only has what the patch has.
fn full_context(old: Option<&str>, new: &str) -> usize {
    old.map_or(0, |s| s.lines().count()) + new.lines().count() + 1
}

/// Every file a turn changed, in first-touched order.
#[derive(Clone, Debug, Default)]
pub struct TurnPatch {
    pub files: Vec<PatchFile>,
}

impl TurnPatch {
    pub fn added(&self) -> usize {
        self.files.iter().map(|f| f.added).sum()
    }

    pub fn removed(&self) -> usize {
        self.files.iter().map(|f| f.removed).sum()
    }

    /// The patch text of every section, as one patch.
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.files
            .iter()
            .flat_map(|f| &f.sections)
            .map(|s| s.text.as_str())
            .collect()
    }
}

/// One file of a turn: one section when the turn's edits compose (design
/// D4), else one section per edit.
#[derive(Clone, Debug, Default)]
pub struct PatchFile {
    /// Workspace-relative path.
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub sections: Vec<PatchSection>,
}

#[derive(Clone, Debug, Default)]
pub struct PatchSection {
    /// The name of the section in the patch headers the app writes, which is
    /// what the viewer calls the file. Unique among all sections of a
    /// [`TurnPatch`] and not made from a path (`f<file>` or
    /// `f<file>.<section>`), so no file name can collide with it; the path to
    /// show is [`PatchFile::path`]. A printed patch ([`from_unified`]) keeps
    /// its own headers, so the viewer names it by its printed path instead.
    pub key: String,
    /// `(i, n)` of "Change i of n" when the edits did not compose: the
    /// section is the i-th of n edits of the file.
    pub label: Option<(usize, usize)>,
    /// The section is the text of an edit, not of a whole file: every line
    /// of it is shown, none folded.
    pub snippet: bool,
    /// A unified patch of exactly this section.
    pub text: String,
    pub added: usize,
    pub removed: usize,
}

/// The patch a tool printed (for example `git diff`), as the files it
/// changes, one section per file. `None` when `text` is not a unified or
/// Git patch with at least one text file (design D9).
pub fn from_unified(text: &str) -> Option<TurnPatch> {
    use diffy::patch_set::{FileOperation, ParseOptions, PatchKind, PatchSet};

    if !text.contains("@@ -") {
        return None;
    }
    for (options, git) in [
        (ParseOptions::gitdiff(), true),
        (ParseOptions::unidiff(), false),
    ] {
        let mut found: Vec<(String, usize, usize)> = Vec::new();
        let mut failed = false;
        for file in PatchSet::parse(text, options) {
            let Ok(file) = file else {
                failed = true;
                break;
            };
            let path = match file.operation() {
                FileOperation::Create(p) | FileOperation::Delete(p) => p.to_string(),
                FileOperation::Modify { modified, .. } => modified.to_string(),
                FileOperation::Rename { to, .. } | FileOperation::Copy { to, .. } => to.to_string(),
            };
            let path = path
                .strip_prefix("a/")
                .or_else(|| path.strip_prefix("b/"))
                .unwrap_or(&path)
                .to_string();
            let (added, removed) = match file.patch() {
                PatchKind::Text(patch) => counts(patch),
                _ => (0, 0),
            };
            found.push((path, added, removed));
        }
        if failed || found.is_empty() || found.iter().all(|f| f.1 + f.2 == 0) {
            continue;
        }
        let chunks = split_files(text, git);
        if chunks.len() != found.len() {
            continue;
        }
        let files = found
            .into_iter()
            .zip(chunks)
            .enumerate()
            .map(|(ix, ((path, added, removed), chunk))| {
                PatchFile {
                    path,
                    added,
                    removed,
                    sections: vec![PatchSection {
                        // Named like every section of a `TurnPatch`, but the
                        // text keeps the printed headers: the viewer names
                        // this file by its printed path, and `diff_view`
                        // keys its metadata by the viewer's name.
                        key: format!("f{ix}"),
                        label: None,
                        // The text of a whole patch, not of an edit.
                        snippet: false,
                        text: chunk,
                        added,
                        removed,
                    }],
                }
            })
            .collect();
        return Some(TurnPatch { files });
    }
    None
}

/// `text` cut into the patches of its files: at each `diff --git` line, or
/// for a plain unified patch at each `---` line followed by `+++`.
fn split_files(text: &str, git: bool) -> Vec<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|&i| {
            if git {
                lines[i].starts_with("diff --git ")
            } else {
                lines[i].starts_with("--- ")
                    && lines.get(i + 1).is_some_and(|l| l.starts_with("+++ "))
            }
        })
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| {
            let end = starts.get(n + 1).copied().unwrap_or(lines.len());
            lines[start..end].concat()
        })
        .collect()
}

/// One tool call's diff of a file.
struct Change<'a> {
    diff: &'a Diff,
}

#[cfg(test)]
thread_local! {
    /// How many turn patches this thread built (the scrolling test).
    pub static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `path` as the workspace `cwd` sees it: without a leading `./` or the
/// workspace prefix, so an agent's absolute path and an edit's relative one
/// name the same file.
fn relative_path<'p>(path: &'p str, cwd: &str) -> &'p str {
    let path = path.trim_start_matches("./");
    let cwd = cwd.trim_end_matches('/');
    if cwd.is_empty() {
        return path;
    }
    match path.strip_prefix(cwd) {
        Some(rest) if rest.starts_with('/') && !rest.trim_start_matches('/').is_empty() => {
            rest.trim_start_matches('/')
        }
        _ => path,
    }
}

impl TurnPatch {
    /// Patches of the edits in `calls`, in turn order. `cwd` is the
    /// workspace: files are named relative to it.
    pub fn build<'a>(cwd: &str, calls: impl IntoIterator<Item = &'a ToolCall>) -> Self {
        #[cfg(test)]
        BUILDS.with(|b| b.set(b.get() + 1));
        let mut files: Vec<(String, Vec<Change<'a>>)> = Vec::new();
        for call in calls {
            for d in &call.diffs {
                let path = relative_path(&d.path, cwd);
                let ix = match files.iter().position(|(p, _)| p == path) {
                    Some(ix) => ix,
                    None => {
                        files.push((path.to_string(), Vec::new()));
                        files.len() - 1
                    }
                };
                files[ix].1.push(Change { diff: d });
            }
        }
        Self {
            files: files
                .into_iter()
                .enumerate()
                .filter_map(|(ix, (path, changes))| file_patch(ix, path, &changes))
                .collect(),
        }
    }
}

/// Counts of a patch's added and removed lines.
fn counts(patch: &diffy::Patch<'_, str>) -> (usize, usize) {
    let (mut added, mut removed) = (0, 0);
    for hunk in patch.hunks() {
        for line in hunk.lines() {
            match line {
                diffy::Line::Insert(_) => added += 1,
                diffy::Line::Delete(_) => removed += 1,
                diffy::Line::Context(_) => {}
            }
        }
    }
    (added, removed)
}

/// The patch of one change as text, with the counts of its changed lines.
/// `None` when the change changes nothing. `key` names the file in the
/// patch headers.
pub fn change_patch(d: &Diff, key: &str) -> Option<(String, usize, usize)> {
    let (old, new) = change_texts(d);
    let (patch_text, a, r) = whole_patch(old.as_deref(), &new, key)?;
    // Anchors: diffy numbers from the snippet's start.
    let anchored = d.old_start.is_some() || d.new_start.is_some();
    let old_shift = d.old_start.map_or(0, |s| s.saturating_sub(1));
    let new_shift = d.new_start.map_or(0, |s| s.saturating_sub(1));
    let marker = (d.snippet && !anchored).then_some(UNANCHORED);
    Some((
        shift_hunk_headers(&patch_text, old_shift, new_shift, marker),
        a,
        r,
    ))
}

/// The two texts a change is diffed between. Edit arguments rarely end with
/// a newline; without one, every snippet line would carry a "no newline"
/// marker, so a snippet's texts get one ([`snippet_texts`]).
fn change_texts(d: &Diff) -> (Option<Cow<'_, str>>, Cow<'_, str>) {
    if d.snippet {
        let (old, new) = snippet_texts(d.old.as_deref(), &d.new);
        (old.map(Cow::Owned), Cow::Owned(new))
    } else {
        (d.old.as_deref().map(Cow::Borrowed), Cow::Borrowed(&d.new))
    }
}

/// Lines (added, removed) of a change: the counts of the patch the viewer
/// shows for it, from the same texts and the same diff library, so the tool
/// row, the edit card and the turn panel always agree.
pub fn diff_counts(d: &Diff) -> (usize, usize) {
    let (old, new) = change_texts(d);
    let patch = diffy::DiffOptions::new()
        .set_context_len(0)
        .create_patch(old.as_deref().unwrap_or_default(), &new);
    counts(&patch)
}

fn with_final_newline(s: &str) -> String {
    if s.is_empty() || s.ends_with('\n') {
        s.to_string()
    } else {
        format!("{s}\n")
    }
}

/// The texts of a snippet change, each ending in a newline. When that makes
/// two different texts equal (only the final newline differed), the
/// difference is kept: each gets one more newline, so the change shows as a
/// blank line added or removed.
fn snippet_texts(old: Option<&str>, new: &str) -> (Option<String>, String) {
    let (o, n) = (old.map(with_final_newline), with_final_newline(new));
    if old.is_some_and(|old| old != new) && o.as_deref() == Some(n.as_str()) {
        (old.map(|s| format!("{s}\n")), format!("{new}\n"))
    } else {
        (o, n)
    }
}

/// Patch text between two texts, numbered from 1. `old == None` is a
/// creation, also of an empty file (headers, no hunk). `None` when the texts
/// are the same.
fn whole_patch(old: Option<&str>, new: &str, key: &str) -> Option<(String, usize, usize)> {
    let mut options = diffy::DiffOptions::new();
    options
        .set_context_len(full_context(old, new))
        .set_original_filename(match old {
            Some(_) => format!("a/{key}"),
            None => "/dev/null".to_string(),
        })
        .set_modified_filename(format!("b/{key}"));
    let patch = options.create_patch(old.unwrap_or_default(), new);
    if patch.hunks().is_empty() {
        // A created file with no text still changes the tree.
        return (old.is_none() && new.is_empty())
            .then(|| (format!("--- /dev/null\n+++ b/{key}\n"), 0, 0));
    }
    let (a, r) = counts(&patch);
    // The default formatter writes the "no newline at end of file" markers
    // the viewer's parser reads.
    Some((patch.to_string(), a, r))
}

/// Shifts the hunk headers of `patch` to the lines the edit has in the file,
/// and appends `marker` to them. Content lines start with ` `, `+`, `-` or
/// `\`, so a line starting with `@@ -` is always a header.
fn shift_hunk_headers(
    patch: &str,
    old_shift: usize,
    new_shift: usize,
    marker: Option<&str>,
) -> String {
    let mut out = String::with_capacity(patch.len() + 16);
    for line in patch.split_inclusive('\n') {
        let header = line
            .starts_with("@@ -")
            .then(|| shift_header(line.trim_end_matches('\n'), old_shift, new_shift, marker))
            .flatten();
        match header {
            Some(h) => {
                out.push_str(&h);
                out.push('\n');
            }
            None => out.push_str(line),
        }
    }
    out
}

fn shift_header(
    line: &str,
    old_shift: usize,
    new_shift: usize,
    marker: Option<&str>,
) -> Option<String> {
    let body = line.strip_prefix("@@ -")?;
    let (ranges, rest) = body.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    // A start of 0 is an empty side and has no line to move.
    let shift = |range: &str, by: usize| -> Option<String> {
        let (start, count) = match range.split_once(',') {
            Some((s, c)) => (s, Some(c)),
            None => (range, None),
        };
        let start: usize = start.parse().ok()?;
        let start = if start > 0 { start + by } else { start };
        Some(match count {
            Some(c) => format!("{start},{c}"),
            None => start.to_string(),
        })
    };
    let mut header = format!(
        "@@ -{} +{} @@",
        shift(old, old_shift)?,
        shift(new, new_shift)?
    );
    match (rest.trim(), marker) {
        (_, Some(marker)) => {
            header.push(' ');
            header.push_str(marker);
        }
        ("", None) => {}
        (rest, None) => {
            header.push(' ');
            header.push_str(rest);
        }
    }
    Some(header)
}

/// The text of a file after `changes`, when they all apply in order to the
/// text before the first (design D4): `(base, current)`, `base == None` for
/// a creation.
fn compose(path: &str, changes: &[Change<'_>]) -> Option<(Option<String>, String)> {
    let first = changes.first()?.diff;
    if first.snippet {
        return None;
    }
    let base = first.old.clone();
    let mut current = first.new.clone();
    for change in &changes[1..] {
        let d = change.diff;
        if d.snippet {
            // An edit whose place is not known applies where its text is. With
            // none or several such places (`replace_all`, repeated text) the
            // one hunk would replace only one of them: not composable.
            if d.old_start.is_none() && d.new_start.is_none() {
                let old = d.old.as_deref().unwrap_or_default();
                if old.is_empty() || current.matches(old).count() != 1 {
                    return None;
                }
            }
            let (text, ..) = change_patch(d, path)?;
            let patch = diffy::Patch::from_str(&text).ok()?;
            current = diffy::apply(&current, &patch).ok()?;
        } else if d.old.as_deref().unwrap_or_default() == current {
            current = d.new.clone();
        } else {
            return None;
        }
    }
    Some((base, current))
}

fn file_patch(file_ix: usize, path: String, changes: &[Change<'_>]) -> Option<PatchFile> {
    // One diff of the whole turn when the edits compose.
    if changes.len() > 1
        && let Some((base, current)) = compose(&path, changes)
    {
        let key = format!("f{file_ix}");
        let (text, added, removed) = whole_patch(base.as_deref(), &current, &key)?;
        return Some(PatchFile {
            sections: vec![PatchSection {
                key,
                label: None,
                snippet: false,
                text,
                added,
                removed,
            }],
            path,
            added,
            removed,
        });
    }
    // One section per edit.
    let single = changes.len() == 1;
    let mut sections = Vec::new();
    for (ix, change) in changes.iter().enumerate() {
        let key = if single {
            format!("f{file_ix}")
        } else {
            format!("f{file_ix}.{}", ix + 1)
        };
        let Some((text, added, removed)) = change_patch(change.diff, &key) else {
            continue;
        };
        sections.push(PatchSection {
            key,
            label: None,
            snippet: change.diff.snippet,
            text,
            added,
            removed,
        });
    }
    if sections.is_empty() {
        return None;
    }
    // "Change i of N": the i-th edit of the file, in order.
    let total = sections.len();
    if total > 1 {
        for (ix, section) in sections.iter_mut().enumerate() {
            section.label = Some((ix + 1, total));
        }
    }
    Some(PatchFile {
        added: sections.iter().map(|s| s.added).sum(),
        removed: sections.iter().map(|s| s.removed).sum(),
        path,
        sections,
    })
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::diff::{DiffFile, DiffSide};

    use super::*;

    fn snippet(path: &str, old: &str, new: &str, anchor: Option<(usize, usize)>) -> Diff {
        Diff {
            path: path.into(),
            old: Some(old.into()),
            new: new.into(),
            old_start: anchor.map(|a| a.0),
            new_start: anchor.map(|a| a.1),
            snippet: true,
        }
    }

    fn whole(path: &str, old: Option<&str>, new: &str) -> Diff {
        Diff::whole_file(path.into(), old.map(str::to_owned), new.into())
    }

    fn call(id: &str, diffs: Vec<Diff>) -> ToolCall {
        let stats = diffs.iter().fold((0, 0), |(a, r), d| {
            let (da, dr) = super::super::diff_stats(d);
            (a + da, r + dr)
        });
        ToolCall {
            id: id.into(),
            diffs,
            stats,
            ..Default::default()
        }
    }

    /// Line numbers (side, number, text) of the file `DiffFile` parsed.
    fn lines(text: &str) -> Vec<(DiffSide, usize, String)> {
        let files = DiffFile::parse(text).expect("the patch parses");
        assert_eq!(files.len(), 1);
        files[0]
            .source_lines()
            .map(|(pos, text)| (pos.side(), pos.line(), text.to_string()))
            .collect()
    }

    #[test]
    fn anchored_edit() {
        let d = snippet("src/a.rs", "let a = 1;\n", "let a = 2;\n", Some((40, 40)));
        let (text, added, removed) = change_patch(&d, "src/a.rs").unwrap();
        assert_eq!((added, removed), (1, 1));
        assert!(text.contains("@@ -40 +40 @@\n"), "{text}");
        assert!(!text.contains(UNANCHORED), "{text}");
        let lines = lines(&text);
        assert!(lines.contains(&(DiffSide::Original, 40, "let a = 1;".into())));
        assert!(lines.contains(&(DiffSide::Modified, 40, "let a = 2;".into())));
    }

    #[test]
    fn unanchored_edit() {
        let d = snippet("src/a.rs", "let a = 1;\n", "let a = 2;\n", None);
        let (text, ..) = change_patch(&d, "src/a.rs").unwrap();
        assert!(text.contains("@@ -1 +1 @@ unanchored\n"), "{text}");
        let lines = lines(&text);
        assert!(lines.contains(&(DiffSide::Modified, 1, "let a = 2;".into())));
    }

    #[test]
    fn creation_and_snippets_without_final_newline() {
        let d = whole("new.rs", None, "a\nb\n");
        let (text, added, removed) = change_patch(&d, "new.rs").unwrap();
        assert_eq!((added, removed), (2, 0));
        assert!(text.starts_with("--- /dev/null\n+++ b/new.rs\n"), "{text}");
        // A snippet gets no "no newline" marker.
        let d = snippet("a.rs", "x", "y", None);
        let (text, ..) = change_patch(&d, "a.rs").unwrap();
        assert!(!text.contains("No newline"), "{text}");
        assert!(change_patch(&snippet("a.rs", "x\n", "x\n", None), "a.rs").is_none());
    }

    #[test]
    fn whole_file_changes_carry_the_whole_text() {
        let old: String = (1..=20).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l10\n", "ten\n");
        let (text, ..) = change_patch(&whole("a.rs", Some(&old), &new), "a.rs").unwrap();
        // One hunk with every line, for the viewer to fold.
        assert!(text.contains("@@ -1,20 +1,20 @@"), "{text}");
    }

    #[test]
    fn two_edits_on_a_known_file() {
        let old = "fn a() {}\nfn b() {}\nfn c() {}\n";
        let new = "fn a() {}\nfn b() { 1 }\nfn c() {}\n";
        let calls = [
            call("t1", vec![whole("src/a.rs", Some(old), new)]),
            call(
                "t2",
                vec![snippet("src/a.rs", "fn c() {}\n", "fn c() { 2 }\n", None)],
            ),
        ];
        let patch = TurnPatch::build("", &calls);
        assert_eq!(patch.files.len(), 1);
        let file = &patch.files[0];
        assert_eq!(file.sections.len(), 1);
        assert!(file.sections.iter().all(|s| s.label.is_none()));
        assert_eq!((file.added, file.removed), (2, 2));
        assert!(file.sections[0].text.contains("+fn c() { 2 }"));
        assert!(file.sections[0].text.contains("+fn b() { 1 }"));
        assert!(!patch.text().contains("unanchored"));
    }

    #[test]
    fn composition_relocates_in_a_file_with_a_repeated_block() {
        let block = "    step();\n    step();\n";
        let old = format!("fn one() {{\n{block}}}\nfn two() {{\n{block}}}\n");
        let first = old.replacen("fn one", "fn uno", 1);
        let calls = [
            call("t1", vec![whole("a.rs", Some(&old), &first)]),
            // Anchored where the receipt says: inside `two`.
            call(
                "t2",
                vec![snippet(
                    "a.rs",
                    "fn two() {\n    step();\n",
                    "fn two() {\n    walk();\n",
                    Some((4, 4)),
                )],
            ),
        ];
        let patch = TurnPatch::build("", &calls);
        assert_eq!(patch.files[0].sections.len(), 1);
        let text = &patch.files[0].sections[0].text;
        assert!(text.contains("-fn one()") && text.contains("+fn uno()"));
        assert!(text.contains("+    walk();"), "{text}");
    }

    #[test]
    fn edits_without_a_known_base() {
        let calls = [
            call("t1", vec![snippet("src/a.rs", "one\n", "uno\n", None)]),
            call("t2", vec![snippet("src/a.rs", "two\n", "dos\n", None)]),
        ];
        let patch = TurnPatch::build("", &calls);
        let file = &patch.files[0];
        let labels: Vec<_> = file.sections.iter().map(|s| s.label).collect();
        assert_eq!(labels, [Some((1, 2)), Some((2, 2))]);
        let keys: Vec<_> = file.sections.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, ["f0.1", "f0.2"]);
        assert!(file.sections.iter().all(|s| s.snippet));
        // Each section parses on its own.
        for s in &file.sections {
            assert_eq!(DiffFile::parse(&s.text).unwrap().len(), 1);
        }
        assert!(patch.text().contains("unanchored"));
        assert_eq!((file.added, file.removed), (2, 2));
    }

    // The tool row counts (`diff_counts`) are the counts of the patch shown.
    #[test]
    fn counts_of_a_change_are_those_of_its_patch() {
        let diffs = [
            snippet("a.rs", "foo", "foo\n", None),
            snippet("a.rs", "foo\n", "foo", None),
            snippet("a.rs", "x", "y", None),
            snippet("a.rs", "a\nb\nc\n", "a\nB\nc\nd\n", Some((4, 4))),
            whole("a.rs", Some("a\nb\n"), "a\nc\n"),
            whole("a.rs", None, "a\nb\n"),
            whole("a.rs", Some("a\nb\n"), ""),
            whole("a.rs", None, ""),
        ];
        for d in &diffs {
            let shown = change_patch(d, "a.rs").map_or((0, 0), |(_, a, r)| (a, r));
            assert_eq!(super::super::diff_stats(d), shown, "{d:?}");
        }
        assert_eq!(super::super::diff_stats(&diffs[0]), (1, 0));
    }

    #[test]
    fn a_created_empty_file_is_kept() {
        let (text, added, removed) = change_patch(&whole("e.rs", None, ""), "e.rs").unwrap();
        assert_eq!((added, removed), (0, 0));
        assert_eq!(text, "--- /dev/null\n+++ b/e.rs\n");
        assert_eq!(DiffFile::parse(&text).unwrap().len(), 1);
        // An unchanged existing file is still no change.
        assert!(change_patch(&whole("e.rs", Some(""), ""), "e.rs").is_none());
    }

    #[test]
    fn a_change_of_the_final_newline_alone_shows() {
        let (text, added, removed) =
            change_patch(&snippet("a.rs", "foo", "foo\n", None), "a.rs").unwrap();
        assert_eq!((added, removed), (1, 0), "{text}");
        let (_, added, removed) =
            change_patch(&snippet("a.rs", "foo\n", "foo", None), "a.rs").unwrap();
        assert_eq!((added, removed), (0, 1));
    }

    #[test]
    fn an_edit_that_hits_several_places_does_not_compose() {
        // `replace_all` of `x` in a file where it occurs twice: one hunk
        // would replace only one of them.
        let calls = [
            call("t1", vec![whole("a.rs", Some("a\n"), "x\nx\n")]),
            call("t2", vec![snippet("a.rs", "x\n", "y\n", None)]),
        ];
        let file = &TurnPatch::build("", &calls).files[0];
        assert_eq!(file.sections.len(), 2);
        assert_eq!(file.sections[1].label, Some((2, 2)));
    }

    #[test]
    fn edits_of_one_call_are_labelled_per_edit() {
        let calls = [call(
            "t1",
            vec![
                snippet("a.rs", "one\n", "uno\n", None),
                snippet("a.rs", "two\n", "dos\n", None),
            ],
        )];
        let file = &TurnPatch::build("", &calls).files[0];
        let labels: Vec<_> = file.sections.iter().map(|s| s.label).collect();
        assert_eq!(labels, [Some((1, 2)), Some((2, 2))]);
    }

    #[test]
    fn one_file_by_any_path_composes_and_keys_never_collide() {
        let old = "fn a() {}\nfn b() {}\n";
        let new = "fn a() { 1 }\nfn b() {}\n";
        let calls = [
            // The agent's absolute path, then the edit's relative one.
            call("t1", vec![whole("/w/src/a.rs", Some(old), new)]),
            call(
                "t2",
                vec![snippet("./src/a.rs", "fn b() {}\n", "fn b() { 2 }\n", None)],
            ),
            // A file whose name looks like a section key.
            call("t3", vec![whole("src/a.rs#1", None, "x\n")]),
        ];
        let patch = TurnPatch::build("/w", &calls);
        assert_eq!(patch.files.len(), 2);
        assert_eq!(patch.files[0].path, "src/a.rs");
        assert_eq!(patch.files[0].sections.len(), 1);
        let keys: Vec<_> = patch
            .files
            .iter()
            .flat_map(|f| f.sections.iter().map(|s| s.key.as_str()))
            .collect();
        assert_eq!(keys, ["f0", "f1"]);
    }

    #[test]
    fn a_failing_edit_falls_back_to_one_section_per_change() {
        let calls = [
            call("t1", vec![whole("a.rs", Some("x\n"), "y\n")]),
            // Its text is not in the file.
            call("t2", vec![snippet("a.rs", "zzz\n", "q\n", None)]),
        ];
        let patch = TurnPatch::build("", &calls);
        assert_eq!(patch.files[0].sections.len(), 2);
        assert_eq!(patch.files[0].sections[1].label, Some((2, 2)));
    }

    #[test]
    fn turn_that_changed_two_files() {
        let calls = [
            call("t1", vec![whole("./src/a.rs", Some("a\nb\n"), "a\nB\nc\n")]),
            call("t2", vec![whole("src/b.rs", None, "1\n2\n3\n4\n5\n")]),
        ];
        let before = BUILDS.with(|b| b.get());
        let patch = TurnPatch::build("", &calls);
        assert_eq!(BUILDS.with(|b| b.get()), before + 1);
        let paths: Vec<_> = patch.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["src/a.rs", "src/b.rs"]);
        assert_eq!(
            patch
                .files
                .iter()
                .map(|f| (f.added, f.removed))
                .collect::<Vec<_>>(),
            [(2, 1), (5, 0)]
        );
        assert_eq!((patch.added(), patch.removed()), (7, 1));
        assert_eq!(DiffFile::parse(&patch.text()).unwrap().len(), 2);
    }

    #[test]
    fn a_turn_without_changes_has_no_files() {
        let calls = [
            call("t1", vec![]),
            call("t2", vec![whole("a", Some("x"), "x")]),
        ];
        assert!(TurnPatch::build("", &calls).files.is_empty());
    }
}

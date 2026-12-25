//! The reply of a native `/worktree` command, decoded for its card (design
//! D8).
//!
//! Pure and UI-free. The agent sends the JSON of the typed responses in
//! `querymt-agent-services` (`worktree/ops.rs`); the app reads it leniently,
//! by field name, so a reply that drifted from what a card needs falls back
//! to coloured JSON instead of breaking. Decoded once, when the command row
//! is built.

use serde_json::Value;

use super::result_view::humanize;

#[derive(Clone, Debug, PartialEq)]
pub enum WorktreeReply {
    List(Vec<Workspace>),
    Status(Box<Status>),
    Result(ResultReply),
    Publish(ResultReply),
    Merge(Box<MergeReply>),
    /// `gc`: the report of a collection, in sections.
    Gc(Box<GcReply>),
    /// `create`, `handoff`, `archive`, `remove` and `recover`: the
    /// top-level fields.
    Summary(Vec<SummaryRow>),
    /// An unknown command or a reply without the fields its card needs.
    Json(Value),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub branch: String,
    pub lifecycle: String,
    pub project: String,
    pub checkout_path: String,
    pub owner_session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub workspace: Workspace,
    pub checkout_exists: bool,
    pub registered: bool,
    pub branch_head: Option<String>,
    pub unique_commits: u64,
    pub dirty: bool,
    pub clean_for_removal: bool,
    pub uncommitted: Vec<String>,
    pub untracked: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedPath {
    pub path: String,
    /// `added`, `modified`, …, as the agent names it.
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultEntry {
    /// The commit the workspace started from; every entry has one, also one
    /// without a result commit.
    pub baseline: Option<String>,
    pub commit: Option<String>,
    pub captured_at: String,
    pub changed_paths: Vec<ChangedPath>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultReply {
    pub workspace_id: String,
    pub branch: String,
    pub results: Vec<ResultEntry>,
    /// The integration warning, review errors, and the note that the baseline
    /// includes uncommitted edits.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeReply {
    pub workspace_id: String,
    pub workspace_branch: String,
    /// `merged`, `already_merged` or `no_changes`.
    pub outcome: String,
    pub commit: Option<String>,
    /// The source branch that received the commit.
    pub branch: Option<String>,
    pub published: bool,
    pub result: ResultEntry,
    pub changed_paths: Vec<ChangedPath>,
    pub warnings: Vec<String>,
    /// What happened to the workspace after the merge, when asked for.
    pub follow_up: Option<FollowUp>,
    /// The summary line of the collection that ran after the merge
    /// (`after_integration`), when it was on.
    pub collection: Option<String>,
}

/// The archive and removal that follow a merge, apart from its outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowUp {
    pub archived: bool,
    pub removed: bool,
    /// Why a step failed, for example removal after the archive.
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryRow {
    pub label: String,
    pub value: SummaryValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummaryValue {
    Text(String),
    /// An identifier, path, commit or branch: shown in the code face.
    Code(String),
    List(Vec<String>),
}

/// The report of `/worktree gc`, grouped once into the sections its card
/// shows (design D1). Empty sections are not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcReply {
    pub dry_run: bool,
    /// The number of entries, over all sections.
    pub total: usize,
    pub note: Option<String>,
    pub sections: Vec<GcSection>,
}

/// The outcome a section groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GcKind {
    Removed,
    /// The checkout was gone.
    Reconciled,
    /// Retained refs and branch expired.
    RefsPruned,
    /// Kept, with the reason as the agent names it (`None`: it gave none).
    Kept(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcSection {
    pub kind: GcKind,
    pub entries: Vec<GcEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcEntry {
    /// The full workspace id (design D3).
    pub workspace_id: String,
    pub lifecycle_before: String,
    pub lifecycle_after: String,
    pub detail: Option<String>,
    pub retained_refs: Vec<String>,
    pub pruned_refs: Vec<String>,
}

/// Reasons that need the user's attention (design D1).
const GC_ATTENTION: [&str; 3] = ["recovery_needed", "check_failed", "refused"];

impl GcSection {
    /// A kept section whose reason needs the user's attention.
    pub fn attention(&self) -> bool {
        matches!(&self.kind, GcKind::Kept(Some(r)) if GC_ATTENTION.contains(&r.as_str()))
    }

    /// The section's title: `Removed`, `Checkout missing`, `Refs expired`,
    /// `Kept: <reason in words>` or `Kept`. The same for a dry run.
    pub fn title(&self) -> String {
        match &self.kind {
            GcKind::Removed => "Removed".into(),
            GcKind::Reconciled => "Checkout missing".into(),
            GcKind::RefsPruned => "Refs expired".into(),
            GcKind::Kept(Some(reason)) => format!("Kept: {}", reason.replace('_', " ")),
            GcKind::Kept(None) => "Kept".into(),
        }
    }

    /// A stable name for the section, the tail of its key in `expanded`.
    pub fn slug(&self) -> String {
        match &self.kind {
            GcKind::Removed => "removed".into(),
            GcKind::Reconciled => "reconciled".into(),
            GcKind::RefsPruned => "pruned".into(),
            GcKind::Kept(Some(reason)) => format!("kept-{reason}"),
            GcKind::Kept(None) => "kept".into(),
        }
    }
}

impl GcEntry {
    /// "now archived" ("would be archived" for a dry run) for an entry whose
    /// worktree went from another lifecycle to `archived` (design D5).
    pub fn archived_text(&self, dry_run: bool) -> Option<&'static str> {
        (self.lifecycle_after == "archived" && self.lifecycle_before != "archived").then_some(
            if dry_run {
                "would be archived"
            } else {
                "now archived"
            },
        )
    }

    /// The detail without the repeated workspace id (design D5). A refusal
    /// the agent has no reason for reads `<code>: <message>`; its code stays.
    pub fn detail_text(&self) -> Option<String> {
        let detail = self.detail.as_deref()?;
        let is_code = |s: &str| s.chars().all(|c| c.is_ascii_lowercase() || c == '_');
        Some(match detail.split_once(": ") {
            Some((code, message)) if is_code(code) => {
                format!("{code}: {}", tidy_workspace_error(message))
            }
            _ => tidy_workspace_error(detail),
        })
    }
}

impl GcReply {
    fn count(&self, pick: impl Fn(&GcKind) -> bool) -> usize {
        self.sections
            .iter()
            .filter(|s| pick(&s.kind))
            .map(|s| s.entries.len())
            .sum()
    }

    /// The counts per outcome on one line, outcomes with none left out:
    /// `Removed 2 · reconciled 1 · expired refs of 1 · kept 3`, for a dry
    /// run `Would remove 1 · keep 1`. `Nothing to collect` without entries.
    pub fn headline(&self) -> String {
        let counts = [
            (
                self.count(|k| *k == GcKind::Removed),
                if self.dry_run {
                    "would remove"
                } else {
                    "removed"
                },
                if self.dry_run { "remove" } else { "removed" },
            ),
            (
                self.count(|k| *k == GcKind::Reconciled),
                if self.dry_run {
                    "would reconcile"
                } else {
                    "reconciled"
                },
                if self.dry_run {
                    "reconcile"
                } else {
                    "reconciled"
                },
            ),
            (
                self.count(|k| *k == GcKind::RefsPruned),
                if self.dry_run {
                    "would expire refs of"
                } else {
                    "expired refs of"
                },
                if self.dry_run {
                    "expire refs of"
                } else {
                    "expired refs of"
                },
            ),
            (
                self.count(|k| matches!(k, GcKind::Kept(_))),
                if self.dry_run { "would keep" } else { "kept" },
                if self.dry_run { "keep" } else { "kept" },
            ),
        ];
        let parts: Vec<String> = counts
            .iter()
            .filter(|(n, ..)| *n > 0)
            .enumerate()
            .map(|(ix, (n, first, rest))| format!("{} {n}", if ix == 0 { first } else { rest }))
            .collect();
        let Some(head) = parts.first() else {
            return "Nothing to collect".into();
        };
        let mut chars = head.chars();
        let first = chars.next().map(|c| c.to_uppercase().to_string());
        let head = first.unwrap_or_default() + chars.as_str();
        std::iter::once(head)
            .chain(parts.into_iter().skip(1))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// The first seven characters of a commit id.
pub fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// A workspace error as a sentence about "the worktree": the agent nests
/// the failed step and repeats the workspace id ("workspace <id> was
/// archived but not removed: workspace <id> has …"), which the card already
/// says. An id has a digit or a hyphen; "workspace storage error: …" names
/// none and stays as it is.
pub fn tidy_workspace_error(err: &str) -> String {
    let mut text = err.trim();
    while let Some(rest) = text.strip_prefix("workspace ")
        && let Some((id, tail)) = rest.split_once(' ')
        && id.contains(|c: char| c == '-' || c.is_ascii_digit())
    {
        match tail.strip_prefix("was archived but not removed: ") {
            Some(inner) => text = inner,
            None => return format!("the worktree {tail}"),
        }
    }
    text.to_owned()
}

impl WorktreeReply {
    /// The reply of any other command that is a JSON object or array: shown
    /// indented and coloured. `None` for any other text.
    pub fn json(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text.trim()).ok()?;
        matches!(value, Value::Object(_) | Value::Array(_)).then_some(WorktreeReply::Json(value))
    }

    /// Decodes the reply `text` of `/worktree <arguments>`. `None` when the
    /// text is not a JSON object or array: it shows as text.
    pub fn decode(arguments: &str, text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text.trim()).ok()?;
        if !matches!(value, Value::Object(_) | Value::Array(_)) {
            return None;
        }
        let sub = arguments
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_lowercase();
        let typed = match sub.as_str() {
            "list" => list(&value),
            "status" => status(&value).map(|s| WorktreeReply::Status(Box::new(s))),
            "result" => result(&value).map(WorktreeReply::Result),
            "publish" => publish(&value).map(WorktreeReply::Publish),
            "merge" => merge(&value).map(|m| WorktreeReply::Merge(Box::new(m))),
            "gc" => gc(&value).map(|g| WorktreeReply::Gc(Box::new(g))),
            "create" | "handoff" | "archive" | "remove" | "recover" => summary(&value),
            _ => None,
        };
        Some(typed.unwrap_or(WorktreeReply::Json(value)))
    }
}

fn string(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn workspace(v: &Value) -> Option<Workspace> {
    Some(Workspace {
        id: string(v, "workspace_id").unwrap_or_default(),
        branch: string(v, "branch")?,
        lifecycle: string(v, "lifecycle").unwrap_or_default(),
        project: string(v, "project").unwrap_or_default(),
        checkout_path: string(v, "checkout_path").unwrap_or_default(),
        owner_session_id: string(v, "owner_session_id"),
    })
}

fn list(v: &Value) -> Option<WorktreeReply> {
    let all = v.get("workspaces")?.as_array()?;
    Some(WorktreeReply::List(
        all.iter().map(workspace).collect::<Option<_>>()?,
    ))
}

fn status(v: &Value) -> Option<Status> {
    Some(Status {
        workspace: workspace(v)?,
        checkout_exists: v.get("checkout_exists")?.as_bool()?,
        registered: v.get("registered").and_then(Value::as_bool).unwrap_or(true),
        branch_head: string(v, "branch_head"),
        unique_commits: v
            .get("unique_commit_count")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        dirty: v.get("dirty")?.as_bool()?,
        clean_for_removal: v
            .get("clean_for_removal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        uncommitted: strings(v, "uncommitted"),
        untracked: strings(v, "untracked"),
    })
}

fn changed_paths(v: &Value) -> Vec<ChangedPath> {
    v.get("changed_paths")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    Some(ChangedPath {
                        path: string(p, "path")?,
                        kind: string(p, "kind").unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn entry(v: &Value) -> Option<ResultEntry> {
    v.as_object()?;
    Some(ResultEntry {
        baseline: string(v, "baseline_commit"),
        commit: string(v, "result_commit"),
        captured_at: string(v, "captured_at").unwrap_or_default(),
        changed_paths: changed_paths(v),
    })
}

/// The warnings of a result-shaped reply: the integration warning, the
/// review error of each entry, and the uncommitted-baseline note.
fn warnings(v: &Value, entries: &[&Value]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(w) = string(v, "integration_warning").filter(|w| !w.is_empty()) {
        out.push(w);
    }
    out.extend(
        entries
            .iter()
            .filter_map(|e| string(e, "review_error"))
            .filter(|e| !e.is_empty()),
    );
    if v.get("baseline_includes_uncommitted_edits")
        .and_then(Value::as_bool)
        == Some(true)
    {
        out.push("The baseline includes uncommitted edits of the parent checkout.".into());
    }
    out
}

fn result(v: &Value) -> Option<ResultReply> {
    let raw = v.get("results")?.as_array()?;
    Some(ResultReply {
        workspace_id: string(v, "workspace_id").unwrap_or_default(),
        branch: string(v, "branch")?,
        results: raw.iter().map(entry).collect::<Option<_>>()?,
        warnings: warnings(v, &raw.iter().collect::<Vec<_>>()),
    })
}

fn publish(v: &Value) -> Option<ResultReply> {
    let raw = v.get("result")?;
    Some(ResultReply {
        workspace_id: string(v, "workspace_id").unwrap_or_default(),
        branch: string(v, "branch")?,
        results: vec![entry(raw)?],
        warnings: warnings(v, &[raw]),
    })
}

fn merge(v: &Value) -> Option<MergeReply> {
    let raw = v.get("result")?;
    let warnings = warnings(v, &[raw]);
    let follow_up = v
        .get("follow_up")
        .filter(|f| f.is_object())
        .map(|f| FollowUp {
            archived: f.get("archived").and_then(Value::as_bool).unwrap_or(false),
            removed: f.get("removed").and_then(Value::as_bool).unwrap_or(false),
            error: f
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    Some(MergeReply {
        workspace_id: string(v, "workspace_id").unwrap_or_default(),
        workspace_branch: string(v, "workspace_branch").unwrap_or_default(),
        outcome: string(v, "outcome")?,
        commit: string(v, "commit"),
        branch: string(v, "branch"),
        published: v.get("published").and_then(Value::as_bool).unwrap_or(false),
        result: entry(raw)?,
        changed_paths: changed_paths(v),
        warnings,
        follow_up,
        collection: string(v, "collection"),
    })
}

/// Groups the entries of a collection report (design D1, D2). `None` when
/// there is no list of entries, or an entry has no `workspace_id` or an
/// action the app does not know: the reply stays JSON.
fn gc(v: &Value) -> Option<GcReply> {
    let raw = v.get("entries")?.as_array()?;
    let mut removed = Vec::new();
    let mut reconciled = Vec::new();
    let mut pruned = Vec::new();
    let mut kept: Vec<(Option<String>, Vec<GcEntry>)> = Vec::new();
    for e in raw {
        let entry = GcEntry {
            workspace_id: string(e, "workspace_id")?,
            lifecycle_before: string(e, "lifecycle_before").unwrap_or_default(),
            lifecycle_after: string(e, "lifecycle_after").unwrap_or_default(),
            detail: string(e, "detail").filter(|d| !d.is_empty()),
            retained_refs: strings(e, "retained_refs"),
            pruned_refs: strings(e, "pruned_refs"),
        };
        match e.get("action")?.as_str()? {
            "removed" => removed.push(entry),
            "reconciled" => reconciled.push(entry),
            "refs_pruned" => pruned.push(entry),
            "kept" => {
                let reason = string(e, "reason").filter(|r| !r.is_empty());
                match kept.iter_mut().find(|(r, _)| *r == reason) {
                    Some((_, entries)) => entries.push(entry),
                    None => kept.push((reason, vec![entry])),
                }
            }
            _ => return None,
        }
    }
    let (urgent, other): (Vec<_>, Vec<_>) = kept
        .into_iter()
        .partition(|(r, _)| r.as_deref().is_some_and(|r| GC_ATTENTION.contains(&r)));
    let sections = [
        (GcKind::Removed, removed),
        (GcKind::Reconciled, reconciled),
        (GcKind::RefsPruned, pruned),
    ]
    .into_iter()
    .chain(
        urgent
            .into_iter()
            .chain(other)
            .map(|(reason, entries)| (GcKind::Kept(reason), entries)),
    )
    .filter(|(_, entries)| !entries.is_empty())
    .map(|(kind, entries)| GcSection { kind, entries })
    .collect();
    Some(GcReply {
        dry_run: v.get("dry_run").and_then(Value::as_bool).unwrap_or(false),
        total: raw.len(),
        note: string(v, "note").filter(|n| !n.is_empty()),
        sections,
    })
}

/// Whether a field's value is an identifier or path, which the code face suits.
fn is_code(key: &str) -> bool {
    key == "branch"
        || key.ends_with("_branch")
        || [
            "id", "path", "commit", "head", "cwd", "ref", "refs", "source",
        ]
        .iter()
        .any(|s| key == *s || key.ends_with(&format!("_{s}")))
}

fn summary(v: &Value) -> Option<WorktreeReply> {
    let map = v.as_object()?;
    // `recover` nests the workspace under `summary`.
    let nested = map.get("summary").and_then(Value::as_object);
    let mut rows = Vec::new();
    for (key, value) in nested.into_iter().flatten().chain(map.iter()) {
        if key == "summary" || rows.iter().any(|r: &SummaryRow| r.label == humanize(key)) {
            continue;
        }
        let value = match value {
            Value::Null | Value::Object(_) => continue,
            Value::Array(items) => {
                let items: Vec<String> = items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                if items.is_empty() {
                    continue;
                }
                SummaryValue::List(items)
            }
            Value::String(s) if is_code(key) => SummaryValue::Code(s.clone()),
            Value::String(s) => SummaryValue::Text(s.clone()),
            other => SummaryValue::Text(other.to_string()),
        };
        rows.push(SummaryRow {
            label: humanize(key),
            value,
        });
    }
    (!rows.is_empty()).then_some(WorktreeReply::Summary(rows))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_workspace_error_names_the_worktree_once() {
        assert_eq!(
            tidy_workspace_error(
                "workspace 01b7-c2 was archived but not removed: workspace 01b7-c2 has \
                 unpreserved working state: untracked 1 (notes.txt)"
            ),
            "the worktree has unpreserved working state: untracked 1 (notes.txt)"
        );
        assert_eq!(tidy_workspace_error(" no owner host "), "no owner host");
        // No id after "workspace".
        assert_eq!(
            tidy_workspace_error("workspace storage error: database is locked"),
            "workspace storage error: database is locked"
        );
    }

    fn summary_json(branch: &str, lifecycle: &str) -> Value {
        json!({
            "workspace_id": format!("ws-{branch}"),
            "project": "querymt",
            "checkout_path": "/w/x",
            "branch": branch,
            "lifecycle": lifecycle,
            "baseline_mode": null,
            "baseline_commit": null,
            "owner_session_id": "0123456789abcdef",
            "parent_session_id": null,
            "parent_workspace_id": null,
            "delegation_id": null,
            "delegation_batch_id": null,
        })
    }

    fn decode(arguments: &str, value: Value) -> WorktreeReply {
        WorktreeReply::decode(arguments, &value.to_string()).expect("a JSON reply")
    }

    fn status_json(dirty: bool, uncommitted: &[&str]) -> Value {
        let mut v = summary_json("qmt/a", "ready");
        let extra = json!({
            "checkout_exists": true, "registered": true, "branch_head": "0123456789abcdef",
            "uncommitted": uncommitted, "untracked": [], "ignored": [],
            "unique_commit_count": 2, "dirty": dirty, "clean_for_removal": !dirty,
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    }

    fn entry_json(paths: Value) -> Value {
        json!({
            "baseline_commit": "aaaaaaaaaaaa", "result_commit": "0123456789abcdef",
            "result_ref": null, "captured_head": null, "verification": null,
            "captured_at": "2025-01-02T03:04:05Z", "changed_paths": paths,
        })
    }

    #[test]
    fn two_workspaces() {
        let reply = decode(
            "list",
            json!({"workspaces": [summary_json("qmt/a", "ready"), summary_json("qmt/b", "archived")]}),
        );
        let WorktreeReply::List(all) = reply else {
            panic!("not a list");
        };
        assert_eq!(
            all.iter()
                .map(|w| (w.branch.as_str(), w.lifecycle.as_str(), w.project.as_str()))
                .collect::<Vec<_>>(),
            [
                ("qmt/a", "ready", "querymt"),
                ("qmt/b", "archived", "querymt")
            ]
        );
        assert_eq!(all[0].owner_session_id.as_deref(), Some("0123456789abcdef"));
    }

    #[test]
    fn no_workspaces() {
        assert_eq!(
            decode("list", json!({"workspaces": []})),
            WorktreeReply::List(Vec::new())
        );
    }

    #[test]
    fn dirty_worktree() {
        let WorktreeReply::Status(s) = decode("status", status_json(true, &["a.rs", "b.rs"]))
        else {
            panic!("not a status");
        };
        assert!(s.dirty && !s.clean_for_removal);
        assert_eq!(s.uncommitted, ["a.rs", "b.rs"]);
        assert!(s.untracked.is_empty());
        assert_eq!(s.unique_commits, 2);
        assert_eq!(
            s.branch_head.as_deref().map(short_sha).as_deref(),
            Some("0123456")
        );
    }

    #[test]
    fn clean_worktree() {
        let WorktreeReply::Status(s) = decode("status", status_json(false, &[])) else {
            panic!("not a status");
        };
        assert!(!s.dirty && s.clean_for_removal);
    }

    #[test]
    fn result_with_changes() {
        let reply = decode(
            "result",
            json!({
                "workspace_id": "w", "checkout_path": "/w", "branch": "qmt/a",
                "results": [entry_json(json!([
                    {"path": "src/a.rs", "kind": "modified"},
                    {"path": "src/b.rs", "kind": "added"}]))],
                "baseline_includes_uncommitted_edits": false,
                "live_head": null, "dirty": false,
            }),
        );
        let WorktreeReply::Result(r) = reply else {
            panic!("not a result");
        };
        assert_eq!(r.results.len(), 1);
        let e = &r.results[0];
        assert_eq!(
            e.commit.as_deref().map(short_sha).as_deref(),
            Some("0123456")
        );
        assert_eq!(
            e.changed_paths,
            [
                ChangedPath {
                    path: "src/a.rs".into(),
                    kind: "modified".into()
                },
                ChangedPath {
                    path: "src/b.rs".into(),
                    kind: "added".into()
                },
            ]
        );
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn integration_warning() {
        let reply = decode(
            "publish",
            json!({
                "workspace_id": "w", "checkout_path": "/w", "branch": "qmt/a",
                "baseline_includes_uncommitted_edits": true,
                "integration_warning": "Merge the private branch with care.",
                "result": entry_json(json!([])),
            }),
        );
        let WorktreeReply::Publish(p) = reply else {
            panic!("not a publish");
        };
        assert_eq!(p.warnings[0], "Merge the private branch with care.");
        assert_eq!(p.warnings.len(), 2);
    }

    #[test]
    fn merge_outcome() {
        let reply = decode(
            "merge",
            json!({
                "workspace_id": "w", "workspace_branch": "qmt/a", "outcome": "merged",
                "commit": "0123456789abcdef", "changed_paths": [],
                "result": entry_json(json!([])), "published": true, "ignored_files": [],
            }),
        );
        let WorktreeReply::Merge(m) = reply else {
            panic!("not a merge");
        };
        assert_eq!(m.outcome, "merged");
        assert_eq!(
            m.commit.as_deref().map(short_sha).as_deref(),
            Some("0123456")
        );
        assert_eq!(m.follow_up, None);
        assert_eq!(m.collection, None);
    }

    #[test]
    fn merge_reply_carries_the_collection_line() {
        let line = "Collection: 1 removed, 0 reconciled, 0 refs pruned, 0 kept.";
        let WorktreeReply::Merge(m) = decode(
            "merge",
            json!({
                "workspace_id": "w", "workspace_branch": "qmt/a", "outcome": "merged",
                "commit": "0123456789abcdef", "changed_paths": [],
                "result": entry_json(json!([])), "published": false,
                "collection": line,
            }),
        ) else {
            panic!("not a merge");
        };
        assert_eq!(m.collection.as_deref(), Some(line));
    }

    // An entry without a result commit still names its baseline.
    #[test]
    fn baseline_without_a_result_commit() {
        let mut raw = entry_json(json!([]));
        raw["result_commit"] = Value::Null;
        let WorktreeReply::Publish(p) = decode(
            "publish",
            json!({"workspace_id": "w", "branch": "qmt/a", "result": raw}),
        ) else {
            panic!("not a publish");
        };
        let e = &p.results[0];
        assert_eq!(e.commit, None);
        assert_eq!(e.baseline.as_deref(), Some("aaaaaaaaaaaa"));
    }

    // Archived, then removal refused: both are kept, apart from the outcome
    // and from the warnings.
    #[test]
    fn merge_archived_but_not_removed() {
        let reply = decode(
            "merge",
            json!({
                "workspace_id": "w", "workspace_branch": "qmt/a", "outcome": "merged",
                "commit": "0123456789abcdef", "changed_paths": [],
                "result": entry_json(json!([])), "published": false,
                "follow_up": {
                    "archived": true, "removed": false,
                    "error": {"code": "dirty", "message": "The checkout has edits."},
                },
            }),
        );
        let WorktreeReply::Merge(m) = reply else {
            panic!("not a merge");
        };
        assert_eq!(
            m.follow_up,
            Some(FollowUp {
                archived: true,
                removed: false,
                error: Some("The checkout has edits.".into()),
            })
        );
        assert!(m.warnings.is_empty());
    }

    #[test]
    fn remove_reply() {
        let reply = decode(
            "remove",
            json!({
                "workspace_id": "w", "checkout_removed": true, "removed_branch": "qmt/a",
                "branch_moved_during_removal": null, "retained_refs": [],
            }),
        );
        let WorktreeReply::Summary(rows) = reply else {
            panic!("not a summary");
        };
        let find = |l: &str| rows.iter().find(|r| r.label == l).map(|r| r.value.clone());
        assert_eq!(
            find("Checkout removed"),
            Some(SummaryValue::Text("true".into()))
        );
        assert_eq!(
            find("Removed branch"),
            Some(SummaryValue::Code("qmt/a".into()))
        );
        assert_eq!(find("Workspace id"), Some(SummaryValue::Code("w".into())));
        assert_eq!(find("Retained refs"), None);
    }

    fn gc_entry(id: &str, action: &str, reason: Option<&str>) -> Value {
        let mut e = json!({
            "workspace_id": id, "branch": format!("qmt/workspace/{id}"),
            "lifecycle_before": "ready", "lifecycle_after": "ready", "action": action,
        });
        if let Some(reason) = reason {
            e["reason"] = json!(reason);
        }
        e
    }

    fn gc_report(dry_run: bool, entries: Vec<Value>) -> Value {
        json!({ "repository": "/r/.git", "dry_run": dry_run, "entries": entries })
    }

    fn gc(arguments: &str, value: Value) -> GcReply {
        let WorktreeReply::Gc(reply) = decode(arguments, value) else {
            panic!("not a gc report");
        };
        *reply
    }

    fn ids(section: &GcSection) -> Vec<&str> {
        section
            .entries
            .iter()
            .map(|e| e.workspace_id.as_str())
            .collect()
    }

    // desktop-worktree-replies / Collected worktrees by outcome
    #[test]
    fn collected_worktrees_by_outcome() {
        let mut removed = gc_entry("ws-a", "removed", None);
        removed["retained_refs"] = json!(["refs/qmt/baselines/ws-a", "qmt/workspace/ws-a"]);
        let mut pruned = gc_entry("ws-d", "refs_pruned", None);
        pruned["pruned_refs"] = json!(["refs/qmt/results/ws-d/abc"]);
        // Out of order: the sections are not.
        let report = gc_report(
            false,
            vec![
                pruned,
                gc_entry("ws-c", "reconciled", None),
                removed,
                gc_entry("ws-b", "removed", None),
            ],
        );
        for arguments in ["gc", "gc --dry-run"] {
            let reply = gc(arguments, report.clone());
            assert_eq!(reply.total, 4);
            assert!(!reply.dry_run);
            assert_eq!(
                reply
                    .sections
                    .iter()
                    .map(|s| (s.title(), s.entries.len()))
                    .collect::<Vec<_>>(),
                [
                    ("Removed".to_string(), 2),
                    ("Checkout missing".to_string(), 1),
                    ("Refs expired".to_string(), 1)
                ]
            );
            assert_eq!(ids(&reply.sections[0]), ["ws-a", "ws-b"]);
            assert_eq!(reply.sections[0].entries[0].retained_refs.len(), 2);
            assert_eq!(
                reply.sections[2].entries[0].pruned_refs,
                ["refs/qmt/results/ws-d/abc"]
            );
        }
    }

    // desktop-worktree-replies / Collected worktrees by outcome
    #[test]
    fn collection_headline() {
        let report = gc_report(
            false,
            vec![
                gc_entry("a", "removed", None),
                gc_entry("b", "removed", None),
                gc_entry("c", "reconciled", None),
                gc_entry("d", "refs_pruned", None),
            ],
        );
        assert_eq!(
            gc("gc", report).headline(),
            "Removed 2 \u{b7} reconciled 1 \u{b7} expired refs of 1"
        );
        let report = gc_report(
            false,
            vec![
                gc_entry("a", "refs_pruned", None),
                gc_entry("b", "kept", Some("not_integrated")),
            ],
        );
        assert_eq!(
            gc("gc", report).headline(),
            "Expired refs of 1 \u{b7} kept 1"
        );
        assert_eq!(
            gc("gc", gc_report(false, Vec::new())).headline(),
            "Nothing to collect"
        );
    }

    // desktop-worktree-replies / Dry run report
    #[test]
    fn dry_run_report() {
        let mut archived = gc_entry("ws-b", "kept", Some("workspace_not_archived"));
        archived["lifecycle_after"] = json!("archived");
        let mut report = gc_report(true, vec![gc_entry("ws-a", "removed", None), archived]);
        report["note"] = json!("dry run: nothing was changed.");
        let reply = gc("gc --dry-run", report.clone());
        assert!(reply.dry_run);
        assert_eq!(reply.headline(), "Would remove 1 \u{b7} keep 1");
        assert_eq!(reply.note.as_deref(), Some("dry run: nothing was changed."));
        let kept = &reply.sections[1].entries[0];
        assert_eq!(kept.archived_text(true), Some("would be archived"));
        // Worded as what happens for a collection.
        assert_eq!(kept.archived_text(false), Some("now archived"));
        assert_eq!(
            gc("gc", gc_report(true, vec![gc_entry("a", "kept", None)])).headline(),
            "Would keep 1"
        );
        assert_eq!(
            gc(
                "gc --dry-run",
                gc_report(
                    true,
                    vec![
                        gc_entry("a", "reconciled", None),
                        gc_entry("b", "refs_pruned", None)
                    ]
                )
            )
            .headline(),
            "Would reconcile 1 \u{b7} expire refs of 1"
        );
    }

    // desktop-worktree-replies / Kept but archived
    #[test]
    fn kept_but_archived() {
        let mut entry = gc_entry("ws-a", "kept", Some("refused"));
        entry["lifecycle_after"] = json!("archived");
        entry["detail"] = json!("workspace ws-a has unpreserved working state");
        let reply = gc("gc", gc_report(false, vec![entry]));
        let kept = &reply.sections[0].entries[0];
        assert_eq!(kept.archived_text(reply.dry_run), Some("now archived"));
        assert_eq!(
            kept.detail.as_deref(),
            Some("workspace ws-a has unpreserved working state")
        );
        assert_eq!(
            kept.detail_text().as_deref(),
            Some("the worktree has unpreserved working state")
        );
        // A refusal without a reason of its own starts with its code.
        let mut entry = gc_entry("ws-a", "kept", Some("refused"));
        entry["detail"] = json!(
            "removal_refused: workspace ws-a was archived but not removed: git command timed out"
        );
        let reply = gc("gc", gc_report(false, vec![entry]));
        assert_eq!(
            reply.sections[0].entries[0].detail_text().as_deref(),
            Some("removal_refused: git command timed out")
        );
        // Already archived before: nothing changed.
        let mut entry = gc_entry("ws-b", "kept", Some("not_integrated"));
        entry["lifecycle_before"] = json!("archived");
        entry["lifecycle_after"] = json!("archived");
        let reply = gc("gc", gc_report(false, vec![entry]));
        assert_eq!(reply.sections[0].entries[0].archived_text(false), None);
    }

    // desktop-worktree-replies / Kept worktrees by reason
    #[test]
    fn kept_worktrees_by_reason() {
        let mut check = gc_entry("ws-c", "kept", Some("check_failed"));
        check["detail"] = json!("could not read the branch");
        let report = gc_report(
            false,
            vec![
                gc_entry("ws-a", "kept", Some("not_integrated")),
                gc_entry("ws-b", "kept", Some("not_integrated")),
                check,
                gc_entry("ws-d", "kept", Some("owner_active")),
                gc_entry("ws-e", "removed", None),
            ],
        );
        let reply = gc("gc", report);
        assert_eq!(
            reply
                .sections
                .iter()
                .map(|s| (s.title(), s.entries.len(), s.attention()))
                .collect::<Vec<_>>(),
            [
                ("Removed".to_string(), 1, false),
                ("Kept: check failed".to_string(), 1, true),
                ("Kept: not integrated".to_string(), 2, false),
                ("Kept: owner active".to_string(), 1, false),
            ]
        );
        assert_eq!(
            reply.sections[1].entries[0].detail.as_deref(),
            Some("could not read the branch")
        );
    }

    // desktop-worktree-replies / Unknown reason for keeping
    #[test]
    fn unknown_reason_for_keeping() {
        let report = gc_report(
            false,
            vec![
                gc_entry("ws-a", "kept", Some("on_hold")),
                gc_entry("ws-b", "kept", None),
            ],
        );
        let reply = gc("gc", report);
        assert_eq!(
            reply.sections.iter().map(|s| s.title()).collect::<Vec<_>>(),
            ["Kept: on hold", "Kept"]
        );
        assert!(!reply.sections[0].attention() && !reply.sections[1].attention());
    }

    // desktop-worktree-replies / Unknown collection action
    #[test]
    fn unknown_collection_action() {
        let report = gc_report(
            false,
            vec![
                gc_entry("ws-a", "removed", None),
                gc_entry("ws-b", "quarantined", None),
            ],
        );
        assert_eq!(decode("gc", report.clone()), WorktreeReply::Json(report));
        // No list of entries.
        let report = json!({ "repository": "/r/.git", "dry_run": false });
        assert_eq!(decode("gc", report.clone()), WorktreeReply::Json(report));
        // An entry without a workspace id, or without an action.
        let mut nameless = gc_entry("x", "removed", None);
        nameless.as_object_mut().unwrap().remove("workspace_id");
        let report = gc_report(false, vec![nameless]);
        assert_eq!(decode("gc", report.clone()), WorktreeReply::Json(report));
        let mut actionless = gc_entry("x", "removed", None);
        actionless.as_object_mut().unwrap().remove("action");
        let report = gc_report(false, vec![actionless]);
        assert_eq!(decode("gc", report.clone()), WorktreeReply::Json(report));
    }

    #[test]
    fn unknown_subcommand_reply() {
        assert_eq!(
            decode("frobnicate", json!({"x": 1})),
            WorktreeReply::Json(json!({"x": 1}))
        );
        // A known command whose reply lacks the fields of its card.
        assert!(matches!(
            decode("list", json!({"worktrees": []})),
            WorktreeReply::Json(_)
        ));
        assert!(matches!(
            decode("status", json!({"dirty": true})),
            WorktreeReply::Json(_)
        ));
        // Not JSON: no card, shown as text.
        assert_eq!(WorktreeReply::decode("list", "Owner is busy."), None);
        assert_eq!(WorktreeReply::decode("list", "42"), None);
    }
}

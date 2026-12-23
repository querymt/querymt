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

/// The first seven characters of a commit id.
pub fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// A workspace error as a sentence about "the worktree": the agent nests
/// the failed step and repeats the workspace id ("workspace <id> was
/// archived but not removed: workspace <id> has …"), which the card already
/// says.
pub fn tidy_workspace_error(err: &str) -> String {
    let mut text = err.trim();
    while let Some(rest) = text.strip_prefix("workspace ")
        && let Some((_, tail)) = rest.split_once(' ')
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

    // The reply of `/worktree gc` has no card of its own: the generic JSON
    // view shows it, so every entry, its reason and detail, and the note must
    // survive decoding. Shaped as `WorktreeGcReport` serializes (optional
    // fields only when present).
    #[test]
    fn gc_reply_lists_workspaces() {
        let report = json!({
            "repository": "/r/.git",
            "dry_run": true,
            "entries": [
                {
                    "workspace_id": "ws-a", "branch": "qmt/workspace/ws-a",
                    "lifecycle_before": "ready", "lifecycle_after": "removed",
                    "action": "removed",
                    "retained_refs": ["refs/qmt/baselines/ws-a", "qmt/workspace/ws-a"],
                },
                {
                    "workspace_id": "ws-b", "branch": "qmt/workspace/ws-b",
                    "lifecycle_before": "ready", "lifecycle_after": "ready",
                    "action": "kept", "reason": "not_integrated",
                    "detail": "the latest result abc is not on the source branch",
                },
                {
                    "workspace_id": "ws-c", "branch": "qmt/workspace/ws-c",
                    "lifecycle_before": "removed", "lifecycle_after": "removed",
                    "action": "refs_pruned",
                    "pruned_refs": ["refs/qmt/results/ws-c/abc"],
                },
            ],
            "note": "dry run: nothing was changed.",
        });
        for arguments in ["gc", "gc --dry-run"] {
            let WorktreeReply::Json(shown) = decode(arguments, report.clone()) else {
                panic!("a gc reply is shown as JSON");
            };
            assert_eq!(shown, report);
            let entries = shown["entries"].as_array().expect("entries");
            assert_eq!(entries.len(), 3);
            assert_eq!(entries[1]["reason"], "not_integrated");
            assert!(entries[1]["detail"].is_string());
            assert_eq!(entries[2]["action"], "refs_pruned");
            assert!(shown["note"].is_string());
        }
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

//! `accept_delegation_result`: the orchestrator integrates a delegate's
//! reviewed result into its checkout. Its arguments name a delegation and the
//! result commit; its result is text written by one function of the agent
//! (`describe` in `agent-services` `accept_delegation_result.rs`), read here
//! into an outcome; its approval request carries the review of what it would
//! integrate (`_meta.querymt.acceptReview`). UI-free.

use serde_json::Value;

use super::worktree_reply::{ChangedPath, FollowUp, short_sha};

/// The tool's name.
pub const TOOL: &str = "accept_delegation_result";

/// `_meta.querymt` key of the permission request's review.
const REVIEW_META_KEY: &str = "acceptReview";

/// What the call asks: accept this result of this delegation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AcceptArgs {
    pub delegation_id: String,
    /// As the model wrote it: a full id or a prefix of at least 7 digits.
    pub result_commit: String,
}

impl AcceptArgs {
    pub fn of(input: &Value) -> Option<Self> {
        let text = |key: &str| {
            input
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Some(Self {
            delegation_id: text("delegation_id")?,
            result_commit: text("result_commit")?,
        })
    }

    /// The result commit's first seven characters.
    pub fn short_commit(&self) -> String {
        short_sha(&self.result_commit)
    }
}

/// How the acceptance ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A new commit on the checkout's branch.
    Integrated {
        commit: String,
        branch: String,
        parent: String,
    },
    /// The result was integrated before, as `commit`.
    AlreadyIntegrated { commit: String },
    /// The branch already holds the whole delta, or there is none.
    NoChanges,
    /// Earlier integrated work overlaps these paths; nothing changed.
    Conflicted { paths: Vec<String> },
    /// Refused before anything changed (`code` as the agent names it).
    Refused {
        code: String,
        message: String,
        paths: Vec<String>,
    },
}

/// The result of an acceptance, read from its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptView {
    pub outcome: Outcome,
    /// The paths the new commit changed (integrated only).
    pub changed: Vec<ChangedPath>,
    /// What became of the delegate's worktree, when the agent says.
    pub worktree: Option<FollowUp>,
}

impl AcceptView {
    /// The text as the agent writes it, `None` when it is not one of its
    /// shapes (another version of the agent): the generic card shows it.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let body = text.strip_prefix("ACTION NEEDED: ").unwrap_or(text);
        let mut lines = body.lines();
        let first = lines.next()?;
        let rest: Vec<&str> = lines.collect();
        let mut changed = Vec::new();
        let mut worktree = None;
        // A refusal's message runs on when a hook printed several lines:
        // the lines that are neither a changed path nor the worktree's are
        // its text.
        let refusal = first.starts_with("Refused (");
        let mut said = vec![first];
        for line in &rest {
            if let Some(path) = line.strip_prefix("  ").and_then(changed_path) {
                changed.push(path);
            } else if let Some(follow) = retired(line) {
                worktree = Some(follow);
            } else if refusal {
                said.push(line);
            }
        }
        Some(Self {
            outcome: outcome(&said.join("\n"))?,
            changed,
            worktree,
        })
    }

    /// The outcome asks for the orchestrator's (and the user's) attention:
    /// nothing was integrated.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.outcome,
            Outcome::NoChanges | Outcome::Conflicted { .. } | Outcome::Refused { .. }
        )
    }

    /// What the row says of the outcome, after the commit it names.
    pub fn row_note(&self) -> String {
        match &self.outcome {
            Outcome::Integrated { .. } => {
                let n = self.changed.len();
                format!("{n} {}", if n == 1 { "file" } else { "files" })
            }
            Outcome::AlreadyIntegrated { commit } => format!("already in {}", short_sha(commit)),
            Outcome::NoChanges => "nothing to accept".into(),
            Outcome::Conflicted { .. } => "conflict".into(),
            Outcome::Refused { .. } => "refused".into(),
        }
    }

    /// One line under the collapsed row of an outcome that integrated
    /// nothing for a reason worth reading.
    pub fn reason(&self) -> Option<String> {
        match &self.outcome {
            Outcome::Conflicted { paths } => Some(format!(
                "overlaps edits on the branch in {}",
                paths.join(", ")
            )),
            // One line under the row: the card has the whole message.
            Outcome::Refused { code, message, .. } => Some(format!(
                "{code}: {}",
                message.lines().next().unwrap_or_default()
            )),
            _ => None,
        }
    }
}

/// The outcome its first line states.
fn outcome(first: &str) -> Option<Outcome> {
    if let Some(tail) = first.strip_prefix("Integrated: commit ") {
        let (commit, tail) = tail.split_once(" was created on branch `")?;
        let (branch, tail) = tail.split_once("` (parent ")?;
        let (parent, _) = tail.split_once(')')?;
        return Some(Outcome::Integrated {
            commit: commit.to_owned(),
            branch: branch.to_owned(),
            parent: parent.to_owned(),
        });
    }
    if let Some(tail) = first.strip_prefix("Already integrated earlier as commit ") {
        let (commit, _) = tail.split_once(';')?;
        return Some(Outcome::AlreadyIntegrated {
            commit: commit.to_owned(),
        });
    }
    if first.starts_with("Nothing to integrate:") {
        return Some(Outcome::NoChanges);
    }
    if let Some(tail) =
        first.strip_prefix("Conflict: the result overlaps edits already on the current branch in: ")
    {
        let (paths, _) = tail.split_once(". Nothing was changed.")?;
        return Some(Outcome::Conflicted { paths: list(paths) });
    }
    let tail = first.strip_prefix("Refused (")?;
    let (code, tail) = tail.split_once("): ")?;
    let (message, paths) = match tail.rfind(" Paths: ") {
        Some(at) => {
            let paths = &tail[at + " Paths: ".len()..];
            let paths = paths.split_once(". Nothing").map_or(paths, |(p, _)| p);
            (&tail[..at], list(paths))
        }
        None => (
            tail.rfind(" Nothing was").map_or(tail, |at| &tail[..at]),
            Vec::new(),
        ),
    };
    Some(Outcome::Refused {
        code: code.to_owned(),
        message: message.trim().to_owned(),
        paths,
    })
}

/// `path (kind)`.
fn changed_path(line: &str) -> Option<ChangedPath> {
    let (path, kind) = line.rsplit_once(" (")?;
    let kind = kind.strip_suffix(')')?;
    (!path.trim().is_empty() && !kind.is_empty() && !kind.contains(' ')).then(|| ChangedPath {
        path: path.trim().to_owned(),
        kind: kind.to_owned(),
    })
}

fn list(paths: &str) -> Vec<String> {
    paths
        .split(", ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The agent's sentence about the delegate's worktree after an acceptance
/// (`RetireOutcome`'s display in `agent-services` `worktree/ops.rs`).
fn retired(line: &str) -> Option<FollowUp> {
    let tail = line.strip_prefix("The worktree was ")?;
    let follow = |archived, removed, error: Option<&str>| FollowUp {
        archived,
        removed,
        error: error.map(str::to_owned),
    };
    if tail.starts_with("removed") {
        return Some(follow(true, true, None));
    }
    if let Some(reason) = tail.strip_prefix("archived but not removed: ") {
        let reason = reason.split_once(". Remove it").map_or(reason, |(r, _)| r);
        return Some(follow(true, false, Some(reason)));
    }
    if tail.starts_with("archived") {
        return Some(follow(true, false, None));
    }
    let reason = tail.strip_prefix("kept: ")?;
    Some(follow(false, false, Some(reason.trim_end_matches('.'))))
}

/// An approval request for an acceptance: its arguments and, when the agent
/// sends it, what the acceptance would integrate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptAsk {
    pub args: AcceptArgs,
    /// The full id of the result the request names, when reviewed.
    pub result_commit: Option<String>,
    /// What it would change; empty without a review.
    pub changed: Vec<ChangedPath>,
    /// The agent sent a review (an empty one changes nothing).
    pub reviewed: bool,
}

impl AcceptAsk {
    /// From a `session/request_permission`'s `toolCall` and its `_meta`.
    pub fn of(tool: &Value, meta: Option<&Value>) -> Option<Self> {
        let title = tool
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let name = title.trim().strip_prefix("Run ").unwrap_or(title.trim());
        if name != TOOL {
            return None;
        }
        let args = AcceptArgs::of(tool.get("rawInput")?)?;
        let review = meta.and_then(|m| m.get(REVIEW_META_KEY));
        let changed = review
            .and_then(|r| r.get("changedPaths"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| {
                Some(ChangedPath {
                    path: c.get("path")?.as_str()?.to_owned(),
                    kind: c.get("kind")?.as_str()?.to_owned(),
                })
            })
            .collect();
        Some(Self {
            result_commit: review
                .and_then(|r| r.get("resultCommit"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            reviewed: review.is_some(),
            changed,
            args,
        })
    }
}

/// A delegation of the session, as its child session reports it: the key
/// that joins an acceptance to the delegation it accepts.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DelegationRef {
    /// The delegate agent.
    pub agent: Option<String>,
    pub objective: Option<String>,
    pub child_session: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn integrated_text_reads_as_its_commit_paths_and_worktree() {
        let text = "Integrated: commit 8c2d41a9e0 was created on branch `feat/search-cache` \
                    (parent 9ab12cd3f1). The repository's pre-commit, prepare-commit-msg and \
                    commit-msg hooks ran natively and could not be bypassed.\nChanged paths:\n  \
                    src/cache.rs (added)\n  docs/a (draft).md (modified)\n\
                    The worktree was removed (retained refs: refs/qmt/results/x).";
        let view = AcceptView::parse(text).expect("integrated");
        assert_eq!(
            view.outcome,
            Outcome::Integrated {
                commit: "8c2d41a9e0".into(),
                branch: "feat/search-cache".into(),
                parent: "9ab12cd3f1".into(),
            }
        );
        let paths: Vec<_> = view.changed.iter().map(|c| (&*c.path, &*c.kind)).collect();
        assert_eq!(
            paths,
            [("src/cache.rs", "added"), ("docs/a (draft).md", "modified")]
        );
        assert_eq!(
            view.worktree,
            Some(FollowUp {
                archived: true,
                removed: true,
                error: None
            })
        );
        assert!(!view.needs_attention());
        assert_eq!(view.row_note(), "2 files");
    }

    #[test]
    fn the_other_outcomes_read_as_what_they_say() {
        let already = AcceptView::parse(
            "Already integrated earlier as commit 8c2d41a9e0; nothing was changed.\n\
             The worktree was kept: no owner host.",
        )
        .unwrap();
        assert_eq!(already.row_note(), "already in 8c2d41a");
        assert_eq!(
            already.worktree.unwrap().error.as_deref(),
            Some("no owner host")
        );

        let none = AcceptView::parse(
            "ACTION NEEDED: Nothing to integrate: the current branch already contains this \
             result's whole delta, or the delegate made no changes. Nothing was changed.",
        )
        .unwrap();
        assert_eq!(none.outcome, Outcome::NoChanges);
        assert!(none.needs_attention());

        let conflict = AcceptView::parse(
            "ACTION NEEDED: Conflict: the result overlaps edits already on the current branch \
             in: src/index.rs, src/query.rs. Nothing was changed. Resolve by delegating a new \
             task based on the current state that re-does the conflicting part; do not patch \
             the checkout by hand.",
        )
        .unwrap();
        assert_eq!(
            conflict.reason().as_deref(),
            Some("overlaps edits on the branch in src/index.rs, src/query.rs")
        );

        let refused = AcceptView::parse(
            "ACTION NEEDED: Refused (touches_local_changes): local edits block it. Paths: \
             a.txt, b.txt. Nothing was changed.",
        )
        .unwrap();
        assert_eq!(
            refused.outcome,
            Outcome::Refused {
                code: "touches_local_changes".into(),
                message: "local edits block it.".into(),
                paths: vec!["a.txt".into(), "b.txt".into()],
            }
        );
        let bare = AcceptView::parse(
            "ACTION NEEDED: Refused (signing_unsupported): commit.gpgSign is enabled. Nothing \
             was changed.",
        )
        .unwrap();
        assert_eq!(
            bare.reason().as_deref(),
            Some("signing_unsupported: commit.gpgSign is enabled.")
        );

        assert_eq!(AcceptView::parse("integration failed: boom"), None);
    }

    #[test]
    fn a_hook_refusal_keeps_every_line_of_its_output() {
        let view = AcceptView::parse(
            "ACTION NEEDED: Refused (commit_rejected): the pre-commit hook exit status: 1: \
             fmt check failed\nsrc/cache.rs needs formatting Nothing was changed.",
        )
        .expect("a refusal");
        assert_eq!(
            view.outcome,
            Outcome::Refused {
                code: "commit_rejected".into(),
                message: "the pre-commit hook exit status: 1: fmt check failed\n\
                          src/cache.rs needs formatting"
                    .into(),
                paths: Vec::new(),
            }
        );
        assert!(view.changed.is_empty() && view.worktree.is_none());
        // Its row says the first line; the card shows them all.
        assert_eq!(
            view.reason().as_deref(),
            Some("commit_rejected: the pre-commit hook exit status: 1: fmt check failed")
        );
    }

    #[test]
    fn an_approval_request_names_the_result_and_what_it_changes() {
        let tool = json!({ "title": "Run accept_delegation_result", "kind": "edit",
            "rawInput": { "delegation_id": "d1", "result_commit": "4f1c9e2" } });
        let meta = json!({ "interaction_id": "i", "acceptReview": {
            "resultCommit": "4f1c9e27d0",
            "changedPaths": [{ "path": "src/cache.rs", "kind": "added" }] } });
        let ask = AcceptAsk::of(&tool, Some(&meta)).expect("an acceptance");
        assert_eq!(ask.args.delegation_id, "d1");
        assert_eq!(ask.result_commit.as_deref(), Some("4f1c9e27d0"));
        assert_eq!(ask.changed[0].path, "src/cache.rs");
        assert!(ask.reviewed);
        // An agent that sends no review: the arguments only.
        let bare = AcceptAsk::of(&tool, None).unwrap();
        assert!(!bare.reviewed && bare.changed.is_empty());
        let other = json!({ "title": "Run shell", "rawInput": { "command": "ls" } });
        assert_eq!(AcceptAsk::of(&other, Some(&meta)), None);
    }
}

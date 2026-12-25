use super::super::*;

#[derive(Clone, Debug, Default)]
pub struct SessionSummary {
    pub agent_id: String,
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: String,
    /// `runtimeStatus.phase`; `unknown` when the agent could not observe it.
    pub phase: String,
    pub root: bool,
    /// Neither resolved nor archived (also when the agent reports no lifecycle).
    pub open: bool,
    pub resolved: bool,
    pub archived: bool,
    /// The agent reported resolved/archived state; without it the session
    /// belongs to no lifecycle view but All.
    pub lifecycle_known: bool,
    pub pinned: bool,
    pub messages: u64,
    /// The last turn finished with an error.
    pub has_errors: bool,
    pub parent: Option<String>,
    /// `user`, `delegation`, `worktree`, …
    pub fork_origin: Option<String>,
    pub fork_count: u64,
    pub has_children: bool,
    pub worktree: Option<Worktree>,
    pub remote: Option<RemoteOwner>,
    /// The owner node answers, but the agent is not attached to the session,
    /// so its status is unknown until it is opened.
    pub not_attached: bool,
    /// `items` plans from `_meta["querymt/plans"]`, kept current by
    /// `querymt/session/plansChanged`. Empty for agents that send none.
    pub plans: Vec<ListedPlan>,
}

/// Managed Git worktree a session runs in (`_meta.querymt.workspace`).
#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub struct Worktree {
    pub branch: Option<String>,
    pub checkout_path: Option<String>,
    /// The project the worktree was created from; sessions group under it.
    pub source_cwd: Option<String>,
    pub baseline_mode: Option<String>,
    /// `ready` when usable; otherwise e.g. `failed`, `archived`.
    pub lifecycle: Option<String>,
    pub handed_off_to: Option<String>,
    /// Session that owns the checkout now (the successor after a handoff).
    pub owner_session_id: Option<String>,
}

impl Worktree {
    /// `_meta.querymt.sessionWorkspace` of a `session/load` response.
    pub fn of_load(response: &Value) -> Option<Self> {
        let workspace = response.pointer("/_meta/querymt/sessionWorkspace")?;
        let text = |key: &str| Some(workspace.get(key)?.as_str()?.to_owned());
        Some(Self {
            branch: text("branch"),
            checkout_path: text("checkoutPath"),
            baseline_mode: text("baseline"),
            ..Self::default()
        })
    }

    pub fn usable(&self) -> bool {
        self.lifecycle.as_deref().is_none_or(|l| l == "ready")
    }
}

/// A session owned by another mesh node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteOwner {
    pub node_id: String,
    pub label: Option<String>,
    pub connected: bool,
}

impl RemoteOwner {
    pub fn name(&self) -> String {
        self.label
            .clone()
            .filter(|l| crate::util::known_name(l).is_some())
            .unwrap_or_else(|| crate::util::short_peer(&self.node_id))
    }
}

impl SessionSummary {
    pub fn running(&self) -> bool {
        ACTIVE_PHASES.contains(&self.phase.as_str())
    }

    /// A session of the user's own: a root one, or one the user made from
    /// another (a fork, a session in a new worktree). Delegates are not.
    pub fn users_own(&self) -> bool {
        self.root || matches!(self.fork_origin.as_deref(), Some("user" | "worktree"))
    }

    /// The agent could not report whether the session is running.
    pub fn status_unknown(&self) -> bool {
        matches!(self.phase.as_str(), "" | "unknown")
    }

    /// Workspace the session is listed under: a worktree session belongs to
    /// the project it was created from, not its checkout.
    pub fn group_cwd(&self) -> &str {
        self.worktree
            .as_ref()
            .and_then(|w| w.source_cwd.as_deref())
            .filter(|c| !c.is_empty())
            .unwrap_or(&self.cwd)
    }

    /// Parse one `session/list` entry.
    pub fn from_list_entry(agent_id: &str, s: &Value) -> Self {
        let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_string();
        let opt = |v: Option<&Value>| {
            v.and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let meta = s.get("_meta");
        let m = |k: &str| meta.and_then(|m| m.get(k));
        let p = |k: &str| meta.and_then(|m| m.pointer(k));
        let lifecycle = p("/querymt/lifecycle").filter(|l| {
            l.get("resolved").is_some_and(Value::is_boolean)
                && l.get("archived").is_some_and(Value::is_boolean)
        });
        let flag = |k: &str| {
            lifecycle
                .and_then(|l| l.get(k))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let (resolved, archived) = (flag("resolved"), flag("archived"));
        let phase = if p("/runtimeStatus/observation/availability").and_then(Value::as_str)
            == Some("unavailable")
        {
            "unknown".to_string()
        } else {
            text(p("/runtimeStatus/phase"))
        };
        let parent = opt(m("parentSessionId"));
        let worktree = p("/querymt/workspace")
            .filter(|w| w.get("workspaceId").is_some_and(|v| v.as_str().is_some()))
            .map(|w| Worktree {
                branch: opt(w.get("branch")),
                checkout_path: opt(w.get("checkoutPath")),
                source_cwd: opt(w.get("sourceCwd")),
                baseline_mode: opt(w.get("baselineMode")),
                lifecycle: opt(w.get("lifecycle")),
                handed_off_to: opt(w.get("handedOffTo")),
                owner_session_id: opt(w.get("ownerSessionId")),
            });
        let remote = (text(m("location")) == "remote")
            .then(|| opt(m("nodeId")))
            .flatten()
            .map(|node_id| RemoteOwner {
                node_id,
                label: opt(m("nodeLabel")),
                connected: text(m("connectionState")) != "disconnected",
            });
        // `available`: the owner listed the session just now. The reasons are
        // the agent's for a session it has no bookmark of, and for one it has
        // no attachment to; others (a timeout) say nothing about that.
        let not_attached = remote.is_some()
            && text(m("connectionState")) == "available"
            && matches!(
                p("/runtimeStatus/observation/reason").and_then(Value::as_str),
                Some("session_not_found" | "owner_unavailable")
            );
        Self {
            agent_id: agent_id.to_string(),
            id: text(s.get("sessionId")),
            cwd: text(s.get("cwd")),
            title: text(s.get("title")),
            updated_at: text(s.get("updatedAt")),
            phase,
            root: parent.is_none(),
            open: !resolved && !archived,
            resolved,
            archived,
            lifecycle_known: lifecycle.is_some(),
            pinned: p("/querymt/pin/pinned").and_then(Value::as_bool) == Some(true),
            messages: m("messageCount").and_then(Value::as_u64).unwrap_or(0),
            has_errors: m("hasErrors").and_then(Value::as_bool) == Some(true),
            parent,
            fork_origin: opt(m("forkOrigin")),
            fork_count: m("forkCount").and_then(Value::as_u64).unwrap_or(0),
            has_children: m("hasChildren").and_then(Value::as_bool) == Some(true),
            worktree,
            remote,
            not_attached,
            plans: ListedPlan::parse_all(m("querymt/plans")),
        }
    }

    /// The title as shown: one line of text ([`crate::util::title_line`]).
    pub fn display_title(&self) -> String {
        let title = crate::util::title_line(&self.title);
        if title.is_empty() {
            "Untitled session".into()
        } else {
            title
        }
    }

    /// `01a1b838-d3f2` style short id (first two UUID groups).
    pub fn short_id(&self) -> String {
        self.id.splitn(3, '-').take(2).collect::<Vec<_>>().join("-")
    }
}

/// A file attached to a new session's first prompt.
#[derive(Clone, Debug)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// Base64 payload.
    pub data: String,
    /// Decoded image for thumbnails and the preview (images only).
    pub image: Option<std::sync::Arc<Image>>,
}

impl Attachment {
    pub fn from_bytes(id: String, name: String, mime: String, bytes: &[u8]) -> Self {
        use base64::Engine as _;
        let image = mime
            .starts_with("image/")
            .then(|| ImageFormat::from_mime_type(&mime))
            .flatten()
            .map(|format| std::sync::Arc::new(Image::from_bytes(format, bytes.to_vec())));
        Self {
            id,
            name,
            mime,
            size: bytes.len() as u64,
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            image,
        }
    }

    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }
}

#[cfg(test)]
mod tests;

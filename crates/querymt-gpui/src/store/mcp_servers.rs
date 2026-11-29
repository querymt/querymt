//! Saved MCP servers (spec `desktop-mcp-servers`, design D10 of
//! `attach-session-mcp-servers`): the user's own list of servers to attach to
//! sessions, and the servers attached to each session.
//!
//! `state.json` holds a server's id, name, transport, command, the host of its
//! URL, and the *names* of its environment variables and headers. Everything
//! else (URL, arguments, values) is in the OS credential store
//! ([`super::mcp_secrets`]). The session lists hold server ids, so renaming a
//! saved server keeps its attachments.
//!
//! What is here: the list (add, edit, delete, validation), building the ACP
//! `mcpServers` objects from the list and the secrets, and the minimum path
//! that attaches a saved server to an open session
//! ([`AgentsStore::attach_mcp_server`]: `session/resume` with the session's
//! full list). The pending / sending / reconciling state machine, the chips,
//! the inventory and the follow-up after `session/load` are group 6 of the
//! change; [`AgentsStore::attach_mcp_server`] is the one place it replaces.
//!
//! Requests that start or open a session (`session/new`, `session/load`) carry
//! the session's attached servers. An open session cannot read the store, so
//! the store hands each one an [`McpSnapshot`] (the attached ids, the saved
//! list and the secrets cache) and keeps it current
//! ([`AgentsStore::sync_mcp_snapshots`]); the session builds the list from it
//! on the background executor. Servers the request leaves out are recorded
//! per session ([`LeftOut`]) for the chips of group 6.6.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};

use gpui_kit::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AgentsStore;
use super::mcp_notice;
use super::mcp_secrets::{McpSecret, McpSecrets, SecretError};
use crate::session::open::SessionKey;

// ---------------------------------------------------------------------------
// What state.json keeps

/// A saved server, as written to `state.json`: no secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedMcpServer {
    /// Stable reference (session lists and the keyring account use it).
    pub(crate) id: String,
    /// Unique within the list; what the agent calls the server.
    pub(crate) name: String,
    pub(crate) transport: SavedTransport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SavedTransport {
    Stdio {
        command: String,
        #[serde(default)]
        env_names: Vec<String>,
    },
    Http {
        /// Host of the URL; the rest of the URL is a secret.
        host: String,
        #[serde(default)]
        header_names: Vec<String>,
    },
}

impl SavedMcpServer {
    /// The line a list shows under the name: the command, or the URL's host.
    pub(crate) fn summary(&self) -> &str {
        match &self.transport {
            SavedTransport::Stdio { command, .. } => command,
            SavedTransport::Http { host, .. } => host,
        }
    }
}

// ---------------------------------------------------------------------------
// The form

/// Which transport the form describes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum McpKind {
    #[default]
    Command,
    Url,
}

/// What the "Add MCP server" dialog collects. Fields of the other transport
/// are ignored. `Debug` leaves out the secret parts.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct McpForm {
    pub(crate) name: String,
    pub(crate) kind: McpKind,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
}

impl std::fmt::Debug for McpForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn names(pairs: &[(String, String)]) -> Vec<&str> {
            pairs.iter().map(|(name, _)| name.as_str()).collect()
        }
        f.debug_struct("McpForm")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("command", &self.command)
            .field("args", &self.args.len())
            .field("env", &names(&self.env))
            .field("headers", &names(&self.headers))
            .finish_non_exhaustive()
    }
}

/// What is wrong with a form, next to the field it belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FormErrors {
    pub(crate) name: Option<String>,
    pub(crate) command: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) env: Option<String>,
    pub(crate) headers: Option<String>,
    /// The credential store refused the secrets (nothing was saved).
    pub(crate) secrets: Option<String>,
}

impl FormErrors {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn secrets(reason: String) -> Self {
        Self {
            secrets: Some(format!("The secrets could not be stored: {reason}")),
            ..Self::default()
        }
    }
}

/// A form that passed validation, split into what `state.json` keeps and what
/// the credential store keeps.
struct Valid {
    name: String,
    transport: SavedTransport,
    secret: McpSecret,
}

/// Names of the pairs, rejecting a value without a name and a repeated name.
fn named_pairs(pairs: &[(String, String)], what: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (name, value) in pairs {
        let name = name.trim();
        if name.is_empty() {
            if value.is_empty() {
                continue;
            }
            return Err(format!("Give each {what} a name."));
        }
        if name.contains(char::is_whitespace) || name.contains([':', '=']) {
            return Err(format!("“{name}” is not a valid {what} name."));
        }
        if map.insert(name.to_owned(), value.clone()).is_some() {
            return Err(format!("“{name}” is listed twice."));
        }
    }
    Ok(map)
}

/// Check `form` against the saved list. `editing` is the id of the server
/// being edited, which may keep its own name.
fn validate(
    form: &McpForm,
    saved: &[SavedMcpServer],
    editing: Option<&str>,
) -> Result<Valid, Box<FormErrors>> {
    let mut errors = FormErrors::default();
    let name = form.name.trim().to_owned();
    if name.is_empty() {
        errors.name = Some("Give the server a name.".into());
    } else if saved
        .iter()
        .any(|s| Some(s.id.as_str()) != editing && s.name.eq_ignore_ascii_case(&name))
    {
        errors.name = Some("This name is already used.".into());
    }

    let mut secret = McpSecret::default();
    let transport = match form.kind {
        McpKind::Command => {
            let command = form.command.trim().to_owned();
            if command.is_empty() {
                errors.command = Some("Enter the command to run.".into());
            } else if !std::path::Path::new(&command).is_absolute() {
                errors.command = Some("The command must be an absolute path.".into());
            }
            secret.args = form
                .args
                .iter()
                .filter(|a| !a.is_empty())
                .cloned()
                .collect();
            match named_pairs(&form.env, "variable") {
                Ok(env) => secret.env = env,
                Err(e) => errors.env = Some(e),
            }
            SavedTransport::Stdio {
                command,
                env_names: secret.env.keys().cloned().collect(),
            }
        }
        McpKind::Url => {
            let text = form.url.trim();
            let host = match url::Url::parse(text) {
                _ if text.is_empty() => {
                    errors.url = Some("Enter the URL of the server.".into());
                    None
                }
                Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {
                    parsed.host_str().map(str::to_owned)
                }
                _ => None,
            };
            if host.is_none() && errors.url.is_none() {
                errors.url = Some("Enter an http:// or https:// URL.".into());
            }
            secret.url = text.to_owned();
            match named_pairs(&form.headers, "header") {
                Ok(headers) => secret.headers = headers,
                Err(e) => errors.headers = Some(e),
            }
            SavedTransport::Http {
                host: host.unwrap_or_default(),
                header_names: secret.headers.keys().cloned().collect(),
            }
        }
    };
    if !errors.is_empty() {
        return Err(Box::new(errors));
    }
    Ok(Valid {
        name,
        transport,
        secret,
    })
}

/// The form of a saved server, for editing: what `state.json` knows, filled
/// in with `secret` when it could be read.
fn form_of(saved: &SavedMcpServer, secret: Option<&McpSecret>) -> McpForm {
    let secret = secret.cloned().unwrap_or_default();
    let value = |map: &BTreeMap<String, String>, name: &String| {
        (name.clone(), map.get(name).cloned().unwrap_or_default())
    };
    match &saved.transport {
        SavedTransport::Stdio { command, env_names } => McpForm {
            name: saved.name.clone(),
            kind: McpKind::Command,
            command: command.clone(),
            args: secret.args.clone(),
            env: env_names.iter().map(|n| value(&secret.env, n)).collect(),
            ..McpForm::default()
        },
        SavedTransport::Http { header_names, .. } => McpForm {
            name: saved.name.clone(),
            kind: McpKind::Url,
            url: secret.url.clone(),
            headers: header_names
                .iter()
                .map(|n| value(&secret.headers, n))
                .collect(),
            ..McpForm::default()
        },
    }
}

// ---------------------------------------------------------------------------
// ACP `mcpServers`

fn pairs(map: &BTreeMap<String, String>) -> Vec<Value> {
    map.iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect()
}

/// The ACP `McpServer` object of a saved server and its secrets, or `None`
/// when the stored entry does not fit the server's transport.
fn acp_server(saved: &SavedMcpServer, secret: &McpSecret) -> Option<Value> {
    match &saved.transport {
        SavedTransport::Stdio { command, .. } => Some(json!({
            "name": saved.name,
            "command": command,
            "args": secret.args,
            "env": pairs(&secret.env),
        })),
        SavedTransport::Http { .. } if secret.url.is_empty() => None,
        SavedTransport::Http { .. } => Some(json!({
            "type": "http",
            "name": saved.name,
            "url": secret.url,
            "headers": pairs(&secret.headers),
        })),
    }
}

/// `session/resume` params that replace the session's servers with `servers`
/// (the full list). No `replayFrom`: the transcript is not replayed.
fn resume_params(session: &str, cwd: &str, servers: Vec<Value>) -> Value {
    json!({ "sessionId": session, "cwd": cwd, "mcpServers": servers })
}

/// What a request for one session needs to build its `mcpServers`: the
/// session's attached ids, the saved list and the secrets cache. No `Debug`
/// derive worth having: nothing in it prints a value.
#[derive(Clone, Default)]
pub(crate) struct McpSnapshot {
    attached: Vec<String>,
    saved: Vec<SavedMcpServer>,
    secrets: McpSecrets,
    /// The session is hosted on another node: it never gets servers.
    remote: bool,
}

impl McpSnapshot {
    /// Building does more than return an empty list: it reads the credential
    /// store. False when the result is known to be empty.
    pub(crate) fn needs_build(&self) -> bool {
        !self.remote && !self.attached.is_empty()
    }

    /// The `mcpServers` of a request, `[]` for a session on another node.
    /// Blocks on the credential store: call it on the background executor.
    pub(crate) fn build(&self) -> BuiltServers {
        if self.remote {
            return BuiltServers::default();
        }
        build_servers(&self.attached, &self.saved, &self.secrets)
    }
}

/// Attached servers a session's requests leave out, for the chips.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LeftOut {
    /// Saved servers whose secrets are missing or unreadable.
    pub(crate) unavailable: Vec<(String, SecretError)>,
    /// Attached ids that no saved server has any more (deleted).
    pub(crate) missing: Vec<String>,
}

/// The servers a request can carry, and the attached ones it leaves out.
/// No `Debug`: the objects carry secret values.
#[derive(Default)]
pub(crate) struct BuiltServers {
    /// ACP objects, in the order of the attached list.
    pub(crate) servers: Vec<Value>,
    /// Attached servers whose secrets are missing or unreadable.
    pub(crate) unavailable: Vec<(String, SecretError)>,
    /// Attached ids that no saved server has any more (deleted).
    pub(crate) missing: Vec<String>,
}

/// Build the `mcpServers` of `attached` (server ids). Reads the credential
/// store for what the cache lacks: call it on the background executor.
pub(crate) fn build_servers(
    attached: &[String],
    saved: &[SavedMcpServer],
    secrets: &McpSecrets,
) -> BuiltServers {
    let mut built = BuiltServers::default();
    for id in attached {
        let Some(server) = saved.iter().find(|s| &s.id == id) else {
            built.missing.push(id.clone());
            continue;
        };
        match secrets.read(id) {
            Ok(secret) => match acp_server(server, &secret) {
                Some(object) => built.servers.push(object),
                None => built.unavailable.push((
                    id.clone(),
                    SecretError::Unavailable("The stored entry does not fit the server.".into()),
                )),
            },
            Err(err) => built.unavailable.push((id.clone(), err)),
        }
    }
    built
}

// ---------------------------------------------------------------------------
// State

/// The saved list, the servers attached per session, and the secrets behind
/// them. Persisted through [`AgentsStore::save`].
#[derive(Default)]
pub(crate) struct McpServers {
    saved: Vec<SavedMcpServer>,
    /// agent id → session id → saved server ids.
    attached: HashMap<String, HashMap<String, Vec<String>>>,
    secrets: McpSecrets,
    /// (agent id, session id) → attached ids whose secrets the last request
    /// of the session could not read. Not persisted.
    unavailable: HashMap<(String, String), Vec<(String, SecretError)>>,
}

impl McpServers {
    pub(crate) fn new(
        saved: Vec<SavedMcpServer>,
        attached: HashMap<String, HashMap<String, Vec<String>>>,
    ) -> Self {
        Self {
            saved,
            attached,
            secrets: McpSecrets::default(),
            unavailable: HashMap::new(),
        }
    }

    /// Remember which attached servers the last request of `key` left out
    /// because their secrets could not be read.
    pub(crate) fn set_unavailable(
        &mut self,
        key: &SessionKey,
        unavailable: Vec<(String, SecretError)>,
    ) {
        let slot = (key.agent.to_string(), key.session.to_string());
        if unavailable.is_empty() {
            self.unavailable.remove(&slot);
        } else {
            self.unavailable.insert(slot, unavailable);
        }
    }

    /// Give `to` the servers attached to `from` (a fork starts with them).
    fn copy_attached(&mut self, from: &SessionKey, to: &SessionKey) {
        let ids = self.attached(from).to_vec();
        if !ids.is_empty() {
            self.set_attached(to, ids);
        }
    }

    pub(crate) fn saved(&self) -> &[SavedMcpServer] {
        &self.saved
    }

    pub(crate) fn attached_map(&self) -> &HashMap<String, HashMap<String, Vec<String>>> {
        &self.attached
    }

    pub(crate) fn secrets(&self) -> &McpSecrets {
        &self.secrets
    }

    /// Ids of the servers attached to `key`'s session.
    pub(crate) fn attached(&self, key: &SessionKey) -> &[String] {
        self.attached
            .get(key.agent.as_str())
            .and_then(|sessions| sessions.get(key.session.as_str()))
            .map_or(&[], Vec::as_slice)
    }

    fn set_attached(&mut self, key: &SessionKey, ids: Vec<String>) {
        let sessions = self.attached.entry(key.agent.to_string()).or_default();
        if ids.is_empty() {
            sessions.remove(key.session.as_str());
        } else {
            sessions.insert(key.session.to_string(), ids);
        }
        if sessions.is_empty() {
            self.attached.remove(key.agent.as_str());
        }
    }

    fn new_id() -> String {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("mcp-{:x}-{n:x}", crate::util::now_ms() as u64)
    }
}

impl AgentsStore {
    /// The saved servers, in the order they were added.
    pub(crate) fn saved_mcp_servers(&self) -> &[SavedMcpServer] {
        self.mcp.saved()
    }

    /// What `key`'s requests build their `mcpServers` from. A session hosted
    /// on another node gets none.
    pub(crate) fn mcp_snapshot(&self, key: &SessionKey) -> McpSnapshot {
        let remote = self
            .session_summary(key.agent.as_str(), key.session.as_str())
            .is_some_and(|s| s.remote.is_some());
        self.mcp_snapshot_of(self.mcp.attached(key).to_vec(), remote)
    }

    /// A snapshot of the servers `attached` (ids), for a session that is
    /// being started or opened.
    pub(super) fn mcp_snapshot_of(&self, attached: Vec<String>, remote: bool) -> McpSnapshot {
        McpSnapshot {
            attached,
            saved: self.mcp.saved().to_vec(),
            secrets: self.mcp.secrets().clone(),
            remote,
        }
    }

    /// `session/new` answered for a launch that checked `ids` on the start
    /// page: they become the new session's attached servers, `unavailable`
    /// ones included (the request left those out), and the start page's
    /// choice is used up.
    pub(super) fn attach_launched_mcp(
        &mut self,
        key: &SessionKey,
        ids: Vec<String>,
        unavailable: Vec<(String, SecretError)>,
        cx: &mut Context<Self>,
    ) {
        self.mcp.set_attached(key, ids);
        self.mcp.set_unavailable(key, unavailable);
        self.launch.mcp.clear();
        self.save();
        self.sync_mcp_snapshots(cx);
    }

    /// Give every open session a current [`McpSnapshot`]: call it after the
    /// saved list or an attached list changed, since a reload builds its
    /// request from the snapshot.
    pub(crate) fn sync_mcp_snapshots(&mut self, cx: &mut Context<Self>) {
        let live: Vec<_> = self
            .open_sessions
            .hub
            .values()
            .filter_map(WeakEntity::upgrade)
            .collect();
        for session in live {
            let key = session.read(cx).key.clone();
            let snapshot = self.mcp_snapshot(&key);
            session.update(cx, |o, _| o.set_mcp(snapshot));
        }
    }

    /// The attached servers of `key` that its requests leave out: secrets
    /// that could not be read at the last request, and servers deleted from
    /// the saved list.
    #[cfg_attr(not(test), allow(dead_code))] // read by the chips of group 6.6
    pub(crate) fn mcp_left_out(&self, key: &SessionKey) -> LeftOut {
        let slot = (key.agent.to_string(), key.session.to_string());
        let attached = self.mcp.attached(key);
        let saved = |id: &str| self.mcp.saved().iter().any(|s| s.id == id);
        LeftOut {
            unavailable: self
                .mcp
                .unavailable
                .get(&slot)
                .into_iter()
                .flatten()
                .filter(|(id, _)| attached.contains(id) && saved(id))
                .cloned()
                .collect(),
            missing: attached.iter().filter(|id| !saved(id)).cloned().collect(),
        }
    }

    /// Saved servers checked on the start page for the next session, in the
    /// order they were checked.
    pub(crate) fn launch_mcp(&self) -> &[String] {
        &self.launch.mcp
    }

    /// Check or uncheck saved server `id` for the next session started from
    /// the start page.
    #[cfg_attr(not(test), allow(dead_code))] // the start page's `+` menu (group 6.6)
    pub(crate) fn toggle_launch_mcp(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.launch.mcp.iter().position(|s| s == id) {
            Some(at) => {
                self.launch.mcp.remove(at);
            }
            None => self.launch.mcp.push(id.to_owned()),
        }
        cx.notify();
    }

    /// Attach saved servers `ids` to `key` without any request, as a session
    /// the app remembered from an earlier run.
    #[cfg(test)]
    pub(crate) fn attach_for_test(
        &mut self,
        key: &SessionKey,
        ids: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.mcp.set_attached(key, ids);
        self.sync_mcp_snapshots(cx);
    }

    /// A fork starts with the servers attached to its source. Called when
    /// `session/fork` answers; the `session/load` that opens the fork carries
    /// them.
    pub(super) fn copy_attached_mcp(
        &mut self,
        from: &SessionKey,
        to: &SessionKey,
        cx: &mut Context<Self>,
    ) {
        let before = self.mcp.attached(to).to_vec();
        self.mcp.copy_attached(from, to);
        if self.mcp.attached(to) != before.as_slice() {
            self.save();
            self.sync_mcp_snapshots(cx);
        }
    }

    /// Validate `form` and save it as a new server, or as the edit of
    /// `editing`. The secrets go to the credential store first: when it
    /// refuses them nothing is saved. Resolves to the server's id.
    pub(crate) fn save_mcp_server(
        &mut self,
        editing: Option<String>,
        form: McpForm,
        cx: &mut Context<Self>,
    ) -> Task<Result<String, Box<FormErrors>>> {
        let valid = match validate(&form, self.mcp.saved(), editing.as_deref()) {
            Ok(valid) => valid,
            Err(errors) => return Task::ready(Err(errors)),
        };
        let id = editing.unwrap_or_else(McpServers::new_id);
        let secrets = self.mcp.secrets().clone();
        cx.spawn(async move |this, cx| {
            let write = {
                let (id, secret) = (id.clone(), valid.secret);
                cx.background_spawn(async move { secrets.write(&id, &secret) })
            };
            write
                .await
                .map_err(|reason| Box::new(FormErrors::secrets(reason)))?;
            let saved = SavedMcpServer {
                id: id.clone(),
                name: valid.name,
                transport: valid.transport,
            };
            this.update(cx, |store, cx| {
                match store.mcp.saved.iter_mut().find(|s| s.id == saved.id) {
                    Some(slot) => *slot = saved,
                    None => store.mcp.saved.push(saved),
                }
                store.save();
                store.sync_mcp_snapshots(cx);
                cx.notify();
            })
            .map_err(|_| Box::new(FormErrors::secrets("the app closed".into())))?;
            Ok(id)
        })
    }

    /// Delete a saved server and its stored secrets. When the credential
    /// store cannot delete them the server stays, so the user can try again.
    /// Sessions that had it attached keep the reference and show it missing.
    pub(crate) fn delete_mcp_server(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let secrets = self.mcp.secrets().clone();
        cx.spawn(async move |this, cx| {
            let removal = {
                let id = id.clone();
                cx.background_spawn(async move { secrets.remove(&id) })
            };
            removal
                .await
                .map_err(|e| format!("The stored secrets could not be deleted: {e}"))?;
            let _ = this.update(cx, |store, cx| {
                store.mcp.saved.retain(|s| s.id != id);
                // Not checked for the next session any more either.
                store.launch.mcp.retain(|s| *s != id);
                store.save();
                store.sync_mcp_snapshots(cx);
                cx.notify();
            });
            Ok(())
        })
    }

    /// Forget every saved server and attachment (Reset app data), and delete
    /// their stored secrets in the background. A secret the store cannot
    /// delete stays orphaned, which is harmless: ids are never reused.
    pub(crate) fn forget_mcp_servers(&mut self, cx: &mut Context<Self>) {
        let old = std::mem::take(&mut self.mcp);
        self.launch.mcp.clear();
        self.sync_mcp_snapshots(cx);
        let ids: Vec<String> = old.saved.into_iter().map(|s| s.id).collect();
        if ids.is_empty() {
            return;
        }
        let secrets = old.secrets;
        cx.background_spawn(async move {
            for id in ids {
                let _ = secrets.remove(&id);
            }
        })
        .detach();
    }

    /// The form to edit server `id` with. The second value says why the
    /// stored secrets could not be filled in, when they could not.
    pub(crate) fn mcp_form(
        &self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<(McpForm, Option<String>)>> {
        let Some(saved) = self.mcp.saved().iter().find(|s| s.id == id).cloned() else {
            return Task::ready(None);
        };
        let secrets = self.mcp.secrets().clone();
        let id = id.to_owned();
        cx.background_spawn(async move {
            Some(match secrets.read(&id) {
                Ok(secret) => (form_of(&saved, Some(&secret)), None),
                Err(err) => (
                    form_of(&saved, None),
                    Some(format!(
                        "The stored secrets could not be read ({err}). Enter them again to save."
                    )),
                ),
            })
        })
    }

    /// Attach saved server `id` to the open session and send the session's
    /// full list in `session/resume`. `None` when the session cannot be
    /// changed now (its agent is not connected, or it is not open).
    ///
    /// The minimum path of "Add and attach": the selection is recorded at
    /// once, the request goes out without waiting for an idle session, and a
    /// failed request puts the selection back. Group 6.4 replaces this with
    /// the pending / sending / reconciling machine of design D10.
    pub(crate) fn attach_mcp_server(
        &mut self,
        key: SessionKey,
        id: String,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<(), String>>> {
        let rpc = self
            .runtime
            .get(key.agent.as_str())
            .filter(|rt| rt.is_connected())?
            .rpc
            .clone()?;
        let cwd = self.with_session(&key, cx, |view| view.cwd.clone())?;
        let previous = self.mcp.attached(&key).to_vec();
        let mut selection = previous.clone();
        if !selection.contains(&id) {
            selection.push(id);
        }
        self.mcp.set_attached(&key, selection.clone());
        self.save();
        self.sync_mcp_snapshots(cx);
        cx.notify();

        let saved = self.mcp.saved().to_vec();
        let secrets = self.mcp.secrets().clone();
        Some(cx.spawn(async move |this, cx| {
            let sent = selection.clone();
            let built = cx
                .background_spawn(async move { build_servers(&sent, &saved, &secrets) })
                .await;
            let params = resume_params(key.session.as_str(), &cwd, built.servers);
            let result = rpc.request("session/resume", params).await;
            let _ = this.update(cx, |store, cx| {
                match &result {
                    Ok(response) => {
                        if let Some(rt) = store.runtime.get_mut(key.agent.as_str()) {
                            let skipped = mcp_notice::from_response(response);
                            mcp_notice::record(rt, key.session.as_str(), skipped, false);
                        }
                    }
                    Err(_) if store.mcp.attached(&key) == selection.as_slice() => {
                        store.mcp.set_attached(&key, previous);
                        store.save();
                        store.sync_mcp_snapshots(cx);
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
            result
                .map(|_| ())
                .map_err(|err| format!("Could not attach the server: {err}"))
        }))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use serde_json::Value;

    // Not `super::*`: that glob carries `gpui_kit::*`, whose `test` would
    // shadow the `#[test]` that `#[gpui_kit::test]` expands to.
    use super::{
        AgentsStore, FormErrors, McpForm, McpKind, McpServers, SavedMcpServer, SavedTransport,
        build_servers,
    };
    use crate::store::Persisted;
    use crate::store::automations::schedule_ui_fixture;
    use crate::store::mcp_secrets::{account, testing};

    fn new_store(cx: &mut TestAppContext) -> Entity<AgentsStore> {
        cx.new(|_| schedule_ui_fixture())
    }

    fn save(
        cx: &mut TestAppContext,
        store: &Entity<AgentsStore>,
        form: McpForm,
    ) -> Result<String, Box<FormErrors>> {
        let task = cx.update(|cx| store.update(cx, |s, cx| s.save_mcp_server(None, form, cx)));
        cx.run_until_parked();
        futures::executor::block_on(task)
    }

    fn docs() -> McpForm {
        McpForm {
            name: "docs".into(),
            command: "/usr/local/bin/docs-mcp".into(),
            args: vec!["--stdio".into()],
            ..McpForm::default()
        }
    }

    fn api() -> McpForm {
        McpForm {
            name: "api".into(),
            kind: McpKind::Url,
            url: "https://mcp.example.com/mcp?key=abc123".into(),
            headers: vec![("Authorization".into(), "Bearer token123".into())],
            ..McpForm::default()
        }
    }

    /// The state file as the next start reads it.
    fn state_file(cx: &mut TestAppContext, store: &Entity<AgentsStore>) -> String {
        cx.update(|cx| serde_json::to_string_pretty(&store.read(cx).persisted()).unwrap())
    }

    #[gpui_kit::test]
    fn add_a_stdio_server(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        let id = save(cx, &store, docs()).expect("saved");
        let text = state_file(cx, &store);
        // A new start reads the same list back.
        let reloaded: Persisted = serde_json::from_str(&text).unwrap();
        let after_restart = McpServers::new(reloaded.mcp_servers, reloaded.session_mcp);
        assert_eq!(
            after_restart.saved(),
            [SavedMcpServer {
                id,
                name: "docs".into(),
                transport: SavedTransport::Stdio {
                    command: "/usr/local/bin/docs-mcp".into(),
                    env_names: Vec::new(),
                },
            }]
        );
    }

    #[gpui_kit::test]
    fn duplicate_saved_name(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        save(cx, &store, docs()).expect("saved");
        let errors = save(cx, &store, docs()).expect_err("second docs");
        assert_eq!(errors.name.as_deref(), Some("This name is already used."));
        assert_eq!(cx.update(|cx| store.read(cx).saved_mcp_servers().len()), 1);
    }

    #[gpui_kit::test]
    fn relative_command_path(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        let form = McpForm {
            command: "docs-mcp".into(),
            ..docs()
        };
        let errors = save(cx, &store, form).expect_err("relative command");
        assert_eq!(
            errors.command.as_deref(),
            Some("The command must be an absolute path.")
        );
        assert!(cx.update(|cx| store.read(cx).saved_mcp_servers().is_empty()));
    }

    #[gpui_kit::test]
    fn state_file_has_no_secrets(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        save(cx, &store, api()).expect("saved");
        let text = state_file(cx, &store);
        assert!(text.contains("mcp.example.com"), "the host: {text}");
        assert!(text.contains("Authorization"), "the header name: {text}");
        assert!(!text.contains("abc123"), "the URL query: {text}");
        assert!(!text.contains("token123"), "the header value: {text}");
        // The Settings list shows the host, not the URL.
        let summary = cx.update(|cx| store.read(cx).saved_mcp_servers()[0].summary().to_owned());
        assert_eq!(summary, "mcp.example.com");
    }

    #[gpui_kit::test]
    fn arguments_are_not_in_the_state_file(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        let form = McpForm {
            args: vec!["--token=abc123".into()],
            ..docs()
        };
        save(cx, &store, form).expect("saved");
        assert!(!state_file(cx, &store).contains("abc123"));
    }

    #[gpui_kit::test]
    fn secrets_survive_a_restart(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        let id = save(cx, &store, api()).expect("saved");
        let text = state_file(cx, &store);
        // A new store instance: its cache is empty, so the entry is read from
        // the credential store.
        let reloaded: Persisted = serde_json::from_str(&text).unwrap();
        let restarted = McpServers::new(reloaded.mcp_servers, reloaded.session_mcp);
        assert_eq!(restarted.secrets().cached(&id), None);
        let built = build_servers(
            std::slice::from_ref(&id),
            restarted.saved(),
            restarted.secrets(),
        );
        // Spelled as text: a `json!` this deep inside the test attribute macro
        // reaches the compiler's recursion limit.
        let expected: Value = serde_json::from_str(
            r#"{ "type": "http", "name": "api",
                 "url": "https://mcp.example.com/mcp?key=abc123",
                 "headers": [{ "name": "Authorization", "value": "Bearer token123" }] }"#,
        )
        .unwrap();
        assert_eq!(built.servers, [expected]);
    }

    #[gpui_kit::test]
    fn delete_removes_secrets(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        let id = save(cx, &store, api()).expect("saved");
        assert!(testing::stored(&account(&id)).is_some(), "stored first");
        let task = cx.update(|cx| store.update(cx, |s, cx| s.delete_mcp_server(id.clone(), cx)));
        cx.run_until_parked();
        assert_eq!(futures::executor::block_on(task), Ok(()));
        assert_eq!(testing::stored(&account(&id)), None);
        assert!(cx.update(|cx| store.read(cx).saved_mcp_servers().is_empty()));
    }

    /// Reset app data starts over like a fresh install: the saved servers,
    /// their attachments and their stored secrets go too.
    #[gpui_kit::test]
    fn reset_app_data_forgets_saved_servers(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        let id = save(cx, &store, api()).expect("saved");
        cx.update(|cx| store.update(cx, |s, cx| s.reset_with_seeds(Vec::new(), cx)));
        cx.run_until_parked();
        assert!(!state_file(cx, &store).contains("mcp.example.com"));
        assert_eq!(testing::stored(&account(&id)), None);
    }

    #[gpui_kit::test]
    fn credential_store_unavailable(cx: &mut TestAppContext) {
        testing::install_locked();
        let store = new_store(cx);
        let errors = save(cx, &store, docs()).expect_err("the store refuses");
        assert!(
            errors
                .secrets
                .as_deref()
                .is_some_and(|m| m.starts_with("The secrets could not be stored")),
            "{errors:?}"
        );
        assert!(
            cx.update(|cx| store.read(cx).saved_mcp_servers().is_empty()),
            "nothing is saved"
        );
    }
}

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
//! The agent's OAuth MCP servers ("connectors", the `mcp:<server>` logins of
//! its auth status that carry a URL) are attachable too, under the id
//! `connector:<server>` (design D13): they are listed with the saved servers
//! ([`AgentsStore::mcp_choices`]) and sent as HTTP servers that ask for
//! OAuth. The agent takes the OAuth settings and the login from its own
//! declaration; the app keeps no secret for them.
//!
//! What is here: the list (add, edit, delete, validation) and building the
//! ACP `mcpServers` objects from the list and the secrets. Attaching to an
//! open session (the pending / sending / reconciling machine, the chips and
//! the follow-up after `session/load`) is [`super::mcp_session`]; the tool
//! inventory is [`super::mcp_tools`].
//!
//! Requests that start or open a session (`session/new`, `session/load`) carry
//! the session's attached servers. An open session cannot read the store, so
//! the store hands each one an [`McpSnapshot`] (the attached ids, the saved
//! list and the secrets cache) and keeps it current
//! ([`AgentsStore::sync_mcp_snapshots`]); the session builds the list from it
//! on the background executor. Servers the request leaves out are recorded
//! per session ([`LeftOut`]) for the chips.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};

use gpui_kit::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AgentsStore;
use super::mcp_secrets::{McpSecret, McpSecrets, SecretError};
use crate::panics::background;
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
// Connectors

/// Prefix of the ids of connectors in session lists (saved server ids are
/// `mcp-…`).
const CONNECTOR_PREFIX: &str = "connector:";

/// The id a session list holds for connector `name`.
pub(crate) fn connector_id(name: &str) -> String {
    format!("{CONNECTOR_PREFIX}{name}")
}

/// The connector name of `id`, when it is a connector's.
pub(crate) fn connector_name(id: &str) -> Option<&str> {
    id.strip_prefix(CONNECTOR_PREFIX)
}

/// One of the agent's OAuth MCP servers, as its auth status lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Connector {
    pub(crate) name: String,
    /// The declared URL (not a secret: it is the agent's configuration).
    pub(crate) url: String,
    pub(crate) signed_in: bool,
}

impl Connector {
    /// The URL's host, for lists.
    pub(crate) fn host(&self) -> String {
        url::Url::parse(&self.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// The ACP object: HTTP, no headers, and the OAuth marker the agent
    /// matches against its declaration.
    fn acp_server(&self) -> Value {
        json!({
            "type": "http",
            "name": self.name,
            "url": self.url,
            "headers": [],
            "_meta": { "querymt": { "auth": { "type": "oauth" } } },
        })
    }
}

/// One server the user can attach: a saved server or a connector. The menu,
/// the picker and Settings list these, without telling the two apart beyond
/// what the server needs (sign-in).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpChoice {
    /// The id a session list holds.
    pub(crate) id: String,
    pub(crate) name: String,
    /// The command or the URL's host.
    pub(crate) summary: String,
    /// `Some(signed_in)` for a connector.
    pub(crate) connector: Option<bool>,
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
    /// The form edits a saved server whose stored secrets could not be read,
    /// so its values are not filled in: a blank one is not saved over the
    /// stored one (the user enters it again).
    pub(crate) secrets_unread: bool,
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
            .field("secrets_unread", &self.secrets_unread)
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

/// The error for a blank value when the stored values could not be read:
/// saving it would replace the stored secret with nothing.
fn unread_blank(pairs: &BTreeMap<String, String>, what: &str) -> Option<String> {
    pairs
        .iter()
        .find(|(_, value)| value.is_empty())
        .map(|(name, _)| {
            format!(
                "Enter the value of the {what} “{name}” again: the stored one could not be read."
            )
        })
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
            if form.secrets_unread && errors.env.is_none() {
                errors.env = unread_blank(&secret.env, "variable");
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
            if form.secrets_unread && errors.headers.is_none() {
                errors.headers = unread_blank(&secret.headers, "header");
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
    let secrets_unread = secret.is_none();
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
            secrets_unread,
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
            secrets_unread,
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
pub(super) fn resume_params(session: &str, cwd: &str, servers: Vec<Value>) -> Value {
    json!({ "sessionId": session, "cwd": cwd, "mcpServers": servers })
}

/// What a request for one session needs to build its `mcpServers`: the
/// session's attached ids, the saved list and the secrets cache. No `Debug`
/// derive worth having: nothing in it prints a value.
#[derive(Clone, Default)]
pub(crate) struct McpSnapshot {
    attached: Vec<String>,
    saved: Vec<SavedMcpServer>,
    /// The session's agent's connectors.
    connectors: Vec<Connector>,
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
        build_servers(&self.attached, &self.saved, &self.connectors, &self.secrets)
    }
}

/// Attached servers a session's requests leave out, for the chips.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LeftOut {
    /// Saved servers whose secrets are missing or unreadable.
    pub(crate) unavailable: Vec<(String, SecretError)>,
    /// Attached ids that no saved server or listed connector has any more.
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
    connectors: &[Connector],
    secrets: &McpSecrets,
) -> BuiltServers {
    let mut built = BuiltServers::default();
    for id in attached {
        if let Some(name) = connector_name(id) {
            match connectors.iter().find(|c| c.name == name) {
                Some(connector) => built.servers.push(connector.acp_server()),
                None => built.missing.push(id.clone()),
            }
            continue;
        }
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

    /// Attached ids of `key` whose secrets the last request could not read.
    pub(super) fn unavailable_ids(&self, key: &SessionKey) -> Vec<String> {
        self.unavailable
            .get(&(key.agent.to_string(), key.session.to_string()))
            .into_iter()
            .flatten()
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn set_attached(&mut self, key: &SessionKey, ids: Vec<String>) {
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
        self.mcp_snapshot_of(key.agent.as_str(), self.mcp.attached(key).to_vec(), remote)
    }

    /// A snapshot of the servers `attached` (ids), for a session of `agent`
    /// that is being started or opened.
    pub(super) fn mcp_snapshot_of(
        &self,
        agent: &str,
        attached: Vec<String>,
        remote: bool,
    ) -> McpSnapshot {
        McpSnapshot {
            attached,
            saved: self.mcp.saved().to_vec(),
            connectors: self.mcp_connectors(agent),
            secrets: self.mcp.secrets().clone(),
            remote,
        }
    }

    /// The connectors of `agent`: its OAuth MCP servers whose auth status
    /// carries a URL, by name.
    pub(crate) fn mcp_connectors(&self, agent: &str) -> Vec<Connector> {
        let Some(rt) = self.runtime(agent) else {
            return Vec::new();
        };
        let mut connectors: Vec<Connector> = rt
            .auth_state
            .mcp_servers
            .iter()
            .filter_map(|s| {
                Some(Connector {
                    name: s.mcp_server().to_owned(),
                    url: s.mcp_url.clone()?,
                    signed_in: s.oauth_status.as_deref() == Some("connected"),
                })
            })
            .collect();
        connectors.sort_by_key(|c| c.name.to_lowercase());
        connectors
    }

    /// Names of the connectors a session started from `agent`'s start page
    /// has already: those its launch profile declares (the agent's active
    /// profile when none is chosen), or for an agent without profiles those
    /// its configuration declares. Empty when the agent does not say (older
    /// agents, or the active profile is unknown).
    pub(crate) fn mcp_launch_profile_servers(&self, agent: &str) -> Vec<String> {
        let Some(rt) = self.runtime(agent) else {
            return Vec::new();
        };
        let provides: Box<dyn Fn(&super::ProviderAuth) -> bool> =
            if rt.auth_state.profiles.is_empty() {
                Box::new(|s| s.mcp_agent_config)
            } else {
                let chosen = self.launch_profile(agent);
                let profile = if chosen == super::DEFAULT_PROFILE {
                    rt.auth_state.active_profile.clone()
                } else {
                    Some(chosen.to_owned())
                };
                let Some(profile) = profile else {
                    return Vec::new();
                };
                Box::new(move |s| s.mcp_profiles.contains(&profile))
            };
        rt.auth_state
            .mcp_servers
            .iter()
            .filter(|s| s.mcp_url.is_some() && provides(s))
            .map(|s| s.mcp_server().to_owned())
            .collect()
    }

    /// Every server the user can attach to a session of `agent`: the saved
    /// servers and the agent's connectors, in one list by name.
    pub(crate) fn mcp_choices(&self, agent: &str) -> Vec<McpChoice> {
        let mut choices: Vec<McpChoice> = self
            .mcp
            .saved()
            .iter()
            .map(|s| McpChoice {
                id: s.id.clone(),
                name: s.name.clone(),
                summary: s.summary().to_owned(),
                connector: None,
            })
            .chain(self.mcp_connectors(agent).into_iter().map(|c| McpChoice {
                id: connector_id(&c.name),
                summary: c.host(),
                name: c.name,
                connector: Some(c.signed_in),
            }))
            .collect();
        choices.sort_by_key(|c| c.name.to_lowercase());
        choices
    }

    /// The name of attachable server `id` for a session of `agent`; `None`
    /// when no saved server or listed connector has it.
    pub(crate) fn mcp_name(&self, agent: &str, id: &str) -> Option<String> {
        match connector_name(id) {
            Some(name) => self
                .mcp_connectors(agent)
                .into_iter()
                .find(|c| c.name == name)
                .map(|c| c.name),
            None => self
                .mcp
                .saved()
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.name.clone()),
        }
    }

    /// `session/new` answered for a launch that checked `ids` on the start
    /// page: they become the new session's attached servers, `unavailable`
    /// ones included (the request left those out), and that part of the
    /// start page's choice is used up. What was checked for another agent
    /// (a connector this one does not list) stays checked.
    pub(super) fn attach_launched_mcp(
        &mut self,
        key: &SessionKey,
        ids: Vec<String>,
        unavailable: Vec<(String, SecretError)>,
        cx: &mut Context<Self>,
    ) {
        self.launch.mcp.retain(|id| !ids.contains(id));
        self.mcp.set_attached(key, ids);
        self.mcp.set_unavailable(key, unavailable);
        self.save();
        self.sync_mcp_snapshots(cx);
    }

    /// Give every open session a current [`McpSnapshot`]: call it after the
    /// saved list or an attached list changed, since a reload builds its
    /// request from the snapshot.
    pub(crate) fn sync_mcp_snapshots(&mut self, cx: &mut Context<Self>) {
        let live: Vec<_> = self.open_sessions.all().collect();
        for session in live {
            let key = session.read(cx).key.clone();
            let snapshot = self.mcp_snapshot(&key);
            session.update(cx, |o, _| o.set_mcp(snapshot));
        }
    }

    /// The attached servers of `key` that its requests leave out: secrets
    /// that could not be read at the last request, and servers deleted from
    /// the saved list.
    pub(crate) fn mcp_left_out(&self, key: &SessionKey) -> LeftOut {
        let slot = (key.agent.to_string(), key.session.to_string());
        let attached = self.mcp.attached(key);
        let saved = |id: &str| self.mcp_name(key.agent.as_str(), id).is_some();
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

    /// Servers (saved or connectors) checked on the start page for the next
    /// session of `agent`, in the order they were checked. The choice is
    /// one list for every agent: a connector of another agent stays checked
    /// for that agent, but is neither shown nor sent for this one.
    pub(crate) fn launch_mcp(&self, agent: &str) -> Vec<String> {
        self.launch
            .mcp
            .iter()
            .filter(|id| self.mcp_name(agent, id).is_some())
            .cloned()
            .collect()
    }

    /// Check server `id` for the next session, if it is not checked yet.
    pub(crate) fn select_launch_mcp(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.launch.mcp.iter().any(|s| s == id) {
            self.launch.mcp.push(id.to_owned());
            cx.notify();
        }
    }

    /// Check or uncheck server `id` (saved or a connector) for the next
    /// session started from the start page.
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
        let edited = editing.is_some();
        let id = editing.unwrap_or_else(McpServers::new_id);
        let secrets = self.mcp.secrets().clone();
        cx.spawn(async move |this, cx| {
            let write = {
                let (id, secret) = (id.clone(), valid.secret);
                background(cx.background_executor(), async move {
                    secrets.write(&id, &secret)
                })
            };
            write
                .await
                .flatten()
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
                if edited {
                    // Sessions that have it attached get the new settings.
                    store.resend_after_edit(&id, cx);
                }
                cx.notify();
            })
            .map_err(|_| Box::new(FormErrors::secrets("the app closed".into())))?;
            // The command is in the state file and its arguments are in the
            // credential store: report the save only once the file holds the
            // command that goes with the secret just written.
            #[cfg(not(target_family = "wasm"))]
            // A write that failed is tried again with the next save or at quit.
            let _ = background(cx.background_executor(), async {
                super::persist::flush_saves()
            })
            .await;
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
                background(cx.background_executor(), async move { secrets.remove(&id) })
            };
            removal
                .await
                .flatten()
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
        background(cx.background_executor(), async move {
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
        let read = background(cx.background_executor(), async move {
            secrets.read(&id).map_err(|err| err.to_string())
        });
        cx.spawn(async move |_, _| {
            Some(match read.await.flatten() {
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

    /// Design D13: on the start page, a connector the launch profile declares
    /// is one the new session has already (the picker marks it "From
    /// profile"). The auth status says which profiles declare it.
    #[test]
    fn connectors_of_the_launch_profile() {
        use crate::store::Profile;
        let (_, connectors) = crate::store::parse_auth_status(&serde_json::json!({
            "providers": [
                { "provider": "mcp:linear", "mcp_url": "https://l/mcp", "mcp_profiles": ["alpha"] },
                { "provider": "mcp:jira", "mcp_url": "https://j/mcp", "mcp_profiles": ["beta"],
                  "mcp_agent_config": true },
                { "provider": "mcp:old", "mcp_url": "https://o/mcp" },
            ]
        }));
        let mut store = schedule_ui_fixture();
        let rt = store.runtime_mut_for_test("test-agent");
        rt.auth_state.mcp_servers = connectors;
        rt.auth_state.profiles = ["alpha", "beta"]
            .map(|id| Profile {
                id: id.into(),
                name: id.into(),
                description: String::new(),
            })
            .to_vec();
        // The agent's active profile, until another is chosen.
        assert!(store.mcp_launch_profile_servers("test-agent").is_empty());
        store
            .runtime_mut_for_test("test-agent")
            .auth_state
            .active_profile = Some("alpha".into());
        assert_eq!(store.mcp_launch_profile_servers("test-agent"), ["linear"]);
        store
            .prefs
            .launch_profiles
            .insert("test-agent".into(), "beta".into());
        assert_eq!(store.mcp_launch_profile_servers("test-agent"), ["jira"]);
        // An agent without profiles: its configuration's servers.
        store
            .runtime_mut_for_test("test-agent")
            .auth_state
            .profiles
            .clear();
        assert_eq!(store.mcp_launch_profile_servers("test-agent"), ["jira"]);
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

    /// Editing a server whose stored secrets could not be read: a value left
    /// blank is not saved over the stored one; the save waits for it.
    #[gpui_kit::test]
    fn unread_secrets_are_not_replaced_with_blanks(cx: &mut TestAppContext) {
        testing::install_mock();
        let store = new_store(cx);
        let id = save(cx, &store, api()).expect("saved");
        let edit = |form: McpForm, cx: &mut TestAppContext| {
            let editing = Some(id.clone());
            let task =
                cx.update(|cx| store.update(cx, |s, cx| s.save_mcp_server(editing, form, cx)));
            cx.run_until_parked();
            futures::executor::block_on(task)
        };
        // What the edit dialog opens with when the read failed.
        let unread = McpForm {
            headers: vec![("Authorization".into(), String::new())],
            secrets_unread: true,
            ..api()
        };
        let errors = edit(unread.clone(), cx).expect_err("blank value");
        assert!(
            errors
                .headers
                .as_deref()
                .is_some_and(|e| e.contains("Authorization")),
            "{errors:?}"
        );
        let stored = cx.update(|cx| store.read(cx).mcp.secrets().read(&id).unwrap());
        assert_eq!(stored.headers["Authorization"], "Bearer token123");

        // Entered again: saved.
        let entered = McpForm {
            headers: vec![("Authorization".into(), "Bearer new".into())],
            ..unread
        };
        edit(entered, cx).expect("saved");
        let stored = cx.update(|cx| store.read(cx).mcp.secrets().read(&id).unwrap());
        assert_eq!(stored.headers["Authorization"], "Bearer new");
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
            &[],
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

    /// Reading, writing or deleting secrets panics on its background thread:
    /// each place says that it failed, and nothing waits for ever.
    #[gpui_kit::test]
    fn a_panic_in_the_credential_store_is_an_error(cx: &mut TestAppContext) {
        testing::install_panicking();
        let failed = |text: Option<&str>| text.is_some_and(|t| t.contains("internal error"));
        let store = new_store(cx);
        let errors = save(cx, &store, docs()).expect_err("the write panics");
        assert!(failed(errors.secrets.as_deref()), "{errors:?}");

        let key = crate::store::SessionKey::new("test-agent", "s");
        let _agent = cx.update(|cx| {
            store.update(cx, |s, _| {
                s.mcp.saved.push(SavedMcpServer {
                    id: "m1".into(),
                    name: "docs".into(),
                    transport: SavedTransport::Stdio {
                        command: "docs".into(),
                        env_names: Vec::new(),
                    },
                });
                s.mcp.set_attached(&key, vec!["m1".into()]);
                s.rpc_for_test("test-agent")
            })
        });
        let form = cx.update(|cx| store.update(cx, |s, cx| s.mcp_form("m1", cx)));
        let delete = cx.update(|cx| store.update(cx, |s, cx| s.delete_mcp_server("m1".into(), cx)));
        let session = cx.update(|cx| {
            let target = crate::store::SessionRef {
                key,
                cwd: "/w".into(),
                title: "s".into(),
            };
            store.update(cx, |s, cx| s.open(target, cx))
        });
        cx.run_until_parked();
        let (_, notice) = futures::executor::block_on(form).expect("a form");
        assert!(failed(notice.as_deref()), "{notice:?}");
        let error = futures::executor::block_on(delete).expect_err("the delete panics");
        assert!(failed(Some(&error)), "{error}");
        session.read_with(cx, |o, _| {
            assert!(!o.view.loading, "not loading for ever");
            assert!(failed(o.view.error.as_deref()), "{:?}", o.view.error);
        });
    }
}

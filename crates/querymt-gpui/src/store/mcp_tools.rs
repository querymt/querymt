//! The tool inventory of open sessions (`attach-session-mcp-servers`, task
//! 6.2): what `querymt/session/tools` says a session offers, where each tool
//! comes from, what is left out and why, and the state of the session's MCP
//! servers.
//!
//! One cached [`ToolsState`] per session. [`AgentsStore::request_tools`]
//! reads it; a `querymt/session/toolsChanged` hint reads it again for an open
//! session ([`AgentsStore::on_tools_changed`], called next to
//! `mcpAuthRequired`). The attach state machine ([`super::mcp_session`]) draws
//! its chips from the server rows, and the tools sheet lists the
//! tools from the same state.
//!
//! The inventory is authoritative and a hint may repeat. A hint that arrives
//! while a read runs is remembered and read once more after it, so a burst of
//! hints costs at most one read in flight and one after it. Reads that a
//! caller asks for ([`AgentsStore::request_tools`]) always go out: the newest
//! read wins, and an older answer that arrives later is returned to its
//! caller but does not replace the cache. Answers for a session that is no
//! longer open are not cached.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use serde::Deserialize;
use serde_json::{Value, json};

use super::AgentsStore;
use super::mcp_notice::SkippedKind;
use crate::session::open::SessionKey;

/// The method that reads a session's inventory.
pub(crate) const TOOLS_METHOD: &str = "querymt/session/tools";

/// `TOOLS_METHOD` as it goes on the wire: ACP extension methods carry a
/// leading `_`. Over stdio the agent answers the bare name with "Method not
/// found" (only its WebSocket server accepts both).
fn tools_wire_method() -> String {
    format!("_{TOOLS_METHOD}")
}

/// JSON-RPC "Method not found".
const METHOD_NOT_FOUND: i64 = -32601;

// ---------------------------------------------------------------------------
// The wire shapes (querymt `ToolInventoryResponse`); every field is read
// leniently so that an agent that adds a value this app does not know does
// not turn a readable answer into an error.

/// Where a tool comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceKind {
    Builtin,
    Provider,
    Mcp,
    /// A kind this app does not know.
    #[default]
    #[serde(other)]
    Other,
}

/// `{ kind, server? }`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ToolSource {
    pub(crate) kind: SourceKind,
    /// The serving MCP server; only for `mcp`.
    pub(crate) server: Option<String>,
}

/// A tool the session offers the model, in the order it offers them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct InventoryTool {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) source: ToolSource,
}

/// Why a tool is not offered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LeftOutReason {
    /// The tool policy leaves it out.
    #[default]
    Denied,
    /// An earlier source claimed the name.
    Shadowed,
}

/// A tool a source provides that the session does not offer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct LeftOutTool {
    pub(crate) name: String,
    pub(crate) source: ToolSource,
    pub(crate) reason: LeftOutReason,
    /// The source that claimed the name; only for `shadowed`.
    pub(crate) shadowed_by: Option<ToolSource>,
}

/// Whether the agent or a client supplied a server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Agent,
    /// Attached through a `session/new`, `session/load` or `session/resume`
    /// of some client, this app or another.
    #[default]
    Client,
}

/// What the agent knows about a server's connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    #[default]
    Connected,
    /// Left out of the session (`skip_kind`, `error`).
    Skipped,
    /// The connection ended after it was connected.
    Disconnected,
}

/// One MCP server of the session. Never carries arguments, a URL or values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct InventoryServer {
    pub(crate) name: String,
    pub(crate) origin: Origin,
    pub(crate) status: Status,
    /// Tools the server provides, including ones another source hides.
    pub(crate) tool_count: usize,
    #[serde(deserialize_with = "skip_kind")]
    pub(crate) skip_kind: Option<SkippedKind>,
    pub(crate) error: Option<String>,
}

fn skip_kind<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<SkippedKind>, D::Error> {
    let name = Option::<String>::deserialize(d)?;
    Ok(name.as_deref().map(|n| SkippedKind::from_name(Some(n))))
}

/// What `querymt/session/tools` answered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ToolInventory {
    pub(crate) tools: Vec<InventoryTool>,
    pub(crate) left_out: Vec<LeftOutTool>,
    pub(crate) servers: Vec<InventoryServer>,
}

impl ToolInventory {
    /// The server row named `name`.
    pub(crate) fn server(&self, name: &str) -> Option<&InventoryServer> {
        self.servers.iter().find(|s| s.name == name)
    }

    /// The agent's tool settings leave every tool of `server` out: some of its
    /// tools are listed as `denied` and none is offered. (Tools another
    /// source shadows do not count: that is not a setting of the agent.)
    pub(crate) fn hides_all(&self, server: &str) -> bool {
        let of_server = |source: &ToolSource| source.server.as_deref() == Some(server);
        !self.tools.iter().any(|t| of_server(&t.source))
            && self
                .left_out
                .iter()
                .any(|t| t.reason == LeftOutReason::Denied && of_server(&t.source))
    }

    /// Servers a client attached (any client), in session order.
    pub(crate) fn client_servers(&self) -> impl Iterator<Item = &InventoryServer> {
        self.servers.iter().filter(|s| s.origin == Origin::Client)
    }
}

// ---------------------------------------------------------------------------
// The cache

/// The cached inventory of one session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ToolsState {
    /// Nothing was asked for yet.
    #[default]
    Idle,
    /// A read is running. `previous` is what the last read answered, still
    /// shown until the new answer arrives.
    Loading {
        previous: Option<Arc<ToolInventory>>,
    },
    Loaded(Arc<ToolInventory>),
    /// The last read failed (`error` is the text to show). Nothing older is
    /// kept: it could not be told from the truth.
    Failed {
        error: String,
        /// The agent does not know the method: asking again cannot help.
        unsupported: bool,
    },
}

impl ToolsState {
    /// The last inventory the agent answered, while a refresh runs or after.
    pub(crate) fn inventory(&self) -> Option<&Arc<ToolInventory>> {
        match self {
            Self::Loaded(inventory) => Some(inventory),
            Self::Loading { previous } => previous.as_ref(),
            Self::Idle | Self::Failed { .. } => None,
        }
    }

    pub(crate) fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    /// The text of the last failed read.
    pub(crate) fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// Why a read did not give an inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolsError {
    /// The agent cannot be asked: it does not list the method, is not
    /// connected, or the session is hosted on another node.
    Unavailable,
    /// The connection ended before an answer. Reading again after the
    /// agent is back can work.
    Disconnected,
    /// The agent answered with an error (`-32002` for a session that is not
    /// running there), or with something that is not an inventory.
    Agent(String),
    /// The agent does not know the method ("Method not found"), although
    /// it may list it: asking again cannot help.
    Unsupported(String),
}

#[derive(Default)]
struct Entry {
    state: ToolsState,
    /// Numbers the reads of this session; only the newest may write the
    /// cache.
    seq: u64,
    /// A `toolsChanged` hint came while a read ran: read once more after it.
    again: bool,
}

/// The cached inventories, per session.
#[derive(Default)]
pub(crate) struct Inventories {
    entries: HashMap<SessionKey, Entry>,
}

impl Inventories {
    fn state(&self, key: &SessionKey) -> &ToolsState {
        static IDLE: ToolsState = ToolsState::Idle;
        self.entries.get(key).map_or(&IDLE, |e| &e.state)
    }

    /// The number of the newest read of `key` started so far; a read whose
    /// number is lower was overtaken and did not write the cache.
    pub(super) fn seq(&self, key: &SessionKey) -> u64 {
        self.entries.get(key).map_or(0, |e| e.seq)
    }

    /// Drop what is cached for `key` (the session was closed, or is opened
    /// again). The read counter stays, so an answer still on its way cannot
    /// pass for a newer read.
    pub(super) fn forget(&mut self, key: &SessionKey) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.state = ToolsState::Idle;
            entry.again = false;
        }
    }
}

/// An inventory answer, or the error that stands for it.
fn parse(response: Value) -> Result<ToolInventory, String> {
    serde_json::from_value(response)
        .map_err(|err| format!("The agent's tool list could not be read: {err}"))
}

impl AgentsStore {
    /// The cached inventory state of `key`'s session.
    pub(crate) fn tools(&self, key: &SessionKey) -> &ToolsState {
        self.mcp_live.tools.state(key)
    }

    /// The names of the MCP servers the session's profile provides, as the
    /// last inventory reports them (origin `agent`). Empty before one is read.
    pub(crate) fn mcp_profile_servers(&self, key: &SessionKey) -> Vec<String> {
        self.tools(key)
            .inventory()
            .map(|inventory| {
                inventory
                    .servers
                    .iter()
                    .filter(|server| server.origin == Origin::Agent)
                    .map(|server| server.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The tools view is offered for `key`: its agent lists
    /// `querymt/session/tools` and the session is not hosted on another
    /// node. The agent need not be connected right now; the view says so.
    pub(crate) fn offers_tools(&self, key: &SessionKey) -> bool {
        let remote = self
            .session_summary(key.agent.as_str(), key.session.as_str())
            .is_some_and(|s| s.remote.is_some());
        !remote
            && self
                .runtime
                .get(key.agent.as_str())
                .is_some_and(|rt| rt.supports_method(TOOLS_METHOD))
    }

    /// The agent of `key` can be asked for the session's tools now.
    pub(crate) fn can_read_tools(&self, key: &SessionKey) -> bool {
        self.offers_tools(key)
            && self
                .runtime
                .get(key.agent.as_str())
                .is_some_and(|rt| rt.is_connected() && rt.connection.rpc.is_some())
    }

    /// Read the session's inventory (`querymt/session/tools`) and cache it:
    /// `Loading` right away (keeping the last answer), then `Loaded` or
    /// `Failed`. The task resolves to the answer, for a caller that acts on
    /// it; callers that only want the cache fill call `.detach()`.
    pub(crate) fn request_tools(
        &mut self,
        key: &SessionKey,
        cx: &mut Context<Self>,
    ) -> Task<Result<Arc<ToolInventory>, ToolsError>> {
        if !self.can_read_tools(key) {
            return Task::ready(Err(ToolsError::Unavailable));
        }
        let Some(rpc) = self
            .runtime
            .get(key.agent.as_str())
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            return Task::ready(Err(ToolsError::Unavailable));
        };
        let entry = self.mcp_live.tools.entries.entry(key.clone()).or_default();
        entry.seq += 1;
        let seq = entry.seq;
        entry.state = ToolsState::Loading {
            previous: entry.state.inventory().cloned(),
        };
        cx.notify();

        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request_detailed(
                    &tools_wire_method(),
                    json!({ "sessionId": key.session.as_str() }),
                )
                .await;
            let outcome = match result {
                Ok(response) => parse(response).map(Arc::new).map_err(ToolsError::Agent),
                Err(err) if err.raw().is_none() => Err(ToolsError::Disconnected),
                Err(err)
                    if err
                        .raw()
                        .and_then(|raw| raw.get("code"))
                        .and_then(Value::as_i64)
                        == Some(METHOD_NOT_FOUND) =>
                {
                    Err(ToolsError::Unsupported(err.to_string()))
                }
                Err(err) => Err(ToolsError::Agent(err.to_string())),
            };
            let _ = this.update(cx, |store, cx| {
                if store.live_session(&key).is_none() {
                    // Closed meanwhile: nothing shows it, nothing to keep.
                    store.mcp_live.tools.forget(&key);
                    return;
                }
                let entry = store.mcp_live.tools.entries.entry(key.clone()).or_default();
                if entry.seq == seq {
                    let again = std::mem::take(&mut entry.again);
                    entry.state = match &outcome {
                        Ok(inventory) => ToolsState::Loaded(inventory.clone()),
                        Err(ToolsError::Disconnected) => ToolsState::Failed {
                            error: "The connection to the agent ended.".into(),
                            unsupported: false,
                        },
                        Err(ToolsError::Agent(error)) => ToolsState::Failed {
                            error: error.clone(),
                            unsupported: false,
                        },
                        Err(ToolsError::Unsupported(error)) => ToolsState::Failed {
                            error: error.clone(),
                            unsupported: true,
                        },
                        Err(ToolsError::Unavailable) => ToolsState::Idle,
                    };
                    if again {
                        // A hint came while this read ran.
                        store.request_tools(&key, cx).detach();
                    }
                    // A change waiting for this inventory goes on with it.
                    store.pump_mcp(&key, cx);
                    cx.notify();
                }
            });
            outcome
        })
    }

    /// `on_tools_changed` for the tests of the surfaces that show the list.
    #[cfg(test)]
    pub(crate) fn on_tools_changed_for_test(
        &mut self,
        id: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) {
        self.on_tools_changed(id, params, cx);
    }

    /// `querymt/session/toolsChanged` from agent `id`: a hint, which may
    /// repeat, to read the session's inventory again. While a read runs the
    /// hint is kept for one more read after it. Sessions no surface holds are
    /// not read; the next load reads them.
    pub(super) fn on_tools_changed(&mut self, id: &str, params: &Value, cx: &mut Context<Self>) {
        let Some(session) = params
            .get("session_id")
            .or_else(|| params.get("sessionId"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let key = SessionKey::new(id, session);
        if self.live_session(&key).is_none() {
            self.mcp_live.tools.forget(&key);
            return;
        }
        match self.mcp_live.tools.entries.get_mut(&key) {
            Some(entry) if entry.state.is_loading() => entry.again = true,
            _ => self.request_tools(&key, cx).detach(),
        }
    }
}

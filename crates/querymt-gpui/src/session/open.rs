//! Identity of an open session: which agent it lives on and its id there.
//!
//! The newtypes exist at the open-session boundary only; the rest of the store
//! keeps plain `&str` and converts at the call (design D3).
//!
//! [`OpenSession`] is the entity one open session lives in. It talks to its
//! agent through a [`Link`] it was given and never reads the store: whatever
//! the store must do afterwards leaves as an [`OpenSessionEvent`] (design D2).
#![allow(
    dead_code,
    reason = "`SessionRef` and parts of the API are used by the surfaces, which land in later groups"
)]

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{Context, EventEmitter};
use serde_json::{Value, json};
use tracing::Instrument as _;

use super::{ContentFetch, Detached, Instant, PendingInput, SessionView, UndoFrame};
use crate::rpc::RpcClient;
use crate::store::mcp_notice::{self, SkippedMcp};
use crate::store::mcp_secrets::SecretError;
use crate::store::mcp_servers::McpSnapshot;
use crate::store::models::HYDRATE_BYTES;
use crate::store::prefs::ImageSendMode;
use crate::store::wire::{json_size, load_error_report, prompt_content};
use crate::store::{Attachment, Model, SESSION_FLUSH_MS};
use crate::util::now_ms;

/// Id of a configured agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AgentId(String);

/// Id of a session on an agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SessionId(String);

macro_rules! string_id {
    ($name:ident) => {
        impl $name {
            pub(crate) fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub(crate) fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

string_id!(AgentId);
string_id!(SessionId);

/// One session on one agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SessionKey {
    pub(crate) agent: AgentId,
    pub(crate) session: SessionId,
}

impl SessionKey {
    pub(crate) fn new(agent: impl Into<String>, session: impl Into<String>) -> Self {
        Self {
            agent: AgentId::new(agent),
            session: SessionId::new(session),
        }
    }

    /// The key a notification's params address, read from `sessionId` (ACP)
    /// or `session_id` (QueryMT runtime notifications). `None` when the params
    /// carry no non-empty session id.
    pub(crate) fn from_update(agent: &str, params: &Value) -> Option<Self> {
        let session = params
            .get("sessionId")
            .or_else(|| params.get("session_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())?;
        Some(Self::new(agent, session))
    }
}

impl fmt::Display for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.agent, self.session)
    }
}

/// What a surface asks to open, and what a back stack stores.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SessionRef {
    pub(crate) key: SessionKey,
    pub(crate) cwd: String,
    pub(crate) title: String,
}

/// How a message reaches a session: as a new turn, steering the running one,
/// or queued behind it (design D4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Delivery {
    /// A new turn on an idle session.
    Prompt,
    /// Into the running turn.
    Steer,
    /// After the running turn.
    Queue,
}

impl Delivery {
    /// The JSON-RPC method that carries this delivery.
    pub(crate) fn wire_method(self) -> &'static str {
        match self {
            Self::Prompt => "session/prompt",
            Self::Steer => "_querymt/session/steer",
            Self::Queue => "_querymt/session/queue",
        }
    }

    /// The `delivery` of the pending input this creates, as the agent reports
    /// it in `session/inputState`. A prompt starts a turn and is no pending input.
    pub(crate) fn input_state_name(self) -> Option<&'static str> {
        match self {
            Self::Prompt => None,
            Self::Steer => Some("steer"),
            Self::Queue => Some("queue"),
        }
    }

    /// Reads the `delivery` of a reported pending input.
    pub(crate) fn from_input_state_name(name: &str) -> Option<Self> {
        match name {
            "steer" => Some(Self::Steer),
            "queue" => Some(Self::Queue),
            _ => None,
        }
    }
}

/// What the agent of a session can do, copied from its runtime when the
/// session is linked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionCaps {
    /// Steering and queueing input into a running turn.
    pub(crate) can_control_run: bool,
    /// `querymt/session/toolContent`: full tool content a load shortened.
    pub(crate) tool_content: bool,
    /// `querymt/session/toolImage`: the original of a tool's image preview.
    pub(crate) tool_image: bool,
    /// Workspace undo and redo (`undoStack`, `undo`, `redo`).
    pub(crate) undo: bool,
    /// `querymt/session/discardQueuedInput`.
    pub(crate) discard_queued: bool,
    /// `features.steering_discard`: `discardQueuedInput` also withdraws a
    /// steer the run accepted and has not applied yet.
    pub(crate) steering_discard: bool,
    /// `session/load` accepts a history window.
    pub(crate) history_window: bool,
    /// `features.session_mcp_replace`: `session/resume` replaces the client
    /// MCP servers of a running session (attaching servers works).
    pub(crate) mcp_replace: bool,
    /// `querymt/session/tools`: the session's tool inventory can be read.
    pub(crate) session_tools: bool,
    /// `querymt/remote/attachSession`: a detached remote session can be
    /// reconnected.
    pub(crate) remote_attach: bool,
}

/// The connection an open session talks through. The store hands it over
/// when the session opens and again whenever the connection changes.
#[derive(Clone, Default)]
pub(crate) struct Link {
    pub(crate) rpc: Option<Rc<RpcClient>>,
    /// The agent finished its handshake on this connection.
    pub(crate) connected: bool,
    pub(crate) generation: u64,
    pub(crate) caps: SessionCaps,
    /// Agent description for the diagnostic report of a failed load.
    pub(crate) agent_line: String,
}

/// What an [`OpenSession`] tells the store, delivered after the emitting
/// update ends.
#[derive(Clone, Debug)]
pub(crate) enum OpenSessionEvent {
    /// A prompt turn ended; `error` is the failure to log, if any.
    /// `limits`: a mesh host refused it for a used-up usage limit, with the
    /// limits that ran out (the store, which knows the host, explains it).
    TurnFinished {
        error: Option<String>,
        limits: Option<Vec<crate::store::mesh_access::LimitingQuota>>,
    },
    /// A load ended. `skipped_mcp` is the load response's authoritative list
    /// (`None` when the load failed).
    Loaded {
        skipped_mcp: Option<Vec<SkippedMcp>>,
        title: Option<LoadedTitle>,
    },
    /// The `session/load` request left out attached servers whose secrets
    /// could not be read (the list may be empty: all were readable).
    McpLeftOut {
        unavailable: Vec<(String, SecretError)>,
    },
    /// The session stopped running (a turn ended, from this client or
    /// another): a held MCP change can go out.
    Idle,
    /// The user changed the session's mode in this app and the agent
    /// confirmed it. Changes that arrive from the agent, another client or a
    /// load never emit this: the model follows only the user's own change.
    /// `before` is the model (selection key) the session had, or had last
    /// been asked to change to, when the user changed the mode.
    ModeChanged { mode: String, before: String },
    /// A message did not reach the agent and is shown nowhere: it goes back
    /// to the session's draft.
    Undelivered {
        text: String,
        attachments: Vec<Attachment>,
    },
    /// The user stopped the run: its pending requests are moot.
    Cancelled,
}

#[derive(Clone, Debug)]
pub(crate) struct LoadedTitle {
    pub(crate) value: Option<String>,
    pub(crate) updated_at: Option<String>,
}

/// One open session: its transcript state and the link to its agent. Shared
/// by every surface that shows it, and closed when the last handle drops.
pub(crate) struct OpenSession {
    pub(crate) key: SessionKey,
    pub(crate) view: SessionView,
    /// The worktree the session runs in, as its last load said.
    pub(crate) worktree: Option<crate::store::types::session::Worktree>,
    link: Link,
    /// What `session/load` builds its `mcpServers` from; the store keeps it
    /// current (an open session never reads the store).
    mcp: McpSnapshot,
    /// Bumped by every load: a load whose servers were still being built
    /// when a newer one started (a reload, a reconnect) sends nothing.
    load_seq: u64,
    /// Oldest sequence returned by paging this snapshot, independent of its opaque cursor.
    history_floor: Option<u64>,
    title_patch_seq: u64,
    /// `view.running()` at the last [`Self::note_run_state`].
    was_running: bool,
    /// The model (selection key) this session last had in each mode (mode
    /// id -> key), since it was opened: written when the user leaves a mode
    /// and when the agent confirms a model change, never for a request.
    mode_models: HashMap<String, String>,
    /// A model change asked for while another is unconfirmed. Only the last
    /// one waiting is sent, and only when the session is not on it.
    model_wanted: Option<WantedModel>,
    /// The model (selection key) of the model change in flight.
    model_inflight: Option<String>,
    /// The reconnect of a detached remote session.
    reconnect: ReconnectState,
    /// When the last automatic reconnect started.
    last_auto_reconnect: Option<Instant>,
    /// The agent's last `notice` warning in this run: the reason, if the run
    /// then ends on a limit.
    last_warning: Option<String>,
}

/// The least time between two automatic reconnects of one session.
const AUTO_RECONNECT_INTERVAL: Duration = Duration::from_secs(30);

/// Who asked for a reconnect: the user (the button) or the app (the window
/// became active).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReconnectOrigin {
    Manual,
    Automatic,
}

/// A reconnect of a detached remote session is idle or in flight. At most one
/// runs per session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReconnectState {
    Idle,
    Running { origin: ReconnectOrigin },
}

/// Whether the agent refused a steer because the run it named is over: no
/// run is active (`no_active_run`), or another one is (`run_mismatch`, a
/// queued turn started). Read from the structured error the agent sends
/// (`turn_control`); a failure without it (transport, ambiguous) is not.
fn run_ended_before_steer(error: &crate::rpc::RpcError) -> bool {
    let Some(data) = error.raw().and_then(|raw| raw.get("data")) else {
        return false;
    };
    data.get("category").and_then(Value::as_str) == Some("turn_control")
        && matches!(
            data.get("kind").and_then(Value::as_str),
            Some("no_active_run" | "run_mismatch")
        )
}

/// Whether an automatic reconnect may start at `now`: not before the agent's
/// `retryAfterMs` (counted from the load that reported it), and at most once
/// per [`AUTO_RECONNECT_INTERVAL`] (counted from the last automatic attempt,
/// else from the load).
fn may_retry(now: Instant, last_attempt: Option<Instant>, detached: &Detached) -> bool {
    let cooled_down = detached
        .retry_after
        .is_none_or(|wait| now.saturating_duration_since(detached.loaded_at) >= wait);
    let since = last_attempt.unwrap_or(detached.loaded_at);
    cooled_down && now.saturating_duration_since(since) >= AUTO_RECONNECT_INTERVAL
}

/// A model change waiting for the one in flight.
struct WantedModel {
    /// Selection key.
    key: String,
    /// Catalog entry, when the key resolves.
    model: Option<Model>,
}

impl EventEmitter<OpenSessionEvent> for OpenSession {}

impl OpenSession {
    pub(crate) fn new(view: SessionView, link: Link, mcp: McpSnapshot) -> Self {
        Self {
            key: SessionKey::new(&view.agent_id, &view.session_id),
            was_running: view.running(),
            view,
            link,
            mcp,
            load_seq: 0,
            history_floor: None,
            title_patch_seq: 0,
            mode_models: HashMap::new(),
            model_wanted: None,
            model_inflight: None,
            reconnect: ReconnectState::Idle,
            last_auto_reconnect: None,
            last_warning: None,
            worktree: None,
        }
    }

    /// The model (selection key) the session last had in `mode`.
    pub(crate) fn mode_model(&self, mode: &str) -> Option<&str> {
        self.mode_models.get(mode).map(String::as_str)
    }

    /// The model (selection key) the last model change asked for, while it
    /// is unconfirmed or waiting; `None` when the reported model is the
    /// session's.
    pub(crate) fn intended_model(&self) -> Option<&str> {
        self.model_wanted
            .as_ref()
            .map(|w| w.key.as_str())
            .or(self.model_inflight.as_deref())
    }

    /// The user is leaving the current mode: remember the session's intended
    /// model for it (`reported`, the model the session reports, when no
    /// model change is unconfirmed or waiting), to come back to it. Returns
    /// that model.
    pub(crate) fn leave_mode(&mut self, reported: Option<String>) -> Option<String> {
        let key = self.intended_model().map(str::to_owned).or(reported)?;
        if let Some(mode) = self.view.mode.clone() {
            self.mode_models.insert(mode, key.clone());
        }
        Some(key)
    }

    /// Tell the store when the session turned idle. Called wherever the
    /// run state can change: after a flush, a load, a prompt's start and
    /// end, and a steer or queue answer.
    fn note_run_state(&mut self, cx: &mut Context<Self>) {
        let running = self.view.running();
        if std::mem::replace(&mut self.was_running, running) && !running {
            cx.emit(OpenSessionEvent::Idle);
        }
    }

    /// The attached servers and saved list the next load sends.
    pub(crate) fn set_mcp(&mut self, mcp: McpSnapshot) {
        self.mcp = mcp;
    }

    pub(crate) fn link(&self) -> &Link {
        &self.link
    }

    /// Use `link` from now on (the connection was replaced or dropped).
    pub(crate) fn rebind(&mut self, link: Link, cx: &mut Context<Self>) {
        self.link = link;
        cx.notify();
    }

    // ---- what the agent can do -------------------------------------------

    /// Steering and queueing into a running turn.
    pub(crate) fn can_control_run(&self) -> bool {
        self.link.caps.can_control_run
    }

    /// Full tool content can be fetched after a windowed load.
    pub(crate) fn supports_tool_content(&self) -> bool {
        self.link.caps.tool_content
    }

    /// The original of a tool's image can be fetched.
    pub(crate) fn supports_tool_image(&self) -> bool {
        self.link.caps.tool_image
    }

    /// Request the original image tool call `id` returned
    /// (`querymt/session/toolImage`); `None` when the agent cannot return it
    /// or is not connected. Marks the call as loading it.
    pub(crate) fn request_tool_image(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<impl std::future::Future<Output = Result<Value, String>> + 'static + use<>> {
        if !self.supports_tool_image() {
            return None;
        }
        let rpc = self.link.rpc.clone()?;
        self.view
            .set_tool_fetch(id, Some(ContentFetch::Loading("image")));
        cx.notify();
        Some(rpc.request(
            "_querymt/session/toolImage",
            json!({ "sessionId": self.key.session.as_str(), "toolCallId": id }),
        ))
    }

    /// Queued messages can be removed before they start.
    pub(crate) fn can_discard_queued(&self) -> bool {
        self.link.caps.discard_queued
    }

    /// Steering the run accepted can be withdrawn before the run applies it.
    pub(crate) fn can_withdraw_steering(&self) -> bool {
        self.link.caps.discard_queued && self.link.caps.steering_discard
    }

    /// Workspace undo and redo: a writable session on an agent that has them.
    pub(crate) fn supports_undo(&self) -> bool {
        self.link.caps.undo && self.view.access.is_none()
    }

    // ---- feeding -----------------------------------------------------------

    pub(crate) fn queue_title_patch(&mut self, params: &Value, cx: &mut Context<Self>) {
        self.title_patch_seq += 1;
        self.view.queue_session_update(params);
        self.schedule_flush(cx);
    }

    /// Keep the text of a `notice` warning. It is shown only when the run
    /// ends on a limit: the agent also warns about other things.
    pub(crate) fn keep_warning(&mut self, params: &Value) {
        let update = &params["update"];
        if update["sessionUpdate"] == "notice" && update["severity"] == "warning" {
            let text = update["description"].as_str().or(update["title"].as_str());
            self.last_warning = text.map(str::to_owned);
        }
    }

    /// Say why a run ended on a limit when no prompt of this app waits for
    /// its answer (a queued message, another client's prompt); for a prompt
    /// [`Self::finish_prompt`] says it.
    pub(crate) fn note_unprompted_stop(&mut self, state: &Value) {
        if self.view.prompting || state["state"] != "idle" {
            return;
        }
        if let Some(reason) = self.last_warning.take()
            && matches!(
                state["stopReason"].as_str(),
                Some("max_tokens" | "max_turn_requests")
            )
        {
            self.view.flush();
            self.view.push_notice(format!("Stopped: {reason}"), true);
        }
    }

    /// Apply the queued inputs once, a frame from now: a burst of chunks is
    /// one batch, one change report and one repaint (design D6). Prompt,
    /// history and load actions feed at once, which flushes the queue first,
    /// so order is kept.
    pub(crate) fn schedule_flush(&mut self, cx: &mut Context<Self>) {
        if !self.view.claim_flush() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(SESSION_FLUSH_MS))
                .await;
            let _ = this.update(cx, |o, cx| {
                o.view.flush_done();
                o.view.flush();
                o.note_run_state(cx);
                cx.notify();
            });
        })
        .detach();
    }

    // ---- load --------------------------------------------------------------

    /// `session/load`: build the transcript from the snapshot. A load that
    /// ends after the last handle dropped is ignored.
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        let Some(rpc) = self.link.rpc.clone().filter(|_| self.link.connected) else {
            self.view.error = Some("The agent of this session is not connected.".into());
            cx.notify();
            return;
        };
        let windowed = self.link.caps.history_window;
        self.view.loading = true;
        cx.notify();

        let mut params = json!({
            "sessionId": self.key.session.as_str(),
            "cwd": self.view.cwd,
            "mcpServers": [],
        });
        if windowed {
            params["_meta"] = json!({ "querymt": { "loadWindow": { "maxTurns": 20, "maxBytes": 1048576, "truncateBytes": 32768 } } });
        }
        let mcp = self.mcp.clone();
        self.load_seq += 1;
        self.history_floor = None;
        self.view.history_loading = false;
        let load_seq = self.load_seq;
        let title_patch_seq = self.title_patch_seq;
        let agent_line = self.link.agent_line.clone();
        let load_span = tracing::info_span!(
            "session.open",
            session.windowed = windowed,
            session.items = tracing::field::Empty,
            session.apply_ms = tracing::field::Empty,
            session.error = tracing::field::Empty,
        );
        cx.spawn(async move |this, cx| {
            // The attached servers, read from the credential store off the UI
            // thread. Nothing to read: the request goes out at once.
            let mut request_params = params.clone();
            if mcp.needs_build() {
                let built = cx
                    .background_executor()
                    .spawn(async move { mcp.build() })
                    .await;
                let names: Vec<_> = built.servers.iter().map(|s| s["name"].clone()).collect();
                // The copyable report of a failed load names the servers, never
                // their settings.
                request_params["mcpServers"] = names.into();
                params["mcpServers"] = built.servers.into();
                let unavailable = built.unavailable;
                // The session closed, or a newer load replaced this one, while
                // the servers were built: send nothing, record nothing.
                let current = this.update(cx, |o, cx| {
                    let current = o.load_seq == load_seq;
                    if current {
                        cx.emit(OpenSessionEvent::McpLeftOut { unavailable });
                    }
                    current
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
            let started = now_ms();
            let result = rpc
                .request_detailed("session/load", params)
                .instrument(load_span.clone())
                .await;
            let elapsed_ms = now_ms() - started;
            let apply_started = now_ms();
            let job = this
                .update(cx, |o, cx| {
                    // A newer load replaced this one: its answer is not shown.
                    if o.load_seq != load_seq {
                        return None;
                    }
                    let mut job = None;
                    let mut skipped = None;
                    let mut title = None;
                    match result {
                        Ok(mut v) => {
                            if o.title_patch_seq != title_patch_seq
                                && let Some(meta) =
                                    v.get_mut("_meta").and_then(Value::as_object_mut)
                            {
                                meta.remove("title");
                            }
                            title = v
                                .pointer("/_meta/title")
                                .filter(|v| v.is_string() || v.is_null())
                                .map(|value| LoadedTitle {
                                    value: value.as_str().map(str::to_owned),
                                    updated_at: v
                                        .pointer("/_meta/updatedAt")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned),
                                });
                            skipped = Some(mcp_notice::from_response(&v));
                            o.worktree = crate::store::types::session::Worktree::of_load(&v);
                            // The core takes the whole response (its snapshot, run
                            // state, history window and options). A large one is
                            // decoded off the UI thread: the view keeps loading and
                            // queues inputs behind it (design D6; native only).
                            let big =
                                !cfg!(target_arch = "wasm32") && json_size(&v) > HYDRATE_BYTES;
                            let v = if big {
                                match o.view.begin_load(v) {
                                    Ok(started) => {
                                        job = Some(started);
                                        None
                                    }
                                    Err(v) => Some(v),
                                }
                            } else {
                                Some(v)
                            };
                            if let Some(v) = v {
                                o.view.loading = false;
                                o.view.load(v);
                            }
                        }
                        Err(err) => {
                            o.view.loading = false;
                            let code = err.raw().and_then(|raw| raw.pointer("/data/code"));
                            o.view.error = Some(if code.is_some_and(|c| c == "conflicting_cwd") {
                                format!(
                                    "This session does not belong to the folder {}. Refresh the \
                                     session list and open it from there.",
                                    o.view.cwd
                                )
                            } else {
                                format!("Could not load the session: {err}")
                            });
                            o.view.error_details = Some(load_error_report(
                                &agent_line,
                                &request_params,
                                &err,
                                elapsed_ms,
                            ));
                        }
                    }
                    if let Some(job) = job {
                        Some((job, skipped, title))
                    } else {
                        o.finish_loaded(&load_span, skipped, title, cx);
                        None
                    }
                })
                .ok()
                .flatten();
            if let Some((job, skipped, title)) = job {
                let hydrated = cx
                    .background_executor()
                    .spawn(async move { job.hydrate() })
                    .await;
                let _ = this.update(cx, |o, cx| {
                    if o.load_seq != load_seq {
                        return;
                    }
                    o.view.loading = false;
                    o.view.finish_load(hydrated);
                    let title = title.filter(|_| o.title_patch_seq == title_patch_seq);
                    o.finish_loaded(&load_span, skipped, title, cx);
                });
            }
            load_span.record("session.apply_ms", now_ms() - apply_started);
        })
        .detach();
    }

    /// What follows a finished load, inline or hydrated.
    fn finish_loaded(
        &mut self,
        span: &tracing::Span,
        skipped_mcp: Option<Vec<SkippedMcp>>,
        title: Option<LoadedTitle>,
        cx: &mut Context<Self>,
    ) {
        span.record("session.items", self.view.items.len());
        if let Some(err) = &self.view.error {
            span.record("session.error", err.as_str());
        }
        self.refresh_undo_stack(cx);
        self.note_run_state(cx);
        cx.emit(OpenSessionEvent::Loaded { skipped_mcp, title });
        cx.notify();
    }

    /// Close and load again: a fresh transcript for the same session. The
    /// phase carries over.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let old = &self.view;
        let mut view = SessionView::new(&old.agent_id, &old.session_id, &old.cwd, &old.title);
        view.phase = old.phase.clone();
        self.view = view;
        self.load(cx);
    }

    // ---- detached remote session ---------------------------------------------

    /// A manual reconnect is in flight (the button shows it).
    pub(crate) fn reconnecting(&self) -> bool {
        self.reconnect
            == ReconnectState::Running {
                origin: ReconnectOrigin::Manual,
            }
    }

    /// Whether a detached session can be reconnected from here.
    pub(crate) fn can_reconnect(&self) -> bool {
        self.link.caps.remote_attach
            && self
                .view
                .remote_link
                .as_ref()
                .is_some_and(|link| link.detached.is_some())
    }

    /// A prompt or option change of the session succeeded: the agent
    /// connected the owner for it, so the session is no longer detached.
    pub(crate) fn note_owner_reached(&mut self) {
        if let Some(link) = &mut self.view.remote_link {
            link.detached = None;
        }
    }

    /// Reconnect a detached remote session (`_querymt/remote/attachSession`).
    pub(crate) fn reconnect(&mut self, origin: ReconnectOrigin, cx: &mut Context<Self>) {
        self.reconnect_at(origin, Instant::now(), cx);
    }

    /// [`Self::reconnect`] at `now`. A manual attempt shows its busy state and
    /// its failure; an automatic one runs only when [`may_retry`] says so and
    /// leaves the view as it was unless it attaches. A result is applied only
    /// if no load started since and the session is still detached.
    pub(crate) fn reconnect_at(
        &mut self,
        origin: ReconnectOrigin,
        now: Instant,
        cx: &mut Context<Self>,
    ) {
        if !self.can_reconnect() || self.reconnect != ReconnectState::Idle {
            return;
        }
        let Some(rpc) = self.link.rpc.clone().filter(|_| self.link.connected) else {
            return;
        };
        let Some(link) = self.view.remote_link.as_ref() else {
            return;
        };
        let Some(detached) = link.detached.as_ref() else {
            return;
        };
        if origin == ReconnectOrigin::Automatic {
            if !may_retry(now, self.last_auto_reconnect, detached) {
                return;
            }
            self.last_auto_reconnect = Some(now);
        }
        let request = rpc.request(
            "_querymt/remote/attachSession",
            json!({
                "session_id": self.key.session.as_str(),
                "node_id": link.node_id,
            }),
        );
        self.reconnect = ReconnectState::Running { origin };
        let load_seq = self.load_seq;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |o, cx| o.finish_reconnect(origin, load_seq, result, cx));
        })
        .detach();
    }

    fn finish_reconnect(
        &mut self,
        origin: ReconnectOrigin,
        load_seq: u64,
        result: Result<Value, String>,
        cx: &mut Context<Self>,
    ) {
        self.reconnect = ReconnectState::Idle;
        let still_detached = self.load_seq == load_seq
            && self
                .view
                .remote_link
                .as_ref()
                .is_some_and(|link| link.detached.is_some());
        if still_detached {
            match result {
                Ok(info) if info.get("attached").and_then(Value::as_bool) == Some(true) => {
                    self.note_owner_reached();
                    self.view.apply_config(info.get("config_options"));
                    self.load(cx);
                }
                _ if origin == ReconnectOrigin::Manual => {
                    if let Some(detached) = self
                        .view
                        .remote_link
                        .as_mut()
                        .and_then(|link| link.detached.as_mut())
                    {
                        detached.still_unreachable = true;
                    }
                }
                _ => {}
            }
        }
        cx.notify();
    }

    // ---- older history -----------------------------------------------------

    pub(crate) fn has_older_history(&self) -> bool {
        self.view.history_more
            && self.view.history_before.is_some()
            && self.view.history_error.is_none()
            && self.link.connected
            && self.link.rpc.is_some()
    }

    /// Fetch and prepend one page when the user scrolls near the top.
    pub(crate) fn load_older(&mut self, cx: &mut Context<Self>) {
        self.page_history(false, cx);
    }

    pub(crate) fn load_older_for_restore(&mut self, cx: &mut Context<Self>) {
        if self.has_older_history() {
            self.page_history(true, cx);
        }
    }

    fn page_history(&mut self, restoring: bool, cx: &mut Context<Self>) {
        let view = &mut self.view;
        if view.loading || view.history_loading || view.history_error.is_some() {
            return;
        }
        let Some(before) = view.history_before.clone() else {
            return;
        };
        let Some(rpc) = self.link.rpc.clone() else {
            return;
        };
        view.history_loading = true;
        cx.notify();
        let req = rpc.request(
            "_querymt/session/history",
            json!({
                "sessionId": self.key.session.as_str(),
                "before": before,
                "loadWindow": { "maxTurns": 20, "maxBytes": 1048576, "truncateBytes": 32768 },
            }),
        );
        let load_seq = self.load_seq;
        cx.spawn(async move |this, cx| {
            let result = req.await;
            let _ = this.update(cx, |o, cx| {
                if o.load_seq != load_seq {
                    return;
                }
                o.view.history_loading = false;
                match result {
                    Ok(page) => {
                        let events = page["events"].as_array();
                        let floor = events
                            .into_iter()
                            .flatten()
                            .filter_map(|event| event["session_seq"].as_u64())
                            .min();
                        let repeats_events =
                            !floor.is_some_and(|seq| o.history_floor.is_none_or(|old| seq < old));
                        // The core merges the page and moves the cursor. A restore
                        // may keep asking, so require progress even on a bad peer.
                        o.view.history_page(&page);
                        if restoring
                            && o.view.history_more
                            && (repeats_events || o.view.history_before.as_deref() == Some(&before))
                        {
                            o.view.history_error =
                                Some("The older history page did not advance.".into());
                            crate::telemetry::record_history_load("error");
                        } else {
                            o.history_floor = o.history_floor.into_iter().chain(floor).min();
                            crate::telemetry::record_history_load("ok");
                            tracing::info!(
                                events = events.map_or(0, Vec::len),
                                "older history page loaded"
                            );
                        }
                    }
                    // An undo voided the cursor. Reload for manual paging only:
                    // an automatic restore must not restart itself indefinitely.
                    Err(err) if !restoring && err.contains("history_changed") => {
                        crate::telemetry::record_history_load("history_changed");
                        cx.notify();
                        o.reload(cx);
                        return;
                    }
                    Err(err) => {
                        crate::telemetry::record_history_load("error");
                        tracing::warn!(error = %err, "older history page failed");
                        o.view.history_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Clear a failed older-history fetch and try again.
    pub(crate) fn retry_older(&mut self, cx: &mut Context<Self>) {
        self.view.history_error = None;
        self.load_older(cx);
    }

    // ---- tool content ------------------------------------------------------

    /// Fetch the complete `part` (`result` or `arguments`) of tool call `id`,
    /// which a windowed load shortened.
    pub(crate) fn load_tool_content(
        &mut self,
        id: &str,
        part: &'static str,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_tool_content() {
            return;
        }
        let Some(rpc) = self.link.rpc.clone() else {
            return;
        };
        let Some(call) = self.view.truncated_tool(id) else {
            return;
        };
        let shortened = match part {
            "result" => call.truncated_result.is_some(),
            _ => call.truncated_args.is_some(),
        };
        if !shortened || matches!(call.fetch, Some(ContentFetch::Loading(_))) {
            return;
        }
        let id = id.to_owned();
        self.view
            .set_tool_fetch(&id, Some(ContentFetch::Loading(part)));
        cx.notify();
        let request = rpc.request(
            "_querymt/session/toolContent",
            json!({ "sessionId": self.key.session.as_str(), "toolCallId": id, "part": part }),
        );
        cx.spawn(async move |this, cx| {
            let result = request.await.and_then(|v| {
                v.get("content")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| "The agent returned no content.".to_string())
            });
            let _ = this.update(cx, |o, cx| {
                match result {
                    Ok(content) => o.view.set_full_tool_content(&id, part, content),
                    Err(error) => {
                        tracing::warn!(%error, tool = %id, part, "tool content fetch failed");
                        o.view.set_tool_fetch(
                            &id,
                            Some(ContentFetch::Failed(format!(
                                "Could not load the full {}: {error}",
                                if part == "result" {
                                    "output"
                                } else {
                                    "parameters"
                                }
                            ))),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- undo and redo -----------------------------------------------------

    /// Fetch the workspace undo stack (`querymt/session/undoStack`).
    pub(crate) fn refresh_undo_stack(&mut self, cx: &mut Context<Self>) {
        if !self.supports_undo() {
            return;
        }
        let Some(rpc) = self.link.rpc.clone() else {
            return;
        };
        let req = rpc.request(
            "_querymt/session/undoStack",
            json!({ "session_id": self.key.session.as_str() }),
        );
        cx.spawn(async move |this, cx| {
            let Ok(resp) = req.await else { return };
            let _ = this.update(cx, |o, cx| {
                o.view.set_undo_stack(&UndoFrame::parse_stack(&resp));
                cx.notify();
            });
        })
        .detach();
    }

    /// Revert the workspace to before the user turn `message_id` (and every
    /// later turn), then reload the transcript. `blocked`: the store has a
    /// reason not to rewrite history now (a fork is being created).
    pub(crate) fn undo_to(&mut self, message_id: String, blocked: bool, cx: &mut Context<Self>) {
        self.start_undo_op(Some(message_id), blocked, cx);
    }

    /// Re-apply the most recently undone turn (`querymt/session/redo`).
    pub(crate) fn redo(&mut self, blocked: bool, cx: &mut Context<Self>) {
        self.start_undo_op(None, blocked, cx);
    }

    /// `target`: undo to that turn; `None`: redo.
    fn start_undo_op(&mut self, target: Option<String>, blocked: bool, cx: &mut Context<Self>) {
        let undo = target.is_some();
        let supported = self.supports_undo();
        let view = &mut self.view;
        if view.loading || view.running() || view.undo_pending || blocked {
            return;
        }
        if !supported {
            view.push_notice("This agent does not support workspace undo and redo.", true);
            cx.notify();
            return;
        }
        let (method, params) = if let Some(target) = target {
            if view.undo_affected_turns(&target).is_none() {
                return;
            }
            (
                "_querymt/session/undo",
                json!({ "session_id": view.session_id, "message_id": target }),
            )
        } else {
            if view.undo_stack.is_empty() {
                return;
            }
            (
                "_querymt/session/redo",
                json!({ "session_id": view.session_id }),
            )
        };
        let Some(rpc) = self.link.rpc.clone() else {
            return;
        };
        view.undo_pending = true;
        cx.notify();
        let req = rpc.request(method, params);
        cx.spawn(async move |this, cx| {
            let result = req.await;
            let _ = this.update(cx, |o, cx| o.finish_undo_op(undo, result, cx));
        })
        .detach();
    }

    fn finish_undo_op(
        &mut self,
        undo: bool,
        result: Result<Value, String>,
        cx: &mut Context<Self>,
    ) {
        let view = &mut self.view;
        view.undo_pending = false;
        let what = if undo { "Undo" } else { "Redo" };
        let resp = match result {
            Ok(resp) => resp,
            Err(err) => {
                view.push_notice(format!("{what} failed: {err}"), true);
                cx.notify();
                return;
            }
        };
        view.set_undo_stack(&UndoFrame::parse_stack(&resp));
        if resp.get("success").and_then(Value::as_bool) != Some(true) {
            let msg = resp
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| format!("{what} failed."), str::to_owned);
            view.push_notice(msg, true);
            cx.notify();
            return;
        }
        let notice = if undo {
            let n = resp
                .get("reverted_files")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            match n {
                0 => "Turn undone.".to_string(),
                1 => "Undid 1 changed file.".to_string(),
                n => format!("Undid {n} changed files."),
            }
        } else {
            "Turn restored.".to_string()
        };
        // History changed: reload the transcript, then show the result.
        self.reload(cx);
        self.view.after_load_notice = Some(notice);
    }

    // ---- prompts -----------------------------------------------------------

    /// Send a prompt. While a turn runs on an agent with turn control,
    /// `delivery` (steer or queue) picks the QueryMT extension.
    pub(crate) fn send(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        delivery: Delivery,
        image_mode: ImageSendMode,
        cx: &mut Context<Self>,
    ) {
        let control = self.can_control_run();
        let Some(rpc) = self.link.rpc.clone() else {
            self.view.push_notice("The agent is not connected.", true);
            cx.emit(OpenSessionEvent::Undelivered { text, attachments });
            cx.notify();
            return;
        };
        let content = prompt_content(&text, &attachments, image_mode);
        if !(self.view.running() && control) {
            self.start_prompt(&content, cx);
            cx.notify();
            return;
        }
        // A recognised command can't steer, it queues; a command that does
        // not accept queueing waits for the turn to end (the pane blocks it
        // first, this guards other callers). Any other text, a path
        // included, follows the caller's delivery.
        let command = super::commands::recognise(&text, &self.view.slash_commands)
            .map(super::commands::CommandTraits::of);
        if command.is_some_and(|c| !c.accepts_queue) {
            self.view.push_notice("Available when the turn ends", true);
            cx.notify();
            return;
        }
        let wanted = if command.is_some() || delivery == Delivery::Queue {
            Delivery::Queue
        } else {
            Delivery::Steer
        };
        let input_id = super::next_client_id();
        // The message waits in the activity dock; the agent echoes it into
        // the transcript once it is applied (steer) or started (queue).
        self.view.add_pending_input(PendingInput {
            input_id: input_id.clone(),
            delivery: wanted.input_state_name().unwrap_or_default().into(),
            state: "sending".into(),
            text: text.clone(),
            attachments: attachments.len(),
            discard_pending: false,
        });
        let known_run = self.view.run_id.clone();
        let session_id = self.key.session.to_string();
        // Open until the answer: a message that fails after the user went to
        // another session is not lost.
        let open = cx.entity();
        cx.notify();
        cx.spawn(async move |_, cx| {
            // Steering must name the active run (`expected_run_id`); ask the
            // agent for it, falling back to the last one we saw.
            let mut delivery = wanted;
            let mut run_id = known_run;
            // The run was finishing when asked: it may end before the steer
            // reaches it.
            let mut closing = false;
            if delivery == Delivery::Steer {
                let state = rpc
                    .request(
                        "_querymt/session/runtimeState",
                        json!({ "session_id": session_id }),
                    )
                    .await;
                if let Ok(rt) = &state {
                    run_id = rt
                        .get("active_run_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or(run_id);
                    let phase = rt.get("phase").and_then(Value::as_str).unwrap_or_default();
                    let steerable = rt.get("steerable").and_then(Value::as_bool).unwrap_or(true);
                    // A run that is finishing (`closing`) still takes a steer:
                    // the agent runs it as the next turn, ahead of queued input.
                    if !steerable || phase == "cancel_requested" {
                        run_id = None;
                    }
                    closing = phase == "closing";
                    open.update(cx, |o, cx| {
                        o.view.apply_runtime(rt);
                        o.view.sync_inputs();
                        o.note_run_state(cx);
                        cx.notify();
                    });
                }
                // No steerable run: queue instead, as desktop does.
                if run_id.is_none() {
                    delivery = Delivery::Queue;
                }
            }
            let params =
                json!({ "session_id": session_id, "prompt": content, "client_input_id": input_id });
            let mut steer = params.clone();
            if let (Delivery::Steer, Some(run)) = (delivery, &run_id) {
                steer["expected_run_id"] = json!(run);
            }
            let mut result = rpc.request_detailed(delivery.wire_method(), steer).await;
            // The finishing run ended first and the agent says so: send it
            // once more as a queued input (same content and id, no run
            // named), a new turn rather than a failed message. Never for any
            // other failure, nor without the agent's answer.
            if delivery == Delivery::Steer
                && closing
                && result.as_ref().is_err_and(run_ended_before_steer)
            {
                delivery = Delivery::Queue;
                result = rpc.request_detailed(delivery.wire_method(), params).await;
            }
            let result = result.map_err(|e| e.to_string());
            open.update(cx, |o, cx| {
                let view = &mut o.view;
                match &result {
                    Err(err) => {
                        cx.emit(OpenSessionEvent::Undelivered { text, attachments });
                        view.set_input_state(
                            &input_id,
                            delivery.input_state_name().unwrap_or_default(),
                            "failed",
                        );
                        view.push_notice(format!("Could not deliver the message: {err}"), true);
                    }
                    Ok(v) => {
                        let status = v.get("status").and_then(Value::as_str).unwrap_or_default();
                        let id = v
                            .pointer("/data/input_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&input_id)
                            .to_string();
                        view.rekey_input(&input_id, &id);
                        let state = match status {
                            "steered" => "accepted",
                            "queued" => "queued",
                            // The session went idle meanwhile: it runs as a new turn.
                            _ => "started",
                        };
                        let delivery = if status == "queued" {
                            Delivery::Queue
                        } else {
                            delivery
                        };
                        view.set_input_state(
                            &id,
                            delivery.input_state_name().unwrap_or_default(),
                            state,
                        );
                        // A notification may have overtaken this response.
                        view.apply_input_notes(&id, &input_id);
                        if status == "started" {
                            view.phase = "starting".into();
                            view.sync_inputs();
                        }
                    }
                }
                // A turn started here: its end must be seen as one.
                o.note_run_state(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Start a turn: show the prompt at once, mark the session prompting and
    /// send `session/prompt` with a `client_prompt_id`, so the agent's echo
    /// replaces the optimistic row. The turn completes in a background task
    /// that ends in [`Self::finish_prompt`]. The one place a turn is started,
    /// for a first prompt (launch) and later ones (send).
    pub(crate) fn start_prompt(&mut self, content: &[Value], cx: &mut Context<Self>) {
        let Some(rpc) = self.link.rpc.clone() else {
            self.view.push_notice("The agent is not connected.", true);
            return;
        };
        let prompt_id = super::next_client_id();
        self.view.prompt_optimistic(&prompt_id, content);
        self.view.prompting = true;
        self.view.sync_inputs();
        self.note_run_state(cx);
        let turn = rpc.request_detailed(
            Delivery::Prompt.wire_method(),
            json!({
                "sessionId": self.key.session.as_str(),
                "prompt": content,
                "_meta": { "querymt": { "client_prompt_id": prompt_id } },
            }),
        );
        let content = content.to_vec();
        cx.spawn(async move |this, cx| {
            let result = turn.await;
            let _ = this.update(cx, |o, cx| o.finish_prompt(&prompt_id, content, result, cx));
        })
        .detach();
    }

    /// Send the failed prompt `client_prompt_id` again, as it was. Its card
    /// goes; a new failure brings a new one under the new prompt. Without a
    /// connection the card stays, and a note says why nothing was sent.
    pub(crate) fn retry_failed(&mut self, client_prompt_id: &str, cx: &mut Context<Self>) {
        if self.view.running() || self.view.prompting {
            return;
        }
        let Some(failure) = self.view.failure(client_prompt_id) else {
            return;
        };
        if self.link.rpc.is_none() {
            self.view.push_notice("The agent is not connected.", true);
            cx.notify();
            return;
        }
        self.dismiss_failure(client_prompt_id, cx);
        self.start_prompt(&failure.prompt, cx);
        cx.notify();
    }

    /// Hide the card of the failed prompt `client_prompt_id`.
    pub(crate) fn dismiss_failure(&mut self, client_prompt_id: &str, cx: &mut Context<Self>) {
        if self.view.dismiss_failure(client_prompt_id) {
            cx.notify();
        }
    }

    /// The turn of prompt `client_prompt_id` ended.
    fn finish_prompt(
        &mut self,
        client_prompt_id: &str,
        content: Vec<Value>,
        result: Result<Value, crate::rpc::RpcError>,
        cx: &mut Context<Self>,
    ) {
        // A mesh host refused the model for a used-up usage limit.
        let limits = result
            .as_ref()
            .err()
            .and_then(|e| e.raw())
            .and_then(crate::store::mesh_access::quota_exhausted);
        // Why it failed, with the provider's words, for its card; recorded
        // before the core marks the prompt failed, which draws the card.
        if limits.is_none()
            && let Err(e) = &result
        {
            let failure = super::failure::PromptFailure::of(&e.to_string(), e.raw(), content);
            self.view.record_failure(client_prompt_id, failure);
        }
        let result = result.map_err(|e| {
            if limits.is_some() {
                "Usage limit reached.".to_string()
            } else {
                super::failure::PromptFailure::of(&e.to_string(), e.raw(), Vec::new()).summary()
            }
        });
        let stopped = self.last_warning.take().map(|r| format!("Stopped: {r}"));
        let view = &mut self.view;
        view.prompting = false;
        if result.is_ok() {
            self.note_owner_reached();
        }
        let view = &mut self.view;
        // The outcome goes to the core in order with everything else: the
        // prompt is linked to its echo by id, or marked failed.
        match &result {
            Ok(v) => view.prompt_completed(
                Some(client_prompt_id),
                v.pointer("/_meta/querymt/messageId")
                    .and_then(Value::as_str),
                v.get("stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn"),
            ),
            Err(err) => view.prompt_failed(client_prompt_id, err),
        }
        view.sync_inputs();
        match &result {
            // The store adds the card that explains a limit; any other
            // failure has its card under the prompt.
            Err(_) => {}
            Ok(v) => match v.get("stopReason").and_then(Value::as_str) {
                Some("cancelled") => view.push_notice("Stopped.", false),
                Some("max_tokens") => view.push_notice(
                    stopped.unwrap_or("Stopped: the model hit its token limit.".into()),
                    true,
                ),
                // A step limit, a turn limit or a blocked delegation.
                Some("max_turn_requests") => view.push_notice(
                    stopped.unwrap_or(
                        "Stopped: the agent ended this run early, for example at a step or turn limit."
                            .into(),
                    ),
                    true,
                ),
                Some("refusal") => view.push_notice(
                    "The model declined this request. It is left out of the next one.",
                    true,
                ),
                _ => {}
            },
        }
        // A finished turn adds an undo target and drops stale redo frames.
        self.refresh_undo_stack(cx);
        self.note_run_state(cx);
        cx.emit(OpenSessionEvent::TurnFinished {
            error: result.err(),
            limits,
        });
        cx.notify();
    }

    /// `session/cancel` for the running turn.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(rpc) = &self.link.rpc {
            rpc.notify(
                "session/cancel",
                json!({ "sessionId": self.key.session.as_str() }),
            );
        }
        cx.emit(OpenSessionEvent::Cancelled);
    }

    /// Remove a queued message before it starts (`querymt/session/discardQueuedInput`).
    pub(crate) fn discard_queued(&mut self, input_id: &str, cx: &mut Context<Self>) {
        let Some(rpc) = self.link.rpc.clone() else {
            return;
        };
        // A queued message, or (when the agent can withdraw it) steering the
        // run accepted and has not applied yet.
        let withdraw = self.can_withdraw_steering();
        let Some(delivery) = self
            .view
            .pending_inputs
            .iter()
            .find(|i| {
                i.input_id == input_id
                    && !i.discard_pending
                    && (i.state == "queued" || (withdraw && i.state == "accepted"))
            })
            .map(|i| i.delivery.clone())
        else {
            return;
        };
        self.view.set_discard_pending(input_id, true);
        let input_id = input_id.to_string();
        let req = rpc.request(
            "_querymt/session/discardQueuedInput",
            json!({ "session_id": self.key.session.as_str(), "input_id": input_id }),
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = req.await;
            let _ = this.update(cx, |o, cx| {
                match result {
                    Ok(reply)
                        if reply.get("status").and_then(Value::as_str) == Some("discarded") =>
                    {
                        o.view.set_input_state(&input_id, &delivery, "discarded");
                    }
                    // Too late: the run applied it or the turn started. It is
                    // not removed; the agent's notification settles it.
                    Ok(_) => o.view.set_discard_pending(&input_id, false),
                    Err(err) => {
                        o.view.set_discard_pending(&input_id, false);
                        o.view
                            .push_notice(format!("Could not remove the message: {err}"), true);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- options -----------------------------------------------------------

    /// Change a session config option (`session/set_config_option`); an empty
    /// `config_id` means the mode of an agent that only has `session/set_mode`.
    /// For `model`, `value` is a selection key and `model` its catalog entry,
    /// so the model on the chosen machine is sent. A model change while
    /// another is unconfirmed waits for it (the last one waiting wins).
    /// `follow` marks a mode change made by the user, with the model the
    /// session had when it was made: once the agent confirms it,
    /// [`OpenSessionEvent::ModeChanged`] tells the store.
    pub(crate) fn set_option(
        &mut self,
        config_id: &str,
        value: &str,
        model: Option<Model>,
        follow: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.link.rpc.clone() else {
            return;
        };
        if config_id == "model" {
            if self.view.pending_options.contains("model") {
                self.model_wanted = Some(WantedModel {
                    key: value.to_string(),
                    model,
                });
                cx.notify();
                return;
            }
            self.model_inflight = Some(value.to_string());
        }
        let selection = value.to_string();
        let session_id = self.key.session.to_string();
        let key = if config_id.is_empty() {
            "mode".to_string()
        } else {
            config_id.to_string()
        };
        // The model by selection key: its id goes on the wire, its catalog
        // entry (with the node) in `_meta`.
        let wire = model.as_ref().map_or(value, |m| m.id.as_str()).to_string();
        self.view.pending_options.insert(key.clone());
        let req = if config_id.is_empty() {
            rpc.request(
                "session/set_mode",
                json!({ "sessionId": session_id, "modeId": wire }),
            )
        } else {
            let mut params =
                json!({ "sessionId": session_id, "configId": config_id, "value": wire });
            if let Some(model) = &model {
                let mut entry = model.raw.clone();
                if let Some(obj) = entry.as_object_mut() {
                    obj.remove("availability");
                }
                params["_meta"] = json!({ "querymt": { "modelEntry": entry } });
            }
            rpc.request("session/set_config_option", params)
        };
        let config_id = config_id.to_string();
        let node = model.and_then(|m| m.node_id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = req.await;
            let _ =
                this.update(cx, |o, cx| {
                    let view = &mut o.view;
                    view.pending_options.remove(&key);
                    let ok = result.is_ok();
                    if ok {
                        o.note_owner_reached();
                    }
                    let view = &mut o.view;
                    match result {
                        Ok(resp) => {
                            if config_id.is_empty() {
                                view.mode = Some(wire.clone());
                            } else if resp.get("configOptions").is_some() {
                                view.apply_config(resp.get("configOptions"));
                                // A confirmation without the model entry names
                                // the model but not its machine: keep the choice.
                                if config_id == "model"
                                    && !view.model_has_entry()
                                    && view.model.as_deref() == Some(wire.as_str())
                                {
                                    view.model_node = node.clone();
                                }
                            } else {
                                if let Some(o) = view.options.iter_mut().find(|o| {
                                    o.get("id").and_then(Value::as_str) == Some(&config_id)
                                }) {
                                    o["currentValue"] = Value::String(wire.clone());
                                }
                                match config_id.as_str() {
                                    "model" => {
                                        view.model = Some(wire.clone());
                                        view.model_node = node.clone();
                                    }
                                    "mode" => view.mode = Some(wire.clone()),
                                    _ => {}
                                }
                            }
                        }
                        Err(err) => view.push_notice(
                            format!(
                                "Could not change {}: {err}",
                                if config_id.is_empty() {
                                    "mode"
                                } else {
                                    &config_id
                                }
                            ),
                            true,
                        ),
                    }
                    if config_id == "model" {
                        // Confirmed, the model is what the session has in the
                        // mode it is in now. While a mode change is
                        // unconfirmed the shown mode may already be its
                        // destination, whose memory the follow still reads;
                        // the mode left was written by `leave_mode`.
                        o.model_inflight = None;
                        if ok
                            && !o.view.mode_change_pending()
                            && let Some(mode) = o.view.mode.clone()
                        {
                            o.mode_models.insert(mode, selection);
                        }
                    }
                    if ok && let Some(before) = follow {
                        let mode = wire.clone();
                        cx.emit(OpenSessionEvent::ModeChanged { mode, before });
                    }
                    if config_id == "model" {
                        o.send_model_wanted(cx);
                    }
                    cx.notify();
                });
        })
        .detach();
    }

    /// After a model change ended, success or not: send the one that waited,
    /// unless the session already has that model.
    fn send_model_wanted(&mut self, cx: &mut Context<Self>) {
        let Some(wanted) = self.model_wanted.take() else {
            return;
        };
        if wanted.is_on(&self.view) {
            return;
        }
        self.set_option("model", &wanted.key, wanted.model, None, cx);
    }
}

impl WantedModel {
    /// Whether `view` is on this model already (on its machine, when the
    /// catalog entry names one).
    fn is_on(&self, view: &SessionView) -> bool {
        match &self.model {
            Some(m) => view.model.as_deref() == Some(m.id.as_str()) && view.model_node == m.node_id,
            None => view.model.as_deref() == Some(self.key.as_str()),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use serde_json::json;

    use super::*;

    fn model(id: &str) -> Model {
        Model {
            id: id.into(),
            label: id.into(),
            provider: "p".into(),
            model: id.into(),
            node_id: None,
            node: None,
            context: None,
            modalities: Vec::new(),
            raw: json!({ "id": id }),
        }
    }

    /// A session on model `m0` over a channel the test reads and answers.
    fn bare(
        cx: &mut TestAppContext,
    ) -> (
        Entity<OpenSession>,
        Rc<RpcClient>,
        async_channel::Receiver<String>,
    ) {
        let (sender, requests) = async_channel::unbounded();
        let rpc = RpcClient::new(sender);
        let link = Link {
            rpc: Some(rpc.clone()),
            connected: true,
            ..Default::default()
        };
        let mut view = SessionView::new("a", "s", "/w", "t");
        view.model = Some("m0".into());
        let session = cx.new(|_| OpenSession::new(view, link, McpSnapshot::default()));
        (session, rpc, requests)
    }

    fn pick(cx: &mut TestAppContext, session: &Entity<OpenSession>, id: &str) {
        cx.update(|cx| {
            session.update(cx, |o, cx| {
                o.set_option("model", id, Some(model(id)), None, cx)
            })
        });
    }

    /// The model requests sent so far, as the values they ask for.
    fn model_requests(
        cx: &mut TestAppContext,
        requests: &async_channel::Receiver<String>,
    ) -> Vec<Value> {
        cx.run_until_parked();
        std::iter::from_fn(|| requests.try_recv().ok())
            .map(|text| serde_json::from_str::<Value>(&text).unwrap())
            .collect()
    }

    fn answer(
        cx: &mut TestAppContext,
        rpc: &RpcClient,
        request: &Value,
        result: Result<Value, &str>,
    ) {
        let reply = match result {
            Ok(result) => json!({ "id": request["id"], "result": result }),
            Err(message) => {
                json!({ "id": request["id"], "error": { "code": -32000, "message": message } })
            }
        };
        rpc.handle(&reply.to_string());
        cx.run_until_parked();
    }

    /// Steer "hello" into a running session whose runtime is `runtime`, and
    /// answer the steer with the raw JSON-RPC `error`. Returns the requests
    /// sent after the steer and the input's state.
    fn steer_refused(
        cx: &mut TestAppContext,
        runtime: Value,
        error: Value,
    ) -> (Value, Vec<Value>, Vec<PendingInput>) {
        let (session, rpc, requests) = bare(cx);
        session.update(cx, |o, _| {
            o.view.phase = "model".into();
            o.link.caps.can_control_run = true;
        });
        cx.update(|cx| {
            session.update(cx, |o, cx| {
                o.send(
                    "hello".into(),
                    Vec::new(),
                    Delivery::Steer,
                    ImageSendMode::default(),
                    cx,
                );
            })
        });
        let state = model_requests(cx, &requests);
        assert_eq!(state[0]["method"], "_querymt/session/runtimeState");
        answer(cx, &rpc, &state[0], Ok(runtime));
        let steer = model_requests(cx, &requests).remove(0);
        assert_eq!(steer["method"], "_querymt/session/steer");
        rpc.handle(&json!({ "id": steer["id"], "error": error }).to_string());
        let after = model_requests(cx, &requests);
        let inputs = session.read_with(cx, |o, _| o.view.pending_inputs.clone());
        (steer, after, inputs)
    }

    fn closing() -> Value {
        json!({ "phase": "closing", "steerable": true, "active_run_id": "r1" })
    }

    fn turn_control(kind: &str) -> Value {
        json!({ "code": -32602, "message": kind,
                "data": { "category": "turn_control", "kind": kind, "message": kind } })
    }

    /// The run was finishing when the agent was asked, and ended before the
    /// steer reached it: the agent definitively refuses it (`no_active_run`,
    /// or `run_mismatch` once a queued turn started). The message is sent
    /// once more, as a queued input with the same content and id, and no
    /// run named: it becomes a new turn instead of failing.
    #[gpui_kit::test]
    fn a_steer_the_finishing_run_missed_is_queued_once(cx: &mut TestAppContext) {
        for kind in ["no_active_run", "run_mismatch"] {
            let (session, rpc, requests) = bare(cx);
            session.update(cx, |o, _| {
                o.view.phase = "model".into();
                o.link.caps.can_control_run = true;
            });
            cx.update(|cx| {
                session.update(cx, |o, cx| {
                    o.send(
                        "hello".into(),
                        Vec::new(),
                        Delivery::Steer,
                        ImageSendMode::default(),
                        cx,
                    );
                })
            });
            let state = model_requests(cx, &requests);
            answer(cx, &rpc, &state[0], Ok(closing()));
            let steer = model_requests(cx, &requests).remove(0);
            rpc.handle(&json!({ "id": steer["id"], "error": turn_control(kind) }).to_string());
            let queued = model_requests(cx, &requests);
            assert_eq!(queued.len(), 1, "{kind}: {queued:?}");
            assert_eq!(queued[0]["method"], "_querymt/session/queue");
            assert_eq!(queued[0]["params"]["prompt"], steer["params"]["prompt"]);
            assert_eq!(
                queued[0]["params"]["client_input_id"],
                steer["params"]["client_input_id"]
            );
            assert!(queued[0]["params"].get("expected_run_id").is_none());
            let id = steer["params"]["client_input_id"]
                .as_str()
                .unwrap()
                .to_owned();
            answer(
                cx,
                &rpc,
                &queued[0],
                Ok(json!({ "status": "queued", "data": { "input_id": id, "position": 1 } })),
            );
            session.read_with(cx, |o, _| {
                // Not failed (a failed input is dropped): waiting, queued.
                let input = &o.view.pending_inputs[0];
                assert_eq!(
                    (input.delivery.as_str(), input.state.as_str()),
                    ("queue", "queued")
                );
            });
            // Whatever the queue answers, nothing is sent again.
            assert!(model_requests(cx, &requests).is_empty());
        }
    }

    /// Only that case is resent: a refusal while the run was not finishing,
    /// a cancelled run's refusal, an unrelated refusal and a failure without
    /// the agent's answer (transport, ambiguous) fail the input as before.
    #[gpui_kit::test]
    fn other_steer_failures_are_not_resent(cx: &mut TestAppContext) {
        let model = json!({ "phase": "model", "steerable": true, "active_run_id": "r1" });
        let cases = [
            (model, turn_control("no_active_run")),
            (closing(), turn_control("run_closing")),
            (closing(), turn_control("queue_full")),
            (
                closing(),
                json!({ "code": -32000, "message": "no_active_run" }),
            ),
        ];
        for (runtime, error) in cases {
            let (_, after, inputs) = steer_refused(cx, runtime, error.clone());
            assert!(after.is_empty(), "{error}: {after:?}");
            assert!(inputs.is_empty(), "{error}: the input failed");
        }
    }

    /// A session with one waiting message, `state` by `delivery`, on an agent
    /// with `caps`.
    fn waiting(
        cx: &mut TestAppContext,
        caps: SessionCaps,
        delivery: &str,
        state: &str,
    ) -> (
        Entity<OpenSession>,
        Rc<RpcClient>,
        async_channel::Receiver<String>,
    ) {
        let (session, rpc, requests) = bare(cx);
        session.update(cx, |o, _| {
            o.link.caps = caps;
            o.view.phase = "model".into();
            o.view.add_pending_input(PendingInput {
                input_id: "i1".into(),
                delivery: delivery.into(),
                state: state.into(),
                text: "go faster".into(),
                attachments: 0,
                discard_pending: false,
            });
        });
        (session, rpc, requests)
    }

    fn withdraw_caps() -> SessionCaps {
        SessionCaps {
            can_control_run: true,
            discard_queued: true,
            steering_discard: true,
            ..SessionCaps::default()
        }
    }

    /// An accepted steer is withdrawn through `discardQueuedInput` when the
    /// agent supports it: removed once the agent says `discarded`. When the
    /// run took it first (`not_pending`) it is not hidden or called removed:
    /// it stays until the agent reports it applied.
    #[gpui_kit::test]
    fn withdrawing_an_accepted_steer(cx: &mut TestAppContext) {
        for (status, removed) in [("discarded", true), ("not_pending", false)] {
            let (session, rpc, requests) = waiting(cx, withdraw_caps(), "steer", "accepted");
            session.update(cx, |o, cx| o.discard_queued("i1", cx));
            let sent = model_requests(cx, &requests);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["method"], "_querymt/session/discardQueuedInput");
            assert_eq!(sent[0]["params"]["input_id"], "i1");
            answer(
                cx,
                &rpc,
                &sent[0],
                Ok(json!({ "status": status, "data": { "input_id": "i1" } })),
            );
            session.read_with(cx, |o, _| {
                let left: Vec<_> = o.view.pending_inputs.iter().collect();
                assert_eq!(left.is_empty(), removed, "{status}: {left:?}");
                if let Some(input) = left.first() {
                    assert_eq!(input.state, "accepted");
                    assert!(!input.discard_pending, "{status}: not busy any more");
                }
            });
        }
    }

    /// Without `steering_discard` (an older agent) an accepted steer cannot
    /// be withdrawn: nothing is sent.
    #[gpui_kit::test]
    fn an_agent_without_steering_discard_is_not_asked(cx: &mut TestAppContext) {
        let caps = SessionCaps {
            steering_discard: false,
            ..withdraw_caps()
        };
        let (session, _rpc, requests) = waiting(cx, caps, "steer", "accepted");
        session.update(cx, |o, cx| o.discard_queued("i1", cx));
        assert!(model_requests(cx, &requests).is_empty());
    }

    #[gpui_kit::test]
    fn pick_during_a_model_switch(cx: &mut TestAppContext) {
        let (session, rpc, requests) = bare(cx);
        pick(cx, &session, "m1");
        pick(cx, &session, "m2");
        pick(cx, &session, "m3");
        // Only the first went out; the pill's spinner covers the whole run.
        let first = model_requests(cx, &requests);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["params"]["value"], "m1");
        assert!(session.read_with(cx, |o, _| o.view.pending_options.contains("model")));
        // Of the two waiting, the last is sent once the first is confirmed.
        answer(cx, &rpc, &first[0], Ok(json!({})));
        let second = model_requests(cx, &requests);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0]["params"]["value"], "m3");
        assert!(session.read_with(cx, |o, _| o.view.pending_options.contains("model")));
        answer(cx, &rpc, &second[0], Ok(json!({})));
        assert!(model_requests(cx, &requests).is_empty());
        session.read_with(cx, |o, _| {
            assert_eq!(o.view.model.as_deref(), Some("m3"));
            assert!(!o.view.pending_options.contains("model"));
        });
    }

    #[gpui_kit::test]
    fn a_failed_model_change_still_sends_the_waiting_one(cx: &mut TestAppContext) {
        let (session, rpc, requests) = bare(cx);
        pick(cx, &session, "m1");
        pick(cx, &session, "m2");
        let first = model_requests(cx, &requests);
        answer(cx, &rpc, &first[0], Err("refused"));
        let second = model_requests(cx, &requests);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0]["params"]["value"], "m2");
        answer(cx, &rpc, &second[0], Ok(json!({})));
        assert_eq!(
            session
                .read_with(cx, |o, _| o.view.model.clone())
                .as_deref(),
            Some("m2")
        );
    }

    /// A model change confirmed while a mode change is unconfirmed does not
    /// overwrite the memory of the mode the agent already reports (the
    /// follow reads it once the mode change is confirmed).
    #[gpui_kit::test]
    fn a_model_confirmed_during_a_mode_change_keeps_the_destinations_memory(
        cx: &mut TestAppContext,
    ) {
        let (session, rpc, requests) = bare(cx);
        session.update(cx, |o, _| {
            o.view.mode = Some("build".into());
            o.mode_models.insert("plan".into(), "m9".into());
        });
        pick(cx, &session, "m1");
        cx.update(|cx| {
            session.update(cx, |o, cx| {
                let before = o.leave_mode(Some("m0".into()));
                o.set_option("", "plan", None, before, cx)
            })
        });
        let sent = model_requests(cx, &requests);
        assert_eq!(sent.len(), 2);
        // The agent reports Plan before it answers either request.
        session.update(cx, |o, _| o.view.mode = Some("plan".into()));
        answer(cx, &rpc, &sent[0], Ok(json!({})));
        session.read_with(cx, |o, _| {
            assert_eq!(o.mode_model("plan"), Some("m9"));
            assert_eq!(o.mode_model("build"), Some("m1"));
        });
    }

    #[gpui_kit::test]
    fn a_waiting_change_to_the_model_now_current_sends_nothing(cx: &mut TestAppContext) {
        let (session, rpc, requests) = bare(cx);
        pick(cx, &session, "m1");
        pick(cx, &session, "m1");
        let first = model_requests(cx, &requests);
        answer(cx, &rpc, &first[0], Ok(json!({})));
        assert!(model_requests(cx, &requests).is_empty());
    }

    fn detached_at(loaded_at: Instant, retry_after: Option<Duration>) -> Detached {
        Detached {
            retry_after,
            loaded_at,
            still_unreachable: false,
        }
    }

    #[test]
    fn may_retry_waits_thirty_seconds() {
        let loaded = Instant::now();
        let detached = detached_at(loaded, None);
        assert!(!may_retry(
            loaded + Duration::from_secs(29),
            None,
            &detached
        ));
        assert!(may_retry(loaded + Duration::from_secs(30), None, &detached));
        // Counted from the last automatic attempt once there is one.
        let attempt = loaded + Duration::from_secs(100);
        assert!(!may_retry(
            attempt + Duration::from_secs(10),
            Some(attempt),
            &detached
        ));
        assert!(may_retry(
            attempt + Duration::from_secs(30),
            Some(attempt),
            &detached
        ));
        // A clock that went back never panics and never allows.
        assert!(!may_retry(
            loaded,
            Some(loaded + Duration::from_secs(5)),
            &detached
        ));
    }

    #[test]
    fn may_retry_waits_for_retry_after() {
        let loaded = Instant::now();
        let detached = detached_at(loaded, Some(Duration::from_secs(60)));
        // 40 s after the load: the 30 s interval passed, the agent's wait did not.
        assert!(!may_retry(
            loaded + Duration::from_secs(40),
            None,
            &detached
        ));
    }

    #[test]
    fn may_retry_allows_after_both() {
        let loaded = Instant::now();
        let detached = detached_at(loaded, Some(Duration::from_secs(60)));
        assert!(may_retry(loaded + Duration::from_secs(61), None, &detached));
        let attempt = loaded + Duration::from_secs(61);
        assert!(may_retry(
            attempt + Duration::from_secs(30),
            Some(attempt),
            &detached
        ));
    }

    #[test]
    fn delivery_maps_to_wire_method() {
        assert_eq!(Delivery::Prompt.wire_method(), "session/prompt");
        assert_eq!(Delivery::Steer.wire_method(), "_querymt/session/steer");
        assert_eq!(Delivery::Queue.wire_method(), "_querymt/session/queue");
        assert_eq!(Delivery::Prompt.input_state_name(), None);
        for delivery in [Delivery::Steer, Delivery::Queue] {
            let name = delivery.input_state_name().expect("pending input name");
            assert_eq!(Delivery::from_input_state_name(name), Some(delivery));
        }
        assert_eq!(Delivery::from_input_state_name("other"), None);
    }

    #[test]
    fn key_from_session_update() {
        let key = SessionKey::from_update("a1", &json!({ "sessionId": "s1", "update": {} }));
        assert_eq!(key, Some(SessionKey::new("a1", "s1")));
        let key = key.expect("key");
        assert_eq!(key.agent.as_str(), "a1");
        assert_eq!(key.session.as_str(), "s1");
        assert_eq!(key.to_string(), "a1/s1");
    }

    #[test]
    fn key_from_snake_case_runtime_params() {
        let key = SessionKey::from_update("a1", &json!({ "session_id": "s2" }));
        assert_eq!(key, Some(SessionKey::new("a1", "s2")));
    }

    #[test]
    fn key_missing_session_id_is_none() {
        assert_eq!(SessionKey::from_update("a1", &json!({})), None);
        assert_eq!(
            SessionKey::from_update("a1", &json!({ "sessionId": "" })),
            None
        );
        assert_eq!(
            SessionKey::from_update("a1", &json!({ "sessionId": 3 })),
            None
        );
    }
}

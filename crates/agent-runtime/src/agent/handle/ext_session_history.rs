//! `querymt/session/history` (older history page) and
//! `querymt/session/toolContent` (complete tool result / arguments).
//!
//! Both read the event journal, for local and remote sessions alike. For a
//! remote session the attaching agent first transfers any part of the needed
//! range that is not local yet, so each event still crosses the mesh once.

use super::utils::ext_json_response;
use super::*;
use crate::session::history_window::{
    HistoryInfo, LoadWindow, ToolContentPart, TruncatedEntry, find_tool_content,
    parse_history_token, read_window,
};
use crate::session::projection::EventJournal;
use crate::session::store::RemoteSessionBookmark;
use querymt_agent_core::events::AgentEvent;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// Request for the turns preceding a position reported by a load or a
/// previous older-history response.
#[typeshare]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionHistoryRequest {
    #[serde(alias = "session_id")]
    session_id: String,
    /// The `history.before` token of the previous response.
    before: String,
    #[serde(default, alias = "load_window")]
    load_window: Option<LoadWindow>,
}

#[typeshare]
#[derive(Debug, Serialize)]
struct SessionHistoryResponse {
    /// Events whose `seq` is their history position, ascending.
    events: Vec<AgentEvent>,
    history: HistoryInfo,
    truncated: Vec<TruncatedEntry>,
    /// Structured prompt blocks for the prompts among `events` (remote
    /// sessions; same shape as the load snapshot's `userPrompts`).
    #[serde(rename = "userPrompts", skip_serializing_if = "Option::is_none")]
    user_prompts: Option<Vec<crate::session::load_snapshot::UserPromptRecord>>,
    /// The `cursor_update` of every position `events` anchor, with the ids a
    /// load snapshot and history replay announce. The transport drops it for a
    /// client that did not advertise `session.cursors`.
    #[serde(rename = "cursorUpdates", skip_serializing_if = "Vec::is_empty")]
    #[typeshare(serialized_as = "any")]
    cursor_updates: Vec<crate::acp::protocol::CursorUpdate>,
}

#[typeshare]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionToolContentRequest {
    #[serde(alias = "session_id")]
    session_id: String,
    #[serde(alias = "tool_call_id")]
    tool_call_id: String,
    part: ToolContentPart,
}

#[typeshare]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionToolContentResponse {
    session_id: String,
    tool_call_id: String,
    part: ToolContentPart,
    content: String,
}

struct HistorySource {
    journal: Arc<dyn EventJournal>,
    bookmark: Option<RemoteSessionBookmark>,
}

impl HistorySource {
    fn node(&self) -> Option<&str> {
        self.bookmark
            .as_ref()
            .map(|bookmark| bookmark.node_id.as_str())
    }
}

fn coded_error(code: i32, name: &str, session_id: &str, message: &str) -> Error {
    Error::new(code, message).data(serde_json::json!({
        "code": name,
        "message": message,
        "sessionId": session_id,
    }))
}

fn session_not_found(session_id: &str) -> Error {
    coded_error(
        -32002,
        "session_not_found",
        session_id,
        &format!("session {session_id} not found"),
    )
}

fn history_changed(session_id: &str) -> Error {
    coded_error(
        -32602,
        "history_changed",
        session_id,
        "the session history changed since this position was reported",
    )
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "generic over `ToString`; callers pass errors by value from `map_err`"
)]
fn internal(session_id: &str, message: impl ToString) -> Error {
    Error::internal_error().data(serde_json::json!({
        "message": message.to_string(),
        "sessionId": session_id,
    }))
}

fn parse_request<T: serde::de::DeserializeOwned>(req: &ExtRequest) -> Result<T, Error> {
    serde_json::from_str(req.params.get())
        .map_err(|e| Error::invalid_params().data(serde_json::json!({ "error": e.to_string() })))
}

impl LocalAgentHandle {
    /// Where a session's journal lives: remote sessions through their
    /// bookmark, local ones through the handle that owns them.
    async fn history_source(&self, session_id: &str) -> Result<HistorySource, Error> {
        let bookmark = self
            .config
            .provider
            .history_store()
            .get_remote_session_bookmark(session_id)
            .await
            .map_err(|error| internal(session_id, error))?;
        if bookmark.is_some() {
            return Ok(HistorySource {
                journal: self.config.event_sink.journal().clone(),
                bookmark,
            });
        }
        let profile_handle = self.profile_session_op_handle(session_id).await?;
        let handle: &LocalAgentHandle = profile_handle.as_deref().unwrap_or(self);
        let exists = handle
            .config
            .provider
            .history_store()
            .get_session(session_id)
            .await
            .map_err(|error| internal(session_id, error))?
            .is_some();
        if !exists {
            return Err(session_not_found(session_id));
        }
        Ok(HistorySource {
            journal: handle.config.event_sink.journal().clone(),
            bookmark: None,
        })
    }

    async fn history_epoch_of(
        &self,
        session_id: &str,
        source: &HistorySource,
    ) -> Result<u64, Error> {
        match source.node() {
            Some(node) => source
                .journal
                .remote_history_epoch(session_id, node)
                .await
                .map(|epoch| epoch.unwrap_or(0)),
            None => source.journal.history_epoch(session_id).await,
        }
        .map_err(|error| internal(session_id, error))
    }

    pub(super) async fn handle_ext_session_lookup(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        use querymt_agent_core::session::location::SessionReference;
        use querymt_agent_protocol_types::session::reference::{
            LookupEntry, LookupRequest, LookupResponse, LookupResult, MAX_LOOKUP_IDS,
            ReferenceLocation, ReferenceMetadata, ReferenceOwner,
        };
        let request: LookupRequest = parse_request(&req)?;
        if request.session_ids.is_empty()
            || request.session_ids.len() > MAX_LOOKUP_IDS
            || (request.include_last_turn && request.session_ids.len() != 1)
        {
            return Err(Error::invalid_params());
        }
        let mut ids = Vec::with_capacity(request.session_ids.len());
        for id in request.session_ids {
            let uuid = uuid::Uuid::try_parse(&id).map_err(|_| Error::invalid_params())?;
            let canonical = uuid.hyphenated().to_string();
            if !id.eq_ignore_ascii_case(&canonical) {
                return Err(Error::invalid_params());
            }
            if !ids.contains(&canonical) {
                ids.push(canonical);
            }
        }
        let mut references = self
            .config
            .provider
            .history_store()
            .lookup_session_references(&ids)
            .await
            .map_err(|error| internal("", error))?;
        let mut sessions = Vec::with_capacity(ids.len());
        for session_id in ids {
            let metadata = match references.remove(&session_id) {
                Some(SessionReference::Local {
                    title,
                    cwd,
                    fork_origin,
                }) => Ok(ReferenceMetadata {
                    title,
                    cwd,
                    fork_origin,
                    location: ReferenceLocation::Local,
                }),
                Some(SessionReference::Remote(bookmark)) => Ok(ReferenceMetadata {
                    title: bookmark.title,
                    cwd: bookmark.cwd,
                    fork_origin: bookmark.fork_origin.map(|origin| origin.to_string()),
                    location: ReferenceLocation::Remote {
                        owner: ReferenceOwner {
                            node_id: bookmark.node_id,
                            label: Some(bookmark.peer_label).filter(|label| !label.is_empty()),
                        },
                    },
                }),
                Some(SessionReference::Conflict) => Err(LookupResult::Ambiguous),
                None => Err(LookupResult::NotFound),
            };
            let result = match metadata {
                Ok(metadata) => {
                    let (last_turn, glance_status) = if request.include_last_turn {
                        let glance = self.lookup_glance(&session_id, &metadata.location).await?;
                        match glance {
                            Some(glance) => (Some(glance.last_turn), Some(Box::new(glance.status))),
                            None => (Some(None), None),
                        }
                    } else {
                        (None, None)
                    };
                    LookupResult::Found {
                        metadata,
                        last_turn,
                        glance_status,
                    }
                }
                Err(result) => result,
            };
            sessions.push(LookupEntry { session_id, result });
        }
        ext_json_response(&LookupResponse { sessions })
    }

    async fn lookup_glance(
        &self,
        id: &str,
        location: &querymt_agent_protocol_types::session::reference::ReferenceLocation,
    ) -> Result<Option<querymt_agent_protocol_types::session::reference::SessionGlance>, Error>
    {
        use querymt_agent_protocol_types::session::reference::ReferenceLocation;
        match location {
            ReferenceLocation::Local => Ok(Some(
                querymt_agent_services::session::turns::session_glance(
                    self.config.provider.history_store().as_ref(),
                    self.config.storage.view_store().as_deref(),
                    &**self.config.event_sink.journal(),
                    id,
                )
                .await,
            )),
            #[cfg(feature = "remote")]
            ReferenceLocation::Remote { owner } => {
                use crate::agent::remote::{
                    MeshRuntimeHandle, RemoteNodeManager, node_manager::GetSessionGlance,
                    scope::scoped_node_manager_for_peer,
                };
                let Some(mesh) = self.mesh() else {
                    return Ok(None);
                };
                let Ok(peer) = owner.node_id.parse::<libp2p::PeerId>() else {
                    return Ok(None);
                };
                let runtime = MeshRuntimeHandle::from(mesh.clone());
                let found = tokio::time::timeout(std::time::Duration::from_secs(1), async {
                    for scope in runtime.active_scopes() {
                        let name = scoped_node_manager_for_peer(&scope, &owner.node_id);
                        if let Ok(Some(node)) = runtime
                            .lookup_actor_no_retry::<RemoteNodeManager>(name)
                            .await
                            && node.id().peer_id() == Some(&peer)
                        {
                            return self
                                .ask_node_manager::<_, Error>(
                                    &node,
                                    &GetSessionGlance {
                                        session_id: id.to_owned(),
                                    },
                                )
                                .await
                                .ok()
                                .flatten();
                        }
                    }
                    None
                })
                .await
                .ok()
                .flatten();
                if found.is_none() {
                    return Ok(None);
                }
                let store = self.config.provider.history_store();
                let ownership = store
                    .resolve_session_locations(&[id.to_owned()])
                    .await
                    .map_err(|error| internal(id, error))?;
                use querymt_agent_core::session::location::SessionLocation;
                Ok(matches!(ownership.get(id), Some(SessionLocation::Remote { bookmark }) if bookmark.node_id == owner.node_id).then_some(found).flatten())
            }
            #[cfg(not(feature = "remote"))]
            ReferenceLocation::Remote { .. } => Ok(None),
        }
    }

    pub(super) async fn handle_ext_session_history(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SessionHistoryRequest = parse_request(&req)?;
        let session_id = parsed.session_id.as_str();
        let Some((token_epoch, position)) = parse_history_token(&parsed.before) else {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "invalid history token",
                "sessionId": session_id,
            })));
        };
        let source = self.history_source(session_id).await?;
        let epoch = self.history_epoch_of(session_id, &source).await?;
        if epoch != token_epoch {
            return Err(history_changed(session_id));
        }
        let window = parsed.load_window.unwrap_or_default().clamped();

        let (read, remote_deadline) = match source.bookmark.as_ref() {
            #[cfg(feature = "remote")]
            Some(bookmark) => {
                self.read_remote_history_page(
                    session_id, bookmark, &source, position, epoch, &window,
                )
                .await?
            }
            _ => (
                read_window(
                    source.journal.as_ref(),
                    session_id,
                    source.node(),
                    Some(position),
                    epoch,
                    &window,
                )
                .await
                .map_err(|error| internal(session_id, error))?,
                None::<tokio::time::Instant>,
            ),
        };
        // A rewrite while the range was being transferred invalidates it.
        if self.history_epoch_of(session_id, &source).await? != token_epoch {
            return Err(history_changed(session_id));
        }
        #[cfg(feature = "remote")]
        let user_prompts = match remote_deadline {
            Some(deadline) if tokio::time::Instant::now() < deadline => Some(
                self.remote_prompt_records_for(
                    session_id,
                    &read.events,
                    deadline.min(tokio::time::Instant::now() + std::time::Duration::from_secs(10)),
                )
                .await?,
            ),
            _ => None,
        };
        #[cfg(not(feature = "remote"))]
        let user_prompts = {
            let _ = remote_deadline;
            None
        };
        // Always with compaction cursors; the transport narrows them to the
        // connection's capabilities (`acp::shared::scope_cursor_updates`).
        let cursor_updates = querymt_agent_core::replay::session_cursor_updates(&read.events, true);
        ext_json_response(&SessionHistoryResponse {
            cursor_updates,
            events: read.events,
            history: read.history,
            truncated: read.truncated,
            user_prompts,
        })
    }

    /// Read the page before `position` of a remote session, transferring the
    /// uncovered part of its range first (the window never spans a gap).
    #[cfg(feature = "remote")]
    async fn read_remote_history_page(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
        source: &HistorySource,
        position: i64,
        epoch: u64,
        window: &LoadWindow,
    ) -> Result<
        (
            crate::session::history_window::WindowRead,
            Option<tokio::time::Instant>,
        ),
        Error,
    > {
        use crate::agent::remote::event_backfill::WINDOW_CHUNK_EVENTS;
        let (sync, deadline) = self.remote_history_sync(session_id, bookmark).await?;
        let state = sync.state().clone();
        let mut span = WINDOW_CHUNK_EVENTS as i64;
        loop {
            let read = read_window(
                source.journal.as_ref(),
                session_id,
                source.node(),
                Some(position),
                epoch,
                window,
            )
            .await
            .map_err(|error| internal(session_id, error))?;
            let end = position - 1;
            let needed_start = if read.history.complete {
                1
            } else {
                read.events.first().map_or(position, |event| event.seq)
            };
            if end < 1 || needed_start > end || state.is_covered(needed_start, end) {
                if state.history_denied() {
                    return Err(crate::error::AgentError::MeshAccessDenied.into());
                }
                return Ok((read, Some(deadline)));
            }
            let start = (position - span).max(1);
            let fetched = tokio::time::timeout_at(deadline, sync.ensure_covered(start, end)).await;
            match fetched {
                Ok(Ok(())) => {}
                Ok(Err(crate::error::AgentError::MeshAccessDenied)) => {
                    state.note_history_denial();
                    return Err(crate::error::AgentError::MeshAccessDenied.into());
                }
                Ok(Err(error)) => {
                    if self.history_epoch_of(session_id, source).await? != epoch {
                        return Err(history_changed(session_id));
                    }
                    return Err(transfer_failed(session_id, error.to_string()));
                }
                Err(_) => {
                    return Err(transfer_failed(
                        session_id,
                        "history transfer timed out".into(),
                    ));
                }
            }
            // Re-read: the window may now start earlier than first estimated.
            span += WINDOW_CHUNK_EVENTS as i64;
        }
    }

    #[cfg(feature = "remote")]
    async fn remote_history_sync(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<
        (
            crate::agent::remote::event_backfill::RemoteSync,
            tokio::time::Instant,
        ),
        Error,
    > {
        use super::remote_connect::RemoteConnectReason;
        let connected = self
            .ensure_remote_session_connected(
                session_id,
                Some(&bookmark.node_id),
                RemoteConnectReason::Open,
            )
            .await
            .map_err(|error| error.to_acp_error())?;
        let state = self
            .config
            .event_sink
            .remote_sync(session_id, &bookmark.node_id);
        // The sync below uses this same state: the authorization recorded in
        // it is the one the transfer checks.
        let sync_state = state.clone();
        // The authorization is the first call through a reused attachment;
        // a dead one is replaced once (within the same budget).
        let authorize = async move {
            use super::session_operation::{ReplayRule, SessionOperation, SessionOperationError};
            self.with_remote_attachment(
                session_id,
                SessionOperation::Read,
                ReplayRule::Always,
                false,
                Some(connected),
                |resolved| {
                    let state = state.clone();
                    async move { Self::authorize_remote_history(&state, &resolved.session_ref).await }
                },
            )
            .await
            .map(|((), resolved)| resolved)
            .map_err(SessionOperationError::into_acp_error)
        };
        let (connected, deadline) = authorize_before_history_transfer(
            session_id,
            super::remote_session_load::remote_transfer_budget(),
            authorize,
        )
        .await?;
        let sync = crate::agent::remote::event_backfill::RemoteSync::with_state(
            self.config.event_sink.clone(),
            sync_state,
            connected.session_ref,
            &bookmark.peer_label,
        );
        Ok((sync, deadline))
    }

    /// Make a remote session's whole history local (tool calls may sit
    /// anywhere in it).
    #[cfg(feature = "remote")]
    async fn ensure_remote_history_complete(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<(), Error> {
        let (sync, deadline) = self.remote_history_sync(session_id, bookmark).await?;
        let state = sync.state().clone();
        state
            .hydrate()
            .await
            .map_err(|error| internal(session_id, error))?;
        let work = async {
            if state.tip() == 0 && !state.has_data() {
                sync.open(false).await?;
            }
            let tip = state.tip();
            if tip > 0 {
                sync.ensure_covered(1, tip).await?;
            }
            Ok::<(), crate::error::AgentError>(())
        };
        match tokio::time::timeout_at(deadline, work).await {
            Ok(Ok(())) if !state.history_denied() => Ok(()),
            Ok(Ok(())) => Err(crate::error::AgentError::MeshAccessDenied.into()),
            Ok(Err(crate::error::AgentError::MeshAccessDenied)) => {
                state.note_history_denial();
                Err(crate::error::AgentError::MeshAccessDenied.into())
            }
            Ok(Err(error)) => Err(transfer_failed(session_id, error.to_string())),
            Err(_) => Err(transfer_failed(
                session_id,
                "history transfer timed out".into(),
            )),
        }
    }

    pub(super) async fn handle_ext_session_tool_content(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SessionToolContentRequest = parse_request(&req)?;
        let session_id = parsed.session_id.as_str();
        let source = self.history_source(session_id).await?;
        #[cfg(feature = "remote")]
        if let Some(bookmark) = source.bookmark.as_ref() {
            self.ensure_remote_history_complete(session_id, bookmark)
                .await?;
        }
        let content = find_tool_content(
            source.journal.as_ref(),
            session_id,
            source.node(),
            &parsed.tool_call_id,
            parsed.part,
        )
        .await
        .map_err(|error| internal(session_id, error))?;
        let Some(content) = content else {
            return Err(coded_error(
                -32002,
                "tool_call_not_found",
                session_id,
                &format!(
                    "tool call {} not found in session {session_id}",
                    parsed.tool_call_id
                ),
            ));
        };
        ext_json_response(&SessionToolContentResponse {
            session_id: parsed.session_id,
            tool_call_id: parsed.tool_call_id,
            part: parsed.part,
            content,
        })
    }
}

/// Run `authorization` within the history transfer budget; returns its value
/// and the deadline the transfer itself must keep.
#[cfg(feature = "remote")]
async fn authorize_before_history_transfer<T>(
    session_id: &str,
    budget: std::time::Duration,
    authorization: impl Future<Output = Result<T, Error>>,
) -> Result<(T, tokio::time::Instant), Error> {
    let deadline = tokio::time::Instant::now() + budget;
    let value = tokio::time::timeout_at(deadline, authorization)
        .await
        .map_err(|_| transfer_failed(session_id, "history authorization timed out".into()))??;
    Ok((value, deadline))
}

#[cfg(all(test, feature = "remote"))]
#[tokio::test(start_paused = true)]
async fn history_transfer_deadline_includes_authorization_time() {
    use std::time::Duration;
    use tokio::time::{Instant, sleep, timeout_at};

    let start = Instant::now();
    let ((), deadline) =
        authorize_before_history_transfer("session", Duration::from_secs(10), async {
            sleep(Duration::from_secs(6)).await;
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        timeout_at(deadline, sleep(Duration::from_secs(5)))
            .await
            .is_err()
    );
    assert_eq!(Instant::now(), start + Duration::from_secs(10));
}

#[cfg(feature = "remote")]
fn transfer_failed(session_id: &str, message: String) -> Error {
    Error::from(crate::error::AgentError::RemoteTransferFailed {
        session_id: session_id.to_string(),
        message,
    })
}

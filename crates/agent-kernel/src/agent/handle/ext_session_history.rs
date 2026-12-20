//! `querymt/session/history` (older history page),
//! `querymt/session/toolContent` (complete tool result / arguments) and
//! `querymt/session/toolImage` (the original of a tool image preview).
//!
//! The first two read the event journal, for local and remote sessions alike.
//! For a remote session the attaching agent first transfers any part of the
//! needed range that is not local yet, so each event still crosses the mesh
//! once. Tool images are not in the journal (only their previews are): they
//! are read from the stored history, the owner's for a remote session.

use super::ext_methods::Sessions;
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

#[typeshare]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionToolImageRequest {
    #[serde(alias = "session_id")]
    session_id: String,
    #[serde(alias = "tool_call_id")]
    tool_call_id: String,
}

#[typeshare]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionToolImageResponse {
    session_id: String,
    tool_call_id: String,
    mime_type: String,
    /// Base64 of the image.
    data: String,
}

pub struct HistorySource {
    pub journal: Arc<dyn EventJournal>,
    pub(crate) bookmark: Option<RemoteSessionBookmark>,
}

impl HistorySource {
    pub fn node(&self) -> Option<&str> {
        self.bookmark
            .as_ref()
            .map(|bookmark| bookmark.node_id.as_str())
    }

    /// The epoch of the history this source reads (the owner's, or the
    /// bookmarked peer's).
    pub async fn epoch_of(&self, session_id: &str) -> Result<u64, Error> {
        match self.node() {
            Some(node) => self
                .journal
                .remote_history_epoch(session_id, node)
                .await
                .map(|epoch| epoch.unwrap_or(0)),
            None => self.journal.history_epoch(session_id).await,
        }
        .map_err(|error| internal(session_id, &error))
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

pub fn history_changed(session_id: &str) -> Error {
    coded_error(
        -32602,
        "history_changed",
        session_id,
        "the session history changed since this position was reported",
    )
}

pub fn internal(session_id: &str, message: &dyn std::fmt::Display) -> Error {
    Error::internal_error().data(serde_json::json!({
        "message": message.to_string(),
        "sessionId": session_id,
    }))
}

fn parse_request<T: serde::de::DeserializeOwned>(req: &ExtRequest) -> Result<T, Error> {
    serde_json::from_str(req.params.get())
        .map_err(|e| Error::invalid_params().data(serde_json::json!({ "error": e.to_string() })))
}

impl Sessions {
    /// Where a session's journal lives: remote sessions through their
    /// bookmark, local ones through the handle that owns them.
    async fn history_source(
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<HistorySource, Error> {
        let bookmark = runtime
            .config
            .provider
            .history_store()
            .get_remote_session_bookmark(session_id)
            .await
            .map_err(|error| internal(session_id, &error))?;
        if bookmark.is_some() {
            return Ok(HistorySource {
                journal: runtime.config.event_sink.journal().clone(),
                bookmark,
            });
        }
        let profile_handle = Sessions::profile_session_op_handle(runtime, session_id).await?;
        let handle: &AgentRuntime = profile_handle.as_deref().unwrap_or(runtime);
        let exists = handle
            .config
            .provider
            .history_store()
            .get_session(session_id)
            .await
            .map_err(|error| internal(session_id, &error))?
            .is_some();
        if !exists {
            return Err(session_not_found(session_id));
        }
        Ok(HistorySource {
            journal: handle.config.event_sink.journal().clone(),
            bookmark: None,
        })
    }

    pub(super) async fn handle_ext_session_lookup(
        runtime: &AgentRuntime,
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
        let mut references = runtime
            .config
            .provider
            .history_store()
            .lookup_session_references(&ids)
            .await
            .map_err(|error| internal("", &error))?;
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
                        let glance =
                            Sessions::lookup_glance(runtime, &session_id, &metadata.location)
                                .await?;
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
        runtime: &AgentRuntime,
        id: &str,
        location: &querymt_agent_protocol_types::session::reference::ReferenceLocation,
    ) -> Result<Option<querymt_agent_protocol_types::session::reference::SessionGlance>, Error>
    {
        use querymt_agent_protocol_types::session::reference::ReferenceLocation;
        match location {
            ReferenceLocation::Local => Ok(Some(
                querymt_agent_services::session::turns::session_glance(
                    runtime.config.provider.history_store().as_ref(),
                    runtime.config.storage.view_store().as_deref(),
                    &**runtime.config.event_sink.journal(),
                    id,
                )
                .await,
            )),
            ReferenceLocation::Remote { owner } => match runtime.ports().endpoint_resolver() {
                Some(endpoints) => {
                    endpoints
                        .remote_reference_glance(runtime, id, &owner.node_id)
                        .await
                }
                None => Ok(None),
            },
        }
    }

    pub(super) async fn handle_ext_session_history(
        runtime: &AgentRuntime,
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
        let source = Sessions::history_source(runtime, session_id).await?;
        let epoch = source.epoch_of(session_id).await?;
        if epoch != token_epoch {
            return Err(history_changed(session_id));
        }
        let window = parsed.load_window.unwrap_or_default().clamped();

        let (read, remote_deadline) = match source.bookmark.as_ref() {
            Some(bookmark) if runtime.ports().endpoint_resolver().is_some() => {
                let endpoints = runtime.ports().endpoint_resolver().expect("checked above");
                endpoints
                    .read_remote_history_page(
                        runtime, session_id, bookmark, &source, position, epoch, &window,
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
                .map_err(|error| internal(session_id, &error))?,
                None::<tokio::time::Instant>,
            ),
        };
        // A rewrite while the range was being transferred invalidates it.
        if source.epoch_of(session_id).await? != token_epoch {
            return Err(history_changed(session_id));
        }
        let user_prompts = match (remote_deadline, runtime.ports().endpoint_resolver()) {
            (Some(deadline), Some(endpoints)) if tokio::time::Instant::now() < deadline => Some(
                endpoints
                    .remote_prompt_records(
                        runtime,
                        session_id,
                        &read.events,
                        deadline
                            .min(tokio::time::Instant::now() + std::time::Duration::from_secs(10)),
                    )
                    .await?,
            ),
            _ => None,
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

    pub(super) async fn handle_ext_session_tool_image(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        use base64::Engine as _;
        let parsed: SessionToolImageRequest = parse_request(&req)?;
        let session_id = parsed.session_id.as_str();
        let bookmark = runtime
            .config
            .provider
            .history_store()
            .get_remote_session_bookmark(session_id)
            .await
            .map_err(|error| internal(session_id, error))?;
        let image = if bookmark.is_some() {
            // The owner's attachment, made when the session was loaded.
            let Some(owner) = runtime.running_session_ref(session_id).await else {
                return Err(coded_error(
                    -32002,
                    "owner_unavailable",
                    session_id,
                    "the session's owner is not connected",
                ));
            };
            owner
                .get_tool_image(parsed.tool_call_id.clone())
                .await
                .map_err(|error| internal(session_id, error))?
        } else {
            let profile_handle = Sessions::profile_session_op_handle(runtime, session_id).await?;
            let handle: &AgentRuntime = profile_handle.as_deref().unwrap_or(runtime);
            let store = handle.config.provider.history_store();
            if store
                .get_session(session_id)
                .await
                .map_err(|error| internal(session_id, error))?
                .is_none()
            {
                return Err(session_not_found(session_id));
            }
            store
                .get_tool_result(session_id, &parsed.tool_call_id)
                .await
                .map_err(|error| internal(session_id, error))?
                .and_then(|parts| crate::agent::messages::ToolImage::from_parts(&parts))
        };
        let Some(image) = image else {
            return Err(coded_error(
                -32002,
                "tool_image_not_found",
                session_id,
                &format!(
                    "tool call {} of session {session_id} has no stored image",
                    parsed.tool_call_id
                ),
            ));
        };
        ext_json_response(&SessionToolImageResponse {
            session_id: parsed.session_id,
            tool_call_id: parsed.tool_call_id,
            mime_type: image.mime_type,
            data: base64::engine::general_purpose::STANDARD.encode(&image.data),
        })
    }

    pub(super) async fn handle_ext_session_tool_content(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SessionToolContentRequest = parse_request(&req)?;
        let session_id = parsed.session_id.as_str();
        let source = Sessions::history_source(runtime, session_id).await?;
        if let (Some(bookmark), Some(endpoints)) = (
            source.bookmark.as_ref(),
            runtime.ports().endpoint_resolver(),
        ) {
            endpoints
                .ensure_remote_history_complete(runtime, session_id, bookmark)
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
        .map_err(|error| internal(session_id, &error))?;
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

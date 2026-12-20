//! The tool images extension of the composition root:
//! `querymt/session/toolImage`, the original of an image a tool returned to
//! the model (the image a `ToolImagePreview` on the call's end event stands
//! for). It is read from the stored history: the owner's, over the mesh, for
//! a remote session.

use crate::acp::protocol::Error;
use querymt_agent_core::session::store::ToolImage;
use querymt_agent_kernel::AgentRuntime;
use querymt_agent_kernel::agent::handle::session_operation::{ReplayRule, SessionOperation};
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionFactory, ExtensionId, InstallError, Method,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The tool images extension.
pub(crate) struct ToolImages;

impl ToolImages {
    const ID: ExtensionId = ExtensionId::new("tool images");

    pub(crate) fn factory() -> ExtensionFactory {
        Box::new(|_| Arc::new(Self) as Arc<dyn Extension>)
    }
}

impl Extension for ToolImages {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<SessionToolImage, _, _>(&self, serve)
            .when(|_| true);
        Ok(())
    }
}

/// `querymt/session/toolImage`.
pub(crate) struct SessionToolImage;

impl Method for SessionToolImage {
    const NAME: &'static str = "querymt/session/toolImage";
    type Params = SessionToolImageRequest;
    type Reply = SessionToolImageResponse;
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionToolImageRequest {
    #[serde(alias = "session_id")]
    session_id: String,
    #[serde(alias = "tool_call_id")]
    tool_call_id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionToolImageResponse {
    session_id: String,
    tool_call_id: String,
    mime_type: String,
    /// Base64 of the image.
    data: String,
}

async fn serve(
    _: &ToolImages,
    cx: CallCx<'_>,
    request: SessionToolImageRequest,
) -> Result<SessionToolImageResponse, Error> {
    use base64::Engine as _;
    let SessionToolImageRequest {
        session_id,
        tool_call_id,
    } = request;
    let runtime = cx.runtime();
    let image = if runtime.is_remote_session(&session_id).await {
        remote_image(runtime, &session_id, &tool_call_id).await?
    } else {
        local_image(runtime, &session_id, &tool_call_id).await?
    };
    let Some(image) = image else {
        return Err(coded_error(
            "tool_image_not_found",
            &session_id,
            &format!("tool call {tool_call_id} of session {session_id} has no stored image"),
        ));
    };
    Ok(SessionToolImageResponse {
        data: base64::engine::general_purpose::STANDARD.encode(&image.data),
        mime_type: image.mime_type,
        session_id,
        tool_call_id,
    })
}

/// From the owner, through the session's attachment (connected on demand).
async fn remote_image(
    runtime: &AgentRuntime,
    session_id: &str,
    call_id: &str,
) -> Result<Option<ToolImage>, Error> {
    let (image, _) = runtime
        .with_remote_attachment(
            session_id,
            SessionOperation::Read,
            ReplayRule::Always,
            false,
            None,
            |resolved| {
                let call_id = call_id.to_owned();
                async move { resolved.session_ref.get_tool_image(call_id).await }
            },
        )
        .await
        .map_err(|error| error.into_acp_error())?;
    Ok(image)
}

/// From this node's store: the one of the session's profile runtime, when it
/// has one.
async fn local_image(
    runtime: &AgentRuntime,
    session_id: &str,
    call_id: &str,
) -> Result<Option<ToolImage>, Error> {
    let mut profile_runtime = None;
    if let Some(profiles) = runtime.profiles()
        && let Some(binding) = profiles.session_binding(session_id).await
    {
        let profile = profiles.runtime_for_profile(&binding.profile_id).await;
        let profile = profile.map_err(|error| internal(session_id, &format!("{error:#}")))?;
        profile_runtime = Some(profile.handle());
    }
    let host = profile_runtime.as_deref().unwrap_or(runtime);
    let store = host.config.provider.history_store();
    let stored = store.get_session(session_id).await;
    if stored
        .map_err(|error| internal(session_id, &error.to_string()))?
        .is_none()
    {
        return Err(coded_error(
            "session_not_found",
            session_id,
            &format!("session {session_id} not found"),
        ));
    }
    store
        .get_tool_image(session_id, call_id)
        .await
        .map_err(|error| internal(session_id, &error.to_string()))
}

/// The error shape of the other session history methods
/// (`querymt/session/history`, `querymt/session/toolContent`).
fn coded_error(name: &str, session_id: &str, message: &str) -> Error {
    Error::new(-32002, message).data(serde_json::json!({
        "code": name,
        "message": message,
        "sessionId": session_id,
    }))
}

fn internal(session_id: &str, message: &str) -> Error {
    Error::internal_error().data(serde_json::json!({
        "message": message,
        "sessionId": session_id,
    }))
}

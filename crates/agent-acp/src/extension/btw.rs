//! Private ACP adapter for the owning session's side question.

use super::Acp;
use querymt_agent_core::model::validate_prompt_blocks;
use querymt_agent_kernel::acp::{
    client_bridge::ClientBridgeSender,
    protocol::{Error, ExtNotification},
};
use querymt_agent_kernel::agent::local_session::{CallTimeouts, LocalCallError, LocalSession};
use querymt_agent_kernel::extension::{AgentRuntimeBuilder, CallCx, Method, Notification};
use querymt_agent_services::btw::{Admit, Cancel, Connection, Key, Question};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct Ask;
struct Stop;
struct Update;

impl Method for Ask {
    const NAME: &'static str = "querymt/session/btw";
    type Params = Question;
    type Reply = Value;
}

impl Method for Stop {
    const NAME: &'static str = "querymt/session/btwCancel";
    type Params = Key;
    type Reply = ();
}

impl Notification for Update {
    const NAME: &'static str = "querymt/session/btwUpdate";
    type Payload = Value;
}

pub(super) fn install(b: &mut AgentRuntimeBuilder, acp: &Arc<Acp>) {
    b.method::<Ask, _, _>(acp, ask)
        .session_scoped(|p| &p.key.session_id);
    b.method::<Stop, _, _>(acp, stop)
        .session_scoped(|p| &p.session_id);
    let _ = b.notification::<Update>();
}

fn denied(message: impl Into<String>) -> Error {
    Error::invalid_params().data(json!({"message": message.into()}))
}

async fn context(
    cx: CallCx<'_>,
    session: &str,
) -> Result<(LocalSession, Arc<ClientBridgeSender>), Error> {
    let caller = cx
        .extras()
        .get::<ClientBridgeSender>()
        .cloned()
        .ok_or_else(|| denied("/btw requires a private client connection."))?;
    let endpoint = cx.runtime().local_session_ref(session).await?;
    let local = endpoint.local().cloned().ok_or_else(|| {
        denied("This session belongs to another machine, so /btw is unavailable here.")
    })?;
    Ok((local, Arc::new(caller)))
}

async fn ask(_: &Acp, cx: CallCx<'_>, question: Question) -> Result<Value, Error> {
    if !question.has_question() {
        return Err(denied("Enter a question after /btw."));
    }
    validate_prompt_blocks(&question.prompt)
        .map_err(querymt_agent_kernel::error::AgentError::from)
        .map_err(Error::from)?;
    let (local, caller) = context(cx, &question.key.session_id).await?;
    let key = Key {
        session_id: question.key.session_id.clone(),
        request_id: question.key.request_id.clone(),
    };
    let admission_closed = CancellationToken::new();
    let admission = admission_closed.clone().drop_guard();
    let (reservation, request) = local
        .call(
            Admit(question, caller.clone(), admission_closed),
            CallTimeouts::new(Duration::from_secs(3), Duration::from_secs(120)),
        )
        .await
        .map_err(|err| match err {
            LocalCallError::Handler(message) => denied(message),
            other => denied(other.to_string()),
        })?;
    admission.disarm();
    let response = json!({"request_id": key.request_id});
    tokio::spawn(async move {
        request
            .run(reservation, caller.closed(), |kind, detail| {
                let payload = key.update(kind, detail);
                let caller = caller.clone();
                async move {
                    if let Ok(params) = serde_json::value::to_raw_value(&payload) {
                        let _ = caller
                            .notify_ext(ExtNotification::new(
                                "_querymt/session/btwUpdate",
                                Arc::from(params),
                            ))
                            .await;
                    }
                }
            })
            .await;
    });
    Ok(response)
}

async fn stop(_: &Acp, cx: CallCx<'_>, key: Key) -> Result<(), Error> {
    let (local, caller) = context(cx, &key.session_id).await?;
    local
        .call(
            Cancel(key.request_id, caller),
            CallTimeouts::uniform(Duration::from_secs(3)),
        )
        .await
        .map_err(|error| denied(error.to_string()))
}

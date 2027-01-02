//! Reserve a side request on its session actor and capture the selected model.

use super::SessionActor;
use crate::session::provider::SessionHandle;
use kameo::{
    message::{Context, Message},
    reply::DelegatedReply,
};
use querymt_agent_services::btw::{
    Admission, Admit, Cancel, Connection, LeadingTools, ModelInput, Request,
};
use std::sync::Arc;

pub(super) type RunSelection = Arc<parking_lot::Mutex<Option<SessionHandle>>>;
pub(super) type Slot = querymt_agent_services::btw::Slot<Arc<dyn Connection>>;

impl Message<Admit> for SessionActor {
    type Reply = DelegatedReply<Admission>;

    async fn handle(&mut self, admit: Admit, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (question, reservation) = admit.reserve(&self.btw);
        let source = self.config.clone();
        let id = self.session_id.clone();
        let pinned = self.run_selection.lock().clone();
        let leading_tools = self.runtime.last_leading_tools.lock().clone();
        ctx.spawn(querymt_agent_services::btw::prepare_admission(
            reservation,
            async move {
                let handle = match pinned {
                    Some(handle) => handle,
                    None => source
                        .provider
                        .with_session(&id)
                        .await
                        .map_err(|error| error.to_string())?,
                };
                prepare(
                    &source.event_sink,
                    question,
                    handle,
                    leading_tools,
                    source.execution_policy.prompt_cache.ttl_secs,
                )
                .await
            },
        ))
    }
}

impl Message<Cancel> for SessionActor {
    type Reply = ();

    async fn handle(&mut self, Cancel(id, caller): Cancel, _: &mut Context<Self, ()>) {
        self.btw
            .cancel(|active| active.id == id && active.caller.same_connection(caller.as_ref()));
    }
}

async fn prepare(
    sink: &querymt_agent_services::event_sink::EventSink,
    question: querymt_agent_services::btw::Question,
    handle: SessionHandle,
    leading_tools: Option<LeadingTools>,
    cache_ttl_secs: u32,
) -> Result<Request, String> {
    let selected = handle.llm_config();
    querymt_agent_services::model_info::validate_prompt_images(&question.prompt, selected)?;
    let selected = selected.cloned().ok_or("No model is selected for /btw.")?;
    let resolved = handle
        .resolve_model()
        .await
        .map_err(|error| error.to_string())?;
    let model = ModelInput {
        selected,
        provider: resolved.provider,
        basis: handle.billing_basis(),
        reasoning_effort: resolved.profile.reasoning_effort,
        leading_tools,
        cache_ttl_secs,
        max_prompt_bytes: handle
            .execution_config()
            .and_then(|config| config.max_prompt_bytes),
    };
    Request::prepare(sink, question, model, handle.get_agent_history()).await
}

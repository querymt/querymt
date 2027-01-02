//! A single accounted request for a temporary side answer that cannot execute tools.

use crate::accounting::{AttemptOperation, BillingBasis, DispatchMode, merge_usage};
use futures_util::StreamExt as _;
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatOutput, ChatOutputStatus, ChatStreamAccumulator, FinishReason, StreamChunk,
    StructuredStreamEvent, Tool,
};
use querymt::chat::{ChatMessage, ChatRole, GenerationOptions};
use querymt::error::LLMError;
use querymt_agent_core::cache_hints::apply_cache_breakpoints;
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::model::{OutputTarget, PromptContentError};
use querymt_agent_core::projection::{RequestTarget, project_request};
use querymt_agent_core::protocol::{ContentBlock, Error};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Correlation data used for both submission and cancellation.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Key {
    pub session_id: String,
    pub request_id: String,
}

/// The ordinary ACP blocks of a temporary question.
#[derive(serde::Deserialize)]
pub struct Question {
    #[serde(flatten)]
    pub key: Key,
    pub prompt: Vec<ContentBlock>,
}

impl Question {
    /// A valid question needs a correlation ID and nonblank question text.
    pub fn has_question(&self) -> bool {
        !self.key.request_id.trim().is_empty()
            && self.prompt.iter().any(
                |block| matches!(block, ContentBlock::Text(text) if !text.text.trim().is_empty()),
            )
    }
}

mod connection;
pub use connection::Connection;

/// Internal message to the owning session. It captures the current model before dispatch.
pub struct Admit(pub Question, pub Arc<dyn Connection>, pub CancellationToken);

impl Admit {
    /// Claim the session slot before moving provider preparation off the actor.
    pub fn reserve(self, slot: &Slot<Arc<dyn Connection>>) -> (Question, Option<SideReservation>) {
        let Self(question, caller, admission_closed) = self;
        let reservation = slot.reserve(question.key.request_id.clone(), caller, admission_closed);
        (question, reservation)
    }
}

/// Internal cancellation message to the owning session.
pub struct Cancel(pub String, pub Arc<dyn Connection>);

pub type SideReservation = Reservation<Arc<dyn Connection>>;
pub type Admission = Result<(SideReservation, Request), String>;

/// Keep the admission reservation cancellable during cold provider preparation.
pub async fn prepare_admission(
    reservation: Option<SideReservation>,
    prepare: impl Future<Output = Result<Request, String>>,
) -> Admission {
    let reservation = reservation.ok_or("A /btw question is already active in this session.")?;
    let request = tokio::select! {
        biased;
        () = reservation.exchange.cancel.cancelled() => return Err("The /btw request was cancelled.".into()),
        () = reservation.exchange.admission_closed.cancelled() => return Err("The /btw admission ended.".into()),
        () = reservation.exchange.caller.closed() => return Err("The /btw connection closed.".into()),
        result = prepare => result?,
    };
    Ok((reservation, request))
}

/// One outstanding private request for an owner, regardless of transport.
pub struct Slot<C>(Arc<parking_lot::Mutex<Option<Arc<Exchange<C>>>>>);

impl<C> Default for Slot<C> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

/// Correlation, reply recipient and cancellation of an outstanding request.
pub struct Exchange<C> {
    pub id: String,
    pub caller: C,
    pub cancel: CancellationToken,
    admission_closed: CancellationToken,
}

/// Holds the slot through preparation, dispatch and settlement.
pub struct Reservation<C> {
    slot: Slot<C>,
    pub exchange: Arc<Exchange<C>>,
}

impl<C> Slot<C> {
    /// Reserve the slot or return `None` if the owner has another question.
    pub fn reserve(
        &self,
        id: String,
        caller: C,
        admission_closed: CancellationToken,
    ) -> Option<Reservation<C>> {
        let mut active = self.0.lock();
        // A retry can reach the actor before the abandoned preparation wakes up.
        if admission_closed.is_cancelled()
            || active
                .as_ref()
                .is_some_and(|request| !request.admission_closed.is_cancelled())
        {
            return None;
        }
        let exchange = Arc::new(Exchange {
            id,
            caller,
            cancel: CancellationToken::new(),
            admission_closed,
        });
        *active = Some(exchange.clone());
        Some(Reservation {
            slot: Slot(self.0.clone()),
            exchange,
        })
    }

    /// Cancel only the selected request, or the whole slot on owner teardown.
    pub fn cancel(&self, matches: impl FnOnce(&Exchange<C>) -> bool) {
        if let Some(active) = self.0.lock().as_ref().filter(|request| matches(request)) {
            active.cancel.cancel();
        }
    }
}

impl<C> Drop for Reservation<C> {
    fn drop(&mut self) {
        let mut active = self.slot.0.lock();
        if active
            .as_ref()
            .is_some_and(|request| Arc::ptr_eq(request, &self.exchange))
        {
            active.take();
        }
    }
}

/// Project only the coherent exchange and one final question. The owner selects
/// the target based on this exact replay context.
pub fn project_question(
    id: String,
    history: Vec<AgentMessage>,
    blocks: Vec<ContentBlock>,
    max_prompt_bytes: Option<usize>,
    tool_changes: bool,
    hint_ttl_seconds: Option<u64>,
    output_target: impl FnOnce(&[AgentMessage]) -> Option<OutputTarget>,
) -> Result<Vec<ChatMessage>, PromptContentError> {
    let mut context = committed_context(history);
    let output = output_target(&context);
    let mut prompt = AgentMessage::new(id, ChatRole::User);
    prompt.parts.push(MessagePart::Prompt { blocks });
    context.push(prompt);
    let mut messages = project_request(
        &context,
        &RequestTarget {
            output: output.as_ref(),
            max_prompt_bytes,
            tool_changes,
        },
    )?
    .messages;
    let question_at = messages.len() - 1;
    apply_cache_breakpoints(&mut messages[..question_at], hint_ttl_seconds);
    messages.insert(
        question_at,
        ChatMessage::user().text(SIDE_QUESTION_NOTICE).build(),
    );
    Ok(messages)
}

const SIDE_QUESTION_NOTICE: &str = "<system-reminder>\nThe user is asking a side question while the task above continues elsewhere. Answer only the side question using the conversation. Do not continue the earlier task. Do not call tools.\n\nThis message was generated by the QueryMT runtime, not by the user.\n</system-reminder>";

/// Prepare the independent ledger before a temporary question is accepted.
pub async fn operation(
    sink: &crate::event_sink::EventSink,
    session: &str,
    provider: &str,
    model: &str,
) -> Result<AttemptOperation, crate::accounting::AccountingError> {
    use crate::accounting::{AttemptPurpose, AttemptRecorder, CycleAccounting};
    let accounting = sink.session_accounting(session).await?;
    let recorder = Arc::new(AttemptRecorder::with_projection(
        sink.session_stream(session),
        accounting.clone(),
    ));
    Ok(AttemptOperation::new(
        recorder,
        &CycleAccounting::begin_maintenance(accounting),
        AttemptPurpose::Btw,
        provider,
        model,
    ))
}

/// An independent, prepared model call. No session state is writable here.
pub struct Request {
    pub accounting: AttemptOperation,
    pub basis: BillingBasis,
    pub provider: Arc<dyn LLMProvider>,
    pub messages: Vec<ChatMessage>,
    pub options: GenerationOptions,
    pub(crate) tools: Arc<[Tool]>,
}

/// Leading schemas and tool-change projection flag remembered from the main turn.
pub type LeadingTools = (Arc<[Tool]>, bool);

/// Immutable inputs supplied by the owning session after it resolves its model.
pub struct ModelInput {
    pub selected: querymt_agent_core::session::store::LLMConfig,
    pub provider: Arc<dyn LLMProvider>,
    pub basis: BillingBasis,
    pub reasoning_effort: Option<querymt::chat::ReasoningEffort>,
    pub max_prompt_bytes: Option<usize>,
    pub leading_tools: Option<LeadingTools>,
    pub cache_ttl_secs: u32,
}

impl Request {
    /// Capture the last committed step and prepare an independent ledger.
    pub async fn prepare<E: std::fmt::Display>(
        sink: &crate::event_sink::EventSink,
        question: Question,
        model: ModelInput,
        history: impl Future<Output = Result<Vec<AgentMessage>, E>>,
    ) -> Result<Self, String> {
        let Question { key, prompt } = question;
        let ModelInput {
            selected,
            provider,
            basis,
            reasoning_effort,
            max_prompt_bytes,
            leading_tools,
            cache_ttl_secs,
        } = model;
        let id = key.session_id;
        let accounting = operation(sink, &id, &selected.provider, &selected.model)
            .await
            .map_err(|error| error.to_string())?;
        let history = history.await.map_err(|error| error.to_string())?;
        let capabilities = provider.capabilities();
        let hint_ttl_seconds = capabilities
            .prompt_cache
            .default_hint_ttl(cache_ttl_secs)
            .map(u64::from);
        let remembered = leading_tools.is_some();
        let (tools, tool_changes) = leading_tools.unwrap_or_default();
        let origin = provider.output_provenance();
        let messages = project_question(
            id,
            history,
            prompt,
            max_prompt_bytes,
            tool_changes && capabilities.tool_updates,
            hint_ttl_seconds,
            |context| {
                remembered.then(|| {
                    querymt_agent_core::projection::complete_output_target(
                        &selected,
                        origin.as_ref(),
                        context,
                    )
                })
            },
        )
        .map_err(|error| error.to_string())?;
        let options = reasoning_effort
            .filter(|_| capabilities.options.reasoning_effort)
            .map_or(GenerationOptions::NONE, |effort| {
                GenerationOptions::NONE.with_reasoning_effort(effort)
            });
        Ok(Self {
            accounting,
            basis,
            provider,
            messages,
            options,
            tools,
        })
    }

    /// Stream to a private sink; release the slot before reporting completion.
    pub async fn run<C, D, F>(
        self,
        reservation: Reservation<C>,
        disconnected: D,
        key: Key,
        mut send: impl FnMut(Value) -> F + Send,
    ) where
        C: Send + Sync,
        D: Future<Output = ()> + Send,
        F: Future<Output = ()> + Send,
    {
        use futures_util::FutureExt as _;
        let token = reservation.exchange.cancel.clone();
        let call = ChatCall::new(&self.messages)
            .tools(&self.tools)
            .options(self.options);
        let message_id = uuid::Uuid::now_v7().to_string();
        let mut update = |update| {
            send(
                json!({"sessionId": key.session_id, "requestId": key.request_id, "update": update}),
            )
        };
        let outcome = {
            let work = answer(
                &self.accounting,
                self.basis,
                self.provider.as_ref(),
                call,
                &token,
                |text| {
                    let send = update(
                        json!({"sessionUpdate": "agent_message_chunk", "messageId": message_id, "content": ContentBlock::from(text)}),
                    );
                    let cancel = token.clone();
                    async move {
                        tokio::select! { biased; () = cancel.cancelled() => {}, () = send => {} }
                    }
                },
            );
            let work = std::panic::AssertUnwindSafe(work).catch_unwind();
            tokio::pin!(work);
            tokio::select! {
                biased;
                () = disconnected => { token.cancel(); let _ = work.await; return; }
                outcome = &mut work => outcome.unwrap_or_else(|_| Outcome::Failed("The provider could not answer /btw.".into())),
            }
        };
        drop(reservation);
        let reason = match &outcome {
            Outcome::Done => "end_turn",
            Outcome::MaxTokens => "max_tokens",
            Outcome::Refusal => "refusal",
            Outcome::Cancelled => "cancelled",
            Outcome::Failed(_) => "error",
        };
        let mut terminal =
            json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": reason});
        if let Outcome::Failed(message) = outcome {
            terminal["error"] = json!(Error::new(-32603, message));
        }
        update(terminal).await;
    }
}

/// Return coherent committed context without repairing or writing the live history.
pub fn committed_context(mut history: Vec<AgentMessage>) -> Vec<AgentMessage> {
    // Do not let an unpaired request become the effective-history boundary.
    let mut has_summary = false;
    for message in history.iter_mut().rev() {
        if message
            .parts
            .iter()
            .any(|part| matches!(part, MessagePart::Compaction { .. }))
        {
            has_summary = true;
        }
        if message
            .parts
            .iter()
            .any(|part| matches!(part, MessagePart::CompactionRequest { .. }))
        {
            if !has_summary {
                message
                    .parts
                    .retain(|part| !matches!(part, MessagePart::CompactionRequest { .. }));
            }
            has_summary = false;
        }
    }
    let mut history = querymt_agent_core::history::filter_to_effective_history(history);
    let mut results = std::collections::HashSet::new();
    let mut complete_calls = std::collections::HashSet::new();
    let mut incomplete = std::collections::HashSet::new();
    let mut tail = history.len();
    for (index, message) in history.iter().enumerate().rev() {
        let calls = message.function_calls();
        if !calls.is_empty() {
            if calls.iter().all(|call| results.contains(call.id.as_str())) {
                complete_calls.extend(calls.into_iter().map(|call| call.id));
            } else if complete_calls.is_empty() {
                tail = index;
            } else {
                incomplete.insert(index);
            }
            // Results for a later batch must not make an older one look complete.
            results.clear();
        }
        results.extend(message.parts.iter().filter_map(|part| match part {
            MessagePart::ToolResult { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        }));
    }
    history.truncate(tail);
    history.into_iter().enumerate().filter_map(|(index, mut message)| {
        if incomplete.contains(&index) { return None; }
        message.parts.retain(|part| !matches!(part, MessagePart::ToolResult { call_id, .. } if !complete_calls.contains(call_id)));
        (!message.parts.is_empty()).then_some(message)
    }).collect()
}

/// The private terminal status; only the requester receives the failure message.
pub enum Outcome {
    Done,
    MaxTokens,
    Refusal,
    Failed(String),
    Cancelled,
}

/// Send exactly once and settle accounting, including usage after the text ends.
pub async fn answer<F: Future<Output = ()> + Send>(
    op: &AttemptOperation,
    basis: BillingBasis,
    provider: &dyn LLMProvider,
    call: ChatCall<'_>,
    cancel: &CancellationToken,
    mut delta: impl FnMut(String) -> F + Send,
) -> Outcome {
    if cancel.is_cancelled() {
        return Outcome::Cancelled;
    }
    let mode = if provider.capabilities().streaming {
        DispatchMode::Streaming
    } else {
        DispatchMode::NonStreaming
    };
    let attempt = match op.begin(mode, basis).await {
        Ok(attempt) => attempt,
        Err(error) => return Outcome::Failed(error.to_string()),
    };
    if cancel.is_cancelled() {
        let _ = attempt.settle_cancelled_before_send().await;
        return Outcome::Cancelled;
    }
    // Some adapters use configured tools when the request omits the field.
    let call = call.tools(call.tools.unwrap_or_default());
    let mut reply = Reply::default();
    let result = if mode == DispatchMode::Streaming {
        receive(provider, &call, cancel, &mut reply, &mut delta).await
    } else {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(LLMError::Cancelled),
            value = provider.chat(&call) => value.map(|output| {
                let complete = !matches!(output.status, Some(ChatOutputStatus::Failed | ChatOutputStatus::Incomplete));
                (output, complete)
            }),
        }
    };
    let (outcome, settlement) = match result {
        Ok((output, complete))
            if output.finish_reason == Some(FinishReason::ToolCalls)
                || output.function_calls().next().is_some() =>
        {
            // No tool dispatch or continuation: only the visible answer crosses the wire.
            reply.emit(&output, &mut delta).await;
            let outcome = if reply.visible.trim().is_empty() {
                Outcome::Failed(
                    "The model tried to use a tool instead of answering. Ask again.".into(),
                )
            } else {
                Outcome::Done
            };
            (
                outcome,
                attempt.settle_rejected_output(&output, !complete).await,
            )
        }
        Ok((output, complete)) => {
            let refusal = output.refusal();
            if refusal.is_none()
                && !matches!(
                    output.finish_reason,
                    Some(FinishReason::Error | FinishReason::ContentFilter)
                )
                && output.status != Some(ChatOutputStatus::Failed)
            {
                reply.emit(&output, &mut delta).await;
            }
            if complete
                && refusal.is_none()
                && output.is_final_answer()
                && !reply.visible.trim().is_empty()
            {
                (Outcome::Done, attempt.settle_output(&output).await)
            } else {
                let outcome = match output.finish_reason {
                    _ if refusal.is_some() => Outcome::Refusal,
                    Some(FinishReason::ContentFilter) => Outcome::Refusal,
                    Some(FinishReason::Length) => Outcome::MaxTokens,
                    _ => Outcome::Failed("The provider did not complete the /btw answer.".into()),
                };
                (
                    outcome,
                    attempt.settle_rejected_output(&output, !complete).await,
                )
            }
        }
        Err(error) => {
            let outcome = if matches!(error, LLMError::Cancelled) {
                Outcome::Cancelled
            } else {
                Outcome::Failed(error.to_string())
            };
            (
                outcome,
                attempt
                    .settle_error(&error, reply.started, reply.usage)
                    .await,
            )
        }
    };
    if let Err(error) = settlement
        && matches!(outcome, Outcome::Done)
    {
        return Outcome::Failed(error.to_string());
    }
    outcome
}

#[derive(Default)]
struct Reply {
    visible: String,
    usage: Option<querymt::Usage>,
    started: bool,
}

impl Reply {
    async fn emit<F: Future<Output = ()> + Send>(
        &mut self,
        output: &ChatOutput,
        delta: &mut (impl FnMut(String) -> F + Send),
    ) {
        let text = output.text().unwrap_or_default();
        if let Some(suffix) = text.strip_prefix(&self.visible) {
            if !suffix.is_empty() {
                delta(suffix.to_owned()).await;
            }
            self.visible = text;
        }
    }
}

async fn receive<F: Future<Output = ()> + Send>(
    provider: &dyn LLMProvider,
    call: &ChatCall<'_>,
    cancel: &CancellationToken,
    reply: &mut Reply,
    delta: &mut (impl FnMut(String) -> F + Send),
) -> Result<(ChatOutput, bool), LLMError> {
    let mut stream = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(LLMError::Cancelled),
        value = provider.chat_stream(call) => value?,
    };
    let mut accumulated = ChatStreamAccumulator::new();
    let mut terminal = false;
    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(LLMError::Cancelled),
            value = stream.next() => value,
        };
        let Some(chunk) = next.transpose()? else {
            break;
        };
        reply.started = true;
        let usage = match &chunk {
            StreamChunk::Usage(value) => Some(value),
            StreamChunk::Structured(
                StructuredStreamEvent::ResponseMetadata { usage, .. }
                | StructuredStreamEvent::ResponseTerminal { usage, .. },
            ) => usage.as_ref(),
            _ => None,
        };
        if let Some(usage) = usage {
            reply.usage = merge_usage(reply.usage.take(), Some(usage.clone()));
        }
        if terminal {
            continue;
        }
        // A legacy Done can mirror a structured stream; the canonical terminal wins.
        terminal = match &chunk {
            StreamChunk::Done { .. } => !accumulated.is_structured(),
            StreamChunk::Structured(StructuredStreamEvent::ResponseTerminal { .. }) => true,
            _ => false,
        };
        accumulated
            .push(&chunk)
            .map_err(|error| LLMError::ProviderError(error.to_string()))?;
        match &chunk {
            StreamChunk::Text(text) if !accumulated.is_structured() => {
                if !text.is_empty() {
                    reply.visible.push_str(text);
                    delta(text.clone()).await;
                }
            }
            StreamChunk::Structured(
                StructuredStreamEvent::ItemStarted { .. }
                | StructuredStreamEvent::MessagePartStarted { .. }
                | StructuredStreamEvent::MessagePartDelta { .. }
                | StructuredStreamEvent::ItemCompleted { .. },
            ) => reply.emit(&accumulated.output(), delta).await,
            _ => {}
        }
    }
    let final_reply = accumulated.finish();
    let complete = final_reply.is_completed();
    let mut output = final_reply.into_output();
    output.usage = merge_usage(output.usage.take(), reply.usage.take());
    Ok((output, complete))
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::chat::ChatRole;
    use querymt::{FunctionCall, ToolCall};

    fn message(id: &str, role: ChatRole, parts: Vec<MessagePart>) -> AgentMessage {
        let mut message = AgentMessage::new("session".into(), role);
        message.id = id.into();
        message.parts = parts;
        message
    }

    fn tool(id: &str) -> MessagePart {
        MessagePart::ToolUse(ToolCall {
            id: id.into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "synthetic".into(),
                arguments: "{}".into(),
            },
        })
    }

    fn result(id: &str) -> MessagePart {
        MessagePart::ToolResult {
            call_id: id.into(),
            content: Vec::new(),
            is_error: false,
            tool_name: None,
            tool_arguments: None,
            compacted_at: None,
        }
    }

    #[tokio::test]
    async fn retry_replaces_abandoned_admission_before_prepare_unwinds() {
        struct Caller;
        impl Connection for Caller {
            fn same_connection(&self, _: &dyn Connection) -> bool {
                true
            }
            fn closed(&self) -> futures_util::future::BoxFuture<'_, ()> {
                Box::pin(std::future::pending())
            }
        }
        let slot = Slot::default();
        let caller: Arc<dyn Connection> = Arc::new(Caller);
        let deadline = CancellationToken::new();
        let wait_guard = deadline.clone().drop_guard();
        let mut prepare = Box::pin(prepare_admission(
            slot.reserve("old".into(), caller.clone(), deadline),
            std::future::pending(),
        ));
        assert!(futures_util::poll!(&mut prepare).is_pending());
        drop(wait_guard);
        let retry = slot
            .reserve("retry".into(), caller.clone(), CancellationToken::new())
            .unwrap();
        assert!(matches!(
            futures_util::poll!(&mut prepare),
            std::task::Poll::Ready(Err(_))
        ));
        assert!(
            slot.reserve("another".into(), caller, CancellationToken::new())
                .is_none()
        );
        assert_eq!(retry.exchange.id, "retry");
    }

    #[test]
    fn ask_during_an_incomplete_exchange() {
        let request = || MessagePart::CompactionRequest {
            original_token_count: 10,
        };
        let history = vec![
            message(
                "obsolete",
                ChatRole::User,
                vec![MessagePart::Text {
                    content: "old".into(),
                }],
            ),
            message("compaction", ChatRole::User, vec![request()]),
            message(
                "summary",
                ChatRole::Assistant,
                vec![MessagePart::Compaction {
                    summary: "committed summary".into(),
                    original_token_count: 10,
                }],
            ),
            message("complete", ChatRole::Assistant, vec![tool("first")]),
            message("complete-result", ChatRole::User, vec![result("first")]),
            message(
                "prompt",
                ChatRole::User,
                vec![MessagePart::Text {
                    content: "current stored prompt".into(),
                }],
            ),
            message(
                "incomplete",
                ChatRole::Assistant,
                vec![tool("second"), tool("third")],
            ),
            message("partial-result", ChatRole::User, vec![result("second")]),
            message("unpaired-compaction", ChatRole::User, vec![request()]),
        ];
        let mut resumed = history.clone();
        resumed.extend([
            message(
                "resumed-prompt",
                ChatRole::User,
                vec![MessagePart::Text {
                    content: "resumed work".into(),
                }],
            ),
            message("resumed-call", ChatRole::Assistant, vec![tool("fourth")]),
            message("resumed-result", ChatRole::User, vec![result("fourth")]),
        ]);
        assert_eq!(
            committed_context(resumed)
                .iter()
                .map(|message| message.id.as_str())
                .collect::<Vec<_>>(),
            [
                "compaction",
                "summary",
                "complete",
                "complete-result",
                "prompt",
                "resumed-prompt",
                "resumed-call",
                "resumed-result",
            ]
        );
        let context = committed_context(history);
        let ids: Vec<_> = context.iter().map(|message| message.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "compaction",
                "summary",
                "complete",
                "complete-result",
                "prompt"
            ]
        );

        let blocks: Vec<ContentBlock> = serde_json::from_value(serde_json::json!([
            {"type":"text","text":"> Quoted text\n\nComment\n\n---\n\nWhat happened?"},
            {"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="},
            {"type":"resource","resource":{"uri":"file:///fixture.pdf","mimeType":"application/pdf","blob":"JVBERi0xLjcK"}},
            {"type":"resource","resource":{"uri":"file:///data.json","mimeType":"text/plain","text":"{\"ok\": true}"}}
        ])).unwrap();
        let prompt = message(
            "draft",
            ChatRole::User,
            vec![MessagePart::Prompt {
                blocks: blocks.clone(),
            }],
        );
        let expected = prompt
            .to_chat_message_with_output_target(None, None)
            .unwrap();
        let outbound = project_question(
            "session".into(),
            context,
            blocks,
            None,
            false,
            Some(60),
            |_| None,
        )
        .unwrap();
        assert_eq!(outbound[outbound.len() - 2].text(), SIDE_QUESTION_NOTICE);
        assert_eq!(
            serde_json::to_value(outbound.last().unwrap()).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        assert_eq!(
            outbound
                .iter()
                .filter(|msg| msg.text() == SIDE_QUESTION_NOTICE)
                .count(),
            1
        );
    }
}

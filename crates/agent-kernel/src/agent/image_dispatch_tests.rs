//! Regression at the agent's real model-dispatch boundary, using only synthetic inputs.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use querymt::chat::{
    ChatCall, ChatInputPart, ChatOutput, ChatRole, MediaKind, MediaPart, MediaSource,
    ToolResultPart,
};
use querymt::error::{LLMError, ProviderErrorKind, ProviderFailure};
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMParams, LLMProvider};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::session::backend::StorageBackend;
use querymt_agent_services::test_helpers::{image_dimensions, synthetic_png};

use crate::session::compaction::COMPACTION_PROMPT;
use crate::test_utils::FixedContextPolicy;
use crate::test_utils::helpers::{UndoTestFixture, mock_querymt_tool_call};
use crate::test_utils::history_rig::done_saying;

const MODEL: &str = "claude-opus-4-7";
const ALIAS: &str = "image-dispatch-fixture";
const WIDE: (u32, u32) = (3886, 900);
const REFUSAL: &str = "For requests with more than 20 images, each image must be at most 3000 pixels in either dimension.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Chat,
    Manual,
    Automatic,
}

#[derive(Clone, Debug)]
struct Dispatch {
    summary: bool,
    dimensions: Vec<(u32, u32)>,
    rejected: bool,
    omission: bool,
    shown_labels: usize,
    streamed: bool,
}

#[derive(Clone, Copy, Default)]
enum Mode {
    #[default]
    Limit,
    RefuseOnce,
    RefuseTwice,
    Auth,
    AfterOutput,
    Incident,
    StreamingIncident,
    StreamingLimit,
    BlockedRecovery,
    IncidentThenTool,
    UnrelatedImplementation,
    Context,
    Transport,
}

#[derive(Clone, Default)]
struct ImageLimitModel(Arc<Mutex<Vec<Dispatch>>>, Mode);

#[async_trait]
impl querymt::chat::ChatProvider for ImageLimitModel {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        querymt::chat::ChatCapabilities::NONE.with_streaming(matches!(
            self.1,
            Mode::AfterOutput
                | Mode::StreamingIncident
                | Mode::StreamingLimit
                | Mode::BlockedRecovery
        ))
    }

    async fn chat_stream(
        &self,
        call: &ChatCall<'_>,
    ) -> Result<querymt::chat::ChatStream, LLMError> {
        if matches!(
            self.1,
            Mode::StreamingIncident | Mode::StreamingLimit | Mode::BlockedRecovery
        ) {
            use querymt::chat::{FinishReason, StreamChunk};
            let result = self.chat(call).await;
            self.0.lock().unwrap().last_mut().unwrap().streamed = true;
            if matches!(self.1, Mode::BlockedRecovery) && result.is_ok() {
                return std::future::pending().await;
            }
            let chunks = match result {
                Err(error) => vec![Err(error)],
                Ok(output) => vec![
                    Ok(StreamChunk::Text("synthetic response".into())),
                    Ok(StreamChunk::Usage(output.usage.unwrap())),
                    Ok(StreamChunk::Done {
                        finish_reason: FinishReason::Stop,
                    }),
                ],
            };
            return Ok(Box::pin(futures_util::stream::iter(chunks)));
        }
        let Err(error) = self.chat(call).await else {
            panic!("expected a scripted image refusal");
        };
        Ok(Box::pin(futures_util::stream::iter([
            Ok(querymt::chat::StreamChunk::Text("partial summary".into())),
            Err(error),
        ])))
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let mut summary = false;
        let mut omission = false;
        let mut shown_labels = 0;
        let mut dimensions = Vec::new();
        for part in call
            .messages
            .iter()
            .flat_map(|msg| msg.portable_input_parts())
        {
            match part {
                ChatInputPart::Text { text } => summary |= text.starts_with(COMPACTION_PROMPT),
                ChatInputPart::Attachment(media) => read_dimensions(&media, &mut dimensions),
                ChatInputPart::ToolResult(result) => {
                    for part in result.parts {
                        match part {
                            ToolResultPart::Attachment(media) => {
                                read_dimensions(&media, &mut dimensions)
                            }
                            ToolResultPart::Text { text } => {
                                shown_labels += usize::from(text.starts_with("[Image shown at "));
                                omission |=
                                    text.starts_with("[Image omitted from this model request:")
                            }
                        }
                    }
                }
                ChatInputPart::ToolChange(_) => {}
            }
        }
        let mut seen = self.0.lock().unwrap();
        let rejected = match self.1 {
            Mode::Limit | Mode::StreamingLimit => {
                dimensions.len() > 20 && dimensions.iter().any(|&(w, h)| w.max(h) > 3000)
            }
            Mode::RefuseOnce
            | Mode::AfterOutput
            | Mode::Incident
            | Mode::StreamingIncident
            | Mode::IncidentThenTool
            | Mode::BlockedRecovery => seen.is_empty(),
            Mode::RefuseTwice => seen.len() < 2,
            Mode::Auth | Mode::Context | Mode::Transport | Mode::UnrelatedImplementation => false,
        };
        seen.push(Dispatch {
            summary,
            dimensions,
            rejected,
            omission,
            shown_labels,
            streamed: false,
        });
        let invalid = |message| {
            LLMError::ProviderResponseError(Box::new(
                ProviderFailure::new(ProviderErrorKind::InvalidRequest, message)
                    .with_error_type(Some("invalid_request_error".into())),
            ))
        };
        match self.1 {
            Mode::Auth => Err(LLMError::AuthError(
                "synthetic authentication failure".into(),
            )),
            Mode::Context => Err(invalid("context length exceeds the maximum allowed tokens")),
            Mode::Transport => Err(LLMError::HttpError("synthetic transport failure".into())),
            Mode::Incident
            | Mode::StreamingIncident
            | Mode::IncidentThenTool
            | Mode::BlockedRecovery
                if rejected =>
            {
                Err(invalid(
                    "messages.33.content.1.image.source.base64.data: At least one of the image dimensions exceed max allowed size for many-image requests: 3000 pixels",
                ))
            }
            Mode::IncidentThenTool if seen.len() == 2 => Ok(ChatOutput::from_projections(
                None,
                None,
                Some(vec![mock_querymt_tool_call(
                    "only-write",
                    "write_file",
                    r#"{"path":"recovery-fixture.txt","content":"synthetic fixture"}"#,
                )]),
                done_saying("", 10).usage,
                Some(querymt::chat::FinishReason::ToolCalls),
            )),
            _ if rejected => Err(invalid(REFUSAL)),
            _ => Ok(done_saying("synthetic response", 10)),
        }
    }
}

fn read_dimensions(media: &MediaPart, dimensions: &mut Vec<(u32, u32)>) {
    if media.kind == MediaKind::Image
        && let MediaSource::Inline { data } = media.source()
    {
        dimensions.push(image_dimensions(data));
    }
}

#[async_trait]
impl querymt::completion::CompletionProvider for ImageLimitModel {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("image fixture".into()))
    }
}
#[async_trait]
impl querymt::embedding::EmbeddingProvider for ImageLimitModel {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("image fixture".into()))
    }
}
impl LLMProvider for ImageLimitModel {}

impl LLMProviderFactory for ImageLimitModel {
    fn name(&self) -> &str {
        if matches!(self.1, Mode::UnrelatedImplementation) {
            "openai"
        } else {
            "anthropic"
        }
    }
    fn config_schema(&self) -> String {
        "{}".into()
    }
    fn from_config(&self, _: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        Ok(Box::new(self.clone()))
    }
    fn list_models<'a>(&'a self, _: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(vec![MODEL.into()]) })
    }
}

fn picture(data: Vec<u8>) -> ToolResultPart {
    ToolResultPart::Attachment(Box::new(
        MediaPart::new(
            MediaKind::Image,
            Some("image/png".parse().unwrap()),
            MediaSource::Inline { data },
        )
        .unwrap(),
    ))
}

async fn seed_history(
    fixture: &UndoTestFixture,
    session: &str,
    count: usize,
    wide: bool,
    route: Route,
) -> (String, Vec<ToolResultPart>) {
    let store = fixture.storage.session_store();
    fixture
        .add_user_message_at(session, "Inspect the pictures", 1)
        .await
        .unwrap();
    let mut call = AgentMessage::new(session.into(), ChatRole::Assistant);
    call.created_at = 2;
    call.parts.push(MessagePart::ToolUse(mock_querymt_tool_call(
        "capture-1",
        "capture",
        "{}",
    )));
    store.add_message(session, call).await.unwrap();

    let small = picture(synthetic_png(48, 32));
    let mut results = vec![small.clone(); count];
    if wide {
        results[0] = picture(synthetic_png(WIDE.0, WIDE.1));
    }
    let mut result = AgentMessage::new(session.into(), ChatRole::User);
    result.created_at = 3;
    result.parts.push(MessagePart::ToolResult {
        call_id: "capture-1".into(),
        content: results.clone(),
        is_error: false,
        tool_name: Some("capture".into()),
        tool_arguments: Some("{}".into()),
        compacted_at: None,
    });
    let result_id = result.id.clone();
    store.add_message(session, result).await.unwrap();
    let previous_reply = if route == Route::Automatic {
        // Trigger preflight compaction from old history, not from a current
        // user prompt that must still fit after compaction.
        "The earlier analysis of the archived pictures had several findings. ".repeat(1_200)
    } else {
        "Pictures captured".into()
    };
    fixture
        .add_assistant_message_at(session, &previous_reply, 4)
        .await
        .unwrap();
    (result_id, results)
}

async fn session_with_model(route: Route, model: &ImageLimitModel) -> (UndoTestFixture, String) {
    let middleware = if route == Route::Automatic {
        vec![Arc::new(FixedContextPolicy::compacting_at(25))
            as Arc<dyn crate::middleware::Middleware>]
    } else {
        Vec::new()
    };
    let fixture = UndoTestFixture::with_named_factory(
        ALIAS,
        Arc::new(model.clone()),
        middleware,
        |builder| {
            if route == Route::Automatic {
                builder
                    .with_compaction_enabled()
                    .with_context_window_override(40_000)
            } else {
                builder
            }
        },
    )
    .await
    .unwrap();
    let session = fixture.create_session().await.unwrap();
    bind_model(&fixture, &session, ALIAS, MODEL).await;
    (fixture, session)
}

async fn bind_model(fixture: &UndoTestFixture, session: &str, provider: &str, model: &str) {
    let store = fixture.storage.session_store();
    let config = store
        .create_or_get_llm_config(&LLMParams::new().provider(provider).model(model))
        .await
        .unwrap();
    store
        .set_session_llm_config(session, config.id)
        .await
        .unwrap();
}

async fn dispatch(route: Route, count: usize, wide: bool) {
    let model = ImageLimitModel::default();
    let (fixture, session) = session_with_model(route, &model).await;
    let (result_id, originals) = seed_history(&fixture, &session, count, wide, route).await;

    let prompt = match route {
        Route::Chat | Route::Automatic => "Describe the pictures",
        Route::Manual => "/compact",
    };
    let mut events = fixture.handle.config.subscribe_events();
    let response = fixture.prompt(&session, prompt).await;
    let completed = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut compacted = false;
        loop {
            let event = events.recv().await.unwrap();
            if event.session_id() != session {
                continue;
            }
            match event.kind() {
                AgentEventKind::CompactionEnd { .. } => compacted = true,
                AgentEventKind::RunCompleted { .. } => break compacted,
                _ => {}
            }
        }
    })
    .await
    .expect("run completed");
    let stored = fixture
        .storage
        .session_store()
        .get_history(&session)
        .await
        .unwrap();
    let durable = stored
        .iter()
        .find(|message| message.id == result_id)
        .expect("original result is still stored");
    assert!(
        matches!(durable.parts.as_slice(), [MessagePart::ToolResult { content, .. }] if content == &originals),
        "stored image bytes or metadata changed"
    );
    let seen = model.0.lock().unwrap();
    let attempted_summary = route != Route::Chat;
    let image_request = seen
        .iter()
        .find(|call| call.summary == attempted_summary && !call.dimensions.is_empty());
    let observation = image_request.map(|call| {
        (
            call.dimensions.len(),
            call.dimensions.iter().max().copied(),
            call.rejected,
        )
    });
    assert_eq!(
        observation.map(|entry| entry.0),
        Some(count),
        "{route:?}: expected image count at dispatch; observed {observation:?}; calls={}",
        seen.len()
    );
    assert!(
        !seen.iter().any(|call| call.rejected),
        "{route:?}: provider rejected projected history: {REFUSAL} Observed {observation:?}."
    );
    assert!(
        response.is_ok(),
        "{route:?}: prompting failed despite no image refusal; compacted={completed}, calls={}",
        seen.len()
    );
    assert_eq!(
        completed, attempted_summary,
        "{route:?}: unexpected compaction outcome"
    );
}

#[tokio::test]
async fn many_images_chat_controls() {
    dispatch(Route::Chat, 12, true).await;
    dispatch(Route::Chat, 20, true).await;
    dispatch(Route::Chat, 23, false).await;
}

#[tokio::test]
async fn many_images_manual_compaction_controls() {
    dispatch(Route::Manual, 12, true).await;
    dispatch(Route::Manual, 20, true).await;
    dispatch(Route::Manual, 23, false).await;
}

#[tokio::test]
async fn many_images_automatic_compaction_controls() {
    dispatch(Route::Automatic, 12, true).await;
    dispatch(Route::Automatic, 23, false).await;
}

#[tokio::test]
async fn many_images_chat_at_twenty_one() {
    dispatch(Route::Chat, 21, true).await;
}

#[tokio::test]
async fn many_images_chat_at_twenty_three() {
    dispatch(Route::Chat, 23, true).await;
}

#[tokio::test]
async fn many_images_manual_compaction() {
    dispatch(Route::Manual, 23, true).await;
}

#[tokio::test]
async fn many_images_automatic_compaction() {
    dispatch(Route::Automatic, 23, true).await;
}

async fn recovery_dispatch(route: Route, mode: Mode) {
    let model = ImageLimitModel(Arc::default(), mode);
    let (fixture, session) = session_with_model(route, &model).await;
    let _original = seed_history(&fixture, &session, 1, true, route).await;
    let prompt = if route == Route::Manual {
        "/compact"
    } else {
        "Describe the picture"
    };
    let result = fixture.prompt(&session, prompt).await;
    let seen = model.0.lock().unwrap();
    if matches!(mode, Mode::Transport) {
        assert!(!seen.is_empty());
        assert!(
            seen.iter()
                .all(|call| !call.omission && call.dimensions == [(2576, 597)])
        );
        assert!(result.is_err());
        println!(
            "{route:?}: {} ordinary transport attempts, none omitted images",
            seen.len()
        );
        return;
    }
    let count = if matches!(mode, Mode::Auth | Mode::AfterOutput | Mode::Context) {
        1
    } else {
        2
    };
    assert_eq!(seen.len(), count, "physical model calls");
    assert_eq!(seen[0].dimensions.len(), 1);
    assert!(!seen[0].omission);
    if count == 2 {
        assert!(seen[1].dimensions.is_empty());
        assert!(seen[1].omission);
    }
    assert_eq!(
        result.is_ok(),
        matches!(mode, Mode::RefuseOnce | Mode::Incident)
    );
}

#[tokio::test]
async fn image_refusal_allows_one_different_chat_request() {
    recovery_dispatch(Route::Chat, Mode::RefuseOnce).await;
    recovery_dispatch(Route::Chat, Mode::RefuseTwice).await;
}

#[tokio::test]
async fn image_refusal_allows_one_different_summary_request() {
    recovery_dispatch(Route::Manual, Mode::RefuseOnce).await;
    recovery_dispatch(Route::Manual, Mode::RefuseTwice).await;
}

#[tokio::test]
async fn exact_incident_wording_allows_one_different_request() {
    recovery_dispatch(Route::Chat, Mode::Incident).await;
    recovery_dispatch(Route::Manual, Mode::Incident).await;
}

#[tokio::test]
async fn authentication_error_never_omits_images() {
    recovery_dispatch(Route::Chat, Mode::Auth).await;
    recovery_dispatch(Route::Manual, Mode::Auth).await;
}

#[tokio::test]
async fn unrelated_context_and_transport_errors_never_omit_images() {
    for route in [Route::Chat, Route::Manual] {
        recovery_dispatch(route, Mode::Context).await;
        recovery_dispatch(route, Mode::Transport).await;
    }
}

#[tokio::test]
async fn summary_stream_after_output_never_retries_refused_images() {
    recovery_dispatch(Route::Manual, Mode::AfterOutput).await;
}

#[tokio::test]
async fn new_user_image_is_prepared_only_for_the_model() {
    use crate::acp::protocol::{ContentBlock, ImageContent, PromptRequest, TextContent};
    use crate::send_agent::SendAgent;
    use base64::Engine as _;

    let model = ImageLimitModel::default();
    let (fixture, session) = session_with_model(Route::Chat, &model).await;
    let data = base64::engine::general_purpose::STANDARD.encode(synthetic_png(WIDE.0, WIDE.1));
    let prompt = PromptRequest::new(
        session.clone(),
        vec![
            ContentBlock::Text(TextContent::new("Describe my picture")),
            ContentBlock::Image(ImageContent::new(data.clone(), "image/png")),
        ],
    );
    let response = SendAgent::prompt(&fixture.handle, prompt).await;
    assert!(response.is_ok(), "new user image prompt failed");
    let stored = fixture
        .storage
        .session_store()
        .get_history(&session)
        .await
        .unwrap();
    let has_original = stored
        .iter()
        .flat_map(|message| &message.parts)
        .any(|part| {
            matches!(part, MessagePart::Prompt { blocks } if blocks.iter().any(|block| {
                matches!(block, ContentBlock::Image(image) if image.data == data)
            }))
        });
    assert!(has_original, "the user prompt must hold the original image");
    let sent = model.0.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].dimensions, [(2576, 597)]);
}

#[tokio::test]
async fn streaming_history_grows_through_the_many_image_boundary() {
    use crate::acp::protocol::{ContentBlock, ImageContent, PromptRequest, TextContent};
    use crate::send_agent::SendAgent;
    use base64::Engine as _;

    let model = ImageLimitModel(Arc::default(), Mode::StreamingLimit);
    let (fixture, session) = session_with_model(Route::Chat, &model).await;
    seed_history(&fixture, &session, 12, true, Route::Chat).await;
    let small = base64::engine::general_purpose::STANDARD.encode(synthetic_png(48, 32));
    for added in [0, 8, 1, 2] {
        let mut blocks = vec![ContentBlock::Text(TextContent::new("Continue"))];
        blocks.extend(
            (0..added).map(|_| ContentBlock::Image(ImageContent::new(small.clone(), "image/png"))),
        );
        assert!(
            SendAgent::prompt(&fixture.handle, PromptRequest::new(session.clone(), blocks))
                .await
                .is_ok()
        );
    }
    let calls = model.0.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for (call, count) in calls.iter().zip([12, 20, 21, 23]) {
        assert!(call.streamed && !call.omission && !call.rejected);
        assert_eq!(call.dimensions.len(), count);
        assert_eq!(call.dimensions[0], (2576, 597));
        assert_eq!(call.shown_labels, 1);
    }
}

#[tokio::test]
async fn unrelated_implementation_does_not_get_claude_image_policy() {
    let model = ImageLimitModel(Arc::default(), Mode::UnrelatedImplementation);
    let (fixture, session) = session_with_model(Route::Chat, &model).await;
    seed_history(&fixture, &session, 1, true, Route::Chat).await;
    fixture
        .prompt_to_completion(&session, "Describe the picture")
        .await
        .unwrap();
    let calls = model.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].dimensions, [WIDE]);
    assert!(!calls[0].omission);
}

#[tokio::test]
async fn forked_and_reloaded_history_uses_the_selected_summary_model() {
    use crate::acp::protocol::{CloseSessionRequest, ForkSessionRequest, LoadSessionRequest};
    use crate::send_agent::SendAgent;
    use crate::worktree::HandoffHost;

    let model = ImageLimitModel::default();
    let fixture =
        UndoTestFixture::with_named_factory(ALIAS, Arc::new(model.clone()), vec![], |builder| {
            builder.with_compaction_config(crate::config::CompactionConfig {
                auto: false,
                model: Some("claude-sonnet-4-6".into()),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    let cwd = fixture.worktree.path().to_path_buf();
    let source = fixture.create_session().await.unwrap();
    bind_model(&fixture, &source, ALIAS, MODEL).await;
    let (_, originals) = seed_history(&fixture, &source, 1, true, Route::Chat).await;
    let fork = SendAgent::fork_session(
        &fixture.handle,
        ForkSessionRequest::new(source.clone(), cwd.clone()),
    )
    .await
    .expect("fork the stored source");
    let fork = fork.session_id.to_string();
    SendAgent::load_session(
        &fixture.handle,
        LoadSessionRequest::new(fork.clone(), cwd.clone()),
    )
    .await
    .expect("load the fork");
    fixture
        .prompt_to_completion(&fork, "Continue the fork")
        .await
        .expect("prompt the fork");
    SendAgent::close_session(&fixture.handle, CloseSessionRequest::new(source.clone()))
        .await
        .expect("unload the source actor");
    SendAgent::load_session(
        &fixture.handle,
        LoadSessionRequest::new(source.clone(), cwd),
    )
    .await
    .expect("reload the source");
    fixture
        .prompt_to_completion(&source, "Continue the reloaded source")
        .await
        .expect("prompt after loading");
    HandoffHost::summarize(&fixture.handle, &source)
        .await
        .expect("generate the actual handoff summary");
    fixture
        .prompt_to_completion(&fork, "/compact")
        .await
        .expect("compact the fork");
    for id in [&source, &fork] {
        let history = fixture
            .storage
            .session_store()
            .get_history(id)
            .await
            .unwrap();
        assert!(history.iter().flat_map(|message| &message.parts).any(|part| matches!(part, MessagePart::ToolResult { content, .. } if content == &originals)), "stored original image changed or disappeared");
    }
    let requests = model.0.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for (index, call) in requests.iter().enumerate() {
        assert_eq!(call.summary, index >= 2);
        assert!(!call.omission);
        assert_eq!(
            call.dimensions,
            [if index < 2 { (2576, 597) } else { (1568, 363) }]
        );
    }
}

#[tokio::test]
async fn local_image_omission_is_disclosed_in_handoff_and_manual_summaries() {
    use crate::worktree::{HandoffHost, HandoffSummary};

    let model = ImageLimitModel::default();
    let (fixture, session) = session_with_model(Route::Manual, &model).await;
    seed_history(&fixture, &session, 1, false, Route::Manual).await;
    let mut call = AgentMessage::new(session.clone(), ChatRole::Assistant);
    call.created_at = 5;
    call.parts.push(MessagePart::ToolUse(mock_querymt_tool_call(
        "broken-image",
        "capture",
        "{}",
    )));
    let mut result = AgentMessage::new(session.clone(), ChatRole::User);
    result.created_at = 6;
    result.parts.push(MessagePart::ToolResult {
        call_id: "broken-image".into(),
        content: vec![picture(b"not a PNG".to_vec())],
        is_error: false,
        tool_name: Some("capture".into()),
        tool_arguments: None,
        compacted_at: None,
    });
    let store = fixture.storage.session_store();
    store.add_message(&session, call).await.unwrap();
    store.add_message(&session, result).await.unwrap();
    let HandoffSummary::Summary(handoff) = HandoffHost::summarize(&fixture.handle, &session)
        .await
        .unwrap()
    else {
        panic!("expected a handoff summary");
    };
    fixture
        .prompt_to_completion(&session, "/compact")
        .await
        .unwrap();
    let stored = store.get_history(&session).await.unwrap();
    let manual = stored
        .iter()
        .flat_map(|message| &message.parts)
        .find_map(|part| {
            if let MessagePart::Compaction { summary, .. } = part {
                Some(summary)
            } else {
                None
            }
        })
        .expect("stored manual summary");
    for summary in [&handoff, manual] {
        assert_eq!(
            summary
                .matches("Images were omitted from the summary request.")
                .count(),
            1
        );
    }
    let requests = model.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|call| call.summary && call.omission && call.dimensions == [(48, 32)])
    );
}

#[tokio::test]
async fn proof_chat_image_recovery_uses_one_logical_operation() {
    for mode in [Mode::Incident, Mode::StreamingIncident] {
        let model = ImageLimitModel(Arc::default(), mode);
        let (fixture, session) = session_with_model(Route::Chat, &model).await;
        seed_history(&fixture, &session, 1, true, Route::Chat).await;
        fixture
            .prompt_to_completion(&session, "Describe the picture")
            .await
            .unwrap();
        let events = fixture
            .storage
            .event_journal()
            .load_session_stream(&session, None, None)
            .await
            .unwrap();
        let mut starts = 0;
        let mut end = None;
        let mut settled = Vec::new();
        for event in events {
            match event.kind {
                AgentEventKind::LlmRequestStart { .. } => starts += 1,
                AgentEventKind::LlmRequestEnd { accounting, .. } => end = accounting,
                AgentEventKind::LlmAttemptSettled { settlement } => settled.push(settlement),
                _ => {}
            }
        }
        assert!(
            model
                .0
                .lock()
                .unwrap()
                .iter()
                .all(|call| call.streamed == matches!(mode, Mode::StreamingIncident)),
            "exercise both dispatch branches"
        );
        assert_eq!(starts, 1, "one logical request start");
        assert_eq!(settled.len(), 2, "physical attempts must each settle");
        let a = &settled[0].attempt;
        let b = &settled[1].attempt;
        assert_ne!(a.attempt_id, b.attempt_id);
        assert_eq!((a.attempt_index, b.attempt_index), (0, 1));
        assert_eq!(
            a.operation_id, b.operation_id,
            "two settlements belong to distinct logical operations"
        );
        assert_eq!(a.cycle_id, b.cycle_id);
        assert!(settled[0].usage.is_none());
        assert!(settled[1].usage.is_some());
        let end = end.expect("logical request accounting");
        assert_eq!(end.operation_id, a.operation_id);
        assert_eq!(
            end.attempt_ids,
            [a.attempt_id.clone(), b.attempt_id.clone()]
        );
    }
}

#[tokio::test]
async fn cancellation_interrupts_blocked_recovery_stream_establishment() {
    use crate::acp::protocol::CancelNotification;
    use crate::send_agent::SendAgent;
    use std::time::Duration;

    let model = ImageLimitModel(Arc::default(), Mode::BlockedRecovery);
    let (fixture, session) = session_with_model(Route::Chat, &model).await;
    seed_history(&fixture, &session, 1, true, Route::Chat).await;
    let cancel = async {
        while model.0.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        SendAgent::cancel(&fixture.handle, CancelNotification::new(session.clone()))
            .await
            .unwrap();
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        let (_, ()) = tokio::join!(fixture.prompt(&session, "Describe the picture"), cancel);
    })
    .await
    .expect("cancellation must end the blocked recovery request");
    assert_eq!(model.0.lock().unwrap().len(), 2);
    let events = fixture
        .storage
        .event_journal()
        .load_session_stream(&session, None, None)
        .await
        .unwrap();
    let settled: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event.kind {
            AgentEventKind::LlmAttemptSettled { settlement } => Some(settlement),
            _ => None,
        })
        .collect();
    assert_eq!(settled.len(), 2);
    assert!(settled[0].attempt.operation_id == settled[1].attempt.operation_id);
    assert!(settled[1].usage.is_none());
}

#[tokio::test]
async fn refused_picture_stays_omitted_after_a_real_tool_runs_once() {
    let model = ImageLimitModel(Arc::default(), Mode::IncidentThenTool);
    let (fixture, session) = session_with_model(Route::Chat, &model).await;
    seed_history(&fixture, &session, 1, true, Route::Chat).await;
    fixture
        .prompt_to_completion(&session, "Describe the picture")
        .await
        .unwrap();
    {
        let requests = model.0.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].dimensions, [(2576, 597)]);
        assert_eq!(requests[0].shown_labels, 1);
        assert!(
            requests[1..]
                .iter()
                .all(|call| call.dimensions.is_empty() && call.omission && call.shown_labels == 0)
        );
    }
    let stored = fixture
        .storage
        .session_store()
        .get_history(&session)
        .await
        .unwrap();
    let results = stored.iter().flat_map(|message| &message.parts).filter(|part| {
        matches!(part, MessagePart::ToolResult { call_id, is_error: false, .. } if call_id == "only-write")
    }).count();
    assert_eq!(results, 1);
    assert_eq!(
        std::fs::read_to_string(fixture.worktree.path().join("recovery-fixture.txt")).unwrap(),
        "synthetic fixture"
    );
}

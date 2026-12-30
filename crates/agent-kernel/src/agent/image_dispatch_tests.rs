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
}

#[derive(Clone, Copy, Default)]
enum Mode {
    #[default]
    Limit,
    RefuseOnce,
    RefuseTwice,
    Auth,
    AfterOutput,
}

#[derive(Clone, Default)]
struct ImageLimitModel(Arc<Mutex<Vec<Dispatch>>>, Mode);

#[async_trait]
impl querymt::chat::ChatProvider for ImageLimitModel {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        querymt::chat::ChatCapabilities::NONE.with_streaming(matches!(self.1, Mode::AfterOutput))
    }

    async fn chat_stream(
        &self,
        call: &ChatCall<'_>,
    ) -> Result<querymt::chat::ChatStream, LLMError> {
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
            Mode::Limit => {
                dimensions.len() > 20 && dimensions.iter().any(|&(w, h)| w.max(h) > 3000)
            }
            Mode::RefuseOnce | Mode::AfterOutput => seen.is_empty(),
            Mode::RefuseTwice => seen.len() < 2,
            Mode::Auth => false,
        };
        seen.push(Dispatch {
            summary,
            dimensions,
            rejected,
            omission,
        });
        if matches!(self.1, Mode::Auth) {
            Err(LLMError::AuthError(
                "synthetic authentication failure".into(),
            ))
        } else if rejected {
            Err(LLMError::ProviderResponseError(Box::new(
                ProviderFailure::new(ProviderErrorKind::InvalidRequest, REFUSAL)
                    .with_error_type(Some("invalid_request_error".into())),
            )))
        } else {
            Ok(done_saying("synthetic response", 10))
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
        "anthropic"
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
    let fixture =
        UndoTestFixture::with_named_factory(Arc::new(model.clone()), middleware, |builder| {
            if route == Route::Automatic {
                builder
                    .with_compaction_enabled()
                    .with_context_window_override(40_000)
            } else {
                builder
            }
        })
        .await
        .unwrap();
    let session = fixture.create_session().await.unwrap();
    let store = fixture.storage.session_store();
    let config = store
        .create_or_get_llm_config(&LLMParams::new().provider(model.name()).model(MODEL))
        .await
        .unwrap();
    store
        .set_session_llm_config(&session, config.id)
        .await
        .unwrap();
    (fixture, session)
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
    let count = if matches!(mode, Mode::Auth | Mode::AfterOutput) {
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
    assert_eq!(result.is_ok(), matches!(mode, Mode::RefuseOnce));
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
async fn authentication_error_never_omits_images() {
    recovery_dispatch(Route::Chat, Mode::Auth).await;
    recovery_dispatch(Route::Manual, Mode::Auth).await;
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

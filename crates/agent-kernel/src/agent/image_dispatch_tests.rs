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
}

#[derive(Clone, Default)]
struct ImageLimitModel(Arc<Mutex<Vec<Dispatch>>>);

#[async_trait]
impl querymt::chat::ChatProvider for ImageLimitModel {
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let mut summary = false;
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
                        if let ToolResultPart::Attachment(media) = part {
                            read_dimensions(&media, &mut dimensions);
                        }
                    }
                }
                ChatInputPart::ToolChange(_) => {}
            }
        }
        let rejected = dimensions.len() > 20 && dimensions.iter().any(|&(w, h)| w.max(h) > 3000);
        self.0.lock().unwrap().push(Dispatch {
            summary,
            dimensions,
            rejected,
        });
        if rejected {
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
) {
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
        content: results,
        is_error: false,
        tool_name: Some("capture".into()),
        tool_arguments: Some("{}".into()),
        compacted_at: None,
    });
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
}

async fn dispatch(route: Route, count: usize, wide: bool) {
    let model = ImageLimitModel::default();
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
    seed_history(&fixture, &session, count, wide, route).await;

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

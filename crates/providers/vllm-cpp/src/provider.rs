//! `VllmCppProvider`: chat and streaming chat on a shared engine.

use std::num::NonZeroU64;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatCapabilities, ChatOutput, ChatProvider, ChatStream, ChatStreamAccumulator,
    ChatStreamFinish, GenerationOptionSupport,
};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::LLMError;

use crate::config::VllmCppConfig;
use crate::generation::start;
use crate::model::SharedEngine;
use crate::request::build_request;

pub(crate) struct VllmCppProvider {
    cfg: VllmCppConfig,
    engine: Arc<SharedEngine>,
}

impl VllmCppProvider {
    pub(crate) const fn new(cfg: VllmCppConfig, engine: Arc<SharedEngine>) -> Self {
        Self { cfg, engine }
    }
}

#[async_trait]
impl ChatProvider for VllmCppProvider {
    fn capabilities(&self) -> ChatCapabilities {
        let caps =
            ChatCapabilities::NONE
                .with_streaming(true)
                .with_options(GenerationOptionSupport {
                    max_tokens: true,
                    reasoning_effort: false,
                });
        match NonZeroU64::new(u64::from(self.engine.max_model_len)) {
            Some(window) => caps.with_context_window(window),
            None => caps,
        }
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let request = build_request(&self.cfg, call)?;
        let mut stream = start(&self.engine, request).await?;
        let mut accumulator = ChatStreamAccumulator::new();
        while let Some(chunk) = stream.next().await {
            accumulator
                .push(&chunk?)
                .map_err(|err| LLMError::ResponseFormatError {
                    message: format!("vllm_cpp: {err}"),
                    raw_response: String::new(),
                })?;
        }
        match accumulator.finish() {
            ChatStreamFinish::Completed(output) | ChatStreamFinish::Incomplete { output, .. } => {
                Ok(output)
            }
            ChatStreamFinish::Failed { error, .. } => Err(LLMError::ResponseFormatError {
                message: format!("vllm_cpp: {error}"),
                raw_response: String::new(),
            }),
        }
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let request = build_request(&self.cfg, call)?;
        let rx = start(&self.engine, request).await?;
        Ok(Box::pin(rx))
    }
}

#[async_trait]
impl CompletionProvider for VllmCppProvider {
    async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented(
            "vllm_cpp: text completion is not implemented".to_owned(),
        ))
    }
}

#[async_trait]
impl EmbeddingProvider for VllmCppProvider {
    async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented(
            "vllm_cpp: embeddings are not implemented".to_owned(),
        ))
    }
}

impl LLMProvider for VllmCppProvider {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::native;
    use crate::generation::testing::{ScriptedDriver, Step};
    use crate::generation::{ChatDriver, ThreadSpawner};
    use querymt::chat::{ChatMessage, FinishReason};
    use serde_json::json;
    use std::sync::mpsc;

    fn provider(driver: ScriptedDriver, max_model_len: u32) -> VllmCppProvider {
        let cfg = VllmCppConfig::from_json(
            &json!({"model": "owner/repo", "max_model_len": max_model_len}).to_string(),
        )
        .unwrap();
        let engine = Arc::new(SharedEngine::new(
            Box::new(driver) as Box<dyn ChatDriver>,
            1,
            max_model_len,
            Arc::default(),
            Arc::new(ThreadSpawner),
        ));
        VllmCppProvider::new(cfg, engine)
    }

    #[test]
    fn configured_context_size_is_reported() {
        let caps = provider(ScriptedDriver::new(vec![]), 8192).capabilities();
        assert_eq!(caps.context_window, NonZeroU64::new(8192));
        assert!(caps.streaming);
        assert!(caps.options.max_tokens);
        assert!(!caps.options.reasoning_effort);
        assert!(!caps.tool_updates);
    }

    #[tokio::test]
    async fn blocking_chat_returns_the_assembled_reply() {
        let provider = provider(
            ScriptedDriver::new(vec![vec![
                Step::Event(native::reasoning("think"), false),
                Step::Event(native::content("hi"), false),
                Step::Event(native::finish("stop"), false),
                Step::Event(native::usage(12, 3), false),
                Step::Event(String::new(), true),
            ]]),
            2048,
        );
        let messages = vec![ChatMessage::user().text("hello").build()];
        let output = provider.chat(&ChatCall::new(&messages)).await.unwrap();
        assert_eq!(output.text().as_deref(), Some("hi"));
        assert_eq!(output.thinking().as_deref(), Some("think"));
        assert_eq!(output.finish_reason, Some(FinishReason::Stop));
        let usage = output.usage.expect("usage");
        assert_eq!((usage.input_tokens, usage.output_tokens), (12, 3));
    }

    #[tokio::test]
    async fn cancelled_blocking_chat_stops_generation() {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let driver = ScriptedDriver::new(vec![vec![
            Step::Event(native::content("first"), false),
            Step::Signal(reached_tx),
            Step::Wait(go_rx),
            Step::Event(native::content("second"), false),
        ]]);
        let record = Arc::clone(&driver.record);
        let provider = provider(driver, 2048);
        let messages = vec![ChatMessage::user().text("hello").build()];
        {
            let call = ChatCall::new(&messages);
            let chat = provider.chat(&call);
            futures::pin_mut!(chat);
            assert!(futures::poll!(chat.as_mut()).is_pending());
            reached_rx.recv().unwrap();
        } // the drop returns while the driver is still inside its step
        assert_eq!(record.lock().unwrap().returned, 0);
        go_tx.send(()).unwrap();
        let _permit = provider.engine.slots.clone().acquire_owned().await.unwrap();
        assert_eq!(record.lock().unwrap().stopped, 1);
    }

    #[tokio::test]
    async fn undecodable_native_output_stops_the_driver() {
        let driver = ScriptedDriver::new(vec![vec![
            Step::Event("not json".to_owned(), false),
            Step::Event(native::finish("stop"), false),
        ]]);
        let record = Arc::clone(&driver.record);
        let provider = provider(driver, 2048);
        let messages = vec![ChatMessage::user().text("hello").build()];
        let stream = provider
            .chat_stream(&ChatCall::new(&messages))
            .await
            .unwrap();
        let items: Vec<_> = stream.collect().await;
        assert_eq!(items.len(), 1);
        assert!(matches!(
            items[0],
            Err(LLMError::ResponseFormatError { .. })
        ));
        assert_eq!(record.lock().unwrap().stopped, 1);
    }

    #[tokio::test]
    async fn embedding_and_completion_requests_are_not_implemented() {
        let provider = provider(ScriptedDriver::new(vec![]), 2048);
        let err = provider.embed(vec!["x".into()]).await.unwrap_err();
        assert!(matches!(&err, LLMError::NotImplemented(m) if m.contains("vllm_cpp")));
        let req = CompletionRequest::new("x");
        let err = provider.complete(&req).await.unwrap_err();
        assert!(matches!(&err, LLMError::NotImplemented(m) if m.contains("vllm_cpp")));
    }
}

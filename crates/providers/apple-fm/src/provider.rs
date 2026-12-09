//! `AppleFmProvider`: the chat provider over the Swift shim.

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatCapabilities, ChatOutput, ChatProvider, ChatStream, GenerationOptionSupport,
    StreamChunk,
};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::LLMError;

use crate::bridge::{self, Availability, Event, Handle, Shim};
use crate::config::{AppleFmConfig, ValidConfig};
use crate::events::{ChunkMapper, OutputAssembler};
use crate::request;
use crate::schema::{self, SchemaIr};

const NO_RESULT: &str = "the Apple Foundation Models shim ended without a result";
const NOT_SUPPORTED: &str = "apple_fm is a chat provider; this operation is not supported";
const SPOTLIGHT_UNSUPPORTED: &str = "spotlight: Spotlight search requires macOS 27 or later, \
     and a build of this plugin with the `spotlight` feature";

pub struct AppleFmProvider {
    cfg: AppleFmConfig,
    valid: ValidConfig,
    output_schema: Option<SchemaIr>,
    shim: Arc<dyn Shim>,
    context_window: Option<NonZeroU64>,
}

/// The JSON `afm_availability` takes.
pub(crate) fn availability_request(model: &str, adapter_path: Option<&str>) -> String {
    serde_json::json!({ "model": model, "adapter_path": adapter_path }).to_string()
}

impl AppleFmProvider {
    /// Validates the config and checks model availability (design D7).
    pub(crate) fn new(cfg: AppleFmConfig, shim: Arc<dyn Shim>) -> Result<Self, LLMError> {
        let valid = cfg.validate().map_err(LLMError::InvalidRequest)?;

        let output_schema = match cfg.json_schema.as_ref().and_then(|f| f.schema.as_ref()) {
            Some(schema) => Some(schema::convert_output(schema).map_err(LLMError::InvalidRequest)?),
            None => None,
        };

        let adapter = valid
            .adapter_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let report = Availability::parse(
            &shim.availability(&availability_request(&valid.model, adapter.as_deref())),
        );
        match report.state.as_str() {
            "ready" => {}
            "not_ready" if valid.wait_until_ready => {}
            "not_ready" => {
                return Err(LLMError::ProviderError(report.message.unwrap_or_else(
                    || "the Apple Intelligence model is still downloading or not ready".to_owned(),
                )));
            }
            _ => {
                return Err(LLMError::ProviderError(report.message.unwrap_or_else(
                    || "the Apple Intelligence model is not available".to_owned(),
                )));
            }
        }
        if valid.spotlight.is_some() && !report.spotlight {
            return Err(LLMError::InvalidRequest(SPOTLIGHT_UNSUPPORTED.to_owned()));
        }

        Ok(Self {
            context_window: report.context_size.and_then(NonZeroU64::new),
            cfg,
            valid,
            output_schema,
            shim,
        })
    }

    fn request(&self, call: &ChatCall<'_>, stream: bool) -> Result<request::ShimRequest, LLMError> {
        request::build(
            &self.cfg,
            &self.valid,
            self.output_schema.as_ref(),
            call,
            stream,
        )
    }
}

#[async_trait]
impl ChatProvider for AppleFmProvider {
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let request = self.request(call, false)?;
        // Dropping this future drops `handle`, which cancels the Swift task.
        let (_handle, mut rx) = bridge::start(&self.shim, &request.to_json());
        let mut assembler = OutputAssembler::default();
        while let Some(event) = rx.next().await {
            if let Some(result) = assembler.push(event) {
                return result;
            }
        }
        Err(LLMError::ProviderError(NO_RESULT.to_owned()))
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let request = self.request(call, true)?;
        let (handle, rx) = bridge::start(&self.shim, &request.to_json());
        let state = StreamState {
            _handle: handle,
            rx,
            mapper: ChunkMapper::default(),
            pending: VecDeque::new(),
            finished: false,
        };
        let stream = futures::stream::unfold(state, |mut st| async move {
            loop {
                if let Some(chunk) = st.pending.pop_front() {
                    return Some((Ok(chunk), st));
                }
                if st.finished {
                    return None;
                }
                match st.rx.next().await {
                    None => {
                        st.finished = true;
                        return Some((Err(LLMError::ProviderError(NO_RESULT.to_owned())), st));
                    }
                    Some(event) => {
                        let terminal = event.is_terminal();
                        match st.mapper.map(event) {
                            Ok(chunks) => {
                                st.pending.extend(chunks);
                                st.finished = terminal;
                            }
                            Err(err) => {
                                st.finished = true;
                                return Some((Err(err), st));
                            }
                        }
                    }
                }
            }
        });
        Ok(Box::pin(stream))
    }

    fn capabilities(&self) -> ChatCapabilities {
        let caps =
            ChatCapabilities::NONE
                .with_streaming(true)
                .with_options(GenerationOptionSupport {
                    max_tokens: true,
                    reasoning_effort: false,
                });
        match self.context_window {
            Some(window) => caps.with_context_window(window),
            None => caps,
        }
    }
}

/// Stream state; dropping it drops the handle, which cancels generation.
struct StreamState {
    _handle: Handle,
    rx: UnboundedReceiver<Event>,
    mapper: ChunkMapper,
    pending: VecDeque<StreamChunk>,
    finished: bool,
}

#[async_trait]
impl CompletionProvider for AppleFmProvider {
    async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented(NOT_SUPPORTED.into()))
    }
}

#[async_trait]
impl EmbeddingProvider for AppleFmProvider {
    async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented(NOT_SUPPORTED.into()))
    }
}

#[async_trait]
impl LLMProvider for AppleFmProvider {}

//! Application-owned, one-shot speech operations.

use crate::global_services::{GlobalService, OperationError, ServiceContext, ServiceRegistration};
use anyhow::{Context, ensure};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::future::BoxFuture;
use querymt::error::LLMError;
use querymt::plugin::host::{ProviderBinding, ProviderResolver};
use querymt::{
    LLMParams, LLMProvider, PluginRegistry,
    stt::SttRequest,
    tts::{TtsRequest, VoiceConfig},
};
use querymt_agent_core::model::MAX_ATTACHMENT_BYTES;
use querymt_agent_kernel::session::provider::{ProviderRequest, SessionProvider};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OnceCell, Semaphore};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const TRANSCRIBE: &str = "transcribe";
const SYNTHESIZE: &str = "synthesize";
const WAV: &str = "audio/wav";
const MAX_TEXT: usize = 16 * 1024;
const DEADLINE: Duration = Duration::from_secs(300);

/// The `speech` service is activated by application settings, never profile settings.
pub fn registration() -> ServiceRegistration {
    ServiceRegistration::new(
        "speech",
        vec![TRANSCRIBE.into(), SYNTHESIZE.into()],
        async |cx| Ok(Arc::new(Speech::start(cx).await?) as Arc<dyn GlobalService>),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    transcription: Option<Transcription>,
    synthesis: Option<Synthesis>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transcription {
    provider: String,
    model: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Synthesis {
    provider: String,
    model: String,
    voice: Option<String>,
}

impl Settings {
    fn parse(settings: toml::Table) -> anyhow::Result<Self> {
        let settings: Self = settings.try_into()?;
        ensure!(
            settings.transcription.is_some() || settings.synthesis.is_some(),
            "configure speech transcription or synthesis"
        );
        if let Some(stt) = &settings.transcription {
            ensure!(
                nonblank(&stt.provider) && nonblank(&stt.model),
                "speech transcription provider and model must not be blank"
            );
        }
        if let Some(tts) = &settings.synthesis {
            ensure!(
                nonblank(&tts.provider)
                    && nonblank(&tts.model)
                    && tts.voice.as_deref().is_none_or(nonblank),
                "speech synthesis provider, model and preset must not be blank"
            );
        }
        Ok(settings)
    }
}

fn nonblank(value: &str) -> bool {
    !value.trim().is_empty()
}

struct Bindings(Vec<ProviderBinding>);

#[async_trait]
impl ProviderResolver for Bindings {
    async fn resolve(&self, name: &str) -> Result<ProviderBinding, LLMError> {
        self.0
            .iter()
            .find(|binding| binding.logical_name == name)
            .cloned()
            .ok_or_else(|| LLMError::InvalidRequest("speech binding is unavailable".into()))
    }

    fn allows_remote_fallback(&self) -> bool {
        false
    }
}

struct Target {
    binding: String,
    model: String,
    voice: Option<String>,
    provider: OnceCell<Arc<dyn LLMProvider>>,
}

impl Target {
    fn new(binding: String, model: String, voice: Option<String>) -> Self {
        Self {
            binding,
            model,
            voice,
            provider: OnceCell::new(),
        }
    }

    async fn provider(
        &self,
        builder: &SessionProvider,
    ) -> Result<&Arc<dyn LLMProvider>, OperationError> {
        self.provider
            .get_or_try_init(|| async {
                builder
                    .build_local_provider_snapshot(ProviderRequest::new(&self.binding, &self.model))
                    .await
                    .map(|built| built.provider)
                    .map_err(|error| failed(&error.to_string()))
            })
            .await
    }
}

struct Speech {
    builder: Arc<SessionProvider>,
    transcription: Option<Arc<Target>>,
    synthesis: Option<Arc<Target>>,
    capacity: Arc<Semaphore>,
    stop: CancellationToken,
    work: Mutex<TaskTracker>,
}

impl Speech {
    async fn start(cx: ServiceContext) -> anyhow::Result<Self> {
        let settings = Settings::parse(cx.settings)?;
        let registry = cx.infra.plugin_registry;
        let mut bindings = Vec::new();
        let transcription = if let Some(stt) = settings.transcription {
            bindings.push(resolve_transcription(&registry, &stt.provider).await?);
            Some(Arc::new(Target::new(stt.provider, stt.model, None)))
        } else {
            None
        };
        let synthesis = if let Some(tts) = settings.synthesis {
            if !bindings
                .iter()
                .any(|binding| binding.logical_name == tts.provider)
            {
                bindings.push(
                    registry
                        .resolve(&tts.provider)
                        .await
                        .context("speech synthesis provider")?,
                );
            }
            Some(Arc::new(Target::new(tts.provider, tts.model, tts.voice)))
        } else {
            None
        };
        let store = cx
            .infra
            .storage
            .context("speech requires application storage infrastructure")?
            .session_store();
        let builder = SessionProvider::new(registry, store, LLMParams::default())
            .with_provider_resolver(Arc::new(Bindings(bindings)));
        Ok(Self {
            builder: Arc::new(builder),
            transcription,
            synthesis,
            capacity: Arc::new(Semaphore::new(4)),
            stop: CancellationToken::new(),
            work: Mutex::new(TaskTracker::new()),
        })
    }
}

async fn resolve_transcription(
    registry: &PluginRegistry,
    name: &str,
) -> anyhow::Result<ProviderBinding> {
    let binding = registry
        .resolve(name)
        .await
        .context("speech transcription provider")?;
    ensure!(
        binding.factory.as_http().is_none(),
        "HTTP transcription is not supported yet"
    );
    Ok(binding)
}

#[async_trait]
impl GlobalService for Speech {
    async fn call(&self, operation: &str, input: Value) -> Result<Value, OperationError> {
        let target = match operation {
            TRANSCRIBE => self
                .transcription
                .as_ref()
                .ok_or_else(|| rejected("speech transcription is not configured"))?,
            SYNTHESIZE => self
                .synthesis
                .as_ref()
                .ok_or_else(|| rejected("speech synthesis is not configured"))?,
            _ => return Err(OperationError::UnknownOperation),
        };
        let job = {
            let work = self.work.lock().unwrap();
            let permit = Arc::clone(&self.capacity)
                .try_acquire_owned()
                .map_err(|_| failed("speech is busy or shutting down"))?;
            let request = match operation {
                TRANSCRIBE => Request::Transcribe(Recording::decode(input)?),
                _ => Request::Synthesize(SynthesisInput::parse(input)?),
            };
            let target = Arc::clone(target);
            let builder = Arc::clone(&self.builder);
            let stop = self.stop.clone();
            // Some providers detach native work from the waiter. Keep capacity with the job.
            work.spawn(async move {
                let _permit = permit;
                if stop.is_cancelled() {
                    return Err(failed("speech is shutting down"));
                }
                request.run(&target, &builder, &stop).await
            })
        };
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(failed("speech is shutting down")),
            result = tokio::time::timeout(DEADLINE, job) => {
                result.map_err(|_| failed("speech request timed out"))?
                    .map_err(|_| failed("speech provider task could not complete"))?
            }
        }
    }

    fn stop(&self) -> BoxFuture<'static, anyhow::Result<()>> {
        let work = {
            let work = self.work.lock().unwrap();
            self.capacity.close();
            self.stop.cancel();
            work.close();
            work.clone()
        };
        Box::pin(async move {
            work.wait().await;
            Ok(())
        })
    }
}

fn rejected(message: &str) -> OperationError {
    OperationError::Rejected(message.into())
}
fn failed(message: &str) -> OperationError {
    OperationError::Failed(message.into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordingInput {
    data: String,
    mime_type: String,
    #[serde(default)]
    segment: u64,
}

struct Recording {
    audio: Vec<u8>,
    segment: u64,
}

impl Recording {
    fn decode(input: Value) -> Result<Self, OperationError> {
        let input: RecordingInput = serde_json::from_value(input).map_err(|_| {
            rejected("expected data, audio/wav mimeType and optional nonnegative integer segment")
        })?;
        if input.mime_type != WAV || input.data.len() > MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 {
            return Err(rejected("expected audio/wav not exceeding 10 MiB decoded"));
        }
        let audio = STANDARD
            .decode(input.data)
            .map_err(|_| rejected("data must be standard base64"))?;
        if audio.len() > MAX_ATTACHMENT_BYTES || !valid_pcm_wav(&audio) {
            return Err(rejected(
                "data must be one complete nonempty PCM WAV not exceeding 10 MiB",
            ));
        }
        Ok(Self {
            audio,
            segment: input.segment,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SynthesisInput {
    text: String,
}

impl SynthesisInput {
    fn parse(input: Value) -> Result<Self, OperationError> {
        let input: Self =
            serde_json::from_value(input).map_err(|_| rejected("expected a text field only"))?;
        if !nonblank(&input.text) || input.text.len() > MAX_TEXT {
            return Err(rejected(
                "expected nonblank text not exceeding 16 KiB UTF-8",
            ));
        }
        Ok(input)
    }
}

enum Request {
    Transcribe(Recording),
    Synthesize(SynthesisInput),
}

impl Request {
    async fn run(
        self,
        target: &Target,
        builder: &SessionProvider,
        stop: &CancellationToken,
    ) -> Result<Value, OperationError> {
        let provider = target.provider(builder).await?;
        if stop.is_cancelled() {
            return Err(failed("speech is shutting down"));
        }
        // Unary providers have no cancellation acknowledgement. Drain submitted work.
        match self {
            Self::Transcribe(recording) => {
                let request = SttRequest::new()
                    .audio(recording.audio)
                    .filename("recording.wav")
                    .mime_type(WAV)
                    .model(&target.model);
                let response = provider
                    .transcribe(&request)
                    .await
                    .map_err(|error| failed(&error.to_string()))?;
                Ok(json!({"segment": recording.segment, "text": response.text, "final": true}))
            }
            Self::Synthesize(input) => {
                let mut request = TtsRequest::new().text(input.text).model(&target.model);
                request.voice_config = target.voice.as_ref().map(VoiceConfig::preset);
                let response = provider
                    .speech(&request)
                    .await
                    .map_err(|error| failed(&error.to_string()))?;
                if response.audio.is_empty() || response.audio.len() > MAX_ATTACHMENT_BYTES {
                    return Err(failed(
                        "synthesis provider returned empty audio or exceeded 10 MiB",
                    ));
                }
                Ok(json!({"mimeType": response.mime_type, "data": STANDARD.encode(response.audio)}))
            }
        }
    }
}

fn le16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}
fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn valid_pcm_wav(bytes: &[u8]) -> bool {
    if bytes.len() < 12
        || &bytes[..4] != b"RIFF"
        || &bytes[8..12] != b"WAVE"
        || le32(&bytes[4..8]) as usize != bytes.len() - 8
    {
        return false;
    }
    let mut remaining = &bytes[12..];
    let mut align = None;
    let mut samples = false;
    while !remaining.is_empty() {
        if remaining.len() < 8 {
            return false;
        }
        let length = le32(&remaining[4..8]) as usize;
        let Some(padded) = length.checked_add(length % 2) else {
            return false;
        };
        if padded > remaining.len() - 8 {
            return false;
        }
        match &remaining[..4] {
            b"fmt " if align.is_none() && !samples => {
                align = pcm_alignment(&remaining[8..8 + length])
            }
            b"data"
                if !samples
                    && align.is_some_and(|align| length != 0 && length.is_multiple_of(align)) =>
            {
                samples = true
            }
            b"fmt " | b"data" => return false,
            _ => {}
        }
        if &remaining[..4] == b"fmt " && align.is_none() {
            return false;
        }
        remaining = &remaining[8 + padded..];
    }
    samples
}

fn pcm_alignment(fmt: &[u8]) -> Option<usize> {
    if fmt.len() < 16 || le16(fmt) != 1 {
        return None;
    }
    let channels = u32::from(le16(&fmt[2..]));
    let rate = le32(&fmt[4..]);
    let align = u32::from(le16(&fmt[12..]));
    let bits = u32::from(le16(&fmt[14..]));
    (channels > 0
        && rate > 0
        && matches!(bits, 8 | 16 | 24 | 32)
        && channels * (bits / 8) == align
        && rate.checked_mul(align) == Some(le32(&fmt[8..])))
    .then_some(align as usize)
}

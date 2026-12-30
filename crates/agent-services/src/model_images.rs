//! Request-only projections for model inputs. These are unrelated to UI previews.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::Arc;

use base64::Engine as _;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use parking_lot::Mutex;
use querymt::chat::{
    ChatInputPart, ChatMessage, ChatMessageItem, ChatMessagePart, ChatOutput, ChatOutputItem,
    ChatOutputProvenance, ImageLimits, MediaKind, MediaPart, MediaSource, ToolResult,
    ToolResultPart,
};
use querymt_agent_core::hash::RapidHash;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const MAX_SOURCE_BYTES: usize = 20 * 1024 * 1024;
const SINGLE_SLOT_PIXELS: u64 = 20_000_000;
const MAX_SOURCE_PIXELS: u64 = 100_000_000;
const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;
// Bound the per-image base64 representation, not the combined request.
const CLAUDE_BASE64_BYTES: usize = 10_000_000;
const BEDROCK_BASE64_BYTES: usize = 5_000_000;

fn fits_encoded(raw_bytes: usize, base64_limit: usize) -> bool {
    raw_bytes.div_ceil(3) <= base64_limit / 4
}

fn is_bedrock_endpoint(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str().is_some_and(|host| {
            let Some(region) = host
                .strip_prefix("bedrock-runtime.")
                .and_then(|host| host.strip_suffix(".amazonaws.com"))
            else {
                return false;
            };
            !region.is_empty()
                && region
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}
/// Publish the resolved policy, not a declaration supplied by the plugin.
/// Hosted providers also prepare inputs for callers that did not negotiate it.
pub fn for_resolved_dispatch(
    inner: Arc<dyn querymt::LLMProvider>,
    implementation: &str,
    model: &str,
    endpoint: Option<&str>,
    hosted: bool,
) -> Arc<dyn querymt::LLMProvider> {
    let limits = resolved_limits(
        implementation,
        model,
        endpoint,
        inner.output_provenance().as_ref(),
    );
    if limits.is_none() && inner.capabilities().image_limits.is_none() {
        return inner;
    }
    Arc::new(PeerImages {
        inner,
        limits,
        hosted,
    })
}

struct PeerImages {
    inner: Arc<dyn querymt::LLMProvider>,
    limits: Option<ImageLimits>,
    hosted: bool,
}

impl PeerImages {
    async fn prepare(
        &self,
        call: &querymt::chat::ChatCall<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<Vec<ChatMessage>>, querymt::error::LLMError> {
        if !self.hosted || self.limits.is_none() || !call.messages.iter().any(has_image) {
            return Ok(None);
        }
        prepare_recoverable(call.messages.to_vec(), self.limits, cancel, None)
            .await
            .map(|(messages, _, _)| Some(messages))
    }
}

#[async_trait::async_trait]
impl querymt::chat::ChatProvider for PeerImages {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        let mut capabilities = self.inner.capabilities();
        capabilities.image_limits = self.limits;
        capabilities
    }
    fn output_provenance(&self) -> Option<ChatOutputProvenance> {
        self.inner.output_provenance()
    }
    async fn chat(
        &self,
        call: &querymt::chat::ChatCall<'_>,
    ) -> Result<ChatOutput, querymt::error::LLMError> {
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let prepared = self.prepare(call, &cancel).await?;
        self.inner
            .chat(
                &querymt::chat::ChatCall::new(prepared.as_deref().unwrap_or(call.messages))
                    .maybe_tools(call.tools)
                    .options(call.options),
            )
            .await
    }
    async fn chat_stream(
        &self,
        call: &querymt::chat::ChatCall<'_>,
    ) -> Result<querymt::chat::ChatStream, querymt::error::LLMError> {
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let prepared = self.prepare(call, &cancel).await?;
        self.inner
            .chat_stream(
                &querymt::chat::ChatCall::new(prepared.as_deref().unwrap_or(call.messages))
                    .maybe_tools(call.tools)
                    .options(call.options),
            )
            .await
    }
}

#[async_trait::async_trait]
impl querymt::completion::CompletionProvider for PeerImages {
    async fn complete(
        &self,
        request: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, querymt::error::LLMError> {
        self.inner.complete(request).await
    }
}

#[async_trait::async_trait]
impl querymt::embedding::EmbeddingProvider for PeerImages {
    async fn embed(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>, querymt::error::LLMError> {
        self.inner.embed(input).await
    }
}

#[async_trait::async_trait]
impl querymt::LLMProvider for PeerImages {
    fn tools(&self) -> Option<&[querymt::chat::Tool]> {
        self.inner.tools()
    }
    fn key_resolver(&self) -> Option<&Arc<dyn querymt::auth::ApiKeyResolver>> {
        self.inner.key_resolver()
    }
    fn tool_server_name(&self, name: &str) -> Option<&str> {
        self.inner.tool_server_name(name)
    }
    async fn call_tool(
        &self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<Vec<ToolResultPart>, querymt::error::LLMError> {
        self.inner.call_tool(name, args).await
    }
    async fn transcribe(
        &self,
        request: &querymt::stt::SttRequest,
    ) -> Result<querymt::stt::SttResponse, querymt::error::LLMError> {
        self.inner.transcribe(request).await
    }
    async fn speech(
        &self,
        request: &querymt::tts::TtsRequest,
    ) -> Result<querymt::tts::TtsResponse, querymt::error::LLMError> {
        self.inner.speech(request).await
    }
}

const CACHE_BYTES: usize = 32 * 1024 * 1024;
const CACHE_ENTRIES: usize = 256;
static CPU: Semaphore = Semaphore::const_new(2);
static CACHE: Mutex<Cache> = Mutex::new(Cache {
    bytes: 0,
    entries: VecDeque::new(),
});

#[derive(Clone, Copy, PartialEq, Eq)]
struct Recipe {
    edge: u32,
    patches: u32,
    base64_limit: usize,
}

fn recipe(provider: &str, model: &str) -> Option<Recipe> {
    if provider != "anthropic" {
        return None;
    }
    let model = model.strip_prefix("anthropic/").unwrap_or(model);
    let mut name = model.strip_prefix("claude-")?.split(['-', '.']);
    let first = name.next()?;
    let version = if matches!(first, "opus" | "sonnet" | "haiku") {
        let major = name.next().and_then(|part| part.parse::<u32>().ok());
        let minor = name
            .next()
            .and_then(|part| (part.len() < 3).then(|| part.parse::<u32>().ok()).flatten());
        major.map(|major| (major, minor.unwrap_or_default()))
    } else {
        first
            .parse::<u32>()
            .ok()
            .filter(|major| *major <= 4)
            .map(|major| (major, 0))
    };
    Some(match version {
        Some((4, 7..) | (5.., _)) => Recipe {
            edge: 2576,
            patches: 4784,
            base64_limit: CLAUDE_BASE64_BYTES,
        },
        Some(_) => Recipe {
            edge: 1568,
            patches: 1568,
            base64_limit: CLAUDE_BASE64_BYTES,
        },
        None => Recipe {
            edge: 3000,
            patches: u32::MAX,
            base64_limit: CLAUDE_BASE64_BYTES,
        },
    })
}

fn resolved_limits(
    implementation: &str,
    model: &str,
    endpoint: Option<&str>,
    provenance: Option<&ChatOutputProvenance>,
) -> Option<ImageLimits> {
    let recipe = recipe(implementation, model)?;
    let endpoint = provenance
        .filter(|origin| origin.provider == implementation && !origin.endpoint.is_empty())
        .map(|origin| origin.endpoint.as_str())
        .or(endpoint);
    let base64_bytes = if endpoint.is_some_and(is_bedrock_endpoint) {
        BEDROCK_BASE64_BYTES
    } else {
        recipe.base64_limit
    };
    Some(ImageLimits {
        long_edge: recipe.edge,
        patches_28px: (recipe.patches != u32::MAX).then_some(recipe.patches),
        base64_bytes: base64_bytes as u32,
    })
}

/// The image-free alternatives are derived from original parts, never by matching label text.
#[derive(Default)]
pub struct ImageRecoveryPlan {
    alternatives: HashMap<usize, ChatMessage>,
    images: ImageSet,
}

type ImageKey = (Option<RapidHash>, RapidHash, usize);

fn image_key(media: &MediaPart, container: Option<&str>) -> ImageKey {
    let source = match media.source() {
        MediaSource::Inline { data } => data.as_slice(),
        MediaSource::DataUrl { url } | MediaSource::Url { url } => url.as_bytes(),
        MediaSource::ProviderFile { file_id, .. } => file_id.as_bytes(),
    };
    (
        container.map(|id| RapidHash::new(id.as_bytes())),
        RapidHash::new(source),
        source.len(),
    )
}

/// Counts of rejected image occurrences, scoped to one turn.
#[derive(Clone, Default)]
pub struct ImageSet(Arc<HashMap<ImageKey, usize>>);

impl ImageRecoveryPlan {
    /// Replace only messages with images, preserving the cache hints set after preparation.
    pub fn recover(mut self, messages: &[ChatMessage]) -> Option<(Vec<ChatMessage>, ImageSet)> {
        if self.alternatives.is_empty() {
            return None;
        }
        let messages = messages
            .iter()
            .enumerate()
            .map(|(index, source)| {
                let mut message = self
                    .alternatives
                    .remove(&index)
                    .unwrap_or_else(|| source.clone());
                message.cache.clone_from(&source.cache);
                message
            })
            .collect();
        Some((messages, self.images))
    }
}

/// Prepare final request parts and optionally track images for a one-time refusal recovery.
/// `None` disables the plan; a supplied empty set tracks the initial request.
pub async fn prepare_recoverable(
    messages: Vec<ChatMessage>,
    limits: Option<ImageLimits>,
    cancel: &CancellationToken,
    rejected: Option<(ImageSet, bool)>,
) -> Result<(Vec<ChatMessage>, bool, ImageRecoveryPlan), querymt::error::LLMError> {
    use querymt::error::LLMError;
    let recipe = limits
        .and_then(ImageLimits::validated)
        .map(|limits| Recipe {
            edge: limits.long_edge,
            patches: limits.patches_28px.unwrap_or(u32::MAX),
            base64_limit: limits.base64_bytes as usize,
        });
    if (recipe.is_none() && rejected.is_none()) || !messages.iter().any(has_image) {
        return Ok((messages, false, ImageRecoveryPlan::default()));
    }
    let mut slots = 1;
    if recipe.is_some() {
        for message in &messages {
            visit_images(message, |media, _| {
                if needs_both_slots(media) {
                    slots = 2;
                }
            });
        }
    }
    let permit = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(LLMError::Cancelled),
        permit = CPU.acquire_many(slots) => permit.expect("image preparation semaphore is never closed"),
    };
    let max_pixels = if slots == 2 {
        MAX_SOURCE_PIXELS
    } else {
        SINGLE_SLOT_PIXELS
    };
    let worker_cancel = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut messages = messages;
        let omitted = std::cell::Cell::new(false);
        let (rejected, track) = rejected.unwrap_or_default();
        let seen = std::cell::RefCell::new(HashMap::new());
        let included = std::cell::RefCell::new(HashMap::new());
        let mut alternatives = HashMap::new();
        for (index, message) in messages.iter_mut().enumerate() {
            if worker_cancel.is_cancelled() {
                return Err(LLMError::Cancelled);
            }
            let decisions = std::cell::RefCell::new(Vec::new());
            let prepared = project_message(message, |media, container| {
                if worker_cancel.is_cancelled() {
                    return None;
                }
                let key = (track || !rejected.0.is_empty()).then(|| image_key(media, container));
                let suppress = key.is_some_and(|key| {
                    let mut seen = seen.borrow_mut();
                    let count = seen.entry(key).or_insert(0);
                    *count += 1;
                    rejected
                        .0
                        .get(&key)
                        .is_some_and(|rejected| *count <= *rejected)
                });
                let edit = if suppress {
                    Some(omit(REFUSED))
                } else {
                    recipe.and_then(|recipe| prepare_image(media, recipe, max_pixels))
                };
                let omission = edit.as_ref().filter(|edit| edit.replacement.is_none());
                omitted.set(omitted.get() || omission.is_some());
                if track {
                    decisions
                        .borrow_mut()
                        .push(omission.map(|edit| edit.label.clone()));
                    if omission.is_none()
                        && let Some(key) = key
                    {
                        *included.borrow_mut().entry(key).or_insert(0) += 1;
                    }
                }
                edit
            });
            if worker_cancel.is_cancelled() {
                return Err(LLMError::Cancelled);
            }
            let decisions = decisions.into_inner();
            if decisions.iter().any(Option::is_none) {
                let decisions = std::cell::RefCell::new(decisions.into_iter());
                let alternate = project_message(message, |_, _| {
                    let mut edit = omit(REFUSED);
                    if let Some(Some(label)) = decisions.borrow_mut().next() {
                        edit.label = label;
                    }
                    Some(edit)
                })
                .expect("at least one image was sent");
                alternatives.insert(index, alternate);
            }
            if let Some(prepared) = prepared {
                *message = prepared;
            }
        }
        Ok((
            messages,
            omitted.get(),
            ImageRecoveryPlan {
                alternatives,
                images: ImageSet(Arc::new(included.into_inner())),
            },
        ))
    });
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(LLMError::Cancelled),
        result = worker => result.expect("model image preparation worker panicked"),
    }
}

fn is_image(media: &MediaPart) -> bool {
    media.kind == MediaKind::Image
}

fn has_image(message: &ChatMessage) -> bool {
    message.output().is_some_and(|output| {
        output.items.iter().any(|item| {
            matches!(item, ChatOutputItem::Message(item) if item.parts.iter().any(|part| {
                matches!(part, ChatMessagePart::Media(media) if is_image(media))
            }))
        })
    }) || message.input().is_some_and(|parts| {
        parts.iter().any(|part| match part {
            ChatInputPart::Attachment(media) => is_image(media),
            ChatInputPart::ToolResult(result) => result
                .parts
                .iter()
                .any(|part| part.as_attachment().is_some_and(is_image)),
            _ => false,
        })
    })
}

struct Edit {
    replacement: Option<Box<MediaPart>>,
    label: String,
}

fn visit_images(message: &ChatMessage, mut visit: impl FnMut(&MediaPart, Option<&str>)) {
    if let Some(output) = message.output() {
        for item in &output.items {
            if let ChatOutputItem::Message(item) = item {
                for part in &item.parts {
                    if let ChatMessagePart::Media(media) = part
                        && is_image(media)
                    {
                        visit(media, item.id.as_deref());
                    }
                }
            }
        }
    } else if let Some(parts) = message.input() {
        for part in parts {
            match part {
                ChatInputPart::Attachment(media) if is_image(media) => visit(media, None),
                ChatInputPart::ToolResult(result) => {
                    for media in result
                        .parts
                        .iter()
                        .filter_map(ToolResultPart::as_attachment)
                        .filter(|media| is_image(media))
                    {
                        visit(media, Some(&result.call_id));
                    }
                }
                _ => {}
            }
        }
    }
}

fn project_message(
    message: &ChatMessage,
    project: impl Fn(&MediaPart, Option<&str>) -> Option<Edit>,
) -> Option<ChatMessage> {
    let mut edits = VecDeque::new();
    visit_images(message, |media, id| edits.push_back(project(media, id)));
    if edits.iter().all(Option::is_none) {
        return None;
    }
    let edits = std::cell::RefCell::new(edits);
    let project = |_: &MediaPart, _: Option<&str>| edits.borrow_mut().pop_front().flatten();
    if let Some(output) = message.output() {
        let mut copy = ChatMessage::from_assistant_output(project_output(output, project)?);
        copy.cache.clone_from(&message.cache);
        return Some(copy);
    }
    let parts = message.input()?;
    let mut changed = false;
    let mut projected = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            ChatInputPart::Attachment(media) if is_image(media) => match project(media, None) {
                Some(edit) => {
                    changed = true;
                    projected.extend(edit.replacement.map(ChatInputPart::Attachment));
                    projected.push(ChatInputPart::text(edit.label));
                }
                None => projected.push(part.clone()),
            },
            ChatInputPart::ToolResult(result) => {
                let mut copied = ToolResult {
                    call_id: result.call_id.clone(),
                    name: result.name.clone(),
                    is_error: result.is_error,
                    parts: Vec::with_capacity(result.parts.len()),
                    extensions: result.extensions.clone(),
                };
                for item in &result.parts {
                    if let Some(edit) = item
                        .as_attachment()
                        .filter(|p| is_image(p))
                        .and_then(|media| project(media, Some(&result.call_id)))
                    {
                        changed = true;
                        copied
                            .parts
                            .extend(edit.replacement.map(ToolResultPart::Attachment));
                        copied.parts.push(ToolResultPart::text(edit.label));
                    } else {
                        copied.parts.push(item.clone());
                    }
                }
                projected.push(ChatInputPart::ToolResult(copied));
            }
            _ => projected.push(part.clone()),
        }
    }
    changed.then(|| {
        let mut copy = querymt::chat::ChatMessageBuilder::new(message.role).build();
        copy.replace_input(projected);
        copy.cache.clone_from(&message.cache);
        copy
    })
}

fn project_output(
    output: &ChatOutput,
    project: impl Fn(&MediaPart, Option<&str>) -> Option<Edit>,
) -> Option<ChatOutput> {
    let mut changed = false;
    let items = output
        .items
        .iter()
        .map(|item| {
            let ChatOutputItem::Message(item_message) = item else {
                return item.clone();
            };
            let mut parts = Vec::with_capacity(item_message.parts.len());
            for part in &item_message.parts {
                if let ChatMessagePart::Media(media) = part
                    && is_image(media)
                    && let Some(edit) = project(media, item_message.id.as_deref())
                {
                    changed = true;
                    parts.extend(edit.replacement.map(ChatMessagePart::Media));
                    parts.push(ChatMessagePart::Text {
                        text: edit.label,
                        annotations: Vec::new(),
                        extensions: Default::default(),
                    });
                } else {
                    parts.push(part.clone());
                }
            }
            ChatOutputItem::Message(ChatMessageItem {
                id: item_message.id.clone(),
                role: item_message.role,
                phase: item_message.phase.clone(),
                status: item_message.status,
                parts,
                extensions: item_message.extensions.clone(),
            })
        })
        .collect();
    changed.then(|| ChatOutput {
        response_id: output.response_id.clone(),
        items,
        status: output.status,
        usage: output.usage.clone(),
        finish_reason: output.finish_reason,
        provenance: output.provenance.clone(),
        extensions: output.extensions.clone(),
    })
}

#[derive(Clone)]
struct CopyImage {
    bytes: Arc<[u8]>,
    format: ImageFormat,
    label: Arc<str>,
}

struct Cache {
    bytes: usize,
    entries: VecDeque<CacheEntry>,
}

struct CacheEntry {
    recipe: Recipe,
    format: ImageFormat,
    original: Box<[u8]>,
    copy: CopyImage,
}

impl Cache {
    fn get(&mut self, data: &[u8], format: ImageFormat, recipe: Recipe) -> Option<CopyImage> {
        let index = self.entries.iter().position(|entry| {
            entry.recipe == recipe && entry.format == format && *entry.original == *data
        })?;
        let entry = self.entries.remove(index)?;
        let copy = entry.copy.clone();
        self.entries.push_back(entry);
        Some(copy)
    }

    fn insert(&mut self, data: &[u8], format: ImageFormat, recipe: Recipe, copy: CopyImage) {
        let size = data.len() + copy.bytes.len() + copy.label.len();
        if size > CACHE_BYTES || self.get(data, format, recipe).is_some() {
            return;
        }
        while self.bytes + size > CACHE_BYTES || self.entries.len() >= CACHE_ENTRIES {
            let Some(entry) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= entry.original.len() + entry.copy.bytes.len() + entry.copy.label.len();
        }
        self.entries.push_back(CacheEntry {
            recipe,
            format,
            original: data.into(),
            copy,
        });
        self.bytes += size;
    }
}

fn needs_both_slots(media: &MediaPart) -> bool {
    match media.source() {
        MediaSource::Inline { data } if data.len() <= MAX_SOURCE_BYTES => {
            imagesize::blob_size(data).map_or(true, |size| {
                size.width
                    .checked_mul(size.height)
                    .is_none_or(|pixels| pixels as u64 > SINGLE_SLOT_PIXELS)
            })
        }
        // Do not decode a whole data URL while waiting for admission.
        MediaSource::DataUrl { .. } => true,
        _ => false,
    }
}

fn prepare_image(media: &MediaPart, recipe: Recipe, max_pixels: u64) -> Option<Edit> {
    let format = ImageFormat::from_mime_type(media.media_type()?.as_ref())?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return None;
    }
    let bytes = match media.source() {
        MediaSource::Inline { data } if data.len() <= MAX_SOURCE_BYTES => {
            Cow::Borrowed(data.as_slice())
        }
        MediaSource::DataUrl { url } if url.len() <= MAX_SOURCE_BYTES.div_ceil(3) * 4 + 128 => {
            let Some((header, data)) = url.split_once(',') else {
                return Some(omit("invalid image data URL"));
            };
            if !header.starts_with("data:") || !header.ends_with(";base64") {
                return Some(omit("invalid image data URL"));
            }
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
                return Some(omit("invalid image data URL"));
            };
            Cow::Owned(bytes)
        }
        MediaSource::Inline { .. } | MediaSource::DataUrl { .. } => {
            return Some(omit("encoded image exceeds the local preparation limit"));
        }
        _ => return None,
    };
    let cached = CACHE.lock().get(&bytes, format, recipe);
    let copy = match cached {
        Some(copy) => copy,
        None => match convert(&bytes, format, recipe, max_pixels) {
            Ok(None) => return None,
            Ok(Some(copy)) => {
                CACHE.lock().insert(&bytes, format, recipe, copy.clone());
                copy
            }
            Err(reason) => return Some(omit(reason)),
        },
    };
    let mime = copy.format.to_mime_type().parse().ok()?;
    let mut replacement = MediaPart::new(
        MediaKind::Image,
        Some(mime),
        MediaSource::Inline {
            data: copy.bytes.to_vec(),
        },
    )
    .ok()?;
    replacement.filename.clone_from(&media.filename);
    replacement.detail.clone_from(&media.detail);
    replacement.extensions.clone_from(&media.extensions);
    Some(Edit {
        replacement: Some(Box::new(replacement)),
        label: copy.label.to_string(),
    })
}

/// A permanent request-validation failure that explicitly identifies an image limit.
pub fn is_image_refusal(error: &querymt::error::LLMError) -> bool {
    use querymt::error::{LLMError, ProviderErrorKind};
    let message = match error {
        LLMError::ProviderResponseError(failure)
            if failure.kind() == ProviderErrorKind::InvalidRequest =>
        {
            failure.message()
        }
        LLMError::HttpStatus {
            status_code: 400,
            message,
            ..
        }
        | LLMError::InvalidRequest(message) => message,
        _ => return false,
    };
    let message = message.to_ascii_lowercase();
    (message.contains("more than 20 images")
        && message.contains("3000")
        && message.contains("dimension"))
        || (message.contains("image dimensions") && message.contains("maximum allowed"))
        || message.contains(
            "image dimensions exceed max allowed size for many-image requests: 3000 pixels",
        )
        || message.contains("too many images in the request")
        || message.contains("image exceeds the maximum allowed size")
}

const REFUSED: &str = "the model refused the image request";

fn omit(reason: &str) -> Edit {
    Edit {
        replacement: None,
        label: format!(
            "[Image omitted from this model request: {reason}. The original remains in history.]"
        ),
    }
}

fn convert(
    bytes: &[u8],
    format: ImageFormat,
    recipe: Recipe,
    max_pixels: u64,
) -> Result<Option<CopyImage>, &'static str> {
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err("encoded image exceeds the local preparation limit");
    }
    let fail = |_| "image could not be decoded within the local preparation limits";
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(65_535);
    limits.max_image_height = Some(65_535);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(fail)?;
    let (width, height) = decoder.dimensions();
    let encoded_dimensions = (width, height);
    if width == 0
        || height == 0
        || u64::from(width) * u64::from(height) > max_pixels
        || decoder.total_bytes() > MAX_DECODE_BYTES
    {
        return Err("decoded image exceeds the local preparation limit");
    }
    let orientation = decoder.orientation().map_err(fail)?;
    if fits(width, height, recipe)
        && fits_encoded(bytes.len(), recipe.base64_limit)
        && orientation == Orientation::NoTransforms
    {
        return Ok(None);
    }
    let first_frame = match format {
        ImageFormat::Gif => true,
        ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
            .map(|d| d.has_animation())
            .unwrap_or(false),
        ImageFormat::Png => image::codecs::png::PngDecoder::new(Cursor::new(bytes))
            .and_then(|d| d.is_apng())
            .unwrap_or(false),
        _ => false,
    };
    let mut original = DynamicImage::from_decoder(decoder).map_err(fail)?;
    original.apply_orientation(orientation);
    let (width, height) = (original.width(), original.height());
    let mut edge = best_edge(width, height, recipe);
    let output = match format {
        ImageFormat::Jpeg => ImageFormat::Jpeg,
        ImageFormat::Png => ImageFormat::WebP,
        _ => ImageFormat::Png,
    };
    loop {
        let fitted = if width.max(height) <= edge {
            Cow::Borrowed(&original)
        } else {
            Cow::Owned(original.resize(edge, edge, image::imageops::FilterType::Lanczos3))
        };
        let mut encoded = Cursor::new(Vec::new());
        if output == ImageFormat::WebP {
            let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut encoded);
            let (width, height) = (fitted.width(), fitted.height());
            let result = if let Some(rgb) = fitted.as_rgb8() {
                encoder.encode(rgb, width, height, image::ExtendedColorType::Rgb8)
            } else if let Some(rgba) = fitted.as_rgba8() {
                encoder.encode(rgba, width, height, image::ExtendedColorType::Rgba8)
            } else {
                let pixels = fitted.to_rgba8();
                encoder.encode(&pixels, width, height, image::ExtendedColorType::Rgba8)
            };
            result.map_err(|_| "model copy could not be encoded")?;
        } else {
            fitted
                .write_to(&mut encoded, output)
                .map_err(|_| "model copy could not be encoded")?;
        }
        let encoded = encoded.into_inner();
        if fits_encoded(encoded.len(), recipe.base64_limit) {
            let frame = if first_frame {
                "; first frame only"
            } else {
                ""
            };
            let orientation_note = if orientation == Orientation::NoTransforms {
                String::new()
            } else {
                format!(
                    " Encoded original: {} x {}, EXIF orientation {}. Undo that orientation to use coordinates on the encoded raster.",
                    encoded_dimensions.0,
                    encoded_dimensions.1,
                    orientation.to_exif()
                )
            };
            let label = format!(
                "[Image shown at {} x {} from an original of {width} x {height} (display orientation{frame}). For displayed original coordinates, scale x and y by original width/shown width and original height/shown height respectively.{orientation_note}]",
                fitted.width(),
                fitted.height()
            );
            return Ok(Some(CopyImage {
                bytes: encoded.into(),
                format: output,
                label: label.into(),
            }));
        }
        if edge <= 128 {
            return Err("model copy exceeds the local encoded-size limit");
        }
        edge = edge * 3 / 4;
    }
}

fn fits(width: u32, height: u32, recipe: Recipe) -> bool {
    width.max(height) <= recipe.edge && width.div_ceil(28) * height.div_ceil(28) <= recipe.patches
}

fn best_edge(width: u32, height: u32, recipe: Recipe) -> u32 {
    let long = width.max(height);
    let short = width.min(height);
    let (mut low, mut high) = (1, long.min(recipe.edge));
    while low < high {
        let edge = (low + high).div_ceil(2);
        // Round outward so the resizer's rounded short edge cannot overflow.
        let other = u64::from(short * edge).div_ceil(u64::from(long)) as u32;
        if fits(edge, other, recipe) {
            low = edge;
        } else {
            high = edge - 1;
        }
    }
    low
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{image_dimensions, synthetic_png};

    async fn prepare(
        messages: Vec<ChatMessage>,
        provider: &str,
        model: &str,
        provenance: Option<&ChatOutputProvenance>,
    ) -> Vec<ChatMessage> {
        prepare_recoverable(
            messages,
            resolved_limits(provider, model, None, provenance),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap()
        .0
    }

    fn message(data: Vec<u8>) -> ChatMessage {
        let media = MediaPart::new(
            MediaKind::Image,
            Some("image/png".parse().unwrap()),
            MediaSource::Inline { data },
        )
        .unwrap();
        let mut message = ChatMessage::user().text("Describe the fixture").build();
        message.push_input_part(ChatInputPart::attachment(media));
        message
    }

    #[tokio::test]
    async fn derivative_and_scale_survive_model_switch_and_history_growth() {
        let directory = std::env::var_os("QMT_TEST_DENSE_IMAGE_DIR").map(std::path::PathBuf::from);
        let original = directory.as_ref().map_or_else(
            || synthetic_png(3886, 900),
            |dir| std::fs::read(dir.join("dense-original.png")).unwrap(),
        );
        let source = message(original);
        let high = |messages| prepare(messages, "anthropic", "claude-opus-5-6", None);
        let first = high(vec![source.clone()]).await.pop().unwrap();
        let parts = first.input().unwrap();
        let shown = parts[1].as_attachment().unwrap();
        assert_eq!(shown.media_type().unwrap().as_ref(), "image/webp");
        let MediaSource::Inline { data } = shown.source() else {
            panic!("expected inline WebP")
        };
        assert_eq!(image_dimensions(data), (2576, 597));
        assert!(
            parts[2]
                .as_text()
                .unwrap()
                .contains("2576 x 597 from an original of 3886 x 900")
        );
        if let Some(directory) = directory {
            std::fs::write(directory.join("dense-prepared.webp"), data).unwrap();
        }
        let other = prepare(vec![source.clone()], "openai", "claude-opus-5-6", None).await;
        assert!(
            other[0] == source,
            "another provider must see unchanged input"
        );
        let old = prepare(vec![source.clone()], "anthropic", "claude-sonnet-4-6", None).await;
        let old = old[0].input().unwrap()[1].as_attachment().unwrap();
        let MediaSource::Inline { data } = old.source() else {
            panic!("expected inline PNG")
        };
        assert_eq!(image_dimensions(data).0, 1568);
        let small = message(synthetic_png(48, 32));
        for count in [1, 12, 20, 21, 23, 91] {
            let mut messages = vec![source.clone()];
            messages.extend(std::iter::repeat_n(small.clone(), count - 1));
            let prepared = high(messages).await;
            assert!(
                prepared[0] == first,
                "prepared image and label drifted at {count}"
            );
            assert!(prepared[1..].iter().all(|message| message == &small));
        }
        let text = ChatMessage::user()
            .text("Leave me exactly as supplied.")
            .build();
        assert!(high(vec![text.clone()]).await[0] == text);
    }

    #[test]
    fn proof_codec_shapes_orientation_and_animation() {
        let policy = recipe("anthropic", "claude-opus-5-6").unwrap();
        let tall = convert(
            &synthetic_png(900, 3886),
            ImageFormat::Png,
            policy,
            MAX_SOURCE_PIXELS,
        )
        .unwrap()
        .unwrap();
        assert_eq!(image_dimensions(&tall.bytes), (597, 2576));
        let rgba = image::RgbaImage::from_fn(3886, 90, |x, _| {
            image::Rgba([90, 150, 210, if x < 1900 { 0 } else { 255 }])
        });
        let mut png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(rgba)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let transparent = convert(png.get_ref(), ImageFormat::Png, policy, MAX_SOURCE_PIXELS)
            .unwrap()
            .unwrap();
        let pixels = image::load_from_memory(&transparent.bytes)
            .unwrap()
            .to_rgba8();
        assert_eq!(transparent.format, ImageFormat::WebP);
        let resized_reference = image::load_from_memory(png.get_ref())
            .unwrap()
            .resize(2576, 2576, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        assert!(
            pixels == resized_reference,
            "lossless WebP preserves the resized RGBA raster"
        );
        assert_eq!((pixels.width(), pixels.height()), (2576, 60));
        assert_eq!(pixels.get_pixel(14, 30).0[3], 0);
        assert_eq!(pixels.get_pixel(2500, 30).0[3], 255);

        let mut jpeg = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(3886, 90, |x, _| {
            image::Rgb([if x < 1900 { 0 } else { 255 }; 3])
        }))
        .write_to(&mut jpeg, ImageFormat::Jpeg)
        .unwrap();
        let jpeg = jpeg.into_inner();
        let exif = b"\xff\xe1\x00\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let rotated = [&jpeg[..2], exif, &jpeg[2..]].concat();
        let prepared = convert(&rotated, ImageFormat::Jpeg, policy, MAX_SOURCE_PIXELS)
            .unwrap()
            .unwrap();
        let pixels = image::load_from_memory(&prepared.bytes).unwrap().to_rgb8();
        assert_eq!((pixels.width(), pixels.height()), (60, 2576));
        assert!(pixels.get_pixel(29, 100).0[0] < 16);
        assert!(pixels.get_pixel(29, 2500).0[0] > 239);
        assert!(
            prepared
                .label
                .contains("60 x 2576 from an original of 90 x 3886")
        );

        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            for color in [[200, 1, 0, 255], [0, 2, 200, 255]] {
                encoder
                    .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                        3886,
                        90,
                        image::Rgba(color),
                    )))
                    .unwrap();
            }
        }
        let first = convert(&gif, ImageFormat::Gif, policy, MAX_SOURCE_PIXELS)
            .unwrap()
            .unwrap();
        assert!(first.label.contains("first frame only"));
        let pixels = image::load_from_memory(&first.bytes).unwrap().to_rgba8();
        assert_eq!((pixels.width(), pixels.height()), (2576, 60));
        assert_eq!(pixels.get_pixel(100, 30).0, [200, 1, 0, 255]);
    }

    #[tokio::test]
    async fn replayed_assistant_media_keeps_structured_output() {
        use querymt::chat::{
            ChatMessageItem, ChatMessagePart, ChatOpaquePart, ChatOutput, ChatOutputItem, ChatRole,
        };
        let source = message(synthetic_png(3886, 900));
        let opaque = ChatMessagePart::Opaque(ChatOpaquePart {
            original_type: "opaque-fixture".into(),
            payload: serde_json::json!({"fixture": true}),
        });
        let media = source.input().unwrap()[1].as_attachment().unwrap().clone();
        let mut output = ChatOutput::default();
        output.items.push(ChatOutputItem::Message(ChatMessageItem {
            id: Some("fixture-id".into()),
            role: ChatRole::Assistant,
            phase: None,
            status: None,
            parts: vec![opaque.clone(), ChatMessagePart::Media(Box::new(media))],
            extensions: Default::default(),
        }));
        let request = prepare(
            vec![ChatMessage::from_assistant_output(output)],
            "anthropic",
            "claude-opus-5-6",
            None,
        )
        .await;
        let Some(ChatOutputItem::Message(item)) =
            request[0].output().and_then(|output| output.items.first())
        else {
            panic!("structured assistant output must be retained");
        };
        assert_eq!(item.id.as_deref(), Some("fixture-id"));
        assert!(item.parts[0] == opaque);
        let ChatMessagePart::Media(media) = &item.parts[1] else {
            panic!("image expected");
        };
        let MediaSource::Inline { data } = media.source() else {
            panic!("inline image expected");
        };
        assert_eq!(image_dimensions(data), (2576, 597));
        assert!(
            matches!(&item.parts[2], ChatMessagePart::Text { text, .. } if text.contains("2576 x 597"))
        );
    }

    #[tokio::test]
    async fn proof_recomputed_bytes_and_label_after_cache_eviction() {
        let source = message(synthetic_png(3886, 900));
        let prepare_one = || prepare(vec![source.clone()], "anthropic", "claude-opus-5-6", None);
        let first = prepare_one().await;
        let warm = prepare_one().await;
        assert!(first == warm, "warm bytes/label drift");
        CACHE.lock().entries.clear();
        CACHE.lock().bytes = 0;
        let cold = prepare_one().await;
        assert!(first == cold, "cold bytes/label drift");
    }

    #[tokio::test]
    async fn fitting_image_uses_the_resolved_endpoints_base64_limit() {
        let noise = |width, height| {
            let mut rng = 43_u32;
            let pixels = image::RgbImage::from_fn(width, height, |_, _| {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                let [r, g, b, _] = rng.to_le_bytes();
                image::Rgb([r, g, b])
            });
            let mut bytes = Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(pixels)
                .write_to(&mut bytes, ImageFormat::Png)
                .unwrap();
            bytes.into_inner()
        };
        let padded = |bytes: usize| bytes.div_ceil(3) * 4;
        let model = "claude-opus-5-6";
        let inline_size = |messages: &[ChatMessage]| {
            let parts = messages[0].input().unwrap();
            let MediaSource::Inline { data } = parts[1].as_attachment().unwrap().source() else {
                panic!("expected inline PNG");
            };
            padded(data.len())
        };
        let between = noise(1600, 1000);
        assert!((5_000_001..=10_000_000).contains(&padded(between.len())));
        let original = message(between);
        let direct = prepare(vec![original.clone()], "anthropic", model, None).await;
        assert!(
            direct[0] == original,
            "fitting source under the API cap must remain unchanged"
        );
        let bedrock = ChatOutputProvenance {
            provider: "anthropic".into(),
            model: model.into(),
            protocol: "messages".into(),
            endpoint: "https://bedrock-runtime.us-east-1.amazonaws.com".into(),
        };
        let strict = prepare(vec![original], "anthropic", model, Some(&bedrock)).await;
        assert!(inline_size(&strict) <= 5_000_000);
        let over = noise(2000, 1500);
        assert!(padded(over.len()) > 10_000_000);
        let direct = prepare(vec![message(over)], "anthropic", model, None).await;
        assert!(inline_size(&direct) <= 10_000_000);
    }

    #[test]
    fn per_image_base64_budget_accounts_for_final_padding() {
        for (limit, largest) in [
            (BEDROCK_BASE64_BYTES, 3_750_000),
            (CLAUDE_BASE64_BYTES, 7_500_000),
        ] {
            assert!(fits_encoded(largest, limit));
            assert!(!fits_encoded(largest + 1, limit));
        }
    }

    #[tokio::test]
    async fn refusal_preserves_user_label_and_does_not_suppress_new_picture() {
        let cancel = CancellationToken::new();
        let prior = synthetic_png(3886, 90);
        let mut original = message(prior);
        let lookalike = "[Image shown at 2576 x 60 in user text.]";
        original.push_input_part(ChatInputPart::text(lookalike));
        let (ready, _, plan) = prepare_recoverable(
            vec![original.clone()],
            resolved_limits("anthropic", "claude-opus-5-6", None, None),
            &cancel,
            Some((ImageSet::default(), true)),
        )
        .await
        .unwrap();
        assert_eq!(ready[0].input().unwrap().len(), 4);
        let (recovered, refused) = plan.recover(&ready).unwrap();
        let parts = recovered[0].input().unwrap();
        assert_eq!(parts.len(), 3);
        assert!(parts[1].as_text().unwrap().contains(REFUSED));
        assert_eq!(parts[2].as_text(), Some(lookalike));
        let later = message(synthetic_png(90, 3886));
        let (continuation, _, plan) = prepare_recoverable(
            vec![original, later],
            resolved_limits("anthropic", "claude-opus-5-6", None, None),
            &cancel,
            Some((refused, false)),
        )
        .await
        .unwrap();
        assert!(continuation[0] == recovered[0]);
        let MediaSource::Inline { data } = continuation[1].input().unwrap()[1]
            .as_attachment()
            .unwrap()
            .source()
        else {
            panic!("expected a prepared image");
        };
        assert_eq!(image_dimensions(data), (60, 2576));
        assert!(plan.recover(&continuation).is_none());
    }
}

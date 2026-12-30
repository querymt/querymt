//! Request-only projections for model inputs. These are unrelated to UI previews.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::Arc;

use base64::Engine as _;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use parking_lot::Mutex;
use querymt::chat::{
    ChatInputPart, ChatMessage, ChatMessageItem, ChatMessagePart, ChatOutput, ChatOutputItem,
    ChatOutputProvenance, MediaKind, MediaPart, MediaSource, ToolResult, ToolResultPart,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SOURCE_PIXELS: u64 = 20_000_000;
const MAX_DECODE_BYTES: u64 = 160 * 1024 * 1024;
// Local codec budget for encoded derivatives, not a provider request body limit.
const MAX_COPY_BYTES: usize = 4 * 1024 * 1024;
// Bound the per-image base64 representation, not the combined request.
const MAX_BASE64_BYTES: usize = 5_000_000;

fn fits_encoded(raw_bytes: usize) -> bool {
    raw_bytes.div_ceil(3) <= MAX_BASE64_BYTES / 4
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
        },
        Some(_) => Recipe {
            edge: 1568,
            patches: 1568,
        },
        None => Recipe {
            edge: 3000,
            patches: u32::MAX,
        },
    })
}

/// Prepare an owned model request for its actual target, without modifying its source.
pub async fn prepare(
    messages: Vec<ChatMessage>,
    provider: &str,
    model: &str,
    provenance: Option<&ChatOutputProvenance>,
    cancel: &CancellationToken,
) -> Result<(Vec<ChatMessage>, bool), querymt::error::LLMError> {
    use querymt::error::LLMError;
    let (provider, model) = provenance.map_or((provider, model), |origin| {
        (&origin.provider, &origin.model)
    });
    let Some(recipe) = recipe(provider, model).filter(|_| messages.iter().any(has_image)) else {
        return Ok((messages, false));
    };
    let permit = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(LLMError::Cancelled),
        permit = CPU.acquire() => permit.expect("image preparation semaphore is never closed"),
    };
    let worker_cancel = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut messages = messages;
        let omitted = std::cell::Cell::new(false);
        for message in &mut messages {
            if worker_cancel.is_cancelled() {
                return Err(LLMError::Cancelled);
            }
            project_message(message, |media| {
                if worker_cancel.is_cancelled() {
                    return None;
                }
                let edit = prepare_image(media, recipe)?;
                if edit.replacement.is_none() {
                    omitted.set(true);
                }
                Some(edit)
            });
        }
        Ok((messages, omitted.get()))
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

fn project_message(
    message: &mut ChatMessage,
    project: impl Fn(&MediaPart) -> Option<Edit>,
) -> bool {
    if !has_image(message) {
        return false;
    }
    if let Some(output) = message.output() {
        if let Some(output) = project_output(output, project) {
            message
                .replace_output(output)
                .expect("projection preserves output roles");
            return true;
        }
        return false;
    }
    let Some(parts) = message.input() else {
        return false;
    };
    let mut changed = false;
    let mut projected = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            ChatInputPart::Attachment(media) if is_image(media) => match project(media) {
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
                        .and_then(&project)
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
    if changed {
        message.replace_input(projected);
    }
    changed
}

fn project_output(
    output: &ChatOutput,
    project: impl Fn(&MediaPart) -> Option<Edit>,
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
                    && let Some(edit) = project(media)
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

fn prepare_image(media: &MediaPart, recipe: Recipe) -> Option<Edit> {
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
            let (header, data) = url.split_once(',')?;
            if !header.ends_with(";base64") {
                return None;
            }
            Cow::Owned(
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .ok()?,
            )
        }
        MediaSource::Inline { .. } | MediaSource::DataUrl { .. } => {
            return Some(omit("encoded image exceeds the local preparation limit"));
        }
        _ => return None,
    };
    let cached = CACHE.lock().get(&bytes, format, recipe);
    let copy = match cached {
        Some(copy) => copy,
        None => match convert(&bytes, format, recipe) {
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

/// Produce a different request for a definite image refusal, with no tool or text changes.
pub fn without_images(messages: &[ChatMessage]) -> Option<Vec<ChatMessage>> {
    if !messages.iter().any(has_image) {
        return None;
    }
    let mut messages = messages.to_vec();
    for message in &mut messages {
        project_message(message, |_| {
            Some(omit("the model refused the image request"))
        });
    }
    Some(messages)
}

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
        || u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS
        || decoder.total_bytes() > MAX_DECODE_BYTES
    {
        return Err("decoded image exceeds the local preparation limit");
    }
    let orientation = decoder.orientation().map_err(fail)?;
    if fits(width, height, recipe)
        && fits_encoded(bytes.len())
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
    let output = if format == ImageFormat::Jpeg {
        ImageFormat::Jpeg
    } else {
        ImageFormat::Png
    };
    loop {
        let fitted = if width.max(height) <= edge {
            Cow::Borrowed(&original)
        } else {
            Cow::Owned(original.resize(edge, edge, image::imageops::FilterType::Lanczos3))
        };
        let mut encoded = Cursor::new(Vec::new());
        fitted
            .write_to(&mut encoded, output)
            .map_err(|_| "model copy could not be encoded")?;
        let encoded = encoded.into_inner();
        if encoded.len() <= MAX_COPY_BYTES && fits_encoded(encoded.len()) {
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
        super::prepare(
            messages,
            provider,
            model,
            provenance,
            &CancellationToken::new(),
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
        let MediaSource::Inline { data } = shown.source() else {
            panic!("expected inline PNG")
        };
        assert_eq!(image_dimensions(data), (2576, 597));
        assert!(
            parts[2]
                .as_text()
                .unwrap()
                .contains("2576 x 597 from an original of 3886 x 900")
        );
        if let Some(directory) = directory {
            std::fs::write(directory.join("dense-prepared.png"), data).unwrap();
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
        let tall = convert(&synthetic_png(900, 3886), ImageFormat::Png, policy)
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
        let transparent = convert(png.get_ref(), ImageFormat::Png, policy)
            .unwrap()
            .unwrap();
        let pixels = image::load_from_memory(&transparent.bytes)
            .unwrap()
            .to_rgba8();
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
        let prepared = convert(&rotated, ImageFormat::Jpeg, policy)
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
        let first = convert(&gif, ImageFormat::Gif, policy).unwrap().unwrap();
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

    #[test]
    fn per_image_base64_budget_accounts_for_final_padding() {
        assert!(fits_encoded(3_750_000));
        assert!(!fits_encoded(3_750_001));
    }
}

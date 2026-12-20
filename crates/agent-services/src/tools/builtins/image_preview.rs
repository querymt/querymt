//! Display-only previews of images a tool returned ([`ToolImagePreview`]).
//!
//! The model keeps the original; the preview travels with the tool's end event
//! to every client and peer that shows the session, so it is kept small: at
//! most [`PREVIEW_MAX_EDGE`] pixels on the long edge and [`PREVIEW_MAX_BYTES`]
//! encoded. Animated images preview their first frame.

use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, Rgb, RgbImage};
use querymt_agent_core::events::ToolImagePreview;
use std::borrow::Cow;
use std::io::Cursor;

/// Longest edge of a preview, in pixels.
pub const PREVIEW_MAX_EDGE: u32 = 768;
/// Largest encoded preview; a larger encoding is scaled down further.
pub const PREVIEW_MAX_BYTES: usize = 64 * 1024;
/// Smallest edge the size search goes down to before giving up.
const PREVIEW_MIN_EDGE: u32 = 128;
/// Images with more pixels than this get no preview (decoding would be costly).
const MAX_SOURCE_PIXELS: u64 = 100_000_000;
/// Allocation limit for decoding the source.
const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;
const JPEG_QUALITY: u8 = 80;

/// Preview of the image a successful call of the built-in file read
/// (`builtin` names the built-in tool that ran, if any) returned in `parts`,
/// for the clients to show; the model keeps the original. `None` for other
/// calls and when no preview can be made: a preview never changes the
/// call's outcome.
pub async fn read_result_preview(
    builtin: Option<&str>,
    is_error: bool,
    parts: &[querymt::chat::ToolResultPart],
) -> Option<ToolImagePreview> {
    use crate::tools::Tool as _;
    if is_error || builtin != Some(super::ReadTool::new().name()) {
        return None;
    }
    let image = querymt_agent_core::session::store::ToolImage::from_parts(parts)?;
    let preview =
        tokio::task::spawn_blocking(move || image_preview(&image.mime_type, &image.data)).await;
    match preview {
        Ok(Ok(preview)) => Some(preview),
        Ok(Err(reason)) => {
            log::debug!("no image preview: {reason}");
            None
        }
        Err(error) => {
            log::warn!("image preview task failed: {error}");
            None
        }
    }
}

/// Preview of the encoded image `bytes` of type `mime_type`. CPU bound: call
/// it off the async executor.
pub fn image_preview(mime_type: &str, bytes: &[u8]) -> Result<ToolImagePreview, String> {
    let format = ImageFormat::from_mime_type(mime_type)
        .ok_or_else(|| format!("unsupported image type {mime_type}"))?;
    let reader = || ImageReader::with_format(Cursor::new(bytes), format);
    let (width, height) = reader()
        .into_dimensions()
        .map_err(|e| format!("unreadable image: {e}"))?;
    if width == 0 || height == 0 {
        return Err("empty image".into());
    }
    if u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
        return Err(format!("image too large to preview ({width}x{height})"));
    }
    let preview = |mime: &str, data: &[u8], w: u32, h: u32| ToolImagePreview {
        mime_type: mime.to_owned(),
        data: base64::engine::general_purpose::STANDARD.encode(data),
        width: w,
        height: h,
        original_mime_type: mime_type.to_owned(),
        original_width: width,
        original_height: height,
        original_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
    };
    // A small still image is its own preview.
    if matches!(format, ImageFormat::Png | ImageFormat::Jpeg)
        && bytes.len() <= PREVIEW_MAX_BYTES
        && width.max(height) <= PREVIEW_MAX_EDGE
    {
        return Ok(preview(mime_type, bytes, width, height));
    }

    let mut reader = reader();
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let source = reader
        .decode()
        .map_err(|e| format!("undecodable image: {e}"))?;
    let base = scaled(source, PREVIEW_MAX_EDGE);

    let mut edge = PREVIEW_MAX_EDGE;
    loop {
        // `base` already fits the first edge; smaller ones resize it.
        let image = if base.width().max(base.height()) > edge {
            Cow::Owned(base.resize(edge, edge, FilterType::Triangle))
        } else {
            Cow::Borrowed(&base)
        };
        for (mime, data) in [("image/png", png(&image)?), ("image/jpeg", jpeg(&image)?)] {
            if data.len() <= PREVIEW_MAX_BYTES {
                return Ok(preview(mime, &data, image.width(), image.height()));
            }
        }
        if edge <= PREVIEW_MIN_EDGE {
            return Err("no preview within the size limit".into());
        }
        edge = (edge * 3 / 4).max(PREVIEW_MIN_EDGE);
    }
}

/// `image` fitted into `edge` x `edge`, as 8-bit RGB(A); never enlarged.
fn scaled(image: DynamicImage, edge: u32) -> DynamicImage {
    let fitted = if image.width().max(image.height()) > edge {
        image.resize(edge, edge, FilterType::Triangle)
    } else {
        image
    };
    if fitted.color().has_alpha() {
        DynamicImage::ImageRgba8(fitted.into_rgba8())
    } else {
        DynamicImage::ImageRgb8(fitted.into_rgb8())
    }
}

fn png(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilter::Adaptive);
    image
        .write_with_encoder(encoder)
        .map_err(|e| format!("preview encoding failed: {e}"))?;
    Ok(out)
}

/// JPEG of `image`, transparent areas over white.
fn jpeg(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let rgb = match image {
        DynamicImage::ImageRgba8(rgba) => RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
            let [r, g, b, a] = rgba.get_pixel(x, y).0;
            let over_white = |c: u8| {
                let (c, a) = (u16::from(c), u16::from(a));
                // At most 255: a weighted mean of `c` and 255.
                u8::try_from((c * a + 255 * (255 - a)) / 255).unwrap_or(u8::MAX)
            };
            Rgb([over_white(r), over_white(g), over_white(b)])
        }),
        other => other.to_rgb8(),
    };
    let mut out = Vec::new();
    rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY))
        .map_err(|e| format!("preview encoding failed: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    fn encoded(image: DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn decoded(preview: &ToolImagePreview) -> DynamicImage {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&preview.data)
            .unwrap();
        image::load_from_memory(&bytes).unwrap()
    }

    #[test]
    fn small_still_image_is_its_own_preview() {
        let bytes = encoded(
            DynamicImage::ImageRgb8(RgbImage::from_pixel(40, 20, Rgb([10, 20, 30]))),
            ImageFormat::Png,
        );
        let preview = image_preview("image/png", &bytes).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&preview.data)
                .unwrap(),
            bytes
        );
        assert_eq!((preview.width, preview.height), (40, 20));
        assert_eq!(preview.original_bytes, bytes.len() as u64);
    }

    #[test]
    fn large_noisy_image_is_scaled_and_kept_under_the_byte_limit() {
        // Noise defeats compression, so the size search has to shrink it.
        let mut seed = 1u32;
        let noise = ImageBuffer::from_fn(2000, 1000, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, b, a] = seed.to_le_bytes();
            Rgba([r, g, b, a.max(128)])
        });
        let bytes = encoded(DynamicImage::ImageRgba8(noise), ImageFormat::Png);
        let preview = image_preview("image/png", &bytes).unwrap();
        let data = base64::engine::general_purpose::STANDARD
            .decode(&preview.data)
            .unwrap();
        assert!(data.len() <= PREVIEW_MAX_BYTES, "{} bytes", data.len());
        assert!(preview.width <= PREVIEW_MAX_EDGE);
        // Aspect ratio kept (2:1).
        assert_eq!(preview.width, preview.height * 2);
        assert_eq!(
            (preview.original_width, preview.original_height),
            (2000, 1000)
        );
        let image = decoded(&preview);
        assert_eq!(
            (image.width(), image.height()),
            (preview.width, preview.height)
        );
    }

    #[test]
    fn unreadable_bytes_have_no_preview() {
        assert!(image_preview("image/png", b"not an image").is_err());
        assert!(image_preview("image/bmp", b"BM").is_err());
    }
}

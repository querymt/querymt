//! Helpers that tests of the packages above share (moved here by task 9.4 so
//! that `querymt-agent-config` can use them without depending on the kernel).
//! Hidden from the documentation; present only in test builds and under the
//! `test-support` feature.

pub mod warn_capture;

/// Encodes a deterministic synthetic picture with the requested dimensions.
pub fn synthetic_png(width: u32, height: u32) -> Vec<u8> {
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    let pixels = RgbImage::from_fn(width, height, |x, y| {
        if (x + y / 16) % 17 < 3 {
            Rgb([192, 205, 217])
        } else {
            Rgb([21, 25, 30])
        }
    });
    let mut encoded = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(pixels)
        .write_to(&mut encoded, ImageFormat::Png)
        .expect("encode synthetic PNG");
    encoded.into_inner()
}

/// Reads the dimensions from the image actually delivered to a test provider.
pub fn image_dimensions(bytes: &[u8]) -> (u32, u32) {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .and_then(|reader| reader.into_dimensions().map_err(std::io::Error::other))
        .expect("delivered attachment is an image")
}

/// Renders a filesystem path as a quoted TOML string value (including the
/// surrounding quotes), escaping it correctly for the TOML grammar.
///
/// Interpolating `path.display()` into `"..."` is wrong on Windows: TOML basic
/// strings treat `\` as an escape, so `C:\Users\...` fails to parse (`\U`).
pub fn toml_path_value(path: &std::path::Path) -> String {
    toml::Value::String(path.to_string_lossy().into_owned()).to_string()
}

#[cfg(test)]
mod toml_path_value_tests {
    use super::toml_path_value;
    use std::path::Path;

    #[test]
    fn toml_path_value_round_trips_windows_style_paths() {
        let raw = r#"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpfnisBA\it's "x"\mock.wasm"#;
        let doc = format!("path = {}\n", toml_path_value(Path::new(raw)));
        let parsed: toml::Table = toml::from_str(&doc).expect("valid TOML");
        assert_eq!(parsed["path"].as_str(), Some(raw));
    }
}

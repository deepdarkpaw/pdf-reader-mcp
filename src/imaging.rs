//! Image post-processing for extracted PDF images: optional down-scaling,
//! format selection and file naming. Pure functions, no PDFium access.

use std::io::Cursor;

use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use schemars::JsonSchema;
use serde::Deserialize;

/// In `auto` mode an opaque image whose PNG exceeds this size is re-encoded as JPEG.
const AUTO_PNG_LIMIT: usize = 1024 * 1024;
/// JPEG quality used for `jpeg` and for the `auto` fallback.
const JPEG_QUALITY: u8 = 90;

/// Output encoding requested by the caller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    /// PNG, unless the image is opaque and the PNG would exceed 1 MB; then JPEG.
    #[default]
    Auto,
    /// Always lossless PNG.
    Png,
    /// Always JPEG (quality 90); transparency is flattened.
    Jpeg,
}

/// An encoded image ready to send or save.
#[derive(Debug, Clone)]
pub struct Encoded {
    /// MIME type, `image/png` or `image/jpeg`.
    pub mime: &'static str,
    /// File extension without the dot.
    pub extension: &'static str,
    /// Encoded width in pixels.
    pub width: u32,
    /// Encoded height in pixels.
    pub height: u32,
    /// Encoded bytes.
    pub bytes: Vec<u8>,
}

/// Scales `image` to fit within `max_dimension` (if given) and encodes it.
pub fn encode(
    image: &DynamicImage,
    max_dimension: Option<u32>,
    format: OutputFormat,
) -> Result<Encoded, String> {
    let scaled;
    let image = match max_dimension {
        Some(limit) if image.width() > limit || image.height() > limit => {
            scaled = image.resize(limit, limit, FilterType::CatmullRom);
            &scaled
        }
        _ => image,
    };

    match format {
        OutputFormat::Png => encode_png(image),
        OutputFormat::Jpeg => encode_jpeg(image),
        OutputFormat::Auto => {
            let png = encode_png(image)?;
            if png.bytes.len() > AUTO_PNG_LIMIT && !has_transparency(image) {
                encode_jpeg(image)
            } else {
                Ok(png)
            }
        }
    }
}

/// True when any pixel is not fully opaque.
pub fn has_transparency(image: &DynamicImage) -> bool {
    match image {
        DynamicImage::ImageRgba8(buffer) => buffer.pixels().any(|pixel| pixel.0[3] != u8::MAX),
        DynamicImage::ImageLumaA8(buffer) => buffer.pixels().any(|pixel| pixel.0[1] != u8::MAX),
        other => other.has_alpha() && other.to_rgba8().pixels().any(|pixel| pixel.0[3] != u8::MAX),
    }
}

fn encode_png(image: &DynamicImage) -> Result<Encoded, String> {
    // Drop an all-opaque alpha channel: smaller files, same pixels.
    let opaque;
    let image = if image.has_alpha() && !has_transparency(image) {
        opaque = strip_alpha(image);
        &opaque
    } else {
        image
    };
    let mut bytes = Vec::new();
    image
        .write_with_encoder(PngEncoder::new(Cursor::new(&mut bytes)))
        .map_err(|err| format!("PNG encoding failed: {err}"))?;
    Ok(Encoded {
        mime: "image/png",
        extension: "png",
        width: image.width(),
        height: image.height(),
        bytes,
    })
}

fn encode_jpeg(image: &DynamicImage) -> Result<Encoded, String> {
    let flattened = strip_alpha(image);
    let mut bytes = Vec::new();
    flattened
        .write_with_encoder(JpegEncoder::new_with_quality(
            Cursor::new(&mut bytes),
            JPEG_QUALITY,
        ))
        .map_err(|err| format!("JPEG encoding failed: {err}"))?;
    Ok(Encoded {
        mime: "image/jpeg",
        extension: "jpg",
        width: flattened.width(),
        height: flattened.height(),
        bytes,
    })
}

/// Converts to an 8-bit RGB or grayscale image without an alpha channel.
fn strip_alpha(image: &DynamicImage) -> DynamicImage {
    match image {
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageRgb8(_) => image.clone(),
        DynamicImage::ImageLumaA8(_) => DynamicImage::ImageLuma8(image.to_luma8()),
        _ => DynamicImage::ImageRgb8(image.to_rgb8()),
    }
}

/// Turns a PDF file stem into a portable file-name prefix.
pub fn file_stem_for(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    let limited: String = trimmed.chars().take(80).collect();
    if limited.is_empty() {
        "pdf".to_string()
    } else {
        limited
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma, Rgb, RgbImage, Rgba, RgbaImage};

    fn noise(width: u32, height: u32) -> DynamicImage {
        let mut state = 0x2545_f491_u32;
        DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [r, g, b, _] = state.to_le_bytes();
            Rgb([r, g, b])
        }))
    }

    #[test]
    fn small_images_stay_png_and_keep_their_size() {
        let image = DynamicImage::ImageLuma8(GrayImage::from_pixel(40, 20, Luma([128])));
        let encoded = encode(&image, Some(1024), OutputFormat::Auto).unwrap();
        assert_eq!(encoded.mime, "image/png");
        assert_eq!((encoded.width, encoded.height), (40, 20));
        let decoded = image::load_from_memory(&encoded.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (40, 20));
    }

    #[test]
    fn large_images_are_scaled_to_fit_the_limit() {
        let image = DynamicImage::ImageLuma8(GrayImage::from_pixel(400, 100, Luma([9])));
        let encoded = encode(&image, Some(100), OutputFormat::Png).unwrap();
        assert_eq!((encoded.width, encoded.height), (100, 25));
    }

    #[test]
    fn auto_switches_large_opaque_photos_to_jpeg() {
        let encoded = encode(&noise(800, 800), None, OutputFormat::Auto).unwrap();
        assert_eq!(encoded.mime, "image/jpeg");
        assert_eq!(encoded.extension, "jpg");
    }

    #[test]
    fn transparent_images_stay_png_in_auto_mode() {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_fn(800, 800, |x, y| {
            Rgba([
                (x % 256) as u8,
                (y % 256) as u8,
                ((x * y) % 256) as u8,
                (x % 200) as u8,
            ])
        }));
        let encoded = encode(&image, None, OutputFormat::Auto).unwrap();
        assert_eq!(encoded.mime, "image/png");
    }

    #[test]
    fn jpeg_flattens_alpha() {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 8, Rgba([1, 2, 3, 100])));
        let encoded = encode(&image, None, OutputFormat::Jpeg).unwrap();
        assert_eq!(encoded.mime, "image/jpeg");
        assert!(image::load_from_memory(&encoded.bytes).is_ok());
    }

    #[test]
    fn opaque_alpha_is_detected() {
        let opaque = DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 255])));
        assert!(!has_transparency(&opaque));
        let translucent = DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 7])));
        assert!(has_transparency(&translucent));
    }

    #[test]
    fn file_stems_are_portable() {
        assert_eq!(file_stem_for("激光原理 (第2版)"), "激光原理 (第2版)");
        assert_eq!(file_stem_for("a/b:c*?.pdf"), "a_b_c__.pdf");
        assert_eq!(file_stem_for(" .. "), "pdf");
        assert_eq!(file_stem_for(&"x".repeat(200)).chars().count(), 80);
    }
}

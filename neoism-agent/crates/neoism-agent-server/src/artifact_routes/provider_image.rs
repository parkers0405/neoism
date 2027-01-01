use std::io::Cursor;

use base64::{engine::general_purpose::STANDARD, Engine};
use image_rs::{
    self as image, DynamicImage, GenericImageView, ImageDecoder, ImageFormat,
};
use neoism_agent_core::ProviderAttachment;

use crate::error::ApiError;

const EDGE: u32 = 2000;
const BASE64_LIMIT: usize = 5 * 1024 * 1024;
const SMALL_PIXELS: u32 = 256 * 256;
const MAX_ALLOC: u64 = 192 * 1024 * 1024;
const QUALITIES: [u8; 4] = [80, 70, 55, 40];

fn encoded_len(bytes: &[u8]) -> usize {
    bytes.len().div_ceil(3) * 4
}

pub(super) async fn prepare(
    attachment: &mut ProviderAttachment,
    source: Option<Vec<u8>>,
) -> Result<(), ApiError> {
    // Bound concurrent decoder working sets, including cancelled blocking jobs.
    static DECODE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = DECODE
        .acquire()
        .await
        .expect("image semaphore never closed");
    let url = std::mem::take(&mut attachment.url);
    let mime = attachment.mime.clone();
    let (url, format) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let bytes = match source {
            Some(bytes) => bytes,
            None => {
                let (header, data) = url.strip_prefix("data:")?.split_once(',')?;
                if !header.ends_with(";base64") || header.split(';').next()? != mime {
                    return None;
                }
                STANDARD.decode(data).ok()?
            }
        };
        let (bytes, format) = normalize(bytes, &mime)?;
        let url = format!(
            "data:{};base64,{}",
            format.to_mime_type(),
            STANDARD.encode(bytes)
        );
        Some((url, format))
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .ok_or_else(|| {
        ApiError::bad_request("Cannot safely decode or resize attached image")
    })?;
    attachment.url = url;
    if attachment.mime != format.to_mime_type() {
        attachment.mime = format.to_mime_type().into();
        if let Some(name) = &mut attachment.filename {
            let stem = name
                .rsplit_once('.')
                .map_or(name.as_str(), |(stem, _)| stem);
            let extension = if format == ImageFormat::Png {
                "png"
            } else {
                "jpg"
            };
            *name = format!("{stem}.{extension}");
        }
    }
    Ok(())
}

fn bounds(w: u32, h: u32) -> (u32, u32) {
    let edge = w.max(h).max(EDGE);
    let scale = |n: u32| ((n * EDGE + edge / 2) / edge).max(1);
    (scale(w), scale(h))
}

fn normalize(bytes: Vec<u8>, mime: &str) -> Option<(Vec<u8>, ImageFormat)> {
    let format = image::guess_format(&bytes).ok()?;
    if format.to_mime_type() != mime
        || !matches!(
            format,
            ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::Gif
                | ImageFormat::WebP
                | ImageFormat::Bmp
        )
    {
        return None;
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_ALLOC);
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let size = encoded_len(&bytes);
    let fits = w.max(h) <= EDGE && size <= BASE64_LIMIT;
    if fits && (format != ImageFormat::Png || size <= 384 * 1024 || w * h <= SMALL_PIXELS)
    {
        drop(decoder);
        return Some((bytes, format));
    }

    let orientation = decoder.orientation().ok()?;
    // from_decoder does not reserve the output buffer against ImageReader's limit.
    let mut decoded = if decoder.total_bytes() > MAX_ALLOC {
        drop(decoder);
        if format != ImageFormat::Png {
            return None;
        }
        stream_png(&bytes, w, h)?
    } else {
        DynamicImage::from_decoder(decoder).ok()?
    };
    decoded.apply_orientation(orientation);
    let transparent = has_transparency(&decoded);
    if fits {
        if !transparent {
            let jpeg = jpeg(&decoded.to_rgb8(), QUALITIES[0])?;
            if encoded_len(&jpeg) < size {
                return Some((jpeg, ImageFormat::Jpeg));
            }
        }
        return Some((bytes, format));
    }

    let (mut width, mut height) = bounds(decoded.width(), decoded.height());
    loop {
        if (width, height) != decoded.dimensions() {
            // Lanczos allocates an intermediate row plane of RGBA f32 pixels.
            decoded = if decoded.as_bytes().len() as u64
                + u64::from(decoded.width() * height) * 16
                > MAX_ALLOC
            {
                decoded.thumbnail_exact(width, height)
            } else {
                decoded.resize_exact(width, height, image::imageops::FilterType::Lanczos3)
            };
        }
        let png_first = transparent || width * height <= SMALL_PIXELS;
        let png = || {
            let mut out = Cursor::new(Vec::new());
            decoded.write_to(&mut out, ImageFormat::Png).ok()?;
            (encoded_len(out.get_ref()) <= BASE64_LIMIT)
                .then(|| (out.into_inner(), ImageFormat::Png))
        };
        if png_first {
            if let Some(candidate) = png() {
                return Some(candidate);
            }
        }
        let rgb = decoded.to_rgb8();
        for quality in QUALITIES {
            let candidate = jpeg(&rgb, quality)?;
            if encoded_len(&candidate) <= BASE64_LIMIT {
                return Some((candidate, ImageFormat::Jpeg));
            }
        }
        if !png_first {
            if let Some(candidate) = png() {
                return Some(candidate);
            }
        }
        if (width, height) == (1, 1) {
            return None;
        }
        width = (width * 3 / 4).max(1);
        height = (height * 3 / 4).max(1);
    }
}

fn jpeg(rgb: &image::RgbImage, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(rgb)
        .ok()?;
    Some(out)
}

fn has_transparency(image: &DynamicImage) -> bool {
    if !image.color().has_alpha() {
        return false;
    }
    let (w, h) = image.dimensions();
    let (cols, rows) = (w.min(64), h.min(64));
    let mut count = 0;
    for row in 0..rows {
        for col in 0..cols {
            let x = (2 * col + 1) * w / (2 * cols);
            let y = (2 * row + 1) * h / (2 * rows);
            if image.get_pixel(x, y)[3] < 250 {
                count += 1;
            }
        }
    }
    count * 20 > cols * rows
}

// Reduce a scanline band at a time instead of allocating the expanded screenshot.
fn stream_png(bytes: &[u8], w: u32, h: u32) -> Option<DynamicImage> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    if reader.info().interlaced || reader.info().animation_control.is_some() {
        return None;
    }
    let color = reader.output_color_type().0;
    let (width, height) = bounds(w, h);
    let mut output = image::RgbaImage::new(width, height);
    for y in 0..height {
        let rows = (y + 1) * h / height - y * h / height;
        let mut band = Vec::with_capacity((w * rows) as usize * color.samples());
        for _ in 0..rows {
            band.extend_from_slice(reader.next_row().ok()??.data());
        }
        let band = match color {
            png::ColorType::Grayscale => {
                DynamicImage::ImageLuma8(image::GrayImage::from_raw(w, rows, band)?)
            }
            png::ColorType::GrayscaleAlpha => {
                DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_raw(w, rows, band)?)
            }
            png::ColorType::Rgb => {
                DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, rows, band)?)
            }
            png::ColorType::Rgba => {
                DynamicImage::ImageRgba8(image::RgbaImage::from_raw(w, rows, band)?)
            }
            png::ColorType::Indexed => return None,
        };
        let row = band.thumbnail_exact(width, 1).into_rgba8();
        image::imageops::replace(&mut output, &row, 0, i64::from(y));
    }
    reader.finish().ok()?;
    Some(DynamicImage::ImageRgba8(output))
}

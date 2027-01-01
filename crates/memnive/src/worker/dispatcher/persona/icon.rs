#[cfg(test)]
mod tests;

use super::{CoreDispatcher, DispatchError, DispatchResult, PersonaBinding, invalid};
use crate::{encoding::sha256_hex, platform::persona::MAX_ICON_BYTES};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    ColorType, DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, Limits,
    codecs::{
        png::{PngDecoder, PngEncoder},
        webp::WebPDecoder,
    },
    imageops::FilterType,
    metadata::Orientation,
};
use serde_json::{Value, json};
use std::io::Cursor;

const MAX_SIDE: u32 = 4096;
const SIDE: u32 = 128;
const MAX_STORED: usize = 96 * 1024;
const PNG_END: &[u8] = b"\0\0\0\0IEND\xaeB\x60\x82";

pub(super) struct Icon {
    pub png: Vec<u8>,
    pub source_bytes: usize,
    pub source_sha256: String,
    pub source_format: &'static str,
}

pub(super) fn invalid_icon() -> DispatchError {
    let mut error = invalid("Use a still PNG, JPEG or WebP up to 3 MiB and 4096 pixels per side.");
    error.values = Some(Box::new(json!({"kind":"InvalidIcon"})));
    error
}

fn limits(side: u32, bytes: u64) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(bytes);
    limits
}

// The WebP decoder allocates EXIF data from the declared chunk size before reading it.
fn check_webp(bytes: &[u8]) -> DispatchResult<()> {
    if bytes.len() < 12 || bytes[4..8] != ((bytes.len() - 8) as u32).to_le_bytes() {
        return Err(invalid_icon());
    }
    let mut chunks = &bytes[12..];
    while !chunks.is_empty() {
        let header = chunks.get(..8).ok_or_else(invalid_icon)?;
        let size = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        if size > chunks.len() - 8 || matches!(&header[..4], b"ANIM" | b"ANMF") {
            return Err(invalid_icon());
        }
        chunks = chunks.get(8 + size + size % 2..).ok_or_else(invalid_icon)?;
    }
    Ok(())
}

fn decode(mut decoder: impl ImageDecoder, mut limits: Limits) -> DispatchResult<DynamicImage> {
    limits
        .reserve(decoder.total_bytes())
        .map_err(|_| invalid_icon())?;
    decoder.set_limits(limits).map_err(|_| invalid_icon())?;
    let orientation = decoder.orientation().map_err(|_| invalid_icon())?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| invalid_icon())?;
    image.apply_orientation(orientation);
    Ok(image)
}

// The image crate's JPEG wrapper always enables recovery of incomplete scans.
fn decode_jpeg(bytes: &[u8]) -> DispatchResult<DynamicImage> {
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };

    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().map_err(|_| invalid_icon())?;
    let (w, h) = decoder.dimensions().ok_or_else(invalid_icon)?;
    let rgb = image::RgbImage::from_raw(w as u32, h as u32, pixels).ok_or_else(invalid_icon)?;
    let mut image = DynamicImage::ImageRgb8(rgb);
    if let Some(orientation) = decoder
        .exif()
        .and_then(|data| Orientation::from_exif_chunk(data))
    {
        image.apply_orientation(orientation);
    }
    Ok(image)
}

pub(super) fn convert(encoded: &str) -> DispatchResult<Icon> {
    if encoded.len() > MAX_ICON_BYTES / 3 * 4 {
        return Err(invalid_icon());
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| invalid_icon())?;
    let reader = Cursor::new(bytes.as_slice());
    let limits = limits(MAX_SIDE, u64::from(MAX_SIDE).pow(2) * 8);
    let (source_format, image) = match image::guess_format(&bytes).map_err(|_| invalid_icon())? {
        ImageFormat::Png => {
            let png =
                PngDecoder::with_limits(reader, limits.clone()).map_err(|_| invalid_icon())?;
            if png.is_apng().map_err(|_| invalid_icon())? {
                return Err(invalid_icon());
            }
            ("png", decode(png, limits)?)
        }
        ImageFormat::Jpeg => ("jpeg", decode_jpeg(&bytes)?),
        ImageFormat::WebP => {
            check_webp(&bytes)?;
            let webp = WebPDecoder::new(reader).map_err(|_| invalid_icon())?;
            ("webp", decode(webp, limits)?)
        }
        _ => return Err(invalid_icon()),
    };
    let pixels = image
        .resize_to_fill(SIDE, SIDE, FilterType::Lanczos3)
        .into_rgba8();
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&pixels, SIDE, SIDE, ColorType::Rgba8.into())
        .map_err(DispatchError::internal_with_cause)?;
    if png.len() > MAX_STORED {
        return Err(invalid_icon());
    }
    Ok(Icon {
        png,
        source_format,
        source_bytes: bytes.len(),
        source_sha256: sha256_hex(&bytes),
    })
}

pub(super) fn stored(result: psynive_core::Result<Option<Vec<u8>>>) -> Option<Vec<u8>> {
    let bytes = result.ok()??;
    if bytes.len() > MAX_STORED || !bytes.ends_with(PNG_END) {
        return None;
    }
    let decoder = PngDecoder::with_limits(Cursor::new(&bytes), limits(SIDE, 1024 * 1024)).ok()?;
    if decoder.dimensions() != (SIDE, SIDE)
        || decoder.color_type() != ColorType::Rgba8
        || decoder.is_apng().ok()?
    {
        return None;
    }
    DynamicImage::from_decoder(decoder).ok()?;
    Some(bytes)
}

pub(super) fn encoded(png: Option<Vec<u8>>) -> Option<String> {
    png.map(|bytes| STANDARD.encode(bytes))
}

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn update_icon(&self, input: &Value) -> DispatchResult {
        self.require_local_personas()?;
        let id = input["personaId"].as_str().expect("validated persona");
        let icon = input["icon"].as_str().map(convert).transpose()?;
        self.with_bound_persona(
            &PersonaBinding {
                persona_id: id.into(),
            },
            |persona, _| {
                if input["dryRun"] != true {
                    self.cancel.check()?;
                    match &icon {
                        Some(icon) => persona.set_icon(&icon.png)?,
                        None => persona.clear_icon()?,
                    }
                }
                Ok(json!({"personaId":id, "icon":encoded(icon.map(|icon| icon.png))}))
            },
        )
    }
}

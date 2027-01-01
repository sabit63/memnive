#[cfg(test)]
mod tests;

use super::{CoreDispatcher, DispatchError, DispatchResult, PersonaBinding, invalid};
use crate::{encoding::sha256_hex, platform::persona::MAX_ICON_BYTES};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    ColorType, DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, Limits,
    codecs::{
        jpeg::JpegDecoder,
        png::{PngDecoder, PngEncoder},
        webp::WebPDecoder,
    },
    imageops::FilterType,
};
use serde_json::{Value, json};
use std::io::Cursor;

const SIDE: u32 = 128;
const MAX_STORED: usize = 96 * 1024;
const PNG_END: &[u8] = b"\0\0\0\0IEND\xaeB\x60\x82";

pub(super) struct Icon {
    pub png: Vec<u8>,
    pub source_bytes: usize,
    pub source_sha256: String,
    pub source_format: &'static str,
}

fn invalid_icon() -> DispatchError {
    let mut error = invalid(
        "Use a still PNG, JPEG or WebP up to 3 MiB, 4096 pixels per side and 8,000,000 pixels total.",
    );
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

pub(super) fn convert(encoded: &str) -> DispatchResult<Icon> {
    if encoded.len() > MAX_ICON_BYTES / 3 * 4 {
        return Err(invalid_icon());
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| invalid_icon())?;
    let reader = Cursor::new(bytes.as_slice());
    let mut limits = limits(4096, 64 * 1024 * 1024);
    let (source_format, mut decoder): (_, Box<dyn ImageDecoder + '_>) =
        match image::guess_format(&bytes).map_err(|_| invalid_icon())? {
            ImageFormat::Png if bytes.ends_with(PNG_END) => {
                let png =
                    PngDecoder::with_limits(reader, limits.clone()).map_err(|_| invalid_icon())?;
                if png.is_apng().map_err(|_| invalid_icon())? {
                    return Err(invalid_icon());
                }
                ("png", Box::new(png))
            }
            ImageFormat::Jpeg if bytes.ends_with(&[0xff, 0xd9]) => (
                "jpeg",
                Box::new(JpegDecoder::new(reader).map_err(|_| invalid_icon())?),
            ),
            ImageFormat::WebP => {
                check_webp(&bytes)?;
                let webp = WebPDecoder::new(reader).map_err(|_| invalid_icon())?;
                if webp.has_animation() {
                    return Err(invalid_icon());
                }
                ("webp", Box::new(webp))
            }
            _ => return Err(invalid_icon()),
        };
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 8_000_000 {
        return Err(invalid_icon());
    }
    limits
        .reserve(decoder.total_bytes())
        .map_err(|_| invalid_icon())?;
    decoder.set_limits(limits).map_err(|_| invalid_icon())?;
    let orientation = decoder.orientation().map_err(|_| invalid_icon())?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| invalid_icon())?;
    image.apply_orientation(orientation);
    let (w, h) = (image.width(), image.height());
    let side = w.min(h);
    let square = image.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let pixels = square
        .resize_exact(SIDE, SIDE, FilterType::Lanczos3)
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

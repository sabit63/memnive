use super::*;
use image::{GenericImageView, ImageBuffer, Rgb, Rgba, codecs::jpeg::JpegEncoder};

fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

#[test]
fn each_still_format_becomes_a_centered_square_rgba_png() {
    let image = DynamicImage::ImageRgb8(ImageBuffer::from_fn(256, 128, |x, _| match x {
        64..128 => Rgb([255, 0, 0]),
        128..192 => Rgb([0, 0, 255]),
        _ => Rgb([0, 255, 0]),
    }));
    for (format, name) in [
        (ImageFormat::Png, "png"),
        (ImageFormat::Jpeg, "jpeg"),
        (ImageFormat::WebP, "webp"),
    ] {
        let bytes = encode(&image, format);
        let icon = convert(&STANDARD.encode(&bytes)).unwrap();
        assert_eq!(icon.source_format, name);
        assert_eq!(icon.source_bytes, bytes.len());
        assert_eq!(icon.source_sha256, sha256_hex(&bytes));
        assert!(icon.png.len() <= 96 * 1024);
        let output = image::load_from_memory_with_format(&icon.png, ImageFormat::Png).unwrap();
        assert_eq!(output.dimensions(), (128, 128));
        assert_eq!(output.color(), ColorType::Rgba8);
        assert!(output.get_pixel(8, 64)[0] > 240);
        assert!(output.get_pixel(120, 64)[2] > 240);
    }
}

#[test]
fn exif_rotation_precedes_resizing_and_does_not_survive_encoding() {
    let image = image::RgbImage::from_fn(64, 32, |x, _| {
        if x < 32 {
            Rgb([255, 0, 0])
        } else {
            Rgb([0, 0, 255])
        }
    });
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new(&mut bytes);
    // Little-endian TIFF with a single orientation tag, 6 = 90 degrees clockwise.
    encoder
        .set_exif_metadata(
            b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
        )
        .unwrap();
    encoder.encode_image(&image).unwrap();
    let icon = convert(&STANDARD.encode(&bytes)).unwrap();
    let mut decoder = PngDecoder::new(Cursor::new(&icon.png)).unwrap();
    assert_eq!(decoder.exif_metadata().unwrap(), None);
    assert_eq!(decoder.icc_profile().unwrap(), None);
    let output = DynamicImage::from_decoder(decoder).unwrap();
    assert!(output.get_pixel(64, 10)[0] > 240);
    assert!(output.get_pixel(64, 118)[2] > 240);
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    let mut crc = flate2::Crc::new();
    crc.update(&chunk[4..]);
    chunk.extend(crc.sum().to_be_bytes());
    chunk
}

fn padded_png(total: usize, mut png: Vec<u8>) -> Vec<u8> {
    let padding = vec![0; total - png.len() - 12];
    png.splice(33..33, png_chunk(b"paDd", &padding));
    png
}

#[test]
fn input_and_storage_limits_are_inclusive() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_fn(128, 128, |x, y| {
        Rgba((y * 128 + x).wrapping_mul(0x9e3779b9).to_be_bytes())
    }));
    let icon = convert(&STANDARD.encode(encode(&image, ImageFormat::Png))).unwrap();
    assert!(icon.png.len() <= 96 * 1024);
    assert_eq!(
        image::load_from_memory(&icon.png).unwrap().into_rgba8(),
        image.into_rgba8()
    );
    assert!(stored(Ok(Some(padded_png(MAX_STORED, icon.png.clone())))).is_some());
    assert!(stored(Ok(Some(padded_png(MAX_STORED + 1, icon.png)))).is_none());
    for (w, h, ok) in [
        (4097, 1, false),
        (1, 4097, false),
        (4000, 2001, false),
        (4000, 2000, true),
        (4096, 1, true),
    ] {
        let bytes = encode(&DynamicImage::new_luma8(w, h), ImageFormat::Png);
        assert_eq!(convert(&STANDARD.encode(bytes)).is_ok(), ok, "{w}x{h}");
    }
    let png = encode(&DynamicImage::new_rgb8(1, 1), ImageFormat::Png);
    assert!(convert(&STANDARD.encode(padded_png(MAX_ICON_BYTES, png.clone()))).is_ok());
    assert!(convert(&STANDARD.encode(padded_png(MAX_ICON_BYTES + 1, png))).is_err());
}

#[test]
fn rejects_invalid_base64_unsupported_formats_and_corruption() {
    assert!(convert("%%%").is_err());
    for data in [
        b"<svg/>".as_slice(),
        b"GIF89a",
        b"not an image",
        b"\xff\xd8\xff\xd9",
    ] {
        assert!(convert(&STANDARD.encode(data)).is_err());
    }
    for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
        let mut bytes = encode(&DynamicImage::new_rgb8(32, 32), format);
        bytes.pop();
        assert!(convert(&STANDARD.encode(bytes)).is_err());
    }
    let mut bytes = encode(&DynamicImage::new_rgb8(32, 32), ImageFormat::Png);
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    assert!(convert(&STANDARD.encode(bytes)).is_err());
}

#[test]
fn rejects_apng_and_animated_webp_even_with_a_decodable_first_frame() {
    let image = DynamicImage::new_rgba8(1, 1);
    let mut png = encode(&image, ImageFormat::Png);
    let mut control = png_chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    let mut frame = [0; 26];
    frame[7] = 1;
    frame[11] = 1;
    control.extend(png_chunk(b"fcTL", &frame));
    png.splice(33..33, control);
    assert!(
        PngDecoder::new(Cursor::new(&png))
            .unwrap()
            .is_apng()
            .unwrap()
    );
    assert!(convert(&STANDARD.encode(png)).is_err());

    let webp = encode(&image, ImageFormat::WebP);
    let mut anim =
        b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0ANIM\x06\0\0\0\0\0\0\0\0\0ANMF"
            .to_vec();
    anim.extend(((webp.len() - 12 + 16) as u32).to_le_bytes());
    anim.extend([0; 16]);
    anim.extend(&webp[12..]);
    let size = (anim.len() - 8) as u32;
    anim[4..8].copy_from_slice(&size.to_le_bytes());
    assert!(
        WebPDecoder::new(Cursor::new(&anim))
            .unwrap()
            .has_animation()
    );
    assert!(convert(&STANDARD.encode(anim)).is_err());
}

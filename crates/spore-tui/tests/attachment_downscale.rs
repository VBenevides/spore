//! Oversized clipboard images are downscaled and re-encoded before storage.

use image::{
    ImageEncoder, RgbImage,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use spore_tui::commands::Interaction;
use std::io::Cursor;

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const SOURCE_WIDTH: u32 = 4097;
const SOURCE_HEIGHT: u32 = 1200;

/// Deterministic per-pixel noise that deflate cannot compress away.
fn noise(x: u32, y: u32) -> u32 {
    let mut hash = x
        .wrapping_mul(0x9e37_79b1)
        .wrapping_add(y.wrapping_mul(0x85eb_ca77));
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2_ae35);
    hash ^= hash >> 16;
    hash
}

/// A deterministic, poorly compressible PNG that exceeds the attachment cap.
fn oversized_png() -> Vec<u8> {
    let (width, height) = (SOURCE_WIDTH, SOURCE_HEIGHT);
    let mut raw = vec![0u8; (width as usize) * (height as usize) * 3];
    for y in 0..height {
        for x in 0..width {
            let value = noise(x, y);
            let offset = ((y * width + x) * 3) as usize;
            raw[offset] = value as u8;
            raw[offset + 1] = (value >> 8) as u8;
            raw[offset + 2] = (value >> 16) as u8;
        }
    }
    let image = RgbImage::from_raw(width, height, raw).expect("raw pixels match the size");
    let mut png = Cursor::new(Vec::new());
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::NoFilter)
        .write_image(
            image.as_raw(),
            width,
            height,
            image::ExtendedColorType::Rgb8,
        )
        .expect("encode the source png");
    png.into_inner()
}

#[test]
fn oversized_clipboard_images_are_shrunk_before_storage() {
    let png = oversized_png();
    assert!(
        png.len() > MAX_IMAGE_BYTES,
        "fixture must exceed the cap, got {} bytes",
        png.len()
    );

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let images = root
        .path()
        .join("state")
        .join("sessions")
        .join("session-1")
        .join("images");
    let mut ui = Interaction::default();
    let label = ui
        .attach_image_bytes(&png, &workspace, Some((&images, "session-1")))
        .unwrap()
        .expect("an oversized clipboard image attaches");

    assert_eq!(ui.pending_attachments(), std::slice::from_ref(&label));
    let name = label
        .strip_prefix("spore-session://session-1/")
        .expect("session label");
    let stored = std::fs::read(images.join(name)).expect("stored image exists");
    assert!(
        stored.len() <= MAX_IMAGE_BYTES,
        "stored image is {} bytes",
        stored.len()
    );

    let extension = name.rsplit_once('.').expect("file extension").1;
    let magic_matches = match extension {
        "png" => stored.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" => stored.starts_with(b"\xff\xd8\xff"),
        other => panic!("unexpected stored extension {other}"),
    };
    assert!(magic_matches, "extension describes the encoded bytes");

    let decoded = image::ImageReader::new(Cursor::new(&stored))
        .with_guessed_format()
        .expect("stored image format")
        .decode()
        .expect("stored image decodes");
    assert_eq!(decoded.width().max(decoded.height()), 2048);
    let source_ratio = f64::from(SOURCE_WIDTH) / f64::from(SOURCE_HEIGHT);
    let stored_ratio = f64::from(decoded.width()) / f64::from(decoded.height());
    assert!(
        (source_ratio - stored_ratio).abs() < 0.01,
        "stored image is {}x{}, source is {SOURCE_WIDTH}x{SOURCE_HEIGHT}",
        decoded.width(),
        decoded.height()
    );

    println!(
        "source {SOURCE_WIDTH}x{SOURCE_HEIGHT} {} bytes -> stored {}x{} {} bytes ({extension})",
        png.len(),
        decoded.width(),
        decoded.height(),
        stored.len()
    );
}

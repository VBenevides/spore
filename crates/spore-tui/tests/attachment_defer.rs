//! Transcript images decode off the drawing thread. This lives in its own test
//! binary because deferring is a process-wide switch.

use spore_tui::{
    attachment_preview::{self, Deferred},
    sections::{Kind, Section, render_with_images_and_theme},
    theme::{ColorMode, Theme},
};
use std::time::{Duration, Instant};

fn wait_for_decode() {
    let limit = Instant::now() + Duration::from_secs(10);
    // The deadline stays set until the client has taken the finished flag.
    while attachment_preview::decode_deadline().is_some() {
        attachment_preview::take_finished();
        assert!(Instant::now() < limit, "the worker did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_deferred_image_reserves_its_rows_and_then_appears() {
    let directory = tempfile::tempdir().unwrap();
    image::RgbaImage::from_pixel(300, 200, image::Rgba([200, 10, 10, 255]))
        .save(directory.path().join("shot.png"))
        .unwrap();
    std::fs::write(directory.path().join("broken.png"), b"not an image").unwrap();
    let section = |label: &str| Section {
        kind: Kind::User,
        text: "look".into(),
        images: vec![label.into()],
    };
    let render = |label: &str, native| {
        render_with_images_and_theme(
            &section(label),
            60,
            true,
            Some(directory.path()),
            None,
            native,
            Theme::new(ColorMode::TrueColor, false),
        )
    };
    attachment_preview::defer_decoding();

    for native in [false, true] {
        let waiting = render("shot.png", native);
        assert!(waiting.pending_images);
        assert!(waiting.attachments.is_empty());
        wait_for_decode();
        let shown = render("shot.png", native);
        assert!(!shown.pending_images);
        assert_eq!(shown.attachments.len(), usize::from(native));
        // The picture takes the rows that were reserved, so nothing jumps.
        assert_eq!(shown.lines.len(), waiting.lines.len());
    }

    // A file with no readable header is a label at once.
    assert!(matches!(
        attachment_preview::native_or_defer(directory.path(), None, "broken.png", 24, 4),
        Deferred::Ready(None)
    ));
    assert!(!render("broken.png", false).pending_images);
}

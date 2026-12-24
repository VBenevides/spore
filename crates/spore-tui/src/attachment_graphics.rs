//! Multiple native Kitty placements for transcript attachments.
//!
//! Images are keyed by attachment label. Re-showing the same pixels at the
//! same cells writes nothing; moving a placement deletes only that placement;
//! changing pixels deletes and re-uploads the image data.
//! Protocol: https://sw.kovidgoyal.net/kitty/graphics-protocol/
use crate::graphics::{place_image, render_placeholders, write_command};
use base64::{Engine, engine::general_purpose::STANDARD};
use ratatui::{buffer::Buffer, layout::Rect};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    io::{self, IsTerminal, Write},
};

/// Attachment ids start above the greeting image's `0x53500000` range.
const ID_BASE: u32 = 0x5351_0000;
/// Kitty accepts at most 4096 bytes of base64 payload per transmission.
const CHUNK_BYTES: usize = 4096;

#[derive(Clone, Debug)]
pub struct NativeImage {
    /// Stable attachment label. The same key identifies the same placement.
    pub key: String,
    /// Placement rectangle in terminal cells.
    pub area: Rect,
    /// Uploaded pixel width.
    pub width: u32,
    /// Uploaded pixel height.
    pub height: u32,
    /// Tightly packed RGBA8 pixels, `width * height * 4` bytes.
    pub rgba: std::sync::Arc<[u8]>,
}

struct Placement {
    key: String,
    id: u32,
    area: Rect,
    width: u32,
    height: u32,
    digest: u64,
    /// The pixels that `digest` was made from.
    rgba: std::sync::Arc<[u8]>,
    uploaded: bool,
    uploading: bool,
    placed: bool,
    placeholders: bool,
}

pub struct AttachmentGraphics {
    enabled: bool,
    placeholders: bool,
    next_id: u32,
    placements: Vec<Placement>,
}

/// Bring one placement in line with its image. Returns whether it wrote.
fn reconcile(
    output: &mut impl Write,
    placement: &mut Placement,
    image: &NativeImage,
) -> io::Result<bool> {
    // Each frame asks for the same buffer again. Hash only a new one.
    let digest = if std::sync::Arc::ptr_eq(&placement.rgba, &image.rgba) {
        placement.digest
    } else {
        fingerprint(image)
    };
    placement.rgba = image.rgba.clone();
    // A partial upload from a failed write must be restarted, not placed as if
    // its data were complete.
    let changed = !placement.uploaded
        || placement.digest != digest
        || placement.width != image.width
        || placement.height != image.height
        || placement.uploading;
    placement.digest = digest;
    if changed {
        remove_image(output, placement)?;
        placement.width = image.width;
        placement.height = image.height;
        upload(output, placement, &image.rgba)?;
        place(output, placement, image.area)?;
        return Ok(true);
    }
    if placement.area != image.area {
        remove_placement(output, placement)?;
        place(output, placement, image.area)?;
        return Ok(true);
    }
    if !placement.placed {
        place(output, placement, image.area)?;
        return Ok(true);
    }
    Ok(false)
}

impl AttachmentGraphics {
    pub fn new(enabled: bool) -> Self {
        Self::with_placeholders(enabled, std::env::var_os("TMUX").is_some())
    }

    /// Build with an explicit tmux decision. Tests use it so the ambient
    /// `TMUX` value cannot change their expected bytes.
    pub fn with_placeholders(enabled: bool, placeholders: bool) -> Self {
        Self {
            enabled,
            placeholders,
            next_id: ID_BASE,
            placements: Vec::new(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Upload virtual placements before the terminal diff, and put their
    /// placeholders in Ratatui's buffer so normal redraws own every image cell.
    pub fn prepare_frame(
        &mut self,
        output: &mut impl Write,
        buffer: &mut Buffer,
        images: &[NativeImage],
    ) -> io::Result<()> {
        if self.placeholders {
            self.show(output, images)?;
            for placement in &self.placements {
                if placement.placed {
                    render_placeholders(buffer, placement.area, placement.id);
                }
            }
        }
        Ok(())
    }

    /// Track a new image. Placeholder images share the outer terminal across
    /// tmux panes, so they must not reuse the fixed attachment range in each
    /// process.
    fn add_placement(&mut self, image: &NativeImage) {
        let id = if self.placeholders {
            placeholder_id(&image.key, std::process::id())
        } else {
            self.next_id
        };
        self.placements.push(Placement {
            key: image.key.clone(),
            id,
            area: image.area,
            width: image.width,
            height: image.height,
            digest: fingerprint(image),
            rgba: image.rgba.clone(),
            uploaded: false,
            uploading: false,
            placed: false,
            placeholders: self.placeholders,
        });
        self.next_id = self.next_id.saturating_add(1);
    }

    /// Reconcile the requested images with the placements on screen. Output is
    /// written once per changed placement and flushed only when something was
    /// written.
    pub fn show(&mut self, output: &mut impl Write, images: &[NativeImage]) -> io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let mut seen = vec![false; self.placements.len()];
        let mut wrote = false;
        for image in images {
            if !usable(image)
                || (self.placeholders && (image.area.width > 96 || image.area.height > 96))
            {
                continue;
            }
            let index = match self
                .placements
                .iter()
                .position(|placement| placement.key == image.key)
            {
                // A duplicate key is ignored after the first occurrence.
                Some(index) if seen[index] => continue,
                Some(index) => index,
                None => {
                    self.add_placement(image);
                    seen.push(false);
                    self.placements.len() - 1
                }
            };
            seen[index] = true;
            wrote |= reconcile(output, &mut self.placements[index], image)?;
        }
        // Drop placements whose keys are no longer requested. On a write
        // failure, keep the placement so the next frame or clear can retry.
        let mut index = 0;
        while index < self.placements.len() {
            if seen[index] {
                index += 1;
                continue;
            }
            let mut placement = self.placements.remove(index);
            seen.remove(index);
            match remove_image(output, &mut placement) {
                Ok(removed) => wrote |= removed,
                Err(error) => {
                    self.placements.insert(index, placement);
                    return Err(error);
                }
            }
        }
        if wrote {
            output.flush()?;
        }
        Ok(())
    }

    /// Delete every placement and uploaded image. A failed write leaves the
    /// remaining placements in place so the caller can retry.
    pub fn clear(&mut self, output: &mut impl Write) -> io::Result<()> {
        let mut wrote = false;
        while !self.placements.is_empty() {
            let mut placement = self.placements.remove(0);
            match remove_image(output, &mut placement) {
                Ok(removed) => wrote |= removed,
                Err(error) => {
                    self.placements.insert(0, placement);
                    return Err(error);
                }
            }
        }
        self.next_id = ID_BASE;
        if wrote {
            output.flush()?;
        }
        Ok(())
    }

    /// A terminal resize discards Kitty placements and uploads, so the next
    /// frame must transmit the image again.
    pub fn invalidate(&mut self, output: &mut impl Write) -> io::Result<()> {
        self.clear(output)
    }
}

impl Drop for AttachmentGraphics {
    fn drop(&mut self) {
        // Never emit terminal escapes into a pipe or a test capture.
        if io::stdout().is_terminal() {
            let _ = self.clear(&mut io::stdout());
        }
    }
}

fn usable(image: &NativeImage) -> bool {
    if image.width == 0 || image.height == 0 || image.area.width == 0 || image.area.height == 0 {
        return false;
    }
    u64::from(image.width)
        .checked_mul(u64::from(image.height))
        .and_then(|pixels| pixels.checked_mul(4))
        .is_some_and(|bytes| bytes == image.rgba.len() as u64)
}

fn placeholder_id(key: &str, pid: u32) -> u32 {
    let mut hasher = DefaultHasher::new();
    pid.hash(&mut hasher);
    key.hash(&mut hasher);
    0x5400_0000 | (hasher.finish() as u32 & 0x00ff_ffff)
}

fn fingerprint(image: &NativeImage) -> u64 {
    let mut hasher = DefaultHasher::new();
    image.width.hash(&mut hasher);
    image.height.hash(&mut hasher);
    image.rgba.hash(&mut hasher);
    hasher.finish()
}

fn upload(output: &mut impl Write, placement: &mut Placement, rgba: &[u8]) -> io::Result<()> {
    if rgba.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an attachment image needs RGBA pixels",
        ));
    }
    // Set this before the first write so cleanup also covers partial
    // transmissions.
    placement.uploaded = true;
    placement.uploading = true;
    let encoded = STANDARD.encode(rgba);
    let chunks = encoded.as_bytes().chunks(CHUNK_BYTES);
    let count = chunks.len();
    for (index, chunk) in chunks.enumerate() {
        let more = u8::from(index + 1 < count);
        let payload = std::str::from_utf8(chunk).expect("base64 is ASCII");
        if index == 0 {
            write_command(
                output,
                placement.placeholders,
                format_args!(
                    "\x1b_Ga=t,f=32,s={},v={},i={},q=2,m={more};{payload}\x1b\\",
                    placement.width, placement.height, placement.id
                ),
            )?;
        } else {
            write_command(
                output,
                placement.placeholders,
                format_args!("\x1b_Gq=2,m={more};{payload}\x1b\\"),
            )?;
        }
    }
    placement.uploading = false;
    Ok(())
}

fn place(output: &mut impl Write, placement: &mut Placement, area: Rect) -> io::Result<()> {
    place_image(output, placement.id, area, placement.placeholders)?;
    placement.area = area;
    placement.placed = true;
    Ok(())
}

/// Delete only the placement, keeping the uploaded image data.
fn remove_placement(output: &mut impl Write, placement: &mut Placement) -> io::Result<bool> {
    if !placement.placed {
        return Ok(false);
    }
    write_command(
        output,
        placement.placeholders,
        format_args!("\x1b_Ga=d,d=i,i={},q=2\x1b\\", placement.id),
    )?;
    placement.placed = false;
    Ok(true)
}

/// Delete the placement and the uploaded image data, ending a partial upload
/// first.
fn remove_image(output: &mut impl Write, placement: &mut Placement) -> io::Result<bool> {
    let mut wrote = false;
    if placement.uploading {
        write_command(
            output,
            placement.placeholders,
            format_args!("\x1b\\\x1b_Gm=0,q=2;\x1b\\"),
        )?;
        placement.uploading = false;
        wrote = true;
    }
    if placement.uploaded {
        write_command(
            output,
            placement.placeholders,
            format_args!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", placement.id),
        )?;
        placement.uploaded = false;
        placement.placed = false;
        wrote = true;
    } else if placement.placed {
        wrote |= remove_placement(output, placement)?;
    }
    Ok(wrote)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(key: &str, area: Rect, seed: u8) -> NativeImage {
        NativeImage {
            key: key.into(),
            area,
            width: 2,
            height: 2,
            rgba: vec![seed; 2 * 2 * 4].into(),
        }
    }

    #[test]
    fn tmux_previews_use_virtual_placements_with_stable_cell_ids() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, true);
        let mut image = sample("preview", Rect::new(2, 3, 4, 2), 1);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 10));
        let mut out = Vec::new();
        graphics
            .prepare_frame(&mut out, &mut buffer, std::slice::from_ref(&image))
            .unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("c=4,r=2,C=1,q=2,U=1"));
        assert!(!text.contains("\x1b["));
        let id = graphics.placements[0].id;
        assert_eq!(id, placeholder_id("preview", std::process::id()));
        assert_eq!(buffer[(2, 3)].symbol(), "\u{10eeee}\u{305}\u{305}\u{6ec}");
        assert_eq!(
            buffer[(2, 3)].fg,
            ratatui::style::Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8)
        );
        out.clear();
        let mut next = Buffer::empty(buffer.area);
        graphics
            .prepare_frame(&mut out, &mut next, std::slice::from_ref(&image))
            .unwrap();
        assert_eq!(next, buffer);
        assert!(out.is_empty());
        image.area.x = 8;
        next.reset();
        graphics
            .prepare_frame(&mut out, &mut next, std::slice::from_ref(&image))
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&out).contains("a=t"),
            "moving does not upload again"
        );
        assert_eq!(graphics.placements[0].id, id);
        assert_eq!(next[(2, 3)].symbol(), " ");
        assert_eq!(next[(8, 3)], buffer[(2, 3)]);
        out.clear();
        next.reset();
        graphics.prepare_frame(&mut out, &mut next, &[]).unwrap();
        assert!(graphics.placements.is_empty());
        assert!(String::from_utf8_lossy(&out).contains("a=d,d=I"));
        assert!(next.content.iter().all(|cell| cell.symbol() == " "));
    }

    #[test]
    fn placeholder_attachment_ids_are_namespaced_by_process_and_key() {
        assert_eq!(placeholder_id("image", 123), placeholder_id("image", 123));
        assert_ne!(placeholder_id("image", 123), placeholder_id("image", 124));
        assert_ne!(placeholder_id("image", 123), placeholder_id("other", 123));
        assert_eq!(placeholder_id("image", 123) >> 24, 0x54);
    }

    #[test]
    fn uploads_in_chunks_and_places_at_the_area() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        assert!(graphics.enabled());
        let image = NativeImage {
            key: "shot".into(),
            area: Rect::new(2, 3, 8, 4),
            width: 64,
            height: 64,
            rgba: (0..64 * 64 * 4).map(|value| value as u8).collect(),
        };
        let mut out = Vec::new();
        graphics
            .show(&mut out, std::slice::from_ref(&image))
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        let id = ID_BASE;
        assert!(text.contains(&format!("a=t,f=32,s=64,v=64,i={id},q=2,m=1;")));
        assert!(text.contains(&format!("a=p,i={id},p=1,c=8,r=4,C=1,q=2")));
        assert!(text.contains("\x1b7"), "placement saves the cursor");
        assert!(text.contains("\x1b[4;3H"), "placement moves to the area");
        assert!(text.contains("\x1b8"), "placement restores the cursor");

        let mut encoded = Vec::new();
        let mut chunks = 0;
        for part in text.split("\x1b_G").skip(1) {
            let command = part.split("\x1b\\").next().unwrap();
            let Some((header, data)) = command.split_once(';') else {
                continue;
            };
            assert!(header.contains("q=2"));
            assert!(data.len() <= CHUNK_BYTES);
            assert_eq!(data.len() % 4, 0);
            encoded.extend_from_slice(data.as_bytes());
            chunks += 1;
        }
        assert!(chunks > 1, "a large payload uses continuation chunks");
        assert_eq!(
            STANDARD.decode(encoded).unwrap().as_slice(),
            image.rgba.as_ref()
        );
    }

    #[test]
    fn unchanged_placement_is_a_no_op() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        let image = sample("a", Rect::new(2, 3, 4, 2), 1);
        let mut out = Vec::new();
        graphics
            .show(&mut out, std::slice::from_ref(&image))
            .unwrap();
        let first = out.len();
        assert!(first > 0);
        graphics.show(&mut out, &[image]).unwrap();
        assert_eq!(out.len(), first, "unchanged key and area write nothing");
    }

    #[test]
    fn moving_an_area_replaces_only_the_placement() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        let image = sample("a", Rect::new(2, 3, 4, 2), 1);
        let mut out = Vec::new();
        graphics
            .show(&mut out, std::slice::from_ref(&image))
            .unwrap();
        out.clear();
        graphics
            .show(
                &mut out,
                &[NativeImage {
                    area: Rect::new(9, 6, 4, 2),
                    ..image
                }],
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(&format!("a=d,d=i,i={}", ID_BASE)));
        assert!(text.contains(&format!("a=p,i={}", ID_BASE)));
        assert!(!text.contains("a=t"), "moving an area does not re-upload");
    }

    #[test]
    fn changed_image_deletes_and_reuploads() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        let image = sample("a", Rect::new(2, 3, 4, 2), 1);
        let mut out = Vec::new();
        graphics
            .show(&mut out, std::slice::from_ref(&image))
            .unwrap();
        out.clear();
        graphics
            .show(&mut out, &[sample("a", image.area, 2)])
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(&format!("a=d,d=I,i={}", ID_BASE)));
        assert!(text.contains(&format!("a=t,f=32,s=2,v=2,i={}", ID_BASE)));
        assert!(text.contains(&format!("a=p,i={}", ID_BASE)));
    }

    #[test]
    fn removal_deletes_only_the_missing_key() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        let first = sample("a", Rect::new(0, 0, 4, 2), 1);
        let second = sample("b", Rect::new(4, 0, 4, 2), 2);
        let mut out = Vec::new();
        graphics.show(&mut out, &[first, second.clone()]).unwrap();
        out.clear();
        graphics.show(&mut out, &[second]).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains(&format!("a=d,d=I,i={}", ID_BASE)));
        assert!(!text.contains("a=t"), "the remaining image stays uploaded");
        assert!(!text.contains(&format!("i={}", ID_BASE + 1)));
        out.clear();
        graphics.show(&mut out, &[]).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains(&format!("a=d,d=I,i={}", ID_BASE + 1)));
        out.clear();
        graphics.show(&mut out, &[]).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn clear_removes_every_placement_once() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        let mut out = Vec::new();
        graphics
            .show(
                &mut out,
                &[
                    sample("a", Rect::new(0, 0, 4, 2), 1),
                    sample("b", Rect::new(4, 0, 4, 2), 2),
                ],
            )
            .unwrap();
        out.clear();
        graphics.clear(&mut out).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert_eq!(text.matches("a=d,d=I").count(), 2);
        out.clear();
        graphics.clear(&mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn invalidation_forces_a_fresh_upload() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        let image = sample("a", Rect::new(2, 3, 4, 2), 1);
        let mut out = Vec::new();
        graphics
            .show(&mut out, std::slice::from_ref(&image))
            .unwrap();
        out.clear();
        graphics.invalidate(&mut out).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("a=d,d=I"));
        out.clear();
        graphics.show(&mut out, &[image]).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("a=t"));
        assert!(text.contains("a=p"));
    }

    #[test]
    fn disabled_graphics_write_nothing() {
        let mut graphics = AttachmentGraphics::with_placeholders(false, false);
        assert!(!graphics.enabled());
        let mut out = Vec::new();
        graphics
            .show(&mut out, &[sample("a", Rect::new(0, 0, 4, 2), 1)])
            .unwrap();
        graphics.show(&mut out, &[]).unwrap();
        graphics.clear(&mut out).unwrap();
        graphics.invalidate(&mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn attachment_ids_start_after_the_greeting_range() {
        let mut graphics = AttachmentGraphics::with_placeholders(true, false);
        let mut out = Vec::new();
        graphics
            .show(
                &mut out,
                &[
                    sample("a", Rect::new(0, 0, 4, 2), 1),
                    sample("b", Rect::new(4, 0, 4, 2), 2),
                ],
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(&format!("i={}", ID_BASE,)));
        assert!(text.contains(&format!("i={}", ID_BASE + 1)));
        for id in [ID_BASE, ID_BASE + 1] {
            assert_ne!(id >> 16, 0x5350, "greeting ids live in 0x5350xxxx");
        }
    }
}

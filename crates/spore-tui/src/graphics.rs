//! Native greeting images. Only bundled RGBA bytes enter the graphics protocol.
//! Protocol: https://sw.kovidgoyal.net/kitty/graphics-protocol/
use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{MoveTo, RestorePosition, SavePosition},
    queue,
};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier},
};
use std::io::{self, IsTerminal, Write};

const PIXELS: &[u8; 144 * 140 * 4] = include_bytes!("../data/greeting-kitty.rgba");

/// Inside tmux, require Kitty hints and confirmed passthrough. Ghostty's
/// cursor-positioned native path remains available only outside multiplexers.
pub fn compatible(term: &str, program: &str, tmux_passthrough: bool, kitty: bool) -> bool {
    let kitty = kitty || term == "xterm-kitty" || program.eq_ignore_ascii_case("kitty");
    term != "dumb"
        && if tmux_passthrough {
            kitty
        } else {
            !term.starts_with("screen")
                && !term.starts_with("tmux")
                && (kitty || term == "xterm-ghostty" || program.eq_ignore_ascii_case("ghostty"))
        }
}
pub fn detected() -> bool {
    let tmux = std::env::var_os("TMUX").is_some();
    if std::env::var_os("STY").is_some() || (tmux && !tmux_passthrough_enabled()) {
        return false;
    }
    compatible(
        &std::env::var("TERM").unwrap_or_default(),
        &std::env::var("TERM_PROGRAM").unwrap_or_default(),
        tmux,
        std::env::var_os("KITTY_WINDOW_ID").is_some() || std::env::var_os("KITTY_PID").is_some(),
    )
}

fn tmux_passthrough_enabled() -> bool {
    std::process::Command::new("tmux")
        .args(["show-options", "-A", "-p", "-v", "allow-passthrough"])
        .output()
        .is_ok_and(|output| {
            output.status.success() && matches!(output.stdout.trim_ascii(), b"on" | b"all")
        })
}

// First 96 entries from Kitty's rowcolumn-diacritics.txt. This covers our
// bounded previews (at most 96 columns) and the 0x53/0x54 image-id high bytes.
const DIACRITICS: [char; 96] = [
    '\u{305}', '\u{30d}', '\u{30e}', '\u{310}', '\u{312}', '\u{33d}', '\u{33e}', '\u{33f}',
    '\u{346}', '\u{34a}', '\u{34b}', '\u{34c}', '\u{350}', '\u{351}', '\u{352}', '\u{357}',
    '\u{35b}', '\u{363}', '\u{364}', '\u{365}', '\u{366}', '\u{367}', '\u{368}', '\u{369}',
    '\u{36a}', '\u{36b}', '\u{36c}', '\u{36d}', '\u{36e}', '\u{36f}', '\u{483}', '\u{484}',
    '\u{485}', '\u{486}', '\u{487}', '\u{592}', '\u{593}', '\u{594}', '\u{595}', '\u{597}',
    '\u{598}', '\u{599}', '\u{59c}', '\u{59d}', '\u{59e}', '\u{59f}', '\u{5a0}', '\u{5a1}',
    '\u{5a8}', '\u{5a9}', '\u{5ab}', '\u{5ac}', '\u{5af}', '\u{5c4}', '\u{610}', '\u{611}',
    '\u{612}', '\u{613}', '\u{614}', '\u{615}', '\u{616}', '\u{617}', '\u{657}', '\u{658}',
    '\u{659}', '\u{65a}', '\u{65b}', '\u{65d}', '\u{65e}', '\u{6d6}', '\u{6d7}', '\u{6d8}',
    '\u{6d9}', '\u{6da}', '\u{6db}', '\u{6dc}', '\u{6df}', '\u{6e0}', '\u{6e1}', '\u{6e2}',
    '\u{6e4}', '\u{6e7}', '\u{6e8}', '\u{6eb}', '\u{6ec}', '\u{730}', '\u{732}', '\u{733}',
    '\u{735}', '\u{736}', '\u{73a}', '\u{73d}', '\u{73f}', '\u{740}', '\u{741}', '\u{743}',
];

/// Placeholder text must travel through tmux normally, never via passthrough.
/// Ratatui owns these cells so its diff, overlays and cleanup track the image.
pub(crate) fn render_placeholders(buffer: &mut Buffer, area: Rect, id: u32) {
    let high = DIACRITICS[(id >> 24) as usize];
    let visible = area.intersection(buffer.area);
    for y in visible.y..visible.bottom() {
        for x in visible.x..visible.right() {
            let symbol = format!(
                "\u{10eeee}{}{}{high}",
                DIACRITICS[(y - area.y) as usize],
                DIACRITICS[(x - area.x) as usize]
            );
            let cell = &mut buffer[(x, y)];
            cell.set_symbol(&symbol);
            cell.fg = Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8);
            cell.modifier = Modifier::empty();
            cell.underline_color = Color::Reset;
        }
    }
}

pub(crate) fn place_image(
    output: &mut impl Write,
    id: u32,
    area: Rect,
    placeholders: bool,
) -> io::Result<()> {
    if placeholders {
        // Virtual placements have no cursor position. Only the text cells
        // determine where they appear, including when tmux moves a pane.
        write_command(
            output,
            placeholders,
            format_args!(
                "\x1b_Ga=p,i={id},p=1,c={},r={},C=1,q=2,U=1\x1b\\",
                area.width, area.height
            ),
        )
    } else {
        queue!(output, SavePosition, MoveTo(area.x, area.y))?;
        write_command(
            output,
            placeholders,
            format_args!(
                "\x1b_Ga=p,i={id},p=1,c={},r={},C=1,q=2\x1b\\",
                area.width, area.height
            ),
        )?;
        queue!(output, RestorePosition)
    }
}
/// Send a complete Kitty command, escaping it for tmux when necessary.
pub(crate) fn write_command(
    output: &mut impl Write,
    tmux: bool,
    command: std::fmt::Arguments<'_>,
) -> io::Result<()> {
    write_command_with_tmux(output, command, tmux)
}

fn write_command_with_tmux(
    output: &mut impl Write,
    command: std::fmt::Arguments<'_>,
    tmux: bool,
) -> io::Result<()> {
    if tmux {
        write!(
            output,
            "\x1bPtmux;{}\x1b\\",
            command.to_string().replace('\x1b', "\x1b\x1b")
        )
    } else {
        output.write_fmt(command)
    }
}

pub struct Graphics {
    enabled: bool,
    placeholders: bool,
    id: u32,
    uploaded: bool,
    uploading: bool,
    visible: bool,
    /// Last placed rectangle. Re-placing the same image at the same cells on
    /// every keystroke makes Kitty terminals flicker.
    area: Option<Rect>,
}
impl Graphics {
    pub fn new(enabled: bool) -> Self {
        Self::with_placeholders(enabled, std::env::var_os("TMUX").is_some())
    }

    /// Build with an explicit tmux decision. Tests use it so the ambient
    /// `TMUX` value cannot change their expected bytes.
    pub fn with_placeholders(enabled: bool, placeholders: bool) -> Self {
        Self {
            enabled,
            placeholders,
            id: 0x53500000 | (std::process::id() & 0xffff),
            uploaded: false,
            uploading: false,
            visible: false,
            area: None,
        }
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// Upload the virtual placement before Ratatui emits its placeholder cells.
    /// Outside tmux the existing post-frame, cursor-positioned path is used.
    pub fn prepare_frame(
        &mut self,
        output: &mut impl Write,
        buffer: &mut Buffer,
        area: Option<Rect>,
    ) -> io::Result<()> {
        if self.placeholders {
            self.show(output, area)?;
            if let Some(area) = self.area.filter(|_| self.visible) {
                render_placeholders(buffer, area, self.id);
            }
        } else if self.area != area {
            // Hide only when the layout removes or moves the logo, before the
            // text diff paints over it. Menus can keep the same greeting.
            self.hide(output)?;
        }
        Ok(())
    }
    /// True while a placement is on screen.
    pub fn visible(&self) -> bool {
        self.visible
    }
    /// Remove the placement before Ratatui paints an overlay or a resized screen.
    pub fn hide(&mut self, output: &mut impl Write) -> io::Result<()> {
        if self.visible {
            write_command(
                output,
                self.placeholders,
                format_args!("\x1b_Ga=d,d=i,i={},q=2\x1b\\", self.id),
            )?;
            output.flush()?;
            self.visible = false;
        }
        self.area = None;
        Ok(())
    }
    /// Terminal resizes discard the placement and uploaded image so the next frame re-uploads.
    pub fn invalidate(&mut self, output: &mut impl Write) -> io::Result<()> {
        self.clear(output)
    }
    pub fn show(&mut self, output: &mut impl Write, area: Option<Rect>) -> io::Result<()> {
        let Some(area) = area.filter(|r| self.enabled && r.width == 16 && r.height == 8) else {
            return self.hide(output);
        };
        if self.visible && self.area == Some(area) {
            // The placement is independent of the text layer. Rewriting it on
            // every composer keystroke is what makes the icon flicker.
            return Ok(());
        }
        if self.visible {
            self.hide(output)?;
        }
        if !self.uploaded {
            // Set this before the first write so cleanup also covers partial transmissions.
            self.uploaded = true;
            self.uploading = true;
            let encoded = STANDARD.encode(PIXELS);
            let chunks = encoded.as_bytes().chunks(4096);
            let count = chunks.len();
            for (index, chunk) in chunks.enumerate() {
                let more = u8::from(index + 1 < count);
                let payload = std::str::from_utf8(chunk).expect("base64 is ASCII");
                if index == 0 {
                    write_command(
                        output,
                        self.placeholders,
                        format_args!(
                            "\x1b_Ga=t,f=32,s=144,v=140,i={},q=2,m={more};{payload}\x1b\\",
                            self.id
                        ),
                    )?;
                } else {
                    write_command(
                        output,
                        self.placeholders,
                        format_args!("\x1b_Gq=2,m={more};{payload}\x1b\\"),
                    )?;
                }
            }
            self.uploading = false;
        }
        self.visible = true;
        self.area = Some(area);
        place_image(output, self.id, area, self.placeholders)?;
        output.flush()
    }
    pub fn clear(&mut self, output: &mut impl Write) -> io::Result<()> {
        if self.uploaded {
            // An empty final chunk ends a possibly interrupted upload before deletion.
            if self.uploading {
                write_command(
                    output,
                    self.placeholders,
                    format_args!("\x1b\\\x1b_Gm=0,q=2;\x1b\\"),
                )?;
            }
            write_command(
                output,
                self.placeholders,
                format_args!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", self.id),
            )?;
            output.flush()?;
            self.uploaded = false;
            self.uploading = false;
            self.visible = false;
            self.area = None;
        }
        Ok(())
    }
}
impl Drop for Graphics {
    fn drop(&mut self) {
        // Never emit terminal escapes into a pipe or a test capture.
        if io::stdout().is_terminal() {
            let _ = self.clear(&mut io::stdout());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmux_commands_escape_every_escape_and_keep_chunks_separate() {
        let mut output = Vec::new();
        for command in ["\x1b_Ga=t,m=1;AAAA\x1b\\", "\x1b_Gm=0;BBBB\x1b\\"] {
            write_command_with_tmux(&mut output, format_args!("{command}"), true).unwrap();
        }
        assert_eq!(output, b"\x1bPtmux;\x1b\x1b_Ga=t,m=1;AAAA\x1b\x1b\\\x1b\\\x1bPtmux;\x1b\x1b_Gm=0;BBBB\x1b\x1b\\\x1b\\");
        output.clear();
        write_command_with_tmux(&mut output, format_args!("\x1b_Ga=d\x1b\\"), false).unwrap();
        assert_eq!(output, b"\x1b_Ga=d\x1b\\");
    }

    #[test]
    fn placeholders_encode_every_coordinate_and_all_image_id_bits() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 100, 12));
        render_placeholders(&mut buffer, Rect::new(2, 3, 96, 8), 0x5350_1234);
        assert_eq!(buffer[(2, 3)].symbol(), "\u{10eeee}\u{305}\u{305}\u{6eb}");
        assert_eq!(buffer[(3, 4)].symbol(), "\u{10eeee}\u{30d}\u{30d}\u{6eb}");
        assert_eq!(buffer[(97, 10)].symbol(), "\u{10eeee}\u{33f}\u{743}\u{6eb}");
        assert_eq!(buffer[(97, 10)].fg, Color::Rgb(0x50, 0x12, 0x34));
        assert_eq!(buffer[(1, 3)].symbol(), " ");
        assert_eq!(buffer[(98, 3)].symbol(), " ");
        // Clipping preserves source coordinates rather than restarting at zero.
        let mut clipped = Buffer::empty(Rect::new(3, 4, 1, 1));
        render_placeholders(&mut clipped, Rect::new(2, 3, 16, 8), 0x5350_1234);
        assert_eq!(clipped[(3, 4)], buffer[(3, 4)]);
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(clipped[(3, 4)].symbol()),
            1
        );
    }

    #[test]
    fn tmux_greeting_uses_virtual_placement_and_buffer_owned_cells() {
        let mut graphics = Graphics::with_placeholders(true, false);
        graphics.placeholders = true;
        let area = Rect::new(2, 3, 16, 8);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 15));
        let mut out = Vec::new();
        graphics
            .prepare_frame(&mut out, &mut buffer, Some(area))
            .unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("a=t,f=32,s=144,v=140"));
        assert!(text.contains("c=16,r=8,C=1,q=2,U=1"));
        assert!(!text.contains("\x1b7"));
        assert!(
            !text.contains("\x1b["),
            "virtual placement never moves the cursor"
        );
        assert!(
            !text.contains('\u{10eeee}'),
            "placeholder text must not bypass tmux"
        );
        assert_eq!(
            buffer
                .content
                .iter()
                .filter(|c| c.symbol().starts_with('\u{10eeee}'))
                .count(),
            128
        );
        out.clear();
        let mut next = Buffer::empty(buffer.area);
        graphics
            .prepare_frame(&mut out, &mut next, Some(area))
            .unwrap();
        assert!(out.is_empty(), "typing does not upload or place again");
        assert_eq!(next, buffer);
        out.clear();
        let mut hidden = Buffer::empty(buffer.area);
        graphics.prepare_frame(&mut out, &mut hidden, None).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("a=d,d=i"));
        assert_eq!(
            buffer.diff(&hidden).len(),
            128,
            "the normal diff erases the image cells"
        );
        out.clear();
        graphics.invalidate(&mut out).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("a=d,d=I"));
        out.clear();
        graphics
            .prepare_frame(&mut out, &mut hidden, Some(area))
            .unwrap();
        assert!(String::from_utf8_lossy(&out).contains("a=t,f=32"));
        graphics.clear(&mut out).unwrap();
    }

    #[test]
    fn disabled_tmux_greeting_does_not_stamp_placeholders() {
        let mut graphics = Graphics::with_placeholders(false, false);
        graphics.placeholders = true;
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 10));
        let original = buffer.clone();
        let mut out = Vec::new();
        graphics
            .prepare_frame(&mut out, &mut buffer, Some(Rect::new(0, 0, 16, 8)))
            .unwrap();
        assert_eq!(buffer, original);
        assert!(out.is_empty());
    }

    #[test]
    fn unchanged_placement_is_not_rewritten_on_every_frame() {
        let mut graphics = Graphics::with_placeholders(true, false);
        let area = Rect::new(2, 3, 16, 8);
        let mut output = Vec::new();
        graphics.show(&mut output, Some(area)).unwrap();
        assert!(graphics.visible());
        let first = output.len();
        assert!(first > 0);
        graphics.show(&mut output, Some(area)).unwrap();
        assert_eq!(output.len(), first, "an unchanged placement is a no-op");
        let mut hidden = Vec::new();
        graphics.show(&mut hidden, None).unwrap();
        assert!(!graphics.visible());
        assert!(
            String::from_utf8_lossy(&hidden).contains("a=d,d=i"),
            "leaving chat hides the placement once"
        );
        graphics.show(&mut hidden, Some(area)).unwrap();
        assert!(graphics.visible());
        let before = hidden.len();
        graphics
            .show(&mut hidden, Some(Rect::new(4, 3, 16, 8)))
            .unwrap();
        assert!(hidden.len() > before, "moving the image re-places it");
    }

    #[test]
    fn disabled_graphics_write_nothing_and_stay_hidden() {
        let mut graphics = Graphics::with_placeholders(false, false);
        let mut output = Vec::new();
        graphics
            .show(&mut output, Some(Rect::new(0, 0, 16, 8)))
            .unwrap();
        assert!(output.is_empty());
        assert!(!graphics.visible());
    }
}

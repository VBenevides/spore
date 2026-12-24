//! Shared Spore palette, selectable themes, and terminal fallbacks.
//!
//! Theme resolution is local and deterministic: environment hints only, with no
//! subprocess or network access. A custom palette may be read from the private
//! state directory, but only known token names and `#RRGGBB` values are accepted.
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    TrueColor,
    Ansi256,
    Ansi16,
    None,
}

/// Selectable palette name. `colors` remains the master switch; this name only
/// chooses which palette is used when color output is enabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeName {
    #[default]
    Dark,
    Light,
    System,
    None,
    Ascii,
    Custom,
}

/// Alias kept for callers that describe the setting as a theme choice.
pub type ThemeChoice = ThemeName;

static ACTIVE_THEME_SET: AtomicBool = AtomicBool::new(false);
static ACTIVE_THEME: AtomicU8 = AtomicU8::new(0);

fn theme_index(theme: ThemeName) -> u8 {
    match theme {
        ThemeName::Dark => 0,
        ThemeName::Light => 1,
        ThemeName::System => 2,
        ThemeName::None => 3,
        ThemeName::Ascii => 4,
        ThemeName::Custom => 5,
    }
}

fn theme_from_index(index: u8) -> ThemeName {
    match index {
        1 => ThemeName::Light,
        2 => ThemeName::System,
        3 => ThemeName::None,
        4 => ThemeName::Ascii,
        5 => ThemeName::Custom,
        _ => ThemeName::Dark,
    }
}

/// Publish the saved Interface theme so every existing `Theme::current` call
/// site resolves through the same preferences path. Explicit environment
/// `SPORE_THEME` still wins.
pub fn set_active_theme(theme: Option<ThemeName>) {
    match theme {
        Some(theme) => {
            ACTIVE_THEME.store(theme_index(theme), Ordering::Relaxed);
            ACTIVE_THEME_SET.store(true, Ordering::Relaxed);
        }
        None => ACTIVE_THEME_SET.store(false, Ordering::Relaxed),
    }
}

fn active_theme() -> Option<ThemeName> {
    ACTIVE_THEME_SET
        .load(Ordering::Relaxed)
        .then(|| theme_from_index(ACTIVE_THEME.load(Ordering::Relaxed)))
}

impl ThemeName {
    pub const ALL: [Self; 6] = [
        Self::Dark,
        Self::Light,
        Self::System,
        Self::None,
        Self::Ascii,
        Self::Custom,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "system" | "auto" => Some(Self::System),
            "none" => Some(Self::None),
            "ascii" => Some(Self::Ascii),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
            Self::None => "none",
            Self::Ascii => "ascii",
            Self::Custom => "custom",
        }
    }

    /// Palettes that intentionally remove color regardless of `interface.colors`.
    pub fn is_colorless(self) -> bool {
        matches!(self, Self::None | Self::Ascii)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Bg,
    Surface,
    SurfaceRaised,
    Border,
    Divider,
    Text,
    TextBright,
    Muted,
    Emerald,
    Mint,
    Teal,
    Cyan,
    SelectedBg,
    Warning,
    Error,
    Disabled,
    Orange,
    Blue,
    Violet,
    Grey,
    Pink,
    UserBlock,
    AssistantBlock,
    ToolBlock,
    SkillBlock,
    ErrorBlock,
    ThinkingBlock,
    TimerBlock,
}
impl Token {
    pub const ALL: [Self; 28] = [
        Self::Bg,
        Self::Surface,
        Self::SurfaceRaised,
        Self::Border,
        Self::Divider,
        Self::Text,
        Self::TextBright,
        Self::Muted,
        Self::Emerald,
        Self::Mint,
        Self::Teal,
        Self::Cyan,
        Self::SelectedBg,
        Self::Warning,
        Self::Error,
        Self::Disabled,
        Self::Orange,
        Self::Blue,
        Self::Violet,
        Self::Grey,
        Self::Pink,
        Self::UserBlock,
        Self::AssistantBlock,
        Self::ToolBlock,
        Self::SkillBlock,
        Self::ErrorBlock,
        Self::ThinkingBlock,
        Self::TimerBlock,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "bg" => Some(Self::Bg),
            "surface" => Some(Self::Surface),
            "surface_raised" => Some(Self::SurfaceRaised),
            "border" => Some(Self::Border),
            "divider" => Some(Self::Divider),
            "text" => Some(Self::Text),
            "text_bright" => Some(Self::TextBright),
            "muted" => Some(Self::Muted),
            "emerald" => Some(Self::Emerald),
            "mint" => Some(Self::Mint),
            "teal" => Some(Self::Teal),
            "cyan" => Some(Self::Cyan),
            "selected_bg" => Some(Self::SelectedBg),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            "disabled" => Some(Self::Disabled),
            "orange" => Some(Self::Orange),
            "blue" => Some(Self::Blue),
            "violet" => Some(Self::Violet),
            "grey" | "gray" => Some(Self::Grey),
            "pink" => Some(Self::Pink),
            "user_block" => Some(Self::UserBlock),
            "assistant_block" => Some(Self::AssistantBlock),
            "tool_block" => Some(Self::ToolBlock),
            "skill_block" => Some(Self::SkillBlock),
            "error_block" => Some(Self::ErrorBlock),
            "thinking_block" => Some(Self::ThinkingBlock),
            "timer_block" => Some(Self::TimerBlock),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bg => "bg",
            Self::Surface => "surface",
            Self::SurfaceRaised => "surface_raised",
            Self::Border => "border",
            Self::Divider => "divider",
            Self::Text => "text",
            Self::TextBright => "text_bright",
            Self::Muted => "muted",
            Self::Emerald => "emerald",
            Self::Mint => "mint",
            Self::Teal => "teal",
            Self::Cyan => "cyan",
            Self::SelectedBg => "selected_bg",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Disabled => "disabled",
            Self::Orange => "orange",
            Self::Blue => "blue",
            Self::Violet => "violet",
            Self::Grey => "grey",
            Self::Pink => "pink",
            Self::UserBlock => "user_block",
            Self::AssistantBlock => "assistant_block",
            Self::ToolBlock => "tool_block",
            Self::SkillBlock => "skill_block",
            Self::ErrorBlock => "error_block",
            Self::ThinkingBlock => "thinking_block",
            Self::TimerBlock => "timer_block",
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Bg => (6, 12, 16),
            Self::Surface => (11, 21, 27),
            Self::SurfaceRaised => (17, 32, 39),
            Self::Border => (40, 71, 77),
            Self::Divider => (34, 54, 63),
            Self::Text => (220, 233, 232),
            Self::TextBright => (230, 242, 241),
            Self::Muted => (115, 141, 149),
            Self::Emerald => (34, 232, 121),
            Self::Mint => (28, 229, 164),
            Self::Teal => (0, 213, 190),
            Self::Cyan => (39, 213, 238),
            Self::SelectedBg => (18, 46, 41),
            Self::Warning => (240, 180, 90),
            Self::Error => (239, 124, 121),
            Self::Disabled => (81, 102, 107),
            Self::Orange => (255, 153, 64),
            Self::Blue => (86, 156, 214),
            Self::Violet => (197, 134, 192),
            Self::Grey => (140, 140, 140),
            Self::Pink => (255, 79, 163),
            Self::UserBlock => (58, 35, 20),
            Self::AssistantBlock => (19, 35, 56),
            Self::ToolBlock => (8, 25, 20),
            Self::SkillBlock => (47, 29, 58),
            Self::ErrorBlock => (56, 27, 27),
            Self::ThinkingBlock => (36, 36, 36),
            Self::TimerBlock => (47, 29, 58),
        }
    }

    fn rgb_light(self) -> (u8, u8, u8) {
        match self {
            Self::Bg => (248, 250, 249),
            Self::Surface => (255, 255, 255),
            Self::SurfaceRaised => (237, 242, 239),
            Self::Border => (198, 210, 205),
            Self::Divider => (222, 230, 226),
            Self::Text => (32, 44, 41),
            Self::TextBright => (8, 20, 17),
            Self::Muted => (92, 108, 103),
            Self::Emerald => (6, 128, 73),
            Self::Mint => (0, 137, 99),
            Self::Teal => (0, 128, 120),
            Self::Cyan => (0, 112, 140),
            Self::SelectedBg => (214, 240, 224),
            Self::Warning => (162, 104, 0),
            Self::Error => (184, 46, 46),
            Self::Disabled => (150, 162, 157),
            Self::Orange => (190, 90, 0),
            Self::Blue => (30, 100, 180),
            Self::Violet => (130, 80, 165),
            Self::Grey => (100, 100, 100),
            Self::Pink => (168, 0, 92),
            Self::UserBlock => (255, 239, 226),
            Self::AssistantBlock => (228, 240, 255),
            Self::ToolBlock => (214, 238, 226),
            Self::SkillBlock => (244, 232, 250),
            Self::ErrorBlock => (255, 232, 232),
            Self::ThinkingBlock => (238, 238, 238),
            Self::TimerBlock => (250, 235, 246),
        }
    }

    fn ansi(self) -> Color {
        match self {
            Self::Bg | Self::Surface | Self::SurfaceRaised | Self::SelectedBg => Color::Black,
            Self::Border | Self::Divider | Self::Disabled => Color::DarkGray,
            Self::Text | Self::Muted => Color::Gray,
            Self::TextBright => Color::White,
            Self::Emerald | Self::Mint => Color::LightGreen,
            Self::Teal | Self::Cyan => Color::LightCyan,
            Self::Warning | Self::Orange => Color::Yellow,
            Self::Error => Color::LightRed,
            Self::Blue => Color::Blue,
            Self::Violet | Self::Pink => Color::Magenta,
            Self::Grey => Color::DarkGray,
            Self::UserBlock
            | Self::AssistantBlock
            | Self::ToolBlock
            | Self::SkillBlock
            | Self::ErrorBlock
            | Self::ThinkingBlock
            | Self::TimerBlock => Color::Black,
        }
    }
}

/// Token overrides loaded from a bounded custom palette file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub light: bool,
    overrides: [Option<(u8, u8, u8)>; Token::ALL.len()],
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            light: false,
            overrides: [None; Token::ALL.len()],
        }
    }
}

impl Palette {
    pub fn light() -> Self {
        Self {
            light: true,
            ..Self::default()
        }
    }

    pub fn color(&self, token: Token) -> (u8, u8, u8) {
        self.overrides[token.index()].unwrap_or_else(|| {
            if self.light {
                token.rgb_light()
            } else {
                token.rgb()
            }
        })
    }

    pub fn set(&mut self, token: Token, color: (u8, u8, u8)) {
        self.overrides[token.index()] = Some(color);
    }

    pub fn overrides(&self) -> usize {
        self.overrides
            .iter()
            .filter(|color| color.is_some())
            .count()
    }
}

/// Largest accepted custom palette file.
pub const MAX_PALETTE_BYTES: u64 = 16 * 1024;
/// File name below the resolved state directory.
pub const CUSTOM_PALETTE_FILE: &str = "theme.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PaletteFile {
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    tokens: BTreeMap<String, String>,
}

/// Resolve the custom palette location with the same state-directory order as
/// composer persistence. Missing environment inputs simply fail closed.
pub fn custom_palette_path() -> Option<PathBuf> {
    crate::persistence::StateSearch::from_environment()
        .resolve()
        .map(|directory| directory.join(CUSTOM_PALETTE_FILE))
}

/// Load a bounded custom palette. Unknown fields, unknown tokens, duplicate
/// semantic spellings, non-hex colors, symlinks, and oversized files are
/// rejected as a whole; callers then fall back to the built-in dark palette.
pub fn load_custom_palette(path: &Path) -> Option<Palette> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_PALETTE_BYTES {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_PALETTE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_PALETTE_BYTES {
        return None;
    }
    let parsed: PaletteFile = serde_json::from_slice(&bytes).ok()?;
    let mut palette = match parsed.base.as_deref().unwrap_or("dark") {
        "dark" => Palette::default(),
        "light" => Palette::light(),
        _ => return None,
    };
    for (name, value) in parsed.tokens {
        let token = Token::parse(&name)?;
        palette.set(token, parse_hex(&value)?);
    }
    Some(palette)
}

fn parse_hex(value: &str) -> Option<(u8, u8, u8)> {
    let value = value.trim();
    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Conservative dark/light decision for the `system` theme.
///
/// `SPORE_THEME` may itself name `light` or `dark`; `SPORE_LIGHT` is an explicit
/// override; `COLORFGBG` follows the common xterm convention where background
/// 7 or 9-15 is light. Anything unknown stays dark.
pub fn system_is_light(
    spore_theme: Option<&str>,
    colorfgbg: Option<&str>,
    spore_light: bool,
) -> bool {
    if let Some(theme) = spore_theme.and_then(ThemeName::parse) {
        match theme {
            ThemeName::Light => return true,
            ThemeName::Dark => return false,
            _ => {}
        }
    }
    if spore_light {
        return true;
    }
    colorfgbg
        .and_then(|value| value.rsplit(';').next())
        .and_then(|value| value.trim().parse::<u16>().ok())
        .is_some_and(|background| background == 7 || (9..=15).contains(&background))
}

/// Pure color-mode decision. `NO_COLOR` disables color even when the interface
/// master switch is enabled; an empty value does not.
fn color_mode(
    colors: bool,
    choice: ThemeName,
    no_color: bool,
    term: &str,
    colorterm: &str,
) -> ColorMode {
    if !colors || choice.is_colorless() || no_color {
        ColorMode::None
    } else if matches!(colorterm, "truecolor" | "24bit") || term.contains("direct") {
        ColorMode::TrueColor
    } else if term.contains("256color") {
        ColorMode::Ansi256
    } else {
        ColorMode::Ansi16
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub mode: ColorMode,
    pub ascii: bool,
    pub light: bool,
    palette: Palette,
}

impl Theme {
    pub fn new(mode: ColorMode, ascii: bool) -> Self {
        Self {
            mode,
            ascii,
            light: false,
            palette: Palette::default(),
        }
    }

    pub fn light(mut self, light: bool) -> Self {
        self.light = light;
        self.palette.light = light;
        self
    }

    /// Apply a validated custom palette while preserving the master switch.
    pub fn with_palette(mut self, palette: Palette) -> Self {
        self.light = palette.light;
        self.palette = palette;
        self
    }

    /// Resolve a selected theme with `colors` as the master enable.
    pub fn from_choice(colors: bool, choice: ThemeName) -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        let colorterm = std::env::var("COLORTERM").unwrap_or_default();
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        let mode = color_mode(colors, choice, no_color, &term, &colorterm);
        let ascii = choice == ThemeName::Ascii
            || term == "dumb"
            || std::env::var_os("SPORE_ASCII").is_some();
        let spore_light = std::env::var_os("SPORE_LIGHT").is_some();
        let colorfgbg = std::env::var("COLORFGBG").ok();
        let spore_theme = std::env::var("SPORE_THEME").ok();
        let palette = if choice == ThemeName::Custom {
            custom_palette_path()
                .as_deref()
                .and_then(load_custom_palette)
                .unwrap_or_default()
        } else {
            Palette::default()
        };
        let light = match choice {
            ThemeName::Light => true,
            ThemeName::Dark => spore_light,
            ThemeName::System => {
                system_is_light(spore_theme.as_deref(), colorfgbg.as_deref(), spore_light)
            }
            ThemeName::None | ThemeName::Ascii => false,
            ThemeName::Custom => palette.light,
        };
        Self {
            mode,
            ascii,
            light,
            palette: Palette {
                light,
                overrides: palette.overrides,
            },
        }
    }

    /// Existing call sites use this compatibility entry point. An explicit
    /// `SPORE_THEME` wins; otherwise the saved Interface theme is used, and the
    /// dark palette remains the default. `SPORE_LIGHT` keeps its legacy meaning
    /// when neither source selects a theme.
    pub fn current(colors: bool) -> Self {
        let raw = std::env::var("SPORE_THEME").ok();
        let env_choice = raw.as_deref().and_then(ThemeName::parse);
        let saved = active_theme();
        let mut choice = env_choice.or(saved).unwrap_or(ThemeName::Dark);
        if raw.is_none() && saved.is_none() && std::env::var_os("SPORE_LIGHT").is_some() {
            choice = ThemeName::Light;
        }
        Self::from_choice(colors, choice)
    }

    pub fn color(self, token: Token) -> Color {
        let (r, g, b) = self.palette.color(token);
        match self.mode {
            ColorMode::None => Color::Reset,
            ColorMode::TrueColor => Color::Rgb(r, g, b),
            ColorMode::Ansi256 => Color::Indexed(nearest256(r, g, b)),
            ColorMode::Ansi16 => token.ansi(),
        }
    }

    pub fn style(self, token: Token) -> Style {
        Style::default().fg(self.color(token))
    }

    pub fn canvas(self) -> Style {
        self.style(Token::Text).bg(self.color(Token::Bg))
    }

    pub fn surface(self) -> Style {
        self.style(Token::Text).bg(self.color(Token::Surface))
    }

    pub fn selected(self) -> Style {
        self.style(Token::Emerald)
            .bg(self.color(Token::SelectedBg))
            .add_modifier(Modifier::BOLD)
    }

    /// Transcript selection needs to stand out on top of every block
    /// background, including the skill and tool surfaces where `SelectedBg`
    /// is nearly invisible.
    pub fn selection(self) -> Style {
        self.style(Token::TextBright)
            .bg(self.color(Token::Blue))
            .add_modifier(Modifier::BOLD)
    }

    pub fn title(self) -> Style {
        self.style(Token::TextBright).add_modifier(Modifier::BOLD)
    }

    pub fn badge(self) -> Style {
        self.style(Token::Muted)
            .bg(self.color(Token::SurfaceRaised))
    }

    pub fn accent(self) -> Style {
        self.style(Token::Emerald).add_modifier(Modifier::BOLD)
    }

    pub fn marker(self) -> &'static str {
        if self.ascii { ">" } else { "▸" }
    }

    pub fn separator(self) -> &'static str {
        if self.ascii { "-" } else { "─" }
    }

    /// Map data-driven logo colors as well as semantic styles at the terminal boundary.
    pub fn finish(self, buffer: &mut Buffer) {
        self.finish_with_override(buffer, None);
    }

    /// A local appearance preview may use a different color mode from the live UI.
    pub fn finish_with_override(self, buffer: &mut Buffer, preview: Option<(Rect, Self)>) {
        let area = buffer.area;
        for (index, cell) in buffer.content.iter_mut().enumerate() {
            let position = ratatui::layout::Position::new(
                area.x + (index % usize::from(area.width.max(1))) as u16,
                area.y + (index / usize::from(area.width.max(1))) as u16,
            );
            let mode = preview
                .filter(|(rect, _)| rect.contains(position))
                .map_or(self.mode, |(_, theme)| theme.mode);
            for color in [&mut cell.fg, &mut cell.bg] {
                *color = match (mode, *color) {
                    (ColorMode::None, _) => Color::Reset,
                    (ColorMode::Ansi256, Color::Rgb(r, g, b)) => {
                        Color::Indexed(nearest256(r, g, b))
                    }
                    (ColorMode::Ansi16, Color::Rgb(r, g, b)) => {
                        // Logos retain luminance without requiring RGB support.
                        if u16::from(r) + u16::from(g) + u16::from(b) > 380 {
                            Color::White
                        } else {
                            Color::Black
                        }
                    }
                    (_, c) => c,
                };
            }
        }
    }
}

/// Stable nearest xterm cube/gray entry. No terminal palette queries are required.
fn nearest256(r: u8, g: u8, b: u8) -> u8 {
    let levels = [0i32, 95, 135, 175, 215, 255];
    let mut best = (i32::MAX, 16u8);
    for index in 16u16..=255 {
        let (x, y, z) = if index < 232 {
            let n = usize::from(index - 16);
            (levels[n / 36], levels[n / 6 % 6], levels[n % 6])
        } else {
            let v = 8 + 10 * i32::from(index - 232);
            (v, v, v)
        };
        let d = (i32::from(r) - x).pow(2) + (i32::from(g) - y).pow(2) + (i32::from(b) - z).pow(2);
        if d < best.0 {
            best = (d, index as u8);
        }
    }
    best.1
}

/// Retained for callers that need the historical readable-width bound. The
/// transcript and composer intentionally use the full terminal width.
pub const MAX_CONTENT_WIDTH: u16 = u16::MAX;
/// Horizontal gutter used above the minimum terminal width.
pub const GUTTER: u16 = 1;

/// The transcript occupies the full terminal width.
pub fn content(screen: Rect) -> Rect {
    screen
}

/// The composer occupies the full terminal width and stays left-aligned.
pub fn composer(screen: Rect) -> Rect {
    screen
}

/// Legacy modal width bound; modals now use 80% of the screen width.
pub const MODAL_WIDTH: u16 = 96;

/// Content-sized panel with fixed margins where the terminal has room.
pub fn modal_width(screen: u16) -> u16 {
    if screen < 60 {
        screen
    } else {
        ((u32::from(screen) * 80 / 100) as u16).max(1).min(screen)
    }
}

/// Content-sized modal capped at 80% of the screen. The caller sizes the
/// content first, so a short panel stays short and a long panel scrolls.
pub fn content_modal(screen: Rect, content_rows: usize) -> Rect {
    let width = modal_width(screen.width);
    let max_height = ((u32::from(screen.height) * 80 / 100) as u16)
        .max(1)
        .min(screen.height.max(1));
    let rows = u16::try_from(content_rows.saturating_add(2)).unwrap_or(u16::MAX);
    let height = rows.min(max_height).max(1).min(screen.height);
    Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

/// Centered panel with the legacy 60% height floor and an 80% cap. Callers that
/// need exact content sizing use `content_modal`.
pub fn panel(screen: Rect, rows: u16) -> Rect {
    let width = modal_width(screen.width);
    let max_height = ((u32::from(screen.height) * 80 / 100) as u16)
        .max(1)
        .min(screen.height.max(1));
    let height = ((u32::from(screen.height) * 60 / 100) as u16)
        .max(rows)
        .min(max_height)
        .max(1)
        .min(screen.height);
    Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

/// Page header plus the eight rows reserved by the native greeting.
pub const MODAL_RESERVED_TOP: u16 = 9;

/// Centered panel that starts below the page header and native greeting, so
/// the background chrome stays visible. Falls back to a centered panel when
/// there is not enough room below the reserved top rows. Keeps the footer
/// rows visible when the panel would otherwise cover them.
pub fn panel_below(screen: Rect, rows: u16, reserved_top: u16) -> Rect {
    below(panel(screen, rows), screen, reserved_top)
}

/// Exact-height panel below the reserved top rows. `rows` includes the border.
pub fn content_modal_below(screen: Rect, rows: u16, reserved_top: u16) -> Rect {
    below(
        content_modal(screen, usize::from(rows.saturating_sub(2))),
        screen,
        reserved_top,
    )
}

fn below(mut rect: Rect, screen: Rect, reserved_top: u16) -> Rect {
    let top = screen.y.saturating_add(reserved_top).min(screen.bottom());
    let bottom = screen.bottom().saturating_sub(4);
    if rect.y < top {
        let available = bottom.saturating_sub(top);
        if available >= 8 {
            rect.y = top;
            rect.height = rect.height.min(available);
        }
    }
    rect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_color_forces_no_color_mode_but_empty_does_not() {
        assert_eq!(
            color_mode(true, ThemeName::Dark, true, "xterm-256color", ""),
            ColorMode::None
        );
        assert_eq!(
            color_mode(true, ThemeName::Light, true, "xterm", "truecolor"),
            ColorMode::None
        );
        assert_eq!(
            color_mode(true, ThemeName::Dark, false, "xterm-256color", ""),
            ColorMode::Ansi256
        );
    }

    #[test]
    fn content_modal_caps_width_and_height_at_eighty_percent() {
        let large = content_modal(Rect::new(0, 0, 100, 40), 100);
        assert_eq!(
            (large.x, large.y, large.width, large.height),
            (10, 4, 80, 32)
        );
        let short = content_modal(Rect::new(0, 0, 100, 40), 2);
        assert_eq!(
            (short.x, short.y, short.width, short.height),
            (10, 18, 80, 4)
        );
        let tiny = content_modal(Rect::new(0, 0, 30, 10), 100);
        assert_eq!((tiny.x, tiny.y, tiny.width, tiny.height), (0, 1, 30, 8));
        let wide = content_modal(Rect::new(0, 0, 200, 60), 100);
        assert_eq!((wide.x, wide.y, wide.width, wide.height), (20, 6, 160, 48));
    }

    #[test]
    fn theme_and_terminal_color_mode_rules_are_unchanged() {
        assert_eq!(
            color_mode(true, ThemeName::None, false, "xterm-256color", ""),
            ColorMode::None
        );
        assert_eq!(
            color_mode(true, ThemeName::Ascii, false, "xterm-256color", ""),
            ColorMode::None
        );
        assert_eq!(
            color_mode(true, ThemeName::Dark, false, "xterm", "24bit"),
            ColorMode::TrueColor
        );
        assert_eq!(
            color_mode(true, ThemeName::Dark, false, "dumb", ""),
            ColorMode::Ansi16
        );
    }
}

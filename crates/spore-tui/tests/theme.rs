use ratatui::{
    layout::Rect,
    style::{Color, Modifier},
};
use spore_tui::theme::{
    ColorMode, MAX_PALETTE_BYTES, Theme, ThemeName, Token, load_custom_palette, panel,
    system_is_light,
};
use std::path::Path;
use tempfile::tempdir;

#[test]
fn transcript_selection_contrasts_with_block_backgrounds() {
    for light in [false, true] {
        for mode in [ColorMode::TrueColor, ColorMode::Ansi256, ColorMode::Ansi16] {
            let theme = Theme::new(mode, light);
            let selection = theme.selection();
            assert_eq!(selection.fg, Some(theme.color(Token::TextBright)));
            assert_eq!(selection.bg, Some(theme.color(Token::Blue)));
            assert!(selection.add_modifier.contains(Modifier::BOLD));
            for token in [
                Token::SkillBlock,
                Token::ToolBlock,
                Token::AssistantBlock,
                Token::UserBlock,
                Token::ErrorBlock,
                Token::ThinkingBlock,
            ] {
                assert_ne!(
                    selection.bg,
                    Some(theme.color(token)),
                    "{mode:?} light={light} {token:?}"
                );
            }
            // Pickers keep the quieter selected style.
            assert_ne!(theme.selected().bg, selection.bg);
        }
    }
}

#[test]
fn palette_and_reduced_colors_are_stable() {
    let theme = Theme::new(ColorMode::TrueColor, false);
    assert_eq!(theme.color(Token::Bg), Color::Rgb(6, 12, 16));
    assert_eq!(theme.color(Token::Text), Color::Rgb(220, 233, 232));
    assert_eq!(theme.color(Token::Error), Color::Rgb(239, 124, 121));
    assert_eq!(theme.color(Token::ToolBlock), Color::Rgb(8, 25, 20));
    assert_eq!(
        theme.light(true).color(Token::ToolBlock),
        Color::Rgb(214, 238, 226)
    );
    assert_eq!(
        Theme::new(ColorMode::Ansi256, false).color(Token::Bg),
        Color::Indexed(232)
    );
    assert_eq!(
        Theme::new(ColorMode::Ansi16, false).color(Token::Warning),
        Color::Yellow
    );
    let plain = Theme::new(ColorMode::None, true);
    assert_eq!(plain.color(Token::Warning), Color::Reset);
    assert!(plain.selected().add_modifier.contains(Modifier::BOLD));
    assert_eq!(plain.marker(), ">");
    assert_eq!(plain.separator(), "-");
}

#[test]
fn responsive_panel_is_bounded_and_never_outside_screen() {
    for (width, height) in [(120, 35), (80, 24), (60, 20), (45, 16), (1, 1), (0, 0)] {
        let screen = Rect::new(0, 0, width, height);
        let area = panel(screen, 24);
        assert!(area.right() <= screen.right());
        assert!(area.bottom() <= screen.bottom());
        if width >= 70 {
            assert_eq!(area.width, width * 80 / 100);
        }
    }
}

#[test]
fn every_token_has_a_readable_ansi_mapping() {
    for token in Token::ALL {
        let mono = Theme::new(ColorMode::None, false);
        assert_eq!(mono.color(token), Color::Reset);
        assert!(matches!(
            Theme::new(ColorMode::Ansi256, false).color(token),
            Color::Indexed(_)
        ));
        if matches!(token, Token::Warning | Token::Error | Token::Text) {
            assert_ne!(
                Theme::new(ColorMode::Ansi16, false).color(token),
                Color::Black
            );
        }
    }
}

#[test]
fn modal_width_is_shared_and_bounded() {
    use spore_tui::theme::modal_width;
    assert_eq!(modal_width(200), 160);
    assert_eq!(modal_width(100), 80);
    assert_eq!(modal_width(80), 64);
    assert_eq!(modal_width(60), 48);
    assert_eq!(modal_width(56), 56);
    assert_eq!(modal_width(40), 40);
    assert_eq!(modal_width(30), 30);
    assert_eq!(modal_width(1), 1);
}

#[test]
fn theme_names_cover_dark_light_system_none_ascii_and_custom() {
    assert_eq!(ThemeName::ALL.len(), 6);
    for name in ThemeName::ALL {
        assert_eq!(ThemeName::parse(name.as_str()), Some(name));
    }
    assert_eq!(ThemeName::parse("AUTO"), Some(ThemeName::System));
    assert_eq!(ThemeName::parse("neon"), None);

    let dark = Theme::from_choice(true, ThemeName::Dark);
    assert!(!dark.light);
    let light = Theme::from_choice(true, ThemeName::Light);
    assert!(light.light);
    assert_ne!(
        Theme::new(ColorMode::TrueColor, false).color(Token::Text),
        Theme::new(ColorMode::TrueColor, false)
            .light(true)
            .color(Token::Text)
    );
    assert_eq!(
        Theme::from_choice(true, ThemeName::None).mode,
        ColorMode::None
    );
    assert_eq!(
        Theme::from_choice(true, ThemeName::Ascii).mode,
        ColorMode::None
    );
    assert!(Theme::from_choice(true, ThemeName::Ascii).ascii);
    assert_eq!(
        Theme::from_choice(false, ThemeName::Light).mode,
        ColorMode::None,
        "colors remains the master switch"
    );
}

#[test]
fn system_theme_uses_explicit_environment_and_common_color_fgbg_values() {
    assert!(system_is_light(None, Some("0;15"), false));
    assert!(system_is_light(None, Some("0;7"), false));
    assert!(!system_is_light(None, Some("0;0"), false));
    assert!(!system_is_light(None, Some("0;8"), false));
    assert!(!system_is_light(None, Some("garbage"), false));
    assert!(!system_is_light(None, None, false));
    assert!(system_is_light(None, None, true));
    assert!(system_is_light(Some("light"), Some("15;0"), false));
    assert!(!system_is_light(Some("dark"), Some("0;15"), false));
    assert!(system_is_light(Some("system"), Some("0;15"), false));
}

fn write_palette(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[test]
fn custom_palette_accepts_known_hex_tokens_and_light_base() {
    let root = tempdir().unwrap();
    let path = root.path().join("theme.json");
    write_palette(
        &path,
        r##"{"base":"light","tokens":{"bg":"#010203","text":"A0B0C0","emerald":"#112233"}}"##,
    );
    let palette = load_custom_palette(&path).expect("valid palette");
    assert!(palette.light);
    assert_eq!(palette.color(Token::Bg), (1, 2, 3));
    assert_eq!(palette.color(Token::Text), (160, 176, 192));
    assert_eq!(palette.color(Token::Emerald), (17, 34, 51));
    assert_eq!(palette.color(Token::Warning), (162, 104, 0));
    assert_eq!(palette.overrides(), 3);

    let theme = Theme::new(ColorMode::TrueColor, false).with_palette(palette);
    assert!(theme.light);
    assert_eq!(theme.color(Token::Bg), Color::Rgb(1, 2, 3));
    assert_eq!(theme.color(Token::Text), Color::Rgb(160, 176, 192));
}

#[test]
fn custom_palette_fails_closed_for_invalid_unknown_and_oversized_files() {
    let root = tempdir().unwrap();
    let path = root.path().join("theme.json");
    for invalid in [
        r#"{"tokens":{"bg":"red"}}"#,
        r#"{"tokens":{"bg":"\u001b[31m"}}"#,
        r##"{"tokens":{"bg":"#12345"}}"##,
        r##"{"tokens":{"unknown":"#ffffff"}}"##,
        r##"{"base":"sepia","tokens":{"bg":"#ffffff"}}"##,
        r##"{"tokens":{"bg":"#ffffff"},"extra":true}"##,
        "not json",
    ] {
        write_palette(&path, invalid);
        assert_eq!(load_custom_palette(&path), None, "{invalid}");
    }
    std::fs::write(&path, vec![b' '; MAX_PALETTE_BYTES as usize + 1]).unwrap();
    assert_eq!(load_custom_palette(&path), None);
    assert_eq!(load_custom_palette(&root.path().join("missing.json")), None);
}

#[cfg(unix)]
#[test]
fn custom_palette_rejects_symlinks() {
    let root = tempdir().unwrap();
    let target = root.path().join("target.json");
    let link = root.path().join("theme.json");
    write_palette(&target, r##"{"tokens":{"bg":"#ffffff"}}"##);
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(load_custom_palette(&link), None);
}

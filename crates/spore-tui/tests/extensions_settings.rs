use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::settings::{Setting, Snapshot};
use spore_tui::settings::{self, Effect, Focus, TAB_EXTENSIONS, Window};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn setting(name: &str, value: bool, default: bool, installed: bool) -> Setting {
    Setting {
        key: format!(
            "extensions.{name}{}",
            if installed { ".installed" } else { "" }
        ),
        group: "Extensions".into(),
        value: json!(value),
        saved: None,
        source: "default".into(),
        scope: "user".into(),
        application: "next launch".into(),
        restriction: installed.then(|| "Read only".into()),
        choices: vec![],
        confirmation: None,
        kind: "boolean".into(),
        description: format!("{name} extension"),
        default: json!(default),
        max_length: 0,
        order: 0,
    }
}

fn window() -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 7,
        entries: vec![
            setting("ouro", false, false, false),
            setting("typst", true, true, true),
            setting("typst", false, true, false),
            setting("ouro", false, false, true),
        ],
    });
    window.open_group(TAB_EXTENSIONS);
    window
}

fn draw(window: &Window, width: u16, height: u16) -> Vec<String> {
    // This integration-test process consistently uses the ASCII theme.
    spore_tui::theme::set_active_theme(Some(spore_tui::theme::ThemeName::Ascii));
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| settings::draw(frame, window, false))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn table_has_ordered_columns_and_two_rows_with_independent_flags() {
    let window = window();
    assert_eq!(window.focus, Focus::Fields);
    assert_eq!(window.sections(), vec!["Extensions"]);
    let lines = draw(&window, 140, 40);
    let header = lines
        .iter()
        .find(|line| line.contains("Description"))
        .unwrap();
    let positions: Vec<_> = ["Name", "Description", "Default", "Installed", "Enabled"]
        .iter()
        .map(|label| header[..header.find(label).unwrap()].chars().count())
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    let typst = lines
        .iter()
        .position(|line| line.contains("Typst"))
        .unwrap();
    let ouro = lines.iter().position(|line| line.contains("Ouro")).unwrap();
    assert!(typst < ouro);
    let flags = |row: &str| {
        positions[2..]
            .iter()
            .map(|&start| row.chars().skip(start).take(3).collect::<String>())
            .collect::<Vec<_>>()
    };
    // Default and Installed are true, but the saved Enabled flag is false.
    let typst_flags = flags(&lines[typst]);
    assert_eq!(typst_flags, ["[x]", "[x]", "[ ]"]);
    let ouro_flags = flags(&lines[ouro]);
    assert_eq!(ouro_flags[0], ouro_flags[1]);
    assert_eq!(ouro_flags[1], ouro_flags[2]);
}

#[test]
fn install_is_separate_from_immediately_applied_enablement() {
    let mut window = window();
    assert!(matches!(window.key(key(KeyCode::Char('i'))), Effect::None));
    assert!(window.message.contains("already installed"));
    window.key(key(KeyCode::Char('j')));
    assert_eq!(window.selected, 1);
    assert!(
        matches!(window.key(key(KeyCode::Char('i'))), Effect::InstallExtension(name) if name == "ouro")
    );
    assert!(window.drafts.is_empty());
    window.saving = false; // installation response would clear the in-flight state
    let Effect::Apply(update) = window.key(key(KeyCode::Char('t'))) else {
        panic!("t must persist the enabled flag immediately");
    };
    assert_eq!(update.revision, 7);
    assert_eq!(update.changes.len(), 1);
    assert_eq!(update.changes["extensions.ouro"], json!(true));
}

#[test]
fn navigation_and_indicator_clicks_never_toggle() {
    let mut window = window();
    window.key(key(KeyCode::Tab));
    assert_eq!(window.focus, Focus::Sections);
    window.key(key(KeyCode::Enter));
    assert_eq!(window.focus, Focus::Fields);
    for code in [
        KeyCode::Down,
        KeyCode::Up,
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::Enter,
        KeyCode::Char(' '),
        KeyCode::Char('r'),
    ] {
        assert!(matches!(window.key(key(code)), Effect::None));
        assert!(window.drafts.is_empty());
    }
    let lines = draw(&window, 140, 40);
    let header = lines
        .iter()
        .find(|line| line.contains("Description"))
        .unwrap();
    let row = lines.iter().position(|line| line.contains("Ouro")).unwrap() as u16;
    for label in ["Default", "Installed", "Enabled"] {
        let column = header[..header.find(label).unwrap()].chars().count() as u16;
        assert!(matches!(window.click(column, row), Effect::None));
        assert_eq!(window.selected, 1);
        assert!(window.drafts.is_empty());
    }
    window.key(key(KeyCode::Char('k')));
    assert_eq!(window.selected, 0);
}

#[test]
fn small_widths_render_without_panicking() {
    for (width, height) in [(140, 40), (80, 24), (45, 16), (20, 8), (12, 5), (1, 1)] {
        draw(&window(), width, height);
    }
}

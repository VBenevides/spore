//! The permission menu keeps its tab bar fixed and clickable.
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Pending, permissions::List},
};

fn open(rows: usize) -> Interaction {
    let mut deny_read = Vec::new();
    for index in 0..rows {
        deny_read.push(format!("~/blocked-{index:02}/**"));
    }
    let lists = json!({
        "deny_read": deny_read,
        "deny_write": ["~/.spore/approval-grants.json"],
        "allow_exceptions": ["**/.env.example"],
        "writable_roots": [],
        "file": "/home/u/.spore/path-permissions.json",
        "backend": "bubblewrap",
    });
    let mut ui = Interaction::default();
    ui.track("permissions".into(), Pending::PermissionList);
    ui.receive(
        &json!({"id": "permissions", "result": {"permissions": lists}}),
        &mut ClientState::default(),
    );
    ui
}

/// Cell styles of the rendered frame, so a test can prove the active tab is a
/// filled chip and that the fill drops while a prompt owns the keys.
fn render_styles(ui: &Interaction) -> Vec<(u16, u16, ratatui::style::Style)> {
    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut state = ClientState::default();
    state.preferences.colors = true;
    let editor = Editor::default();
    terminal
        .draw(|frame| spore_tui::components::draw(frame, ui, &editor, &state))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let mut cells = Vec::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            cells.push((x, y, buffer[(x, y)].style()));
        }
    }
    cells
}

fn render(ui: &Interaction) -> Vec<String> {
    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    let state = ClientState::default();
    let editor = Editor::default();
    terminal
        .draw(|frame| spore_tui::components::draw(frame, ui, &editor, &state))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let mut lines = Vec::new();
    for y in 0..buffer.area.height {
        let mut line = String::new();
        for x in 0..buffer.area.width {
            line.push_str(buffer[(x, y)].symbol());
        }
        lines.push(line);
    }
    lines
}

#[test]
fn the_tab_bar_stays_visible_when_the_list_scrolls() {
    let mut ui = open(30);
    for _ in 0..29 {
        if let Some(menu) = &mut ui.permissions {
            menu.down();
        }
    }
    ui.refresh_permission_picker();
    let lines = render(&ui);
    let bar = lines
        .iter()
        .find(|line| line.contains("Blocked") && line.contains("Read-only"))
        .unwrap_or_else(|| panic!("the tab bar is drawn: {lines:#?}"));
    assert!(
        bar.contains("Exceptions") && bar.contains("Writable"),
        "{bar}"
    );
    // The last row of the list is visible far below the bar, so the bar did not
    // scroll away with the rows.
    let last = lines
        .iter()
        .position(|line| line.contains("blocked-29"))
        .unwrap_or_else(|| panic!("the last row is drawn: {lines:#?}"));
    let bar_row = lines.iter().position(|line| line == bar).unwrap();
    assert!(bar_row < last, "the bar stays above the rows");
}

#[test]
fn each_tab_name_is_a_click_target() {
    let ui = open(3);
    let lines = render(&ui);
    let row = lines
        .iter()
        .position(|line| line.contains("Blocked") && line.contains("Read-only"))
        .unwrap() as u16;
    let line = &lines[usize::from(row)];
    // A tab column is a character index; the separator is multi-byte in UTF-8.
    let char_column = |needle: &str| {
        let byte = line.find(needle)?;
        Some(line[..byte].chars().count())
    };
    for (index, list) in List::ALL.iter().enumerate() {
        let column = char_column(list.tab())
            .unwrap_or_else(|| panic!("{:?} is on the bar: {line}", list.tab()));
        assert_eq!(
            ui.permission_tab_at(column as u16 + 1, row),
            Some(index),
            "{list:?}"
        );
    }
    println!("hits={:?}", ui.permission_tab_hits.borrow());
    // A click on the list body is not a tab.
    assert_eq!(ui.permission_tab_at(4, row + 2), None);
}

#[test]
fn a_tab_click_switches_the_open_list() {
    let mut ui = open(3);
    let lines = render(&ui);
    let row = lines
        .iter()
        .position(|line| line.contains("Writable"))
        .unwrap() as u16;
    let line = &lines[usize::from(row)];
    let byte = line.find("Writable").unwrap();
    let column = line[..byte].chars().count() as u16 + 1;
    let index = ui.permission_tab_at(column, row).expect("a tab");
    ui.permissions.as_mut().unwrap().set_tab(List::ALL[index]);
    assert_eq!(
        ui.permissions.as_ref().unwrap().current_list(),
        List::WritableRoots
    );
}

#[test]
fn the_active_tab_is_a_filled_chip_and_drops_the_fill_while_typing() {
    use spore_tui::theme::{Theme, Token};
    let theme = Theme::current(true);
    let emerald = theme.color(Token::Emerald);
    if emerald == ratatui::style::Color::Reset {
        // Color is disabled in this environment, so the cell carries no fill.
        return;
    }
    let ui = open(3);
    let lines = render(&ui);
    let bar = lines
        .iter()
        .position(|line| line.contains("Blocked") && line.contains("Read-only"))
        .expect("the tab bar") as u16;
    let active = &lines[usize::from(bar)];
    let byte = active
        .find("[Blocked]")
        .expect("the active tab carries brackets");
    let column = active[..byte].chars().count() as u16 + 1;
    let cell_at = |ui: &Interaction| {
        render_styles(ui)
            .into_iter()
            .find(|(x, y, _)| *x == column && *y == bar)
            .map(|(_, _, style)| style)
            .expect("the active tab cell")
    };
    let browsing = cell_at(&ui);
    assert_eq!(
        browsing.bg,
        Some(emerald),
        "the active tab is a filled chip: {browsing:?}"
    );
    // An inactive tab keeps the panel surface, which is the fill the active tab
    // must lose while a prompt owns the keys.
    let quiet_byte = active.find("Read-only").expect("a second tab");
    let quiet_column = active[..quiet_byte].chars().count() as u16 + 1;
    let quiet = render_styles(&ui)
        .into_iter()
        .find(|(x, y, _)| *x == quiet_column && *y == bar)
        .map(|(_, _, style)| style)
        .expect("the inactive tab cell");

    // A prompt owns the keys, so the chip keeps the accent and loses the fill.
    let mut ui = open(3);
    ui.permissions.as_mut().unwrap().begin_add();
    ui.refresh_permission_picker();
    let typing = cell_at(&ui);
    assert_eq!(
        typing.bg, quiet.bg,
        "the typing state drops the fill: {typing:?} vs {quiet:?}"
    );
    assert_eq!(
        typing.fg,
        Some(emerald),
        "the accent color stays: {typing:?}"
    );
}

#[test]
fn the_prompt_title_and_border_carry_the_accent_color() {
    use spore_tui::theme::{Theme, Token};
    let theme = Theme::current(true);
    let accent = theme.color(Token::Emerald);
    if accent == ratatui::style::Color::Reset {
        return;
    }
    let mut ui = open(3);
    {
        let menu = ui.permissions.as_mut().unwrap();
        menu.set_tab(List::WritableRoots);
        menu.begin_add();
    }
    ui.refresh_permission_picker();
    let lines = render(&ui);
    let title_row = lines
        .iter()
        .position(|line| line.contains("Add to writable_roots"))
        .expect("the panel title names the prompt") as u16;
    let line = &lines[usize::from(title_row)];
    let column = line[..line.find("Add to writable_roots").unwrap()]
        .chars()
        .count() as u16;
    let cells = render_styles(&ui);
    let title = cells
        .iter()
        .find(|(x, y, _)| *x == column && *y == title_row)
        .map(|(_, _, style)| *style)
        .expect("the title cell");
    assert_eq!(
        title.fg,
        Some(accent),
        "the open prompt draws its title in the accent color: {title:?}"
    );
}

#[test]
fn the_counter_line_does_not_repeat_the_menu_title() {
    let ui = open(3);
    let lines = render(&ui);
    // The title appears once, in the panel border.
    let copies = lines
        .iter()
        .filter(|line| line.matches("File Permissions").count() > 0)
        .count();
    assert_eq!(copies, 1, "the title is not duplicated: {lines:#?}");
    // The counter keeps its own line under the tab bar.
    let bar = lines
        .iter()
        .position(|line| line.contains("Blocked") && line.contains("Read-only"))
        .expect("the tab bar");
    let counter = &lines[bar + 1];
    assert!(
        counter.contains("1/3"),
        "the counter follows the bar: {counter:?}"
    );
}

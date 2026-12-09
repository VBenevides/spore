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
fn the_counter_line_does_not_repeat_the_menu_title() {
    let ui = open(3);
    let lines = render(&ui);
    // The title appears once, in the panel border.
    let copies = lines
        .iter()
        .filter(|line| line.matches("File and Directory Permissions").count() > 0)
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

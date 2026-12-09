//! PERM-07: the File and Directory Permissions menu.
use serde_json::json;
use spore_protocol::Command;
use spore_tui::commands::permissions::{EditAction, List, Prompt, State};
use spore_tui::commands::{Interaction, Pending};

fn lists() -> serde_json::Value {
    json!({
        "deny_read": ["~/.ssh/**", "**/.env"],
        "deny_write": ["~/.spore/approval-grants.json"],
        "allow_exceptions": ["**/.env.example"],
        "writable_roots": [],
        "file": "/home/u/.spore/path-permissions.json"
    })
}

fn menu() -> State {
    State::from_result(&lists())
}

#[test]
fn e1_the_menu_shows_the_four_sections_with_their_rows() {
    let menu = menu();
    assert_eq!(List::ALL.len(), 4);
    for list in List::ALL {
        assert!(!list.title().is_empty());
    }
    assert_eq!(menu.rows[List::DenyRead.index()].len(), 2);
    assert_eq!(menu.current_list(), List::DenyRead);
    assert_eq!(menu.current_row(), Some("~/.ssh/**"));
    let display = menu.display_rows();
    // The first line is the tab bar, and it names every list.
    let tabs = &display[0].0;
    for list in List::ALL {
        assert!(tabs.contains(list.tab()), "{list:?} missing from {tabs}");
    }
    assert!(
        tabs.contains("[Blocked]"),
        "the active tab is marked: {tabs}"
    );
}

#[test]
fn e6_esc_cancels_an_edit_and_keeps_the_row() {
    let mut menu = menu();
    menu.begin_edit();
    assert!(matches!(menu.prompt, Prompt::Input(_)));
    menu.type_char('x');
    menu.cancel_prompt();
    assert_eq!(menu.prompt, Prompt::None);
    assert_eq!(menu.current_row(), Some("~/.ssh/**"));
}

#[test]
fn e7_renaming_a_row_to_an_existing_row_is_refused_as_a_duplicate() {
    let mut menu = menu();
    menu.begin_edit();
    for _ in 0..menu.current_row().unwrap().len() {
        menu.backspace();
    }
    for c in "**/.env".chars() {
        menu.type_char(c);
    }
    assert!(menu.submit_input().is_none());
    match &menu.prompt {
        Prompt::Input(input) => {
            let error = input.error.clone().unwrap_or_default();
            assert!(error.contains("duplicate"), "{error}");
        }
        other => panic!("the input must stay open: {other:?}"),
    }
}

#[test]
fn e8_an_empty_section_shows_a_placeholder_and_add_still_targets_it() {
    let mut menu = menu();
    menu.next_section();
    menu.next_section();
    menu.next_section();
    assert_eq!(menu.current_list(), List::WritableRoots);
    assert!(menu.current_rows().is_empty());
    let display = menu.display_rows();
    assert!(
        display.iter().any(|(label, _)| label.contains("press A")),
        "{display:?}"
    );
    menu.begin_add();
    match &menu.prompt {
        Prompt::Input(input) => assert_eq!(input.list, List::WritableRoots),
        other => panic!("{other:?}"),
    }
}

#[test]
fn e9_deleting_asks_for_a_confirmation_and_esc_keeps_the_row() {
    let mut menu = menu();
    menu.begin_delete();
    assert!(matches!(menu.prompt, Prompt::ConfirmDelete { .. }));
    menu.cancel_prompt();
    assert_eq!(menu.current_row(), Some("~/.ssh/**"));
    // A second attempt confirms: the delete of a blocked row asks once more,
    // because it widens access.
    menu.begin_delete();
    assert!(
        menu.confirm_delete().is_none(),
        "a widening delete asks first"
    );
    match menu.confirm_widen() {
        Some(Command::PermissionEdit {
            list,
            action,
            index,
            ..
        }) => {
            assert_eq!(list, "deny_read");
            assert_eq!(action, "delete");
            assert_eq!(index, Some(0));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(menu.prompt, Prompt::None);
}

#[test]
fn e10_up_and_down_stop_at_the_tab_limits_and_never_switch_tabs() {
    let mut menu = menu();
    menu.up();
    assert_eq!(
        menu.current_list(),
        List::DenyRead,
        "the first row is the top"
    );
    assert_eq!(menu.current_row(), Some("~/.ssh/**"));
    menu.down();
    assert_eq!(menu.current_row(), Some("**/.env"));
    // The last row of the tab is the bottom, and the tab does not change.
    menu.down();
    assert_eq!(menu.current_row(), Some("**/.env"));
    assert_eq!(menu.current_list(), List::DenyRead);
    // Tab switches, and the arrows then stay inside the new tab.
    menu.next_section();
    assert_eq!(menu.current_list(), List::DenyWrite);
    for _ in 0..5 {
        menu.down();
    }
    assert_eq!(menu.current_list(), List::DenyWrite);
    menu.previous_section();
    assert_eq!(menu.current_list(), List::DenyRead);
}

#[test]
fn a_tab_can_be_chosen_by_name_or_by_click_column() {
    let mut menu = menu();
    let line = menu.tab_line();
    assert!(line.contains("[Blocked]"), "{line}");
    // The click column of each tab name resolves to that tab.
    let column = line.find("Exceptions").expect("the tab is on the line");
    assert_eq!(menu.tab_at_column(column), Some(List::AllowExceptions));
    menu.set_tab(List::AllowExceptions);
    assert_eq!(menu.current_list(), List::AllowExceptions);
    assert!(menu.tab_line().contains("[Exceptions]"));
    // A click outside every name keeps the tab.
    assert_eq!(menu.tab_at_column(line.chars().count() + 20), None);
}

#[test]
fn e11_a_full_input_is_refused_locally_and_saves_nothing() {
    let mut menu = menu();
    menu.begin_add();
    assert!(menu.submit_input().is_none());
    assert!(matches!(menu.prompt, Prompt::Input(_)));
}

#[test]
fn e12_a_writable_root_saves_only_after_the_confirmation() {
    let mut menu = menu();
    menu.next_section();
    menu.next_section();
    menu.next_section();
    menu.begin_add();
    for c in "/home/u/projects/other".chars() {
        menu.type_char(c);
    }
    assert!(
        menu.submit_input().is_none(),
        "a widening change asks first"
    );
    match menu.confirm_widen() {
        Some(Command::PermissionEdit {
            list,
            action,
            value,
            ..
        }) => {
            assert_eq!(list, "writable_roots");
            assert_eq!(action, "add");
            assert_eq!(value.as_deref(), Some("/home/u/projects/other"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn e18_a_letter_typed_in_the_input_does_not_start_another_action() {
    let mut menu = menu();
    menu.begin_add();
    menu.type_char('a');
    menu.type_char('d');
    assert!(matches!(menu.prompt, Prompt::Input(_)));
    match &menu.prompt {
        Prompt::Input(input) => assert_eq!(input.text, "ad"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_saved_result_keeps_the_selection() {
    let mut menu = menu();
    menu.next_section();
    let saved = json!({
        "deny_read": ["~/.ssh/**", "**/.env", "**/new.txt"],
        "deny_write": ["~/.spore/approval-grants.json"],
        "allow_exceptions": ["**/.env.example"],
        "writable_roots": [],
        "file": "/home/u/.spore/path-permissions.json"
    });
    menu.apply_result(&saved);
    assert_eq!(menu.current_list(), List::DenyWrite, "the section is kept");
    assert_eq!(menu.rows[List::DenyRead.index()].len(), 3);
}

#[test]
fn reset_returns_the_reset_action() {
    let mut menu = menu();
    match menu.reset() {
        Command::PermissionEdit { action, index, .. } => {
            assert_eq!(action, "reset");
            assert_eq!(index, None);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_settings_row_opens_the_menu_from_the_reply() {
    let mut ui = Interaction::default();
    let reply = json!({"id": "permissions", "result": {"permissions": lists()}});
    ui.track("permissions".into(), Pending::PermissionList);
    ui.receive(&reply, &mut spore_tui::ClientState::default());
    let menu = ui.permissions.as_ref().expect("the menu state is open");
    assert_eq!(menu.rows[List::DenyRead.index()].len(), 2);
    assert!(matches!(
        &ui.mode,
        spore_tui::commands::Mode::Picker(picker)
            if picker.kind == spore_tui::commands::PickerKind::Permissions
    ));
    let picker = match &ui.mode {
        spore_tui::commands::Mode::Picker(picker) => picker,
        _ => panic!("the picker is open"),
    };
    assert!(picker.title.contains("File and Directory Permissions"));
    // The first row is the tab bar and it names the active tab.
    assert!(
        picker.items[0].label.contains("[Blocked]"),
        "{:?}",
        picker.items[0].label
    );
    assert!(
        picker
            .items
            .iter()
            .any(|item| item.label.contains("~/.ssh/**")),
        "the rows of the active tab are listed"
    );
}

#[test]
fn the_menu_keys_emit_a_save_and_esc_closes() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut ui = Interaction::default();
    let reply = json!({"id": "permissions", "result": {"permissions": lists()}});
    ui.track("permissions".into(), Pending::PermissionList);
    ui.receive(&reply, &mut spore_tui::ClientState::default());
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    // `d` opens the confirmation, Enter confirms it, and the widening delete
    // asks once more before it is sent.
    assert!(ui.permission_key(key(KeyCode::Char('d'))).is_none());
    assert!(ui.permission_key(key(KeyCode::Enter)).is_none());
    let action = ui.permission_key(key(KeyCode::Enter)).expect("delete");
    assert!(
        matches!(action.command, Command::PermissionEdit { ref action, .. } if action == "delete")
    );
    assert!(matches!(action.pending, Pending::Permissions));
    // Enter closed the confirmation, so one Esc closes the menu.
    assert!(ui.permission_key(key(KeyCode::Esc)).is_none());
    assert!(ui.permissions.is_none(), "Esc closes the menu");
}

#[test]
fn the_actions_parse_the_protocol_names() {
    assert_eq!(EditAction::parse("add"), Some(EditAction::Add));
    assert_eq!(EditAction::parse("update"), Some(EditAction::Update));
    assert_eq!(EditAction::parse("delete"), Some(EditAction::Delete));
    assert_eq!(EditAction::parse("reset"), Some(EditAction::Reset));
}

#[test]
fn e12_a_widening_change_asks_first_and_names_the_path() {
    let mut menu = menu();
    menu.next_section();
    menu.next_section();
    menu.next_section();
    menu.begin_add();
    for c in "/home/u/other".chars() {
        menu.type_char(c);
    }
    assert!(menu.submit_input().is_none(), "a writable root asks first");
    match &menu.prompt {
        Prompt::ConfirmWiden { value, .. } => assert_eq!(value, "/home/u/other"),
        other => panic!("{other:?}"),
    }
    // Esc keeps the row out, and the confirmation is the only path to a save.
    menu.cancel_prompt();
    assert_eq!(menu.prompt, Prompt::None);
    menu.begin_add();
    for c in "/home/u/other".chars() {
        menu.type_char(c);
    }
    menu.submit_input();
    let action = menu.confirm_widen().expect("the confirmed save");
    assert!(matches!(
        action,
        Command::PermissionEdit { ref list, ref value, .. }
            if list == "writable_roots" && value.as_deref() == Some("/home/u/other")
    ));
}

#[test]
fn e13_a_long_path_is_truncated_with_an_ellipsis_and_the_hint_stays() {
    let long = format!("~/{}/secret.txt", "a".repeat(200));
    let short = State::truncate_row(&long, 40);
    assert_eq!(short.chars().count(), 40);
    assert!(short.ends_with('…'), "{short}");
    assert_eq!(State::truncate_row("~/.ssh", 40), "~/.ssh");
    let menu = menu();
    assert!(!menu.hints().is_empty(), "the key hint has its own row");
}

#[test]
fn e14_only_the_settings_client_edits_the_lists() {
    // The agent surface has no permission command: the tool schema never names
    // the lists, and the only protocol entry is the settings command below.
    let write = spore_protocol::Command::PermissionEdit {
        list: "deny_read".into(),
        action: "delete".into(),
        index: Some(0),
        value: None,
    };
    let text = serde_json::to_string(&write).unwrap();
    assert!(text.contains("permission_edit"), "{text}");
    // The command carries no tool identity, so an agent turn has no route to it.
    assert!(!text.contains("tool"), "{text}");
    // A read of the lists is the same command family.
    let read = serde_json::to_string(&spore_protocol::Command::PermissionList).unwrap();
    assert!(read.contains("permission_list"), "{read}");
}

#[test]
fn e16_tab_completes_a_directory_path() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("projects")).unwrap();
    let mut menu = menu();
    menu.next_section();
    menu.next_section();
    menu.next_section();
    menu.begin_add();
    for c in format!("{}/proj", root.path().display()).chars() {
        menu.type_char(c);
    }
    assert!(menu.complete_path(), "the single match completes");
    match &menu.prompt {
        Prompt::Input(input) => assert!(input.text.ends_with("projects/"), "{}", input.text),
        other => panic!("{other:?}"),
    }
    // An ambiguous or unknown prefix does not change the text.
    let before = match &menu.prompt {
        Prompt::Input(input) => input.text.clone(),
        _ => unreachable!(),
    };
    menu.type_char('x');
    assert!(!menu.complete_path());
    match &menu.prompt {
        Prompt::Input(input) => assert_eq!(input.text, format!("{before}x")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn e17_the_writable_section_says_the_none_backend_has_no_mount() {
    let mut value = lists();
    value["backend"] = json!("none");
    let mut menu = State::from_result(&value);
    let reason = menu.restriction(List::WritableRoots).expect("a reason");
    assert!(reason.contains("none backend has no mount"), "{reason}");
    assert!(menu.restriction(List::DenyRead).is_none());
    menu.next_section();
    menu.next_section();
    menu.next_section();
    let display = menu.display_rows();
    assert!(
        display
            .iter()
            .any(|(label, _)| label.contains("not used here")),
        "{display:?}"
    );
}

#[test]
fn the_settings_row_opens_the_tab_it_names() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for (row, tab, marker) in [
        ("deny_read", List::DenyRead, "[Blocked]"),
        ("deny_write", List::DenyWrite, "[Read-only]"),
        ("allow_exceptions", List::AllowExceptions, "[Exceptions]"),
        ("writable_roots", List::WritableRoots, "[Writable]"),
    ] {
        let mut ui = Interaction::default();
        // The effect carries the list name from the settings row.
        ui.permission_start = List::ALL.iter().position(|list| list.name() == row);
        let reply = json!({"id": "permissions", "result": {"permissions": lists()}});
        ui.track("permissions".into(), Pending::PermissionList);
        ui.receive(&reply, &mut spore_tui::ClientState::default());
        let menu = ui.permissions.as_ref().expect("the menu is open");
        assert_eq!(menu.current_list(), tab, "{row}");
        let picker = match &ui.mode {
            spore_tui::commands::Mode::Picker(picker) => picker,
            _ => panic!("the picker is open"),
        };
        assert!(
            picker.items[0].label.contains(marker),
            "{row}: {:?}",
            picker.items[0].label
        );
        // The cursor never rests on the tab bar.
        assert_ne!(picker.selected, 0, "{row}");
        let _ = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    }
}

#[test]
fn a_click_on_a_tab_name_switches_the_list_and_rows_keep_the_selection() {
    let mut menu = menu();
    let exceptions = menu.tab_line().find("Exceptions").unwrap();
    assert_eq!(menu.tab_at_column(exceptions), Some(List::AllowExceptions));
    menu.set_tab(List::AllowExceptions);
    assert_eq!(menu.current_row(), Some("**/.env.example"));
    // The selection index accounts for the tab bar.
    assert_eq!(menu.selected_display_index(), 1);
    assert_eq!(menu.display_rows()[0].0, menu.tab_line());
    menu.down();
    assert_eq!(menu.current_row(), Some("**/.env.example"), "the only row");
    assert_eq!(menu.selected_display_index(), 1);
}

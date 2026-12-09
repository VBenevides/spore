use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode},
    settings::{Effect, Window},
};
#[test]
fn goals_row_opens_the_goal_template_menu() {
    let entry: spore_protocol::settings::Setting = serde_json::from_value(serde_json::json!({
        "key": "goals.manage",
        "group": "AI Capabilities",
        "value": "4 templates",
        "saved": null,
        "source": "goal template store",
        "scope": "user templates",
        "application": "Goals menu",
        "restriction": null,
        "choices": [],
        "kind": "action",
        "description": "Select, save, edit, or delete goal templates.",
        "default": null,
        "max_length": 0,
        "order": 950
    }))
    .unwrap();
    let mut window = Window {
        snapshot: Some(spore_protocol::settings::Snapshot {
            revision: 0,
            entries: vec![entry],
        }),
        ..Default::default()
    };
    window.open_group(2);
    window.section = 0;
    window.selected = 0;
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Effect::Goals
    ));
}
#[test]
fn shortcuts_open_the_same_window_groups_and_keep_configuration_drafts() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        spore_protocol::Command::ListModels
    ));
    assert_eq!(ui.settings.as_ref().unwrap().group, 1);
    ui.settings
        .as_mut()
        .unwrap()
        .drafts
        .insert("model".into(), "startup".into());
    ui.mode = Mode::Chat;
    ui.submit("/login", &mut state).unwrap();
    assert_eq!(ui.settings.as_ref().unwrap().group, 1);
    assert_eq!(ui.settings.as_ref().unwrap().drafts["model"], "startup");
    ui.cancel();
    assert!(ui.settings.is_some());
    ui.track("refresh".into(), spore_tui::commands::Pending::Settings);
    ui.receive(
        &serde_json::json!({"id":"refresh","result":{"revision":2,"entries":[]}}),
        &mut state,
    );
    assert_eq!(
        ui.settings.as_ref().unwrap().drafts["model"],
        "startup",
        "reads after immediate actions must preserve drafts"
    );
    let mut window = Window::default();
    window.open_group(1);
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)),
        Effect::Models
    ));
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
        Effect::Login
    ));
}

#[test]
fn model_shortcuts_are_tab_scoped_and_letters_search_elsewhere() {
    let mut window = Window {
        group: 1,
        ..Default::default()
    };
    // The merged tab keeps the old model shortcuts.
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)),
        Effect::Models
    ));
    window.group = 2;
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)),
        Effect::None
    ));
    assert_eq!(window.search.as_deref(), Some("m"));
    window.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(window.search.is_none());
}

#[test]
fn save_default_and_details_are_direct_keys_without_an_actions_row() {
    let mut window = Window::default();
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)),
        Effect::None
    ));
    assert!(window.details);
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
        Effect::None
    ));
    assert!(
        matches!(
            window.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Effect::None
        ),
        "empty drafts make Save a no-op"
    );
}

#[test]
fn a_stale_revision_reloads_and_saves_again_once() {
    use spore_protocol::Command;

    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    ui.submit("/model", &mut state).unwrap();
    ui.track("load".into(), spore_tui::commands::Pending::Settings);
    ui.receive(
        &serde_json::json!({"id":"load","result":{"revision":3,"entries":[]}}),
        &mut state,
    );
    let window = ui.settings.as_mut().unwrap();
    window.drafts.insert("adhd".into(), serde_json::json!(true));
    window.saving = true;

    ui.track("save".into(), spore_tui::commands::Pending::Settings);
    ui.receive(
        &serde_json::json!({
            "id":"save",
            "error":{"code":-32000,"message":"settings changed; reload before applying"}
        }),
        &mut state,
    );
    assert!(
        ui.settings
            .as_ref()
            .unwrap()
            .message
            .contains("Reloading and saving again"),
        "the window says it recovers instead of asking for a restart"
    );

    let reload = ui
        .settings_retry_request()
        .expect("a stale save requests a fresh snapshot");
    assert!(matches!(reload.command, Command::GetSettings));

    ui.track("reload".into(), spore_tui::commands::Pending::Settings);
    ui.receive(
        &serde_json::json!({"id":"reload","result":{"revision":4,"entries":[]}}),
        &mut state,
    );
    assert_eq!(
        ui.settings.as_ref().unwrap().drafts["adhd"],
        serde_json::json!(true),
        "the refresh keeps the drafts that failed to save"
    );

    let retry = ui
        .settings_retry_request()
        .expect("the retry sends the drafts again");
    match retry.command {
        Command::ApplySettings(update) => {
            assert_eq!(update.revision, 4, "the retry uses the fresh revision");
            assert_eq!(update.changes["adhd"], serde_json::json!(true));
        }
        other => panic!("expected a settings save, got {other:?}"),
    }

    ui.track("again".into(), spore_tui::commands::Pending::Settings);
    ui.receive(
        &serde_json::json!({
            "id":"again",
            "error":{"code":-32000,"message":"settings changed; reload before applying"}
        }),
        &mut state,
    );
    assert_eq!(
        ui.settings.as_ref().unwrap().message,
        "settings changed; reload before applying",
        "a second rejection reports itself instead of retrying again"
    );
    assert!(ui.settings_retry_request().is_none());
}

#[test]
fn permissions_row_opens_the_file_and_directory_permissions_menu() {
    let entry: spore_protocol::settings::Setting = serde_json::from_value(serde_json::json!({
        "key": "permissions.deny_read",
        "group": "AI Capabilities",
        "value": "25 row(s)",
        "saved": null,
        "source": "default",
        "scope": "user default",
        "application": "applied by an automatic restart",
        "restriction": null,
        "choices": [],
        "kind": "action",
        "description": "Open the navigable list of blocked paths.",
        "default": null,
        "max_length": 0,
        "order": 905
    }))
    .unwrap();
    let mut window = Window {
        snapshot: Some(spore_protocol::settings::Snapshot {
            revision: 0,
            entries: vec![entry],
        }),
        ..Default::default()
    };
    window.open_group(2);
    window.section = 0;
    window.selected = 0;
    // The row names the list it opens, so the menu starts on that tab.
    assert!(matches!(
        window.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Effect::Permissions(ref list) if list == "deny_read"
    ));
}

#[test]
fn the_permissions_row_is_visible_in_the_ai_capabilities_tab() {
    // A realistic snapshot: the tab holds many rows, so ordering and sections
    // must keep the action row reachable.
    let rows = [
        ("tools", "Tools", "list"),
        ("modules", "Tools", "list"),
        ("backend", "Sandbox", "text"),
        ("sandbox_network", "Sandbox", "boolean"),
        ("read_only_roots", "Sandbox", "list"),
        ("writable_roots", "Sandbox", "list"),
        (
            "permissions.deny_read",
            "File/Directory Permissions",
            "action",
        ),
        (
            "permissions.deny_write",
            "File/Directory Permissions",
            "action",
        ),
        (
            "permissions.allow_exceptions",
            "File/Directory Permissions",
            "action",
        ),
        (
            "permissions.writable_roots",
            "File/Directory Permissions",
            "action",
        ),
        ("goals.manage", "Goals", "action"),
    ];
    let entries = rows
        .iter()
        .enumerate()
        .map(|(index, (key, _, kind))| {
            serde_json::from_value::<spore_protocol::settings::Setting>(serde_json::json!({
                "key": key,
                "group": "AI Capabilities",
                "value": "x",
                "saved": null,
                "source": "default",
                "scope": "user default",
                "application": "applied by an automatic restart",
                "restriction": null,
                "choices": [],
                "kind": kind,
                "description": "described",
                "default": "x",
                "max_length": 4096,
                "order": 900 + index,
            }))
            .unwrap()
        })
        .collect();
    let mut window = Window {
        snapshot: Some(spore_protocol::settings::Snapshot {
            revision: 0,
            entries,
        }),
        ..Default::default()
    };
    window.open_group(2);
    let keys: Vec<&str> = window
        .entries()
        .iter()
        .map(|entry| entry.key.as_str())
        .collect();
    for key in [
        "permissions.deny_read",
        "permissions.deny_write",
        "permissions.allow_exceptions",
        "permissions.writable_roots",
    ] {
        assert!(keys.contains(&key), "{key} is listed in the tab: {keys:?}");
    }
    let sections = window.sections();
    assert!(
        sections.contains(&"File/Directory Permissions"),
        "the permissions row has its own section: {sections:?}"
    );
    assert!(
        sections.contains(&"Goals"),
        "goals keeps its own section: {sections:?}"
    );
    // Enter on the row opens the menu. The cursor index is per section.
    window.select_section("File/Directory Permissions");
    let in_section = window
        .entries()
        .iter()
        .filter(|entry| entry.key.starts_with("permissions."))
        .count();
    assert_eq!(in_section, 4, "one action row per list");
    let index = window
        .entries()
        .iter()
        .position(|entry| entry.key == "permissions.deny_read")
        .unwrap();
    window.selected = index;
    assert!(
        matches!(
            window.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Effect::Permissions(_)
        ),
        "Enter on the permissions row opens the menu"
    );
}

#[test]
fn the_permissions_row_uses_its_own_name_and_section() {
    let entry: spore_protocol::settings::Setting = serde_json::from_value(serde_json::json!({
        "key": "permissions.deny_read",
        "group": "AI Capabilities",
        "value": "25 blocked, 5 read-only, 2 exception(s), 0 writable root(s)",
        "saved": null,
        "source": "default",
        "scope": "user default",
        "application": "applied by an automatic restart",
        "restriction": null,
        "choices": [],
        "kind": "action",
        "description": "Open the navigable list.",
        "default": null,
        "max_length": 0,
        "order": 905
    }))
    .unwrap();
    let mut window = Window {
        snapshot: Some(spore_protocol::settings::Snapshot {
            revision: 0,
            entries: vec![entry],
        }),
        ..Default::default()
    };
    window.open_group(2);
    let row = window.entries()[0];
    assert_eq!(row.key, "permissions.deny_read");
    // The row is named after its list, not the raw key.
    assert_eq!(
        spore_protocol::settings::title("permissions.deny_read"),
        "Blocked paths"
    );
    assert_eq!(
        spore_protocol::settings::title("permissions.writable_roots"),
        "Extra writable roots"
    );
    assert_eq!(
        spore_protocol::settings::title("goals.manage"),
        "Goal templates"
    );
    let sections = window.sections();
    assert_eq!(sections, vec!["File/Directory Permissions"]);
}

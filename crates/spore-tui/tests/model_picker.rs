use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::Command;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode, Pending, PickerKind, RailFocus},
};

fn open(models: Value) -> (Interaction, ClientState) {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(
        &json!({"id":"models","result":{"models":models}}),
        &mut state,
    );
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Models));
    (ui, state)
}

fn picker(ui: &Interaction) -> &spore_tui::commands::Picker {
    match &ui.mode {
        Mode::Picker(picker) => picker,
        _ => panic!("expected model picker"),
    }
}

fn picker_mut(ui: &mut Interaction) -> &mut spore_tui::commands::Picker {
    match &mut ui.mode {
        Mode::Picker(picker) => picker,
        _ => panic!("expected model picker"),
    }
}

fn sample() -> Value {
    json!([
        {"provider":"codex","id":"one","label":"Codex one","current":true},
        {"provider":"codex","id":"two","label":"Codex two"},
        {"provider":"claude","id":"three","label":"Claude three"},
        {"provider":"opencode","id":"four","label":"opencode four"}
    ])
}

#[test]
fn provider_rail_groups_models_and_marks_the_current_route() {
    let (ui, _) = open(sample());
    let picker = picker(&ui);
    let rows = picker.rail_rows();
    let summary: Vec<(&str, usize, bool)> = rows
        .iter()
        .map(|row| (row.label.as_str(), row.count, row.current))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("All", 4, false),
            ("codex", 2, true),
            ("claude", 1, false),
            ("opencode", 1, false)
        ]
    );
    assert!(rows[0].provider.is_none(), "All is the default row");
    assert_eq!(picker.rail.selected, 0);
    assert_eq!(picker.focus, RailFocus::Models);
    assert_eq!(picker.visible().len(), 4);
    assert!(!picker.rail_filtered());
}

#[test]
fn rail_filter_and_focus_toggle_change_the_visible_models() {
    let (mut ui, _) = open(sample());
    ui.toggle_focus();
    assert_eq!(picker(&ui).focus, RailFocus::Providers);
    ui.move_selection(1);
    assert_eq!(picker(&ui).active_provider().as_deref(), Some("codex"));
    assert_eq!(picker(&ui).visible_for_rail().len(), 2);
    assert_eq!(picker(&ui).visible().len(), 2);
    assert!(picker(&ui).rail_filtered());
    assert!(ui.choose().is_none(), "rail rows are not selectable");

    ui.move_selection(1);
    assert_eq!(picker(&ui).active_provider().as_deref(), Some("claude"));
    assert_eq!(picker(&ui).visible().len(), 1);

    // Enter on the rail focuses the model list without changing the filter.
    ui.focus_models();
    assert_eq!(picker(&ui).focus, RailFocus::Models);
    assert_eq!(picker(&ui).visible().len(), 1);

    // Toggling back twice restores the model focus.
    ui.toggle_focus();
    ui.toggle_focus();
    assert_eq!(picker(&ui).focus, RailFocus::Models);
}

#[test]
fn model_selection_still_dispatches_the_same_command() {
    let (mut ui, _) = open(sample());
    ui.toggle_focus();
    ui.move_selection(1);
    ui.focus_models();
    let action = ui.choose().expect("model action");
    assert!(
        matches!(action.command, Command::SelectModel { provider, model } if provider == "codex" && model == "one")
    );
    assert!(matches!(action.pending, Pending::Model));
}

#[test]
fn identical_model_ids_keep_distinct_providers_through_selection_and_refresh() {
    let (mut ui, mut state) = open(json!([
        {"provider":"openai","id":"shared","label":"OpenAI shared","current":true},
        {"provider":"opencode-go","id":"shared","label":"OpenCode Go shared"}
    ]));
    assert_eq!(picker(&ui).visible().len(), 2);
    ui.move_selection(1);
    let selected = Some(("opencode-go".to_owned(), "shared".to_owned()));
    assert_eq!(picker(&ui).selected_model(), selected);
    ui.picker_text('/');
    assert_eq!(picker(&ui).selected_model(), selected);
    assert!(ui.back());
    ui.track("refresh".into(), Pending::Models);
    ui.receive(
        &json!({"id":"refresh","result":{"models":[
            {"provider":"opencode-go","id":"shared","label":"OpenCode Go shared"},
            {"provider":"openai","id":"shared","label":"OpenAI shared","current":true}
        ]}}),
        &mut state,
    );
    assert_eq!(picker(&ui).selected_model(), selected);
    let action = ui.choose().unwrap();
    assert!(matches!(
        action.command,
        Command::SelectModel { provider, model }
            if provider == "opencode-go" && model == "shared"
    ));
    assert!(matches!(action.pending, Pending::Model));
}

#[test]
fn search_spans_providers_and_clearing_restores_the_rail_filter() {
    let (mut ui, _) = open(sample());
    ui.toggle_focus();
    ui.move_selection(1);
    ui.move_selection(1);
    ui.focus_models();
    assert_eq!(picker(&ui).active_provider().as_deref(), Some("claude"));
    assert_eq!(picker(&ui).visible().len(), 1);

    ui.picker_text('/');
    assert!(picker(&ui).searching);
    assert!(picker(&ui).is_searching_all());
    assert_eq!(picker(&ui).visible().len(), 4, "search bypasses the rail");

    for character in "codex".chars() {
        ui.picker_text(character);
    }
    assert_eq!(picker(&ui).visible().len(), 2);
    assert!(picker(&ui).visible().iter().all(|index| {
        picker(&ui).items[*index]
            .model
            .as_ref()
            .is_some_and(|model| model.provider == "codex")
    }));

    assert!(ui.back());
    assert!(!picker(&ui).searching);
    assert_eq!(picker(&ui).active_provider().as_deref(), Some("claude"));
    assert_eq!(picker(&ui).visible().len(), 1);
}

#[test]
fn search_preserves_selection_when_the_model_stays_visible() {
    let (mut ui, _) = open(sample());
    ui.move_selection(1);
    let selected = picker(&ui).selected_model();
    assert_eq!(
        selected
            .as_ref()
            .map(|(provider, id)| (provider.as_str(), id.as_str())),
        Some(("codex", "two"))
    );
    ui.picker_text('/');
    assert_eq!(picker(&ui).selected_model(), selected);
    assert!(ui.back());
    assert_eq!(picker(&ui).selected_model(), selected);
}

#[test]
fn refresh_restores_selection_by_provider_and_id() {
    let (mut ui, mut state) = open(sample());
    ui.move_selection(1);
    let selected = picker(&ui).selected_model();
    ui.track("refresh".into(), Pending::Models);
    ui.receive(
        &json!({"id":"refresh","result":{"models":[
            {"provider":"claude","id":"three","label":"Claude three"},
            {"provider":"codex","id":"two","label":"Codex two"},
            {"provider":"codex","id":"one","label":"Codex one","current":true}
        ]}}),
        &mut state,
    );
    assert_eq!(picker(&ui).selected_model(), selected);
}

#[test]
fn metadata_is_parsed_when_present_and_omitted_when_absent() {
    let (ui, _) = open(json!([
        {"provider":"claude","id":"rich","label":"Rich","context_window":200000,"cost":"$3/15","auth":"subscription","current":true},
        {"provider":"openai","id":"plain","label":"Plain"}
    ]));
    let picker = picker(&ui);
    let rich = picker.items[0].model.as_ref().unwrap();
    assert_eq!(rich.context_window, Some(200_000));
    assert_eq!(rich.cost.as_deref(), Some("$3/15"));
    assert_eq!(rich.auth.as_deref(), Some("subscription"));
    assert!(rich.current);
    assert_eq!(rich.detail(), "200k · $3/15 · subscription");

    let plain = picker.items[1].model.as_ref().unwrap();
    assert_eq!(plain.context_window, None);
    assert_eq!(plain.cost, None);
    assert_eq!(plain.auth, None);
    assert!(!plain.current);
    assert!(
        plain.detail().is_empty(),
        "absent metadata is not fabricated"
    );
}

#[test]
fn metadata_rejects_endpoints_keys_tokens_and_secrets() {
    let (ui, _) = open(json!([
        {"provider":"custom","id":"safe","label":"Safe","auth":"API billing"},
        {"provider":"custom","id":"url","label":"Url","auth":"https://secret.example/v1"},
        {"provider":"custom","id":"key","label":"Key","auth":"api_key sk-secret"},
        {"provider":"custom","id":"token","label":"Token","billing":"bearer abc123"}
    ]));
    let picker = picker(&ui);
    assert_eq!(
        picker.items[0].model.as_ref().unwrap().auth.as_deref(),
        Some("API billing")
    );
    for choice in &picker.items[1..] {
        assert_eq!(choice.model.as_ref().unwrap().auth, None);
        assert!(choice.model.as_ref().unwrap().detail().is_empty());
    }
    let debug = format!(
        "{:?}",
        picker
            .items
            .iter()
            .filter_map(|choice| choice.model.as_ref())
            .collect::<Vec<_>>()
    );
    for secret in ["secret.example", "sk-secret", "abc123"] {
        assert!(!debug.contains(secret), "secret leaked: {secret}");
    }
}

fn render(ui: &Interaction, state: &ClientState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, state, &Editor::default(), 0, ui);
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn model_picker_renders_rail_list_and_hint_at_all_supported_sizes() {
    let (ui, state) = open(sample());
    for (width, height) in [(60, 16), (80, 24), (100, 40), (120, 40)] {
        let content = render(&ui, &state, width, height);
        assert!(
            content.contains("All (4)"),
            "missing rail at {width}x{height}"
        );
        assert!(
            content.contains("codex"),
            "missing provider at {width}x{height}"
        );
        assert!(
            content.contains("Codex one"),
            "missing model at {width}x{height}"
        );
        assert!(
            content.contains("Enter select") && content.contains("Esc back"),
            "missing model hint at {width}x{height}"
        );
        assert!(
            content.contains("models · All"),
            "missing count at {width}x{height}"
        );
    }
}

#[test]
fn search_rendering_hides_the_rail_and_prefixes_providers() {
    let (mut ui, state) = open(sample());
    ui.picker_text('/');
    for character in "codex".chars() {
        ui.picker_text(character);
    }
    let content = render(&ui, &state, 100, 40);
    assert!(content.contains("2 results · all providers"));
    assert!(content.contains("codex · Codex one"));
    assert!(!content.contains("All (4)"), "rail is hidden during search");
}

#[test]
fn short_terminals_do_not_panic() {
    let (ui, state) = open(sample());
    for (width, height) in [(16, 5), (32, 10), (60, 16)] {
        let _ = render(&ui, &state, width, height);
    }
}

#[test]
fn non_model_pickers_keep_their_single_list_rendering() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    let content = render(&ui, &state, 80, 24);
    assert!(content.contains("Subscription"));
    assert!(content.contains("API Keys"));
    assert!(content.contains("Esc back | Enter select"));
    assert!(!content.contains("providers ·"));
}

#[test]
fn rail_focus_marker_moves_without_losing_the_model_selection() {
    let (mut ui, _) = open(sample());
    picker_mut(&mut ui).selected = 2;
    ui.toggle_focus();
    assert_eq!(picker(&ui).focus, RailFocus::Providers);
    assert_eq!(
        picker(&ui).selected_model(),
        Some(("claude".into(), "three".into()))
    );
    ui.move_selection(1);
    assert_eq!(picker(&ui).active_provider().as_deref(), Some("codex"));
    assert_eq!(picker(&ui).visible().len(), 2);
}

#[test]
fn pasted_text_searches_the_open_picker() {
    let (mut ui, _state) = open(sample());
    ui.picker_paste("codex\ttwo");
    assert!(picker(&ui).searching, "paste starts a search");
    assert_eq!(
        picker(&ui).filter,
        "codextwo",
        "control characters are dropped"
    );
    assert_eq!(picker(&ui).selected, 0);
    // The paste is a menu input, so it never reaches the composer.
    assert!(ui.paste_into_menu("three"));
    assert_eq!(picker(&ui).filter, "codextwothree");
    // The filter stays bounded.
    ui.picker_paste(&"x".repeat(200));
    assert_eq!(picker(&ui).filter.chars().count(), 128);
}

#[test]
fn menus_claim_paste_and_the_composer_does_not() {
    let (ui, _state) = open(sample());
    assert!(ui.menu_accepts_paste(), "a picker owns pasted text");
    let mut plain = Interaction::default();
    assert!(
        !plain.menu_accepts_paste(),
        "the composer keeps paste in chat"
    );
    plain.settings = Some(Default::default());
    assert!(
        plain.menu_accepts_paste(),
        "an open settings window owns it"
    );
}

#[test]
fn a_state_notification_after_unpin_updates_the_footer_without_another_prompt() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"provider":"codex","model":"one","route_role":"pinned"}));
    let before = spore_tui::footer::rows(&state, 200, std::time::Instant::now());
    assert!(before[1].contains("codex/one"), "{}", before[1]);
    let notification = spore_protocol::notification(&spore_protocol::Event {
        sequence: 1,
        turn_id: None,
        kind: spore_protocol::EventKind::State {
            snapshot: spore_protocol::StateSnapshot::from_json(json!({
                "provider": "deepseek",
                "model": "deepseek-v4.1-flash",
                "route_role": "secondary"
            })),
        },
    });
    state
        .handle(notification)
        .expect("state notification applies");
    assert_eq!(state.snapshot["model"], "deepseek-v4.1-flash");
    let row = spore_tui::footer::rows(&state, 200, std::time::Instant::now())[1].clone();
    assert!(row.contains("deepseek/deepseek-v4.1-flash"), "{row}");
    assert!(!row.contains("codex/one"), "{row}");
}

#[test]
fn the_model_response_snapshot_updates_the_footer() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot =
        serde_json::json!({"provider": "codex", "model": "old", "route_role": "primary"});
    ui.track("select".into(), Pending::Model);
    // The host answers a selection with the applied route as a full snapshot.
    let reply = serde_json::json!({"id":"select","result":{"session":"s","provider":"opencode-go","model":"deepseek-v4.1-flash","route_role":"tertiary"}});
    ui.receive(&reply, &mut state);
    state.handle(reply).unwrap();
    let row = spore_tui::footer::rows(&state, 200, std::time::Instant::now())[1].clone();
    assert!(row.contains("opencode-go/deepseek-v4.1-flash"), "{row}");
    assert!(!row.contains("codex/old"), "{row}");
    assert_eq!(state.snapshot["route_role"], "tertiary");
}

#[test]
fn a_queued_model_response_leaves_the_footer_alone() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot =
        serde_json::json!({"provider": "codex", "model": "old", "route_role": "primary"});
    ui.track("select".into(), Pending::Model);
    // A selection made mid-turn is queued; the running route is unchanged.
    ui.receive(
        &serde_json::json!({"id":"select","result":{"deferred":true,"message":"queued"}}),
        &mut state,
    );
    let row = spore_tui::footer::rows(&state, 200, std::time::Instant::now())[1].clone();
    assert!(row.contains("codex/old"), "{row}");
    assert!(
        state
            .command_note
            .as_deref()
            .unwrap_or_default()
            .contains("queued")
    );
}

#[test]
fn a_letter_does_not_start_a_model_search() {
    let (mut ui, _) = open(sample());
    ui.picker_text('a');
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Models));
    let picker = picker(&ui);
    assert!(!picker.searching, "E1: only `/` starts a model search");
    assert_eq!(picker.filter, "");
    assert_eq!(picker.visible().len(), 4, "E1: the list stays complete");
    assert!(ui.can_add_model(), "a typed letter keeps the picker idle");
}

#[test]
fn enter_after_a_slash_search_selects_the_matching_model() {
    let (mut ui, _) = open(sample());
    ui.picker_text('/');
    ui.picker_text('a');
    let action = ui.choose().expect("model selection");
    assert!(matches!(action.command, Command::SelectModel { .. }));
    assert!(!matches!(ui.mode, Mode::Picker(p) if p.kind == PickerKind::Accounts));
}

#[test]
fn a_query_without_a_match_shows_an_empty_list() {
    let (mut ui, _) = open(sample());
    for character in "/zzz".chars() {
        ui.picker_text(character);
    }
    assert!(picker(&ui).visible().is_empty());
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Models));
}

#[test]
fn slash_searches_all_providers_before_a_letter_narrows_it() {
    let (mut ui, _) = open(sample());
    ui.picker_text('/');
    assert_eq!(picker(&ui).visible().len(), 4);
    ui.picker_text('z');
    assert!(picker(&ui).visible().is_empty());
}

#[test]
fn escape_clears_the_model_filter_and_restores_the_selection() {
    let (mut ui, _) = open(sample());
    ui.picker_text('/');
    ui.picker_text('a');
    assert_eq!(picker(&ui).filter, "a");
    assert!(ui.back());
    let picker = picker(&ui);
    assert!(!picker.searching);
    assert!(picker.filter.is_empty());
}

#[test]
fn pasted_text_searches_like_typed_text_and_stops_at_128_characters() {
    let (mut ui, _) = open(sample());
    ui.picker_paste("claude");
    assert_eq!(picker(&ui).filter, "claude");
    let long = "a".repeat(200);
    ui.picker_paste(&long);
    assert_eq!(picker(&ui).filter.chars().count(), 128);
}

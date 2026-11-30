use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode, Pending, PickerKind},
};

fn ready_state() -> ClientState {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({
        "session":"source",
        "workspace":"/workspace",
        "page_count":2,
        "page":{"index":1,"prompt_id":5,"archived":false,"favorite":false},
        "messages":[{"role":"user","text":"conversation marker stays behind"}],
        "usage":{"input_tokens":1,"output_tokens":2}
    }));
    state.ready = true;
    state
}

fn tree_result() -> serde_json::Value {
    json!({
        "id":"tree",
        "result":{
            "current":"source",
            "root":"source",
            "label":"source",
            "branches":[
                {"session":"source","label":"source","parent":null,"created":10,"model":"codex/gpt","status":"idle","pages":2,"preview":"conversation marker","current":true},
                {"session":"feature","label":"feature branch","parent":"source","created":20,"model":"codex/gpt","status":"saved","pages":1,"preview":"old answer","current":false}
            ],
            "pages":[
                {"page":1,"prompt_id":2,"archived":false,"favorite":false,"current":false,"preview":"old prompt"},
                {"page":2,"prompt_id":5,"archived":false,"favorite":true,"current":true,"preview":"new prompt"}
            ],
            "truncated":false
        }
    })
}

#[test]
fn branch_rewind_and_tree_dispatch_from_the_command_table() {
    let mut state = ready_state();
    let mut ui = Interaction::default();
    assert!(
        ui.submit("/branch feature work", &mut state)
            .unwrap()
            .is_some_and(|action| matches!(
                action.command,
                Command::BranchSession { ref session, page, ref name }
                    if session == "source" && page == 2 && name.as_deref() == Some("feature work")
            ))
    );

    let action = ui.submit("/rewind 1", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        Command::RewindSession { ref session, page } if session == "source" && page == 1
    ));

    let action = ui.submit("/rewind", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::SessionTree { ref session } if session == "source"));
    assert!(matches!(action.pending, Pending::RewindPicker));

    let action = ui.submit("/tree", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::SessionTree { ref session } if session == "source"));
    assert!(matches!(action.pending, Pending::Tree));
}

#[test]
fn branch_confirmation_requires_explicit_accept_and_cancel_keeps_the_source() {
    let mut state = ready_state();
    let mut ui = Interaction::default();
    state.busy = true;
    assert!(ui.submit("/branch safety", &mut state).unwrap().is_none());
    assert!(ui.confirming());
    assert!(ui.instructions().join(" ").contains("Continue?"));
    assert!(ui.confirm(false).is_none());
    assert!(!ui.confirming());
    assert_eq!(state.snapshot["session"], "source");

    assert!(ui.submit("/branch safety", &mut state).unwrap().is_none());
    let action = ui.confirm(true).unwrap();
    assert!(matches!(
        action.command,
        Command::BranchSession { ref session, page, ref name }
            if session == "source" && page == 2 && name.as_deref() == Some("safety")
    ));
    assert!(!ui.confirming());
}

#[test]
fn branch_rejects_a_detached_page_without_creating_a_request() {
    let mut state = ready_state();
    state.pages.detached = true;
    let mut ui = Interaction::default();
    assert!(ui.submit("/branch feature", &mut state).unwrap().is_none());
    assert!(!ui.confirming());
    assert!(
        state
            .notes
            .iter()
            .any(|note| note.contains("Detached pages cannot be branched")),
        "{:?}",
        state.notes
    );
}

#[test]
fn tree_picker_switches_branches_and_rewind_picker_forks_a_page() {
    let mut state = ready_state();
    let mut ui = Interaction::default();
    let action = ui.submit("/tree", &mut state).unwrap().unwrap();
    ui.track("tree".into(), action.pending);
    ui.receive(&tree_result(), &mut state);
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Tree));
    ui.move_selection(1);
    let action = ui.choose().unwrap();
    assert!(matches!(
        action.command,
        Command::Resume { ref session } if session == "feature"
    ));
    assert!(matches!(action.pending, Pending::Resume));

    let action = ui.submit("/rewind", &mut state).unwrap().unwrap();
    ui.track("tree2".into(), action.pending);
    let mut response = tree_result();
    response["id"] = json!("tree2");
    ui.receive(&response, &mut state);
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Rewind));
    ui.move_selection(-1);
    let action = ui.choose().unwrap();
    assert!(matches!(
        action.command,
        Command::RewindSession { ref session, page } if session == "source" && page == 1
    ));
    assert!(matches!(action.pending, Pending::Rewind));
}

#[test]
fn branch_result_and_state_event_replace_the_session_but_keep_the_source() {
    let mut state = ready_state();
    let mut ui = Interaction::default();
    let action = ui.submit("/branch feature", &mut state).unwrap().unwrap();
    ui.track("branch".into(), action.pending);
    let result = json!({
        "id":"branch",
        "result":{
            "session":"feature",
            "workspace":"/workspace",
            "page_count":2,
            "page":{"index":1,"prompt_id":5,"archived":false,"favorite":false},
            "messages":[{"role":"user","text":"new branch history"}],
            "branch":{"session":"feature","source":"source","page":2,"prompt_id":5,"label":"feature","tools_replayed":false},
            "usage":{"input_tokens":1,"output_tokens":2}
        }
    });
    ui.receive(&result, &mut state);
    state.handle(result).unwrap();
    assert_eq!(state.snapshot["session"], "feature");
    assert_eq!(state.pages.index, Some(1));
    assert!(
        state
            .command_note
            .as_deref()
            .is_some_and(|note| note.contains("Branched: feature"))
    );
    assert!(
        state
            .command_note
            .as_deref()
            .is_some_and(|note| note.contains("page 2"))
    );
    assert!(state.notes.is_empty());

    let event = json!({
        "jsonrpc":"2.0",
        "method":"event",
        "params":{
            "sequence":1,
            "turn_id":null,
            "event":"state",
            "data":{"snapshot":{"session":"second","workspace":"/workspace","page_count":1,"page":{"index":0,"prompt_id":1},"messages":[]}}
        }
    });
    state.handle(event).unwrap();
    assert_eq!(state.snapshot["session"], "second");
    assert_eq!(state.pages.total, 1);
}

#[test]
fn rewind_result_is_a_transient_command_notice() {
    let mut state = ready_state();
    let mut ui = Interaction::default();
    let action = ui.submit("/rewind 1", &mut state).unwrap().unwrap();
    ui.track("rewind".into(), action.pending);
    ui.receive(
        &json!({"id":"rewind","result":{"session":"source","branch":{"page":1,"label":"older"}}}),
        &mut state,
    );
    let note = state
        .command_note
        .as_deref()
        .expect("rewind command result");
    assert!(note.contains("Rewound: source"));
    assert!(note.contains("page 1"));
    assert!(note.contains("older"));
    assert!(state.notes.is_empty());
}

fn render(ui: &Interaction, state: &ClientState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_with_graphics(frame, state, &Editor::default(), 0, ui, false);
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
fn tree_overlay_stays_width_safe_and_keeps_the_conversation_behind_it() {
    let mut state = ready_state();
    state.preferences.colors = false;
    let mut ui = Interaction::default();
    let action = ui.submit("/tree", &mut state).unwrap().unwrap();
    ui.track("tree".into(), action.pending);
    ui.receive(&tree_result(), &mut state);

    for width in [60, 80, 100, 120] {
        let text = render(&ui, &state, width, 40);
        assert!(text.contains("Session tree"), "{width}");
        assert!(text.contains("feature branch"), "{width}");
        assert!(text.contains("Page 1"), "{width}");
        assert!(text.contains("Enter switch/resume"), "{width}");
    }
    let text = render(&ui, &state, 120, 40);
    assert!(text.contains("conversation marker stays behind"));
}

#[test]
fn confirmation_overlay_is_width_safe_and_preserves_the_conversation() {
    let mut state = ready_state();
    state.preferences.colors = false;
    state.busy = true;
    let mut ui = Interaction::default();
    assert!(ui.submit("/branch safety", &mut state).unwrap().is_none());
    for width in [60, 80, 100, 120] {
        let text = render(&ui, &state, width, 40);
        assert!(text.contains("Confirm branch"), "{width}");
        assert!(text.contains("Enter/y confirm"), "{width}");
    }
    let text = render(&ui, &state, 120, 40);
    assert!(text.contains("conversation marker stays behind"));
}

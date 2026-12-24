use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::{ClientState, sections::Kind};

fn event(state: &mut ClientState, sequence: u64, turn: &str, kind: EventKind) {
    state
        .apply(Event {
            sequence,
            turn_id: Some(turn.into()),
            kind,
        })
        .unwrap();
}
fn side_page(state: &mut ClientState, sections: serde_json::Value) {
    state.pages.load_from(&json!({"index":0,"total":1,"prompt_id":1,"text":"question","offset":0,"next_offset":null,"blocks":sections}), false, Some("side-session".into())).unwrap();
}
#[test]
fn side_deltas_render_immediately_without_changing_the_main_turn() {
    let mut state = ClientState::default();
    state.ready = true;
    state.active_turn = Some("main-turn".into());
    state.busy = true;
    state.detached_turn = Some("side-turn".into());
    state.side_turn = Some("side-turn".into());
    state.pages.begin_detached();
    state.pages.detach("side-session");
    state.pages.designate(
        &spore_protocol::Page {
            index: 0,
            prompt_id: 1,
            archived: Some(false),
            favorite: false,
            detached: true,
        },
        1,
    );
    state.pages.begin_stream("side-session", "side-turn");
    // Deltas can race ahead of the initial page read. Keep them until it loads.
    event(
        &mut state,
        1,
        "side-turn",
        EventKind::TextDelta {
            text: "first ".into(),
        },
    );
    side_page(&mut state, json!([{ "kind":"user","text":"question" }]));
    let blocks = state.section_blocks();
    assert!(blocks.iter().any(|b| b.section.text == "first "));
    event(
        &mut state,
        2,
        "side-turn",
        EventKind::TextDelta {
            text: "second".into(),
        },
    );
    event(
        &mut state,
        3,
        "side-turn",
        EventKind::ReasoningDelta {
            text: "side reasoning".into(),
        },
    );
    let blocks = state.section_blocks();
    assert!(
        blocks
            .iter()
            .any(|b| b.section.kind == Kind::Assistant && b.section.text == "first second")
    );
    assert!(
        blocks
            .iter()
            .any(|b| b.section.kind == Kind::Thinking && b.section.text == "side reasoning")
    );
    assert_eq!(state.active_turn.as_deref(), Some("main-turn"));
    assert!(state.busy);
    assert!(
        !state
            .entries
            .iter()
            .any(|entry| entry.text.contains("side reasoning"))
    );
    event(
        &mut state,
        4,
        "side-turn",
        EventKind::TurnFinished {
            text: "first second".into(),
            status: "completed".into(),
            prompt_id: Some(1),
            elapsed_ms: None,
        },
    );
    assert_eq!(state.active_turn.as_deref(), Some("main-turn"));
    assert!(state.busy);
    assert!(state.pages.take_detached_read().is_some());
    side_page(
        &mut state,
        json!([{ "kind":"user","text":"question" },{ "kind":"assistant","text":"first second" }]),
    );
    assert!(state.pages.live.is_none());
    assert_eq!(
        state
            .section_blocks()
            .iter()
            .filter(|b| b.section.text == "first second")
            .count(),
        1
    );
}

#[test]
fn navigating_away_hides_side_deltas_without_discarding_them() {
    let mut state = ClientState::default();
    state.pages.begin_stream("side-session", "side-turn");
    state
        .pages
        .load(
            &json!({"index":0,"total":1,"text":"main page","offset":0,"next_offset":null}),
            false,
        )
        .unwrap();
    event(
        &mut state,
        1,
        "side-turn",
        EventKind::TextDelta {
            text: "private side answer".into(),
        },
    );
    assert!(
        !state
            .section_blocks()
            .iter()
            .any(|b| b.section.text.contains("private side answer"))
    );
    side_page(&mut state, json!([{ "kind":"user","text":"question" }]));
    assert!(
        state
            .section_blocks()
            .iter()
            .any(|b| b.section.text == "private side answer")
    );
}

#[test]
fn side_retry_discards_partial_output_and_failure_keeps_the_main_turn_running() {
    let mut state = ClientState::default();
    state.active_turn = Some("main-turn".into());
    state.busy = true;
    state.side_turn = Some("side-turn".into());
    state.detached_turn = Some("side-turn".into());
    state.pages.begin_detached();
    state.pages.detach("side-session");
    state.pages.designate(
        &spore_protocol::Page {
            index: 0,
            prompt_id: 1,
            archived: Some(false),
            favorite: false,
            detached: true,
        },
        1,
    );
    state.pages.begin_stream("side-session", "side-turn");
    side_page(&mut state, json!([{ "kind":"user","text":"question" }]));
    assert!(
        state
            .pages
            .live_sections()
            .iter()
            .any(|section| section.text.contains("Waiting"))
    );
    event(
        &mut state,
        1,
        "side-turn",
        EventKind::TextDelta {
            text: "discard é".into(),
        },
    );
    event(
        &mut state,
        2,
        "side-turn",
        EventKind::ReasoningDelta {
            text: "old thought".into(),
        },
    );
    event(
        &mut state,
        3,
        "side-turn",
        EventKind::ResponseDiscarded {
            text_bytes: "discard é".len(),
            reasoning_bytes: "old thought".len(),
        },
    );
    assert!(
        !state
            .section_blocks()
            .iter()
            .any(|block| block.section.text.contains("discard")
                || block.section.text.contains("old thought"))
    );
    event(
        &mut state,
        4,
        "side-turn",
        EventKind::TextDelta {
            text: "replacement".into(),
        },
    );
    assert!(
        state
            .pages
            .live_sections()
            .iter()
            .any(|section| section.text == "replacement")
    );
    event(
        &mut state,
        5,
        "side-turn",
        EventKind::TurnFinished {
            text: "side request cancelled".into(),
            status: "cancelled".into(),
            prompt_id: Some(1),
            elapsed_ms: None,
        },
    );
    assert_eq!(state.active_turn.as_deref(), Some("main-turn"));
    assert!(state.busy);
    assert!(state.side_turn.is_none());
    assert!(state.detached_turn.is_none());
    assert!(state.pages.take_detached_read().is_some());
    side_page(&mut state, json!([{ "kind":"user","text":"question" }]));
    // No completed answer was saved. Keep the bounded failure diagnostic,
    // not the discarded partial answer, while the pending page is shown.
    let live = state.pages.live.as_ref().unwrap();
    assert!(live.finished);
    assert_eq!(live.text, "side request cancelled");
    assert!(live.reasoning.is_empty());
}

#[test]
fn side_live_buffers_bound_multibyte_deltas_and_final_text() {
    let mut pager = spore_tui::pages::Pager::default();
    pager.begin_stream("side-session", "side-turn");
    let text = format!("a{}", "é".repeat(1024 * 1024));
    assert!(pager.stream_delta("side-turn", &text, false));
    assert!(pager.stream_delta("side-turn", &text, true));
    let live = pager.live.as_ref().unwrap();
    assert!(live.text.len() <= 1024 * 1024);
    assert!(live.reasoning.len() <= 1024 * 1024);
    pager.finish_stream("side-turn", &text);
    assert!(pager.live.as_ref().unwrap().text.len() <= 1024 * 1024);
}

#[test]
fn continuing_an_older_side_thread_targets_that_thread_instead_of_the_newest_slot() {
    let mut pager = spore_tui::pages::Pager::default();
    for session in ["older-side", "newer-side"] {
        pager.begin_detached();
        pager.detach(session);
        pager.designate(
            &spore_protocol::Page {
                index: 0,
                prompt_id: 1,
                archived: Some(false),
                favorite: false,
                detached: true,
            },
            1,
        );
    }
    pager.begin_stream("older-side", "continuation");
    pager.read_detached_next();
    assert_eq!(pager.detached_target(), Some(("older-side", 0)));
    assert_eq!(pager.take_detached_read(), Some(("older-side".into(), 0)));
    assert_eq!(pager.latest_detached_label(), Some((1, 1, 1)));
}

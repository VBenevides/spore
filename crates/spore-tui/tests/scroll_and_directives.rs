//! Long interactions must stay scrollable back to the first question, and a
//! trailing `//send-queue` must queue only the message it is attached to. A
//! single slash is a command only where it opens the message.

use serde_json::json;
use spore_tui::{
    ClientState, Entry, TRANSCRIPT_WINDOW,
    commands::{Interaction, SendMode},
};

fn entry(index: usize) -> Entry {
    Entry {
        role: "user".into(),
        text: format!("question {index}"),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    }
}

fn tool_entry(index: usize) -> Entry {
    Entry {
        role: "tool".into(),
        text: format!("output {index}"),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    }
}

#[test]
fn scrolling_to_the_top_reveals_older_transcript_entries() {
    let mut state = ClientState::default();
    for index in 0..1000 {
        state.entries.push(entry(index));
    }
    assert_eq!(state.transcript_window(), TRANSCRIPT_WINDOW);

    // The renderer reported a scroll bound for the current window.
    state.transcript_max_scroll.set(40);
    for _ in 0..4 {
        state.scroll_up(10);
    }
    assert_eq!(
        state.transcript_scroll, 40,
        "scrolling stops at the window top"
    );

    // One more press at the top widens the window and stays pinned there.
    state.scroll_up(10);
    assert!(
        state.transcript_window() > TRANSCRIPT_WINDOW,
        "the window must grow so older turns stay reachable"
    );
    assert_eq!(
        state.transcript_scroll,
        u16::MAX,
        "the view stays pinned to the new top"
    );
}

#[test]
fn the_window_stops_growing_at_the_oldest_entry() {
    let mut state = ClientState::default();
    for index in 0..TRANSCRIPT_WINDOW {
        state.entries.push(entry(index));
    }
    state.transcript_max_scroll.set(10);
    state.transcript_scroll = 10;
    state.scroll_up(10);
    assert_eq!(
        state.transcript_window(),
        TRANSCRIPT_WINDOW,
        "there is nothing older to reveal"
    );
    assert_eq!(state.transcript_scroll, 10);
}

#[test]
fn jumping_to_the_first_line_also_reaches_the_question_that_opened_it() {
    let mut state = ClientState::default();
    for index in 0..100 {
        state.entries.push(tool_entry(index));
    }
    state.entries.push(entry(100));
    for index in 300..800 {
        state.entries.push(tool_entry(index));
    }

    // The renderer starts at the newest entries, so the question sits far
    // above the window until the jump grows it.
    state.transcript_max_scroll.set(40);
    state.scroll_page_top();

    assert_eq!(
        state.transcript_window(),
        501,
        "the window reaches back exactly to the question"
    );
    assert_eq!(state.transcript_scroll, u16::MAX, "the renderer clamps it");
}

#[test]
fn a_trailing_send_queue_queues_the_message_without_changing_the_mode() {
    let mut state = ClientState::default();
    state.ready = true;
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-1"});
    let mut interaction = Interaction::default();

    let action = interaction
        .submit("explain the parser\n//send-queue", &mut state)
        .expect("a trailing directive is accepted");

    assert!(action.is_none(), "the message must not steer immediately");
    assert_eq!(
        state
            .queued
            .iter()
            .map(|queued| queued.text.as_str())
            .collect::<Vec<_>>(),
        ["explain the parser"]
    );
    assert_eq!(
        interaction.send_mode(),
        SendMode::Steer,
        "a trailing directive must not change the persistent mode"
    );
}

#[test]
fn an_inline_double_slash_directive_queues_the_whole_line() {
    let mut state = ClientState::default();
    state.ready = true;
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-1"});
    let mut interaction = Interaction::default();

    let action = interaction
        .submit("explain the parser //send-queue", &mut state)
        .expect("an inline trailing directive is accepted");

    assert!(action.is_none());
    assert_eq!(
        state
            .queued
            .iter()
            .map(|queued| queued.text.as_str())
            .collect::<Vec<_>>(),
        ["explain the parser"]
    );
}

#[test]
fn a_single_slash_mention_inside_a_sentence_stays_text() {
    let mut state = ClientState::default();
    state.ready = true;
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-1"});
    let mut interaction = Interaction::default();

    let action = interaction
        .submit("the parser drops /send-queue here", &mut state)
        .expect("a mid-sentence mention is plain text")
        .expect("plain Enter steers while a turn runs");
    let spore_protocol::Command::Steer(input) = action.command else {
        panic!("expected steering");
    };
    assert_eq!(input.text, "the parser drops /send-queue here");
    assert!(state.queued.is_empty());
    assert_eq!(
        interaction.send_mode(),
        SendMode::Steer,
        "the persistent mode must not change"
    );
}

#[test]
fn an_own_line_single_slash_command_still_needs_the_double_slash_after_text() {
    let mut state = ClientState::default();
    state.ready = true;
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-1"});
    let mut interaction = Interaction::default();

    let action = interaction
        .submit("explain the parser\n/send-queue", &mut state)
        .expect("the line is ordinary text")
        .expect("ordinary text steers");
    let spore_protocol::Command::Steer(input) = action.command else {
        panic!("expected steering");
    };
    assert_eq!(input.text, "explain the parser\n/send-queue");
    assert!(state.queued.is_empty());
}

#[test]
fn send_commands_without_a_message_do_not_change_the_mode() {
    let mut state = ClientState::default();
    state.ready = true;
    let mut interaction = Interaction::default();
    for command in ["/send-queue", "/send-steer"] {
        assert!(interaction.submit(command, &mut state).is_err());
        assert_eq!(interaction.send_mode(), SendMode::Steer);
    }
    assert!(state.queued.is_empty());
}

#[test]
fn a_trailing_send_steer_steers_one_message_while_queue_mode_is_active() {
    let mut state = ClientState::default();
    state.ready = true;
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-1"});
    let mut interaction = Interaction::default();
    interaction
        .submit("/send-queue always", &mut state)
        .unwrap();
    let action = interaction
        .submit("be brief\n//send-steer", &mut state)
        .expect("a trailing steer directive is accepted")
        .expect("steering must send a command now");
    assert!(matches!(action.command, spore_protocol::Command::Steer(_)));
    assert_eq!(
        interaction.send_mode(),
        SendMode::Queue,
        "the persistent mode stays queue"
    );
}

use serde_json::json;
use spore_protocol::*;
use spore_tui::{ClientState, Editor, sanitize};

#[test]
fn terminal_output_cannot_emit_control_sequences() {
    assert_eq!(
        sanitize("hello\u{1b}]52;c;secret\u{7}"),
        "hello]52;c;secret"
    );
}
#[test]
fn final_snapshot_does_not_duplicate_streamed_text() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("turn".into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("turn".into()),
            kind: EventKind::TextDelta {
                text: "hello".into(),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 3,
            turn_id: Some("turn".into()),
            kind: EventKind::TurnFinished {
                text: "hello".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        })
        .unwrap();
    assert_eq!(state.transcript.text("turn"), Some("hello"));
    assert!(!state.busy);
    assert!(
        state
            .apply(Event {
                sequence: 5,
                turn_id: None,
                kind: EventKind::TurnStarted
            })
            .is_err()
    );
}

#[test]
fn a_withdrawn_prompt_leaves_the_live_transcript() {
    let mut state = ClientState::default();
    state.submitted("forget me");
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("turn".into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("turn".into()),
            kind: EventKind::PromptWithdrawn { prompt_id: 1 },
        })
        .unwrap();
    assert!(
        !state.display().contains("forget me"),
        "the withdrawn prompt stayed visible: {}",
        state.display()
    );
    assert!(state.entries.is_empty());
    assert!(!state.busy);
    assert!(state.active_turn.is_none());
}

#[test]
fn rejected_event_sequences_cannot_start_activity_or_update_usage() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::Usage {
                input_tokens: 7,
                output_tokens: 3,
                cache_read_tokens: 2,
                cache_write_tokens: 1,
            },
        })
        .unwrap();
    let duplicate = Event {
        sequence: 1,
        turn_id: Some("unexpected".into()),
        kind: EventKind::TextDelta {
            text: "ignored".into(),
        },
    };
    assert_eq!(state.apply(duplicate).unwrap(), None);
    assert!(
        state
            .apply(Event {
                sequence: 3,
                turn_id: Some("unexpected".into()),
                kind: EventKind::TextDelta { text: "gap".into() },
            })
            .is_err()
    );
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::AccountsState {
                accounts: Vec::new(),
            },
        })
        .unwrap();
    assert!(!state.busy);
    assert!(state.active_turn.is_none());
    assert_eq!(state.context_tokens, 10);
    assert_eq!(state.input_tokens, 7);
    assert_eq!(state.output_tokens, 3);
    assert_eq!(state.cache_read_tokens, 2);
    assert_eq!(state.cache_write_tokens, 1);
    assert!(state.entries.is_empty());
}

#[test]
fn a_detached_side_turn_does_not_end_the_running_turn() {
    let mut state = ClientState::default();
    let side_finish = EventKind::TurnFinished {
        text: "side answer".into(),
        status: "completed".into(),
        prompt_id: None,
        elapsed_ms: None,
    };
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (2, EventKind::TurnStarted),
        (
            3,
            EventKind::TextDelta {
                text: "side answer".into(),
            },
        ),
        (4, side_finish),
    ] {
        let turn_id = if sequence == 1 { "main" } else { "side" };
        state
            .apply(Event {
                sequence,
                turn_id: Some(turn_id.into()),
                kind,
            })
            .unwrap();
    }
    // The side answer keeps its own entry, but the turn the composer reports is
    // still the main one and it is still running.
    assert_eq!(state.transcript.text("side"), Some("side answer"));
    assert_eq!(state.active_turn.as_deref(), Some("main"));
    assert!(state.busy);

    state
        .apply(Event {
            sequence: 5,
            turn_id: Some("main".into()),
            kind: EventKind::TurnFinished {
                text: "main answer".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        })
        .unwrap();
    assert!(!state.busy);
    assert_eq!(state.active_turn, None);
}

#[test]
fn a_side_turn_the_client_did_not_adopt_stays_out_of_the_live_view() {
    let mut state = ClientState::default();
    state.busy = true;
    state.active_turn = Some("main".into());
    state.side_turn = Some("side".into());
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::TextDelta {
                text: "leaked".into(),
            },
        ),
        (
            3,
            EventKind::TurnFinished {
                text: "leaked".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("side".into()),
                kind,
            })
            .unwrap();
    }
    // The detached answer is read from its own page; none of it may land in the
    // live view of the turn the composer reports.
    assert!(state.entries.is_empty());
    assert_eq!(state.transcript.text("side"), None);
    assert_eq!(state.active_turn.as_deref(), Some("main"));
    assert_eq!(state.side_turn, None);
    assert!(state.busy);
}

#[test]
fn a_finished_detached_turn_clears_its_continuation_marker() {
    let mut state = ClientState::default();
    state.detached_turn = Some("side-1".into());
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("other".into()),
            kind: EventKind::TurnFinished {
                text: "other answer".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        })
        .unwrap();
    assert_eq!(
        state.detached_turn.as_deref(),
        Some("side-1"),
        "another turn must not clear the detached marker"
    );
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("side-1".into()),
            kind: EventKind::TurnFinished {
                text: "side answer".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        })
        .unwrap();
    assert_eq!(state.detached_turn, None);
}

#[test]
fn unicode_editing_and_history_preserve_input() {
    let mut editor = Editor::default();
    editor.insert('界');
    editor.insert('a');
    editor.backspace();
    assert_eq!(editor.text(), "界");
    editor.remember();
    editor.clear();
    editor.previous();
    assert_eq!(editor.text(), "界");
}

#[test]
fn auto_resume_notice_is_emitted_once_per_session() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"auto_resumed": true, "session": "s1"}));
    assert!(
        state
            .notes
            .iter()
            .any(|note| note == "Session auto resumed; use /new to start fresh.")
    );
    let count = state.notes.len();
    state.accept_snapshot(json!({"auto_resumed": true, "session": "s1"}));
    assert_eq!(state.notes.len(), count);
}

#[test]
fn no_auto_resume_notice_without_the_flag() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"auto_resumed": false, "session": "s1"}));
    assert!(
        !state
            .notes
            .iter()
            .any(|note| note == "Session auto resumed; use /new to start fresh.")
    );
}

const READ_ONLY_NOTICE_PREFIX: &str = "Read-only host inspection: ";

fn read_only_notice(reason: &str) -> String {
    format!(
        "Read-only host inspection: {reason}. Backend none; inspect/read only; ACT, edits, shell, jobs, and delegation are unavailable."
    )
}

#[test]
fn read_only_host_notice_is_emitted_once_per_session_with_the_reason() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({
        "read_only_host": true,
        "read_only_reason": "state directory is inside the workspace",
        "session": "s1"
    }));
    let notice = read_only_notice("state directory is inside the workspace");
    assert!(
        state
            .notes
            .iter()
            .filter(|note| note.starts_with(READ_ONLY_NOTICE_PREFIX))
            .count()
            == 1
    );
    assert!(state.notes.iter().any(|note| note == &notice));

    state.accept_snapshot(json!({
        "read_only_host": true,
        "read_only_reason": "state directory is inside the workspace",
        "session": "s1"
    }));
    assert_eq!(
        state
            .notes
            .iter()
            .filter(|note| note.starts_with(READ_ONLY_NOTICE_PREFIX))
            .count(),
        1,
        "the same session does not repeat the notice"
    );

    state.accept_snapshot(json!({
        "read_only_host": true,
        "read_only_reason": "sandbox scan exceeded the entry limit",
        "session": "s2"
    }));
    let notice = read_only_notice("sandbox scan exceeded the entry limit");
    assert_eq!(
        state
            .notes
            .iter()
            .filter(|note| note.starts_with(READ_ONLY_NOTICE_PREFIX))
            .count(),
        2,
        "a different session can emit the notice again"
    );
    assert!(state.notes.iter().any(|note| note == &notice));
}

#[test]
fn read_only_host_notice_uses_generic_reason_when_missing_or_empty() {
    for reason in [json!(null), json!(""), json!(" \n\t ")] {
        let mut state = ClientState::default();
        state.accept_snapshot(json!({
            "read_only_host": true,
            "read_only_reason": reason,
            "session": "s1"
        }));
        let notice = read_only_notice("read-only mode is enforced");
        assert!(
            state.notes.iter().any(|note| note == &notice),
            "{reason}: {:?}",
            state.notes
        );
    }
}

#[test]
fn a_snapshot_mid_turn_keeps_the_streaming_answer_visible() {
    let mut state = ClientState::default();
    let turn = |sequence, kind| Event {
        sequence,
        turn_id: Some("turn".into()),
        kind,
    };
    for event in [
        turn(1, EventKind::TurnStarted),
        turn(
            2,
            EventKind::ReasoningDelta {
                text: "THINKMARK".into(),
            },
        ),
        turn(
            3,
            EventKind::TextDelta {
                text: "PARTIAL".into(),
            },
        ),
        turn(
            4,
            // An operator change (mode, approval policy, applied settings)
            // reaches the client as a snapshot while the turn still streams.
            EventKind::State {
                snapshot: json!({
                    "session": "s1",
                    "messages": [{"role": "user", "text": "go"}],
                })
                .into(),
            },
        ),
        turn(
            5,
            EventKind::TextDelta {
                text: " LATER".into(),
            },
        ),
    ] {
        state.apply(event).unwrap();
    }
    assert!(state.busy);
    assert!(
        state
            .sections()
            .iter()
            .any(|section| section.text.contains("THINKMARK")),
        "the mid-turn snapshot hid the thinking block: {:?}",
        state.sections()
    );
    assert!(
        state.display().contains("PARTIAL LATER"),
        "the mid-turn snapshot hid the streamed answer: {}",
        state.display()
    );
    state
        .apply(turn(
            6,
            EventKind::TurnFinished {
                text: "PARTIAL LATER".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        ))
        .unwrap();
    assert!(
        state.display().contains("PARTIAL LATER"),
        "the finished answer stayed hidden: {}",
        state.display()
    );
    let live_display = state.display();
    assert!(live_display.contains("THINKMARK"), "{live_display}");
    // Same-session idle snapshots update durable history without replacing the
    // live answer and thinking blocks that own the visible transcript.
    state
        .apply(Event {
            sequence: 7,
            turn_id: None,
            kind: EventKind::State {
                snapshot: json!({
                    "session": "s1",
                    "messages": [
                        {"role": "user", "text": "go"},
                        {"role": "assistant", "text": "DURABLE"},
                    ],
                })
                .into(),
            },
        })
        .unwrap();
    assert_eq!(state.snapshot["messages"][1]["text"], "DURABLE");
    assert_eq!(state.display(), live_display);
}

#[test]
fn reasoning_deltas_accumulate_in_a_thinking_entry() {
    let mut state = ClientState::default();
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::ReasoningDelta {
                text: "first ".into(),
            },
        ),
        (
            3,
            EventKind::ReasoningDelta {
                text: "second".into(),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    assert_eq!(state.status, "Thinking");
    let thinking = state
        .entries
        .iter()
        .find(|entry| entry.role == "thinking")
        .expect("thinking entry");
    assert_eq!(thinking.text, "first second");
}

#[test]
fn thinking_after_a_tool_starts_a_new_block_below_the_tool() {
    let mut state = ClientState::default();
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::ReasoningDelta {
                text: "before tool".into(),
            },
        ),
        (
            3,
            EventKind::ToolStarted {
                id: "tool-1".into(),
                name: "bash".into(),
                arguments: json!({"command":"true"}),
            },
        ),
        (
            4,
            EventKind::ReasoningDelta {
                text: "after tool".into(),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    let roles = state
        .entries
        .iter()
        .map(|entry| entry.role.as_str())
        .collect::<Vec<_>>();
    assert_eq!(roles, ["assistant", "thinking", "tool", "thinking"]);
    assert_eq!(state.entries[1].text, "before tool");
    assert_eq!(state.entries[3].text, "after tool");
}

#[test]
fn a_restart_restarts_the_event_sequence_and_waits_for_the_replacement() {
    let mut state = ClientState::default();
    state.ready = true;
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::Notice {
                message: "before".into(),
            },
        })
        .unwrap_or_else(|error| panic!("first event: {error}"));
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::Restarting {
                keys: vec!["tools".into()],
            },
        })
        .unwrap_or_else(|error| panic!("restart event: {error}"));
    assert!(!state.ready, "a restart stops accepting commands");
    assert!(
        state.notes.iter().any(|note| note.contains("tools")),
        "{:?}",
        state.notes
    );
    // The replacement counts from one, so the client must not report a gap.
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::Restarted,
        })
        .unwrap();
    assert!(
        state.reinitialize,
        "the client initializes against the new process"
    );
}

#[test]
fn a_restart_keeps_queued_follow_ups_for_the_replacement() {
    let mut state = ClientState::default();
    state.ready = true;
    state.queued.push_back("first".into());
    state.queued.push_back("second".into());
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::Restarting {
                keys: vec!["tools".into()],
            },
        })
        .unwrap();
    assert!(!state.ready, "the queue waits instead of submitting early");
    assert_eq!(
        state.queued.len(),
        2,
        "queued follow-ups live in the client, so the old process cannot drop them"
    );
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::Restarted,
        })
        .unwrap();
    assert!(!state.busy);
    // The replacement's initialize reply is what unblocks the drain loop.
    state
        .handle(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"version": spore_protocol::VERSION, "capabilities": [], "state": {"session": "s", "usage": {}}}
        }))
        .unwrap();
    assert!(state.ready);
    assert!(!state.busy);
    assert_eq!(
        state.queued.pop_front().map(|queued| queued.text),
        Some("first".into())
    );
    assert_eq!(
        state.queued.pop_front().map(|queued| queued.text),
        Some("second".into())
    );
}

#[test]
fn a_detached_page_state_keeps_the_main_total_and_the_view() {
    let page = |index: u64, total: u64, text: &str| {
        json!({
            "index": index,
            "total": total,
            "text": text,
            "offset": 0,
            "next_offset": null
        })
    };
    let mut state = ClientState::default();
    state.pages.load(&page(4, 5, "MAIN"), true).unwrap();
    assert_eq!(state.pages.main_total, 5);

    // `/btw` captures page five as the origin, then its side page arrives.
    state.pages.begin_detached();
    state.pages.detach("side-session");
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("side".into()),
            kind: EventKind::PageState {
                page: Page {
                    index: 0,
                    prompt_id: 9,
                    archived: Some(false),
                    favorite: false,
                    detached: true,
                },
                total: 1,
            },
        })
        .unwrap();
    assert_eq!(
        state.pages.main_total, 5,
        "a side page never changes the main total"
    );
    assert_eq!(state.pages.detached_target(), Some(("side-session", 0)));
    assert_eq!(state.pages.latest_detached_label(), Some((5, 5, 1)));
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("Side question: Page 5/5 - Detached [1].")
    );
    assert!(state.command_note.is_none());
    assert!(!state.entries.iter().any(|entry| entry.role == "command"));

    // The reader opens the side page.
    state
        .pages
        .load_from(&page(0, 1, "SIDE"), false, Some("side-session".into()))
        .unwrap();
    assert_eq!(state.pages.view_detached.as_deref(), Some("side-session"));
    assert_eq!(state.pages.display_page(), (5, 5));

    // A main page written meanwhile grows the main count without moving the
    // detached view or replacing its side-session count.
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::PageState {
                page: Page {
                    index: 5,
                    prompt_id: 10,
                    archived: Some(false),
                    favorite: false,
                    detached: false,
                },
                total: 6,
            },
        })
        .unwrap();
    assert_eq!(state.pages.main_total, 6);
    assert_eq!(state.pages.view_detached.as_deref(), Some("side-session"));
    assert_eq!(state.pages.session.as_deref(), Some("side-session"));
    assert_eq!(state.pages.index, Some(0));
    assert_eq!(
        state.pages.total, 1,
        "the main PageState did not replace the side count"
    );
    assert_eq!(state.pages.display_page(), (5, 6));
}

#[test]
fn an_automatic_route_switch_names_the_move_and_the_new_model() {
    let mut state = ClientState::default();
    state.snapshot = json!({
        "provider": "claude",
        "model": "claude-sonnet-5-5",
        "route_role": "primary"
    });
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("turn".into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("turn".into()),
            kind: EventKind::Route {
                provider: Some("opencode-go".into()),
                model: "deepseek-v4.1-flash".into(),
                role: Some("secondary".into()),
                thinking: Some("max".into()),
                context_tokens: Some(1_000_000),
            },
        })
        .unwrap();
    assert_eq!(state.snapshot["provider"], json!("opencode-go"));
    assert_eq!(
        state.snapshot["model"],
        json!("deepseek-v4.1-flash"),
        "the footer names the model that is answering, not the exhausted one"
    );
    assert_eq!(state.snapshot["route_role"], json!("secondary"));
    assert_eq!(
        state.snapshot["reasoning_effort"],
        json!("max"),
        "the footer shows the new route's thinking level"
    );
    let notice = state.notes.back().expect("the move is announced");
    assert_eq!(
        notice,
        "Model moved from primary (claude-sonnet-5-5) to secondary \
         (deepseek-v4.1-flash). The question was sent again."
    );
    assert!(state.busy, "the switch does not end the turn");
}

#[test]
fn route_switch_recomputes_the_trigger_and_never_reuses_a_stale_hint() {
    for (policy, expected) in [
        (
            json!({"percent":80,"absolute":512000,"reserve":16384}),
            json!(400000),
        ),
        (
            json!({"percent":100,"absolute":512000,"reserve":16384}),
            json!(483616),
        ),
        (
            json!({"percent":80,"absolute":128000,"reserve":16384}),
            json!(128000),
        ),
        (serde_json::Value::Null, serde_json::Value::Null),
    ] {
        let mut state = ClientState::default();
        state.snapshot =
            json!({"context_limit":1000000,"compact_limit":512000,"compact_policy":policy});
        state
            .apply(Event {
                sequence: 1,
                turn_id: Some("turn".into()),
                kind: EventKind::Route {
                    provider: Some("fixture".into()),
                    model: "smaller".into(),
                    role: Some("tertiary".into()),
                    thinking: None,
                    context_tokens: Some(500000),
                },
            })
            .unwrap();
        assert_eq!(state.snapshot["context_limit"], json!(500000));
        assert_eq!(state.snapshot["compact_limit"], expected);
        state
            .apply(Event {
                sequence: 2,
                turn_id: Some("turn".into()),
                kind: EventKind::Route {
                    provider: None,
                    model: "unknown".into(),
                    role: None,
                    thinking: None,
                    context_tokens: None,
                },
            })
            .unwrap();
        assert!(state.snapshot["context_limit"].is_null());
        assert!(state.snapshot["compact_limit"].is_null());
    }
}

#[test]
fn detached_pages_are_saved_and_restored_with_the_main_session() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().to_str().unwrap();
    let snapshot = json!({"session": "main", "state_dir": state_dir});
    let entry = spore_tui::pages::DetachedPage {
        session: "side-session".into(),
        index: Some(2),
        total: 3,
        origin: 5,
        origin_total: 7,
        ordinal: 2,
    };
    let mut state = ClientState::default();
    state.snapshot = snapshot.clone();
    state.pages.detached_pages = vec![
        entry.clone(),
        spore_tui::pages::DetachedPage {
            session: "pending-session".into(),
            index: None,
            total: 0,
            origin: 5,
            origin_total: 7,
            ordinal: 3,
        },
    ];
    state.save_detached_pages();

    let path = root
        .path()
        .join("sessions")
        .join("main")
        .join("detached-pages.json");
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        !saved.contains("pending-session"),
        "an entry without a side page is not saved: {saved}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "the registry file is owner-only");
    }

    let mut resumed = ClientState::default();
    resumed.accept_snapshot(snapshot);
    assert_eq!(
        resumed.pages.detached_pages,
        vec![entry],
        "the resume restores the same detached page and its numbering"
    );
}

#[test]
fn detached_registry_skips_invalid_entries_and_corrupt_files() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().to_str().unwrap();
    let snapshot = json!({"session": "main", "state_dir": state_dir});
    let valid = spore_tui::pages::DetachedPage {
        session: "side-one".into(),
        index: Some(0),
        total: 1,
        origin: 2,
        origin_total: 3,
        ordinal: 1,
    };
    let mut state = ClientState::default();
    state.snapshot = snapshot.clone();
    state.pages.detached_pages = vec![
        valid.clone(),
        spore_tui::pages::DetachedPage {
            session: "../escape".into(),
            index: Some(0),
            total: 1,
            origin: 2,
            origin_total: 3,
            ordinal: 2,
        },
    ];
    state.save_detached_pages();

    let mut resumed = ClientState::default();
    resumed.accept_snapshot(snapshot.clone());
    assert_eq!(
        resumed.pages.detached_pages,
        vec![valid],
        "an entry with an invalid session id is skipped"
    );

    let path = root
        .path()
        .join("sessions")
        .join("main")
        .join("detached-pages.json");
    std::fs::write(&path, b"{not json").unwrap();
    let mut corrupt = ClientState::default();
    corrupt.accept_snapshot(snapshot);
    assert!(
        corrupt.pages.detached_pages.is_empty(),
        "a corrupt registry is ignored instead of failing the resume"
    );
}

#[test]
fn a_btw_accepted_reply_never_replaces_the_main_snapshot() {
    let main = json!({
        "session": "main",
        "workspace": "/w",
        "provider": "opencode-go",
        "model": "deepseek-v4.1-flash",
        "mode": "act",
        "approval_policy": "ask",
        "delegation": {"enabled": true, "agents": []},
        "usage": {"input_tokens": 12, "output_tokens": 34},
        "page_count": 7,
        "messages": [{"role": "user", "text": "hello"}]
    });
    let mut state = ClientState::default();
    state.snapshot = main.clone();
    state.busy = true;

    state
        .handle(json!({
            "jsonrpc": "2.0",
            "id": "btw",
            "result": {
                "accepted": true,
                "turn_id": "side",
                "detached": true,
                "session": "side-session"
            }
        }))
        .unwrap();

    assert_eq!(
        state.snapshot, main,
        "an accepted /btw reply is not a state snapshot and must not replace the main one"
    );

    // A genuine snapshot result without `accepted` still replaces the snapshot
    // while a turn is busy.
    state
        .handle(json!({
            "jsonrpc": "2.0",
            "id": "state",
            "result": {"session": "main", "workspace": "/w", "model": "new-model"}
        }))
        .unwrap();
    assert_eq!(state.snapshot["session"], json!("main"));
    assert_eq!(state.snapshot["model"], json!("new-model"));
}

#[test]
fn a_turn_that_fails_before_any_output_shows_its_reason() {
    let mut state = ClientState::default();
    state.ready = true;
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("turn".into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("turn".into()),
            kind: EventKind::TurnFinished {
                text: "quota exhausted for codex".into(),
                status: "failed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        })
        .unwrap();

    assert!(!state.busy);
    assert_eq!(
        state
            .entries
            .iter()
            .find(|entry| entry.role == "error")
            .map(|entry| entry.text.as_str()),
        Some("quota exhausted for codex"),
        "the live view must name the reason without a page reload"
    );
}

#[test]
fn a_failure_replaces_the_empty_row_with_the_reason() {
    let mut state = ClientState::default();
    state.ready = true;
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::TextDelta {
                text: "half an answer".into(),
            },
        ),
        (
            3,
            EventKind::TurnFinished {
                text: "quota exhausted for codex".into(),
                status: "failed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }

    let rows: Vec<(&str, &str)> = state
        .entries
        .iter()
        .filter(|entry| entry.turn.is_some())
        .map(|entry| (entry.role.as_str(), entry.text.as_str()))
        .collect();
    assert_eq!(
        rows,
        [("error", "quota exhausted for codex")],
        "one row names the reason and nothing repeats it"
    );
}

#[test]
fn active_job_counts_include_stalled_processes_and_empty_updates_clear_counters() {
    for (status, expected) in [
        (JobStatus::Running, 1),
        (JobStatus::Stalled, 1),
        (JobStatus::Succeeded, 0),
        (JobStatus::Failed, 0),
        (JobStatus::TimedOut, 0),
        (JobStatus::Blocked, 0),
        (JobStatus::Cancelled, 0),
        (JobStatus::Interrupted, 0),
    ] {
        let mut state = ClientState::default();
        state.accept_snapshot(json!({"session":"s1"}));
        let job = JobSummary {
            session_id: "s1".into(),
            id: "build".into(),
            owner_turn: String::new(),
            kind: spore_protocol::JobKind::Job,
            status,
            sequence: 0,
            exit_code: None,
            truncated: false,
            cancellation_pending: false,
        };
        let service = JobSummary {
            id: "db".into(),
            kind: spore_protocol::JobKind::Service,
            status: JobStatus::Running,
            ..job.clone()
        };
        state
            .apply(Event {
                sequence: 1,
                turn_id: None,
                kind: EventKind::JobsState {
                    session_id: "s1".into(),
                    jobs: vec![job, service],
                },
            })
            .unwrap();
        assert_eq!(state.running_jobs, expected, "{status:?}");
        assert_eq!(state.running_services, 1, "{status:?}");
        state
            .apply(Event {
                sequence: 2,
                turn_id: None,
                kind: EventKind::JobsState {
                    session_id: "s1".into(),
                    jobs: vec![],
                },
            })
            .unwrap();
        assert_eq!(state.running_jobs, 0, "{status:?}");
        assert_eq!(state.running_services, 0, "{status:?}");
    }
}

#[test]
fn running_jobs_count_only_the_current_session() {
    let job = |id: &str, status| JobSummary {
        session_id: "s1".into(),
        id: id.into(),
        owner_turn: String::new(),
        kind: spore_protocol::JobKind::Job,
        status,
        sequence: 0,
        exit_code: None,
        truncated: false,
        cancellation_pending: false,
    };
    let service = |id: &str, status| JobSummary {
        session_id: "s1".into(),
        id: id.into(),
        owner_turn: String::new(),
        kind: spore_protocol::JobKind::Service,
        status,
        sequence: 0,
        exit_code: None,
        truncated: false,
        cancellation_pending: false,
    };
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session": "s1"}));
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::JobsState {
                session_id: "s1".into(),
                jobs: vec![
                    job("one", JobStatus::Running),
                    job("two", JobStatus::Running),
                    job("done", JobStatus::Succeeded),
                    service("db", JobStatus::Running),
                ],
            },
        })
        .unwrap();
    assert_eq!(state.running_jobs, 2);
    assert_eq!(state.running_services, 1, "a service is not a job");

    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::JobsState {
                session_id: "s2".into(),
                jobs: vec![job("other", JobStatus::Running)],
            },
        })
        .unwrap();
    assert_eq!(
        state.running_jobs, 2,
        "another session must not alter the count"
    );
    assert_eq!(state.running_services, 1);

    state.accept_snapshot(json!({"session": "s2"}));
    assert_eq!(state.running_jobs, 0, "a session change clears the count");
    assert_eq!(state.running_services, 0, "services clear as well");
}

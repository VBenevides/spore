use serde_json::json;
use spore_tui::{
    ClientState,
    pages::{DetachedPage, Pager},
};
#[test]
fn pages_preserve_selection_scroll_and_do_not_duplicate_final_output() {
    let mut pager = Pager::default();
    pager.load(&json!({"index":0,"previous":null,"next":4,"latest":4,"text":"old","offset":0,"next_offset":null}),false).unwrap();
    pager.scroll = 17;
    assert_eq!(pager.text.as_deref(), Some("old"));
    assert!(!pager.follow_latest);
    let mut state = ClientState::default();
    state.pages = pager;
    state.submitted("new prompt");
    assert!(
        state.pages.text.is_none(),
        "submission leaves the selected page"
    );
    assert!(state.pages.follow_latest);
    assert_eq!(state.pages.scroll, 0);
    assert!(state.display().contains("new prompt"));
    assert!(state.pages.load(&json!({"text":"bad"}), false).is_err());
    let mut fresh = ClientState::default();
    fresh.submitted("one");
    assert_eq!(
        fresh.pages.index, None,
        "submission is not durable confirmation"
    );
    for (sequence, index, prompt_id, total) in [(1, 0, 2, 1), (2, 1, 5, 2)] {
        fresh
            .apply(spore_protocol::Event {
                sequence,
                turn_id: None,
                kind: spore_protocol::EventKind::PageState {
                    page: spore_protocol::Page {
                        index,
                        prompt_id,
                        archived: Some(false),
                        favorite: false,
                        detached: false,
                    },
                    total,
                },
            })
            .unwrap();
        assert_eq!(fresh.pages.index, Some(index));
        if sequence == 1 {
            fresh.submitted("two");
            assert_eq!(fresh.pages.prompt_id, None);
        }
    }
}

#[test]
fn a_jump_to_the_first_line_loads_the_head_chunk_of_a_long_page() {
    let mut pager = Pager::default();
    pager
        .load(
            &json!({"index":4,"latest":4,"text":"tail","offset":24000}),
            true,
        )
        .unwrap();
    pager.scroll = 3;
    pager.top_pending = true;
    pager
        .load(
            &json!({"index":4,"latest":4,"text":"head","offset":0,"next_offset":24000}),
            false,
        )
        .unwrap();
    assert_eq!(pager.text.as_deref(), Some("head"));
    assert_eq!(
        pager.scroll,
        u16::MAX,
        "the head chunk opens at its first line"
    );
    assert!(!pager.top_pending, "the pin applies to one load only");
    pager
        .load(
            &json!({"index":4,"latest":4,"text":"next","offset":24000}),
            false,
        )
        .unwrap();
    assert_eq!(pager.scroll, 0);
}

#[test]
fn detached_state_loads_confirms_and_clears_on_new_submission() {
    let page = |detached: bool| {
        let mut value = json!({
            "index":1,
            "previous":0,
            "next":2,
            "latest":2,
            "total":3,
            "text":"side",
            "offset":0,
            "next_offset":null
        });
        if detached {
            value["detached"] = json!(true);
        }
        value
    };
    let mut pager = Pager::default();
    assert!(!pager.detached);
    pager.load(&page(true), true).unwrap();
    assert!(pager.detached);
    pager.load(&page(false), true).unwrap();
    assert!(!pager.detached, "missing detached defaults to false");

    pager.confirm(
        &spore_protocol::Page {
            index: 1,
            prompt_id: 3,
            archived: Some(false),
            favorite: true,
            detached: true,
        },
        3,
    );
    assert!(pager.detached);
    pager.confirm(
        &spore_protocol::Page {
            index: 0,
            prompt_id: 1,
            archived: Some(false),
            favorite: false,
            detached: false,
        },
        3,
    );
    assert!(!pager.detached);

    let mut state = ClientState::default();
    state.pages.detached = true;
    state.submitted_with("new prompt", &[]);
    assert!(!state.pages.detached);
}

#[test]
fn a_detached_page_is_designated_and_then_followed_once() {
    use spore_protocol::Command;
    use spore_tui::commands::Interaction;
    let page = |sequence, index, prompt_id, detached, total| spore_protocol::Event {
        sequence,
        turn_id: Some("turn".into()),
        kind: spore_protocol::EventKind::PageState {
            page: spore_protocol::Page {
                index,
                prompt_id,
                archived: Some(false),
                favorite: false,
                detached,
            },
            total,
        },
    };
    let mut state = ClientState::default();
    state.ready = true;
    state.apply(page(1, 2, 7, false, 4)).unwrap();
    assert_eq!(state.pages.index, Some(2));
    assert_eq!(state.pages.total, 4);
    assert_eq!(state.pages.main_total, 4);

    // `/btw` records the main page it was invoked from before its side answer
    // exists.
    state.pages.begin_detached();
    assert_eq!(state.pages.pending_detached, Some((2, 4)));
    state.pages.detach("side-session");

    // The side agent writes its own page at the same time. The primary page, its
    // count and the reader's position stay untouched until the page is read.
    state.apply(page(2, 0, 9, true, 2)).unwrap();
    assert_eq!(state.pages.index, Some(2), "the primary page does not move");
    assert_eq!(state.pages.total, 4, "the primary count is unchanged");
    assert_eq!(state.pages.main_total, 4);
    let entry = &state.pages.detached_pages[0];
    assert_eq!(entry.session, "side-session");
    assert_eq!(entry.index, Some(0));
    assert_eq!(entry.total, 2);
    assert_eq!(entry.origin, 2);
    assert_eq!(entry.origin_total, 4);
    assert_eq!(entry.ordinal, 1);
    assert_eq!(state.pages.detached_target(), Some(("side-session", 0)));

    // The page shows the main page it was invoked from, not the side session's
    // own page number.
    state
        .pages
        .load_from(
            &json!({"index":0,"total":2,"text":"SIDE","offset":0,"next_offset":null}),
            false,
            Some("side-session".into()),
        )
        .unwrap();
    assert_eq!(state.pages.display_page(), (3, 4));
    assert_eq!(state.pages.detached_ordinal(), Some(1));

    // The reader follows the saved answer onto the page its own agent writes.
    let mut interaction = Interaction::default();
    let action = interaction
        .detached_request(&mut state)
        .expect("the side page is followed");
    match action.command {
        Command::ReadInteraction {
            index,
            session,
            tail,
            ..
        } => {
            assert_eq!(index, Some(0));
            assert_eq!(session.as_deref(), Some("side-session"));
            assert!(tail, "a detached read follows the thread's newest chunk");
        }
        other => panic!("expected a page read, got {other:?}"),
    }
    interaction.track("side".into(), action.pending);
    assert!(
        interaction.detached_request(&mut state).is_none(),
        "the side page is followed once"
    );

    // A second side question from the same main page gets the next ordinal.
    state.pages.begin_detached();
    state.pages.detach("side-two");
    let second = &state.pages.detached_pages[1];
    assert_eq!(second.origin, 2);
    assert_eq!(second.origin_total, 4);
    assert_eq!(second.ordinal, 2);
}

#[test]
fn a_detached_continuation_reuses_its_entry_and_keeps_its_page() {
    let mut pager = Pager::default();
    pager.detached_pages.push(DetachedPage {
        session: "side".into(),
        index: Some(1),
        total: 2,
        origin: 4,
        origin_total: 5,
        ordinal: 1,
    });
    pager.detach("side");
    // A continuation grows the same side page, so its PageState keeps the
    // index and only refreshes the page count.
    pager.designate(
        &spore_protocol::Page {
            index: 1,
            prompt_id: 9,
            archived: Some(false),
            favorite: false,
            detached: true,
        },
        2,
    );
    let entry = &pager.detached_pages[0];
    assert_eq!(entry.index, Some(1));
    assert_eq!(entry.total, 2);
    assert_eq!(pager.detached_target(), Some(("side", 1)));
    assert_eq!(entry.origin, 4, "the continuation keeps its origin");
    assert_eq!(entry.origin_total, 5);
    assert_eq!(entry.ordinal, 1, "the continuation keeps its ordinal");
    assert_eq!(pager.detached_pages.len(), 1);
}

#[test]
fn a_detached_page_is_read_from_the_session_its_agent_writes() {
    use spore_protocol::{Event, EventKind};
    let page = |index: u64, total: u64, text: &str| json!({"index": index, "total": total, "text": text, "offset": 0, "next_offset": null});
    let mut state = ClientState::default();
    state.pages.load(&page(2, 3, "OWN PAGE"), true).unwrap();
    assert!(
        state.pages.at_last_page(),
        "page three of three is the last"
    );
    assert_eq!(state.pages.main_total, 3);

    state.pages.begin_detached();
    state.pages.detach("side-session");
    state.pages.designate(
        &spore_protocol::Page {
            index: 3,
            prompt_id: 9,
            archived: Some(false),
            favorite: false,
            detached: true,
        },
        4,
    );
    assert_eq!(state.pages.detached_target(), Some(("side-session", 3)));
    assert_eq!(state.pages.detached_pages[0].origin, 2);
    assert_eq!(state.pages.detached_pages[0].origin_total, 3);
    assert_eq!(state.pages.detached_pages[0].ordinal, 1);

    // The reader pages onto the answer its own session does not own.
    state
        .pages
        .load_from(
            &page(3, 4, "SIDE ANSWER"),
            false,
            Some("side-session".into()),
        )
        .unwrap();
    assert_eq!(state.pages.session.as_deref(), Some("side-session"));
    assert_eq!(
        state.pages.origin,
        Some(2),
        "the page to come back to is kept"
    );
    assert_eq!(
        state.pages.main_total, 3,
        "a detached read never changes the main count"
    );
    assert_eq!(state.pages.display_page(), (3, 3));
    assert!(state.display().contains("SIDE ANSWER"));

    // A page the turn saves meanwhile must not pull the reader off this page.
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("turn".into()),
            kind: EventKind::PageState {
                page: spore_protocol::Page {
                    index: 3,
                    prompt_id: 11,
                    archived: Some(false),
                    favorite: false,
                    detached: false,
                },
                total: 4,
            },
        })
        .unwrap();
    assert_eq!(state.pages.main_total, 4);
    assert_eq!(state.pages.session.as_deref(), Some("side-session"));
    assert_eq!(state.pages.display_page(), (3, 4));
    assert!(state.display().contains("SIDE ANSWER"));

    // Stepping back restores the page the reader came from.
    state
        .pages
        .load_from(&page(2, 3, "OWN PAGE"), false, None)
        .unwrap();
    assert_eq!(state.pages.session, None);
    assert_eq!(state.pages.origin, None);
    assert_eq!(state.pages.view_detached, None);
    assert!(state.display().contains("OWN PAGE"));
}

#[test]
fn a_page_fetched_during_a_turn_does_not_hide_the_answer() {
    use spore_protocol::{Event, EventKind};
    use spore_tui::commands::Interaction;
    let page = json!({
        "index":1,
        "previous":0,
        "next":2,
        "latest":2,
        "text":"PREVIOUS TURN ONLY",
        "offset":0,
        "next_offset":null
    });
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({
        "session":"s1",
        "messages":[{"role":"user","text":"earlier"}]
    });
    let mut interaction = Interaction::default();
    // A resumed session asks for its latest page before the turn starts.
    let action = interaction
        .history_request(&state)
        .expect("the latest page is requested");
    interaction.track("history".into(), action.pending);
    state.submitted("go");
    // The response lands while the turn streams. Its text stops at the output
    // the server had when it built the page, so it cannot replace the answer.
    interaction.receive(&json!({"id":"history","result":page}), &mut state);
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::TextDelta {
                text: "ANSWERMARK".into(),
            },
        ),
        (
            3,
            EventKind::TurnFinished {
                text: "ANSWERMARK".into(),
                status: "completed".into(),
                prompt_id: Some(2),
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
    assert!(!state.page_selected());
    assert!(
        state.display().contains("ANSWERMARK"),
        "the stale page hid the answer: {}",
        state.display()
    );
    // A page loaded while idle still renders over the transcript.
    let mut interaction = Interaction::default();
    let action = interaction
        .history_request(&state)
        .expect("the latest page is requested again");
    interaction.track("later".into(), action.pending);
    interaction.receive(
        &json!({"id":"later","result":{"index":2,"previous":1,"next":null,"latest":2,"text":"FRESH PAGE","offset":0,"next_offset":null}}),
        &mut state,
    );
    assert!(state.page_selected());
    assert!(
        state.display().contains("FRESH PAGE"),
        "{}",
        state.display()
    );
}

#[test]
fn page_blocks_keep_bounded_workspace_image_labels_only() {
    let mut pager = Pager::default();
    let page = |images: serde_json::Value| {
        json!({
            "index":0,
            "previous":null,
            "next":null,
            "latest":0,
            "text":"hi",
            "offset":0,
            "next_offset":null,
            "blocks":[{"kind":"user","text":"hi","images":images}]
        })
    };
    pager
        .load(&page(json!(["shots/a.png"])), true)
        .expect("workspace label");
    assert_eq!(pager.sections[0].images, vec!["shots/a.png"]);

    for images in [
        json!(["/etc/passwd"]),
        json!(["../escape.png"]),
        json!(["a", "b", "c", "d", "e"]),
        json!(["bad\u{7f}name"]),
    ] {
        assert!(
            pager.load(&page(images.clone()), true).is_err(),
            "{images} must be rejected"
        );
    }
}

#[test]
fn chunk_limits_count_characters_not_utf8_bytes() {
    let text = "界".repeat(24_000);
    assert!(text.len() > 24_576);
    let mut pager = Pager::default();
    pager
        .load(
            &json!({"index":0,"text":text,"offset":0,"next_offset":null}),
            false,
        )
        .expect("a chunk bounded in characters may exceed the byte count");
    assert_eq!(
        pager.text.as_deref().unwrap().chars().count(),
        24_000,
        "the whole character-bounded chunk is retained"
    );
}

#[test]
fn the_newest_page_gives_a_running_turn_the_live_view_back() {
    use spore_protocol::{Event, EventKind};
    let page = |index: u64, total: u64, text: &str| {
        json!({
            "index": index,
            "previous": null,
            "next": null,
            "latest": total - 1,
            "total": total,
            "text": text,
            "offset": 0,
            "next_offset": null
        })
    };
    let mut state = ClientState::default();
    state.submitted("go");
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::TextDelta {
                text: "LIVE ANSWER".into(),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("t".into()),
                kind,
            })
            .unwrap();
    }
    // An older page stays readable while the turn runs.
    state.pages.load(&page(0, 3, "OLDER PAGE"), false).unwrap();
    assert!(!state.pages.follow_latest);
    assert!(state.page_selected());
    // Returning to the newest page follows the live turn again instead of
    // freezing on the chunk the page had when it was fetched.
    state.pages.load(&page(2, 3, "NEWEST PAGE"), false).unwrap();
    assert!(
        state.pages.follow_latest,
        "the newest page resumes following live output"
    );
    assert!(
        !state.page_selected(),
        "the newest page must not hide a running turn"
    );
    assert!(
        state.display().contains("LIVE ANSWER"),
        "{}",
        state.display()
    );
}

#[test]
fn a_page_requested_before_a_new_turn_is_ignored_when_it_lands() {
    use spore_protocol::{Event, EventKind};
    use spore_tui::commands::{Interaction, Pending};
    let page = |index: u64, text: &str| {
        json!({
            "index": index,
            "previous": null,
            "next": null,
            "latest": 2,
            "total": 3,
            "text": text,
            "offset": 0,
            "next_offset": null
        })
    };
    let mut state = ClientState::default();
    state.ready = true;
    let mut interaction = Interaction::default();
    // Alt+Left opens the previous page and the response is still in flight
    // when the next prompt is submitted.
    let submission = state.submissions;
    interaction.track(
        "older".into(),
        Pending::Page {
            latest: false,
            submission,
            detached: false,
        },
    );
    state.submitted("next turn");
    interaction.receive(
        &json!({"id":"older","result":page(0,"PREVIOUS TURN")}),
        &mut state,
    );
    assert!(
        state.pages.text.is_none(),
        "a page requested before this turn replaced the live view"
    );
    assert!(state.pages.follow_latest);
    assert!(!state.page_selected());
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::ReasoningDelta {
                text: "THINKMARK".into(),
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
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("t".into()),
                kind,
            })
            .unwrap();
    }
    let sections = state.sections();
    assert!(
        sections
            .iter()
            .any(|section| section.text.contains("THINKMARK")),
        "the live thinking block is missing: {}",
        state.display()
    );
    assert!(
        sections.iter().any(|section| section.text.contains("bash")),
        "the live tool block is missing: {}",
        state.display()
    );
    // A page the reader opens after this turn began is still shown.
    let submission = state.submissions;
    interaction.track(
        "during".into(),
        Pending::Page {
            latest: false,
            submission,
            detached: false,
        },
    );
    interaction.receive(
        &json!({"id":"during","result":page(1,"MID TURN PAGE")}),
        &mut state,
    );
    assert!(state.page_selected());
    assert!(
        state.display().contains("MID TURN PAGE"),
        "{}",
        state.display()
    );
}

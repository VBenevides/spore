use spore_protocol::{Command, Event, EventKind};
use spore_tui::{
    ClientState,
    commands::Interaction,
    sections::{Kind, Section, render_with_images},
    theme::{Theme, Token},
};

fn ready() -> ClientState {
    let mut state = ClientState::default();
    state.capabilities.insert("exec".into());
    state
}

#[test]
fn bang_and_exec_send_the_literal_command_without_directive_or_skill_expansion() {
    for input in [
        "!printf '/help /skill:foo'",
        "/exec printf '/help /skill:foo'",
    ] {
        let mut ui = Interaction::default();
        let mut state = ready();
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        assert!(
            matches!(action.command, Command::Exec { command } if command == "printf '/help /skill:foo'")
        );
    }
    for input in ["ordinary !printf hi", " !printf hi"] {
        let action = Interaction::default()
            .submit(input, &mut ready())
            .unwrap()
            .unwrap();
        assert!(matches!(action.command, Command::Prompt { .. }));
    }
    let action = Interaction::default()
        .submit("!printf first\nprintf second", &mut ready())
        .unwrap()
        .unwrap();
    assert!(
        matches!(action.command, Command::Exec { command } if command == "printf first\nprintf second")
    );
}

#[test]
fn exec_rejects_invalid_requests_but_allows_parallel_execution() {
    for input in [
        "!",
        "!   ",
        "/exec",
        "/exec \0",
        &format!("!{}", "x".repeat(16_385)),
    ] {
        assert!(
            Interaction::default().submit(input, &mut ready()).is_err(),
            "{input:?}"
        );
    }
    let mut busy = ready();
    busy.busy = true;
    let action = Interaction::default()
        .submit("!pwd", &mut busy)
        .unwrap()
        .unwrap();
    assert!(matches!(action.pending, spore_tui::commands::Pending::Exec));
    assert!(busy.busy);
    assert!(
        Interaction::default()
            .submit("/exec pwd", &mut ClientState::default())
            .is_err()
    );
}

#[test]
fn parallel_exec_does_not_change_the_agent_clock_status_or_response() {
    let mut state = ready();
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("agent".into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("agent".into()),
            kind: EventKind::ToolStarted {
                id: "agent-tool".into(),
                name: "read".into(),
                arguments: serde_json::json!({"path":"file"}),
            },
        })
        .unwrap();
    let now = std::time::Instant::now();
    let status = state.working_status(now);
    for (sequence, kind) in [
        (
            3,
            EventKind::ExecStarted {
                id: "manual".into(),
                command: "pwd".into(),
            },
        ),
        (
            4,
            EventKind::ExecFinished {
                id: "manual".into(),
                output: "exit_code: 0\nstdout:\n/work".into(),
                is_error: false,
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: None,
                kind,
            })
            .unwrap();
        assert!(state.busy);
        assert_eq!(state.active_turn.as_deref(), Some("agent"));
        assert_eq!(state.working_status(now), status);
    }
    assert!(state.transcript.text("agent").is_none());
}

#[test]
fn exec_success_and_failure_keep_the_full_command_and_output_in_orange() {
    for is_error in [false, true] {
        let mut state = ready();
        for (sequence, kind) in [
            (
                1,
                EventKind::ExecStarted {
                    id: "exec-1".into(),
                    command: "printf first\nprintf second".into(),
                },
            ),
            (
                2,
                EventKind::ExecFinished {
                    id: "exec-1".into(),
                    output: "exit_code: 7\nstdout:\n**literal**\nstderr:\nfixture-error\u{1b}[31m"
                        .into(),
                    is_error,
                },
            ),
        ] {
            state
                .apply(Event {
                    sequence,
                    turn_id: None,
                    kind,
                })
                .unwrap();
        }
        assert!(!state.busy);
        assert!(!state.activity.started());
        assert!(state.active_turn.is_none());
        let entry = &state.execs[0];
        assert!(state.entries.iter().all(|e| e.role != "exec"));
        assert!(entry.text.contains("printf first\nprintf second"));
        assert!(
            entry
                .text
                .contains(if is_error { "failed" } else { "completed" })
        );
        let rendered = render_with_images(
            &Section {
                kind: Kind::Exec,
                text: entry.text.clone(),
                images: vec![],
            },
            120,
            false,
            true,
            None,
            None,
            false,
        );
        let text = rendered
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("**literal**"), "{text}");
        assert!(text.contains("exit_code: 7"));
        assert!(text.contains("stderr:"));
        assert!(!text.contains('\u{1b}'));
        let theme = Theme::current(true);
        let (line, span) = rendered
            .lines
            .iter()
            .find_map(|line| {
                line.spans
                    .iter()
                    .find(|span| span.content.contains("fixture-error"))
                    .map(|span| (line, span))
            })
            .unwrap();
        assert_eq!(
            line.style.patch(span.style).fg,
            Some(theme.color(Token::Orange))
        );
        assert!(rendered.links.is_empty());
    }
}

fn exec_events(sequence: u64, id: &str, command: &str, output: &str, is_error: bool) -> [Event; 2] {
    [
        Event {
            sequence,
            turn_id: None,
            kind: EventKind::ExecStarted {
                id: id.into(),
                command: command.into(),
            },
        },
        Event {
            sequence: sequence + 1,
            turn_id: None,
            kind: EventKind::ExecFinished {
                id: id.into(),
                output: output.into(),
                is_error,
            },
        },
    ]
}

fn kinds(state: &ClientState) -> Vec<Kind> {
    state
        .sections()
        .iter()
        .map(|section| section.kind)
        .collect()
}

fn page(
    state: &mut ClientState,
    index: usize,
    total: usize,
    text: &str,
    blocks: serde_json::Value,
    latest: bool,
) {
    state
        .pages
        .load(
            &serde_json::json!({
                "index": index, "total": total, "text": text, "offset": 0, "blocks": blocks,
            }),
            latest,
        )
        .unwrap();
}

#[test]
fn shell_output_is_part_of_the_page_it_was_run_on() {
    let mut state = ready();
    page(
        &mut state,
        1,
        3,
        "saved answer",
        serde_json::json!([]),
        false,
    );
    assert!(state.page_selected());
    for event in exec_events(1, "manual", "pwd", "exit_code: 0\nstdout:\n/work", false) {
        state.apply(event).unwrap();
        // Shell work never takes the reader off the page and never starts a turn.
        assert!(state.page_selected());
        assert!(!state.busy);
        assert!(!state.activity.started());
    }
    assert_eq!(kinds(&state), vec![Kind::Notice, Kind::Exec]);
    let displayed = state.display();
    assert!(displayed.contains("saved answer"), "{displayed}");
    assert!(displayed.contains("exec $ pwd"), "{displayed}");
    assert!(displayed.contains("stdout:\n/work"), "{displayed}");
    // Other pages of the same session never inherit it.
    for index in [0, 2] {
        page(
            &mut state,
            index,
            3,
            &format!("page {index}"),
            serde_json::json!([]),
            false,
        );
        assert_eq!(kinds(&state), vec![Kind::Notice], "{index}");
        assert!(!state.display().contains("exec $ pwd"), "{index}");
    }
    // Returning to its own page shows it again, in the same place.
    page(
        &mut state,
        1,
        3,
        "saved answer",
        serde_json::json!([]),
        false,
    );
    assert_eq!(kinds(&state), vec![Kind::Notice, Kind::Exec]);
    // A new prompt returns to the live transcript without the old block.
    state.submitted("next question");
    assert_eq!(kinds(&state), vec![Kind::User]);
    assert!(state.entries.iter().all(|entry| entry.role != "exec"));
}

#[test]
fn shell_output_keeps_its_place_when_the_page_grows() {
    let mut state = ready();
    let answer = |extra: bool| {
        let mut blocks = serde_json::json!([
            {"kind": "user", "text": "do the thing"},
            {"kind": "assistant", "text": "first answer"},
        ]);
        if extra {
            blocks
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"kind": "assistant", "text": "second answer"}));
        }
        blocks
    };
    page(
        &mut state,
        0,
        1,
        "do the thing first answer",
        answer(false),
        true,
    );
    for event in exec_events(1, "manual", "pwd", "exit_code: 0\nstdout:\n/work", false) {
        state.apply(event).unwrap();
    }
    assert_eq!(kinds(&state), vec![Kind::User, Kind::Assistant, Kind::Exec]);
    // The next agent message arrives below the shell block, as if the reader had
    // written it at that point of the conversation.
    page(
        &mut state,
        0,
        1,
        "do the thing first answer second answer",
        answer(true),
        true,
    );
    assert_eq!(
        kinds(&state),
        vec![Kind::User, Kind::Assistant, Kind::Exec, Kind::Assistant]
    );
    let displayed = state.display();
    let shell = displayed.find("exec $ pwd").unwrap();
    assert!(displayed[..shell].contains("first answer"), "{displayed}");
    assert!(displayed[shell..].contains("second answer"), "{displayed}");
}

#[test]
fn live_shell_output_joins_the_page_the_turn_saves() {
    let mut state = ready();
    state.submitted("do the thing");
    assert!(!state.page_selected());
    for event in exec_events(1, "manual", "pwd", "exit_code: 0\nstdout:\n/work", false) {
        state.apply(event).unwrap();
    }
    assert_eq!(kinds(&state), vec![Kind::User, Kind::Exec]);
    state
        .apply(Event {
            sequence: 3,
            turn_id: None,
            kind: EventKind::PageState {
                page: spore_protocol::Page {
                    prompt_id: 4,
                    index: 0,
                    archived: Some(false),
                    favorite: false,
                    detached: false,
                },
                total: 1,
            },
        })
        .unwrap();
    assert_eq!(
        state.execs[0].page,
        Some(spore_tui::execs::ExecPage {
            session: None,
            index: 0,
        })
    );
    // Reading the finished page back keeps the block where it was run: above the
    // answer the turn produced after it.
    state.busy = false;
    page(
        &mut state,
        0,
        1,
        "do the thing answer",
        serde_json::json!([
            {"kind": "user", "text": "do the thing"},
            {"kind": "assistant", "text": "answer"},
        ]),
        true,
    );
    assert!(state.page_selected());
    assert_eq!(kinds(&state), vec![Kind::User, Kind::Exec, Kind::Assistant]);
}

use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::{ClientState, commands::Interaction};

#[test]
fn every_successful_resume_opens_a_fresh_live_page_on_turn_start() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    for sequence in 1..=2 {
        state.active_turn = None;
        state.busy = false;
        state
            .pages
            .load(
                &json!({"index":0,"total":1,"text":"old page","offset":0}),
                false,
            )
            .unwrap();
        let action = ui.submit("/goal resume", &mut state).unwrap().unwrap();
        ui.track("resume".into(), action.pending);
        ui.receive(
            &json!({"id":"resume","result":{"status":"active","objective":"work"}}),
            &mut state,
        );
        assert!(state.goal_resume_page);
        assert_eq!(state.pages.text.as_deref(), Some("old page"));
        state
            .apply(Event {
                sequence,
                turn_id: Some(format!("turn-{sequence}")),
                kind: EventKind::TurnStarted,
            })
            .unwrap();
        assert!(!state.goal_resume_page);
        assert!(state.pages.follow_latest);
        assert!(state.pages.text.is_none());
        assert_eq!(state.entries[0].text, "Continue your goal");
        assert!(!state.display().contains("old page"));
    }
}

#[test]
fn goal_status_and_failed_resume_do_not_open_pages() {
    for (command, reply) in [
        (
            "/goal status",
            json!({"result":{"status":"active","objective":"work"}}),
        ),
        (
            "/goal resume",
            json!({"error":{"code":-32000,"message":"no goal"}}),
        ),
        (
            "/goal resume",
            json!({"result":{"status":"completed","objective":"work"}}),
        ),
    ] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        let action = ui.submit(command, &mut state).unwrap().unwrap();
        ui.track("goal".into(), action.pending);
        let mut reply = reply;
        reply["id"] = json!("goal");
        ui.receive(&reply, &mut state);
        assert!(!state.goal_resume_page);
        assert!(state.help_scroll.is_none());
        let command = state
            .entries
            .iter()
            .rev()
            .find(|entry| entry.role == "command");
        if command.is_some() {
            assert!(state.command_note.is_some());
        }
    }
}

#[test]
fn empty_goal_status_is_shown_as_a_command_result() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/goal status", &mut state).unwrap().unwrap();
    ui.track("goal".into(), action.pending);
    ui.receive(&json!({"id":"goal","result":null}), &mut state);
    assert_eq!(state.command_note.as_deref(), Some("No goal is recorded."));
}

#[test]
fn goal_status_error_is_shown_as_a_command_result() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/goal status", &mut state).unwrap().unwrap();
    ui.track("goal".into(), action.pending);
    ui.receive(
        &json!({"id":"goal","error":{"code":-32000,"message":"compaction is in progress; cancel or wait"}}),
        &mut state,
    );
    let output = state
        .command_note
        .clone()
        .or_else(|| state.entries.last().map(|entry| entry.text.clone()));
    assert_eq!(
        output.as_deref(),
        Some("compaction is in progress; cancel or wait")
    );
}

#[test]
fn changing_a_goal_shows_the_previous_status_and_the_new_objective() {
    for command in [
        "/goal set new objective",
        "/goal select solve",
        "/goal select quality",
        "/goal select full-analysis",
        "/goal select document",
        "/goal select custom",
    ] {
        for status in ["active", "paused", "stopped", "completed"] {
            let mut ui = Interaction::default();
            let mut state = ClientState::default();
            state.ready = true;
            state.goal = Some(json!({"objective":"stale cached objective", "status":"paused"}));
            let action = ui.submit(command, &mut state).unwrap().unwrap();
            ui.track("change".into(), action.pending);
            let reply = json!({"id":"change", "result":{
                "id":"new-id", "status":"active", "objective":"new objective",
                "turns":0, "tokens":0, "budget":{"max_tokens":50_000_000},
                "previous_goal":{"id":"old-id", "status":status, "objective":"old objective"}
            }});
            ui.receive(&reply, &mut state);
            assert_eq!(state.goal.as_ref().unwrap()["id"], "new-id");
            assert_eq!(state.goal.as_ref().unwrap()["objective"], "new objective");
            let output = state
                .sections()
                .into_iter()
                .find(|section| section.kind == spore_tui::sections::Kind::Command)
                .unwrap()
                .text;
            assert!(
                output.starts_with(&format!(
                    "$ {command}\nPrevious goal ({status}) · old objective\nNew goal:\nGoal active"
                )),
                "{output}"
            );
            assert!(output.ends_with("new objective"), "{output}");
            assert!(!output.contains("stale cached objective"));
            let prompt = ui.take_deferred_prompt().unwrap();
            assert!(prompt.starts_with("new objective\n"));
            assert!(!prompt.contains("old objective"));
            for requirement in [
                "Context-window pressure, a large scope, and unfinished coverage are not blockers",
                "durable checkpoint",
                "host compacts context automatically",
                "No model-callable compaction tool is required",
                "emit neither terminal marker",
                "Resume from the checkpoint after compaction",
                "cumulative goal token budget",
                "actual compaction failure with its observed error",
                "A blocked subtask does not block independent work",
                "Record its blocker and continue other authorized steps",
                "only when no further authorized progress is possible",
            ] {
                assert!(prompt.contains(requirement), "{requirement}");
            }
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
            terminal
                .draw(|frame| {
                    spore_tui::ui::draw_interactive(
                        frame,
                        &state,
                        &spore_tui::Editor::default(),
                        0,
                        &ui,
                    )
                })
                .unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                screen.contains(&format!("Previous goal ({status})")),
                "{screen}"
            );
            assert!(screen.contains("old objective"), "{screen}");
            assert!(screen.contains("New goal:"), "{screen}");
            assert!(screen.contains("new objective"), "{screen}");
        }
    }
}

#[test]
fn a_failed_goal_change_keeps_the_old_goal_and_sends_no_new_prompt() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let previous = json!({"id":"old-id", "objective":"keep me", "status":"paused"});
    state.goal = Some(previous.clone());
    let action = ui
        .submit("/goal select missing", &mut state)
        .unwrap()
        .unwrap();
    ui.track("change".into(), action.pending);
    ui.receive(
        &json!({"id":"change", "error":{"message":"no goal template with this name exists"}}),
        &mut state,
    );
    assert_eq!(state.goal, Some(previous));
    assert!(ui.take_deferred_prompt().is_none());
}

#[test]
fn long_goal_status_renders_in_the_live_transcript() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    let objective = "Use /skill:todo-solver to complete every pending item in the active TODO file until every item is complete or blocked. Do not wait for user decisions.";
    let action = ui.submit("/goal status", &mut state).unwrap().unwrap();
    ui.track("goal".into(), action.pending);
    ui.receive(
        &json!({"id":"goal","result":{"status":"paused","turns":0,"tokens":0,"budget":{"max_tokens":50_000_000},"objective":objective}}),
        &mut state,
    );
    let entry = state
        .entries
        .last()
        .filter(|entry| entry.role == "command")
        .expect("goal status must append a command block");
    assert!(entry.text.contains("Goal paused"), "{}", entry.text);
    assert!(entry.text.contains(objective), "{}", entry.text);
    assert!(state.command_note.is_none());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, &state, &spore_tui::Editor::default(), 0, &ui);
        })
        .unwrap();
    let screen = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("Goal paused"), "{screen}");
    assert!(!screen.contains("Command result"), "{screen}");
}

fn started(state: &mut ClientState, sequence: u64, turn: &str) {
    state
        .apply(Event {
            sequence,
            turn_id: Some(turn.into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
}

fn finished_goal_page(state: &mut ClientState) {
    state.goal = Some(json!({"status":"active","objective":"work"}));
    state.active_turn = None;
    state.busy = false;
    state
        .pages
        .load(
            &json!({"index":0,"total":1,"text":"old page","offset":0}),
            true,
        )
        .unwrap();
}

#[test]
fn an_automatic_goal_continuation_opens_a_fresh_live_page() {
    let mut state = ClientState::default();
    for (round, sequence) in [(1, 1), (2, 2)] {
        finished_goal_page(&mut state);
        started(&mut state, sequence, &format!("turn-{round}"));
        assert!(state.pages.text.is_none(), "round {round}");
        assert!(state.pages.follow_latest);
        assert_eq!(state.entries[0].text, "Continue your goal");
        assert_eq!(
            state
                .entries
                .iter()
                .filter(|entry| entry.text == "Continue your goal")
                .count(),
            1,
            "one page for each continuation"
        );
        assert!(!state.display().contains("old page"));
    }
}

#[test]
fn an_automatic_continuation_keeps_a_reader_who_scrolled_back() {
    let mut state = ClientState::default();
    finished_goal_page(&mut state);
    state.pages.scroll = 12;
    started(&mut state, 1, "turn-1");
    assert_eq!(state.pages.text.as_deref(), Some("old page"));
    assert_eq!(state.pages.scroll, 12);
    assert!(state.page_selected());
    assert!(!state.entries.iter().any(|e| e.text == "Continue your goal"));
}

#[test]
fn a_turn_without_an_active_goal_keeps_the_old_behavior() {
    let mut state = ClientState::default();
    finished_goal_page(&mut state);
    state.goal = None;
    started(&mut state, 1, "turn-1");
    assert!(!state.entries.iter().any(|e| e.text == "Continue your goal"));
}

#[test]
fn a_side_turn_does_not_open_a_goal_page() {
    let mut state = ClientState::default();
    finished_goal_page(&mut state);
    state.side_turn = Some("side".into());
    started(&mut state, 1, "side");
    assert!(!state.entries.iter().any(|e| e.text == "Continue your goal"));
    assert!(state.pages.text.is_some());
}

#[test]
fn a_user_prompt_during_an_active_goal_opens_one_page() {
    let mut state = ClientState::default();
    finished_goal_page(&mut state);
    state.submitted("my own question");
    started(&mut state, 1, "turn-1");
    assert_eq!(
        state
            .entries
            .iter()
            .filter(|entry| entry.role == "user")
            .count(),
        1
    );
    assert!(!state.entries.iter().any(|e| e.text == "Continue your goal"));
}

#[test]
fn an_automatic_continuation_keeps_a_held_live_transcript() {
    let mut state = ClientState::default();
    state.goal = Some(json!({"status":"active","objective":"work"}));
    state.entries.push(spore_tui::Entry {
        role: "assistant".into(),
        text: "earlier answer".into(),
        turn: Some("t0".into()),
        tool_id: None,
        images: Vec::new(),
    });
    state.transcript_scroll = 9;
    started(&mut state, 1, "turn-1");
    assert_eq!(state.transcript_scroll, 9, "the held offset stays");
    assert_eq!(state.entries[0].text, "earlier answer");
    assert!(!state.entries.iter().any(|e| e.text == "Continue your goal"));
}

fn ready_state(session: &str) -> ClientState {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session": session});
    state
}

#[test]
fn a_restarted_client_reads_the_goal_once_and_without_a_note() {
    let mut ui = Interaction::default();
    let mut state = ready_state("s1");
    let action = ui.goal_sync_request(&state).expect("one silent read");
    assert!(matches!(
        action.command,
        spore_protocol::Command::GoalStatus
    ));
    ui.track("sync".into(), action.pending);
    ui.receive(
        &json!({"id":"sync","result":{"status":"active","objective":"work"}}),
        &mut state,
    );
    assert_eq!(state.goal.as_ref().unwrap()["status"], "active");
    assert!(state.command_note.is_none(), "no transcript note");
    assert!(state.entries.is_empty());
    assert!(ui.goal_sync_request(&state).is_none(), "once per session");
    // A new session reads again.
    state.snapshot = json!({"session": "s2"});
    assert!(ui.goal_sync_request(&state).is_some());
}

#[test]
fn the_silent_goal_read_waits_for_an_idle_ready_client() {
    let mut ui = Interaction::default();
    let mut state = ready_state("s1");
    state.busy = true;
    assert!(ui.goal_sync_request(&state).is_none());
    state.busy = false;
    state.ready = false;
    assert!(ui.goal_sync_request(&state).is_none());
    assert!(ClientState::default().snapshot["session"].is_null());
    assert!(ui.goal_sync_request(&ClientState::default()).is_none());
}

#[test]
fn a_failed_or_empty_goal_read_leaves_no_goal_and_no_note() {
    for reply in [
        json!({"id":"sync","result":null}),
        json!({"id":"sync","result":{"status":"completed"}}),
        json!({"id":"sync","error":{"code":-32000,"message":"no goal"}}),
    ] {
        let mut ui = Interaction::default();
        let mut state = ready_state("s1");
        let action = ui.goal_sync_request(&state).unwrap();
        ui.track("sync".into(), action.pending);
        ui.receive(&reply, &mut state);
        assert_ne!(
            state.goal.as_ref().map(|goal| goal["status"].clone()),
            Some(json!("active"))
        );
        assert!(!state.entries.iter().any(|e| e.role == "command"));
    }
}

#[test]
fn a_restarted_client_opens_a_page_for_an_automatic_continuation() {
    let mut ui = Interaction::default();
    let mut state = ready_state("s1");
    let action = ui.goal_sync_request(&state).unwrap();
    ui.track("sync".into(), action.pending);
    ui.receive(
        &json!({"id":"sync","result":{"status":"active","objective":"work"}}),
        &mut state,
    );
    state
        .pages
        .load(
            &json!({"index":0,"total":1,"text":"old page","offset":0}),
            true,
        )
        .unwrap();
    started(&mut state, 1, "turn-1");
    assert_eq!(state.entries[0].text, "Continue your goal");
    assert!(state.pages.text.is_none());
}

#[test]
fn e5_a_failed_continuation_keeps_its_page_and_shows_the_failure() {
    let mut state = ClientState::default();
    finished_goal_page(&mut state);
    started(&mut state, 1, "turn-1");
    assert_eq!(state.entries[0].text, "Continue your goal");

    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("turn-1".into()),
            kind: EventKind::TurnFinished {
                text: "provider quota is exhausted".into(),
                status: "failed".into(),
                prompt_id: Some(2),
                elapsed_ms: Some(40),
            },
        })
        .unwrap();

    assert_eq!(state.status, "failed");
    assert_eq!(
        state.entries[0].text, "Continue your goal",
        "the page stays after a failure"
    );
    assert!(
        state
            .entries
            .iter()
            .any(|entry| entry.text.contains("provider quota is exhausted")),
        "{:?}",
        state.entries.iter().map(|e| &e.text).collect::<Vec<_>>()
    );
    assert!(
        state.goal.is_some(),
        "the client keeps the goal state the server owns"
    );
}

#[test]
fn e7_a_reloaded_page_keeps_the_server_index_and_total() {
    let mut state = ClientState::default();
    // The server writes one page for each turn: the goal, then its continuation.
    state
        .pages
        .load(
            &json!({"index":1,"total":2,"text":"continued answer","offset":0}),
            false,
        )
        .unwrap();
    assert_eq!(state.pages.total, 2, "the client counts the server pages");
    assert_eq!(
        state.pages.index,
        Some(1),
        "the reloaded page is the newest"
    );
    assert!(state.pages.text.as_deref().unwrap().contains("continued"));
}

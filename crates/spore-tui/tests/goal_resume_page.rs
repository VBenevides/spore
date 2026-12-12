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
        "/goal select review",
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

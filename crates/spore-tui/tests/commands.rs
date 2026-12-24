use ratatui::layout::Rect;
use serde_json::{Value, json};
use spore_protocol::{Command, Event, EventKind};
use spore_tui::{
    ClientState, Editor, QueuedPrompt,
    commands::{
        COMMAND_SPECS, COMMANDS, CommandContext, CommandKind, HOTKEYS, Interaction, Mode, OpsHit,
        Pending, PickerKind, SendMode, command_spec, filter_suggestions, help, hotkeys,
        ops_elapsed, session_summary, tab_completion,
    },
    completion::SkillSpec,
};
use std::collections::HashSet;

fn command_output(state: &ClientState) -> Option<String> {
    state.command_note.clone().or_else(|| {
        state
            .entries
            .iter()
            .rev()
            .find(|entry| entry.role == "command")
            .map(|entry| entry.text.clone())
    })
}

#[test]
fn a_setting_saved_during_a_turn_does_not_change_the_displayed_value() {
    for (input, reply) in [
        ("/mode ask", json!({"mode":"ask","deferred":true})),
        ("/delegate off", json!({"enabled":false,"deferred":true})),
        (
            "/approval-policy strict",
            json!({"approval_policy":"strict","deferred":true}),
        ),
        ("/adhd on", json!({"adhd":true,"deferred":true})),
    ] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        state.snapshot = json!({
            "mode": "act",
            "delegation": {"enabled": true},
            "approval_policy": "lax",
            "adhd": false,
        });
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        ui.track(format!("{input}-saved"), action.pending);
        ui.receive(
            &json!({"id":format!("{input}-saved"),"result":reply}),
            &mut state,
        );
        assert_eq!(
            state.command_note.as_deref(),
            Some("Saved. The change applies when the current turn ends."),
            "{input}"
        );
        assert_eq!(state.snapshot["mode"], "act", "{input}");
        assert_eq!(state.snapshot["delegation"]["enabled"], true, "{input}");
        assert_eq!(state.snapshot["approval_policy"], "lax", "{input}");
        assert_eq!(state.snapshot["adhd"], false, "{input}");
    }
}

#[test]
fn no_argument_commands_reject_extra_words_without_local_effects() {
    for name in [
        "/jobs",
        "/services",
        "/agents",
        "/clear",
        "/profiling",
        "/help",
        "/hotkeys",
        "/session",
        "/usage",
        "/compact",
    ] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        state.snapshot = json!({"session":"s1"});
        let spec = command_spec(name).unwrap();
        let error = ui
            .submit(&format!("{name} extra"), &mut state)
            .err()
            .expect("extra arguments must fail");
        assert_eq!(error, format!("Usage: {}", spec.usage), "{name}");
        assert!(!ui.take_clear_composer(), "{name}");
        assert!(ui.settings.is_none(), "{name}");
        assert!(matches!(ui.mode, Mode::Chat), "{name}");
        assert!(state.command_note.is_none(), "{name}");
    }
}

#[test]
fn prompts_preserve_leading_spaces_and_tabs() {
    for text in ["  indented", "\tindented", " \tindented"] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        let action = ui.submit(text, &mut state).unwrap().unwrap();
        assert!(
            matches!(&action.command, Command::Prompt { text: sent, .. } if sent == text),
            "prompt whitespace changed for {text:?}"
        );
    }
}

#[test]
fn inline_settings_runs_without_sending_the_draft() {
    for (input, draft) in [
        ("Test //settings", "Test"),
        ("Test //settings again", "Test again"),
        ("Test //settings ", "Test"),
    ] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        assert!(matches!(action.command, Command::GetSettings));
        assert_eq!(ui.take_composer_replacement().as_deref(), Some(draft));
    }
}

#[test]
fn inline_clear_discards_the_whole_draft() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(
        ui.submit("Test //clear again", &mut state)
            .unwrap()
            .is_none()
    );
    assert!(ui.take_clear_composer());
    assert_eq!(ui.take_composer_replacement(), None);
}

#[test]
fn tab_completion_leaves_a_space_before_arguments() {
    assert_eq!(tab_completion("/bt").as_deref(), Some("/btw "));
    assert_eq!(tab_completion("/btw").as_deref(), Some("/btw "));
    assert_eq!(tab_completion("/compact").as_deref(), Some("/compact "));
    assert_eq!(tab_completion("/").as_deref(), None);
    assert_eq!(tab_completion("/nope").as_deref(), None);
}

#[test]
fn command_table_is_unique_complete_and_dispatchable() {
    let names: HashSet<_> = COMMAND_SPECS.iter().map(|spec| spec.name).collect();
    assert_eq!(names.len(), COMMAND_SPECS.len(), "duplicate command name");
    assert_eq!(COMMANDS.len(), COMMAND_SPECS.len());
    for spec in &COMMAND_SPECS {
        assert!(
            COMMANDS.contains(&spec.name),
            "{} is missing from COMMANDS",
            spec.name
        );
        assert!(
            !spec.description.is_empty(),
            "{} has no description",
            spec.name
        );
        assert!(
            filter_suggestions(spec.name, spec.context).contains(&spec.name),
            "{} is hidden from its own context",
            spec.name
        );
    }
    for kind in CommandKind::ALL {
        assert!(
            COMMAND_SPECS.iter().any(|spec| spec.kind == kind),
            "{kind:?} has a dispatch path but no advertised command"
        );
    }
    for name in COMMANDS {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        state.capabilities.insert("exec".into());
        state.snapshot = json!({"reasoning_efforts": ["low", "high"]});
        let input = if matches!(
            command_spec(name).map(|spec| spec.kind),
            Some(CommandKind::Btw | CommandKind::Request | CommandKind::Exec)
        ) {
            format!("{name} sample")
        } else if matches!(
            command_spec(name).map(|spec| spec.kind),
            Some(CommandKind::SendQueue | CommandKind::SendSteer)
        ) {
            format!("{name} always")
        } else {
            name.to_owned()
        };
        let result = ui.submit(&input, &mut state);
        assert!(
            result.is_ok(),
            "{name} did not dispatch to a recognized path: {:?}",
            result.err()
        );
    }
}

#[test]
fn every_implemented_command_is_advertised() {
    for name in [
        "/new",
        "/resume",
        "/model",
        "/login",
        "/settings",
        "/storage",
        "/agents",
        "/compact",
        "/attach",
        "/branch",
        "/rewind",
        "/tree",
        "/approval-policy",
        "/clear",
        "/fs",
        "/adhd",
        "/btw",
        "/request",
    ] {
        assert!(
            COMMANDS.contains(&name),
            "{name} is implemented but absent from the command table"
        );
        assert_eq!(
            COMMAND_SPECS
                .iter()
                .filter(|spec| spec.name == name)
                .count(),
            1,
            "{name} must have exactly one table entry"
        );
    }
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let error = match ui.submit("/unknown", &mut state) {
        Err(error) => error,
        Ok(_) => panic!("a solo unknown command must fail"),
    };
    assert!(error.contains("Unknown command /unknown"), "{error}");
}

#[test]
fn a_bare_slash_is_a_command_error_not_a_prompt() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    for text in ["/", "  /  ", "/\n"] {
        let error = match ui.submit(text, &mut state) {
            Err(error) => error,
            Ok(_) => panic!("a bare slash must fail instead of sending {text:?}"),
        };
        assert!(error.contains("A bare / names no command"), "{error}");
        assert!(error.contains("/help"), "{error}");
    }
    // Slash text with arguments still reaches the model.
    let action = ui.submit("/hello there", &mut state).unwrap().unwrap();
    assert!(matches!(&action.command, Command::Prompt { text, .. } if text == "/hello there"));
}

#[test]
fn a_solo_unknown_command_is_an_error_but_arguments_remain_prompt_text() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let error = match ui.submit("/job", &mut state) {
        Err(error) => error,
        Ok(_) => panic!("a solo unknown command must fail"),
    };
    assert!(error.contains("Unknown command /job"), "{error}");
    assert!(error.contains("/jobs"), "{error}");
    assert!(error.contains("//job"), "{error}");

    let action = ui.submit("/job now", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { text, .. } if text == "/job now"),
        "an unknown slash command with arguments stays a prompt"
    );
}

#[test]
fn a_command_like_token_can_suggest_a_matching_skill() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.skills = vec![SkillSpec {
        name: "format-commit".into(),
        description: String::new(),
        model_invocable: false,
    }];
    let error = match ui.submit("/format", &mut state) {
        Err(error) => error,
        Ok(_) => panic!("a solo unknown command must fail"),
    };
    assert!(error.contains("Unknown command /format"), "{error}");
    assert!(
        error.contains("Did you mean /skill:format-commit?"),
        "{error}"
    );
}

#[test]
fn a_solo_unknown_skill_is_an_error_but_arguments_remain_prompt_text() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.skills = vec![SkillSpec {
        name: "format-commit".into(),
        description: String::new(),
        model_invocable: false,
    }];
    let error = match ui.submit("/skill:format-comm", &mut state) {
        Err(error) => error,
        Ok(_) => panic!("a solo unknown skill must fail"),
    };
    assert!(
        error.contains("Unknown skill /skill:format-comm"),
        "{error}"
    );
    assert!(error.contains("/skill:format-commit"), "{error}");
    assert!(error.contains("Tab"), "{error}");

    let action = ui
        .submit("/skill:format-comm now", &mut state)
        .unwrap()
        .unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { text, .. } if text == "/skill:format-comm now"),
        "an unknown skill with arguments stays a prompt"
    );
    let action = ui
        .submit("/skill:format-commit", &mut state)
        .unwrap()
        .unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { text, .. } if text == "/skill:format-commit"),
        "a known skill stays a prompt"
    );
}

#[test]
fn help_and_filter_suggestions_come_from_the_table() {
    let text = help(CommandContext::Chat);
    for spec in &COMMAND_SPECS {
        assert!(
            text.contains(spec.usage),
            "{} usage is missing from help",
            spec.name
        );
    }
    assert_eq!(
        filter_suggestions("/", CommandContext::Chat),
        COMMANDS.to_vec()
    );
    assert_eq!(
        filter_suggestions("/at", CommandContext::Chat),
        vec!["/attach"]
    );
    assert!(filter_suggestions("/ag", CommandContext::Chat).contains(&"/agents"));
    assert!(filter_suggestions("/b", CommandContext::Chat).contains(&"/btw"));
    assert!(filter_suggestions("/req", CommandContext::Chat).contains(&"/request"));
    assert!(filter_suggestions("/zzz", CommandContext::Chat).is_empty());
    assert!(text.contains("/btw QUESTION"));
    assert!(text.contains("Ask a detached side question without entering context"));
    assert!(text.contains("/request TEXT"));
    assert!(text.contains("Save a detached FEAT/BUG request document"));
}

#[test]
fn attach_is_discoverable_and_manages_pending_paths() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(
        ui.submit("/attach assets/plot one.png", &mut state)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        state.command_note.as_deref(),
        Some("Attachment pending: assets/plot one.png (1 of 8).")
    );
    ui.submit("/attach assets/plot one.png", &mut state)
        .unwrap();
    assert_eq!(
        state.command_note.as_deref(),
        Some("Attachment is already pending.")
    );
    let action = ui.submit("describe it", &mut state).unwrap().unwrap();
    assert!(
        matches!(action.command, Command::Prompt { attachments, .. } if attachments == ["assets/plot one.png"])
    );
    ui.submit("/attach second.png", &mut state).unwrap();
    ui.submit("/attach", &mut state).unwrap();
    assert_eq!(
        state.command_note.as_deref(),
        Some("Cleared 1 pending attachment(s).")
    );
    assert!(state.notes.is_empty());
}

#[test]
fn attach_markers_track_new_attachments_only() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    ui.submit("/attach first.png", &mut state).unwrap();
    assert_eq!(ui.take_composer_insert().as_deref(), Some("[Image 1] "));
    ui.submit("/attach second.png", &mut state).unwrap();
    assert_eq!(ui.take_composer_insert().as_deref(), Some("[Image 2] "));
    ui.submit("/attach first.png", &mut state).unwrap();
    assert_eq!(ui.take_composer_insert(), None, "duplicates add no marker");
    assert_eq!(ui.pending_attachments(), ["first.png", "second.png"]);
    ui.submit("/attach", &mut state).unwrap();
    assert_eq!(ui.take_composer_insert(), None, "clearing adds no marker");
    assert!(ui.pending_attachments().is_empty());
}

#[test]
fn services_command_lists_only_services_and_jobs_lists_only_jobs() {
    let rows = json!({"id":"list","result":{"jobs":[
        {"session_id":"s1","id":"svc","kind":"service","status":"running","command":"redis-server","started_at":100,"finished_at":0},
        {"session_id":"s1","id":"job","kind":"job","status":"running","command":"cargo test","started_at":100,"finished_at":0}
    ]}});
    for (input, pending, id) in [("/services", "services", "svc"), ("/jobs", "jobs", "job")] {
        let mut state = ClientState::default();
        state.snapshot = json!({"session":"s1"});
        let mut ui = Interaction::default();
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        assert!(matches!(
            action.command,
            Command::ListJobs { session: None }
        ));
        assert_eq!(
            matches!(action.pending, Pending::Services),
            pending == "services"
        );
        ui.track("list".into(), action.pending);
        ui.receive(&rows, &mut state);
        let panel = ui.ops_panel.as_ref().expect("panel");
        assert_eq!(panel.visible_len(), 1, "{input}");
        assert_eq!(panel.selected_row().unwrap().id(), id, "{input}");
    }
}

#[test]
fn jobs_and_agents_dispatch_and_build_tabbed_panels() {
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"s1"});
    let mut ui = Interaction::default();

    let action = ui.submit("/jobs", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        Command::ListJobs { session: None }
    ));
    assert!(matches!(action.pending, Pending::Jobs));
    ui.track("jobs".into(), action.pending);
    ui.receive(
        &json!({"id":"jobs","result":{"jobs":[
            {"session_id":"s1","id":"j1","status":"running","command":"cargo test","started_at":100,"finished_at":0},
            {"session_id":"s2","id":"j2","status":"succeeded","command":"make","started_at":90,"finished_at":95}
        ]}}),
        &mut state,
    );
    let panel = ui.ops_panel.as_ref().expect("jobs panel");
    assert_eq!(panel.counts(), (1, 2));
    assert_eq!(panel.visible_len(), 1);
    assert!(panel.selected_row().is_some());
    assert_eq!(ops_elapsed(100, 0, 160), "1m");

    let action = ui.submit("/agents", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        Command::ListAgents { session: None }
    ));
    assert!(matches!(action.pending, Pending::Agents));
    ui.track("agents".into(), action.pending);
    ui.receive(
        &json!({"id":"agents","result":{"agents":[
            {"session_id":"s1","id":"a1","task":"inspect","status":"running","started_at":100,"finished_at":0,"output":"working","output_truncated":false,"error":null},
            {"session_id":"s2","id":"a2","task":"other","status":"completed","started_at":80,"finished_at":90,"output":"done","output_truncated":false,"error":null}
        ]}}),
        &mut state,
    );
    ui.ops_switch_tab(true);
    assert_eq!(ui.ops_panel.as_ref().unwrap().visible_len(), 2);
    let detail = ui.open_selected_agent().expect("agent detail request");
    assert!(
        matches!(detail.command, Command::AgentDetail { ref session, ref agent } if session == "s1" && agent == "a1")
    );
    ui.track("detail".into(), detail.pending);
    ui.receive(
        &json!({"id":"detail","result":{
            "agent":{"session_id":"s1","id":"a1","task":"inspect","status":"running","started_at":100,"finished_at":0,"output":"working","output_truncated":false,"error":null},
            "transcript":[{"role":"assistant","text":"checking","tool":null,"is_error":false}]
        }}),
        &mut state,
    );
    let view = ui.agent_view.as_ref().expect("agent view");
    assert_eq!(view.transcript.len(), 1);
    ui.close_agent_view();
    assert!(ui.agent_view.is_none());
}

#[test]
fn agent_panel_mouse_click_opens_detail() {
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"s1"});
    let mut ui = Interaction::default();
    let action = ui.submit("/agents", &mut state).unwrap().unwrap();
    ui.track("agents".into(), action.pending);
    ui.receive(
        &json!({"id":"agents","result":{"agents":[
            {"session_id":"s1","id":"a1","task":"inspect","status":"running","started_at":100,"finished_at":0,"output":"working","output_truncated":false,"error":null}
        ]}}),
        &mut state,
    );
    ui.add_ops_hits([OpsHit {
        rect: Rect::new(0, 0, 20, 1),
        index: 0,
    }]);
    let action = ui.ops_click(5, 0).expect("clicked agent");
    assert!(matches!(action.command, Command::AgentDetail { .. }));
}

#[test]
fn slash_commands_keep_their_existing_actions() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(matches!(
        ui.submit("/new", &mut state).unwrap().unwrap().command,
        Command::NewSession
    ));
    assert!(ui.submit("/model a b c", &mut state).is_err());
    let command = "/deny x";
    let action = ui.submit(command, &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { .. }),
        "{command} should fall through as literal prompt text"
    );
    assert!(ui.submit("/unknown", &mut state).is_err());
    assert!(ui.submit("/quit", &mut state).is_err());
    assert!(ui.submit("/state", &mut state).is_err());
    assert!(
        matches!(ui.submit("/resume saved", &mut state).unwrap().unwrap().command, Command::Resume { session } if session == "saved")
    );
    assert!(
        matches!(ui.submit("/model claude custom-model", &mut state).unwrap().unwrap().command, Command::SelectModel { provider, model } if provider == "claude" && model == "custom-model")
    );
}

#[test]
fn compact_dispatches_and_rejects_arguments() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::Compact));
    assert!(matches!(action.pending, Pending::Compact));

    let error = ui
        .submit("/compact extra", &mut state)
        .err()
        .expect("usage error");
    assert_eq!(error, "Usage: /compact");
    assert!(matches!(ui.mode, Mode::Chat));
    assert!(ui.submit("/compact", &mut state).unwrap().is_some());
}

#[test]
fn compact_reports_accepted_compacted_nothing_and_errors() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();

    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("accepted".into(), action.pending);
    ui.receive(
        &json!({"id":"accepted","result":{"accepted":true}}),
        &mut state,
    );
    assert_eq!(state.command_note.as_deref(), Some("Compaction started."));
    assert!(state.notes.is_empty());

    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("compacted".into(), action.pending);
    ui.receive(
        &json!({"id":"compacted","result":{"compacted":true,"through":4}}),
        &mut state,
    );
    assert_eq!(
        state.command_note.as_deref(),
        Some("Context compacted through page 4.")
    );

    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("nothing".into(), action.pending);
    ui.receive(
        &json!({"id":"nothing","result":{"accepted":false,"compacted":false}}),
        &mut state,
    );
    assert_eq!(
        state.command_note.as_deref(),
        Some("Nothing to compact: no older interaction.")
    );

    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("failed".into(), action.pending);
    ui.receive(
        &json!({"id":"failed","error":{"message":"compaction failed"}}),
        &mut state,
    );
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("compaction failed")
    );
    assert!(state.command_note.is_none());

    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("projected".into(), action.pending);
    ui.receive(
        &json!({"id":"projected","result":{"compacted":true,"projected":true}}),
        &mut state,
    );
    assert_eq!(state.command_note.as_deref(), Some("Context compacted."));
}

#[test]
fn api_proxy_status_opens_the_overlay_instead_of_dumping_json() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();

    let action = ui.submit("/api-proxy status", &mut state).unwrap().unwrap();
    assert!(matches!(action.pending, Pending::ApiProxy));
    ui.track("proxy".into(), action.pending);
    let status = json!({
        "enabled": true,
        "host": "127.0.0.1",
        "port": 9001,
        "configuration": {"port": 9001},
        "key_file": "/tmp/proxy-key",
    });
    ui.receive(&json!({"id":"proxy","result":status.clone()}), &mut state);

    assert_eq!(state.proxy_status.as_ref(), Some(&status));
    assert_eq!(state.proxy_scroll, 0);
    assert_eq!(
        state.command_note.as_deref(),
        Some("API proxy running on 127.0.0.1:9001. Esc closes status.")
    );
    assert!(
        !state.command_note.as_deref().unwrap().contains('{'),
        "the raw status JSON stays out of the command note"
    );

    let action = ui.submit("/api-proxy status", &mut state).unwrap().unwrap();
    ui.track("stopped".into(), action.pending);
    ui.receive(
        &json!({"id":"stopped","result":{"enabled":false,"host":"127.0.0.1","port":9001}}),
        &mut state,
    );
    assert_eq!(
        state.command_note.as_deref(),
        Some("API proxy stopped. Esc closes status.")
    );
    assert_eq!(state.proxy_scroll, 0);
}

#[test]
fn storage_opens_its_section_and_cleans_on_demand() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();

    let action = ui.submit("/storage", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::GetSettings));
    assert!(matches!(action.pending, Pending::Settings));

    let action = ui.submit("/storage clean", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::CleanStorage));
    assert!(matches!(action.pending, Pending::Storage));
    ui.track("clean".into(), action.pending);
    ui.receive(
        &json!({
            "id":"clean",
            "result":{
                "sessions_deleted":2,
                "live_skipped":1,
                "shell_entries_deleted":3,
                "tools_pruned":4,
                "bytes_freed":2048,
                "errors":0,
            }
        }),
        &mut state,
    );
    let note = state.command_note.clone().unwrap_or_default();
    assert!(note.contains("2 session(s)"), "{note}");
    assert!(note.contains("3 scratch dir(s)"), "{note}");
    assert!(note.contains("4 archived output(s)"), "{note}");
    assert!(note.contains("2 KiB"), "{note}");
    assert!(note.contains("kept 1 live"), "{note}");
    assert!(!note.contains("favorite"), "{note}");

    assert!(ui.submit("/storage nope", &mut state).is_err());
}

#[test]
fn pickers_and_stale_replies_are_safe() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/resume", &mut state).unwrap().unwrap();
    ui.track("1".into(), action.pending);
    ui.receive(&json!({"id":"1","result":{"sessions":[{"id":"saved","preview":"Fix tests","current":false}]}}), &mut state);
    assert!(matches!(ui.mode, Mode::Picker(_)));
    assert!(
        matches!(ui.choose().unwrap().command, Command::Resume { session } if session == "saved")
    );
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("2".into(), action.pending);
    ui.cancel();
    ui.receive(&json!({"id":"2","result":{"models":[{"provider":"claude","id":"model","label":"Claude"}]}}), &mut state);
    assert!(matches!(ui.mode, Mode::Chat));
}

#[test]
fn login_input_is_redacted_and_not_added_to_chat() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    assert!(ui.choose().is_none());
    let action = ui.choose().unwrap();
    ui.track("1".into(), action.pending);
    ui.receive(&json!({"id":"1","result":{"provider":"codex","method":"oauth","url":"https://auth.openai.com/oauth/authorize?state=example"}}), &mut state);
    assert!(ui.masked());
    let secret = "private-code#example";
    let action = ui.submit(secret, &mut state).unwrap().unwrap();
    assert!(!format!("{:?}", action.command).contains(secret));
    assert!(matches!(action.command, Command::LoginComplete { input } if input.expose() == secret));
    assert!(state.notes.is_empty());
    assert!(state.command_note.is_none());
    assert!(state.entries.is_empty());
    ui.track("2".into(), action.pending);
    ui.receive(
        &json!({"id":"2","error":{"message":"login rejected"}}),
        &mut state,
    );
    assert!(matches!(ui.mode, Mode::Chat));
}

fn labels(ui: &Interaction) -> Vec<&str> {
    match &ui.mode {
        Mode::Picker(picker) => picker
            .items
            .iter()
            .map(|choice| choice.label.as_str())
            .collect(),
        _ => panic!("expected a picker"),
    }
}

#[test]
fn login_offers_two_categories_with_disjoint_provider_lists() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::LoginCategory));
    assert_eq!(labels(&ui), ["Subscription", "API Keys"]);

    assert!(ui.choose().is_none());
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::LoginProviders));
    assert_eq!(
        labels(&ui),
        [
            "Codex · ChatGPT subscription",
            "Claude · subscription",
            "Command Code · subscription",
            "opencode-go · Go subscription (OAuth)",
        ]
    );
    assert!(!labels(&ui).iter().any(|label| label.contains("API key")));

    assert!(ui.back());
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::LoginCategory));
    assert_eq!(labels(&ui), ["Subscription", "API Keys"]);
    ui.move_selection(1);
    assert!(ui.choose().is_none());
    assert_eq!(
        labels(&ui),
        [
            "OpenAI · API key (API billing)",
            "OpenAI-compatible Endpoint · API key (optional)",
            "Anthropic · API key (API billing)",
            "Command Code · API key",
            "opencode · API key",
            "opencode-go · API key",
        ]
    );
    assert!(
        !labels(&ui)
            .iter()
            .any(|label| label.contains("subscription"))
    );

    let mut ui = Interaction::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(
        &json!({"id":"models","result":{"models":[{"provider":"codex","id":"one","label":"Codex one"}]}}),
        &mut state,
    );
    ui.add_model_form();
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Providers));
    assert_eq!(
        labels(&ui),
        [
            "Codex · subscription",
            "Claude · subscription",
            "OpenAI · API billing",
            "OpenAI-compatible Endpoint",
            "Anthropic · API billing",
            "Command Code · API key",
            "Command Code · subscription",
            "opencode",
            "opencode-go",
        ]
    );
}

#[test]
fn resume_picker_shows_workspace_preview_messages_and_current() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui.submit("/resume", &mut state).unwrap().unwrap();
    ui.track("resume-meta".into(), action.pending);
    ui.receive(
        &json!({"id":"resume-meta","result":{"sessions":[{
            "id":"saved",
            "workspace":"/work/app",
            "path":"~/Projects/app",
            "label":"Fix tests",
            "preview":"Fix tests",
            "last_message_local":"2026-12-07 18:03:05",
            "messages":7,
            "pages":3,
            "current":true
        }]}}),
        &mut state,
    );
    let Mode::Picker(picker) = &ui.mode else {
        panic!("expected resume picker");
    };
    let label = &picker.items[0].label;
    assert!(label.starts_with("2026-12-07 18:03:05"), "{label}");
    assert!(label.contains("Fix tests"), "{label}");
    assert!(label.contains("3 pages"), "{label}");
    assert!(label.contains("7 msgs"), "{label}");
    assert!(label.contains("current"), "{label}");
}

#[test]
fn slash_search_filters_session_login_and_provider_pickers() {
    let mut state = ClientState::default();

    let mut ui = Interaction::default();
    let action = ui.submit("/resume", &mut state).unwrap().unwrap();
    ui.track("sessions".into(), action.pending);
    ui.receive(
        &json!({"id":"sessions","result":{"sessions":[
            {"id":"alpha","preview":"First","current":false},
            {"id":"beta","preview":"Second","current":false},
            {"id":"gamma","preview":"Third","current":false}
        ]}}),
        &mut state,
    );
    ui.picker_text('/');
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.searching && p.visible().len() == 3));
    for character in "beta".chars() {
        ui.picker_text(character);
    }
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.visible().len() == 1));

    let mut ui = Interaction::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    ui.picker_text('/');
    for character in "api".chars() {
        ui.picker_text(character);
    }
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.visible().len() == 1));
    assert!(ui.back());
    ui.choose();
    ui.picker_text('/');
    for character in "opencode-go".chars() {
        ui.picker_text(character);
    }
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.visible().len() == 1));

    let mut ui = Interaction::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(
        &json!({"id":"models","result":{"models":[{"provider":"codex","id":"one","label":"Codex one"}]}}),
        &mut state,
    );
    ui.add_model_form();
    ui.picker_text('/');
    for character in "anthropic".chars() {
        ui.picker_text(character);
    }
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.visible().len() == 1));
}

#[test]
fn model_picker_filters_immediately_and_slash_search_still_works() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(
        &json!({"id":"models","result":{"models":[
            {"provider":"codex","id":"one","label":"Codex one"},
            {"provider":"claude","id":"two","label":"Claude two"},
            {"provider":"claude","id":"three","label":"Claude three"}
        ]}}),
        &mut state,
    );
    ui.picker_text('/');
    ui.picker_text('l');
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.searching && p.visible().len() == 2));
    for character in "aude two".chars() {
        ui.picker_text(character);
    }
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.visible().len() == 1));
    assert!(ui.back());
    ui.picker_text('/');
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.searching && p.visible().len() == 3));
    for character in "codex".chars() {
        ui.picker_text(character);
    }
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.visible().len() == 1));
}

#[test]
fn up_and_down_wrap_for_non_empty_pickers() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    let selected = |ui: &Interaction| match &ui.mode {
        Mode::Picker(picker) => picker.selected,
        _ => panic!("expected a picker"),
    };
    assert_eq!(selected(&ui), 0);
    ui.move_selection(-1);
    assert_eq!(selected(&ui), 1);
    ui.move_selection(1);
    assert_eq!(selected(&ui), 0);
    ui.move_selection(isize::MAX);
    assert_eq!(selected(&ui), 1);
    ui.move_selection(1);
    assert_eq!(selected(&ui), 0);

    assert!(ui.choose().is_none());
    assert_eq!(selected(&ui), 0);
    ui.move_selection(-1);
    assert_eq!(selected(&ui), 3);
    ui.move_selection(isize::MAX);
    assert_eq!(selected(&ui), 3);
    ui.move_selection(1);
    assert_eq!(selected(&ui), 0);
}

#[test]
fn login_categories_start_the_expected_login_flow() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    ui.choose();
    ui.move_selection(isize::MAX);
    let action = ui.choose().expect("subscription provider action");
    assert!(matches!(action.command, Command::Login { provider } if provider == "opencode-go"));
    assert!(matches!(
        action.pending,
        spore_tui::commands::Pending::Challenge
    ));
    ui.track("device".into(), action.pending);
    ui.receive(
        &json!({
            "id": "device",
            "result": {
                "provider": "opencode-go",
                "method": "device",
                "url": "https://console.test/device",
                "user_code": "CODE-1234",
                "expires_in": 300
            }
        }),
        &mut state,
    );
    assert!(matches!(
        &ui.mode,
        Mode::Login { provider, user_code: Some(code), .. }
            if provider == "opencode-go" && code == "CODE-1234"
    ));

    let mut ui = Interaction::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    ui.move_selection(1);
    ui.choose();
    let action = ui.choose().expect("API key provider action");
    assert!(matches!(action.command, Command::Login { provider } if provider == "openai"));
    ui.track("key".into(), action.pending);
    ui.receive(
        &json!({"id":"key","result":{"provider":"openai","method":"api_key"}}),
        &mut state,
    );
    assert!(matches!(ui.mode, Mode::Login { url: None, .. }));
    let text = ui.instructions().join("\n");
    assert!(text.contains("API key"));
    assert!(text.contains("API billing"));
}

#[test]
fn login_back_returns_to_categories_and_direct_provider_still_works() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    ui.move_selection(1);
    ui.choose();
    ui.picker_text('/');
    ui.picker_text('x');
    assert!(ui.back(), "first Esc clears picker search");
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::LoginProviders));
    assert!(ui.back(), "second Esc returns to the category picker");
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::LoginCategory));
    assert_eq!(labels(&ui), ["Subscription", "API Keys"]);
    assert!(!ui.back());
    ui.cancel();
    assert!(matches!(ui.mode, Mode::Chat));

    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .expect("direct provider login");
    assert!(matches!(action.command, Command::Login { provider } if provider == "opencode-go"));
    assert!(ui.submit("/login unknown", &mut state).is_err());
    assert!(matches!(ui.mode, Mode::Chat));
}

#[test]
fn every_command_kind_has_a_dispatch_path() {
    for kind in CommandKind::ALL {
        let spec = COMMAND_SPECS
            .iter()
            .find(|spec| spec.kind == kind)
            .unwrap_or_else(|| panic!("{kind:?} is not advertised"));
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        state.capabilities.insert("exec".into());
        state.snapshot = json!({"reasoning_efforts": ["low", "high"]});
        let input = if matches!(
            kind,
            CommandKind::Btw | CommandKind::Request | CommandKind::Exec
        ) {
            format!("{} sample", spec.name)
        } else if matches!(kind, CommandKind::SendQueue | CommandKind::SendSteer) {
            format!("{} always", spec.name)
        } else {
            spec.name.to_owned()
        };
        assert!(
            ui.submit(&input, &mut state).is_ok(),
            "{kind:?} has no dispatch arm"
        );
    }
}

#[test]
fn all_advertised_aliases_resolve_and_dispatch() {
    for spec in &COMMAND_SPECS {
        for alias in spec.aliases {
            assert_eq!(
                command_spec(alias).map(|resolved| resolved.kind),
                Some(spec.kind),
                "{alias} does not resolve to {}",
                spec.name
            );
            let mut ui = Interaction::default();
            let mut state = ClientState::default();
            assert!(
                ui.submit(alias, &mut state).is_ok(),
                "{alias} did not dispatch"
            );
        }
    }
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    ui.submit("/?", &mut state).unwrap();
    assert_eq!(state.help_scroll, Some(0), "the help alias opens the panel");
    ui.submit("/keys", &mut state).unwrap();
    assert!(command_output(&state).is_some_and(|note| note.starts_with("Keys:")));
    ui.submit("/status", &mut state).unwrap();
    assert!(command_output(&state).is_some_and(|note| note.contains("Session:")));
    assert!(state.notes.is_empty());
}

#[test]
fn help_opens_a_scrollable_local_panel() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/help", &mut state).unwrap().is_none());
    assert_eq!(state.help_scroll, Some(0));
    assert!(state.command_note.is_none());
    assert!(state.notes.is_empty());
    let full = help(CommandContext::Chat);
    for spec in &COMMAND_SPECS {
        assert!(full.contains(spec.name), "{} missing from /help", spec.name);
        assert!(
            full.contains(spec.usage),
            "{} usage missing from /help",
            spec.name
        );
        for alias in spec.aliases {
            assert!(full.contains(alias), "{alias} missing from /help");
        }
    }
    assert!(ui.submit("/help extra", &mut state).is_err());
}

#[test]
fn hotkeys_are_derived_from_the_implemented_bindings() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/hotkeys", &mut state).unwrap().is_none());
    let text = command_output(&state).expect("hotkeys command result");
    assert!(state.notes.is_empty());
    assert!(text.starts_with("Keys:"));
    assert!(text.chars().count() <= 4096);
    let full = hotkeys();
    for spec in &HOTKEYS {
        assert!(
            full.contains(spec.keys),
            "{} binding is missing from /hotkeys",
            spec.keys
        );
        assert!(
            full.contains(spec.action),
            "{} action is missing from /hotkeys",
            spec.action
        );
    }
    assert!(full.contains("Ctrl+D"));
    assert!(ui.submit("/hotkeys extra", &mut state).is_err());
}

#[test]
fn session_summary_omits_credentials_and_endpoints() {
    let mut state = ClientState::default();
    state.snapshot = json!({
        "session": "session-1",
        "workspace": "/work/project",
        "provider": "codex",
        "model": "gpt-test",
        "mode": "ask",
        "page_count": 3,
        "history_entries": 2,
        "context_limit": 4096,
        "raw_history_bytes": 128,
        "endpoint": "https://user:password@example.test/private",
        "script": "rm -rf /private",
        "credential": "credential-secret",
        "api_key": "sk-live-secret",
        "token": "token-secret",
        "auth": {"api_key": "auth-secret"}
    });
    state.input_tokens = 11;
    state.output_tokens = 22;
    let summary = session_summary(&state);
    assert!(summary.contains("Session: session-1"));
    assert!(summary.contains("Workspace: /work/project"));
    assert!(summary.contains("ASK · codex/gpt-test · pages 3 · history 2"));
    assert!(summary.contains("Tokens: in 11 · out 22"));
    for secret in [
        "password",
        "example.test",
        "rm -rf",
        "credential-secret",
        "sk-live-secret",
        "token-secret",
        "auth-secret",
    ] {
        assert!(!summary.contains(secret), "{secret} leaked into /session");
    }
    let mut ui = Interaction::default();
    assert!(ui.submit("/session", &mut state).unwrap().is_none());
    let expected = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let actual = command_output(&state).expect("session command result");
    let actual = actual.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(actual, expected);
    assert!(state.notes.is_empty());
    assert!(ui.submit("/session extra", &mut state).is_err());
}

#[test]
fn mode_reports_and_switches_the_live_ask_act_policy() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/mode", &mut state).unwrap().is_none());
    assert_eq!(state.command_note.as_deref(), Some("Tool mode: unknown"));
    state.snapshot = json!({"mode": "act"});
    assert!(ui.submit("/mode", &mut state).unwrap().is_none());
    assert_eq!(state.command_note.as_deref(), Some("Tool mode: ACT"));

    let action = ui.submit("/mode ask", &mut state).unwrap().unwrap();
    assert!(matches!(&action.command, Command::SetMode { mode } if mode == "ask"));
    assert!(matches!(action.pending, Pending::Mode));
    ui.track("mode-ask".into(), action.pending);
    ui.receive(
        &json!({"id":"mode-ask","result":{"mode":"ask"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["mode"], "ask");
    assert_eq!(state.command_note.as_deref(), Some("Tool mode: ASK."));
    assert!(!state.busy);

    let action = ui.submit("/mode act", &mut state).unwrap().unwrap();
    assert!(matches!(&action.command, Command::SetMode { mode } if mode == "act"));
    ui.track("mode-act".into(), action.pending);
    ui.receive(
        &json!({"id":"mode-act","result":{"mode":"act"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["mode"], "act");
    assert_eq!(state.command_note.as_deref(), Some("Tool mode: ACT."));
    assert!(ui.submit("/mode active", &mut state).is_err());
}

#[test]
fn approval_policy_reports_and_sets_the_live_policy() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();

    for input in ["/approval-policy", "/approval-policy status"] {
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        assert!(matches!(
            &action.command,
            Command::SetApprovalPolicy { mode: None }
        ));
        assert!(matches!(action.pending, Pending::ApprovalPolicy));
    }

    for policy in ["off", "lax", "strict"] {
        let action = ui
            .submit(&format!("/approval-policy {policy}"), &mut state)
            .unwrap()
            .unwrap();
        assert!(
            matches!(&action.command, Command::SetApprovalPolicy { mode: Some(value) } if value == policy),
            "{policy}"
        );
        assert!(matches!(action.pending, Pending::ApprovalPolicy));
    }

    assert!(ui.submit("/approval-policy yolo", &mut state).is_err());
    assert!(ui.submit("/approval-policy off extra", &mut state).is_err());
    assert!(
        ui.submit("/approval-policy status extra", &mut state)
            .is_err()
    );

    state.snapshot["approval_policy"] = json!("lax");
    let action = ui
        .submit("/approval-policy strict", &mut state)
        .unwrap()
        .unwrap();
    ui.track("policy-strict".into(), action.pending);
    assert!(matches!(ui.mode, Mode::Chat));
    ui.receive(
        &json!({"id":"policy-strict","result":{"approval_policy":"strict"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["approval_policy"], "strict");
    assert_eq!(
        state.command_note.as_deref(),
        Some("Approval policy: strict.")
    );

    state.snapshot["approval_policy"] = json!("lax");
    let action = ui
        .submit("/approval-policy off", &mut state)
        .unwrap()
        .unwrap();
    ui.track("policy-off".into(), action.pending);
    ui.receive(
        &json!({"id":"policy-off","error":{"message":"read-only host inspection does not allow approval policy changes"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["approval_policy"], "lax");
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("read-only host inspection does not allow approval policy changes")
    );
    assert_eq!(state.command_note, None);
}

#[test]
fn adhd_command_toggles_reports_and_rejects_bad_arguments() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/adhd", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::SetAdhd { enabled: true }));
    assert!(matches!(action.pending, Pending::State));
    let action = ui.submit("/adhd off", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        Command::SetAdhd { enabled: false }
    ));
    let action = ui.submit("/adhd on", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::SetAdhd { enabled: true }));
    assert!(ui.submit("/adhd status", &mut state).unwrap().is_none());
    assert_eq!(state.command_note.as_deref(), Some("ADHD OFF"));
    assert!(ui.submit("/adhd maybe", &mut state).is_err());
    state.snapshot["adhd"] = json!(true);
    assert!(ui.submit("/adhd status", &mut state).unwrap().is_none());
    assert_eq!(state.command_note.as_deref(), Some("ADHD ON"));
}

#[test]
fn fallback_selection_uses_the_highlighted_model_and_ignores_search() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(
        &json!({"id":"models","result":{"models":[
            {"provider":"codex","id":"one","label":"Codex one"},
            {"provider":"claude","id":"two","label":"Claude two"}
        ]}}),
        &mut state,
    );
    let action = ui.set_fallback_selected(false).unwrap();
    assert!(matches!(
        &action.command,
        Command::SetFallback { route: Some(route) } if route == "codex/one"
    ));
    assert!(matches!(action.pending, Pending::State));
    ui.move_selection(1);
    let action = ui.set_fallback_selected(false).unwrap();
    assert!(matches!(
        &action.command,
        Command::SetFallback { route: Some(route) } if route == "claude/two"
    ));
    let action = ui.set_fallback_selected(true).unwrap();
    assert!(matches!(
        action.command,
        Command::SetFallback { route: None }
    ));
    ui.picker_text('/');
    assert!(ui.set_fallback_selected(false).is_none());
    ui.picker_backspace();
    ui.picker_text('x');
    assert!(ui.set_fallback_selected(false).is_none());
}

#[test]
fn model_picker_marks_the_configured_fallback_route() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot["fallback"] = json!("claude/two");
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(
        &json!({"id":"models","result":{"models":[
            {"provider":"codex","id":"one","label":"Codex one"},
            {"provider":"claude","id":"two","label":"Claude two"}
        ]}}),
        &mut state,
    );
    let Mode::Picker(picker) = &ui.mode else {
        panic!("model picker");
    };
    let labels: Vec<_> = picker.items.iter().map(|item| item.label.clone()).collect();
    assert!(labels[0] == "Codex one", "{labels:?}");
    assert!(labels[1].contains("fallback"), "{labels:?}");
    assert!(labels[1].contains("Claude two"), "{labels:?}");
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
const PNG_ALT: &[u8] = b"\x89PNG\r\n\x1a\nsecond fixture";

#[test]
fn pasted_image_paths_become_prompt_attachments() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let image = workspace.join("shot.png");
    std::fs::write(&image, PNG).unwrap();
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let label = ui
        .attach_pasted_path(image.to_str().unwrap(), &workspace, None)
        .unwrap()
        .expect("attached path");
    assert_eq!(label, "shot.png");
    let action = ui.submit("look at this", &mut state).unwrap().unwrap();
    let Command::Prompt { attachments, .. } = action.command else {
        panic!("expected prompt");
    };
    assert_eq!(attachments, ["shot.png"]);
}

#[test]
fn clipboard_image_bytes_fall_back_below_the_workspace_without_a_session() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let label = ui
        .attach_image_bytes(PNG, &workspace, None)
        .unwrap()
        .expect("attached bytes");
    assert!(label.starts_with("pasted-"), "{label}");
    let action = ui.submit("look", &mut state).unwrap().unwrap();
    let Command::Prompt { attachments, .. } = action.command else {
        panic!("expected prompt");
    };
    assert_eq!(attachments.len(), 1);
    assert!(
        attachments[0].starts_with(".spore/attachments/"),
        "{attachments:?}"
    );
    assert!(workspace.join(&attachments[0]).is_file());
}

#[cfg(unix)]
#[test]
fn workspace_fallback_refuses_a_symlinked_spore_directory() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, workspace.join(".spore")).unwrap();
    let mut ui = Interaction::default();
    let error = ui.attach_image_bytes(PNG, &workspace, None).unwrap_err();
    assert_eq!(error, "Session image path is not a real directory.");
    assert!(!outside.join("attachments").exists());
}

#[cfg(unix)]
#[test]
fn workspace_fallback_files_and_directories_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let mut ui = Interaction::default();
    let label = ui
        .attach_image_bytes(PNG, &workspace, None)
        .unwrap()
        .expect("attached bytes");
    let private = workspace.join(".spore");
    let directory = private.join("attachments");
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode(&private) & 0o077, 0);
    assert_eq!(mode(&directory) & 0o077, 0);
    assert_eq!(mode(&directory.join(&label)) & 0o077, 0);
}

#[test]
fn ordinary_paste_is_not_an_image_attachment() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let file = workspace.join("notes.txt");
    std::fs::write(&file, "text").unwrap();
    let mut ui = Interaction::default();
    assert!(
        ui.attach_pasted_path(file.to_str().unwrap(), &workspace, None)
            .unwrap()
            .is_none()
    );
    assert!(
        ui.attach_pasted_path("ordinary text", &workspace, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn session_images_directory_is_derived_only_from_valid_snapshot_fields() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().join("state");
    let state_dir = state_dir.to_str().unwrap();
    let mut state = ClientState::default();
    assert_eq!(state.session_images_dir(), None);

    state.snapshot = json!({"state_dir": state_dir, "session": "session-1"});
    assert_eq!(
        state.session_images_dir(),
        Some(std::path::Path::new(state_dir).join("sessions/session-1/images"))
    );

    state.snapshot = json!({"session": "session-1"});
    assert_eq!(state.session_images_dir(), None);
    state.snapshot = json!({"state_dir": state_dir});
    assert_eq!(state.session_images_dir(), None);
    state.snapshot = json!({"state_dir": "", "session": "session-1"});
    assert_eq!(state.session_images_dir(), None);
    state.snapshot = json!({"state_dir": state_dir, "session": 7});
    assert_eq!(state.session_images_dir(), None);

    let long = "x".repeat(81);
    for session in [
        "",
        "has space",
        "../escape",
        "slash/name",
        ".hidden",
        long.as_str(),
    ] {
        state.snapshot = json!({"state_dir": state_dir, "session": session});
        assert_eq!(state.session_images_dir(), None, "session {session:?}");
    }
}

#[test]
fn clipboard_bytes_are_stored_owner_only_under_the_session() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let images = root
        .path()
        .join("state")
        .join("sessions")
        .join("session-1")
        .join("images");
    let mut ui = Interaction::default();
    let label = ui
        .attach_image_bytes(PNG, &workspace, Some((&images, "session-1")))
        .unwrap()
        .expect("attached bytes");
    let name = label
        .strip_prefix("spore-session://session-1/")
        .expect("session label");
    assert_eq!(name.len(), 68, "{name}");
    assert!(name.ends_with(".png"), "{name}");
    assert_eq!(std::fs::read(images.join(name)).unwrap(), PNG);
    assert_eq!(ui.pending_attachments(), std::slice::from_ref(&label));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let directory = std::fs::metadata(&images).unwrap();
        assert_eq!(directory.permissions().mode() & 0o777, 0o700);
        let file = std::fs::metadata(images.join(name)).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }

    let again = ui
        .attach_image_bytes(PNG, &workspace, Some((&images, "session-1")))
        .unwrap()
        .expect("attached duplicate");
    assert_eq!(again, label, "duplicate bytes reuse the same label");
    assert_eq!(ui.pending_attachments(), [label]);
    assert_eq!(
        std::fs::read_dir(&images).unwrap().count(),
        1,
        "duplicate bytes reuse the same file"
    );
}

#[test]
fn external_pasted_paths_use_session_storage_and_workspace_paths_stay_relative() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let external = outside.join("clip.png");
    std::fs::write(&external, PNG).unwrap();
    std::fs::create_dir(workspace.join("shots")).unwrap();
    let inside = workspace.join("shots").join("screen.png");
    std::fs::write(&inside, PNG).unwrap();
    let images = root
        .path()
        .join("state")
        .join("sessions")
        .join("session-2")
        .join("images");
    let mut ui = Interaction::default();

    let external_label = ui
        .attach_pasted_path(
            external.to_str().unwrap(),
            &workspace,
            Some((&images, "session-2")),
        )
        .unwrap()
        .expect("external image");
    assert!(
        external_label.starts_with("spore-session://session-2/"),
        "{external_label}"
    );
    let name = external_label
        .strip_prefix("spore-session://session-2/")
        .unwrap();
    assert!(images.join(name).is_file());

    let relative = ui
        .attach_pasted_path(
            inside.to_str().unwrap(),
            &workspace,
            Some((&images, "session-2")),
        )
        .unwrap()
        .expect("workspace image");
    assert_eq!(relative, "shots/screen.png");
    assert_eq!(
        ui.pending_attachments(),
        [external_label, "shots/screen.png".to_owned()]
    );
}

#[cfg(unix)]
#[test]
fn symlinked_workspace_keeps_the_pasted_relative_label() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    std::fs::create_dir_all(real.join("actual")).unwrap();
    std::fs::write(real.join("actual").join("screen.png"), PNG).unwrap();
    symlink("actual", real.join("shots")).unwrap();
    let workspace = root.path().join("workspace");
    symlink(&real, &workspace).unwrap();

    let mut ui = Interaction::default();
    let pasted = workspace.join("shots").join("screen.png");
    let label = ui
        .attach_pasted_path(pasted.to_str().unwrap(), &workspace, None)
        .unwrap()
        .expect("workspace image");
    assert_eq!(label, "shots/screen.png");
    assert_eq!(ui.pending_attachments(), ["shots/screen.png"]);
}

#[test]
fn attachment_markers_stay_in_step_with_the_pending_count() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let images = root
        .path()
        .join("state")
        .join("sessions")
        .join("session-3")
        .join("images");
    let mut ui = Interaction::default();
    let mut editor = Editor::default();

    let before = ui.pending_attachments().len();
    let first = ui
        .attach_image_bytes(PNG, &workspace, Some((&images, "session-3")))
        .unwrap()
        .expect("first image");
    assert!(first.starts_with("spore-session://session-3/"), "{first}");
    let count = ui.pending_attachments().len();
    assert_eq!(count, before + 1);
    editor.insert_attachment_marker(count);
    assert_eq!(editor.text(), "[Image 1] ");

    let before = ui.pending_attachments().len();
    ui.attach_image_bytes(PNG, &workspace, Some((&images, "session-3")))
        .unwrap()
        .expect("duplicate image");
    assert_eq!(ui.pending_attachments().len(), before);
    assert_eq!(editor.text(), "[Image 1] ", "duplicates add no marker");

    let before = ui.pending_attachments().len();
    ui.attach_image_bytes(PNG_ALT, &workspace, Some((&images, "session-3")))
        .unwrap()
        .expect("second image");
    let count = ui.pending_attachments().len();
    assert_eq!(count, before + 1);
    editor.insert_attachment_marker(count);
    assert_eq!(editor.text(), "[Image 1] [Image 2] ");
}

#[test]
fn btw_dispatches_a_detached_side_question() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/btw question", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Btw { text, session } if text == "question" && session.is_none()),
        "a new /btw starts a detached session"
    );
    assert!(matches!(action.pending, Pending::Turn));

    // `dispatch` echoes the question locally, then marks the header detached.
    let Command::Btw { text, .. } = action.command else {
        panic!("expected btw command");
    };
    state.submitted_with(&text, &[]);
    assert!(!state.pages.detached, "a normal prompt clears the marker");
    state.mark_detached();
    assert!(state.pages.detached);
    let line =
        spore_tui::header::line(&state.pages, spore_tui::theme::Theme::current(false)).to_string();
    assert!(line.contains("[DETACHED]"), "{line}");
}

#[test]
fn a_normal_prompt_on_a_detached_page_continues_that_context() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.pages.view_detached = Some("side".into());
    let action = ui.submit("follow up", &mut state).unwrap().unwrap();
    assert!(
        matches!(
            &action.command,
            Command::Btw { text, session }
                if text == "follow up" && session.as_deref() == Some("side")
        ),
        "{:?}",
        action.command
    );
    assert!(matches!(action.pending, Pending::Turn));
}

#[test]
fn a_detached_page_rejects_attachments_and_keeps_them_pending() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    ui.submit("/attach assets/note.png", &mut state).unwrap();
    state.pages.view_detached = Some("side".into());
    assert_eq!(
        ui.submit("follow up", &mut state)
            .err()
            .expect("attachments on a detached page"),
        "Detached pages do not carry attachments; clear them or open a prompt page first."
    );
    assert_eq!(ui.pending_attachments(), ["assets/note.png"]);
}

#[test]
fn a_running_detached_turn_rejects_another_continuation() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.pages.view_detached = Some("side".into());
    state.detached_turn = Some("turn-side".into());
    assert_eq!(
        ui.submit("follow up", &mut state)
            .err()
            .expect("running detached turn"),
        "Wait for the detached answer to finish."
    );
    assert!(ui.pending_attachments().is_empty());
}

#[test]
fn queued_main_follow_up_ignores_a_detached_view() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.pages.view_detached = Some("side".into());
    let action = ui
        .submit_queued(&QueuedPrompt::from("main follow up"), &mut state)
        .unwrap()
        .unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { text, .. } if text == "main follow up"),
        "{:?}",
        action.command
    );
}

#[test]
fn failed_state_request_clears_a_stuck_busy_indicator() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.busy = true;
    state.status = "Compacting".into();
    ui.track("state".into(), Pending::State);
    ui.receive(
        &json!({"id":"state","error":{"code":-32000,"message":"compaction is in progress"}}),
        &mut state,
    );
    assert!(!state.busy);
    assert_eq!(state.status, "Ready");
}

#[test]
fn failed_side_request_keeps_a_running_main_turn_busy() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.busy = true;
    state.active_turn = Some("main".into());
    ui.track("btw".into(), Pending::Turn);
    ui.receive(
        &json!({"id":"btw","error":{"code":-32000,"message":"side request rejected"}}),
        &mut state,
    );
    assert!(state.busy, "the main turn is still running");
    assert_eq!(state.active_turn.as_deref(), Some("main"));
}

#[test]
fn btw_is_explicit_and_consumes_the_rest_literally() {
    for (input, expected) in [
        ("/btw foo", "foo"),
        ("  /btw   spaced \n question  ", "spaced \n question"),
        ("/btw /model", "/model"),
        ("/btw a /request b", "a /request b"),
    ] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        let Command::Btw { text, .. } = &action.command else {
            panic!("{input:?} did not dispatch btw");
        };
        assert_eq!(text, expected, "{input:?}");
        assert!(matches!(action.pending, Pending::Turn));
    }

    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("question /btw", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Btw { text, .. } if text == "question"),
        "a closing /btw makes the message a side question"
    );
    assert_eq!(
        ui.submit("/model /btw", &mut state)
            .err()
            .expect("leading command plus btw"),
        "/btw must be sent alone; the prompt was retained."
    );
}

#[test]
fn btw_alone_is_rejected_and_a_busy_turn_accepts_it() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert_eq!(
        ui.submit("/btw", &mut state).err().expect("btw alone"),
        "Enter a message after /btw."
    );
    assert_eq!(
        ui.submit("  /btw   ", &mut state).err().expect("btw blank"),
        "Enter a message after /btw."
    );

    // A side question is accepted during a turn; the server starts it as soon
    // as that turn finishes.
    state.busy = true;
    let action = ui.submit("/btw question", &mut state).unwrap().unwrap();
    assert!(matches!(&action.command, Command::Btw { text, .. } if text == "question"));
    assert!(matches!(action.pending, Pending::Turn));
    assert_eq!(
        ui.submit("/btw", &mut state).err().expect("btw alone"),
        "Enter a message after /btw."
    );
    state.busy = false;

    let action = ui
        .submit("/btw /skill:foo question", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(&action.command, Command::Btw { text, .. } if text == "/skill:foo question"));
}

#[test]
fn request_dispatches_a_detached_document_request() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui
        .submit("/request add an export command", &mut state)
        .unwrap()
        .unwrap();
    assert!(
        matches!(&action.command, Command::Request { text } if text == "add an export command")
    );
    assert!(matches!(action.pending, Pending::Turn));
}

#[test]
fn request_is_explicit_and_consumes_the_rest_literally() {
    for (input, expected) in [
        ("/request foo", "foo"),
        ("  /request   spaced \n question  ", "spaced \n question"),
        ("/request /model", "/model"),
        ("/request a /btw b", "a /btw b"),
    ] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        let Command::Request { text } = &action.command else {
            panic!("{input:?} did not dispatch request");
        };
        assert_eq!(text, expected, "{input:?}");
        assert!(matches!(action.pending, Pending::Turn));
    }

    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("question /request", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { text, .. } if text == "question /request"),
        "an inline /request is ordinary prompt text"
    );
    assert_eq!(
        ui.submit("/settings /request", &mut state)
            .err()
            .expect("leading command plus request"),
        "/request must be sent alone; the prompt was retained."
    );
}

#[test]
fn request_alone_and_busy_are_rejected() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert_eq!(
        ui.submit("/request", &mut state)
            .err()
            .expect("request alone"),
        "Enter a message after /request."
    );
    assert_eq!(
        ui.submit("  /request   ", &mut state)
            .err()
            .expect("request blank"),
        "Enter a message after /request."
    );

    state.busy = true;
    assert_eq!(
        ui.submit("/request question", &mut state)
            .err()
            .expect("request busy"),
        "Cancel or finish the active turn before using /request."
    );
    assert_eq!(
        ui.submit("/request", &mut state)
            .err()
            .expect("request alone busy"),
        "Cancel or finish the active turn before using /request."
    );
    state.busy = false;

    let action = ui
        .submit("/request /skill:foo question", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(&action.command, Command::Request { text } if text == "/skill:foo question"));
}

#[test]
fn colon_request_tokens_stay_literal_and_a_doubled_slash_runs_the_command() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/request:foo", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { text, .. } if text == "/request:foo"),
        "/request:foo should stay a literal prompt"
    );
    assert!(!matches!(action.command, Command::Request { .. }));

    // An extra slash no longer escapes a known command name.
    assert_eq!(
        ui.submit("//request", &mut state)
            .err()
            .expect("empty request"),
        "Enter a message after /request."
    );
}

#[test]
fn colon_btw_tokens_stay_literal_and_a_doubled_slash_runs_the_command() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/btw:foo", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Prompt { text, .. } if text == "/btw:foo"),
        "/btw:foo should stay a literal prompt"
    );
    assert!(!matches!(action.command, Command::Btw { .. }));

    assert_eq!(
        ui.submit("//btw", &mut state).err().expect("empty btw"),
        "Enter a message after /btw."
    );
}

#[test]
fn delegate_toggles_and_reports_sub_agents() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/delegate", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        Command::SetDelegation { enabled: None }
    ));
    assert!(matches!(action.pending, Pending::Delegate));
    let action = ui.submit("/delegate on", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        Command::SetDelegation {
            enabled: Some(true)
        }
    ));
    ui.track("delegate-on".into(), action.pending);
    ui.receive(
        &json!({"id":"delegate-on","result":{"enabled":true}}),
        &mut state,
    );
    assert_eq!(state.snapshot["delegation"]["enabled"], true);
    assert_eq!(state.command_note.as_deref(), Some("Sub-agents: ON"));

    let action = ui.submit("/delegate off", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        Command::SetDelegation {
            enabled: Some(false)
        }
    ));
    ui.track("delegate-off".into(), action.pending);
    ui.receive(
        &json!({"id":"delegate-off","result":{"enabled":false}}),
        &mut state,
    );
    assert_eq!(state.snapshot["delegation"]["enabled"], false);
    assert_eq!(state.command_note.as_deref(), Some("Sub-agents: OFF"));

    assert!(ui.submit("/delegate status", &mut state).unwrap().is_none());
    assert_eq!(state.command_note.as_deref(), Some("Sub-agents: OFF"));
    assert!(ui.submit("/delegate maybe", &mut state).is_err());
}

#[test]
fn quick_commands_keep_the_chat_visible_while_pending() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();

    let action = ui.submit("/delegate", &mut state).unwrap().unwrap();
    assert!(matches!(action.pending, Pending::Delegate));
    ui.track("delegate-bare".into(), action.pending);
    assert!(
        matches!(ui.mode, Mode::Chat),
        "a delegating toggle must not flash a waiting modal"
    );
    ui.receive(
        &json!({"id":"delegate-bare","result":{"enabled":true}}),
        &mut state,
    );
    assert_eq!(state.snapshot["delegation"]["enabled"], true);
    assert_eq!(state.command_note.as_deref(), Some("Sub-agents: ON"));

    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-a"});
    let action = ui.submit_steer("steer now", &mut state).unwrap().unwrap();
    assert!(matches!(action.pending, Pending::Steer));
    ui.track("steer-quick".into(), action.pending);
    assert!(
        matches!(ui.mode, Mode::Chat),
        "steering must not replace the chat with a modal"
    );
    ui.receive(
        &json!({"id":"steer-quick","result":{"id":"steer-quick","queued":false,"applied":true}}),
        &mut state,
    );

    state.busy = false;
    let action = ui.submit("/mode act", &mut state).unwrap().unwrap();
    assert!(matches!(action.pending, Pending::Mode));
    ui.track("mode-quick".into(), action.pending);
    assert!(
        matches!(ui.mode, Mode::Chat),
        "a mode toggle must not replace the chat with a modal"
    );
    ui.receive(
        &json!({"id":"mode-quick","result":{"mode":"act"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["mode"], "act");

    let action = ui
        .submit("/approval-policy strict", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.pending, Pending::ApprovalPolicy));
    ui.track("policy-quick".into(), action.pending);
    assert!(
        matches!(ui.mode, Mode::Chat),
        "an approval-policy change must not replace the chat with a modal"
    );
    ui.receive(
        &json!({"id":"policy-quick","result":{"approval_policy":"strict"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["approval_policy"], "strict");
}

#[test]
fn alt_enter_steers_once_without_changing_the_send_mode() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    ui.submit("/send-queue always", &mut state).unwrap();
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-a"});

    assert_eq!(ui.send_mode(), SendMode::Queue);
    let action = ui.submit_steer("steer now", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::Steer(_)));
    assert!(state.queued.is_empty(), "steering must not queue the text");
    assert_eq!(
        ui.send_mode(),
        SendMode::Queue,
        "Alt+Enter must not change the persistent send mode"
    );

    // The override belongs to that one call; plain Enter queues again.
    assert!(ui.submit("later", &mut state).unwrap().is_none());
    assert_eq!(
        state.queued.back().map(|queued| queued.text.as_str()),
        Some("later")
    );

    state.queued.clear();
    for index in 0..8 {
        state.queued.push_back(format!("queued-{index}").into());
    }
    assert_eq!(
        ui.submit("overflow", &mut state).err(),
        Some("Follow-up queue is full; input was retained.".into())
    );
    assert_eq!(state.queued.len(), 8);

    // A failed steer clears the override too.
    state.active_turn = None;
    assert_eq!(
        ui.submit_steer("steer after error", &mut state).err(),
        Some("Wait for the active turn to start, then press Enter to steer.".into())
    );
    state.active_turn = Some("turn-1".into());
    let action = ui
        .submit_steer("steer past a full queue", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::Steer(_)));

    // Idle Alt+Enter is exactly a normal send and queues nothing.
    state.busy = false;
    state.queued.clear();
    let action = ui.submit_steer("now", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::Prompt { .. }));
    assert!(state.queued.is_empty());
    assert_eq!(ui.send_mode(), SendMode::Queue);
}

#[test]
fn send_mode_defaults_to_steering_and_slash_commands_switch_it() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-a"});

    assert_eq!(ui.send_mode(), SendMode::Steer);
    ui.submit("/send-queue always", &mut state).unwrap();
    assert_eq!(ui.send_mode(), SendMode::Queue);
    assert!(
        ui.submit("change direction", &mut state).unwrap().is_none(),
        "explicit queue mode must hold the text instead of sending it"
    );
    assert_eq!(
        state.queued.back().map(|queued| queued.text.as_str()),
        Some("change direction")
    );

    assert!(
        ui.submit("/send-steer always", &mut state)
            .unwrap()
            .is_none()
    );
    assert_eq!(ui.send_mode(), SendMode::Steer);
    assert_eq!(
        state.command_note.as_deref(),
        Some("Send mode: steer (Enter steers the active turn).")
    );
    assert_eq!(state.queued.len(), 1, "switching modes keeps queued text");

    let action = ui.submit("change direction", &mut state).unwrap().unwrap();
    let Command::Steer(input) = &action.command else {
        panic!("steer mode must dispatch Command::Steer");
    };
    assert_eq!(input.session, "session-a");
    assert_eq!(input.turn_id, "turn-1");
    assert_eq!(input.id, "steer-1");
    assert_eq!(input.text, "change direction");
    assert!(matches!(action.pending, Pending::Steer));
    assert_eq!(state.queued.len(), 1, "steering never queues the text");

    ui.track("steer-1".into(), action.pending);
    ui.receive(
        &json!({"id":"steer-1","result":{"id":"steer-1","queued":false,"applied":true}}),
        &mut state,
    );
    assert_eq!(state.command_note.as_deref(), Some("Steering applied."));
    assert_eq!(state.queued.len(), 1);

    assert!(
        ui.submit("/send-queue always", &mut state)
            .unwrap()
            .is_none()
    );
    assert_eq!(ui.send_mode(), SendMode::Queue);
    assert_eq!(state.command_note.as_deref(), Some("Send mode: queue."));
    assert!(ui.submit("later", &mut state).unwrap().is_none());
    assert_eq!(state.queued.len(), 2);

    // Steering needs a started turn; the failure must not queue the text.
    assert!(
        ui.submit("/send-steer always", &mut state)
            .unwrap()
            .is_none()
    );
    state.active_turn = None;
    assert_eq!(
        ui.submit("too early", &mut state).err(),
        Some("Wait for the active turn to start, then press Enter to steer.".into())
    );
    assert_eq!(
        state.queued.len(),
        2,
        "a failed steer must not queue the text"
    );
}

#[test]
fn prompt_response_turn_id_tracks_the_active_turn_until_turn_finished() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session": "session-a"});

    let action = ui.submit("hello", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::Prompt { .. }));
    assert!(matches!(action.pending, Pending::Turn));
    ui.track("prompt-1".into(), action.pending);
    ui.receive(
        &json!({"id":"prompt-1","result":{"accepted":true,"turn_id":"turn-1"}}),
        &mut state,
    );
    assert_eq!(state.active_turn.as_deref(), Some("turn-1"));
    assert!(
        !state.busy,
        "the prompt response alone does not start the turn"
    );

    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("turn-1".into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
    assert!(state.busy);
    assert_eq!(state.active_turn.as_deref(), Some("turn-1"));
    let action = ui.submit_steer("steer now", &mut state).unwrap().unwrap();
    assert!(matches!(&action.command, Command::Steer(input) if input.turn_id == "turn-1"));

    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("turn-1".into()),
            kind: EventKind::TurnFinished {
                text: String::new(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        })
        .unwrap();
    assert!(!state.busy);
    assert_eq!(state.active_turn, None);
    let action = ui.submit("after finish", &mut state).unwrap().unwrap();
    assert!(
        matches!(action.command, Command::Prompt { .. }),
        "an idle Enter is a normal prompt, not steering"
    );
    assert!(matches!(action.pending, Pending::Turn));
}

#[test]
fn goal_commands_parse_set_status_resume_and_clear() {
    use spore_tui::commands::Pending;
    let mut interaction = Interaction::default();
    let mut state = ClientState::default();
    let action = interaction.submit("/goal", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::GoalStatus));
    assert!(matches!(action.pending, Pending::Goal { .. }));
    let action = interaction
        .submit("/goal status", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::GoalStatus));
    let action = interaction
        .submit("/goal resume", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::GoalResume));
    assert!(matches!(action.pending, Pending::Goal { .. }));
    let action = interaction
        .submit("/goal clear", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::GoalClear));
    let action = interaction
        .submit("/goal set fix the build", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(
        action.command,
        Command::GoalSet { ref objective } if objective == "fix the build"
    ));
    assert!(interaction.submit("/goal set", &mut state).is_err());
    let action = interaction
        .submit("/goal list", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::GoalList));
    assert!(matches!(action.pending, Pending::GoalList));
    let action = interaction
        .submit("/goal save ship", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(
        action.command,
        Command::GoalSave { ref name } if name == "ship"
    ));
    assert!(matches!(action.pending, Pending::GoalSave));
    let action = interaction
        .submit("/goal select quality", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(
        action.command,
        Command::GoalSelect { ref name } if name == "quality"
    ));
    assert!(matches!(action.pending, Pending::Goal { set: true, .. }));
    let action = interaction
        .submit("/goal delete ship", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(
        action.command,
        Command::GoalDelete { ref name } if name == "ship"
    ));
    assert!(matches!(action.pending, Pending::GoalDelete));
    let action = interaction
        .submit("/goal update ship ship the docs", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(
        action.command,
        Command::GoalUpdate { ref name, ref objective }
            if name == "ship" && objective == "ship the docs"
    ));
    assert!(matches!(action.pending, Pending::GoalUpdate));
}

#[test]
fn goal_picker_selects_edits_and_deletes_templates() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let goals = json!({
        "id": "goals",
        "result": {"goals": [
            {"name": "solve", "title": "Solve", "objective": "Finish.", "builtin": true},
            {"name": "ship", "title": "Ship", "objective": "Ship it.", "builtin": false},
        ]}
    });
    let action = ui.submit("/goal select", &mut state).unwrap().unwrap();
    assert!(matches!(action.pending, Pending::GoalManage));
    ui.track("goals".into(), action.pending);
    ui.receive(&goals, &mut state);
    assert!(matches!(&ui.mode, Mode::Picker(picker) if picker.kind == PickerKind::Goals));
    assert!(!matches!(&ui.mode, Mode::Picker(picker) if picker.expanded));
    assert!(ui.toggle_goal_expansion());
    assert!(matches!(&ui.mode, Mode::Picker(picker) if picker.expanded));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| spore_tui::components::draw(frame, &ui, &Editor::default(), &state))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("Finish."), "{text}");
    assert!(ui.toggle_goal_expansion());
    assert!(!matches!(&ui.mode, Mode::Picker(picker) if picker.expanded));

    assert!(ui.edit_selected_goal().is_err());
    assert!(ui.delete_selected_goal().is_err());
    ui.move_selection(1);
    let action = ui.edit_selected_goal().unwrap();
    assert!(matches!(action.pending, Pending::GoalEdit));
    ui.track("goals".into(), action.pending);
    ui.receive(&goals, &mut state);
    assert_eq!(
        ui.take_pending_composer().as_deref(),
        Some("/goal update ship Ship it.")
    );

    let action = ui.submit("/goal select", &mut state).unwrap().unwrap();
    ui.track("goals".into(), action.pending);
    ui.receive(&goals, &mut state);
    assert!(ui.create_goal().is_some());

    let action = ui.submit("/goal select", &mut state).unwrap().unwrap();
    ui.track("goals".into(), action.pending);
    ui.receive(&goals, &mut state);
    ui.move_selection(1);
    assert!(ui.delete_selected_goal().is_ok());
    assert!(ui.confirming());
    let action = ui.confirm(true).unwrap();
    assert!(matches!(action.command, Command::GoalDelete { ref name } if name == "ship"));
}

#[test]
fn approval_policy_profile_requests_the_stored_history_and_summarizes_it() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui
        .submit("/approval-policy profile", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::ApprovalProfile));
    assert!(matches!(action.pending, Pending::ApprovalPolicy));
    ui.track("profile".into(), action.pending);
    ui.receive(
        &json!({
            "id": "profile",
            "result": {
                "entries": [
                    {"mode": "off", "lax": "pass", "strict": "pass", "command": "pwd"},
                    {"mode": "off", "lax": "ask", "strict": "ask", "command": "npm test"},
                ],
                "path": "/state/approval-profile.jsonl"
            }
        }),
        &mut state,
    );
    let note = state.command_note.as_deref().unwrap();
    assert!(note.contains("2 commands"), "{note}");
    assert!(note.contains("lax pass/ask/block 1/1/0"), "{note}");
    assert!(note.contains("/state/approval-profile.jsonl"), "{note}");
    assert!(note.contains("[off ask] npm test"), "{note}");
    assert!(!state.busy);
}

/// The formatted memory block of one `/stats` reply.
fn memory_block(reply: Value) -> String {
    let mut state = ClientState::default();
    let mut interaction = Interaction::default();
    interaction.submit("/stats", &mut state).unwrap().unwrap();
    interaction.track("stats".into(), Pending::Stats);
    interaction.receive(&reply, &mut state);
    state
        .entries
        .iter()
        .rev()
        .find(|entry| entry.role == "command")
        .map(|entry| entry.text.clone())
        .unwrap_or_default()
}

fn stats_reply(rows: Value) -> Value {
    let mut reply = json!({"id":"stats","result":{
        "session_id":"s1",
        "server":{"pid":11,"rss_kib":400000},
        "parent":{"pid":22,"rss_kib":102400},
        "journal_bytes":1024,
        "records":10,
        "pages":3
    }});
    if let (Some(target), Some(source)) = (reply["result"].as_object_mut(), rows.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    reply
}

#[test]
fn a_missing_peak_line_omits_the_peak_row() {
    let block = memory_block(stats_reply(json!({"records_rss_bytes":1024})));
    assert!(!block.contains("peak resident size"), "{block}");
    let block = memory_block(stats_reply(
        json!({"records_rss_bytes":1024,"peak_rss_bytes":2048}),
    ));
    assert!(block.contains("- peak resident size: 2 KiB"), "{block}");
}

#[test]
fn an_older_reply_without_the_peak_field_renders_no_peak_row() {
    // A server from before this change sends no `peak_rss_bytes` at all.
    let reply = stats_reply(json!({"records_rss_bytes":1024}));
    assert!(reply["result"].get("peak_rss_bytes").is_none());
    let block = memory_block(reply);
    assert!(!block.contains("peak resident size"), "{block}");
    assert!(block.contains("Spore memory"), "{block}");
}

#[test]
fn a_zero_resident_size_shows_no_share_and_no_division() {
    let block = memory_block(stats_reply(
        json!({"rss_bytes":0,"in_memory_bytes":0,"records_rss_bytes":0,"peak_rss_bytes":0}),
    ));
    assert!(block.contains("Spore memory"), "{block}");
    assert!(!block.contains("% of RSS"), "{block}");
    assert!(!block.contains("NaN"), "{block}");
}

#[test]
fn a_share_never_exceeds_one_hundred_percent() {
    // A load difference can exceed the current size after a shrink. The row must
    // not print more than the whole.
    let block = memory_block(stats_reply(
        json!({"rss_bytes":1024,"records_rss_bytes":4096}),
    ));
    let row = block
        .lines()
        .find(|line| line.starts_with("- resident growth at load:"))
        .unwrap_or_else(|| panic!("no load row: {block}"));
    let share = row
        .split("% of RSS")
        .next()
        .and_then(|head| head.rsplit(' ').next())
        .unwrap_or("0");
    let share: f64 = share.parse().unwrap_or(0.0);
    assert!(share <= 100.0, "{row}");
}

#[test]
fn the_stats_reply_is_formatted_with_every_memory_line() {
    let mut state = ClientState::default();
    let mut interaction = Interaction::default();
    let action = interaction.submit("/stats", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::Stats));
    assert!(matches!(action.pending, Pending::Stats));
    interaction.track("stats".into(), Pending::Stats);
    assert!(
        matches!(interaction.mode, spore_tui::commands::Mode::Chat),
        "a fast reply must not replace the conversation with a wait modal"
    );
    let reply = json!({"id":"stats","result":{
        "session_id":"s1",
        "server":{"pid":11,"rss_kib":401408},
        "parent":{"pid":22,"rss_kib":102400},
        "journal_bytes":40894464,
        "records":27014,
        "retained_bytes":42991616,
        "in_memory_bytes":83886080,
        "records_rss_bytes":88080384,
        "cache_rss_bytes":88080384,
        "peak_rss_bytes":480247808,
        "heap_in_use":104857600,
        "heap_free":209715200,
        "messages":5935,
        "message_bytes":17240000,
        "reasoning":1802,
        "reasoning_bytes":1870000,
        "tool_records":13700,
        "tool_bytes":16220000,
        "usage_records":5752,
        "usage_bytes":940000,
        "checkpoint_bytes":3800000,
        "other_records":300,
        "other_bytes":1250000,
        "rss_bytes":409104384,
        "untracked_bytes":366112768,
        "pages":243
    }});
    let snapshot_before = state.snapshot.clone();
    interaction.receive(&reply, &mut state);
    assert_eq!(
        state.snapshot, snapshot_before,
        "a stats reply must not replace the session snapshot"
    );
    let block = state
        .entries
        .iter()
        .rev()
        .find(|entry| entry.role == "command")
        .expect("stats block");
    for expected in [
        "spore-server: pid 11 · 390.",
        "spore-tui: pid 22 · 100.0 MB",
        "journal on disk: 39.0 MB · 27014 records",
        "parsed records: at least 80.0 MB in memory · 41.0 MB serialized",
        "  - messages: 16.4 MB",
        "  - tool output: 15.5 MB",
        "  - context checkpoints: 3.6 MB",
        "- runtime, allocator, and free pages: ",
        "  - live heap: 100.0 MB",
        "  - free heap kept by the allocator: 200.0 MB",
        "- resident growth at load: 84.0 MB",
        "- display cache copy: 84.0 MB",
        "- peak resident size: ",
        "pages: 243",
    ] {
        assert!(block.text.contains(expected), "{expected}: {}", block.text);
    }
    assert_eq!(
        state.help_scroll,
        Some(0),
        "the report must open in the overlay"
    );
    assert!(
        state
            .overlay_text
            .as_deref()
            .is_some_and(|text| text.contains("Spore memory"))
    );
    let note = state.notes.back().cloned().unwrap_or_default();
    assert!(
        note.starts_with("Memory: server 390 MiB (80.0 MB records)"),
        "{note}"
    );
    assert!(note.contains("39.0 MB / 27014 records"), "{note}");
}

#[test]
fn sandbox_reports_sets_and_resets_the_session_backend() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();

    for input in ["/sandbox", "/sandbox status"] {
        let action = ui.submit(input, &mut state).unwrap().unwrap();
        assert!(matches!(
            &action.command,
            Command::SetSandbox {
                backend: None,
                reset: false
            }
        ));
        assert!(matches!(action.pending, Pending::Sandbox));
    }

    for backend in ["none", "bubblewrap", "docker", "podman"] {
        let action = ui
            .submit(&format!("/sandbox {backend}"), &mut state)
            .unwrap()
            .unwrap();
        assert!(
            matches!(&action.command, Command::SetSandbox { backend: Some(value), reset: false } if value == backend),
            "{backend}"
        );
        assert!(matches!(action.pending, Pending::Sandbox));
    }

    let action = ui.submit("/sandbox default", &mut state).unwrap().unwrap();
    assert!(matches!(
        &action.command,
        Command::SetSandbox {
            backend: None,
            reset: true
        }
    ));

    assert!(ui.submit("/sandbox yolo", &mut state).is_err());
    assert!(ui.submit("/sandbox none extra", &mut state).is_err());
}

#[test]
fn a_running_turn_reports_state_and_accepts_deferred_settings() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.busy = true;

    // Reads and deferrable settings work while the turn runs.
    for input in [
        "/help",
        "/hotkeys",
        "/session",
        "/goal status",
        "/usage",
        "/jobs",
        "/tree",
        "/storage",
    ] {
        assert!(
            ui.submit(input, &mut state).is_ok(),
            "{input} runs during a turn"
        );
    }
    assert!(ui.submit("/fs assets", &mut state).is_ok());
    assert!(ui.submit("/attach assets/plot one.png", &mut state).is_ok());
    assert!(ui.submit("/clear", &mut state).is_ok());
    assert!(ui.submit("/sandbox", &mut state).is_ok());
    assert!(ui.submit("/sandbox status", &mut state).is_ok());

    // A setting is saved now and applied at the end of the turn.
    for input in [
        "/mode act",
        "/adhd",
        "/approval-policy strict",
        "/delegate on",
    ] {
        assert!(
            ui.submit(input, &mut state).is_ok(),
            "{input} is saved for the end of the turn"
        );
    }
    let action = ui.submit("/mode ask", &mut state).unwrap().unwrap();
    assert!(matches!(&action.command, Command::SetMode { mode } if mode == "ask"));
}

#[test]
fn a_running_turn_refuses_commands_that_own_the_session() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.busy = true;

    for input in [
        "/new",
        "/resume",
        "/compact",
        "/thinking medium",
        "/sandbox bubblewrap",
        "/sandbox default",
    ] {
        let error = match ui.submit(input, &mut state) {
            Ok(_) => panic!("{input} must be refused during a turn"),
            Err(error) => error,
        };
        assert!(
            error.contains("Cancel or finish the active turn"),
            "{input}: {error}"
        );
    }
}

#[test]
fn commandcode_login_opens_its_studio_page_once_and_asks_for_a_key() {
    use serde_json::json;
    use spore_tui::{
        ClientState,
        commands::{Interaction, Mode, Pending},
    };
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    ui.track("login".into(), Pending::Challenge);
    ui.receive(
        &json!({"id":"login","result":{"provider":"commandcode","method":"api_key","url":"https://commandcode.ai/studio","automatic":false}}),
        &mut state,
    );
    assert!(
        matches!(&ui.mode, Mode::Login { provider, url: Some(url), .. } if provider == "commandcode" && url == "https://commandcode.ai/studio")
    );
    assert_eq!(
        ui.take_login_open().as_deref(),
        Some("https://commandcode.ai/studio")
    );
    assert!(ui.take_login_open().is_none(), "opens once");
    assert!(
        ui.instructions()
            .iter()
            .any(|line| line.contains("Paste the API key"))
    );
}

#[test]
fn an_api_key_login_with_another_url_never_opens_a_page() {
    use serde_json::json;
    use spore_tui::{
        ClientState,
        commands::{Interaction, Mode, Pending},
    };
    for (provider, url) in [
        ("commandcode", "https://evil.example/x"),
        ("openai", "https://commandcode.ai/studio"),
    ] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        ui.track("login".into(), Pending::Challenge);
        ui.receive(
            &json!({"id":"login","result":{"provider":provider,"method":"api_key","url":url}}),
            &mut state,
        );
        assert!(ui.take_login_open().is_none(), "{provider} {url}");
        assert!(
            matches!(&ui.mode, Mode::Login { url: None, .. })
                || !matches!(ui.mode, Mode::Login { .. })
        );
    }
}

#[test]
fn commandcode_is_offered_under_api_keys_and_starts_the_studio_login() {
    use spore_tui::commands::Pending;
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    ui.move_selection(1);
    ui.choose();
    let index = labels(&ui)
        .iter()
        .position(|label| *label == "Command Code · API key")
        .expect("API Keys lists Command Code");
    ui.move_selection(index as isize);
    let action = ui.choose().expect("login action");
    assert!(matches!(action.command, Command::Login { provider } if provider == "commandcode"));
    assert!(matches!(action.pending, Pending::Challenge));
}

#[test]
fn a_running_compaction_leaves_the_chat_usable() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("long".into(), action.pending);

    assert!(ui.is_chat());
    assert!(!ui.has_pending());
    assert!(ui.pending_window_deadline().is_none());
    assert!(ui.submit("/compact", &mut state).is_err());

    ui.receive(
        &json!({"id":"long","result":{"compacted":true,"through":2}}),
        &mut state,
    );
    assert_eq!(
        state.command_note.as_deref(),
        Some("Context compacted through page 2.")
    );
    assert!(!state.manual_compaction);
    assert!(ui.submit("/compact", &mut state).unwrap().is_some());
}

#[test]
fn a_compaction_cancels_with_the_escape_guard_and_outlives_a_turn() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("long".into(), action.pending);
    let active = |sequence, active| spore_protocol::Event {
        sequence,
        turn_id: None,
        kind: spore_protocol::EventKind::ContextCompaction {
            active,
            stage: Some(if active { "preparing" } else { "complete" }.into()),
        },
    };
    state.apply(active(1, true)).unwrap();
    let mut guard = spore_tui::CancelGuard::default();
    assert!(state.can_cancel());
    assert!(!state.composer_escape(&mut guard, 0));
    assert!(state.composer_escape(&mut guard, 300));

    for (sequence, kind) in [
        (2, spore_protocol::EventKind::TurnStarted),
        (
            3,
            spore_protocol::EventKind::TurnFinished {
                text: "answer".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        ),
    ] {
        state
            .apply(spore_protocol::Event {
                sequence,
                turn_id: Some("t1".into()),
                kind,
            })
            .unwrap();
    }
    assert!(state.is_compacting());
    assert!(state.can_cancel());
    assert_eq!(state.status, "Compacting context");

    state.apply(active(4, false)).unwrap();
    assert!(!state.is_compacting());
    assert!(!state.can_cancel());
}

#[test]
fn automatic_compaction_events_do_not_clear_manual_compaction_state() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("long".into(), action.pending);

    let event = |sequence, turn, kind| spore_protocol::Event {
        sequence,
        turn_id: turn,
        kind,
    };
    state
        .apply(event(
            1,
            None,
            spore_protocol::EventKind::ContextCompaction {
                active: true,
                stage: Some("preparing".into()),
            },
        ))
        .unwrap();
    assert_eq!(state.compaction_stage(), Some("preparing"));
    assert!(state.can_cancel());

    state
        .apply(event(
            2,
            Some("t1".into()),
            spore_protocol::EventKind::TurnStarted,
        ))
        .unwrap();
    state
        .apply(event(
            3,
            Some("t1".into()),
            spore_protocol::EventKind::ContextCompaction {
                active: true,
                stage: Some("summarizing".into()),
            },
        ))
        .unwrap();
    assert!(state.can_cancel());
    state
        .apply(event(
            4,
            Some("t1".into()),
            spore_protocol::EventKind::ContextCompaction {
                active: false,
                stage: Some("complete".into()),
            },
        ))
        .unwrap();
    assert!(state.is_compacting());
    assert!(state.can_cancel());
    assert_eq!(state.compaction_stage(), Some("preparing"));
    let mut guard = spore_tui::CancelGuard::default();
    assert!(!state.composer_escape(&mut guard, 0));
    assert!(state.composer_escape(&mut guard, 300));

    state
        .apply(event(
            5,
            Some("t1".into()),
            spore_protocol::EventKind::TurnFinished {
                text: "answer".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        ))
        .unwrap();
    assert!(state.is_compacting());
    assert!(state.can_cancel());
    assert_eq!(state.status, "Compacting context");

    state
        .apply(event(
            6,
            None,
            spore_protocol::EventKind::ContextCompaction {
                active: false,
                stage: Some("complete".into()),
            },
        ))
        .unwrap();
    assert!(!state.is_compacting());
    assert!(!state.can_cancel());
    ui.receive(
        &json!({"id":"long","result":{"compacted":true,"projected":true}}),
        &mut state,
    );
    assert!(!state.manual_compaction);
    assert_eq!(state.status, "Ready");
}

#[test]
fn a_session_snapshot_clears_manual_compaction_and_allows_a_new_request() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("long".into(), action.pending);
    state
        .apply(spore_protocol::Event {
            sequence: 1,
            turn_id: None,
            kind: spore_protocol::EventKind::ContextCompaction {
                active: true,
                stage: Some("preparing".into()),
            },
        })
        .unwrap();
    assert!(state.manual_compaction);
    assert!(state.can_cancel());
    state.accept_snapshot(json!({"session":"other","compacting":false}));
    assert!(!state.manual_compaction);
    assert!(!state.is_compacting());
    assert!(!state.can_cancel());
    assert_eq!(state.status, "Ready");
    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::Compact));
}

#[test]
fn disconnect_clears_manual_compaction_and_pending_compaction_state() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/compact", &mut state).unwrap().unwrap();
    ui.track("long".into(), action.pending);
    state
        .apply(spore_protocol::Event {
            sequence: 1,
            turn_id: None,
            kind: spore_protocol::EventKind::ContextCompaction {
                active: true,
                stage: Some("preparing".into()),
            },
        })
        .unwrap();
    ui.disconnected();
    state.disconnected();
    assert!(!state.manual_compaction);
    assert!(!state.is_compacting());
    assert!(!state.can_cancel());
    assert_eq!(state.status, "Disconnected");
    assert!(ui.submit("/compact", &mut state).unwrap().is_some());
}

#[test]
fn a_rejected_prompt_returns_to_the_composer_with_its_attachments() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"s1"});
    let action = ui.submit("keep this draft", &mut state).unwrap().unwrap();
    let Command::Prompt { text, attachments } = &action.command else {
        panic!("a normal prompt must send Command::Prompt");
    };
    ui.prompt_submitted(text.clone(), attachments.clone());
    ui.track("rejected".into(), action.pending);
    state.submitted_with(text, attachments);
    assert!(state.busy);
    let error = json!({
        "jsonrpc": "2.0",
        "id": "rejected",
        "error": {
            "code": -32000,
            "message": "session exceeds 64 MiB; start a new session"
        }
    });
    ui.receive(&error, &mut state);
    state.handle(error).unwrap();
    assert_eq!(
        ui.take_pending_composer().as_deref(),
        Some("keep this draft")
    );
    assert!(!state.busy);
    assert_eq!(state.status, "Ready");
    let note = state.notes.back().unwrap();
    assert!(note.contains("64 MiB"), "{note}");
    assert!(note.contains("new session"), "{note}");
    assert!(
        ui.pending_attachments().is_empty(),
        "no attachments were submitted, so none return"
    );
}

#[test]
fn a_rejected_prompt_restores_its_pending_attachments() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"s1"});
    ui.prompt_submitted("draft with image".into(), vec!["image.png".into()]);
    ui.track("rejected".into(), Pending::Turn);
    state.submitted_with("draft with image", &["image.png".to_owned()]);
    ui.receive(
        &json!({
            "jsonrpc": "2.0",
            "id": "rejected",
            "error": {"code": -32000, "message": "session exceeds 64 MiB; start a new session"}
        }),
        &mut state,
    );
    assert_eq!(
        ui.take_pending_composer().as_deref(),
        Some("draft with image")
    );
    assert_eq!(ui.pending_attachments(), ["image.png".to_owned()]);
}

#[test]
fn an_accepted_prompt_is_not_restored_by_a_later_turn_failure() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"s1"});
    ui.prompt_submitted("accepted".into(), Vec::new());
    ui.track("accepted".into(), Pending::Turn);
    state.submitted_with("accepted", &[]);
    ui.receive(
        &json!({"id":"accepted","result":{"accepted":true,"turn_id":"t1"}}),
        &mut state,
    );
    assert!(ui.take_pending_composer().is_none());
    assert!(ui.pending_attachments().is_empty());
}

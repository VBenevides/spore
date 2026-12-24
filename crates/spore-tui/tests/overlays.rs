use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::{Command, JobEntry, JobStatus, tasks::*};
use spore_tui::{
    AgentRow, ClientState, Editor,
    commands::{Action, Confirmation, Interaction, Mode, Pending},
    settings::Window,
};

fn draw(width: u16, height: u16, ui: &Interaction, state: &ClientState) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, state, &Editor::default(), 0, ui);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn border_bounds(buffer: &ratatui::buffer::Buffer) -> Option<(u16, u16, u16, u16)> {
    let mut bounds: Option<(u16, u16, u16, u16)> = None;
    for (x, y, cell) in buffer.content().iter().enumerate().map(|(i, cell)| {
        (
            (i % usize::from(buffer.area.width)) as u16,
            (i / usize::from(buffer.area.width)) as u16,
            cell,
        )
    }) {
        if matches!(cell.symbol(), "┌" | "╭" | "┐" | "╮" | "└" | "╰" | "┘" | "╯") {
            bounds = Some(match bounds {
                None => (x, y, x, y),
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
            });
        }
    }
    bounds
}

fn modal_edges(
    buffer: &ratatui::buffer::Buffer,
    width: u16,
    height: u16,
) -> Option<(u16, u16, u16)> {
    let modal = spore_tui::theme::modal_width(width);
    let left = (width - modal) / 2;
    let mut rows = Vec::new();
    for y in 0..height {
        let symbol = buffer.cell((left, y)).map(|cell| cell.symbol());
        if matches!(symbol, Some("┌") | Some("╭") | Some("└") | Some("╰")) {
            rows.push(y);
        }
    }
    Some((left, *rows.first()?, *rows.last()?))
}

fn assert_inside(name: &str, buffer: &ratatui::buffer::Buffer, width: u16, height: u16) {
    let (left, top, bottom) =
        modal_edges(buffer, width, height).unwrap_or_else(|| panic!("{name} has no 80% border"));
    assert!(left < width, "{name} border leaves the screen");
    assert!(
        bottom - top < height * 80 / 100,
        "{name} modal height over 80%: {}",
        bottom - top + 1
    );
}

fn confirmation() -> Interaction {
    let mut ui = Interaction::default();
    ui.confirmation = Some(Confirmation {
        prompt: "Fork this session?".into(),
        action: Action {
            command: Command::Cancel,
            pending: Pending::JobCancel,
        },
    });
    ui
}

fn jobs() -> (Interaction, ClientState) {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"s1"});
    ui.track("jobs".into(), Pending::Jobs);
    let job = JobEntry {
        session_id: "s1".into(),
        id: "build".into(),
        kind: spore_protocol::JobKind::Job,
        status: JobStatus::Running,
        exit_code: None,
        command: "make test".into(),
        started_at: 10,
        finished_at: 0,
    };
    ui.receive(
        &json!({"id":"jobs","result":{"jobs":[serde_json::to_value(job).unwrap()]}}),
        &mut state,
    );
    (ui, state)
}

fn tasks() -> ClientState {
    let mut state = ClientState::default();
    state.show_tasks = true;
    state.tasks = Some(Board {
        session_id: "s1".into(),
        revision: 1,
        phases: vec![Phase {
            name: "Build".into(),
            tasks: vec![Task {
                title: "Run checks".into(),
                status: Status::Active,
                evidence: None,
            }],
        }],
    });
    state
}

fn agents() -> ClientState {
    let mut state = ClientState::default();
    state.show_agents = true;
    state.agents = vec![AgentRow {
        id: "a1".into(),
        task: "inspect".into(),
        status: "running".into(),
        started: 10,
        output: "partial".into(),
        error: None,
    }];
    state
}

fn proxy() -> ClientState {
    let mut state = ClientState::default();
    state.proxy_status = Some(json!({
        "enabled": true,
        "host": "127.0.0.1",
        "port": 9001,
        "configuration": {"port": 9001, "provider_model": "m", "compatibility": "openai", "max_body_bytes": 1024},
        "active_configuration": {"port": 9001, "provider_model": "m", "compatibility": "openai", "max_body_bytes": 1024},
        "key_file": "/home/user/.spore/auth/api-proxy.key"
    }));
    state
}

#[test]
fn e10_each_overlay_uses_the_shared_eighty_percent_bounds() {
    let default = ClientState::default();
    let mut settings = Interaction::default();
    settings.settings = Some(Window::default());
    let help = Interaction::default();
    let mut help_state = ClientState::default();
    help_state.help_scroll = Some(0);
    let (jobs, jobs_state) = jobs();

    for (name, ui, state) in [
        ("settings", &settings, &default),
        ("confirmation", &confirmation(), &default),
        ("jobs", &jobs, &jobs_state),
        ("help", &help, &help_state),
    ] {
        let buffer = draw(100, 40, ui, state);
        assert_inside(name, &buffer, 100, 40);
        assert_ne!(
            buffer.cell((0, 0)).unwrap().symbol(),
            "┌",
            "{name} cleared the full screen"
        );
    }
}

#[test]
fn e10_task_agent_and_proxy_overlays_use_the_same_bounds() {
    for (name, state) in [("tasks", tasks()), ("agents", agents()), ("proxy", proxy())] {
        let buffer = draw(100, 40, &Interaction::default(), &state);
        assert_inside(name, &buffer, 100, 40);
        assert_ne!(
            buffer.cell((0, 0)).unwrap().symbol(),
            "┌",
            "{name} cleared the full screen"
        );
    }
}

#[test]
fn e15_minimum_sizes_keep_every_overlay_inside_the_screen() {
    let default = ClientState::default();
    let mut settings = Interaction::default();
    settings.settings = Some(Window::default());
    let help = Interaction::default();
    let mut help_state = ClientState::default();
    help_state.help_scroll = Some(0);
    let (jobs, jobs_state) = jobs();
    for (width, height) in [(60, 20), (30, 10)] {
        for (name, ui, state) in [
            ("settings", &settings, &default),
            ("confirmation", &confirmation(), &default),
            ("jobs", &jobs, &jobs_state),
            ("help", &help, &help_state),
        ] {
            let buffer = draw(width, height, ui, state);
            assert!(
                border_bounds(&buffer).is_some(),
                "{name} at {width}x{height} has no border"
            );
            for (x, y, cell) in buffer.content().iter().enumerate().map(|(i, cell)| {
                (
                    (i % usize::from(width)) as u16,
                    (i / usize::from(width)) as u16,
                    cell,
                )
            }) {
                if matches!(cell.symbol(), "┌" | "╭" | "┐" | "╮" | "└" | "╰" | "┘" | "╯")
                {
                    assert!(x < width && y < height, "{name} border leaves the screen");
                }
            }
        }
    }
}

#[test]
fn e6_help_shows_one_scrollbar_when_content_overflows() {
    let mut state = ClientState::default();
    state.help_scroll = Some(0);
    let buffer = draw(60, 20, &Interaction::default(), &state);
    assert!(
        buffer.content().iter().any(|cell| cell.symbol() == "█"),
        "the help scrollbar is missing"
    );
}

#[test]
fn e7_a_short_confirmation_has_no_scrollbar_and_uses_five_rows() {
    let buffer = draw(100, 40, &confirmation(), &ClientState::default());
    let (_, top, bottom) = modal_edges(&buffer, 100, 40).expect("confirmation border");
    assert_eq!(bottom - top + 1, 5);
    assert!(!buffer.content().iter().any(|cell| cell.symbol() == "█"));
}

#[test]
fn e13_declining_the_confirmation_keeps_the_layer_below() {
    let mut ui = confirmation();
    ui.settings = Some(Window::default());
    assert!(ui.confirm(false).is_none());
    assert!(ui.confirmation.is_none());
    assert!(ui.settings.is_some());
}

#[test]
fn e18_the_confirmation_precedes_jobs_help_and_settings() {
    let (mut ui, mut state) = jobs();
    ui.confirmation = confirmation().confirmation;
    ui.settings = Some(Window::default());
    ui.submit("/help", &mut state).unwrap();
    let buffer = draw(100, 40, &ui, &state);
    let screen: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(screen.contains("Confirm branch"), "{screen}");
    assert!(!screen.contains("Current Session"), "{screen}");
}

fn render(ui: &Interaction, state: &ClientState, editor: &Editor, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
    terminal
        .draw(|f| spore_tui::ui::draw_interactive(f, state, editor, 0, ui))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

#[test]
fn shared_picker_keeps_last_selection_visible_and_reports_empty_search() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(&json!({"id":"models","result":{"models":(0..400).map(|i|json!({"provider":"codex","id":format!("model-{i:03}"),"label":format!("Codex model-{i:03}")})).collect::<Vec<_>>()}}), &mut state);
    ui.move_selection(isize::MAX);
    state.preferences.colors = false;
    for width in [45, 60, 80, 120] {
        let text = render(&ui, &state, &Editor::default(), width);
        assert!(text.contains("400/400"));
        assert!(text.contains("model-399"));
        assert!(text.contains("Esc back"));
    }
    ui.picker_text('/');
    for c in "not-present".chars() {
        ui.picker_text(c);
    }
    let text = render(&ui, &state, &Editor::default(), 80);
    assert!(text.contains("No matching entries"));
    assert!(text.contains("0/0"));
    assert!(ui.back());
    assert!(matches!(&ui.mode,Mode::Picker(p) if !p.searching));
}
#[test]
fn login_overlay_masks_secrets_and_keeps_notice_above_actions() {
    let mut ui = Interaction::default();
    ui.mode = Mode::Login {
        provider: "openai".into(),
        url: None,
        automatic: false,
        user_code: None,
        expires_in: None,
    };
    let mut editor = Editor::default();
    for c in "private-test-api-value".chars() {
        editor.insert(c);
    }
    let mut state = ClientState::default();
    state.note("Authentication unavailable; retry later.");
    let text = render(&ui, &state, &editor, 80);
    assert!(text.contains("Authentication unavailable"));
    assert!(text.contains("Enter submits"));
    assert!(!text.contains("private-test-api-value"));
}

#[test]
fn pasted_text_reaches_the_hidden_sign_in_input() {
    let mut ui = Interaction::default();
    ui.mode = Mode::Login {
        provider: "openai".into(),
        url: None,
        automatic: false,
        user_code: None,
        expires_in: None,
    };
    // The hidden sign-in input is the editor, so paste must reach the composer
    // path even though the settings window can be open behind it.
    assert!(ui.accepts_composer_paste());
    assert!(!ui.menu_accepts_paste());
    assert!(!ui.paste_into_menu("sk-test-value"));
    ui.settings = Some(spore_tui::settings::Window::default());
    assert!(ui.accepts_composer_paste(), "sign-in still owns the text");
    assert!(
        !ui.menu_accepts_paste(),
        "the settings search must not take it"
    );
    // Chat without overlays also keeps paste in the editor.
    let plain = Interaction::default();
    assert!(plain.accepts_composer_paste());
}

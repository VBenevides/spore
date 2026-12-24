use serde_json::json;
use spore_protocol::{Command, JobEntry, JobStatus};
use spore_tui::{
    ClientState,
    commands::{Interaction, OpsKind, OpsRow, Pending},
};

fn job(id: &str, status: JobStatus) -> OpsRow {
    OpsRow::Job(JobEntry {
        session_id: "s1".into(),
        id: id.into(),
        kind: spore_protocol::JobKind::Job,
        status,
        exit_code: if status == JobStatus::Running {
            None
        } else {
            Some(0)
        },
        command: "make test".into(),
        started_at: 10,
        finished_at: if status == JobStatus::Running { 0 } else { 20 },
    })
}

fn open(row: OpsRow) -> (Interaction, ClientState) {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"s1"});
    ui.track("jobs".into(), Pending::Jobs);
    let rows = json!({"jobs":[match &row { OpsRow::Job(job) => serde_json::to_value(job).unwrap(), _ => unreachable!() }]});
    ui.receive(&json!({"id":"jobs","result":rows}), &mut state);
    assert_eq!(ui.ops_panel.as_ref().unwrap().kind, OpsKind::Jobs);
    ui.ops_switch_tab(true);
    (ui, state)
}

#[test]
fn enter_on_a_job_opens_its_output_and_escape_returns_to_the_list() {
    let (mut ui, mut state) = open(job("build", JobStatus::Succeeded));
    let action = ui.open_selected_agent().expect("job output request");
    assert!(
        matches!(&action.command, Command::JobOutput { session, id } if session == "s1" && id == "build")
    );
    ui.track("out".into(), action.pending);
    ui.receive(
        &json!({"id":"out","result":{"output":{"stdout":"hello\n","stderr":"warn\n","truncated":false},"error":null}}),
        &mut state,
    );
    let view = ui.agent_view.as_ref().expect("output view");
    assert!(
        view.job
            && view.summary.output == "hello\n"
            && view.summary.error.as_deref() == Some("warn\n")
    );
    assert!(ui.ops_panel.is_none());
    ui.close_agent_view();
    assert!(ui.agent_view.is_none());
    assert_eq!(ui.ops_panel.as_ref().unwrap().kind, OpsKind::Jobs);
}

#[test]
fn a_running_job_says_it_has_no_output_yet() {
    let (mut ui, mut state) = open(job("long", JobStatus::Running));
    let action = ui.open_selected_agent().unwrap();
    ui.track("out".into(), action.pending);
    ui.receive(
        &json!({"id":"out","result":{"output":null,"error":null}}),
        &mut state,
    );
    assert!(
        ui.agent_view
            .as_ref()
            .unwrap()
            .summary
            .output
            .contains("No output yet")
    );
}

#[test]
fn a_running_job_view_refreshes_and_keeps_the_jobs_list_behind_it() {
    let (mut ui, mut state) = open(job("long", JobStatus::Running));
    let action = ui.open_selected_agent().unwrap();
    ui.track("out".into(), action.pending);
    ui.receive(&json!({"id":"out","result":{"job":{"status":"running"},"output":{"stdout":"one\n","stderr":""}}}), &mut state);
    assert!(ui.job_refresh_deadline().is_some());
    assert!(ui.agent_view.as_ref().unwrap().follow);
    // Not due yet, so no request is sent.
    assert!(ui.job_refresh().is_none());
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let again = ui.job_refresh().expect("refresh request");
    assert!(matches!(again.command, Command::JobOutput { .. }));
    ui.track("out2".into(), again.pending);
    ui.receive(&json!({"id":"out2","result":{"job":{"status":"succeeded","finished_at":30},"output":{"stdout":"one\ntwo\n","stderr":""}}}), &mut state);
    let view = ui.agent_view.as_ref().unwrap();
    assert_eq!(view.summary.output, "one\ntwo\n");
    assert_eq!(view.summary.status, "succeeded");
    assert!(!view.follow);
    assert!(ui.job_refresh_deadline().is_none());
    ui.close_agent_view();
    assert!(ui.ops_panel.is_some());
}

#[test]
fn d_cancels_only_a_running_job_in_the_panel_session() {
    let (mut ui, _state) = open(job("build", JobStatus::Running));
    let action = ui.selected_job_cancel().expect("cancel action");
    assert!(matches!(
        action.command,
        Command::JobCancel { ref session, ref id } if session == "s1" && id == "build"
    ));
    assert!(matches!(action.pending, Pending::JobCancel));

    let (mut ui, _state) = open(job("done", JobStatus::Succeeded));
    assert!(ui.selected_job_cancel().is_none());
}

/// Open a running job's view, then show `lines` rows of output.
fn running_view(lines: usize) -> (Interaction, ClientState) {
    let (mut ui, mut state) = open(job("long", JobStatus::Running));
    let action = ui.open_selected_agent().unwrap();
    ui.track("out".into(), action.pending);
    let stdout: String = (0..lines).map(|i| format!("row {i}\n")).collect();
    ui.receive(&json!({"id":"out","result":{"job":{"status":"running"},"output":{"stdout":stdout,"stderr":""}}}), &mut state);
    (ui, state)
}

fn refresh(ui: &mut Interaction, state: &mut ClientState, lines: usize) {
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let again = ui.job_refresh().expect("refresh request");
    ui.track("again".into(), again.pending);
    let stdout: String = (0..lines).map(|i| format!("row {i}\n")).collect();
    ui.receive(&json!({"id":"again","result":{"job":{"status":"running"},"output":{"stdout":stdout,"stderr":""}}}), state);
}

#[test]
fn scrolling_away_from_a_running_job_holds_the_view_while_output_grows() {
    let (mut ui, mut state) = running_view(50);
    ui.agent_view.as_ref().unwrap().bottom.set(40);
    ui.ops_scroll(-5);
    let view = ui.agent_view.as_ref().unwrap();
    assert!(!view.follow, "scrolling away stops following");
    let held = view.scroll;
    assert_eq!(held, 35);
    refresh(&mut ui, &mut state, 80);
    let view = ui.agent_view.as_ref().unwrap();
    assert!(!view.follow, "new output does not resume following");
    assert_eq!(view.scroll, held, "the offset from the top does not move");
    assert!(view.summary.output.contains("row 79"));
}

#[test]
fn scrolling_back_to_the_end_of_a_running_job_resumes_following() {
    let (mut ui, _state) = running_view(50);
    ui.agent_view.as_ref().unwrap().bottom.set(40);
    ui.ops_scroll(-5);
    assert!(!ui.agent_view.as_ref().unwrap().follow);
    ui.ops_scroll(100);
    assert!(ui.agent_view.as_ref().unwrap().follow);
}

/// Draw one frame of the job view, as the live loop does.
fn render_job_view(ui: &Interaction, state: &mut ClientState) -> Vec<String> {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, state, &spore_tui::Editor::default(), 0, ui)
        })
        .unwrap();
    (0..24)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                .collect()
        })
        .collect()
}

#[test]
fn e5_the_ops_panel_uses_only_the_rows_its_content_needs() {
    assert_eq!(spore_tui::task_panel::ops_panel_rows(0), 7);
    assert_eq!(spore_tui::task_panel::ops_panel_rows(1), 7);
    assert_eq!(spore_tui::task_panel::ops_panel_rows(10), 16);
    assert_eq!(spore_tui::task_panel::ops_panel_rows(16), 22);
    assert_eq!(spore_tui::task_panel::ops_panel_rows(100), 22);
}

#[test]
fn e19_the_job_detail_is_a_centered_modal_over_the_chat() {
    let (ui, mut state) = running_view(1);
    let rows = render_job_view(&ui, &mut state);
    assert!(
        rows.iter().any(|row| row.contains("Job output")),
        "{rows:?}"
    );
    assert!(
        !rows[0].starts_with('┌') && !rows[0].starts_with('╭'),
        "the header stays visible above the modal"
    );
    assert!(
        rows.iter().any(|row| row.contains("What wou")),
        "the chat background stays visible around the modal: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains('█')),
        "a short detail must not show a scrollbar"
    );
}

#[test]
fn e14_the_job_view_hides_the_scroll_hint_and_end_still_returns_to_the_output() {
    let (mut ui, mut state) = running_view(50);
    ui.agent_view.as_ref().unwrap().bottom.set(40);
    ui.ops_scroll(-5);
    let rows = render_job_view(&ui, &mut state);
    assert!(
        rows.iter().any(|row| row.contains('█')),
        "a long job output shows the narrow scrollbar: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("Ctrl+End")),
        "the job view keeps the hint hidden"
    );
    assert!(state.scroll_hint.get().is_none());
    assert!(!ui.agent_view.as_ref().unwrap().follow);

    // Ctrl+End maps to a large forward scroll in the job view.
    ui.ops_scroll(i32::from(u16::MAX) as isize);
    assert!(ui.agent_view.as_ref().unwrap().follow);
}

fn service(id: &str, status: JobStatus) -> OpsRow {
    OpsRow::Job(JobEntry {
        session_id: "s1".into(),
        id: id.into(),
        kind: spore_protocol::JobKind::Service,
        status,
        exit_code: if status == JobStatus::Running {
            None
        } else {
            Some(0)
        },
        command: "redis-server --port 6379".into(),
        started_at: 5,
        finished_at: 0,
    })
}

#[test]
fn services_form_their_own_group_and_carry_a_kind_label() {
    use spore_tui::commands::OpsPanel;
    use spore_tui::task_panel::ops_line_text;
    let panel = OpsPanel::new(
        OpsKind::Jobs,
        vec![
            job("build", JobStatus::Succeeded),
            service("db", JobStatus::Running),
        ],
        Some("s1".into()),
    );
    let ids: Vec<_> = panel
        .visible()
        .iter()
        .map(|row| match row {
            OpsRow::Job(entry) => entry.id.clone(),
            OpsRow::Agent(_) => unreachable!(),
        })
        .collect();
    assert_eq!(ids, ["db", "build"], "services sort above jobs");
    let service_line = ops_line_text(&service("db", JobStatus::Running), OpsKind::Jobs, 30);
    assert!(service_line.ends_with(" · service"), "{service_line}");
    let job_line = ops_line_text(&job("build", JobStatus::Succeeded), OpsKind::Jobs, 30);
    assert!(!job_line.contains("service"), "{job_line}");
}

#[test]
fn a_finished_row_shows_its_exit_code() {
    use spore_tui::task_panel::ops_line_text;
    let done = ops_line_text(&job("build", JobStatus::Succeeded), OpsKind::Jobs, 30);
    assert!(done.ends_with(" · exit 0"), "{done}");
    let running = ops_line_text(&job("long", JobStatus::Running), OpsKind::Jobs, 30);
    assert!(!running.contains("exit "), "{running}");
}

#[test]
fn a_running_service_row_shows_the_loop_glyph() {
    use spore_tui::task_panel::ops_line_text;
    let running = ops_line_text(&service("db", JobStatus::Running), OpsKind::Jobs, 30);
    assert!(
        spore_tui::spinner::GLYPHS
            .iter()
            .any(|glyph| running.starts_with(*glyph)),
        "{running}"
    );
    let stopped = ops_line_text(&service("db", JobStatus::Succeeded), OpsKind::Jobs, 30);
    assert!(
        stopped.starts_with(spore_tui::spinner::STOPPED),
        "{stopped}"
    );
    assert!(
        !spore_tui::spinner::GLYPHS
            .iter()
            .any(|glyph| stopped.starts_with(*glyph)),
        "{stopped}"
    );
}

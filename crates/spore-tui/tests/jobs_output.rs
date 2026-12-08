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
        status,
        command: "make test".into(),
        started_at: 10,
        finished_at: if status == JobStatus::Running { 0 } else { 20 },
        follow_up: "none".into(),
    })
}

fn open(row: OpsRow) -> (Interaction, ClientState) {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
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

fn job_with_follow_up(id: &str, follow_up: &str) -> OpsRow {
    match job(id, JobStatus::Succeeded) {
        OpsRow::Job(mut entry) => {
            entry.follow_up = follow_up.into();
            OpsRow::Job(entry)
        }
        other => other,
    }
}

#[test]
fn a_waiting_follow_up_marks_the_job_row() {
    let line = |follow_up: &str| {
        spore_tui::task_panel::ops_line_text(
            &job_with_follow_up("build", follow_up),
            OpsKind::Jobs,
            20,
        )
    };
    assert!(line("pending").contains("· waiting"), "{}", line("pending"));
    assert!(line("paused").contains("· paused"));
    assert!(!line("none").contains("· waiting"));
    assert!(!line("acknowledged").contains("waiting"));
    assert!(!line("acknowledged").contains("paused"));
}

#[test]
fn the_jobs_panel_offers_follow_up_controls_only_for_a_finished_job() {
    let (mut ui, _state) = open(job_with_follow_up("build", "pending"));
    let action = ui.selected_follow_up("pause").expect("pause action");
    assert!(matches!(
        action.command,
        Command::JobFollowUp { ref action, ref event }
            if action == "pause" && event == "build"
    ));
    let action = ui.selected_follow_up("cancel").expect("cancel action");
    assert!(matches!(
        action.command,
        Command::JobFollowUp { ref action, .. } if action == "cancel"
    ));
    let (mut ui, _state) = open(job_with_follow_up("build", "none"));
    assert!(ui.selected_follow_up("pause").is_none());
    let (mut ui, _state) = open(job("build", JobStatus::Running));
    assert!(ui.selected_follow_up("cancel").is_none());
}

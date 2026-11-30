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

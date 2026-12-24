use serde_json::json;
use spore_protocol::{Event, EventKind, JobStatus, JobSummary};
use spore_tui::ClientState;

fn job(session: &str) -> JobSummary {
    JobSummary {
        session_id: session.into(),
        id: "build".into(),
        owner_turn: String::new(),
        kind: spore_protocol::JobKind::Job,
        status: JobStatus::Succeeded,
        sequence: 1,
        exit_code: Some(0),
        truncated: false,
        cancellation_pending: false,
    }
}

#[test]
fn job_notices_are_session_scoped_and_do_not_finish_the_active_turn() {
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"selected"});
    state.busy = true;
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::JobCompleted { job: job("other") },
        })
        .unwrap();
    assert!(state.notes.is_empty());
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::JobCompleted {
                job: job("selected"),
            },
        })
        .unwrap();
    assert!(state.notes.back().unwrap().contains("build"));
    assert!(state.busy);
    state
        .apply(Event {
            sequence: 3,
            turn_id: None,
            kind: EventKind::JobStorageError {
                session_id: "selected".into(),
                message: "outcome is not durable".into(),
            },
        })
        .unwrap();
    assert!(state.notes.back().unwrap().contains("not durable"));
    assert!(state.busy);
}

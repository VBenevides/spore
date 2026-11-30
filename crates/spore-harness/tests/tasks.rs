use spore_harness::tasks::Tasks;
use spore_protocol::tasks::{Change, PlannedPhase, Status, Update};

fn init() -> Update {
    Update {
        session: "session".into(),
        revision: 0,
        change: Change::Init {
            phases: vec![PlannedPhase {
                name: "Build".into(),
                tasks: vec![
                    "Inspect source".into(),
                    "Add tests".into(),
                    "Build workspace".into(),
                ],
            }],
        },
    }
}

#[test]
fn progress_is_durable_idempotent_and_preserves_completed_evidence() {
    let state = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    let board = tasks.update(init()).unwrap();
    assert_eq!(board.revision, 1);
    assert_eq!(board.phases[0].tasks[0].status, Status::Active);
    assert_eq!(tasks.update(init()).unwrap(), board);
    let update = Update {
        session: "session".into(),
        revision: 1,
        change: Change::Complete {
            task: "Inspect source".into(),
            evidence: "Read module and caller contracts".into(),
        },
    };
    let board = tasks.update(update.clone()).unwrap();
    assert_eq!(board.phases[0].tasks[1].status, Status::Active);
    assert_eq!(tasks.update(update.clone()).unwrap(), board);
    assert!(Tasks::open(state.path().into(), "session").is_err());
    drop(tasks);
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    let resumed = tasks.read("session").unwrap();
    assert_eq!(resumed, board);
    assert_eq!(tasks.update(update).unwrap(), board);
    assert_eq!(
        resumed.phases[0].tasks[0].evidence.as_deref(),
        Some("Read module and caller contracts")
    );
    assert!(
        tasks
            .update(Update {
                session: "session".into(),
                revision: 2,
                change: Change::Init { phases: vec![] }
            })
            .is_err()
    );
    assert!(
        tasks
            .update(Update {
                session: "session".into(),
                revision: 2,
                change: Change::Start {
                    task: "Inspect source".into()
                }
            })
            .is_err()
    );
}

#[test]
fn revisions_and_session_identity_prevent_stale_or_cross_session_writes() {
    let state = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    tasks.update(init()).unwrap();
    assert!(tasks.read("other").is_err());
    let mut stale = init();
    stale.change = Change::Start {
        task: "Add tests".into(),
    };
    assert!(tasks.update(stale).is_err());
    let mut wrong = init();
    wrong.session = "other".into();
    assert!(tasks.update(wrong).is_err());
    tasks.select("other").unwrap();
    assert!(tasks.read("session").is_err());
    assert!(tasks.read("other").unwrap().phases.is_empty());
    tasks.select("session").unwrap();
    assert_eq!(tasks.read("session").unwrap().revision, 1);
}

#[test]
fn concurrent_updates_have_one_winner_without_losing_evidence() {
    let state = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    tasks.update(init()).unwrap();
    let a = tasks.clone();
    let b = tasks.clone();
    let first = std::thread::spawn(move || {
        a.update(Update {
            session: "session".into(),
            revision: 1,
            change: Change::Complete {
                task: "Inspect source".into(),
                evidence: "Inspection complete".into(),
            },
        })
    });
    let second = std::thread::spawn(move || {
        b.update(Update {
            session: "session".into(),
            revision: 1,
            change: Change::Start {
                task: "Build workspace".into(),
            },
        })
    });
    assert_ne!(
        first.join().unwrap().is_ok(),
        second.join().unwrap().is_ok()
    );
    assert_eq!(tasks.read("session").unwrap().revision, 2);
}

#[test]
fn storage_failure_is_observable_and_blocks_further_updates() {
    let state = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    tasks.update(init()).unwrap();
    let path = state.path().join("tasks/session");
    let hidden = state.path().join("tasks/hidden");
    std::fs::rename(&path, &hidden).unwrap();
    let update = Update {
        session: "session".into(),
        revision: 1,
        change: Change::Complete {
            task: "Inspect source".into(),
            evidence: "Done".into(),
        },
    };
    assert!(tasks.update(update.clone()).is_err());
    assert!(tasks.read("session").is_err());
    assert!(tasks.update(update).is_err());
    std::fs::rename(hidden, path).unwrap();
    drop(tasks);
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    assert_eq!(tasks.read("session").unwrap().revision, 1);
}

#[test]
fn invalid_changes_do_not_modify_the_board() {
    let state = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    let before = tasks.update(init()).unwrap();
    for change in [
        Change::Complete {
            task: "Add tests".into(),
            evidence: "Not active".into(),
        },
        Change::Complete {
            task: "Inspect source".into(),
            evidence: "".into(),
        },
        Change::Append {
            phase: "Build".into(),
            tasks: vec!["Add tests".into()],
        },
        Change::Drop {
            task: "missing".into(),
            reason: "obsolete".into(),
        },
    ] {
        assert!(
            tasks
                .update(Update {
                    session: "session".into(),
                    revision: 1,
                    change
                })
                .is_err()
        );
        assert_eq!(tasks.read("session").unwrap(), before);
    }
}

#[test]
fn archival_does_not_remove_saved_task_evidence_or_resume_completed_work() {
    use serde_json::json;
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;
    let state = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    tasks.update(init()).unwrap();
    let before = tasks
        .update(Update {
            session: "session".into(),
            revision: 1,
            change: Change::Complete {
                task: "Inspect source".into(),
                evidence: "Inspected before archival".into(),
            },
        })
        .unwrap();
    let mut session = Session::create_new(&state.path().join("session.jsonl")).unwrap();
    for record in [
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"old"}}),
        json!({"type":"message","message":{"role":"assistant","text":"old answer"}}),
        json!({"type":"message","message":{"role":"user","text":"new"}}),
        json!({"type":"context_checkpoint","through":2,"active_from":4,"summary":"Preserve constraints"}),
    ] {
        session.append(record).unwrap();
    }
    assert!(
        !serde_json::to_string(&session.history().unwrap())
            .unwrap()
            .contains("old answer")
    );
    assert_eq!(tasks.read("session").unwrap(), before);
    drop(session);
    drop(tasks);
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    let resumed = tasks.read("session").unwrap();
    assert_eq!(resumed.phases[0].tasks[0].status, Status::Completed);
    assert_eq!(resumed.phases[0].tasks[1].status, Status::Active);
    assert_eq!(
        resumed.phases[0].tasks[0].evidence.as_deref(),
        Some("Inspected before archival")
    );
}

#[cfg(unix)]
#[test]
fn forged_world_readable_and_symlinked_task_state_is_denied() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempfile::tempdir().unwrap();
    let tasks = Tasks::open(state.path().into(), "session").unwrap();
    tasks.update(init()).unwrap();
    drop(tasks);
    let path = state.path().join("tasks/session/board.json");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Tasks::open(state.path().into(), "session").is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let real = path.with_extension("actual");
    std::fs::rename(&path, &real).unwrap();
    std::os::unix::fs::symlink(&real, &path).unwrap();
    assert!(Tasks::open(state.path().into(), "session").is_err());
    assert!(Tasks::open(state.path().into(), "../escape").is_err());
}

use spore_protocol::tasks::*;

#[test]
fn phases_preserve_one_active_task_and_all_completed_evidence() {
    let empty = Board {
        session_id: "session".into(),
        revision: 0,
        phases: vec![],
    };
    let board = empty
        .apply(Change::Init {
            phases: vec![
                PlannedPhase {
                    name: "First".into(),
                    tasks: vec!["one".into(), "two".into()],
                },
                PlannedPhase {
                    name: "Second".into(),
                    tasks: vec!["three".into()],
                },
            ],
        })
        .unwrap();
    let board = board
        .apply(Change::Start {
            task: "three".into(),
        })
        .unwrap();
    assert_eq!(board.phases[0].tasks[0].status, Status::Pending);
    assert_eq!(board.phases[1].tasks[0].status, Status::Active);
    let board = board
        .apply(Change::Complete {
            task: "three".into(),
            evidence: "Verified output".into(),
        })
        .unwrap();
    assert_eq!(board.phases[0].tasks[0].status, Status::Active);
    assert_eq!(
        board.phases[1].tasks[0].evidence.as_deref(),
        Some("Verified output")
    );
    let board = board
        .apply(Change::Drop {
            task: "one".into(),
            reason: "Superseded".into(),
        })
        .unwrap();
    assert_eq!(board.phases[0].tasks[1].status, Status::Active);
    assert_eq!(board.phases[0].tasks[0].status, Status::Dropped);
}

#[test]
fn oversized_duplicate_and_authority_fields_are_rejected() {
    let empty = Board {
        session_id: "session".into(),
        revision: 0,
        phases: vec![],
    };
    for tasks in [
        vec!["duplicate".into(), "duplicate".into()],
        vec!["".into()],
        vec!["x".repeat(201)],
        (0..129).map(|index| index.to_string()).collect(),
    ] {
        assert!(
            empty
                .apply(Change::Init {
                    phases: vec![PlannedPhase {
                        name: "phase".into(),
                        tasks
                    }]
                })
                .is_err()
        );
    }
    assert!(serde_json::from_str::<Update>(r#"{"session":"session","revision":0,"approve":true,"change":{"op":"init","phases":[]}}"#).is_err());
    assert!(
        serde_json::from_str::<Change>(r#"{"op":"start","task":"one","grant":"session"}"#).is_err()
    );
}

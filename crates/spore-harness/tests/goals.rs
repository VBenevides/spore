use spore_harness::goals::{Budget, Goals, Status};

fn dir() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

fn reopen(root: &tempfile::TempDir) -> Goals {
    Goals::new(root.path().to_path_buf())
}

#[test]
fn loading_an_absent_state_directory_does_not_create_it() {
    let root = dir();
    let missing = root.path().join("absent-state");
    let goals = Goals::new(missing.clone());
    assert!(goals.load().unwrap().is_none());
    assert!(!missing.exists());
    goals
        .start("create state explicitly", Budget::default(), None)
        .unwrap();
    assert!(missing.is_dir());
    assert_eq!(
        goals.load().unwrap().unwrap().objective,
        "create state explicitly"
    );
}

#[test]
fn a_goal_survives_a_restart_and_needs_durable_output_to_complete() {
    let root = dir();
    let goals = reopen(&root);
    let goal = goals
        .start(
            "ship the feature",
            Budget::default(),
            Some("tasks-v1".into()),
        )
        .unwrap();
    assert_eq!(goal.status, Status::Active);
    goals.record_turn(120).unwrap();
    let restored = reopen(&root).load().unwrap().expect("goal is durable");
    assert_eq!(restored.id, goal.id);
    assert_eq!(restored.turns, 1);
    assert_eq!(restored.tokens, 120);
    // Completion without a durable output is refused.
    assert!(goals.complete(&[]).is_err());
    assert!(goals.complete(&["   ".into()]).is_err());
    let done = goals
        .complete(&["docs/goals.md".into(), "commit 0123abc".into()])
        .unwrap();
    assert_eq!(done.status, Status::Completed);
    assert_eq!(done.outputs.len(), 2);
    // A completed goal cannot complete twice or accept another turn.
    assert!(goals.complete(&["again".into()]).is_err());
    assert!(goals.record_turn(1).is_err());
}

#[test]
fn every_budget_stops_the_goal_before_the_next_turn() {
    let root = dir();
    let goals = reopen(&root);
    let budget = Budget {
        max_tokens: 20,
        max_retries: 1,
    };
    goals.start("bounded", budget, None).unwrap();
    goals.record_turn(10).unwrap();
    let stopped = goals.record_turn(10).unwrap();
    assert_eq!(stopped.status, Status::Stopped);
    assert_eq!(
        stopped.stop_reason.as_deref(),
        Some("token budget exhausted")
    );
    assert!(
        goals
            .resume()
            .unwrap_err()
            .to_string()
            .contains("budget exhausted")
    );
    // The goal stays stopped after a restart and resumes nothing.
    assert_eq!(
        reopen(&root).load().unwrap().unwrap().status,
        Status::Stopped
    );
    let tokens = Budget {
        max_tokens: 100,
        max_retries: 1,
    };
    goals.start("tokens", tokens, None).unwrap();
    let stopped = goals.record_turn(101).unwrap();
    assert_eq!(
        stopped.stop_reason.as_deref(),
        Some("token budget exhausted")
    );
    let retries = Budget {
        max_tokens: 1_000,
        max_retries: 1,
    };
    goals.start("retries", retries, None).unwrap();
    goals.record_retry().unwrap();
    let stopped = goals.record_retry().unwrap();
    assert_eq!(stopped.status, Status::Stopped);
    assert_eq!(
        stopped.stop_reason.as_deref(),
        Some("retry budget exhausted")
    );
}

#[test]
fn changed_tasks_and_uncertain_effects_need_a_user_decision() {
    let root = dir();
    let goals = reopen(&root);
    goals
        .start("stable tasks", Budget::default(), Some("digest-a".into()))
        .unwrap();
    let changed = goals.check_tasks("digest-b").unwrap();
    assert_eq!(changed.status, Status::Stopped);
    assert_eq!(changed.stop_reason.as_deref(), Some("task list changed"));
    assert!(
        goals
            .resume()
            .unwrap_err()
            .to_string()
            .contains("task list changed")
    );
    // The same digest is a no-op for a fresh goal.
    goals
        .start("again", Budget::default(), Some("digest-b".into()))
        .unwrap();
    assert_eq!(
        goals.check_tasks("digest-b").unwrap().status,
        Status::Active
    );
    // An uncertain mutation stops the goal and forbids resume.
    let stopped = goals.stop_uncertain("effect is uncertain").unwrap();
    assert!(stopped.resume_forbidden);
    assert!(goals.resume().is_err());
    assert_eq!(goals.load().unwrap().unwrap().status, Status::Stopped);
    // A pause without an uncertain effect can resume.
    goals.start("pause", Budget::default(), None).unwrap();
    goals.pause().unwrap();
    assert_eq!(goals.resume().unwrap().status, Status::Active);
    // Cancellation and every terminal transition are recorded.
    let cancelled = goals.stop("cancelled by user").unwrap();
    assert_eq!(cancelled.status, Status::Stopped);
    assert!(goals.stop("again").is_err());
    assert!(goals.complete(&["x".into()]).is_err());
}

#[test]
fn uncertain_stop_persists_the_resume_guard_and_rejects_invalid_transitions() {
    for paused in [false, true] {
        let root = dir();
        let goals = reopen(&root);
        goals
            .start("uncertain operation", Budget::default(), None)
            .unwrap();
        if paused {
            goals.pause().unwrap();
        }
        let before = std::fs::read(goals.path()).unwrap();
        for reason in ["".to_owned(), " ".to_owned(), "x".repeat(201)] {
            assert!(goals.stop_uncertain(&reason).is_err());
            assert_eq!(std::fs::read(goals.path()).unwrap(), before);
        }
        let stopped = goals.stop_uncertain("  effect is uncertain  ").unwrap();
        let restored = reopen(&root).load().unwrap().unwrap();
        assert_eq!(restored, stopped);
        assert_eq!(restored.status, Status::Stopped);
        assert_eq!(restored.stop_reason.as_deref(), Some("effect is uncertain"));
        assert!(restored.resume_forbidden);
        assert!(reopen(&root).resume().is_err());
        let before = std::fs::read(goals.path()).unwrap();
        assert!(goals.stop_uncertain("again").is_err());
        assert_eq!(std::fs::read(goals.path()).unwrap(), before);

        goals.start("completed", Budget::default(), None).unwrap();
        goals.complete(&["output".into()]).unwrap();
        let before = std::fs::read(goals.path()).unwrap();
        assert!(goals.stop_uncertain("too late").is_err());
        assert_eq!(std::fs::read(goals.path()).unwrap(), before);
    }
}

#[test]
fn an_explicit_resume_reopens_a_stopped_goal_without_resetting_progress() {
    let root = dir();
    let goals = reopen(&root);
    goals
        .start("finish the work", Budget::default(), None)
        .unwrap();
    goals.record_turn(120).unwrap();
    let stopped = goals.stop("credentials were unavailable").unwrap();
    let resumed = goals.resume().unwrap();
    assert_eq!(resumed.status, Status::Active);
    assert_eq!(resumed.stop_reason, None);
    assert_eq!(resumed.id, stopped.id);
    assert_eq!(resumed.turns, 1);
    assert_eq!(resumed.tokens, 120);
    assert_eq!(resumed.started_at, stopped.started_at);
    goals.complete(&["finished".into()]).unwrap();
    assert!(goals.resume().is_err());
}

#[test]
fn the_default_allows_fifty_million_tokens_and_has_no_turn_limit() {
    let root = dir();
    let goals = reopen(&root);
    let goal = goals
        .start("finish the work", Budget::default(), None)
        .unwrap();
    assert_eq!(goal.budget.max_tokens, 50_000_000);
    for _ in 0..250 {
        assert_eq!(goals.record_turn(0).unwrap().status, Status::Active);
    }
    assert_eq!(
        goals.record_turn(49_999_999).unwrap().status,
        Status::Active
    );
    let stopped = goals.record_turn(1).unwrap();
    assert_eq!(stopped.status, Status::Stopped);
    assert_eq!(
        stopped.stop_reason.as_deref(),
        Some("token budget exhausted")
    );
    assert!(goals.resume().is_err());
}

#[test]
fn explicit_replacement_returns_the_old_goal_and_starts_fresh() {
    for status in [
        Status::Active,
        Status::Paused,
        Status::Stopped,
        Status::Completed,
    ] {
        let root = dir();
        let goals = reopen(&root);
        goals
            .start("old objective", Budget::default(), Some("old-tasks".into()))
            .unwrap();
        goals.record_turn(120).unwrap();
        match status {
            Status::Active => {}
            Status::Paused => {
                goals.pause().unwrap();
            }
            Status::Stopped => {
                goals.stop("old blocker").unwrap();
            }
            Status::Completed => {
                goals.complete(&["old output".into()]).unwrap();
            }
        }
        let old = goals.load().unwrap().unwrap();
        let changed = goals
            .replace("new objective", Budget::default(), None)
            .unwrap();
        let previous = changed.previous_goal.unwrap();
        assert_eq!(previous.id, old.id);
        assert_eq!(previous.status, status);
        assert_eq!(previous.objective, "old objective");
        assert_eq!(previous.tokens, 120);
        assert_eq!(previous.turns, 1);
        assert_eq!(previous.outputs, old.outputs);
        assert_ne!(changed.goal.id, previous.id);
        let current = reopen(&root).load().unwrap().unwrap();
        assert_eq!(current.id, changed.goal.id);
        assert_eq!(current.status, Status::Active);
        assert_eq!(current.objective, "new objective");
        assert_eq!((current.turns, current.tokens, current.retries), (0, 0, 0));
        assert!(current.outputs.is_empty());
        assert!(current.task_digest.is_none());
        assert!(current.stop_reason.is_none());
        assert!(!current.resume_forbidden);
    }
}

#[test]
fn invalid_replacements_leave_the_existing_goal_file_unchanged() {
    let root = dir();
    let goals = reopen(&root);
    let first = goals.replace("first", Budget::default(), None).unwrap();
    assert!(first.previous_goal.is_none());
    let before = std::fs::read(goals.path()).unwrap();
    for objective in [
        "".to_owned(),
        "x".repeat(spore_harness::goals::MAX_OBJECTIVE_CHARS + 1),
    ] {
        assert!(goals.replace(&objective, Budget::default(), None).is_err());
        assert_eq!(std::fs::read(goals.path()).unwrap(), before);
    }
    assert!(
        goals
            .replace(
                "valid objective",
                Budget {
                    max_tokens: 0,
                    ..Budget::default()
                },
                None
            )
            .is_err()
    );
    assert_eq!(std::fs::read(goals.path()).unwrap(), before);
}

#[test]
fn replacing_one_sessions_goal_preserves_another_sessions_goal() {
    let root = dir();
    let first = Goals::for_session(root.path().into(), "first").unwrap();
    let second = Goals::for_session(root.path().into(), "second").unwrap();
    first.start("old first", Budget::default(), None).unwrap();
    let other = second
        .start("keep second", Budget::default(), None)
        .unwrap();
    first.replace("new first", Budget::default(), None).unwrap();
    let unchanged = second.load().unwrap().unwrap();
    assert_eq!(unchanged.id, other.id);
    assert_eq!(unchanged.objective, "keep second");
    assert_eq!(unchanged.status, Status::Active);
}

#[test]
fn only_one_goal_is_open_and_inputs_are_bounded() {
    let root = dir();
    let goals = reopen(&root);
    assert!(goals.start("  ", Budget::default(), None).is_err());
    assert!(
        goals
            .start(
                &"x".repeat(spore_harness::goals::MAX_OBJECTIVE_CHARS + 1),
                Budget::default(),
                None
            )
            .is_err()
    );
    assert!(
        goals
            .start(
                "ok",
                Budget {
                    max_tokens: 0,
                    ..Budget::default()
                },
                None
            )
            .is_err()
    );
    assert!(
        goals
            .start(
                "ok",
                Budget {
                    max_tokens: spore_harness::goals::MAX_TOKENS + 1,
                    ..Budget::default()
                },
                None
            )
            .is_err()
    );
    goals.start("first", Budget::default(), None).unwrap();
    assert!(goals.start("second", Budget::default(), None).is_err());
    // A denied action on an unknown goal reports instead of creating a goal.
    let empty_dir = dir();
    let empty = Goals::new(empty_dir.path().to_path_buf());
    assert!(empty_dir.path().is_dir());
    assert!(
        empty
            .record_turn(1)
            .unwrap_err()
            .to_string()
            .contains("no goal is recorded")
    );
    assert!(empty_dir.path().is_dir());
    assert!(
        empty
            .complete(&["out".into()])
            .unwrap_err()
            .to_string()
            .contains("no goal is recorded")
    );
    assert!(empty_dir.path().is_dir());
    assert!(empty.load().unwrap().is_none());
    empty
        .start("valid fixture control", Budget::default(), None)
        .unwrap();
    assert_eq!(empty.record_turn(1).unwrap().turns, 1);
    assert_eq!(
        empty.complete(&["durable output".into()]).unwrap().status,
        Status::Completed
    );
    assert!(empty_dir.path().is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(goals.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
        std::fs::set_permissions(goals.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(goals.load().is_err());
    }
}

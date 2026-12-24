#![cfg(unix)]
use spore_harness::goals::{Budget, Goals, Status};
use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    process::{Child, Command},
};

fn launch(root: &Path, action: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "goal_mutation_child"])
        .env("SPORE_GOAL_TEST_ROOT", root)
        .env("SPORE_GOAL_TEST_ACTION", action)
        .spawn()
        .unwrap()
}

#[test]
fn goal_mutation_child() {
    let Ok(root) = std::env::var("SPORE_GOAL_TEST_ROOT") else {
        return;
    };
    let root = Path::new(&root);
    let action = std::env::var("SPORE_GOAL_TEST_ACTION").unwrap();
    let goals = Goals::new(root.into());
    let mut barrier = UnixStream::connect(root.join("barrier")).unwrap();
    barrier
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    if action == "hold-lock" {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(goals.path().with_extension("lock"))
            .unwrap();
        lock.lock().unwrap();
        barrier.write_all(b"L").unwrap();
        let mut byte = [0];
        let _ = barrier.read_exact(&mut byte);
        return;
    }
    barrier.write_all(b"R").unwrap();
    let mut byte = [0];
    barrier.read_exact(&mut byte).unwrap();
    let succeeded = match action.as_str() {
        "turn" => {
            for _ in 0..30 {
                goals.record_turn(2).unwrap();
            }
            true
        }
        "retry" => goals.record_retry().is_ok(),
        "start" => goals.start("race winner", Budget::default(), None).is_ok(),
        "stop" => goals.stop("requested stop").is_ok(),
        _ => panic!("unknown action"),
    };
    barrier.write_all(&[u8::from(succeeded)]).unwrap();
}

fn race(root: &Path, actions: &[&str]) -> Vec<bool> {
    let socket = root.join("barrier");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut children: Vec<_> = actions.iter().map(|action| launch(root, action)).collect();
    let mut streams: Vec<_> = (0..children.len())
        .map(|_| {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let mut ready = [0];
            stream.read_exact(&mut ready).unwrap();
            assert_eq!(ready, *b"R");
            stream
        })
        .collect();
    for stream in &mut streams {
        stream.write_all(b"G").unwrap();
    }
    let results = streams
        .iter_mut()
        .map(|stream| {
            let mut result = [0];
            stream.read_exact(&mut result).unwrap();
            result[0] == 1
        })
        .collect();
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    drop(listener);
    std::fs::remove_file(socket).unwrap();
    results
}

#[test]
fn concurrent_processes_preserve_counters_and_legal_transitions() {
    let root = tempfile::tempdir().unwrap();
    let goals = Goals::new(root.path().into());
    goals
        .start(
            "count mutations",
            Budget {
                max_retries: 3,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert!(
        race(root.path(), &["turn", "turn", "retry"])
            .iter()
            .all(|ok| *ok)
    );
    let goal = goals.load().unwrap().unwrap();
    assert_eq!((goal.turns, goal.tokens, goal.retries), (60, 120, 1));
    goals.clear().unwrap();
    assert_eq!(
        race(root.path(), &["start", "start"])
            .iter()
            .filter(|ok| **ok)
            .count(),
        1
    );
    let original = goals.load().unwrap().unwrap().id;
    let results = race(root.path(), &["start", "stop"]);
    assert!(results.iter().any(|ok| *ok));
    let after = goals.load().unwrap().unwrap();
    match after.status {
        Status::Stopped => assert_eq!(after.id, original),
        Status::Active => assert_ne!(after.id, original),
        other => panic!("illegal race result: {other:?}"),
    }
}

#[test]
fn terminated_lock_owner_leaves_a_readable_record_and_a_subsequent_writer() {
    let root = tempfile::tempdir().unwrap();
    let goals = Goals::new(root.path().into());
    goals
        .start("survive termination", Budget::default(), None)
        .unwrap();
    let previous = std::fs::read(goals.path()).unwrap();
    let listener = UnixListener::bind(root.path().join("barrier")).unwrap();
    let mut child = launch(root.path(), "hold-lock");
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut ready = [0];
    stream.read_exact(&mut ready).unwrap();
    assert_eq!(ready, *b"L");
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(std::fs::read(goals.path()).unwrap(), previous);
    assert_eq!(goals.record_turn(2).unwrap().turns, 1);
}

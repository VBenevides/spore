use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{application::Application, config::Config, sessions::Session};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

fn workspace(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn state_dir(root: &Path) -> PathBuf {
    let path = root.join("state");
    std::fs::create_dir(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn config(workspace: PathBuf, state: PathBuf) -> Config {
    Config {
        workspace,
        state_dir: state,
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    }
}

fn private_file(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn set_modified(path: &Path, modified: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
}

fn sessions_dir(state: &Path) -> PathBuf {
    let path = state.join("sessions");
    std::fs::create_dir_all(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn write_journal(
    directory: &Path,
    id: &str,
    workspace: &Path,
    records: &[serde_json::Value],
    age_seconds: u64,
) -> PathBuf {
    let path = directory.join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    for record in records {
        session.append(record.clone()).unwrap();
    }
    drop(session);
    set_modified(&path, SystemTime::now() - Duration::from_secs(age_seconds));
    path
}

fn write_session(
    state: &Path,
    id: &str,
    workspace: &Path,
    records: &[serde_json::Value],
    age_seconds: u64,
) -> PathBuf {
    write_journal(&sessions_dir(state), id, workspace, records, age_seconds)
}

fn write_legacy_session(
    state: &Path,
    id: &str,
    workspace: &Path,
    records: &[serde_json::Value],
    age_seconds: u64,
) -> PathBuf {
    write_journal(state, id, workspace, records, age_seconds)
}

fn user_message(text: &str) -> serde_json::Value {
    json!({"type":"message","message":{"role":"user","text":text}})
}

async fn open(config: Config, resume: Option<&str>) -> Application {
    Application::open(config, std::env::current_exe().unwrap(), resume)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_detached_agent_never_auto_resumes_the_session_it_would_share() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    write_session(
        &state,
        "running",
        &work,
        &[user_message("primary prompt")],
        5,
    );
    let config = Config {
        auto_resume: true,
        ..config(work, state)
    };

    // A plain open honours auto_resume: this is the session a side agent must not
    // attach to while its primary agent is writing it.
    let mut primary = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert_eq!(primary.snapshot()["session"], "running");
    primary.shutdown().await.unwrap();

    let mut side = Application::open_detached(config, std::env::current_exe().unwrap())
        .await
        .unwrap();
    let session = side.snapshot()["session"].as_str().unwrap().to_owned();
    assert_ne!(session, "running", "the side agent owns a new session");
    assert_ne!(side.snapshot()["auto_resumed"], true);
    assert!(
        side.display_records().len() <= 1,
        "the new session is empty"
    );
    side.shutdown().await.unwrap();
}

#[tokio::test]
async fn auto_resume_picks_the_newest_message_session_for_the_current_workspace() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let other = workspace(root.path(), "other");
    let state = state_dir(root.path());
    write_session(
        &state,
        "message-new",
        &work,
        &[user_message("newest prompt")],
        20,
    );
    write_session(
        &state,
        "message-old",
        &work,
        &[user_message("old prompt")],
        60,
    );
    write_session(&state, "empty", &work, &[], 10);
    write_session(
        &state,
        "other",
        &other,
        &[user_message("other workspace")],
        1,
    );

    let mut app = open(
        Config {
            auto_resume: true,
            ..config(work, state)
        },
        None,
    )
    .await;
    assert_eq!(app.snapshot()["session"], "message-new");
    assert_eq!(app.snapshot()["auto_resumed"], true);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn auto_resume_finds_a_legacy_root_journal_without_moving_it() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let legacy = write_legacy_session(
        &state,
        "legacy",
        &work,
        &[user_message("legacy prompt")],
        20,
    );

    let mut app = open(
        Config {
            auto_resume: true,
            ..config(work, state.clone())
        },
        None,
    )
    .await;
    assert_eq!(app.snapshot()["session"], "legacy");
    assert_eq!(app.snapshot()["auto_resumed"], true);
    app.shutdown().await.unwrap();
    assert!(legacy.is_file());
    assert_eq!(legacy, state.join("legacy.jsonl"));
    assert!(!state.join("sessions").join("legacy.jsonl").exists());
}

#[tokio::test]
async fn explicit_resume_and_disabled_or_scripted_starts_do_not_auto_resume() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    write_session(
        &state,
        "message-new",
        &work,
        &[user_message("newest prompt")],
        20,
    );
    write_session(
        &state,
        "message-old",
        &work,
        &[user_message("old prompt")],
        60,
    );

    let mut explicit = open(
        Config {
            auto_resume: true,
            ..config(work.clone(), state.clone())
        },
        Some("message-old"),
    )
    .await;
    assert_eq!(explicit.snapshot()["session"], "message-old");
    assert_eq!(explicit.snapshot()["auto_resumed"], false);
    explicit.shutdown().await.unwrap();

    let mut disabled = open(config(work.clone(), state.clone()), None).await;
    assert_ne!(disabled.snapshot()["session"], "message-new");
    assert_ne!(disabled.snapshot()["session"], "message-old");
    assert_eq!(disabled.snapshot()["auto_resumed"], false);
    disabled.shutdown().await.unwrap();

    let script = root.path().join("script.json");
    std::fs::write(&script, b"[]").unwrap();
    let mut scripted = open(
        Config {
            auto_resume: true,
            script: Some(script),
            ..config(work, state)
        },
        None,
    )
    .await;
    assert_ne!(scripted.snapshot()["session"], "message-new");
    assert_eq!(scripted.snapshot()["auto_resumed"], false);
    scripted.shutdown().await.unwrap();
}

#[tokio::test]
async fn auto_resume_skips_invalid_permission_symlink_and_uncertain_candidates() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let valid = write_session(&state, "valid", &work, &[user_message("resume me")], 60);
    let alias = write_journal(
        root.path(),
        "alias-target",
        &work,
        &[user_message("symlink target")],
        1,
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&alias, state.join("alias.jsonl")).unwrap();
    write_session(
        &state,
        "bad-permissions",
        &work,
        &[user_message("private")],
        2,
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            sessions_dir(&state).join("bad-permissions.jsonl"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }
    private_file(&sessions_dir(&state).join("invalid.jsonl"), b"{not json}\n");
    set_modified(
        &sessions_dir(&state).join("invalid.jsonl"),
        SystemTime::now() - Duration::from_secs(3),
    );
    write_session(
        &state,
        "uncertain",
        &work,
        &[
            user_message("pending tool"),
            json!({"type":"tool_intent","id":"call-one","name":"bash"}),
        ],
        4,
    );
    assert!(valid.is_file());

    // Give the explicit auto-resume config to every start in this test.
    let mut app = open(
        Config {
            auto_resume: true,
            ..config(work.clone(), state.clone())
        },
        None,
    )
    .await;
    assert_eq!(app.snapshot()["session"], "valid");
    assert_eq!(app.snapshot()["auto_resumed"], true);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn auto_resume_inspects_at_most_twenty_newest_candidates() {
    for (empty_count, expected_resume) in [(20, false), (19, true)] {
        let root = tempfile::tempdir().unwrap();
        let work = workspace(root.path(), "work");
        let state = state_dir(root.path());
        write_session(
            &state,
            "message",
            &work,
            &[user_message("older prompt")],
            100,
        );
        for index in 0..empty_count {
            write_session(
                &state,
                &format!("empty-{index:02}"),
                &work,
                &[],
                index as u64 + 1,
            );
        }
        let mut app = open(
            Config {
                auto_resume: true,
                ..config(work, state)
            },
            None,
        )
        .await;
        assert_eq!(
            app.snapshot()["session"] == "message",
            expected_resume,
            "empty_count={empty_count}"
        );
        assert_eq!(app.snapshot()["auto_resumed"], expected_resume);
        app.shutdown().await.unwrap();
    }
}

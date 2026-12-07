use serde_json::json;
use spore_harness::{
    application::{Application, interaction::list_trash_at},
    config::Config,
    state,
    storage::{self, Policy},
    trash,
};
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

async fn open(root: &Path, workspace: &str) -> Application {
    let work = root.join(workspace);
    std::fs::create_dir_all(&work).unwrap();
    let script = root.join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![spore_models::scripted::Step {
            reply: spore_models::Reply {
                text: "saved answer".into(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap(),
    )
    .unwrap();
    Application::open(
        Config {
            workspace: work,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

async fn saved(app: &mut Application) -> String {
    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    app.prompt("keep this conversation", tx, CancellationToken::new())
        .await
        .unwrap();
    drain.await.unwrap();
    app.session_id().to_owned()
}

fn policy() -> Policy {
    Policy {
        session_hours: 1,
        archived_tool_bytes: 1,
    }
}

fn age_marker(app: &Application, id: &str, age: Duration) {
    let deleted = SystemTime::now()
        .checked_sub(age)
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        app.config
            .state_dir
            .join("trash")
            .join(format!("{id}.json")),
        serde_json::to_vec(&json!({"deleted_at":deleted})).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn delete_hides_from_resume_and_restore_preserves_history_without_switching() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let id = saved(&mut app).await;
    let path = state::session_path(&app.config.state_dir, &id);
    let before = std::fs::read(&path).unwrap();
    let images = app.config.sessions_dir().join(&id).join("images");
    std::fs::create_dir_all(&images).unwrap();
    std::fs::write(images.join("image.png"), b"image fixture").unwrap();
    app.delete_session().await.unwrap();
    let fresh = app.session_id().to_owned();
    // Ordinary retention and image pruning must not shorten the restore window.
    let old = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    for old_file in [&path, &images.join("image.png")] {
        std::fs::File::open(old_file)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
    }
    assert_eq!(
        spore_harness::attachments::prune_session_images(&app.config.sessions_dir()),
        0
    );
    assert_ne!(fresh, id);
    assert!(!app.list_sessions().unwrap().iter().any(|r| r["id"] == id));
    assert!(
        app.switch_session(Some(&id))
            .await
            .unwrap_err()
            .to_string()
            .contains("trash")
    );
    let rows = list_trash_at(&app.config).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], id);
    assert!(rows[0]["deleted_at"].as_u64().is_some());
    assert!(
        rows[0]["preview"]
            .as_str()
            .unwrap()
            .contains("keep this conversation")
    );
    let report = storage::clean(&app.config.state_dir, &policy(), Some(&fresh));
    assert_eq!(report.sessions_deleted, 0);
    assert!(images.join("image.png").exists());
    trash::restore(&app.config, &id).unwrap();
    assert_eq!(app.session_id(), fresh);
    assert!(list_trash_at(&app.config).unwrap().is_empty());
    assert!(app.list_sessions().unwrap().iter().any(|r| r["id"] == id));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let report = storage::clean(&app.config.state_dir, &policy(), Some(&fresh));
    assert_eq!(
        report.sessions_deleted, 0,
        "restore refreshes normal idle retention"
    );
    app.switch_session(Some(&id)).await.unwrap();
    assert!(
        app.snapshot()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["text"] == "keep this conversation")
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn trash_is_project_scoped_and_read_only_hosts_cannot_mutate_it() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "one").await;
    let id = saved(&mut app).await;
    app.delete_session().await.unwrap();
    let mut other = open(root.path(), "two").await;
    assert!(list_trash_at(&other.config).unwrap().is_empty());
    assert!(
        trash::restore(&other.config, &id)
            .unwrap_err()
            .to_string()
            .contains("workspace")
    );
    let mut read_only = app.config.clone();
    read_only.read_only_host = true;
    assert!(trash::restore(&read_only, &id).is_err());
    assert!(trash::restore(&app.config, "../escape").is_err());
    age_marker(&app, &id, Duration::from_secs(6 * 24 * 3600));
    trash::restore(&app.config, &id).unwrap();
    app.shutdown().await.unwrap();
    other.shutdown().await.unwrap();
}

#[tokio::test]
async fn expired_trash_is_unrestorable_and_purged_even_when_idle_cleanup_is_disabled() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let id = saved(&mut app).await;
    let owned = [
        app.config.sessions_dir().join(&id),
        app.config.state_dir.join("jobs").join(&id),
        state::shell_dir(&app.config.state_dir).join(&id),
    ];
    for path in &owned {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("payload"), b"fixture").unwrap();
    }
    app.delete_session().await.unwrap();
    age_marker(&app, &id, trash::RETENTION + Duration::from_secs(1));
    assert!(list_trash_at(&app.config).unwrap().is_empty());
    assert!(
        trash::restore(&app.config, &id)
            .unwrap_err()
            .to_string()
            .contains("expired")
    );
    let report = storage::clean(
        &app.config.state_dir,
        &Policy {
            session_hours: 0,
            archived_tool_bytes: 0,
        },
        Some(app.session_id()),
    );
    assert_eq!(report.sessions_deleted, 1);
    assert_eq!(report.errors, 0);
    assert!(!state::session_path(&app.config.state_dir, &id).exists());
    assert!(
        !app.config
            .state_dir
            .join("trash")
            .join(format!("{id}.json"))
            .exists()
    );
    assert!(owned.iter().all(|p| !p.exists()));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_idle_delete_trashes_only_the_named_session_and_keeps_the_active_one() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let target = saved(&mut app).await;
    // Switch to a second session so the first one is idle and not active.
    app.switch_session(None).await.unwrap();
    let active = app.session_id().to_owned();
    assert_ne!(active, target);
    trash::delete_idle(&app.config, &target).unwrap();
    assert_eq!(app.session_id(), active);
    assert!(
        list_trash_at(&app.config)
            .unwrap()
            .iter()
            .any(|r| r["id"] == target)
    );
    assert!(
        !app.list_sessions()
            .unwrap()
            .iter()
            .any(|r| r["id"] == target)
    );
    let tombstone = |id: &str| {
        app.config
            .state_dir
            .join("trash")
            .join(format!("{id}.json"))
            .exists()
    };
    // A read-only host, an unsafe id, and a foreign target must refuse.
    let mut read_only = app.config.clone();
    read_only.read_only_host = true;
    assert!(trash::delete_idle(&read_only, &active).is_err());
    assert!(trash::delete_idle(&app.config, "../escape").is_err());
    assert!(!tombstone(&active));
    // The active journal is untouched and still owned by this session.
    assert!(state::session_path(&app.config.state_dir, &active).is_file());
    assert_eq!(app.session_id(), active);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_idle_delete_refuses_a_session_whose_journal_is_locked() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let target = saved(&mut app).await;
    app.switch_session(None).await.unwrap();
    // Another writer owns the journal: no tombstone may appear.
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state::session_path(&app.config.state_dir, &target))
        .unwrap();
    holder.try_lock().unwrap();
    assert!(
        trash::delete_idle(&app.config, &target)
            .unwrap_err()
            .to_string()
            .contains("in use")
    );
    assert!(
        !app.config
            .state_dir
            .join("trash")
            .join(format!("{target}.json"))
            .exists()
    );
    drop(holder);
    trash::delete_idle(&app.config, &target).unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn deletion_rolls_back_if_the_fresh_session_cannot_be_opened() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path(), "work").await;
    let id = saved(&mut app).await;
    app.config.script = Some(root.path().join("missing-script"));
    assert!(app.delete_session().await.is_err());
    assert_eq!(app.session_id(), id);
    assert!(list_trash_at(&app.config).unwrap().is_empty());
    assert!(app.list_sessions().unwrap().iter().any(|r| r["id"] == id));
    app.shutdown().await.unwrap();
}

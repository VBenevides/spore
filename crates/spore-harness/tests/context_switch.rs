use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{application::Application, config::Config, sessions::Session, state};
use spore_models::Message;

fn config(root: &std::path::Path) -> Config {
    let config = Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
    config
}

fn journal(config: &Config, id: &str) -> std::path::PathBuf {
    let path = state::session_path(&config.state_dir, id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [&config.state_dir, path.parent().unwrap()] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let mut session = Session::open(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":config.workspace,"page_context_version":1}))
        .unwrap();
    for (role, text) in [
        ("user", "first question"),
        ("assistant", "first answer"),
        ("user", "second question"),
        ("assistant", "second answer"),
    ] {
        let message = if role == "user" {
            Message::user(text)
        } else {
            Message::assistant_text(text)
        };
        session
            .append(json!({"type":"message","message":serde_json::to_value(&message).unwrap()}))
            .unwrap();
    }
    path
}

#[tokio::test]
async fn a_model_switch_keeps_the_session_and_its_history() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let id = "switch-keeps-context";
    journal(&config, id);

    let mut app = Application::open(config, std::env::current_exe().unwrap(), Some(id))
        .await
        .unwrap();
    let before = app.snapshot();
    assert_eq!(before["session"], json!(id), "{before}");
    assert_eq!(before["history_entries"], json!(4), "{before}");

    app.select_model("opencode-go", "deepseek-v4.1-flash")
        .unwrap();

    let after = app.snapshot();
    assert_eq!(
        after["session"],
        json!(id),
        "a model switch must keep the session: {after}"
    );
    assert_eq!(
        after["history_entries"],
        json!(4),
        "a model switch must keep the history: {after}"
    );
}

#[tokio::test]
async fn a_reopened_session_restores_the_same_history() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let id = "reopen-keeps-context";
    journal(&config, id);

    let first = Application::open(config, std::env::current_exe().unwrap(), Some(id))
        .await
        .unwrap();
    assert_eq!(first.snapshot()["history_entries"], json!(4));
    let config = first.config.clone();
    drop(first);

    let second = Application::open(config, std::env::current_exe().unwrap(), Some(id))
        .await
        .unwrap();
    let snapshot = second.snapshot();
    assert_eq!(snapshot["session"], json!(id), "{snapshot}");
    assert_eq!(
        snapshot["history_entries"],
        json!(4),
        "a restart must restore the same history: {snapshot}"
    );
}

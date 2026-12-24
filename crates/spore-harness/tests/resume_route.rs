//! A resumed session follows the default routes unless the user pinned a model.
//! The journal records the route that was chosen when the session last ran. A
//! later edit to the default slots must not leave the session on a route that
//! no slot names.
use serde_json::Value;
use spore_harness::{
    application::Application,
    config::Config,
    default_models::{DefaultModel, DefaultModels},
    state::{credential_store, ensure_private_dir},
};
use spore_models::{ReasoningEffort, auth::Credential, http::Kind};
use std::path::Path;

fn route(provider: Kind, model: &str, thinking: ReasoningEffort) -> DefaultModel {
    DefaultModel {
        provider,
        model: model.into(),
        thinking: Some(thinking),
    }
}

/// Codex has no account, so the session starts on the secondary slot.
fn config(root: &Path, secondary: DefaultModel) -> Config {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        default_models: Some(DefaultModels {
            primary: Some(route(Kind::Codex, "gpt-6.1-sol", ReasoningEffort::High)),
            secondary: Some(secondary),
            ..Default::default()
        }),
        ..Default::default()
    };
    ensure_private_dir(&config.state_dir).unwrap();
    credential_store(&config.state_dir)
        .add_account("claude", Credential::api_key("fixture-key"), None)
        .unwrap();
    config
}

fn old_slot() -> DefaultModel {
    route(Kind::Claude, "claude-sonnet-5-5", ReasoningEffort::XHigh)
}

fn new_slot() -> DefaultModel {
    route(Kind::Claude, "claude-opus-5-5", ReasoningEffort::Medium)
}

fn edited(config: &Config) -> Config {
    let mut edited = config.clone();
    edited.default_models.as_mut().unwrap().secondary = Some(new_slot());
    edited
}

fn exe() -> std::path::PathBuf {
    std::env::current_exe().unwrap()
}

fn last_model_record(app: &Application) -> Value {
    app.display_records()
        .iter()
        .rev()
        .find(|record| record["type"] == "model")
        .cloned()
        .expect("the journal records a route")
}

#[tokio::test]
async fn resume_keeps_a_route_that_a_slot_still_names() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), old_slot());
    let mut app = Application::open(config.clone(), exe(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["model"], "claude-sonnet-5-5");
    let session = app.session_id().to_owned();
    app.shutdown().await.unwrap();
    drop(app);
    let mut resumed = Application::open(config, exe(), Some(&session))
        .await
        .unwrap();
    let snapshot = resumed.snapshot();
    assert_eq!(snapshot["model"], "claude-sonnet-5-5");
    assert_eq!(snapshot["reasoning_effort"], "xhigh");
    assert_eq!(snapshot["route_role"], "secondary");
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn resume_replaces_an_unpinned_route_that_no_slot_names_anymore() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), old_slot());
    let mut app = Application::open(config.clone(), exe(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["model"], "claude-sonnet-5-5");
    let session = app.session_id().to_owned();
    app.shutdown().await.unwrap();
    drop(app);

    // The user edits the secondary slot, then restarts into the same session.
    let mut resumed = Application::open(edited(&config), exe(), Some(&session))
        .await
        .unwrap();
    let snapshot = resumed.snapshot();
    assert_eq!(snapshot["session"], session.as_str());
    assert_eq!(snapshot["model"], "claude-opus-5-5");
    assert_eq!(snapshot["reasoning_effort"], "medium");
    assert_eq!(snapshot["route_role"], "secondary");
    assert!(resumed.config.pinned_model.is_none());
    let record = last_model_record(&resumed);
    assert_eq!(record["model"], "claude-opus-5-5");
    assert_eq!(record["pinned"], false);
    resumed.shutdown().await.unwrap();
    drop(resumed);

    // The change is in the journal, so the next resume needs no second move.
    let mut again = Application::open(edited(&config), exe(), Some(&session))
        .await
        .unwrap();
    assert_eq!(again.snapshot()["model"], "claude-opus-5-5");
    again.shutdown().await.unwrap();
}

#[tokio::test]
async fn resume_keeps_a_pinned_route_that_no_slot_names() {
    let root = tempfile::tempdir().unwrap();
    let config = edited(&config(root.path(), old_slot()));
    let mut app = Application::open(config.clone(), exe(), None)
        .await
        .unwrap();
    app.select_model("claude", "claude-sonnet-5-5").unwrap();
    let session = app.session_id().to_owned();
    app.shutdown().await.unwrap();
    drop(app);
    let mut resumed = Application::open(config, exe(), Some(&session))
        .await
        .unwrap();
    assert_eq!(resumed.snapshot()["model"], "claude-sonnet-5-5");
    assert_eq!(
        resumed.config.pinned_model.as_ref().unwrap().label(),
        "claude/claude-sonnet-5-5"
    );
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn switching_to_an_old_session_applies_the_current_slots() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), old_slot());
    let mut app = Application::open(config.clone(), exe(), None)
        .await
        .unwrap();
    let old = app.session_id().to_owned();
    assert_eq!(app.snapshot()["model"], "claude-sonnet-5-5");
    app.switch_session(None).await.unwrap();
    // A live edit never moves the session that is open.
    app.apply_model_route_settings(&edited(&config)).unwrap();
    assert_eq!(app.snapshot()["model"], "claude-sonnet-5-5");
    app.switch_session(Some(&old)).await.unwrap();
    let snapshot = app.snapshot();
    assert_eq!(snapshot["session"], old.as_str());
    assert_eq!(snapshot["model"], "claude-opus-5-5");
    assert_eq!(snapshot["reasoning_effort"], "medium");
    assert_eq!(last_model_record(&app)["pinned"], false);
    app.shutdown().await.unwrap();
}

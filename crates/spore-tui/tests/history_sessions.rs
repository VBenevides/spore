//! The composer browses the prompts of the open session only. A resume, a new
//! chat, or a branch must not leak prompts from another session into `Up`.

use spore_tui::{
    Editor,
    persistence::{FILE_NAME, MAX_HISTORY_SESSIONS, Persistence},
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn private_dir(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    fs::create_dir_all(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn setup() -> (TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let state = private_dir(root.path(), "state");
    let workspace = private_dir(root.path(), "workspace");
    (root, state, workspace)
}

#[test]
fn a_second_session_never_sees_the_prompts_of_the_first() {
    let (_root, state, workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    persistence.set_workspace(&workspace);
    assert!(persistence.set_session("SessionAAA"));
    persistence.remember("prompt from the first chat");
    persistence.save_draft("").unwrap();

    // The user resumes another session in the same TUI process.
    assert!(
        persistence.set_session("SessionBBB"),
        "the identity changed, so the editor reloads"
    );
    assert!(
        persistence.history().is_empty(),
        "a fresh session starts with no browsable prompt"
    );

    persistence.remember("prompt from the second chat");
    persistence.save_draft("").unwrap();

    assert!(persistence.set_session("SessionAAA"));
    assert_eq!(
        persistence.history(),
        ["prompt from the first chat".to_owned()]
    );
    assert!(persistence.set_session("SessionBBB"));
    assert_eq!(
        persistence.history(),
        ["prompt from the second chat".to_owned()]
    );
    assert!(!persistence.set_session("SessionBBB"), "no repeat reload");
}

#[test]
fn reloading_the_editor_drops_the_previous_session_history() {
    let root = tempfile::tempdir().unwrap();
    let state = private_dir(root.path(), "state");
    let mut persistence = Persistence::load_at(&state);
    persistence.set_session("SessionAAA");
    persistence.remember("prompt from the first chat");

    let mut editor = Editor::default();
    editor.load_history(persistence.history().to_vec());
    editor.previous();
    assert_eq!(editor.text(), "prompt from the first chat");

    // The identity changes and the caller reloads the editor.
    let history = persistence
        .set_session("SessionBBB")
        .then(|| persistence.history().to_vec())
        .expect("the selection changed");
    editor.load_history(history);
    editor.previous();
    assert_eq!(
        editor.text(),
        "",
        "Up on a new session shows no earlier prompt"
    );
}

#[test]
fn the_history_survives_a_restart_for_the_same_session() {
    let (_root, state, _workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    persistence.set_session("SessionAAA");
    persistence.remember("remembered prompt");
    persistence.save_draft("").unwrap();

    let mut reloaded = Persistence::load_at(&state);
    assert!(
        reloaded.history().is_empty(),
        "the session is selected after the first snapshot, not at load"
    );
    reloaded.set_session("SessionAAA");
    assert_eq!(reloaded.history(), ["remembered prompt".to_owned()]);
    assert_eq!(reloaded.session(), Some("SessionAAA"));
}

#[test]
fn an_old_flat_history_file_is_ignored_instead_of_mixing_sessions() {
    let (_root, state, _workspace) = setup();
    let path = state.join(FILE_NAME);
    fs::write(
        &path,
        br#"{"version":1,"history":["prompt from an unknown chat"],"drafts":{"\/work":"kept draft"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let mut persistence = Persistence::load_at(&state);
    persistence.set_session("SessionAAA");
    assert!(
        persistence.history().is_empty(),
        "a file without session keys cannot be attributed to a chat"
    );
    assert_eq!(
        persistence.set_workspace(Path::new("/work")).as_deref(),
        Some("kept draft"),
        "the workspace drafts survive the schema change"
    );
}

#[test]
fn the_stored_session_count_is_bounded() {
    let (root, state, _workspace) = setup();
    let mut persistence = Persistence::load_at(&state);
    for index in 0..MAX_HISTORY_SESSIONS + 4 {
        let session = format!("Session{index:03}");
        persistence.set_session(&session);
        persistence.remember(&format!("prompt {index}"));
        persistence.save_draft("").unwrap();
    }
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(state.join(FILE_NAME)).unwrap()).unwrap();
    let stored = document["history"].as_object().unwrap().len();
    assert!(
        stored <= MAX_HISTORY_SESSIONS,
        "kept {stored} sessions, limit {MAX_HISTORY_SESSIONS}"
    );
    assert!(
        !root.path().join("state").join(FILE_NAME).exists() || stored > 0,
        "the file keeps the sessions it wrote"
    );
}

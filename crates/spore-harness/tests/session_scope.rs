//! A stored per-session backend, and the profile it produces.
use spore_harness::session_scope;
use std::path::Path;

fn state() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn an_absent_file_means_no_override() {
    let state = state();
    assert_eq!(
        session_scope::read(state.path(), "Ab3dE9xZ"),
        session_scope::Scope::default()
    );
    assert_eq!(session_scope::backend(state.path(), "Ab3dE9xZ"), None);
}

#[test]
fn a_stored_backend_reads_back() {
    let state = state();
    session_scope::write(state.path(), "Ab3dE9xZ", Some("bubblewrap")).unwrap();
    assert_eq!(
        session_scope::backend(state.path(), "Ab3dE9xZ").as_deref(),
        Some("bubblewrap")
    );
    // Another session keeps the configured backend.
    assert_eq!(session_scope::backend(state.path(), "Qq1w2e3r"), None);
    let path = session_scope::path(state.path(), "Ab3dE9xZ").unwrap();
    assert!(path.starts_with(state.path().join("sessions")));
}

#[test]
fn the_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let state = state();
    session_scope::write(state.path(), "Ab3dE9xZ", Some("none")).unwrap();
    let path = session_scope::path(state.path(), "Ab3dE9xZ").unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "a stored choice is not world readable");
}

#[test]
fn reset_removes_the_file() {
    let state = state();
    session_scope::write(state.path(), "Ab3dE9xZ", Some("bubblewrap")).unwrap();
    session_scope::write(state.path(), "Ab3dE9xZ", None).unwrap();
    let path = session_scope::path(state.path(), "Ab3dE9xZ").unwrap();
    assert!(!path.exists());
    // A second reset is not an error.
    session_scope::write(state.path(), "Ab3dE9xZ", None).unwrap();
}

#[test]
fn an_unknown_backend_in_a_hand_written_file_is_ignored() {
    let state = state();
    let dir = state.path().join("sessions").join("Ab3dE9xZ");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("scope.json"), br#"{"backend":"yolo"}"#).unwrap();
    assert_eq!(session_scope::backend(state.path(), "Ab3dE9xZ"), None);
    // A damaged file is no override either.
    std::fs::write(dir.join("scope.json"), b"not json").unwrap();
    assert_eq!(session_scope::backend(state.path(), "Ab3dE9xZ"), None);
}

#[test]
fn an_identity_that_escapes_the_sessions_directory_is_refused() {
    let state = state();
    for bad in ["", "..", "../escape", "a/b", "a.b"] {
        assert!(
            session_scope::path(state.path(), bad).is_none(),
            "{bad:?} is refused"
        );
        assert_eq!(
            session_scope::backend(state.path(), bad),
            None,
            "{bad:?} reads as no override"
        );
        assert!(
            session_scope::write(state.path(), bad, Some("none")).is_err(),
            "{bad:?} cannot be written"
        );
    }
    assert!(!Path::new(&state.path().join("escape")).exists());
}

#[test]
fn every_valid_name_round_trips() {
    let state = state();
    for name in session_scope::BACKENDS {
        assert_eq!(session_scope::parse_backend(name), Some(name));
        session_scope::write(state.path(), "Ab3dE9xZ", Some(name)).unwrap();
        assert_eq!(
            session_scope::backend(state.path(), "Ab3dE9xZ").as_deref(),
            Some(name)
        );
    }
    assert_eq!(session_scope::parse_backend("yolo"), None);
}

//! The kept history view must equal a fresh read of the journal.
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::sessions::Session;
use spore_models::{ImagePart, Message};
use std::path::{Path, PathBuf};

const PNG: [u8; 9] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 1];

fn session(root: &Path) -> (PathBuf, Session) {
    let dir = root.join("sessions");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("view.jsonl");
    let session = Session::create_new(&path).unwrap();
    (path, session)
}

fn json_of(history: Vec<Message>) -> Value {
    serde_json::to_value(history).unwrap()
}

fn fresh(path: &Path) -> Value {
    json_of(Session::open_complete(path).unwrap().history().unwrap())
}

fn user(text: &str) -> Value {
    json!({"type":"message","message":{"role":"user","text":text}})
}

fn reply(text: &str) -> Value {
    json!({"type":"message","message":{"role":"assistant","text":text}})
}

fn call(id: &str) -> Value {
    json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":id,"name":"read","arguments":{}}]}})
}

fn outcome(id: &str) -> Value {
    json!({"type":"tool_outcome","id":id,"message":{"role":"tool","text":"ok","tool_call_id":id,"is_error":false}})
}

/// Append each record and compare the kept view with a fresh read every time.
fn append_and_compare(session: &mut Session, path: &Path, records: Vec<Value>) {
    for record in records {
        session.append(record.clone()).unwrap();
        // The live journal is locked, so compare against a copy.
        let copy = path.with_file_name("copy").join("view.jsonl");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(path, &copy).unwrap();
        assert_eq!(
            json_of(session.history().unwrap()),
            fresh(&copy),
            "{record}"
        );
    }
}

#[cfg(unix)]
#[test]
fn every_append_a_checkpoint_and_a_reopen_give_the_fresh_view() {
    let root = tempfile::tempdir().unwrap();
    let (path, mut session) = session(root.path());
    append_and_compare(
        &mut session,
        &path,
        vec![
            user("one"),
            json!({"type":"usage","usage":{"input_tokens":1,"output_tokens":1}}),
            call("a"),
            json!({"type":"tool_intent","id":"a","name":"read"}),
            outcome("a"),
            reply("first"),
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":5,"status":"completed"}),
            user("two"),
            call("b"),
        ],
    );
    // The open call of an interrupted turn is closed in the view.
    assert_eq!(session.history().unwrap().last().unwrap().role, "tool");
    append_and_compare(
        &mut session,
        &path,
        vec![outcome("b"), reply("second"), user("three")],
    );
    let through = 8;
    let active_from = session.record_count();
    append_and_compare(
        &mut session,
        &path,
        vec![
            json!({"type":"context_checkpoint","through":through,"active_from":active_from,"summary":"earlier work"}),
            reply("third"),
        ],
    );
    let before = json_of(session.history().unwrap());
    assert_eq!(before[0]["text"], "earlier work");
    drop(session);
    let reopened = Session::open_active(&path).unwrap();
    assert_eq!(json_of(reopened.history().unwrap()), before);
}

#[cfg(unix)]
#[test]
fn an_invalid_record_after_a_kept_view_fails_like_a_fresh_read() {
    let root = tempfile::tempdir().unwrap();
    let (_path, mut session) = session(root.path());
    session.append(user("one")).unwrap();
    session.history().unwrap();
    session
        .append(
            json!({"type":"interaction_timing","prompt_id":99,"elapsed_ms":1,"status":"completed"}),
        )
        .unwrap();
    assert_eq!(
        session.history().unwrap_err().to_string(),
        "invalid or duplicate interaction timing"
    );
}

#[cfg(unix)]
#[test]
fn a_missing_or_replaced_attachment_is_not_served_from_the_cache() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let (path, mut session) = session(root.path());
    let images = path.with_file_name("view").join("images");
    std::fs::create_dir_all(&images).unwrap();
    for directory in [images.parent().unwrap(), &images] {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let file = images.join("a.png");
    std::fs::write(&file, PNG).unwrap();
    let mut message = Message::user("look");
    message
        .images
        .push(ImagePart::new("image/png", &PNG, Some("spore-session://view/a.png")).unwrap());
    session
        .append(json!({"type":"message","message":message}))
        .unwrap();
    let first = session.history().unwrap()[0].images[0].data.clone();
    assert_eq!(session.history().unwrap()[0].images[0].data, first);
    let mut replaced = PNG.to_vec();
    replaced.push(2);
    std::fs::write(&file, replaced).unwrap();
    assert_ne!(session.history().unwrap()[0].images[0].data, first);
    // A missing file removes the image, as a fresh read does.
    std::fs::remove_file(&file).unwrap();
    assert!(session.history().unwrap()[0].images.is_empty());
}

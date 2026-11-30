use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{branching, pages, sessions::Session};
fn source(root: &std::path::Path) -> Session {
    std::fs::create_dir(root.join("work")).unwrap();
    let mut session = Session::create_new(&root.join("source.jsonl")).unwrap();
    for record in [
        json!({"type":"session","workspace":root.join("work"),"page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"old"}}),
        json!({"type":"message","message":{"role":"assistant","text":"old answer"}}),
        json!({"type":"interaction_timing","prompt_id":2,"elapsed_ms":1,"status":"completed"}),
        json!({"type":"message","message":{"role":"user","text":"new"}}),
        json!({"type":"context_checkpoint","through":2,"active_from":5,"summary":"Retain constraints"}),
        json!({"type":"message","message":{"role":"assistant","text":"new answer"}}),
        json!({"type":"interaction_timing","prompt_id":5,"elapsed_ms":2,"status":"completed"}),
        json!({"type":"page_favorite","prompt_id":2,"favorite":true}),
    ] {
        session.append(record).unwrap();
    }
    session
}
#[test]
fn branch_preserves_archive_identity_history_and_source_bytes_without_execution() {
    let root = tempfile::tempdir().unwrap();
    let session = source(root.path());
    let records = session.records().to_vec();
    let expected = session.history().unwrap();
    let pages = pages::index(&records);
    let count = records.len() as u64;
    assert!(branching::create(root.path(), "source", count).is_err());
    drop(session);
    let before = std::fs::read(root.path().join("source.jsonl")).unwrap();
    assert!(branching::create(root.path(), "source", count + 1).is_err());
    let id = branching::create(root.path(), "source", count).unwrap();
    assert_ne!(id, "source");
    let path = spore_harness::state::sessions_dir(root.path()).join(format!("{id}.jsonl"));
    assert!(!root.path().join(format!("{id}.jsonl")).exists());
    let branch = Session::open_complete(&path).unwrap();
    assert_eq!(branch.history().unwrap(), expected);
    assert_eq!(pages::index(branch.records()), pages);
    assert_eq!(&branch.records()[1..records.len()], &records[1..]);
    assert_eq!(
        branch.records()[0]["branch_lineage"][0]["session"],
        "source"
    );
    assert_eq!(
        std::fs::read(root.path().join("source.jsonl")).unwrap(),
        before
    );
    drop(branch);
    let mut branch = Session::open_complete(&path).unwrap();
    branch
        .append(json!({"type":"message","message":{"role":"user","text":"independent"}}))
        .unwrap();
    assert!(
        branch
            .history()
            .unwrap()
            .last()
            .unwrap()
            .text
            .contains("independent")
    );
    assert_eq!(
        std::fs::read(root.path().join("source.jsonl")).unwrap(),
        before
    );
}
#[tokio::test]
async fn branch_resumes_through_normal_application_startup() {
    use spore_harness::{application::Application, config::Config};
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let session = source(root.path());
    let count = session.records().len() as u64;
    drop(session);
    let id = branching::create(root.path(), "source", count).unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().into(),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), Some(&id))
        .await
        .unwrap();
    assert_eq!(app.snapshot()["session"], id);
    assert_eq!(app.snapshot()["page_count"], 2);
    app.shutdown().await.unwrap();
}

#[test]
fn page_branch_copies_only_the_completed_prefix_and_keeps_the_source() {
    let root = tempfile::tempdir().unwrap();
    let session = source(root.path());
    let records = session.records().to_vec();
    assert_eq!(session.records(), records.as_slice());
    drop(session);
    let before = std::fs::read(root.path().join("source.jsonl")).unwrap();
    let fork = branching::create_page(
        root.path(),
        "source",
        1,
        records.len() as u64,
        Some("first"),
    )
    .unwrap();
    assert_eq!(fork.page, 1);
    assert_eq!(fork.prompt_id, 2);
    assert_eq!(fork.records, 4);
    assert_eq!(fork.label.as_deref(), Some("first"));
    let branch = Session::open_complete(
        &spore_harness::state::sessions_dir(root.path()).join(format!("{}.jsonl", fork.session)),
    )
    .unwrap();
    assert_eq!(branch.records().len(), 5);
    assert_eq!(&branch.records()[1..4], &records[1..4]);
    assert_eq!(branch.records()[4]["type"], "branch_ready");
    assert_eq!(pages::index(branch.records()).len(), 1);
    assert_eq!(pages::index(branch.records())[0].prompt_id, 2);
    assert!(!pages::index(branch.records())[0].favorite);
    assert!(
        branch
            .history()
            .unwrap()
            .last()
            .unwrap()
            .text
            .contains("old answer")
    );
    assert_eq!(
        std::fs::read(root.path().join("source.jsonl")).unwrap(),
        before
    );
}

#[test]
fn page_branches_fail_closed_on_stale_or_incomplete_boundaries() {
    let root = tempfile::tempdir().unwrap();
    let session = source(root.path());
    let count = session.records().len() as u64;
    assert!(branching::create_page(root.path(), "source", 3, count, None).is_err());
    assert!(branching::create_page(root.path(), "source", 0, count, None).is_err());
    assert!(branching::create_page(root.path(), "source", 1, count + 1, None).is_err());
    assert!(branching::create_page(root.path(), "source", 2, count, Some("bad/name")).is_err());
    drop(session);
    let mut session = Session::open_complete(&root.path().join("source.jsonl")).unwrap();
    session
        .append(json!({"type":"message","message":{"role":"user","text":"open"}}))
        .unwrap();
    let count = session.records().len() as u64;
    drop(session);
    assert!(branching::create_page(root.path(), "source", 3, count, None).is_err());
}

#[test]
fn session_tree_is_bounded_sanitized_and_links_page_branches() {
    let root = tempfile::tempdir().unwrap();
    let session = source(root.path());
    let records = session.records().to_vec();
    drop(session);
    let fork = branching::create_page(
        root.path(),
        "source",
        1,
        records.len() as u64,
        Some("first"),
    )
    .unwrap();
    let tree = branching::tree(root.path(), "source", &records, false).unwrap();
    assert_eq!(tree["current"], "source");
    assert_eq!(tree["root"], "source");
    assert_eq!(tree["pages"].as_array().unwrap().len(), 2);
    assert_eq!(tree["pages"][0]["page"], 1);
    assert_eq!(tree["pages"][0]["prompt_id"], 2);
    assert_eq!(tree["pages"][0]["favorite"], true);
    assert_eq!(tree["pages"][1]["favorite"], false);
    let branches = tree["branches"].as_array().unwrap();
    assert_eq!(branches.len(), 2);
    let branch = branches
        .iter()
        .find(|branch| branch["session"] == fork.session)
        .unwrap();
    assert_eq!(branch["label"], "first");
    assert_eq!(branch["pages"], 1);
    assert_eq!(branch["parent"], "source");
    assert!(branch["created"].as_u64().is_some());
    assert_eq!(branch["status"], "saved");
    let text = tree.to_string();
    assert!(!text.contains(root.path().to_str().unwrap()));
    assert!(tree["pages"][0]["preview"].as_str().unwrap().len() <= 80);
}

#[test]
fn partial_sources_incomplete_effects_and_partial_branch_copies_are_rejected() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let mut session = source(root.path());
    session
        .append(json!({"type":"tool_intent","id":"uncertain","name":"write"}))
        .unwrap();
    let count = session.records().len() as u64;
    drop(session);
    assert!(branching::create(root.path(), "source", count).is_err());
    let root = tempfile::tempdir().unwrap();
    let session = source(root.path());
    let count = session.records().len() as u64;
    drop(session);
    let id = branching::create(root.path(), "source", count).unwrap();
    let path = spore_harness::state::sessions_dir(root.path()).join(format!("{id}.jsonl"));
    let bytes = std::fs::read(&path).unwrap();
    let cut = bytes[..bytes.len() - 1]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .unwrap()
        + 1;
    std::fs::write(&path, &bytes[..cut]).unwrap();
    assert!(Session::open_complete(&path).unwrap().history().is_err());
    let source = root.path().join("source.jsonl");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&source)
        .unwrap()
        .write_all(b"partial")
        .unwrap();
    let before = std::fs::read(&source).unwrap();
    assert!(branching::create(root.path(), "source", count).is_err());
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

#[test]
fn detached_pages_are_rejected_and_following_btw_text_stays_out_of_branches() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("work")).unwrap();
    let mut session = Session::create_new(&root.path().join("source.jsonl")).unwrap();
    for record in [
        json!({"type":"session","workspace":root.path().join("work"),"page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"old"}}),
        json!({"type":"message","message":{"role":"assistant","text":"old answer"}}),
        json!({"type":"interaction_timing","prompt_id":2,"elapsed_ms":1,"status":"completed"}),
        json!({"type":"btw_message","prompt":"side question","reply":"side answer"}),
        json!({"type":"message","message":{"role":"user","text":"new"}}),
        json!({"type":"message","message":{"role":"assistant","text":"new answer"}}),
        json!({"type":"interaction_timing","prompt_id":6,"elapsed_ms":2,"status":"completed"}),
    ] {
        session.append(record).unwrap();
    }
    let count = session.records().len() as u64;
    drop(session);
    let fork = branching::create_page(root.path(), "source", 1, count, None).unwrap();
    assert_eq!(fork.records, 4);
    let branch = Session::open_complete(
        &spore_harness::state::sessions_dir(root.path()).join(format!("{}.jsonl", fork.session)),
    )
    .unwrap();
    assert!(
        branch
            .records()
            .iter()
            .all(|record| record["type"] != "btw_message")
    );
    assert_eq!(pages::index(branch.records()).len(), 1);
    assert!(
        !branch
            .history()
            .unwrap()
            .iter()
            .any(|message| message.text.contains("side"))
    );
    let error = branching::create_page(root.path(), "source", 2, count, None).unwrap_err();
    assert!(error.to_string().contains("detached"));
}

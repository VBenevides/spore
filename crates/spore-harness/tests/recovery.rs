use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{
    pages,
    recovery::{self, Decision},
    sessions::Session,
};
use spore_models::{Message, Reply, ToolCall};

fn incomplete(path: &std::path::Path) -> Session {
    let mut session = Session::create_new(path).unwrap();
    session
        .append(json!({"type":"session","page_context_version":1}))
        .unwrap();
    session
        .append(json!({"type":"message","message":Message::user("work")}))
        .unwrap();
    let reply = Reply {
        text: "working".into(),
        tool_calls: vec![
            ToolCall {
                id: "one".into(),
                name: "write".into(),
                arguments: json!({"path":"effect","content":"created"}),
            },
            ToolCall {
                id: "two".into(),
                name: "bash".into(),
                arguments: json!({"command":"touch other"}),
            },
        ],
        ..Default::default()
    };
    session
        .append(json!({"type":"message","message":Message::assistant(&reply)}))
        .unwrap();
    session.append(json!({"type":"tool_intent","id":"one","name":"write","arguments":{"path":"effect","content":"created"}})).unwrap();
    session
}
#[test]
fn explicit_inspection_and_reconciliation_never_replay_or_rewrite_original_records() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let mut session = incomplete(&path);
    let before = session.records().to_vec();
    let inspection = recovery::inspect(session.records()).unwrap();
    assert_eq!(inspection.len(), 2);
    assert!(
        inspection
            .iter()
            .find(|call| call.tool_id == "one")
            .unwrap()
            .intent_saved
    );
    assert!(
        !inspection
            .iter()
            .find(|call| call.tool_id == "two")
            .unwrap()
            .intent_saved
    );
    assert!(
        !serde_json::to_string(&inspection)
            .unwrap()
            .contains("created")
    );
    let closed = session.history().unwrap();
    let unanswered: Vec<_> = closed
        .iter()
        .filter(|message| message.role == "tool")
        .collect();
    assert_eq!(unanswered.len(), 2);
    assert!(unanswered.iter().all(|message| message.is_error));
    recovery::reconcile(
        &mut session,
        2,
        "one",
        Decision::Completed,
        "Inspected effect file and confirmed content",
    )
    .unwrap();
    let restored = session.history().unwrap();
    let tool: Vec<_> = restored
        .iter()
        .filter(|message| message.role == "tool")
        .collect();
    assert_eq!(tool.len(), 2);
    assert_eq!(tool[0].tool_call_id.as_deref(), Some("one"));
    assert!(!tool[0].is_error);
    assert_eq!(tool[1].tool_call_id.as_deref(), Some("two"));
    assert!(tool[1].is_error);
    let count = session.records().len();
    recovery::reconcile(
        &mut session,
        2,
        "one",
        Decision::Completed,
        "Inspected effect file and confirmed content",
    )
    .unwrap();
    assert_eq!(session.records().len(), count);
    assert!(
        recovery::reconcile(
            &mut session,
            2,
            "one",
            Decision::NotRun,
            "Different decision"
        )
        .is_err()
    );
    recovery::reconcile(
        &mut session,
        2,
        "two",
        Decision::NotRun,
        "No intent was stored and no process was started",
    )
    .unwrap();
    assert!(recovery::inspect(session.records()).unwrap().is_empty());
    let messages = session.history().unwrap();
    assert_eq!(messages.len(), 4);
    assert!(messages[2].text.contains("user-supplied"));
    assert!(messages[3].text.contains("reported not run"));
    assert_eq!(&session.records()[..before.len()], before.as_slice());
    assert!(!root.path().join("effect").exists());
    assert!(!root.path().join("other").exists());
    drop(session);
    let restored = Session::open(&path).unwrap();
    assert_eq!(restored.history().unwrap(), messages);
}

#[test]
fn forged_cross_prompt_empty_and_duplicate_reconciliation_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let mut session = incomplete(&root.path().join("session.jsonl"));
    for (prompt, tool, evidence) in [
        (99, "one", "Reviewed"),
        (2, "missing", "Reviewed"),
        (2, "one", ""),
        (2, "one", " "),
    ] {
        assert!(
            recovery::reconcile(&mut session, prompt, tool, Decision::Completed, evidence).is_err()
        );
    }
    let valid = json!({"type":"tool_reconciliation","prompt_id":2,"tool_id":"one","decision":"completed","evidence":"Reviewed effects"});
    let mut records = session.records().to_vec();
    let mut forged = valid.clone();
    forged["grant"] = json!("session");
    records.push(forged);
    assert!(pages::restore(&records).is_err());
    let mut records = session.records().to_vec();
    records.extend([valid.clone(), valid]);
    assert!(pages::restore(&records).is_err());
    assert_eq!(session.records().len(), 4);
}

#[test]
fn locking_missing_files_and_evidence_bounds_fail_without_side_effects() {
    let root = tempfile::tempdir().unwrap();
    assert!(recovery::open(root.path(), "missing").is_err());
    assert!(!root.path().join("missing.jsonl").exists());
    assert!(recovery::path(root.path(), "../escape").is_err());
    let path = root.path().join("session.jsonl");
    let session = incomplete(&path);
    assert!(recovery::open(root.path(), "session").is_err());
    drop(session);
    let evidence = root.path().join("evidence.txt");
    std::fs::write(&evidence, "Inspected workspace").unwrap();
    assert_eq!(
        recovery::read_evidence(&evidence).unwrap(),
        "Inspected workspace"
    );
    std::fs::write(&evidence, "x".repeat(2001)).unwrap();
    assert!(recovery::read_evidence(&evidence).is_err());
    assert!(recovery::read_evidence(root.path()).is_err());
    #[cfg(unix)]
    {
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&evidence, &link).unwrap();
        assert!(recovery::read_evidence(&link).is_err());
    }
}

#[test]
fn malformed_legacy_intents_are_visible_but_not_guessed_into_valid_tool_results() {
    let root = tempfile::tempdir().unwrap();
    let mut session = Session::create_new(&root.path().join("session.jsonl")).unwrap();
    session
        .append(json!({"type":"tool_intent","id":"orphan","name":"bash"}))
        .unwrap();
    let inspected = recovery::inspect(session.records()).unwrap();
    assert_eq!(inspected.len(), 1);
    assert!(!inspected[0].proposal_saved);
    assert!(
        recovery::reconcile(
            &mut session,
            0,
            "orphan",
            Decision::Completed,
            "Unknown original prompt"
        )
        .is_err()
    );
    // The orphan intent is not guessed into a tool result, so restore adds none.
    assert!(session.history().unwrap().is_empty());
}

fn denied_call(path: &std::path::Path, intent: bool, outcome: bool) -> Session {
    let mut session = Session::create_new(path).unwrap();
    session
        .append(json!({"type":"session","page_context_version":1}))
        .unwrap();
    session
        .append(json!({"type":"message","message":Message::user("work")}))
        .unwrap();
    let reply = Reply {
        text: "working".into(),
        tool_calls: vec![ToolCall {
            id: "denied".into(),
            name: "bash".into(),
            arguments: json!({"command":"rm -rf /"}),
        }],
        ..Default::default()
    };
    session
        .append(json!({"type":"message","message":Message::assistant(&reply)}))
        .unwrap();
    if intent {
        session
            .append(json!({"type":"tool_intent","id":"denied","name":"bash"}))
            .unwrap();
    }
    if outcome {
        session
            .append(json!({
                "type":"tool_outcome",
                "id":"denied",
                "message":Message::tool("denied", "tool call not executed: denied", true),
            }))
            .unwrap();
    }
    session
}

#[test]
fn denied_preflight_outcome_is_a_complete_tool_result_on_resume() {
    let root = tempfile::tempdir().unwrap();
    let session = denied_call(&root.path().join("session.jsonl"), false, true);
    let messages = session.history().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].role, "tool");
    assert_eq!(messages[2].tool_call_id.as_deref(), Some("denied"));
    assert!(messages[2].is_error);
    assert_eq!(messages[2].text, "tool call not executed: denied");
}

#[test]
fn intent_without_outcome_is_closed_as_an_interrupted_result() {
    let root = tempfile::tempdir().unwrap();
    let session = denied_call(&root.path().join("session.jsonl"), true, false);
    assert!(session.require_complete_calls().is_err());
    let messages = session.history().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].role, "tool");
    assert_eq!(messages[2].tool_call_id.as_deref(), Some("denied"));
    assert!(messages[2].is_error);
    assert!(messages[2].text.contains("did not complete"));
    assert!(session.require_complete_calls().is_err());
}

use serde_json::{Value, json};
use spore_protocol::*;

#[test]
fn invalid_frames_and_unknown_versions_are_rejected() {
    assert!(decode_request(b"not json").is_err());
    assert!(decode_request(br#"{"jsonrpc":"1.0","id":"1","method":"state"}"#).is_err());
    assert!(decode_request(&vec![b' '; 1_048_577]).is_err());
    let request = decode_request(br#"{"jsonrpc":"2.0","id":"1","method":"state"}"#).unwrap();
    assert_eq!(request.id, "1");
}

#[test]
fn requests_above_one_mib_keep_their_complete_unicode_payload() {
    let text = "ação 🦀\n\"quoted\"\\".repeat(100_000);
    let bytes = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": "large", "method": "prompt", "params": {"text": text}
    }))
    .unwrap();
    assert!(bytes.len() > 1_048_576);
    let request = decode_request(&bytes).unwrap();
    assert_eq!(request.id, "large");
    match request.command {
        Command::Prompt { text: actual, .. } => assert_eq!(actual, text),
        _ => panic!("expected prompt"),
    }
}

#[test]
fn approval_request_keeps_unknown_fields_and_defaults() {
    let request: ApprovalRequest = serde_json::from_value(json!({
        "session": "s",
        "id": "i",
        "name": "write",
        "arguments": {"path": "p"},
        "risk": "low",
        "reasons": ["r"],
        "operations": ["o"],
        "generation": 3,
        "new_field": true
    }))
    .unwrap();
    assert_eq!(request.session, "s");
    assert_eq!(request.arguments["path"], "p");
    assert_eq!(request.extra["generation"], 3);
    assert_eq!(request.extra["new_field"], true);
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["generation"], 3);
}

#[test]
fn initialize_rejects_a_mismatched_version() {
    let frame = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "initialize",
        "params": {"version": VERSION + 1}
    })
    .to_string();
    let error = decode_request(frame.as_bytes()).unwrap_err();
    assert!(
        error.to_string().contains("unsupported protocol version"),
        "{error}"
    );
}

#[test]
fn duplicate_request_ids_are_not_executable_again() {
    let mut ids = RequestIds::new(2);
    assert!(ids.reserve("a").is_ok());
    assert!(ids.reserve("a").is_err());
    assert!(ids.reserve("b").is_ok());
    assert!(ids.reserve("c").is_err());
}

#[test]
fn usage_events_accept_legacy_payloads_and_preserve_cache_tokens() {
    let legacy: Event = serde_json::from_value(json!({
        "sequence": 1,
        "turn_id": "turn",
        "event": "usage",
        "data": {"input_tokens": 5, "output_tokens": 2}
    }))
    .unwrap();
    match legacy.kind {
        EventKind::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
        } => {
            assert_eq!((input_tokens, output_tokens), (5, 2));
            assert_eq!((cache_read_tokens, cache_write_tokens), (0, 0));
        }
        _ => panic!("expected usage event"),
    }
    let encoded = serde_json::to_value(Event {
        sequence: 2,
        turn_id: None,
        kind: EventKind::Usage {
            input_tokens: 10,
            output_tokens: 3,
            cache_read_tokens: 4,
            cache_write_tokens: 1,
        },
    })
    .unwrap();
    assert_eq!(encoded["data"]["cache_read_tokens"], 4);
    assert_eq!(encoded["data"]["cache_write_tokens"], 1);
}

#[test]
fn final_text_replaces_deltas_instead_of_appending_them() {
    let mut transcript = Transcript::default();
    transcript.delta("turn", "hel");
    transcript.delta("turn", "lo");
    transcript.finish("turn", "hello");
    assert_eq!(transcript.text("turn"), Some("hello"));
    transcript.delta("turn", "stale");
    assert_eq!(transcript.text("turn"), Some("hello"));
}

#[test]
fn the_storage_cleanup_command_round_trips() {
    let request =
        decode_request(br#"{"jsonrpc":"2.0","id":"clean","method":"clean_storage"}"#).unwrap();
    assert!(matches!(request.command, Command::CleanStorage));
}

#[test]
fn job_and_agent_listing_commands_round_trip_and_reject_bad_identities() {
    let all_jobs =
        decode_request(br#"{"jsonrpc":"2.0","id":"jobs","method":"list_jobs","params":{}}"#)
            .unwrap();
    assert!(matches!(
        all_jobs.command,
        Command::ListJobs { session: None }
    ));
    let one_job = decode_request(
        br#"{"jsonrpc":"2.0","id":"jobs","method":"list_jobs","params":{"session":"session-one"}}"#,
    )
    .unwrap();
    match one_job.command {
        Command::ListJobs { session } => assert_eq!(session.as_deref(), Some("session-one")),
        _ => panic!("expected list_jobs"),
    }
    let agents = decode_request(
        br#"{"jsonrpc":"2.0","id":"agents","method":"list_agents","params":{"session":"session-one"}}"#,
    )
    .unwrap();
    assert!(matches!(
        agents.command,
        Command::ListAgents { session: Some(session) } if session == "session-one"
    ));
    let detail = decode_request(
        br#"{"jsonrpc":"2.0","id":"detail","method":"agent_detail","params":{"session":"session-one","agent":"agent-0123456789abcdef"}}"#,
    )
    .unwrap();
    assert!(matches!(
        detail.command,
        Command::AgentDetail { session, agent }
            if session == "session-one" && agent == "agent-0123456789abcdef"
    ));
    for frame in [
        br#"{"jsonrpc":"2.0","id":"bad","method":"list_jobs","params":{"session":"../escape"}}"#.as_slice(),
        br#"{"jsonrpc":"2.0","id":"bad","method":"list_agents","params":{"session":""}}"#.as_slice(),
        br#"{"jsonrpc":"2.0","id":"bad","method":"agent_detail","params":{"session":"session-one","agent":"../escape"}}"#.as_slice(),
        br#"{"jsonrpc":"2.0","id":"bad","method":"agent_detail","params":{"session":"session/one","agent":"agent-one"}}"#.as_slice(),
    ] {
        assert!(decode_request(frame).is_err());
    }
    let encoded = serde_json::to_value(Command::ListJobs {
        session: Some("session-one".into()),
    })
    .unwrap();
    assert_eq!(encoded["method"], "list_jobs");
    assert_eq!(encoded["params"]["session"], "session-one");
}

#[test]
fn btw_command_accepts_bounded_questions_and_rejects_invalid_text() {
    let decoded = decode_request(
        br#"{"jsonrpc":"2.0","id":"btw","method":"btw","params":{"text":"What changed here?"}}"#,
    )
    .unwrap();
    assert!(matches!(
        decoded.command,
        Command::Btw { text, session: None } if text == "What changed here?"
    ));

    let continued = decode_request(
        br#"{"jsonrpc":"2.0","id":"btw","method":"btw","params":{"text":"And now?","session":"side-one"}}"#,
    )
    .unwrap();
    assert!(matches!(
        continued.command,
        Command::Btw { text, session: Some(session) }
            if text == "And now?" && session == "side-one"
    ));

    let boundary = decode_request(
        serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": "btw",
            "method": "btw",
            "params": {"text": "x".repeat(262_144)}
        }))
        .unwrap()
        .as_slice(),
    );
    assert!(boundary.is_ok());

    for text in [
        String::new(),
        "   \n\t".into(),
        "before\0after".into(),
        "x".repeat(262_145),
    ] {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": "btw",
            "method": "btw",
            "params": {"text": text}
        }))
        .unwrap();
        assert!(decode_request(&frame).is_err());
    }

    for session in [String::new(), "bad/session".into(), "x".repeat(81)] {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": "btw",
            "method": "btw",
            "params": {"text": "side question", "session": session}
        }))
        .unwrap();
        assert!(decode_request(&frame).is_err());
    }

    let encoded = serde_json::to_value(Command::Btw {
        text: "side question".into(),
        session: None,
    })
    .unwrap();
    assert_eq!(encoded["method"], "btw");
    assert_eq!(encoded["params"]["text"], "side question");
    assert!(encoded["params"].get("session").is_none());

    let encoded = serde_json::to_value(Command::Btw {
        text: "side question".into(),
        session: Some("side-one".into()),
    })
    .unwrap();
    assert_eq!(encoded["params"]["session"], "side-one");
}

#[test]
fn request_command_accepts_bounded_text_and_rejects_invalid_text() {
    let decoded = decode_request(
        br#"{"jsonrpc":"2.0","id":"request","method":"request","params":{"text":"Add an export command"}}"#,
    )
    .unwrap();
    assert!(matches!(
        decoded.command,
        Command::Request { text } if text == "Add an export command"
    ));

    let boundary = decode_request(
        serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": "request",
            "method": "request",
            "params": {"text": "x".repeat(262_144)}
        }))
        .unwrap()
        .as_slice(),
    );
    assert!(boundary.is_ok());

    for text in [
        String::new(),
        "   \n\t".into(),
        "before\0after".into(),
        "x".repeat(262_145),
    ] {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": "request",
            "method": "request",
            "params": {"text": text}
        }))
        .unwrap();
        assert!(decode_request(&frame).is_err());
    }

    let encoded = serde_json::to_value(Command::Request {
        text: "Fix the crash".into(),
    })
    .unwrap();
    assert_eq!(encoded["method"], "request");
    assert_eq!(encoded["params"]["text"], "Fix the crash");
}

#[test]
fn page_detached_flag_defaults_to_false_and_round_trips_true() {
    let legacy: Page = serde_json::from_value(json!({
        "prompt_id": 2,
        "index": 0,
        "archived": false,
        "favorite": true
    }))
    .unwrap();
    assert!(!legacy.detached);

    let detached: Page = serde_json::from_value(json!({
        "prompt_id": 2,
        "index": 0,
        "archived": false,
        "favorite": false,
        "detached": true
    }))
    .unwrap();
    assert!(detached.detached);
}

#[test]
fn job_entries_and_agent_activity_round_trip_on_the_wire() {
    let entry = JobEntry {
        session_id: "session-one".into(),
        id: "build".into(),
        kind: spore_protocol::JobKind::Job,
        status: JobStatus::Succeeded,
        exit_code: Some(0),
        command: "cargo test".into(),
        started_at: 10,
        finished_at: 12,
    };
    assert_eq!(
        serde_json::from_value::<JobEntry>(serde_json::to_value(&entry).unwrap()).unwrap(),
        entry
    );
    let agent = AgentSummary {
        session_id: "session-one".into(),
        id: "agent-0123456789abcdef".into(),
        task: "inspect the tree".into(),
        status: "completed".into(),
        started_at: 20,
        finished_at: 21,
        output: "observed".into(),
        output_truncated: false,
        error: None,
    };
    assert_eq!(
        serde_json::from_value::<AgentSummary>(serde_json::to_value(&agent).unwrap()).unwrap(),
        agent
    );
    let message = AgentMessage {
        role: "tool".into(),
        text: "read src/lib.rs".into(),
        tool: Some("read".into()),
        is_error: false,
    };
    assert_eq!(
        serde_json::from_value::<AgentMessage>(serde_json::to_value(&message).unwrap()).unwrap(),
        message
    );
}

#[test]
fn state_snapshot_keeps_the_wire_shape() {
    let wire = json!({
        "session": "2026-11-25-1",
        "state_dir": "/home/u/.spore",
        "workspace": "/home/u/project",
        "mode": "act",
        "permission_mode": null,
        "approval_policy": "lax",
        "route_role": "primary",
        "page_count": 4,
        "page": {"index": 3, "prompt_id": 4},
        "usage": {
            "input_tokens": 10,
            "output_tokens": 20,
            "cache_read_tokens": 1,
            "cache_write_tokens": 2,
            "prompt_tokens": 13
        },
        "quota": null,
        "raw_history_bytes": 512,
        "history_entries": 9,
        "snapshot_truncated": false,
        "read_only_host": false,
        "mode_locked": false,
        "auto_resumed": true,
        "adhd": false,
        "tools": ["read", "bash"]
    });
    let typed = StateSnapshot::from_json(wire.clone());
    assert_eq!(typed.session, "2026-11-25-1");
    assert_eq!(typed.page_count, 4);
    assert_eq!(typed.usage.prompt_tokens, 13);
    assert_eq!(typed.extra["page"]["prompt_id"], 4);
    assert_eq!(typed.extra["permission_mode"], Value::Null);
    assert_eq!(Value::from(typed), wire);
}

#[test]
fn state_snapshot_defaults_missing_keys() {
    let typed = StateSnapshot::from_json(json!({"session": "s"}));
    assert_eq!(typed.session, "s");
    assert_eq!(typed.page_count, 0);
    assert_eq!(typed.usage, UsageTotals::default());
    assert!(!typed.read_only_host);
    assert!(typed.extra.is_empty());
}

#[test]
fn state_snapshot_keeps_the_object_when_a_field_has_the_wrong_type() {
    let typed = StateSnapshot::from_json(json!({"session": 5, "page_count": 2}));
    assert_eq!(typed.session, "");
    let value = Value::from(typed);
    assert_eq!(value["session"], 5);
    assert_eq!(value["page_count"], 2);
}

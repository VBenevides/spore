use computer_use_core::{
    ids::{Epoch, Kind},
    wire::*,
    *,
};
use serde_json::{Value, json, value::RawValue};
use std::{
    io::Cursor,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Counter {
    calls: usize,
}
impl Backend for Counter {
    fn call(&mut self, request: &ValidatedCall) -> Result<Value, EngineError> {
        self.calls += 1;
        Ok(json!({"accepted": request.request().tool()}))
    }
}
fn element() -> Value {
    json!({"snapshot_id":"snap_fixture","ref":"e1"})
}
fn point() -> Value {
    json!({"frame_id":"frame_fixture","x_px":0,"y_px":12.5})
}
fn execute(actions: Vec<Value>) -> Value {
    json!({"request_id":"req_fixture","session_id":"ses_fixture","observation_id":"obs_fixture","target":{"window_id":"win_fixture"},"delivery":"foreground","actions":actions,"deadline_ms":5000})
}
fn actions() -> Vec<Value> {
    vec![
        json!({"type":"click","element":element()}),
        json!({"type":"click","point":point(),"button":"left","count":1}),
        json!({"type":"move","point":point()}),
        json!({"type":"scroll","delta_x":0,"delta_y":-2,"target":element()}),
        json!({"type":"type_text","text":"Unicode café\nline two","require_focus":true}),
        json!({"type":"keypress","keys":["Control","a"]}),
        json!({"type":"activate","element":element()}),
        json!({"type":"set_value","element":element(),"value":"value"}),
        json!({"type":"focus_window","window_id":"win_fixture"}),
        json!({"type":"wait_for","condition":{"type":"focused","window_id":"win_fixture"},"timeout_ms":100}),
        json!({"type":"wait_for","condition":{"type":"exists","element":element()},"timeout_ms":100}),
        json!({"type":"wait_for","condition":{"type":"value_equals","element":element(),"value":"ready"},"timeout_ms":100}),
    ]
}
fn call(
    tool: Tool,
    arguments: &Value,
    version: &str,
    elapsed_ms: u64,
) -> (Counter, Result<Value, EngineError>) {
    let mut backend = Counter::default();
    let now = Instant::now();
    let result = invoke_json(
        &mut backend,
        tool,
        &serde_json::to_vec(arguments).unwrap(),
        version,
        now,
        now + Duration::from_millis(elapsed_ms),
    );
    (backend, result)
}
fn denied(tool: Tool, arguments: &Value) {
    let (backend, result) = call(tool, arguments, "1.0", 0);
    assert!(
        result.is_err(),
        "invalid fixture unexpectedly accepted: {arguments}"
    );
    assert_eq!(backend.calls, 0);
    assert_eq!(result.unwrap_err().dispatched, Dispatched::Known(false));
}

#[test]
fn e1_e4_every_action_union_member_accepts_valid_data_and_rejects_unknown_fields() {
    for valid in actions() {
        let (backend, result) = call(Tool::Execute, &execute(vec![valid.clone()]), "1.0", 0);
        assert!(result.is_ok(), "valid action rejected: {valid}");
        assert_eq!(backend.calls, 1);
        for field in ["command", "executable", "script", "approved", "unexpected"] {
            let mut invalid = valid.clone();
            invalid[field] = json!("private payload must not reach an error");
            denied(Tool::Execute, &execute(vec![invalid]));
        }
        for field in valid
            .as_object()
            .unwrap()
            .keys()
            .filter(|field| !matches!(field.as_str(), "type" | "button" | "count" | "target"))
        {
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(field);
            denied(Tool::Execute, &execute(vec![missing]));
        }
    }
}

#[test]
fn e1_session_and_observation_unions_use_strict_fields_and_required_values() {
    let mut fixtures = vec![(
        Tool::Session,
        json!({"operation":"open","mode":"desktop","requested_access":"read_only"}),
    )];
    for operation in ["status", "capabilities", "cancel", "close"] {
        fixtures.push((
            Tool::Session,
            json!({"operation":operation,"session_id":"ses_fixture"}),
        ));
    }
    fixtures.extend([
        (Tool::Observe, json!({"operation":"list_windows","session_id":"ses_fixture"})),
        (Tool::Observe, json!({"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"accessibility":true,"screenshot":false},"tree":{"detail":"compact","interactive_only":true,"max_nodes":500,"max_bytes":16384}})),
        (Tool::Observe, json!({"operation":"search_tree","session_id":"ses_fixture","snapshot_id":"snap_fixture","query":""})),
        (Tool::Observe, json!({"operation":"tree_page","session_id":"ses_fixture","snapshot_id":"snap_fixture","offset":0,"limit":500})),
    ]);
    for (tool, valid) in fixtures {
        let (backend, result) = call(tool, &valid, "1.0", 0);
        assert!(result.is_ok());
        assert_eq!(backend.calls, 1);
        let mut unknown = valid.clone();
        unknown["approved"] = json!(true);
        denied(tool, &unknown);
        for field in valid
            .as_object()
            .unwrap()
            .keys()
            .filter(|field| !matches!(field.as_str(), "tree" | "image"))
        {
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(field);
            denied(tool, &missing);
        }
    }
}

#[test]
fn e1_e4_nested_unknown_fields_union_conflicts_and_unsupported_operations_do_not_dispatch() {
    for invalid in [
        json!({"type":"click"}),
        json!({"type":"click","element":element(),"point":point()}),
        json!({"type":"click","element":{"snapshot_id":"snap_fixture","ref":"e1","approved":true}}),
        json!({"type":"move","point":{"frame_id":"frame_fixture","x_px":1,"y_px":1,"command":"exec"}}),
        json!({"type":"wait_for","condition":{"type":"shell","command":"exec"},"timeout_ms":1}),
        json!({"type":"wait_for","condition":{"type":"focused","window_id":"win_fixture","approved":true},"timeout_ms":1}),
        json!({"type":"shell","command":"echo forbidden"}),
        json!({"type":"exec","path":"/usr/bin/sh"}),
        json!({"type":"drag","from":point(),"to":point()}),
        json!({"type":"launch_app","app_id":"/usr/bin/sh"}),
    ] {
        denied(Tool::Execute, &execute(vec![invalid]));
    }
    for (tool, invalid) in [
        (
            Tool::Session,
            json!({"operation":"open","mode":"nested","requested_access":"read_only"}),
        ),
        (
            Tool::Session,
            json!({"operation":"approve","approved":true}),
        ),
        (
            Tool::Observe,
            json!({"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture","title":"not identity"},"include":{}}),
        ),
        (
            Tool::Observe,
            json!({"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"unexpected":true}}),
        ),
        (
            Tool::Observe,
            json!({"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"accessibility":true},"tree":{"detail":"compact","interactive_only":true,"max_nodes":1,"max_bytes":1,"command":"exec"}}),
        ),
        (
            Tool::Observe,
            json!({"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"screenshot":true},"image":{"max_width":1,"format":"png","path":"/tmp/capture"}}),
        ),
    ] {
        denied(tool, &invalid);
    }
}

#[test]
fn e2_batch_and_deadline_boundaries_precede_backend_access() {
    for (count, accepted) in [(0, false), (1, true), (8, true), (9, false)] {
        let request = execute(vec![actions()[0].clone(); count]);
        let (backend, result) = call(Tool::Execute, &request, "1.0", 0);
        assert_eq!(result.is_ok(), accepted, "batch count {count}");
        assert_eq!(backend.calls, usize::from(accepted));
    }
    for (deadline, elapsed, accepted) in [
        (0, 0, false),
        (1, 0, true),
        (1, 1, false),
        (5000, 4999, true),
        (5000, 5000, false),
        (30000, 0, true),
        (30001, 0, false),
    ] {
        let mut request = execute(vec![actions()[0].clone()]);
        request["deadline_ms"] = json!(deadline);
        let (backend, result) = call(Tool::Execute, &request, "1.0", elapsed);
        assert_eq!(
            result.is_ok(),
            accepted,
            "deadline {deadline} elapsed {elapsed}"
        );
        assert_eq!(backend.calls, usize::from(accepted));
        if !accepted {
            assert_eq!(
                result.unwrap_err().request_id.as_deref(),
                Some("req_fixture")
            );
        }
    }
}

#[test]
fn e3_versions_reject_unknown_majors_and_allow_known_fields_on_additive_minors() {
    let request = execute(vec![actions()[0].clone()]);
    for (version, accepted) in [
        ("1.0", true),
        ("1.1", true),
        ("1.999999999", true),
        ("2.0", false),
        ("0.1", false),
        ("01.0", false),
        ("1.01", false),
        ("1", false),
        ("1.0.0", false),
        ("1.-1", false),
        ("1.1000000000", false),
    ] {
        let (backend, result) = call(Tool::Execute, &request, version, 0);
        assert_eq!(result.is_ok(), accepted, "{version}");
        assert_eq!(backend.calls, usize::from(accepted));
        if !accepted {
            assert_eq!(result.unwrap_err().code, ErrorCode::IncompatibleVersion);
        }
    }
    let mut extra = request;
    extra["future_field"] = json!(true);
    let (backend, result) = call(Tool::Execute, &extra, "1.1", 0);
    assert!(result.is_err());
    assert_eq!(backend.calls, 0);
}

#[test]
fn e5_unknown_dispatch_preserves_every_error_field_and_does_not_echo_invalid_payloads() {
    let error = EngineError::outcome_unknown("req_fixture".into(), 1);
    let encoded = serde_json::to_value(&error).unwrap();
    assert_eq!(encoded["code"], "OUTCOME_UNKNOWN");
    assert_eq!(encoded["dispatched"], "unknown");
    assert_eq!(encoded["retryable"], false);
    assert_eq!(encoded["request_id"], "req_fixture");
    assert_eq!(encoded["action_index"], 1);
    assert!(!encoded["message"].as_str().unwrap().is_empty());
    assert!(encoded["recovery"].as_str().unwrap().contains("Observe"));
    assert_eq!(
        serde_json::from_value::<EngineError>(encoded).unwrap(),
        error
    );
    struct Uncertain;
    impl Backend for Uncertain {
        fn call(&mut self, _: &ValidatedCall) -> Result<Value, EngineError> {
            let mut error = EngineError::outcome_unknown("req_fixture".into(), 1);
            error.request_id = None;
            Err(error)
        }
    }
    let now = Instant::now();
    let result = invoke_json(
        &mut Uncertain,
        Tool::Execute,
        &serde_json::to_vec(&execute(vec![actions()[0].clone()])).unwrap(),
        "1.0",
        now,
        now,
    )
    .unwrap_err();
    assert_eq!(result, error);
    let secret = "PRIVATE_SECRET_SHOULD_NOT_APPEAR";
    let mut invalid = execute(vec![json!({"type":secret})]);
    invalid[secret] = json!(secret);
    let (_, result) = call(Tool::Execute, &invalid, "1.0", 0);
    assert!(!format!("{:?}", result.unwrap_err()).contains(secret));
}

#[test]
fn e5_all_named_errors_and_dispatch_states_round_trip() {
    for code in [
        ErrorCode::PermissionDenied,
        ErrorCode::ApprovalRequired,
        ErrorCode::Unsupported,
        ErrorCode::BackgroundUnavailable,
        ErrorCode::TargetNotFound,
        ErrorCode::StaleSnapshot,
        ErrorCode::StaleFrame,
        ErrorCode::TargetChanged,
        ErrorCode::InputBusy,
        ErrorCode::UserIntervened,
        ErrorCode::Timeout,
        ErrorCode::OutcomeUnknown,
        ErrorCode::Cancelled,
        ErrorCode::Internal,
    ] {
        for dispatched in [
            Dispatched::Known(false),
            Dispatched::Known(true),
            Dispatched::Unknown(Unknown::Outcome),
        ] {
            let mut error = EngineError::rejected(code);
            error.dispatched = dispatched;
            assert_eq!(
                serde_json::from_slice::<EngineError>(&serde_json::to_vec(&error).unwrap())
                    .unwrap(),
                error
            );
        }
    }
}

#[test]
fn e6_object_ids_reject_other_kinds_sessions_and_old_generations() {
    let mut first = Epoch::new().unwrap();
    let second = Epoch::new().unwrap();
    for kind in [
        Kind::Session,
        Kind::Window,
        Kind::Observation,
        Kind::Snapshot,
        Kind::Frame,
    ] {
        let old = first.issue(kind).unwrap();
        assert!(first.accepts(kind, &old));
        assert!(!second.accepts(kind, &old));
        assert!(!first.accepts(kind, &format!("{old}extra")));
        first.restart().unwrap();
        assert!(!first.accepts(kind, &old));
        let current = first.issue(kind).unwrap();
        assert!(first.accepts(kind, &current));
        assert_ne!(current, old);
    }
    let frame = first.issue(Kind::Frame).unwrap();
    assert!(!first.accepts(Kind::Window, &frame));
}

#[test]
fn rust_callers_cannot_bypass_json_validation_and_payload_limits() {
    let now = Instant::now();
    for coordinate in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
        let mut request: ExecuteRequest =
            serde_json::from_value(execute(vec![actions()[0].clone()])).unwrap();
        request.actions = vec![Action::Move {
            point: Point {
                frame_id: "frame_fixture".into(),
                x_px: coordinate,
                y_px: 0.0,
            },
        }];
        let mut backend = Counter::default();
        assert!(invoke(&mut backend, Request::Execute(request), "1.0", now, now).is_err());
        assert_eq!(backend.calls, 0);
    }
    for (value, accepted) in [
        (String::new(), true),
        ("é\n".into(), true),
        ("x".repeat(MAX_TEXT_BYTES), true),
        ("é".repeat(MAX_TEXT_BYTES / 2 + 1), false),
    ] {
        let request = execute(vec![
            json!({"type":"type_text","text":value,"require_focus":true}),
        ]);
        let (backend, result) = call(Tool::Execute, &request, "1.0", 0);
        assert_eq!(result.is_ok(), accepted);
        assert_eq!(backend.calls, usize::from(accepted));
    }
    let (backend, result) = call(
        Tool::Execute,
        &execute(vec![
            json!({"type":"type_text","text":"$(this is literal text)","require_focus":true}),
        ]),
        "1.0",
        0,
    );
    assert!(result.is_ok());
    assert_eq!(backend.calls, 1);
}

fn frame(bytes: &[u8]) -> Vec<u8> {
    [(bytes.len() as u32).to_be_bytes().as_slice(), bytes].concat()
}
fn rpc(arguments: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"jsonrpc":"2.0","id":"rpc_fixture","method":"computer_execute","params":{"schema_version":"1.0","arguments":arguments}})).unwrap()
}

#[test]
fn wire_requests_use_the_same_validation_as_rust_and_direct_json_callers() {
    let arguments = execute(vec![actions()[0].clone()]);
    let (backend, expected) = call(Tool::Execute, &arguments, "1.0", 0);
    assert_eq!(backend.calls, 1);
    let request = read_request(&mut Cursor::new(frame(&rpc(&arguments)))).unwrap();
    let now = Instant::now();
    let mut backend = Counter::default();
    let reply = invoke_rpc(&mut backend, request, now, now).unwrap();
    let encoded = serde_json::to_value(reply).unwrap();
    assert_eq!(encoded["jsonrpc"], "2.0");
    assert_eq!(encoded["id"], "rpc_fixture");
    assert_eq!(encoded["result"], expected.unwrap());
    assert_eq!(backend.calls, 1);
    let request = Request::Execute(serde_json::from_value(arguments).unwrap());
    let mut backend = Counter::default();
    assert_eq!(
        invoke(&mut backend, request, "1.0", now, now).unwrap(),
        encoded["result"]
    );
}

#[test]
fn wire_rejects_empty_oversized_truncated_malformed_and_duplicate_frames_without_dispatch() {
    for bytes in [
        vec![],
        vec![0; 4],
        ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes().to_vec(),
        frame(b"{"),
        vec![0, 0, 0, 2, b'{'],
        frame(b"[]"),
        frame(br#"{"jsonrpc":"2.0","id":"rpc","id":"duplicate"}"#),
    ] {
        assert!(read_request(&mut Cursor::new(bytes)).is_err());
    }
    let duplicate = br#"{"jsonrpc":"2.0","id":"rpc_fixture","method":"computer_execute","params":{"schema_version":"1.0","arguments":{"request_id":"req_fixture","session_id":"ses_fixture","observation_id":"obs_fixture","target":{"window_id":"win_fixture"},"delivery":"foreground","actions":[{"type":"type_text","text":"one","text":"two","require_focus":true}],"deadline_ms":5000}}}"#;
    let request = read_request(&mut Cursor::new(frame(duplicate))).unwrap();
    let now = Instant::now();
    let mut backend = Counter::default();
    let reply = invoke_rpc(&mut backend, request, now, now).unwrap();
    assert!(matches!(reply, RpcReply::Failure { .. }));
    assert_eq!(backend.calls, 0);
}

#[test]
fn wire_reply_limits_and_connection_loss_report_unknown_outcomes() {
    let reply = RpcReply::Success {
        jsonrpc: "2.0".into(),
        id: "rpc_fixture".into(),
        result: json!({"payload":"x".repeat(MAX_FRAME_BYTES)}),
    };
    let mut output = Vec::new();
    let error = write_reply(&mut output, &reply).unwrap_err();
    assert_eq!(error.dispatched, Dispatched::Unknown(Unknown::Outcome));
    assert_eq!(error.request_id.as_deref(), Some("rpc_fixture"));
    assert!(output.is_empty());
    let reply = RpcReply::Success {
        jsonrpc: "2.0".into(),
        id: "rpc_fixture".into(),
        result: json!({"ok":true}),
    };
    let error = write_reply(&mut std::io::sink(), &reply);
    // A successful writer remains usable; a broken writer cannot prove no input.
    assert!(error.is_ok());
    struct Broken;
    impl std::io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    assert_eq!(
        write_reply(&mut Broken, &reply).unwrap_err().dispatched,
        Dispatched::Unknown(Unknown::Outcome)
    );
    let mut output = Vec::new();
    write_reply(&mut output, &reply).unwrap();
    assert_eq!(
        u32::from_be_bytes(output[..4].try_into().unwrap()) as usize,
        output.len() - 4
    );
    let decoded: Value = serde_json::from_slice(&output[4..]).unwrap();
    assert_eq!(decoded["result"]["ok"], true);
}

#[test]
fn wire_invalid_versions_ids_and_extra_arguments_never_reach_the_backend() {
    let now = Instant::now();
    for (version, id, jsonrpc) in [
        ("2.0", "rpc", "2.0"),
        ("1.0", "", "2.0"),
        ("1.0", "rpc", "1.0"),
    ] {
        let request = RpcRequest {
            jsonrpc: jsonrpc.into(),
            id: id.into(),
            method: Tool::Execute,
            params: Parameters {
                schema_version: version.into(),
                arguments: RawValue::from_string(
                    serde_json::to_string(&execute(vec![actions()[0].clone()])).unwrap(),
                )
                .unwrap(),
            },
        };
        let mut backend = Counter::default();
        let result = invoke_rpc(&mut backend, request, now, now);
        assert!(result.is_err() || matches!(result, Ok(RpcReply::Failure { .. })));
        assert_eq!(backend.calls, 0);
    }
}

#[test]
fn generated_schemas_have_strict_discriminated_unions_and_click_exclusivity() {
    for (tool, variants) in [(Tool::Session, 5), (Tool::Observe, 4)] {
        let schema = input_schema(tool);
        assert_eq!(schema["x-schema-version"], "1.0");
        let choices = schema["oneOf"].as_array().unwrap();
        assert_eq!(choices.len(), variants);
        assert!(
            choices
                .iter()
                .all(|choice| choice["additionalProperties"] == false)
        );
    }
    let schema = input_schema(Tool::Execute);
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["actions"]["maxItems"], 8);
    assert_eq!(schema["properties"]["deadline_ms"]["maximum"], 30000);
    let actions = schema["$defs"]["Action"]["oneOf"].as_array().unwrap();
    assert_eq!(actions.len(), 9);
    let click = actions
        .iter()
        .find(|action| action["properties"]["type"]["const"] == "click")
        .unwrap();
    assert_eq!(click["oneOf"].as_array().unwrap().len(), 2);
    assert_eq!(click["oneOf"][0]["properties"]["point"]["type"], "null");
    assert_eq!(click["oneOf"][1]["properties"]["element"]["type"], "null");
}

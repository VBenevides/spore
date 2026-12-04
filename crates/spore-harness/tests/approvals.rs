use serde_json::{Value, json};
use spore_agent::{AgentEvent, ApprovalGate};
use spore_harness::approval_grants::Grants;
use spore_harness::approvals::Approvals;
use spore_models::ToolCall;
use spore_policy::guard::{GuardAsk, Risk};
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
fn call() -> ToolCall {
    ToolCall {
        id: "call".into(),
        name: "write".into(),
        arguments: json!({"path":"effect","content":"fixture"}),
    }
}
fn owner(state_dir: &Path, workspace: &Path) -> Approvals {
    Approvals::with_grants(
        "session",
        &json!({}),
        Arc::new(Grants::open(state_dir, workspace)),
    )
}
async fn pending_call(
    owner: &Approvals,
    call: ToolCall,
    cancel: CancellationToken,
) -> (
    tokio::task::JoinHandle<Result<Value, spore_policy::ExecutionError>>,
    Value,
) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let host = owner.clone();
    let task = tokio::spawn(async move { host.request(&call, &tx, &cancel).await });
    let AgentEvent::ApprovalRequested { request } = rx.recv().await.unwrap() else {
        panic!("expected approval")
    };
    (task, request)
}
async fn pending(
    owner: &Approvals,
    cancel: CancellationToken,
) -> (
    tokio::task::JoinHandle<Result<Value, spore_policy::ExecutionError>>,
    Value,
) {
    pending_call(owner, call(), cancel).await
}
async fn pending_with_context(
    owner: &Approvals,
    context: GuardAsk,
    cancel: CancellationToken,
) -> (
    tokio::task::JoinHandle<Result<Value, spore_policy::ExecutionError>>,
    Value,
) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let host = owner.clone();
    let task = tokio::spawn(async move {
        host.request_with_context(&call(), &context, &tx, &cancel)
            .await
    });
    let AgentEvent::ApprovalRequested { request } = rx.recv().await.unwrap() else {
        panic!("expected approval")
    };
    (task, request)
}
fn answer_remember(
    owner: &Approvals,
    request: &Value,
    allow: bool,
    remember: bool,
) -> Result<(), spore_policy::ExecutionError> {
    owner.answer_remember(
        request["session"].as_str().unwrap(),
        request["id"].as_str().unwrap(),
        request["digest"].as_str().unwrap(),
        allow,
        remember,
    )
}
fn answer(
    owner: &Approvals,
    request: &Value,
    allow: bool,
) -> Result<(), spore_policy::ExecutionError> {
    answer_remember(owner, request, allow, false)
}
#[tokio::test]
async fn approval_binds_identity_policy_arguments_and_consumes_exactly_once() {
    let owner = Approvals::new("session", &json!({"mode":"ask","tools":["write"]}));
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    assert_eq!(request["default"], "deny");
    assert_eq!(
        request["choices"],
        json!(["deny", "allow_once", "allow_always"])
    );
    assert_eq!(request["arguments"], call().arguments);
    assert!(
        owner
            .answer(
                "other",
                request["id"].as_str().unwrap(),
                request["digest"].as_str().unwrap(),
                true
            )
            .is_err()
    );
    assert!(
        owner
            .answer(
                "session",
                request["id"].as_str().unwrap(),
                &"0".repeat(64),
                true
            )
            .is_err()
    );
    answer(&owner, &request, true).unwrap();
    assert!(answer(&owner, &request, true).is_err());
    let receipt = task.await.unwrap().unwrap();
    assert_eq!(receipt["decision"], "allow_once");
    assert_eq!(receipt["digest"], request["digest"]);
    let (task, next) = pending(&owner, CancellationToken::new()).await;
    assert_ne!(next["id"], request["id"]);
    assert_ne!(next["digest"], request["digest"]);
    assert!(answer(&owner, &request, true).is_err());
    answer(&owner, &next, false).unwrap();
    assert!(task.await.unwrap().is_err());
}
#[tokio::test]
async fn cancellation_disconnect_and_session_changes_never_grant_authority() {
    let owner = Approvals::new("session", &json!({}));
    let cancel = CancellationToken::new();
    let (task, request) = pending(&owner, cancel.clone()).await;
    cancel.cancel();
    assert!(task.await.unwrap().is_err());
    assert!(answer(&owner, &request, true).is_err());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    owner.select("next").unwrap();
    assert!(task.await.unwrap().is_err());
    assert!(answer(&owner, &request, true).is_err());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    owner.close().unwrap();
    assert!(task.await.unwrap().is_err());
    assert!(answer(&owner, &request, true).is_err());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer(&owner, &request, true).unwrap();
    owner.select("next").unwrap();
    assert!(task.await.unwrap().is_err());
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    drop(rx);
    assert!(
        owner
            .request(&call(), &tx, &CancellationToken::new())
            .await
            .is_err()
    );
}
#[tokio::test]
async fn guard_context_is_surfaced_and_bound_to_the_single_use_digest() {
    let owner = Approvals::new("session", &json!({"mode":"guarded"}));
    let context = GuardAsk {
        risk: Risk::High,
        reasons: vec!["path is outside the workspace (outside_write)".into()],
        operations: vec!["write ../effect".into()],
        matched_rule: Some("outside_write".into()),
    };
    let (task, request) =
        pending_with_context(&owner, context.clone(), CancellationToken::new()).await;
    assert_eq!(request["risk"], "high");
    assert_eq!(request["reasons"], json!(context.reasons));
    assert_eq!(request["operations"], json!(context.operations));
    assert_eq!(request["matched_rule"], "outside_write");
    answer(&owner, &request, true).unwrap();
    let receipt = task.await.unwrap().unwrap();
    assert_eq!(receipt["decision"], "allow_once");
    assert_eq!(receipt["digest"], request["digest"]);
    assert!(answer(&owner, &request, true).is_err());
}
#[tokio::test]
async fn allow_once_does_not_persist_and_the_next_identical_call_asks() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let owner = owner(state.path(), workspace.path());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer(&owner, &request, true).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["decision"], "allow_once");
    assert!(!Grants::open(state.path(), workspace.path()).allows("write", "effect"));

    let (task, next) = pending(&owner, CancellationToken::new()).await;
    assert_ne!(next["id"], request["id"]);
    answer(&owner, &next, false).unwrap();
    assert!(task.await.unwrap().is_err());
}
#[tokio::test]
async fn allow_always_persists_and_the_next_identical_call_returns_immediately() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let owner = owner(state.path(), workspace.path());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer_remember(&owner, &request, true, true).unwrap();
    let receipt = task.await.unwrap().unwrap();
    assert_eq!(receipt["decision"], "allow_always");
    assert_eq!(receipt["session"], "session");
    assert_eq!(receipt["digest"], request["digest"]);
    assert!(
        Grants::open(state.path(), workspace.path()).allows("write", "effect"),
        "the exact grant must be durable"
    );

    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let immediate = owner
        .request(&call(), &tx, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(immediate["decision"], "allow_always");
    assert_eq!(immediate["session"], "session");
    assert!(immediate["policy_revision"].is_string());
    assert_eq!(immediate["digest"].as_str().unwrap().len(), 64);
    assert!(
        rx.try_recv().is_err(),
        "a granted call must not emit an event"
    );
}
#[tokio::test]
async fn download_allow_always_is_saved_and_reused_but_allow_once_is_not() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let owner = owner(state.path(), workspace.path());
    let call = ToolCall {
        id: "download".into(),
        name: "bash".into(),
        arguments: json!({"command":"wget --version"}),
    };
    let (task, request) = pending_call(&owner, call.clone(), CancellationToken::new()).await;
    answer_remember(&owner, &request, true, false).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["decision"], "allow_once");
    let (task, request) = pending_call(&owner, call.clone(), CancellationToken::new()).await;
    answer_remember(&owner, &request, true, true).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["decision"], "allow_always");
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let receipt = owner
        .request(&call, &tx, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(receipt["decision"], "allow_always");
    assert!(rx.try_recv().is_err());
    assert!(Grants::open(state.path(), workspace.path()).allows("bash", "wget --version"));
}

#[tokio::test]
async fn a_different_command_or_path_still_asks() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let owner = owner(state.path(), workspace.path());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer_remember(&owner, &request, true, true).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["decision"], "allow_always");

    let bash = ToolCall {
        id: "bash".into(),
        name: "bash".into(),
        arguments: json!({"command":"cargo test"}),
    };
    let (task, request) = pending_call(&owner, bash, CancellationToken::new()).await;
    answer(&owner, &request, false).unwrap();
    assert!(task.await.unwrap().is_err());

    let other = ToolCall {
        id: "other".into(),
        name: "write".into(),
        arguments: json!({"path":"other","content":"fixture"}),
    };
    let (task, request) = pending_call(&owner, other, CancellationToken::new()).await;
    answer(&owner, &request, false).unwrap();
    assert!(task.await.unwrap().is_err());
}
#[tokio::test]
async fn a_path_grant_covers_the_same_path_with_different_write_content() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let owner = owner(state.path(), workspace.path());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer_remember(&owner, &request, true, true).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["decision"], "allow_always");

    let changed = ToolCall {
        id: "changed".into(),
        name: "write".into(),
        arguments: json!({"path":"effect","content":"different content"}),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let receipt = owner
        .request(&changed, &tx, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(receipt["decision"], "allow_always");
    assert!(rx.try_recv().is_err());
}
#[tokio::test]
async fn denial_with_remember_does_not_persist_a_grant() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let owner = owner(state.path(), workspace.path());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer_remember(&owner, &request, false, true).unwrap();
    assert!(task.await.unwrap().is_err());
    assert!(!Grants::open(state.path(), workspace.path()).allows("write", "effect"));

    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer(&owner, &request, false).unwrap();
    assert!(task.await.unwrap().is_err());
}
#[tokio::test]
async fn a_grant_store_write_failure_denies_the_call() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let missing = state.path().join("missing");
    let owner = owner(&missing, workspace.path());
    let (task, request) = pending(&owner, CancellationToken::new()).await;
    answer_remember(&owner, &request, true, true).unwrap();
    assert!(task.await.unwrap().is_err());
    assert!(!Grants::open(&missing, workspace.path()).allows("write", "effect"));
}

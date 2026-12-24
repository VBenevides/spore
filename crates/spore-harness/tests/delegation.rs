use async_trait::async_trait;
use serde_json::json;
use spore_harness::{
    config::Config,
    delegation::{Event, Pool},
};
use spore_models::{ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall};
use spore_policy::{
    ExecutionBackend, ExecutionEnvironment, ExecutionError, ExecutionOutput, ExecutionProfile,
    Isolation, Mode, Operation,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// Deterministic filesystem adapter for unit tests, not evidence of real sandbox isolation.
struct Backend {
    paths: Arc<Mutex<Vec<std::path::PathBuf>>>,
    closed: Arc<AtomicUsize>,
}
struct Environment {
    inner: Arc<dyn ExecutionEnvironment>,
    closed: Arc<AtomicUsize>,
}
#[async_trait]
impl ExecutionEnvironment for Environment {
    fn isolation(&self) -> Isolation {
        Isolation {
            backend: "fixture".into(),
            filesystem: true,
            network: true,
        }
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        self.inner.execute(operation, cancel).await
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        self.inner.shutdown().await
    }
}
#[async_trait]
impl ExecutionBackend for Backend {
    fn name(&self) -> &'static str {
        "fixture"
    }
    async fn create(
        &self,
        profile: ExecutionProfile,
    ) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError> {
        self.paths.lock().unwrap().push(profile.workspace.clone());
        let inner = spore_policy::select_backend("none")?
            .create(profile)
            .await?;
        Ok(Arc::new(Environment {
            inner,
            closed: self.closed.clone(),
        }))
    }
}
#[derive(Default)]
struct Model {
    requests: Mutex<Vec<Request>>,
}
#[async_trait]
impl Provider for Model {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        request: Request,
        _events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.requests.lock().unwrap().push(request.clone());
        let task = &request.messages[0].text;
        if task == "hold" {
            cancel.cancelled().await;
            return Err(ModelError::Cancelled);
        }
        if task == "fail" {
            return Err(ModelError::Provider("fixture failed".into()));
        }
        let (write_task, after_write) = task.split_once(" then ").unwrap_or((task, ""));
        if request
            .messages
            .iter()
            .any(|message| message.role == "tool")
        {
            match after_write {
                "hold" => {
                    cancel.cancelled().await;
                    return Err(ModelError::Cancelled);
                }
                "fail" => return Err(ModelError::Provider("fixture failed after write".into())),
                _ => {}
            }
        }
        if let Some(path) = write_task.strip_prefix("write ")
            && !request
                .messages
                .iter()
                .any(|message| message.role == "tool")
        {
            return Ok(Reply {
                tool_calls: vec![ToolCall {
                    id: "write-1".into(),
                    name: "write".into(),
                    arguments: json!({"path":path,"content":"child output"}),
                }],
                ..Default::default()
            });
        }
        Ok(Reply {
            text: format!("verified task: {task}"),
            ..Default::default()
        })
    }
}
struct Fixture {
    _root: tempfile::TempDir,
    config: Config,
    pool: Pool,
    model: Arc<Model>,
    closed: Arc<AtomicUsize>,
}
fn fixture(max_subagents: usize, mode: Mode) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("base.txt"), "base").unwrap();
    std::fs::create_dir_all(workspace.join("deep/nested")).unwrap();
    std::fs::write(workspace.join("deep/nested/source.txt"), "nested source").unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "bubblewrap".into(),
        delegation_enabled: true,
        max_subagents,
        mode,
        tools: vec!["read".into(), "write".into()],
        ..Default::default()
    };
    let model = Arc::new(Model::default());
    let closed = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(Backend {
        paths: Arc::new(Mutex::new(Vec::new())),
        closed: closed.clone(),
    });
    let pool = Pool::new(config.clone(), backend, model.clone(), "parent-session").unwrap();
    Fixture {
        _root: root,
        config,
        pool,
        model,
        closed,
    }
}
async fn terminal(pool: &Pool) -> Vec<Event> {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let events = pool.wait(1000, CancellationToken::new()).await.unwrap();
            if !events.is_empty() {
                return events;
            }
        }
    })
    .await
    .expect("delegated agent must finish")
}

#[tokio::test]
async fn sandbox_profile_completes_with_large_generated_artifacts() {
    let f = fixture(1, Mode::Act);
    for directory in ["target", ".agent-work", "node_modules"] {
        let path = f.config.workspace.join(directory);
        std::fs::create_dir(&path).unwrap();
        std::fs::File::create(path.join("large.bin"))
            .unwrap()
            .set_len(spore_harness::subagents::MAX_TOTAL_BYTES + 1)
            .unwrap();
    }
    let child = f.pool.spawn_isolated("write review.txt").await.unwrap();
    let event = terminal(&f.pool).await.remove(0);
    assert_eq!(event.status, "completed", "{event:?}");
    for directory in ["target", ".agent-work", "node_modules"] {
        assert!(!event.workspace.as_ref().unwrap().join(directory).exists());
    }
    assert!(!f.config.workspace.join("review.txt").exists());
    f.pool.inspect(&child).unwrap();
    f.pool.apply(&child).unwrap();
    assert_eq!(
        std::fs::read_to_string(f.config.workspace.join("review.txt")).unwrap(),
        "child output"
    );
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Linux namespaces, bwrap, and SPORE_TEST_WORKER pointing to spore-worker"]
async fn real_bubblewrap_subagent_writes_only_its_copy_before_apply() {
    let f = fixture(1, Mode::Act);
    let worker = std::env::var_os("SPORE_TEST_WORKER")
        .expect("set SPORE_TEST_WORKER to the built spore-worker binary");
    let backend =
        Arc::from(spore_policy::select_backend_with_worker("bubblewrap", worker.into()).unwrap());
    let pool = Pool::new(
        f.config.clone(),
        backend,
        f.model.clone(),
        "bubblewrap-smoke",
    )
    .unwrap();
    let child = pool.spawn_isolated("write smoke.txt").await.unwrap();
    let event = terminal(&pool).await.remove(0);
    assert_eq!(event.status, "completed", "{event:?}");
    assert!(!f.config.workspace.join("smoke.txt").exists());
    pool.inspect(&child).unwrap();
    pool.apply(&child).unwrap();
    assert_eq!(
        std::fs::read_to_string(f.config.workspace.join("smoke.txt")).unwrap(),
        "child output"
    );
    pool.shutdown().await.unwrap();
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Linux namespaces, bwrap, and SPORE_TEST_WORKER pointing to spore-worker"]
async fn real_bubblewrap_shared_subagent_edits_parent_without_apply() {
    let f = fixture(1, Mode::Act);
    let worker = std::env::var_os("SPORE_TEST_WORKER")
        .expect("set SPORE_TEST_WORKER to the built spore-worker binary");
    let backend =
        Arc::from(spore_policy::select_backend_with_worker("bubblewrap", worker.into()).unwrap());
    let pool = Pool::new(
        f.config.clone(),
        backend,
        f.model.clone(),
        "bubblewrap-shared",
    )
    .unwrap();
    let child = pool.spawn("write shared-smoke.txt").await.unwrap();
    let event = terminal(&pool).await.remove(0);
    assert_eq!(event.status, "completed", "{event:?}");
    assert!(!event.isolated);
    assert_eq!(event.workspace.as_ref(), Some(&f.config.workspace));
    assert_eq!(
        std::fs::read_to_string(f.config.workspace.join("shared-smoke.txt")).unwrap(),
        "child output"
    );
    assert!(pool.inspect(&child).unwrap()["changes"].is_null());
    assert!(pool.apply(&child).is_err());
    pool.discard(&child).unwrap();
    pool.shutdown().await.unwrap();
    assert!(f.config.workspace.join("shared-smoke.txt").exists());
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn independent_contexts_and_copies_report_events_without_automatic_merge() {
    let f = fixture(2, Mode::Act);
    let first = f.pool.spawn_isolated("write first.txt").await.unwrap();
    let second = f.pool.spawn_isolated("write second.txt").await.unwrap();
    let mut events = terminal(&f.pool).await;
    while events.len() < 2 {
        events.extend(terminal(&f.pool).await);
    }
    assert!(
        events.iter().all(|event| event.status == "completed"),
        "{events:?}"
    );
    assert_ne!(events[0].workspace, events[1].workspace);
    assert!(!f.config.workspace.join("first.txt").exists());
    assert!(!f.config.workspace.join("second.txt").exists());
    let initial: Vec<_> = f
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.messages.len() == 1)
        .cloned()
        .collect();
    assert_eq!(initial.len(), 2);
    for request in initial {
        assert_eq!(request.messages[0].role, "user");
        assert!(request.system.contains("delegated child agent"));
        assert!(!request.system.contains("You are the orchestrator"));
        assert!(!request.tools.iter().any(|tool| tool.name == "delegate"));
    }
    for event in &events {
        assert!(event.evidence.exists());
        assert_eq!(
            std::fs::read_to_string(
                event
                    .workspace
                    .as_ref()
                    .unwrap()
                    .join("deep/nested/source.txt")
            )
            .unwrap(),
            "nested source"
        );
        let durable: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&event.evidence).unwrap()).unwrap();
        assert_eq!(durable["status"], "completed");
        assert!(event.evidence.with_extension("jsonl").exists());
    }
    assert!(f.pool.apply(&first).is_err());
    let inspected = f.pool.inspect(&first).unwrap();
    assert_eq!(inspected["changes"].as_array().unwrap().len(), 1);
    assert_eq!(
        f.pool.read(&first, "first.txt").unwrap()["content"],
        "child output"
    );
    assert!(f.pool.read(&first, "../base.txt").is_err());
    assert!(f.pool.read(&first, "base.txt").is_err());
    let copy = std::path::PathBuf::from(inspected["event"]["workspace"].as_str().unwrap());
    std::fs::write(copy.join("first.txt"), "changed after inspection").unwrap();
    assert!(
        f.pool
            .apply(&first)
            .unwrap_err()
            .to_string()
            .contains("differ from inspection")
    );
    std::fs::write(copy.join("first.txt"), "child output").unwrap();
    f.pool.apply(&first).unwrap();
    assert!(f.config.workspace.join("first.txt").exists());
    assert!(f.pool.apply(&first).is_err());
    f.pool.discard(&second).unwrap();
    assert!(!f.config.workspace.join("second.txt").exists());
    assert_eq!(f.closed.load(Ordering::SeqCst), 2);
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn shared_children_edit_the_parent_without_apply_and_keep_independent_contexts() {
    let f = fixture(2, Mode::Act);
    let first = f.pool.spawn("write shared-first.txt").await.unwrap();
    let second = f.pool.spawn("write shared-second.txt").await.unwrap();
    let mut events = terminal(&f.pool).await;
    while events.len() < 2 {
        events.extend(terminal(&f.pool).await);
    }
    for event in &events {
        assert_eq!(event.status, "completed", "{event:?}");
        assert!(!event.isolated);
        assert_eq!(event.workspace.as_ref(), Some(&f.config.workspace));
        let durable: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&event.evidence).unwrap()).unwrap();
        assert_eq!(durable["isolated"], false);
        assert!(event.evidence.with_extension("jsonl").exists());
        let inspected = f.pool.inspect(&event.id).unwrap();
        assert_eq!(inspected["shared_workspace"], true);
        assert!(inspected["changes"].is_null());
        assert!(
            inspected["note"]
                .as_str()
                .unwrap()
                .contains("not tracked per agent")
        );
        assert!(
            f.pool
                .apply(&event.id)
                .unwrap_err()
                .to_string()
                .contains("already in place")
        );
        assert!(
            f.pool
                .read(&event.id, "base.txt")
                .unwrap_err()
                .to_string()
                .contains("normal read tool")
        );
    }
    assert_ne!(events[0].evidence, events[1].evidence);
    let initial: Vec<_> = f
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.messages.len() == 1)
        .cloned()
        .collect();
    assert_eq!(initial.len(), 2);
    for request in initial {
        assert_eq!(request.messages[0].role, "user");
        assert!(request.system.contains("Workspace mode: shared"));
        assert!(!request.system.contains("You are the orchestrator"));
        assert!(!request.tools.iter().any(|tool| tool.name == "delegate"));
    }
    f.pool.discard(&first).unwrap();
    f.pool.discard(&second).unwrap();
    f.pool.shutdown().await.unwrap();
    assert_eq!(f.closed.load(Ordering::SeqCst), 2);
    for path in ["shared-first.txt", "shared-second.txt"] {
        assert_eq!(
            std::fs::read_to_string(f.config.workspace.join(path)).unwrap(),
            "child output"
        );
    }
    assert_eq!(
        std::fs::read_to_string(f.config.workspace.join("base.txt")).unwrap(),
        "base"
    );
    assert!(
        !f.config.state_dir.join("agents").exists(),
        "shared mode must not create copies"
    );
}

#[tokio::test]
async fn shared_mode_bypasses_copy_limits_but_explicit_isolation_still_enforces_them() {
    use spore_agent::Tool;
    use spore_harness::delegation::Delegate;
    for too_many_files in [true, false] {
        let f = fixture(1, Mode::Act);
        if too_many_files {
            for index in 0..=spore_harness::subagents::MAX_FILES {
                std::fs::write(f.config.workspace.join(format!("file-{index}")), "x").unwrap();
            }
        } else {
            std::fs::File::create(f.config.workspace.join("large.bin"))
                .unwrap()
                .set_len(spore_harness::subagents::MAX_TOTAL_BYTES + 1)
                .unwrap();
        }
        let tool = Delegate(f.pool.clone());
        assert_eq!(
            tool.definition().parameters["properties"]["isolated"]["default"],
            false
        );
        let env = spore_policy::fake::FakeEnvironment::default();
        let result = tool
            .execute(
                json!({"action":"spawn","task":"write shared.txt"}),
                &env,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["isolated"], false);
        let event = terminal(&f.pool).await.remove(0);
        assert_eq!(event.status, "completed", "{event:?}");
        assert_eq!(
            std::fs::read_to_string(f.config.workspace.join("shared.txt")).unwrap(),
            "child output"
        );
        assert!(!f.config.state_dir.join("agents").exists());
        let result = tool
            .execute(
                json!({"action":"spawn","task":"done","isolated":true}),
                &env,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["isolated"], true);
        let event = terminal(&f.pool).await.remove(0);
        assert!(event.isolated);
        assert_eq!(event.status, "failed");
        assert!(event.error.as_deref().unwrap().contains("copy limits"));
        assert_ne!(f.pool.inspect(&event.id).unwrap()["shared_workspace"], true);
        f.pool.discard(&event.id).unwrap();
        assert!(f.config.workspace.join("base.txt").exists());
        f.pool.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn shared_edits_survive_child_failure_cancellation_and_discard() {
    for ending in ["fail", "hold"] {
        let f = fixture(1, Mode::Act);
        let id = f
            .pool
            .spawn(&format!("write partial.txt then {ending}"))
            .await
            .unwrap();
        if ending == "hold" {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if f.model.requests.lock().unwrap().iter().any(|request| {
                        request
                            .messages
                            .iter()
                            .any(|message| message.role == "tool")
                    }) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                std::fs::read_to_string(f.config.workspace.join("partial.txt")).unwrap(),
                "child output"
            );
            f.pool.cancel(&id).unwrap();
        }
        let event = terminal(&f.pool).await.remove(0);
        assert_eq!(
            event.status,
            if ending == "fail" {
                "failed"
            } else {
                "cancelled"
            }
        );
        assert_eq!(f.pool.inspect(&id).unwrap()["shared_workspace"], true);
        assert!(f.pool.apply(&id).is_err());
        f.pool.discard(&id).unwrap();
        f.pool.shutdown().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(f.config.workspace.join("partial.txt")).unwrap(),
            "child output"
        );
    }
}

#[tokio::test]
async fn admission_cancellation_and_session_changes_are_bounded() {
    let f = fixture(1, Mode::Act);
    let first = f.pool.spawn("hold").await.unwrap();
    assert!(f.pool.spawn("another").await.is_err());
    assert!(f.pool.ensure_idle().is_err());
    assert!(f.pool.inspect(&first).is_err());
    assert!(f.pool.discard(&first).is_err());
    assert!(f.pool.apply(&first).is_err());
    f.pool.cancel(&first).unwrap();
    let events = terminal(&f.pool).await;
    assert_eq!(events[0].status, "cancelled");
    assert!(f.pool.apply(&first).is_err());
    assert!(f.pool.ensure_idle().is_ok());
    f.pool.spawn("hold").await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        f.pool.select_session("session-b"),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(f.pool.status().is_empty());
    assert!(f.pool.inspect(&first).is_err());
    assert!(
        f.pool
            .wait(0, CancellationToken::new())
            .await
            .unwrap()
            .is_empty()
    );
    let next = f.pool.spawn("done").await.unwrap();
    let events = terminal(&f.pool).await;
    assert_eq!(events[0].id, next);
    assert_eq!(events[0].task, "done");
    assert!(events[0].started > 0);
    assert!(events[0].evidence.to_string_lossy().contains("session-b"));
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn children_follow_the_parent_session_mode_when_it_changes() {
    let f = fixture(1, Mode::Act);
    f.pool.set_mode(Mode::Ask);
    f.pool.spawn("write forbidden.txt").await.unwrap();
    let events = terminal(&f.pool).await;
    assert_eq!(events[0].status, "failed");
    assert!(
        events[0]
            .error
            .as_ref()
            .unwrap()
            .contains("ASK mode does not permit")
    );
    f.pool.set_mode(Mode::Act);
    f.pool.spawn("write allowed.txt").await.unwrap();
    let events = terminal(&f.pool).await;
    assert_ne!(events[0].status, "failed", "{:?}", events[0].error);
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn failures_conflicts_and_inherited_ask_policy_are_observable() {
    let f = fixture(1, Mode::Ask);
    f.pool.spawn("write forbidden.txt").await.unwrap();
    let events = terminal(&f.pool).await;
    let workspace = events[0].workspace.as_ref().unwrap();
    assert!(!workspace.join("forbidden.txt").exists());
    assert_eq!(events[0].status, "failed");
    assert!(
        events[0]
            .error
            .as_ref()
            .unwrap()
            .contains("ASK mode does not permit")
    );
    let failed_id = f.pool.spawn("fail").await.unwrap();
    let events = terminal(&f.pool).await;
    assert_eq!(events[0].status, "failed");
    assert!(events[0].error.as_ref().unwrap().contains("fixture failed"));
    assert!(f.pool.apply(&failed_id).is_err());
    f.pool.shutdown().await.unwrap();

    let f = fixture(1, Mode::Act);
    let id = f.pool.spawn_isolated("write base.txt").await.unwrap();
    terminal(&f.pool).await;
    f.pool.inspect(&id).unwrap();
    std::fs::write(f.config.workspace.join("base.txt"), "parent changed").unwrap();
    assert!(f.pool.apply(&id).is_err());
    assert_eq!(
        std::fs::read_to_string(f.config.workspace.join("base.txt")).unwrap(),
        "parent changed"
    );
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_requests_and_disabled_or_misreported_isolation_fail_closed() {
    let f = fixture(1, Mode::Act);
    assert!(f.pool.spawn("").await.is_err());
    assert!(f.pool.spawn(&"x".repeat(32769)).await.is_err());
    assert!(f.pool.wait(30001, CancellationToken::new()).await.is_err());
    assert!(f.pool.cancel("missing").is_err());
    assert!(f.pool.select_session("../escape").await.is_err());
    let backend: Arc<dyn ExecutionBackend> =
        Arc::from(spore_policy::select_backend("none").unwrap());
    let mut config = f.config.clone();
    config.delegation_enabled = false;
    assert!(Pool::new(config.clone(), backend.clone(), f.model.clone(), "session").is_err());
    config.delegation_enabled = true;
    config.backend = "none".into();
    let direct = Pool::new(config.clone(), backend.clone(), f.model.clone(), "session").unwrap();
    let child = direct.spawn("write direct.txt").await.unwrap();
    let event = terminal(&direct).await.remove(0);
    assert_eq!(event.status, "completed", "{event:?}");
    assert_eq!(event.workspace.as_ref(), Some(&config.workspace));
    assert!(!event.isolated);
    assert_eq!(direct.inspect(&child).unwrap()["shared_workspace"], true);
    assert!(
        direct
            .apply(&child)
            .unwrap_err()
            .to_string()
            .contains("already in place")
    );
    assert_eq!(
        std::fs::read_to_string(config.workspace.join("direct.txt")).unwrap(),
        "child output"
    );
    direct.shutdown().await.unwrap();
    config.backend = "bubblewrap".into();
    for limit in [0, 9] {
        config.max_subagents = limit;
        assert!(config.validate().is_err());
    }
    config.max_subagents = 1;
    // A backend that fails the runtime isolation check is refused even if configuration names a sandbox.
    let pool = Pool::new(config, backend, f.model.clone(), "session").unwrap();
    pool.spawn("done").await.unwrap();
    assert_eq!(terminal(&pool).await[0].status, "failed");
    pool.shutdown().await.unwrap();
    assert!(pool.spawn("after shutdown").await.is_err());
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_pool_runs_independent_agents_concurrently_and_delivers_each_event_once() {
    let f = fixture(2, Mode::Act);
    let first = f.pool.spawn("hold").await.unwrap();
    let second = f.pool.spawn("hold").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if f.model.requests.lock().unwrap().len() == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(f.pool.spawn("third").await.is_err());
    f.pool.cancel_all().await.unwrap();
    assert_ne!(first, second);
    let mut events = terminal(&f.pool).await;
    while events.len() < 2 {
        events.extend(terminal(&f.pool).await);
    }
    assert!(events.iter().all(|event| event.status == "cancelled"));
    assert_ne!(events[0].id, events[1].id);
    assert!(
        f.pool
            .wait(0, CancellationToken::new())
            .await
            .unwrap()
            .is_empty()
    );
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn record_capacity_is_bounded_and_a_discard_releases_capacity() {
    let f = fixture(1, Mode::Act);
    let mut first = None;
    for _ in 0..spore_harness::delegation::MAX_RECORDS {
        let id = f.pool.spawn("done").await.unwrap();
        first.get_or_insert(id);
        terminal(&f.pool).await;
    }
    assert!(f.pool.spawn("overflow").await.is_err());
    f.pool.discard(first.as_ref().unwrap()).unwrap();
    f.pool.spawn("replacement").await.unwrap();
    terminal(&f.pool).await;
    f.pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_intent_write_does_not_start_a_child() {
    let f = fixture(1, Mode::Act);
    std::fs::create_dir_all(&f.config.state_dir).unwrap();
    std::fs::write(f.config.state_dir.join("delegation"), "not a directory").unwrap();
    assert!(f.pool.spawn("done").await.is_err());
    assert!(f.pool.status().is_empty());
    assert!(f.model.requests.lock().unwrap().is_empty());
    f.pool.shutdown().await.unwrap();
}

fn ops_agent_fixture(
    state: &std::path::Path,
    session: &str,
    id: &str,
    started: u64,
    finished: u64,
    status: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let root = state.join("delegation");
    let dir = root.join(session);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let event_path = dir.join(format!("{id}.json"));
    let journal_path = event_path.with_extension("jsonl");
    let event = json!({
        "id": id,
        "task": "inspect the failure",
        "started": started,
        "status": status,
        "output": "working output",
        "output_truncated": false,
        "error": null,
        "workspace": state.join("work"),
        "evidence": event_path,
        "finished": finished
    });
    std::fs::write(&event_path, serde_json::to_vec(&event).unwrap()).unwrap();
    std::fs::set_permissions(&event_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let records = [
        json!({"version":1,"id":1,"parent":null,"entry":{"type":"delegation","id":id,"parent_session":session}}),
        json!({"version":1,"id":2,"parent":1,"entry":{"type":"message","message":{"role":"assistant","text":"checking the logs","tool_calls":[],"is_error":false}}}),
        json!({"version":1,"id":3,"parent":2,"entry":{"type":"tool_intent","id":"call-1","name":"search"}}),
        json!({"version":1,"id":4,"parent":3,"entry":{"type":"tool_outcome","id":"call-1","message":{"role":"tool","text":"rg failure","is_error":false}}}),
    ];
    let mut body = String::new();
    for record in records {
        body.push_str(&serde_json::to_string(&record).unwrap());
        body.push('\n');
    }
    std::fs::write(&journal_path, body).unwrap();
    std::fs::set_permissions(&journal_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    (event_path, journal_path)
}

#[test]
fn agent_listing_and_detail_are_bounded_and_session_scoped() {
    let root = tempfile::tempdir().unwrap();
    ops_agent_fixture(root.path(), "s1", "agent-a", 100, 120, "completed");
    ops_agent_fixture(root.path(), "s2", "agent-b", 90, 95, "failed");
    let all = spore_harness::delegation::list(root.path(), None).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "agent-a");
    assert_eq!(all[0].finished_at, 120);
    assert!(!all[0].task.contains(root.path().to_str().unwrap()));
    let only = spore_harness::delegation::list(root.path(), Some("s2")).unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].id, "agent-b");
    let (summary, transcript) =
        spore_harness::delegation::detail(root.path(), "s1", "agent-a").unwrap();
    assert_eq!(summary.session_id, "s1");
    assert_eq!(transcript.len(), 3);
    assert_eq!(transcript[0].role, "assistant");
    assert!(transcript[0].text.contains("checking the logs"));
    assert_eq!(transcript[1].role, "tool");
    assert_eq!(transcript[1].tool.as_deref(), Some("search"));
    assert_eq!(transcript[2].role, "tool");
    assert!(transcript[2].text.contains("rg failure"));
}

#[test]
fn agent_listing_skips_symlinked_and_public_records() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let (event, _) = ops_agent_fixture(root.path(), "s1", "agent-a", 100, 120, "completed");
    assert_eq!(
        spore_harness::delegation::list(root.path(), None)
            .unwrap()
            .len(),
        1
    );
    std::fs::set_permissions(&event, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        spore_harness::delegation::list(root.path(), None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn listing_stamp_detects_record_changes_without_opening_records() {
    let root = tempfile::tempdir().unwrap();
    let (event, _) = ops_agent_fixture(root.path(), "s1", "agent-a", 100, 120, "completed");
    let first = spore_harness::delegation::list_stamp(root.path(), Some("s1")).unwrap();
    let second = spore_harness::delegation::list_stamp(root.path(), Some("s1")).unwrap();
    assert_eq!(first, second);
    std::thread::sleep(std::time::Duration::from_millis(2));
    let record = json!({
        "id": "agent-a",
        "task": "inspect the failure",
        "started": 100,
        "finished": 120,
        "status": "failed",
        "output": "working output",
        "output_truncated": false,
        "error": "failed",
        "workspace": root.path().join("work"),
        "evidence": event,
    });
    std::fs::write(&event, serde_json::to_vec(&record).unwrap()).unwrap();
    let changed = spore_harness::delegation::list_stamp(root.path(), Some("s1")).unwrap();
    assert_ne!(first, changed);
    let listed = spore_harness::delegation::list(root.path(), Some("s1")).unwrap();
    assert_eq!(listed[0].status, "failed");
    let partial = root.path().join("delegation/s1/agent-partial.json");
    std::fs::write(&partial, b"{\"id\":").unwrap();
    let partial_stamp = spore_harness::delegation::list_stamp(root.path(), Some("s1")).unwrap();
    assert_ne!(changed, partial_stamp);
    assert_eq!(
        spore_harness::delegation::list(root.path(), Some("s1"))
            .unwrap()
            .len(),
        1
    );
    std::fs::remove_file(partial).unwrap();
    assert_ne!(
        partial_stamp,
        spore_harness::delegation::list_stamp(root.path(), Some("s1")).unwrap()
    );
}

#[tokio::test]
async fn an_apply_leaves_the_runtime_free_and_finishes_when_its_turn_is_dropped() {
    use spore_agent::Tool;
    use std::future::Future;
    let f = fixture(2, Mode::Act);
    let child = f.pool.spawn_isolated("write first.txt").await.unwrap();
    terminal(&f.pool).await;
    f.pool.inspect(&child).unwrap();
    let tool = spore_harness::delegation::Delegate(f.pool.clone());
    let environment = spore_policy::fake::FakeEnvironment::default();
    let apply = || {
        tool.execute(
            json!({"action":"apply","id":child}),
            &environment,
            CancellationToken::new(),
        )
    };
    // The first poll starts the apply and returns, so this single-threaded
    // runtime stays free while the files are written.
    let mut dropped = Box::pin(apply());
    let waker = std::task::Waker::noop();
    let first = dropped
        .as_mut()
        .poll(&mut std::task::Context::from_waker(waker));
    assert!(first.is_pending());
    drop(dropped);
    // The two applies take turns, so exactly one of them does the work.
    if let Err(error) = apply().await {
        assert!(
            error.to_string().contains("already been applied"),
            "{error}"
        );
    }
    let third = apply().await.unwrap_err().to_string();
    assert!(third.contains("already been applied"), "{third}");
    assert!(f.config.workspace.join("first.txt").exists());
    f.pool.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn an_apply_that_fails_halfway_reports_the_error_and_stays_unapplied() {
    use spore_agent::Tool;
    use std::os::unix::fs::PermissionsExt;
    let f = fixture(1, Mode::Act);
    let child = f.pool.spawn_isolated("write first.txt").await.unwrap();
    let event = terminal(&f.pool).await.remove(0);
    // A new file is written before the deletion, which the directory refuses.
    std::fs::remove_file(event.workspace.unwrap().join("deep/nested/source.txt")).unwrap();
    f.pool.inspect(&child).unwrap();
    let locked = f.config.workspace.join("deep/nested");
    let mode = |mode| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode));
    mode(0o555).unwrap();
    let tool = spore_harness::delegation::Delegate(f.pool.clone());
    let environment = spore_policy::fake::FakeEnvironment::default();
    let apply = || {
        tool.execute(
            json!({"action":"apply","id":child}),
            &environment,
            CancellationToken::new(),
        )
    };
    let error = apply().await.unwrap_err().to_string();
    mode(0o755).unwrap();
    assert!(error.contains("Permission denied"), "{error}");
    assert!(f.config.workspace.join("first.txt").exists());
    assert!(locked.join("source.txt").exists());
    // The work is not marked applied; a retry checks the parent again and
    // refuses the file that the first attempt wrote.
    let retry = apply().await.unwrap_err().to_string();
    assert!(!retry.contains("already been applied"), "{retry}");
    println!("first: {error}\nretry: {retry}");
    f.pool.shutdown().await.unwrap();
}

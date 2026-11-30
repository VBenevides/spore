use serde_json::json;
use spore_agent::Tool;
use spore_harness::questions::Questions;
use spore_policy::{ExecutionEnvironment, ExecutionProfile, select_backend};
use spore_protocol::QuestionAnswer;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[test]
fn idle_question_owners_do_not_emit_unrequested_close_events() {
    let questions = Questions::new("old");
    let changes = questions.subscribe();
    questions.select("new").unwrap();
    questions.close().unwrap();
    assert!(!changes.has_changed().unwrap());
}

async fn environment() -> (tempfile::TempDir, Arc<dyn ExecutionEnvironment>) {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    (root, env)
}
fn answer(question: &spore_protocol::Question) -> QuestionAnswer {
    QuestionAnswer {
        question_id: question.id.clone(),
        session: question.session_id.clone(),
        selections: vec![0],
        custom: None,
        cancel: false,
    }
}

#[tokio::test]
async fn selection_custom_answers_and_stale_grants_remain_separate() {
    let (_root, env) = environment().await;
    let questions = Questions::new("session");
    assert!(questions.read_only());
    let mut changed = questions.subscribe();
    let tool = questions.clone();
    let execution = env.clone();
    let task = tokio::spawn(async move {
        tool.execute(json!({"question":"Choose","options":["one","two"],"multiple":true,"allow_custom":true}), execution.as_ref(), CancellationToken::new()).await
    });
    changed.changed().await.unwrap();
    let question = changed.borrow_and_update().1.clone().unwrap();
    let mut stale = answer(&question);
    stale.session = "other".into();
    assert!(questions.answer(stale).is_err());
    let mut invalid = answer(&question);
    invalid.selections = vec![7];
    assert!(questions.answer(invalid).is_err());
    let mut invalid = answer(&question);
    invalid.selections = vec![0, 0];
    assert!(questions.answer(invalid).is_err());
    let mut selected = answer(&question);
    selected.selections = vec![0, 1];
    selected.custom = Some("custom".into());
    questions.answer(selected).unwrap();
    assert!(questions.answer(answer(&question)).is_err());
    let result: serde_json::Value = serde_json::from_str(&task.await.unwrap().unwrap()).unwrap();
    assert_eq!(result["selected"], json!(["one", "two"]));
    assert_eq!(result["custom"], "custom");
    assert!(result.get("approval").is_none());
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn custom_only_answers_are_returned_without_an_index_panic() {
    let (_root, env) = environment().await;
    let questions = Questions::new("session");
    let mut changed = questions.subscribe();
    let tool = questions.clone();
    let execution = env.clone();
    let task = tokio::spawn(async move {
        tool.execute(
            json!({"question":"Choose","options":["one"],"allow_custom":true}),
            execution.as_ref(),
            CancellationToken::new(),
        )
        .await
    });
    changed.changed().await.unwrap();
    let question = changed.borrow_and_update().1.clone().unwrap();
    let mut custom = answer(&question);
    custom.selections.clear();
    custom.custom = Some("typed".into());
    questions.answer(custom).unwrap();
    let result: serde_json::Value = serde_json::from_str(&task.await.unwrap().unwrap()).unwrap();
    assert_eq!(result["selected"], json!([]));
    assert_eq!(result["custom"], "typed");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn custom_answers_are_always_available_without_the_legacy_flag() {
    let (_root, env) = environment().await;
    let questions = Questions::new("session");
    let mut changed = questions.subscribe();
    let tool = questions.clone();
    let execution = env.clone();
    let task = tokio::spawn(async move {
        tool.execute(
            json!({"question":"Choose","options":["one"]}),
            execution.as_ref(),
            CancellationToken::new(),
        )
        .await
    });
    changed.changed().await.unwrap();
    let question = changed.borrow_and_update().1.clone().unwrap();
    assert!(question.allow_custom);
    let mut custom = answer(&question);
    custom.selections.clear();
    custom.custom = Some("typed".into());
    questions.answer(custom).unwrap();
    let result: serde_json::Value = serde_json::from_str(&task.await.unwrap().unwrap()).unwrap();
    assert_eq!(result["selected"], json!([]));
    assert_eq!(result["custom"], "typed");
    env.shutdown().await.unwrap();
}

#[test]
fn definition_does_not_take_a_custom_flag_and_describes_the_final_option() {
    let definition = Questions::new("session").definition();
    assert!(
        definition.parameters["properties"]
            .get("allow_custom")
            .is_none()
    );
    assert!(
        definition
            .description
            .contains("always offered as the final option"),
        "{}",
        definition.description
    );
}

#[tokio::test]
async fn cancelled_questions_and_session_changes_unblock_tools() {
    let (_root, env) = environment().await;
    let questions = Questions::new("old");
    for change_session in [false, true] {
        let mut changed = questions.subscribe();
        let tool = questions.clone();
        let execution = env.clone();
        let task = tokio::spawn(async move {
            tool.execute(
                json!({"question":"Choose","options":["one"]}),
                execution.as_ref(),
                CancellationToken::new(),
            )
            .await
        });
        changed.changed().await.unwrap();
        let question = changed.borrow_and_update().1.clone().unwrap();
        if change_session {
            questions.select("new").unwrap();
            assert!(task.await.unwrap().is_err());
        } else {
            let mut cancelled = answer(&question);
            cancelled.cancel = true;
            cancelled.selections.clear();
            questions.answer(cancelled).unwrap();
            let result: serde_json::Value =
                serde_json::from_str(&task.await.unwrap().unwrap()).unwrap();
            assert_eq!(result["cancelled"], true);
        }
        assert!(questions.answer(answer(&question)).is_err());
    }
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn one_pending_question_cancellation_and_unknown_authority_fields_are_enforced() {
    let (_root, env) = environment().await;
    let questions = Questions::new("session");
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let mut changed = questions.subscribe();
    let tool = questions.clone();
    let execution = env.clone();
    let task = tokio::spawn(async move {
        tool.execute(
            json!({"question":"Choose","options":["one"]}),
            execution.as_ref(),
            token,
        )
        .await
    });
    changed.changed().await.unwrap();
    assert!(
        questions
            .execute(
                json!({"question":"Another","options":["one"]}),
                env.as_ref(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        questions
            .execute(
                json!({"question":"Another","options":["one"],"approve":true}),
                env.as_ref(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    let question = changed.borrow_and_update().1.clone().unwrap();
    assert!(question.allow_custom);
    cancel.cancel();
    assert!(task.await.unwrap().is_err());
    assert!(changed.borrow().1.is_none());
    env.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_question_times_out_and_releases_the_pending_slot() {
    let (_root, env) = environment().await;
    let questions = Questions::new("session");
    let mut changed = questions.subscribe();
    let tool = questions.clone();
    let execution = env.clone();
    let task = tokio::spawn(async move {
        tool.execute(
            json!({"question":"Choose","options":["one","two"]}),
            execution.as_ref(),
            CancellationToken::new(),
        )
        .await
    });
    changed.changed().await.unwrap();
    let question = changed.borrow_and_update().1.clone().unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(301)).await;
    let error = task.await.unwrap().unwrap_err();
    assert!(
        error.to_string().contains("timed out after 300 seconds"),
        "{error}"
    );
    assert!(changed.borrow().1.is_none());
    assert!(questions.answer(answer(&question)).is_err());
}

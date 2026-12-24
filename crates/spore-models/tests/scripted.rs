use spore_models::{scripted::*, *};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn request() -> Request {
    Request {
        system: String::new(),
        messages: vec![].into(),
        tools: vec![],
        max_output_tokens: 10,
    }
}

#[tokio::test]
async fn script_is_ordered_and_exhaustion_is_an_error() {
    let provider = ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "hello".into(),
            ..Default::default()
        },
        deltas: vec!["he".into(), "llo".into()],
        ..Default::default()
    }]);
    assert!(provider.assert_finished().is_err());
    let (tx, mut rx) = mpsc::channel(8);
    assert_eq!(
        provider
            .stream(request(), tx.clone(), CancellationToken::new())
            .await
            .unwrap()
            .text,
        "hello"
    );
    assert!(matches!(rx.recv().await, Some(ModelEvent::FirstResponse)));
    assert!(matches!(rx.recv().await, Some(ModelEvent::TextDelta(s)) if s == "he"));
    provider.assert_finished().unwrap();
    assert!(
        provider
            .stream(request(), tx, CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(provider.requests().len(), 2);
}

#[tokio::test]
async fn cancelled_script_never_waits_for_its_delay() {
    let provider = ScriptedProvider::new(vec![Step {
        delay_ms: 60_000,
        ..Default::default()
    }]);
    let (tx, _) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        provider.stream(request(), tx, cancel).await,
        Err(ModelError::Cancelled)
    ));
}

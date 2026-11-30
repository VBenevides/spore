use spore_policy::{fake::FakeEnvironment, *};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn fake_execution_records_without_touching_the_host() {
    let env = FakeEnvironment::default();
    assert!(
        env.execute(
            Operation::Shell {
                command: "not a real executable".into(),
                timeout_ms: 1
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(env.operations().len(), 1);
}

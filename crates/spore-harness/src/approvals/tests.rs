use super::*;
#[tokio::test]
async fn pending_approval_can_be_answered_without_a_deadline() {
    let owner = Approvals::new("session", &json!({}));
    let (reply, receiver) = oneshot::channel();
    owner.0.lock().unwrap().pending = Some(Pending {
        id: "id".into(),
        digest: "digest".into(),
        reply,
    });
    assert!(owner.answer("session", "id", "digest", true).is_ok());
    let reply = receiver.await.unwrap();
    assert!(reply.allow);
    assert!(!reply.remember);
}

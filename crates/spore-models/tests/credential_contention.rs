use spore_models::{
    ModelError,
    auth::{Credential, CredentialStore},
};

#[test]
fn a_busy_store_is_a_typed_transient_failure_and_recovers_after_unlock() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("auth.json");
    let store = CredentialStore::new(path.clone());
    store.accounts("openai-api").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    let error = store.accounts("openai-api").unwrap_err();
    assert!(matches!(error, ModelError::CredentialStoreBusy));
    assert!(error.can_retry());
    drop(lock);
    assert!(store.accounts("openai-api").unwrap().is_empty());
}

#[test]
fn invalid_store_contents_are_not_treated_as_lock_contention() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("auth.json");
    let store = CredentialStore::new(path.clone());
    store
        .put("openai-api", Credential::api_key("fixture-key"))
        .unwrap();
    std::fs::write(path, b"invalid-json").unwrap();
    let error = store.accounts("openai-api").unwrap_err();
    assert!(matches!(error, ModelError::Invalid(_)));
    assert!(!error.can_retry());
}

#[test]
fn transient_failures_share_the_existing_budget_without_nested_retries() {
    for source in [ModelError::CredentialStoreBusy, ModelError::EmptyReply] {
        assert!(source.can_retry());
        let exhausted = ModelError::RetryExhausted {
            attempts: 3,
            source: Box::new(source),
        };
        assert!(!exhausted.can_retry());
        assert!(!exhausted.is_route_unavailable());
        assert!(!exhausted.is_quota());
    }
}
